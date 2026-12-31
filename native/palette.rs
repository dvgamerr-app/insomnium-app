use super::*;
use std::collections::{BTreeMap, HashMap};
use std::ops::Bound::{Included, Unbounded};

const LIMIT: usize = 10;

pub(super) const APPLICATION_COMMANDS: [(&str, &str); 8] = [
    ("New request", "Ctrl N"),
    ("New collection", ""),
    ("Import", "Ctrl O"),
    ("Export YAML", ""),
    ("Settings", "Ctrl ,"),
    ("Keyboard shortcuts", ""),
    ("About", ""),
    ("Exit", "Alt F4"),
];

#[derive(Default)]
pub(super) struct PaletteState {
    selected: usize,
    results: Option<Vec<ResultItem<SharedString>>>,
    enter_pressed: bool,
    previous_focus: Option<FocusHandle>,
}

struct ResultItem<T> {
    action: &'static str,
    index: usize,
    label: T,
    detail: &'static str,
    collection: Option<T>,
}

fn lowercase_into(buffer: &mut String, text: &str) {
    if text.is_ascii() {
        buffer.push_str(text);
        buffer.make_ascii_lowercase();
    } else {
        buffer.push_str(&text.to_lowercase());
    }
}

fn match_score(text: &str, query: &str) -> Option<usize> {
    if query.is_empty() || text == query {
        return Some(0);
    }
    if text.starts_with(query) {
        return Some(1);
    }
    if text.contains(query) {
        return Some(2);
    }
    let mut chars = text.chars();
    let mut gaps = 0;
    for query_char in query.chars() {
        gaps += chars.position(|ch| ch == query_char)?;
    }
    Some(3 + gaps)
}

