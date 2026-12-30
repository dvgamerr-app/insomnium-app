use crate::model::{Request, Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

use std::sync::atomic::{AtomicBool, Ordering};

fn check_import(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

pub fn import(cancel: &AtomicBool, text: &str) -> Result<Vec<Request>, String> {
    check_import(cancel)?;
    let text = text.trim().trim_start_matches('\u{feff}').trim_start();
    if text.len() > 32 * 1024 * 1024 {
        return Err("Request import exceeds 32 MiB".into());
    }
    if text.starts_with('<') {
        return finish_import(crate::wsdl::import(text)?);
    }
    if matches!(text.split_whitespace().next(), Some("curl" | "curl.exe")) {
        return finish_import(parse_curl(text)?);
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(json_error) => serde_yaml_ng::from_str(text).map_err(|yaml_error| {
            if text.starts_with(['{', '[']) {
                json_error.to_string()
            } else {
                format!("Invalid request import YAML: {yaml_error}")
            }
        })?,
    };
    check_import(cancel)?;
    let mut requests = Vec::new();
    let mut owners = ImportOwners::default();
    if value.get("log").is_some() {
        har(&value, &mut requests, &mut owners)?;
    } else if is_hoppscotch(&value)
        || value
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(is_hoppscotch))
    {
        if let Some(collections) = value.as_array() {
            for collection in collections {
                let name = required_string(&collection["name"], "Hoppscotch collection name")?;
                hoppscotch(collection, name, &mut requests)?;
            }
        } else {
            let name = required_string(&value["name"], "Hoppscotch collection name")?;
            hoppscotch(&value, name, &mut requests)?;
        }
    } else if value.get("item").is_some() {
        postman_collection(
            &value,
            &mut requests,
            &mut owners,
            &mut PostmanAssets::default(),
        )?;
    } else if let Some(collections) = value
        .as_array()
        .filter(|items| !items.is_empty() && items.iter().all(|item| item.get("item").is_some()))
    {
        for collection in collections {
            postman_collection(
                collection,
                &mut requests,
                &mut owners,
                &mut PostmanAssets::default(),
            )?;
        }
    } else if value.get("openapi").is_some() || value.get("swagger").is_some() {
        drop(value);
        let spec = crate::references::parse_import_spec(text)?;
        openapi(&spec, &mut requests, cancel)?;
    } else {
        return Err("Unrecognized request export".into());
    }
    finish_owned_import(requests, owners)
}

#[derive(Default)]
struct ImportOwners {
    ids: HashMap<String, Option<String>>,
}

impl ImportOwners {
    fn add(&mut self, source: Option<&Value>, destination: Option<&str>) -> Result<(), String> {
        let Some(source) = source else { return Ok(()) };
        let id = required_string(source, "Import request or folder ID")?;
        if id.len() > 256
            || id.starts_with("unresolved-legacy-response:")
            || id.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err("Invalid source request or folder ID".into());
        }
        let id = id.to_owned();
        if let Some(previous) = self.ids.get(&id) {
            if destination.is_some() && previous.as_deref() == destination {
                return Ok(());
            }
            return Err("Duplicate source request or folder ID".into());
        }
        self.ids.insert(id, destination.map(str::to_owned));
        Ok(())
    }

    fn resolve(&self, source: &str) -> Option<&str> {
        self.ids.get(source).and_then(Option::as_deref)
    }
}

fn finish_owned_import(
    mut requests: Vec<Request>,
    owners: ImportOwners,
) -> Result<Vec<Request>, String> {
    for request in &mut requests {
        for field in [
            &mut request.url,
            &mut request.method,
            &mut request.headers,
            &mut request.auth,
            &mut request.query,
            &mut request.body,
        ]
        .into_iter()
        .chain(request.disabled_headers.iter_mut().map(|(_, row)| row))
        .chain(request.disabled_query.iter_mut().map(|(_, row)| row))
        .chain(request.disabled_form.iter_mut().map(|(_, row)| row))
        {
            if field.contains("{{") || field.contains("{%") {
                *field =
                    crate::templates::remap_response_owners(field, |owner| owners.resolve(owner))?;
            }
        }
    }
    finish_import(requests)
}

fn finish_import(requests: Vec<Request>) -> Result<Vec<Request>, String> {
    for request in &requests {
        crate::model::validate_folder_depth(&request.folder)?;
        request.validate_rows()?
    }
    if requests.is_empty() {
        return Err("The import contains no requests".into());
    }
    if requests.len() > 10_000 {
        return Err("Imports support up to 10,000 requests".into());
    }
    if requests
        .iter()
        .any(|request| !valid_collection(&request.collection))
    {
        return Err("Imported collection names must be nonempty and cannot contain slash or control characters".into());
    }
    Ok(requests)
}

fn valid_collection(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains('/') && !name.chars().any(char::is_control)
}

pub(crate) fn valid_postman_variable_key(key: &str) -> bool {
    !key.is_empty()
        && key.trim() == key
        && !key.starts_with('#')
        && !key.contains(['=', '{', '}'])
        && !key.chars().any(char::is_control)
}

pub struct PostmanEnvironment {
    pub name: Option<String>,
    pub variables: String,
}

pub fn postman_environment(text: &str) -> Result<Option<PostmanEnvironment>, String> {
    let text = text.trim().trim_start_matches('\u{feff}').trim_start();
    if !text.starts_with('{') {
        return Ok(None);
    }
    let Ok(document) = serde_json::from_str::<Value>(text) else {
        return Ok(None);
    };
    let (name, rows) = if document["_postman_variable_scope"] == "environment" {
        (document["name"].as_str(), &document["values"])
    } else if document.get("item").is_some() && document.get("variable").is_some() {
        (document["info"]["name"].as_str(), &document["variable"])
    } else {
        return Ok(None);
    };
    let mut keys = HashSet::new();
    let mut variables = String::new();
    for row in array(rows, "Postman variables")? {
        if ["enabled", "disabled"]
            .iter()
            .any(|flag| row.get(*flag).is_some_and(|value| !value.is_boolean()))
        {
            return Err("Postman variable flags must be boolean".into());
        }
        if row["enabled"] == false || row["disabled"] == true {
            continue;
        }
        if let Some(kind) = row.get("type") {
            let kind = kind.as_str().ok_or("Postman variable type must be text")?;
            if kind.trim().eq_ignore_ascii_case("secret") {
                continue;
            }
        }
        let key = required_string(
            row.get("key")
                .or_else(|| row.get("id"))
                .unwrap_or(&Value::Null),
            "Postman variable key",
        )?;
        if !valid_postman_variable_key(key) {
            return Err("A Postman variable has an invalid key".into());
        }
        if !keys.insert(key) {
            return Err("Duplicate Postman variable key".into());
        }
        let value = match &row["value"] {
            Value::Null => String::new(),
            Value::String(value) => value.clone(),
            value => value.to_string(),
        };
        if value.chars().any(char::is_control) {
            return Err("Postman variable values must be single-line text".into());
        }
        if !variables.is_empty() {
            variables.push('\n');
        }
        if variables.len() + key.len() + 1 + value.len() > 64 * 1024 {
            return Err("Postman variables exceed 64 KiB".into());
        }
        variables.push_str(key);
        variables.push('=');
        variables.push_str(&value);
    }
    Ok(Some(PostmanEnvironment {
        name: name.map(str::to_owned),
        variables,
    }))
}

const MISSING_MULTIPART_FILE: &str = "Select the file before enabling this part";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InlineMultipartFile {
    base64: String,
    filename: String,
    mime: Option<String>,
}

fn import_multipart(
    params: &Value,
    retain_disabled_missing_files: bool,
) -> Result<Vec<Value>, String> {
    let fields = array(params, "Multipart fields")?;
    if fields.len() > 256 {
        return Err("Expected at most 256 multipart parts".into());
    }
    let mut parts = Vec::with_capacity(fields.len());
    let mut budget = 20 * 1024 * 1024usize;
    for (index, field) in fields.iter().enumerate() {
        let name = required_string(&field["name"], "Multipart field name")?;
        if name.chars().any(char::is_control) {
            return Err("Invalid multipart field name".into());
        }
        let disabled = import_flag(field, "disabled", false)?;
        let content_type = optional_string(&field["contentType"], "Multipart field MIME type")?;
        let default_mime = (!content_type.trim().is_empty()).then_some(content_type);
        let file = field.get("fileData").filter(|data| !data.is_null());
        let file_row = file.is_some()
            || field["type"] == "file"
            || field.get("fileName").is_some_and(|name| {
                !name.is_null() && name.as_str().is_none_or(|text| !text.is_empty())
            });
        let mut part = if let Some(file) = file {
            let file: InlineMultipartFile = serde::Deserialize::deserialize(file)
                .map_err(|_| format!("Invalid inline multipart file data at row {}", index + 1))?;
            if !valid_multipart_filename(&file.filename) {
                return Err(format!(
                    "Invalid inline multipart filename at row {}",
                    index + 1
                ));
            }
            let mime = file
                .mime
                .as_deref()
                .or(default_mime)
                .unwrap_or("application/octet-stream");
            validate_multipart_mime(mime)?;
            charge_multipart_bytes(&mut budget, file.base64.len())?;
            STANDARD
                .decode(&file.base64)
                .map_err(|_| format!("Invalid inline multipart Base64 at row {}", index + 1))?;
            serde_json::json!({"name":name,"value":file.base64,"filename":file.filename,"mime":mime,"base64":true})
        } else if file_row {
            if !disabled || !retain_disabled_missing_files {
                return Err(format!(
                    "Multipart file at row {} requires inline file data from an explicitly selected file",
                    index + 1
                ));
            }
            let filename = field["fileName"]
                .as_str()
                .and_then(|source| source.rsplit(['/', '\\']).next())
                .filter(|name| valid_multipart_filename(name))
                .unwrap_or("unselected.bin");
            let mime = default_mime.unwrap_or("application/octet-stream");
            validate_multipart_mime(mime)?;
            serde_json::json!({"name":name,"value":MISSING_MULTIPART_FILE,"filename":filename,"mime":mime,"base64":true})
        } else {
            let value = optional_string(&field["value"], "Multipart field value")?;
            charge_multipart_bytes(&mut budget, value.len())?;
            let mut part = serde_json::json!({"name":name,"value":value});
            if let Some(mime) = default_mime {
                validate_multipart_mime(mime)?;
                part["mime"] = Value::String(mime.into());
            }
            part
        };
        for key in ["name", "filename", "mime"] {
            charge_multipart_bytes(&mut budget, part[key].as_str().map_or(0, str::len))?;
        }
        if disabled {
            part["disabled"] = Value::Bool(true);
        }
        parts.push(part);
    }
    Ok(parts)
}

fn charge_multipart_bytes(remaining: &mut usize, bytes: usize) -> Result<(), String> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or("Multipart body exceeds 20 MiB")?;
    Ok(())
}

fn valid_multipart_filename(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name.encode_utf16().count() <= 255
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

fn validate_multipart_mime(mime: &str) -> Result<(), String> {
    if mime.chars().any(char::is_control)
        || reqwest::multipart::Part::bytes(Vec::new())
            .mime_str(mime)
            .is_err()
    {
        return Err("Invalid multipart MIME type".into());
    }
    Ok(())
}

#[derive(Default)]
struct PostmanAssets {
    selected: HashMap<String, Vec<u8>>,
    used: HashMap<String, String>,
    bytes: usize,
}

impl PostmanAssets {
    fn resolve(&mut self, source: &Value) -> Result<(&str, String), String> {
        let source = required_string(source, "Postman file source")?;
        let name = source.rsplit(['/', '\\']).next().unwrap_or_default();
        let (name, bytes) = self
            .selected
            .get_key_value(name)
            .ok_or("Choose Postman files and select every referenced upload by filename")?;
        if let Some(first) = self.used.get(name) {
            if first != source {
                return Err("Multiple Postman paths refer to the same filename".into());
            }
        } else {
            self.used.insert(name.clone(), source.into());
        }
        self.bytes += bytes.len();
        if self.bytes > 20 * 1024 * 1024 {
            return Err("Postman uploads exceed 20 MiB across all references".into());
        }
        Ok((name, STANDARD.encode(bytes)))
    }
}

pub fn postman_files(
    text: &str,
    selected: Vec<(String, Vec<u8>)>,
    cancel: &AtomicBool,
) -> Result<Vec<Request>, String> {
    check_import(cancel)?;
    if text.len() > 32 * 1024 * 1024 || !(1..=32).contains(&selected.len()) {
        return Err("Choose 1–32 files for a Postman collection up to 32 MiB".into());
    }
    let value: Value = serde_json::from_str(text.trim().trim_start_matches('\u{feff}'))
        .map_err(|_| "Expected a Postman collection in JSON")?;
    let mut files = PostmanAssets::default();
    for (name, bytes) in selected {
        if !valid_multipart_filename(&name) || files.selected.insert(name, bytes).is_some() {
            return Err("Select unique Postman filenames".into());
        }
    }
    let mut requests = Vec::new();
    let mut owners = ImportOwners::default();
    for collection in value
        .as_array()
        .map_or(std::slice::from_ref(&value), Vec::as_slice)
    {
        check_import(cancel)?;
        postman_collection(collection, &mut requests, &mut owners, &mut files)?;
    }
    check_import(cancel)?;
    if files.used.len() != files.selected.len() {
        return Err("One or more selected files are not used by the collection".into());
    }
    finish_owned_import(requests, owners)
}

fn postman_collection(
    source: &Value,
    requests: &mut Vec<Request>,
    owners: &mut ImportOwners,
    assets: &mut PostmanAssets,
) -> Result<(), String> {
    let start = requests.len();
    postman(
        &source["item"],
        postman_auth(&source["auth"], &Value::Null)?,
        requests,
        owners,
        assets,
    )?;
    crate::runner::postman_tests(source, Some(&mut requests[start..]))?;
    if let Some(collection) = source["info"]["name"].as_str() {
        for request in &mut requests[start..] {
            request.collection = collection.into();
        }
    }
    Ok(())
}

fn postman(
    items: &Value,
    inherited_auth: &Value,
    requests: &mut Vec<Request>,
    owners: &mut ImportOwners,
    assets: &mut PostmanAssets,
) -> Result<(), String> {
    let mut stack = vec![(
        array(items, "Postman items")?.iter(),
        String::new(),
        inherited_auth,
    )];
    let mut nodes = 0;
    let mut folder_budget = 32 * 1024 * 1024usize;
    while !stack.is_empty() {
        let depth = stack.len();
        let (items, folder, inherited_auth) = stack.last_mut().unwrap();
        let Some(item) = items.next() else {
            stack.pop();
            continue;
        };
        nodes += 1;
        if nodes > 20_000 {
            return Err("Postman import exceeds 20,000 resources".into());
        }
        let inherited_auth = *inherited_auth;
        let name = required_string(&item["name"], "Postman item name")?;
        if let Some(children) = item.get("item") {
            if !valid_collection(name) {
                return Err(
                    "Postman folder names cannot be blank or contain slashes or control characters"
                        .into(),
                );
            }
            if depth > crate::model::FOLDER_DEPTH_LIMIT {
                return Err(format!(
                    "Postman folder hierarchy exceeds {} levels",
                    crate::model::FOLDER_DEPTH_LIMIT
                ));
            }
            owners.add(item.get("id"), None)?;
            let child_folder = if folder.is_empty() {
                name.into()
            } else {
                format!("{folder}/{name}")
            };
            crate::model::validate_folder_depth(&child_folder)?;
            let auth = postman_auth(&item["auth"], inherited_auth)?;
            stack.push((array(children, "Postman items")?.iter(), child_folder, auth));
            continue;
        }
        if requests.len() == 10_000 {
            return Err("Imports support up to 10,000 requests".into());
        }
        folder_budget = folder_budget
            .checked_sub(folder.len())
            .ok_or("Expanded Postman request folders exceed 32 MiB")?;
        let entry = &item["request"];
        let mut request = Request::new();
        request.name = name.into();
        request.folder = folder.clone();
        if let Some(url) = entry.as_str() {
            request.url = url.into();
        } else {
            request.method = method(required_string(&entry["method"], "Postman method")?)?.into();
            request.url = required_string(
                entry["url"].get("raw").unwrap_or(&entry["url"]),
                "Postman URL",
            )?
            .into();
            request.headers = headers(&entry["header"], &mut request.disabled_headers)?;
            import_query(&mut request, &entry["url"]["query"])?;
            let body = &entry["body"];
            if !body.is_null() && !import_flag(body, "disabled", false)? {
                match body["mode"].as_str() {
                    Some("raw") => {
                        request.body = optional_string(&body["raw"], "Postman body")?.into()
                    }
                    Some("file") => {
                        let (_, encoded) = assets.resolve(&body["file"]["src"])?;
                        request.body_mode = "binary".into();
                        request.body = encoded;
                    }
                    Some("formdata") => {
                        let rows = array(&body["formdata"], "Postman form data")?;
                        if !(1..=256).contains(&rows.len()) {
                            return Err("Expected 1–256 Postman multipart fields".into());
                        }
                        let mut parts = Vec::with_capacity(rows.len());
                        for row in rows {
                            if !matches!(
                                optional_string(&row["type"], "Postman form field type")?,
                                "" | "text" | "file"
                            ) {
                                return Err("Unsupported Postman form field type".into());
                            }
                            let file = row["type"] == "file" || !row["src"].is_null();
                            let src = &row["src"];
                            let disabled = import_flag(row, "disabled", false)?;
                            let load_file = file && !disabled;
                            let sources = if load_file {
                                src.as_array()
                                    .map_or(std::slice::from_ref(src), Vec::as_slice)
                            } else {
                                std::slice::from_ref(src)
                            };
                            if sources.is_empty() || parts.len() + sources.len() > 256 {
                                return Err("Expected 1–256 Postman multipart parts".into());
                            }
                            for source in sources {
                                let data = if load_file {
                                    let (filename, base64) = assets.resolve(source)?;
                                    serde_json::json!({"filename":filename,"base64":base64})
                                } else {
                                    Value::Null
                                };
                                parts.push(serde_json::json!({
                                    "name":row["key"], "value":row["value"], "contentType":row["contentType"],
                                    "type":if file {"file"} else {"text"}, "fileData":data, "disabled":disabled
                                }));
                            }
                        }
                        request.body =
                            Value::Array(import_multipart(&Value::Array(parts), true)?).to_string();
                        request.body_mode = "multipart".into();
                    }
                    Some("urlencoded") => {
                        request.body =
                            query_parts(&body["urlencoded"], &mut request.disabled_form, false)?;
                        request.body_mode = "form".into();
                    }
                    Some("graphql") => {
                        request.kind = "GraphQL".into();
                        let graphql = &body["graphql"];
                        let query = required_string(&graphql["query"], "GraphQL query")?;
                        let variables =
                            optional_string(&graphql["variables"], "GraphQL variables")?;
                        request.body = if variables.trim().is_empty() {
                            query.into()
                        } else {
                            let variables: Value = serde_json::from_str(variables)
                                .map_err(|_| "GraphQL variables must be valid JSON")?;
                            if !variables.is_object() {
                                return Err("GraphQL variables must be an object".into());
                            }
                            serde_json::json!({"query": query, "variables": variables}).to_string()
                        };
                    }
                    None => {}
                    Some(mode) => return Err(format!("Unsupported Postman body mode: {mode}")),
                }
            }
        }
        let authentication = postman_auth(&entry["auth"], inherited_auth)?;
        if !authentication.is_null() {
            let kind = required_string(&authentication["type"], "Postman authentication type")?;
            if matches!(kind, "basic" | "bearer" | "apikey") {
                let fields = &authentication[kind];
                if !fields.is_object() && !fields.is_array() {
                    return Err("Invalid Postman authentication fields".into());
                }
                if let Some(entries) = fields.as_array() {
                    let mut keys = std::collections::HashSet::new();
                    for entry in entries {
                        if import_flag(entry, "disabled", false)? {
                            return Err(
                                "Disabled Postman authentication fields are unsupported".into()
                            );
                        }
                        if !keys.insert(required_string(
                            &entry["key"],
                            "Postman authentication key",
                        )?) {
                            return Err("Duplicate Postman authentication field".into());
                        }
                    }
                }
            }
            match kind {
                "apikey" => {
                    let api = &authentication["apikey"];
                    let location =
                        optional_string(postman_auth_field(api, "in"), "API key destination")?;
                    import_api_key(
                        &mut request,
                        postman_auth_field(api, "key"),
                        postman_auth_field(api, "value"),
                        location,
                        str::to_owned,
                    )?;
                }
                "basic" if !has_header(&request.headers, "authorization") => {
                    request.auth = basic_auth(
                        postman_auth_field(&authentication["basic"], "username"),
                        postman_auth_field(&authentication["basic"], "password"),
                    )?;
                }
                "bearer" if !has_header(&request.headers, "authorization") => {
                    let bearer = &authentication["bearer"];
                    request.auth = bearer_auth_with_prefix(
                        postman_auth_field(bearer, "token"),
                        postman_auth_field(bearer, "prefix"),
                        str::to_owned,
                    )?;
                }
                "basic" | "bearer" | "noauth" | "inherit" => {}
                _ => return Err("Unsupported Postman authentication type".into()),
            }
        }
        check_url(&request.url)?;
        owners.add(item.get("id"), Some(&request.id))?;
        owners.add(entry.get("id"), Some(&request.id))?;
        requests.push(request);
    }
    Ok(())
}

fn postman_auth<'a>(auth: &'a Value, inherited: &'a Value) -> Result<&'a Value, String> {
    if import_flag(auth, "disabled", false)? {
        Ok(&Value::Null)
    } else if auth.is_null() || auth["type"] == "inherit" {
        Ok(inherited)
    } else {
        Ok(auth)
    }
}

fn postman_auth_field<'a>(entries: &'a Value, key: &str) -> &'a Value {
    if let Some(entries) = entries.as_array() {
        entries
            .iter()
            .find(|entry| entry["key"] == key)
            .map_or(&Value::Null, |entry| &entry["value"])
    } else {
        &entries[key]
    }
}

