use super::Request;

const LIMIT: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Headers,
    Query,
    Form,
}

impl RowKind {
    pub fn bulk_text(self, raw: &str) -> String {
        match self {
            Self::Headers => header_lines(raw, true),
            Self::Query => {
                let mut rest = raw;
                let mut text = String::with_capacity(raw.len());
                while let Ok(Some(i)) = query_delimiter(rest, &['&']) {
                    text.push_str(&rest[..i]);
                    text.push('\n');
                    rest = &rest[i + 1..];
                }
                text.push_str(rest);
                text
            }
            Self::Form => raw.to_owned(),
        }
    }

    pub fn bulk_change(self, text: &str, raw: &str) -> Option<String> {
        if text == raw || text == self.bulk_text(raw) {
            return None;
        }
        let updated = self.bulk_value(text);
        (updated != raw).then_some(updated)
    }

    fn bulk_value(self, text: &str) -> String {
        match self {
            Self::Headers => header_lines(text, false),
            Self::Query => text
                .trim_end_matches(['\r', '\n'])
                .replace("\r\n", "\n")
                .replace('\n', "&"),
            Self::Form => text.to_owned(),
        }
    }
}

// The bulk editor accepts copied HTTP header lines as well as name=value.
fn header_lines(source: &str, editing: bool) -> String {
    let mut result = String::with_capacity(source.len());
    for (i, line) in source.lines().enumerate() {
        if i > 0 {
            result.push('\n');
        }
        if let Some((key, value)) = line.split_once(if editing { ':' } else { '=' })
            && (editing || !key.contains(':'))
        {
            result.push_str(key.trim());
            result.push_str(if editing { "=" } else { ": " });
            result.push_str(value.trim_start());
        } else {
            result.push_str(line);
        }
    }
    result
}

pub(crate) fn query_delimiter(raw: &str, delimiters: &[char]) -> Result<Option<usize>, String> {
    let mut rest = raw;
    while let Some(i) = rest.find(|ch| ch == '{' || delimiters.contains(&ch)) {
        let index = raw.len() - rest.len() + i;
        rest = &rest[i..];
        if let Some(expr) = rest.strip_prefix("{{") {
            rest = crate::templates::split_template(expr)?.1;
            continue;
        }
        if let Some(expr) = rest.strip_prefix("{%") {
            rest = crate::templates::split_legacy(expr)?.1;
            continue;
        }
        if rest.starts_with(|ch| delimiters.contains(&ch)) {
            return Ok(Some(index));
        }
        rest = &rest[1..];
    }
    Ok(None)
}

fn split_query(raw: &str) -> Result<Vec<&str>, String> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    let mut rest = raw;
    while let Some(index) = query_delimiter(rest, &['&'])? {
        parts.push(&rest[..index]);
        if parts.len() >= LIMIT {
            return Err("Use bulk edit for more than 2048 rows".into());
        }
        rest = &rest[index + 1..];
    }
    parts.push(rest);
    Ok(parts)
}

fn enabled_rows(kind: RowKind, raw: &str) -> Result<Vec<&str>, String> {
    match kind {
        RowKind::Query => split_query(raw.strip_prefix('?').unwrap_or(raw)),
        RowKind::Form => split_query(raw),
        RowKind::Headers => Ok(raw
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(LIMIT + 1)
            .collect()),
    }
}

// The query editor consumes one optional '?', even when the first key starts with it.
pub(crate) fn editor_query(mut raw: String) -> String {
    if raw.starts_with('?') {
        raw.insert(0, '?');
    }
    raw
}

impl Request {
    pub fn has_query_rows(&self) -> bool {
        matches!(self.kind.as_str(), "HTTP" | "GraphQL" | "SSE" | "WebSocket")
    }

    pub fn query_change(&self, text: &str) -> Option<String> {
        if self.has_query_rows() {
            RowKind::Query.bulk_change(text, &self.query)
        } else {
            (text != self.query).then(|| text.to_owned())
        }
    }

    pub fn validate_rows(&self) -> Result<(), String> {
        for (kind, items) in [
            (RowKind::Headers, &self.disabled_headers),
            (RowKind::Query, &self.disabled_query),
            (RowKind::Form, &self.disabled_form),
        ] {
            if items.len() > LIMIT || items.windows(2).any(|w| w[0].0 >= w[1].0) {
                return Err("Invalid disabled row order".into());
            }
            for (index, item) in items {
                if *index >= LIMIT
                    || item.contains(['\r', '\n', '\0'])
                    || item.len() > 65536
                    || (if kind == RowKind::Headers {
                        !item.contains(':')
                    } else {
                        !item.is_empty() && split_query(item)?.len() != 1
                    })
                {
                    return Err("Invalid disabled request row".into());
                }
            }
        }
        Ok(())
    }

    pub fn rows(&self, kind: RowKind) -> Result<Vec<(bool, &str)>, String> {
        let (raw, disabled) = match kind {
            RowKind::Query => (&self.query, &self.disabled_query),
            RowKind::Form => (&self.body, &self.disabled_form),
            RowKind::Headers => (&self.headers, &self.disabled_headers),
        };
        let enabled = enabled_rows(kind, raw)?;
        if enabled.len() + disabled.len() > LIMIT {
            return Err("Use bulk edit for more than 2048 rows".into());
        }
        let mut rows = Vec::with_capacity(enabled.len() + disabled.len());
        let mut active = enabled.into_iter();
        for (index, item) in disabled {
            while rows.len() < *index {
                let Some(value) = active.next() else { break };
                rows.push((true, value));
            }
            rows.push((false, item.as_str()));
        }
        rows.extend(active.map(|v| (true, v)));
        Ok(rows)
    }

