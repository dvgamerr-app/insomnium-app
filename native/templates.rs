use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Number, Value};
use std::cmp::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "blocks.rs"]
pub(crate) mod blocks;
#[path = "json_path.rs"]
pub(crate) mod json_path;

const MAX_ARGUMENT_BYTES: usize = 1024 * 1024;

pub fn split_template(input: &str) -> Result<(&str, &str), String> {
    split_expression(input, "}}")?.ok_or_else(|| "Unclosed template".into())
}

pub fn split_legacy(input: &str) -> Result<(&str, &str), String> {
    split_expression(input, "%}")?.ok_or_else(|| "Unclosed legacy template".into())
}

fn split_expression<'a>(input: &'a str, close: &str) -> Result<Option<(&'a str, &'a str)>, String> {
    let mut stack = [' '; 64];
    let mut depth = 0usize;
    let mut quoted = None;
    let mut escaped = false;
    for (index, character) in input.char_indices() {
        if index > MAX_ARGUMENT_BYTES + 128 {
            return Err("Template expression exceeds its size limit".into());
        }
        if let Some(quote) = quoted {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == quote {
                quoted = None;
            }
            continue;
        }
        if depth == 0 && input[index..].starts_with(close) {
            return Ok(Some((&input[..index], &input[index + close.len()..])));
        }
        match character {
            '"' | '\'' => quoted = Some(character),
            '{' | '[' | '(' => {
                if depth == stack.len() {
                    return Err("Template argument exceeds 64 levels of nesting".into());
                }
                stack[depth] = match character {
                    '{' => '}',
                    '[' => ']',
                    _ => ')',
                };
                depth += 1;
            }
            '}' | ']' | ')' => {
                if depth == 0 || stack[depth - 1] != character {
                    return Err("Mismatched template delimiter".into());
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    if quoted.is_some() || depth != 0 {
        return Err("Unclosed template argument".into());
    }
    Ok(None)
}

pub(crate) enum PathIndex<'a> {
    Literal(Value),
    Variable(&'a str),
}

pub(crate) fn path_index(input: &str) -> Result<(PathIndex<'_>, &str), String> {
    let (part, rest) = split_expression(input, "]")?.ok_or("Unclosed environment index")?;
    let part = part.trim();
    let key = if part.starts_with(['\'', '"']) {
        PathIndex::Literal(Value::String(filter_string(part)?))
    } else if part.starts_with(|c: char| c == '_' || c.is_alphabetic())
        && part
            .split('.')
            .all(|key| !key.is_empty() && key.chars().all(bare_key_character))
        && !matches!(part, "true" | "false" | "null")
    {
        PathIndex::Variable(part)
    } else {
        PathIndex::Literal(Value::from(
            serde_json::from_str::<u64>(part).map_err(|_| "Invalid environment index")?,
        ))
    };
    Ok((key, rest))
}

pub(crate) fn quoted_root(input: &str) -> Result<Option<(String, &str)>, String> {
    let Some(index) = input
        .strip_prefix('[')
        .filter(|index| index.trim_start().starts_with(['\'', '"']))
    else {
        return Ok(None);
    };
    let (key, path) = path_index(index)?;
    match key {
        PathIndex::Literal(Value::String(key)) => Ok(Some((key, path))),
        _ => Err("Expected a quoted environment root key".into()),
    }
}

pub fn filter_parts(mut expression: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    while let Some((part, rest)) = split_expression(expression, "|")? {
        if parts.len() >= 64 {
            return Err("Template expression has too many filters".into());
        }
        parts.push(part.trim());
        expression = rest;
    }
    parts.push(expression.trim());
    Ok(parts)
}

pub(crate) fn choose_inline<'a>(
    expression: &'a str,
    mut lookup: impl FnMut(&str) -> Result<Option<Value>, String>,
) -> Result<Option<&'a str>, String> {
    let Some((yes, rest)) = split_expression(expression, " if ")? else {
        return Ok(None);
    };
    let (condition, no) =
        split_expression(rest, " else ")?.ok_or("Use a value if condition else another value")?;
    if expression.len() > 8192 {
        return Err("Inline template conditional exceeds 8 KiB".into());
    }
    for branch in [yes, no] {
        let parts = filter_parts(branch)?;
        if matches!(inline_atom(parts[0])?, InlineAtom::Boolean(_)) {
            return Err("Quote boolean text in the result branch".into());
        }
        for name in &parts[1..] {
            filter_call(name)?;
        }
    }
    let result = evaluate_condition(condition, true, &mut lookup)?;
    Ok(Some(if result { yes.trim() } else { no.trim() }))
}

#[derive(Default)]
pub(crate) struct Conditions(Vec<Branch>);

struct Branch {
    active: bool,
    remaining: bool,
    saw_else: bool,
}

impl Conditions {
    pub fn active(&self) -> bool {
        self.0.last().is_none_or(|branch| branch.active)
    }

    pub fn finish(self) -> Result<(), String> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err("Missing endif in template".into())
        }
    }

    pub fn consume(
        &mut self,
        tag: &str,
        lookup: impl FnMut(&str) -> Result<Option<Value>, String>,
    ) -> Result<bool, String> {
        let tag = tag.trim();
        let (name, arg) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        match name {
            "if" => {
                if self.0.len() >= 16 {
                    return Err("Template exceeds 16 nested conditional blocks".into());
                }
                let enabled = self.active();
                let active = evaluate_condition(arg.trim(), enabled, lookup)?;
                self.0.push(Branch {
                    active,
                    remaining: enabled && !active,
                    saw_else: false,
                });
            }
            "elif" | "elseif" | "else" => {
                let branch = self
                    .0
                    .last_mut()
                    .filter(|b| !b.saw_else)
                    .ok_or("Unexpected template branch")?;
                if name == "else" {
                    if !arg.is_empty() {
                        return Err("Unexpected argument after else".into());
                    }
                    branch.saw_else = true;
                    branch.active = branch.remaining;
                } else {
                    branch.active = evaluate_condition(arg.trim(), branch.remaining, lookup)?;
                }
                branch.remaining &= !branch.active;
            }
            "endif" => {
                if !arg.is_empty() || self.0.pop().is_none() {
                    return Err("Unexpected endif in template".into());
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn evaluate_condition(
    condition: &str,
    enabled: bool,
    mut lookup: impl FnMut(&str) -> Result<Option<Value>, String>,
) -> Result<bool, String> {
    if condition.is_empty() || condition.len() > 8192 {
        return Err("Expected a template condition up to 8 KiB".into());
    }
    let alternatives = inline_parts(condition, " or ")?;
    let mut result = false;
    let mut terms = 0;
    for group in alternatives {
        let mut all = enabled && !result;
        for term in inline_parts(group, " and ")? {
            terms += 1;
            if terms > 32 {
                return Err("Template condition exceeds 32 terms".into());
            }
            let (negate, term) = term
                .strip_prefix("not ")
                .map_or((false, term), |term| (true, term.trim_start()));
            let mut operands = (term, None);
            for operator in ["==", "!=", "<=", ">=", "<", ">"] {
                if let Some((left, right)) = split_expression(term, operator)? {
                    operands = (left, Some((right, operator)));
                    break;
                }
            }
            let (left, right) = operands;
            let left = condition_atom(left)?;
            let right = right
                .map(|(operand, operator)| {
                    condition_atom(operand).map(|operand| (operand, operator))
                })
                .transpose()?;
            if all {
                let left = left.value(&mut lookup)?;
                let matched = if let Some((right, operator)) = right {
                    compare_operands(left, right.value(&mut lookup)?, operator)
                } else {
                    left.as_ref().is_some_and(truthy)
                };
                all = matched != negate;
            }
        }
        result |= all;
    }
    Ok(result)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn compare_operands(left: Option<Value>, right: Option<Value>, operator: &str) -> bool {
    let numeric = match (&left, &right) {
        (Some(Value::Number(left)), Some(Value::Number(right))) => compare_numbers(left, right),
        _ => None,
    };
    match operator {
        "==" => numeric.map_or(left == right, |order| order.is_eq()),
        "!=" => numeric.map_or(left != right, |order| !order.is_eq()),
        "<" => numeric.is_some_and(Ordering::is_lt),
        "<=" => numeric.is_some_and(Ordering::is_le),
        ">" => numeric.is_some_and(Ordering::is_gt),
        ">=" => numeric.is_some_and(Ordering::is_ge),
        _ => unreachable!(),
    }
}

fn compare_numbers(left: &Number, right: &Number) -> Option<Ordering> {
    let integer = |number: &Number| {
        number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from))
    };
    let compare_integer_float = |integer: i128, float: f64| {
        // Keep integer precision when the float cannot represent adjacent integers.
        integer.cmp(&(float as i128)).then_with(|| {
            0.0_f64
                .partial_cmp(&float.fract())
                .unwrap_or(Ordering::Equal)
        })
    };
    Some(match (integer(left), integer(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(left), None) => compare_integer_float(left, right.as_f64()?),
        (None, Some(right)) => compare_integer_float(right, left.as_f64()?).reverse(),
        (None, None) => left.as_f64()?.partial_cmp(&right.as_f64()?)?,
    })
}

fn inline_parts<'a>(mut source: &'a str, delimiter: &str) -> Result<Vec<&'a str>, String> {
    let mut parts = Vec::new();
    while let Some((first, rest)) = split_expression(source, delimiter)? {
        parts.push(first.trim());
        if parts.len() == 32 {
            return Err("Template condition exceeds 32 terms".into());
        }
        source = rest;
    }
    parts.push(source.trim());
    Ok(parts)
}

enum InlineAtom<'a> {
    Literal(String),
    Boolean(bool),
    Null,
    Number(Number),
    Variable(&'a str),
}

impl InlineAtom<'_> {
    fn value(
        self,
        lookup: &mut impl FnMut(&str) -> Result<Option<Value>, String>,
    ) -> Result<Option<Value>, String> {
        match self {
            Self::Literal(text) => Ok(Some(Value::String(text))),
            Self::Boolean(boolean) => Ok(Some(Value::Bool(boolean))),
            Self::Null => Ok(Some(Value::Null)),
            Self::Number(number) => Ok(Some(Value::Number(number))),
            Self::Variable(name) => lookup(name),
        }
    }
}

fn condition_atom(source: &str) -> Result<InlineAtom<'_>, String> {
    if source.trim() == "null" {
        return Ok(InlineAtom::Null);
    }
    if let Ok(number) = source.trim().parse::<Number>() {
        return Ok(InlineAtom::Number(number));
    }
    inline_atom(source)
}

