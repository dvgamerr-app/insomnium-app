use reqwest::header::{HeaderName, HeaderValue};
use std::collections::{HashMap, HashSet, VecDeque};

const HEAD_LIMIT: usize = 65_536;

pub(in super::super) fn interleaved(rows: &[(&str, HeaderName)]) -> bool {
    let mut seen = HashSet::new();
    let mut previous = None;
    for (_, name) in rows {
        if previous != Some(name) && !seen.insert(name) {
            return true;
        }
        previous = Some(name);
    }
    false
}

pub(super) fn reorder(head: &[u8], rows: &[(&str, HeaderName)]) -> Result<Vec<u8>, String> {
    if head.len() > HEAD_LIMIT || !head.ends_with(b"\r\n\r\n") {
        return Err("Exact header order requires a complete request head of at most 64 KiB".into());
    }
    let first = head
        .windows(2)
        .position(|pair| pair == b"\r\n")
        .ok_or("Invalid exact-order HTTP request line")?;
    let mut request_line = head[..first].split(|byte| *byte == b' ');
    let method = request_line.next().unwrap_or_default();
    let target = request_line.next().unwrap_or_default();
    if reqwest::Method::from_bytes(method).is_err()
        || target.is_empty()
        || target.iter().any(|byte| *byte <= b' ' || *byte == 127)
        || request_line.next() != Some(b"HTTP/1.1".as_slice())
        || request_line.next().is_some()
    {
        return Err("Invalid exact-order HTTP/1.1 request line".into());
    }
    let mut remaining = &head[first + 2..head.len() - 2];
    let mut lines = Vec::new();
    let mut available: HashMap<HeaderName, VecDeque<usize>> = HashMap::new();
    while !remaining.is_empty() {
        let end = remaining
            .windows(2)
            .position(|pair| pair == b"\r\n")
            .ok_or("Invalid exact-order HTTP header terminator")?;
        let line = &remaining[..end];
        let colon = line
            .iter()
            .position(|byte| *byte == b':')
            .ok_or("Invalid exact-order HTTP header row")?;
        let name = HeaderName::from_bytes(&line[..colon])
            .map_err(|_| "Invalid exact-order HTTP header name")?;
        HeaderValue::from_bytes(&line[colon + 1..])
            .map_err(|_| "Invalid exact-order HTTP header value")?;
        available.entry(name).or_default().push_back(lines.len());
        lines.push((line, colon));
        remaining = &remaining[end + 2..];
    }
    if rows.len() > lines.len() {
        return Err("A supplied header row has no serialized value".into());
    }
    let mut output = Vec::with_capacity(head.len());
    output.extend_from_slice(&head[..first + 2]);
    let mut consumed = vec![false; lines.len()];
    for (spelling, name) in rows {
        if !HeaderName::from_bytes(spelling.as_bytes()).is_ok_and(|parsed| parsed == *name) {
            return Err("Exact header spelling does not match its header name".into());
        }
        let index = available
            .get_mut(name)
            .and_then(VecDeque::pop_front)
            .ok_or("A supplied header row has no serialized value")?;
        let (line, colon) = lines[index];
        output.extend_from_slice(spelling.as_bytes());
        output.push(b':');
        // Hyper inserts one separator space even for an empty HeaderValue.
        if line[colon + 1..] != *b" " {
            output.extend_from_slice(&line[colon + 1..]);
        }
        output.extend_from_slice(b"\r\n");
        consumed[index] = true;
    }
    for ((line, _), used) in lines.into_iter().zip(consumed) {
        if !used {
            output.extend_from_slice(line);
            output.extend_from_slice(b"\r\n");
        }
    }
    output.extend_from_slice(b"\r\n");
    if output.len() > HEAD_LIMIT {
        return Err("Exact-order HTTP request head exceeds 64 KiB".into());
    }
    Ok(output)
}
