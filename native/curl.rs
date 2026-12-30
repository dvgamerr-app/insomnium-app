use super::{
    Engine, Request, STANDARD, Value, check_url, content_type, encoded, header, method,
    powershell_arguments, set_multipart,
};

// Match transfer::finish_import's request count and the import byte budget.
const MAX_URLS: usize = 10_000;
const EXPANDED_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn parse_curl(text: &str) -> Result<Vec<Request>, String> {
    parse_selected(text, Vec::new())
}

fn imported_header(line: &str) -> Result<Option<String>, String> {
    if !line.contains(':') {
        let name = line
            .strip_suffix(';')
            .ok_or("Expected a Name: Value or Name; cURL header")?;
        let empty = format!("{name}:");
        header(&empty)?;
        return Ok(Some(empty));
    }
    header(line)?;
    let (name, value) = line.split_once(':').expect("validated header separator");
    if !value.trim().is_empty() {
        return Ok(Some(line.to_owned()));
    }
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "user-agent"
            | "accept"
            | "accept-encoding"
            | "content-type"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "authorization"
            | "proxy-authorization"
            | "cookie"
            | "expect"
            | "referer"
            | "range"
            | "te"
            | "upgrade"
            | "proxy-connection"
    ) {
        return Err("cURL built-in header suppression cannot be preserved by this import".into());
    }
    Ok(None)
}

pub(super) fn command(
    arguments: &[String],
    body: Option<&[u8]>,
    powershell: bool,
) -> Result<String, String> {
    if arguments.first().map(String::as_str) != Some(if powershell { "curl.exe" } else { "curl" }) {
        return Err("Invalid cURL command executable".into());
    }
    if arguments.iter().any(|argument| argument.contains('\0')) {
        return Err("cURL command arguments cannot contain NUL".into());
    }
    let mut words = Vec::new();
    let mut has_body = false;
    let mut args = arguments[1..].iter();
    while let Some(flag) = args.next() {
        words.push(flag.clone());
        match flag.as_str() {
            "--disable"
            | "--globoff"
            | "--ipv4"
            | "--ipv6"
            | "--http1.1"
            | "--no-location"
            | "--http2-prior-knowledge"
            | "--compressed"
            | "--tlsv1.2"
            | "--tlsv1.3" => {}
            flag if matches!(
                flag,
                "--request" | "--url" | "--header" | "--data-raw" | "--form-string" | "--form"
            ) || network_arg_has_value(flag) =>
            {
                has_body |= matches!(flag, "--data-raw" | "--form" | "--form-string");
                words.push(args.next().ok_or("Incomplete cURL command option")?.clone());
            }
            _ => return Err("Unsupported cURL command option".into()),
        }
    }
    if powershell && windows_command_size(&words) > 30 * 1024 {
        return Err(
            "cURL options exceed the Windows command-line limit. Shorten URL or headers.".into(),
        );
    }
    if let Some(body) = body {
        if body.len() > crate::http::MAX_BODY {
            return Err("cURL binary body exceeds 20 MiB".into());
        }
        if has_body {
            return Err("cURL binary input cannot be combined with another body mode".into());
        }
        words.extend(["--data-binary".into(), "@-".into()]);
        let encoded = STANDARD.encode(body);
        if powershell {
            let command_size = windows_command_size(&words);
            let args = words
                .iter()
                .map(|word| quote(word, true))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(format!(
                r#"& {{
  if ($PSVersionTable.PSVersion.Major -lt 7) {{ throw 'Binary cURL export requires PowerShell 7' }}
  $info = [System.Diagnostics.ProcessStartInfo]::new()
  $info.FileName = (Get-Command curl.exe -CommandType Application -ErrorAction Stop).Source
  if ($info.FileName.Length + {command_size} + 3 -gt 32766) {{ throw 'cURL options exceed the Windows command-line limit' }}
  $info.UseShellExecute = $false
  $info.CreateNoWindow = $true
  $info.RedirectStandardInput = $true
  foreach ($argument in @({args})) {{ $info.ArgumentList.Add($argument) }}
  $process = [System.Diagnostics.Process]::new()
  $process.StartInfo = $info
  $started = $false
  try {{
    $started = $process.Start()
    if (-not $started) {{ throw 'Could not start curl.exe' }}
    try {{
      $bytes = [System.Convert]::FromBase64String('{encoded}')
      $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    }} finally {{ $process.StandardInput.Close() }}
    $process.WaitForExit()
    if ($process.ExitCode -ne 0) {{ throw "curl.exe exited with code $($process.ExitCode)" }}
  }} finally {{
    if ($started -and -not $process.HasExited) {{
      $process.Kill()
      $process.WaitForExit()
    }}
    $process.Dispose()
  }}
}}"#
            ));
        }
        return Ok(format!(
            "(\n  command -v base64 >/dev/null 2>&1 || {{ printf '%s\\n' 'Binary cURL export requires base64 -d' >&2; exit 127; }}\n  printf '%s' '{encoded}' | base64 -d | curl {}\n)",
            render_words(&words, false)
        ));
    }
    Ok(format!(
        "{} {}",
        arguments[0],
        render_words(&words, powershell)
    ))
}

fn render_words(words: &[String], powershell: bool) -> String {
    let mut rendered = Vec::new();
    let mut args = words.iter();
    while let Some(flag) = args.next() {
        rendered.push(flag.clone());
        if matches!(
            flag.as_str(),
            "--request" | "--url" | "--header" | "--data-raw" | "--form-string" | "--form"
        ) || network_arg_has_value(flag)
        {
            if let Some(value) = args.next() {
                rendered.push(quote(value, powershell));
            }
        } else if flag == "--data-binary" {
            rendered.push(quote(args.next().unwrap(), powershell));
        }
    }
    rendered.join(" ")
}

fn windows_command_size(arguments: &[String]) -> usize {
    arguments
        .iter()
        .map(|argument| {
            let mut length = 3;
            let mut slashes = 0;
            for character in argument.chars() {
                if character == '\\' {
                    slashes += 1;
                } else {
                    length += slashes;
                    if character == '"' {
                        length += slashes + 1;
                    }
                    length += character.len_utf16();
                    slashes = 0;
                }
            }
            length + slashes * 2
        })
        .sum()
}

fn quote(text: &str, powershell: bool) -> String {
    if powershell {
        let mut output = String::from("'");
        for character in text.chars() {
            output.push(character);
            if super::powershell_single_quote(character) {
                output.push(character);
            }
        }
        output.push('\'');
        output
    } else {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    }
}

pub fn network_arg_has_value(flag: &str) -> bool {
    matches!(
        flag,
        "--max-time"
            | "--connect-timeout"
            | "--max-filesize"
            | "--retry"
            | "--retry-delay"
            | "--proxy"
            | "--noproxy"
            | "--tls-max"
            | "--resolve"
            | "--connect-to"
    )
}

fn parse_curl_limit(value: &str, min: u32, max: u32) -> Option<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|n| (min..=max).contains(n))
}

