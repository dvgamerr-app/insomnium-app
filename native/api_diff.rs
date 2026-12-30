use super::*;
use serde_yaml_ng::Value;

pub(super) const TABS: [&str; 6] = ["Overview", "Query", "Headers", "Body", "Tests", "YAML"];
const GROUPS: [&[&str]; 4] = [
    &["query", "disabled_query"],
    &["headers", "disabled_headers"],
    &["body", "disabled_form"],
    &["tests", "scripts"],
];
pub(super) const YAML: usize = TABS.len() - 1;

enum Target {
    Path(Vec<Value>),
    Group(&'static [&'static str]),
}

pub(super) struct Field {
    pub(super) tab: usize,
    pub(super) name: String,
    target: Target,
    before: Option<Value>,
    after: Option<Value>,
    previews: Option<(String, String)>,
    pub(super) theirs: Option<bool>,
}

pub(super) struct Diff {
    pub(super) before: String,
    pub(super) after: String,
    pub(super) conflict: bool,
    pub(super) fields: Vec<Field>,
    parsed: Option<Value>,
    pub(super) before_request: Option<Request>,
    pub(super) after_request: Option<Request>,
    pub(super) request: bool,
}

impl Diff {
    pub(super) fn new(
        path: &str,
        before: String,
        after: String,
        base: Option<String>,
        conflict: bool,
    ) -> Self {
        if path.eq_ignore_ascii_case("workspace.yaml") {
            return Self {
                before,
                after,
                conflict,
                fields: Vec::new(),
                parsed: None,
                before_request: None,
                after_request: None,
                request: false,
            };
        }
        fn parse(text: &str) -> Option<Value> {
            serde_yaml_ng::from_str(text)
                .ok()
                .filter(|value: &Value| value.is_mapping())
        }
        let left = parse(&before);
        let right = parse(&after);
        let common = base.as_deref().and_then(parse);
        let before_request = collection::parse_request(before.as_bytes(), "", "").ok();
        let after_request = collection::parse_request(after.as_bytes(), "", "").ok();
        let request = match (&before_request, &after_request) {
            (Some(a), Some(b)) => !conflict || a.id == b.id,
            (Some(_), None) => !conflict && after.is_empty(),
            (None, Some(_)) => !conflict && before.is_empty(),
            (None, None) => false,
        };
        let mut fields = Vec::new();
        let comparable = request
            || (before_request.is_none()
                && after_request.is_none()
                && left.is_some()
                && right.is_some());
        if comparable {
            let empty = Value::Mapping(Default::default());
            let left = left.as_ref().unwrap_or(&empty);
            let right = right.as_ref().unwrap_or(&empty);
            let known_base = common.is_some() || base.as_deref() == Some("");
            let left_map = left.as_mapping().expect("parsed mapping");
            let right_map = right.as_mapping().expect("parsed mapping");
            for key in left_map
                .keys()
                .chain(right_map.keys().filter(|key| !left_map.contains_key(*key)))
            {
                if request
                    && GROUPS
                        .iter()
                        .any(|keys| key.as_str().is_some_and(|k| keys.contains(&k)))
                {
                    continue;
                }
                compare(
                    &mut fields,
                    &mut vec![key.clone()],
                    left.get(key),
                    right.get(key),
                    common.as_ref().and_then(|value| value.get(key)),
                    known_base,
                );
            }
            if request {
                for (i, keys) in GROUPS.iter().enumerate() {
                    let a = group(left, keys);
                    let b = group(right, keys);
                    if a == b {
                        continue;
                    }
                    let parent = common
                        .as_ref()
                        .map(|value| group(value, keys))
                        .unwrap_or_else(|| group(&empty, keys));
                    let tab = i + 1;
                    let text = |request: Option<&Request>| match request {
                        Some(request) => section_text(request, tab),
                        None => Some(String::new()),
                    };
                    let previews = text(before_request.as_ref()).and_then(|a| {
                        let b = text(after_request.as_ref())?;
                        (a != b && a.len().max(b.len()) <= 256 * 1024)
                            .then(|| changed_lines(&a, &b))
                    });
                    fields.push(Field {
                        tab,
                        name: TABS[tab].to_owned(),
                        target: Target::Group(keys),
                        theirs: suggested(Some(&a), Some(&b), Some(&parent), known_base),
                        before: Some(a),
                        after: Some(b),
                        previews,
                    });
                }
            }
        }
        Self {
            before,
            after,
            conflict,
            fields,
            parsed: if comparable { left } else { None },
            before_request,
            after_request,
            request,
        }
    }