fn basic_auth(username: &Value, password: &Value) -> Result<String, String> {
    let username = optional_string(username, "Username")?;
    let password = optional_string(password, "Password")?;
    Ok(format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    ))
}

fn bearer_auth_with_prefix(
    token: &Value,
    prefix: &Value,
    templates: impl Fn(&str) -> String,
) -> Result<String, String> {
    let token = templates(required_string(token, "Bearer token")?);
    let prefix = templates(optional_string(prefix, "Bearer prefix")?);
    let prefix = if prefix.trim().is_empty() {
        "Bearer"
    } else {
        &prefix
    };
    let auth = format!("{prefix} {token}");
    header(&format!("Authorization: {auth}"))?;
    Ok(auth)
}

fn import_api_key(
    request: &mut Request,
    name: &Value,
    value: &Value,
    location: &str,
    templates: impl Fn(&str) -> String,
) -> Result<(), String> {
    let name = templates(required_string(name, "API key name")?);
    let value = templates(optional_string(value, "API key value")?);
    match location {
        "" | "header" if has_header(&request.headers, &name) => {}
        "" | "header" => push_header(&mut request.headers, &name, &value)?,
        "query" | "queryParams" => {
            let embedded = request
                .url
                .split('#')
                .next()
                .unwrap_or_default()
                .split_once('?')
                .map_or("", |(_, query)| query);
            let manual = [embedded, request.query.trim_start_matches('?')]
                .into_iter()
                .flat_map(|query| url::form_urlencoded::parse(query.as_bytes()))
                .any(|(key, _)| key == name);
            if !manual {
                if !request.query.is_empty() {
                    request.query.push('&');
                }
                request.query.push_str(&format!(
                    "{}={}",
                    encoded_api_key_component(&name)?,
                    encoded_api_key_component(&value)?,
                ));
            }
        }
        "cookie" if has_header(&request.headers, "cookie") => {}
        "cookie" => {
            method(&name).map_err(|_| "Invalid API key cookie name")?;
            if value.contains(';') || value.chars().any(char::is_control) {
                return Err("Invalid API key cookie value".into());
            }
            push_header(&mut request.headers, "Cookie", &format!("{name}={value}"))?;
        }
        _ => return Err("Unsupported API key destination".into()),
    }
    Ok(())
}

fn encoded_api_key_component(mut value: &str) -> Result<String, String> {
    let mut output = String::new();
    while let Some((literal, expression)) = value.split_once("{{") {
        let (expression, rest) = crate::templates::split_template(expression)?;
        output.push_str(&encoded(literal));
        output.push_str(&format!("{{{{ {} | urlencode }}}}", expression.trim()));
        value = rest;
    }
    output.push_str(&encoded(value));
    Ok(output)
}

pub fn har_history(text: &str, cancel: &AtomicBool) -> Result<crate::model::Workspace, String> {
    check_import(cancel)?;
    if text.len() > 32 * 1024 * 1024 {
        return Err("HAR import exceeds 32 MiB".into());
    }
    let value: Value = serde_json::from_str(text.trim().trim_start_matches('\u{feff}'))
        .map_err(|_| "Expected a HAR 1.2 JSON document")?;
    let mut requests = Vec::new();
    let mut owners = ImportOwners::default();
    har(&value, &mut requests, &mut owners)?;
    let requests = finish_owned_import(requests, owners)?;
    let mut workspace = crate::model::Workspace::default();
    for (entry, request) in array(&value["log"]["entries"], "HAR entries")?
        .iter()
        .zip(&requests)
    {
        check_import(cancel)?;
        let row = &entry["response"];
        if row.is_null() {
            continue;
        }
        let code = row["status"]
            .as_u64()
            .ok_or("Expected a HAR response status")?;
        if code == 0 {
            continue;
        }
        if !(100..=599).contains(&code) {
            return Err("Invalid HAR response status".into());
        }
        let content = &row["content"];
        if !content.is_null() && !content.is_object() {
            return Err("Invalid HAR content".into());
        }

        let text = optional_string(&content["text"], "HAR response body")?;
        let mut response = har_metadata(row);
        if !row["headers"].is_null() {
            for field in array(&row["headers"], "HAR response headers")? {
                let name = required_string(&field["name"], "HAR response header")?;
                method(name)?;
                header(&format!(
                    "{name}: {}",
                    optional_string(&field["value"], "HAR header value")?
                ))?;
            }
        }
        let mime = optional_string(&content["mimeType"], "HAR content type")?;
        if !mime.is_empty() && !has_header(&response.headers, "content-type") {
            push_header(&mut response.headers, "Content-Type", mime)?;
        }
        if !entry["time"].is_null() {
            response.elapsed_ms = entry["time"]
                .as_f64()
                .filter(|time| *time >= 0.0 && *time < u64::MAX as f64)
                .ok_or("Invalid HAR elapsed time")?
                .round() as u64;
        }
        match optional_string(&content["encoding"], "HAR content encoding")? {
            "" => response.body = text.to_owned(),
            "base64" => {
                STANDARD
                    .decode(text)
                    .map_err(|_| "Invalid HAR response Base64")?;
                response.binary = true;
                response.body = format!("Base64:\n{text}");
            }
            _ => return Err("Unsupported HAR content encoding".into()),
        }
        if content["text"].is_null()
            && !matches!(code, 204 | 205 | 304)
            && !request.method.eq_ignore_ascii_case("HEAD")
            && content["size"].as_u64() != Some(0)
        {
            continue;
        }
        let previous = workspace.history.len();
        let recorded_at_ms = entry["startedDateTime"]
            .as_str()
            .and_then(|text| {
                time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
                    .ok()
            })
            .and_then(|date| i64::try_from(date.unix_timestamp_nanos() / 1_000_000).ok());
        if !workspace.record_at(
            request.clone(),
            response,
            Some(String::new()),
            recorded_at_ms,
            false,
        ) || workspace.history.len() != previous + 1
        {
            return Err(
                "HAR responses exceed history capacity. Use Import for requests only.".into(),
            );
        }
    }
    workspace.requests = requests;
    Ok(workspace)
}

fn har(
    value: &Value,
    requests: &mut Vec<Request>,
    owners: &mut ImportOwners,
) -> Result<(), String> {
    let log = &value["log"];
    if log["version"] != "1.2" {
        return Err("Expected a HAR 1.2 log".into());
    }
    for (index, entry) in array(&log["entries"], "HAR entries")?.iter().enumerate() {
        let source = &entry["request"];
        let mut request = Request::new();
        request.collection = "HAR Import".into();
        request.url = source["url"].as_str().ok_or("HAR URL must be text")?.into();
        if request.url.chars().any(char::is_control) {
            return Err("HAR URL contains a control character".into());
        }
        request.method = method(required_string(&source["method"], "HAR method")?)?.into();
        request.headers = headers(&source["headers"], &mut request.disabled_headers)?;
        check_url(&request.url)?;
        import_query(&mut request, &source["queryString"])?;
        if !has_header(&request.headers, "cookie") && !source["cookies"].is_null() {
            let cookies = array(&source["cookies"], "HAR cookies")?
                .iter()
                .map(|cookie| {
                    let key = method(required_string(&cookie["name"], "HAR cookie name")?)?;
                    let value = optional_string(&cookie["value"], "HAR cookie value")?;
                    if value.contains(';') {
                        return Err("HAR cookie values cannot contain semicolons".into());
                    }
                    Ok(format!("{key}={value}"))
                })
                .collect::<Result<Vec<_>, String>>()?;
            if !cookies.is_empty() {
                push_header(&mut request.headers, "Cookie", &cookies.join("; "))?;
            }
        }
        let post = &source["postData"];
        if !post.is_null() {
            let mime = optional_string(&post["mimeType"], "HAR MIME type")?;
            let media = mime.split(';').next().unwrap_or_default().trim();
            if let Some(text) = post.get("text") {
                if post.get("params").is_some_and(|params| !params.is_null())
                    && media.eq_ignore_ascii_case("multipart/form-data")
                {
                    return Err(
                        "HAR multipart body cannot include both raw text and structured parts"
                            .into(),
                    );
                }
                let text = optional_string(text, "HAR request body")?;
                if media.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
                    import_form(&mut request, Some(text), &post["params"])?;
                } else {
                    request.body = text.into();
                }
                if !mime.is_empty() && !has_header(&request.headers, "content-type") {
                    push_header(&mut request.headers, "Content-Type", mime)?;
                }
            } else {
                let params = &post["params"];
                match media.to_ascii_lowercase().as_str() {
                    "application/graphql" => request.kind = "GraphQL".into(),
                    "application/x-www-form-urlencoded" => {
                        import_form(&mut request, None, params)?;
                        if !has_header(&request.headers, "content-type") {
                            push_header(&mut request.headers, "Content-Type", mime)?;
                        }
                    }
                    "multipart/form-data" => {
                        request.body_mode = "multipart".into();
                        if !params.is_null() {
                            set_multipart(&mut request, import_multipart(params, false)?)?;
                        }
                    }
                    media if media == "application/json" || media.ends_with("+json") => {
                        request.body_mode = "json".into();
                    }
                    _ => {}
                }
            }
        }
        request.name = entry["comment"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .map_or_else(
                || format!("{} {}", request.method, index + 1),
                str::to_owned,
            );
        for owner in [entry, source] {
            owners.add(owner.get("_id"), Some(&request.id))?;
            owners.add(owner.get("id"), Some(&request.id))?;
        }
        requests.push(request);
    }
    Ok(())
}

fn has_header(headers: &str, wanted: &str) -> bool {
    headers.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case(wanted))
    })
}

fn push_header(target: &mut String, name: &str, value: &str) -> Result<(), String> {
    let line = format!("{name}: {value}");
    header(&line)?;
    if !target.is_empty() {
        target.push('\n');
    }
    target.push_str(&line);
    Ok(())
}

fn is_hoppscotch(value: &Value) -> bool {
    value["v"] == 2 && (value.get("folders").is_some() || value.get("requests").is_some())
}

fn hoppscotch(root: &Value, collection: &str, requests: &mut Vec<Request>) -> Result<(), String> {
    let no_auth = Value::Null;
    let mut stack = vec![(
        std::slice::from_ref(root).iter(),
        String::new(),
        Vec::new(),
        &no_auth,
    )];
    let mut folder_budget = 32 * 1024 * 1024usize;
    while !stack.is_empty() {
        let depth = stack.len() - 1;
        let (children, parent, inherited_headers, inherited_auth) = stack.last_mut().unwrap();
        let Some(folder) = children.next() else {
            stack.pop();
            continue;
        };
        if !is_hoppscotch(folder) {
            return Err("Expected a Hoppscotch v2 folder".into());
        }
        let path = if depth == 0 {
            String::new()
        } else {
            let label = required_string(&folder["name"], "Hoppscotch folder name")?;
            if !valid_collection(label) {
                return Err("Invalid Hoppscotch folder name".into());
            }
            if parent.is_empty() {
                label.into()
            } else {
                format!("{parent}/{label}")
            }
        };
        crate::model::validate_folder_depth(&path)?;
        let auth = hoppscotch_auth(&folder["auth"], *inherited_auth)?;
        let headers = hoppscotch_headers(&folder["headers"], inherited_headers, false)?;
        let entries = rows(&folder["requests"], "Hoppscotch requests")?;
        folder_budget = folder_budget
            .checked_sub(path.len().saturating_mul(entries.len()))
            .ok_or("Expanded Hoppscotch request folders exceed 32 MiB")?;
        hoppscotch_requests(entries, collection, &path, &headers, auth, requests)?;
        let children = rows(&folder["folders"], "Hoppscotch folders")?;
        if !children.is_empty() {
            stack.push((children.iter(), path, headers, auth));
        }
    }
    Ok(())
}

fn hoppscotch_requests(
    entries: &[Value],
    collection: &str,
    path: &str,
    folder_headers: &[(bool, &Value)],
    auth: &Value,
    requests: &mut Vec<Request>,
) -> Result<(), String> {
    for entry in entries {
        if requests.len() == 10_000 {
            return Err("Imports support up to 10,000 requests".into());
        }
        let mut request = Request::new();
        request.collection = collection.into();
        request.folder = path.into();
        if let Some(label) = entry["name"].as_str() {
            request.name = label.into();
        }
        for (index, (active, line)) in hoppscotch_headers(&entry["headers"], folder_headers, true)?
            .into_iter()
            .enumerate()
        {
            let name = required_string(&line["key"], "Hoppscotch header key")?;
            let value =
                hoppscotch_tokens(optional_string(&line["value"], "Hoppscotch header value")?);
            if active {
                push_header(&mut request.headers, name, &value)?;
            } else {
                let line = format!("{name}: {value}");
                header(&line)?;
                request.disabled_headers.push((index, line));
            }
        }
        if let Some(endpoint) = entry["endpoint"].as_str() {
            request.url = hoppscotch_tokens(endpoint);
            request.method = method(entry["method"].as_str().unwrap_or("GET"))?.into();
            hoppscotch_endpoint_query(&mut request, &entry["params"])?;
            let body = &entry["body"];
            let mime = optional_string(&body["contentType"], "Hoppscotch body content type")?;
            if let Some(fields) = body["body"].as_array() {
                match mime {
                    "application/x-www-form-urlencoded" => {
                        request.body =
                            hoppscotch_query(&body["body"], &mut request.disabled_form, None)?;
                        request.body_mode = "form".into();
                    }
                    "multipart/form-data" => {
                        let mut params = Vec::new();
                        for field in fields {
                            let name = required_string(&field["key"], "Hoppscotch form key")?;
                            let mut row = serde_json::json!({"name":name,"disabled":!import_flag(field, "active", true)?});
                            if field["isFile"] == true {
                                row["type"] = Value::String("file".into());
                                row["fileData"] = field["fileData"].clone();
                            } else {
                                row["value"] = Value::String(hoppscotch_tokens(optional_string(
                                    &field["value"],
                                    "Hoppscotch form value",
                                )?));
                            }
                            params.push(row);
                        }
                        request.body_mode = "multipart".into();
                        set_multipart(
                            &mut request,
                            import_multipart(&Value::Array(params), false)?,
                        )?;
                    }
                    _ => return Err("Hoppscotch form fields require a form content type".into()),
                }
            } else {
                request.body =
                    hoppscotch_tokens(optional_string(&body["body"], "Hoppscotch body")?);
            }
            if !mime.is_empty() && !has_header(&request.headers, "content-type") {
                push_header(&mut request.headers, "Content-Type", mime)?;
            }
        } else {
            request.url = hoppscotch_tokens(required_string(&entry["url"], "Hoppscotch endpoint")?);
            request.method = "POST".into();
            request.kind = "GraphQL".into();
            let query = hoppscotch_tokens(required_string(
                &entry["query"],
                "Hoppscotch GraphQL query",
            )?);
            let variables = optional_string(&entry["variables"], "Hoppscotch GraphQL variables")?;
            if variables.trim().is_empty() {
                request.body = query;
            } else {
                let variables: Value = serde_json::from_str(variables)
                    .map_err(|_| "Invalid Hoppscotch GraphQL variables JSON")?;
                if !variables.is_object() {
                    return Err("Hoppscotch GraphQL variables must be an object".into());
                }
                request.body = hoppscotch_tokens(
                    &serde_json::json!({"query": query, "variables": variables}).to_string(),
                );
            }
        }
        check_url(&request.url)?;
        let auth = hoppscotch_auth(&entry["auth"], auth)?;
        if auth["authActive"] != false {
            match import_auth_type(auth, "authType")? {
                Some("basic") if !has_header(&request.headers, "authorization") => {
                    request.auth = basic_auth(&auth["username"], &auth["password"])?;
                }
                Some("bearer") if !has_header(&request.headers, "authorization") => {
                    request.auth = bearer_auth_with_prefix(
                        &auth["token"],
                        &auth["prefix"],
                        hoppscotch_tokens,
                    )?;
                }
                Some("api-key") => {
                    let location = match optional_string(&auth["addTo"], "API key destination")? {
                        "Query params" | "QUERY_PARAMS" => "query",
                        "" | "Headers" | "HEADERS" | "header" => "header",
                        _ => return Err("Unsupported Hoppscotch API key destination".into()),
                    };
                    import_api_key(
                        &mut request,
                        &auth["key"],
                        &auth["value"],
                        location,
                        hoppscotch_tokens,
                    )?;
                }
                None | Some("none" | "basic" | "bearer") => {}
                _ => return Err("Unsupported Hoppscotch authentication type".into()),
            }
        }
        requests.push(request);
    }
    Ok(())
}