fn inline_atom(source: &str) -> Result<InlineAtom<'_>, String> {
    let source = source.trim();
    if source.starts_with(['\'', '"']) {
        return filter_string(source).map(InlineAtom::Literal);
    }
    if matches!(source, "true" | "false") {
        return Ok(InlineAtom::Boolean(source == "true"));
    }
    let mut remaining = if let Some((_, path)) = quoted_root(source)? {
        path
    } else {
        inline_path_segment(source)?
    };
    loop {
        while let Some(index) = remaining.strip_prefix('[') {
            (_, remaining) = path_index(index)?;
        }
        if let Some(path) = remaining.strip_prefix('.') {
            remaining = inline_path_segment(path)?;
        } else if remaining.is_empty() {
            return Ok(InlineAtom::Variable(source));
        } else {
            return Err(
                "Inline conditional operands must be environment paths or quoted text".into(),
            );
        }
    }
}

fn inline_path_segment(segment: &str) -> Result<&str, String> {
    let length = segment
        .find(|character| !bare_key_character(character))
        .unwrap_or(segment.len());
    if length == 0 {
        return Err("Inline conditional operands must be environment paths or quoted text".into());
    }
    Ok(&segment[length..])
}

fn bare_key_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-')
}

pub(crate) enum ResponseField {
    Body(String),
    Header(String),
    Raw,
    Url,
    Status,
}

pub(crate) struct ResponseReference {
    pub owner: String,
    pub environment: Option<String>,
    pub field: ResponseField,
    pub require_environment: bool,
}

const UNRESOLVED_LEGACY_RESPONSE: &str = "unresolved-legacy-response:";

pub(crate) fn remap_response_owners<'id>(
    text: &str,
    resolve: impl Fn(&str) -> Option<&'id str>,
) -> Result<String, String> {
    rewrite_response_owners(text, resolve, true)
}

pub(crate) fn copy_response_owners<'id>(
    text: &str,
    resolve: impl Fn(&str) -> Option<&'id str>,
) -> Result<String, String> {
    rewrite_response_owners(text, resolve, false)
}

