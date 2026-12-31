use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use cookie_store::{Cookie, CookieDomain};
use reqwest::{Url, cookie::CookieStore, header::HeaderValue};
use url::Host;

const COOKIE_LIMIT: usize = 512;
const COOKIE_FILE_LIMIT: usize = 1024 * 1024;

fn canonical_domain(raw: &str) -> Option<Host<String>> {
    let raw = raw.strip_prefix('.').unwrap_or(raw);
    if raw.contains(['%', '@', '/', '\\', '?', '#']) || raw.chars().any(char::is_whitespace) {
        return None;
    }
    let host = raw
        .parse()
        .map(Host::Ipv6)
        .or_else(|_| Host::parse(raw))
        .ok()?;
    if let Host::Domain(name) = &host {
        let name = name.strip_suffix('.').unwrap_or(name);
        if name.len() > 253
            || name.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            return None;
        }
    }
    Some(host)
}

fn allows_subdomains(host: &Host<String>) -> bool {
    let Host::Domain(name) = host else {
        return false;
    };
    let name = name.strip_suffix('.').unwrap_or(name).as_bytes();
    psl::suffix(name).is_some_and(|suffix| suffix.as_bytes() != name)
}

fn stored_domain_is_safe(cookie: &Cookie<'_>) -> bool {
    match &cookie.domain {
        CookieDomain::HostOnly(name) => {
            canonical_domain(name).is_some_and(|host| host.to_string() == *name)
        }
        CookieDomain::Suffix(name) => canonical_domain(name).is_some_and(|host| {
            host.to_string() == *name
                && (!matches!(host, Host::Domain(_)) || allows_subdomains(&host))
        }),
        CookieDomain::NotPresent | CookieDomain::Empty => false,
    }
}

#[derive(Default)]
pub struct Jar {
    origin: Option<url::Origin>,
    store: Mutex<cookie_store::CookieStore>,
    rejected: AtomicUsize,
    retired: AtomicBool,
}

impl Jar {
    fn lock(&self) -> MutexGuard<'_, cookie_store::CookieStore> {
        self.store.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn retire(&self) {
        let mut store = self.lock();
        self.retired.store(true, Ordering::Relaxed);
        *store = Default::default();
    }
    fn insert(&self, raw: &str, url: &Url) -> Result<(), String> {
        if raw.len() > 4096 || !raw.is_ascii() || raw.chars().any(char::is_control) {
            return Err("Invalid or oversized cookie".into());
        }
        let mut cookie = Cookie::parse(raw, url).map_err(|_| "Invalid cookie")?;
        if let CookieDomain::Suffix(domain) = &cookie.domain {
            let host = canonical_domain(domain).ok_or("Invalid cookie domain")?;
            let domain = host.to_string();
            cookie.domain = if allows_subdomains(&host) {
                CookieDomain::Suffix(domain)
            } else if url.host_str() == Some(&domain) {
                CookieDomain::HostOnly(domain)
            } else {
                return Err("Cookie domain cannot be shared by subdomains".into());
            };
        }
        let mut store = self.lock();
        if self.retired.load(Ordering::Relaxed) {
            return Err("Cookie jar owner changed".into());
        }
        if store.iter_any().count() >= COOKIE_LIMIT {
            let expired: Vec<_> = store
                .iter_any()
                .filter(|cookie| cookie.is_expired())
                .filter_map(|cookie| {
                    let domain = cookie.domain.as_cow()?.into_owned();
                    Some((
                        domain,
                        cookie.path.as_ref().to_owned(),
                        cookie.name().to_owned(),
                    ))
                })
                .collect();
            for (domain, path, name) in expired {
                store.remove(&domain, &path, &name);
            }
            if store.iter_any().count() >= COOKIE_LIMIT {
                let domain = cookie.domain.as_cow().ok_or("Invalid cookie domain")?;
                if !store.contains_any(&domain, cookie.path.as_ref(), cookie.name()) {
                    return Err("Cookie limit reached".into());
                }
            }
        }
        store
            .insert(cookie.into_owned(), url)
            .map_err(|_| "Cookie rejected for this URL")?;
        Ok(())
    }
}
impl CookieStore for Jar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        if self.origin.as_ref().is_some_and(|o| *o != url.origin()) {
            return;
        }
        let rejected = headers
            .filter(|header| {
                header
                    .to_str()
                    .map_or(true, |value| self.insert(value, url).is_err())
            })
            .count();
        if rejected != 0 {
            let _ = self
                .rejected
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |total| {
                    Some(total.saturating_add(rejected))
                });
        }
    }
    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        if self.origin.as_ref().is_some_and(|o| *o != url.origin()) {
            return None;
        }
        let store = self.lock();
        if self.retired.load(Ordering::Relaxed) {
            return None;
        }
        let mut matches = store.matches(url);
        matches.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.as_ref().len()));
        let value = matches
            .into_iter()
            .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
            .collect::<Vec<_>>()
            .join("; ");
        if value.is_empty() {
            return None;
        }
        let mut header = HeaderValue::from_str(&value).ok()?;
        header.set_sensitive(true);
        Some(header)
    }
}
type Snapshots = std::collections::BTreeMap<String, String>;
pub fn snapshot(saved: &mut Snapshots) -> Result<(), String> {
    for (key, value) in saved.iter_mut() {
        let mut bytes = vec![];
        cookie_store::serde::json::save(&jar(key).lock(), &mut bytes)
            .map_err(|_| "Cannot serialize cookies")?;
        *value = String::from_utf8(bytes).map_err(|_| "Cookie encoding failed")?;
    }
    Ok(())
}
pub fn restore(saved: &Snapshots) -> Result<(), String> {
    let mut jars = Jars::new();
    for (name, data) in saved {
        let mut store = cookie_store::serde::json::load(data.as_bytes())
            .map_err(|_| "Invalid cookies in workspace")?;
        if store.iter_any().count() > COOKIE_LIMIT {
            return Err("Cookie limit exceeded in workspace".into());
        }
        let rejected: Vec<_> = store
            .iter_any()
            .filter(|cookie| !stored_domain_is_safe(cookie))
            .map(|cookie| {
                (
                    String::from(&cookie.domain),
                    cookie.path.as_ref().to_owned(),
                    cookie.name().to_owned(),
                )
            })
            .collect();
        for (domain, path, name) in &rejected {
            store.remove(domain, path, name);
        }
        jars.insert(
            name.clone(),
            Arc::new(Jar {
                store: Mutex::new(store),
                origin: None,
                rejected: AtomicUsize::new(rejected.len()),
                ..Default::default()
            }),
        );
    }
    let mut current = session();
    for jar in current.values() {
        jar.retire();
    }
    *current = jars;
    Ok(())
}
type Jars = std::collections::HashMap<String, Arc<Jar>>;
static SESSION: OnceLock<Mutex<Jars>> = OnceLock::new();

