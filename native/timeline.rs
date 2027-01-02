use std::{
    cell::RefCell,
    fmt::{Display, Write},
    sync::{Arc, Mutex},
    time::Instant,
};

thread_local! {
    static CURRENT: RefCell<Option<Timeline>> = const { RefCell::new(None) };
}

#[derive(Clone)]
pub(crate) struct Timeline {
    pub received: Arc<std::sync::atomic::AtomicUsize>,
    state: Arc<Mutex<State>>,
    pub enabled: bool,
}

struct State {
    start: Instant,
    transport_started: bool,
    finished: Option<Instant>,
    events: Vec<(Instant, String)>,
}

impl Timeline {
    pub fn new(start: Instant) -> Self {
        Self {
            received: Default::default(),
            state: Arc::new(Mutex::new(State {
                start,
                transport_started: false,
                finished: None,
                events: Vec::new(),
            })),
            enabled: true,
        }
    }

    pub fn active() -> Option<Self> {
        CURRENT.with(|slot| slot.borrow().clone())
    }

    pub fn current(start: Instant) -> Self {
        let trace = Self::active().unwrap_or_else(|| Self::new(start));
        let mut state = trace.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.transport_started {
            state.start = start;
            state.transport_started = true;
        }
        drop(state);
        trace
    }

    pub fn capture<T>(&self, operation: impl FnOnce() -> T) -> T {
        struct Restore(Option<Timeline>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.with(|slot| slot.replace(self.0.take()));
            }
        }

        // The worker runs synchronously on one thread. Connector callbacks carry a clone.
        let restore = Restore(CURRENT.with(|slot| slot.replace(Some(self.clone()))));
        let outer = restore
            .0
            .as_ref()
            .is_none_or(|trace| !Arc::ptr_eq(&self.state, &trace.state));
        if outer {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.transport_started {
                state.start = Instant::now();
            }
        }
        let result = operation();
        if outer {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finished
                .get_or_insert_with(Instant::now);
        }
        result
    }

    pub fn mark(&self, event: impl Display) {
        if self.enabled {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.finished.is_none() && state.events.len() < 512 {
                state.events.push((Instant::now(), event.to_string()));
            }
        }
    }

    pub fn request(&self, wire: &reqwest::Request) {
        if !self.enabled {
            return;
        }
        let method = match wire.method().as_str() {
            m @ ("GET" | "QUERY" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
            | "TRACE" | "CONNECT") => m,
            _ => "Custom method",
        };
        let protocol = if wire.url().scheme() == "https" {
            "HTTPS"
        } else {
            "HTTP"
        };
        self.mark(format_args!(
            "> {method} · {protocol} · {}",
            header_count(wire.headers().len())
        ));
        if let Some(bytes) = wire.body().and_then(reqwest::Body::as_bytes) {
            self.mark(format_args!("> Body · {} bytes", bytes.len()));
        }
        for name in ["authorization", "proxy-authorization", "cookie"] {
            if wire.headers().contains_key(name) {
                self.mark(format_args!("> {name}: [redacted]"));
            }
        }
    }

    pub fn finish(&self, bytes: usize) -> (String, u64) {
        self.end(format_args!("Complete · {bytes} bytes"))
    }

    pub fn end(&self, result: impl Display) -> (String, u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let finished = *state.finished.get_or_insert_with(Instant::now);
        let total = finished.saturating_duration_since(state.start);
        let elapsed_ms = total.as_millis() as u64;
        if !self.enabled {
            return (String::new(), elapsed_ms);
        }
        let mut trace = String::new();
        let mut previous = state.start;
        for (time, event) in &state.events {
            let step = time.saturating_duration_since(previous);
            append(&mut trace, event, step.as_micros() as f64 / 1000.);
            previous = *time;
        }
        if !trace.is_empty() {
            trace.push('\n');
        }
        let _ = write!(trace, "* {result}");
        if !total.is_zero() {
            duration(&mut trace, total.as_micros() as f64 / 1000.);
        }
        (trace, elapsed_ms)
    }
}

fn append(trace: &mut String, event: &str, ms: f64) {
    if !trace.is_empty() {
        trace.push('\n');
    }
    if !event.starts_with(['*', '>', '<']) {
        trace.push_str("* ");
    }
    trace.push_str(event);
    duration(trace, ms);
}

fn duration(trace: &mut String, ms: f64) {
    if ms >= 0.0005 {
        let _ = write!(trace, " · {ms:.3} ms");
    }
}

pub(crate) fn display(saved: &str) -> String {
    let mut trace = String::new();
    let lines = saved.lines().map(str::trim);
    let table = lines.clone().any(table_header);
    for line in lines.filter(|line| !line.is_empty()) {
        let (event, ms) = if table {
            let Some(row) = table_row(line) else {
                continue;
            };
            row
        } else if let Some((event, time)) = line.rsplit_once(" · ")
            && let Some(ms) = milliseconds(time.trim_start_matches("total "))
        {
            (event, ms)
        } else {
            (line, 0.)
        };
        if matches!(
            event,
            "* Start" | "* Dispatch request" | "* Opening connection" | "* Connection ready"
        ) {
            continue;
        }
        append(&mut trace, event, ms);
    }
    trace
}

fn table_header(line: &str) -> bool {
    line.split_whitespace().eq(["At", "ms", "+Step", "Event"])
}

fn table_row(line: &str) -> Option<(&str, f64)> {
    let (elapsed, line) = line.split_once(char::is_whitespace)?;
    let (step, event) = line.trim_start().split_once(char::is_whitespace)?;
    let elapsed = elapsed.parse::<f64>().ok()?;
    let step = step.strip_prefix('+')?.parse::<f64>().ok()?;
    let event = event.trim_start();
    let terminal = [
        "* Complete",
        "* Request failed",
        "* Request cancelled",
        "* Request timed out",
    ]
    .iter()
    .any(|prefix| event.starts_with(prefix));
    Some((event, if terminal { elapsed } else { step }))
}

fn milliseconds(value: &str) -> Option<f64> {
    value.strip_suffix("ms")?.trim().parse().ok()
}

pub(crate) fn header_count(count: usize) -> String {
    format!("{count} header{}", if count == 1 { "" } else { "s" })
}