fn curl_seconds_ms(value: &str) -> Option<u32> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let seconds: u32 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let subsecond = fraction
        .bytes()
        .take(3)
        .map(|b| u32::from(b - b'0'))
        .chain([0; 3])
        .take(3)
        .fold(0, |ms, digit| ms * 10 + digit);
    seconds
        .checked_mul(1000)?
        .checked_add(subsecond + u32::from(fraction.bytes().skip(3).any(|b| b != b'0')))
}

pub(super) fn network_args(settings: &str, url: &url::Url) -> Result<Vec<String>, String> {
    use crate::identity::{Choices, Scope};
    use std::collections::BTreeMap;
    use url::Host;

    if settings.len() > 32 * 1024 {
        return Err("cURL Network settings exceed 32 KiB".into());
    }
    if settings
        .lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
    {
        return Ok(Vec::new());
    }
    let origin = Scope::from_url(url).ok_or("Missing cURL Network origin")?;
    let mut options = BTreeMap::new();
    let mut resolves = BTreeMap::new();
    let mut routes = BTreeMap::new();
    let mut scoped_bypass = BTreeMap::new();
    let mut identities = Choices::default();
    for (index, line) in settings.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || format!("Invalid cURL Network setting at line {}", index + 1);
        let (key, value) = line.split_once('=').ok_or_else(invalid)?;
        let (key, value) = (key.trim(), value.trim());
        if value.chars().any(char::is_control) {
            return Err(invalid());
        }
        if identities.set(key, value)? {
            continue;
        }
        match key {
            "resolve" => {
                let (host, addresses) = crate::http::resolve_setting(value)?;
                if resolves.len() >= 32 || resolves.insert(host, addresses).is_some() {
                    return Err(invalid());
                }
            }
            "connect_to" => {
                let (source, target) = crate::http::connect_to_setting(value)?;
                if routes.len() >= 32 || routes.insert(source, target).is_some() {
                    return Err(invalid());
                }
            }
            "proxy_bypass_for" => {
                let (scope, enabled) = crate::http::proxy_bypass_setting(value)?;
                if scoped_bypass.len() >= 32 || scoped_bypass.insert(scope, enabled).is_some() {
                    return Err(invalid());
                }
            }
            _ => {
                let key = if key == "proxy_bypass" {
                    "no_proxy"
                } else {
                    key
                };
                if options.insert(key, value).is_some() {
                    return Err(invalid());
                }
            }
        }
    }
    let exact = options.get("header_order").copied() == Some("exact");
    if exact {
        crate::http::validate_exact_settings(settings, url)?;
        options.remove("header_order");
        options.insert("http", "1.1");
    }
    if identities.select(url)?.is_some() {
        return Err("Remove the local client identity before exporting a cURL command".into());
    }
    let route = routes.remove(&origin).flatten();
    let active_host = route.as_ref().unwrap_or(&origin);
    let proxy_off = options
        .get("proxy")
        .is_some_and(|value| value.eq_ignore_ascii_case("off"));
    let scoped_direct = scoped_bypass.get(&origin).copied().unwrap_or(false);
    let direct = proxy_off || route.is_some() || scoped_direct;
    let ip_allowed = |ip: std::net::IpAddr| match options.get("ip").copied() {
        Some("ipv4") => ip.is_ipv4(),
        Some("ipv6") => ip.is_ipv6(),
        _ => true,
    };
    let url_ip_allowed = |host: Option<Host<&str>>| match host {
        Some(Host::Ipv4(ip)) => ip_allowed(ip.into()),
        Some(Host::Ipv6(ip)) => ip_allowed(ip.into()),
        _ => true,
    };
    let mut args = Vec::new();
    if exact {
        args.push("--no-location".into());
    }
    for (key, value) in &options {
        match (*key, *value) {
            ("timeout_ms", "") | ("redirects", "") | ("proxy", "" | "system")
            | ("ip", "" | "auto") | ("http", "auto") | ("compression", "off")
            | ("ca_pem" | "crl_pem", "") => {}
            (key @ ("timeout_ms" | "connect_timeout_ms" | "retry_delay_ms"), value) => {
                let min = u32::from(key != "retry_delay_ms");
                let ms = parse_curl_limit(value, min, 300_000)
                    .ok_or_else(|| format!("{key} must be an integer from {min} to 300000"))?;
                let flag = match key {
                    "timeout_ms" => "--max-time",
                    "connect_timeout_ms" => "--connect-timeout",
                    _ => "--retry-delay",
                };
                let seconds = if ms % 1000 == 0 {
                    (ms / 1000).to_string()
                } else {
                    format!("{}.{:03}", ms / 1000, ms % 1000)
                };
                args.extend([flag.into(), seconds]);
            }
            (key @ ("max_response_bytes" | "retry"), value) => {
                let (flag, min, max) = if key == "retry" {
                    ("--retry", 0, 10)
                } else {
                    ("--max-filesize", 1, crate::http::MAX_BODY as u32)
                };
                let value = parse_curl_limit(value, min, max)
                    .ok_or_else(|| format!("{key} must be an integer from {min} to {max}"))?;
                args.extend([flag.into(), value.to_string()]);
            }
            ("redirects", value) if value.eq_ignore_ascii_case("off")
                || value.eq_ignore_ascii_case("false") || value.parse::<usize>() == Ok(0) => {}
            ("redirects", _) => return Err("cURL cannot preserve same-origin redirect rules; disable redirects before exporting".into()),
            ("proxy", value) if value.eq_ignore_ascii_case("system") || proxy_off => {}
            ("proxy", value) => {
                if route.is_some() {
                    return Err("cURL connect-to cannot be exported with an explicit proxy".into());
                }
                if scoped_direct {
                    continue;
                }
                let proxy = crate::http::proxy_url(value)?;
                if !proxy.username().is_empty() || proxy.password().is_some() {
                    return Err("cURL Network export excludes proxy credentials".into());
                }
                if !url_ip_allowed(proxy.host()) {
                    return Err("cURL proxy conflicts with the selected IP family".into());
                }
                args.extend(["--proxy".into(), proxy.to_string()]);
            }
            ("no_proxy", value) => {
                let value = crate::http::validate_bypass(value)?;
                if !direct {
                    // Windows PowerShell can drop empty native arguments.
                    args.extend(["--noproxy".into(), if value.is_empty() { ",".into() } else { value }]);
                }
            }
            ("ip", "ipv4" | "ipv6") => args.push(format!("--{value}")),
            ("ip", "prefer_ipv4" | "prefer_ipv6") => {
                return Err("cURL cannot preserve an IP preference with fallback".into());
            }
            ("http", "1.1") => args.push("--http1.1".into()),
            ("http", "2") => args.push("--http2-prior-knowledge".into()),
            ("compression", "on") => args.push("--compressed".into()),
            ("tls_min", "1.2" | "1.3") => args.push(format!("--tlsv{value}")),
            ("tls_max", "1.2" | "1.3") => args.extend(["--tls-max".into(), (*value).into()]),
            ("ca_pem" | "crl_pem", _) => {
                return Err("Remove the local CA or CRL before exporting a cURL command".into());
            }
            _ => return Err("Invalid or unsupported cURL Network setting".into()),
        }
    }
    if options
        .get("tls_min")
        .zip(options.get("tls_max"))
        .is_some_and(|(min, max)| min > max)
    {
        return Err("Incompatible TLS bounds".into());
    }
    if !url_ip_allowed(url.host()) {
        return Err("cURL destination conflicts with the selected IP family".into());
    }
    if direct {
        args.extend(["--noproxy".into(), "*".into()]);
    }
    if let Some(target) = &route {
        let literal = target
            .host()
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>();
        if literal.is_ok_and(|ip| !ip_allowed(ip)) {
            return Err("cURL connect-to target conflicts with the selected IP family".into());
        }
        args.extend(["--connect-to".into(), format!("{origin}:{target}")]);
    }
    if let Some(addresses) = resolves.remove(active_host.host()) {
        let addresses: Vec<_> = addresses
            .into_iter()
            .map(|address| address.ip())
            .filter(|ip| ip_allowed(*ip))
            .map(|ip| {
                if ip.is_ipv6() {
                    format!("[{ip}]")
                } else {
                    ip.to_string()
                }
            })
            .collect();
        if addresses.is_empty() {
            return Err("cURL DNS overrides conflict with the selected IP family".into());
        }
        args.extend([
            "--resolve".into(),
            format!("{active_host}:{}", addresses.join(",")),
        ]);
    }
    Ok(args)
}