fn rewrite_response_owners<'id>(
    mut text: &str,
    resolve: impl Fn(&str) -> Option<&'id str>,
    block_missing: bool,
) -> Result<String, String> {
    let mut output = String::new();
    while let Some((start, _)) = text
        .match_indices('{')
        .find(|(index, _)| matches!(text.as_bytes().get(index + 1), Some(b'{' | b'%')))
    {
        let legacy = text.as_bytes()[start + 1] == b'%';
        let input = &text[start + 2..];
        let parsed = if legacy {
            split_legacy(input)
        } else {
            split_template(input)
        };
        let Ok((expression, rest)) = parsed else {
            break;
        };
        let binding = legacy
            .then(|| expression.trim().split_once(char::is_whitespace))
            .flatten()
            .and_then(|(command, args)| blocks::binding(command, args).ok());
        let (legacy, expression) = binding.map_or((legacy, expression), |(_, rhs)| (false, rhs));
        let key = if legacy {
            Some(expression.trim())
        } else {
            filter_parts(expression).ok().map(|parts| parts[0])
        };
        let reference = key.and_then(|key| {
            let result = if legacy {
                legacy_response(key)
            } else {
                response_reference(key)
            };
            result.ok().flatten().map(|reference| (key, reference))
        });
        if let Some((key, reference)) = reference {
            let token = response_owner_token(key, legacy)?;
            let replacement = resolve(&reference.owner).map(str::to_owned).or_else(|| {
                block_missing.then(|| {
                    format!(
                        "{UNRESOLVED_LEGACY_RESPONSE}{}",
                        URL_SAFE_NO_PAD.encode(reference.owner)
                    )
                })
            });
            let offset = token.as_ptr() as usize - text.as_ptr() as usize;
            output.push_str(&text[..offset]);
            if let Some(replacement) = replacement {
                let quote = token.chars().next().filter(|ch| matches!(ch, '\'' | '"'));
                output.extend(quote);
                output.push_str(&replacement);
                output.extend(quote);
            } else {
                output.push_str(token);
            }
            output.push_str(&text[offset + token.len()..text.len() - rest.len()]);
        } else {
            output.push_str(&text[..text.len() - rest.len()]);
        }
        if output.len() > 32 * 1024 * 1024 {
            return Err("Migrated template field exceeds 32 MiB".into());
        }
        text = rest;
    }
    output.push_str(text);
    if output.len() > 32 * 1024 * 1024 {
        return Err("Migrated template field exceeds 32 MiB".into());
    }
    Ok(output)
}

fn response_owner_token(key: &str, legacy: bool) -> Result<&str, String> {
    let invalid = "Could not identify the retained response owner";
    if legacy {
        let (_, args) = key.split_once(char::is_whitespace).ok_or(invalid)?;
        let (_, tail) = split_expression(args, ",")?.ok_or(invalid)?;
        return Ok(split_expression(tail, ",")?
            .map_or(tail, |(token, _)| token)
            .trim());
    }
    if let Some(args) = key.strip_prefix("response ") {
        return args.split_whitespace().next().ok_or_else(|| invalid.into());
    }
    let (_, args) = key.split_once('(').ok_or(invalid)?;
    let args = args.strip_suffix(')').ok_or(invalid)?;
    Ok(split_expression(args, ",")?
        .map_or(args, |(token, _)| token)
        .trim())
}

pub(crate) fn response_reference(key: &str) -> Result<Option<ResponseReference>, String> {
    if let Some(args) = key.strip_prefix("response ") {
        let (owner, path) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        let field = if path.trim().is_empty() {
            ResponseField::Raw
        } else {
            ResponseField::Body(response_pointer(path.trim())?)
        };
        return response_ref(owner, None, field, false).map(Some);
    }
    let Some(name) = key.strip_prefix("response.") else {
        return Ok(None);
    };
    if !name.contains('(') {
        return Ok(None);
    }
    let (name, args) = filter_call(name)?;
    let values = args
        .into_iter()
        .map(filter_string)
        .collect::<Result<Vec<_>, _>>()?;
    let (field, owner, env) = match (name, values.as_slice()) {
        ("body", [id, selector, rest @ ..]) => {
            (ResponseField::Body(response_pointer(selector)?), id, rest)
        }
        ("header", [id, header, rest @ ..]) => (ResponseField::Header(header.clone()), id, rest),
        ("raw", [id, rest @ ..]) => (ResponseField::Raw, id, rest),
        ("url", [id, rest @ ..]) => (ResponseField::Url, id, rest),
        ("status", [id, rest @ ..]) => (ResponseField::Status, id, rest),
        _ => return Err("Invalid response selector arguments".into()),
    };
    if env.len() > 1 {
        return Err("Specify at most one response environment".into());
    }
    response_ref(owner, env.first().cloned(), field, true).map(Some)
}

pub(crate) fn legacy_response(expression: &str) -> Result<Option<ResponseReference>, String> {
    let expression = expression.trim();
    let Some(("response", mut args)) = expression.split_once(char::is_whitespace) else {
        return Ok(None);
    };
    let mut values = Vec::new();
    while !args.trim().is_empty() {
        if values.len() == 5 {
            return Err("Too many legacy response arguments".into());
        }
        let split = split_expression(args, ",")?;
        if split.is_some_and(|(_, rest)| rest.trim().is_empty()) {
            return Err("Missing legacy response argument".into());
        }
        let (argument, rest) = split.unwrap_or((args, ""));
        let argument = argument.trim();
        let value = if values.len() == 4 && argument.parse::<u32>().is_ok() {
            argument.to_owned()
        } else {
            filter_string(argument)?
        };
        let value = match value
            .strip_prefix("b64::")
            .and_then(|v| v.strip_suffix("::46b"))
        {
            Some(encoded) => decode_base64(encoded, false)?,
            None => value,
        };
        values.push(value);
        args = rest;
    }
    let [field, owner, extra @ ..] = values.as_slice() else {
        return Err("Legacy response requires a field and request ID".into());
    };
    if extra
        .get(1)
        .is_some_and(|mode| !matches!(mode.as_str(), "" | "never"))
    {
        return Err("Legacy response templates only support the never-resend policy".into());
    }
    if extra.get(2).is_some_and(|ttl| ttl.parse::<u32>().is_err()) {
        return Err("Invalid legacy response expiry".into());
    }
    let argument = extra.first().map(String::as_str).unwrap_or("");
    let field = match field.as_str() {
        "raw" if argument.is_empty() => ResponseField::Raw,
        "url" if argument.is_empty() => ResponseField::Url,
        "header" if !argument.is_empty() => ResponseField::Header(argument.to_owned()),
        "body" if !argument.is_empty() => ResponseField::Body(response_pointer(argument)?),
        _ => return Err("Invalid legacy response field or selector".into()),
    };
    response_ref(owner, None, field, true).map(Some)
}

