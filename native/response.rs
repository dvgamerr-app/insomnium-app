use std::{
    borrow::Cow,
    io::{self, Read, Write},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use sxd_document::{
    Package,
    dom::{ChildOfElement, Document, Element},
    parser, writer,
};
use sxd_xpath::{Context, Factory, Value as XPathValue, nodeset::Node};

use crate::{files, model::Response};

const XML_INPUT_LIMIT: usize = 1024 * 1024;
const XML_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const XML_DEPTH_LIMIT: usize = 64;
const XML_NODE_LIMIT: usize = 25_000;
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const MIME_SNIFF_BYTES: usize = 1024;
const PREVIEW_INPUT_LIMIT: usize = 20 * 1024 * 1024;
const BINARY_EXPORT_LIMIT: usize = 32 * 1024 * 1024;
const FORMATTED_TEXT_LIMIT: usize = 8 * 1024 * 1024;

pub fn format_body(body: &str, filter: &str) -> Result<String, String> {
    let xml = body.strip_prefix('\u{feff}').unwrap_or(body).trim_start();
    if xml.starts_with('<') {
        return format_xml(xml, filter);
    }
    match serde_json::from_str::<Value>(body) {
        Ok(json) => format_json(&json, filter),
        Err(_) => Ok(filter_lines(body, filter)),
    }
}

fn format_json(json: &Value, filter: &str) -> Result<String, String> {
    if filter.starts_with('$') {
        return crate::templates::json_path::select(json, filter);
    }
    if !filter.is_empty()
        && (!filter.starts_with('/')
            || filter
                .split('~')
                .skip(1)
                .any(|part| !part.starts_with(['0', '1'])))
    {
        return Err("Enter a JSON Pointer (/items/0) or JSONPath ($.items[*])".into());
    }
    let selected = json
        .pointer(filter)
        .ok_or("JSON Pointer does not match a value")?;
    let mut output = LimitedFormat(
        Vec::new(),
        FORMATTED_TEXT_LIMIT,
        "JSON output exceeds 8 MiB",
    );
    serde_json::to_writer_pretty(&mut output, selected).map_err(|error| error.to_string())?;
    String::from_utf8(output.0).map_err(|_| "Formatted JSON is not UTF-8".into())
}

fn filter_lines(body: &str, filter: &str) -> String {
    body.split_inclusive('\n')
        .filter(|line| line.contains(filter))
        .collect()
}

fn format_xml(body: &str, filter: &str) -> Result<String, String> {
    if body.len() > XML_INPUT_LIMIT {
        return Err("XML response exceeds the 1 MiB formatting limit".into());
    }
    if filter.len() > 512 {
        return Err("XPath expression exceeds 512 bytes".into());
    }
    if has_xml_doctype(body) {
        return Err("XML document type and entity declarations are unsupported".into());
    }
    let package = parser::parse(body).map_err(|error| format!("Invalid XML: {error}"))?;
    let document = package.as_document();
    let root = document
        .root()
        .children()
        .into_iter()
        .find_map(|child| child.element())
        .ok_or("XML has no root element")?;
    validate_xml_tree(root)?;

    let mut output = LimitedFormat(Vec::new(), XML_OUTPUT_LIMIT, "XML output exceeds 4 MiB");
    if filter.trim().is_empty() {
        indent_xml(root, 0, false);
        write_xml(&document, &mut output, true)?;
    } else {
        let xpath = Factory::new()
            .build(filter)
            .map_err(|error| format!("Invalid XPath: {error}"))?
            .ok_or("Enter an XPath expression")?;
        let mut context = Context::new();
        for namespace in root.namespaces_in_scope() {
            context.set_namespace(namespace.prefix(), namespace.uri());
        }
        if let Some(namespace) = root.default_namespace_uri() {
            if root.namespace_uri_for_prefix("default").is_none() {
                context.set_namespace("default", namespace);
            }
        }
        let value = xpath
            .evaluate(&context, document.root())
            .map_err(|error| format!("Could not evaluate XPath: {error}"))?;
        match value {
            XPathValue::Nodeset(nodes) => {
                for node in nodes.document_order() {
                    if !output.0.is_empty() {
                        write_xml_bytes(&mut output, b"\n")?;
                    }
                    match node {
                        Node::Root(_) => {
                            // Keep nodes unchanged while other selection entries reference the document.
                            write_xml(&document, &mut output, true)?;
                        }
                        Node::Element(element) => {
                            let package = Package::new();
                            let fragment = package.as_document();
                            let preserve_space = std::iter::successors(
                                element.parent().and_then(|parent| parent.element()),
                                |element| element.parent().and_then(|parent| parent.element()),
                            )
                            .find_map(|element| element.attribute_value((XML_NAMESPACE, "space")))
                                == Some("preserve");
                            let element = copy_element(element, fragment);
                            fragment.root().append_child(element);
                            indent_xml(element, 0, preserve_space);
                            write_xml(&fragment, &mut output, false)?;
                        }
                        _ => write_xml_bytes(&mut output, node.string_value().as_bytes())?,
                    }
                }
            }
            value => write_xml_bytes(&mut output, value.string().as_bytes())?,
        }
    }
    String::from_utf8(output.0).map_err(|error| error.to_string())
}

fn has_xml_doctype(mut prolog: &str) -> bool {
    loop {
        prolog = prolog.trim_start();
        let rest = if let Some(comment) = prolog.strip_prefix("<!--") {
            comment.split_once("-->")
        } else if let Some(instruction) = prolog.strip_prefix("<?") {
            instruction.split_once("?>")
        } else {
            return prolog.starts_with("<!DOCTYPE");
        };
        match rest {
            Some((_, rest)) => prolog = rest,
            None => return false,
        }
    }
}
fn validate_xml_tree(root: Element<'_>) -> Result<(), String> {
    let mut pending = vec![(root, 0)];
    let mut nodes = 1;
    while let Some((element, depth)) = pending.pop() {
        if depth >= XML_DEPTH_LIMIT {
            return Err("XML nesting exceeds 64 levels".into());
        }
        let children = element.children();
        nodes += children.len() + element.attributes().len();
        if nodes > XML_NODE_LIMIT {
            return Err("XML response exceeds 25000 nodes".into());
        }
        pending.extend(
            children
                .into_iter()
                .filter_map(|child| child.element())
                .map(|element| (element, depth + 1)),
        );
    }
    Ok(())
}

fn indent_xml(element: Element<'_>, depth: usize, preserve_space: bool) {
    let preserve_space = match element.attribute_value((XML_NAMESPACE, "space")) {
        Some("preserve") => true,
        Some("default") => false,
        _ => preserve_space,
    };
    let children = element.children();
    if children.is_empty() {
        return;
    }
    for child in &children {
        if let Some(child) = child.element() {
            indent_xml(child, depth + 1, preserve_space);
        }
    }
    if preserve_space
        || children.iter().any(|child| {
            child
                .text()
                .is_some_and(|text| !text.text().trim().is_empty())
        })
        || children.iter().all(|child| child.text().is_some())
    {
        return;
    }

    let document = element.document();
    let indentation = format!("\n{}", "  ".repeat(depth + 1));
    let closing = format!("\n{}", "  ".repeat(depth));
    let closing = ChildOfElement::Text(document.create_text(&closing));
    let children = children
        .into_iter()
        .filter(|child| child.text().is_none())
        .flat_map(|child| {
            [
                ChildOfElement::Text(document.create_text(&indentation)),
                child,
            ]
        })
        .chain(std::iter::once(closing));
    element.replace_children(children);
}

fn copy_element<'d>(original: Element<'_>, document: Document<'d>) -> Element<'d> {
    let copy = document.create_element(original.name());
    copy.set_preferred_prefix(original.preferred_prefix());
    copy.set_default_namespace_uri(original.recursive_default_namespace_uri());
    for namespace in original.namespaces_in_scope() {
        copy.register_prefix(namespace.prefix(), namespace.uri());
    }
    for attribute in original.attributes() {
        copy.set_attribute_value(attribute.name(), attribute.value())
            .set_preferred_prefix(attribute.preferred_prefix());
    }
    for child in original.children() {
        match child {
            ChildOfElement::Element(child) => copy.append_child(copy_element(child, document)),
            ChildOfElement::Text(child) => copy.append_child(document.create_text(child.text())),
            ChildOfElement::Comment(child) => {
                copy.append_child(document.create_comment(child.text()))
            }
            ChildOfElement::ProcessingInstruction(child) => copy.append_child(
                document.create_processing_instruction(child.target(), child.value()),
            ),
        }
    }
    copy
}

struct LimitedFormat(Vec<u8>, usize, &'static str);

impl Write for LimitedFormat {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() > self.1 {
            return Err(io::Error::other(self.2));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_xml(
    document: &Document<'_>,
    output: &mut LimitedFormat,
    declaration: bool,
) -> Result<(), String> {
    let start = output.0.len();
    writer::format_document(document, output).map_err(|error| error.to_string())?;
    if let Some(index) = output.0[start..]
        .windows(2)
        .position(|window| window == b"?>")
    {
        let end = start + index + 2;
        if declaration {
            if output.0.len() == XML_OUTPUT_LIMIT {
                return Err("XML output exceeds 4 MiB".into());
            }
            output.0.insert(end, b'\n');
        } else {
            output.0.drain(start..end);
        }
    }
    Ok(())
}

fn write_xml_bytes(output: &mut LimitedFormat, bytes: &[u8]) -> Result<(), String> {
    output.write_all(bytes).map_err(|error| error.to_string())
}
pub fn save(
    response: &Response,
    path: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<String, String> {
    let active = || {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            Err("Response save cancelled".to_owned())
        } else {
            Ok(())
        }
    };
    active()?;
    let destination = Path::new(path);
    files::validate_path(destination)?;
    let mut binary;
    let mut text = response.body.as_bytes();
    let mut file;
    let reader: &mut dyn Read = if let Some(large) = &response.large {
        file = large.reader(0)?;
        &mut *file
    } else if response.binary {
        let encoded = encoded_response(
            response,
            BINARY_EXPORT_LIMIT,
            "Binary response exceeds 32 MiB",
        )?;
        binary = base64::read::DecoderReader::new(encoded.as_bytes(), &STANDARD);
        &mut binary
    } else {
        &mut text
    };
    let directory = destination
        .parent()
        .ok_or("The response file needs a parent directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)
        .map_err(|error| format!("Could not stage response: {error}"))?;
    let mut chunk = [0; 128 * 1024];
    let mut written = 0;
    loop {
        active()?;
        let count = reader
            .read(&mut chunk)
            .map_err(|_| "Invalid binary response")?;
        if count == 0 {
            break;
        }
        written += count;
        if response.large.is_none() && response.binary && written > BINARY_EXPORT_LIMIT {
            return Err("Binary response exceeds 32 MiB".into());
        }
        staged
            .write_all(&chunk[..count])
            .map_err(|error| format!("Could not write response: {error}"))?;
    }
    if response
        .large
        .as_ref()
        .is_some_and(|large| written != large.len)
    {
        return Err("Incomplete response file".into());
    }
    active()?;
    staged
        .as_file()
        .sync_all()
        .map_err(|e| format!("Could not flush response: {e}"))?;
    active()?;
    staged
        .persist_noclobber(destination)
        .map_err(|error| format!("Could not save response: {}", error.error))?;
    Ok("Response saved".into())
}

pub fn response_bytes(response: &Response) -> Result<Cow<'_, [u8]>, String> {
    bounded_response_bytes(response, BINARY_EXPORT_LIMIT, "Response exceeds 32 MiB")
}

fn encoded_response<'a>(
    response: &'a Response,
    limit: usize,
    too_large: &str,
) -> Result<&'a str, String> {
    let encoded = response
        .body
        .strip_prefix("Base64:\n")
        .ok_or("Missing binary response data")?;
    if encoded.len() > limit.div_ceil(3) * 4 {
        return Err(too_large.into());
    }
    Ok(encoded)
}

fn bounded_response_bytes<'a>(
    response: &'a Response,
    limit: usize,
    too_large: &str,
) -> Result<Cow<'a, [u8]>, String> {
    if response.large.is_some() {
        return Err("Use Download to save the full response".into());
    }
    let bytes = if response.binary {
        Cow::Owned(
            STANDARD
                .decode(encoded_response(response, limit, too_large)?)
                .map_err(|_| "Invalid binary response")?,
        )
    } else {
        Cow::Borrowed(response.body.as_bytes())
    };
    if bytes.len() > limit {
        return Err(too_large.into());
    }
    Ok(bytes)
}