type Assets = std::collections::HashMap<String, Vec<u8>>;

fn asset<'a>(files: &'a Assets, name: &str) -> Result<&'a [u8], String> {
    let name = name.strip_prefix("./").unwrap_or(name);
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.chars().any(char::is_control) {
        return Err("Use a selected filename without folder components".into());
    }
    if name == "-" && files.len() == 1 {
        return Ok(files.values().next().unwrap());
    }
    files.get(name).map(Vec::as_slice).ok_or_else(|| {
        "Choose cURL files to supply referenced assets. For stdin select one file.".to_owned()
    })
}

fn template(text: &str) -> bool {
    text.contains("{{") || text.contains("{%")
}
fn config_options(bytes: &[u8]) -> Result<Vec<String>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "Expected a UTF-8 cURL config")?;
    let mut args = Vec::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if args.len() >= 2048 || line.contains('\0') {
            return Err("Invalid or oversized cURL config".into());
        }
        let error = || format!("Invalid cURL config option on line {}", i + 1);
        let end = line
            .find(|c: char| c.is_whitespace() || matches!(c, ':' | '='))
            .unwrap_or(line.len());
        let key = &line[..end];
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
        {
            return Err(error());
        }
        let mut rest = line[end..].trim_start();
        if !key.starts_with('-') {
            rest = rest.strip_prefix([':', '=']).unwrap_or(rest).trim_start()
        }
        let flag = if key.starts_with('-') {
            key.to_owned()
        } else {
            format!("--{key}")
        };
        if matches!(flag.as_str(), "--config" | "-K") || flag.starts_with("-K") {
            return Err("Nested cURL configs are unsupported".into());
        }
        if rest.is_empty() {
            if !matches!(
                flag.as_str(),
                "-j" | "--junk-session-cookies"
                    | "--no-junk-session-cookies"
                    | "-L"
                    | "--location"
                    | "--no-location"
                    | "-4"
                    | "-6"
                    | "--ipv4"
                    | "--ipv6"
                    | "--compressed"
                    | "--no-compressed"
                    | "--http1.1"
                    | "--http2-prior-knowledge"
                    | "--tlsv1.2"
                    | "--tlsv1.3"
                    | "-G"
                    | "--get"
                    | "--no-get"
                    | "-I"
                    | "--head"
                    | "--no-head"
                    | "--globoff"
                    | "--path-as-is"
                    | "--no-path-as-is"
                    | "-g"
                    | "--basic"
                    | "--silent"
                    | "-s"
                    | "--show-error"
                    | "-S"
            ) {
                return Err(error());
            }
            args.push(flag);
            continue;
        }
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            let mut chars = quoted.chars();
            let mut out = String::new();
            loop {
                match chars.next().ok_or_else(error)? {
                    '"' => {
                        if !chars.as_str().is_empty() {
                            return Err(error());
                        }
                        break;
                    }
                    '\\' => out.push(match chars.next().ok_or_else(error)? {
                        't' => '\t',
                        'n' => '\n',
                        'r' => '\r',
                        'v' => '\x0b',
                        c => c,
                    }),
                    c => out.push(c),
                }
            }
            out
        } else {
            if rest.contains(char::is_whitespace) {
                return Err(error());
            }
            rest.to_owned()
        };
        if flag.starts_with("--") {
            args.push(format!("{flag}={value}"))
        } else if matches!(
            flag.as_str(),
            "-H" | "-X" | "-d" | "-u" | "-F" | "-b" | "-A" | "-e" | "-r" | "-x" | "-m" | "-T"
        ) {
            args.push(flag);
            args.push(value)
        } else {
            return Err(error());
        }
    }
    if args.iter().any(|s| template(s)) {
        return Err("Template expressions are not allowed in cURL config files".into());
    }
    Ok(args)
}