fn response_ref(
    owner: &str,
    environment: Option<String>,
    field: ResponseField,
    require_environment: bool,
) -> Result<ResponseReference, String> {
    if owner.starts_with(UNRESOLVED_LEGACY_RESPONSE) {
        return Err("The imported response reference has no unambiguous request owner".into());
    }
    if owner.is_empty()
        || owner.len() > 256
        || owner.chars().any(|c| c.is_control() || c.is_whitespace())
        || environment
            .as_ref()
            .is_some_and(|name| name.len() > 256 || name.chars().any(char::is_control))
    {
        return Err("Invalid response request or environment identifier".into());
    }
    Ok(ResponseReference {
        owner: owner.to_owned(),
        environment,
        field,
        require_environment,
    })
}

fn response_pointer(path: &str) -> Result<String, String> {
    if path.starts_with('$') {
        json_path::validate(path)?;
        return Ok(path.to_owned());
    }
    if path.len() > 8192
        || (!path.is_empty() && !path.starts_with('/'))
        || path
            .split('~')
            .skip(1)
            .any(|part| !part.starts_with(['0', '1']))
    {
        return Err("Response body selector requires a JSON Pointer or JSONPath".into());
    }
    Ok(path.to_owned())
}

fn legacy_arguments(
    mut args: &str,
    tag: &str,
    mut resolve: impl FnMut(&str) -> Result<String, String>,
) -> Result<Vec<String>, String> {
    let mut values = Vec::new();
    let mut bytes = 0;
    while !args.trim().is_empty() {
        if values.len() >= if tag == "prompt" { 6 } else { 3 } {
            return Err("Too many legacy template arguments".into());
        }
        let split = split_expression(args, ",")?;
        if split.is_some_and(|(_, remaining)| remaining.trim().is_empty()) {
            return Err("Missing legacy template argument".into());
        }
        let (argument, remaining) = split.unwrap_or((args, ""));
        let argument = argument.trim();
        let value = if let Some(single) = argument.strip_prefix('\'') {
            let inner = single.strip_suffix('\'').ok_or("Unclosed legacy string")?;
            let mut value = String::new();
            let mut chars = inner.chars();
            while let Some(character) = chars.next() {
                match character {
                    '\'' => return Err("Unescaped quote in legacy string".into()),
                    '\\' => value.push(match chars.next() {
                        Some('n') => '\n',
                        Some('r') => '\r',
                        Some('t') => '\t',
                        Some(character @ ('\'' | '\\' | '"')) => character,
                        _ => return Err("Unsupported escape in legacy template argument".into()),
                    }),
                    _ => value.push(character),
                }
            }
            value
        } else if argument.starts_with('"') {
            serde_json::from_str(argument).map_err(|_| "Invalid quoted legacy argument")?
        } else if argument.is_empty() {
            return Err("Missing legacy template argument".into());
        } else if (tag == "request"
            && values.len() == 2
            && argument.bytes().all(|b| b.is_ascii_digit()))
            || (tag == "prompt" && values.len() >= 4 && matches!(argument, "true" | "false"))
        {
            argument.to_owned()
        } else {
            resolve(argument)?
        };
        bytes += value.len();
        if bytes > MAX_ARGUMENT_BYTES {
            return Err("Template arguments exceed the 1 MiB limit".into());
        }
        let value = match value
            .strip_prefix("b64::")
            .and_then(|encoded| encoded.strip_suffix("::46b"))
            .filter(|encoded| !encoded.is_empty())
        {
            Some(encoded) => decode_base64(encoded, false)?,
            None => value,
        };
        values.push(value);
        args = remaining;
    }
    Ok(values)
}

pub(crate) fn legacy_request(
    tag: &str,
    resolve: impl FnMut(&str) -> Result<String, String>,
) -> Result<Option<Vec<String>>, String> {
    let tag = tag.trim();
    let (name, args) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
    if name != "request" {
        return Ok(None);
    }
    let args = legacy_arguments(args, name, resolve)?;
    if args.is_empty() {
        return Err("Request template requires an attribute".into());
    }
    Ok(Some(args))
}

pub fn legacy_builtin(
    expression: &str,
    bound_url: Option<&str>,
    mut resolve: impl FnMut(&str) -> Result<String, String>,
) -> Result<String, String> {
    let expression = expression.trim();
    let (name, args) = expression
        .split_once(char::is_whitespace)
        .unwrap_or((expression, ""));
    if !matches!(
        name,
        "base64" | "hash" | "now" | "uuid" | "jsonpath" | "file" | "prompt" | "os" | "cookie"
    ) {
        return Err("Unsupported legacy template tag".into());
    }
    let values = legacy_arguments(args, name, &mut resolve)?;
    if name == "cookie" {
        let [url, alias] = values.as_slice() else {
            return Err("Expected cookie URL and name".into());
        };
        let destination =
            url::Url::parse(bound_url.ok_or("Bind a cookie for this destination first")?)
                .map_err(|_| "Invalid session destination")?;
        if url::Url::parse(url).as_ref() != Ok(&destination) {
            return Err("Cookie template URL differs from the bound request destination".into());
        }
        return resolve(&format!("cookie {}", Value::String(alias.clone())));
    }
    if name == "os" {
        let [function, rest @ ..] = values.as_slice() else {
            return Err("Expected an OS function".into());
        };
        if rest.len() > 1 {
            return Err("Expected at most one OS selector".into());
        }
        let snapshot = resolve(&format!("os.info {}", Value::String(function.clone())))?;
        return match rest.first().filter(|v| !v.is_empty()) {
            Some(path) if matches!(function.as_str(), "cpus" | "userInfo") => {
                legacy_json_value(&snapshot, path)
            }
            Some(_) => Err("Only cpus and userInfo take a JSONPath selector".into()),
            None => Ok(snapshot),
        };
    }
    if name == "prompt" {
        let title = values
            .first()
            .filter(|s| !s.is_empty())
            .ok_or("Expected a prompt title")?;
        if values
            .iter()
            .skip(4)
            .any(|v| !matches!(v.as_str(), "true" | "false" | ""))
        {
            return Err("Invalid prompt flag".into());
        }
        let alias = values.get(3).filter(|s| !s.is_empty()).unwrap_or(title);
        return resolve(&format!("prompt {}", Value::String(alias.clone())));
    }
    if name == "file" {
        let [alias] = values.as_slice() else {
            return Err("Use one explicitly bound input name for file or prompt".into());
        };
        return resolve(&format!("{name} {}", Value::String(alias.clone())));
    }
    if name == "jsonpath" {
        let [json, selector] = values.as_slice() else {
            return Err("Expected JSON text and a JSONPath selector".into());
        };
        return legacy_json_value(json, selector);
    }
    let values =
        serde_json::to_string(&values).map_err(|_| "Could not render template arguments")?;
    let call = format!("{name}({})", &values[1..values.len() - 1]);
    builtin(&call)?.ok_or_else(|| "Unknown legacy template tag".into())
}

