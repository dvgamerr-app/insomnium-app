use super::*;
use crate::{model::Request, templates::json_path};

pub(crate) fn mappings(source: &str) -> Result<Vec<(&str, &str)>, String> {
    if source.len() > 8192 {
        return Err("Request outputs exceed 8 KiB".into());
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for line in source.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (key, path) = line
            .split_once('=')
            .ok_or("Use variable = $.field in Response variables")?;
        let (key, path) = (key.trim(), path.trim());
        if key.is_empty()
            || key.len() > 128
            || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || !seen.insert(key)
            || seen.len() > 32
        {
            return Err(
                "Use up to 32 unique output names with letters, digits or underscores".into(),
            );
        }
        if let Some(header) = path.strip_prefix("header:") {
            reqwest::header::HeaderName::from_bytes(header.trim().as_bytes())
                .map_err(|_| "Invalid output header name")?;
        } else if path != "status" {
            json_path::validate(path)?;
        }
        result.push((key, path));
    }
    Ok(result)
}

#[derive(Default, Clone)]
pub(crate) struct Chain(pub HashMap<String, String>);
impl Chain {
    pub fn render(
        &self,
        workspace: &Workspace,
        request: &Request,
        inputs: &Inputs,
        data: &HashMap<&str, &str>,
    ) -> Result<(Request, bool), String> {
        self.render_observed(workspace, request, inputs, data, None)
    }

    pub fn render_observed(
        &self,
        workspace: &Workspace,
        request: &Request,
        inputs: &Inputs,
        data: &HashMap<&str, &str>,
        dependencies: Option<&mut HashSet<crate::model::RunDependency>>,
    ) -> Result<(Request, bool), String> {
        let (rendered, private) =
            workspace.render_observed(request, inputs, data, Some(&self.0), dependencies)?;
        if self.0.is_empty() {
            return Ok((rendered, private));
        }
        if !private {
            return Ok((rendered, false));
        }
        let placeholders = self
            .0
            .keys()
            .map(|k| (k.clone(), "output-placeholder".to_owned()))
            .collect();
        let (base, _) = workspace.render_scoped(request, inputs, data, Some(&placeholders))?;
        if crate::http::request_url(&base)?.origin()
            != crate::http::request_url(&rendered)?.origin()
            || rendered.method != base.method
            || base
                .url
                .split("://")
                .nth(1)
                .and_then(|s| s.split(['/', '?', '#']).next())
                .is_some_and(|s| s.contains("output-placeholder"))
        {
            return Err("Outputs cannot set a request origin or method".into());
        }
        Ok((rendered, true))
    }

    pub fn capture(&mut self, source: &str, response: &Response) -> Result<(), String> {
        let mut document = None;
        let mut updates = self.0.clone();
        for (key, path) in mappings(source)? {
            let value = if path == "status" {
                response
                    .status
                    .split_whitespace()
                    .next()
                    .ok_or("Missing HTTP status")?
                    .to_owned()
            } else if let Some(header) = path.strip_prefix("header:") {
                response
                    .headers
                    .lines()
                    .filter_map(|s| s.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case(header.trim()))
                    .ok_or("Missing response header")?
                    .1
                    .trim()
                    .to_owned()
            } else {
                if response.binary || response.body.len() > 2 * 1024 * 1024 {
                    return Err("Expected JSON up to 2 MiB".into());
                }
                if document.is_none() {
                    document = Some(
                        serde_json::from_str(&response.body)
                            .map_err(|_| "Expected a JSON response")?,
                    );
                }
                json_path::first(document.as_ref().unwrap(), path)?
            };
            if value.is_empty() || value.chars().any(char::is_control) {
                return Err("Expected a nonempty single-line output".into());
            }
            updates.insert(key.to_owned(), value);
            if updates.len() > 128 || updates.values().map(String::len).sum::<usize>() > 65536 {
                return Err("Chain exceeds 128 variables or 64 KiB".into());
            }
        }
        self.0 = updates;
        Ok(())
    }
}
