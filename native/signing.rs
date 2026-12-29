use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    },
    sign::v4,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::{
    Request,
    header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderName, HeaderValue},
};
use sha1::Sha1;
use sha2::{Digest, Sha256};

type Settings<'a> = HashMap<&'a str, &'a str>;

pub fn apply<'a>(
    request: &mut Request,
    settings: &'a str,
) -> Result<Option<(&'a str, &'a str)>, String> {
    if settings.trim().is_empty() || request.headers().contains_key(AUTHORIZATION) {
        return Ok(None);
    }
    let url = request.url();
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Request signing requires an HTTP(S) URL without credentials or a fragment".into(),
        );
    }
    let mut settings = parse(settings)?;
    let scheme = settings
        .remove("scheme")
        .ok_or("Signing settings need a scheme")?;
    let keys: &[&str] = match scheme {
        "basic" | "digest" => &["username", "password"],
        "asap" => &[
            "issuer",
            "subject",
            "audience",
            "key_id",
            "private_key",
            "additional_claims",
            "claims_mode",
            "algorithm",
            "expiry_seconds",
        ],
        "bearer" => &["token"],
        "api_key" => &["in", "name", "value"],
        "aws" => &[
            "access_key",
            "secret_key",
            "region",
            "service",
            "session_token",
            "timestamp",
        ],
        "oauth1" => &[
            "consumer_key",
            "consumer_secret",
            "token",
            "token_secret",
            "nonce",
            "timestamp",
            "signature_method",
            "prefix",
            "realm",
            "version",
        ],
        "hawk" => &[
            "id",
            "key",
            "algorithm",
            "nonce",
            "timestamp",
            "ext",
            "validate_payload",
        ],
        _ => return Err("Unsupported request signing scheme".into()),
    };
    if settings.keys().any(|key| !keys.contains(key)) {
        return Err("Unexpected setting for the selected signing scheme".into());
    }
    match scheme {
        "digest" => {
            return Ok(Some((
                required(&settings, "username")?,
                *settings
                    .get("password")
                    .ok_or("Digest password field is required")?,
            )));
        }
        "asap" => authorize(
            request,
            &format!("Bearer {}", crate::asap::sign(&settings)?),
        ),
        "basic" => {
            let username = required(&settings, "username")?;
            let password = settings
                .get("password")
                .ok_or("Basic password field is required")?;
            if username.contains(':') {
                return Err("Basic username must not contain a colon".into());
            }
            authorize(
                request,
                &format!(
                    "Basic {}",
                    STANDARD.encode(format!("{username}:{password}"))
                ),
            )
        }
        "bearer" => {
            let token = required(&settings, "token")?;
            if token.trim_end_matches('=').is_empty()
                || !token
                    .trim_end_matches('=')
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte))
            {
                return Err("Invalid Bearer token format".into());
            }
            authorize(request, &format!("Bearer {token}"))
        }
        "api_key" => api_key(request, &settings),
        "aws" => aws(request, &settings),
        "oauth1" => oauth1(request, &settings),
        "hawk" => hawk(request, &settings),
        _ => unreachable!(),
    }?;
    Ok(None)
}

fn parse(settings: &str) -> Result<Settings<'_>, String> {
    if settings.len() > 64 * 1024 {
        return Err("Request signing settings exceed 64 KiB".into());
    }
    let mut result = Settings::new();
    for (index, line) in settings.lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| format!("Expected signing key=value at line {}", index + 1))?;
        let name = name.trim();
        if name.is_empty()
            || value.chars().any(char::is_control)
            || result.insert(name, value).is_some()
        {
            return Err(format!(
                "Invalid or duplicate signing setting at line {}",
                index + 1
            ));
        }
    }
    Ok(result)
}

fn required<'a>(settings: &Settings<'a>, field: &str) -> Result<&'a str, String> {
    settings
        .get(field)
        .copied()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Signing field {field} is required"))
}