fn legacy_json_value(json: &str, selector: &str) -> Result<String, String> {
    let document: Value = serde_json::from_str(json).map_err(|_| "Invalid JSON for jsonpath")?;
    json_path::first(&document, selector)
}

pub fn builtin(key: &str) -> Result<Option<String>, String> {
    let key = key.trim();
    let (name, suffix) = key
        .find(|character: char| character.is_whitespace() || character == '(')
        .map_or((key, ""), |index| {
            (&key[..index], key[index..].trim_start())
        });
    let called = suffix.starts_with('(');
    if !matches!(
        name,
        "base64"
            | "hash"
            | "now"
            | "uuid"
            | "timestamp"
            | "timestamp.millis"
            | "date.iso"
            | "hash.sha256"
            | "base64.encode"
            | "base64.decode"
            | "base64url.encode"
            | "base64url.decode"
            | "url.encode"
            | "url.decode"
            | "json.pointer"
    ) {
        return Ok(None);
    }
    let arguments = if called {
        suffix[1..]
            .strip_suffix(')')
            .ok_or("Unclosed template call")?
            .trim()
    } else {
        suffix
    };
    if arguments.len() > MAX_ARGUMENT_BYTES {
        return Err("Template arguments exceed the 1 MiB limit".into());
    }
    let output = match name {
        "base64" => {
            let [action, alphabet, input] = string_arguments(arguments, name)?;
            let url = match alphabet.as_str() {
                "normal" => false,
                "url" => true,
                _ => return Err("Base64 alphabet must be normal or url".into()),
            };
            match action.as_str() {
                "encode" => encode_base64(&input, url),
                "decode" => decode_base64(&input, url)?,
                _ => return Err("Base64 action must be encode or decode".into()),
            }
        }
        "hash" => {
            let [algorithm, encoding, input] = string_arguments(arguments, name)?;
            digest(&algorithm, &encoding, &input)?
        }
        "now" => {
            let args: Vec<String> = serde_json::from_str(&format!("[{arguments}]"))
                .map_err(|_| "now expects quoted format and optional format template")?;
            match args.as_slice() {
                [format] | [format, _] => now(format)?,
                _ => return Err("now expects quoted format and optional format template".into()),
            }
        }
        "uuid" => {
            let version = if arguments.is_empty() {
                "v4".to_owned()
            } else {
                let [version] = string_arguments(arguments, name)?;
                version
            };
            match version.as_str() {
                "v4" => uuid::Uuid::new_v4().to_string(),
                "v1" => uuid_v1(),
                _ => return Err("UUID version must be v1 or v4".into()),
            }
        }
        "timestamp" | "timestamp.millis" | "date.iso" => {
            if !arguments.is_empty() {
                return Err(format!("{name} takes no arguments"));
            }
            match name {
                "date.iso" => now("iso-8601")?,
                "timestamp.millis" => now("millis")?,
                _ => now("unix")?,
            }
        }
        "json.pointer" => select_json(arguments)?,
        _ => {
            let input: String = serde_json::from_str(arguments)
                .map_err(|_| format!("{name} expects a single JSON string"))?;
            match name {
                "hash.sha256" => digest("sha256", "hex", &input)?,
                "base64.encode" | "base64url.encode" => {
                    encode_base64(&input, name.starts_with("base64url"))
                }
                "base64.decode" | "base64url.decode" => {
                    decode_base64(&input, name.starts_with("base64url"))?
                }
                "url.encode" => encode_url(&input, b""),
                "url.decode" => decode_url(&input)?,
                _ => unreachable!("built-in name was checked"),
            }
        }
    };
    Ok(Some(output))
}

fn string_arguments<const COUNT: usize>(args: &str, name: &str) -> Result<[String; COUNT], String> {
    let failure = || format!("{name} expects {COUNT} comma-separated quoted strings");
    let values: Vec<String> = serde_json::from_str(&format!("[{args}]")).map_err(|_| failure())?;
    values.try_into().map_err(|_| failure())
}

fn now(format: &str) -> Result<String, String> {
    match format {
        "iso-8601" => time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| "Could not format UTC date and time".into()),
        "unix" | "millis" => {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| "System time precedes the Unix epoch")?;
            Ok(if format == "unix" {
                elapsed.as_secs().to_string()
            } else {
                elapsed.as_millis().to_string()
            })
        }
        _ => Err("Timestamp format must be iso-8601, unix, or millis".into()),
    }
}

fn uuid_v1() -> String {
    static NODE: std::sync::OnceLock<[u8; 6]> = std::sync::OnceLock::new();
    let node = NODE.get_or_init(|| {
        let random = uuid::Uuid::new_v4();
        let mut node = [0; 6];
        node.copy_from_slice(&random.as_bytes()[..6]);
        node[0] |= 1;
        node
    });
    uuid::Uuid::now_v1(node).to_string()
}

fn digest(algorithm: &str, encoding: &str, input: &str) -> Result<String, String> {
    use sha2::Digest;
    fn encode(
        bytes: impl AsRef<[u8]> + std::fmt::LowerHex,
        encoding: &str,
    ) -> Result<String, String> {
        match encoding {
            "hex" => Ok(format!("{bytes:x}")),
            "base64" => Ok(STANDARD.encode(bytes)),
            _ => Err("Hash encoding must be hex or base64".into()),
        }
    }
    let input = input.as_bytes();
    match algorithm {
        "md5" => encode(<md5::Md5 as md5::Digest>::digest(input), encoding),
        "sha1" => encode(<sha1::Sha1 as sha1::Digest>::digest(input), encoding),
        "sha256" => encode(sha2::Sha256::digest(input), encoding),
        "sha512" => encode(sha2::Sha512::digest(input), encoding),
        _ => Err("Hash algorithm must be md5, sha1, sha256, or sha512".into()),
    }
}

fn encode_base64(input: &str, url: bool) -> String {
    if url {
        URL_SAFE_NO_PAD.encode(input)
    } else {
        STANDARD.encode(input)
    }
}

