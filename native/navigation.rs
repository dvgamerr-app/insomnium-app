use super::*;
use std::collections::VecDeque;

pub(super) const MODES: &[&str] = &["text", "json", "xml", "form", "multipart", "binary", "none"];
pub(super) const PROTOCOLS: &[&str] = &["HTTP", "GraphQL", "WebSocket", "SSE", "gRPC"];
pub(super) const METHOD_ERROR: &str = "Enter a valid HTTP method without spaces";
pub(super) const METHODS: &[&str] = &[
    "GET", "QUERY", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tool {
    Home,
    Workspace,
    Collections,
    Manage,
    Environment,
    Import,
    Sync,
    Settings,
    History,
    Console,
    Runner,
}
impl Tool {
    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Workspace => "Workspace",
            Self::Collections => "Collections",
            Self::Manage => "Manage",
            Self::Environment => "Environment",
            Self::Import => "Import / Spec",
            Self::Sync => "Sync Changes",
            Self::Settings => "Settings",
            Self::History => "History",
            Self::Console => "Console",
            Self::Runner => "Runner",
        }
    }
    pub(super) fn action(self) -> (&'static str, usize) {
        match self {
            Self::Home => ("Home", 0),
            Self::Workspace => ("Workspace:menu", 0),
            Self::Collections => ("Collection:create", 0),
            Self::Manage => ("Collection:manage", 0),
            Self::Environment => ("Tab", 4),
            Self::Import => ("Tab", 5),
            Self::Sync => ("Git:toggle", 0),
            Self::Settings => ("Tab", 9),
            Self::History => ("History panel", 0),
            Self::Console => ("Console", 0),
            Self::Runner => ("Runner", 0),
        }
    }
}
pub(super) struct RequestResult {
    response: Option<Arc<Response>>,
    source: ResponseSource,
    filtered: bool,
    formatted: Option<String>,
    headers: bool,
    transcript: bool,
    tab: Option<&'static str>,
    follow: bool,
}
#[derive(Default)]
pub(super) struct Ui {
    pub(super) output_hover: Option<Pixels>,
    pub(super) request_result: Option<RequestResult>,
    pub(super) reply_route: Option<request_view::ReplyRoute>,
    pub(super) tools: Vec<tabs::OpenTool>,
    pub(super) visited: Vec<tabs::Visit>,
    pub(super) active_tool: Option<Tool>,
    pub(super) collection: String,
    pub(super) environment_collection: Option<String>,
    pub(super) manage_section: usize,
    pub(super) settings_section: usize,
    pub(super) cookie_preview: Option<String>,
    pub(super) request_panel: usize,
    pub(super) parked_picker: Option<(TagPicker, usize, bool, Option<usize>)>,
    pub(super) runner_action: Option<&'static str>,
    pub(super) runner_picker: Option<usize>,
    pub(super) runner_advanced: bool,
    pub(super) session_inputs_open: bool,
    pub(super) drawer: Option<&'static str>,
    pub(super) search: Option<Entity<InputState>>,
    pub(super) renaming: Option<(&'static str, Entity<InputState>)>,
    pub(super) custom_method: Option<Entity<InputState>>,
    pub(super) import_section: usize,
    pub(super) script_topic: usize,
    pub(super) script_help: Option<script_guide::HelpDrawer>,
    pub(super) examples: Option<script_guide::Examples>,
    pub(super) pending_tests: Option<Arc<AtomicBool>>,
    pub(super) test_result: Option<String>,
    pub(super) response_expanded: bool,
    pub(super) filter_applied: bool,
    pub(super) response_tab: Option<&'static str>,
    pub(super) messages: VecDeque<String>,
}

impl Ui {
    pub(super) fn update(&mut self, message: &str) {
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
        "Request authorization" => 3,
        "Environment switch" => 4,
        "Settings" => 9,

        "Signing" => 10,
        "Network" => 6,
        "Import / Spec" => 5,
        _ => return None,
    })
}