    pub fn capture_rows(&mut self, kind: RowKind, text: String) {
        if kind == RowKind::Form
            && (self.kind != "HTTP" || crate::http::editor_mode(self) != "form")
        {
            self.body = text;
            return;
        }
        let (raw, disabled) = match kind {
            RowKind::Query => (&mut self.query, &mut self.disabled_query),
            RowKind::Form => (&mut self.body, &mut self.disabled_form),
            RowKind::Headers => (&mut self.headers, &mut self.disabled_headers),
        };
        if *raw != text
            && !disabled.is_empty()
            && let (Ok(old), Ok(new)) = (enabled_rows(kind, raw), enabled_rows(kind, &text))
            && old.len().max(new.len()) + disabled.len() <= LIMIT
            && old != new
        {
            let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
            let suffix = old[prefix..]
                .iter()
                .rev()
                .zip(new[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            for (hidden_before, (position, _)) in disabled.iter_mut().enumerate() {
                // Translate the gap among enabled rows, then restore earlier disabled rows.
                let gap = position.saturating_sub(hidden_before).min(old.len());
                let next_gap = if suffix > 0 && gap >= old.len() - suffix {
                    new.len() - (old.len() - gap)
                } else {
                    gap.min(new.len() - suffix)
                };
                *position = next_gap + hidden_before;
            }
        }
        *raw = text;
    }

    pub fn change_row(
        &mut self,
        kind: RowKind,
        action: &str,
        index: usize,
        value: &str,
    ) -> Result<(), String> {
        let mut rows = self.rows(kind)?;
        let last = rows.len();
        if index >= last && action != "Add row" {
            return Err("Choose an existing row".into());
        }
        match action {
            "Earlier" if index > 0 => rows.swap(index, index - 1),
            "Later" if index + 1 < last => rows.swap(index, index + 1),
            "Remove row" => {
                rows.remove(index);
            }
            "Toggle row" => {
                let row = rows[index].1;
                if row.len() > 65536
                    || row.contains(['\r', '\n', '\0'])
                    || (kind == RowKind::Headers && !row.contains(':'))
                {
                    return Err("Correct the row before toggling it".into());
                }
                rows[index].0 = !rows[index].0;
            }
            "Add row" | "Replace row" => {
                if value.contains(['\r', '\n', '\0']) || value.len() > 65536 {
                    return Err("Use a single line of at most 64 KiB".into());
                }
                if kind == RowKind::Headers {
                    if !value
                        .split_once(':')
                        .is_some_and(|(k, _)| !k.trim().is_empty())
                    {
                        return Err("Enter a header as Name: value".into());
                    }
                } else if split_query(value)?.len() != 1 {
                    let label = if kind == RowKind::Query {
                        "query"
                    } else {
                        "form"
                    };
                    return Err(format!("Use one {label} row. Encode literal & as %26"));
                }
                if action == "Add row" {
                    if last >= LIMIT {
                        return Err("Row limit reached".into());
                    }
                    rows.push((true, value))
                } else {
                    rows[index].1 = value
                }
            }
            _ => return Err("Row cannot move further".into()),
        }
        let mut hidden = vec![];
        let mut active = vec![];
        for (position, (on, line)) in rows.into_iter().enumerate() {
            if on {
                active.push(line)
            } else {
                hidden.push((position, line.to_string()))
            }
        }
        match kind {
            RowKind::Headers => {
                self.headers = active.join("\n");
                self.disabled_headers = hidden;
            }
            RowKind::Query => {
                self.query = editor_query(active.join("&"));
                self.disabled_query = hidden;
            }
            RowKind::Form => {
                self.body = active.join("&");
                self.disabled_form = hidden;
            }
        }
        Ok(())
    }

    pub fn extract_query(&mut self) -> Result<(), String> {
        query_delimiter(&self.url, &[])?;
        let (base, fragment) = self
            .url
            .split_at(query_delimiter(&self.url, &['#'])?.unwrap_or(self.url.len()));
        let start = query_delimiter(base, &['?'])?.ok_or("URL has no inline query")?;
        let (url, raw) = (&base[..start], &base[start + 1..]);
        let shift = split_query(raw)?.len();
        if shift + self.rows(RowKind::Query)?.len() > LIMIT {
            return Err("Too many query rows".into());
        }
        let previous = self.query.strip_prefix('?').unwrap_or(&self.query);
        let mut joined = raw.to_owned();
        if !previous.is_empty() {
            if !joined.is_empty() {
                joined.push('&')
            }
            joined.push_str(previous)
        }
        let positions = self
            .rows(RowKind::Query)?
            .into_iter()
            .enumerate()
            .filter(|(_, row)| !row.0)
            .map(|(i, _)| i + shift)
            .collect::<Vec<_>>();
        for ((pos, _), next) in self.disabled_query.iter_mut().zip(positions) {
            *pos = next
        }
        self.query = editor_query(joined);
        self.url = format!("{url}{fragment}");
        Ok(())
    }
}