fn rows<'a>(value: &'a Value, label: &str) -> Result<&'a [Value], String> {
    if value.is_null() {
        return Ok(&[]);
    }
    let values = array(value, label)?;
    if values.iter().any(|value| !value.is_object()) {
        return Err(format!("{label} must contain objects"));
    }
    Ok(values)
}

fn hoppscotch_headers<'a>(
    value: &'a Value,
    inherited: &[(bool, &'a Value)],
    keep_inactive: bool,
) -> Result<Vec<(bool, &'a Value)>, String> {
    let mut headers = Vec::new();
    for row in rows(value, "Hoppscotch headers")? {
        let active = import_flag(row, "active", true)?;
        if active || (keep_inactive && !empty_hoppscotch_row(row)) {
            headers.push((active, row));
        }
    }
    let keys: HashSet<_> = headers
        .iter()
        .filter(|(active, _)| *active)
        .map(|(_, row)| row)
        .filter_map(|row| row["key"].as_str().map(str::to_ascii_lowercase))
        .collect();
    headers.extend(inherited.iter().copied().filter(|(_, row)| {
        row["key"]
            .as_str()
            .is_some_and(|name| !keys.contains(&name.to_ascii_lowercase()))
    }));
    Ok(headers)
}

fn hoppscotch_auth<'a>(value: &'a Value, inherited: &'a Value) -> Result<&'a Value, String> {
    if import_flag(value, "authActive", true)?
        && (value.is_null() || value["authType"] == "inherit")
    {
        Ok(inherited)
    } else {
        Ok(value)
    }
}

fn empty_hoppscotch_row(row: &Value) -> bool {
    ["key", "value"]
        .into_iter()
        .all(|field| row[field].is_null() || row[field].as_str() == Some(""))
}

fn hoppscotch_endpoint_query(request: &mut Request, params: &Value) -> Result<(), String> {
    let mut declared = Vec::new();
    let mut hidden = Vec::new();
    let active = hoppscotch_query(params, &mut hidden, Some(&mut declared))?;
    if declared.is_empty() {
        return Ok(());
    }
    let inline = crate::model::query_delimiter(&request.url, &['?', '#'])?
        .is_some_and(|index| request.url.as_bytes()[index] == b'?');
    if inline {
        request.extract_query()?;
        let raw = request.rows(crate::model::RowKind::Query)?;
        request.query = if raw.is_empty() {
            active
        } else {
            crate::model::editor_query(reconcile_rows(raw, &declared, &mut hidden, "endpoint URL")?)
        };
    } else {
        request.query = active;
    }
    request.disabled_query = hidden;
    Ok(())
}

fn hoppscotch_query(
    value: &Value,
    disabled: &mut Vec<(usize, String)>,
    mut declared: Option<&mut Vec<Value>>,
) -> Result<String, String> {
    let mut pairs = Vec::new();
    for entry in rows(value, "Hoppscotch parameters")? {
        let active = import_flag(entry, "active", true)?;
        if !active && empty_hoppscotch_row(entry) {
            continue;
        }
        let name = hoppscotch_tokens(required_string(&entry["key"], "Hoppscotch parameter name")?);
        let value = hoppscotch_tokens(optional_string(
            &entry["value"],
            "Hoppscotch parameter value",
        )?);
        let pair = format!("{}={}", encoded_template(&name), encoded_template(&value));
        if let Some(declared) = declared.as_deref_mut() {
            declared.push(serde_json::json!({"key":name,"value":value}));
        }
        if active {
            pairs.push(pair);
        } else {
            disabled.push((pairs.len() + disabled.len(), pair));
        }
    }
    Ok(pairs.join("&"))
}

fn hoppscotch_tokens(mut source: &str) -> String {
    let mut output = String::new();
    while let Some((prefix, rest)) = source.split_once("<<") {
        let Some((key, suffix)) = rest.split_once(">>") else {
            break;
        };
        output.push_str(prefix);
        output.push_str(&format!("{{{{{key}}}}}"));
        source = suffix;
    }
    output.push_str(source);
    output
}

fn encoded_template(mut source: &str) -> String {
    let mut output = String::new();
    while let Some((prefix, rest)) = source.split_once("{{") {
        let Ok((key, suffix)) = crate::templates::split_template(rest) else {
            break;
        };
        output.push_str(&encoded(prefix));
        output.push_str(&format!("{{{{{key}}}}}"));
        source = suffix;
    }
    output.push_str(&encoded(source));
    output
}

const OPENAPI_FIXED_METHODS: [(&str, &str); 9] = [
    ("get", "GET"),
    ("put", "PUT"),
    ("post", "POST"),
    ("delete", "DELETE"),
    ("options", "OPTIONS"),
    ("head", "HEAD"),
    ("patch", "PATCH"),
    ("trace", "TRACE"),
    ("query", "QUERY"),
];

pub(crate) fn openapi_32(version: Option<&str>) -> bool {
    version
        .and_then(|version| version.strip_prefix("3.2."))
        .is_some_and(|patch| !patch.is_empty() && patch.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(crate) fn openapi_operations(
    item: &Value,
    supports_additional: bool,
) -> Result<Vec<(&str, &Value)>, String> {
    let item = item.as_object().ok_or("Path item must be an object")?;
    if !supports_additional
        && (item.contains_key("query") || item.contains_key("additionalOperations"))
    {
        return Err("query and additionalOperations require OpenAPI 3.2".into());
    }
    let mut operations = Vec::new();
    for (field, operation) in item {
        let Some((_, verb)) = OPENAPI_FIXED_METHODS
            .iter()
            .find(|(fixed, _)| field == fixed)
        else {
            continue;
        };
        if !operation.is_object() {
            return Err(format!("{field} operation must be an object"));
        }
        operations.push((*verb, operation));
    }
    if let Some(extra) = item.get("additionalOperations") {
        let extra = extra
            .as_object()
            .ok_or("additionalOperations must be an object")?;
        if extra.len() > 256 {
            return Err("OpenAPI path item exceeds 256 custom operations".into());
        }
        for (name, operation) in extra {
            let verb =
                method(name).map_err(|_| "additionalOperations contains an invalid HTTP method")?;
            if OPENAPI_FIXED_METHODS
                .iter()
                .any(|&(_, fixed)| verb == fixed)
            {
                return Err(format!(
                    "additionalOperations must use the fixed field for {verb}"
                ));
            }
            if !operation.is_object() {
                return Err(format!("additionalOperations {verb} must be an object"));
            }
            operations.push((verb, operation));
        }
    }
    Ok(operations)
}

pub(crate) fn validate_openapi_version(value: &Value) -> Result<(), String> {
    match (value.get("swagger"), value.get("openapi")) {
        (Some(version), None) if version.as_str() == Some("2.0") => Ok(()),
        (None, Some(version))
            if version.as_str().is_some_and(|version| {
                let mut parts = version.split('.');
                matches!(parts.next(), Some("3"))
                    && matches!(parts.next(), Some("0" | "1" | "2"))
                    && parts.next().is_some_and(|patch| {
                        !patch.is_empty() && patch.bytes().all(|byte| byte.is_ascii_digit())
                    })
                    && parts.next().is_none()
            }) =>
        {
            Ok(())
        }
        _ => Err("Expected Swagger 2.0 or OpenAPI 3.0, 3.1 or 3.2".into()),
    }
}

fn openapi(value: &Value, requests: &mut Vec<Request>, cancel: &AtomicBool) -> Result<(), String> {
    validate_openapi_version(value)?;
    let mut remaining = 32 * 1024 * 1024usize;
    let paths = value["paths"]
        .as_object()
        .ok_or("OpenAPI paths must be an object")?;
    let mut ids = HashSet::new();
    for (path, path_item) in paths {
        check_import(cancel)?;
        if path.starts_with("x-") {
            continue;
        }
        let path_variables = openapi_path_variables(path)?;
        let (scopes, operations) = openapi_path_operations(value, path_item)
            .map_err(|error| format!("OpenAPI path {path:?}: {error}"))?;
        for (verb, operation) in operations {
            check_import(cancel)?;
            let operation_id = operation["operationId"].as_str();
            if operation_id.is_some_and(|id| !ids.insert(id)) {
                return Err(format!("OpenAPI path {path:?}: duplicate operationId"));
            }
            let server = std::iter::once(operation)
                .chain(scopes.iter().copied())
                .chain(std::iter::once(value))
                .find_map(|scope| scope["servers"].as_array()?.first());
            let base = match server {
                Some(server) => server_url(server)?,
                None if value["swagger"] == "2.0" => swagger_base(value, operation)?,
                None => String::new(),
            };
            let mut request = Request::new();
            if let Some(title) = value["info"]["title"]
                .as_str()
                .filter(|title| valid_collection(title))
            {
                request.collection = title.into();
            }
            request.method = verb.into();
            request.name = operation["summary"]
                .as_str()
                .or(operation_id)
                .map_or_else(|| format!("{} {path}", request.method), str::to_owned);
            request.url = path.into();
            openapi_inputs(value, &scopes, operation, &path_variables, &mut request)
                .map_err(|error| format!("OpenAPI {verb} {path:?}: {error}"))?;
            request.url.insert_str(0, base.trim_end_matches('/'));
            openapi_security(value, operation, &mut request)?;
            for field in [
                &request.collection,
                &request.name,
                &request.method,
                &request.url,
                &request.headers,
                &request.query,
                &request.body,
                &request.auth,
            ] {
                remaining = remaining
                    .checked_sub(field.len())
                    .ok_or("Generated OpenAPI requests exceed 32 MiB")?;
            }
            if requests.len() == 10_000 {
                return Err("Imports support up to 10,000 requests".into());
            }
            requests.push(request);
        }
    }
    Ok(())
}

fn swagger_base(root: &Value, operation: &Value) -> Result<String, String> {
    let base = root["basePath"].as_str().unwrap_or("");
    if !base.is_empty() && !openapi_path_variables(base)?.is_empty() {
        return Err("Swagger basePath cannot contain template parameters".into());
    }
    let Some(host) = root.get("host") else {
        return Ok(base.into());
    };
    let host = required_string(host, "Swagger host")?;
    if host.chars().any(|ch| {
        ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '\\' | '@' | '?' | '#')
    }) {
        return Err("Swagger host must contain only a hostname and optional port".into());
    }
    let schemes = operation.get("schemes").or_else(|| root.get("schemes"));
    let scheme = match schemes {
        None => "https",
        Some(schemes) => array(schemes, "Swagger schemes")?
            .iter()
            .find_map(|scheme| {
                scheme
                    .as_str()
                    .filter(|scheme| matches!(*scheme, "http" | "https"))
            })
            .ok_or("Swagger requires an HTTP or HTTPS scheme for import")?,
    };
    server_url(&serde_json::json!({"url":format!("{scheme}://{host}{base}")}))
}

pub(crate) fn openapi_path_operations<'a>(
    root: &'a Value,
    path_item: &'a Value,
) -> Result<(Vec<&'a Value>, Vec<(&'a str, &'a Value)>), String> {
    let scopes = reference_chain(root, path_item)?;
    let supports_additional = openapi_32(root["openapi"].as_str());
    let mut operations: Vec<(&str, &Value)> = Vec::new();
    for scope in scopes.iter().rev() {
        for (verb, operation) in openapi_operations(scope, supports_additional)? {
            if let Some((_, previous)) = operations.iter_mut().find(|(name, _)| *name == verb) {
                *previous = operation;
            } else {
                if operations.len() == 256 {
                    return Err("OpenAPI path item exceeds 256 operations".into());
                }
                operations.push((verb, operation));
            }
        }
    }
    Ok((scopes, operations))
}

pub(crate) fn openapi_path_variables(path: &str) -> Result<HashSet<&str>, String> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || !valid_percent_escapes(path)
        || path.chars().any(|character| {
            character.is_whitespace()
                || character.is_control()
                || matches!(character, '?' | '#' | '\\')
        })
    {
        return Err(format!("Invalid OpenAPI path template {path:?}"));
    }
    let mut variables = HashSet::new();
    let mut rest = path;
    while let Some((prefix, suffix)) = rest.split_once('{') {
        let (name, remaining) = suffix
            .split_once('}')
            .ok_or("Unclosed OpenAPI path template")?;
        if prefix.contains('}') || name.is_empty() || name.contains(['{', '/']) {
            return Err("Malformed OpenAPI path template variable".into());
        }
        variables.insert(name);
        rest = remaining;
    }
    if rest.contains('}') {
        return Err("Unmatched closing brace in OpenAPI path template".into());
    }
    Ok(variables)
}

enum SecurityScheme<'a> {
    Basic,
    Bearer,
    ApiKey { location: &'a str, name: &'a Value },
}

impl SecurityScheme<'_> {
    fn variable_suffix(&self) -> &'static str {
        match self {
            Self::Basic => "CREDENTIALS",
            Self::Bearer => "TOKEN",
            Self::ApiKey { .. } => "KEY",
        }
    }

    fn target(&self) -> Result<(&str, String), String> {
        match self {
            Self::Basic | Self::Bearer => Ok(("header", "authorization".into())),
            Self::ApiKey { location, name } => {
                let name = required_string(name, "OpenAPI API key name")?;
                if name.len() > 256
                    || name.chars().any(char::is_control)
                    || name.contains(['{', '}'])
                {
                    return Err("Invalid OpenAPI API key name".into());
                }
                if matches!(*location, "header" | "cookie") {
                    method(name).map_err(|_| "Invalid OpenAPI API key header or cookie name")?;
                }
                if *location == "header" && name.eq_ignore_ascii_case("proxy-authorization") {
                    return Err("OpenAPI API keys cannot supply proxy credentials".into());
                }
                Ok((
                    location,
                    if *location == "header" {
                        name.to_ascii_lowercase()
                    } else {
                        name.into()
                    },
                ))
            }
        }
    }
}

fn openapi_security(root: &Value, operation: &Value, request: &mut Request) -> Result<(), String> {
    let Some(security) = operation.get("security").or_else(|| root.get("security")) else {
        return Ok(());
    };
    let alternatives = array(security, "OpenAPI security requirements")?;
    if alternatives.len() > 64 {
        return Err("OpenAPI security has more than 64 alternatives".into());
    }
    if alternatives.is_empty()
        || alternatives
            .iter()
            .any(|item| item.as_object().is_some_and(serde_json::Map::is_empty))
    {
        return Ok(());
    }
    let definitions = if root["swagger"] == "2.0" {
        &root["securityDefinitions"]
    } else {
        &root["components"]["securitySchemes"]
    };
    let mut conflicting = false;
    for alternative in alternatives {
        let member_names = alternative
            .as_object()
            .ok_or("An OpenAPI security alternative must be an object")?;
        if member_names.len() > 32 {
            return Err("OpenAPI security alternative has more than 32 schemes".into());
        }
        let mut schemes = Vec::new();
        let mut supported = true;
        for (name, scopes) in member_names {
            if !scopes
                .as_array()
                .is_some_and(|scopes| scopes.iter().all(Value::is_string))
            {
                return Err("OpenAPI security scopes must be a list of strings".into());
            }
            let definition = definitions
                .get(name)
                .ok_or("OpenAPI security references an unknown scheme")?;
            let definition = local_reference(root, definition)?;
            let scheme = match definition["type"].as_str() {
                Some("basic") if root["swagger"] == "2.0" => SecurityScheme::Basic,
                Some("http")
                    if definition["scheme"]
                        .as_str()
                        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("basic")) =>
                {
                    SecurityScheme::Basic
                }
                Some("http")
                    if definition["scheme"]
                        .as_str()
                        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("bearer")) =>
                {
                    SecurityScheme::Bearer
                }
                Some("apiKey") => SecurityScheme::ApiKey {
                    location: match definition["in"].as_str() {
                        Some(location @ ("header" | "query" | "cookie")) => location,
                        _ => {
                            return Err(
                                "OpenAPI API key requires a header, query, or cookie location"
                                    .into(),
                            );
                        }
                    },
                    name: &definition["name"],
                },
                _ => {
                    supported = false;
                    continue;
                }
            };
            schemes.push((name.as_str(), scheme));
        }
        if !supported {
            continue;
        }
        let mut targets = HashSet::new();
        let mut repeated = false;
        for (_, scheme) in &schemes {
            let (place, name) = scheme.target()?;
            if !targets.insert((place, name)) {
                repeated = true;
            }
        }
        if repeated
            || (targets.contains(&("header", "cookie".into()))
                && targets.iter().any(|(place, _)| *place == "cookie"))
        {
            conflicting = true;
            continue;
        }
        for (source_name, scheme) in schemes {
            let variable = security_variable(definitions, source_name, scheme.variable_suffix());
            let placeholder = format!("{{{{ {variable} }}}}");
            match scheme {
                SecurityScheme::Basic | SecurityScheme::Bearer => {
                    if !has_header(&request.headers, "authorization") {
                        let prefix = if matches!(scheme, SecurityScheme::Basic) {
                            "Basic"
                        } else {
                            "Bearer"
                        };
                        request.auth = format!("{prefix} {placeholder}");
                    }
                }
                SecurityScheme::ApiKey {
                    location: "cookie",
                    name,
                } => {
                    let name = required_string(name, "OpenAPI API key cookie name")?;
                    let value = encoded_api_key_component(&placeholder)?;
                    add_security_cookie(&mut request.headers, name, &value)?;
                }
                SecurityScheme::ApiKey { location, name } => {
                    import_api_key(
                        request,
                        name,
                        &Value::String(placeholder),
                        location,
                        str::to_owned,
                    )?;
                }
            }
        }
        return Ok(());
    }
    if conflicting {
        return Err("OpenAPI security schemes target the same header, query key, or cookie".into());
    }
    Err("Unsupported required OpenAPI security. Supply a supported security alternative.".into())
}