pub fn mime(response: &Response) -> String {
    let content_type = response_header(&response.headers, "content-type").unwrap_or("");
    response_media(response, content_type)
}

fn response_media(response: &Response, content_type: &str) -> String {
    let declared = media_type(content_type);
    if !generic_media(&declared) {
        return declared;
    }
    if !response.binary {
        return inferred_media(declared, response.body.as_bytes());
    }
    const PREFIX_GROUPS: usize = (MIME_SNIFF_BYTES + 1).div_ceil(3);
    let Some(encoded) = response.body.strip_prefix("Base64:\n") else {
        return declared;
    };
    let mut prefix = [0; PREFIX_GROUPS * 3];
    let encoded = &encoded.as_bytes()[..encoded.len().min(PREFIX_GROUPS * 4)];
    match STANDARD.decode_slice(encoded, &mut prefix) {
        Ok(length) => inferred_media(declared, &prefix[..length]),
        Err(_) => declared,
    }
}

pub fn display_text(response: &Response) -> Result<Option<Cow<'_, str>>, String> {
    let content_type = response_header(&response.headers, "content-type").unwrap_or("");
    let kind = response_media(response, content_type);
    if !text_media(&kind) {
        return Ok(None);
    }
    let bytes = bounded_response_bytes(
        response,
        PREVIEW_INPUT_LIMIT,
        "Response text exceeds 20 MiB",
    )?;
    match bytes {
        Cow::Borrowed(bytes) => decode_text(bytes, content_type, &kind).map(Some),
        Cow::Owned(mut bytes) => match decode_text(&bytes, content_type, &kind)? {
            Cow::Owned(text) => Ok(Some(Cow::Owned(text))),
            Cow::Borrowed(text) => {
                // Borrowed text is the original UTF-8 slice after any BOM.
                let offset = bytes.len() - text.len();
                bytes.drain(..offset);
                Ok(Some(Cow::Owned(String::from_utf8(bytes).map_err(
                    |_| "Response body contains invalid text for its declared charset",
                )?)))
            }
        },
    }
}