pub(crate) fn parse_selected(
    text: &str,
    selected: Vec<(String, Vec<u8>)>,
) -> Result<Vec<Request>, String> {
    let text = text.trim();
    let mut files = Assets::new();
    for (name, bytes) in selected {
        if files.insert(name, bytes).is_some() {
            return Err("Duplicate cURL input filename".into());
        }
    }
    let mut glob = true;
    let mut args: std::collections::VecDeque<_> = if text
        .starts_with("curl.exe --globoff --request '")
        || text.starts_with("curl.exe --disable --globoff --request '")
    {
        powershell_arguments(text)?
    } else {
        shell_words::split(&expand_ansi(text)?).map_err(|error| error.to_string())?
    }
    .into();
    let mut config_size = 0usize;
    if !matches!(args.pop_front().as_deref(), Some("curl" | "curl.exe")) {
        return Err("Expected JSON or a cURL command".into());
    }
    let mut request = Request::new();
    let mut explicit_method = false;
    let mut has_data = false;
    let mut lines = Vec::new();
    let mut header_bytes = 0usize;
    let mut get = false;
    let mut head = false;
    let mut json = false;
    let mut forms = Vec::new();
    let mut cookies = Vec::new();
    let mut cookie_file = None;
    let mut discard_session = false;
    let mut query = Vec::new();
    let mut query_bytes = 0usize;
    let mut upload = None;
    let mut binary_data = false;
    let mut file_data = false;
    let mut network = std::collections::BTreeMap::new();
    network.insert("compression", "off".into());
    let mut follow = false;
    let mut explicit_no_location = false;
    let mut explicit_http1 = false;
    let mut explicit_direct = false;
    let mut max_redirects = None;
    let mut resolves = Vec::new();
    let mut connect_to = None;
    let mut path_as_is = false;
    let mut generated_headers = std::collections::BTreeMap::new();
    let mut asset_bytes = 0usize;
    while let Some(arg) = args.pop_front() {
        let (flag, inline) = if arg.starts_with("--") {
            arg.split_once('=')
                .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)))
        } else if arg.len() > 2
            && arg.starts_with('-')
            && matches!(
                arg.as_bytes()[1],
                b'K' | b'H'
                    | b'X'
                    | b'd'
                    | b'u'
                    | b'F'
                    | b'b'
                    | b'A'
                    | b'e'
                    | b'r'
                    | b'x'
                    | b'm'
                    | b'T'
            )
        {
            (&arg[..2], Some(&arg[2..]))
        } else {
            (arg.as_str(), None)
        };
        let mut take = || {
            inline
                .map(str::to_owned)
                .or_else(|| args.pop_front())
                .ok_or_else(|| format!("Missing argument for {flag}"))
        };
        match flag {
            "-K" | "--config" => {
                let name = take()?;
                let bytes = asset(&files, &name)?;
                config_size += bytes.len();
                if config_size > 1024 * 1024 {
                    return Err("Combined cURL configs exceed 1 MiB".into());
                }
                for option in config_options(bytes)?.into_iter().rev() {
                    args.push_front(option)
                }
            }
            "-L" | "--location" | "--no-location" if inline.is_none() => {
                follow = flag != "--no-location";
                explicit_no_location = flag == "--no-location";
            }
            "--max-redirs" => {
                max_redirects = Some(
                    take()?
                        .parse::<u8>()
                        .ok()
                        .filter(|n| *n <= 50)
                        .ok_or("Expected 0–50 redirects")?,
                )
            }
            "-m" | "--max-time" | "--connect-timeout" | "--retry-delay" => {
                let (key, min) = match flag {
                    "--connect-timeout" => ("connect_timeout_ms", 1),
                    "--retry-delay" => ("retry_delay_ms", 0),
                    _ => ("timeout_ms", 1),
                };
                let ms = curl_seconds_ms(&take()?)
                    .filter(|ms| (min..=300_000).contains(ms))
                    .ok_or_else(|| format!("Expected {flag} within {min}–300000 milliseconds"))?;
                network.insert(key, ms.to_string());
            }
            "-4" | "--ipv4" | "-6" | "--ipv6" if inline.is_none() => {
                network.insert(
                    "ip",
                    if flag.ends_with('4') { "ipv4" } else { "ipv6" }.to_owned(),
                );
            }
            "--compressed" | "--no-compressed" if inline.is_none() => {
                network.insert(
                    "compression",
                    if flag == "--compressed" { "on" } else { "off" }.to_owned(),
                );
            }
            "--http1.1" | "--http2-prior-knowledge" if inline.is_none() => {
                explicit_http1 = flag == "--http1.1";
                network.insert(
                    "http",
                    if flag == "--http1.1" { "1.1" } else { "2" }.to_owned(),
                );
            }
            "--tlsv1.2" | "--tlsv1.3" if inline.is_none() => {
                network.insert("tls_min", flag[6..].to_owned());
            }
            "--tls-max" => {
                let value = take()?;
                if !matches!(value.as_str(), "1.2" | "1.3") {
                    return Err("Supported TLS maxima are 1.2 and 1.3".into());
                }
                network.insert("tls_max", value);
            }
            "-x" | "--proxy" => {
                let mut value = take()?;
                if value.is_empty() {
                    value = "off".into()
                } else {
                    if value.chars().any(char::is_control) {
                        return Err("Invalid proxy".into());
                    }
                    if !value.contains("://") {
                        value = format!("http://{value}")
                    }
                    crate::http::proxy_url(&value)?;
                }
                network.insert("proxy", value);
            }
            "--noproxy" => {
                let mut value = take()?;
                if value.chars().any(char::is_control) || value.split(',').count() > 128 {
                    return Err("Invalid proxy exclusion list".into());
                }
                if value.split(',').all(|entry| entry.trim().is_empty()) {
                    value.clear();
                }
                explicit_direct = value == "*";
                network.insert("no_proxy", value);
            }
            "--resolve" => {
                if resolves.len() >= 32 {
                    return Err("At most 32 host overrides".into());
                }
                resolves.push(take()?);
            }
            "--connect-to" => {
                if connect_to.replace(take()?).is_some() {
                    return Err("Use one --connect-to rule per request".into());
                }
            }
            "--retry" => {
                let count =
                    parse_curl_limit(&take()?, 0, 10).ok_or("Expected 0–10 cURL retries")?;
                network.insert("retry", count.to_string());
            }
            "--max-filesize" => {
                let value = take()?;
                let (digits, multiplier) = match value.as_bytes().last() {
                    Some(b'k' | b'K') => (&value[..value.len() - 1], 1024),
                    Some(b'm' | b'M') => (&value[..value.len() - 1], 1024 * 1024),
                    Some(b'g' | b'G') => (&value[..value.len() - 1], 1024 * 1024 * 1024),
                    _ => (value.as_str(), 1),
                };
                let bytes = parse_curl_limit(digits, 1, crate::http::MAX_BODY as u32 / multiplier)
                    .ok_or("Expected --max-filesize between 1 byte and 20 MiB")?;
                network.insert("max_response_bytes", (bytes * multiplier).to_string());
            }
            "--path-as-is" | "--no-path-as-is" if inline.is_none() => {
                path_as_is = flag == "--path-as-is";
            }
            "--location-trusted" => {
                return Err(format!("The request transport cannot preserve {flag}"));
            }
            "-X" | "--request" => {
                request.method = method(&take()?)?.into();
                explicit_method = true;
            }
            "-H" | "--header" => {
                let line = take()?;
                if let Some(name) = line.strip_prefix('@') {
                    let text = std::str::from_utf8(asset(&files, name)?)
                        .map_err(|_| "Expected UTF-8 headers")?;
                    if template(text) {
                        return Err(
                            "Template expressions are not allowed in selected header files".into(),
                        );
                    }
                    header_bytes += text.len();
                    if header_bytes > 65536 {
                        return Err("Combined header files exceed 64 KiB".into());
                    }
                    for entry in text.lines().filter(|line| !line.is_empty()) {
                        if let Some(entry) = imported_header(entry)? {
                            lines.push(entry);
                        }
                    }
                    continue;
                }
                if let Some(line) = imported_header(&line)? {
                    lines.push(line);
                }
            }
            "-G" | "--get" if inline.is_none() => get = true,
            "-I" | "--head" if inline.is_none() => head = true,
            "--no-get" if inline.is_none() => get = false,
            "--no-head" if inline.is_none() => head = false,
            "--url-query" => {
                let arg = take()?;
                let entry = match arg.strip_prefix('+') {
                    Some(raw) => raw.to_owned(),
                    None => encoded_data(&arg, &files)?,
                };
                query_bytes += entry.len() + 1;
                if query_bytes > 1024 * 1024 {
                    return Err("cURL query options exceed 1 MiB".into());
                }
                query.push(entry);
            }
            "-u" | "--user" => {
                let user = take()?;
                if !user.contains(':') || user.chars().any(char::is_control) {
                    return Err("Specify user:password for cURL Basic auth".into());
                }
                request.auth = format!("Basic {}", STANDARD.encode(user));
            }
            "--oauth2-bearer" => {
                let token = take()?;
                if token.is_empty() || token.chars().any(char::is_whitespace) {
                    return Err("Expected a bearer token".into());
                }
                request.auth = format!("Bearer {token}");
            }
            "-j" | "--junk-session-cookies" | "--no-junk-session-cookies" if inline.is_none() => {
                discard_session = flag != "--no-junk-session-cookies"
            }
            "-b" | "--cookie" => {
                let value = take()?;
                if !value.contains('=') {
                    if cookie_file.replace(value).is_some() {
                        return Err("Select one cookie file per request".into());
                    }
                    continue;
                }
                if value.chars().any(char::is_control) {
                    return Err("Provide literal cookies as name=value".into());
                }
                cookies.push(value);
            }
            "-r" | "--range" | "-A" | "--user-agent" | "-e" | "--referer" => {
                let value = take()?;
                let (name, value) = match flag {
                    "-r" | "--range" => ("range", format!("bytes={}", byte_ranges(&value)?)),
                    "-A" | "--user-agent" => ("user-agent", value),
                    _ if value.ends_with(";auto") => {
                        return Err("Automatic redirect referers are unsupported".into());
                    }
                    _ => ("referer", value),
                };
                let line = format!("{name}: {value}");
                header(&line)?;
                generated_headers.insert(name, line);
            }
            "-T" | "--upload-file" => {
                if upload.is_some() {
                    return Err("Only one upload is supported per command".into());
                }
                let name = take()?;
                upload = Some((name.clone(), asset(&files, &name)?));
            }
            "-F" | "--form" | "--form-string" => {
                if forms.len() >= 256 {
                    return Err("Too many cURL form fields".into());
                }
                let part = form_part(&take()?, flag == "--form-string", &files)?;
                asset_bytes += part["value"].as_str().map_or(0, str::len);
                if asset_bytes > 20 * 1024 * 1024 {
                    return Err("Multipart input exceeds 20 MiB".into());
                }
                forms.push(part)
            }
            "--json" | "--data-urlencode" | "-d" | "--data" | "--data-binary" | "--data-raw"
            | "--data-ascii" => {
                let body = take()?;
                if binary_data {
                    return Err("Use one file for a binary payload".into());
                }
                let body = if flag != "--data-raw"
                    && flag != "--data-urlencode"
                    && body.starts_with('@')
                {
                    let bytes = asset(&files, &body[1..])?;
                    file_data = true;
                    let filtered;
                    let data = if matches!(flag, "--data-binary" | "--json") {
                        bytes
                    } else {
                        filtered = bytes
                            .iter()
                            .copied()
                            .filter(|byte| !matches!(*byte, 0 | 10 | 13))
                            .collect::<Vec<_>>();
                        filtered.as_slice()
                    };
                    match std::str::from_utf8(data) {
                        Ok(s) if flag != "--data-binary" && !template(s) => s.to_owned(),
                        _ => {
                            if has_data {
                                return Err("Use one file for a binary payload".into());
                            }
                            binary_data = true;
                            STANDARD.encode(data)
                        }
                    }
                } else if flag == "--data-urlencode" {
                    encoded_data(&body, &files)?
                } else {
                    body
                };
                json |= flag == "--json";

                if has_data && flag != "--json" {
                    request.body.push('&');
                }
                if request.body.len() + body.len() > 32 * 1024 * 1024 {
                    return Err("cURL data exceeds 32 MiB".into());
                }
                request.body.push_str(&body);
                request.body_mode = "raw".into();
                has_data = true;
            }
            "--url" if request.url.is_empty() => request.url = take()?,
            "--globoff" | "-g" if inline.is_none() => glob = false,
            "--basic" | "--disable" | "-q" | "-sS" | "-Ss" | "--silent" | "-s" | "--show-error"
            | "-S"
                if inline.is_none() => {}
            url if !url.starts_with('-') && request.url.is_empty() => request.url = url.into(),
            _ if flag.starts_with('-')
                && flag.len() <= 48
                && flag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
            {
                return Err(format!("Unsupported cURL option: {flag}"));
            }
            _ => return Err("Unexpected cURL argument; use one URL or a URL glob".into()),
        }
    }
    if !forms.is_empty() && (has_data || get || head) || has_data && head && !get {
        return Err("Incompatible cURL body options".into());
    }
    if file_data && !binary_data && template(&request.body) {
        request.body = STANDARD.encode(request.body.as_bytes());
        binary_data = true;
    }
    if binary_data && get {
        return Err("Cannot move binary file bytes into the URL".into());
    }
    let mut upload_name = None;
    if let Some((name, data)) = upload {
        if has_data || !forms.is_empty() || get || head {
            return Err("Conflicting cURL upload options".into());
        }
        if !explicit_method {
            request.method = "PUT".into();
            explicit_method = true
        }
        if name != "-" {
            upload_name = Some(encoded(name.strip_prefix("./").unwrap_or(&name)));
        }
        request.body_mode = "binary".into();
        request.body = STANDARD.encode(data);
    }
    if !explicit_method {
        if head {
            request.method = "HEAD".into()
        } else if (has_data && !get) || !forms.is_empty() {
            request.method = "POST".into()
        }
    }
    if get && has_data {
        // With -G, curl replaces --url-query options with the accumulated data.
        query.clear();
        if request.body.len() > 1024 * 1024 {
            return Err("cURL GET query exceeds 1 MiB".into());
        }
        query.push(std::mem::take(&mut request.body));
        request.body_mode = "none".into();
        has_data = false;
    }
    let requires_standard_route = [
        "connect_timeout_ms",
        "retry",
        "retry_delay_ms",
        "max_response_bytes",
    ]
    .iter()
    .any(|key| network.contains_key(key));
    if requires_standard_route {
        let mut seen = std::collections::HashSet::new();
        let mut previous = None;
        for (name, _) in lines.iter().filter_map(|line| line.split_once(':')) {
            let name = name.trim().to_ascii_lowercase();
            if previous.as_ref() != Some(&name) && !seen.insert(name.clone()) {
                return Err("cURL timeouts, retries and response size limits cannot preserve interleaved duplicate headers. Group the duplicate rows or remove those options.".into());
            }
            previous = Some(name);
        }
    }
    if !requires_standard_route
        && explicit_no_location
        && explicit_http1
        && explicit_direct
        && connect_to.is_none()
        && resolves.is_empty()
        && network.get("proxy").is_none_or(|value| value == "off")
    {
        let mut exact = network.clone();
        exact.remove("no_proxy");
        exact.insert("proxy", "off".into());
        exact.insert("redirects", "off".into());
        exact.insert("header_order", "exact".into());
        let settings = exact
            .iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect::<String>();
        let url = url::Url::parse(&request.url).map_err(|_| "Invalid cURL URL")?;
        crate::http::validate_exact_settings(&settings, &url)?;
        network = exact;
    }
    let has_query = !query.is_empty();
    request.query = query.join("&");
    network.insert(
        "redirects",
        if follow {
            max_redirects.unwrap_or(50).to_string()
        } else {
            "off".into()
        },
    );
    if network
        .get("tls_min")
        .zip(network.get("tls_max"))
        .is_some_and(|(a, b)| a > b)
    {
        return Err("Incompatible TLS bounds".into());
    }
    let resolve_target = if let Some(rule) = connect_to {
        let scopes = connect_to_rule(&rule, &request.url)?;
        if network.get("proxy").is_some_and(|value| value != "off") {
            return Err("--connect-to requires a direct request without an explicit proxy".into());
        }
        let (_, target) = crate::http::connect_to_setting(&scopes)?;
        network.insert("connect_to", scopes);
        target
    } else {
        None
    };
    for (key, value) in network {
        request
            .imported_network
            .push_str(&format!("{key}={value}\n"));
    }
    let mut seen = std::collections::HashSet::new();
    for item in resolves {
        let mut parts = item.splitn(3, ':');
        let host = parts.next().unwrap_or_default();
        let port = parts
            .next()
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .ok_or("Invalid resolve port")?;
        let destination =
            url::Url::parse(&request.url).map_err(|_| "Resolve needs an absolute destination")?;
        let origin = crate::identity::Scope::from_url(&destination)
            .ok_or("Resolve needs an absolute destination")?;
        let expected = resolve_target.as_ref().unwrap_or(&origin);
        if !expected.host().eq_ignore_ascii_case(host)
            || expected.port() != port
            || !seen.insert(host.to_ascii_lowercase())
        {
            return Err(
                "Use one resolve rule matching the exact URL or connect-to target host and port"
                    .into(),
            );
        }
        let ips = parts
            .next()
            .ok_or("Missing resolve address")?
            .split(',')
            .map(|s| {
                s.strip_prefix('[')
                    .and_then(|v| v.strip_suffix(']'))
                    .unwrap_or(s)
                    .parse::<std::net::IpAddr>()
                    .map(|ip| ip.to_string())
                    .map_err(|_| "Invalid resolve address")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if ips.len() > 16 {
            return Err("Too many resolve addresses".into());
        }
        request
            .imported_network
            .push_str(&format!("resolve={host}={}\n", ips.join(",")))
    }
    if request.imported_network.len() > 32768 {
        return Err("Network options exceed 32 KiB".into());
    }
    let has = |name: &str| {
        lines.iter().any(|line| {
            line.split_once(':')
                .is_some_and(|(key, _)| key.eq_ignore_ascii_case(name))
        })
    };
    if has("authorization") {
        request.auth.clear()
    }
    if let Some(name) = cookie_file {
        if has("cookie") || !cookies.is_empty() {
            return Err("Use a cookie file or literal cookies separately".into());
        }
        let bytes = asset(&files, &name)?;
        if bytes.len() > 1024 * 1024 {
            return Err("Cookie file exceeds 1 MiB".into());
        }
        let url =
            url::Url::parse(&request.url).map_err(|_| "Cookie files require a concrete URL")?;
        request.file_cookies = crate::cookies::selected_cookies(
            std::str::from_utf8(bytes).map_err(|_| "Expected UTF-8 cookies")?,
            discard_session,
            &url,
        )?;
        if request.file_cookies.is_empty() {
            return Err("No matching cookies in the selected file".into());
        }
    }
    let add_cookie = !cookies.is_empty() && !has("cookie");
    let add_type = json && !has("content-type");
    let add_accept = json && !has("accept");
    let generated = generated_headers
        .into_iter()
        .filter_map(|(name, line)| (!has(name)).then_some(line))
        .collect::<Vec<_>>();
    lines.extend(generated);
    if add_cookie {
        lines.push(format!("Cookie: {}", cookies.join("; ")))
    }
    if add_type {
        lines.push("Content-Type: application/json".into())
    }
    if add_accept {
        lines.push("Accept: application/json".into())
    }
    set_multipart(&mut request, forms)?;
    check_url(&request.url)?;
    if binary_data {
        request.body_mode = "binary".into();
        if !lines.iter().any(|line| content_type(line).is_some()) {
            lines.push("Content-Type: application/x-www-form-urlencoded".into())
        }
    } else if has_data {
        match lines.iter().find_map(|line| content_type(line)) {
            Some(mime) if mime == "application/json" || mime.ends_with("+json") => {
                if serde_json::from_str::<Value>(&request.body).is_ok() {
                    request.body_mode = "json".into()
                }
            }
            Some(mime) if mime == "application/x-www-form-urlencoded" => {
                request.body_mode = "form".into()
            }
            None => request.body_mode = "form".into(),
            _ => {}
        }
    }
    request.headers = lines.join("\n");
    request.name = "Imported cURL request".into();
    if !glob || !request.url.contains(['[', '{']) {
        apply_url_options(&mut request, upload_name.as_deref(), has_query, path_as_is)?;
        return Ok(vec![request]);
    }
    let bytes = std::mem::size_of::<Request>()
        + request.id.len()
        + request.name.len()
        + MAX_URLS.ilog10() as usize
        + 2
        + request.folder.len()
        + request.collection.len()
        + request.method.len()
        + request.kind.len()
        + request.body_mode.len()
        + request.body.len()
        + request.auth.len()
        + request.query.len()
        + request.headers.len()
        + request.imported_network.len()
        + upload_name.as_ref().map_or(0, |name| name.len() + 1)
        + usize::from(has_query) * 2
        + request
            .file_cookies
            .iter()
            .map(|(name, value, _)| {
                std::mem::size_of::<(String, String, i64)>() + name.len() + value.len()
            })
            .sum::<usize>();
    let pattern = std::mem::take(&mut request.url);
    let urls = expand_urls(&pattern, bytes)?;
    if !request.file_cookies.is_empty() && urls.len() > 1 {
        return Err("Use a single URL with a cookie file".into());
    }
    urls.into_iter()
        .enumerate()
        .map(|(index, url)| {
            let mut item = request.clone();
            item.id = uuid::Uuid::new_v4().to_string();
            if url != pattern {
                item.name = format!("Imported cURL request {}", index + 1)
            }
            item.url = url;
            apply_url_options(&mut item, upload_name.as_deref(), has_query, path_as_is)?;
            Ok(item)
        })
        .collect()
}

fn apply_url_options(
    request: &mut Request,
    upload: Option<&str>,
    has_query: bool,
    path_as_is: bool,
) -> Result<(), String> {
    use crate::model::query_delimiter;
    if let Some(name) = upload {
        let end = query_delimiter(&request.url, &['#'])?.unwrap_or(request.url.len());
        let start = query_delimiter(&request.url[..end], &['?'])?.unwrap_or(end);
        let path = &request.url[..start];
        if start == end || start + 1 == end {
            let authority_only = path
                .split_once("://")
                .is_some_and(|(_, rest)| !rest.contains('/'));
            if path.ends_with('/') || authority_only {
                let slash = if authority_only { "/" } else { "" };
                request
                    .url
                    .replace_range(start..end, &format!("{slash}{name}"));
            }
        }
    }
    if path_as_is {
        check_path_as_is(request)?;
    }
    if !has_query {
        return Ok(());
    }
    let end = query_delimiter(&request.url, &['#'])?.unwrap_or(request.url.len());
    if let Some(hash) = query_delimiter(&request.query, &['#'])? {
        let fragment = request.query.split_off(hash);
        request.url.insert_str(end, &fragment);
    }
    let inline =
        query_delimiter(&request.url[..end], &['?'])?.map(|index| &request.url[index + 1..end]);
    // curl reuses the last separator, whereas Send always adds one to nonempty queries.
    if inline.is_some_and(|raw| raw.ends_with('&')) {
        request.url.insert_str(end, &request.query);
        request.query.clear();
    } else if request.query.is_empty() && inline.is_some_and(|raw| !raw.is_empty()) {
        request.url.insert(end, '&');
    } else {
        request.query = crate::model::editor_query(std::mem::take(&mut request.query));
    }
    Ok(())
}

fn check_path_as_is(request: &Request) -> Result<(), String> {
    let unavailable = "--path-as-is requires an HTTP(S) URL whose path can be sent unchanged";
    let (_, authority) = request.url.split_once("://").ok_or(unavailable)?;
    let authority_end = authority
        .find(['/', '\\', '?', '#'])
        .unwrap_or(authority.len());
    let path = &authority[authority_end..];
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let path = if path.is_empty() { "/" } else { path };
    if template(path) || template(&authority[..authority_end]) {
        return Err("--path-as-is cannot preserve a templated URL host or path".into());
    }
    let wire = crate::http::request_url(request).map_err(|_| unavailable)?;
    if path != wire.path() {
        return Err("--path-as-is would change the URL path during preparation. Remove dot segments or other path bytes that require normalization, or turn off --path-as-is.".into());
    }
    Ok(())
}

fn byte_ranges(value: &str) -> Result<String, String> {
    let invalid = "Expected cURL byte ranges such as 10-20,50- or -100";
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        value.parse::<u64>().map_err(|_| invalid)?;
        return Ok(format!("{value}-"));
    }
    let mut ranges = Vec::new();
    for range in value.split(',') {
        if ranges.len() == 128 {
            return Err("At most 128 byte ranges are supported".into());
        }
        let (start, end) = range.trim().split_once('-').ok_or(invalid)?;
        let offset = |text: &str| {
            if text.is_empty() {
                Ok(None)
            } else if text.bytes().all(|byte| byte.is_ascii_digit()) {
                text.parse::<u64>().map(Some).map_err(|_| invalid)
            } else {
                Err(invalid)
            }
        };
        match (offset(start)?, offset(end)?) {
            (Some(a), Some(b)) if a > b => return Err(invalid.into()),
            (None, None | Some(0)) => return Err(invalid.into()),
            _ => ranges.push(range),
        }
    }
    Ok(ranges.join(","))
}

