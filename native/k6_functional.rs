use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    net::{TcpListener, TcpStream},
    process::Child,
    sync::mpsc,
};

#[derive(Deserialize)]
struct ResultFrame {
    passed: bool,
    response: Option<Response>,
}

pub(crate) struct Functional {
    child: Child,
    _directory: tempfile::TempDir,
    listener: TcpListener,
    path: String,
    frames: mpsc::Receiver<ResultFrame>,
    reader: Option<thread::JoinHandle<()>>,
    expected: Option<u16>,
}

impl Functional {
    pub fn new(expected: Option<u16>) -> Result<Self, String> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|_| "Cannot start Functional transport")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "Cannot configure Functional transport")?;
        let address = listener
            .local_addr()
            .map_err(|_| "Cannot locate Functional transport")?;
        let path = uuid::Uuid::new_v4().to_string();
        let script = format!(
            "const control = 'http://{address}/{path}';\n{}",
            include_str!("k6_functional.js")
        );
        let (child, directory) = start(true)?;
        let (tx, frames) = mpsc::sync_channel(1);
        let mut driver = Self {
            child,
            _directory: directory,
            listener,
            path,
            frames,
            reader: None,
            expected,
        };
        let stdout = driver.child.stdout.take().expect("piped k6 results");
        driver.reader = Some(
            thread::Builder::new()
                .spawn(move || {
                    let mut output = BufReader::new(stdout);
                    let mut line = Vec::new();
                    loop {
                        line.clear();
                        let read = output
                            .by_ref()
                            .take(32 * 1024 * 1024)
                            .read_until(b'\n', &mut line);
                        if read.is_err() || line.last() != Some(&b'\n') {
                            break;
                        }
                        let Some(payload) = line.strip_prefix(b"INSOMNIUM_STEP ") else {
                            continue;
                        };
                        let Ok(frame) = serde_json::from_slice(payload) else {
                            break;
                        };
                        if tx.try_send(frame).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|_| "Cannot start k6 result reader")?,
        );
        driver
            .child
            .stdin
            .take()
            .expect("piped k6 input")
            .write_all(script.as_bytes())
            .map_err(|_| "Cannot initialize k6 Functional runner")?;
        Ok(driver)
    }

    fn next(&mut self, cancel: &AtomicBool) -> Result<TcpStream, String> {
        let started = Instant::now();
        while !cancel.load(Ordering::Relaxed) && started.elapsed() < Duration::from_secs(10) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .map_err(|_| "Cannot configure local k6 connection")?;
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .map_err(|_| "Cannot set local k6 timeout")?;
                    stream
                        .set_write_timeout(Some(Duration::from_secs(5)))
                        .map_err(|_| "Cannot set local k6 timeout")?;
                    let mut lines = BufReader::new(&stream).take(8192).lines();
                    if lines.next().is_some_and(|r| {
                        r.is_ok_and(|s| s == format!("POST /{} HTTP/1.1", self.path))
                    }) && lines.any(|r| r.is_ok_and(|s| s.is_empty()))
                    {
                        return Ok(stream);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if self
                        .child
                        .try_wait()
                        .map_err(|_| "Cannot monitor k6")?
                        .is_some()
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(1))
                }
                Err(_) => break,
            }
        }
        Err("Functional runner stopped before requesting the next step".into())
    }

    pub fn send(
        &mut self,
        request: &Request,
        private: bool,
        settings: &str,
        signing: &str,
        cancel: &AtomicBool,
    ) -> Result<(Response, bool), String> {
        // Resolve templates after the previous result. Only public requests can cross the local control connection.
        let direct = !private
            && request.auth.trim().is_empty()
            && request.file_cookies.is_empty()
            && signing.trim().is_empty()
            && settings.trim().is_empty()
            && request.imported_network.trim().is_empty()
            && request.body.len() <= MAX_SCRIPT_BYTES;
        let mut step = if direct {
            prepare(request.clone(), 0, "Functional").ok()
        } else {
            None
        };
        for hop in 0..=10 {
            let mut stream = self.next(cancel)?;
            let native = step.is_none().then(|| {
                http::send_with_client(request, cancel, settings, http::SendMode::Suite, signing)
            });
            let status = native
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .and_then(|r| r.status.split_whitespace().next()?.parse::<u16>().ok())
                .unwrap_or_default();
            let body = serde_json::to_vec(
                &serde_json::json!({"request":step,"native":status,"expected":self.expected}),
            )
            .map_err(|_| "Invalid Functional command")?;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .and_then(|_| stream.write_all(&body))
            .map_err(|_| "Unable to dispatch k6 step")?;
            drop(stream);
            let started = Instant::now();
            let frame = loop {
                if started.elapsed() > Duration::from_secs(40) {
                    let _ = self.child.kill();
                    return Err("k6 Functional result timed out".into());
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err("Run cancelled".into());
                }
                match self.frames.recv_timeout(Duration::from_millis(20)) {
                    Ok(frame) => break frame,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => return Err("k6 closed before sending a result".into()),
                }
            };
            if let Some(response) = native {
                return response.map(|r| (r, frame.passed));
            }
            let mut response = frame
                .response
                .ok_or("k6 could not read the HTTP response")?;
            let current = step.as_mut().unwrap();
            let code = response
                .status
                .split_whitespace()
                .next()
                .unwrap_or_default();
            if matches!(code, "301" | "302" | "303" | "307" | "308")
                && let Some(location) = response
                    .headers
                    .lines()
                    .filter_map(|s| s.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                && let Ok(origin) = url::Url::parse(&current.url)
                && let Ok(next) = origin.join(location.1.trim())
                && origin.origin() == next.origin()
                && next.username().is_empty()
                && next.password().is_none()
            {
                if hop == 10 {
                    return Err("Too many redirects".into());
                }
                current.url = next.into();
                if matches!(code, "301" | "302" | "303") && current.method != "HEAD" {
                    current.method = "GET".into();
                    current.body = None;
                    current.headers.remove("content-type");
                }
                continue;
            }
            let bytes = STANDARD
                .decode(&response.body)
                .map_err(|_| "Invalid response bytes from k6")?;
            (response.body, response.binary) = http::response_body(bytes);
            return Ok((response, frame.passed));
        }
        Err("Too many redirects".into())
    }
}

impl Drop for Functional {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
