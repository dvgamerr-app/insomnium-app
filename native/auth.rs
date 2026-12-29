use std::{
    future::{Future, poll_fn},
    sync::atomic::{AtomicBool, Ordering},
    task::Poll,
    time::{Duration, Instant},
};

use reqwest::{
    Client, Url,
    header::{ACCEPT, CONTENT_TYPE, HeaderValue, ORIGIN},
};
use serde::Deserialize;

const RESPONSE_LIMIT: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_POLL: Duration = Duration::from_millis(25);
pub(crate) const INVALID_GRANT: &str = "OAuth provider rejected the grant (invalid_grant)";

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    token_type: String,
    expires_in: Option<Expiry>,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Expiry {
    Seconds(u64),
    Decimal(String),
}

impl Expiry {
    fn seconds(self) -> Result<u64, String> {
        match self {
            Self::Seconds(value) => Ok(value),
            Self::Decimal(value) if value.bytes().all(|byte| byte.is_ascii_digit()) => value
                .parse()
                .map_err(|_| "Invalid OAuth token lifetime".into()),
            _ => Err("Invalid OAuth token lifetime".into()),
        }
    }
}

#[derive(Deserialize)]
struct ProviderError {
    error: String,
}

pub struct Grant {
    pub value: String,
    pub expires: Option<Instant>,
    pub refresh: Option<String>,
}

pub fn token(settings: &str, cancel: &AtomicBool) -> Result<Grant, String> {
    check_cancel(cancel)?;
    exchange(token_form(settings)?, cancel)
}

struct TokenForm<'a> {
    url: Url,
    client_id: &'a str,
    client_secret: Option<&'a str>,
    credentials_in_body: bool,
    origin: Option<HeaderValue>,
    params: Vec<(&'a str, &'a str)>,
}