fn decode_base64(input: &str, url: bool) -> Result<String, String> {
    let bytes = if url {
        if input.ends_with('=') {
            base64::engine::general_purpose::URL_SAFE.decode(input)
        } else {
            URL_SAFE_NO_PAD.decode(input)
        }
    } else {
        STANDARD.decode(input)
    }
    .map_err(|_| "Invalid Base64 input")?;
    String::from_utf8(bytes).map_err(|_| "Base64 output is not UTF-8 text".into())
}

pub fn filter(
    value: Option<Value>,
    legacy_text: &mut bool,
    name: &str,
) -> Result<Option<Value>, String> {
    let bytes = value.as_ref().map_or(0, |value| match value {
        Value::String(text) => text.len(),
        other => other.to_string().len(),
    });
    if bytes > MAX_ARGUMENT_BYTES {
        return Err("Template filter input exceeds the 1 MiB limit".into());
    }
    let (name, arguments) = filter_call(name)?;
    if matches!(name, "default" | "d") {
        let (argument, use_falsy) = match arguments.as_slice() {
            [argument] | [argument, "false"] => (*argument, false),
            [argument, "true"] => (*argument, true),
            _ => return Err("Use default('value') or default('value', true)".into()),
        };
        let fallback = filter_string(argument)?;
        return Ok(Some(
            match value.filter(|value| !use_falsy || truthy(value)) {
                Some(value) => value,
                None => {
                    *legacy_text = false;
                    Value::String(fallback)
                }
            },
        ));
    }
    let value = value.ok_or("Unknown environment variable or template")?;

    if !arguments.is_empty() && !matches!(name, "join" | "replace" | "indent" | "truncate") {
        return Err("This template filter takes no arguments".into());
    }
    let container = if *legacy_text
        && matches!(name, "length" | "first" | "last" | "reverse" | "join")
        && let Some(text) = value.as_str()
        && (text.trim_start().starts_with('[')
            || (name == "length" && text.trim_start().starts_with('{')))
    {
        serde_json::from_str::<Value>(text).ok()
    } else {
        None
    };
    if container.is_some() || !value.is_string() {
        *legacy_text = false;
    }
    let value = match (name, container.unwrap_or(value)) {
        ("length", Value::Array(values)) => return Ok(Some(Value::from(values.len()))),
        ("length", Value::Object(values)) => return Ok(Some(Value::from(values.len()))),
        ("first" | "last", Value::Array(values)) => {
            let mut values = values.into_iter();
            let item = if name == "first" {
                values.next()
            } else {
                values.next_back()
            };
            return Ok(item);
        }
        ("reverse", Value::Array(mut values)) => {
            values.reverse();
            return Ok(Some(Value::Array(values)));
        }
        ("join", Value::Array(values)) => {
            return join_filter(&values, &arguments).map(|text| Some(Value::String(text)));
        }
        ("join", _) => return Err("join requires a JSON array".into()),
        (_, Value::String(text)) => text,
        (_, other) => other.to_string(),
    };
    let filtered = match name {
        "upper" => value.to_uppercase(),
        "lower" => value.to_lowercase(),
        "capitalize" => {
            let lower = value.to_lowercase();
            let mut chars = lower.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
        "length" => return Ok(Some(Value::from(value.encode_utf16().count()))),
        "first" | "last" if value.is_empty() => return Ok(None),
        "escape" | "e" => {
            let mut escaped = String::with_capacity(value.len());
            for character in value.chars() {
                match character {
                    '&' => escaped.push_str("&amp;"),
                    '<' => escaped.push_str("&lt;"),
                    '>' => escaped.push_str("&gt;"),
                    '"' => escaped.push_str("&quot;"),
                    '\'' => escaped.push_str("&#39;"),
                    _ => escaped.push(character),
                }
                if escaped.len() > 3 * MAX_ARGUMENT_BYTES {
                    return Err("Template filter output exceeds the 3 MiB limit".into());
                }
            }
            escaped
        }
        "string" | "safe" | "debug" => value,
        "title" => {
            let mut first = true;
            let mut output = String::new();
            for character in value.chars() {
                if first {
                    output.extend(character.to_uppercase());
                } else {
                    output.extend(character.to_lowercase());
                }
                first = character.is_whitespace();
            }
            output
        }
        "first" => value
            .chars()
            .next()
            .map_or_else(String::new, |c| c.to_string()),
        "last" => value
            .chars()
            .next_back()
            .map_or_else(String::new, |c| c.to_string()),
        "reverse" => value.chars().rev().collect(),
        "replace" => replace_filter(&value, &arguments)?,
        "indent" => indent_filter(&value, &arguments)?,
        "truncate" => truncate_filter(&value, &arguments)?,
        "nl2br" => {
            let extra = 6 * value.bytes().filter(|&byte| byte == b'\n').count()
                - value.matches("\r\n").count();
            if value.len() + extra > 3 * MAX_ARGUMENT_BYTES {
                return Err("Template filter output exceeds the 3 MiB limit".into());
            }
            value.replace("\r\n", "\n").replace('\n', "<br />\n")
        }
        "trim" => value
            .trim_matches(|character: char| {
                character == '\u{feff}' || (character != '\u{0085}' && character.is_whitespace())
            })
            .into(),
        "urlencode" => encode_url(&value, b"!'()*"),
        _ => return Err("Unknown template filter".into()),
    };
    if filtered.len() > 3 * MAX_ARGUMENT_BYTES {
        return Err("Template filter output exceeds the 3 MiB limit".into());
    }
    Ok(Some(Value::String(filtered)))
}

fn indent_filter(value: &str, arguments: &[&str]) -> Result<String, String> {
    let (width, first) = match arguments {
        [] => ("4", false),
        [width] | [width, "false"] => (*width, false),
        [width, "true"] => (*width, true),
        _ => return Err("Use indent(width, true) to indent all lines".into()),
    };
    let width = width
        .parse::<usize>()
        .map_err(|_| "Invalid indentation width")?;
    let width = if width == 0 { 4 } else { width };
    let lines = value.bytes().filter(|&byte| byte == b'\n').count() + usize::from(first);
    if value.is_empty() || lines == 0 {
        return Ok(value.into());
    }
    let bytes = width
        .checked_mul(lines)
        .and_then(|indent| value.len().checked_add(indent))
        .filter(|&bytes| bytes <= 3 * MAX_ARGUMENT_BYTES)
        .ok_or("Template filter output exceeds the 3 MiB limit")?;
    let padding = " ".repeat(width);
    let mut output = String::with_capacity(bytes);
    for (index, line) in value.split('\n').enumerate() {
        if index > 0 {
            output.push('\n');
        }
        if first || index > 0 {
            output.push_str(&padding);
        }
        output.push_str(line);
    }
    Ok(output)
}

fn truncate_filter(value: &str, arguments: &[&str]) -> Result<String, String> {
    let (length, cut_word, suffix) = match arguments {
        [] => ("255", false, None),
        [length] | [length, "false"] => (*length, false, None),
        [length, "true"] => (*length, true, None),
        [length, mode @ ("true" | "false"), suffix] => (*length, *mode == "true", Some(*suffix)),
        _ => return Err("Use truncate(length, true, '...') to cut through words".into()),
    };
    let length = length
        .parse::<usize>()
        .map_err(|_| "Invalid truncation length")?;
    let length = if length == 0 { 255 } else { length };
    let suffix = suffix.map(filter_string).transpose()?;
    let mut units = 0;
    for (offset, character) in value.char_indices() {
        units += character.len_utf16();
        if units > length {
            // Keep the output on a Unicode scalar boundary if the cut bisects a surrogate pair.
            let cut = if cut_word || character == ' ' {
                offset
            } else {
                value[..offset].rfind(' ').unwrap_or(offset)
            };
            return Ok(format!(
                "{}{}",
                &value[..cut],
                suffix.as_deref().unwrap_or("...")
            ));
        }
    }
    Ok(value.into())
}

fn filter_call(text: &str) -> Result<(&str, Vec<&str>), String> {
    let text = text.trim();
    let Some((name, arguments)) = text.split_once('(') else {
        return Ok((text, Vec::new()));
    };
    let mut arguments = arguments
        .trim_end()
        .strip_suffix(')')
        .ok_or("Unclosed template filter arguments")?
        .trim();
    if arguments.len() > MAX_ARGUMENT_BYTES {
        return Err("Template filter arguments exceed the 1 MiB limit".into());
    }
    let mut parts = Vec::new();
    while !arguments.is_empty() {
        if parts.len() == 3 {
            return Err("Too many template filter arguments".into());
        }
        let split = split_expression(arguments, ",")?;
        if split.is_some_and(|(_, rest)| rest.trim().is_empty()) {
            return Err("Missing template filter argument".into());
        }
        let (argument, rest) = split.unwrap_or((arguments, ""));
        let argument = argument.trim();
        if argument.is_empty() {
            return Err("Missing template filter argument".into());
        }
        parts.push(argument);
        arguments = rest.trim();
    }
    Ok((name.trim(), parts))
}

pub(crate) fn filter_string(argument: &str) -> Result<String, String> {
    if let Some(inner) = argument
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
    {
        let mut value = String::new();
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            value.push(match ch {
                '\'' => return Err("Unescaped quote in template filter argument".into()),
                '\\' => match chars.next() {
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some(character @ ('\'' | '\\' | '"')) => character,
                    _ => return Err("Unsupported escape in template filter argument".into()),
                },
                _ => ch,
            });
        }
        Ok(value)
    } else {
        serde_json::from_str(argument)
            .map_err(|_| "Expected a quoted filter string argument".into())
    }
}

