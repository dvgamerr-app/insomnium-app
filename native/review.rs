use std::fmt::Write as _;

use url::Url;

use crate::model::Request;

pub const PAGE_SIZE: usize = 50;

pub fn preview(requests: &[Request], page: usize) -> String {
    let start = page.saturating_mul(PAGE_SIZE);
    let mut output = String::new();
    for (index, request) in requests.iter().enumerate().skip(start).take(PAGE_SIZE) {
        let _ = writeln!(
            output,
            "{}. {} {} · {} · {}",
            index + 1,
            safe_label(&request.kind, 20),
            safe_label(&request.method, 32),
            endpoint(&request.url),
            safe_label(&request.name, 100),
        );
        if !request.imported_network.is_empty() {
            let keys = request
                .imported_network
                .lines()
                .filter_map(|s| s.split_once('='))
                .map(|(key, value)| {
                    if matches!(
                        key,
                        "retry"
                            | "retry_delay_ms"
                            | "timeout_ms"
                            | "connect_timeout_ms"
                            | "max_response_bytes"
                            | "redirects"
                    ) && !value.is_empty()
                        && value.len() <= 10
                        && value.bytes().all(|byte| byte.is_ascii_digit())
                    {
                        format!("{key}={value}")
                    } else {
                        key.to_owned()
                    }
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                output,
                "   {} · {} B body · {} B headers · session options: {}",
                safe_label(&request.body_mode, 24),
                request.body.len(),
                request.headers.len(),
                keys
            );
            if request.imported_network.lines().any(|line| {
                line.split_once('=').is_some_and(|(key, value)| {
                    key == "retry"
                        && value.len() <= 10
                        && value.bytes().all(|byte| byte.is_ascii_digit())
                        && value.parse::<u64>().is_ok_and(|count| count > 0)
                })
            }) {
                output.push_str("   Retries may send requests more than once.\n");
            }
            if !request.auth.is_empty() {
                output.push_str("   Auth included in workspace\n");
            }
        }
        if !request.file_cookies.is_empty() {
            let _ = writeln!(
                output,
                "   {} file cookies · session only, replaces collection jar for this request",
                request.file_cookies.len()
            );
        }
    }
    output
}

fn endpoint(raw: &str) -> String {
    let raw = raw.trim();
    if raw.len() > 16 * 1024 || raw.chars().any(is_hidden) {
        return "[URL unavailable]".into();
    }
    let Ok(url) = Url::parse(raw) else {
        return "[URL unavailable]".into();
    };
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") || url.host_str().is_none() {
        return "[URL unavailable]".into();
    }
    let origin = url.origin().ascii_serialization();
    format!(
        "{}{}",
        safe_label(&origin, 300),
        safe_label(url.path(), 180)
    )
}

fn safe_label(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let mut result: String = chars
        .by_ref()
        .take(limit)
        .map(|character| {
            if is_hidden(character) {
                '�'
            } else {
                character
            }
        })
        .collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

fn is_hidden(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{070f}' | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
                | '\u{110bd}' | '\u{110cd}' | '\u{13430}'..='\u{13455}' | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}'
        )
}