pub fn format_response(response: &Response, filter: &str) -> Result<String, String> {
    let content_type = response_header(&response.headers, "content-type").unwrap_or("");
    let bytes = bounded_response_bytes(
        response,
        PREVIEW_INPUT_LIMIT,
        "Response format exceeds 20 MiB",
    )?;
    let mime = inferred_media(media_type(content_type), &bytes);
    if !text_media(&mime)
        && (response.binary
            || mime.starts_with("image/")
            || mime.starts_with("audio/")
            || mime.starts_with("multipart/")
            || mime == "application/pdf")
    {
        return Err(
            "Formatting requires a text response. Use Preview or Save file for binary data.".into(),
        );
    }
    format_content(&bytes, content_type, &mime, filter)
}

fn generic_media(mime: &str) -> bool {
    matches!(
        mime,
        "" | "application/octet-stream" | "binary/octet-stream"
    )
}

fn inferred_media(declared: String, bytes: &[u8]) -> String {
    if !generic_media(&declared) {
        return declared;
    }
    let signatures: &[(&[u8], &str)] = &[
        (b"%PDF-", "application/pdf"),
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"II\x2a\0", "image/tiff"),
        (b"MM\0\x2a", "image/tiff"),
        (b"ID3", "audio/mpeg"),
        (b"fLaC", "audio/flac"),
    ];
    if let Some((_, media)) = signatures
        .iter()
        .find(|(magic, _)| bytes.starts_with(magic))
    {
        return (*media).into();
    }
    if bytes.starts_with(b"RIFF") {
        match bytes.get(8..12) {
            Some(b"WEBP") => return "image/webp".into(),
            Some(b"WAVE") => return "audio/wav".into(),
            _ => {}
        }
    }
    let sample = &bytes[..bytes.len().min(MIME_SNIFF_BYTES)];
    if xml_wide_encoding(sample).is_some() {
        return "application/xml".into();
    }
    if pdf_version(sample).is_some() {
        return "application/pdf".into();
    }
    let bom = encoding_rs::Encoding::for_bom(sample);
    let (encoding, offset) = bom.unwrap_or((encoding_rs::UTF_8, 0));
    let (text, _) = encoding.decode_without_bom_handling(&sample[offset..]);
    let text = text.trim_ascii_start();
    let prefix = text.as_bytes();
    for (tag, media) in [
        (b"<!doctype html".as_slice(), "text/html"),
        (b"<html", "text/html"),
        (b"<head", "text/html"),
        (b"<body", "text/html"),
        (b"<?xml", "application/xml"),
    ] {
        if prefix
            .get(..tag.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(tag))
            && prefix
                .get(tag.len())
                .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'>')
        {
            return media.into();
        }
    }
    if text.starts_with(['{', '[']) {
        let truncated = sample.len() < bytes.len();
        if match serde_json::from_str::<Value>(text) {
            Ok(_) => true,
            Err(error) => truncated && error.is_eof(),
        } {
            return "application/json".into();
        }
    }
    if bom.is_some() {
        return "text/plain".into();
    }
    declared
}

fn text_media(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || matches!(
            mime,
            "application/json" | "application/xml" | "application/csv" | "application/javascript"
        )
}

fn format_content(
    bytes: &[u8],
    content_type: &str,
    mime: &str,
    filter: &str,
) -> Result<String, String> {
    let body = decode_text(bytes, content_type, mime)?;
    if mime.ends_with("+json") || matches!(mime, "application/json" | "text/json") {
        let value =
            serde_json::from_str(&body).map_err(|error| format!("Invalid JSON: {error}"))?;
        return format_json(&value, filter);
    }
    if xml_media(mime) && mime != "application/xhtml+xml" {
        return format_xml(body.trim_start(), filter);
    }
    if text_media(mime) {
        return Ok(filter_lines(&body, filter));
    }
    format_body(&body, filter)
}