fn security_variable(definitions: &Value, name: &str, suffix: &str) -> String {
    let normalize = |name: &str| {
        name.chars()
            .take(72)
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    let normalized = normalize(name);
    if definitions.as_object().is_some_and(|schemes| {
        schemes
            .keys()
            .any(|key| key != name && normalize(key) == normalized)
    }) {
        use sha2::Digest;
        let hash = format!("{:x}", sha2::Sha256::digest(name.as_bytes()));
        format!("OPENAPI_{normalized}_{}_{suffix}", &hash[..8])
    } else {
        format!("OPENAPI_{normalized}_{suffix}")
    }
}

fn add_security_cookie(headers: &mut String, name: &str, value: &str) -> Result<(), String> {
    let mut matching_line = None;
    let mut offset = 0;
    for line in headers.split_inclusive('\n') {
        if let Some((header, cookies)) = line.trim_end_matches('\n').split_once(':')
            && header.trim().eq_ignore_ascii_case("cookie")
        {
            for cookie in cookies.trim().split(';') {
                let Some((existing, _)) = cookie.trim().split_once('=') else {
                    return Ok(());
                };
                if existing == name {
                    return Ok(());
                }
            }
            matching_line = Some(offset + line.trim_end_matches('\n').len());
        }
        offset += line.len();
    }
    if let Some(position) = matching_line {
        headers.insert_str(position, &format!("; {name}={value}"));
        Ok(())
    } else {
        push_header(headers, "Cookie", &format!("{name}={value}"))
    }
}

fn reference_target<'a>(root: &'a Value, reference: &Value) -> Result<&'a Value, String> {
    let reference = required_string(reference, "OpenAPI reference")?;
    let pointer = reference
        .strip_prefix('#')
        .filter(|pointer| pointer.starts_with('/'))
        .ok_or("Only local OpenAPI JSON Pointer references are supported")?;
    for (index, byte) in pointer.bytes().enumerate() {
        if byte == b'%'
            && !pointer
                .as_bytes()
                .get(index + 1..index + 3)
                .is_some_and(|bytes| bytes.iter().all(u8::is_ascii_hexdigit))
        {
            return Err("Invalid percent escape in OpenAPI reference".into());
        }
    }
    let decoded = percent_encoding::percent_decode_str(pointer)
        .decode_utf8()
        .map_err(|_| "OpenAPI reference is not UTF-8")?;
    if decoded
        .split('~')
        .skip(1)
        .any(|part| !part.starts_with(['0', '1']))
    {
        return Err("Invalid JSON Pointer escape in OpenAPI reference".into());
    }
    root.pointer(&decoded)
        .ok_or_else(|| "OpenAPI local reference was not found".into())
}

fn reference_chain<'a>(root: &'a Value, mut node: &'a Value) -> Result<Vec<&'a Value>, String> {
    let mut nodes = vec![node];
    while let Some(reference) = node.get("$ref") {
        node = reference_target(root, reference)?;
        if nodes.len() > 32 || nodes.iter().any(|previous| std::ptr::eq(*previous, node)) {
            return Err("OpenAPI reference chain is circular or too deep".into());
        }
        nodes.push(node);
    }
    Ok(nodes)
}

fn local_reference<'a>(root: &'a Value, node: &'a Value) -> Result<&'a Value, String> {
    let nodes = reference_chain(root, node)?;
    Ok(nodes.last().copied().unwrap_or(node))
}

fn server_url(server: &Value) -> Result<String, String> {
    let mut template = required_string(&server["url"], "OpenAPI server URL")?;
    let mut url = String::new();
    while let Some((prefix, remainder)) = template.split_once('{') {
        let (name, suffix) = remainder
            .split_once('}')
            .ok_or("Unclosed OpenAPI server variable")?;
        if name.is_empty() || name.contains('{') || prefix.contains('}') {
            return Err("Malformed OpenAPI server variable".into());
        }
        let variable = server["variables"]
            .get(name)
            .ok_or("OpenAPI server URL uses an undeclared variable")?;
        let default = variable["default"]
            .as_str()
            .ok_or("OpenAPI server variable requires a string default")?;
        if let Some(options) = variable.get("enum") {
            let values = array(options, "OpenAPI server variable enum")?;
            if values.iter().any(|value| !value.is_string())
                || !values.iter().any(|value| value.as_str() == Some(default))
            {
                return Err("OpenAPI server variable default must be in its enum".into());
            }
        }
        url.push_str(prefix);
        url.push_str(default);
        template = suffix;
        if url.len() > 16 * 1024 {
            return Err("Expanded OpenAPI server URL exceeds 16 KiB".into());
        }
    }
    url.push_str(template);
    if url.is_empty()
        || !valid_percent_escapes(&url)
        || url.len() > 16 * 1024
        || url.chars().any(|character| {
            character.is_whitespace()
                || character.is_control()
                || matches!(
                    character,
                    '?' | '#' | '{' | '}' | '\\' | '"' | '<' | '>' | '\u{60}'
                )
        })
    {
        return Err("Invalid expanded OpenAPI server URL".into());
    }
    let absolute = if url.starts_with("//") {
        Some(url::Url::parse(&format!("https:{url}")))
    } else if url.split('/').next().is_some_and(|part| part.contains(':')) {
        Some(url::Url::parse(&url))
    } else {
        None
    };
    if let Some(absolute) = absolute {
        let absolute = absolute.map_err(|_| "Invalid absolute OpenAPI server URL")?;
        if !matches!(absolute.scheme(), "http" | "https")
            || absolute.host_str().is_none()
            || !absolute.username().is_empty()
            || absolute.password().is_some()
        {
            return Err("OpenAPI server URL must use HTTP(S) without credentials".into());
        }
    }
    Ok(url)
}

fn parameter_flag(node: &Value, key: &str, default: bool) -> Result<bool, String> {
    match node.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("OpenAPI {key} must be a boolean")),
    }
}

type OpenApiParameter<'a> = (&'a str, &'a str, &'a Value);

fn openapi_parameters<'a>(
    root: &'a Value,
    path_scopes: &[&'a Value],
    operation: &'a Value,
) -> Result<Vec<OpenApiParameter<'a>>, String> {
    let mut parameters: Vec<OpenApiParameter<'a>> = Vec::new();
    let mut indexes = HashMap::new();
    for scope in path_scopes
        .iter()
        .rev()
        .copied()
        .chain(std::iter::once(operation))
    {
        if let Some(values) = scope.get("parameters") {
            let values = array(values, "OpenAPI parameters")?;
            if values.len() > 256 {
                return Err("OpenAPI parameter list exceeds 256 entries".into());
            }
            let mut names = HashSet::new();
            for parameter in values {
                let parameter = local_reference(root, parameter)?;
                let location = required_string(&parameter["in"], "OpenAPI parameter location")?;
                let name = required_string(&parameter["name"], "OpenAPI parameter name")?;
                let comparison = if location == "header" {
                    name.to_ascii_lowercase()
                } else {
                    name.to_owned()
                };
                let key = (location, comparison);
                if !names.insert(key.clone()) {
                    return Err(format!("Duplicate OpenAPI {location} parameter {name:?}"));
                }
                if let Some(&index) = indexes.get(&key) {
                    parameters[index] = (location, name, parameter);
                } else {
                    if parameters.len() == 256 {
                        return Err("OpenAPI operation exceeds 256 parameters".into());
                    }
                    indexes.insert(key, parameters.len());
                    parameters.push((location, name, parameter));
                }
            }
        }
    }
    Ok(parameters)
}

