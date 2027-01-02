use super::*;
use std::time::Instant;

#[path = "script_backdrop.rs"]
mod backdrop;

pub(super) struct HelpDrawer {
    image: Option<Arc<RenderImage>>,
    slide: Slide,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
}

struct Slide {
    start: Instant,
    closing: Option<f32>,
}

impl Slide {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            closing: None,
        }
    }

    fn close(&mut self) {
        if self.closing.is_none() {
            self.closing = Some(self.progress());
            self.start = Instant::now();
        }
    }

    fn progress(&self) -> f32 {
        let distance = self.start.elapsed().as_secs_f32() / 0.20;
        self.closing
            .map_or_else(|| distance.min(1.), |from| (from - distance).max(0.))
    }
}

const EXAMPLES: &[(&str, &str)] = &[
    (
        "Status code is 200",
        r#"pm.test("Status is 200", () => {
  pm.response.to.have.status(200);
});"#,
    ),
    (
        "Body is a JSON object",
        r#"pm.test("Response is a JSON object", () => {
  const body = pm.response.json();
  expect(body).to.be.an("object");
});"#,
    ),
    (
        "Content-Type is JSON",
        r#"pm.test("Response is JSON", () => {
  pm.response.to.have.header("Content-Type");
  const type = pm.response.headers.get("Content-Type");
  expect(type).to.match(/^application\/json\b/i);
});"#,
    ),
    (
        "Time ≤ 500 ms",
        r#"pm.test("Response took at most 500 ms", () => {
  expect(pm.response.responseTime).to.be.most(500);
});"#,
    ),
    (
        "Status matches a variable",
        r#"// Set expectedStatus in the public environment first.
pm.test("Status matches the environment", () => {
  const status = pm.environment.get("expectedStatus");
  expect(status).to.exist;
  pm.response.to.have.status(Number(status));
});"#,
    ),
    (
        "Property exists",
        r#"pm.test("Body contains id", () => {
  expect(pm.response.json()).to.have.property("id");
});"#,
    ),
    (
        "Compare a property value",
        r#"pm.test("Order is ready", () => {
  expect(pm.response.json().status).to.equal("ready");
});"#,
    ),
    (
        "Array length",
        r#"pm.test("Three items returned", () => {
  expect(pm.response.json().items).to.have.lengthOf(3);
});"#,
    ),
    (
        "Read an environment variable",
        r#"pm.test("Base URL is configured", () => {
  expect(pm.environment.get("baseUrl")).to.exist;
});"#,
    ),
];

const GROUPS: &[(&str, &[usize])] = &[
    ("Response", &[0, 3, 2]),
    ("JSON body", &[1, 5, 6, 7]),
    ("Variables", &[8, 4]),
];