fn optional<'a>(settings: &Settings<'a>, field: &str) -> &'a str {
    settings.get(field).copied().unwrap_or("")
}

fn authorize(request: &mut Request, value: &str) -> Result<(), String> {
    let mut value = HeaderValue::from_str(value).map_err(|_| "Invalid signing header")?;
    value.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, value);
    Ok(())
}

pub(crate) fn credential_header(settings: &str) -> Result<Option<&str>, String> {
    let options = parse(settings)?;
    if optional(&options, "scheme") == "api_key" && optional(&options, "in") == "header" {
        Ok(Some(required(&options, "name")?))
    } else {
        Ok(None)
    }
}

fn api_key(request: &mut Request, settings: &Settings<'_>) -> Result<(), String> {
    let name = required(settings, "name")?;
    let value = required(settings, "value")?;
    match required(settings, "in")? {
        "header" => {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| "Invalid API key header name")?;
            if matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "proxy-authorization"
                    | "content-length"
                    | "transfer-encoding"
                    | "expect"
                    | "upgrade"
                    | "trailer"
            ) {
                return Err("API key cannot replace a transport header".into());
            }
            if !request.headers().contains_key(&name) {
                let mut value =
                    HeaderValue::from_str(value).map_err(|_| "Invalid API key header value")?;
                value.set_sensitive(true);
                request.headers_mut().insert(name, value);
            }
        }
        "query" => {
            if !request.url().query_pairs().any(|(key, _)| key == name) {
                request.url_mut().query_pairs_mut().append_pair(name, value);
            }
        }
        _ => return Err("API key location must be header or query".into()),
    }
    Ok(())
}

fn signing_time(settings: &Settings<'_>) -> Result<SystemTime, String> {
    let timestamp = optional(settings, "timestamp");
    if timestamp.is_empty() {
        return Ok(SystemTime::now());
    }
    let seconds = timestamp
        .parse::<u64>()
        .ok()
        .filter(|seconds| *seconds > 0 && *seconds <= 253_402_300_799)
        .ok_or("Signing timestamp must be valid Unix seconds")?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .ok_or_else(|| "Signing timestamp is out of range".into())
}

fn timestamp_and_nonce(settings: &Settings<'_>) -> Result<(String, String), String> {
    let seconds = signing_time(settings)?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "System time is before the Unix epoch")?
        .as_secs();
    let nonce = optional(settings, "nonce");
    let nonce = if nonce.is_empty() {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        nonce.to_owned()
    };
    Ok((seconds.to_string(), nonce))
}

fn body_bytes(request: &Request) -> Result<&[u8], String> {
    request
        .body()
        .map(|body| {
            body.as_bytes()
                .ok_or("Signing requires an in-memory request body")
        })
        .transpose()
        .map(|body| body.unwrap_or_default())
        .map_err(str::to_owned)
}

fn host(request: &Request) -> Result<String, String> {
    if request.headers().get_all(HOST).iter().count() > 1 {
        return Err("Signing requires at most one Host header".into());
    }
    let url = request.url();
    if let Some(header) = request.headers().get(HOST) {
        let value = header.to_str().map_err(|_| "Invalid signing Host header")?;
        if value.is_empty()
            || value.chars().any(char::is_whitespace)
            || value.contains(['/', '@', '?', '#', '\\'])
        {
            return Err("Invalid signing Host header".into());
        }
        reqwest::Url::parse(&format!("{}://{value}/", url.scheme()))
            .map_err(|_| "Invalid signing Host header")?;
        Ok(value.into())
    } else {
        let hostname = url.host_str().ok_or("Signing URL has no host")?;
        Ok(match url.port() {
            Some(port) => format!("{hostname}:{port}"),
            None => hostname.into(),
        })
    }
}

