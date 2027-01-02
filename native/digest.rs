use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use digest_auth::{
    Algorithm, AlgorithmType, AuthContext, AuthorizationHeader, Charset, Qop, WwwAuthenticateHeader,
};

use reqwest::{
    Client, Request, Response, ResponseBuilderExt, StatusCode,
    header::{ACCEPT_ENCODING, AUTHORIZATION, HeaderValue, PROXY_AUTHENTICATE, WWW_AUTHENTICATE},
};

const HEADER_LIMIT: usize = 16 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Target {
    Origin,
    Proxy,
}

pub async fn execute(
    client: &Client,
    mut wire: Request,
    username: &str,
    password: &str,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<(Response, Option<crate::http::ReceivedBody>), String> {
    check_cancel(cancel)?;
    let deadline = Instant::now() + timeout;
    if wire.headers().contains_key(AUTHORIZATION) {
        return send(client, wire, cancel, deadline)
            .await
            .map(|response| (response, None));
    }
    validate_credentials(username, password)?;
    wire.headers_mut()
        .entry(ACCEPT_ENCODING)
        .or_insert(HeaderValue::from_static("identity"));
    let url = wire.url();
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || wire.method() == reqwest::Method::CONNECT
    {
        return Err("Digest requires an HTTP(S) origin-form request without embedded credentials or fragments".into());
    }
    let body = wire
        .body()
        .map(|body| {
            body.as_bytes()
                .ok_or("Digest requires a replayable in-memory request body")
        })
        .transpose()?
        .unwrap_or_default();
    let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let mut context = AuthContext::new_with_method(
        username,
        password,
        target,
        Some(body),
        wire.method().as_str().into(),
    );
    let mut response = send(client, clone_request(&wire)?, cancel, deadline).await?;
    if response.status() != StatusCode::UNAUTHORIZED {
        return Ok((response, None));
    }
    if response.url() != url {
        return Err("Digest will not respond to a redirected challenge".into());
    }
    let mut prompt = challenge(&response, &context, None, Target::Origin)?
        .ok_or("Server did not offer a supported Digest challenge")?;

    for attempt in 0..2 {
        check_cancel(cancel)?;
        context.set_custom_cnonce(uuid::Uuid::new_v4().simple().to_string());
        let answer = prompt
            .respond(&context)
            .map_err(|_| "Could not construct Digest authorization")?;
        let mut request = clone_request(&wire)?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, authorization(&answer)?);
        response = send(client, request, cancel, deadline).await?;
        if response.url() != url {
            return Err("Digest authorization response came from a redirected URL".into());
        }
        if response.status() != StatusCode::UNAUTHORIZED {
            return verify(
                response,
                &answer,
                &context,
                cancel,
                deadline,
                Target::Origin,
            )
            .await;
        }
        if attempt == 0 {
            if let Some(next) = challenge(&response, &context, Some(&prompt), Target::Origin)? {
                prompt = next;
                continue;
            }
        }
        return Ok((response, None));
    }
    Ok((response, None))
}

fn clone_request(wire: &Request) -> Result<Request, String> {
    wire.try_clone()
        .ok_or_else(|| "Digest request cannot be replayed".into())
}

async fn send(
    client: &Client,
    mut request: Request,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Response, String> {
    check_cancel(cancel)?;
    let remaining = check_deadline(deadline)?;
    *request.timeout_mut() = Some(
        request
            .timeout()
            .copied()
            .map_or(remaining, |timeout| timeout.min(remaining)),
    );
    let result = client.execute(request).await;
    check_cancel(cancel)?;
    check_deadline(deadline)?;
    result.map_err(|error| error.without_url().to_string())
}

fn check_deadline(deadline: Instant) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or_else(|| "Digest request timed out".into())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Digest request cancelled".into());
    }
    Ok(())
}