fn session() -> MutexGuard<'static, Jars> {
    SESSION
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn jar(collection: &str) -> Arc<Jar> {
    session().entry(collection.into()).or_default().clone()
}
pub fn rejected(collection: &str) -> usize {
    session()
        .get(collection)
        .map_or(0, |jar| jar.rejected.load(Ordering::Relaxed))
}
pub fn rename_collection(old: &str, new: &str) {
    let mut jars = session();
    if let Some(jar) = jars.remove(old) {
        if let Some(replaced) = jars.insert(new.to_owned(), jar) {
            replaced.retire();
        }
    }
}
pub fn clear_collection(collection: &str) {
    let mut jars = session();
    if let Some(jar) = jars.remove(collection) {
        jar.retire();
    }
}
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires: String,
    pub secure: bool,
    pub http_only: bool,
    pub host_only: bool,
}

fn entry(c: &Cookie<'_>) -> Entry {
    Entry {
        name: c.name().into(),
        value: c.value().into(),
        domain: String::from(&c.domain),
        path: c.path.as_ref().into(),
        expires: match &c.expires {
            cookie_store::CookieExpiration::SessionEnd => "Session".into(),
            cookie_store::CookieExpiration::AtUtc(t) => {
                format!("{} {:02}:{:02} UTC", t.date(), t.hour(), t.minute())
            }
        },
        secure: c.secure() == Some(true),
        http_only: c.http_only() == Some(true),
        host_only: matches!(c.domain, CookieDomain::HostOnly(_)),
    }
}
pub(crate) fn entries(collection: &str) -> Vec<Entry> {
    let mut entries = jar(collection)
        .lock()
        .iter_unexpired()
        .map(entry)
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name)));
    entries
}
fn current_cookie(
    store: &cookie_store::CookieStore,
    old: &Entry,
) -> Result<Cookie<'static>, String> {
    store
        .get(&old.domain, &old.path, &old.name)
        .filter(|c| entry(c) == *old)
        .map(|c| c.clone().into_owned())
        .ok_or_else(|| "Cookie changed or expired. Reopen it to continue.".into())
}
pub(crate) fn remove_entry(collection: &str, old: &Entry) -> Result<(), String> {
    let jar = jar(collection);
    let mut store = jar.lock();
    current_cookie(&store, old)?;
    store.remove(&old.domain, &old.path, &old.name);
    Ok(())
}
pub(crate) fn save_entry(collection: &str, old: Option<&Entry>, new: &Entry) -> Result<(), String> {
    let host =
        canonical_domain(&new.domain).ok_or("Enter a valid domain without a scheme or port")?;
    if !new.host_only && !allows_subdomains(&host) {
        return Err("This domain requires a host-only cookie".into());
    }
    if new.name.is_empty()
        || !new
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        || !new.path.starts_with('/')
        || new.path.trim() != new.path
        || new.value.trim() != new.value
        || [&new.path, &new.value]
            .iter()
            .any(|s| !s.is_ascii() || s.contains(';') || s.chars().any(char::is_control))
    {
        return Err("Check the cookie name, value and path. Paths must start with /.".into());
    }
    if (new.name.starts_with("__Secure-") && !new.secure)
        || (new.name.starts_with("__Host-") && !(new.host_only && new.secure && new.path == "/"))
    {
        return Err(
            "Check the Secure, host-only and path requirements for this cookie prefix".into(),
        );
    }
    let domain = host.to_string();
    let url = checked_url(&format!("https://{domain}/"))?;
    let jar = jar(collection);
    let mut store = jar.lock();
    if jar.retired.load(Ordering::Relaxed) {
        return Err("Cookie jar owner changed".into());
    }
    let previous = old.map(|o| current_cookie(&store, o)).transpose()?;
    let mut raw = cookie_store::RawCookie::new(new.name.clone(), new.value.clone());
    raw.set_path(new.path.clone());
    if !new.host_only {
        raw.set_domain(domain.clone())
    }
    raw.set_secure(new.secure);
    raw.set_http_only(new.http_only);
    if let Some(c) = previous {
        raw.set_same_site(c.same_site());
        if let cookie_store::CookieExpiration::AtUtc(t) = c.expires {
            raw.set_expires(t)
        }
    }
    if raw.to_string().len() > 4096 {
        return Err("Cookie exceeds 4096 bytes".into());
    }
    let cookie = Cookie::try_from_raw_cookie(&raw, &url)
        .map_err(|_| "Invalid cookie")?
        .into_owned();
    if !stored_domain_is_safe(&cookie) {
        return Err("Invalid cookie domain".into());
    }
    let mut draft = store.clone();
    if let Some(o) = old {
        draft.remove(&o.domain, &o.path, &o.name);
    }
    if draft.get(&domain, &new.path, &new.name).is_some() {
        return Err("A cookie with this domain, name and path already exists".into());
    }
    if draft.iter_unexpired().count() >= COOKIE_LIMIT {
        return Err("Cookie limit reached".into());
    }
    draft
        .insert(cookie, &url)
        .map_err(|_| "Cookie rejected for this domain")?;
    *store = draft;
    Ok(())
}

