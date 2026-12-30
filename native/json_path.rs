use serde_json::Value;
use std::io::Write;

const MAX_SELECTOR: usize = 8192;
const MAX_DEPTH: usize = 128;
const MAX_VISITS: usize = 100_000;
const MAX_OUTPUT: usize = 1024 * 1024;

enum Selector {
    Key(String),
    Index(i64),
    Wildcard,
}

struct Step {
    recursive: bool,
    selector: Selector,
}

pub fn validate(selector: &str) -> Result<(), String> {
    parse(selector).map(|_| ())
}

fn parse(source: &str) -> Result<Vec<Step>, String> {
    if source.len() > MAX_SELECTOR {
        return Err("JSONPath selector exceeds 8192 bytes".into());
    }
    let source = source.trim();
    let bytes = source.as_bytes();
    if bytes.first() != Some(&b'$') {
        return Err("Start JSONPath with $".into());
    }
    let mut cursor = 1;
    let mut steps = Vec::new();
    while cursor < bytes.len() {
        if steps.len() >= MAX_DEPTH {
            return Err("JSONPath selector exceeds 128 steps".into());
        }
        let mut recursive = false;
        let bracket = match bytes[cursor] {
            b'.' => {
                cursor += 1;
                if bytes.get(cursor) == Some(&b'.') {
                    recursive = true;
                    cursor += 1;
                }
                recursive && bytes.get(cursor) == Some(&b'[')
            }
            b'[' => true,
            _ => return Err("Expected a JSONPath property, bracket or recursive descent".into()),
        };
        let selector = if bracket {
            cursor += 1;
            while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                cursor += 1;
            }
            let selector = match bytes.get(cursor) {
                Some(b'\'' | b'"') => {
                    let quote = bytes[cursor];
                    let start = cursor;
                    cursor += 1;
                    let mut escaped = false;
                    while cursor < bytes.len() {
                        let byte = bytes[cursor];
                        cursor += 1;
                        if escaped {
                            escaped = false;
                        } else if byte == b'\\' {
                            escaped = true;
                        } else if byte == quote {
                            break;
                        }
                    }
                    if cursor == start + 1 || bytes.get(cursor - 1) != Some(&quote) || escaped {
                        return Err("Unclosed JSONPath property string".into());
                    }
                    let literal = &source[start..cursor];
                    let encoded = if quote == b'"' {
                        literal.to_owned()
                    } else {
                        let mut converted = String::from("\"");
                        let mut chars = literal[1..literal.len() - 1].chars();
                        while let Some(character) = chars.next() {
                            match character {
                                '\\' => {
                                    let next =
                                        chars.next().ok_or("Invalid JSONPath string escape")?;
                                    if next != '\'' {
                                        converted.push('\\');
                                    }
                                    converted.push(next);
                                }
                                '"' => converted.push_str("\\\""),
                                other => converted.push(other),
                            }
                        }
                        converted.push('"');
                        converted
                    };
                    Selector::Key(
                        serde_json::from_str(&encoded)
                            .map_err(|_| "Invalid JSONPath property string")?,
                    )
                }
                Some(b'*') => {
                    cursor += 1;
                    Selector::Wildcard
                }
                _ => {
                    let start = cursor;
                    if bytes.get(cursor) == Some(&b'-') {
                        cursor += 1;
                    }
                    let digits = cursor;
                    while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
                        cursor += 1;
                    }
                    if cursor == digits {
                        return Err(
                            "JSONPath brackets support quoted properties, indexes or *".into()
                        );
                    }
                    Selector::Index(
                        source[start..cursor]
                            .parse()
                            .map_err(|_| "JSONPath index is out of range")?,
                    )
                }
            };
            while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
                cursor += 1;
            }
            if bytes.get(cursor) != Some(&b']') {
                return Err("Expected a closing JSONPath bracket; filters, unions and slices are unsupported".into());
            }
            cursor += 1;
            selector
        } else {
            let start = cursor;
            while cursor < bytes.len() && !matches!(bytes[cursor], b'.' | b'[') {
                cursor += 1;
            }
            let name = &source[start..cursor];
            if name == "*" {
                Selector::Wildcard
            } else if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            {
                Selector::Key(name.into())
            } else {
                return Err(
                    "Invalid JSONPath dot property; quote unusual names in brackets".into(),
                );
            }
        };
        steps.push(Step {
            recursive,
            selector,
        });
    }
    Ok(steps)
}