fn aws(request: &mut Request, settings: &Settings<'_>) -> Result<(), String> {
    let access_key = required(settings, "access_key")?;
    let secret_key = required(settings, "secret_key")?;
    let region = required(settings, "region")?;
    let service = required(settings, "service")?;
    if !access_key.bytes().all(|byte| byte.is_ascii_alphanumeric())
        || [region, service].into_iter().any(|value| {
            value.len() > 128
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err("Invalid AWS access key ID, region or service".into());
    }
    if request.url().query_pairs().any(|(name, _)| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "x-amz-algorithm"
                | "x-amz-credential"
                | "x-amz-date"
                | "x-amz-expires"
                | "x-amz-signedheaders"
                | "x-amz-security-token"
                | "x-amz-signature"
        )
    }) || ["x-amz-date", "x-amz-security-token", "x-amz-content-sha256"]
        .iter()
        .any(|name| request.headers().contains_key(*name))
    {
        return Err("Remove existing AWS signing headers or query parameters".into());
    }

    let identity = Credentials::new(
        access_key,
        secret_key,
        settings
            .get("session_token")
            .filter(|token| !token.is_empty())
            .map(|token| token.to_string()),
        None,
        "Insomnium request",
    )
    .into();
    let mut options = SigningSettings::default();
    options.excluded_headers.get_or_insert_default().extend(
        [
            "connection",
            "content-length",
            "expect",
            "te",
            "trailer",
            "upgrade",
            "proxy-authorization",
            "proxy-authenticate",
            "keep-alive",
            "accept-encoding",
            "cookie",
        ]
        .map(Into::into),
    );
    if service == "s3" {
        options.percent_encoding_mode = PercentEncodingMode::Single;
        options.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        options.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    }
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name(service)
        .time(signing_time(settings)?)
        .settings(options)
        .build()
        .map_err(|_| "Could not prepare AWS signing parameters")?
        .into();
    let host = host(request)?;
    let mut headers = Vec::new();
    headers.push(("host", host.as_str()));
    for (name, value) in request.headers().iter().filter(|(name, _)| *name != HOST) {
        headers.push((
            name.as_str(),
            value
                .to_str()
                .map_err(|_| "AWS signed headers must be ASCII")?,
        ));
    }
    let signable = SignableRequest::new(
        request.method().as_str(),
        request.url().as_str(),
        headers.into_iter(),
        SignableBody::Bytes(body_bytes(request)?),
    )
    .map_err(|_| "Could not canonicalize the AWS request")?;
    let (instructions, _) = sign(signable, &params)
        .map_err(|_| "Could not sign the AWS request")?
        .into_parts();
    let (headers, _) = instructions.into_parts();
    let mut signed = Vec::new();
    for entry in headers {
        let name = HeaderName::from_bytes(entry.name().as_bytes())
            .map_err(|_| "Invalid AWS signing header")?;
        let mut value =
            HeaderValue::from_str(entry.value()).map_err(|_| "Invalid AWS signing header")?;
        value.set_sensitive(
            entry.sensitive() || name == AUTHORIZATION || name == "x-amz-security-token",
        );
        signed.push((name, value));
    }
    request.headers_mut().insert(
        HOST,
        HeaderValue::from_str(&host).map_err(|_| "Invalid signing Host header")?,
    );
    request.headers_mut().extend(signed);
    Ok(())
}