fn token_form(settings: &str) -> Result<TokenForm<'_>, String> {
    if settings.len() > 16 * 1024 {
        return Err("OAuth settings exceed 16 KiB".into());
    }

    let mut subject_token = None;
    let mut subject_token_type = None;
    let mut audience = None;
    let mut resource = None;
    let mut origin = None;
    let mut client_auth = None;
    let mut username = None;
    let mut password = None;
    let mut token_url = None;
    let mut client_id = None;
    let mut client_secret = None;
    let mut scope = None;
    let mut refresh_token = None;
    let mut authorization_code = None;
    let mut redirect_uri = None;
    let mut code_verifier = None;
    for (index, line) in settings.lines().enumerate() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| format!("OAuth setting at line {} must use key=value", index + 1))?;
        let field = match name.trim() {
            "token_url" => &mut token_url,
            "client_id" => &mut client_id,
            "client_secret" => &mut client_secret,
            "scope" => &mut scope,
            "subject_token" => &mut subject_token,
            "subject_token_type" => &mut subject_token_type,
            "audience" => &mut audience,
            "resource" => &mut resource,
            "origin" => &mut origin,
            "client_auth" => &mut client_auth,
            "username" => &mut username,
            "password" => &mut password,
            "refresh_token" => &mut refresh_token,
            "authorization_code" => &mut authorization_code,
            "redirect_uri" => &mut redirect_uri,
            "code_verifier" => &mut code_verifier,
            _ => return Err(format!("Unknown OAuth setting at line {}", index + 1)),
        };
        if value.chars().any(char::is_control) {
            return Err(format!("Invalid OAuth setting value at line {}", index + 1));
        }
        if field.replace(value).is_some() {
            return Err(format!("Duplicate OAuth setting at line {}", index + 1));
        }
    }

    let url = https_endpoint(token_url.unwrap_or_default(), "token_url")?;
    let client_id = client_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| "Enter the OAuth client_id".to_string())?;
    let exchange = subject_token.is_some() || subject_token_type.is_some();
    let password_grant = username.is_some() || password.is_some();
    if [
        exchange,
        password_grant,
        refresh_token.is_some(),
        authorization_code.is_some(),
    ]
    .into_iter()
    .filter(|x| *x)
    .count()
        > 1
    {
        return Err("Choose a single OAuth grant".into());
    }
    let client_credentials =
        !exchange && !password_grant && refresh_token.is_none() && authorization_code.is_none();
    if (!client_credentials && (resource.is_some() || origin.is_some()))
        || (!client_credentials && !exchange && audience.is_some())
    {
        return Err("OAuth token options do not apply to the selected grant".into());
    }
    let credentials_in_body = credentials_in_body(client_auth)?;
    let origin = origin.map(token_origin).transpose()?;
    let mut params = match (refresh_token, authorization_code) {
        (None, None) if exchange => {
            let subject = subject_token
                .filter(|s| !s.trim().is_empty())
                .ok_or("Enter the subject token")?;
            let kind =
                subject_token_type.unwrap_or("urn:ietf:params:oauth:token-type:access_token");
            if kind.chars().any(char::is_whitespace) || Url::parse(kind).is_err() {
                return Err("Enter an absolute subject token type URI".into());
            }
            let mut form = vec![
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", subject),
                ("subject_token_type", kind),
            ];
            if let Some(a) = audience.filter(|a| !a.trim().is_empty()) {
                form.push(("audience", a))
            }
            form
        }
        (None, None) if password_grant => vec![
            ("grant_type", "password"),
            (
                "username",
                username
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Enter username")?,
            ),
            (
                "password",
                password.filter(|s| !s.is_empty()).ok_or("Enter password")?,
            ),
        ],
        (Some(_), Some(_)) => return Err("Use either refresh_token or authorization_code".into()),
        (Some(refresh), None) => {
            if refresh.trim().is_empty() {
                return Err("Enter the OAuth refresh_token".into());
            }
            vec![("grant_type", "refresh_token"), ("refresh_token", refresh)]
        }
        (None, Some(code)) => {
            if code.trim().is_empty() {
                return Err("Enter the OAuth authorization_code".into());
            }
            let redirect =
                redirect_uri.ok_or("Enter the redirect_uri used to request the OAuth code")?;
            validate_redirect_uri(redirect)?;
            let mut params = vec![
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect),
            ];
            if let Some(verifier) = code_verifier {
                if !(43..=128).contains(&verifier.len())
                    || !verifier.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
                    })
                {
                    return Err(
                        "OAuth code_verifier must contain 43–128 letters, digits, or -._~".into(),
                    );
                }
                params.push(("code_verifier", verifier));
            }
            params
        }
        (None, None) => {
            let mut form = vec![("grant_type", "client_credentials")];
            if let Some(audience) = audience.filter(|value| !value.trim().is_empty()) {
                form.push(("audience", audience));
            }
            if let Some(resource) = resource.map(str::trim).filter(|value| !value.is_empty()) {
                if resource.chars().any(char::is_whitespace)
                    || Url::parse(resource).is_err()
                    || resource.contains('#')
                {
                    return Err("OAuth resource must be an absolute URI without a fragment".into());
                }
                form.push(("resource", resource));
            }
            form
        }
    };
    if authorization_code.is_none() && (redirect_uri.is_some() || code_verifier.is_some()) {
        return Err("redirect_uri and code_verifier require an authorization_code".into());
    }
    let client_secret = client_secret.filter(|secret| !secret.is_empty());
    if client_credentials && client_secret.is_none() {
        return Err("Enter the OAuth client_secret".into());
    }
    if let Some(scope) = scope
        .map(str::trim)
        .filter(|value| authorization_code.is_none() && !value.is_empty())
    {
        params.push(("scope", scope));
    }
    Ok(TokenForm {
        url,
        client_id,
        client_secret,
        credentials_in_body,
        origin,
        params,
    })
}

fn token_origin(value: &str) -> Result<HeaderValue, String> {
    let error = || "OAuth origin must be an HTTP or HTTPS origin without a path".to_string();
    let url = Url::parse(value.trim()).map_err(|_| error())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(error());
    }
    HeaderValue::from_str(&url.origin().ascii_serialization()).map_err(|_| error())
}

