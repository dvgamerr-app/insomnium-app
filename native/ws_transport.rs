use std::{
    io::{self, Write},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use reqwest::{
    StatusCode, Upgraded, Url, Version,
    header::{
        CONNECTION, HeaderMap, HeaderName, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY,
        SEC_WEBSOCKET_PROTOCOL, UPGRADE,
    },
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    runtime::Runtime,
};
use tungstenite::handshake::derive_accept_key;

use super::{POLL_TIME, cancelled, wait_or_cancel};

async fn upgrade(
    client: reqwest::Client,
    url: Url,
    headers: HeaderMap,
) -> Result<(HeaderMap, Upgraded), String> {
    let key = headers
        .get(SEC_WEBSOCKET_KEY)
        .ok_or("Missing WebSocket handshake key")?;
    let accept = derive_accept_key(key.as_bytes());
    let protocols: Vec<_> = headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .map(|value| {
            value
                .to_str()
                .map_err(|_| "Invalid WebSocket subprotocol".to_string())
        })
        .collect::<Result<_, _>>()?;
    let protocols: Vec<_> = protocols
        .iter()
        .flat_map(|value| value.split(',').map(str::trim))
        .map(str::to_owned)
        .collect();
    if protocols
        .iter()
        .any(|value| HeaderName::from_bytes(value.as_bytes()).is_err())
    {
        return Err("Invalid WebSocket subprotocol".into());
    }

    let response = client
        .get(url)
        .version(Version::HTTP_11)
        .headers(headers)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    let status = response.status();
    if status != StatusCode::SWITCHING_PROTOCOLS {
        return Err(format!("WebSocket handshake returned HTTP {status}"));
    }

    let headers = response.headers();
    let has_token = |name: HeaderName, expected: &str| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|value| value.trim().eq_ignore_ascii_case(expected))
    };
    if !has_token(CONNECTION, "upgrade") || !has_token(UPGRADE, "websocket") {
        return Err("WebSocket peer did not confirm the connection upgrade".into());
    }
    let mut accepted = headers.get_all(SEC_WEBSOCKET_ACCEPT).iter();
    if !accepted
        .next()
        .is_some_and(|value| value.as_bytes() == accept.as_bytes())
        || accepted.next().is_some()
    {
        return Err("WebSocket peer returned an invalid handshake accept value".into());
    }
    let mut selected = headers.get_all(SEC_WEBSOCKET_PROTOCOL).iter();
    match selected.next() {
        Some(value) => {
            let value = value
                .to_str()
                .map_err(|_| "Invalid WebSocket subprotocol response".to_string())?;
            if !protocols.iter().any(|protocol| protocol == value.trim())
                || selected.next().is_some()
            {
                return Err("WebSocket peer selected an unoffered or duplicate subprotocol".into());
            }
        }
        None => {}
    }

    let headers = headers.clone();
    let stream = response
        .upgrade()
        .await
        .map_err(|error| error.without_url().to_string())?;
    Ok((headers, stream))
}

pub(super) fn connect<'a>(
    url: Url,
    headers: HeaderMap,
    settings: &str,
    collection: &str,
    cancel: &'a AtomicBool,
) -> Result<(HeaderMap, Transport<'a>), String> {
    let (client, timeout, tunnel) = crate::http::ws_client(settings, cancel, collection, &url)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Could not start WebSocket runtime: {error}"))?;
    let (headers, stream) = runtime.block_on(async {
        wait_or_cancel(
            tokio::time::timeout(timeout, upgrade(client, url, headers)),
            cancel,
            || {},
        )
        .await
        .ok_or("Request cancelled")?
        .map_err(|_| "WebSocket handshake timed out".to_string())?
    })?;
    Ok((
        headers,
        Transport {
            stream,
            runtime,
            cancel,
            write_budget: None,
            _tunnel: tunnel,
        },
    ))
}

pub(super) struct Transport<'a> {
    stream: Upgraded,
    runtime: Runtime,
    cancel: &'a AtomicBool,
    write_budget: Option<WriteBudget>,
    _tunnel: Option<crate::http::ConnectTunnel>,
}

#[derive(Clone, Copy)]
pub(super) struct WriteBudget {
    pub(super) deadline: Instant,
    pub(super) ignore_cancel: bool,
}

impl Transport<'_> {
    pub(super) fn check_budget(&self, budget: WriteBudget) -> io::Result<Duration> {
        if !budget.ignore_cancel && cancelled(self.cancel) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "WebSocket write cancelled",
            ));
        }
        let remaining = budget.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "WebSocket write deadline expired",
            ));
        }
        Ok(remaining.min(POLL_TIME))
    }

    pub(super) fn set_budget(&mut self, budget: Option<WriteBudget>) {
        self.write_budget = budget;
    }

    fn write_slice(&self) -> io::Result<Duration> {
        self.write_budget
            .map_or(Ok(POLL_TIME), |budget| self.check_budget(budget))
    }
    pub(super) fn read_until(&mut self, output: &mut [u8], deadline: Instant) -> io::Result<usize> {
        if cancelled(self.cancel) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(POLL_TIME);
        if timeout.is_zero() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.runtime.block_on(async {
            tokio::time::timeout(timeout, self.stream.read(output))
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?
        })
    }
}

impl Write for Transport<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        loop {
            let slice = self.write_slice()?;
            let result = self
                .runtime
                .block_on(async { tokio::time::timeout(slice, self.stream.write(input)).await });
            match result {
                Ok(result) => return result,
                Err(_) if self.write_budget.is_some() => {}
                Err(_) => return Err(io::ErrorKind::WouldBlock.into()),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        loop {
            let slice = self.write_slice()?;
            let result = self
                .runtime
                .block_on(async { tokio::time::timeout(slice, self.stream.flush()).await });
            match result {
                Ok(result) => return result,
                Err(_) if self.write_budget.is_some() => {}
                Err(_) => return Err(io::ErrorKind::WouldBlock.into()),
            }
        }
    }
}