    pub(super) fn semantic(&self) -> bool {
        self.request || self.parsed.is_some()
    }

    pub(super) fn section_visible(&self, tab: usize, show_all: bool) -> bool {
        if tab == YAML {
            return show_all || self.fields.is_empty();
        }
        (self.request || tab == 0 && self.semantic())
            && (show_all || self.fields.iter().any(|field| field.tab == tab))
    }

    pub(super) fn summary(&self) -> String {
        if self.before.is_empty() {
            return if self.conflict {
                "Only the team version has this file."
            } else {
                "File added."
            }
            .into();
        }
        if self.after.is_empty() {
            return if self.conflict {
                "Only your version has this file."
            } else {
                "File deleted."
            }
            .into();
        }
        if !self.request {
            return if self.fields.is_empty() {
                "Review the YAML to see the file changes."
            } else {
                "File details changed."
            }
            .into();
        }
        let mut changes = Vec::new();
        for field in &self.fields {
            let label = match (field.tab, field.name.as_str()) {
                (1, _) => "Query parameters",
                (2, _) => "Headers",
                (3, _) => "Request body",
                (4, _) => "Tests and scripts",
                (_, "name") => "Request name",
                (_, "method") => "HTTP method",
                (_, "url") => "URL",
                _ => "Other request details",
            };
            if !changes.contains(&label) {
                changes.push(label);
            }
        }
        if changes.is_empty() {
            "The request fields match. Review the YAML for text changes.".into()
        } else {
            format!("{} changed.", changes.join(", "))
        }
    }

    pub(super) fn choose(&mut self, index: usize, theirs: bool) -> Result<(), String> {
        if !self.conflict {
            return Err("Open a conflict first".into());
        }
        self.fields
            .get_mut(index)
            .ok_or("The conflict field is no longer available")?
            .theirs = Some(theirs);
        Ok(())
    }

    pub(super) fn choose_section(&mut self, tab: usize, theirs: bool) -> Result<(), String> {
        if !self.conflict || !self.fields.iter().any(|field| field.tab == tab) {
            return Err("Open a conflicting section first".into());
        }
        for field in &mut self.fields {
            if field.tab == tab {
                field.theirs = Some(theirs);
            }
        }
        Ok(())
    }

    pub(super) fn resolution(&self) -> Result<String, String> {
        let mut merged = self
            .parsed
            .clone()
            .ok_or("Choose an entire YAML version for this file")?;
        for field in &self.fields {
            let theirs = field
                .theirs
                .ok_or("Choose a version for every conflicting field")?;
            let value = if theirs { &field.after } else { &field.before };
            match &field.target {
                Target::Group(keys) => {
                    let map = merged
                        .as_mapping_mut()
                        .ok_or("The YAML document is missing")?;
                    for key in *keys {
                        let key = Value::String((*key).to_owned());
                        if let Some(value) = value.as_ref().and_then(|group| group.get(&key)) {
                            map.insert(key, value.clone());
                        } else {
                            map.remove(&key);
                        }
                    }
                }
                Target::Path(path) => {
                    let mut cursor = &mut merged;
                    for key in &path[..path.len() - 1] {
                        cursor = cursor
                            .get_mut(key)
                            .ok_or("A parent YAML field is missing")?;
                    }
                    let map = cursor
                        .as_mapping_mut()
                        .ok_or("A parent YAML field is not a mapping")?;
                    let key = path.last().expect("nonempty field path");
                    if let Some(value) = value {
                        map.insert(key.clone(), value.clone());
                    } else {
                        map.remove(key);
                    }
                }
            }
        }
        let result = serde_yaml_ng::to_string(&merged).map_err(|e| e.to_string())?;
        if self.request {
            collection::parse_request(result.as_bytes(), "", "")?;
        }
        Ok(result)
    }
}

