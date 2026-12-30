use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use digest_auth::AuthContext;
use reqwest::{
    Client, Method, Request, Response, StatusCode,
    header::{ACCEPT_ENCODING, HeaderValue, PROXY_AUTHORIZATION},
};

use crate::digest::{self, Target};

const CHALLENGE_BODY_LIMIT: usize = 64 * 1024;

// The caller pins every client to one explicit proxy with redirects and bypass disabled.
pub(crate) async fn execute(
    client: &Client,
    mut wire: Request,
    username: &str,
    password: &str,
    cancel: &AtomicBool,
    timeout: Duration,
    mut retry: impl FnMut(HeaderValue) -> Result<Client, String>,
) -> Result<(Response, Option<crate::http::ReceivedBody>), String> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or("Invalid Proxy Digest timeout")?;
    check(cancel, deadline)?;
    digest::validate_credentials(username, password)?;
    if wire.url().scheme() != "http"
        || wire.url().host_str().is_none()
        || !wire.url().username().is_empty()
        || wire.url().password().is_some()
        || wire.url().fragment().is_some()
        || wire.method() == Method::CONNECT
        || wire.headers().contains_key(PROXY_AUTHORIZATION)
    {
        return Err("Proxy Digest requires a plain HTTP destination without URL credentials, fragments or a manual Proxy-Authorization header".into());
    }
    wire.headers_mut()
        .entry(ACCEPT_ENCODING)
        .or_insert(HeaderValue::from_static("identity"));
    let body = wire
        .body()
        .map(|body| {
            body.as_bytes()
                .ok_or("Proxy Digest requires a replayable in-memory request body")
        })
        .transpose()?
        .unwrap_or_default();
    let mut context = AuthContext::new_with_method(
        username,
        password,
        wire.url().as_str(),
        Some(body),
        wire.method().as_str().into(),
    );
    let mut response = send(client, &wire, cancel, deadline).await?;
    if response.status() != StatusCode::PROXY_AUTHENTICATION_REQUIRED {
        return Ok((response, None));
    }
    let mut prompt = digest::challenge(&response, &context, None, Target::Proxy)?
        .ok_or("Proxy did not offer a supported Digest challenge")?;
    drain_challenge(&mut response, cancel, deadline).await?;
    drop(response);
    for attempt in 0..2 {
        check(cancel, deadline)?;
        context.set_custom_cnonce(uuid::Uuid::new_v4().simple().to_string());
        let answer = prompt
            .respond(&context)
            .map_err(|_| "Could not construct Proxy Digest authorization")?;
        let client = retry(digest::authorization(&answer)?)?;
        response = send(&client, &wire, cancel, deadline).await?;
        if response.status() != StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            return digest::verify(response, &answer, &context, cancel, deadline, Target::Proxy)
                .await;
        }
        if attempt == 0
            && let Some(next) =
                digest::challenge(&response, &context, Some(&prompt), Target::Proxy)?
        {
            drain_challenge(&mut response, cancel, deadline).await?;
            drop(response);
            prompt = next;
            continue;
        }
        return Ok((response, None));
    }
    unreachable!("Proxy Digest attempts are bounded")
}

fn check(cancel: &AtomicBool, deadline: Instant) -> Result<Duration, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Proxy Digest request cancelled".into());
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| "Proxy Digest request timed out".into())
}

async fn send(
    client: &Client,
    wire: &Request,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Response, String> {
    let mut request = wire
        .try_clone()
        .ok_or("Proxy Digest request cannot be replayed")?;
    let remaining = check(cancel, deadline)?;
    *request.timeout_mut() = Some(
        request
            .timeout()
            .copied()
            .map_or(remaining, |timeout| timeout.min(remaining)),
    );
    let result = client.execute(request).await;
    check(cancel, deadline)?;
    let response = result.map_err(|_| "Proxy Digest request failed")?;
    if response.url() != wire.url() {
        return Err("Proxy Digest refuses a redirected response".into());
    }
    Ok(response)
}

async fn drain_challenge(
    response: &mut Response,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), String> {
    // Digest retries use a fresh client pinned to the same proxy, even after Connection: close.
    if response
        .content_length()
        .is_some_and(|length| length > CHALLENGE_BODY_LIMIT as u64)
    {
        return Err("Proxy Digest challenge body exceeds 64 KiB".into());
    }
    let mut total = 0;
    loop {
        check(cancel, deadline)?;
        let read = response.chunk().await;
        check(cancel, deadline)?;
        let Some(bytes) = read.map_err(|_| "Could not read the Proxy Digest challenge body")?
        else {
            return Ok(());
        };
        total += bytes.len();
        if total > CHALLENGE_BODY_LIMIT {
            return Err("Proxy Digest challenge body exceeds 64 KiB".into());
        }
    }
}