pub(crate) fn validate_credentials(username: &str, password: &str) -> Result<(), String> {
    if username.is_empty()
        || username.contains(':')
        || username
            .chars()
            .chain(password.chars())
            .any(char::is_control)
        || username.len() + password.len() > HEADER_LIMIT
    {
        return Err("Invalid Digest credentials".into());
    }
    Ok(())
}

pub(crate) fn challenge(
    response: &Response,
    context: &AuthContext<'_>,
    previous: Option<&WwwAuthenticateHeader>,
    target: Target,
) -> Result<Option<WwwAuthenticateHeader>, String> {
    let mut total = 0;
    let mut selected = None;
    let header = match target {
        Target::Origin => WWW_AUTHENTICATE,
        Target::Proxy => PROXY_AUTHENTICATE,
    };
    for header in response.headers().get_all(header) {
        total += header.as_bytes().len();
        if total > HEADER_LIMIT {
            return Err("Digest challenges exceed 16 KiB".into());
        }
        let Ok(header) = std::str::from_utf8(header.as_bytes()) else {
            continue;
        };
        let Ok(parts) = comma_parts(header) else {
            continue;
        };
        let mut digest = None;
        for part in parts.into_iter().chain(std::iter::once("")) {
            let split = part
                .find(|ch: char| ch == '=' || ch.is_ascii_whitespace())
                .unwrap_or(part.len());
            let (word, tail) = part.split_at(split);
            let rest = tail.trim_start();
            if rest.starts_with('=') {
                if let Some(fields) = &mut digest {
                    Vec::push(fields, part);
                }
                continue;
            }
            if let Some(fields) = digest.take() {
                let candidate =
                    directive_map(&fields).and_then(|fields| digest_prompt(fields, context));
                if let Ok(candidate) = candidate {
                    let comparable = previous.is_none_or(|old| {
                        candidate.stale
                            && candidate.nonce != old.nonce
                            && candidate.realm == old.realm
                            && candidate.algorithm == old.algorithm
                            && candidate.charset == old.charset
                            && candidate.qop == old.qop
                            && candidate.userhash == old.userhash
                    });
                    if comparable
                        && selected
                            .as_ref()
                            .is_none_or(|old| strength(&candidate) > strength(old))
                    {
                        selected = Some(candidate);
                    }
                }
            }
            if word.eq_ignore_ascii_case("digest") && !rest.is_empty() {
                digest = Some(vec![rest]);
            }
        }
    }
    Ok(selected)
}

fn strength(prompt: &WwwAuthenticateHeader) -> (u8, bool) {
    let algorithm = match prompt.algorithm.algo {
        AlgorithmType::MD5 => 0,
        AlgorithmType::SHA2_256 => 1,
        AlgorithmType::SHA2_512_256 => 2,
    };
    (
        algorithm,
        prompt
            .qop
            .as_ref()
            .is_some_and(|qop| qop.contains(&Qop::AUTH_INT)),
    )
}