fn connect_to_rule(rule: &str, destination: &str) -> Result<String, String> {
    use crate::identity::Scope;
    let invalid = "Use --connect-to HOST:PORT:TARGET:PORT matching one concrete URL; bracket IPv6";
    let split_host = |text: &str| {
        if text.starts_with('[') {
            text.find("]:").map(|index| index + 1)
        } else {
            text.find(':')
        }
    };
    let host_end = split_host(rule).ok_or(invalid)?;
    let source_end = rule[host_end + 1..].find(':').ok_or(invalid)? + host_end + 1;
    let (source, target) = (&rule[..source_end], &rule[source_end + 1..]);
    let source = Scope::parse(source).map_err(|_| invalid)?;
    let target_end = split_host(target).ok_or(invalid)?;
    let (host, port) = (&target[..target_end], &target[target_end + 1..]);
    let host = if host.is_empty() { source.host() } else { host };
    let port = if port.is_empty() {
        source.port().to_string()
    } else {
        port.to_owned()
    };
    let target = Scope::parse(&format!("{host}:{port}")).map_err(|_| invalid)?;
    let url = url::Url::parse(destination).map_err(|_| invalid)?;
    if Scope::from_url(&url).as_ref() != Some(&source) {
        return Err(invalid.into());
    }
    Ok(format!("{source}={target}"))
}

