use super::*;
use std::{
    collections::HashMap,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(super) const LOAD_PROFILES: [(&str, usize, usize); 3] = [
    ("Try once", 1, 1),
    ("Concurrent", 10, 1),
    ("Repeated load", 25, 25),
];

#[derive(Default)]
pub(super) struct RunUi {
    pub perf: bool,
    pub vus: usize,
    pub custom_load: bool,
    other_rounds: usize,
    selection_key: String,
    pub items: Option<Vec<(String, bool)>>,
    pub last: Option<RunSpec>,
    pub replay: Option<RunSpec>,
    pub tracking: runner::Tracking,
    pub expanded: Option<usize>,
    pub detail: usize,
    pub page: usize,
    pub recent: bool,
    pub archive: Option<ArchivedRun>,
    pub error: Option<String>,
}

pub(super) struct ArchivedRun {
    pub title: String,
    pub recorded: String,
    pub from_recent: bool,
    pub perf: bool,
}

#[derive(Clone)]
pub(super) struct RunSpec {
    pub settings: String,
    pub csv: Option<Arc<runner::Csv>>,
    pub only: Option<runner::Retry>,
    pub unfinished_before_retry: usize,
    source: Option<u64>,
    pub perf: bool,
    pub vus: usize,
    pub action: &'static str,
    pub title: String,
    pub width: usize,
    pub total: usize,
    pub names: Vec<String>,
    request_ids: Vec<String>,
    pub retry_edited: bool,
    pub started: Instant,
    pub started_label: String,
    pub completed: Arc<AtomicUsize>,
}

pub(super) fn run_plan<'a>(
    data: &Workspace,
    settings: &'a str,
    csv: Option<&runner::Csv>,
    perf: bool,
    vus: usize,
) -> Result<runner::Plan<'a>, String> {
    let plan = if perf {
        k6::plan(data, settings, csv, vus)
    } else {
        runner::plan(data, settings, csv)
    }?;
    if plan.requests.is_empty() {
        return Err("Select at least one HTTP or GraphQL request to run.".into());
    }
    Ok(plan)
}

impl RunUi {
    pub fn open_archive(&mut self, entry: &model::History) {
        self.archive = Some(ArchivedRun {
            title: entry.request.name.clone(),
            recorded: entry.recorded_label(),
            from_recent: self.recent,
            perf: entry.request.name.ends_with(" · Performance")
                || entry.response.body.starts_with("Grafana k6 · "),
        });
        self.last = None;
        self.replay = None;
        self.recent = false;
        self.tracking = Default::default();
        self.expanded = None;
        self.page = 0;
    }
}