fn visit(visits: &mut usize) -> Result<(), String> {
    *visits += 1;
    if *visits > MAX_VISITS {
        return Err("JSONPath traversal exceeds 100000 values".into());
    }
    Ok(())
}

fn children<'a>(value: &'a Value) -> Box<dyn DoubleEndedIterator<Item = &'a Value> + 'a> {
    match value {
        Value::Array(values) => Box::new(values.iter()),
        Value::Object(values) => Box::new(values.values()),
        _ => Box::new(std::iter::empty()),
    }
}

fn apply<'a>(
    value: &'a Value,
    selector: &Selector,
    found: &mut Vec<&'a Value>,
    visits: &mut usize,
) -> Result<(), String> {
    match selector {
        Selector::Key(key) => {
            let result = match value {
                Value::Object(object) => object.get(key),
                Value::Array(array)
                    if key.bytes().all(|b| b.is_ascii_digit()) && !key.is_empty() =>
                {
                    key.parse::<usize>().ok().and_then(|index| array.get(index))
                }
                _ => None,
            };
            if let Some(value) = result {
                visit(visits)?;
                found.push(value);
            }
        }
        Selector::Index(index) => {
            if let Some(array) = value.as_array() {
                let index = if *index < 0 {
                    usize::try_from(index.unsigned_abs())
                        .ok()
                        .and_then(|back| array.len().checked_sub(back))
                } else {
                    usize::try_from(*index).ok()
                };
                if let Some(value) = index.and_then(|index| array.get(index)) {
                    visit(visits)?;
                    found.push(value);
                }
            }
        }
        Selector::Wildcard => {
            for value in children(value) {
                visit(visits)?;
                found.push(value);
            }
        }
    }
    Ok(())
}

pub fn select(document: &Value, selector: &str) -> Result<String, String> {
    evaluate(document, selector, false)
}

pub fn first(document: &Value, selector: &str) -> Result<String, String> {
    evaluate(document, selector, true)
}

fn evaluate(document: &Value, selector: &str, first: bool) -> Result<String, String> {
    let steps = parse(selector)?;
    let mut visits = 0;
    let mut found = vec![document];
    for step in steps {
        let mut next = Vec::new();
        for value in found {
            if step.recursive {
                let mut pending = vec![(value, 0)];
                while let Some((value, depth)) = pending.pop() {
                    visit(&mut visits)?;
                    if depth > MAX_DEPTH {
                        return Err("JSONPath document nesting exceeds 128 levels".into());
                    }
                    apply(value, &step.selector, &mut next, &mut visits)?;
                    for child in children(value).rev() {
                        visit(&mut visits)?;
                        pending.push((child, depth + 1));
                    }
                }
            } else {
                visit(&mut visits)?;
                apply(value, &step.selector, &mut next, &mut visits)?;
            }
        }
        found = next;
    }
    if first {
        found.truncate(1);
    }
    if found.is_empty() {
        return Err("JSONPath returned no result".into());
    }
    if let [Value::String(value)] = found.as_slice() {
        if value.len() > MAX_OUTPUT {
            return Err("JSONPath output exceeds 1 MiB".into());
        }
        return Ok(value.clone());
    }
    for value in &found {
        let mut pending = vec![(*value, 0)];
        while let Some((value, depth)) = pending.pop() {
            visit(&mut visits)?;
            if depth > MAX_DEPTH {
                return Err("JSONPath document nesting exceeds 128 levels".into());
            }
            for child in children(value) {
                visit(&mut visits)?;
                pending.push((child, depth + 1));
            }
        }
    }
    struct Output(Vec<u8>);
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0.len() + bytes.len() > MAX_OUTPUT {
                return Err(std::io::Error::other("JSONPath output exceeds 1 MiB"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output(Vec::new());
    let result = if found.len() == 1 {
        serde_json::to_writer(&mut output, found[0])
    } else {
        serde_json::to_writer(&mut output, &found)
    };
    result.map_err(|_| "JSONPath output exceeds 1 MiB")?;
    String::from_utf8(output.0).map_err(|_| "Could not encode JSONPath output".into())
}