fn check_expansion(count: usize, url_bytes: usize, request_bytes: usize) -> Result<(), String> {
    if count == 0 || count > MAX_URLS {
        return Err("Expand between 1 and 10,000 cURL URLs".into());
    }
    if count
        .saturating_mul(request_bytes)
        .saturating_add(url_bytes)
        > EXPANDED_BYTES
    {
        return Err("Expanded requests exceed 32 MiB".into());
    }
    Ok(())
}

fn append_urls(urls: &mut [String], suffix: &str, request_bytes: usize) -> Result<(), String> {
    if suffix.is_empty() {
        return Ok(());
    }
    let bytes = urls.iter().map(|url| url.len() + suffix.len()).sum();
    check_expansion(urls.len(), bytes, request_bytes)?;
    for url in urls {
        url.push_str(suffix);
    }
    Ok(())
}

fn expand_urls(mut rest: &str, request_bytes: usize) -> Result<Vec<String>, String> {
    if rest.len() > 64 * 1024 {
        return Err("Glob URL exceeds 64 KiB".into());
    }
    let mut urls = vec![String::new()];
    let mut groups = 0;
    while let Some(start) = rest.find(['{', '[', '\\', ']', '}']) {
        let (literal, token) = rest.split_at(start);
        append_urls(&mut urls, literal, request_bytes)?;
        if let Some(inner) = token.strip_prefix("{{") {
            rest = crate::templates::split_template(inner)?.1;
            append_urls(&mut urls, &token[..token.len() - rest.len()], request_bytes)?;
            continue;
        }
        if token.starts_with('\\') {
            token
                .as_bytes()
                .get(1)
                .filter(|b| b"{}[]\\".contains(b))
                .ok_or("Invalid URL escape")?;
            append_urls(&mut urls, &token[1..2], request_bytes)?;
            rest = &token[2..];
            continue;
        }
        let end = match token.as_bytes()[0] {
            b'{' => '}',
            b'[' => ']',
            _ => return Err("Unexpected closing URL delimiter".into()),
        };
        let (expression, tail) = token[1..].split_once(end).ok_or("Unclosed URL glob")?;
        rest = tail;
        if end == ']' && expression.parse::<std::net::Ipv6Addr>().is_ok() {
            append_urls(&mut urls, &token[..expression.len() + 2], request_bytes)?;
            continue;
        }
        groups += 1;
        if groups > 32 || expression.contains(['[', ']', '{', '}']) {
            return Err("Unsupported nested or excessive URL globs".into());
        }
        let choices = if end == '}' {
            expression
                .split(',')
                .take(MAX_URLS / urls.len() + 1)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        } else {
            let (range, step) = expression.split_once(':').unwrap_or((expression, "1"));
            let step = step
                .parse::<usize>()
                .ok()
                .filter(|s| *s > 0)
                .ok_or("Invalid URL range step")?;
            let (first, last) = range
                .split_once('-')
                .ok_or("Invalid URL range. Use --globoff for literal brackets.")?;
            let letter = |s: &str| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic();
            if letter(first) && letter(last) {
                let (a, b) = (first.as_bytes()[0], last.as_bytes()[0]);
                if a.is_ascii_lowercase() != b.is_ascii_lowercase() {
                    return Err("Mismatched URL range case".into());
                }
                (a..=b)
                    .step_by(step)
                    .map(|b| char::from(b).to_string())
                    .collect()
            } else {
                let number = |s: &str| s.parse::<u32>().map_err(|_| "Invalid numeric URL range");
                let width = if first.starts_with('0') {
                    first.len()
                } else {
                    0
                };
                if width > 10 {
                    return Err("URL number is too wide".into());
                }
                (number(first)?..=number(last)?)
                    .step_by(step)
                    .take(MAX_URLS / urls.len() + 1)
                    .map(|n| format!("{n:0width$}"))
                    .collect()
            }
        };
        let count = urls.len() * choices.len();
        check_expansion(count, 0, request_bytes)?;
        let url_bytes = urls.iter().map(String::len).sum::<usize>() * choices.len()
            + choices.iter().map(String::len).sum::<usize>() * urls.len();
        check_expansion(count, url_bytes, request_bytes)?;
        let mut expanded = Vec::with_capacity(count);
        for base in urls {
            expanded.extend(choices.iter().map(|choice| {
                let mut url = String::with_capacity(base.len() + choice.len());
                url.push_str(&base);
                url.push_str(choice);
                url
            }));
        }
        urls = expanded;
    }
    append_urls(&mut urls, rest, request_bytes)?;
    for url in &urls {
        check_url(url)?;
    }
    Ok(urls)
}

