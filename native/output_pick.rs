use crate::templates::json_path;
use std::{collections::HashSet, fmt::Write};

#[derive(Clone, Debug)]
pub(super) struct Pick {
    pub path: String,
    pub name: String,
    pub value: String,
}

pub(super) fn pick(text: &str, byte: usize, headers: bool) -> Result<Pick, String> {
    if text.len() > 2 * 1024 * 1024 {
        return Err("Output selection requires a response up to 2 MiB".into());
    }
    if byte >= text.len() {
        return Err("Select a JSON value or response header".into());
    }
    let (path, name, value) = if headers {
        pick_header(text, byte)?
    } else {
        let document = serde_json::from_str(text).map_err(|_| "Expected a JSON response")?;
        let mut cursor = Cursor {
            text,
            position: 0,
            byte,
        };
        let parts = cursor.value()?.ok_or("Select a JSON key or value")?;
        let name = parts.iter().find_map(|part| match part {
            Part::Key(key) => Some(key.as_str()),
            Part::Index(_) => None,
        });
        let mut path = String::from("$");
        for part in parts.iter().rev() {
            match part {
                Part::Key(key)
                    if !key.is_empty()
                        && key
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '_' || c == '-') =>
                {
                    path.push('.');
                    path.push_str(key);
                }
                Part::Key(key) => {
                    path.push('[');
                    path.push_str(&serde_json::to_string(key).map_err(|error| error.to_string())?);
                    path.push(']');
                }
                Part::Index(index) => write!(path, "[{index}]").unwrap(),
            }
        }
        let value = json_path::first(&document, &path)?;
        (path, output_name(name.unwrap_or_default()), value)
    };
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err("Expected a nonempty single-line output".into());
    }
    if value.len() > 64 * 1024 {
        return Err("Output exceeds 64 KiB".into());
    }
    Ok(Pick { path, name, value })
}

fn output_name(source: &str) -> String {
    let mut name: String = source
        .chars()
        .take(128)
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if name.trim_matches('_').is_empty() {
        return "output".into();
    }
    if name.as_bytes()[0].is_ascii_digit() {
        name.truncate(127);
        name.insert(0, '_');
    }
    name
}

fn pick_header(text: &str, byte: usize) -> Result<(String, String, String), String> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let end = offset + line.len();
        if byte < end {
            let line = line.trim_end_matches(['\r', '\n']);
            if byte >= offset + line.len() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or("Select a response header")?;
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| "Invalid response header name")?;
            let name = name.as_str();
            if text
                .lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                .nth(1)
                .is_some()
            {
                return Err("This response header occurs more than once".into());
            }
            return Ok((
                format!("header:{name}"),
                output_name(name),
                value.trim().into(),
            ));
        }
        offset = end;
    }
    Err("Select a response header".into())
}

enum Part {
    Key(String),
    Index(usize),
}

// Serde validates syntax and bounds nesting before the byte scan recovers source positions.
struct Cursor<'a> {
    text: &'a str,
    position: usize,
    byte: usize,
}

impl<'a> Cursor<'a> {
    fn next(&self) -> Option<u8> {
        self.text.as_bytes().get(self.position).copied()
    }

    fn whitespace(&mut self) {
        while self.next().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.position += 1;
        }
    }

    fn string(&mut self) -> &'a str {
        let start = self.position;
        self.position += 1;
        while let Some(byte) = self.next() {
            self.position += 1;
            match byte {
                b'\\' => self.position += 1,
                b'"' => break,
                _ => {}
            }
        }
        &self.text[start..self.position]
    }

    fn value(&mut self) -> Result<Option<Vec<Part>>, String> {
        self.whitespace();
        let start = self.position;
        let object = self.next() == Some(b'{');
        let end = if object { b'}' } else { b']' };
        if self.next() != Some(b'[') && !object {
            if self.next() == Some(b'"') {
                self.string();
            } else {
                while self.next().is_some_and(|byte| {
                    !byte.is_ascii_whitespace() && !matches!(byte, b',' | b']' | b'}')
                }) {
                    self.position += 1;
                }
            }
            return Ok((start..self.position).contains(&self.byte).then(Vec::new));
        }

        self.position += 1;
        self.whitespace();
        let track_keys = object && start < self.byte;
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        let mut selected = None;
        let mut index = 0;
        while self.next() != Some(end) {
            let key_start = self.position;
            let key = if object {
                let raw = self.string();
                self.whitespace();
                self.position += 1;
                self.whitespace();
                if track_keys {
                    let key: String =
                        serde_json::from_str(raw).map_err(|error| error.to_string())?;
                    if !seen.insert(key.clone()) {
                        duplicates.insert(key.clone());
                    }
                    Some(key)
                } else {
                    None
                }
            } else {
                None
            };
            let on_key = object && (key_start..self.position).contains(&self.byte);
            let child = self.value()?;
            if let Some(mut child) = child.or_else(|| on_key.then(Vec::new)) {
                child.push(key.map_or(Part::Index(index), Part::Key));
                selected = Some(child);
            }
            self.whitespace();
            if self.next() == Some(b',') {
                self.position += 1;
                self.whitespace();
            }
            index += 1;
        }
        if let Some(Part::Key(key)) = selected.as_ref().and_then(|parts| parts.last())
            && duplicates.contains(key)
        {
            return Err("This JSON property occurs more than once".into());
        }
        let on_container = self.byte == start || self.byte == self.position;
        self.position += 1;
        Ok(selected.or_else(|| on_container.then(Vec::new)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_clicked_json_occurrence() {
        let text = r#"{"first":"same","groups":[[{"a\".b":"same"}]]}"#;
        let key = text.find(r#""a\".b""#).unwrap();
        let value = text.rfind("same").unwrap();
        for offset in [key, value] {
            let selected = pick(text, offset, false).unwrap();
            assert_eq!(selected.path, r#"$.groups[0][0]["a\".b"]"#);
            assert_eq!(selected.value, "same");
        }
        let selected = pick(text, text.find("[[").unwrap(), false).unwrap();
        assert_eq!(selected.path, "$.groups");
        assert_eq!(selected.value, r#"[[{"a\".b":"same"}]]"#);
    }

    #[test]
    fn picks_pretty_json_and_rejects_duplicate_properties() {
        let text = "{\n  \"items\": [\n    null,\n    24\n  ]\n}";
        let selected = pick(text, text.find("24").unwrap(), false).unwrap();
        assert_eq!(selected.path, "$.items[1]");
        assert_eq!(selected.value, "24");
        let duplicate = r#"{"a":1,"\u0061":2,"b":3}"#;
        assert!(pick(duplicate, duplicate.find('1').unwrap(), false).is_err());
        assert!(pick(duplicate, duplicate.rfind('3').unwrap(), false).is_ok());
    }

    #[test]
    fn picks_the_clicked_header_and_rejects_case_insensitive_duplicates() {
        let text = "x-first: same\r\nX-Trace: same\r\n";
        let selected = pick(text, text.rfind("same").unwrap(), true).unwrap();
        assert_eq!(selected.path, "header:x-trace");
        assert_eq!(selected.name, "x_trace");
        assert_eq!(selected.value, "same");
        assert!(pick("X-Trace: first\nx-trace: second", 0, true).is_err());
    }
}
