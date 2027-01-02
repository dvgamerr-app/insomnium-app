use super::Client;
use accesskit::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Node, NodeId, Orientation,
    Rect, Role, TreeId, TreeInfo, TreeUpdate,
};
use accesskit_windows::SubclassingAdapter;
use gpui::{prelude::*, *};
use gpui_component::ActiveTheme;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use tokio::sync::mpsc;
use windows::Win32::Foundation::HWND;

const ROOT: NodeId = NodeId(0);
const DIVIDER: NodeId = NodeId(91);
const STATUS: NodeId = NodeId(92);
const AUTH_STATUS: NodeId = NodeId(93);
const REQUEST_URL: NodeId = NodeId(10);
const RESPONSE: NodeId = NodeId(90);
const FIELDS: [&str; 73] = [
    "Request body",
    "Request headers",
    "Query parameters",
    "Authentication",
    "Environment",
    "Import data",
    "Request name",
    "Folder",
    "HTTP method",
    "Request URL",
    "Response filter",
    "Response page",
    "Collection folder",
    "Network",
    "Token endpoint",
    "Client ID",
    "Client secret",
    "Scope",
    "Runner settings",
    "Search requests",
    "Private environment",
    "Refresh token",
    "Authorization code",
    "Redirect URI",
    "PKCE verifier",
    "Git clone URL",
    "Test script",
    "Collection",
    "Named environment",
    "Environment overrides",
    "Group variables",
    "New group name",
    "Cookie",
    "Message",
    "Signing settings",
    "Authorization URL",
    "Operation name",
    "Variables",
    "Schema type",
    "Schema document",
    "Collection name",
    "Subject token",
    "Token type",
    "Audience",
    "Username",
    "Password",
    "Network defaults",
    "Row value",
    "Token prefix",
    "Input name",
    "Prompt value",
    "Search tags",
    "Template expression",
    "OAuth resource URI",
    "OAuth Origin",
    "OAuth client authentication method",
    "gRPC message",
    "Search panels",
    "Source Control remote",
    "New branch name",
    "Commit message",
    "Search repositories",
    "GitLab account username",
    "Conflict resolution",
    "Workspace name",
    "Find workspace",
    "Git account username",
    "Request chaining outputs",
    "Variable name",
    "Collection origin",
    "Collection token",
    "Search history",
    "Search examples",
];

struct Snapshot {
    active: bool,
    controls: TreeUpdate,
    rows: Vec<RowSnapshot>,
}
#[derive(PartialEq)]
struct RowSnapshot {
    id: NodeId,
    action: &'static str,
    label: SharedString,
    enabled: bool,
    bounds: Rect,
}
impl RowSnapshot {
    fn node(&self) -> (NodeId, Node) {
        let mut node = Node::new(Role::Button);
        node.set_label(format!("{} · {}", self.action, self.label));
        if self.enabled {
            node.add_action(Action::Focus);
            node.add_action(Action::Click);
        } else {
            node.set_disabled();
        }
        node.set_bounds(self.bounds);
        (self.id, node)
    }
}
struct Activation(Rc<RefCell<Snapshot>>);
impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let mut snapshot = self.0.borrow_mut();
        snapshot.active = true;
        let mut tree = snapshot.controls.clone();
        tree.nodes
            .extend(snapshot.rows.iter().map(RowSnapshot::node));
        Some(tree)
    }
}
struct Actions(mpsc::Sender<ActionRequest>);
impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.0.try_send(request) {
            eprintln!("Accessibility action queue is full");
        }
    }
}