pub(crate) fn https_endpoint(value: &str, field: &str) -> Result<Url, String> {
    Url::parse(value.trim())
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
        .ok_or_else(|| format!("{field} must be an HTTPS URL without credentials or a fragment"))
}

pub(crate) fn credentials_in_body(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim) {
        None | Some("basic") => Ok(false),
        Some("body") => Ok(true),
        _ => Err("OAuth client_auth must be basic or body".into()),
    }
}

pub(crate) fn exchange_token<'a>(
    url: Url,
    client_id: &'a str,
    client_secret: Option<&str>,
    credentials_in_body: bool,
    params: Vec<(&'a str, &'a str)>,
    cancel: &AtomicBool,
) -> Result<Grant, String> {
    exchange(
        TokenForm {
            url,
            client_id,
            client_secret,
            credentials_in_body,
            origin: None,
            params,
        },
        cancel,
    )
}

fn exchange(form: TokenForm<'_>, cancel: &AtomicBool) -> Result<Grant, String> {
    check_cancel(cancel)?;
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| "Could not configure the OAuth HTTPS client".to_string())?;
    exchange_with_client(&client, form, cancel)
}

fn exchange_with_client(
    client: &Client,
    form: TokenForm<'_>,
    cancel: &AtomicBool,
) -> Result<Grant, String> {
    let start = Instant::now();
    let request = token_request(client, form);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not configure the OAuth runtime".to_string())?;
    runtime.block_on(wait_for_exchange(receive_token(request, start), cancel))
}

#[cfg(test)]
pub(crate) fn token_with_test_client(
    settings: &str,
    client: &Client,
    cancel: &AtomicBool,
) -> Result<Grant, String> {
    check_cancel(cancel)?;
    exchange_with_client(client, token_form(settings)?, cancel)
}