const HELP: &[(&str, &[&str], &str)] = &[
    (
        "Run",
        &[],
        "Open Examples and select a test to preview it. Choose Insert at cursor or use the plus button beside a test. Send runs the current script against each saved HTTP or GraphQL reply. Run with response checks the latest saved reply in this environment. Run script in More script actions uses public variables only. Results appear in Test Results.",
    ),
    (
        "Tests",
        &["pm.test(\"Name\", () => { /* assertions */ });"],
        "The callback can be synchronous, return a promise, or accept done(error). Use short literal names in Runner reports. Runner reports up to 50 named tests per response.",
    ),
    (
        "Response",
        &[
            "pm.response.code",
            "pm.response.status",
            "pm.response.responseTime",
            "pm.response.text()",
            "pm.response.json()",
            "pm.response.headers.get(name)",
            "pm.response.headers.has(name)",
            "pm.response.to.have.status(codeOrReason)",
            "pm.response.to.have.header(name, value?)",
        ],
        "Status is the reason phrase. Response time is in milliseconds. json() throws on invalid JSON. Header names are case-insensitive. Omit the value to check only that the header exists.",
    ),
    (
        "Variables",
        &[
            "pm.environment.get(name)",
            "pm.environment.has(name)",
            "pm.variables.get(name)",
            "pm.variables.has(name)",
            "env.get(name) / env.has(name)",
            "pm.iterationData.get(column)",
            "pm.iterationData.has(column)",
        ],
        "The public environment is read-only. get returns undefined for a missing key. CSV values are strings and are available in data-driven Runner tests.",
    ),
    (
        "expect",
        &[
            "expect(value, message?) / pm.expect(value, message?)",
            ".to .be .been .is .that .have .and .with .which",
            ".not .deep",
            ".equal(expected) .eql(expected) .include(expected)",
            ".match(regex) .a(type) .an(type) .lengthOf(count)",
            ".property(key, value?)",
            ".throw(typeOrMessage?, message?) / .throws(...)",
            ".above(n) .greaterThan(n) .least(n)",
            ".below(n) .lessThan(n) .most(n) .within(min, max)",
            ".empty .exist .null .undefined .ok .true .false",
        ],
        "Use .deep.equal or .eql for deep equality. Include checks substrings, array items or object subsets and supports .deep. Property checks an own property and continues the chain on its value. Throw checks a synchronous function and accepts an error constructor, instance, substring or regular expression. The endpoints of within are inclusive.",
    ),
    (
        "assert",
        &[
            "assert(condition, message?)",
            "assert.equal(actual, expected)",
            "assert.deepEqual(actual, expected)",
            "assert.notEqual(actual, expected)",
            "assert.notDeepEqual(actual, expected)",
            "assert.strictEqual(actual, expected)",
            "assert.notStrictEqual(actual, expected)",
            "assert.match(text, regex) / assert.include(value, item)",
            "assert.lengthOf(value, count)",
            "assert.isTrue(value) / assert.isFalse(value)",
            "assert.isNull(value) / assert.isUndefined(value)",
        ],
        "All direct assertions accept an optional final message. equal and notEqual compare deeply. strictEqual and notStrictEqual use JavaScript strict equality.",
    ),
    (
        "Timers",
        &[
            "await sleep(ms)",
            "setTimeout(fn, ms, ...args) / clearTimeout(id)",
            "setInterval(fn, ms, ...args) / clearInterval(id)",
            "setImmediate(fn, ...args) / clearImmediate(id)",
            "log(...values)",
        ],
        "sleep accepts integer milliseconds from 0 to 5000. Clear intervals before finishing. log writes to standalone script results. Runner reports omit logs and exception details.",
    ),
    (
        "Limits",
        &[],
        "Scripts run in the k6 sandbox. Network calls, module loading, writing variables and switching the active request are unavailable. Use request chaining to pass values between requests. Scripts can be up to 64 KiB.",
    ),
];

pub(super) struct Examples {
    slide: Slide,
    search: Entity<InputState>,
    preview: Entity<InputState>,
    selected: usize,
    folded: [bool; GROUPS.len()],
}