pub fn preview(response: &Response) -> Result<String, String> {
    let content_type = response_header(&response.headers, "content-type").unwrap_or("");
    let bytes = bounded_response_bytes(
        response,
        PREVIEW_INPUT_LIMIT,
        "Response preview exceeds 20 MiB",
    )?;
    let mime = inferred_media(media_type(content_type), &bytes);
    match mime.as_str() {
        "text/html" | "application/xhtml+xml" => {
            html_preview(&media_text(&bytes, content_type, &mime)?)
        }
        "text/csv" | "application/csv" | "text/tab-separated-values" => csv_preview(
            &media_text(&bytes, content_type, &mime)?,
            if mime == "text/tab-separated-values" {
                '\t'
            } else {
                ','
            },
        ),
        "application/pdf" => pdf_preview(&bytes),
        mime if mime.starts_with("multipart/") => multipart_preview(&bytes, content_type),
        mime if mime.starts_with("image/") => image_preview(&bytes, mime),
        mime if mime.starts_with("audio/") => Ok(audio_preview(&bytes, mime)),
        _ if response.binary && !text_media(&mime) => Ok(format!(
            "Binary response · {} bytes\nUse Save file to keep the captured bytes.",
            bytes.len()
        )),
        _ => format_content(&bytes, content_type, &mime, ""),
    }
}

fn media_text<'a>(bytes: &'a [u8], content_type: &str, mime: &str) -> Result<Cow<'a, str>, String> {
    if bytes.len() > 1024 * 1024 {
        return Err("Media text preview exceeds 1 MiB".into());
    }
    decode_text(bytes, content_type, mime)
}

fn decode_text<'a>(
    bytes: &'a [u8],
    content_type: &str,
    mime: &str,
) -> Result<Cow<'a, str>, String> {
    let (encoding, offset) = if let Some(bom) = encoding_rs::Encoding::for_bom(bytes) {
        bom
    } else if let Some(charset) = header_parameter(content_type, "charset") {
        (
            encoding_rs::Encoding::for_label(charset.as_bytes())
                .ok_or("Unsupported response charset")?,
            0,
        )
    } else if let Some(encoding) = xml_media(mime).then(|| xml_wide_encoding(bytes)).flatten() {
        (encoding, 0)
    } else if let Some(charset) = document_charset(bytes, mime) {
        (
            encoding_rs::Encoding::for_label(charset.as_bytes())
                .ok_or("Unsupported response charset")?,
            0,
        )
    } else {
        (encoding_rs::UTF_8, 0)
    };
    let (text, invalid) = encoding.decode_without_bom_handling(&bytes[offset..]);
    if invalid {
        return Err("Response body contains invalid text for its declared charset".into());
    }
    Ok(text)
}

fn xml_media(mime: &str) -> bool {
    mime.ends_with("+xml") || matches!(mime, "application/xml" | "text/xml")
}

fn xml_wide_encoding(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    if bytes.starts_with(b"<\0?\0x\0m\0l\0") {
        Some(encoding_rs::UTF_16LE)
    } else if bytes.starts_with(b"\0<\0?\0x\0m\0l") {
        Some(encoding_rs::UTF_16BE)
    } else {
        None
    }
}

fn document_charset(bytes: &[u8], mime: &str) -> Option<String> {
    let prefix = &bytes[..bytes.len().min(1024)];
    if xml_media(mime) {
        let prefix = String::from_utf8_lossy(prefix);
        let (attributes, _) = prefix.strip_prefix("<?xml")?.split_once("?>")?;
        if !attributes.starts_with([' ', '\r', '\n', '\t']) {
            return None;
        }
        let package = sxd_document::parser::parse(&format!("<xml{attributes}/>")).ok()?;
        return package
            .as_document()
            .root()
            .children()
            .iter()
            .find_map(|child| {
                child
                    .element()?
                    .attribute_value("encoding")
                    .map(str::to_owned)
            });
    }
    if mime != "text/html" {
        return None;
    }
    use html5ever::{parse_document, tendril::TendrilSink};
    use markup5ever_rcdom::{NodeData, RcDom};

    let prefix = String::from_utf8_lossy(prefix);
    let document = parse_document(RcDom::default(), Default::default()).one(prefix.as_ref());
    let mut nodes = vec![document.document.clone()];
    while let Some(node) = nodes.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref() == "meta"
            && name.ns.as_ref() == "http://www.w3.org/1999/xhtml"
        {
            let attrs = attrs.borrow();
            let attr = |name: &str| {
                attrs
                    .iter()
                    .find(|attr| attr.name.local.as_ref() == name)
                    .map(|attr| attr.value.as_ref())
            };
            if let Some(charset) = attr("charset") {
                return Some(charset.into());
            }
            if attr("http-equiv").is_some_and(|value| value.eq_ignore_ascii_case("content-type"))
                && let Some(charset) =
                    attr("content").and_then(|content| header_parameter(content, "charset"))
            {
                return Some(charset);
            }
        }
        nodes.extend(node.children.borrow().iter().rev().cloned());
    }
    None
}

pub fn suggested_name(response: &Response) -> String {
    if let Some(name) = disposition_label(&response.headers, false) {
        return name;
    }
    let mime = mime(response);
    let extension = match mime.as_str() {
        "text/html" | "application/xhtml+xml" => "html",
        "text/csv" | "application/csv" => "csv",
        "text/tab-separated-values" => "tsv",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        "application/json" => "json",
        "text/xml" | "application/xml" => "xml",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/svg+xml" => "svg",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/mpeg" => "mp3",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mp4" => "m4a",
        "audio/aac" => "aac",
        "audio/webm" => "webm",
        mime if mime.ends_with("+json") => "json",
        mime if mime.ends_with("+xml") => "xml",
        mime if mime.starts_with("text/") || (mime.is_empty() && !response.binary) => "txt",
        _ => "bin",
    };
    format!("response.{extension}")
}