fn oauth1(request: &mut Request, settings: &Settings<'_>) -> Result<(), String> {
    let consumer = required(settings, "consumer_key")?;
    let secret = required(settings, "consumer_secret")?;
    let token = optional(settings, "token");
    let token_secret = optional(settings, "token_secret");
    let algorithm = settings
        .get("signature_method")
        .copied()
        .unwrap_or("HMAC-SHA1");
    if !matches!(algorithm, "HMAC-SHA1" | "HMAC-SHA256")
        || (token.is_empty() && !token_secret.is_empty())
    {
        return Err("Invalid OAuth1 signature method or token settings".into());
    }
    let (timestamp, nonce) = timestamp_and_nonce(settings)?;
    let mut oauth = vec![
        ("oauth_consumer_key", consumer),
        ("oauth_nonce", nonce.as_str()),
        ("oauth_signature_method", algorithm),
        ("oauth_timestamp", timestamp.as_str()),
    ];
    for (name, value) in [
        ("oauth_token", token),
        ("oauth_version", optional(settings, "version")),
    ] {
        if !value.is_empty() {
            oauth.push((name, value));
        }
    }
    let mut params = form_parameters(request.url().query().unwrap_or_default().as_bytes())?;
    if content_type(request)? == "application/x-www-form-urlencoded" {
        params.extend(form_parameters(body_bytes(request)?)?);
    }
    if params.iter().any(|(name, _)| name.starts_with("oauth_")) {
        return Err("Remove OAuth1 authorization parameters from the URL and body".into());
    }
    let mut encoded: Vec<_> = params
        .iter()
        .map(|(key, value)| (encode(key), encode(value)))
        .chain(
            oauth
                .iter()
                .map(|(key, value)| (encode(key), encode(value))),
        )
        .collect();
    encoded.sort_unstable();
    let parameters = encoded
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let url = request.url();
    let authority = reqwest::Url::parse(&format!("{}://{}/", url.scheme(), host(request)?))
        .map_err(|_| "Invalid OAuth1 Host header")?;
    let uri = format!("{}{}", authority.origin().ascii_serialization(), url.path());
    let base = format!(
        "{}&{}&{}",
        encode(&request.method().as_str().to_ascii_uppercase()),
        encode(&uri),
        encode(&parameters)
    );
    let key = format!("{}&{}", encode(secret), encode(token_secret));
    let signature = mac(key.as_bytes(), base.as_bytes(), algorithm == "HMAC-SHA1")?;
    oauth.push(("oauth_signature", &signature));
    let realm = optional(settings, "realm");
    if !realm.is_empty() {
        oauth.push(("realm", realm));
    }
    oauth.sort_unstable_by_key(|(key, _)| *key);
    let header = oauth
        .into_iter()
        .map(|(key, value)| format!("{key}=\"{}\"", encode(value)))
        .collect::<Vec<_>>()
        .join(", ");
    match optional(settings, "prefix") {
        "" => authorize(request, &format!("OAuth {header}")),
        "NO_PREFIX" => authorize(request, &header),
        prefix if reqwest::header::HeaderName::from_bytes(prefix.as_bytes()).is_ok() => {
            authorize(request, &format!("{prefix} {header}"))
        }
        _ => Err("Invalid OAuth1 authorization prefix".into()),
    }
}

fn content_type(request: &Request) -> Result<String, String> {
    if request.headers().get_all(CONTENT_TYPE).iter().count() > 1 {
        return Err("Signing requires at most one Content-Type header".into());
    }
    request
        .headers()
        .get(CONTENT_TYPE)
        .map_or(Ok(String::new()), |value| {
            value
                .to_str()
                .map(|value| {
                    value
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase()
                })
                .map_err(|_| "Invalid signing content type".into())
        })
}