fn encoded_data(input: &str, files: &Assets) -> Result<String, String> {
    if let Some((name, value)) = input.split_once('=') {
        let data = encoded(value).replace("%20", "+");
        return Ok(if name.is_empty() {
            data
        } else {
            format!("{name}={data}")
        });
    }
    if let Some((name, filename)) = input.split_once('@') {
        use std::fmt::Write as _;
        let data = asset(files, filename)?;
        let mut out = String::new();
        if !name.is_empty() {
            out.push_str(name);
            out.push('=');
        }
        for &byte in data {
            match byte {
                b' ' => out.push('+'),
                byte if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                    out.push(char::from(byte));
                }
                byte => write!(out, "%{byte:02X}").expect("writing to a String produces no error"),
            }
            if out.len() > 20 * 1024 * 1024 {
                return Err("URL-encoded file data exceeds 20 MiB".into());
            }
        }
        return Ok(out);
    }
    Ok(encoded(input).replace("%20", "+"))
}

fn expand_ansi(text: &str) -> Result<String, String> {
    let mut chars = text.chars().peekable();
    let mut quote = None;
    let mut output = String::new();
    while let Some(ch) = chars.next() {
        if quote.is_none() && ch == '$' && chars.peek() == Some(&'\'') {
            chars.next();
            let mut bytes = Vec::new();
            loop {
                match chars.next().ok_or("Unterminated ANSI-C quote")? {
                    '\'' => break,
                    '\\' => {
                        let escaped = chars.next().ok_or("Incomplete ANSI-C escape")?;
                        let byte = match escaped {
                            'n' => 10,
                            'r' => 13,
                            't' => 9,
                            'a' => 7,
                            'b' => 8,
                            'f' => 12,
                            'v' => 11,
                            'e' | 'E' => 27,
                            '\\' | '\'' | '"' | '?' => escaped as u8,
                            'x' | '0'..='7' | 'u' | 'U' => {
                                let (radix, count, mut value) = match escaped {
                                    'x' => (16, 2, None),
                                    'u' => (16, 4, None),
                                    'U' => (16, 8, None),
                                    _ => (8, 2, escaped.to_digit(8)),
                                };
                                for _ in 0..count {
                                    let Some(n) = chars.peek().and_then(|c| c.to_digit(radix))
                                    else {
                                        break;
                                    };
                                    chars.next();
                                    value = Some(value.unwrap_or(0) * radix + n);
                                }
                                let n = value.ok_or("Missing ANSI-C escape digits")?;
                                if matches!(escaped, 'u' | 'U') {
                                    let ch = char::from_u32(n).ok_or("Invalid Unicode escape")?;
                                    bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                                    continue;
                                }
                                u8::try_from(n).map_err(|_| "Escape exceeds one byte")?
                            }
                            _ => return Err("Unsupported ANSI-C escape".into()),
                        };
                        bytes.push(byte)
                    }
                    c => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
                }
            }
            let decoded =
                String::from_utf8(bytes).map_err(|_| "Expected UTF-8 in ANSI-C argument")?;
            if decoded.contains('\0') {
                return Err("cURL arguments cannot contain NUL".into());
            }
            output.push('\'');
            output.push_str(&decoded.replace('\'', "'\\''"));
            output.push('\'');
            continue;
        }
        output.push(ch);
        if ch == '\\' && quote != Some('\'') {
            if let Some(next) = chars.next() {
                output.push(next)
            }
        } else if quote == Some(ch) {
            quote = None
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch)
        }
    }
    Ok(output)
}

