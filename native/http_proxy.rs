use super::{
    ConnectTunnel, IpPreference, RedirectTrace, bypass_matches, env_value, network_builder,
    network_keys, proxy_bypass_setting, proxy_url, validate_bypass,
};
use crate::{cookies, identity::Scope, model::Request};
use reqwest::{
    Client, Proxy, Request as Wire, Response, Url,
    cookie::CookieStore,
    header::{COOKIE, HeaderValue, SET_COOKIE},
};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub(crate) fn uses_auth(settings: &str) -> bool {
    settings
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, _)| {
            matches!(
                key.trim(),
                "proxy_auth" | "proxy_username" | "proxy_password"
            )
        })
}

pub(super) struct DigestRoute<'a> {
    settings: String,
    endpoint: Url,
    username: &'a str,
    password: &'a str,
    jar: Arc<cookies::Jar>,
}

impl<'a> DigestRoute<'a> {
    pub fn parse(
        settings: &'a str,
        url: &Url,
        request: &Request,
        interactive: bool,
    ) -> Result<Self, String> {
        if settings.len() > 32768 {
            return Err("HTTP settings exceed 32 KiB".into());
        }
        network_keys(settings, "request")?;
        let mut endpoint = None;
        let mut username = None;
        let mut password = None;
        let mut digest = false;
        let mut bypass = None;
        let mut ip = IpPreference::Auto;
        let mut filtered = String::new();
        for line in settings.lines() {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or("Use key=value for Network settings")?;
            match key.trim() {
                "proxy_auth" if value.trim() == "digest" => digest = true,
                "proxy_auth" => {
                    return Err("Use proxy_auth=digest or remove the challenge settings".into());
                }
                "proxy_username" => username = Some(value),
                "proxy_password" => password = Some(value),
                "proxy" => {
                    let value = value.trim();
                    let proxy = proxy_url(value)?;
                    if !value.contains("://")
                        || !matches!(proxy.scheme(), "http" | "https")
                        || !proxy.username().is_empty()
                        || proxy.password().is_some()
                    {
                        return Err("Proxy Digest requires an explicit HTTP(S) proxy URL without credentials".into());
                    }
                    endpoint = Some(proxy);
                }
                "no_proxy" | "proxy_bypass" => bypass = Some(validate_bypass(value.trim())?),
                "proxy_bypass_for" => {
                    let (scope, enabled) = proxy_bypass_setting(value)?;
                    if enabled && Some(scope) == Scope::from_url(url) {
                        return Err(
                            "Proxy Digest conflicts with a bypass for this destination".into()
                        );
                    }
                }
                "connect_to" => {
                    return Err("Proxy Digest cannot be combined with connect_to".into());
                }
                "redirects" if !matches!(value.trim(), "off" | "0" | "false") => {
                    return Err("Proxy Digest requires redirects=off".into());
                }
                "http" if value.trim() == "2" => {
                    return Err("Proxy Digest requires HTTP/1.1".into());
                }
                _ => {
                    if key.trim() == "ip" {
                        ip = IpPreference::parse(value.trim())?;
                    }
                    filtered.push_str(line);
                    filtered.push('\n');
                }
            }
        }
        if !digest {
            return Err("Set proxy_auth=digest for proxy credentials".into());
        }
        let endpoint = endpoint.ok_or("Enter an explicit HTTP(S) proxy for proxy Digest")?;
        ip.check_literal(&endpoint)?;
        let bypass = bypass.or_else(|| env_value("NO_PROXY", "no_proxy"));
        if bypass.is_some_and(|list| {
            url.host_str()
                .is_some_and(|host| bypass_matches(&list, host))
        }) {
            return Err("Proxy Digest conflicts with a bypass for this destination".into());
        }
        let username = username
            .filter(|v| !v.trim().is_empty() && !v.contains(':'))
            .ok_or("Enter a proxy username without a colon")?;
        let password = password.ok_or("Set proxy_password for proxy Digest")?;
        if username
            .chars()
            .chain(password.chars())
            .any(char::is_control)
        {
            return Err("Invalid proxy credentials".into());
        }
        filtered.push_str("proxy=off");
        let jar = if request.file_cookies.is_empty() {
            if interactive {
                cookies::jar(&request.collection)
            } else {
                Arc::new(cookies::Jar::default())
            }
        } else {
            cookies::file_jar(&request.file_cookies, url)?
        };
        Ok(Self {
            settings: filtered,
            endpoint,
            username,
            password,
            jar,
        })
    }

    pub fn client(
        &self,
        url: &Url,
        cancel: &AtomicBool,
        answer: Option<HeaderValue>,
    ) -> Result<(Client, Duration, RedirectTrace, Option<ConnectTunnel>), String> {
        let (builder, timeout, trace, tunnel, _) =
            network_builder(&self.settings, cancel, false, "", true, url)?;
        let mut route =
            Proxy::http(self.endpoint.clone()).map_err(|_| "Invalid Digest proxy URL")?;
        if let Some(mut value) = answer {
            value.set_sensitive(true);
            route = route.custom_http_auth(value);
        }
        // A 407 belongs to the proxy. Keep it out of the origin's cookie jar.
        let builder = builder
            .cookie_store(false)
            .no_proxy()
            .proxy(route)
            .http1_only()
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .redirect(reqwest::redirect::Policy::none());
        let client = builder
            .timeout(timeout)
            .build()
            .map_err(|_| "Could not build Digest proxy client")?;
        Ok((client, timeout, trace, tunnel))
    }

    pub async fn execute(
        &self,
        client: &Client,
        mut wire: Wire,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<(Response, Option<crate::http::ReceivedBody>), String> {
        let url = wire.url().clone();
        if !wire.headers().contains_key(COOKIE)
            && let Some(value) = self.jar.cookies(&url)
        {
            wire.headers_mut().insert(COOKIE, value);
        }
        let result = crate::proxy_digest::execute(
            client,
            wire,
            self.username,
            self.password,
            cancel,
            timeout,
            |header| self.client(&url, cancel, Some(header)).map(|x| x.0),
        )
        .await?;
        super::check_cancel(cancel)?;
        if result.0.status() != reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            self.jar
                .set_cookies(&mut result.0.headers().get_all(SET_COOKIE).iter(), &url);
        }
        Ok(result)
    }
}
