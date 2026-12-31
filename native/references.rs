use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
};

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

const EXTENSION: &str = "x-insomnium-selected-references";
const MAX_ROOT: usize = 4 * 1024 * 1024;
const MAX_ASSET: usize = 1024 * 1024;
const MAX_ASSETS: usize = 32;
const MAX_ASSET_TOTAL: usize = 8 * 1024 * 1024;
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
const MAX_NODES: usize = 200_000;
const MAX_DEPTH: usize = 96;
const MAX_REFERENCE_DEPTH: usize = 32;
const MAX_ANCHORS: usize = 4096;

pub(crate) fn parse_spec(text: &str) -> Result<(Value, bool), String> {
    checked_spec(text, true).map(|(value, json, _)| (value, json))
}

pub(crate) fn parse_import_spec(text: &str) -> Result<Value, String> {
    if text.len() <= MAX_ROOT {
        return checked_spec(text, false).map(|(value, _, _)| value);
    }
    if text.len() > MAX_OUTPUT {
        return Err("Bundled OpenAPI document exceeds 16 MiB".into());
    }
    let source = document_text(text);
    let value = parse_json(source, &mut ParseBudget::strict())
        .map_err(|_| "OpenAPI source exceeds 4 MiB")?;
    let assets = value[EXTENSION]
        .as_object()
        .filter(|assets| !assets.is_empty() && assets.len() <= MAX_ASSETS)
        .ok_or("OpenAPI source exceeds 4 MiB")?;
    let mut names = HashSet::new();
    for name in assets.keys() {
        validate_name(name)?;
        if !names.insert(name.to_lowercase()) {
            return Err("OpenAPI bundle asset names must be unique".into());
        }
    }
    check_json_numbers(source)?;
    Ok(value)
}

pub(crate) fn format_spec(text: &str) -> Result<String, String> {
    let (value, json, protected_yaml) = checked_spec(text, true)?;
    if protected_yaml {
        return Ok(format_protected_yaml(text, &value));
    }
    let mut output = SpecOutput(Vec::new());
    if json {
        serde_json::to_writer_pretty(&mut output, &value)
            .map_err(|error| format!("Could not format OpenAPI JSON: {error}"))?;
        output.write_all(b"\n").map_err(|error| error.to_string())?;
    } else {
        serde_yaml_ng::to_writer(&mut output, &value)
            .map_err(|error| format!("Could not format OpenAPI YAML: {error}"))?;
    }
    let mut output = String::from_utf8(output.0).map_err(|_| "Formatted OpenAPI is not UTF-8")?;
    let (roundtrip, formatted_json) = parse_spec(&output)?;
    if !json && formatted_json {
        if output.len() > MAX_ROOT - 4 {
            return Err("Formatted OpenAPI exceeds 4 MiB".into());
        }
        output.insert_str(0, "---\n");
    }
    if !same_values_and_order(&value, &roundtrip) {
        return Err("Formatting would change OpenAPI values or key order".into());
    }
    Ok(output)
}

fn format_protected_yaml(text: &str, value: &Value) -> String {
    // The YAML emitter drops comments and alias identity. Limit changes to line endings.
    let mut candidate = String::with_capacity(text.len());
    for part in text.split_inclusive('\n') {
        let (line, ending) = part
            .strip_suffix("\r\n")
            .map(|line| (line, "\r\n"))
            .or_else(|| part.strip_suffix('\n').map(|line| (line, "\n")))
            .unwrap_or((part, ""));
        let content = if line.contains('#') {
            line
        } else {
            line.trim_end_matches([' ', '\t'])
        };
        candidate.push_str(content);
        candidate.push_str(ending);
    }
    if !candidate.ends_with('\n') {
        let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
        if candidate.len() <= MAX_ROOT - ending.len() {
            candidate.push_str(ending);
        }
    }
    if candidate == text {
        return candidate;
    }
    // Whitespace can be significant in a quoted continuation or a block scalar.
    if matches!(parse_spec(&candidate), Ok((roundtrip, false)) if same_values_and_order(value, &roundtrip))
    {
        candidate
    } else {
        text.to_owned()
    }
}

fn same_values_and_order(left: &Value, right: &Value) -> bool {
    left == right && left.to_string() == right.to_string()
}

struct SpecOutput(Vec<u8>);