fn form_value(input: &str) -> Result<(String, Option<&str>), String> {
    let Some(quoted) = input.strip_prefix('"') else {
        return Ok(match input.split_once(';') {
            Some((v, next)) => (v.to_owned(), Some(next)),
            None => (input.to_owned(), None),
        });
    };
    let mut value = String::new();
    let mut chars = quoted.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if matches!(chars.clone().next(), Some('"' | '\\')) => {
                value.push(chars.next().unwrap())
            }
            '"' => {
                let rest = chars.as_str();
                let rest = rest.trim_start();
                return Ok((
                    value,
                    if rest.is_empty() {
                        None
                    } else {
                        Some(
                            rest.strip_prefix(';')
                                .ok_or("Unexpected text after multipart quote")?,
                        )
                    },
                ));
            }
            _ => value.push(ch),
        }
    }
    Err("Unclosed multipart quote".into())
}

fn form_part(input: &str, literal: bool, files: &Assets) -> Result<Value, String> {
    let (name, value) = input.split_once('=').ok_or("Expected form name=value")?;
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Invalid form name".into());
    }
    if literal {
        return Ok(serde_json::json!({"name":name,"value":value}));
    }
    let file = value.starts_with(['@', '<']);
    let (raw, mut next) = form_value(if file { &value[1..] } else { value })?;
    let source = file.then_some(raw.as_str());
    let mut part = if let Some(source) = source {
        serde_json::json!({"name":name,"value":STANDARD.encode(asset(files,source)?),"base64":true})
    } else {
        serde_json::json!({"name":name,"value":raw})
    };
    let mut headers = Vec::new();
    while let Some(field) = next {
        let (key, val) = field
            .trim()
            .split_once('=')
            .ok_or("Unsupported multipart attribute. Use --form-string for literal text.")?;
        let (decoded, rest) = form_value(val)?;
        next = rest;
        let val = decoded.as_str();
        if val.chars().any(char::is_control) {
            return Err("Invalid part attribute".into());
        }
        let key = match key {
            "type" => "mime",
            "filename" => "filename",
            "encoder"
                if matches!(
                    val,
                    "base64" | "quoted-printable" | "7bit" | "8bit" | "binary"
                ) =>
            {
                "encoder"
            }
            "headers" => {
                headers.push(header(val)?.to_owned());
                continue;
            }
            _ => return Err("Unknown multipart attribute".into()),
        };
        if !part[key].is_null() {
            return Err("Duplicate part attribute".into());
        }
        part[key] = val.into()
    }
    if !headers.is_empty() {
        part["headers"] = headers.join("\n").into()
    }
    if value.starts_with('@')
        && let Some(source) = source
        && part.get("filename").is_none()
        && source != "-"
    {
        if template(source) {
            return Err("Use a literal multipart filename without template expressions".into());
        }
        part["filename"] = source.strip_prefix("./").unwrap_or(source).into();
    }
    Ok(part)
}