impl Client {
    pub(super) fn environment_names<'a>(
        &'a self,
        collection: &str,
    ) -> impl Iterator<Item = &'a str> {
        let prefix = format!("{collection}/");
        let prefix_len = prefix.len();
        self.data
            .preferences
            .environments
            .range::<str, _>((Included(prefix.as_str()), Unbounded))
            .take_while(move |(key, _)| key.starts_with(&prefix))
            .map(move |(key, _)| &key[prefix_len..])
            .filter(|name| !name.is_empty())
    }

    pub(super) fn palette_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.drawer == Some("Search commands") {
            self.palette_close(window);
            return;
        }
        self.palette.previous_focus = window.focused(cx);
        self.invalidate_palette();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search commands"));
        cx.subscribe(&input, |app, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && app.ui.search.as_ref() == Some(&input) {
                app.invalidate_palette();
                cx.notify();
            }
        })
        .detach();
        input.read(cx).focus_handle(cx).focus(window);
        self.ui.search = Some(input);
        self.ui.drawer = Some("Search commands");
        self.menu_open = false;
    }

    pub(super) fn palette_close(&mut self, window: &mut Window) {
        self.ui.drawer = None;
        self.ui.search = None;
        self.invalidate_palette();
        if let Some(focus) = self.palette.previous_focus.take() {
            focus.focus(window);
        }
    }

    pub(super) fn invalidate_palette(&mut self) {
        self.palette.results = None;
        self.palette.selected = 0;
        self.palette.enter_pressed = false;
    }

    fn palette_results<'a>(&'a self, query: &str) -> Vec<ResultItem<SharedString>> {
        let mut results: Vec<((usize, usize), ResultItem<&'a str>)> = Vec::with_capacity(LIMIT);
        let mut lowercase = String::new();
        let mut add = |item: ResultItem<&'a str>, priority| {
            let score = if query.is_empty() {
                Some(0)
            } else {
                lowercase.clear();
                lowercase_into(&mut lowercase, item.label);
                let alias = match (item.action, item.label) {
                    ("Jump", "Params") => Some("query"),
                    ("Jump", "Scripts") => Some("script"),
                    _ => None,
                };
                match_score(&lowercase, query)
                    .into_iter()
                    .chain(alias.and_then(|text| match_score(text, query)))
                    .min()
                    .or_else(|| {
                        lowercase.clear();
                        lowercase_into(&mut lowercase, item.detail);
                        if let Some(collection) = item.collection {
                            lowercase.push_str(" · ");
                            lowercase_into(&mut lowercase, collection);
                        }
                        match_score(&lowercase, query).map(|score| score + 8)
                    })
            };
            let Some(score) = score else {
                return;
            };
            let key = (score, priority);
            let index = results.partition_point(|(existing, _)| *existing <= key);
            if index == LIMIT {
                return;
            }
            if results.len() == LIMIT {
                results.pop();
            }
            results.insert(index, (key, item));
        };

        let mut recent = HashMap::new();
        let active = self.data.editor_request();
        for id in std::iter::once(active.id.as_str())
            .chain(self.data.preferences.tabs.iter().rev().map(String::as_str))
            .chain(
                self.data
                    .history
                    .iter()
                    .rev()
                    .map(|item| item.request.id.as_str()),
            )
        {
            let rank = recent.len();
            recent.entry(id).or_insert(rank);
            if query.is_empty() && recent.len() == 5 {
                break;
            }
        }
        let mut collections = BTreeMap::new();
        for (index, request) in self.data.requests.iter().enumerate() {
            let priority = recent
                .get(request.id.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            if query.is_empty() {
                if priority == usize::MAX {
                    continue;
                }
            } else {
                collections
                    .entry(request.collection.as_str())
                    .or_insert(index);
            }
            add(
                ResultItem {
                    action: "SelectTab",
                    index,
                    label: &request.name,
                    detail: "Request",
                    collection: Some(&request.collection),
                },
                priority,
            );
        }

        for (index, collection) in collections.into_keys().enumerate() {
            for (index, name) in std::iter::once("Base environment")
                .chain(self.environment_names(collection))
                .enumerate()
            {
                let action = if index == 0 {
                    "Base environment"
                } else {
                    "Choose env"
                };
                add(
                    ResultItem {
                        action,
                        index: index.saturating_sub(1),
                        label: name,
                        detail: "Environment",
                        collection: Some(collection),
                    },
                    usize::MAX,
                );
            }
            add(
                ResultItem {
                    action: "Open collection",
                    index,
                    label: collection,
                    detail: "Collection",
                    collection: None,
                },
                usize::MAX,
            );
        }
        let request_open = self.selected_tab_open();
        for (index, label) in PANELS.into_iter().enumerate() {
            if !request_open && matches!(index, 0..=3 | 8 | 10 | 11) {
                continue;
            }
            add(
                ResultItem {
                    action: "Jump",
                    index,
                    label,
                    detail: "Command",
                    collection: None,
                },
                5,
            );
        }
        for (action, index, label) in [
            ("New", 0, APPLICATION_COMMANDS[0].0),
            ("Collection:create", 0, APPLICATION_COMMANDS[1].0),
            ("Export YAML", 0, APPLICATION_COMMANDS[3].0),
            ("Shortcuts", 0, APPLICATION_COMMANDS[5].0),
            ("About", 0, APPLICATION_COMMANDS[6].0),
            ("Exit", 0, APPLICATION_COMMANDS[7].0),
            ("Home", 0, "Home"),
            ("Workspace:menu", 0, "Manage workspaces"),
            ("Collection:menu", 0, "Collections"),
            ("Collection:manage", 0, "Manage collection"),
            ("Manage section", 1, "Collection authentication"),
            ("History panel", 0, "Open history"),
            ("Console", 0, "Open console"),
        ] {
            add(
                ResultItem {
                    action,
                    index,
                    label,
                    detail: "Command",
                    collection: None,
                },
                5,
            );
        }
        results
            .into_iter()
            .map(|(_, item)| ResultItem {
                action: item.action,
                index: item.index,
                label: item.label.to_owned().into(),
                detail: item.detail,
                collection: item.collection.map(|name| name.to_owned().into()),
            })
            .collect()
    }

    pub(super) fn palette_activate(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ui.drawer != Some("Search commands") {
            return;
        }
        let Some(item) = self
            .palette
            .results
            .as_ref()
            .and_then(|results| results.get(index))
        else {
            return;
        };
        if !self.command_enabled(item.action, item.index) {
            return;
        }
        let (action, index) = (item.action, item.index);
        let environment = matches!(action, "Choose env" | "Base environment")
            .then(|| item.collection.clone())
            .flatten();
        self.palette_close(window);
        if let Some(collection) = environment
            && collection.as_ref() != self.context_collection()
            && let Err(error) =
                self.choose_environment_collection(collection.to_string(), window, cx)
        {
            self.message = error;
            cx.notify();
            return;
        }
        self.dispatch(action, index, window, cx);
    }

    fn palette_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if stroke.modifiers.modified() {
            return;
        }
        match stroke.key.as_str() {
            "escape" => self.palette_close(window),
            "enter" => {
                self.palette.enter_pressed |= !event.is_held;
                cx.stop_propagation();
                return;
            }
            "up" | "down" => {
                let count = self.palette.results.as_ref().map_or(0, Vec::len);
                if count != 0 {
                    let selected = self.palette.selected.min(count - 1);
                    self.palette.selected = if stroke.key == "up" {
                        (selected + count - 1) % count
                    } else {
                        (selected + 1) % count
                    };
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn palette_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "enter" {
            return;
        }
        // GPUI sends a click to the focused button on Enter release.
        cx.stop_propagation();
        window.prevent_default();
        if std::mem::take(&mut self.palette.enter_pressed) && !event.keystroke.modifiers.modified()
        {
            self.palette_activate(self.palette.selected, window, cx);
        }
    }

    pub(super) fn palette_panel(
        &mut self,
        panel: Div,
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let input = self.ui.search.as_ref()?;
        let request = self.data.editor_request();
        if self.palette.results.is_none() {
            let query = input.read(cx).value().trim().to_lowercase();
            self.palette.results = Some(self.palette_results(&query));
        }
        let results = self.palette.results.as_deref().unwrap_or_default();
        let empty = results.is_empty();
        let selected = self.palette.selected.min(results.len().saturating_sub(1));
        Some(
            div()
                .absolute()
                .top(rems(3.25))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .capture_key_down(cx.listener(Self::palette_key))
                .capture_key_up(cx.listener(Self::palette_key_up))
                .child(
                    panel
                        .w(rems(31.))
                        .max_w(relative(0.9))
                        .child(
                            div()
                                .p_3()
                                .border_b_1()
                                .border_color(palette.divider)
                                .child(
                                    self.accessibility
                                        .field(57, input.read(cx).focus_handle(cx), &request.kind)
                                        .child(Input::new(input)),
                                ),
                        )
                        .child(
                            v_flex()
                                .id("global-command-results")
                                .p_2()
                                .when(empty, |list| {
                                    list.child(
                                        div()
                                            .px_2()
                                            .py_2()
                                            .text_sm()
                                            .text_color(palette.muted)
                                            .child("No matches"),
                                    )
                                })
                                .children(results.iter().enumerate().map(|(index, item)| {
                                    let label = item.label.clone();
                                    let detail = item.collection.as_ref().map_or_else(
                                        || item.detail.to_owned(),
                                        |collection| format!("{} · {collection}", item.detail),
                                    );
                                    let enabled = self.command_enabled(item.action, item.index);
                                    let name = if item.detail == "Command" {
                                        format!("{} · {label}", item.action)
                                    } else {
                                        format!("{detail} · {label}")
                                    };
                                    // Keep command identities stable as typing reorders the results.
                                    let (action, target) = if item.action == "Jump" {
                                        (item.action, item.index)
                                    } else {
                                        ("Palette result", index)
                                    };
                                    self.accessibility
                                        .button_with_name(
                                            action,
                                            target,
                                            label.clone(),
                                            name,
                                            enabled,
                                            cx,
                                        )
                                        .flex()
                                        .w_full()
                                        .h_8()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .px_2()
                                        .text_sm()
                                        .rounded_md()
                                        .when(index == selected, |row| row.bg(palette.selected))
                                        .when(!enabled, |row| row.opacity(0.48))
                                        .when(enabled, |row| {
                                            row.cursor_pointer()
                                                .hover(|row| row.bg(palette.hover))
                                                .on_click(cx.listener(move |app, _, window, cx| {
                                                    app.dispatch(
                                                        "Palette result",
                                                        index,
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                        })
                                        .child(div().min_w_0().truncate().child(label))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(palette.muted)
                                                .truncate()
                                                .child(detail),
                                        )
                                })),
                        ),
                ),
        )
    }
}