fn response_header<'a>(headers: &'a str, wanted: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(wanted)
            .then(|| value.trim())
    })
}

fn media_type(header: &str) -> String {
    header
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn header_parameter(header: &str, wanted: &str) -> Option<String> {
    let mut found = header_parameters(header, false)?
        .into_iter()
        .filter(|(name, _, _)| name.eq_ignore_ascii_case(wanted));
    let (_, value, _) = found.next()?;
    found.next().is_none().then_some(value)
}

fn header_parameters(header: &str, strict: bool) -> Option<Vec<(&str, String, bool)>> {
    if header.len() > 16 * 1024 {
        return None;
    }
    let (_, mut rest) = header.split_once(';')?;
    let mut parameters = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while !rest.trim().is_empty() {
        if parameters.len() == 64 {
            return None;
        }
        let split = rest.find(['=', ';'])?;
        if rest.as_bytes()[split] == b';' {
            if strict {
                return None;
            }
            rest = &rest[split + 1..];
            continue;
        }
        let name = rest[..split].trim();
        if strict
            && (name.is_empty()
                || !name.bytes().all(parameter_token)
                || !seen.insert(name.to_ascii_lowercase()))
        {
            return None;
        }
        rest = rest[split + 1..].trim_start();
        let value;
        let quoted_value = rest.starts_with('"');
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut escaped = false;
            let mut decoded = String::new();
            let mut end = None;
            for (index, character) in quoted.char_indices() {
                if escaped {
                    if !matches!(character, '"' | '\\') {
                        decoded.push('\\');
                    }
                    decoded.push(character);
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == '"' {
                    end = Some(index);
                    break;
                } else {
                    decoded.push(character);
                }
            }
            value = decoded;
            rest = quoted.get(end? + 1..)?.trim_start();
            if !rest.is_empty() && !rest.starts_with(';') {
                return None;
            }
            rest = rest.strip_prefix(';').unwrap_or(rest);
        } else {
            let (raw, tail) = rest.split_once(';').unwrap_or((rest, ""));
            value = raw.trim().into();
            rest = tail;
        }
        parameters.push((name, value, quoted_value));
    }
    Some(parameters)
}

fn parameter_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn disposition_label(headers: &str, include_field: bool) -> Option<String> {
    let mut dispositions = headers.lines().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-disposition")
            .then_some(value.trim())
    });
    let value = dispositions.next()?;
    if dispositions.next().is_some() {
        return None;
    }
    let kind = value.split_once(';')?.0.trim();
    if kind.is_empty() || !kind.bytes().all(parameter_token) {
        return None;
    }
    let parameters = header_parameters(value, true)?;
    let get = |key: &str| {
        parameters
            .iter()
            .find(|(name, _, _)| name.eq_ignore_ascii_case(key))
    };
    let safe = |name: &str| !name.starts_with(' ') && files::safe_filename(name);
    get("filename*")
        .filter(|(_, _, quoted)| !quoted)
        .and_then(|(_, encoded, _)| decode_extended_name(encoded))
        .filter(|name| safe(name))
        .or_else(|| {
            let (_, name, quoted) = get("filename")?;
            (safe(name)
                && (*quoted
                    || name
                        .bytes()
                        .all(|byte| parameter_token(byte) || !byte.is_ascii())))
            .then(|| name.clone())
        })
        .or_else(|| {
            include_field
                .then(|| get("name").map(|(_, name, _)| name.clone()))
                .flatten()
        })
}

fn decode_extended_name(value: &str) -> Option<String> {
    let (charset, text) = value.split_once('\'')?;
    let (language, encoded) = text.split_once('\'')?;
    if language.len() > 64
        || !language
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    let mut characters = encoded.bytes();
    let mut bytes = Vec::new();
    while let Some(byte) = characters.next() {
        if byte == b'%' {
            let mut hex = || {
                characters
                    .next()
                    .and_then(|byte| char::from(byte).to_digit(16))
            };
            bytes.push((hex()? * 16 + hex()?) as u8);
        } else if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            bytes.push(byte);
        } else {
            return None;
        }
    }
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        None
    }
}