fn selection_key(raw: &str) -> String {
    raw.lines()
        .filter(|s| {
            !s.split_once('=')
                .is_some_and(|(k, _)| matches!(k.trim(), "iterations" | "status"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Client {
    pub(super) fn runner_items(&self, raw: &str) -> Vec<(usize, bool)> {
        if let Some(items) = &self.run_ui.items
            && self.run_ui.selection_key == selection_key(raw)
        {
            let indices: HashMap<_, _> = self
                .data
                .requests
                .iter()
                .enumerate()
                .map(|(i, r)| (r.id.as_str(), i))
                .collect();
            return items
                .iter()
                .filter_map(|(id, on)| indices.get(id.as_str()).map(|&i| (i, *on)))
                .collect();
        }
        runner::selection(&self.data, raw)
            .map(|plan| plan.requests.into_iter().map(|i| (i, true)).collect())
            .unwrap_or_default()
    }

    fn set_items(&mut self, raw: &str, items: Vec<(usize, bool)>) {
        self.run_ui.selection_key = selection_key(raw);
        self.run_ui.items = Some(
            items
                .into_iter()
                .map(|(i, on)| (self.data.requests[i].id.clone(), on))
                .collect(),
        );
        self.run_ui.error = None;
        self.run_ui.replay = None;
        self.confirm = None;
    }

    pub(super) fn runner_move(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.job.is_some() || self.confirm.is_some() {
            return;
        }
        let raw = self.fields[18].read(cx).value();
        let mut items = self.runner_items(&raw);
        if let (Some(a), Some(b)) = (
            items.iter().position(|x| x.0 == from),
            items.iter().position(|x| x.0 == to),
        ) {
            let item = items.remove(a);
            items.insert(b, item);
            self.set_items(&raw, items);
            cx.notify();
        }
    }

    pub(super) fn runner_settings(
        &self,
        raw: &str,
        items: &[(usize, bool)],
    ) -> Result<String, String> {
        let ids = items
            .iter()
            .filter(|(_, on)| *on)
            .map(|&(i, _)| self.data.requests[i].id.as_str())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            if self.run_ui.items.is_none() || self.run_ui.selection_key != selection_key(raw) {
                runner::plan(&self.data, raw, None)?;
            }
            return Err("Select at least one HTTP or GraphQL request.".into());
        }
        if ids.len() > 1000 {
            return Err("Select up to 1,000 requests.".into());
        }
        let mut settings = raw
            .lines()
            .filter(|s| {
                !s.split_once('=')
                    .is_some_and(|(k, _)| matches!(k.trim(), "order" | "request"))
            })
            .collect::<Vec<_>>()
            .join("\n");
        settings.push_str("\norder=");
        settings
            .push_str(&serde_json::to_string(&ids).map_err(|_| "Cannot prepare request order")?);
        Ok(settings)
    }

    pub(super) fn run_spec(
        &self,
        action: &'static str,
        cx: &Context<Self>,
    ) -> Result<RunSpec, String> {
        if let Some(spec) = self.run_ui.replay.as_ref().filter(|s| s.action == action) {
            let plan = run_plan(
                &self.data,
                &spec.settings,
                spec.csv.as_deref(),
                spec.perf,
                spec.vus,
            )?;
            let mut spec = spec.clone();
            if !spec.perf {
                let source = runner::retry_source(
                    &self.data,
                    &spec.settings,
                    spec.csv.as_deref(),
                    &self.network,
                    &self.signing,
                    &self.inputs,
                )?;
                if let Some(retry) = &spec.only {
                    retry.check_source(source)?;
                } else {
                    spec.retry_edited |= spec.source != Some(source);
                    spec.source = Some(source);
                }
            }
            if spec.only.is_none() {
                spec.width = plan.requests.len();
                spec.total = spec.width * plan.iterations;
                spec.names = plan
                    .requests
                    .iter()
                    .map(|&i| self.data.requests[i].name.clone())
                    .collect();
                let request_ids = plan
                    .requests
                    .iter()
                    .map(|&i| self.data.requests[i].id.clone())
                    .collect::<Vec<_>>();
                spec.retry_edited |= spec.request_ids != request_ids;
                spec.request_ids = request_ids;
            }
            return Ok(spec);
        }
        let raw = self.fields[18].read(cx).value();
        let settings = self.runner_settings(&raw, &self.runner_items(&raw))?;
        let csv = self.runner_csv.clone();
        let perf = self.run_ui.perf;
        let vus = self.run_ui.vus.max(1);
        let plan = run_plan(&self.data, &settings, csv.as_deref(), perf, vus)?;
        let requests = &self.data.requests;
        let first = &requests[plan.requests[0]].collection;
        let title = if plan
            .requests
            .iter()
            .all(|&i| requests[i].collection == *first)
        {
            first.as_str()
        } else {
            "Workspace"
        };
        let title = format!(
            "{} · {}",
            title,
            if perf {
                "Performance"
            } else {
                "Collection run"
            }
        );
        let names = plan
            .requests
            .iter()
            .map(|&i| requests[i].name.clone())
            .collect();
        let width = plan.requests.len();
        let total = width * plan.iterations;
        let request_ids = plan
            .requests
            .iter()
            .map(|&i| requests[i].id.clone())
            .collect();
        let source = if perf {
            None
        } else {
            Some(runner::retry_source(
                &self.data,
                &settings,
                csv.as_deref(),
                &self.network,
                &self.signing,
                &self.inputs,
            )?)
        };
        Ok(RunSpec {
            settings,
            csv,
            only: None,
            unfinished_before_retry: 0,
            source,
            perf,
            vus,
            action,
            title,
            width,
            total,
            names,
            request_ids,
            retry_edited: false,
            started: Instant::now(),
            started_label: String::new(),
            completed: Default::default(),
        })
    }

    pub(super) fn begin_run(
        &mut self,
        spec: Option<&RunSpec>,
        cancel: &Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) -> runner::Tracking {
        let Some(spec) = spec else {
            return Default::default();
        };
        let mut spec = spec.clone();
        spec.started = Instant::now();
        let now = time::OffsetDateTime::now_utc();
        spec.started_label = format!(
            "Started {:02}:{:02}:{:02} UTC",
            now.hour(),
            now.minute(),
            now.second()
        );
        spec.completed.store(0, Ordering::Relaxed);
        self.run_ui.tracking = runner::Tracking {
            only: spec.only.clone(),
            ..Default::default()
        };
        self.run_ui.last = Some(spec);
        self.run_ui.recent = false;
        self.run_ui.archive = None;
        self.run_ui.replay = None;
        self.run_ui.error = None;
        self.run_ui.expanded = None;
        self.run_ui.page = 0;
        let flag = cancel.clone();
        cx.spawn(async move |this, cx| {
            let mut last = (usize::MAX, 0);
            loop {
                Timer::after(Duration::from_millis(150)).await;
                if !matches!(
                    this.update(cx, |app, cx| {
                        if !app.job.as_ref().is_some_and(|j| Arc::ptr_eq(j, &flag)) {
                            return false;
                        }
                        if app.ui.active_tool == Some(Tool::Runner)
                            && let Some(spec) = &app.run_ui.last
                        {
                            let progress = (
                                if spec.perf {
                                    spec.completed.load(Ordering::Relaxed)
                                } else {
                                    app.run_ui.tracking.progress.lock().map_or(0, |p| p.len())
                                },
                                spec.started.elapsed().as_secs(),
                            );
                            if last != progress {
                                last = progress;
                                cx.notify();
                            }
                        }
                        true
                    }),
                    Ok(true)
                ) {
                    break;
                }
            }
        })
        .detach();
        self.run_ui.tracking.clone()
    }

    pub(super) fn runner_event(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.run_ui.error = None;
        self.run_ui.replay = None;
        let raw = self.fields[18].read(cx).value();
        match action {
            "Runner history" => return self.act("History", index, window, cx),
            "Runner mode" => {
                let perf = index == 1;
                if perf != self.run_ui.perf {
                    let previous = Self::rounds(&raw);
                    let next = self.run_ui.other_rounds.max(1);
                    if next != previous {
                        self.act("Rounds", next, window, cx)?;
                    }
                    self.run_ui.other_rounds = previous;
                    self.run_ui.perf = perf;
                    self.ui.runner_advanced = false;
                }
            }
            "Runner load" => {
                if let Some(&(_, users, rounds)) = LOAD_PROFILES.get(index) {
                    if rounds != Self::rounds(&raw) {
                        self.act("Rounds", rounds, window, cx)?;
                    }
                    self.run_ui.vus = users;
                    self.run_ui.custom_load = false;
                } else {
                    self.run_ui.custom_load = true;
                }
            }
            "Runner collection" => {
                self.ui.runner_picker = if self.ui.runner_picker.is_none() {
                    Some(1)
                } else {
                    None
                }
            }
            "Runner recent" => {
                if index == 0
                    && self.run_ui.recent
                    && self
                        .run_ui
                        .archive
                        .as_ref()
                        .is_some_and(|run| run.from_recent)
                {
                    self.report_view = ReportView::Preview;
                }
                self.run_ui.recent = !self.run_ui.recent;
            }
            "Runner all" | "Runner toggle" | "Runner up" | "Runner down" => {
                let mut items = self.runner_items(&raw);
                if action == "Runner all" {
                    let on = items.iter().any(|x| !x.1);
                    for item in &mut items {
                        item.1 = on;
                    }
                } else {
                    let pos = items
                        .iter()
                        .position(|x| x.0 == index)
                        .ok_or("Request list changed")?;
                    if action == "Runner toggle" {
                        items[pos].1 = !items[pos].1;
                    } else {
                        let dest = if action == "Runner up" {
                            pos.saturating_sub(1)
                        } else {
                            (pos + 1).min(items.len() - 1)
                        };
                        items.swap(pos, dest);
                    }
                }
                self.set_items(&raw, items);
            }
            "Runner rounds" => {
                let current = Self::rounds(&raw);
                let n = if index == 0 {
                    current.saturating_sub(1).max(1)
                } else {
                    (current + 1).min(100)
                };
                return self.act("Rounds", n, window, cx);
            }
            "Runner users" => self.run_ui.vus = index.clamp(1, k6::MAX_VUS),
            "Runner repeats" => return self.act("Rounds", index, window, cx),
            "Runner vus" => {
                let current = self.run_ui.vus.max(1);
                self.run_ui.vus = if index == 0 {
                    current.saturating_sub(1).max(1)
                } else {
                    (current + 1).min(k6::MAX_VUS)
                };
            }
            "Runner page" => {
                self.run_ui.page = index;
                self.run_ui.expanded = None;
            }
            "Runner expand" => {
                self.run_ui.expanded = (self.run_ui.expanded != Some(index)).then_some(index);
                self.run_ui.detail = 0;
            }
            "Runner detail" => self.run_ui.detail = index,
            "Runner open request" => {
                let request_id = {
                    let progress = self
                        .run_ui
                        .tracking
                        .progress
                        .lock()
                        .map_err(|_| "Progress unavailable")?;
                    progress
                        .iter()
                        .find(|step| step.index == index)
                        .ok_or("Runner result is unavailable")?
                        .request_id
                        .clone()
                };
                let target = self
                    .data
                    .requests
                    .iter()
                    .position(|request| request.id == request_id)
                    .ok_or("This request is no longer in the workspace")?;
                return self.navigate("Select", target, window, cx);
            }
            "Runner again" | "Runner failed" | "Runner retry" => {
                let mut spec = self
                    .run_ui
                    .last
                    .clone()
                    .ok_or("Reopen setup to prepare a new run")?;
                if matches!(action, "Runner failed" | "Runner retry") {
                    let original = spec
                        .source
                        .ok_or("Retry is available for Functional runs")?;
                    let single = action == "Runner retry";
                    let source = if single {
                        self.data.hydrate_all()?;
                        runner::retry_source(
                            &self.data,
                            &spec.settings,
                            spec.csv.as_deref(),
                            &self.network,
                            &self.signing,
                            &self.inputs,
                        )?
                    } else {
                        original
                    };
                    let progress = self
                        .run_ui
                        .tracking
                        .progress
                        .lock()
                        .map_err(|_| "Progress unavailable")?;
                    let mut retry = if single {
                        runner::Retry::failed_step(&progress, source, index)?
                    } else {
                        runner::Retry::failed(&progress, source)?
                    };
                    if single {
                        let plan = runner::plan(&self.data, &spec.settings, spec.csv.as_deref())?;
                        let requests = &self.data.requests;
                        if !plan
                            .requests
                            .iter()
                            .map(|&i| &requests[i].id)
                            .eq(&spec.request_ids)
                        {
                            return Err(
                                "The original Runner selection changed. Start a new run.".into()
                            );
                        }
                        spec.retry_edited = source != original;
                        spec.names = plan
                            .requests
                            .iter()
                            .map(|&i| {
                                let request = &requests[i];
                                let method = match request.method.trim() {
                                    method @ ("GET" | "QUERY" | "HEAD" | "POST" | "PUT"
                                    | "PATCH" | "DELETE" | "OPTIONS") => method,
                                    _ => "Custom method",
                                };
                                format!("{method} · {}", request.name)
                            })
                            .collect();
                        // Functional assertions cannot send requests or mutate the workspace.
                        retry.read_only = !spec.retry_edited
                            && retry.steps.iter().all(|step| {
                                let request = &requests[plan.requests[*step % spec.width]];
                                runner::read_only_request(request)
                                    && !self.data.collection_auth.contains_key(&request.collection)
                                    && self
                                        .network
                                        .settings(&request.id)
                                        .is_ok_and(|settings| settings.trim().is_empty())
                                    && self
                                        .signing
                                        .get(&request.id)
                                        .is_none_or(|signing| signing.trim().is_empty())
                            });
                        spec.source = Some(source);
                    }
                    spec.unfinished_before_retry = spec.total.saturating_sub(progress.len());
                    spec.total = retry.steps.len();
                    spec.only = Some(retry);
                }
                let immediate = action == "Runner retry"
                    && spec.only.as_ref().is_some_and(|retry| retry.read_only);
                let action = spec.action;
                self.run_ui.replay = Some(spec);
                if immediate {
                    return self.start(action, cx);
                }
                self.run_ui.replay = match self.run_spec(action, cx) {
                    Ok(spec) => Some(spec),
                    Err(error) => {
                        self.run_ui.replay = None;
                        return Err(error);
                    }
                };
                return self.act(action, 0, window, cx);
            }
            "Runner export" | "Runner template" | "Runner script" => {
                let (filename, response) = match action {
                    "Runner export" => (
                        "runner-report.txt",
                        self.runner_report
                            .as_ref()
                            .ok_or("Run a collection first")?
                            .response
                            .clone(),
                    ),
                    "Runner template" => {
                        let indices = self
                            .runner_items(&raw)
                            .into_iter()
                            .filter(|x| x.1)
                            .map(|x| x.0)
                            .collect::<Vec<_>>();
                        (
                            "runner-data.csv",
                            Arc::new(Response {
                                body: runner::csv_template(&self.data, &indices)?,
                                ..Default::default()
                            }),
                        )
                    }
                    _ => {
                        self.data.hydrate_all()?;
                        let spec = self.run_spec("Run all", cx)?;
                        let script = k6::generate(
                            &self.data,
                            &spec.settings,
                            spec.csv.as_deref(),
                            spec.vus,
                            &self.network,
                            &self.signing,
                            None,
                        )?;
                        (
                            "performance.k6.js",
                            Arc::new(Response {
                                body: script,
                                ..Default::default()
                            }),
                        )
                    }
                };
                let selection = files::pick_save(cx, filename);
                let flag = Arc::new(AtomicBool::new(false));
                self.job = Some(flag.clone());
                self.dialog = true;
                cx.spawn(async move |this, cx| {
                    let result = match selection.await {
                        Ok(Some(path)) => {
                            let cancel = flag.clone();
                            cx.background_executor()
                                .spawn(async move { response::save(&response, &path, &cancel) })
                                .await
                                .map(|_| format!("Saved {filename}"))
                        }
                        Ok(None) => Ok("Cancelled".to_owned()),
                        Err(e) => Err(e),
                    };
                    let _ = this.update(cx, |app, cx| {
                        if app.finish_job(&flag).is_some() {
                            app.message = result.unwrap_or_else(|e| e);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            _ => return Err("Unknown Runner command".into()),
        }
        Ok(())
    }

    pub(super) fn rounds(raw: &str) -> usize {
        raw.lines()
            .filter_map(|s| s.split_once('='))
            .find(|(k, _)| k.trim() == "iterations")
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, 100)
    }
}