fn group(value: &Value, keys: &[&str]) -> Value {
    Value::Mapping(
        keys.iter()
            .filter_map(|key| Some((Value::String((*key).to_owned()), value.get(*key)?.clone())))
            .collect(),
    )
}

fn suggested(
    before: Option<&Value>,
    after: Option<&Value>,
    base: Option<&Value>,
    known_base: bool,
) -> Option<bool> {
    if known_base && before == base {
        Some(true)
    } else if known_base && after == base {
        Some(false)
    } else {
        None
    }
}

fn compare(
    fields: &mut Vec<Field>,
    path: &mut Vec<Value>,
    before: Option<&Value>,
    after: Option<&Value>,
    base: Option<&Value>,
    known_base: bool,
) {
    if before == after {
        return;
    }
    if let (Some(Value::Mapping(left)), Some(Value::Mapping(right))) = (before, after) {
        let base = base.and_then(Value::as_mapping);
        for key in left
            .keys()
            .chain(right.keys().filter(|key| !left.contains_key(*key)))
        {
            path.push(key.clone());
            compare(
                fields,
                path,
                left.get(key),
                right.get(key),
                base.and_then(|map| map.get(key)),
                known_base,
            );
            path.pop();
        }
        return;
    }
    fields.push(Field {
        tab: 0,
        name: path.iter().map(key_label).collect::<Vec<_>>().join(" › "),
        target: Target::Path(path.clone()),
        before: before.cloned(),
        after: after.cloned(),
        previews: None,
        theirs: suggested(before, after, base, known_base),
    });
}

fn key_label(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        _ => preview(Some(value)),
    }
}

fn preview(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "—".into();
    };
    match value {
        Value::String(text) => text.clone(),
        _ => serde_yaml_ng::to_string(value)
            .unwrap_or_default()
            .trim_end()
            .to_owned(),
    }
}