fn token_request(client: &Client, form: TokenForm<'_>) -> reqwest::RequestBuilder {
    let TokenForm {
        url,
        client_id,
        client_secret,
        credentials_in_body,
        origin,
        mut params,
    } = form;
    let encode_credential = |value: &str| {
        let mut encoder = url::form_urlencoded::Serializer::new(String::new());
        encoder.append_pair("", value);
        let encoded = encoder.finish();
        encoded[1..].to_owned()
    };
    if credentials_in_body || client_secret.is_none() {
        params.push(("client_id", client_id));
    }
    if credentials_in_body && let Some(secret) = client_secret {
        params.push(("client_secret", secret));
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    let mut request = client
        .post(url)
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .header(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        )
        .body(body);
    if let Some(origin) = origin {
        request = request.header(ORIGIN, origin);
    }
    if !credentials_in_body && let Some(secret) = client_secret {
        request = request.basic_auth(
            encode_credential(client_id),
            Some(encode_credential(secret)),
        );
    }
    request
}

async fn wait_for_exchange(
    operation: impl Future<Output = Result<Grant, String>>,
    cancel: &AtomicBool,
) -> Result<Grant, String> {
    check_cancel(cancel)?;
    let mut operation = std::pin::pin!(tokio::time::timeout(TIMEOUT, operation));
    let mut interval = tokio::time::interval(CANCEL_POLL);
    poll_fn(|context| {
        if let Poll::Ready(result) = operation.as_mut().poll(context) {
            // GPUI checks cancellation before applying access, but must see completed rotations.
            return Poll::Ready(
                result.unwrap_or_else(|_| Err("OAuth token request timed out".into())),
            );
        }
        if let Err(error) = check_cancel(cancel) {
            return Poll::Ready(Err(error));
        }
        if interval.poll_tick(context).is_ready() {
            context.waker().wake_by_ref();
        }
        Poll::Pending
    })
    .await
}

async fn receive_token(request: reqwest::RequestBuilder, start: Instant) -> Result<Grant, String> {
    let mut response = request.send().await.map_err(|error| {
        if error.is_timeout() {
            "OAuth token request timed out".to_string()
        } else {
            "Could not reach the OAuth token endpoint".to_string()
        }
    })?;
    let status = response.status();
    if !status.is_success() && !status.is_client_error() {
        return Err(format!(
            "OAuth token endpoint returned HTTP {}",
            status.as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > RESPONSE_LIMIT as u64)
    {
        return Err("OAuth token response exceeds 64 KiB".into());
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read the OAuth token response".to_string())?
    {
        if body.len() + chunk.len() > RESPONSE_LIMIT {
            return Err("OAuth token response exceeds 64 KiB".into());
        }
        body.extend_from_slice(&chunk);
    }
    if let Some(error) = response_error(&body) {
        return Err(error.into());
    }
    if !status.is_success() {
        return Err(format!(
            "OAuth token endpoint returned HTTP {}",
            status.as_u16()
        ));
    }
    parse_token_response(&body, start)
}

fn response_error(body: &[u8]) -> Option<&'static str> {
    serde_json::from_slice::<ProviderError>(body)
        .ok()
        .map(|response| {
            provider_error(&response.error).unwrap_or("OAuth provider returned an error")
        })
}

pub(crate) fn provider_error(code: &str) -> Option<&'static str> {
    Some(match code {
        "invalid_request" => "OAuth provider rejected the request (invalid_request)",
        "invalid_client" => "OAuth provider rejected client authentication (invalid_client)",
        "invalid_grant" => INVALID_GRANT,
        "unauthorized_client" => {
            "OAuth client is not allowed to use this grant (unauthorized_client)"
        }
        "unsupported_grant_type" => {
            "OAuth provider does not support this grant (unsupported_grant_type)"
        }
        "unsupported_response_type" => {
            "OAuth provider does not support this response type (unsupported_response_type)"
        }
        "invalid_scope" => "OAuth provider rejected the requested scope (invalid_scope)",
        "invalid_target" => {
            "OAuth provider rejected the requested audience or resource (invalid_target)"
        }
        "access_denied" => "OAuth authorization was declined (access_denied)",
        "server_error" => "OAuth provider reported a server error (server_error)",
        "temporarily_unavailable" => {
            "OAuth provider is temporarily unavailable (temporarily_unavailable)"
        }
        _ => return None,
    })
}

fn parse_token_response(body: &[u8], start: Instant) -> Result<Grant, String> {
    let response: TokenResponse = serde_json::from_slice(body)
        .map_err(|_| "OAuth token endpoint returned an invalid token response".to_string())?;
    let mut grant = bearer(
        response.access_token,
        response.token_type,
        response.expires_in.map(Expiry::seconds).transpose()?,
        start,
    )?;
    if let Some(token) = response.refresh_token {
        if token.trim().is_empty()
            || token.len() > 8192
            || !token.bytes().all(|b| (32..=126).contains(&b))
        {
            return Err("Invalid OAuth refresh token".into());
        }
        grant.refresh = Some(token);
    }
    Ok(grant)
}

pub(crate) fn bearer(
    access_token: String,
    token_type: String,
    expires_in: Option<u64>,
    start: Instant,
) -> Result<Grant, String> {
    let token = access_token.trim_end_matches('=');
    if !token_type.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || !token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/')
        })
    {
        return Err("OAuth token endpoint returned an invalid Bearer token".into());
    }
    let expires = expires_in
        .map(|seconds| {
            start
                .checked_add(Duration::from_secs(seconds))
                .ok_or("Invalid OAuth token lifetime")
        })
        .transpose()?;
    Ok(Grant {
        value: format!("Bearer {}", access_token),
        expires,
        refresh: None,
    })
}

fn validate_redirect_uri(value: &str) -> Result<(), String> {
    let valid = !value.chars().any(char::is_whitespace)
        && Url::parse(value).is_ok_and(|url| {
            url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && (!matches!(url.scheme(), "https" | "http") || url.host_str().is_some())
        });
    if !valid {
        return Err(
            "redirect_uri must be an absolute URI without credentials, whitespace, or a fragment"
                .into(),
        );
    }
    Ok(())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Request cancelled".into());
    }
    Ok(())
}