fn validate_openapi_bindings(
    parameters: &[OpenApiParameter<'_>],
    path_variables: &HashSet<&str>,
) -> Result<(), String> {
    let mut bound = HashSet::new();
    for (location, name, parameter) in parameters {
        if *location == "path" {
            if parameter["required"] != true || !path_variables.contains(name) {
                return Err(format!(
                    "OpenAPI path parameter {name:?} must be required and match the template"
                ));
            }
            bound.insert(*name);
        }
    }
    if let Some(missing) = path_variables
        .iter()
        .copied()
        .filter(|name| !bound.contains(*name))
        .min()
    {
        return Err(format!("Missing OpenAPI template parameter {missing:?}"));
    }
    Ok(())
}

pub(crate) fn lint_openapi_operation(
    root: &Value,
    path_scopes: &[&Value],
    operation: &Value,
    path_variables: Option<&HashSet<&str>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    check_import(cancel)?;
    let parameters = openapi_parameters(root, path_scopes, operation)?;
    if let Some(path_variables) = path_variables {
        validate_openapi_bindings(&parameters, path_variables)?;
    }
    let mut schemas = HashSet::new();
    for (_, _, parameter) in &parameters {
        if let Some(schema) = parameter
            .get("schema")
            .or_else(|| root.get("swagger").map(|_| *parameter))
        {
            lint_schema_references(root, schema, &mut schemas, 0, cancel)?;
        }
    }
    let body = operation
        .get("requestBody")
        .map(|body| local_reference(root, body))
        .transpose()?;
    if body.is_some_and(|body| !body["content"].is_object()) {
        return Err("OpenAPI requestBody requires content".into());
    }
    for content in parameters
        .iter()
        .filter_map(|(_, _, node)| node.get("content"))
        .chain(body.and_then(|body| body.get("content")))
    {
        lint_content_references(root, content, &mut schemas, cancel)?;
    }
    if let Some(responses) = operation.get("responses") {
        let responses = responses
            .as_object()
            .ok_or("OpenAPI responses must be an object")?;
        if responses.len() > 256 {
            return Err("OpenAPI operation exceeds 256 responses".into());
        }
        let mut checked_responses = HashSet::new();
        let mut checked_headers = HashSet::new();
        for (code, response) in responses {
            if code.starts_with("x-") {
                continue;
            }
            check_import(cancel)?;
            let response = local_reference(root, response)?;
            if !response.is_object() {
                return Err("OpenAPI response must resolve to an object".into());
            }
            if !checked_responses.insert(response as *const Value) {
                continue;
            }
            if checked_responses.len() + checked_headers.len() > 4096 {
                return Err("OpenAPI response reference checks exceed 4096 objects".into());
            }
            if let Some(schema) = response.get("schema") {
                lint_schema_references(root, schema, &mut schemas, 0, cancel)?;
            }
            if let Some(content) = response.get("content") {
                lint_content_references(root, content, &mut schemas, cancel)?;
            }
            if let Some(headers) = response.get("headers") {
                let headers = headers
                    .as_object()
                    .ok_or("OpenAPI response headers must be an object")?;
                if headers.len() > 256 {
                    return Err("OpenAPI response exceeds 256 headers".into());
                }
                for header in headers.values() {
                    check_import(cancel)?;
                    let header = local_reference(root, header)?;
                    if !header.is_object() {
                        return Err("OpenAPI response header must resolve to an object".into());
                    }
                    if !checked_headers.insert(header as *const Value) {
                        continue;
                    }
                    if checked_responses.len() + checked_headers.len() > 4096 {
                        return Err("OpenAPI response reference checks exceed 4096 objects".into());
                    }
                    if let Some(schema) = header
                        .get("schema")
                        .or_else(|| root.get("swagger").map(|_| header))
                    {
                        lint_schema_references(root, schema, &mut schemas, 0, cancel)?;
                    }
                    if let Some(content) = header.get("content") {
                        lint_content_references(root, content, &mut schemas, cancel)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn lint_content_references(
    root: &Value,
    content: &Value,
    schemas: &mut HashSet<*const Value>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let media_types = content
        .as_object()
        .ok_or("OpenAPI content must be an object")?;
    if media_types.len() > 256 {
        return Err("OpenAPI content exceeds 256 media types".into());
    }
    for (mime, media) in media_types {
        check_import(cancel)?;
        media_essence(mime)?;
        let media = openapi_media_reference(root, media)?;
        if let Some(schema) = media.get("schema") {
            lint_schema_references(root, schema, schemas, 0, cancel)?;
        }
    }
    Ok(())
}

fn lint_schema_references(
    root: &Value,
    schema: &Value,
    seen: &mut HashSet<*const Value>,
    depth: usize,
    cancel: &AtomicBool,
) -> Result<(), String> {
    check_import(cancel)?;
    if !seen.insert(schema) {
        return Ok(());
    }
    if seen.len() > 4096 || depth > 96 {
        return Err("OpenAPI schema reference checks exceed 4096 nodes or 96 levels".into());
    }
    if let Some(reference) = schema.get("$ref") {
        let target = reference_target(root, reference)?;
        if !target.is_object() && !(schema_siblings(root) && target.is_boolean()) {
            return Err("OpenAPI schema reference must target a schema".into());
        }
        lint_schema_references(root, target, seen, depth + 1, cancel)?;
        if !schema_siblings(root) {
            return Ok(());
        }
    }
    for (keyword, value) in schema.as_object().into_iter().flatten() {
        match keyword.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas"
            | "dependencies" => {
                for child in value.as_object().into_iter().flat_map(|map| map.values()) {
                    lint_schema_references(root, child, seen, depth + 1, cancel)?;
                }
            }
            "items" | "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                if let Some(children) = value.as_array() {
                    for child in children {
                        lint_schema_references(root, child, seen, depth + 1, cancel)?;
                    }
                } else {
                    lint_schema_references(root, value, seen, depth + 1, cancel)?;
                }
            }
            "additionalProperties"
            | "additionalItems"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "propertyNames"
            | "contains"
            | "contentSchema"
            | "not"
            | "if"
            | "then"
            | "else" => lint_schema_references(root, value, seen, depth + 1, cancel)?,
            _ => {}
        }
    }
    Ok(())
}

fn openapi_inputs<'a>(
    root: &'a Value,
    path_scopes: &[&'a Value],
    operation: &'a Value,
    path_variables: &HashSet<&str>,
    request: &mut Request,
) -> Result<(), String> {
    let parameters = openapi_parameters(root, path_scopes, operation)?;
    validate_openapi_bindings(&parameters, path_variables)?;
    let mut query_pairs = Vec::new();
    let mut cookie_pairs = Vec::new();
    let mut form_fields = Vec::new();
    let mut budget = 2000;
    let mut raw_query = None;
    let mut swagger_body_parameter = None;
    if parameters
        .iter()
        .any(|(location, _, _)| *location == "querystring")
        && (parameters
            .iter()
            .any(|(location, _, _)| *location == "query")
            || !openapi_32(root["openapi"].as_str()))
    {
        return Err(
            "OpenAPI querystring requires 3.2 and cannot be combined with query parameters".into(),
        );
    }
    for (location, name, parameter) in parameters {
        if location == "querystring" {
            if raw_query.is_some() {
                return Err("OpenAPI operation has more than one querystring parameter".into());
            }
            raw_query = Some(querystring_parameter(root, parameter, &mut budget)?);
            continue;
        }
        let content_based = parameter.get("content").is_some();
        if content_based
            && (root.get("swagger").is_some()
                || parameter.get("schema").is_some()
                || parameter.get("style").is_some()
                || parameter.get("explode").is_some()
                || parameter.get("allowReserved").is_some())
        {
            return Err(
                "OpenAPI parameter content cannot be combined with schema or serialization options"
                    .into(),
            );
        }
        if let Some(raw) = serialized_example(root, parameter)? {
            match location {
                "path" if valid_wire_query(raw) && !raw.contains(['/', '?']) => {
                    request.url = request.url.replace(&format!("{{{name}}}"), raw);
                }
                "query" if valid_wire_query(raw) => query_pairs.push(raw.into()),
                "header" => push_header(&mut request.headers, name, raw)?,
                "cookie" if !raw.contains(['\r', '\n', '\0']) => cookie_pairs.push(raw.into()),
                _ => return Err(format!("Invalid serialized OpenAPI {location} example")),
            }
            continue;
        }
        let value = if content_based {
            parameter_content(root, parameter, &mut budget)?
        } else {
            let shape = parameter.get("schema").unwrap_or(parameter);
            match example(root, parameter)? {
                Some(value) => check_example(root, shape, value)?,
                None => sample(root, shape, 0, &mut budget)?,
            }
        };
        let style = parameter["style"].as_str().unwrap_or(match location {
            "query" | "cookie" => "form",
            _ => "simple",
        });
        let explode = parameter_flag(
            parameter,
            "explode",
            matches!(style, "form" | "cookie") && root.get("swagger").is_none(),
        )?;
        let reserved = parameter_flag(parameter, "allowReserved", false)?;
        match location {
            "path" => {
                let replacement = path_parameter(
                    name,
                    &value,
                    style,
                    explode,
                    reserved,
                    parameter["collectionFormat"].as_str(),
                )?;
                request.url = request.url.replace(&format!("{{{name}}}"), &replacement);
            }
            "query" => query_pairs.extend(parameter_query(
                name,
                &value,
                style,
                explode,
                parameter["collectionFormat"].as_str(),
                reserved,
            )?),
            "header" => {
                if style != "simple" {
                    return Err("OpenAPI header parameters require simple style".into());
                }
                let value = if let Some(format) = parameter["collectionFormat"].as_str() {
                    let delimiter = collection_delimiter(format, false)?;
                    value
                        .as_array()
                        .ok_or("OpenAPI header collectionFormat requires an array")?
                        .iter()
                        .map(sample_text)
                        .collect::<Vec<_>>()
                        .join(delimiter)
                } else {
                    simple_sample(&value, explode, |value| value)
                };
                push_header(&mut request.headers, name, &value)?;
            }
            "cookie" => match style {
                "form" => cookie_pairs
                    .extend(parameter_query(name, &value, "form", explode, None, false)?),
                "cookie" if openapi_32(root["openapi"].as_str()) => {
                    cookie_pairs.extend(cookie_parameter(name, &value, explode)?)
                }
                _ => return Err("Unsupported OpenAPI cookie parameter style".into()),
            },
            "formData" => form_fields.push((name, value, parameter)),
            "body" => {
                if root["swagger"] == "2.0" {
                    if swagger_body_parameter.replace((parameter, value)).is_some() {
                        return Err("Swagger operation has more than one body parameter".into());
                    }
                } else {
                    request.body = value.to_string();
                    request.body_mode = "json".into();
                }
            }
            _ => {
                return Err(format!(
                    "Unsupported OpenAPI parameter location: {location}"
                ));
            }
        }
    }
    request.query = raw_query.unwrap_or_else(|| query_pairs.join("&"));
    if !cookie_pairs.is_empty() && !has_header(&request.headers, "cookie") {
        push_header(&mut request.headers, "Cookie", &cookie_pairs.join("; "))?;
    }
    if !form_fields.is_empty() {
        if swagger_body_parameter.is_some() {
            return Err("Swagger operation cannot combine body and formData parameters".into());
        }
        let multipart = operation["consumes"]
            .as_array()
            .or_else(|| root["consumes"].as_array())
            .is_some_and(|mimes| mimes.iter().any(|mime| mime == "multipart/form-data"));
        if multipart {
            let mut parts = Vec::new();
            for (name, value, schema) in &form_fields {
                multipart_field(
                    root,
                    &mut parts,
                    name,
                    value,
                    schema,
                    &Value::Null,
                    &mut budget,
                )?;
            }
            set_multipart(request, parts)?;
        } else {
            let mut pairs = Vec::new();
            for (name, value, param) in &form_fields {
                pairs.extend(parameter_query(
                    name,
                    value,
                    "form",
                    false,
                    param["collectionFormat"].as_str(),
                    false,
                )?);
            }
            request.body = pairs.join("&");
            request.body_mode = "form".into();
        }
    }
    if let Some((parameter, value)) = swagger_body_parameter {
        let mime = swagger_body(root, operation, parameter, value, request)?;
        if let Some(mime) = mime
            && !has_header(&request.headers, "content-type")
        {
            push_header(&mut request.headers, "Content-Type", mime)?;
        }
    }
    if let Some(body) = operation.get("requestBody") {
        let body = local_reference(root, body)?;
        let content = body["content"]
            .as_object()
            .ok_or("OpenAPI requestBody requires content")?;
        if content.len() > 256 {
            return Err("OpenAPI content exceeds 256 media types".into());
        }
        let mut selected: Option<(u8, &String, String, &Value)> = None;
        for (wire_type, media) in content {
            let mime = media_essence(wire_type)?;
            let rank = match mime.as_str() {
                "application/json" => 0,
                _ if json_media_type(&mime) => 1,
                "multipart/form-data" => 2,
                "application/x-www-form-urlencoded" => 3,
                "application/xml" | "application/octet-stream" => 4,
                _ if mime.ends_with("+xml") || mime.starts_with("text/") && !mime.contains('*') => {
                    4
                }
                _ => continue,
            };
            if selected
                .as_ref()
                .is_none_or(|(previous, ..)| rank < *previous)
            {
                selected = Some((rank, wire_type, mime, media));
            }
        }
        if let Some((_, wire_type, mime, media)) = selected {
            let media = openapi_media_reference(root, media)?;
            if let Some(raw) = serialized_example(root, media)? {
                match mime.as_str() {
                    "multipart/form-data" => {
                        return Err(
                            "OpenAPI serialized multipart requires a structured data example"
                                .into(),
                        );
                    }
                    "application/x-www-form-urlencoded" => {
                        if !valid_wire_query(raw) {
                            return Err("Invalid serialized OpenAPI form body".into());
                        }
                        request.body = raw.into();
                        request.body_mode = "form".into();
                    }
                    "application/octet-stream" => {
                        request.body = STANDARD.encode(raw.as_bytes());
                        request.body_mode = "binary".into();
                    }
                    _ if json_media_type(&mime) => {
                        let value = serde_json::from_str(raw)
                            .map_err(|_| "Invalid serialized OpenAPI JSON body")?;
                        check_example(root, &media["schema"], value)?;
                        request.body = raw.into();
                        request.body_mode = "json".into();
                    }
                    _ => {
                        request.body = raw.into();
                    }
                }
                if !has_header(&request.headers, "content-type") {
                    push_header(&mut request.headers, "Content-Type", wire_type)?;
                }
                return Ok(());
            }
            let value = match example(root, media)? {
                Some(value) => check_example(root, &media["schema"], value)?,
                None if media["schema"].is_null() => return Ok(()),
                None => sample(root, &media["schema"], 0, &mut budget)?,
            };
            if mime == "multipart/form-data" {
                let fields = value
                    .as_object()
                    .ok_or("OpenAPI multipart schema must produce an object")?;
                let mut parts = Vec::new();
                for (name, field_value) in fields {
                    let schema = schema_property(root, &media["schema"], name, &value, 0)?
                        .unwrap_or(&Value::Null);
                    multipart_field(
                        root,
                        &mut parts,
                        name,
                        field_value,
                        schema,
                        &media["encoding"][name],
                        &mut budget,
                    )?;
                }
                set_multipart(request, parts)?;
                return Ok(());
            } else if mime == "application/x-www-form-urlencoded" {
                let fields = value
                    .as_object()
                    .ok_or("OpenAPI form schema must produce an object")?;
                request.body = form_example(fields, &media["encoding"])?;
                request.body_mode = "form".into();
            } else if json_media_type(&mime) {
                request.body = value.to_string();
                request.body_mode = "json".into();
            } else if mime == "application/octet-stream" {
                request.body = STANDARD.encode(binary_example(root, &value, &media["schema"])?);
                request.body_mode = "binary".into();
            } else {
                request.body = value
                    .as_str()
                    .ok_or("OpenAPI text or XML body requires a serialized text example")?
                    .into();
            }
            if (!request.body.is_empty() || request.body_mode == "binary")
                && !has_header(&request.headers, "content-type")
            {
                push_header(&mut request.headers, "Content-Type", wire_type)?;
            }
        } else {
            return Err("OpenAPI requestBody has no supported concrete media type".into());
        }
    }
    Ok(())
}

fn swagger_body<'a>(
    root: &'a Value,
    operation: &'a Value,
    parameter: &Value,
    value: Value,
    request: &mut Request,
) -> Result<Option<&'a str>, String> {
    let mut selected: Option<(u8, &str, String)> = None;
    if let Some(consumes) = operation.get("consumes").or_else(|| root.get("consumes")) {
        let types = array(consumes, "Swagger consumes")?;
        if types.len() > 256 {
            return Err("Swagger consumes exceeds 256 media types".into());
        }
        for item in types {
            let wire_type = required_string(item, "Swagger consumes media type")?;
            let mime = media_essence(wire_type)?;
            if mime.contains('*') {
                continue;
            }
            let rank = match mime.as_str() {
                "application/json" => 0,
                _ if json_media_type(&mime) => 1,
                "application/xml" | "application/octet-stream" => 2,
                _ if mime.ends_with("+xml") || mime.starts_with("text/") => 2,
                _ => continue,
            };
            if selected
                .as_ref()
                .is_none_or(|(previous, ..)| rank < *previous)
            {
                selected = Some((rank, wire_type, mime));
            }
        }
        if !types.is_empty() && selected.is_none() {
            return Err("Swagger body has no supported concrete consumes media type".into());
        }
    }
    let mime = selected
        .as_ref()
        .map_or("application/json", |(_, _, mime)| mime);
    let (body, mode) = match mime {
        _ if json_media_type(mime) => (value.to_string(), "json"),
        "application/octet-stream" => (
            STANDARD.encode(binary_example(root, &value, &parameter["schema"])?),
            "binary",
        ),
        _ => (
            value
                .as_str()
                .ok_or("Swagger text or XML body requires a serialized text example")?
                .to_owned(),
            "text",
        ),
    };
    request.body = body;
    request.body_mode = mode.into();
    Ok(selected.map(|(_, wire_type, _)| wire_type))
}

fn parameter_content(root: &Value, parameter: &Value, budget: &mut usize) -> Result<Value, String> {
    let content = parameter["content"]
        .as_object()
        .ok_or("Invalid OpenAPI parameter content")?;
    if content.len() != 1 {
        return Err("OpenAPI parameter content requires exactly one media type".into());
    }
    let (mime, media) = content
        .iter()
        .next()
        .ok_or("OpenAPI parameter is missing its media type")?;
    let mime = media_essence(mime)?;
    let media = openapi_media_reference(root, media)?;
    if let Some(raw) = serialized_example(root, media)? {
        if json_media_type(&mime) {
            let value = serde_json::from_str(raw)
                .map_err(|_| "Invalid serialized JSON for OpenAPI parameter")?;
            check_example(root, &media["schema"], value)?;
        }
        return Ok(Value::String(raw.into()));
    }
    let example = match example(root, parameter)? {
        Some(value) => Some(value),
        None => example(root, media)?,
    };
    let value = match example {
        Some(value) => check_example(root, &media["schema"], value)?,
        None => sample(root, &media["schema"], 0, budget)?,
    };
    if json_media_type(&mime) {
        Ok(Value::String(value.to_string()))
    } else {
        value
            .as_str()
            .ok_or("Non-JSON OpenAPI parameter content requires text")?;
        Ok(value)
    }
}

fn querystring_parameter(
    root: &Value,
    parameter: &Value,
    budget: &mut usize,
) -> Result<String, String> {
    if ["schema", "style", "explode", "allowReserved"]
        .iter()
        .any(|key| parameter.get(key).is_some())
    {
        return Err(
            "OpenAPI querystring requires content without schema or style on the parameter".into(),
        );
    }
    let content = parameter["content"]
        .as_object()
        .filter(|content| content.len() == 1)
        .ok_or("OpenAPI querystring requires exactly one content media type")?;
    let (mime, media) = content
        .iter()
        .next()
        .ok_or("OpenAPI querystring is missing content")?;
    let mime = media_essence(mime)?;
    let media = openapi_media_reference(root, media)?;
    let form = mime == "application/x-www-form-urlencoded";
    let raw = if let Some(value) = serialized_example(root, parameter)? {
        value.to_owned()
    } else if let Some(value) = serialized_example(root, media)? {
        if form {
            value.to_owned()
        } else {
            encoded(value)
        }
    } else {
        let example = match example(root, parameter)? {
            Some(value) => Some(value),
            None => example(root, media)?,
        };
        let value = match example {
            Some(value) => check_example(root, &media["schema"], value)?,
            None => sample(root, &media["schema"], 0, budget)?,
        };
        if form {
            let fields = value
                .as_object()
                .ok_or("OpenAPI form querystring must produce an object")?;
            form_example(fields, &media["encoding"])?
        } else if json_media_type(&mime) {
            encoded(&value.to_string())
        } else {
            encoded(
                value
                    .as_str()
                    .ok_or("Non-JSON OpenAPI querystring content requires text")?,
            )
        }
    };
    if !valid_wire_query(&raw) {
        return Err("Invalid serialized OpenAPI querystring".into());
    }
    Ok(raw)
}

fn valid_wire_query(raw: &str) -> bool {
    raw.len() <= 1024 * 1024
        && valid_percent_escapes(raw)
        && !raw.starts_with('?')
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~%:/?@!$&'()*+,;=".contains(&byte))
}

fn serialized_example<'a>(root: &'a Value, scope: &'a Value) -> Result<Option<&'a str>, String> {
    if !openapi_32(root["openapi"].as_str()) {
        return Ok(None);
    }
    if let Some(examples) = scope["examples"].as_object() {
        for example in examples.values() {
            let example = local_reference(root, example)?;
            if let Some(value) = example.get("serializedValue") {
                return value
                    .as_str()
                    .map(Some)
                    .ok_or_else(|| "OpenAPI serializedValue must be text".into());
            }
        }
    }
    Ok(None)
}

fn media_essence(value: &str) -> Result<String, String> {
    let mime = value.split(';').next().unwrap_or_default().trim();
    if value.chars().any(char::is_control)
        || !mime
            .split_once('/')
            .is_some_and(|(kind, subtype)| method(kind).is_ok() && method(subtype).is_ok())
    {
        return Err("Invalid OpenAPI media type".into());
    }
    Ok(mime.to_ascii_lowercase())
}

fn openapi_media_reference<'a>(root: &'a Value, media: &'a Value) -> Result<&'a Value, String> {
    let media = local_reference(root, media)?;
    if !media.is_object() {
        return Err("OpenAPI media type must resolve to an object".into());
    }
    Ok(media)
}

fn json_media_type(mime: &str) -> bool {
    mime == "application/json" || mime.ends_with("+json")
}

fn valid_percent_escapes(value: &str) -> bool {
    value.bytes().enumerate().all(|(index, byte)| {
        byte != b'%'
            || value
                .as_bytes()
                .get(index + 1..index + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
    })
}

fn path_parameter(
    name: &str,
    value: &Value,
    style: &str,
    explode: bool,
    reserved: bool,
    collection_format: Option<&str>,
) -> Result<String, String> {
    let key = encoded(name);
    let encode = |text: &str| encoded_parameter(text, reserved, b":@!$&'()*+");
    if let Some(format) = collection_format {
        let delimiter = collection_delimiter(format, true)?;
        let values = value
            .as_array()
            .ok_or("OpenAPI path collectionFormat requires an array")?;
        return Ok(values
            .iter()
            .map(|value| encode(&sample_text(value)))
            .collect::<Vec<_>>()
            .join(delimiter));
    }
    let simple = || simple_sample(value, explode, |text| encode(&text));
    Ok(match (style, explode, value) {
        ("simple", _, _) => simple(),
        ("label", true, Value::Array(_) | Value::Object(_)) => format!(
            ".{}",
            simple_sample(value, true, |text| encode(&text).replace('.', "%2E")).replace(',', ".")
        ),
        ("label", _, _) => format!(".{}", simple()),
        ("matrix", true, Value::Array(items)) => items
            .iter()
            .map(|item| format!(";{key}={}", encode(&sample_text(item))))
            .collect::<String>(),
        ("matrix", true, Value::Object(items)) => items
            .iter()
            .map(|(name, item)| format!(";{}={}", encoded(name), encode(&sample_text(item))))
            .collect::<String>(),
        ("matrix", _, _) => format!(";{key}={}", simple()),
        _ => return Err("Unsupported OpenAPI path parameter style".into()),
    })
}

fn multipart_field(
    root: &Value,
    parts: &mut Vec<Value>,
    name: &str,
    value: &Value,
    schema: &Value,
    encoding: &Value,
    budget: &mut usize,
) -> Result<(), String> {
    use serde_json::json;

    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Invalid OpenAPI multipart field name".into());
    }
    let mut part_headers = String::new();
    if let Some(headers) = encoding["headers"].as_object() {
        for (header_name, descriptor) in headers {
            let descriptor = local_reference(root, descriptor)?;
            match header_name.to_ascii_lowercase().as_str() {
                "content-type" => continue,
                "content-disposition"
                | "content-length"
                | "transfer-encoding"
                | "trailer"
                | "proxy-authorization" => {
                    return Err(
                        "An OpenAPI multipart header conflicts with native request framing".into(),
                    );
                }
                _ => {}
            }
            let value = match example(root, descriptor)? {
                Some(value) => value,
                None if descriptor["required"] == true => {
                    sample(root, &descriptor["schema"], 0, budget)?
                }
                None => continue,
            };
            let value = simple_sample(&value, descriptor["explode"] == true, |value| value);
            push_header(&mut part_headers, header_name, &value)?;
        }
    }
    let (values, content_schema) = match value {
        Value::Array(values) => (
            values.as_slice(),
            schema_keyword(root, schema, "items")?.unwrap_or(&Value::Null),
        ),
        _ => (std::slice::from_ref(value), schema),
    };
    if values.len() > 256 - parts.len() {
        return Err("OpenAPI multipart example exceeds 256 parts".into());
    }
    let binary = matches!(
        schema_keyword(root, content_schema, "format")?.and_then(Value::as_str),
        Some("binary" | "byte")
    ) || schema_keyword(root, content_schema, "type")?.and_then(Value::as_str)
        == Some("file")
        || schema_keyword(root, content_schema, "contentEncoding")?.is_some();
    let mime = encoding["contentType"]
        .as_str()
        .and_then(|types| types.split(',').next())
        .map(str::trim)
        .or(schema_keyword(root, content_schema, "contentMediaType")?.and_then(Value::as_str));
    for value in values {
        let mime = mime.unwrap_or(if binary {
            "application/octet-stream"
        } else if value.is_object() || value.is_array() {
            "application/json"
        } else {
            "text/plain"
        });
        let media_type = mime.split(';').next().unwrap_or_default().trim();
        if mime.chars().any(char::is_control)
            || !media_type.split_once('/').is_some_and(|(kind, subtype)| {
                method(kind).is_ok()
                    && method(subtype).is_ok()
                    && !kind.contains('*')
                    && !subtype.contains('*')
            })
        {
            return Err("Invalid OpenAPI multipart media type".into());
        }
        let text = if binary {
            STANDARD.encode(binary_example(root, value, content_schema)?)
        } else if media_type == "application/json" || media_type.ends_with("+json") {
            value.to_string()
        } else {
            sample_text(value)
        };
        let mut part = json!({"name": name, "value": text, "mime": mime});
        if binary {
            part["base64"] = Value::Bool(true);
            part["filename"] = Value::String("example.bin".into());
        }
        if !part_headers.is_empty() {
            part["headers"] = Value::String(part_headers.clone());
        }
        parts.push(part);
    }
    Ok(())
}

fn binary_example(root: &Value, value: &Value, schema: &Value) -> Result<Vec<u8>, String> {
    let text = value
        .as_str()
        .ok_or("OpenAPI binary example must be a string")?;
    let encoding = schema_keyword(root, schema, "contentEncoding")?.and_then(Value::as_str);
    let format = schema_keyword(root, schema, "format")?.and_then(Value::as_str);
    match encoding {
        Some("base64") => STANDARD
            .decode(text)
            .map_err(|_| "Invalid OpenAPI binary Base64 example".into()),
        None if format == Some("byte") => STANDARD
            .decode(text)
            .map_err(|_| "Invalid OpenAPI binary Base64 example".into()),
        None => Ok(text.as_bytes().to_vec()),
        _ => Err("Unsupported OpenAPI binary contentEncoding".into()),
    }
}

fn set_multipart(request: &mut Request, parts: Vec<Value>) -> Result<(), String> {
    if !parts.is_empty() {
        let body = Value::Array(parts).to_string();
        if body.len() > 20 * 1024 * 1024 {
            return Err("Multipart body exceeds 20 MiB".into());
        }
        request.body = body;
        request.body_mode = "multipart".into();
    }
    Ok(())
}

fn example(root: &Value, value: &Value) -> Result<Option<Value>, String> {
    if let Some(example) = value.get("example") {
        return Ok(Some(example.clone()));
    }
    let mut external = false;
    if let Some(examples) = value["examples"].as_object() {
        for example in examples.values() {
            let example = local_reference(root, example)?;
            external |= example.get("externalValue").is_some();
            if let Some(value) = example.get("value").or_else(|| {
                openapi_32(root["openapi"].as_str())
                    .then(|| example.get("dataValue"))
                    .flatten()
            }) {
                return Ok(Some(value.clone()));
            }
        }
    }
    if external {
        return Err("OpenAPI externalValue examples require inline example data".into());
    }
    Ok(None)
}

fn schema_siblings(root: &Value) -> bool {
    root["openapi"]
        .as_str()
        .is_some_and(|version| version.starts_with("3.1.") || version.starts_with("3.2."))
}

fn sample(root: &Value, schema: &Value, depth: usize, budget: &mut usize) -> Result<Value, String> {
    let value = sample_schema(root, schema, depth, budget, &mut HashSet::new())?;
    check_example(root, schema, value)
}

fn check_example(root: &Value, schema: &Value, value: Value) -> Result<Value, String> {
    if schema_accepts(root, schema, &value, 0, &mut 4096)? {
        Ok(value)
    } else {
        Err("OpenAPI request example does not match its schema".into())
    }
}

fn schema_accepts(
    root: &Value,
    schema: &Value,
    value: &Value,
    depth: usize,
    budget: &mut usize,
) -> Result<bool, String> {
    *budget = budget
        .checked_sub(1)
        .ok_or("OpenAPI example validation exceeds its size limit")?;
    if depth > 32 {
        return Err("OpenAPI schema reference or nesting is too deep".into());
    }
    if let Some(reference) = schema.get("$ref") {
        let matches = schema_accepts(
            root,
            reference_target(root, reference)?,
            value,
            depth + 1,
            budget,
        )?;
        if !matches || !schema_siblings(root) {
            return Ok(matches);
        }
    }
    if schema == &Value::Bool(false) {
        return Ok(false);
    }
    let type_matches = |kind: &str| match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "boolean" => value.is_boolean(),
        "integer" => value.as_number().is_some_and(|number| {
            number.is_i64()
                || number.is_u64()
                || number.as_f64().is_some_and(|value| value.fract() == 0.0)
        }),
        "number" => value.is_number(),
        "string" | "file" => value.is_string(),
        "null" => value.is_null(),
        _ => false,
    };
    let nullable = value.is_null() && schema["nullable"] == true && !schema_siblings(root);
    if !nullable
        && (schema["type"]
            .as_str()
            .is_some_and(|kind| !type_matches(kind))
            || schema["type"]
                .as_array()
                .is_some_and(|kinds| !kinds.iter().filter_map(Value::as_str).any(type_matches)))
    {
        return Ok(false);
    }
    if schema
        .get("const")
        .is_some_and(|constant| constant != value)
        || schema["enum"]
            .as_array()
            .is_some_and(|allowed| !allowed.contains(value))
    {
        return Ok(false);
    }
    if let Some(fields) = value.as_object() {
        if !within_schema_count(fields.len(), schema, "minProperties", "maxProperties") {
            return Ok(false);
        }
        if let Some(required) = schema["required"].as_array() {
            for name in required.iter().filter_map(Value::as_str) {
                if !fields.contains_key(name)
                    && schema_keyword(root, &schema["properties"][name], "readOnly")?
                        != Some(&Value::Bool(true))
                {
                    return Ok(false);
                }
            }
        }
        if let Some(properties) = schema["properties"].as_object() {
            for (name, shape) in properties {
                if let Some(value) = fields.get(name) {
                    if !schema_accepts(root, shape, value, depth + 1, budget)? {
                        return Ok(false);
                    }
                }
            }
        }
        if schema.get("patternProperties").is_none()
            && let Some(shape) = schema.get("additionalProperties")
        {
            for (name, value) in fields {
                if schema["properties"].get(name).is_none()
                    && !schema_accepts(root, shape, value, depth + 1, budget)?
                {
                    return Ok(false);
                }
            }
        }
    }
    if let Some(items) = value.as_array() {
        if !within_schema_count(items.len(), schema, "minItems", "maxItems") {
            return Ok(false);
        }
        let prefix = schema_siblings(root)
            .then(|| schema["prefixItems"].as_array())
            .flatten();
        for (index, item) in items.iter().enumerate() {
            if let Some(shape) = prefix
                .and_then(|items| items.get(index))
                .or_else(|| schema.get("items"))
            {
                if !schema_accepts(root, shape, item, depth + 1, budget)? {
                    return Ok(false);
                }
            }
        }
    }
    if let Some(text) = value.as_str()
        && (schema.get("minLength").is_some() || schema.get("maxLength").is_some())
        && !within_schema_count(text.chars().count(), schema, "minLength", "maxLength")
    {
        return Ok(false);
    }
    if let Some(number) = value.as_f64() {
        let minimum = schema["minimum"].as_f64();
        let maximum = schema["maximum"].as_f64();
        if minimum.is_some_and(|limit| {
            number < limit || (number == limit && schema["exclusiveMinimum"] == true)
        }) || maximum.is_some_and(|limit| {
            number > limit || (number == limit && schema["exclusiveMaximum"] == true)
        }) || schema["exclusiveMinimum"]
            .as_f64()
            .is_some_and(|limit| number <= limit)
            || schema["exclusiveMaximum"]
                .as_f64()
                .is_some_and(|limit| number >= limit)
        {
            return Ok(false);
        }
    }
    for keyword in ["allOf", "oneOf", "anyOf"] {
        if let Some(branches) = schema.get(keyword) {
            let branches = schema_branches(branches)?;
            let mut matched = 0;
            for branch in branches {
                if schema_accepts(root, branch, value, depth + 1, budget)? {
                    matched += 1;
                }
            }
            if match keyword {
                "allOf" => matched != branches.len(),
                "oneOf" => matched != 1,
                _ => matched == 0,
            } {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn within_schema_count(count: usize, schema: &Value, min: &str, max: &str) -> bool {
    schema[min]
        .as_u64()
        .is_none_or(|limit| count as u64 >= limit)
        && schema[max]
            .as_u64()
            .is_none_or(|limit| count as u64 <= limit)
}

fn schema_branches(value: &Value) -> Result<&[Value], String> {
    value
        .as_array()
        .filter(|branches| !branches.is_empty() && branches.len() <= 32)
        .map(Vec::as_slice)
        .ok_or_else(|| "OpenAPI composition requires 1–32 schema branches".into())
}

fn sample_schema(
    root: &Value,
    schema: &Value,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<*const Value>,
) -> Result<Value, String> {
    if depth > 24 {
        return Err("OpenAPI schema example exceeds 24 nesting levels".into());
    }
    *budget = budget
        .checked_sub(1)
        .ok_or("OpenAPI generated example exceeds 2000 schema nodes")?;
    if !active.insert(schema) {
        return Err("Cyclic OpenAPI schema reference in generated example".into());
    }
    let result = sample_node(root, schema, depth, budget, active);
    active.remove(&(schema as *const Value));
    result
}

fn sample_node(
    root: &Value,
    schema: &Value,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<*const Value>,
) -> Result<Value, String> {
    if schema == &Value::Bool(false) {
        return Err("OpenAPI schema forbids every example value".into());
    }
    let referenced = schema
        .get("$ref")
        .map(|value| reference_target(root, value))
        .transpose()?;
    if let Some(target) = referenced.filter(|_| !schema_siblings(root)) {
        return sample_schema(root, target, depth + 1, budget, active);
    }
    if let Some(value) = schema
        .get("example")
        .or_else(|| schema["examples"].as_array()?.first())
        .or_else(|| schema.get("const"))
        .or_else(|| schema.get("default"))
    {
        return Ok(value.clone());
    }
    let mut combined = None;
    if let Some(referenced) = referenced {
        combined = Some(sample_schema(root, referenced, depth + 1, budget, active)?);
    }
    if let Some(parts) = schema.get("allOf") {
        for branch in schema_branches(parts)? {
            let candidate = sample_schema(root, branch, depth + 1, budget, active)?;
            if branch != &Value::Bool(true)
                && branch.as_object().is_none_or(|object| !object.is_empty())
            {
                combined = Some(merge_samples(combined, candidate));
            }
        }
    }
    if let Some(own) = sample_shape(root, schema, depth, budget, active)? {
        let previous = combined.clone();
        combined = Some(merge_samples(combined, own));
        if let Some(previous) = previous
            && !schema_accepts(
                root,
                schema,
                combined.as_ref().unwrap_or(&Value::Null),
                0,
                &mut 4096,
            )?
            && schema_accepts(root, schema, &previous, 0, &mut 4096)?
        {
            combined = Some(previous);
        }
    }
    for keyword in ["oneOf", "anyOf"] {
        if let Some(branches) = schema.get(keyword) {
            let discriminator = Discriminator::new(root, schema)?;
            let branches = schema_branches(branches)?;
            let order = branch_order(root, branches, discriminator.as_ref(), combined.as_ref())?;
            let mut validation_budget = 4096;
            for branch in order {
                if branch == &Value::Bool(false) {
                    continue;
                }
                let mut candidate = merge_samples(
                    combined.clone(),
                    sample_schema(root, branch, depth + 1, budget, active)?,
                );
                if let Some(discriminator) = &discriminator {
                    if discriminator.choose(
                        root,
                        schema,
                        branch,
                        &mut candidate,
                        combined.as_ref(),
                        &mut validation_budget,
                    )? {
                        return Ok(candidate);
                    }
                } else if schema_accepts(root, schema, &candidate, 0, &mut validation_budget)? {
                    return Ok(candidate);
                }
            }
            return Err(format!(
                "Could not generate an OpenAPI {keyword} example matching its schema"
            ));
        }
    }
    let mut result = combined.unwrap_or_else(|| Value::String("sample".into()));
    if schema.get("allOf").is_some() {
        tag_inherited_sample(root, schema, &mut result)?;
    }
    Ok(result)
}

fn merge_samples(previous: Option<Value>, next: Value) -> Value {
    match (previous, next) {
        (Some(Value::Object(mut object)), Value::Object(other)) => {
            for (key, value) in other {
                let merged = merge_samples(object.remove(&key), value);
                object.insert(key, merged);
            }
            Value::Object(object)
        }
        (_, value) => value,
    }
}

struct Discriminator<'a> {
    property: &'a str,
    mapping: Vec<(&'a str, &'a Value)>,
    default: Option<&'a Value>,
}

impl<'a> Discriminator<'a> {
    fn new(root: &'a Value, schema: &'a Value) -> Result<Option<Self>, String> {
        let Some(discriminator) = schema.get("discriminator") else {
            return Ok(None);
        };
        let property = if root["swagger"] == "2.0" {
            discriminator.as_str()
        } else {
            discriminator["propertyName"].as_str()
        }
        .filter(|property| {
            !property.is_empty() && property.len() <= 256 && !property.chars().any(char::is_control)
        })
        .ok_or("OpenAPI discriminator requires a valid property name")?;
        let mut mapping = Vec::new();
        if let Some(object) = discriminator.get("mapping") {
            let entries = object
                .as_object()
                .ok_or("OpenAPI discriminator mapping must be an object")?;
            if entries.len() > 64 {
                return Err("OpenAPI discriminator mapping exceeds 64 entries".into());
            }
            for (tag, reference) in entries {
                if tag.len() > 256 {
                    return Err("OpenAPI discriminator tag exceeds 256 bytes".into());
                }
                mapping.push((tag.as_str(), discriminator_target(root, reference)?));
            }
        }
        let default = if openapi_32(root["openapi"].as_str()) {
            discriminator
                .get("defaultMapping")
                .map(|reference| discriminator_target(root, reference))
                .transpose()?
        } else {
            None
        };
        Ok(Some(Self {
            property,
            mapping,
            default,
        }))
    }

    fn tags(&self, target: &Value, implicit: Option<String>) -> Vec<String> {
        let tags: Vec<_> = self
            .mapping
            .iter()
            .filter(|(_, mapped)| std::ptr::eq(*mapped, target))
            .map(|(tag, _)| (*tag).to_owned())
            .collect();
        if !tags.is_empty() {
            return tags;
        }
        implicit
            .filter(|tag| !self.mapping.iter().any(|(mapped, _)| *mapped == tag))
            .into_iter()
            .collect()
    }

    fn is_default(&self, target: &Value) -> bool {
        self.default
            .is_some_and(|default| std::ptr::eq(default, target))
    }

    fn value<'b>(&self, value: &'b Value) -> Option<&'b str> {
        value.get(self.property).and_then(Value::as_str)
    }

    fn choose(
        &self,
        root: &Value,
        schema: &Value,
        branch: &Value,
        candidate: &mut Value,
        base: Option<&Value>,
        budget: &mut usize,
    ) -> Result<bool, String> {
        let target = local_reference(root, branch)?;
        let tags = self.tags(target, branch_name(branch)?);
        let default = self.is_default(target);
        let existing = self.value(candidate).map(str::to_owned);
        let base_tag = base.and_then(|value| self.value(value));
        let accepted = |value: &Value, budget: &mut usize| {
            Ok::<_, String>(
                schema_accepts(root, branch, value, 0, budget)?
                    && schema_accepts(root, schema, value, 0, budget)?,
            )
        };
        if (tags
            .iter()
            .any(|tag| Some(tag.as_str()) == existing.as_deref())
            || (tags.is_empty() && !default))
            && accepted(candidate, budget)?
        {
            return Ok(true);
        }
        if !candidate.is_object() {
            return Ok(false);
        }
        if default
            && base_tag.is_none_or(|tag| !self.mapping.iter().any(|(mapped, _)| *mapped == tag))
        {
            let fields = candidate.as_object_mut().expect("checked candidate object");
            if let Some(tag) = base_tag.filter(|tag| *tag != "sample") {
                fields.insert(self.property.into(), Value::String(tag.into()));
            } else {
                fields.remove(self.property);
            }
            if accepted(candidate, budget)? {
                return Ok(true);
            }
            if let Some(tag) = existing.as_deref().filter(|tag| {
                *tag != "sample" && !self.mapping.iter().any(|(mapped, _)| mapped == tag)
            }) {
                candidate[self.property] = Value::String(tag.into());
                if accepted(candidate, budget)? {
                    return Ok(true);
                }
            }
        }
        for tag in tags {
            candidate[self.property] = Value::String(tag);
            if accepted(candidate, budget)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn discriminator_target<'a>(root: &'a Value, reference: &Value) -> Result<&'a Value, String> {
    let name = required_string(reference, "OpenAPI discriminator target")?;
    let target = if name.starts_with('#') {
        reference_target(root, reference)?
    } else {
        root["components"]["schemas"]
            .get(name)
            .or_else(|| root["definitions"].get(name))
            .ok_or("OpenAPI discriminator requires a named or local schema target")?
    };
    local_reference(root, target)
}

fn branch_name(branch: &Value) -> Result<Option<String>, String> {
    let Some(name) = branch["$ref"]
        .as_str()
        .and_then(|path| path.rsplit('/').next())
    else {
        return Ok(None);
    };
    let name = percent_encoding::percent_decode_str(name)
        .decode_utf8()
        .map_err(|_| "Invalid UTF-8 OpenAPI discriminator branch name")?;
    Ok(Some(name.replace("~1", "/").replace("~0", "~")))
}

fn branch_order<'a>(
    root: &'a Value,
    branches: &'a [Value],
    discriminator: Option<&Discriminator<'a>>,
    value: Option<&Value>,
) -> Result<Vec<&'a Value>, String> {
    let Some(discriminator) = discriminator else {
        return Ok(branches.iter().collect());
    };
    let tag = value.and_then(|value| discriminator.value(value));
    let mut order = Vec::new();
    for branch in branches {
        let target = local_reference(root, branch)?;
        let tags = discriminator.tags(target, branch_name(branch)?);
        let rank = if tag.is_some_and(|tag| tags.iter().any(|mapped| mapped == tag)) {
            0
        } else if discriminator.is_default(target) {
            1
        } else {
            2
        };
        order.push((rank, branch));
    }
    order.sort_by_key(|(rank, _)| *rank);
    if order.first().is_some_and(|(rank, _)| *rank == 0) {
        order.retain(|(rank, _)| *rank == 0);
    }
    Ok(order.into_iter().map(|(_, branch)| branch).collect())
}

fn tag_inherited_sample(root: &Value, schema: &Value, value: &mut Value) -> Result<(), String> {
    if !value.is_object() {
        return Ok(());
    }
    let mut parents: Vec<_> = schema_branches(&schema["allOf"])?.iter().rev().collect();
    let mut visited = HashSet::new();
    while let Some(parent) = parents.pop() {
        let parent = local_reference(root, parent)?;
        if !visited.insert(parent as *const Value) {
            continue;
        }
        if visited.len() > 64 {
            return Err("OpenAPI discriminator inheritance exceeds 64 schemas".into());
        }
        if let Some(discriminator) = Discriminator::new(root, parent)? {
            let current = discriminator.value(value).map(str::to_owned);
            let implicit = ["components", "definitions"]
                .into_iter()
                .find_map(|section| {
                    let schemas = if section == "components" {
                        &root[section]["schemas"]
                    } else {
                        &root[section]
                    };
                    schemas
                        .as_object()?
                        .iter()
                        .find(|(_, target)| std::ptr::eq(schema, *target))
                        .map(|(name, _)| name.clone())
                });
            for tag in discriminator.tags(schema, implicit) {
                value[discriminator.property] = Value::String(tag);
                if schema_accepts(root, schema, value, 0, &mut 4096)? {
                    return Ok(());
                }
            }
            if let Some(current) = current {
                value[discriminator.property] = current.into();
            } else if let Some(fields) = value.as_object_mut() {
                fields.remove(discriminator.property);
            }
        }
        if let Some(branches) = parent.get("allOf") {
            parents.extend(schema_branches(branches)?.iter().rev());
        }
    }
    Ok(())
}

fn sample_shape(
    root: &Value,
    schema: &Value,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<*const Value>,
) -> Result<Option<Value>, String> {
    use serde_json::json;
    if let Some(values) = schema["enum"].as_array() {
        let value = values.first().ok_or("OpenAPI schema enum has no values")?;
        return Ok(Some(value.clone()));
    }
    let kind = schema["type"]
        .as_str()
        .or_else(|| {
            schema["type"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .find(|name| *name != "null")
                .or(Some("null"))
        })
        .or_else(|| schema["properties"].is_object().then_some("object"))
        .or_else(|| {
            (schema.get("items").is_some()
                || schema_siblings(root) && schema["prefixItems"].is_array())
            .then_some("array")
        })
        .or_else(|| {
            ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"]
                .iter()
                .any(|key| schema[*key].is_number())
                .then_some("number")
        });
    let value = match kind {
        Some("object") => {
            let mut fields = serde_json::Map::new();
            for (name, property) in schema["properties"].as_object().into_iter().flatten() {
                if schema_keyword(root, property, "readOnly")? != Some(&Value::Bool(true)) {
                    fields.insert(
                        name.clone(),
                        sample_schema(root, property, depth + 1, budget, active)?,
                    );
                }
            }
            Value::Object(fields)
        }
        Some("array") => {
            let prefix = schema_siblings(root)
                .then(|| schema["prefixItems"].as_array())
                .flatten();
            let max = if schema["items"] == false {
                prefix.map_or(0, Vec::len) as u64
            } else {
                16
            };
            let minimum = schema["minItems"]
                .as_u64()
                .unwrap_or_else(|| prefix.map_or(1, Vec::len) as u64);
            let count = minimum
                .min(schema["maxItems"].as_u64().unwrap_or(16))
                .min(max)
                .min(16);
            if schema["minItems"].as_u64().is_some_and(|min| count < min) {
                return Err("OpenAPI array sample exceeds 16 required items".into());
            }
            let mut values = Vec::new();
            for index in 0..count {
                values.push(sample_schema(
                    root,
                    prefix
                        .and_then(|items| items.get(index as usize))
                        .unwrap_or(&schema["items"]),
                    depth + 1,
                    budget,
                    active,
                )?);
            }
            Value::Array(values)
        }
        Some(kind @ ("integer" | "number")) => {
            let minimum = schema["minimum"].as_f64();
            let maximum = schema["maximum"].as_f64();
            let low = schema["exclusiveMinimum"].as_f64().or_else(|| {
                (schema["exclusiveMinimum"] == true)
                    .then_some(minimum)
                    .flatten()
            });
            let high = schema["exclusiveMaximum"].as_f64().or_else(|| {
                (schema["exclusiveMaximum"] == true)
                    .then_some(maximum)
                    .flatten()
            });
            let mut number = if let Some(low) = low {
                if kind == "integer" {
                    low.floor() + 1.0
                } else {
                    low.next_up()
                }
            } else if let Some(minimum) = minimum {
                if kind == "integer" {
                    minimum.ceil()
                } else {
                    minimum
                }
            } else if let Some(high) = high {
                if kind == "integer" {
                    high.ceil() - 1.0
                } else {
                    high.next_down()
                }
            } else if let Some(maximum) = maximum {
                if kind == "integer" {
                    maximum.floor()
                } else {
                    maximum
                }
            } else {
                0.0
            };
            if !number.is_finite() {
                return Err("OpenAPI numeric example is outside the supported range".into());
            }
            if number == -0.0 {
                number = 0.0;
            }
            if kind == "integer" && number >= i64::MIN as f64 && number < i64::MAX as f64 {
                Value::from(number as i64)
            } else {
                json!(number)
            }
        }
        Some("boolean") => json!(false),
        Some("null") => Value::Null,
        _ if schema["contentEncoding"] == "base64" => json!("AA=="),
        Some("string")
            if schema["format"].is_null()
                && (schema.get("minLength").is_some() || schema.get("maxLength").is_some()) =>
        {
            let min = schema["minLength"].as_u64().unwrap_or(0);
            let max = schema["maxLength"].as_u64().unwrap_or(4096);
            if min > max || min > 4096 {
                return Err(
                    "OpenAPI string example constraints exceed the supported length".into(),
                );
            }
            json!("s".repeat(6u64.max(min).min(max) as usize))
        }
        Some("string" | "file") | None if kind.is_some() || schema["format"].is_string() => {
            json!(match schema["format"].as_str() {
                Some("date") => "2000-01-01",
                Some("date-time") => "2000-01-01T00:00:00Z",
                Some("uuid") => "00000000-0000-4000-8000-000000000000",
                Some("email") => "user@example.test",
                Some("uri" | "url") => "https://example.test/",
                Some("byte") => "AA==",
                _ => "sample",
            })
        }
        None => return Ok(None),
        Some(_) => return Err("Unsupported OpenAPI schema type".into()),
    };
    Ok(Some(value))
}

fn schema_keyword<'a>(
    root: &'a Value,
    schema: &'a Value,
    key: &str,
) -> Result<Option<&'a Value>, String> {
    let nodes = reference_chain(root, schema)?;
    if schema_siblings(root) {
        Ok(nodes.into_iter().find_map(|node| node.get(key)))
    } else {
        Ok(nodes.last().and_then(|node| node.get(key)))
    }
}
fn sample_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}