pub fn edit(collection: &str, url: &str, cookie: &str) -> Result<(), String> {
    let url = checked_url(url)?;
    let (name, _) = cookie
        .split_once('=')
        .ok_or("Use name=value and optional cookie attributes")?;
    if cookie.len() > 4096
        || cookie.chars().any(char::is_control)
        || name.is_empty()
        || name.contains([' ', ';'])
    {
        return Err("Invalid cookie".into());
    }
    jar(collection).insert(cookie, &url)
}

pub fn remove(collection: &str, url: &str, name: &str) -> Result<usize, String> {
    let url = checked_url(url)?;
    if name.is_empty()
        || name.len() > 4096
        || !name.is_ascii()
        || name
            .bytes()
            .any(|byte| byte.is_ascii_control() || matches!(byte, b' ' | b';' | b'='))
    {
        return Err("Enter an exact cookie name".into());
    }
    let jars = session();
    let Some(jar) = jars.get(collection) else {
        return Ok(0);
    };
    let mut store = jar.lock();
    let keys: Vec<_> = store
        .matches(&url)
        .into_iter()
        .filter(|cookie| cookie.name() == name)
        .filter_map(|cookie| {
            Some((
                cookie.domain.as_cow()?.into_owned(),
                cookie.path.as_ref().to_owned(),
            ))
        })
        .collect();
    Ok(keys
        .into_iter()
        .filter(|(domain, path)| store.remove(domain, path, name).is_some())
        .count())
}