fn html_preview(source: &str) -> Result<String, String> {
    use html5ever::{parse_document, tendril::TendrilSink};
    use markup5ever_rcdom::{NodeData, RcDom};
    use std::fmt::Write as _;

    struct List {
        next: Option<i64>,
        step: i64,
    }

    let document = parse_document(RcDom::default(), Default::default()).one(source);
    let mut queue = vec![(document.document.clone(), false, false)];
    let mut lists: Vec<List> = Vec::new();
    let mut cells: Vec<usize> = Vec::new();
    let mut output = String::new();
    let mut has_preformatted_text = false;
    let mut count = 0;
    while let Some((node, leaving, mut preformatted)) = queue.pop() {
        count += 1;
        if count > 50_000 {
            return Err("HTML preview exceeds 50,000 traversal steps".into());
        }
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                let tag: &str = name.local.as_ref();
                let attrs = attrs.borrow();
                let attribute = |key| {
                    attrs
                        .iter()
                        .find(|attribute| attribute.name.local.as_ref() == key)
                };
                if matches!(
                    tag,
                    "head"
                        | "script"
                        | "style"
                        | "template"
                        | "noscript"
                        | "iframe"
                        | "object"
                        | "embed"
                        | "svg"
                ) || attribute("hidden").is_some()
                {
                    continue;
                }
                if tag == "br" {
                    if !preformatted && output.ends_with(' ') {
                        output.pop();
                    }
                    output.push('\n');
                    continue;
                }
                let block = matches!(
                    tag,
                    "address"
                        | "article"
                        | "aside"
                        | "section"
                        | "div"
                        | "p"
                        | "pre"
                        | "li"
                        | "ol"
                        | "ul"
                        | "dl"
                        | "dt"
                        | "dd"
                        | "figure"
                        | "figcaption"
                        | "footer"
                        | "header"
                        | "main"
                        | "nav"
                        | "table"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "blockquote"
                        | "hr"
                );
                if block {
                    if !preformatted && output.ends_with(' ') {
                        output.pop();
                    }
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                }
                preformatted |= tag == "pre";
                match (tag, leaving) {
                    ("ol" | "ul", true) => {
                        lists.pop();
                    }
                    ("ol", false) => {
                        let reversed = attribute("reversed").is_some();
                        let next = attribute("start")
                            .and_then(|value| value.value.trim().parse().ok())
                            .unwrap_or_else(|| {
                                if reversed {
                                    node.children.borrow().iter().filter(|child| {
                                        matches!(&child.data, NodeData::Element {name, ..} if name.local.as_ref() == "li")
                                    }).count() as i64
                                } else {
                                    1
                                }
                            });
                        lists.push(List {
                            next: Some(next),
                            step: if reversed { -1 } else { 1 },
                        });
                    }
                    ("ul", false) => lists.push(List {
                        next: None,
                        step: 1,
                    }),
                    ("li", false) => {
                        output.push_str(&"  ".repeat(lists.len().saturating_sub(1).min(64)));
                        if let Some(list) = lists.last_mut()
                            && let Some(next) = list.next
                        {
                            let number = attribute("value")
                                .and_then(|value| value.value.trim().parse::<i64>().ok())
                                .unwrap_or(next);
                            let _ = write!(output, "{number}. ");
                            list.next = Some(number.saturating_add(list.step));
                        } else {
                            output.push_str("• ");
                        }
                    }
                    ("tr", true) => {
                        cells.pop();
                    }
                    ("tr", false) => cells.push(0),
                    ("td" | "th", false) => {
                        if let Some(count) = cells.last_mut() {
                            if *count > 0 {
                                if output.ends_with(' ') {
                                    output.pop();
                                }
                                output.push_str(" | ");
                            }
                            *count += 1;
                        }
                    }
                    _ => {}
                }
                if !leaving && block {
                    queue.push((node.clone(), true, preformatted));
                }
            }
            NodeData::Text { contents } => {
                has_preformatted_text |= preformatted;
                for character in contents.borrow().chars() {
                    if preformatted {
                        if !character.is_control() || matches!(character, '\n' | '\t') {
                            output.push(character);
                        }
                    } else if character.is_ascii_whitespace() {
                        if !output.is_empty() && !output.ends_with([' ', '\n']) {
                            output.push(' ');
                        }
                    } else if !character.is_control() {
                        output.push(character);
                    }
                }
            }
            _ => {}
        }
        if !leaving {
            queue.extend(
                node.children
                    .borrow()
                    .iter()
                    .rev()
                    .map(|node| (node.clone(), false, preformatted)),
            );
        }
    }
    if output.len() > FORMATTED_TEXT_LIMIT {
        return Err("HTML output exceeds 8 MiB".into());
    }
    if output.trim().is_empty() {
        return Ok("No visible HTML text".into());
    }
    Ok(if has_preformatted_text {
        output.trim_matches(['\r', '\n']).to_owned()
    } else {
        output.trim().to_owned()
    })
}

pub(crate) fn csv_rows(
    input: &str,
    delimiter: char,
    limits: (usize, usize, usize),
    preview: bool,
) -> Result<(Vec<Vec<String>>, bool), String> {
    let (row_limit, column_limit, cell_limit) = limits;
    let mut chars = input.trim_start_matches('\u{feff}').chars().peekable();
    let mut rows = Vec::new();
    let mut truncated = false;
    while chars.peek().is_some() && rows.len() < row_limit {
        let mut row = Vec::new();
        loop {
            let mut value = String::new();
            let mut length = 0;
            let mut push = |character| {
                if row.len() == column_limit || length > cell_limit {
                    return;
                }
                value.push(if length == cell_limit {
                    '…'
                } else if !preview {
                    character
                } else {
                    match character {
                        '\r' | '\n' => '↵',
                        '\t' => ' ',
                        c if char::is_control(c) => '�',
                        c => c,
                    }
                });
                length += 1;
            };
            if chars.next_if_eq(&'"').is_some() {
                loop {
                    match chars.next() {
                        Some('"') if chars.next_if_eq(&'"').is_some() => push('"'),
                        Some('"') => break,
                        Some(character) => push(character),
                        None => return Err("Unclosed quoted CSV field".into()),
                    }
                }
            } else {
                while let Some(character) = chars.next_if(|character| {
                    !matches!(character, '\r' | '\n') && *character != delimiter
                }) {
                    if character == '"' {
                        return Err("Unexpected quote in CSV field".into());
                    }
                    push(character);
                }
            }
            if !preview && length > cell_limit {
                return Err("CSV cell exceeds 4096 characters".into());
            }
            if row.len() < column_limit {
                row.push(value);
            } else {
                truncated = true;
            }
            match chars.next() {
                None | Some('\n') => break,
                Some('\r') => {
                    chars.next_if_eq(&'\n');
                    break;
                }
                Some(character) if character == delimiter => {}
                _ => return Err("Expected a CSV field delimiter after closing quote".into()),
            }
        }
        rows.push(row);
    }
    truncated |= chars.peek().is_some();
    Ok((rows, truncated))
}

fn csv_preview(input: &str, delimiter: char) -> Result<String, String> {
    use std::fmt::Write as _;
    let (rows, truncated) = csv_rows(input, delimiter, (50, 12, 40), true)?;
    if rows.is_empty() {
        return Ok("No CSV rows".into());
    }
    let mut widths = vec![0; rows.iter().map(Vec::len).max().unwrap_or(0)];
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let mut output = String::new();
    for row in &rows {
        for (index, width) in widths.iter().copied().enumerate() {
            if index > 0 {
                output.push_str(" │ ");
            }
            let cell = row.get(index).map(String::as_str).unwrap_or("");
            let _ = write!(output, "{cell:width$}");
        }
        output.push('\n');
    }
    if truncated {
        output.push_str("Preview limited to 50 rows and 12 columns.\n");
    }
    Ok(output)
}