impl Write for SpecOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() > MAX_ROOT {
            return Err(io::Error::other("Formatted OpenAPI exceeds 4 MiB"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn checked_spec(text: &str, strict_yaml: bool) -> Result<(Value, bool, bool), String> {
    if text.len() > MAX_ROOT {
        return Err("OpenAPI source exceeds 4 MiB".into());
    }
    let text = document_text(text);
    let mut budget = ParseBudget::strict();
    match parse_json(text, &mut budget) {
        Ok(value) => {
            check_json_numbers(text)?;
            return Ok((value, true, false));
        }
        Err(error)
            if text
                .strip_prefix('{')
                .is_some_and(|rest| rest.trim_start().starts_with(['"', '}'])) =>
        {
            return Err(error);
        }
        Err(_) => {}
    }
    let protected = yaml_syntax(text)?;
    let mut budget = if strict_yaml {
        ParseBudget::strict()
    } else {
        ParseBudget::default()
    };
    parse_yaml(text, &mut budget).map(|value| (value, false, protected))
}

fn check_json_numbers(mut source: &str) -> Result<(), String> {
    while let Some(start) = source.find(|c: char| c == '"' || c == '-' || c.is_ascii_digit()) {
        source = &source[start..];
        if source.starts_with('"') {
            source =
                &source[quote_end(source.as_bytes(), 0).ok_or("Unclosed OpenAPI JSON string")?..];
        } else {
            let end = source
                .find(|c: char| !c.is_ascii_digit() && !matches!(c, '-' | '+' | '.' | 'e' | 'E'))
                .unwrap_or(source.len());
            check_number(&source[..end], true)?;
            source = &source[end..];
        }
    }
    Ok(())
}

fn check_number(token: &str, json: bool) -> Result<(), String> {
    let mantissa = token.split(['e', 'E']).next().unwrap_or_default();
    let digits = token.strip_prefix(['-', '+']).unwrap_or(token);
    if json && !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        if token.starts_with('-') && token.parse::<i64>().is_err()
            || !token.starts_with('-') && token.parse::<u64>().is_err()
        {
            return Err("OpenAPI integer exceeds the signed or unsigned 64-bit range".into());
        }
    } else if digits
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'.')
        && let Ok(number) = token.parse::<f64>()
        && (!number.is_finite()
            || number == 0.0 && mantissa.bytes().any(|byte| matches!(byte, b'1'..=b'9')))
    {
        return Err("OpenAPI number is outside the finite representable range".into());
    }
    Ok(())
}

fn quote_end(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    while let Some(&byte) = bytes.get(i) {
        i += 1;
        if quote == b'"' && byte == b'\\'
            || quote == b'\'' && byte == quote && bytes.get(i) == Some(&quote)
        {
            i += 1;
        } else if byte == quote {
            return Some(i);
        }
    }
    None
}

fn yaml_syntax(source: &str) -> Result<bool, String> {
    let mut protected = false;
    let mut flow = 0usize;
    for line in source.lines() {
        let line = line.trim_start();
        let line = line
            .strip_prefix("---")
            .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
            .map_or(line, str::trim_start);
        if line.starts_with('%') {
            if line.starts_with("%TAG") {
                return Err("OpenAPI YAML tags are unsupported".into());
            }
            protected = true;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut node_start = true;
        let mut quoted = false;
        while let Some(&byte) = bytes.get(i) {
            let separated =
                i == 0 || bytes[i - 1].is_ascii_whitespace() || b"[{,]}".contains(&bytes[i - 1]);
            match byte {
                b' ' | b'\t' => {}
                b'#' if separated => {
                    protected = true;
                    break;
                }
                b'&' if node_start => {
                    protected = true;
                    i += 1;
                    while bytes
                        .get(i)
                        .is_some_and(|byte| !byte.is_ascii_whitespace() && !b"[{,]}".contains(byte))
                    {
                        i += 1;
                    }
                    continue;
                }
                b'*' if node_start => {
                    protected = true;
                    node_start = false;
                }
                b'!' if node_start => {
                    return Err("OpenAPI YAML tags are unsupported".into());
                }
                b'"' | b'\'' if node_start => {
                    if let Some(end) = quote_end(bytes, i) {
                        // A leading quote on an indented continuation is ambiguous without a colon.
                        if i == 0 && !line[end..].trim_start().starts_with(':') {
                            protected = true;
                        }
                        node_start = false;
                        quoted = true;
                        i = end;
                        continue;
                    }
                    protected = true;
                    break;
                }
                b':' if flow > 0 && quoted
                    || bytes
                        .get(i + 1)
                        .is_none_or(|next| next.is_ascii_whitespace() || b"[{".contains(next)) =>
                {
                    node_start = true;
                    quoted = false;
                }
                b'-' | b'?'
                    if node_start && bytes.get(i + 1).is_some_and(u8::is_ascii_whitespace) => {}
                b'[' | b'{' if node_start => {
                    flow += 1;
                    quoted = false;
                }
                b',' if flow > 0 => {
                    node_start = true;
                    quoted = false;
                }
                b']' | b'}' if flow > 0 => {
                    flow -= 1;
                    node_start = false;
                    quoted = false;
                }
                b'0'..=b'9' | b'+' | b'-' | b'.' if node_start => {
                    let end = bytes[i..]
                        .iter()
                        .position(|b| b.is_ascii_whitespace() || b",]}:#".contains(b))
                        .map_or(bytes.len(), |len| i + len);
                    let tail = line[end..].trim_start();
                    if tail.is_empty() || tail.starts_with(['#', ',', ']', '}', ':']) {
                        check_number(&line[i..end], false)?;
                    }
                    node_start = false;
                }
                _ => {
                    node_start = false;
                    quoted = false;
                }
            }
            i += 1;
        }
    }
    Ok(protected)
}

pub fn bundle(source: &str, selected: Vec<(String, String)>) -> Result<String, String> {
    if source.len() > MAX_ROOT {
        return Err("OpenAPI source exceeds 4 MiB".into());
    }
    if selected.len() > MAX_ASSETS {
        return Err("Select at most 32 OpenAPI JSON or YAML assets".into());
    }
    let source = document_text(source);
    let mut budget = ParseBudget::default();
    let root = if source.starts_with('{') {
        match parse_json(source, &mut budget) {
            Ok(root) => root,
            Err(_) => {
                budget = ParseBudget::default();
                parse_yaml(source, &mut budget)?
            }
        }
    } else {
        parse_yaml(source, &mut budget)?
    };
    if !root.is_object() || (root.get("openapi").is_none() && root.get("swagger").is_none()) {
        return Err("Expected an OpenAPI or Swagger document".into());
    }
    if root.get(EXTENSION).is_some() {
        return Err("OpenAPI source already contains the reserved reference bundle key".into());
    }

    let anchor_dialect = openapi_anchors(&root);
    let mut documents = vec![Document {
        name: None,
        value: root,
        anchor_dialect,
    }];
    let mut names = HashMap::new();
    let mut unique_names = HashSet::new();
    let mut total = 0;
    for (name, text) in selected {
        let format = validate_name(&name)?;
        if !unique_names.insert(name.to_lowercase()) {
            return Err("Selected OpenAPI asset names must be unique".into());
        }
        total += text.len();
        if text.len() > MAX_ASSET || total > MAX_ASSET_TOTAL {
            return Err("Selected OpenAPI assets exceed 1 MiB per file or 8 MiB total".into());
        }
        let value = match format {
            Format::Json => parse_json(document_text(&text), &mut budget),
            Format::Yaml => parse_yaml(document_text(&text), &mut budget),
        }
        .map_err(|error| format!("Selected OpenAPI asset {name:?}: {error}"))?;
        names.insert(name.clone(), documents.len());
        let anchor_dialect = if value.get("openapi").is_some() || value.get("swagger").is_some() {
            openapi_anchors(&value)
        } else {
            anchor_dialect
        };
        documents.push(Document {
            name: Some(name),
            value,
            anchor_dialect,
        });
    }
    let anchors = collect_anchors(&documents)?;
    let mut plan = Plan {
        documents: &documents,
        names: &names,
        anchors: &anchors,
        active: HashSet::new(),
        complete: HashMap::new(),
        used: HashSet::new(),
        substitutions: HashMap::new(),
        budget: MAX_NODES,
        replacement_bytes: 0,
    };
    plan.visit(0, &documents[0].value, Mode::Structure, 0, 0)?;
    let mut root = rewritten(&documents[0].value, &plan.substitutions, &HashSet::new());
    if !plan.used.is_empty() {
        let assets = documents
            .iter()
            .enumerate()
            .filter(|(index, _)| plan.used.contains(index))
            .map(|(index, document)| {
                (
                    document
                        .name
                        .as_ref()
                        .expect("asset has a filename")
                        .clone(),
                    rewritten(
                        &document.value,
                        &plan.substitutions,
                        &anchors[index].declarations,
                    ),
                )
            })
            .collect();
        root.as_object_mut()
            .expect("validated OpenAPI object")
            .insert(EXTENSION.into(), Value::Object(assets));
    }
    let result = serde_json::to_string(&root).map_err(|_| "Could not serialize OpenAPI bundle")?;
    if result.len() > MAX_OUTPUT {
        return Err("Bundled OpenAPI document exceeds 16 MiB".into());
    }
    Ok(result)
}

struct Document {
    name: Option<String>,
    value: Value,
    anchor_dialect: bool,
}

fn openapi_anchors(value: &Value) -> bool {
    value["openapi"]
        .as_str()
        .is_some_and(|version| version.starts_with("3.1.") || version.starts_with("3.2."))
}

impl Document {
    fn label(&self) -> &str {
        self.name.as_deref().unwrap_or("primary document")
    }

    fn mode(&self) -> Mode {
        if self.value.get("openapi").is_some() || self.value.get("swagger").is_some() {
            Mode::Structure
        } else {
            Mode::Schema
        }
    }
}

fn document_text(text: &str) -> &str {
    text.trim_start()
        .trim_start_matches('\u{feff}')
        .trim_start()
}

fn parse_json(source: &str, budget: &mut ParseBudget) -> Result<Value, String> {
    let mut input = serde_json::Deserializer::from_str(source);
    let value = BoundedValue { budget, depth: 0 }
        .deserialize(&mut input)
        .and_then(|value| input.end().map(|_| value));
    value.map_err(|error| {
        format!(
            "Invalid OpenAPI JSON at line {}, column {}: {}",
            error.line(),
            error.column(),
            short(&error.to_string())
        )
    })
}

fn parse_yaml(source: &str, budget: &mut ParseBudget) -> Result<Value, String> {
    BoundedValue { budget, depth: 0 }
        .deserialize(serde_yaml_ng::Deserializer::from_str(source))
        .map_err(|error| {
            let at = error.location().map_or_else(String::new, |p| {
                format!(" at line {}, column {}", p.line(), p.column())
            });
            format!("Invalid OpenAPI YAML{at}: {}", short(&error.to_string()))
        })
}

fn short(value: &str) -> String {
    value.chars().take(240).collect()
}

struct ParseBudget {
    nodes: usize,
    text_bytes: usize,
    strict_keys: bool,
}

impl Default for ParseBudget {
    fn default() -> Self {
        Self {
            nodes: MAX_NODES,
            text_bytes: MAX_OUTPUT,
            strict_keys: false,
        }
    }
}

impl ParseBudget {
    fn strict() -> Self {
        Self {
            strict_keys: true,
            ..Self::default()
        }
    }

    fn charge_text<E: de::Error>(&mut self, text: &str) -> Result<(), E> {
        self.text_bytes = self
            .text_bytes
            .checked_sub(text.len())
            .ok_or_else(|| E::custom("Expanded OpenAPI asset text exceeds 16 MiB"))?;
        Ok(())
    }
}

struct BoundedValue<'a> {
    budget: &'a mut ParseBudget,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for BoundedValue<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Value, D::Error> {
        if self.depth > MAX_DEPTH {
            return Err(de::Error::custom("OpenAPI asset nesting exceeds its limit"));
        }
        self.budget.nodes = self
            .budget
            .nodes
            .checked_sub(1)
            .ok_or_else(|| de::Error::custom("OpenAPI bundle exceeds 200,000 nodes"))?;
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for BoundedValue<'_> {
    type Value = Value;

    fn expecting(&self, format: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        format.write_str("a JSON-compatible OpenAPI value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("Expected a finite OpenAPI number"))
    }
    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        self.budget.charge_text(value)?;
        Ok(value.into())
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(value) = access.next_element_seed(BoundedValue {
            budget: self.budget,
            depth: self.depth + 1,
        })? {
            items.push(value);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
        let mut object = serde_json::Map::new();
        loop {
            let key = if self.budget.strict_keys {
                let Some(key) = access.next_key_seed(BoundedValue {
                    budget: self.budget,
                    depth: self.depth + 1,
                })?
                else {
                    break;
                };
                let Value::String(key) = key else {
                    return Err(de::Error::custom("OpenAPI object keys must be strings"));
                };
                key
            } else {
                let Some(key) = access.next_key::<String>()? else {
                    break;
                };
                self.budget.charge_text(&key)?;
                key
            };
            if object.contains_key(&key) {
                return Err(de::Error::custom(
                    "Duplicate key in selected OpenAPI document",
                ));
            }
            let value = access.next_value_seed(BoundedValue {
                budget: self.budget,
                depth: self.depth + 1,
            })?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

enum Format {
    Json,
    Yaml,
}

fn validate_name(name: &str) -> Result<Format, String> {
    if name.len() > 255
        || name.trim() != name
        || name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '?' | '*' | '|' | '<' | '>' | '"'
                )
        })
    {
        return Err("Select plain OpenAPI JSON or YAML filenames without directories".into());
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case("json") => {
            Ok(Format::Json)
        }
        Some((stem, ext))
            if !stem.is_empty()
                && (ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")) =>
        {
            Ok(Format::Yaml)
        }
        _ => Err("Selected OpenAPI files must use .json, .yaml or .yml".into()),
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Mode {
    Structure,
    Schema,
    Named,
    NamedSchemas,
    Examples,
    Example,
}

fn child_mode(mode: Mode, key: &str, value: &Value) -> Option<Mode> {
    Some(match mode {
        Mode::Named => Mode::Structure,
        Mode::NamedSchemas => Mode::Schema,
        Mode::Examples => Mode::Example,
        Mode::Example
            if matches!(
                key,
                "value" | "dataValue" | "serializedValue" | "externalValue"
            ) =>
        {
            return None;
        }
        _ => match key {
            "$ref" | "$anchor" | "example" | "const" | "default" | "enum" => return None,
            key if key.starts_with("x-") => return None,
            "examples" if value.is_array() => return None,
            "examples" => Mode::Examples,
            "schemas" | "properties" | "patternProperties" | "$defs" | "definitions"
            | "dependentSchemas" => Mode::NamedSchemas,
            "paths" | "pathItems" | "callbacks" | "headers" | "links" | "responses"
            | "requestBodies" | "securitySchemes" | "variables" | "encoding" => Mode::Named,
            "parameters" if value.is_object() => Mode::Named,
            "schema" => Mode::Schema,
            "items" if mode == Mode::Structure => Mode::Schema,
            "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "propertyNames"
            | "items"
            | "prefixItems"
            | "contains"
            | "contentSchema"
            | "not"
            | "if"
            | "then"
            | "else"
            | "allOf"
            | "anyOf"
            | "oneOf"
                if mode == Mode::Schema =>
            {
                Mode::Schema
            }
            _ => Mode::Structure,
        },
    })
}

#[derive(Default)]
struct Anchors<'a> {
    pointers: HashMap<&'a str, String>,
    declarations: HashSet<*const Value>,
}

fn collect_anchors(documents: &[Document]) -> Result<Vec<Anchors<'_>>, String> {
    let mut remaining = MAX_ANCHORS;
    let mut result = Vec::with_capacity(documents.len());
    for document in documents {
        let mut anchors = Anchors::default();
        index_anchors(
            &document.value,
            document.mode(),
            &mut String::new(),
            document.anchor_dialect,
            &mut anchors,
            &mut remaining,
        )
        .map_err(|error| format!("{}: {error}", document.label()))?;
        result.push(anchors);
    }
    Ok(result)
}

fn index_anchors<'a>(
    value: &'a Value,
    mode: Mode,
    pointer: &mut String,
    enabled: bool,
    anchors: &mut Anchors<'a>,
    remaining: &mut usize,
) -> Result<(), String> {
    match value {
        Value::Object(object) => {
            if mode == Mode::Schema {
                check_dynamic_keywords(object)?;
                if object.contains_key("$id") {
                    return Ok(());
                }
                if enabled && let Some(anchor) = object.get("$anchor") {
                    let name = anchor
                        .as_str()
                        .filter(|name| valid_anchor(name))
                        .ok_or("Invalid OpenAPI schema anchor name")?;
                    if pointer.len() > 4096 {
                        return Err("OpenAPI schema anchor pointer exceeds 4096 bytes".into());
                    }
                    *remaining = remaining
                        .checked_sub(1)
                        .ok_or("OpenAPI bundle exceeds 4096 schema anchors")?;
                    if anchors.pointers.insert(name, pointer.clone()).is_some() {
                        return Err(format!("Duplicate OpenAPI schema anchor {name:?}"));
                    }
                    anchors.declarations.insert(value);
                }
            }
            for (key, child) in object {
                if let Some(next) = child_mode(mode, key, child) {
                    let start = pointer.len();
                    pointer.push('/');
                    push_pointer_token(pointer, key);
                    index_anchors(child, next, pointer, enabled, anchors, remaining)?;
                    pointer.truncate(start);
                }
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                let start = pointer.len();
                pointer.push('/');
                pointer.push_str(&index.to_string());
                index_anchors(child, mode, pointer, enabled, anchors, remaining)?;
                pointer.truncate(start);
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_dynamic_keywords(object: &serde_json::Map<String, Value>) -> Result<(), String> {
    if let Some(keyword) = [
        "$dynamicAnchor",
        "$recursiveAnchor",
        "$dynamicRef",
        "$recursiveRef",
    ]
    .into_iter()
    .find(|keyword| object.contains_key(*keyword))
    {
        return Err(format!(
            "Unsupported OpenAPI dynamic schema keyword {keyword}"
        ));
    }
    Ok(())
}

fn valid_anchor(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() < 4096
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn push_pointer_token(pointer: &mut String, token: &str) {
    for ch in token.chars() {
        match ch {
            '~' => pointer.push_str("~0"),
            '/' => pointer.push_str("~1"),
            _ => pointer.push(ch),
        }
    }
}

struct Plan<'a> {
    documents: &'a [Document],
    names: &'a HashMap<String, usize>,
    anchors: &'a [Anchors<'a>],
    active: HashSet<(*const Value, Mode)>,
    complete: HashMap<(*const Value, Mode), (usize, usize)>,
    used: HashSet<usize>,
    substitutions: HashMap<*const Value, String>,
    budget: usize,
    replacement_bytes: usize,
}

impl<'a> Plan<'a> {
    fn visit(
        &mut self,
        document: usize,
        value: &'a Value,
        mode: Mode,
        depth: usize,
        references: usize,
    ) -> Result<(usize, usize), String> {
        let name = self.documents[document].label();
        if depth > MAX_DEPTH || references > MAX_REFERENCE_DEPTH {
            return Err(format!(
                "{name}: OpenAPI asset or reference nesting exceeds its limit"
            ));
        }
        let identity = (value as *const Value, mode);
        if let Some(&(span, hops)) = self.complete.get(&identity) {
            if depth + span > MAX_DEPTH || references + hops > MAX_REFERENCE_DEPTH {
                return Err(format!(
                    "{name}: OpenAPI asset or reference nesting exceeds its limit"
                ));
            }
            return Ok((span, hops));
        }
        if !self.active.insert(identity) {
            return Err(format!(
                "{name}: cyclic OpenAPI reference in selected documents"
            ));
        }
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or("OpenAPI bundle exceeds 200,000 nodes")?;
        let mut span = 0;
        let mut hops = 0;
        match value {
            Value::Object(object) => {
                if matches!(mode, Mode::Structure | Mode::Schema | Mode::Example) {
                    check_dynamic_keywords(object).map_err(|error| format!("{name}: {error}"))?;
                    if object.contains_key("$id") {
                        return Err(format!(
                            "{name}: OpenAPI bundle cannot preserve schema base identifiers"
                        ));
                    }
                    if let Some(reference) = object.get("$ref") {
                        let source = reference
                            .as_str()
                            .ok_or("OpenAPI reference must be a string")?;
                        let (target_document, pointer, target, anchored) = self
                            .resolve(document, source, mode)
                            .map_err(|error| format!("{name}: {error}"))?;
                        let replacement = if target_document != 0 {
                            self.used.insert(target_document);
                            let asset_name = self.documents[target_document]
                                .name
                                .as_deref()
                                .expect("referenced asset has a filename");
                            let mut prefix = String::new();
                            push_pointer_token(&mut prefix, asset_name);
                            Some(format!(
                                "#/{EXTENSION}/{}{}",
                                escape_fragment(&prefix),
                                escape_fragment(&pointer)
                            ))
                        } else if anchored {
                            Some(format!("#{}", escape_fragment(&pointer)))
                        } else {
                            None
                        };
                        if let Some(replacement) = replacement {
                            if !self
                                .substitutions
                                .contains_key(&(reference as *const Value))
                            {
                                self.replacement_bytes += replacement.len();
                            }
                            if self.replacement_bytes > MAX_OUTPUT {
                                return Err("Bundled OpenAPI references exceed 16 MiB".into());
                            }
                            self.substitutions.insert(reference, replacement);
                        }
                        let (child_span, child_hops) =
                            self.visit(target_document, target, mode, depth + 1, references + 1)?;
                        span = child_span + 1;
                        hops = child_hops + 1;
                    }
                }
                for (key, child) in object {
                    let Some(next) = child_mode(mode, key, child) else {
                        continue;
                    };
                    let (child_span, child_hops) =
                        self.visit(document, child, next, depth + 1, references)?;
                    span = span.max(child_span + 1);
                    hops = hops.max(child_hops);
                }
            }
            Value::Array(items) => {
                for child in items {
                    let (child_span, child_hops) =
                        self.visit(document, child, mode, depth + 1, references)?;
                    span = span.max(child_span + 1);
                    hops = hops.max(child_hops);
                }
            }
            _ => {}
        }
        self.active.remove(&identity);
        self.complete.insert(identity, (span, hops));
        Ok((span, hops))
    }

    fn resolve(
        &self,
        current: usize,
        source: &str,
        mode: Mode,
    ) -> Result<(usize, String, &'a Value, bool), String> {
        if source.is_empty() || source.len() > 4096 {
            return Err("Invalid OpenAPI reference length".into());
        }
        let (file, fragment) = source.split_once('#').unwrap_or((source, ""));
        let target = if file.is_empty() {
            current
        } else {
            let file = decode(file.strip_prefix("./").unwrap_or(file))?;
            validate_name(&file)?;
            *self
                .names
                .get(&file)
                .ok_or_else(|| format!("OpenAPI reference names unselected asset {file:?}"))?
        };
        if fragment.contains('#') {
            return Err("OpenAPI reference contains an invalid fragment".into());
        }
        let decoded = decode(fragment)?;
        let anchored = !decoded.is_empty() && !decoded.starts_with('/');
        let name = self.documents[target].label();
        let pointer = if anchored {
            if mode != Mode::Schema
                || !self.documents[current].anchor_dialect
                || !self.documents[target].anchor_dialect
            {
                return Err(
                    "Named OpenAPI references require an OpenAPI 3.1 or 3.2 Schema Object".into(),
                );
            }
            if !valid_anchor(&decoded) {
                return Err("Invalid OpenAPI schema anchor name in reference".into());
            }
            self.anchors[target]
                .pointers
                .get(decoded.as_str())
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "Unknown OpenAPI schema anchor {:?} in {name}",
                        short(&decoded)
                    )
                })?
        } else {
            decoded
        };
        if pointer
            .split('~')
            .skip(1)
            .any(|part| !part.starts_with(['0', '1']))
        {
            return Err("OpenAPI reference requires a local JSON Pointer fragment".into());
        }
        let value = self.documents[target]
            .value
            .pointer(&pointer)
            .ok_or_else(|| {
                format!(
                    "OpenAPI reference points to missing value {:?} in {name}",
                    short(&pointer)
                )
            })?;
        Ok((target, pointer, value, anchored))
    }
}

fn decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'%'
            && !bytes
                .get(index + 1..index + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
        {
            return Err("Invalid percent escape in OpenAPI reference".into());
        }
    }
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .map(|text| text.into_owned())
        .map_err(|_| "OpenAPI reference is not UTF-8".into())
}

fn escape_fragment(pointer: &str) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'~')
        .remove(b'.')
        .remove(b'-')
        .remove(b'_');
    utf8_percent_encode(pointer, ESCAPE).to_string()
}

fn rewritten(
    value: &Value,
    substitutions: &HashMap<*const Value, String>,
    declarations: &HashSet<*const Value>,
) -> Value {
    if let Some(reference) = substitutions.get(&(value as *const Value)) {
        return Value::String(reference.clone());
    }
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| rewritten(item, substitutions, declarations))
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| {
                    key.as_str() != "$anchor" || !declarations.contains(&(value as *const Value))
                })
                .map(|(key, item)| (key.clone(), rewritten(item, substitutions, declarations)))
                .collect(),
        ),
        value => value.clone(),
    }
}