impl Client {
    pub(super) fn park_request_result(&mut self) {
        if self.ui.request_result.is_none() {
            self.ui.request_result = Some(RequestResult {
                response: self.response.take(),
                source: self.response_source,
                formatted: self.formatted.take(),
                filtered: std::mem::take(&mut self.ui.filter_applied),
                headers: self.headers,
                transcript: self.transcript,
                tab: self.ui.response_tab.take(),
                follow: self.follow_stream,
            });
        }
        self.ui.response_tab = None;
    }
    pub(super) fn restore_request_result(&mut self) {
        if let Some(saved) = self.ui.request_result.take() {
            if self.pending.is_some() || self.har_review.is_some() {
                self.pending = None;
                self.har_review = None;
                if matches!(self.confirm, Some("Import" | "HAR + history")) {
                    self.confirm = None;
                }
            }
            self.response = saved.response;
            self.response_source = saved.source;
            self.formatted = saved.formatted;
            self.ui.filter_applied = saved.filtered;
            self.headers = saved.headers;
            self.transcript = saved.transcript;
            self.ui.response_tab = saved.tab;
            self.follow_stream = saved.follow;
            self.picture = None;
            self.page_info = None;
            self.player = None;
        }
    }
    pub(super) fn show_tool(&mut self, tool: Tool) {
        if self.ui.active_tool != Some(tool) {
            if self.ui.active_tool == Some(Tool::Workspace) {
                self.git_ui.settings = false;
            }
            self.restore_request_result();
        }
        if tool != Tool::Sync {
            self.git_ui.visible = false;
        }
        let name = if tool == Tool::Manage {
            self.ui.collection.clone()
        } else {
            String::new()
        };
        if tool != Tool::Home
            && !self
                .ui
                .tools
                .iter()
                .any(|t| t.tool == tool && t.name == name)
        {
            self.ui.tools.push(tabs::OpenTool {
                tool,
                name,
                section: self.ui.manage_section,
                scope: None,
            });
        }
        if tool == Tool::Environment {
            self.ui.environment_collection = Some(self.ui.collection.clone());
        }
        self.ui.response_expanded = false;
        if self.ui.active_tool == Some(Tool::Home) {
            self.home.return_from = Some(tool);
        }
        self.ui.active_tool = Some(tool);
        self.ui.drawer = None;
        self.menu_open = false;
        self.row_mode = false;
        self.row = None;
        self.panel = match tool {
            Tool::Environment => 4,
            Tool::Import => 5,
            Tool::Settings if (2..=4).contains(&self.ui.settings_section) => 6,
            Tool::Settings => 9,
            Tool::Manage if self.ui.manage_section == 1 => 3,
            _ => self.ui.request_panel,
        };
        self.collections.page = match tool {
            Tool::Workspace => Some(collection_ui::Page::Workspace),
            Tool::Collections => Some(collection_ui::Page::Collections),
            Tool::Manage => Some(collection_ui::Page::Manage),
            _ => None,
        };
    }

    pub(super) fn return_to_request(&mut self) {
        if self.ui.active_tool == Some(Tool::Workspace) {
            self.git_ui.settings = false;
        }
        if self.ui.active_tool == Some(Tool::Sync) {
            self.git_ui.visible = false;
        }
        self.home.return_from = None;
        if self.ui.active_tool.take().is_some() {
            self.restore_request_result();
            self.panel = self.ui.request_panel;
            self.collections.page = None;
            self.auth_ui = Default::default();
            self.ui.cookie_preview = None;
            self.picker = self
                .ui
                .parked_picker
                .take()
                .map(|(picker, panel, rows, row)| {
                    self.panel = panel;
                    self.row_mode = rows;
                    self.row = row;
                    picker
                });
        }
        self.ui.drawer = None;
    }