fn multipart_preview(bytes: &[u8], content_type: &str) -> Result<String, String> {
    use std::fmt::Write as _;

    let mut summary = MultipartSummary {
        output: String::new(),
        inspected: 0,
        shown: 0,
        nested_bytes: PREVIEW_INPUT_LIMIT,
    };
    inspect_multipart(bytes, content_type, "", 0, &mut summary)?;
    if summary.inspected > summary.shown {
        let _ = writeln!(
            summary.output,
            "At least {} additional parts omitted.",
            summary.inspected - summary.shown,
        );
    }
    Ok(summary.output)
}

struct MultipartSummary {
    output: String,
    inspected: usize,
    shown: usize,
    nested_bytes: usize,
}

fn inspect_multipart(
    bytes: &[u8],
    content_type: &str,
    prefix: &str,
    depth: usize,
    summary: &mut MultipartSummary,
) -> Result<(), String> {
    let boundary = header_parameter(content_type, "boundary")
        .filter(|boundary| {
            !boundary.is_empty()
                && boundary.len() <= 70
                && !boundary.ends_with(' ')
                && boundary
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&byte))
        })
        .ok_or("Missing or invalid multipart boundary")?;
    let marker = format!("--{boundary}");
    let mut start = None;
    let mut offset = 0;
    let mut count = 0;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let next = offset + line.len();
        let stripped = line.strip_suffix(b"\n").unwrap_or(line);
        let stripped = stripped.strip_suffix(b"\r").unwrap_or(stripped);
        let tail = stripped.strip_prefix(marker.as_bytes());
        if let Some(tail) = tail {
            let terminal = tail.strip_prefix(b"--");
            if terminal
                .unwrap_or(tail)
                .iter()
                .all(|byte| matches!(byte, b' ' | b'\t'))
            {
                if let Some(start) = start {
                    count += 1;
                    summary.inspected += 1;
                    if summary.inspected > 1000 {
                        return Err("Multipart preview exceeds 1000 parts".into());
                    }
                    let part: &[u8] = &bytes[start..offset];
                    let part = part
                        .strip_suffix(b"\r\n")
                        .or_else(|| part.strip_suffix(b"\n"))
                        .unwrap_or(part);
                    if summary.shown < 50 {
                        summary.shown += 1;
                        preview_part(part, &format!("{prefix}{count}."), depth, summary)?;
                    }
                }
                if terminal.is_some() {
                    if count == 0 {
                        return Err("Multipart response has no parts".into());
                    }
                    return Ok(());
                }
                start = Some(next);
            }
        }
        offset = next;
    }
    Err("Multipart response has no closing boundary".into())
}

fn preview_part(
    part: &[u8],
    position: &str,
    depth: usize,
    summary: &mut MultipartSummary,
) -> Result<(), String> {
    use std::fmt::Write as _;

    let (headers, body) = split_part(part)?;
    let content_type = response_header(&headers, "content-type").unwrap_or("text/plain");
    let label = disposition_label(&headers, true);
    let transfer = response_header(&headers, "content-transfer-encoding")
        .unwrap_or("")
        .to_ascii_lowercase();
    let decoded = decode_part(body, &transfer);
    let mime = inferred_media(media_type(content_type), decoded.as_deref().unwrap_or(body));
    let output = &mut summary.output;
    let _ = write!(output, "{position} {mime} · {} captured bytes", body.len());
    if let Some(label) = label {
        let label: String = label
            .chars()
            .filter(|character| !character.is_control())
            .take(100)
            .collect();
        let _ = write!(output, " · {label}");
    }
    let decoded = match decoded {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(output, " · {error}");
            return Ok(());
        }
    };
    if !matches!(transfer.as_str(), "" | "7bit" | "8bit" | "binary") {
        let _ = write!(output, " · {transfer} · {} decoded bytes", decoded.len());
    }
    if text_media(&mime) && !decoded.is_empty() && decoded.len() <= 4096 {
        match decode_text(&decoded, content_type, &mime) {
            Ok(text) => {
                let mut chars = text.chars();
                let excerpt: String = chars
                    .by_ref()
                    .take(160)
                    .flat_map(char::escape_debug)
                    .collect();
                let suffix = if chars.next().is_some() { "…" } else { "" };
                let _ = write!(output, "\n  {excerpt}{suffix}");
            }
            Err(error) => {
                let _ = write!(output, " · {error}");
            }
        }
    }
    output.push('\n');
    if mime.starts_with("multipart/") {
        if depth >= 3 || decoded.len() > summary.nested_bytes || summary.shown == 50 {
            summary
                .output
                .push_str("  Nested parts omitted by preview limits.\n");
        } else {
            summary.nested_bytes -= decoded.len();
            inspect_multipart(&decoded, content_type, position, depth + 1, summary)?;
        }
    }
    Ok(())
}

fn decode_part<'a>(body: &'a [u8], transfer: &str) -> Result<Cow<'a, [u8]>, &'static str> {
    match transfer {
        "" | "7bit" | "8bit" | "binary" => Ok(Cow::Borrowed(body)),
        "base64" => {
            let encoded = if let Some(index) = body.iter().position(u8::is_ascii_whitespace) {
                let mut encoded = Vec::with_capacity(body.len());
                encoded.extend_from_slice(&body[..index]);
                encoded.extend(
                    body[index..]
                        .iter()
                        .copied()
                        .filter(|byte| !byte.is_ascii_whitespace()),
                );
                Cow::Owned(encoded)
            } else {
                Cow::Borrowed(body)
            };
            STANDARD
                .decode(encoded)
                .map(Cow::Owned)
                .map_err(|_| "Invalid Base64 part")
        }
        "quoted-printable" => {
            let mut decoded = Vec::with_capacity(body.len());
            for line in body.split_inclusive(|byte| *byte == b'\n') {
                let (data, newline) = if let Some(data) = line.strip_suffix(b"\r\n") {
                    (data, b"\r\n".as_slice())
                } else if let Some(data) = line.strip_suffix(b"\n") {
                    (data, b"\n".as_slice())
                } else {
                    (line, b"".as_slice())
                };
                let end = data
                    .iter()
                    .rposition(|byte| !matches!(byte, b' ' | b'\t'))
                    .map_or(0, |index| index + 1);
                let data = &data[..end];
                let (data, newline) = match data.strip_suffix(b"=") {
                    Some(data) if !newline.is_empty() => (data, b"".as_slice()),
                    _ => (data, newline),
                };
                let mut data = data.iter().copied();
                while let Some(byte) = data.next() {
                    if byte == b'=' {
                        let mut hex = || {
                            data.next()
                                .and_then(|byte| char::from(byte).to_digit(16))
                                .ok_or("Invalid quoted-printable part")
                        };
                        decoded.push((hex()? * 16 + hex()?) as u8);
                    } else {
                        decoded.push(byte);
                    }
                }
                decoded.extend_from_slice(newline);
            }
            Ok(Cow::Owned(decoded))
        }
        _ => Err("Unsupported part transfer encoding"),
    }
}