fn replace_filter(value: &str, arguments: &[&str]) -> Result<String, String> {
    let [from, to, rest @ ..] = arguments else {
        return Err("replace expects two quoted strings and an optional count".into());
    };
    let from = filter_string(from)?;
    let to = filter_string(to)?;
    if from.is_empty() {
        return Err("replace requires a nonempty search string".into());
    }
    let count = rest.first().map_or(Ok(usize::MAX), |count| {
        count
            .parse::<usize>()
            .map_err(|_| "replace count must be a nonnegative integer")
    })?;
    let matches = value.matches(&from).take(count).count();
    if value.len() - matches * from.len() + matches.saturating_mul(to.len())
        > 3 * MAX_ARGUMENT_BYTES
    {
        return Err("Template filter output exceeds the 3 MiB limit".into());
    }
    Ok(value.replacen(&from, &to, count))
}

fn join_filter(values: &[Value], arguments: &[&str]) -> Result<String, String> {
    if arguments.len() > 2 {
        return Err("join expects an optional separator and property".into());
    }
    let separator = arguments
        .first()
        .map_or_else(|| Ok(String::new()), |value| filter_string(value))?;
    let property = arguments
        .get(1)
        .map(|value| filter_string(value))
        .transpose()?;
    let mut output = String::new();
    for (index, value) in values.iter().enumerate() {
        let value = property.as_ref().map_or(Some(value), |key| value.get(key));
        let item = value.map_or_else(String::new, filter_value);
        let separator = if index == 0 { "" } else { &separator };
        if output.len() + separator.len() + item.len() > 3 * MAX_ARGUMENT_BYTES {
            return Err("Template filter output exceeds the 3 MiB limit".into());
        }
        output.push_str(separator);
        output.push_str(&item);
    }
    Ok(output)
}

fn filter_value(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => String::new(),
        _ => value.to_string(),
    }
}

fn select_json(arguments: &str) -> Result<String, String> {
    let mut parser = serde_json::Deserializer::from_str(arguments).into_iter::<String>();
    let pointer = parser
        .next()
        .and_then(Result::ok)
        .ok_or("json.pointer expects a JSON string pointer followed by a JSON literal")?;
    let remaining = &arguments[parser.byte_offset()..];
    if !remaining.starts_with(char::is_whitespace) {
        return Err("Separate the JSON pointer and literal with whitespace".into());
    }
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err("A JSON pointer starts with / or is empty for the root".into());
    }
    if pointer
        .split('~')
        .skip(1)
        .any(|part| !part.starts_with(['0', '1']))
    {
        return Err("JSON pointer escapes must be ~0 or ~1".into());
    }
    let document: Value = serde_json::from_str(remaining)
        .map_err(|error| format!("Invalid JSON literal: {error}"))?;
    let value = document
        .pointer(&pointer)
        .ok_or("JSON pointer was not found")?;
    Ok(value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned))
}

fn encode_url(input: &str, extra_unescaped: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                output.push(char::from(byte))
            }
            byte if extra_unescaped.contains(&byte) => output.push(char::from(byte)),
            _ => {
                output.push('%');
                output.push(char::from(HEX[usize::from(byte >> 4)]));
                output.push(char::from(HEX[usize::from(byte & 0xF)]));
            }
        }
    }
    output
}