fn schema_property<'a>(
    root: &'a Value,
    schema: &'a Value,
    name: &str,
    value: &Value,
    depth: usize,
) -> Result<Option<&'a Value>, String> {
    if depth > 24 {
        return Err("OpenAPI multipart property lookup exceeds its schema depth limit".into());
    }
    let chain = reference_chain(root, schema)?;
    for schema in chain.iter().skip(if schema_siblings(root) {
        0
    } else {
        chain.len() - 1
    }) {
        if let Some(property) = schema["properties"].get(name) {
            return Ok(Some(property));
        }
        if let Some(branches) = schema.get("allOf") {
            for branch in schema_branches(branches)? {
                if let Some(property) = schema_property(root, branch, name, value, depth + 1)? {
                    return Ok(Some(property));
                }
            }
        }
        for keyword in ["oneOf", "anyOf"] {
            if let Some(branches) = schema.get(keyword) {
                let discriminator = Discriminator::new(root, schema)?;
                for branch in branch_order(
                    root,
                    schema_branches(branches)?,
                    discriminator.as_ref(),
                    Some(value),
                )? {
                    if schema_accepts(root, branch, value, 0, &mut 4096)?
                        && let Some(property) =
                            schema_property(root, branch, name, value, depth + 1)?
                    {
                        return Ok(Some(property));
                    }
                }
            }
        }
    }
    Ok(None)
}