fn checked_url(url: &str) -> Result<Url, String> {
    let mut url = Url::parse(url.trim()).map_err(|_| "Invalid cookie URL".to_string())?;
    if matches!(url.scheme(), "ws" | "wss") {
        let scheme = if url.scheme() == "ws" {
            "http"
        } else {
            "https"
        };
        url.set_scheme(scheme)
            .map_err(|_| "Invalid socket origin")?;
    }
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Cookie URL must be an HTTP or HTTPS URL without credentials".into());
    }
    Ok(url)
}
pub fn inspect(collection: &str, url: &str) -> Result<String, String> {
    let url = checked_url(url)?;
    jar(collection)
        .cookies(&url)
        .map(|header| {
            header
                .to_str()
                .map(str::to_owned)
                .map_err(|_| "Cookie header contains non-printable bytes".to_string())
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

pub fn selected_cookies(
    text: &str,
    discard_session: bool,
    url: &Url,
) -> Result<Vec<(String, String, i64)>, String> {
    let host = url
        .host_str()
        .ok_or("Cookie files require a concrete hostname")?;
    if !matches!(url.scheme(), "http" | "https")
        || host.contains(['{', '}'])
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(
            "Cookie files require a concrete HTTP(S) origin without URL credentials".into(),
        );
    }
    if text.len() > COOKIE_FILE_LIMIT {
        return Err("Cookie file exceeds 1 MiB".into());
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let origin = url.origin().ascii_serialization();
    let mut result = Vec::new();
    for line in text.strip_prefix('\u{feff}').unwrap_or(text).lines() {
        let (line, http_only) = if let Some(line) = line.strip_prefix("#HttpOnly_") {
            (line, true)
        } else if line.starts_with('#') || line.is_empty() {
            continue;
        } else {
            (line, false)
        };
        let fields = line.split('\t').collect::<Vec<_>>();
        let [domain, subdomains, path, secure, expiration, name, value] = fields.as_slice() else {
            return Err("Expected a Netscape cookie file".into());
        };
        let expiry = expiration
            .parse::<i64>()
            .map_err(|_| "Invalid cookie expiry")?;
        if !matches!(*subdomains, "TRUE" | "FALSE")
            || !matches!(*secure, "TRUE" | "FALSE")
            || !expiration.bytes().all(|byte| byte.is_ascii_digit())
            || domain.is_empty()
            || !path.starts_with('/')
            || path.contains(';')
            || reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err()
            || value.contains(';')
            || fields
                .iter()
                .any(|s| !s.is_ascii() || s.chars().any(char::is_control))
        {
            return Err("Invalid cookie record".into());
        }
        let domain = canonical_domain(domain).ok_or("Invalid cookie record domain")?;
        let include_subdomains = *subdomains == "TRUE"
            && matches!(url.host(), Some(Host::Domain(_)))
            && allows_subdomains(&domain);
        let domain = domain.to_string();
        let matches = host == domain
            || (include_subdomains
                && host
                    .strip_suffix(&domain)
                    .is_some_and(|prefix| prefix.ends_with('.')));
        if !matches || (expiry == 0 && discard_session) || (expiry != 0 && expiry <= now) {
            continue;
        }
        let mut raw = format!("{name}={value}; Path={path}");
        if include_subdomains {
            raw.push_str("; Domain=");
            raw.push_str(&domain);
        }
        if *secure == "TRUE" {
            raw.push_str("; Secure")
        }
        if http_only {
            raw.push_str("; HttpOnly")
        }
        cookie_store::Cookie::parse(&raw, url).map_err(|_| "Invalid cookie record")?;
        if raw.len() > 4096 || result.len() >= COOKIE_LIMIT {
            return Err("Cookie file exceeds limits".into());
        }
        result.push((origin.clone(), raw, expiry))
    }
    Ok(result)
}

pub fn file_jar(entries: &[(String, String, i64)], url: &Url) -> Result<Arc<Jar>, String> {
    if entries.len() > COOKIE_LIMIT {
        return Err("Cookie file exceeds limits".into());
    }
    let jar = Arc::new(Jar {
        origin: Some(url.origin()),
        ..Default::default()
    });
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let expected_origin = url.origin().ascii_serialization();
    for (origin, raw, expires) in entries {
        if expected_origin != *origin {
            return Err("Remove imported cookies before changing origin".into());
        }
        if *expires != 0 && *expires <= now {
            continue;
        }
        let mut line = raw.clone();
        if *expires > 0 {
            line.push_str(&format!("; Max-Age={}", (*expires - now).min(2147483647)))
        }
        jar.insert(&line, url)?;
    }
    Ok(jar)
}