fn split_part(part: &[u8]) -> Result<(Cow<'_, str>, &[u8]), String> {
    if let Some(body) = part
        .strip_prefix(b"\r\n")
        .or_else(|| part.strip_prefix(b"\n"))
    {
        return Ok((Cow::Borrowed(""), body));
    }
    let headers = &part[..part.len().min(8192)];
    for (index, _) in headers.iter().enumerate() {
        let size = if headers[index..].starts_with(b"\r\n\r\n") {
            4
        } else if headers[index..].starts_with(b"\n\n") {
            2
        } else {
            continue;
        };
        let headers = String::from_utf8_lossy(&part[..index]);
        let body = &part[index + size..];
        if !headers.lines().any(|line| line.starts_with([' ', '\t'])) {
            return Ok((headers, body));
        }
        let mut unfolded = String::with_capacity(headers.len());
        for line in headers.lines() {
            if let Some(rest) = line.strip_prefix([' ', '\t']) {
                if unfolded.is_empty() {
                    return Err("Invalid multipart header continuation".into());
                }
                unfolded.push(' ');
                unfolded.push_str(rest.trim_start_matches([' ', '\t']));
            } else {
                if !unfolded.is_empty() {
                    unfolded.push('\n');
                }
                unfolded.push_str(line);
            }
        }
        return Ok((Cow::Owned(unfolded), body));
    }
    Err("Multipart part headers are missing or exceed 8 KiB".into())
}

fn pdf_version(bytes: &[u8]) -> Option<&[u8]> {
    let signature = bytes[..bytes.len().min(MIME_SNIFF_BYTES)]
        .windows(5)
        .position(|window| window == b"%PDF-")?;
    bytes
        .get(signature + 5..signature + 8)
        .filter(|value| value[0].is_ascii_digit() && value[1] == b'.' && value[2].is_ascii_digit())
}

fn pdf_preview(bytes: &[u8]) -> Result<String, String> {
    let version = pdf_version(bytes).ok_or("Missing or invalid PDF version marker")?;
    Ok(format!(
        "PDF {} · {} bytes\nUse Save file to open the document in a PDF reader.",
        String::from_utf8_lossy(version),
        bytes.len()
    ))
}

fn image_preview(bytes: &[u8], mime: &str) -> Result<String, String> {
    if mime == "image/svg+xml" {
        return Ok(format!("SVG · {} bytes", bytes.len()));
    }
    let reader = image::ImageReader::new(io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Could not identify the image format")?;
    let Some(format) = reader.format() else {
        return Ok(format!("{mime} · {} bytes", bytes.len()));
    };
    let (width, height) = match reader.into_dimensions() {
        Ok(dimensions) => dimensions,
        Err(image::ImageError::Unsupported(_)) => {
            return Ok(format!("{format:?} · {} bytes", bytes.len()));
        }
        Err(_) => return Err("Could not read image dimensions".into()),
    };
    Ok(format!(
        "{format:?} · {width} × {height} · {} bytes",
        bytes.len()
    ))
}

fn audio_preview(bytes: &[u8], mime: &str) -> String {
    if let Some((channels, hz, seconds)) = wave_metadata(bytes) {
        return format!(
            "WAV · {channels} channels · {hz} Hz · {seconds:.2} s · {} bytes",
            bytes.len()
        );
    }
    if bytes.starts_with(b"fLaC") && bytes.len() >= 42 && bytes[4] & 0x7f == 0 {
        let packed = u64::from_be_bytes(bytes[18..26].try_into().expect("eight bytes"));
        let hz = packed >> 44;
        let channels = 1 + ((packed >> 41) & 7);
        let samples = packed & 0xf_ffff_ffff;
        if hz != 0 && samples != 0 {
            return format!(
                "FLAC · {channels} channels · {hz} Hz · {:.2} s · {} bytes",
                samples as f64 / hz as f64,
                bytes.len()
            );
        }
    }
    let format = if bytes.starts_with(b"OggS") {
        "Ogg"
    } else if bytes.starts_with(b"ID3") {
        "MPEG audio"
    } else {
        mime
    };
    format!("{format} · {} bytes", bytes.len())
}

fn wave_metadata(bytes: &[u8]) -> Option<(u16, u32, f64)> {
    if !bytes.starts_with(b"RIFF") || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut offset = 12;
    let mut format = None;
    let mut data_size = None;
    while offset + 8 <= bytes.len() {
        let kind = &bytes[offset..offset + 4];
        let length = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let data = bytes.get(offset + 8..offset.checked_add(8)?.checked_add(length)?)?;
        if kind == b"fmt " && data.len() >= 16 {
            let channels = u16::from_le_bytes(data[2..4].try_into().ok()?);
            let hz = u32::from_le_bytes(data[4..8].try_into().ok()?);
            let rate = u32::from_le_bytes(data[8..12].try_into().ok()?);
            if channels != 0 && hz != 0 && rate != 0 {
                format = Some((channels, hz, rate));
            }
        } else if kind == b"data" {
            data_size = Some(length);
        }
        if let (Some((channels, hz, rate)), Some(size)) = (format, data_size) {
            return Some((channels, hz, size as f64 / f64::from(rate)));
        }
        offset = offset
            .checked_add(8)?
            .checked_add(length)?
            .checked_add(length % 2)?;
    }
    None
}
