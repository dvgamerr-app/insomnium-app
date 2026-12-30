use super::*;
use std::net::{TcpListener, TcpStream};

pub(super) fn needed(
    r: &Request,
    network: &http::Network,
    signing: &HashMap<String, String>,
) -> Result<bool, String> {
    Ok(matches!(http::editor_mode(r), "multipart" | "binary")
        || !r.file_cookies.is_empty()
        || !r.imported_network.trim().is_empty()
        || signing.get(&r.id).is_some_and(|v| !v.trim().is_empty())
        || network
            .settings(&r.id)?
            .lines()
            .any(|line| !line.trim().is_empty() && !line.trim().starts_with('#')))
}

#[derive(Clone, Copy)]
pub(super) struct Context<'a> {
    pub data: &'a Workspace,
    pub inputs: &'a Inputs,
    pub csv: Option<&'a Csv>,
    pub expected: Option<u16>,
}

struct Route {
    chain: Option<(usize, usize, usize)>,
    request: Request,
    settings: String,
    signing: String,
    remaining: AtomicUsize,
    test: bool,
}

#[derive(Default)]
pub(super) struct Routes {
    listener: Option<TcpListener>,
    chains: std::sync::Mutex<HashMap<usize, (usize, usize, runner::chain::Chain)>>,
    routes: HashMap<String, Route>,
    bytes: usize,
    replies: std::sync::Mutex<HashMap<String, Response>>,
}

impl Routes {
    pub(super) fn add(
        &mut self,
        mut request: Request,
        network: &http::Network,
        signing: &HashMap<String, String>,
        count: usize,
        test: bool,
        chain: Option<(usize, usize, usize)>,
    ) -> Result<String, String> {
        http::request_url(&request)?;
        request.test_script.clear();
        let signing = signing.get(&request.id).cloned().unwrap_or_default();
        let mut settings = network
            .settings(&request.id)?
            .lines()
            .filter(|s| {
                !s.split_once('=')
                    .is_some_and(|(k, _)| k.trim() == "redirects")
            })
            .collect::<Vec<_>>()
            .join("\n");
        settings.push_str("\nredirects=0");
        self.bytes += request.body.len()
            + request.url.len()
            + request.headers.len()
            + request.auth.len()
            + request.query.len()
            + signing.len()
            + settings.len();
        if self.bytes > 64 * 1024 * 1024 || self.routes.len() >= 10000 {
            return Err("Reduce the number of attachment or signed rows in this run.".into());
        }
        if self.listener.is_none() {
            let socket = TcpListener::bind("127.0.0.1:0")
                .map_err(|_| "Cannot start local request transport")?;
            socket
                .set_nonblocking(true)
                .map_err(|_| "Cannot configure local request transport")?;
            self.listener = Some(socket);
        }
        let address = self
            .listener
            .as_ref()
            .unwrap()
            .local_addr()
            .map_err(|_| "Cannot locate request transport")?;
        // k6 receives an opaque, use-limited route. No caller supplies a destination, credentials or file path.
        let key = uuid::Uuid::new_v4().to_string();
        let url = format!("http://{address}/{key}");
        self.routes.insert(
            key,
            Route {
                chain,
                request,
                settings,
                signing,
                remaining: AtomicUsize::new(count),
                test,
            },
        );
        Ok(url)
    }

    pub(super) fn take(&self, id: &str) -> Result<Response, String> {
        self.replies
            .lock()
            .map_err(|_| "Response queue unavailable")?
            .remove(id)
            .ok_or_else(|| "Missing native response".into())
    }