#[derive(Clone)]
struct Control {
    id: NodeId,
    focus: FocusHandle,
    command: Option<(&'static str, usize)>,
}
#[derive(Default)]
struct Frame {
    active_tab: Option<usize>,
    tab_layout: Option<(Pixels, bool)>,
    menu_open: bool,
    overlay: bool,
    overlay_origin: Option<NodeId>,
    next: u64,
    previous: HashMap<(&'static str, usize, SharedString), Control>,
    current: HashMap<(&'static str, usize, SharedString), Control>,
    rendered: HashMap<NodeId, Control>,
    nodes: Vec<(NodeId, Node)>,
    rows: Vec<(Control, SharedString, bool)>,
    availability: (bool, bool),
    positions: HashMap<(&'static str, usize), usize>,
    layout: Option<(Bounds<Pixels>, Point<Pixels>, Pixels, f32)>,
    scroll: UniformListScrollHandle,
    focus: Option<NodeId>,
    prior: Option<Control>,
    last_focus: Option<NodeId>,
    reveal: Option<Bounds<Pixels>>,
    panes: HashMap<&'static str, (ScrollHandle, FocusHandle)>,
}

impl Frame {
    fn tree(&mut self) -> TreeUpdate {
        self.last_focus = self.focus;
        self.reveal = None;
        let mut root = Node::new(Role::Window);
        root.set_label("Insomnium");
        for (id, _) in &self.nodes {
            root.push_child(*id)
        }
        for (control, _, _) in &self.rows {
            root.push_child(control.id);
        }
        let mut nodes = std::mem::take(&mut self.nodes);
        nodes.push((ROOT, root));
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus: self.focus.take().unwrap_or(ROOT),
        }
    }
}

#[derive(Clone)]
pub struct Accessibility {
    frame: Rc<RefCell<Frame>>,
    tree: Rc<RefCell<Snapshot>>,
    divider: FocusHandle,
    adapter: Rc<RefCell<SubclassingAdapter>>,
}

impl Accessibility {
    pub fn new(window: &Window, cx: &mut Context<Client>) -> Self {
        let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window)
            .expect("native window")
            .as_raw()
        else {
            unreachable!()
        };
        let tree = Rc::new(RefCell::new(Snapshot {
            active: false,
            controls: Frame::default().tree(),
            rows: Vec::new(),
        }));
        let (tx, mut rx) = mpsc::channel(64);
        let adapter = SubclassingAdapter::new(
            HWND(raw.hwnd.get() as _),
            Activation(tree.clone()),
            Actions(tx),
        );
        cx.spawn_in(window, async move |this, cx| {
            while let Some(request) = rx.recv().await {
                if this
                    .update_in(cx, |app, window, cx| {
                        let control = {
                            let frame = app.accessibility.frame.borrow();
                            if let Some(control) = frame.rendered.get(&request.target_node) {
                                control.clone()
                            } else if let Some((index, (control, _, _))) = frame
                                .rows
                                .iter()
                                .enumerate()
                                .find(|(_, (control, _, enabled))| {
                                    *enabled && control.id == request.target_node
                                })
                            {
                                frame.scroll.scroll_to_item(index, ScrollStrategy::Top);
                                control.clone()
                            } else {
                                return;
                            }
                        };
                        match (request.action, control.command) {
                            (Action::Focus, _) => {
                                app.accessibility.frame.borrow_mut().last_focus = None;
                                control.focus.focus(window);
                            }
                            (Action::SetValue, _) if control.id == DIVIDER && !app.dialog => {
                                let Some(ActionData::NumericValue(value)) = request.data else {
                                    return;
                                };
                                if !(30.0..=70.0).contains(&value) {
                                    return;
                                }
                                app.data.preferences.split = value.round() as u8;
                                app.schedule_save(cx);
                            }
                            (Action::Expand | Action::Collapse, Some(("Insomnium menu", 0))) => {
                                if app.menu_open != (request.action == Action::Expand) {
                                    return app.dispatch("Insomnium menu", 0, window, cx);
                                }
                            }
                            (Action::Click, Some((action, index))) => {
                                control.focus.focus(window);
                                return app.dispatch(action, index, window, cx);
                            }
                            _ => return,
                        }
                        cx.notify()
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            frame: Default::default(),
            tree,
            divider: cx.focus_handle().tab_stop(true),
            adapter: Rc::new(RefCell::new(adapter)),
        }
    }

    pub(super) fn focused_command(&self) -> Option<(&'static str, usize)> {
        self.frame.borrow().prior.as_ref()?.command
    }

    pub(super) fn focus_row(&self, action: &'static str, index: usize, window: &mut Window) {
        let handle = self
            .frame
            .borrow()
            .rows
            .iter()
            .find(|(c, _, _)| c.command == Some((action, index)))
            .map(|(c, _, _)| c.focus.clone());
        if let Some(handle) = handle {
            handle.focus(window);
        }
    }
    pub(super) fn exit_command(&self, window: &Window) -> Option<&'static str> {
        self.frame
            .borrow()
            .rendered
            .values()
            .find(|c| c.focus.is_focused(window))?
            .command
            .map(|(action, _)| action)
    }

    pub(super) fn exit_tab(&self, reverse: bool, window: &mut Window) {
        let frame = self.frame.borrow();
        let order = ["Exit:cancel", "Exit:discard", "Exit:save"];
        let control = |action| {
            frame
                .rendered
                .values()
                .find(|c| c.command == Some((action, 0)))
        };
        let i = order
            .iter()
            .position(|action| control(*action).is_some_and(|c| c.focus.is_focused(window)))
            .unwrap_or(0);
        if let Some(next) = control(order[(i + if reverse { 2 } else { 1 }) % order.len()]) {
            next.focus.focus(window);
        }
    }

    pub(super) fn clone_tab(&self, reverse: bool, window: &mut Window) {
        let frame = self.frame.borrow();
        let mut controls = frame
            .nodes
            .iter()
            .filter_map(|(id, _)| frame.rendered.get(id))
            .filter(|c| match c.command {
                Some((action, _)) => {
                    action.starts_with("Clone:")
                        || action.starts_with("Collection:")
                        || action == "Cancel"
                }
                None => matches!(c.id, NodeId(13 | 26 | 62 | 63)),
            })
            .collect::<Vec<_>>();
        if reverse {
            controls.reverse();
        }
        if let Some(next) = controls
            .iter()
            .position(|c| c.focus.is_focused(window))
            .and_then(|i| controls.get(i + 1))
            .or_else(|| controls.first())
        {
            next.focus.focus(window);
        }
    }

    pub(super) fn focus_repository(&self, index: usize, window: &mut Window) {
        if let Some(row) = self
            .frame
            .borrow()
            .rendered
            .values()
            .find(|c| c.command == Some(("Collection:repository", index)))
        {
            row.focus.focus(window);
        }
    }

    pub(super) fn workspace_dialog_tab(&self, reverse: bool, window: &mut Window) {
        let frame = self.frame.borrow();
        let order = |control: &Control| match control.command {
            Some(("Workspace:cancel", 1)) => 0,
            None if control.id == NodeId(65) => 1,
            Some(("Workspace:new-options", _)) => 2,
            None if control.id == NodeId(13) => 3,
            Some(("Collection:browse", _)) => 4,
            Some(("Workspace:new-git", _)) => 5,
            Some(("Workspace:cancel", 0)) => 6,
            Some(("Workspace:create", _)) => 7,
            _ => 8,
        };
        let mut controls: Vec<_> = frame.rendered.values().filter(|c| order(c) < 8).collect();
        controls.sort_by_key(|c| order(c));
        if reverse {
            controls.reverse();
        }
        if let Some(next) = controls
            .iter()
            .position(|c| c.focus.is_focused(window))
            .and_then(|i| controls.get(i + 1))
            .or_else(|| controls.first())
        {
            next.focus.focus(window);
        }
    }

    pub fn focus_menu(&self, window: &mut Window) {
        let focus = self
            .frame
            .borrow()
            .rendered
            .values()
            .find(|control| control.command == Some(("Insomnium menu", 0)))
            .map(|control| control.focus.clone());
        if let Some(focus) = focus {
            focus.focus(window);
        }
    }

    pub fn begin(&self, menu_open: bool, dialog: bool, overlay: bool, window: &Window) {
        let mut frame = self.frame.borrow_mut();
        frame.menu_open = menu_open;
        if overlay && !frame.overlay {
            frame.overlay_origin = frame
                .rendered
                .values()
                .find(|c| c.focus.is_focused(window))
                .map(|c| c.id);
        }
        frame.overlay = overlay;
        let Frame {
            previous, current, ..
        } = &mut *frame;
        std::mem::swap(previous, current);
        current.clear();
        frame.prior = if dialog {
            None
        } else {
            frame
                .rendered
                .values()
                .chain(frame.rows.iter().map(|(control, _, _)| control))
                .find(|c| c.focus.is_focused(window))
                .cloned()
        };
        frame.rendered.clear();
        frame.nodes.clear();
        frame.focus = None;
    }

    pub fn finish(&self, root: Div) -> Div {
        let frame = self.frame.clone();
        let tree = self.tree.clone();
        let adapter = self.adapter.clone();
        root.on_children_prepainted(move |_, window, cx| {
            let mut state = frame.borrow_mut();
            if state.focus.is_none()
                && let Some((control, _, _)) = state
                    .rows
                    .iter()
                    .find(|(c, _, enabled)| *enabled && c.focus.is_focused(window))
            {
                state.focus = Some(control.id);
            }
            if state.overlay && state.focus.is_none() {
                if let Some(cancel) = state
                    .rendered
                    .values()
                    .find(|c| c.command == Some(("Exit:cancel", 0)))
                    .or_else(|| {
                        state
                            .rendered
                            .values()
                            .find(|c| c.command == Some(("Cancel", 2)))
                    })
                {
                    let focus = cancel.focus.clone();
                    window.defer(cx, move |window, _| focus.focus(window));
                }
            } else if !state.overlay
                && let Some(origin) = state.overlay_origin.take()
            {
                if let Some(next) = state
                    .rendered
                    .get(&origin)
                    .or_else(|| state.rendered.get(&REQUEST_URL))
                {
                    let focus = next.focus.clone();
                    window.defer(cx, move |window, _| focus.focus(window));
                }
            } else if let Some(previous) = state.prior.take()
                && state.focus.is_none()
                && let Some(next) = state
                    .rendered
                    .get(&previous.id)
                    .or_else(|| state.rendered.get(&REQUEST_URL))
            {
                let target = next.focus.clone();
                let frame = frame.clone();
                window.defer(cx, move |window, _| {
                    if frame.borrow().focus.is_none() && previous.focus.is_focused(window) {
                        target.focus(window);
                    }
                });
            }
            if !state.overlay
                && state.focus.is_none()
                && let Some(new) = state
                    .rendered
                    .values()
                    .find(|c| c.command == Some(("New", 0)))
            {
                let focus = new.focus.clone();
                let frame = frame.clone();
                window.defer(cx, move |window, _| {
                    if frame.borrow().focus.is_none() {
                        focus.focus(window);
                    }
                });
            }
            let scroll = state.scroll.0.borrow().base_handle.clone();
            let bounds = scroll.bounds();
            let offset = scroll.offset();
            // Use the measured list extent so pixel rounding cannot accumulate across virtual rows.
            let height = state
                .scroll
                .0
                .borrow()
                .last_item_size
                .map_or(px(0.), |size| {
                    size.contents.height / state.rows.len().max(1) as f32
                });
            let layout = (bounds, offset, height, window.scale_factor());
            let changed = state.layout != Some(layout);
            state.layout = Some(layout);
            let mut rows = Vec::new();
            if changed {
                rows.reserve_exact(state.rows.len());
                for (i, (control, label, enabled)) in state.rows.iter().enumerate() {
                    let origin = bounds.origin + point(px(0.), offset.y + height * i);
                    rows.push(RowSnapshot {
                        id: control.id,
                        action: control.command.unwrap().0,
                        label: label.clone(),
                        enabled: *enabled,
                        bounds: Self::screen_bounds(
                            &Bounds::new(origin, size(bounds.size.width, height)),
                            window,
                        ),
                    });
                }
            }
            let adapter = adapter.clone();
            let tree = tree.clone();
            let frame = frame.clone();
            cx.defer(move |_| {
                // Deferred menus register their controls after the root's prepaint callback.
                let next = frame.borrow_mut().tree();
                // Keep the virtual list separate so panel changes never move thousands of nodes.
                let mut snapshot = tree.borrow_mut();
                let previous = std::mem::replace(&mut snapshot.controls, next);
                if changed {
                    std::mem::swap(&mut snapshot.rows, &mut rows);
                }
                drop(snapshot);
                let events = adapter.borrow_mut().update_if_active(|| {
                    let snapshot = tree.borrow();
                    let current = &snapshot.controls;
                    let mut nodes: Vec<_> = current
                        .nodes
                        .iter()
                        .enumerate()
                        .filter_map(|(i, item)| {
                            (previous.nodes.get(i) != Some(item)).then(|| item.clone())
                        })
                        .collect();
                    if changed {
                        nodes.extend(snapshot.rows.iter().enumerate().filter_map(|(i, item)| {
                            (rows.get(i) != Some(item)).then(|| item.node())
                        }));
                    }
                    TreeUpdate {
                        nodes,
                        tree: None,
                        tree_id: current.tree_id,
                        focus: current.focus,
                    }
                });
                if let Some(events) = events {
                    events.raise()
                }
            })
        })
    }

    pub fn status(&self, message: &str) -> Div {
        self.status_node(STATUS, message)
    }
    pub fn auth_status(&self, message: String) -> Div {
        self.status_node(AUTH_STATUS, &message).child(message)
    }
    fn status_node(&self, id: NodeId, message: &str) -> Div {
        let frame = self.frame.clone();
        let mut status = Node::new(Role::Status);
        status.set_label(message.to_owned());
        status.set_live(accesskit::Live::Polite);
        div().on_children_prepainted(move |bounds, window, _| {
            if let Some(bounds) = bounds.first() {
                let mut node = status.clone();
                node.set_bounds(Self::screen_bounds(bounds, window));
                frame.borrow_mut().nodes.push((id, node));
            }
        })
    }

    fn screen_bounds(b: &Bounds<Pixels>, window: &Window) -> Rect {
        let scale = window.scale_factor() as f64;
        let coord = |p: Pixels| f32::from(p) as f64 * scale;
        Rect {
            x0: coord(b.left()),
            y0: coord(b.top()),
            x1: coord(b.right()),
            y1: coord(b.bottom()),
        }
    }

    fn measure(&self, control: Control, label: String, role: Role, enabled: bool) -> Div {
        let mut node = Node::new(role);
        node.set_label(label);
        self.measure_node(control, node, enabled)
    }

    fn measure_node(&self, control: Control, base: Node, enabled: bool) -> Div {
        let frame = self.frame.clone();
        div().on_children_prepainted(move |bounds, window, _| {
            let Some(b) = bounds.first() else { return };
            let mut f = frame.borrow_mut();
            Self::register(&mut f, &control, base.clone(), enabled, b, window);
        })
    }

    fn register(
        f: &mut Frame,
        control: &Control,
        mut node: Node,
        enabled: bool,
        b: &Bounds<Pixels>,
        window: &Window,
    ) {
        if control.command == Some(("Insomnium menu", 0)) {
            node.set_expanded(f.menu_open);
            if enabled {
                node.add_action(if f.menu_open {
                    Action::Collapse
                } else {
                    Action::Expand
                });
            }
        }
        if control.id == RESPONSE {
            node.set_read_only()
        }
        if enabled {
            node.add_action(Action::Focus);
            if control.command.is_some() {
                node.add_action(Action::Click)
            }
        } else {
            node.set_disabled()
        }
        node.set_bounds(Self::screen_bounds(b, window));
        if enabled && control.focus.is_focused(window) {
            if f.last_focus != Some(control.id) {
                f.reveal = Some(*b);
            }
            f.focus = Some(control.id);
        }
        if enabled {
            f.rendered.insert(control.id, control.clone());
        }
        f.nodes.push((control.id, node));
    }

    pub fn active(&self) -> bool {
        self.tree.borrow().active
    }

    pub fn requests(
        &self,
        rows: &[crate::sidebar::Row],
        changed: bool,
        enabled: bool,
        fold_enabled: bool,
        cx: &App,
    ) -> UniformListScrollHandle {
        let mut f = self.frame.borrow_mut();
        if changed || f.rows.len() != rows.len() || f.availability != (enabled, fold_enabled) {
            f.availability = (enabled, fold_enabled);
            let mut old: HashMap<_, _> = f
                .rows
                .drain(..)
                .map(|(c, label, _)| ((c.command, label), c))
                .collect();
            f.positions.clear();
            for (position, row) in rows.iter().enumerate() {
                let command = (row.action, row.index);
                let control = old
                    .remove(&(Some(command), row.label.clone()))
                    .unwrap_or_else(|| {
                        f.next += 1;
                        Control {
                            id: NodeId(100 + f.next),
                            focus: cx.focus_handle().tab_stop(true),
                            command: Some(command),
                        }
                    });
                f.positions.insert(command, position);
                f.rows.push((
                    control,
                    row.label.clone(),
                    if row.action == "Fold" {
                        fold_enabled
                    } else {
                        enabled
                    },
                ));
            }
            f.layout = None;
        }
        f.scroll.clone()
    }

    pub fn tabs_overflow(&self) -> bool {
        self.frame
            .borrow()
            .panes
            .get("tabs")
            .is_some_and(|(handle, _)| handle.max_offset().width > px(0.))
    }
    pub fn tabs(&self, pane: Div, active: Option<usize>, cx: &App) -> Stateful<Div> {
        let pane = self.pane(pane, "tabs", cx);
        let mut frame = self.frame.borrow_mut();
        if frame.active_tab != active {
            frame.active_tab = active;
            if let Some(index) = active {
                frame.panes["tabs"].0.scroll_to_item(index);
            }
        }
        pane
    }
    pub fn pane(&self, pane: Div, id: &'static str, cx: &App) -> Stateful<Div> {
        let frame = self.frame.clone();
        let (scroll, scope) = frame
            .borrow_mut()
            .panes
            .entry(id)
            .or_insert_with(|| (ScrollHandle::new(), cx.focus_handle().tab_stop(false)))
            .clone();
        let handle = scroll.clone();
        pane.track_focus(&scope)
            .on_children_prepainted(move |_, window, cx| {
                let mut state = frame.borrow_mut();
                if id == "tabs" {
                    let width = handle.bounds().size.width;
                    let overflow = handle.max_offset().width > px(0.);
                    let previous = state.tab_layout.replace((width, overflow));
                    let resized = previous.is_some_and(|(old, _)| old != width);
                    let overflow_changed = previous.is_some_and(|(_, old)| old != overflow)
                        || (previous.is_none() && overflow);
                    if resized && let Some(index) = state.active_tab {
                        handle.scroll_to_item(index);
                        window.request_animation_frame();
                    } else if overflow_changed {
                        window.request_animation_frame();
                    }
                }
                let Some(target) = state.reveal.as_mut() else {
                    return;
                };
                if !scope.contains_focused(window, cx) {
                    return;
                }
                let view = handle.bounds();
                let offset = handle.offset();
                let max = handle.max_offset();
                let shift = |start: Pixels, end: Pixels, near: Pixels, far: Pixels| {
                    if start < near || end - start > far - near {
                        near - start
                    } else {
                        (far - end).min(px(0.))
                    }
                };
                let next = point(
                    (offset.x + shift(target.left(), target.right(), view.left(), view.right()))
                        .clamp(-max.width, px(0.)),
                    (offset.y + shift(target.top(), target.bottom(), view.top(), view.bottom()))
                        .clamp(-max.height, px(0.)),
                );
                if next != offset {
                    handle.set_offset(next);
                    target.origin += next - offset;
                    window.request_animation_frame();
                }
                // The outer pane should reveal only the part visible in its nested scroller.
                *target = target.intersect(&view);
            })
            .id(id)
            .track_scroll(&scroll)
    }

    pub fn divider(&self, narrow: bool, split: u8) -> Div {
        // Windows exposes Splitter ranges as read-only.
        let mut node = Node::new(Role::Slider);
        node.set_label("Request panel size");
        node.set_orientation(if !narrow {
            Orientation::Horizontal
        } else {
            Orientation::Vertical
        });
        node.set_min_numeric_value(30.);
        node.set_max_numeric_value(70.);
        node.set_numeric_value(split.into());
        node.set_numeric_value_step(5.);
        node.add_action(Action::SetValue);
        self.measure_node(
            Control {
                id: DIVIDER,
                focus: self.divider.clone(),
                command: None,
            },
            node,
            true,
        )
        .track_focus(&self.divider)
    }

    pub fn response(&self, focus: FocusHandle) -> Div {
        self.measure(
            Control {
                id: RESPONSE,
                focus,
                command: None,
            },
            "Response preview".into(),
            Role::TextInput,
            true,
        )
        .size_full()
    }

    pub fn field(&self, i: usize, focus: FocusHandle, protocol: &str) -> Div {
        let role = if matches!(i, 3 | 16 | 20 | 21 | 22 | 24 | 34 | 41 | 45 | 50 | 70) {
            Role::PasswordInput
        } else {
            Role::TextInput
        };
        self.measure(
            Control {
                id: NodeId(i as u64 + 1),
                focus,
                command: None,
            },
            match (protocol, i) {
                ("Workspace", 12) => "Workspace folder",
                ("gRPC", 1) => "gRPC metadata",
                ("gRPC", 2) => "gRPC schema and policy",
                _ => FIELDS[i],
            }
            .into(),
            role,
            !self.frame.borrow().overlay || protocol == "Workspace" || (58..=66).contains(&i),
        )
        .w_full()
    }

    pub fn environment_import_field(
        &self,
        index: usize,
        focus: FocusHandle,
        name: String,
        masked: bool,
    ) -> Div {
        self.measure(
            Control {
                id: NodeId((1 << 63) | index as u64),
                focus,
                command: None,
            },
            name,
            if masked {
                Role::PasswordInput
            } else {
                Role::TextInput
            },
            !self.frame.borrow().overlay,
        )
        .w_full()
    }

    pub fn button(
        &self,
        action: &'static str,
        index: usize,
        label: SharedString,
        enabled: bool,
        cx: &Context<Client>,
    ) -> Stateful<Div> {
        let name = if action == label.as_ref() {
            action.to_owned()
        } else {
            format!("{action} · {label}")
        };
        self.button_with_name(action, index, label, name, enabled, cx)
    }

    pub fn button_with_name(
        &self,
        action: &'static str,
        index: usize,
        label: SharedString,
        name: String,
        enabled: bool,
        cx: &Context<Client>,
    ) -> Stateful<Div> {
        let stable = matches!(
            action,
            "Grant"
                | "Renderer"
                | "Refresh on Send"
                | "Protocol"
                | "Mode"
                | "Rows"
                | "Bulk edit"
                | "Rules"
                | "Toggle display import"
                | "Filter collection"
                | "History group"
                | "History scope"
                | "Clear history"
        );
        let key = (
            if action == "Bulk edit" {
                "Rows"
            } else {
                action
            },
            index,
            if stable {
                SharedString::default()
            } else {
                label
            },
        );
        let mut f = self.frame.borrow_mut();
        let (control, wrapper) = if matches!(action, "Select" | "Fold") {
            let control = f.rows[f.positions[&(action, index)]].0.clone();
            (control, div())
        } else {
            let current = if matches!(
                action,
                "Tree:add" | "Tree:apply" | "Tree:cancel" | "Collection:tools"
            ) {
                f.current.get(&key).cloned()
            } else {
                None
            };
            let mut control = current
                .or_else(|| f.previous.remove(&key))
                .unwrap_or_else(|| {
                    f.next += 1;
                    Control {
                        id: NodeId(100 + f.next),
                        focus: cx.focus_handle().tab_stop(true),
                        command: None,
                    }
                });
            control.command = Some((action, index));
            f.current.insert(key, control.clone());
            let wrapper = self.measure(control.clone(), name, Role::Button, enabled);
            (control, wrapper)
        };
        let wrapper = wrapper.id(("command", control.id.0 as usize));
        if !enabled {
            return wrapper;
        }
        let strip = matches!(
            action,
            "SelectTab" | "Tool" | "Close request" | "Close tool"
        );
        let tree = matches!(
            action,
            "Select" | "Fold" | "Tree:add" | "Collection:tools" | "Row:menu"
        );
        let highlight = cx.theme().list_active;
        let accent = cx.theme().caret;
        wrapper
            .track_focus(&control.focus)
            .focus(move |s| {
                if tree {
                    return s.text_color(accent);
                }
                let s = s.border_1().border_color(accent);
                if strip {
                    s.text_color(accent)
                } else {
                    s.bg(highlight)
                }
            })
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if app.ui.renaming.is_none()
                    && app.tree.edit.is_none()
                    && app.tree.popup.is_none()
                    && app.ui.drawer.is_none()
                    && app.confirm.is_none()
                    && app.job.is_none()
                    && !app.dialog
                    && app.picker.is_none()
                    && (matches!(action, "Select" | "Fold" | "SelectTab")
                        || (action == "Tool"
                            && k.key == "f2"
                            && app.ui.active_tool == Some(super::Tool::Manage)
                            && app.tool_index() == Some(index)))
                {
                    if action == "Tool" {
                        cx.stop_propagation();
                        window.prevent_default();
                        app.dispatch("Manage:rename", 0, window, cx);
                        return;
                    }
                    let i = index;
                    let key = k.key.as_str();
                    let mods = k.modifiers;
                    let group = action == "Fold";
                    let command = match key {
                        "f2" => Some(if group { "Tree:rename" } else { "Row:rename" }),
                        "delete" if mods == Default::default() => {
                            Some(if group { "Tree:delete" } else { "Row:delete" })
                        }
                        "d" if mods.control && !mods.alt && !mods.shift => Some(if group {
                            "Tree:duplicate"
                        } else {
                            "Row:duplicate"
                        }),
                        "up" if mods.alt => Some(if group { "Tree:up" } else { "Row:up" }),
                        "down" if mods.alt => Some(if group { "Tree:down" } else { "Row:down" }),
                        _ => None,
                    };
                    if let Some(command) = command {
                        cx.stop_propagation();
                        window.prevent_default();
                        app.dispatch(
                            if group {
                                "Collection:tools"
                            } else {
                                "Row:menu"
                            },
                            i,
                            window,
                            cx,
                        );
                        app.dispatch(command, 0, window, cx);
                        return;
                    }
                }

                if k.key == "tab"
                    && !k.modifiers.control
                    && !k.modifiers.alt
                    && !k.modifiers.platform
                {
                    let frame = app.accessibility.frame.borrow();
                    if let Some(&position) = frame.positions.get(&(action, index)) {
                        let mut rows = frame
                            .rows
                            .iter()
                            .enumerate()
                            .filter(|(_, (_, _, enabled))| *enabled);
                        let next = if k.modifiers.shift {
                            rows.rfind(|(i, _)| *i < position)
                        } else {
                            rows.find(|(i, _)| *i > position)
                        };
                        if let Some((i, (control, _, _))) = next {
                            cx.stop_propagation();
                            frame.scroll.scroll_to_item(i, ScrollStrategy::Top);
                            control.focus.focus(window);
                            cx.notify();
                        }
                    }
                }
                if !k.modifiers.modified() && matches!(k.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    if event.is_held {
                        return;
                    }
                    app.dispatch(action, index, window, cx)
                }
            }))
    }
}