fn hawk(request: &mut Request, settings: &Settings<'_>) -> Result<(), String> {
    let id = required(settings, "id")?;
    let key = required(settings, "key")?;
    let extension = optional(settings, "ext");
    let algorithm = settings.get("algorithm").copied().unwrap_or("sha256");
    let (timestamp, nonce) = timestamp_and_nonce(settings)?;
    if !matches!(algorithm, "sha1" | "sha256")
        || [id, &nonce, extension].iter().any(|value| {
            value.len() > 4096 || !value.bytes().all(|byte| (32..=126).contains(&byte))
        })
        || [id, &nonce].iter().any(|value| value.contains(['"', '\\']))
    {
        return Err("Invalid Hawk algorithm or header fields".into());
    }
    let host_url =
        reqwest::Url::parse(&format!("{}://{}/", request.url().scheme(), host(request)?))
            .map_err(|_| "Invalid Hawk Host header")?;
    let hostname = host_url.host_str().ok_or("Missing Hawk host")?;
    let port = host_url
        .port_or_known_default()
        .ok_or("Missing Hawk port")?;
    let hash = match optional(settings, "validate_payload") {
        "" if request.body().is_none() => None,
        "false" => None,
        "" | "true" => {
            let body = body_bytes(request)?;
            let mime = content_type(request)?;
            Some(if algorithm == "sha1" {
                payload_hash::<Sha1>(body, &mime)
            } else {
                payload_hash::<Sha256>(body, &mime)
            })
        }
        _ => return Err("Hawk validate_payload must be true or false".into()),
    };
    let target = &request.url()[url::Position::BeforePath..url::Position::AfterQuery];
    let extension_normalized = extension.replace('\\', "\\\\");
    let unsigned = format!(
        "hawk.1.header\n{timestamp}\n{nonce}\n{}\n{target}\n{}\n{port}\n{}\n{extension_normalized}\n",
        request.method().as_str().to_ascii_uppercase(),
        hostname.to_ascii_lowercase(),
        hash.as_deref().unwrap_or("")
    );
    let signature = mac(key.as_bytes(), unsigned.as_bytes(), algorithm == "sha1")?;
    let mut signed =
        format!("Hawk id=\"{id}\", ts=\"{timestamp}\", nonce=\"{nonce}\", mac=\"{signature}\"");
    if let Some(hash) = hash {
        signed.push_str(&format!(", hash=\"{hash}\""));
    }
    if !extension.is_empty() {
        let extension_header = extension_normalized.replace('"', "\\\"");
        signed.push_str(&format!(", ext=\"{extension_header}\""));
    }
    authorize(request, &signed)
}

fn payload_hash<D: Digest>(body: &[u8], mime: &str) -> String {
    let mut hash = D::new();
    hash.update(b"hawk.1.payload\n");
    hash.update(mime);
    hash.update(b"\n");
    hash.update(body);
    hash.update(b"\n");
    STANDARD.encode(hash.finalize())
}

fn mac(key: &[u8], input: &[u8], sha1: bool) -> Result<String, String> {
    if sha1 {
        let mut mac = Hmac::<Sha1>::new_from_slice(key).map_err(|_| "Invalid signing key")?;
        mac.update(input);
        Ok(STANDARD.encode(mac.finalize().into_bytes()))
    } else {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| "Invalid signing key")?;
        mac.update(input);
        Ok(STANDARD.encode(mac.finalize().into_bytes()))
    }
}

fn encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push(char::from(HEX[(byte >> 4) as usize]));
            output.push(char::from(HEX[(byte & 15) as usize]));
        }
    }
    output
}

fn form_parameters(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    bytes
        .split(|byte| *byte == b'&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let content =
                std::str::from_utf8(part).map_err(|_| "OAuth1 form parameters must be UTF-8")?;
            let (key, value) = content.split_once('=').unwrap_or((content, ""));
            Ok((decode_form(key)?, decode_form(value)?))
        })
        .collect()
}

fn decode_form(value: &str) -> Result<String, String> {
    let mut input = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = input.next() {
        decoded.push(match byte {
            b'+' => b' ',
            b'%' => {
                let next = |input: &mut std::str::Bytes<'_>| {
                    input
                        .next()
                        .and_then(|byte| char::from(byte).to_digit(16))
                        .map(|digit| digit as u8)
                        .ok_or("Invalid OAuth1 percent encoding")
                };
                next(&mut input)? << 4 | next(&mut input)?
            }
            _ => byte,
        });
    }
    String::from_utf8(decoded).map_err(|_| "OAuth1 decoded parameters must be UTF-8".into())
}