fn simple_sample(value: &Value, explode: bool, encode: impl Fn(String) -> String) -> String {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|value| encode(sample_text(value)))
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(items) => items
            .iter()
            .map(|(key, value)| {
                let separator = if explode { "=" } else { "," };
                format!(
                    "{}{separator}{}",
                    encode(key.clone()),
                    encode(sample_text(value))
                )
            })
            .collect::<Vec<_>>()
            .join(","),
        value => encode(sample_text(value)),
    }
}

fn parameter_query(
    name: &str,
    value: &Value,
    style: &str,
    explode: bool,
    collection_format: Option<&str>,
    reserved: bool,
) -> Result<Vec<String>, String> {
    let key = encoded(name);
    let pair = |name: &str, value: &Value| {
        format!(
            "{name}={}",
            encoded_parameter(&sample_text(value), reserved, b":/?@!$'()*,;")
        )
    };
    if let Some(format) = collection_format {
        let items = value
            .as_array()
            .ok_or("OpenAPI collectionFormat requires an array")?;
        if format == "multi" {
            return Ok(items.iter().map(|value| pair(&key, value)).collect());
        }
        let separator = collection_delimiter(format, true)?;
        return Ok(vec![delimited_pair(
            &key,
            items.iter().map(sample_text),
            separator,
            reserved,
        )]);
    }
    match style {
        "deepObject" => {
            let fields = value
                .as_object()
                .ok_or("OpenAPI deepObject requires an object")?;
            let mut pairs = Vec::with_capacity(fields.len());
            for (name, value) in fields {
                if value.is_array() || value.is_object() {
                    return Err("OpenAPI deepObject properties must contain scalar values".into());
                }
                pairs.push(pair(&format!("{key}%5B{}%5D", encoded(name)), value));
            }
            Ok(pairs)
        }
        "spaceDelimited" | "pipeDelimited" => {
            if explode {
                return Err("OpenAPI delimited query styles require explode=false".into());
            }
            if !value.is_array() && !value.is_object() {
                return Err("OpenAPI delimited query styles require an array or object".into());
            }
            let separator = collection_delimiter(style, true)?;
            Ok(vec![delimited_pair(
                &key,
                ordered_values(value),
                separator,
                reserved,
            )])
        }
        "form" => match value {
            Value::Array(items) if explode => {
                Ok(items.iter().map(|value| pair(&key, value)).collect())
            }
            Value::Object(items) if explode => Ok(items
                .iter()
                .map(|(name, value)| pair(&encoded(name), value))
                .collect()),
            Value::Array(_) | Value::Object(_) => Ok(vec![delimited_pair(
                &key,
                ordered_values(value),
                ",",
                reserved,
            )]),
            _ => Ok(vec![pair(&key, value)]),
        },
        _ => Err("Unsupported OpenAPI query or form parameter style".into()),
    }
}

fn collection_delimiter(format: &str, percent_encoded: bool) -> Result<&'static str, String> {
    Ok(match (format, percent_encoded) {
        ("csv", _) => ",",
        ("ssv" | "spaceDelimited", false) => " ",
        ("ssv" | "spaceDelimited", true) => "%20",
        ("pipes" | "pipeDelimited", false) => "|",
        ("pipes" | "pipeDelimited", true) => "%7C",
        ("tsv", false) => "\t",
        ("tsv", true) => "%09",
        _ => return Err("Unsupported OpenAPI collection delimiter".into()),
    })
}

fn ordered_values(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().map(sample_text).collect(),
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(name, value)| [name.clone(), sample_text(value)])
            .collect(),
        value => vec![sample_text(value)],
    }
}

fn delimited_pair(
    key: &str,
    values: impl IntoIterator<Item = String>,
    separator: &str,
    reserved: bool,
) -> String {
    let parts = values
        .into_iter()
        .map(|value| encoded_parameter(&value, reserved, b":/?@!$'()*;"))
        .collect::<Vec<_>>()
        .join(separator);
    format!("{key}={parts}")
}

fn encoded_parameter(value: &str, reserved: bool, allowed: &[u8]) -> String {
    if !reserved {
        return encoded(value);
    }
    let bytes = value.as_bytes();
    let mut result = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%'
            && bytes
                .get(index + 1..index + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
        {
            result.push_str(&value[index..index + 3]);
            index += 3;
            continue;
        }
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || allowed.contains(&byte) {
            result.push(char::from(byte));
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
        index += 1;
    }
    result
}

fn cookie_parameter(name: &str, value: &Value, explode: bool) -> Result<Vec<String>, String> {
    let raw = |value: &str| {
        if value.bytes().all(
            |byte| matches!(byte, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e),
        ) {
            Ok(())
        } else {
            Err("OpenAPI cookie values must be pre-escaped cookie text")
        }
    };
    let pair = |name: &str, value: &Value| {
        method(name).map_err(|_| "Invalid OpenAPI cookie parameter name")?;
        let value = sample_text(value);
        raw(&value)?;
        Ok::<_, String>(format!("{name}={value}"))
    };
    match value {
        Value::Array(items) if explode => items.iter().map(|value| pair(name, value)).collect(),
        Value::Object(fields) if explode => {
            fields.iter().map(|(key, value)| pair(key, value)).collect()
        }
        Value::Array(_) | Value::Object(_) => {
            method(name).map_err(|_| "Invalid OpenAPI cookie parameter name")?;
            let items = ordered_values(value);
            for item in &items {
                raw(item)?;
            }
            Ok(vec![format!("{name}={}", items.join(","))])
        }
        _ => Ok(vec![pair(name, value)?]),
    }
}

fn form_example(
    fields: &serde_json::Map<String, Value>,
    encodings: &Value,
) -> Result<String, String> {
    let mut pairs = Vec::new();
    for (name, value) in fields {
        let encoding = &encodings[name];
        let style = encoding["style"].as_str().unwrap_or("form");
        let explode = parameter_flag(encoding, "explode", style == "form")?;
        let reserved = parameter_flag(encoding, "allowReserved", false)?;
        pairs.extend(parameter_query(
            name, value, style, explode, None, reserved,
        )?);
    }
    Ok(pairs.join("&").replace("%20", "+"))
}
fn array<'a>(value: &'a Value, label: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{label} must be an array"))
}

fn optional_string<'a>(value: &'a Value, label: &str) -> Result<&'a str, String> {
    if value.is_null() {
        return Ok("");
    }
    value
        .as_str()
        .ok_or_else(|| format!("{label} must be text"))
}

fn required_string<'a>(value: &'a Value, label: &str) -> Result<&'a str, String> {
    let value = optional_string(value, label)?;
    if value.trim().is_empty() {
        return Err(format!("{label} is required"));
    }
    Ok(value)
}

fn method(value: &str) -> Result<&str, String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
    {
        return Err("Invalid HTTP method".into());
    }
    Ok(value)
}

fn header(value: &str) -> Result<&str, String> {
    let (name, contents) = value
        .split_once(':')
        .ok_or("Expected a Name: Value header")?;
    method(name).map_err(|_| "Invalid header name")?;
    if contents
        .chars()
        .any(|character| character.is_control() && character != '\t')
    {
        return Err("Invalid header value".into());
    }
    Ok(value)
}

fn import_auth_type<'a>(auth: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    if !auth.is_null() && !auth.is_object() {
        return Err("Expected an authentication object".into());
    }
    auth.get(key)
        .map(|kind| {
            kind.as_str()
                .ok_or_else(|| "Invalid authentication type".to_string())
        })
        .transpose()
}

fn import_flag(value: &Value, key: &str, default: bool) -> Result<bool, String> {
    match value.get(key) {
        None => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        _ => Err(format!("Import {key} flag must be a boolean")),
    }
}

fn headers(value: &Value, disabled: &mut Vec<(usize, String)>) -> Result<String, String> {
    if let Some(raw) = value.as_str() {
        for line in raw.lines().filter(|line| !line.trim().is_empty()) {
            header(line)?;
        }
        return Ok(raw.into());
    }
    if value.is_null() {
        return Ok(String::new());
    }
    let mut lines = Vec::new();
    for (index, entry) in array(value, "Headers")?.iter().enumerate() {
        let name = required_string(entry.get("key").unwrap_or(&entry["name"]), "Header name")?;
        let contents = optional_string(&entry["value"], "Header value")?;
        let line = format!("{name}: {contents}");
        header(&line)?;
        if import_flag(entry, "disabled", false)? {
            disabled.push((index, line))
        } else {
            lines.push(line)
        }
    }
    Ok(lines.join("\n"))
}

fn query_rows(value: &Value, disabled: &mut Vec<(usize, String)>) -> Result<String, String> {
    query_parts(value, disabled, true)
}

fn import_query(request: &mut Request, params: &Value) -> Result<(), String> {
    if params.is_null() {
        return Ok(());
    }
    let mut hidden = Vec::new();
    let active = query_rows(params, &mut hidden)?;
    let inline = crate::model::query_delimiter(&request.url, &['?', '#'])?
        .is_some_and(|index| request.url.as_bytes()[index] == b'?');
    if !inline {
        request.query = active;
        request.disabled_query = hidden;
        return Ok(());
    }
    if hidden.is_empty() {
        return Ok(());
    }
    let declared = array(params, "Query parameters")?;
    request.extract_query()?;
    let raw = request.rows(crate::model::RowKind::Query)?;
    request.query = crate::model::editor_query(reconcile_rows(raw, declared, &mut hidden, "URL")?);
    request.disabled_query = hidden;
    Ok(())
}

fn has_disabled_rows(declared: &[Value]) -> Result<bool, String> {
    let mut disabled = false;
    for entry in declared {
        disabled |= import_flag(entry, "disabled", false)?;
    }
    Ok(disabled)
}

fn import_form(request: &mut Request, text: Option<&str>, params: &Value) -> Result<(), String> {
    request.body_mode = "form".into();
    let Some(text) = text else {
        request.body = query_parts(params, &mut request.disabled_form, false)?;
        return Ok(());
    };
    request.body = text.into();
    if params.is_null() {
        return Ok(());
    }
    let declared = array(params, "Form parameters")?;
    if !has_disabled_rows(declared)? {
        return Ok(());
    }
    let mut hidden = Vec::new();
    query_parts(params, &mut hidden, false)?;
    let raw = request.rows(crate::model::RowKind::Form)?;
    request.body = reconcile_rows(raw, declared, &mut hidden, "raw body")?;
    request.disabled_form = hidden;
    Ok(())
}

fn reconcile_rows(
    raw: Vec<(bool, &str)>,
    declared: &[Value],
    hidden: &mut [(usize, String)],
    source_name: &str,
) -> Result<String, String> {
    let includes_disabled = raw.len() == declared.len();
    if !includes_disabled && raw.len() != declared.len() - hidden.len() {
        return Err(format!(
            "Parameter row count does not match the {source_name}"
        ));
    }
    let mut raw = raw.into_iter();
    let mut disabled = hidden.iter_mut().peekable();
    let mut kept = Vec::new();
    for (index, pair) in declared.iter().enumerate() {
        let disabled_here = disabled
            .next_if(|(position, _)| *position == index)
            .map(|(_, value)| value);
        if !includes_disabled && disabled_here.is_some() {
            continue;
        }
        let (_, source) = raw
            .next()
            .ok_or_else(|| format!("Parameter row count does not match the {source_name}"))?;
        let separator = crate::model::query_delimiter(source, &['='])?.unwrap_or(source.len());
        let (name, value) = source.split_at(separator);
        let name = decode_parameter_component(name)?;
        let value = decode_parameter_component(value.strip_prefix('=').unwrap_or(value))?;
        if Some(name.as_str()) != pair.get("key").unwrap_or(&pair["name"]).as_str()
            || value != optional_string(&pair["value"], "Parameter value")?
        {
            return Err(format!(
                "Parameter name, value or position does not match the {source_name}"
            ));
        }
        if let Some(target) = disabled_here {
            *target = source.to_owned();
        } else {
            kept.push(source);
        }
    }
    Ok(kept.join("&"))
}

