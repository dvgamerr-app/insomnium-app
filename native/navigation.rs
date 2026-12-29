use super::*;
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
};

pub(super) const MODES: &[&str] = &["text", "json", "xml", "form", "multipart", "binary", "none"];
pub(super) const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

#[derive(Default)]
pub(super) struct Ui {
    pub(super) drawer: Option<&'static str>,
    pub(super) search: Option<Entity<InputState>>,
    pub(super) history: bool,
    pub(super) console: bool,
    pub(super) cookies: bool,
    pub(super) status_changed: bool,
    pub(super) messages: VecDeque<String>,
    status_key: u64,
}

impl Ui {
    pub(super) fn update(&mut self, data: &Workspace, message: &str) {
        let mut key = DefaultHasher::new();
        if !data.history.is_empty() {
            data.preferences.selected_env.hash(&mut key);
            for request in &data.requests {
                request.id.hash(&mut key);
                request.kind.hash(&mut key);
            }
        }
        for entry in &data.history {
            entry.request.id.hash(&mut key);
            entry.request.collection.hash(&mut key);
            entry.request.kind.hash(&mut key);
            entry.detached.hash(&mut key);
            entry.environment.hash(&mut key);
            entry.response.status.hash(&mut key);
        }
        let key = key.finish();
        self.status_changed = std::mem::replace(&mut self.status_key, key) != key;

        if !message.is_empty() && self.messages.back().is_none_or(|last| last != message) {
            if self.messages.len() == 24 {
                self.messages.pop_front();
            }
            self.messages.push_back(message.to_owned());
        }
    }
}

pub(super) fn panel(action: &str) -> Option<usize> {
    Some(match action {
        "Environment switch" => 4,
        "Settings" => 9,
        "Runner" => 7,

        "Signing" => 10,
        "Network" => 6,
        "Import / Spec" => 5,
        _ => return None,
    })
}

impl Client {
    pub(super) fn sidebar_status(&self, index: usize) -> Option<&str> {
        let request = self.data.requests.get(index)?;
        self.data
            .latest_response(request, self.data.active_environment(request), true)
            .map(|entry| entry.response.status.as_str())
    }

    pub(super) fn navigate(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if action == "Workspace switch" {
            return self.navigate("Workspace:menu", 0, window, cx);
        }
        if let Some(index) = panel(action) {
            return self.navigate("Tab", index, window, cx);
        }
        if action == "Jump" {
            if index >= PANELS.len() {
                return Err("Unknown panel".into());
            }
            return self.navigate("Tab", index, window, cx);
        }

        match action {
            "Dismiss panel" => {
                self.ui.drawer = None;
                return Ok(());
            }
            "Search commands" | "Send options" | "Request options" | "Method list"
            | "Response options" | "Download" | "Mode" | "History panel" | "Console"
            | "Choose method" => {
                if !self.command_enabled(action, index) {
                    return Err(if self.dialog {
                        "Finish or cancel the Windows file dialog.".into()
                    } else {
                        "Wait for the current operation or cancel it".into()
                    });
                }
                match action {
                    "History panel" => self.ui.history = !self.ui.history,
                    "Console" => self.ui.console = !self.ui.console,
                    "Choose method" => {
                        let method = *METHODS.get(index).ok_or("Unknown HTTP method")?;
                        model::validate_folder_depth(&self.fields[7].read(cx).value())?;
                        self.fields[8].update(cx, |field, cx| field.set_value(method, window, cx));
                        self.capture(cx);
                        self.ui.drawer = None;
                    }
                    _ => {
                        if action == "Search commands" {
                            self.collections.page = None;
                            self.git_ui.show_diff = false;
                        }
                        self.ui.drawer = (self.ui.drawer != Some(action)).then_some(action);
                        if self.ui.drawer.is_some() {
                            self.menu_open = false;
                        }
                        if self.ui.drawer == Some("Search commands") {
                            if let Some(search) = &self.ui.search {
                                search.update(cx, |input, cx| input.set_value("", window, cx));
                            } else {
                                let search = cx.new(|cx| {
                                    InputState::new(window, cx).placeholder("Search commands")
                                });
                                cx.observe(&search, |_, _, cx| cx.notify()).detach();
                                self.ui.search = Some(search);
                            }
                            if let Some(search) = &self.ui.search {
                                search.read(cx).focus_handle(cx).focus(window);
                            }
                        }
                    }
                }
                return Ok(());
            }
            _ => {}
        }

        self.act(action, index, window, cx)?;
        self.after_action(action, window, cx);
        if matches!(
            action,
            "Tab" | "Select" | "SelectTab" | "History" | "New" | "Open" | "Git:toggle" | "Git:diff"
        ) {
            self.collections.page = None;
        }
        if matches!(
            action,
            "Tab" | "Select" | "SelectTab" | "Close tab" | "Body type"
        ) {
            self.ui.drawer = None;
        }
        match action {
            "Response cookies" => self.ui.cookies = true,
            "Preview" | "Raw" | "Raw headers" | "Format" | "Media" | "Sent" | "History"
            | "Select" | "SelectTab" | "Close tab" | "New" | "Duplicate" | "Send"
            | "Send raw query" => self.ui.cookies = false,
            _ => {}
        }
        Ok(())
    }
}