    pub(super) fn sidebar_status(&self, index: usize, cx: &App) -> Option<&str> {
        if index == self.data.selected && self.previous_method(cx).is_some() {
            return None;
        }
        let request = self.data.requests.get(index)?;
        self.data
            .latest_response(request, self.data.active_environment(request), true)
            .filter(|entry| {
                entry.request.method == request.method
                    && entry.request.url == request.url
                    && entry.request.query == request.query
            })
            .map(|entry| entry.response.status.as_str())
    }

    pub(super) fn navigate(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.ui.script_help.is_some() && self.exit_prompt.is_none() {
            match action {
                "Script topic" => self.ui.script_topic = index,
                "Script help" | "Dismiss panel" => self.close_script_help(cx),
                _ => {}
            }
            return Ok(());
        }
        if self.clone_dialog_open() {
            return self.clone_dialog_action(action, index, window, cx);
        }
        if self.workspace_dialog_open() {
            if self.dialog {
                return Ok(());
            }
            if action == "Cancel" && self.job.is_some() {
                return self.act(action, index, window, cx);
            }
            if self.job.is_some() {
                return Ok(());
            }
            if matches!(
                action,
                "Workspace:cancel"
                    | "Workspace:new-options"
                    | "Workspace:new-git"
                    | "Workspace:create"
                    | "Collection:browse"
            ) {
                return self.collection_action(action, index, window, cx);
            }
            return Ok(());
        }
        if action.starts_with("Dock:")
            || action == "Workspace:connect"
            || (!self.git_ui.dock.is_empty()
                && matches!(
                    action,
                    "Collection:account"
                        | "Collection:options"
                        | "Collection:switch-account"
                        | "Collection:disconnect"
                        | "Collection:github"
                        | "Collection:gitlab"
                        | "Collection:another"
                        | "Collection:repository"
                        | "Collection:search"
                        | "Collection:page"
                ))
        {
            return self.dock_action(action, index, window, cx);
        }
        if !self.git_ui.dock.is_empty() && action != "Cancel" && action != "Collection:browse" {
            self.close_git_dock();
        }
        self.save_workspace_draft();
        if self.ui.active_tool == Some(Tool::Home) && action == "Close tab" {
            if self.home.take_menu().is_none() {
                self.return_to_request();
            }
            return Ok(());
        }
        if self.ui.active_tool == Some(Tool::Manage)
            && self.ui.manage_section == 2
            && !action.starts_with("Var:")
            && !matches!(
                action,
                "Cancel" | "Dismiss panel" | "Tree:cancel" | "Tree:apply"
            )
        {
            self.apply_variable(window, cx)?;
            self.check_bulk_variables(cx)?;
        }
        if action == "Home" || action.starts_with("Home:") {
            return self.home_action(action, index, window, cx);
        }
        if matches!(
            action,
            "Send" | "Send raw query" | "Duplicate" | "Delete" | "Open URL" | "Request options"
        ) && !self.request_visible()
        {
            return Err("Open a request first".into());
        }
        if action == "Close tab" && self.ui.active_tool.is_none() && !self.selected_tab_open() {
            return Ok(());
        }
        if action == "Confirm action" {
            let confirmed = self.delete_prompt().ok_or("Nothing to confirm")?;
            return self.navigate(confirmed, 0, window, cx);
        }
        if self.delete_prompt().is_some() && action != "Cancel" && self.confirm != Some(action) {
            return Err("Confirm or cancel the pending action.".into());
        }
        if self.ui.drawer == Some("Search commands") && action != "Search commands" {
            self.palette_close(window);
        }
        if action == "Expand response" {
            self.ui.response_expanded = !self.ui.response_expanded;
            self.ui.drawer = None;
            if self.ui.response_expanded {
                if let Some((_, _, editor)) = &self.response_editor {
                    editor.read(cx).focus_handle(cx).focus(window);
                }
            }
            return Ok(());
        }
        if action == "Find response" {
            if let Some((_, _, editor)) = &self.response_editor {
                let focus = editor.read(cx).focus_handle(cx);
                focus.focus(window);
                focus.dispatch_action(&gpui_component::input::Search, window, cx);
            }
            return Ok(());
        }
        if action == "Back to collections" && self.ui.active_tool == Some(Tool::History) {
            self.return_to_request();
            return Ok(());
        }
        if action == "Import section" && self.ui.active_tool == Some(Tool::Import) {
            if !self.command_enabled(action, index) || self.env_review.is_some() {
                return Err("Finish or cancel the import review first.".into());
            }
            if self.ui.import_section != index {
                self.restore_request_result();
                self.confirm = None;
                self.ui.drawer = None;
                self.ui.import_section = index;
            }
            return Ok(());
        }
        if action == "Collection:tools" {
            return self.tree_action("Tree:menu", index, window, cx);
        }
        if action == "Collection:menu" {
            return self.tree_action("Tree:create", index, window, cx);
        }
        if action.starts_with("Var:")
            && self.ui.active_tool == Some(Tool::Manage)
            && self.ui.manage_section == 2
        {
            return self.variable_action(action, index, window, cx);
        }
        if action.starts_with("Cookie:")
            && self.ui.active_tool == Some(Tool::Manage)
            && self.ui.manage_section == 3
        {
            return self.cookie_action(action, index, window, cx);
        }
        if action.starts_with("Manage:") {
            self.tree.popup = None;
            return self.manage_action(action, index, window, cx);
        }
        if action.starts_with("Row:") {
            return self.row_command(action, index, window, cx);
        }
        if matches!(
            action,
            "Restore backup"
                | "Workspace:open"
                | "Collection:reload"
                | "Rename collection"
                | "Rename folder"
                | "Move folder"
                | "Delete folder"
                | "Delete collection"
                | "Workspace:clone"
                | "Collection:open"
                | "Collection:submit"
                | "Clear history"
        ) {
            self.clear_undo();
        }
        if !action.starts_with("Tree:") {
            self.tree.popup = None;
        }
        if action.starts_with("EnvUI:") {
            return self.environment_ui_action(action, index, window, cx);
        }
        if action.starts_with("ReqNet:") {
            return self.request_network_action(action, index, window, cx);
        }
        if action.starts_with("StorageUI:") {
            return self.storage_settings_action(action, index, window, cx);
        }
        if action.starts_with("Appearance:") {
            return self.appearance_action(action, index, window, cx);
        }
        if action.starts_with("SettingsUI:") {
            return self.settings_action(action, index, window, cx);
        }
        if action.starts_with("Tree:") {
            return self.tree_action(action, index, window, cx);
        }
        if action == "Exit" {
            return window_menu::request_close(window);
        }
        if action == "Env collection" {
            let name = self
                .collection_names()
                .get(index)
                .cloned()
                .ok_or("Collection closed")?;
            return self.choose_environment_collection(name, window, cx);
        }
        if action == "Open collection" {
            let name = self
                .collection_names()
                .get(index)
                .ok_or("Collection closed")?
                .clone();
            return self.manage_collection(&name, 2, None, window, cx);
        }
        if action == "Switch request" {
            self.ui.drawer = None;
            return self.navigate("SelectTab", index, window, cx);
        }
        if action == "Switch tool" {
            return self.navigate("Tool", index, window, cx);
        }
        if matches!(action, "Tool" | "Close tool")
            || (action == "Close tab" && self.ui.active_tool.is_some())
        {
            return self.tab_action(action, index, window, cx);
        }
        if matches!(action, "Workspace:add" | "Workspace:actions") {
            self.menu_open = false;
            self.ui.drawer = (self.ui.drawer != Some(action)
                || self.collections.workspace_actions != index)
                .then_some(action);
            self.collections.workspace_actions = index;
            return Ok(());
        }
        if matches!(self.ui.drawer, Some("Workspace:add" | "Workspace:actions")) {
            self.ui.drawer = None;
        }
        if action == "Dismiss panel" && self.ui.examples.is_some() {
            self.toggle_examples(window, cx);
            return Ok(());
        }
        if action == "Dismiss panel" {
            if self.ui.drawer == Some("Search commands") {
                self.palette_close(window);
            }
            self.ui.drawer = None;
            self.tree.popup = None;
            return Ok(());
        }
        if matches!(
            action,
            "Auth mode" | "Auth types" | "Workspace switch" | "Environment switch" | "Tab list"
        ) {
            if !self.command_enabled(action, index) {
                return Err("Finish the active operation first".into());
            }
            if action == "Workspace switch" {
                self.load_workspace_list();
            }
            self.menu_open = false;
            self.ui.drawer = (self.ui.drawer != Some(action)).then_some(action);
            return Ok(());
        }
        if matches!(
            self.ui.drawer,
            Some(
                "Workspace switch" | "Environment switch" | "Tab list" | "Auth mode" | "Auth types"
            )
        ) && action != "Search commands"
        {
            self.ui.drawer = None;
        }
        if action == "Settings" || action == "Shortcuts" || action == "Network" {
            return self.navigate(
                "Settings section",
                match action {
                    "Network" => 2,
                    "Shortcuts" => 6,
                    _ => self.ui.settings_section.max(1),
                },
                window,
                cx,
            );
        }
        if action == "Tab" && index == 6 {
            return self.navigate("Settings section", 2, window, cx);
        }
        if action == "Tab" && matches!(index, 0..=3 | 8 | 10 | 11) && !self.selected_tab_open() {
            return Err("Open a request first".into());
        }
        if action == "Tab" && index == 9 && self.ui.active_tool != Some(Tool::Settings) {
            self.ui.settings_section = self.ui.settings_section.max(1);
        }
        if action == "Sync Changes" {
            return if self.ui.active_tool == Some(Tool::Sync) {
                Ok(())
            } else {
                self.navigate("Git:toggle", 0, window, cx)
            };
        }
        if action == "Runner" || (matches!(action, "Jump" | "Tab") && index == 7) {
            if !self.command_enabled("Runner", 0) {
                return Err("Finish the current operation before opening Runner".into());
            }
            if self.ui.active_tool != Some(Tool::Runner) {
                model::validate_folder_depth(&self.fields[7].read(cx).value())?;
                self.capture(cx);
            }
            self.check_auth_switch(cx)?;
            self.show_tool(Tool::Runner);
            self.picker = None;
            self.confirm = None;
            return Ok(());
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
            "Search commands" | "Send options" | "Request options" | "Import files"
            | "Protocol" | "Change type" | "Custom method" | "Apply method"
            | "Response options" | "Mode" | "Choose method" | "Script examples" | "Script help"
            | "Script sample" | "Script group" | "Script actions" => {
                if !self.command_enabled(action, index) {
                    return Err(if self.dialog {
                        "Finish or cancel the Windows file dialog.".into()
                    } else {
                        "Wait for the current operation or cancel it".into()
                    });
                }
                match action {
                    "Search commands" => self.palette_open(window, cx),
                    "Script help" => self.open_script_help(window, cx),
                    "Script examples" => self.toggle_examples(window, cx),
                    "Script sample" => self.select_example(index, window, cx),
                    "Script group" => self.fold_examples(index),
                    "Custom method" => {
                        if self.message == METHOD_ERROR {
                            self.message.clear();
                        }
                        let current = self.fields[8].read(cx).value();
                        let value = if METHODS.contains(&current.as_str()) {
                            ""
                        } else {
                            current.as_str()
                        };
                        let draft = Self::editor(8, value, "e.g. PROPFIND", window, cx);
                        draft.read(cx).focus_handle(cx).focus(window);
                        self.ui.custom_method = Some(draft);
                        self.ui.drawer = Some(action);
                    }
                    "Choose method" | "Apply method" => {
                        let method = if action == "Apply method" {
                            if self.ui.drawer != Some("Custom method") {
                                return Err("Open Custom method first".into());
                            }
                            let draft = self
                                .ui
                                .custom_method
                                .as_ref()
                                .ok_or("Missing method")?
                                .read(cx)
                                .value();
                            reqwest::Method::from_bytes(draft.trim().as_bytes())
                                .map_err(|_| METHOD_ERROR)?
                                .to_string()
                        } else {
                            METHODS.get(index).ok_or("Unknown HTTP method")?.to_string()
                        };
                        model::validate_folder_depth(&self.fields[7].read(cx).value())?;
                        self.fields[8].update(cx, |field, cx| field.set_value(method, window, cx));
                        self.capture(cx);
                        self.ui.drawer = None;
                    }
                    _ => {
                        self.ui.drawer = (self.ui.drawer != Some(action)).then_some(action);
                        if self.ui.drawer.is_some() {
                            self.menu_open = false;
                        }
                    }
                }
                return Ok(());
            }
            _ => {}
        }

        let active = self.ui.active_tool;
        if active.is_none() && matches!(self.panel, 0..=3 | 8 | 10 | 11) {
            self.ui.request_panel = self.panel;
        }
        if matches!(
            action,
            "Tab"
                | "Select"
                | "SelectTab"
                | "New"
                | "Open"
                | "Close tab"
                | "Duplicate"
                | "Collection:select"
                | "Runner open request"
                | "Close request"
                | "Workspace:menu"
                | "Collection:menu"
                | "Collection:manage"
                | "Collection:tools"
                | "History panel"
                | "Console"
                | "About"
                | "Settings section"
                | "Collection:create"
                | "Workspace:new"
                | "Workspace:open"
                | "Workspace:recent"
                | "Git:toggle"
                | "Git:quick"
                | "Manage section"
        ) {
            self.check_auth_switch(cx)?;
        }
        if action == "Tab"
            && index == 4
            && active.is_none()
            && self.picker.as_ref().is_some_and(|p| p.completion.is_none())
        {
            self.ui.parked_picker = self
                .picker
                .take()
                .map(|picker| (picker, self.panel, self.row_mode, self.row));
        }
        if matches!(
            action,
            "History panel" | "Console" | "About" | "Settings section" | "Manage section"
        ) {
            if !self.command_enabled(action, index) {
                return Err("Finish the active operation first".into());
            }
            self.capture(cx);
            self.confirm = None;
            self.picker = None;
            let tool = match action {
                "History panel" => Tool::History,
                "Console" => Tool::Console,
                "Manage section" => {
                    if active != Some(Tool::Manage) {
                        self.collection_action("Collection:manage", 0, window, cx)?;
                    }
                    self.auth_ui = Default::default();
                    self.ui.manage_section = index;
                    Tool::Manage
                }
                _ => {
                    self.ui.settings_section = if action == "About" { 7 } else { index.max(1) };
                    if self.ui.settings_section == 5 || active != Some(Tool::Settings) {
                        self.storage_settings = Default::default();
                    }
                    self.settings_select(window, cx);
                    Tool::Settings
                }
            };
            self.show_tool(tool);
            if action == "Manage section" && index == 1 {
                self.open_auth_editor(window, cx)?;
            }
            return Ok(());
        }
        let resume = active.is_some()
            && matches!(action, "Select" | "SelectTab")
            && self.data.selected == index;
        let closing_request = (action == "Close tab"
            || action == "Close request" && index == self.data.selected)
            && self.request_visible();
        self.act(action, index, window, cx)?;
        if closing_request {
            self.ui.drawer = None;
            self.picker = None;
            return self.resume_tab(window, cx);
        }
        if matches!(action, "Select" | "SelectTab") && self.data.selected == index {
            self.ensure_request_tab();
            if action == "SelectTab" && matches!(active, Some(Tool::Workspace | Tool::Environment))
            {
                self.tree.reveal = true;
            }
        }
        if action == "Git:toggle" && !self.git_ui.visible && active == Some(Tool::Sync) {
            return self.tab_action("Close tab", 0, window, cx);
        }
        if action == "Collection:submit"
            && self.collections.page.is_none()
            && self.ui.active_tool == Some(Tool::Workspace)
        {
            self.return_to_request();
        }
        if action == "Tab" && !matches!(index, 4 | 5 | 6 | 9) {
            self.return_to_request();
            self.panel = index;
            self.ui.request_panel = index;
        }
        if matches!(
            action,
            "Select"
                | "SelectTab"
                | "New"
                | "Duplicate"
                | "Collection:select"
                | "Runner open request"
        ) {
            self.return_to_request();
        }
        if action == "Collection:close" {
            self.return_to_request();
        }
        if let Some(tool) = match action {
            "Tab" => match index {
                4 => Some(Tool::Environment),
                5 => Some(Tool::Import),

                9 => Some(Tool::Settings),
                _ => None,
            },
            "Collection:create" => Some(Tool::Collections),
            "Collection:manage" | "Auth setup" => Some(Tool::Manage),
            "Collection:import" => Some(Tool::Import),
            "Workspace:menu" if self.collections.page.is_some() => Some(Tool::Workspace),
            "Env apply" if self.panel == 4 => Some(Tool::Environment),
            _ => None,
        } {
            self.show_tool(tool);
        }
        if active.is_some()
            && matches!(
                action,
                "Load test"
                    | "Import"
                    | "Delete collection"
                    | "Collection:submit"
                    | "Collection:reload"
            )
            && self.collections.page.is_none()
            && matches!(self.panel, 0 | 8)
        {
            let panel = self.panel;
            self.return_to_request();
            self.panel = panel;
        }
        if self.ui.drawer == Some("Search commands") && action != "Insomnium menu" {
            self.ui.drawer = None;
        }
        if matches!(
            action,
            "Tab"
                | "Select"
                | "SelectTab"
                | "New"
                | "Open"
                | "Collection:import"
                | "Collection:switch"
        ) {
            self.ui.runner_picker = None;
        }
        if matches!(
            action,
            "Select" | "SelectTab" | "New" | "Duplicate" | "Send" | "Send raw query"
        ) && self.request_visible()
        {
            self.note_request();
        }
        self.after_action(action, window, cx);
        if action == "New" && self.request_visible() {
            self.start_name(window, cx);
        }
        if matches!(
            action,
            "Tab" | "Select" | "SelectTab" | "History" | "New" | "Open" | "Git:toggle" | "Git:diff"
        ) {
            if self.ui.active_tool.is_none() {
                self.collections.page = None;
            }
        }
        if matches!(
            action,
            "Tab" | "Select" | "SelectTab" | "Close tab" | "Body type" | "Choose protocol"
        ) {
            self.ui.drawer = None;
        }
        if resume {
            return Ok(());
        }
        if matches!(
            action,
            "Preview"
                | "Raw"
                | "Raw headers"
                | "Header text"
                | "Response cookies"
                | "Test Results"
                | "Response variables"
                | "Timeline"
        ) {
            self.ui.drawer = None;
            self.response_scroll.set_offset(point(px(0.), px(0.)));
        }
        if matches!(
            action,
            "Media" | "Sent" | "Timeline" | "Response cookies" | "Raw"
        ) {
            self.ui.filter_applied = false;
        }
        match action {
            "Response cookies" | "Timeline" | "Raw" | "Test Results" | "Response variables"
            | "Header text" => self.ui.response_tab = Some(action),
            "Preview" | "Raw headers" | "Format" | "Media" | "Sent" | "History" | "Select"
            | "SelectTab" | "Close tab" | "New" | "Duplicate" | "Send" | "Send raw query" => {
                self.ui.response_tab = None
            }
            _ => {}
        }
        Ok(())
    }
}