fn decode_url(input: &str) -> Result<String, String> {
    let mut output = Vec::with_capacity(input.len());
    let mut bytes = input.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            output.push(byte);
            continue;
        }
        let mut hex = || {
            bytes
                .next()
                .and_then(|byte| char::from(byte).to_digit(16))
                .ok_or("Invalid URL percent escape")
        };
        output.push((hex()? * 16 + hex()?) as u8);
    }
    String::from_utf8(output).map_err(|_| "URL decode output is not UTF-8 text".into())
}

pub(crate) fn response_options(workspace: &crate::model::Workspace) -> Vec<(String, String)> {
    let owners: std::collections::HashMap<_, _> = workspace
        .requests
        .iter()
        .map(|request| {
            (
                (
                    request.id.as_str(),
                    request.collection.as_str(),
                    request.kind.as_str(),
                ),
                request,
            )
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut choices = Vec::new();
    for history in &workspace.history {
        if history.detached {
            continue;
        }
        let Some(owner) = owners.get(&(
            history.request.id.as_str(),
            history.request.collection.as_str(),
            history.request.kind.as_str(),
        )) else {
            continue;
        };
        let Some(environment) = history.environment.as_deref() else {
            continue;
        };
        if !environment.is_empty()
            && !workspace
                .preferences
                .environments
                .contains_key(&format!("{}/{environment}", owner.collection))
        {
            continue;
        }
        if !seen.insert((owner.id.as_str(), environment)) {
            continue;
        }
        if !history.response.has_referenceable_status(&owner.kind)
            || environment.len() > 256
            || environment.chars().any(char::is_control)
        {
            continue;
        }
        let id = Value::String(owner.id.clone());
        let env = Value::String(environment.to_owned());
        let label = if environment.is_empty() {
            "Base"
        } else {
            environment
        };
        for (field, expression) in [
            ("Raw", format!("response.raw({id}, {env})")),
            ("JSONPath", format!("response.body({id}, \"$.id\", {env})")),
            (
                "Header",
                format!("response.header({id}, \"Content-Type\", {env})"),
            ),
            ("Status", format!("response.status({id}, {env})")),
            ("URL", format!("response.url({id}, {env})")),
        ] {
            choices.push((
                format!(
                    "Response · {field} · {:.96} / {:.96} · {label} · {}",
                    owner.collection, owner.name, owner.id
                ),
                expression,
            ));
        }
    }
    choices
}

pub fn suggestions(workspace: &crate::model::Workspace) -> Vec<(String, String)> {
    const SUGGESTION_BYTES: usize = 8 * 1024 * 1024;
    const JSON_SCAN_BYTES: usize = 4 * 1024 * 1024;
    let request = &workspace.requests[workspace.selected];
    let layers = workspace.named_layers(request);
    let mut variables = std::collections::BTreeMap::new();
    for (scope, layer) in &layers {
        for line in layer
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
        {
            if let Some((name, value)) = line.split_once('=') {
                let name = name.trim();
                if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
                    continue;
                }
                variables.insert(name, (scope.as_str(), value));
            }
        }
    }
    let mut choices = vec![];
    let mut remaining = SUGGESTION_BYTES;
    for (&key, &(scope, _)) in &variables {
        let expression = if key.chars().all(bare_key_character)
            && !matches!(key, "true" | "false" | "null")
            && key.parse::<Number>().is_err()
        {
            key.to_owned()
        } else {
            format!("[{}]", Value::String(key.to_owned()))
        };
        if !push_variable_choice(&mut choices, &mut remaining, key, scope, expression) {
            break;
        }
    }
    let mut scan = JSON_SCAN_BYTES;
    for (key, (scope, raw)) in variables {
        if remaining == 0 {
            break;
        }
        if scope != "Private"
            && raw.len() <= 16384
            && raw.trim_start().starts_with(['{', '['])
            && let Some(left) = scan.checked_sub(raw.len())
        {
            scan = left;
            let Ok(value) = serde_json::from_str(raw) else {
                continue;
            };
            // A literal key like obj.x takes precedence over an unquoted property path.
            let root = format!("[{}]", Value::String(key.to_owned()));
            properties(&value, &root, scope, &mut choices, &mut remaining, 0);
        }
    }
    for tag in [
        "uuid",
        "timestamp",
        "timestamp.millis",
        "date.iso",
        r#"uuid("v1")"#,
        r#"hash("sha512", "base64", "text")"#,
        r#"hash.sha256 "text""#,
        r#"url.encode "text""#,
        r#"url.decode "text""#,
        r#"base64.encode "text""#,
        r#"base64.decode "text""#,
        r#"base64url.encode "text""#,
        r#"base64url.decode "text""#,
        r#"json.pointer "/id" {"id":42}"#,
    ] {
        let name = tag.split([' ', '(']).next().unwrap();
        choices.push((name.into(), tag.into()));
    }
    for (name, tag) in [
        ("Request · Name", "{% request 'name' %}"),
        ("Request · Folder", "{% request 'folder', '', 0 %}"),
        ("Request · URL", "{% request 'url' %}"),
        ("JSONPath", "{% jsonpath '{\"id\":42}', '$.id' %}"),
    ] {
        choices.push((name.into(), tag.into()));
    }
    choices
}

fn push_variable_choice(
    choices: &mut Vec<(String, String)>,
    remaining: &mut usize,
    title: &str,
    scope: &str,
    expression: String,
) -> bool {
    let cost = std::mem::size_of::<(String, String)>()
        + title.len()
        + " · ".len()
        + scope.len()
        + expression.len();
    let Some(left) = remaining.checked_sub(cost) else {
        *remaining = 0;
        return false;
    };
    *remaining = left;
    choices.push((format!("{title} · {scope}"), expression));
    true
}

fn properties(
    value: &Value,
    base: &str,
    scope: &str,
    out: &mut Vec<(String, String)>,
    remaining: &mut usize,
    depth: usize,
) {
    if depth >= 5 {
        return;
    }
    let mut add = |path: String, item: &Value| {
        if path.len() <= 256 && push_variable_choice(out, remaining, &path, scope, path.clone()) {
            properties(item, &path, scope, out, remaining, depth + 1);
        }
        *remaining != 0
    };
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                let path = if !key.is_empty()
                    && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    format!("{base}.{key}")
                } else {
                    format!("{base}[{}]", Value::String(key.clone()))
                };
                if !add(path, item) {
                    break;
                }
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                if !add(format!("{base}[{i}]"), item) {
                    break;
                }
            }
        }
        _ => {}
    }
}