    pub(super) fn with_server(
        &self,
        vus: usize,
        cancel: &AtomicBool,
        context: Context<'_>,
        run: impl FnOnce() -> Result<Response, String>,
    ) -> Result<Response, String> {
        let Some(socket) = &self.listener else {
            return run();
        };
        let stop = AtomicBool::new(false);
        let failed = AtomicBool::new(false);
        let accepting = std::sync::Mutex::new(());
        thread::scope(|scope| {
            let serve = || {
                while !stop.load(Ordering::Acquire) && !cancel.load(Ordering::Relaxed) {
                    let Ok(guard) = accepting.lock() else { break };
                    match socket.accept() {
                        Ok((stream, _)) => {
                            drop(guard);
                            if self.serve(stream, cancel, &stop, context, vus).is_err() {
                                failed.store(true, Ordering::Relaxed);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1))
                        }
                        Err(_) => {
                            failed.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            };
            for _ in 0..vus {
                if thread::Builder::new().spawn_scoped(scope, serve).is_err() {
                    stop.store(true, Ordering::Release);
                    return Err("Could not start request workers".into());
                }
            }
            let result = run();
            stop.store(true, Ordering::Release);
            result
        })
        .and_then(|mut report| {
            if failed.load(Ordering::Relaxed) {
                return Err(
                    "Request failed. Check output mappings, signing, files and network settings."
                        .into(),
                );
            }
            report
                .body
                .push_str("Native transport · timings include local dispatch and signing\n");
            Ok(report)
        })
    }

    fn serve(
        &self,
        mut stream: TcpStream,
        cancel: &AtomicBool,
        stop: &AtomicBool,
        context: Context<'_>,
        vus: usize,
    ) -> std::io::Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut lines = BufReader::new(&stream).take(8192).lines();
        let Some(Ok(first)) = lines.next() else {
            return Ok(());
        };
        let Some(route) = first
            .strip_prefix("POST /")
            .and_then(|s| s.strip_suffix(" HTTP/1.1"))
            .and_then(|k| self.routes.get(k))
        else {
            return Ok(());
        };
        let mut user = None;
        loop {
            let Some(line) = lines.next() else {
                return Ok(());
            };
            let line = line?;
            if line.is_empty() {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("X-Runner-User")
            {
                user = value
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=vus).contains(n));
            }
        }
        if route.chain.is_some() && user.is_none() {
            return Ok(());
        }
        if route
            .remaining
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_err()
        {
            return Ok(());
        }
        let mut state = None;
        let rendered;
        let request = if let Some((index, row, position)) = route.chain {
            let user = user.ok_or_else(|| std::io::Error::other("Missing k6 user"))?;
            let previous = self.chains.lock().unwrap().remove(&user);
            let chain = match (position, previous) {
                (0, _) => runner::chain::Chain::default(),
                (_, Some((next, prior_row, values))) if next == position && prior_row == row => {
                    values
                }
                _ => return Err(std::io::Error::other("Missing previous chain step")),
            };
            let data = context.csv.map(|csv| csv.values(row)).unwrap_or_default();
            rendered = chain
                .render(
                    context.data,
                    &context.data.requests[index],
                    context.inputs,
                    &data,
                )
                .map_err(std::io::Error::other)?
                .0;
            if http::request_url(&rendered)
                .map_err(std::io::Error::other)?
                .origin()
                != http::request_url(&route.request)
                    .map_err(std::io::Error::other)?
                    .origin()
            {
                return Err(std::io::Error::other("Chain cannot change origin"));
            }
            state = Some((user, position + 1, row, chain));
            &rendered
        } else {
            &route.request
        };
        let mut response = http::send_with_client(
            request,
            cancel,
            &route.settings,
            http::SendMode::Suite,
            &route.signing,
        )
        .map_err(|_| std::io::Error::other("Native request failed"))?;
        let status = response
            .status
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|s| (200..600).contains(s))
            .ok_or_else(|| std::io::Error::other("Invalid HTTP status"))?;
        if let Some((user, next, row, mut chain)) = state {
            if !request.outputs.trim().is_empty() {
                if !context
                    .expected
                    .map_or((200..300).contains(&status), |code| code == status)
                {
                    return Err(std::io::Error::other("Output source failed"));
                }
                chain
                    .capture(&request.outputs, &response)
                    .map_err(std::io::Error::other)?;
            }
            self.chains.lock().unwrap().insert(user, (next, row, chain));
        }
        // Only return a single-use ID to k6. Response data, including 204 headers, stays in Rust.
        let mut header = String::new();
        if route.test {
            response.sent = String::new();
            response.network = String::new();
            if response.body.len() + response.headers.len() > 512 * 1024 {
                response = Response::default();
            }
            let id = uuid::Uuid::new_v4().to_string();
            loop {
                if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let mut pending = self
                    .replies
                    .lock()
                    .map_err(|_| std::io::Error::other("Response queue unavailable"))?;
                if pending.len() < 32 {
                    header = format!("X-Insomnium-Id: {id}\r\n");
                    pending.insert(id, response);
                    break;
                }
                drop(pending);
                thread::sleep(Duration::from_millis(2));
            }
        }
        write!(
            stream,
            "HTTP/1.1 {status} Result\r\n{header}Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }
}