fn section_text(request: &Request, tab: usize) -> Option<String> {
    let rows = |kind| {
        let rows = request.rows(kind).ok()?;
        Some(
            rows.into_iter()
                .map(|(enabled, value)| {
                    if enabled {
                        value.to_owned()
                    } else {
                        format!("[disabled] {value}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    match tab {
        1 => rows(RowKind::Query),
        2 => rows(RowKind::Headers),
        3 => {
            let mode = &request.body_mode;
            let body = if request.kind == "HTTP" && crate::http::editor_mode(request) == "form" {
                rows(RowKind::Form)?
            } else if request.body.len() <= 256 * 1024
                && let Ok(json) = serde_json::from_str::<serde_json::Value>(&request.body)
                && serde_yaml_ng::from_str::<Value>(&request.body).is_ok()
            {
                // Check duplicate keys before showing a normalized view of the original text.
                serde_json::to_string_pretty(&json).ok()?
            } else {
                request.body.clone()
            };
            Some(format!("{mode}\n{body}"))
        }
        4 => {
            let mut text = request.test_script.clone();
            if !request.outputs.is_empty() {
                text.push_str(&format!("\nOutputs\n{}", request.outputs));
            }
            for script in &request.imported_scripts {
                let (name, source) = script.as_ref();
                text.push_str(&format!("\n{name}\n{source}"));
            }
            Some(text)
        }
        _ => None,
    }
}

pub(super) fn changed_lines(before: &str, after: &str) -> (String, String) {
    let left = before.split('\n').collect::<Vec<_>>();
    let right = after.split('\n').collect::<Vec<_>>();
    let start = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let tail = left[start..]
        .iter()
        .rev()
        .zip(right[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let column = |lines: &[&str], marker| {
        let changed = &lines[start..lines.len() - tail];
        let mut output = changed
            .iter()
            .take(200)
            .enumerate()
            .map(|(i, line)| format!("{marker} {:>4}  {}", start + i + 1, short(line)))
            .collect::<Vec<_>>()
            .join("\n");
        if changed.len() > 200 {
            output.push_str("\nPreview limited to 200 changed lines");
        }
        output
    };
    (column(&left, '−'), column(&right, '+'))
}

pub(super) fn short(text: &str) -> String {
    if let Some((end, _)) = text.char_indices().nth(8192) {
        format!("{}…", &text[..end])
    } else {
        text.to_owned()
    }
}

impl Field {
    pub(super) fn text(&self, theirs: bool) -> String {
        match (&self.previews, theirs) {
            (Some((before, _)), false) => before.clone(),
            (Some((_, after)), true) => after.clone(),
            (None, false) => preview(self.before.as_ref()),
            (None, true) => preview(self.after.as_ref()),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::Diff;
    use crate::{collection, model::RowKind};

    fn request(extra: &str) -> String {
        format!(
            "id: '88888888-8888-4888-8888-888888888888'\nname: Fixture\nmethod: GET\nurl: https://example.test/\n{extra}"
        )
    }

    #[test]
    fn choices_merge_independent_sections_and_keep_duplicate_rows_ordered() {
        let base = request("query: 'x=1&x=2'\nheaders: 'X-Fixture: base'\n");
        let before = request("query: 'x=3&x=4'\nheaders: 'X-Fixture: base'\n");
        let after = request(
            "query: 'x=5&x=6'\ndisabled_query:\n  - [1, 'x=off']\nheaders: 'X-Fixture: incoming'\n",
        );
        let mut diff = Diff::new("Alpha/request.yaml", before, after, Some(base), true);
        assert!(diff.request);
        assert_eq!(diff.summary(), "Query parameters, Headers changed.");
        assert!(diff.section_visible(1, false));
        assert!(diff.section_visible(2, false));
        assert!(!diff.section_visible(0, false));
        assert!(!diff.section_visible(3, false));
        assert!(!diff.section_visible(super::YAML, false));
        assert!(diff.section_visible(3, true));
        assert!(diff.section_visible(super::YAML, true));
        assert!(diff.resolution().is_err());
        diff.choose_section(1, true).unwrap();
        let merged = diff.resolution().unwrap();
        let request = collection::parse_request(merged.as_bytes(), "", "").unwrap();
        assert_eq!(
            request.rows(RowKind::Query).unwrap(),
            [(true, "x=5"), (false, "x=off"), (true, "x=6")],
        );
        assert_eq!(request.headers, "X-Fixture: incoming");
    }

    #[test]
    fn json_body_preview_preserves_the_chosen_source_and_deletion_falls_back_to_yaml() {
        let before = request("body:\n  type: json\n  content: '{\"nested\":{\"x\":1}}'\n");
        let after = request("body:\n  type: json\n  content: '{\"nested\":{\"x\":2}}'\n");
        let diff = Diff::new(
            "Alpha/request.yaml",
            before.clone(),
            after,
            Some(before.clone()),
            true,
        );
        let body = diff.fields.iter().find(|field| field.tab == 3).unwrap();
        let (a, b) = body.previews.as_ref().unwrap();
        assert!(a.contains("\"x\": 1"));
        assert!(b.contains("\"x\": 2"));
        let merged = diff.resolution().unwrap();
        let request = collection::parse_request(merged.as_bytes(), "", "").unwrap();
        assert_eq!(request.body, "{\"nested\":{\"x\":2}}");

        let deletion = Diff::new(
            "Alpha/request.yaml",
            before.clone(),
            String::new(),
            Some(before),
            true,
        );
        assert!(deletion.parsed.is_none());
        assert!(deletion.resolution().is_err());
        assert!(deletion.after.is_empty());
        assert!(deletion.section_visible(super::YAML, false));
        assert!(!deletion.section_visible(3, true));
        assert_eq!(deletion.summary(), "Only your version has this file.");
    }
}