fn decode_parameter_component(source: &str) -> Result<String, String> {
    let mut rest = source;
    let mut decoded = String::new();
    let append_text = |decoded: &mut String, text: &str| {
        let unescaped = text.replace('+', " ");
        decoded.push_str(
            &percent_encoding::percent_decode_str(&unescaped)
                .decode_utf8()
                .map_err(|_| "Invalid parameter encoding")?,
        );
        Ok::<(), String>(())
    };
    while let Some((position, template)) = rest.match_indices('{').find_map(|(position, _)| {
        let start = &rest[position..];
        let template = if let Some(input) = start.strip_prefix("{{") {
            crate::templates::split_template(input)
        } else if let Some(input) = start.strip_prefix("{%") {
            crate::templates::split_legacy(input)
        } else {
            return None;
        };
        template.ok().map(|(_, tail)| (position, tail))
    }) {
        append_text(&mut decoded, &rest[..position])?;
        decoded.push_str(&rest[position..rest.len() - template.len()]);
        rest = template;
    }
    append_text(&mut decoded, rest)?;
    Ok(decoded)
}

fn query_parts(
    value: &Value,
    disabled: &mut Vec<(usize, String)>,
    allow_flag: bool,
) -> Result<String, String> {
    if value.is_null() {
        return Ok(String::new());
    }
    let mut pairs = Vec::new();
    for (index, entry) in array(value, "Query parameters")?.iter().enumerate() {
        let key = required_string(entry.get("key").unwrap_or(&entry["name"]), "Parameter name")?;
        let value = optional_string(&entry["value"], "Parameter value")?;
        let key = encoded_response_component(key);
        let pair = if allow_flag && entry["value"].is_null() {
            key
        } else {
            format!("{key}={}", encoded_response_component(value))
        };
        if import_flag(entry, "disabled", false)? {
            disabled.push((index, pair))
        } else {
            pairs.push(pair)
        }
    }
    Ok(pairs.join("&"))
}

fn encoded_response_component(mut source: &str) -> String {
    use crate::templates::{
        ResponseField, filter_parts, legacy_response, response_reference, split_legacy,
        split_template,
    };
    let mut output = String::new();
    while let Some((offset, _)) = source
        .match_indices('{')
        .find(|(index, _)| matches!(source.as_bytes().get(index + 1), Some(b'{' | b'%')))
    {
        let delimiter = source.as_bytes()[offset + 1];
        let input = &source[offset + 2..];
        let parsed = if delimiter == b'%' {
            split_legacy(input)
        } else {
            split_template(input)
        };
        let Ok((expression, rest)) = parsed else {
            break;
        };
        output.push_str(&encoded(&source[..offset]));
        let template = if delimiter == b'%' {
            legacy_response(expression).ok().flatten().map(|reference| {
                let owner = Value::String(reference.owner);
                match reference.field {
                    ResponseField::Body(pointer) => {
                        format!("response.body({owner}, {})", Value::String(pointer))
                    }
                    ResponseField::Header(name) => {
                        format!("response.header({owner}, {})", Value::String(name))
                    }
                    ResponseField::Raw => format!("response.raw({owner})"),
                    ResponseField::Url => format!("response.url({owner})"),
                    ResponseField::Status => format!("response.status({owner})"),
                }
            })
        } else {
            filter_parts(expression).ok().and_then(|parts| {
                response_reference(parts[0]).ok().flatten()?;
                Some(expression.trim().to_owned())
            })
        };
        if let Some(template) = template {
            let needs_encoding = filter_parts(&template)
                .ok()
                .and_then(|parts| parts.last().copied())
                .is_none_or(|filter| filter != "urlencode");
            let encoding = if needs_encoding { " | urlencode" } else { "" };
            output.push_str(&format!("{{{{ {template}{encoding} }}}}"));
        } else {
            output.push_str(&encoded(&source[offset..source.len() - rest.len()]));
        }
        source = rest;
    }
    output.push_str(&encoded(source));
    output
}

fn encoded(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[path = "curl.rs"]
pub(crate) mod curl_import;
use curl_import::parse_curl;

fn powershell_arguments(text: &str) -> Result<Vec<String>, String> {
    let mut chars = text.chars().peekable();
    let mut args = Vec::new();
    while let Some(character) = chars.next() {
        if character.is_whitespace() {
            continue;
        }
        let mut argument = String::new();
        if character == '\'' {
            loop {
                match chars.next() {
                    Some(character)
                        if powershell_single_quote(character)
                            && chars.next_if_eq(&character).is_some() =>
                    {
                        argument.push(character)
                    }
                    Some('\'') => break,
                    Some(character) => argument.push(character),
                    None => return Err("Unclosed PowerShell string".into()),
                }
            }
            if chars
                .peek()
                .is_some_and(|character| !character.is_whitespace())
            {
                return Err("Expected whitespace after a PowerShell string".into());
            }
        } else {
            argument.push(character);
            while let Some(character) = chars.next_if(|character| !character.is_whitespace()) {
                argument.push(character);
            }
        }
        args.push(argument);
    }
    Ok(args)
}

fn powershell_single_quote(character: char) -> bool {
    matches!(
        character,
        '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}'
    )
}

fn content_type(line: &str) -> Option<String> {
    let (name, value) = line.split_once(':')?;
    name.eq_ignore_ascii_case("content-type").then(|| {
        value
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    })
}

fn check_url(url: &str) -> Result<(), String> {
    if url.trim().is_empty() || url.chars().any(char::is_control) {
        return Err("Expected a nonempty URL without control characters".into());
    }
    Ok(())
}

pub fn curl(request: &Request, powershell: bool, settings: &str) -> Result<String, String> {
    if request.kind.eq_ignore_ascii_case("grpc") || request.kind.eq_ignore_ascii_case("websocket") {
        return Err(format!(
            "cURL export does not support {} requests",
            request.kind
        ));
    }
    let mut url = crate::http::request_url(request)?;
    let method = method(request.method.trim())?;
    let lines: Vec<_> = request
        .headers
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(header)
        .collect::<Result<_, _>>()?;
    let mime = lines.iter().find_map(|line| content_type(line));
    let mode = curl_body_mode(request, mime.as_deref());
    let (body, default_mime) = if mode == "multipart" {
        (None, None)
    } else {
        curl_body(request, method, &mode, &mut url)?
    };
    let mut args = vec![
        if powershell {
            "curl.exe".into()
        } else {
            "curl".into()
        },
        "--disable".into(),
        "--globoff".into(),
        "--request".into(),
        method.to_owned(),
        "--url".into(),
        url.to_string(),
    ];
    let ordered = crate::http::uses_exact_headers(settings);
    let mut network = curl_import::network_args(settings, &url)?.into_iter();
    while let Some(flag) = network.next() {
        let takes_value = curl_import::network_arg_has_value(&flag);
        args.push(flag);
        if takes_value {
            args.push(network.next().ok_or("Incomplete cURL network setting")?);
        }
    }
    let manual = lines.iter().any(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("authorization"))
    });
    for line in lines {
        let (name, value) = line.split_once(':').ok_or("Expected Name: Value")?;
        if ordered
            && (matches!(
                name.to_ascii_lowercase().as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "upgrade"
                    | "trailer"
                    | "expect"
                    | "proxy-authorization"
                    | "user-agent"
            ) || mode == "multipart" && name.eq_ignore_ascii_case("content-type"))
        {
            return Err("cURL cannot preserve the position of this generated header".into());
        }
        if mode == "multipart" {
            if content_type(line).is_some() {
                continue;
            }
            if name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("transfer-encoding")
            {
                return Err("Multipart body length and framing are generated automatically".into());
            }
        }
        let argument = if value.trim().is_empty() {
            format!("{name};")
        } else {
            line.to_owned()
        };
        args.extend(["--header".into(), argument]);
    }
    if !manual && !request.auth.trim().is_empty() {
        let line = format!("Authorization: {}", request.auth);
        args.extend(["--header".into(), header(&line)?.to_owned()]);
    }
    let mut binary = None;
    if let Some(body) = body {
        if let Some(default_mime) = default_mime.filter(|_| mime.is_none()) {
            args.extend(["--header".into(), format!("Content-Type: {default_mime}")]);
        }
        if mode == "binary" {
            let bytes = STANDARD
                .decode(&body)
                .map_err(|_| "Invalid binary body Base64")?;
            if bytes.len() > crate::http::MAX_BODY {
                return Err("cURL binary body exceeds 20 MiB".into());
            }
            binary = Some(bytes);
        } else if !body.is_ascii() || body.contains('\0') || body.len() > 8 * 1024 {
            // Native Windows cURL can encode command-line arguments using the active code page.
            binary = Some(body.into_bytes());
        } else {
            args.extend(["--data-raw".into(), body]);
        }
    }
    if mode == "multipart" {
        match curl_multipart(&request.body) {
            Ok(parts)
                if parts.iter().all(|(_, value)| value.is_ascii())
                    && parts.iter().map(|(_, value)| value.len()).sum::<usize>() <= 8 * 1024 =>
            {
                for (flag, form) in parts {
                    args.extend([flag.into(), form]);
                }
            }
            _ => {
                let (bytes, content_type) = crate::http::multipart_bytes(&request.body)?;
                args.extend(["--header".into(), format!("Content-Type: {content_type}")]);
                binary = Some(bytes);
            }
        }
    }
    curl_import::command(&args, binary.as_deref(), powershell)
}

fn curl_body_mode(request: &Request, mime: Option<&str>) -> String {
    let mode = request.body_mode.trim().to_ascii_lowercase();
    if request.kind.eq_ignore_ascii_case("graphql") {
        "graphql"
    } else {
        match mode.as_str() {
            "none" | "text" | "raw" | "json" | "xml" | "form" | "urlencoded" | "multipart"
            | "binary" | "graphql" => mode.as_str(),
            _ => match mime {
                Some("application/x-www-form-urlencoded") => "form",
                Some("multipart/form-data") => "multipart",
                Some("application/octet-stream") => "binary",
                Some(mime) if mime == "application/json" || mime.ends_with("+json") => "json",
                _ => "text",
            },
        }
    }
    .to_owned()
}

fn curl_body(
    request: &Request,
    method: &str,
    mode: &str,
    url: &mut url::Url,
) -> Result<(Option<String>, Option<&'static str>), String> {
    let raw = &request.body;
    match mode {
        "none" => Ok((None, None)),
        "json" => {
            serde_json::from_str::<Value>(raw)
                .map_err(|error| format!("Invalid JSON body: {error}"))?;
            Ok((Some(raw.clone()), Some("application/json")))
        }
        "xml" => Ok((Some(raw.clone()), Some("application/xml"))),
        "form" | "urlencoded" => Ok((Some(raw.clone()), Some("application/x-www-form-urlencoded"))),
        "binary" => {
            let raw = raw.trim();
            if raw.len() > crate::http::MAX_BODY.div_ceil(3) * 4 {
                return Err("cURL binary body exceeds 20 MiB".into());
            }
            Ok((Some(raw.to_owned()), Some("application/octet-stream")))
        }
        "multipart" => Err("cURL multipart body requires form export".into()),
        "graphql" => {
            let operation = crate::http::graphql_envelope(raw, false)?;
            if method == "GET" {
                url.query_pairs_mut()
                    .extend_pairs(crate::http::graphql_parameters(&operation));
                Ok((None, None))
            } else {
                Ok((Some(operation.to_string()), Some("application/json")))
            }
        }
        _ if raw.is_empty() => Ok((None, None)),
        _ => Ok((Some(raw.clone()), Some("text/plain; charset=utf-8"))),
    }
}

fn curl_multipart(body: &str) -> Result<Vec<(&'static str, String)>, String> {
    if body.len() > 20 * 1024 * 1024 {
        return Err("Multipart body exceeds 20 MiB".into());
    }
    if body.trim_start().starts_with('[') {
        return crate::http::enabled_multipart_parts(body)?
            .into_iter()
            .map(curl_multipart_part)
            .collect();
    }
    let mut parts = Vec::new();
    for field in body.lines().filter(|line| !line.trim().is_empty()) {
        let (name, value) = field
            .split_once('=')
            .ok_or("Expected multipart name=value")?;
        let name = name.trim();
        validate_curl_part(name, value)?;
        if parts.len() == 256 {
            return Err("Expected 1–256 multipart parts".into());
        }
        parts.push(("--form-string", format!("{name}={value}")));
    }
    if parts.is_empty() {
        return Err("Expected 1–256 multipart parts".into());
    }
    Ok(parts)
}

fn validate_curl_part(name: &str, value: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('=') || name.chars().any(char::is_control) {
        return Err("Invalid cURL multipart field name".into());
    }
    if value.contains('\0') {
        return Err("cURL multipart arguments cannot contain NUL".into());
    }
    Ok(())
}

fn curl_multipart_part(part: crate::http::MultipartPart) -> Result<(&'static str, String), String> {
    let value = if part.base64 {
        let bytes = STANDARD
            .decode(part.value)
            .map_err(|_| "Invalid multipart Base64 part")?;
        String::from_utf8(bytes)
            .map_err(|_| "cURL literal multipart export requires UTF-8 part bytes")?
    } else {
        part.value
    };
    validate_curl_part(&part.name, &value)?;
    let headers = part.headers.lines().filter(|line| !line.trim().is_empty());
    let encoder = part
        .encoder
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    if part.filename.is_none()
        && part.mime.is_none()
        && headers.clone().next().is_none()
        && encoder.is_none()
    {
        return Ok(("--form-string", format!("{}={value}", part.name)));
    }

    let mut argument = format!("{}={}", part.name, curl_form_word(&value));
    if let Some(filename) = part.filename {
        if filename.contains(['/', '\\']) || filename.chars().any(char::is_control) {
            return Err("Invalid cURL multipart filename".into());
        }
        argument.push_str(";filename=");
        argument.push_str(&curl_form_word(&filename));
    }
    let mut has_type = part.mime.is_some();
    if let Some(mime) = part.mime {
        let line = format!("Content-Type: {mime}");
        header(&line)?;
        let media = mime.split(';').next().unwrap_or_default().trim();
        let (kind, subtype) = media.split_once('/').ok_or("Invalid multipart MIME type")?;
        method(kind).map_err(|_| "Invalid multipart MIME type")?;
        method(subtype).map_err(|_| "Invalid multipart MIME type")?;
        if media == mime {
            argument.push_str(";type=");
            argument.push_str(media);
        } else {
            argument.push_str(";headers=");
            argument.push_str(&curl_form_word(&line));
        }
    }
    let mut has_transfer = encoder.is_some();
    for line in headers {
        header(line)?;
        let (name, _) = line.split_once(':').ok_or("Invalid multipart header")?;
        match name.to_ascii_lowercase().as_str() {
            "content-disposition"
            | "content-length"
            | "transfer-encoding"
            | "trailer"
            | "proxy-authorization" => {
                return Err("cURL multipart framing headers cannot be overridden".into());
            }
            "content-type" if has_type => return Err("Duplicate multipart Content-Type".into()),
            "content-type" => has_type = true,
            "content-transfer-encoding" if has_transfer => {
                return Err("Multipart part must use a transfer header or an encoder".into());
            }
            "content-transfer-encoding" => has_transfer = true,
            _ => {}
        }
        argument.push_str(";headers=");
        argument.push_str(&curl_form_word(line));
    }
    if let Some(encoder) = encoder {
        if !matches!(
            encoder.as_str(),
            "binary" | "7bit" | "8bit" | "base64" | "quoted-printable"
        ) {
            return Err("Unsupported cURL multipart encoder".into());
        }
        if encoder == "7bit" && !value.is_ascii() {
            return Err("Multipart 7bit encoder requires ASCII bytes".into());
        }
        argument.push_str(";encoder=");
        argument.push_str(&encoder);
    }
    Ok(("--form", argument))
}

fn curl_form_word(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row[key].as_str().filter(|text| !text.is_empty())
}

pub(crate) fn har_metadata(row: &Value) -> Response {
    let mut headers = Vec::new();
    for entry in row["headers"].as_array().into_iter().flatten() {
        let name = entry
            .get(0)
            .and_then(Value::as_str)
            .or_else(|| text(entry, "name"));
        let value = entry
            .get(1)
            .and_then(Value::as_str)
            .or_else(|| entry["value"].as_str());
        if let (Some(name), Some(value)) = (name, value)
            && !crate::git::sensitive_name(name)
            && !name.contains(':')
            && !name.chars().any(char::is_control)
            && !value.contains(['\r', '\n', '\0'])
        {
            headers.push(format!("{name}: {value}"));
        }
    }
    if !headers.iter().any(|header| {
        header
            .split_once(':')
            .is_some_and(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    }) && let Some(mime) = text(row, "contentType").and_then(|mime| {
        mime.parse::<reqwest::header::HeaderValue>()
            .ok()
            .map(|_| mime)
    }) {
        headers.push(format!("Content-Type: {mime}"));
    }
    let status = row["status"]
        .as_u64()
        .or_else(|| row["statusCode"].as_u64());
    let reason = text(row, "statusText")
        .or_else(|| text(row, "statusMessage"))
        .filter(|reason| reason.len() <= 256 && !reason.chars().any(char::is_control))
        .unwrap_or("");
    let status = status.map_or_else(
        || "HAR response".to_owned(),
        |code| format!("{code} {reason}").trim_end().into(),
    );
    let version = text(row, "httpVersion").unwrap_or_default();
    let version = version.strip_prefix("HTTP/").unwrap_or(version);
    let network = match version {
        "0.9" | "1.0" | "1.1" | "2" | "2.0" | "3" | "3.0" => format!("HTTP/{version}"),
        _ => String::new(),
    };
    Response {
        status,
        headers: headers.join("\n"),
        elapsed_ms: row["elapsedMs"]
            .as_u64()
            .or_else(|| row["elapsedTime"].as_u64())
            .or_else(|| {
                row["elapsedMs"]
                    .as_f64()
                    .or_else(|| row["elapsedTime"].as_f64())
                    .map(f64::round)
                    .filter(|time| *time >= 0.0 && *time < u64::MAX as f64)
                    .map(|time| time as u64)
            })
            .unwrap_or(0),
        network,
        ..Response::default()
    }
}