impl Client {
    pub(super) fn cancel_pending_tests(&mut self) {
        if let Some(stop) = self.ui.pending_tests.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn run_response_tests(
        &mut self,
        input: Result<serde_json::Value, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(response) = self.response.clone() else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.ui.pending_tests = Some(stop.clone());
        self.ui.test_result = Some("Running assertions…".into());
        let cancel = stop.clone();
        let task = cx
            .background_executor()
            .spawn(async move { runner::run_script(input?, Some(&response), &cancel) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                if app
                    .ui
                    .pending_tests
                    .take_if(|current| Arc::ptr_eq(current, &stop))
                    .is_none()
                {
                    return;
                }
                let (summary, report) = match result {
                    Ok(response) => (response.status, response.body),
                    Err(error) => ("Script failed".to_owned(), error),
                };
                app.ui.test_result = Some(format!("{summary}\n{report}"));
                app.message = summary;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn assertion_controls(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let open = self.ui.drawer == Some("Script actions");
        h_flex()
            .flex_none()
            .flex_wrap()
            .gap_1()
            .border_t_1()
            .border_color(palette.divider)
            .pt_2()
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Assertions"),
            )
            .child(
                self.button(
                    "Script examples",
                    0,
                    "Examples",
                    self.ui.examples.is_some(),
                    cx,
                )
                .text_xs()
                .border_0(),
            )
            .child(
                self.button("Script help", 0, "Help", false, cx)
                    .text_xs()
                    .border_0(),
            )
            .child(
                div()
                    .relative()
                    .child(
                        self.button("Script actions", 0, "More script actions", open, cx)
                            .border_0(),
                    )
                    .when(open, |d| {
                        d.child(chrome::menu_anchor(
                            chrome::popover_panel(palette)
                                .p_1()
                                .gap_1()
                                .child(
                                    self.button(
                                        "Run script",
                                        0,
                                        if self.confirm == Some("Run script") {
                                            "Confirm run"
                                        } else {
                                            "Run script"
                                        },
                                        false,
                                        cx,
                                    )
                                    .w_full()
                                    .justify_start()
                                    .border_0(),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .px_2()
                                        .pb_1()
                                        .text_color(palette.muted)
                                        .child("Public variables only, without a response."),
                                ),
                            Corner::TopRight,
                        ))
                    }),
            )
    }

    fn run_response_button(&self, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        self.button(
            "Run with response",
            index,
            if self.confirm == Some("Run with response") {
                "Confirm run with response"
            } else {
                "Run with response"
            },
            false,
            cx,
        )
        .text_xs()
    }

    pub(super) fn test_actions(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let empty = self.fields[26].read(cx).value().trim().is_empty();
        let http = matches!(self.data.editor_request().kind.as_str(), "HTTP" | "GraphQL");
        h_flex()
            .w_full()
            .flex_none()
            .gap_2()
            .px_2()
            .py_1()
            .flex_wrap()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(palette.secondary_text)
                    .whitespace_normal()
                    .child(if empty {
                        "Add assertions in Scripts."
                    } else if self.confirm == Some("Run with response") {
                        "Share the last saved status, headers and body with this script?"
                    } else if self.ui.pending_tests.is_some() {
                        "Running assertions…"
                    } else if http {
                        "Test the latest saved response without sending again."
                    } else {
                        "Run assertions without a response."
                    }),
            )
            .when(self.panel != 8, |row| {
                row.child(self.button("Jump", 8, "Scripts", false, cx).text_xs())
            })
            .when(self.ui.pending_tests.is_some(), |row| {
                row.child(
                    self.button("Cancel tests", 0, "Cancel tests", false, cx)
                        .text_xs(),
                )
            })
            .when(!empty && http && self.ui.pending_tests.is_none(), |row| {
                row.child(self.run_response_button(1, cx))
            })
    }

    pub(super) fn open_script_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ui.drawer = None;
        self.picker = None;
        let previous = window.focused(cx);
        let focus = cx.focus_handle();
        let image = backdrop::capture(window);
        focus.focus(window);
        self.ui.script_help = Some(HelpDrawer {
            image,
            focus,
            previous,
            slide: Slide::new(),
        });
        cx.notify();
    }

    pub(super) fn close_script_help(&mut self, cx: &mut Context<Self>) {
        if let Some(drawer) = self.ui.script_help.as_mut() {
            drawer.slide.close();
            cx.notify();
        }
    }

    pub(super) fn script_help_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let drawer = self.ui.script_help.as_ref()?;
        let progress = drawer.slide.progress();
        if drawer.slide.closing.is_some() && progress <= 0. {
            let drawer = self.ui.script_help.take()?;
            if let Some(image) = drawer.image {
                cx.drop_image(image, Some(window));
            }
            drawer
                .previous
                .unwrap_or_else(|| self.fields[26].read(cx).focus_handle(cx))
                .focus(window);
            return None;
        }
        if progress < 1. || drawer.slide.closing.is_some() {
            window.request_animation_frame();
        }
        self.accessibility.begin(false, false, false, window);
        let palette = theme::Palette::new(&self.data.preferences);
        let width = window.viewport_size().width;
        let panel_width = (window.rem_size() * 34.).min(width * 0.9);
        let t = 1. - (1. - progress).powi(3);
        let topic = self.ui.script_topic.min(HELP.len() - 1);
        let (name, syntax, detail) = HELP[topic];
        let sample = match name {
            "Run" => EXAMPLES[0].1,
            "Tests" => EXAMPLES[3].1,
            "Response" => EXAMPLES[2].1,
            "Variables" => EXAMPLES[4].1,
            "expect" => EXAMPLES[1].1,
            "assert" => {
                "pm.test(\"Successful request\", () => {\n  assert.strictEqual(pm.response.code, 200);\n});"
            }
            "Timers" => "await sleep(100);\nlog(\"Ready\");",
            _ => "",
        };
        let panel = v_flex().absolute().right(-panel_width*(1.-t)).top_0().h_full().w(panel_width)
            .occlude().bg(palette.workspace).border_l_1().border_color(palette.divider).shadow_lg()
            .child(h_flex().px_4().py_3().gap_2().flex_none()
                .child(div().flex_1().text_lg().font_weight(FontWeight::SEMIBOLD).child("Script help"))
                .child(self.button("Script help",1,"Close help",false,cx).text_xs().border_0()))
            .child(h_flex().px_4().pb_3().gap_1().flex_wrap().flex_none().border_b_1().border_color(palette.divider)
                .children(HELP.iter().enumerate().map(|(i,&(label,_,_))|
                    self.button("Script topic",i,label,i==topic,cx).text_sm().border_0())))
            .child(self.accessibility.pane(v_flex().flex_1().min_h_0().p_4().gap_3().text_sm(), "script-help",cx)
                .overflow_y_scroll().child(div().font_weight(FontWeight::SEMIBOLD).text_lg().child(name))
                .child(div().whitespace_normal().text_color(palette.secondary_text).child(detail))
                .when(!sample.is_empty(), |d| d
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Example"))
                    .child(div().flex_none().rounded_md().p_3().bg(palette.editor).font_family("Consolas")
                        .whitespace_normal().text_color(palette.text).child(sample)))
                .when(!syntax.is_empty(),|d|d.child(div().font_weight(FontWeight::SEMIBOLD).child("Reference"))
                    .children(syntax.iter().map(|&s|div().font_family("Consolas").flex_none().whitespace_normal().text_color(palette.secondary_text).child(s))))
                .when(topic==0,|d|d.child(div().font_weight(FontWeight::SEMIBOLD).child("Reading the results"))
                    .child(div().whitespace_normal().child("Open Test Results to see each passing test or the first error. If the status check fails, compare the expected code with the HTTP status above the response. Edit the assertion and choose Run with response to retry without sending another request."))
                    .child(div().whitespace_normal().text_color(palette.muted).child("Only saved responses are available. Headers and body together must fit within 512 KiB."))));
        Some(
            self.accessibility.finish(
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .bg(palette.workspace)
                    .text_color(palette.text)
                    .track_focus(&drawer.focus)
                    .capture_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => app.close_script_help(cx),
                            "tab" if event.keystroke.modifiers.shift => window.focus_prev(),
                            "tab" => window.focus_next(),
                            _ => return,
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                    }))
                    .when_some(drawer.image.clone(), |d, image| {
                        d.child(
                            img(image)
                                .absolute()
                                .size_full()
                                .object_fit(ObjectFit::Fill),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .bg(gpui::black().opacity(0.38 * t))
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|app, _, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    app.close_script_help(cx);
                                }),
                            ),
                    )
                    .child(panel),
            ),
        )
    }

    pub(super) fn toggle_examples(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.ui.examples {
            state.slide.close();
            self.fields[26].read(cx).focus_handle(cx).focus(window);
        } else {
            self.ui.drawer = None;
            self.picker = None;
            let search = Self::editor(72, "", "Search examples", window, cx);
            cx.subscribe_in(
                &search,
                window,
                |app, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let q = input.read(cx).value().trim().to_lowercase();
                        if let Some(state) = &mut app.ui.examples {
                            state.folded.fill(false);
                            if !Self::matches_example(state.selected, &q)
                                && let Some(i) =
                                    (0..EXAMPLES.len()).find(|&i| Self::matches_example(i, &q))
                            {
                                app.select_example(i, window, cx);
                            }
                        }
                        cx.notify();
                    }
                },
            )
            .detach();
            search.read(cx).focus_handle(cx).focus(window);
            let preview = cx.new(|cx| {
                code_editor::state(EXAMPLES[0].1, "", Syntax::Script, window, cx)
                    .line_number(false)
                    .soft_wrap(false)
            });
            self.ui.examples = Some(Examples {
                slide: Slide::new(),
                search,
                preview,
                selected: 0,
                folded: [false; GROUPS.len()],
            });
        }
        cx.notify();
    }

    fn matches_example(index: usize, query: &str) -> bool {
        EXAMPLES[index].0.to_lowercase().contains(query)
            || EXAMPLES[index].1.to_lowercase().contains(query)
            || GROUPS
                .iter()
                .any(|(name, items)| items.contains(&index) && name.to_lowercase().contains(query))
    }

    pub(super) fn select_example(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = &mut self.ui.examples
            && let Some(&(_, code)) = EXAMPLES.get(index)
        {
            state.selected = index;
            state
                .preview
                .update(cx, |input, cx| input.set_value(code, window, cx));
        }
    }

    pub(super) fn fold_examples(&mut self, index: usize) {
        if let Some(folded) = self
            .ui
            .examples
            .as_mut()
            .and_then(|s| s.folded.get_mut(index))
        {
            *folded = !*folded;
        }
    }

    pub(super) fn insert_example(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (_, sample) = EXAMPLES.get(index).ok_or("Unknown example")?;
        let input = self.fields[26].read(cx);
        let text = input.value();
        let (before, after) = text.split_at(input.cursor());
        let line = before.rsplit('\n').next().unwrap_or_default();
        let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        let mut insertion = String::new();
        if !line.trim().is_empty() {
            insertion.push_str("\n\n");
            insertion.push_str(indent);
        }
        insertion.push_str(&sample.replace('\n', &format!("\n{indent}")));
        if !after.is_empty() && !after.starts_with('\n') {
            insertion.push('\n');
            insertion.push_str(indent);
        }
        if text.len() + insertion.len() > runner::SCRIPT_LIMIT {
            return Err("Adding this example would exceed the 64 KiB script limit.".into());
        }
        self.select_example(index, window, cx);
        self.fields[26].update(cx, |field, cx| {
            field.insert(insertion, window, cx);
            field.focus(window, cx);
        });
        self.ui.test_result = None;
        self.schedule_save(cx);
        Ok(())
    }

    pub(super) fn prepare_examples(&mut self, window: &mut Window) {
        if let Some(state) = &self.ui.examples {
            let progress = state.slide.progress();
            if self.panel != 8 || (state.slide.closing.is_some() && progress <= 0.) {
                self.ui.examples = None;
            } else if progress < 1. || state.slide.closing.is_some() {
                window.request_animation_frame();
            }
        }
    }

    pub(super) fn examples_layer(
        &self,
        palette: &theme::Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let state = self.ui.examples.as_ref()?;
        let width = (window.rem_size() * 34.).min(window.viewport_size().width * 0.9);
        let query = state.search.read(cx).value().trim().to_lowercase();
        let mut list = self
            .accessibility
            .pane(
                v_flex().flex_1().min_h_0().gap_1(),
                "script-example-list",
                cx,
            )
            .overflow_y_scroll();
        for (g, &(name, items)) in GROUPS.iter().enumerate() {
            let mut matches = items
                .iter()
                .copied()
                .filter(|&i| Self::matches_example(i, &query))
                .peekable();
            if matches.peek().is_none() {
                continue;
            }
            let folded = state.folded[g];
            list = list.child(
                self.button("Script group", g, name, false, cx)
                    .w_full()
                    .flex_none()
                    .justify_start()
                    .border_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        controls::icon(if folded {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        })
                        .ml_1()
                        .text_color(palette.muted),
                    ),
            );
            if !folded {
                list = list.children(matches.map(|i| {
                    let label = EXAMPLES[i].0;
                    h_flex()
                        .w_full()
                        .flex_none()
                        .pl_3()
                        .gap_1()
                        .child(
                            div().flex_1().min_w_0().child(
                                self.button("Script sample", i, label, i == state.selected, cx)
                                    .border_0()
                                    .justify_start()
                                    .w_full(),
                            ),
                        )
                        .child(
                            self.button("Insert example", i, format!("Insert {label}"), false, cx)
                                .border_0(),
                        )
                }));
            }
        }
        let panel = v_flex()
            .absolute()
            .top_0()
            .right(-width * (1. - state.slide.progress()).powi(3))
            .h_full()
            .w(width)
            .occlude()
            .bg(palette.workspace)
            .border_l_1()
            .border_color(palette.divider)
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .flex_none()
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Script examples"),
                    )
                    .child(
                        self.button("Script examples", 1, "Close examples", false, cx)
                            .border_0(),
                    ),
            )
            .child(
                self.accessibility
                    .field(72, state.search.read(cx).focus_handle(cx), "")
                    .flex_none()
                    .child(
                        Input::new(&state.search)
                            .prefix(controls::icon("search"))
                            .cleanable(true),
                    ),
            )
            .child(list)
            .when_else(
                Self::matches_example(state.selected, &query),
                |p| {
                    p.child(
                        h_flex()
                            .flex_none()
                            .border_t_1()
                            .border_color(palette.divider)
                            .pt_2()
                            .child(
                                div()
                                    .flex_1()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Preview"),
                            )
                            .child(self.button(
                                "Insert at cursor",
                                state.selected,
                                "Insert at cursor",
                                false,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .h((window.viewport_size().height * 0.3).min(window.rem_size() * 13.))
                            .rounded_md()
                            .bg(palette.editor)
                            .child(code_editor::view(
                                &state.preview,
                                true,
                                false,
                                self.data.preferences.editor_size().min(14),
                                cx,
                            )),
                    )
                },
                |p| {
                    p.child(
                        div()
                            .flex_1()
                            .px_2()
                            .text_color(palette.muted)
                            .child("No matching examples. Try a different search."),
                    )
                },
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .child(div().absolute().inset_0().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        app.toggle_examples(window, cx);
                    }),
                ))
                .child(panel),
        )
    }
}