fn digest_prompt(
    mut fields: HashMap<String, String>,
    context: &AuthContext<'_>,
) -> Result<WwwAuthenticateHeader, String> {
    let algorithm = fields
        .get("algorithm")
        .map_or(Ok(Algorithm::default()), |value| {
            [
                "MD5",
                "MD5-sess",
                "SHA-256",
                "SHA-256-sess",
                "SHA-512-256",
                "SHA-512-256-sess",
            ]
            .into_iter()
            .find(|name| name.eq_ignore_ascii_case(value))
            .and_then(|name| name.parse().ok())
            .ok_or("Unsupported Digest algorithm")
        })?;
    let charset = match fields.get("charset").map(String::as_str) {
        Some(value) if value.eq_ignore_ascii_case("utf-8") => Charset::UTF8,
        None => Charset::ASCII,
        _ => return Err("Unsupported Digest charset".into()),
    };
    let realm = fields
        .remove("realm")
        .ok_or("Digest challenge is missing its realm")?;
    let nonce = fields
        .remove("nonce")
        .filter(|value| !value.is_empty())
        .ok_or("Digest challenge is missing its nonce")?;
    if charset == Charset::ASCII
        && !(realm.is_ascii() && context.username.is_ascii() && context.password.is_ascii())
    {
        return Err("Non-ASCII Digest credentials require a UTF-8 challenge".into());
    }
    let qop = fields
        .get("qop")
        .map(|value| {
            let mut supported = value.split(',').map(str::trim);
            let qop = if supported
                .clone()
                .any(|qop| qop.eq_ignore_ascii_case("auth-int"))
            {
                Qop::AUTH_INT
            } else if supported.any(|qop| qop.eq_ignore_ascii_case("auth")) {
                Qop::AUTH
            } else {
                return Err("Unsupported Digest quality of protection");
            };
            Ok(vec![qop])
        })
        .transpose()?;
    if qop.is_none() && algorithm.sess {
        return Err("Digest session algorithms require a quality-of-protection directive".into());
    }
    let flag = |key| match fields.get(key).map(String::as_str) {
        Some(value) if value.eq_ignore_ascii_case("true") => Ok(true),
        Some(value) if value.eq_ignore_ascii_case("false") => Ok(false),
        None => Ok(false),
        _ => Err("Invalid Digest challenge flag"),
    };
    let stale = flag("stale")?;
    let userhash = flag("userhash")?;
    Ok(WwwAuthenticateHeader {
        domain: None,
        realm,
        nonce,
        opaque: fields.remove("opaque"),
        stale,
        algorithm,
        qop,
        userhash,
        charset,
        nc: 0,
    })
}

