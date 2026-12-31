use super::*;

const EXAMPLES: &[(&str, &str)] = &[
    (
        "Status 200",
        r#"pm.test("Status is 200", () => {
  pm.response.to.have.status(200);
});"#,
    ),
    (
        "JSON body",
        r#"pm.test("Response is a JSON object", () => {
  const body = pm.response.json();
  expect(body).to.be.an("object");
});"#,
    ),
    (
        "Content-Type",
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
        "Variable",
        r#"// Set expectedStatus in the public environment first.
pm.test("Status matches the environment", () => {
  const status = pm.environment.get("expectedStatus");
  expect(status).to.exist;
  pm.response.to.have.status(Number(status));
});"#,
    ),
];

const HELP: &[(&str, &[&str], &str)] = &[
    (
        "Run",
        &[],
        "Use JavaScript assertions. The editor highlights TypeScript syntax, but type annotations cannot run. Run script supplies public variables only. Run with response also shares the selected request’s latest recorded HTTP or GraphQL response for the current environment. Runner tests receive the response from the current run.",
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

pub(super) fn example(index: usize) -> Option<&'static str> {
    EXAMPLES.get(index).map(|entry| entry.1)
}

impl Client {
    pub(super) fn script_guide(&self, palette: &theme::Palette, cx: &Context<Self>) -> Div {
        let text = |text| {
            div()
                .min_w_0()
                .whitespace_normal()
                .text_color(palette.secondary_text)
                .child(text)
        };
        let code = |code| {
            div()
                .min_w_0()
                .whitespace_normal()
                .font_family("Consolas")
                .text_size(px(self.data.preferences.editor_size() as f32))
                .child(code)
        };
        let (id, action, close, content) = match self.ui.drawer {
            Some("Script examples") => (
                "script-examples",
                "Script examples",
                "Close examples",
                v_flex().gap_2().children(EXAMPLES.iter().enumerate().map(
                    |(i, &(name, sample))| {
                        v_flex().gap_1().items_start().child(code(sample)).child(
                            self.button("Insert example", i, format!("Append {name}"), false, cx)
                                .text_xs(),
                        )
                    },
                )),
            ),
            Some("Script help") => {
                let topic = self.ui.script_topic.min(HELP.len() - 1);
                let (_, syntax, detail) = HELP[topic];
                (
                    "script-help",
                    "Script help",
                    "Close help",
                    v_flex()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .children(HELP.iter().enumerate().map(|(i, &(name, _, _))| {
                                    self.button("Script topic", i, name, i == topic, cx)
                                        .text_xs()
                                        .border_0()
                                })),
                        )
                        .children(syntax.iter().copied().map(code))
                        .child(text(detail)),
                )
            }
            _ => return div(),
        };
        v_flex()
            .min_w_0()
            .flex_none()
            .rounded_md()
            .border_1()
            .border_color(palette.divider)
            .text_xs()
            .child(
                h_flex().justify_end().px_2().pt_1().child(
                    self.button(action, 0, close, false, cx)
                        .text_xs()
                        .border_0(),
                ),
            )
            .child(
                self.accessibility
                    .pane(content.p_2(), id, cx)
                    .max_h(rems(11.))
                    .overflow_y_scroll(),
            )
    }
}
