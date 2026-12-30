use std::collections::HashSet;

use graphql_parser::query::{self as ast, Definition, Directive, OperationDefinition};

const NESTING_LIMIT: usize = 50;
type Token = (usize, usize);
type VariableDirectives = Vec<(usize, Vec<Directive<'static, String>>)>;

pub(super) fn separate(query: &str) -> Result<(String, VariableDirectives), String> {
    if query.len() > super::INPUT_LIMIT {
        return Err("GraphQL document must fit within 1 MiB".into());
    }
    let mut tokens = Tokens { query, offset: 0 };
    let mut masked = query.as_bytes().to_vec();
    let mut stack = Vec::new();
    let mut variable_list = false;
    let mut variable_count = 0;
    let mut directives = Vec::new();
    let mut current = tokens.next()?;
    while let Some((start, end)) = current {
        let text = &query[start..end];
        let next = tokens.next()?;
        if stack.is_empty() && text == "(" {
            variable_list = next.is_some_and(|(a, b)| &query[a..b] == "$");
        }
        if variable_list && stack.as_slice() == [b')'] {
            if text == "$" {
                variable_count += 1;
            } else if text == "@" {
                let (after, parsed) =
                    directive_group(&mut tokens, &mut masked, (start, end), next)?;
                if !after.is_some_and(|(a, b)| matches!(&query[a..b], "$" | ")")) {
                    return Err(
                        "GraphQL variable directives must follow the variable type and default"
                            .into(),
                    );
                }
                directives.push((variable_count - 1, parsed));
                current = after;
                continue;
            }
        }
        delimiter(&mut stack, text)?;
        if stack.is_empty() {
            variable_list = false;
        }
        current = next;
    }
    let masked =
        String::from_utf8(masked).map_err(|_| "Invalid GraphQL variable directive mask")?;
    Ok((masked, directives))
}

fn directive_group(
    tokens: &mut Tokens<'_>,
    masked: &mut [u8],
    first: Token,
    mut next: Option<Token>,
) -> Result<(Option<Token>, Vec<Directive<'static, String>>), String> {
    let query = tokens.query;
    let mut marker = first;
    let mut end;
    loop {
        let Some((a, b)) = next else {
            return Err("GraphQL variable directive requires a name".into());
        };
        let name = &query[a..b];
        if !name
            .as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        {
            return Err("GraphQL variable directive requires a name".into());
        }
        mask(masked, query, marker);
        mask(masked, query, (a, b));
        end = b;
        next = tokens.next()?;
        if let Some((a, b)) = next.filter(|&(a, b)| &query[a..b] == "(") {
            mask(masked, query, (a, b));
            let mut stack = vec![b')'];
            let mut object_keys = Vec::<HashSet<&str>>::new();
            let mut previous = "(";
            while !stack.is_empty() {
                let (a, b) = tokens
                    .next()?
                    .ok_or("Unclosed GraphQL variable directive arguments")?;
                let text = &query[a..b];
                if text == "$" {
                    return Err("GraphQL variable directive arguments must be constant".into());
                }
                if text == ":"
                    && stack.last() == Some(&b'}')
                    && let Some(keys) = object_keys.last_mut()
                    && !keys.insert(previous)
                {
                    return Err(format!(
                        "GraphQL variable directive repeats input object field {previous}"
                    ));
                }
                delimiter(&mut stack, text)?;
                if stack.len() >= NESTING_LIMIT {
                    return Err("GraphQL variable directive nesting limit exceeded".into());
                }
                match text {
                    "{" => object_keys.push(HashSet::new()),
                    "}" => {
                        object_keys.pop();
                    }
                    _ => {}
                }
                previous = text;
                mask(masked, query, (a, b));
                end = b;
            }
            next = tokens.next()?;
        }
        let Some(at) = next.filter(|&(a, b)| &query[a..b] == "@") else {
            break;
        };
        marker = at;
        next = tokens.next()?;
    }

    let synthetic = format!("query X {}\n{{ x }}", &query[first.0..end]);
    let mut document = ast::parse_query::<String>(&synthetic)
        .map_err(|_| "Invalid GraphQL variable directive arguments")?
        .into_static();
    let [Definition::Operation(OperationDefinition::Query(operation))] =
        document.definitions.as_mut_slice()
    else {
        return Err("Invalid GraphQL variable directive group".into());
    };
    if operation.name.as_deref() != Some("X")
        || !operation.variable_definitions.is_empty()
        || operation.directives.is_empty()
        || !matches!(operation.selection_set.items.as_slice(), [ast::Selection::Field(field)]
            if field.name == "x" && field.alias.is_none() && field.arguments.is_empty()
                && field.directives.is_empty() && field.selection_set.items.is_empty())
    {
        return Err("Invalid GraphQL variable directive group".into());
    }
    Ok((next, std::mem::take(&mut operation.directives)))
}

fn mask(output: &mut [u8], query: &str, (start, end): Token) {
    for (offset, ch) in query[start..end].char_indices() {
        let pos = start + offset;
        if ch != '\n' {
            output[pos] = b' ';
            // The parser ignores CR outside tokens, preserving both byte width and columns.
            output[pos + 1..pos + ch.len_utf8()].fill(b'\r');
        }
    }
}

fn delimiter(stack: &mut Vec<u8>, text: &str) -> Result<(), String> {
    let close = match text {
        "(" => b')',
        "[" => b']',
        "{" => b'}',
        ")" | "]" | "}" => {
            if stack.pop() != Some(text.as_bytes()[0]) {
                return Err("Mismatched GraphQL delimiters".into());
            }
            return Ok(());
        }
        _ => return Ok(()),
    };
    if stack.len() == NESTING_LIMIT {
        return Err("GraphQL document nesting limit exceeded".into());
    }
    stack.push(close);
    Ok(())
}

struct Tokens<'a> {
    query: &'a str,
    offset: usize,
}

impl Tokens<'_> {
    fn next(&mut self) -> Result<Option<Token>, String> {
        let bytes = self.query.as_bytes();
        loop {
            let Some(&byte) = bytes.get(self.offset) else {
                return Ok(None);
            };
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b',' => self.offset += 1,
                b'#' => {
                    self.offset += bytes[self.offset..]
                        .iter()
                        .position(|c| matches!(c, b'\r' | b'\n'))
                        .unwrap_or(bytes.len() - self.offset);
                }
                _ if bytes[self.offset..].starts_with("\u{feff}".as_bytes()) => self.offset += 3,
                _ => break,
            }
        }
        let start = self.offset;
        let tail = &self.query[start..];
        if let Some(body) = tail.strip_prefix("\"\"\"") {
            let (end, _) = body
                .match_indices("\"\"\"")
                .find(|(index, _)| !body[..*index].ends_with('\\'))
                .ok_or("Unclosed GraphQL block string")?;
            self.offset += end + 6;
        } else if let Some(body) = tail.strip_prefix('"') {
            let end = string_end(body).ok_or("Unclosed GraphQL string")?;
            self.offset += end + 2;
        } else {
            let first = tail.chars().next().expect("nonempty token");
            self.offset += if first.is_ascii_alphabetic() || first == '_' {
                tail.bytes()
                    .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                    .count()
            } else {
                first.len_utf8()
            };
        }
        Ok(Some((start, self.offset)))
    }
}

fn string_end(body: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, byte) in body.bytes().enumerate() {
        match byte {
            b'\n' => return None,
            b'"' if !escaped => return Some(index),
            _ => escaped = !escaped && byte == b'\\',
        }
    }
    None
}