pub(crate) fn authorization(answer: &AuthorizationHeader) -> Result<HeaderValue, String> {
    let header = answer.to_string();
    let header = if answer.userhash || answer.username.is_ascii() {
        header
    } else {
        let quoted = answer.username.replace('\\', "\\\\").replace('"', "\\\"");
        let prefix = format!("Digest username=\"{quoted}\"");
        let rest = header
            .strip_prefix(&prefix)
            .ok_or("Could not encode Digest username")?;
        let mut encoded = String::from("Digest username*=UTF-8''");
        for byte in answer.username.bytes() {
            if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
                encoded.push(char::from(byte));
            } else {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
        encoded.push_str(rest);
        encoded
    };
    let mut header = HeaderValue::from_bytes(header.as_bytes())
        .map_err(|_| "Invalid Digest authorization header")?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) async fn verify(
    response: Response,
    answer: &AuthorizationHeader,
    context: &AuthContext<'_>,
    cancel: &AtomicBool,
    deadline: Instant,
    target: Target,
) -> Result<(Response, Option<crate::http::ReceivedBody>), String> {
    // Response::chunk discards trailers, including the server proof on streamed replies.
    let url = response.url().clone();
    let (head, mut stream) = hyper::Response::<reqwest::Body>::from(response).into_parts();
    let header = match target {
        Target::Origin => "authentication-info",
        Target::Proxy => "proxy-authentication-info",
    };
    let body = crate::http::read_body(&mut stream, cancel, deadline, crate::http::MAX_BODY).await?;
    check_deadline(deadline)?;
    let proof = head
        .headers
        .get_all(header)
        .iter()
        .chain(body.trailers.get_all(header).iter());
    verify_info(proof, body.bytes.in_memory()?, answer, context)?;
    let mut response = hyper::Response::builder()
        .url(url)
        .status(head.status)
        .version(head.version)
        .body(Vec::<u8>::new())
        .map_err(|_| "Invalid Digest response metadata")?;
    *response.headers_mut() = head.headers;
    response.extensions_mut().extend(head.extensions);
    Ok((response.into(), Some(body)))
}

fn verify_info<'a>(
    headers: impl Iterator<Item = &'a HeaderValue>,
    body: &[u8],
    answer: &AuthorizationHeader,
    context: &AuthContext<'_>,
) -> Result<(), String> {
    let mut total = 0;
    let mut parts = Vec::new();
    for header in headers {
        total += header.as_bytes().len();
        if total > HEADER_LIMIT {
            return Err("Digest server proof exceeds 16 KiB".into());
        }
        let header = header
            .to_str()
            .map_err(|_| "Invalid Digest server proof header")?;
        parts.extend(comma_parts(header)?);
    }
    let fields = directive_map(&parts)?;
    let Some(proof) = fields.get("rspauth") else {
        return Ok(());
    };
    let qop = answer.qop.map(|qop| match qop {
        Qop::AUTH => "auth",
        Qop::AUTH_INT => "auth-int",
    });
    if fields
        .get("qop")
        .is_some_and(|value| !qop.is_some_and(|qop| value.eq_ignore_ascii_case(qop)))
        || fields
            .get("cnonce")
            .is_some_and(|value| answer.cnonce.as_deref() != Some(value))
        || fields.get("nc").is_some_and(|value| {
            value.len() != 8 || u32::from_str_radix(value, 16).ok() != Some(answer.nc)
        })
    {
        return Err("Digest server proof does not match this request".into());
    }
    let algorithm = answer.algorithm;
    let mut a1 = algorithm.hash_str(&format!(
        "{}:{}:{}",
        context.username, answer.realm, context.password
    ));
    if algorithm.sess {
        let cnonce = answer
            .cnonce
            .as_deref()
            .ok_or("Digest server proof is missing its client nonce")?;
        a1 = algorithm.hash_str(&format!("{a1}:{}:{cnonce}", answer.nonce));
    }
    let a2 = if answer.qop == Some(Qop::AUTH_INT) {
        algorithm.hash_str(&format!(":{}:{}", answer.uri, algorithm.hash(body)))
    } else {
        algorithm.hash_str(&format!(":{}", answer.uri))
    };
    let expected = if let Some(qop) = answer.qop {
        let cnonce = answer
            .cnonce
            .as_deref()
            .ok_or("Digest server proof is missing its client nonce")?;
        algorithm.hash_str(&format!(
            "{a1}:{}:{:08x}:{cnonce}:{qop}:{a2}",
            answer.nonce, answer.nc
        ))
    } else {
        algorithm.hash_str(&format!("{a1}:{}:{a2}", answer.nonce))
    };
    if proof.len() != expected.len()
        || !proof.bytes().all(|byte| byte.is_ascii_hexdigit())
        || proof
            .bytes()
            .zip(expected.bytes())
            .fold(0, |diff, (a, b)| diff | (a.to_ascii_lowercase() ^ b))
            != 0
    {
        return Err("Digest server proof failed verification".into());
    }
    Ok(())
}

fn comma_parts(header: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in header.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == ',' && !quoted {
            parts.push(header[start..index].trim());
            start = index + 1;
        }
    }
    if quoted || escaped {
        return Err("Invalid quoting in Digest header".into());
    }
    parts.push(header[start..].trim());
    parts.retain(|part| !part.is_empty());
    Ok(parts)
}

fn directive_map(parts: &[&str]) -> Result<HashMap<String, String>, String> {
    let mut fields = HashMap::new();
    for part in parts {
        let (key, input) = part.split_once('=').ok_or("Malformed Digest directive")?;
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(token_byte) {
            return Err("Invalid Digest directive name".into());
        }
        let input = input.trim();
        let value = if let Some(quoted) = input
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
        {
            let mut output = String::new();
            let mut chars = quoted.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => output.push(chars.next().ok_or("Invalid Digest quoted escape")?),
                    '"' => return Err("Invalid Digest quoted value".into()),
                    ch => output.push(ch),
                }
            }
            output
        } else if !input.is_empty() && input.bytes().all(token_byte) {
            input.into()
        } else {
            return Err("Invalid Digest directive value".into());
        };
        if value.chars().any(char::is_control)
            || fields.insert(key.to_ascii_lowercase(), value).is_some()
        {
            return Err("Invalid or duplicate Digest directive".into());
        }
    }
    Ok(fields)
}

fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}
