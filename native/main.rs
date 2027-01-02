#![cfg_attr(not(test), windows_subsystem = "windows")]
mod accessibility;
mod api_diff;
mod appearance;
mod asap;
mod audio;
mod auth;
mod background;
mod browser_auth;
mod chrome;
mod clipboard;
mod clone_chooser;
mod code_editor;
mod home;
mod home_index;
mod home_view;
mod request_network;
mod script_guide;
mod startup;
mod storage_settings;
use code_editor::Syntax;
mod collection;
mod collection_auth;
mod collection_ui;
mod collection_variables;
mod controls;
mod cookie_view;
mod environment_import;
use controls::ReportView;
mod cookies;
mod digest;
mod display_placement;
mod environment_view;
mod file_identity;
mod files;
mod git;
mod git_daily;
mod git_dock;
mod git_ops;
mod git_repos;
mod git_ui;
mod graphql;
mod groups;
mod grpc;
mod history_db;
mod http;
mod identity;
mod large_body;
mod model;
mod navigation;
mod palette;
mod tabs;
mod tree_ui;
use navigation::Tool;
mod netrc;
mod os_info;
mod output_completion;
mod output_menu;
mod output_pick;
mod pdf;
mod protos;
mod proxy_digest;
mod source_control;
mod sync_diff;
mod tool_views;
mod vault;
mod workspace_git;

mod k6;
mod references;
mod reflection;
mod request_view;
mod response;
mod review;
mod runner;
mod runner_picker;
mod runner_results;
mod runner_state;
mod runner_ui;
mod sandbox;
mod schema;
mod sidebar;
mod signing;
mod stream;
mod templates;
mod theme;
mod timeline;
mod transfer;
mod window_menu;
mod windows_roots;
#[cfg(test)]
mod workflows;
mod wsdl;

use gpui::{prelude::*, *};
use gpui_component::{
    Root, Theme,
    input::{Input, InputEvent, InputState},
    *,
};
use model::{Request, Response, RowKind, Workspace};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

actions!(insomnium, [NextControl, PreviousControl]);

fn row_kind(panel: usize, request: &Request) -> Option<RowKind> {
    match panel {
        0 if request.kind == "HTTP" && http::editor_mode(request) == "form" => Some(RowKind::Form),
        1 => Some(RowKind::Headers),
        2 if request.has_query_rows() => Some(RowKind::Query),
        _ => None,
    }
}

fn query_hint(protocol: &str) -> &'static str {
    if protocol == "gRPC" {
        "Leave blank for server reflection, or enter .proto text, a JSON file map or a JSON policy envelope"
    } else {
        "key=value · one per line"
    }
}

fn fingerprint(data: &Workspace) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    data.requests.hash(&mut hash);
    data.library
        .empty_collections
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .hash(&mut hash);
    data.history.hash(&mut hash);
    data.preferences.hash(&mut hash);
    data.selected.hash(&mut hash);
    data.environment.hash(&mut hash);
    data.private_environment.hash(&mut hash);
    data.collection_auth.hash(&mut hash);
    data.auth_choices.hash(&mut hash);
    hash.finish()
}

fn saved_bounds([x, y, w, h]: [i32; 4], display: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if !(760..=16384).contains(&w) || !(600..=16384).contains(&h) {
        return None;
    }
    // The saved origin and size are rounded independently on fractional-DPI monitors.
    let width = px(w as f32);
    let height = px(h as f32);
    if width > display.size.width || height > display.size.height {
        return None;
    }
    let x = px(x as f32);
    let y = px(y as f32);
    let left = x.clamp(display.left(), display.right() - width);
    let top = y.clamp(display.top(), display.bottom() - height);
    ((left - x).abs() <= px(1.) && (top - y).abs() <= px(1.))
        .then(|| Bounds::new(point(left, top), size(width, height)))
}

fn placement(window: &Window) -> ([i32; 4], bool) {
    let geometry = display_placement::saved_geometry(window).unwrap_or_else(|| {
        let bounds = window.window_bounds().get_bounds();
        [
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            bounds.size.height,
        ]
        .map(|v| f32::from(v).round() as i32)
    });
    // Windows can enforce GPUI's minimum before accounting for the native menu.
    let [x, y, w, h] = geometry;
    (
        [x, y, w.max(760), h.max(600)],
        window_menu::restore_maximized(window),
    )
}

struct TagPicker {
    completion: Option<output_completion::Completion>,
    chosen: Option<usize>,
    error: Option<String>,
    page: usize,
    page_search: String,
    target: usize,
    options: Vec<(String, String)>,
    session: Option<Arc<AtomicBool>>,
}

impl TagPicker {
    fn results(&self, query: &str) -> (Vec<usize>, usize) {
        let search = query.trim().to_lowercase();
        let matches: Vec<_> = self
            .options
            .iter()
            .enumerate()
            .filter(|(_, (title, tag))| {
                search.is_empty()
                    || title.to_lowercase().contains(&search)
                    || tag.to_lowercase().contains(&search)
            })
            .map(|(index, _)| index)
            .collect();
        let page = if search == self.page_search {
            self.page
                .min(matches.len().saturating_sub(1) / review::PAGE_SIZE)
        } else {
            0
        };
        (matches, page)
    }
}

const MENU_ACTIONS: [&str; 8] = [
    "New",
    "Collection:create",
    "Import / Spec",
    "Export YAML",
    "Settings",
    "Shortcuts",
    "About",
    "Exit",
];
const SCHEMA_INPUTS: [usize; 12] = [1, 2, 3, 4, 7, 9, 13, 20, 29, 30, 34, 46];
const OAUTH_SECRETS: [usize; 6] = [16, 21, 22, 24, 41, 45];

#[derive(Clone, Copy)]
enum ResponseSource {
    Current,
    Live,
    Background,
    History { resume_follow: bool, index: usize },
}

#[derive(Clone)]
struct BackgroundOwner {
    credentials: u64,
    id: String,
    method: String,
    url: String,
    query: String,
    kind: String,
    collection: String,
    folder: String,
    environment: String,
}

impl BackgroundOwner {
    fn credential_key(app: &Client, request: &Request) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        request.auth.hash(&mut h);
        request.headers.hash(&mut h);
        request.file_cookies.hash(&mut h);
        app.data.layers(request).hash(&mut h);
        app.data.session_for(request).hash(&mut h);
        if let Some(default) = app.data.collection_auth.get(&request.collection) {
            default.hash(&mut h);
        }
        app.network.defaults.hash(&mut h);
        app.network
            .requests
            .get(&request.id)
            .map(String::as_str)
            .unwrap_or_default()
            .hash(&mut h);
        app.signing
            .get(&request.id)
            .map(String::as_str)
            .unwrap_or_default()
            .hash(&mut h);
        h.finish()
    }

    fn credentials_current(&self, app: &Client, cx: &App) -> bool {
        let data = &app.data;
        let request = data.editor_request();
        let same =
            |index: usize, stored: &str| app.fields[index].read(cx).value().as_str() == stored;
        RowKind::Headers
            .bulk_change(&app.fields[1].read(cx).value(), &request.headers)
            .is_none()
            && same(3, &request.auth)
            && same(4, &data.environment)
            && same(20, &data.private_environment)
            && same(
                13,
                app.network
                    .requests
                    .get(&request.id)
                    .map(String::as_str)
                    .unwrap_or_default(),
            )
            && same(
                34,
                app.signing
                    .get(&request.id)
                    .map(String::as_str)
                    .unwrap_or_default(),
            )
            && same(46, &app.network.defaults)
            && same(
                29,
                data.preferences
                    .environments
                    .get(&data.environment_key(request))
                    .map(String::as_str)
                    .unwrap_or_default(),
            )
            && same(
                30,
                data.preferences
                    .scopes
                    .get(&app.edited_scope)
                    .map(String::as_str)
                    .unwrap_or_default(),
            )
    }

    fn is_current(&self, app: &Client, cx: &App) -> bool {
        self.matches(app, app.data.editor_request())
            && self.credentials_current(app, cx)
            && app
                .data
                .editor_request()
                .query_change(&app.fields[2].read(cx).value())
                .is_none()
            && app.fields[7].read(cx).value().as_str() == self.folder
            && app.fields[8].read(cx).value().as_str() == self.method
            && app.fields[9].read(cx).value().as_str() == self.url
    }

    fn matches(&self, app: &Client, request: &Request) -> bool {
        self.id == request.id
            && self.method == request.method
            && self.url == request.url
            && self.query == request.query
            && self.kind == request.kind
            && self.collection == request.collection
            && self.folder == request.folder
            && self.environment == app.data.active_environment(request)
            && self.credentials == Self::credential_key(app, request)
    }
}

#[derive(Default)]
struct Editors(Vec<Option<Entity<InputState>>>);

impl std::ops::Index<usize> for Editors {
    type Output = Entity<InputState>;
    fn index(&self, i: usize) -> &Self::Output {
        self.0[i]
            .as_ref()
            .expect("panel editor initialized before interaction")
    }
}

struct RequestList {
    edge_scroll: Option<Task<()>>,
    client: WeakEntity<Client>,
    scroll: UniformListScrollHandle,
    state: (usize, bool, bool, bool, bool, i8, bool, usize, usize, u64),
}

impl Render for RequestList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row_height = rems(1.75);
        let client = self.client.clone();
        let count = client
            .upgrade()
            .map_or(0, |app| app.read(cx).sidebar.rows.len());
        uniform_list("requests", count, move |range, _, cx| {
            client
                .update(cx, |app, cx| {
                    let palette = theme::Palette::new(&app.data.preferences);
                    let request_visible = app.request_visible();
                    app.sidebar.rows[range]
                        .iter()
                        .map(|row| {
                            let group = row.action == "Fold";
                            let hover = |button: Stateful<Div>| {
                                button
                                    .opacity(0.)
                                    .group_hover("collection-row", |s| s.opacity(1.))
                                    .in_focus(|s| s.opacity(1.))
                            };
                            let active = request_visible
                                && row.action == "Select"
                                && row.index == app.data.selected;
                            let index = row.index;
                            if group && !(app.tree.header_edit&&app.ui.active_tool==Some(Tool::Manage)) && app.tree.edit.as_ref().is_some_and(|(_, path)| path == &app.sidebar.fold_paths[index]) {
                                return h_flex().w_full().h(row_height)
                                    .child(app.rename_input(31, &app.fields[31], cx));
                            }
                            if let Some(input) = app.request_rename_input(row.action, index, cx) {
                                return h_flex().w_full().h(row_height).child(input);
                            }
                            h_flex()
                                .group("collection-row")
                                .w_full()
                                .rounded_lg()
                                .when(active, |d| d.bg(palette.selected))
                                .hover(move |s| s.bg(if active { palette.selected } else { palette.hover }))
                                .h_full()
                                .when(!group,|d|{
                                    let r=&app.data.requests[index];
                                    let drag=tree_ui::RequestDrag(r.id.clone(),format!("{}  {}",r.request_badge(),r.name));
                                    d.child(controls::drag_grip(("grip",index), &palette, true)
                                      .w(rems(0.85)).h_full()
                                      .opacity(0.).group_hover("collection-row",|s|s.opacity(1.))
                                      .on_drag(drag,|drag,_,_,cx|cx.new(|_|drag.clone())))
                                })
                                .child(
                                    app.button(
                                        row.action,
                                        row.index,
                                        row.label.clone(),
                                        active,
                                        cx,
                                    )
                                    .flex_1()
                                    .min_w_0()
                                    .pl(rems((row.depth as f32 - if group{0.}else{1.}).max(0.) * 0.85)),
                                )
                                .when(!group,|d|{
                                    let r=&app.data.requests[index];
                                    let target=r.id.clone();
                                    let path=Workspace::scope(r);
                                    let more=app.button("Row:menu",index,"Actions",false,cx);
                                    let d=d.on_mouse_down(MouseButton::Right,cx.listener(move|app,_:&MouseDownEvent,window,cx|{
                                        app.dispatch("Row:menu",index,window,cx);cx.stop_propagation();
                                    })).child(if active{more}else{hover(more)});
                                    let accent=palette.primary;
                                    let after=app.tree.insert_after;
                                    h_flex().h(row_height).py(px(1.)).w_full().child(div().id(("request-drop",index)).size_full()
                                        .drag_over::<tree_ui::RequestDrag>(move|s,_,_,_|if after{s.border_b_2().border_color(accent)}else{s.border_t_2().border_color(accent)})
                                        .on_drag_move(cx.listener(move|app,event:&gpui::DragMoveEvent<tree_ui::RequestDrag>,_,cx|{
                                            if event.bounds.contains(&event.event.position){
                                                let after=event.event.position.y>event.bounds.center().y;
                                                if app.tree.insert_after!=after{app.tree.insert_after=after;app.request_list.update(cx,|_,cx|cx.notify());}
                                            }
                                        }))
                                        .on_drop(cx.listener(move|app,drag:&tree_ui::RequestDrag,window,cx|{
                                            if let Err(e)=app.drop_request(&drag.0,&path,Some((target.clone(),app.tree.insert_after)),false,window,cx){app.message=e;}
                                            cx.notify();
                                        })).child(d))
                                })
                                .when(group,|d|{
                                    let path=app.sidebar.fold_paths[index].clone();
                                    let dest=path.clone();
                                    let over=path.clone();
                                    let count=app.sidebar.counts.get(&path).copied().unwrap_or_default();
                                    let d=d.relative().child(div().absolute().right_2().text_xs().text_color(palette.muted).group_hover("collection-row",|s|s.opacity(0.)).child(count.to_string()));
                                    let accent=palette.selected;
                                    d.on_mouse_down(MouseButton::Right,cx.listener(move|app,event:&MouseDownEvent,window,cx|{
                                        app.dispatch("Collection:tools",index,window,cx);
                                        if let Some((_,point,_))=&mut app.tree.popup{*point=event.position;}
                                        cx.stop_propagation();
                                    })).child(hover(app.button("Tree:add",index,"Add",false,cx)))
                                    .child(hover(app.button("Collection:tools",index,"Actions",false,cx)))
                                    .map(|d|div().id(("tree-drop",index)).size_full()
                                    .drag_over::<tree_ui::RequestDrag>(move|s,_,_,_|s.bg(accent))
                                    .on_drag_move(cx.listener(move|app,event:&gpui::DragMoveEvent<tree_ui::RequestDrag>,window,cx|{
                                        if event.bounds.contains(&event.event.position){app.hover_folder(&over,event.bounds,window,cx);}
                                    }))
                                    .on_drop(cx.listener(move|app,drag:&tree_ui::RequestDrag,window,cx|{
                                        if let Err(e)=app.drop_request(&drag.0,&dest,None,false,window,cx){app.message=e;}
                                        cx.notify();
                                    }))
                                    .on_drag(tree_ui::GroupDrag(path.clone()),|drag,_,_,cx|cx.new(|_|drag.clone()))
                                    .drag_over::<tree_ui::GroupDrag>(move|s,_,_,_|s.bg(accent))
                                    .on_drop(cx.listener(move|app,drag:&tree_ui::GroupDrag,window,cx|{
                                        if let Err(e)=app.move_group(&drag.0,&path,window,cx){app.message=e;}cx.notify();
                                    })).child(d)).map(|row|h_flex().h(row_height).py(px(1.)).w_full().child(row))
                                })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .track_scroll(self.scroll.clone())
        .on_drag_move(cx.listener(|list,_:&gpui::DragMoveEvent<tree_ui::RequestDrag>,window,cx|{
            if list.edge_scroll.is_some(){return;}
            list.edge_scroll=Some(cx.spawn_in(window,async move|this,cx|{
                loop {
                    Timer::after(std::time::Duration::from_millis(32)).await;
                    let keep=this.update_in(cx,|list,window,cx|{
                        if !cx.has_active_drag(){list.edge_scroll=None;return false;}
                        let scroll=list.scroll.0.borrow().base_handle.clone();
                        let bounds=scroll.bounds();
                        let p=window.mouse_position();
                        if bounds.contains(&p){
                            let delta=if p.y<bounds.top()+px(28.){10.}else if p.y>bounds.bottom()-px(28.){-10.}else{return true};
                            let mut offset=scroll.offset();
                            offset.y+=px(delta);
                            scroll.set_offset(offset);
                            window.refresh();
                        }
                        true
                    });
                    if !matches!(keep,Ok(true)){break}
                }
            }));
        }))
        .size_full()
    }
}

struct Client {
    git_ui: git_ui::GitUi,
    runner_csv: Option<Arc<runner::Csv>>,
    run_ui: runner_state::RunUi,
    runner_report: Option<Arc<controls::Report>>,
    report_view: ReportView,
    collections: collection_ui::State,
    clone_chooser: clone_chooser::State,
    ui: navigation::Ui,
    renderer: std::cell::OnceCell<Option<GpuSpecs>>,
    menu_open: bool,
    palette: palette::PaletteState,
    env_editor: environment_view::EnvironmentEditor,
    settings_editor: tool_views::SettingsEditor,
    home: home::Home,
    startup: startup::Startup,
    request_network: request_network::RequestNetworkEditor,
    storage_settings: storage_settings::StorageSettings,
    tree: tree_ui::TreeUi,
    variables: collection_variables::VariableEditor,
    cookie_editor: cookie_view::CookieEditor,
    output_completion_keys: Option<gpui::Subscription>,
    output_menu: Option<output_menu::Menu>,
    picker: Option<TagPicker>,
    sidebar: sidebar::Sidebar,
    request_list: Entity<RequestList>,
    accessibility: accessibility::Accessibility,
    split_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    resizing: bool,
    only_collection: bool,
    request_history: bool,
    history_search: Entity<InputState>,
    history_folds: [std::collections::BTreeSet<tool_views::HistoryGroup>; 2],
    inputs: model::Inputs,
    follow_stream: bool,
    parked_preview: Option<String>,
    response_scroll: ScrollHandle,
    response_page: Option<(std::sync::Weak<Response>, usize, String)>,
    page_task: Option<Task<()>>,
    response_editor: Option<(SharedString, Syntax, Entity<InputState>)>,
    recalled: Option<usize>,
    ws_sequence: u64,
    stream_destination: Option<String>,
    private_message: bool,
    grpc_summary: Option<(String, String)>,
    proto_list: Option<(u64, Vec<String>, usize)>,
    proto_review: Option<(u64, String)>,
    grpc_session: grpc::Session,
    stream_identity: u64,
    grpc_eof: bool,
    stream_job: window_menu::StreamJob,
    channel: Option<(BackgroundOwner, stream::Sender)>,
    edited_scope: String,
    operations: Option<(SharedString, Vec<String>)>,
    imported_tests: Option<(SharedString, Vec<(String, String)>)>,
    test_pending: Option<usize>,
    recommended_rules: bool,
    schema_cache: schema::Cache,
    completions: Option<(u64, SharedString, Vec<String>)>,
    player: Option<audio::Player>,
    page_info: Option<(u32, u32)>,
    picture: Option<Arc<gpui::Image>>,
    switching: bool,
    response_source: ResponseSource,
    saved: u64,
    discard: Option<u64>,
    exit_prompt: Option<u64>,
    exit_error: Option<String>,
    close_after_save: bool,
    editor_changed: bool,
    data: Workspace,
    fields: Editors,
    pending_fields: Vec<(Option<usize>, usize, String, &'static str)>,
    row_mode: bool,
    row: Option<usize>,
    panel: usize,
    response: Option<Arc<Response>>,
    background: Option<(BackgroundOwner, Response)>,
    transcript: bool,
    headers: bool,
    formatted: Option<String>,
    message: String,
    job: Option<Arc<AtomicBool>>,
    page: usize,
    recovering: bool,
    backup_review: Option<(model::BackupReview, Option<model::ProfileBase>)>,
    dialog: bool,
    grant: &'static str,
    oauth_secret_origins: std::collections::HashMap<usize, url::Origin>,
    refresh_on_send: Option<u64>,
    send_outputs: std::collections::HashMap<String, runner::chain::Chain>,
    request_scripts: std::collections::HashMap<String, Vec<model::ImportedScript>>,
    signing: std::collections::HashMap<String, String>,
    network: http::Network,
    har_review: Option<(Workspace, u64)>,
    auth_ui: collection_auth::AuthUi,
    env_import_undo: Option<environment_import::Undo>,
    env_review: Option<environment_import::Review>,
    pending: Option<(String, Vec<Request>)>,
    review_hash: u64,
    confirm: Option<&'static str>,
}

const OUTPUTS_FIELD: usize = 57;
const PANELS: [&str; 12] = [
    "Body",
    "Headers",
    "Params",
    "Authorization",
    "Environment",
    "Import / Spec",
    "Network",
    "Runner",
    "Scripts",
    "Settings",
    "Signing",
    "Request network",
];
impl Client {
    fn new(
        loaded: Result<Workspace, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        accessibility: accessibility::Accessibility,
    ) -> Self {
        let (data, message) = match loaded.and_then(|data| {
            cookies::restore(&data.preferences.saved_cookies)?;
            Ok(data)
        }) {
            Ok(data) => (
                data,
                "Local workspace  ·  Save stores credentials and history on this device".into(),
            ),
            Err(e) => (Workspace::empty(), e),
        };
        let mut app = Self {
            ui: Default::default(),
            renderer: Default::default(),
            menu_open: false,
            palette: Default::default(),
            env_editor: Default::default(),
            settings_editor: Default::default(),
            home: Default::default(),
            startup: Default::default(),
            request_network: Default::default(),
            storage_settings: Default::default(),
            tree: Default::default(),
            variables: Default::default(),
            cookie_editor: Default::default(),
            output_completion_keys: None,
            output_menu: None,
            picker: None,
            sidebar: Default::default(),
            request_list: {
                let client = cx.weak_entity();
                cx.new(|_| RequestList {
                    edge_scroll: None,
                    client,
                    scroll: Default::default(),
                    state: Default::default(),
                })
            },
            accessibility,
            split_bounds: Default::default(),
            resizing: false,
            only_collection: false,
            request_history: false,
            history_search: Self::editor(71, "", "Search history", window, cx),
            history_folds: Default::default(),
            inputs: Default::default(),
            follow_stream: true,
            parked_preview: None,
            response_scroll: ScrollHandle::new(),
            response_page: None,
            page_task: None,
            response_editor: None,
            recalled: None,
            ws_sequence: 0,
            stream_destination: None,
            private_message: false,
            grpc_summary: None,
            proto_list: None,
            proto_review: None,
            grpc_session: Default::default(),
            stream_identity: 0,
            grpc_eof: false,
            git_ui: Default::default(),
            runner_csv: None,
            run_ui: Default::default(),
            runner_report: None,
            report_view: ReportView::Preview,
            collections: Default::default(),
            clone_chooser: clone_chooser::State::new(window, cx),
            stream_job: Default::default(),
            channel: None,
            edited_scope: String::new(),
            operations: None,
            imported_tests: None,
            test_pending: None,
            recommended_rules: false,
            schema_cache: Default::default(),
            completions: None,
            player: None,
            page_info: None,
            picture: None,
            switching: false,
            response_source: ResponseSource::Current,
            saved: 0,
            discard: None,
            exit_prompt: None,
            exit_error: None,
            close_after_save: false,
            editor_changed: false,
            data,
            fields: Editors::default(),
            pending_fields: vec![],
            row_mode: false,
            row: None,
            panel: 0,
            response: None,
            background: None,
            transcript: false,
            headers: false,
            formatted: None,
            message,
            job: None,
            review_hash: 0,
            confirm: None,
            har_review: None,
            auth_ui: Default::default(),
            env_import_undo: None,
            env_review: None,
            pending: None,
            page: 0,
            recovering: false,
            backup_review: None,
            dialog: false,
            grant: "Client credentials",
            oauth_secret_origins: Default::default(),
            refresh_on_send: None,
            send_outputs: Default::default(),
            request_scripts: Default::default(),
            signing: Default::default(),
            network: Default::default(),
        };
        match startup::Startup::load() {
            Ok(value) => {
                app.startup = value;
                app.home.startup_ready = true;
            }
            Err(error) => app.message = format!("Could not load startup settings: {error}"),
        }
        app.collections.window = Some(window.window_handle());
        {
            let index = app
                .data
                .preferences
                .tabs
                .last()
                .filter(|_| !app.selected_tab_open())
                .and_then(|id| app.data.requests.iter().position(|r| &r.id == id))
                .unwrap_or(app.data.selected);
            app.load_editor(index, window, cx);
        }
        app.saved = fingerprint(&app.data);
        app.theme(window, cx);
        if app.request_visible() && !app.data.requests[app.data.selected].url.contains("{{") {
            app.fields[9].read(cx).focus_handle(cx).focus(window);
        }
        app.check_github_identity(cx);
        cx.subscribe(&app.history_search, |app, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                app.collections.history_page = 0;
                app.history_folds[1].clear();
                cx.notify();
            }
        })
        .detach();
        cx.observe(&app.fields[51], |_, _, cx| cx.notify()).detach();
        cx.observe(&app.clone_chooser.workspace_search, |_, _, cx| cx.notify())
            .detach();
        cx.observe(&app.fields[19], |_, _, cx| cx.notify()).detach();
        app
    }
    fn theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        theme::apply(&self.data.preferences, cx);
        code_editor::apply_theme(cx);
        window.refresh()
    }
    fn park_preview(&mut self) {
        if self.channel.is_some() && matches!(self.response_source, ResponseSource::Live) {
            self.parked_preview = self
                .response
                .take()
                .map(|response| Arc::unwrap_or_clone(response).body);
        }
    }
    fn resume_preview(&mut self, cx: &App) {
        if self
            .channel
            .as_ref()
            .is_some_and(|(owner, _)| owner.is_current(self, cx))
            && let Some(body) = self.parked_preview.take()
        {
            self.show_preview(body, cx);
        }
    }
    fn show_preview(&mut self, body: String, cx: &App) {
        self.response_source = ResponseSource::Live;
        self.headers = false;
        self.transcript = self.data.editor_request().kind != "gRPC";
        let filter = self.fields[10].read(cx).value();
        self.ui.filter_applied = !filter.trim().is_empty();
        self.formatted =
            (!filter.trim().is_empty()).then(|| stream::filter_transcript(&body, &filter));
        self.response = Some(
            Response {
                status: "Live".into(),
                body,
                ..Default::default()
            }
            .into(),
        );
        self.response_scroll.scroll_to_bottom();
    }
    fn editor(
        i: usize,
        value: &str,
        hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        cx.new(|cx| {
            if matches!(i, 4 | 20 | 29) {
                return code_editor::state(value.to_owned(), hint, Syntax::Pairs, window, cx);
            }
            let input = InputState::new(window, cx)
                .default_value(value.to_owned())
                .placeholder(hint);
            if matches!(i, 33 | 56 | OUTPUTS_FIELD) {
                input.multi_line(true).rows(3)
            } else if matches!(i, 0 | 1 | 2 | 5 | 13 | 18 | 26 | 30 | 34 | 37 | 39 | 46) {
                input.multi_line(true).rows(14)
            } else {
                input.masked(matches!(i, 3 | 16 | 21 | 22 | 24 | 41 | 45 | 50))
            }
        })
    }

    fn refresh_environment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_environment_preview();
        if self.ui.collection == self.data.editor_request().collection {
            self.load_editor(self.data.selected, window, cx);
        } else {
            self.bind_environment(window, cx);
        }
    }
    fn load_surviving_editor(
        &mut self,
        fallback: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = &self.data.preferences.tabs;
        let previous = self
            .ui
            .visited
            .iter()
            .rev()
            .find_map(|v| match v {
                tabs::Visit::Request(id) if tabs.contains(id) => Some(id),
                _ => None,
            })
            .or_else(|| tabs.last());
        let index = previous
            .and_then(|id| self.data.requests.iter().position(|r| &r.id == id))
            .unwrap_or_else(|| fallback.min(self.data.requests.len().saturating_sub(1)));
        self.load_editor(index, window, cx);
    }
    fn open(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.load_editor(index, window, cx);
        if self.data.selected == index {
            self.ensure_request_tab();
        }
    }

    fn load_editor(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.request_network = Default::default();
        if !self.data.requests.is_empty()
            && let Err(e) = self.data.hydrate(index)
        {
            self.message = e;
            return;
        }
        self.ui.response_expanded = false;
        self.ui.request_result = None;
        self.ui.parked_picker = None;
        self.ui.examples = None;
        self.ui.renaming = None;
        self.tree.rename_id = None;
        self.ui.test_result = None;
        self.cancel_pending_tests();
        self.ui.cookie_preview = None;
        self.editor_changed = false;
        self.data.selected = index;
        let request = self.data.editor_request();
        if !request.imported_scripts.is_empty() {
            self.request_scripts
                .insert(request.id.clone(), request.imported_scripts.clone());
        } else {
            self.request_scripts.remove(&request.id);
        }
        self.park_preview();
        if let ResponseSource::History { resume_follow, .. } = self.response_source {
            self.follow_stream = resume_follow;
        }
        self.response_source = ResponseSource::Current;
        self.row_mode = matches!(self.panel, 1 | 2)
            && row_kind(self.panel, self.data.editor_request()).is_some();
        self.response_scroll = ScrollHandle::new();
        self.auth_ui = Default::default();
        self.env_import_undo = None;
        self.env_review = None;
        self.output_menu = None;
        self.response_editor = None;
        self.ui.response_tab = None;
        self.picker = None;
        self.inputs = Default::default();
        self.ui.session_inputs_open = false;
        self.row = None;
        self.player = None;
        self.page_info = None;
        self.picture = None;
        self.formatted = None;
        self.headers = false;
        self.grant = "Client credentials";
        self.oauth_secret_origins.clear();
        self.refresh_on_send = None;
        self.proto_list = None;
        self.proto_review = None;
        self.operations = None;
        self.completions = None;
        self.imported_tests = None;
        self.test_pending = None;
        self.recalled = None;
        let r = self.data.editor_request();
        self.ui.collection = if self.data.requests.is_empty() {
            self.data
                .library
                .items
                .keys()
                .next()
                .unwrap_or(&r.collection)
                .clone()
        } else {
            r.collection.clone()
        };
        let scope = Workspace::scope(r);
        self.edited_scope = scope.clone();
        let env = self.context_key();
        self.transcript = matches!(r.kind.as_str(), "WebSocket" | "SSE");
        if self.background.as_ref().is_some_and(|(owner, _)| {
            !self
                .data
                .requests
                .iter()
                .any(|candidate| owner.matches(self, candidate))
        }) {
            self.background = None;
        }
        let deliver = self
            .background
            .as_ref()
            .is_some_and(|(owner, _)| owner.matches(self, r));
        self.response = if let Some((_, result)) = self.background.take_if(|_| deliver) {
            self.response_source = ResponseSource::Background;
            self.message =
                "Background result · Kept out of history. Copy or save it before leaving.".into();
            Some(result.into())
        } else {
            let latest = self
                .data
                .latest_response(r, self.data.active_environment(r), true)
                .map(|h| self.data.history_entry(h))
                .transpose();
            match latest {
                Err(e) => {
                    self.message = e;
                    None
                }
                Ok(entry) => entry
                    .filter(|h| {
                        h.request.method == r.method
                            && !h.request.url.is_empty()
                            && h.request.url == r.url
                            && h.request.query == r.query
                    })
                    .map(|h| h.response.clone()),
            }
        };
        self.ui.reply_route = self
            .response
            .as_ref()
            .map(|response| request_view::ReplyRoute::new(response, r));
        self.transcript &= self
            .response
            .as_ref()
            .is_some_and(|res| res.body.trim_start().starts_with('{'));
        let headers = RowKind::Headers.bulk_text(&r.headers);
        let query = row_kind(2, r).map(|kind| kind.bulk_text(&r.query));
        let values: [&str; 58] = [
            &r.body,
            &headers,
            query.as_deref().unwrap_or(&r.query),
            &r.auth,
            &self.data.environment,
            "",
            &r.name,
            &r.folder,
            &r.method,
            &r.url,
            "",
            "",
            "",
            self.network
                .requests
                .get(&r.id)
                .map(String::as_str)
                .unwrap_or_default(),
            "",
            "",
            "",
            "",
            "",
            "",
            &self.data.private_environment,
            "",
            "",
            "",
            "",
            "",
            &r.test_script,
            &r.collection,
            self.data
                .preferences
                .selected_env
                .get(&self.ui.collection)
                .map_or("", String::as_str),
            self.data
                .preferences
                .environments
                .get(&env)
                .map(String::as_str)
                .unwrap_or_default(),
            self.data
                .preferences
                .scopes
                .get(&scope)
                .map(String::as_str)
                .unwrap_or_default(),
            "",
            "",
            "",
            self.signing
                .get(&r.id)
                .map(String::as_str)
                .unwrap_or_default(),
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            &self.network.defaults,
            "",
            self.data
                .session_for(r)
                .and_then(|t| t.oauth_prefix.as_deref())
                .unwrap_or_default(),
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            &r.outputs,
        ];
        let hints: [&str; 58] = [
            "Request body",
            "Name=value · one per line",
            query_hint(&r.kind),
            "Bearer token or Basic credentials",
            "KEY=value   ·   Use {{ KEY }} in a request",
            "Paste source here…",
            "Request name",
            "Folder",
            "Method",
            "https://api.example.com",
            "JSONPath, Pointer, XPath or text",
            "Page",
            "Collection folder",
            "One setting per line · timeout_ms=30000, redirects=5, proxy, ca_pem, identity_pem",
            "HTTPS token endpoint",
            "Client ID",
            "Client secret",
            "Scope (optional)",
            "Optional · one per line, e.g. folder=Examples or status=404",
            "Search requests",
            "Private KEY=value · encrypted on this device",
            "Refresh token",
            "Authorization code",
            "Redirect URI",
            "PKCE verifier (optional)",
            "HTTPS clone URL or absolute local path",
            "JavaScript assertions · Run on Send for HTTP and GraphQL",
            "Collection",
            "Named environment",
            "Environment overrides · KEY=value",
            "Folder or collection variables · KEY=value",
            "New group name",
            "Set with name=value; Path=/ or remove by name",
            "Message, ProtoJSON or Base64",
            "scheme=basic / bearer / api_key / aws / oauth1 / hawk / digest / asap / ntlm / negotiate",
            "Authorization URL (HTTPS)",
            "Operation name",
            "Variables JSON",
            "Type or Type.field",
            "Paste SDL or introspection JSON",
            "Collection name",
            "Subject token",
            "Token type URI (default access_token)",
            "Audience (optional)",
            "Username",
            "Password",
            "Session defaults · timeout_ms, redirects, proxy, HTTP or TLS",
            if self.panel == 1 {
                "Name: value"
            } else {
                "key=value"
            },
            "Token prefix · Bearer by default, NO_PREFIX for token only",
            "Input name",
            "Prompt value",
            "Search by name, source or expression",
            "Expression and arguments without braces",
            "Resource URI (optional)",
            "Origin (optional HTTP or HTTPS origin)",
            "Client authentication: basic (default) or body",
            "gRPC message · enter one JSON value",
            "token = $.access_token",
        ];
        self.pending_fields.clear();
        let previous = std::mem::take(&mut self.fields.0);
        self.fields.0 = values
            .into_iter()
            .enumerate()
            .map(|(i, value)| {
                if !previous.is_empty()
                    && (matches!(i, 5 | 12 | 18 | 19 | 25 | 51)
                        || i == 31 && self.tree.edit.is_some()
                        || i == 40
                            && previous[i].is_some()
                            && self.ui.tools.iter().any(|t| t.tool == Tool::Collections))
                {
                    return previous[i].clone();
                }
                let panel = match i {
                    35 | 42..=44 | 53..=55 => Some(3),
                    28 => Some(4),
                    49 | 50 => Some(11),
                    27 | 31 | 32 | 40 => None,
                    0..=2 | 18 | 26 if value.len() <= 128 * 1024 => {
                        return Some(cx.new(|cx| {
                            code_editor::state(
                                value.to_owned(),
                                hints[i],
                                match i {
                                    26 => Syntax::Script,
                                    1 | 18 => Syntax::Pairs,
                                    2 if query.is_some() => Syntax::Pairs,
                                    _ => Syntax::body(
                                        i == 0
                                            && (r.body_mode == "json"
                                                || value.trim_start().starts_with(['{', '['])),
                                    ),
                                },
                                window,
                                cx,
                            )
                        }));
                    }
                    _ => return Some(Self::editor(i, value, hints[i], window, cx)),
                };
                self.pending_fields
                    .push((panel, i, value.to_owned(), hints[i]));
                None
            })
            .collect();
        self.watch_output_completion(window, cx);
        if previous.is_empty() {
            self.output_completion_keys = Some(self.intercept_output_completion(cx));
            cx.subscribe(&self.fields[18], |app, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if app.ui.active_tool == Some(Tool::Runner)
                        && app.ui.runner_action.is_none()
                        && app.ui.runner_advanced
                    {
                        app.report_view = ReportView::Preview;
                    }
                    if matches!(app.confirm, Some("Run all" | "Run + tests")) {
                        app.confirm = None;
                        app.message = "Settings changed. Review the run again.".into();
                    }
                    cx.notify();
                }
            })
            .detach();
        }
        cx.subscribe(&self.fields[0], |app, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && app
                    .operations
                    .as_ref()
                    .is_some_and(|(body, _)| *body != input.read(cx).value())
            {
                app.operations = None;
                cx.notify();
            }
        })
        .detach();
        for i in OAUTH_SECRETS {
            cx.subscribe(
                &self.fields[i],
                move |app, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && input.entity_id() == app.fields[i].entity_id()
                    {
                        if input.read(cx).value().is_empty() {
                            app.oauth_secret_origins.remove(&i);
                        } else if let Ok(url) =
                            auth::https_endpoint(&app.fields[14].read(cx).value(), "token_url")
                        {
                            app.oauth_secret_origins
                                .entry(i)
                                .or_insert_with(|| url.origin());
                        }
                    }
                },
            )
            .detach();
        }
        for i in SCHEMA_INPUTS.into_iter().chain([38]) {
            cx.subscribe(&self.fields[i], |app, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && app.completions.is_some()
                    && app.visible_completions(cx).is_none()
                {
                    app.completions = None;
                    cx.notify();
                }
            })
            .detach();
        }
        for i in [0, 1, 2, 3, 4, 6, 7, 8, 9, 20, 26, 29, 30, OUTPUTS_FIELD] {
            cx.subscribe(&self.fields[i], move |app, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if i == 26 {
                        app.ui.test_result = None;
                        app.cancel_pending_tests();
                        if matches!(app.confirm, Some("Run script" | "Run with response")) {
                            app.confirm = None;
                        }
                    }
                    if matches!(i, 0..=3 | 6..=9 | 26 | OUTPUTS_FIELD) {
                        app.editor_changed = true;
                        cx.notify();
                    } else if i == 30 {
                        cx.notify();
                    }
                    app.schedule_save(cx)
                }
            })
            .detach();
        }
        self.watch_collections(cx);
        self.show_body();
        self.resume_preview(cx);
    }
    fn edit_scope(&mut self, scope: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.edited_scope == scope {
            return;
        }
        let vars = self
            .data
            .preferences
            .scopes
            .get(&scope)
            .cloned()
            .unwrap_or_default();
        self.edited_scope = scope;
        self.fields[30].update(cx, |s, cx| s.set_value(vars, window, cx));
    }
    fn capture(&mut self, cx: &App) {
        self.invalidate_changed_outputs(cx);
        self.editor_changed = false;
        let mut search_changed = false;
        let get = |i: usize| self.fields[i].read(cx).text().to_string();
        for (key, values, value) in [
            (self.context_key(), true, get(29)),
            (self.edited_scope.clone(), false, get(30)),
        ] {
            if !values && collection_variables::validate_source(&value).is_err() {
                continue;
            }
            let map = if values {
                &mut self.data.preferences.environments
            } else {
                &mut self.data.preferences.scopes
            };
            if !value.is_empty() || map.contains_key(&key) {
                search_changed |= map.insert(key, value).is_none() && values;
            }
        }
        self.network.defaults = get(46);
        let Some(r) = self.data.requests.get_mut(self.data.selected) else {
            self.data.environment = get(4);
            self.data.private_environment = get(20);
            if search_changed {
                self.invalidate_palette();
            }
            return;
        };
        let changed = |i: usize, old: &str| {
            let text = self.fields[i].read(cx).text();
            (text != old).then(|| text.to_string())
        };
        if let Some(text) =
            RowKind::Headers.bulk_change(&self.fields[1].read(cx).value(), &r.headers)
        {
            r.capture_rows(RowKind::Headers, text);
        }
        if let Some(text) = changed(0, &r.body) {
            r.capture_rows(RowKind::Form, text);
        }
        if let Some(text) = r.query_change(&self.fields[2].read(cx).value()) {
            if row_kind(2, r).is_some() {
                r.capture_rows(RowKind::Query, text);
            } else {
                r.query = text;
            }
        }
        for (i, target) in [
            (3, &mut r.auth),
            (26, &mut r.test_script),
            (OUTPUTS_FIELD, &mut r.outputs),
            (4, &mut self.data.environment),
            (20, &mut self.data.private_environment),
        ] {
            if let Some(value) = changed(i, target) {
                *target = value;
            }
        }
        for (i, target) in [
            (6, &mut r.name),
            (7, &mut r.folder),
            (8, &mut r.method),
            (9, &mut r.url),
        ] {
            if let Some(value) = changed(i, target) {
                *target = value;
                if i != 9 || self.sidebar.searching() {
                    self.sidebar.invalidate();
                }
                search_changed |= i == 6;
            }
        }
        self.network.requests.insert(r.id.clone(), get(13));
        self.signing.insert(r.id.clone(), get(34));
        self.data.sync_auth_signing(&self.signing);
        if search_changed {
            self.invalidate_palette();
        }
    }
    fn request_unsaved(&self, index: usize) -> bool {
        let r = &self.data.requests[index];
        (self.editor_changed && self.data.selected == index)
            || ((self.collections.dirty
                || self.collections.saving
                || self.recovering
                || self.exit_prompt.is_some())
                && self.data.library.request_changed(r))
    }

    fn exit_action(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reviewed) = self.exit_prompt else {
            return;
        };
        match action {
            "Exit:cancel" => {
                self.exit_prompt = None;
                self.exit_error = None;
                if self.collections.dirty {
                    self.schedule_save(cx);
                }
                cx.notify();
                return;
            }
            "Exit:save" => {
                self.capture(cx);
                if let Err(error) = cookies::snapshot(&mut self.data.preferences.saved_cookies)
                    .and_then(|_| self.save_local())
                {
                    self.exit_error = Some(error);
                    cx.notify();
                    return;
                }
            }
            "Exit:discard" => self.discard = Some(reviewed),
            _ => return,
        }
        match window_menu::request_close(window) {
            Ok(()) => {
                self.exit_prompt = None;
                self.exit_error = None;
            }
            Err(error) => {
                self.discard = None;
                self.exit_error = Some(error);
            }
        }
        cx.notify();
    }

    fn exit_dialog(&self, p: &theme::Palette, cx: &Context<Self>) -> Option<Div> {
        self.exit_prompt?;
        let mut names = self
            .data
            .requests
            .iter()
            .enumerate()
            .filter(|(i, _)| self.request_unsaved(*i))
            .map(|(_, r)| r.name.as_str());
        let (detail, request) = match names.next() {
            Some(first) => match names.count() {
                0 => (
                    format!("You’ll lose unsaved changes to “{first}”."),
                    Some(first.to_owned()),
                ),
                n => (
                    format!("You’ll lose unsaved changes to {} requests.", n + 1),
                    None,
                ),
            },
            None => (
                "You’ll lose any changes made since the last save.".into(),
                None,
            ),
        };
        let button = |action, label: &'static str| {
            self.button(action, 0, label, false, cx)
                .h(rems(2.25))
                .min_w(rems(5.))
                .px_3()
                .flex_none()
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x00000088))
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    v_flex()
                        .w(rems(32.))
                        .max_w_full()
                        .rounded_lg()
                        .shadow_lg()
                        .overflow_hidden()
                        .bg(p.workspace)
                        .border_1()
                        .border_color(p.divider)
                        .child(
                            v_flex()
                                .p_5()
                                .gap_2()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Save changes before exiting?"),
                                )
                                .child(
                                    div()
                                        .id("exit-detail")
                                        .text_color(p.secondary_text)
                                        .truncate()
                                        .child(detail)
                                        .when_some(request, |d, name| {
                                            d.tooltip(move |window, cx| {
                                                gpui_component::tooltip::Tooltip::new(name.clone())
                                                    .build(window, cx)
                                            })
                                        }),
                                )
                                .when_some(self.exit_error.clone(), |d, error| {
                                    d.child(div().text_sm().child(error))
                                }),
                        )
                        .child(
                            h_flex()
                                .border_t_1()
                                .border_color(p.divider)
                                .bg(p.sidebar)
                                .px_5()
                                .py_3()
                                .flex_wrap()
                                .justify_between()
                                .gap_2()
                                .child(button("Exit:cancel", "Cancel"))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .justify_end()
                                        .child(button("Exit:discard", "Exit Without Saving"))
                                        .child(button("Exit:save", "Save & Exit")),
                                ),
                        ),
                ),
        )
    }

    fn save_local(&mut self) -> Result<(), String> {
        self.data.save()?;
        self.recovering = false;
        self.storage_settings = Default::default();
        self.saved = fingerprint(&self.data);
        self.discard = None;
        self.collections.dirty = false;
        self.collections.timer = None;
        Ok(())
    }
    fn visible_completions(&self, cx: &App) -> Option<&[String]> {
        let (key, selector, names) = self.completions.as_ref()?;
        (!names.is_empty()
            && *selector == self.fields[38].read(cx).value()
            && *key == self.schema_key(cx))
        .then_some(names.as_slice())
    }
    fn schema_key(&self, cx: &App) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let request = self.data.editor_request();
        request.id.hash(&mut h);
        request.kind.hash(&mut h);
        request.collection.hash(&mut h);
        request.folder.hash(&mut h);
        self.data.active_environment(request).hash(&mut h);
        request.file_cookies.hash(&mut h);
        self.network.defaults.hash(&mut h);
        self.inputs.values.hash(&mut h);
        for i in SCHEMA_INPUTS {
            self.fields[i].read(cx).value().hash(&mut h)
        }
        self.data.layers(request).hash(&mut h);
        self.data.session_for(request).hash(&mut h);
        h.finish()
    }
    fn record_result(
        &mut self,
        request: Request,
        response: Response,
        environment: Option<String>,
        detached: bool,
    ) -> bool {
        let stored = self
            .data
            .record_now(request, response, environment, detached);
        if stored {
            self.invalidate_palette();
        }
        if stored && let ResponseSource::History { index, .. } = &mut self.response_source {
            *index += 1;
        }
        stored
    }
    fn start(&mut self, action: &'static str, cx: &mut Context<Self>) -> Result<(), String> {
        self.check_request_auth_override()?;
        let include_response = action == "Run with response";
        let scripted = action == "Run script" || include_response;

        let tests = action == "Run + tests";
        let collection_run = action == "Run all" || tests;
        let run = collection_run || scripted;
        let metadata = action == "Schema + metadata";
        let inspect = action == "Schema" || metadata;
        if metadata && self.data.editor_request().kind != "GraphQL" {
            return Err("Choose a GraphQL request for schema metadata".into());
        }
        let identity = self.schema_key(cx);
        let read = |i: usize, needed: bool| {
            if needed {
                self.fields[i].read(cx).value()
            } else {
                SharedString::default()
            }
        };
        let spec = if collection_run {
            Some(self.run_spec(action, cx)?)
        } else {
            None
        };
        let script = read(26, scripted || matches!(action, "Send" | "Send raw query"));
        let manual = if scripted {
            let response = include_response
                .then(|| runner::recorded_response(&self.data))
                .transpose()?;
            Some((runner::prepare_script(&self.data, &script)?, response))
        } else {
            None
        };
        let signing = self.fields[34].read(cx).value().to_string();
        if inspect && http::uses_platform_auth(&signing) {
            return Err("Windows authentication is unavailable for schema discovery. Clear Signing to continue.".into());
        }
        let settings = self.fields[13].read(cx).value();
        let suite_inputs = if action == "Run all" || tests {
            self.inputs.clone()
        } else {
            model::Inputs::default()
        };
        let suite_settings = collection_run.then(|| (self.network.clone(), self.signing.clone()));
        let request = self
            .data
            .requests
            .get(self.data.selected)
            .ok_or("Open a request first")?
            .clone();
        let history_environment = self.data.active_environment(&request).to_owned();
        let owner = BackgroundOwner {
            credentials: BackgroundOwner::credential_key(self, &request),
            id: request.id.clone(),
            method: request.method.clone(),
            url: request.url.clone(),
            query: request.query.clone(),
            kind: request.kind.clone(),
            collection: request.collection.clone(),
            folder: request.folder.clone(),
            environment: history_environment.clone(),
        };
        let http = matches!(request.kind.as_str(), "HTTP" | "GraphQL");
        if !run && !http && !request.file_cookies.is_empty() {
            return Err("Drop file cookies in Request options before using this protocol".into());
        }
        let network = http || matches!(request.kind.as_str(), "SSE" | "WebSocket" | "gRPC");
        if !run && !signing.trim().is_empty() && !http {
            return Err("Signing applies to HTTP and GraphQL. Clear Signing to continue.".into());
        }
        if !run && !settings.trim().is_empty() && !network {
            return Err(
                "Network overrides apply to HTTP, GraphQL, SSE and WebSocket. Clear overrides to continue."
                    .into(),
            );
        }
        let settings = if !run && request.kind == "gRPC" {
            let mut route = self.network.clone();
            route.defaults = route
                .defaults
                .lines()
                .filter(|line| {
                    line.split_once('=').is_some_and(|(key, _)| {
                        matches!(
                            key.trim(),
                            "resolve"
                                | "connect_to"
                                | "proxy"
                                | "no_proxy"
                                | "proxy_bypass"
                                | "proxy_bypass_for"
                                | "proxy_auth"
                                | "proxy_username"
                                | "proxy_password"
                                | "ca_pem"
                                | "crl_pem"
                                | "tls_min"
                                | "tls_max"
                                | "identity_pem_for"
                                | "identity_pfx_for"
                                | "identity_pfx_password_for"
                        )
                    })
                })
                .collect::<Vec<_>>()
                .join("\n");
            route.settings(&request.id)?
        } else if !run && network {
            self.network.settings(&request.id)?
        } else {
            String::new()
        };
        let proxy_challenge = http::uses_proxy_auth(&settings);
        let raw_graphql = action == "Send raw query";
        if raw_graphql && request.kind != "GraphQL" {
            return Err("Select a GraphQL request first.".into());
        }
        if proxy_challenge && (!http || !matches!(action, "Send" | "Send raw query")) {
            return Err("Proxy challenges require an HTTP or GraphQL request with Send".into());
        }
        let interactive = matches!(action, "Live gRPC" | "Live + history");
        if interactive && request.kind != "gRPC" {
            return Err("Choose a gRPC request first".into());
        }
        let mut transient = action == "Live gRPC"
            || proxy_challenge
            || !request.file_cookies.is_empty()
            || !signing.trim().is_empty();
        let normal_send = http && matches!(action, "Send" | "Send raw query");
        let output_scope = self.data.environment_key(&request);
        let capturing = normal_send && !request.outputs.trim().is_empty();
        if capturing {
            transient = true;
            let names = runner::chain::mappings(&request.outputs)?;
            if let Some(chain) = self.send_outputs.get_mut(&output_scope) {
                for (key, _) in names {
                    chain.0.remove(key);
                }
            }
        }
        let prepared = if run {
            None
        } else {
            let (prepared, private) = if interactive || inspect {
                let mut live = request.clone();
                live.body.clear();
                if inspect && live.kind == "GraphQL" {
                    live.method = "POST".into();
                }
                self.data.prepare_with_inputs(&live, &self.inputs)?
            } else if normal_send && let Some(chain) = self.send_outputs.get(&output_scope) {
                chain.render(&self.data, &request, &self.inputs, &Default::default())?
            } else {
                self.data.prepare_with_inputs(&request, &self.inputs)?
            };
            transient |= private;
            Some(prepared)
        };
        let tests_on_send = (!scripted && http && !script.trim().is_empty())
            .then(|| runner::prepare_script(&self.data, &script));
        if collection_run {
            self.data.hydrate_all()?;
        }
        let collection = collection_run.then(|| Workspace {
            library: self.data.library.history_view(),
            base: None,
            reviewed_backup: None,
            history: Vec::new(),
            requests: self.data.requests.clone(),
            environment: self.data.environment.clone(),
            private_environment: self.data.private_environment.clone(),
            tokens: self.data.tokens.clone(),
            collection_auth: self.data.collection_auth.clone(),
            auth_choices: Default::default(),
            selected: self.data.selected,
            preferences: self.data.preferences.clone(),
        });
        let grpc_owner = if !run && request.kind == "gRPC" {
            Some(self.grpc_session.lease(&request.id, identity)?)
        } else {
            None
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_pending_tests();
        self.job = Some(cancel.clone());
        self.ws_sequence = 0;
        self.follow_stream = true;

        self.stream_identity = identity;
        self.private_message = false;
        self.grpc_eof = false;
        let streaming =
            interactive || !run && !inspect && matches!(request.kind.as_str(), "WebSocket" | "SSE");
        let (tx, rx, gate) = stream::command_channel();
        let started = std::time::Instant::now();
        let trace = timeline::Timeline::new(started);
        let progress = Arc::new(std::sync::Mutex::new(None::<String>));
        self.stream_destination = streaming.then(|| prepared.as_ref().unwrap().url.clone());
        if streaming {
            self.stream_job.set(Arc::downgrade(&cancel));
            self.channel = Some((owner.clone(), tx));
        }
        if streaming || (!run && !inspect && matches!(request.kind.as_str(), "HTTP" | "GraphQL")) {
            let received = trace.received.clone();
            let latest = progress.clone();
            let flag = cancel.clone();
            cx.spawn(async move |this, cx| {
                loop {
                    Timer::after(std::time::Duration::from_millis(100)).await;
                    let active = this.update(cx, |app, cx| {
                        if !app.job.as_ref().is_some_and(|job| Arc::ptr_eq(job, &flag)) {
                            return false;
                        }
                        let bytes = received.load(Ordering::Relaxed);
                        if bytes >= 1024 * 1024 && !flag.load(Ordering::Relaxed) {
                            let message = format!("Receiving · {:.1} MiB", bytes as f64 / 1048576.);
                            if app.message != message {
                                app.message = message;
                                cx.notify();
                            }
                        }
                        if app.follow_stream
                            && app
                                .channel
                                .as_ref()
                                .is_some_and(|(source, _)| source.is_current(app, cx))
                        {
                            if let Some(body) = latest.lock().unwrap().take() {
                                app.show_preview(body, cx);
                                cx.notify()
                            }
                        }
                        true
                    });
                    if !matches!(active, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
        self.switching = collection_run || (!run && !inspect);
        self.ui.runner_action = collection_run.then_some(action);
        let tracking = self.begin_run(spec.as_ref(), &cancel, cx);
        self.message = if tests {
            "Running Functional tests with k6…"
        } else if collection_run {
            "Running Functional checks with k6…"
        } else {
            "Running…"
        }
        .into();
        if collection_run {
            self.runner_report = None;
            self.report_view = ReportView::Results;
            if self.run_ui.last.as_ref().is_some_and(|s| s.perf) {
                self.message = "Running Grafana k6 locally…".into();
            }
        } else if scripted {
            self.ui.test_result = Some("Running assertions…".into());
            self.ui.response_tab = Some("Test Results");
            self.headers = false;
            self.ui.drawer = None;
        } else {
            self.ui.test_result = None;
            self.ui.response_tab = None;
            self.ui.filter_applied = false;
            self.headers = false;
            self.response_source = ResponseSource::Current;
            self.transcript = false;
            self.response = None;
            self.formatted = None;
        }
        let submitted_script = script;
        let running = cancel.clone();
        let worker_trace = trace.clone();
        let task = cx.background_executor().spawn(async move {
            if let Some((input, response)) = manual {
                return runner::run_script(input, response.as_deref(), &cancel);
            }
            if let Some(data) = collection {
                let (network, signing) = suite_settings.unwrap();
                let spec = spec.ok_or("Missing Runner plan")?;
                if spec.perf {
                    return k6::execute(
                        &data,
                        &spec.settings,
                        spec.csv.as_deref(),
                        spec.vus,
                        &network,
                        &signing,
                        &suite_inputs,
                        &cancel,
                        &spec.completed,
                    );
                }
                return runner::run_tracked(
                    data,
                    &cancel,
                    &spec.settings,
                    &network,
                    &signing,
                    &suite_inputs,
                    tests,
                    spec.csv.as_deref(),
                    &tracking,
                );
            }
            let r = prepared.unwrap();
            if inspect {
                return if r.kind == "gRPC" {
                    grpc::inspect_for_owner(&r, &cancel, &settings, grpc_owner.as_ref().unwrap())
                } else if metadata {
                    schema::inspect_with_metadata(&r, &cancel, &settings, &signing)
                } else {
                    schema::inspect_with_settings(&r, &cancel, &settings, &signing)
                };
            }
            worker_trace.capture(|| match r.kind.as_str() {
                "gRPC" if interactive => grpc::interactive(
                    &r,
                    &cancel,
                    rx,
                    &settings,
                    grpc_owner.as_ref().unwrap(),
                    move |snapshot| *progress.lock().unwrap() = Some(snapshot),
                ),
                "gRPC" => grpc::send(&r, &cancel, &settings, grpc_owner.as_ref().unwrap()),
                "WebSocket" | "SSE" => {
                    stream::live_with_settings(&r, &cancel, rx, gate, &settings, move |snapshot| {
                        *progress.lock().unwrap() = Some(snapshot)
                    })
                }
                "HTTP" | "GraphQL" => http::send_with_client(
                    &r,
                    &cancel,
                    &settings,
                    if raw_graphql {
                        http::SendMode::RawGraphql
                    } else {
                        http::SendMode::Interactive
                    },
                    &signing,
                ),
                _ => Err("Unsupported protocol".into()),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| {
                let Some(cancelled) = app.finish_job(&running) else {
                    return;
                };
                app.stream_job.take();
                app.channel = None;
                app.parked_preview = None;
                app.stream_destination = None;
                let transient = transient || app.private_message;
                let mut result = result;
                if streaming
                    && cancelled
                    && let Ok(response) = &mut result
                {
                    response.status = "Cancelled".into();
                    response.sent.clear();
                }
                let cancelled = cancelled && !((streaming || collection_run) && result.is_ok());
                app.switching = false;
                app.ui.runner_action = None;
                if collection_run && result.is_err() {
                    app.report_view = ReportView::Preview;
                    app.run_ui.error = if cancelled { None } else { result.as_ref().err().cloned() };
                }
                if scripted {
                    if app.fields[26].read(cx).value() != submitted_script {
                        app.ui.test_result = None;
                        app.message = "Script changed. Run the updated assertions.".into();
                        cx.notify();
                        return;
                    }
                    let (summary, report) = match result {
                        Err(error) if cancelled && (sandbox::busy() || error.contains("cleanup")) => (format!("Cancelled · {error}"),String::new()),
                        _ if cancelled => ("Cancelled".to_owned(), String::new()),
                        Ok(response) => (response.status, response.body),
                        Err(error) => ("Script failed".to_owned(), error),
                    };
                    app.ui.test_result = Some(format!("{summary}\n{report}"));
                    app.message = summary;
                    app.headers = false;
                    app.ui.response_tab = Some("Test Results");
                    app.ui.drawer = None;
                    app.response_scroll.set_offset(point(px(0.),px(0.)));
                    cx.notify();
                    return;
                }
                let mut detached = false;
                if !run && !inspect {
                    let current = app.data.editor_request();
                    let source = app.data.requests.iter().find(|candidate|candidate.id==owner.id);
                    let selected = current.id == owner.id;
                    let credentials_changed = source.is_none_or(|source|
                        owner.credentials != BackgroundOwner::credential_key(app,source))
                        || (selected && !owner.credentials_current(app,cx));
                    // A tab switch keeps ownership, but an edited route must not supply response tags.
                    detached = if selected {
                        !owner.is_current(app, cx)
                    } else {
                        !source.is_some_and(|r| owner.matches(app, r))
                    };
                    if selected && detached && matches!(app.response_source, ResponseSource::Live) {
                        app.response = None;
                        app.formatted = None;
                        app.transcript = false;
                        app.response_source = ResponseSource::Current;
                    }
                    if credentials_changed {
                        app.message = "Credentials or environment changed. Discarded the pending result.".into();
                        cx.notify();
                        return;
                    }
                    if transient && !detached {
                        app.data.detach_responses(&request,&history_environment);
                    }
                }
                let active = !matches!(app.response_source, ResponseSource::History { .. })
                    && (run || owner.is_current(app, cx));
                if inspect {
                    if !active || identity != app.schema_key(cx) {
                        app.message = "Endpoint or environment changed. Refresh the schema.".into();
                        cx.notify();
                        return;
                    }
                    if request.kind == "GraphQL"
                        && !cancelled
                        && let Ok(res) = &result
                    {
                        if let Err(error) =
                            app.schema_cache.insert(&request.id, identity, &res.body)
                        {
                            app.message = error;
                            cx.notify();
                            return;
                        }
                        app.completions = None;
                    }
                }
                let mut request = request;
                if interactive {
                    request.body.clear();
                }
                let background_owner = (!active && !run && !inspect && !detached).then_some(owner);
                if !run && !inspect && (cancelled || result.is_err()) {
                    let error = result.err().unwrap_or_default();
                    let timed_out = error.to_ascii_lowercase();
                    let summary = if cancelled {
                        "Request cancelled"
                    } else if timed_out.contains("timed out") || timed_out.contains("timeout") {
                        "Request timed out"
                    } else {
                        "Request failed"
                    };
                    let (timeline, elapsed_ms) = trace.end(summary);
                    let failure = Response {
                        timeline,
                        status: if cancelled { "Cancelled" } else { "Error" }.into(),
                        body: summary.into(),
                        elapsed_ms,
                        ..Default::default()
                    };
                    let stored = !transient && app.record_result(Request {
                        id: request.id.clone(),
                        name: request.name.clone(),
                        collection: request.collection.clone(),
                        folder: request.folder.clone(),
                        kind: request.kind.clone(),
                        method: request.method.clone(),
                        url: String::new(),
                        ..Request::new()
                    }, failure.clone(), Some(history_environment), detached);
                    if active {
                        app.response_source = ResponseSource::Current;
                        app.response = Some(failure.into());
                        app.ui.reply_route = app.response.as_ref().map(|res| request_view::ReplyRoute::new(res,app.data.editor_request()));
                        app.transcript = false;
                        app.headers = false;
                        app.formatted = None;
                        app.response_scroll.set_offset(point(px(0.), px(0.)));
                        app.message = if cancelled || error.is_empty() {summary.into()} else {error};
                    } else {
                        if !stored && let Some(owner) = background_owner {
                            app.background = Some((owner, failure));
                        }
                        app.message = format!("{} · {summary}{}", request.name, if stored || detached {""} else {" · Return to this request to view the unsaved result"});
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Err(e)
                        if tests
                            && cancelled
                            && (sandbox::busy() || e.contains("cleanup")) =>
                    {
                        app.message = format!("Cancelled · {e}");
                    }
                    _ if cancelled => app.message = "Cancelled".into(),
                    Err(e) => app.message = e,
                    Ok(response) => {
                        let output_message = if capturing && !detached && app.data.requests.iter().any(|r|r.id==request.id && r.outputs==request.outputs)
                            && (app.data.editor_request().id!=request.id || app.fields[OUTPUTS_FIELD].read(cx).value().as_str()==request.outputs) {
                            Some(if response.large.is_some() { "Outputs skipped · response is stored in a temporary file".to_owned() } else if !response.status.starts_with('2') {
                                "Outputs cleared · expected a 2xx response".to_owned()
                            } else {
                                match app.send_outputs.entry(output_scope).or_default().capture(&request.outputs,&response) {
                                    Ok(()) => "Outputs ready · use {{name}} in this collection and environment".to_owned(),
                                    Err(e) => format!("Outputs cleared · {e}"),
                                }
                            })
                        } else {None};
                        let mut too_large = false;
                        let partial_run = collection_run && response.status == "Cancelled";
                        let stopped_run = collection_run && response.status == "Stopped";
                        if collection_run {
                            let report = Request {
                                name: app.run_ui.last.as_ref().map_or_else(||"Workspace run".into(), |s|s.title.clone()),
                                kind: "Runner".into(),
                                method: "RUN".into(),
                                ..Request::new()
                            };
                            too_large = !app.record_result(report, response.clone(), None, false);
                            app.index_report(response.into());
                            app.message = if too_large {
                                "Report exceeds history capacity. Copy it from Runner."
                            } else if stopped_run {
                                "Run stopped. Review the report before retrying."
                            } else if partial_run {
                                "Run cancelled. Save to retain completed steps."
                            } else {
                                "Run complete. Save to retain the report."
                            }.into();
                            cx.notify();
                            return;
                        } else if !run && !inspect && !transient {
                            too_large = !app.record_result(
                                request,
                                response.clone(),
                                Some(history_environment),
                                detached,
                            );
                        }
                        if !active {
                            app.message = if let Some(owner) = background_owner
                                && (too_large || transient)
                            {
                                // Keep one undelivered result outside workspace serialization and template lookup.
                                app.background = Some((owner, response));
                                "Background result ready. Return to its request before another private or oversized result replaces it."
                            } else {
                                "Background request finished"
                            }
                            .into();
                            cx.notify();
                            return;
                        }
                        let filter = app.fields[10].read(cx).value();
                        app.formatted = (streaming && !filter.trim().is_empty())
                            .then(|| stream::filter_transcript(&response.body, &filter));
                        app.ui.filter_applied = app.formatted.is_some();
                        let terminal =
                            streaming && matches!(response.status.as_str(), "Error" | "Cancelled");
                        app.response_source = ResponseSource::Current;
                        app.transcript = streaming && !interactive;
                        app.response = Some(response.into());
                        if !run && !inspect { app.ui.reply_route = app.response.as_ref().map(|res| request_view::ReplyRoute::new(res,app.data.editor_request())); }
                        app.response_scroll.set_offset(point(px(0.), px(0.)));
                        app.headers = false;
                        app.message = if app.response.as_ref().is_some_and(|r|r.large.is_some()) {
                            "Temporary response · Download to keep the full file. Not saved in History."
                        } else if too_large {
                            "Result exceeds history capacity. Use Copy or Save file."
                        } else if terminal {
                            "Stream stopped. Check the transcript for message delivery."
                        } else if transient || inspect || run {
                            "Complete · Result kept out of history"
                        } else {
                            "Complete  ·  Save to keep changes and history"
                        }
                        .into();
                        if let Some(message)=output_message {app.message=message;}
                        if !streaming {
                            app.show_body();
                        }
                        if let Some(input) = tests_on_send
                            && !detached && !cancelled && app.fields[26].read(cx).value() == submitted_script {
                            if transient || too_large || app.response.as_ref().is_some_and(|r| r.large.is_some()) {
                                app.ui.test_result = Some("Tests skipped · This response was not saved.".into());
                            } else {
                                app.run_response_tests(input, cx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }
    fn refresh_key(&self, cx: &App) -> Result<u64, String> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let r = self.data.editor_request();
        let field = |i: usize| self.fields[i].read(cx).value();
        if self.grant != "Refresh token" || !field(21).is_empty() || r.auth != "{{ oauth_token }}" {
            return Err("Choose Refresh token and leave the refresh field blank to use session credentials.".into());
        }
        let origin = self.data.oauth_origin(r)?;
        self.data
            .cached_refresh(&r.id, &origin, &field(14), &field(15))?;
        if self.data.tokens[&r.id].oauth_prefix.as_deref() != Some(field(48).as_ref()) {
            return Err("Use the original token prefix.".into());
        }
        let mut hash = DefaultHasher::new();
        r.id.hash(&mut hash);
        self.data.environment_key(r).hash(&mut hash);
        origin.hash(&mut hash);
        for i in [14, 15, 16, 17, 48, 55] {
            field(i).hash(&mut hash);
        }
        Ok(hash.finish())
    }
    fn token(
        &mut self,
        netrc: bool,
        resume_send: Option<&'static str>,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let current = self.data.editor_request();
        let id = current.id.clone();
        let environment_key = self.data.environment_key(current);
        let editor = self
            .auth_ui
            .editor
            .as_ref()
            .filter(|_| !netrc && resume_send.is_none() && self.auth_ui.oauth);
        let scope = editor.map(|e| e.scope.clone());
        let origin = if let Some(e) = editor {
            if e.scope != current.collection {
                return Err("Collection changed. Reopen collection authentication.".into());
            }
            let origin = e.origin(cx)?;
            if !origin.starts_with("https://") {
                return Err("OAuth requires an HTTPS origin.".into());
            }
            origin
        } else {
            self.data.oauth_origin(current)?
        };
        let pending = resume_send.map(|_| (self.schema_key(cx), current.clone()));
        let old = self.fields[3].read(cx).value();
        let prefix = self.fields[48].read(cx).value();
        if !netrc
            && !prefix.is_empty()
            && (prefix.len() > 128
                || reqwest::header::HeaderName::from_bytes(prefix.as_bytes()).is_err())
        {
            return Err("Use an HTTP authentication scheme or NO_PREFIX".into());
        }
        let grant = self.grant;
        let endpoint = self.fields[14].read(cx).value().to_string();
        let client_id = self.fields[15].read(cx).value().to_string();
        let mut oauth_fields = Vec::new();
        let mut previous = None;
        let mut cached_refresh = false;
        let running = Arc::new(AtomicBool::new(false));
        let task = if netrc {
            let selection = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(format!("Select netrc for {origin}").into()),
            });
            self.dialog = true;
            let stop = running.clone();
            self.job = Some(stop.clone());
            self.message = "Select netrc file…".into();
            let target = origin.clone();
            cx.background_executor().spawn(async move {
                let path = selection
                    .await
                    .map_err(|_| "File dialog closed unexpectedly")?
                    .map_err(|_| "Could not open file dialog")?
                    .and_then(|paths| paths.into_iter().next())
                    .ok_or("Cancelled")?;
                if stop.load(Ordering::Relaxed) {
                    return Err("Cancelled".into());
                }
                netrc::load(&path, &target).map(|value| auth::Grant {
                    value,
                    expires: None,
                    refresh: None,
                })
            })
        } else {
            let mut settings = String::new();
            let mut keys = vec![
                (14, "token_url"),
                (15, "client_id"),
                (16, "client_secret"),
                (17, "scope"),
            ];
            use browser_auth::ResponseMode;
            let browser = match self.grant {
                "Browser login" => Some(ResponseMode::Code),
                "Implicit" => Some(ResponseMode::FormPost),
                "Implicit (fragment)" => Some(ResponseMode::Fragment),
                _ => None,
            };
            match self.grant {
                "Client credentials" => {
                    keys.extend([(43, "audience"), (53, "resource"), (54, "origin")])
                }
                "Token exchange" => keys.extend([
                    (41, "subject_token"),
                    (42, "subject_token_type"),
                    (43, "audience"),
                ]),
                "Password" => keys.extend([(44, "username"), (45, "password")]),
                _ if browser.is_some() => keys.push((35, "authorization_url")),
                "Refresh token" => keys.push((21, "refresh_token")),
                "Authorization code" => keys.extend([
                    (22, "authorization_code"),
                    (23, "redirect_uri"),
                    (24, "code_verifier"),
                ]),
                _ => {}
            }
            if matches!(
                browser,
                Some(ResponseMode::FormPost | ResponseMode::Fragment)
            ) {
                keys.retain(|(i, _)| !matches!(i, 14 | 16));
            } else {
                keys.push((55, "client_auth"));
            }
            for (i, key) in keys {
                let mut value = self.fields[i].read(cx).value().to_string();
                oauth_fields.push((i, value.clone()));
                if i == 21 {
                    if value.is_empty() {
                        cached_refresh = true;
                        value = self
                            .data
                            .refresh_for(scope.as_deref(), &id, &origin, &endpoint, &client_id)?
                            .to_owned();
                    }
                    previous = Some(value.clone());
                }
                if value.contains(['\r', '\n']) {
                    return Err("OAuth fields must be single-line".into());
                }
                if matches!(i, 21 | 22 | 23 | 35 | 41 | 44 | 45) && value.trim().is_empty() {
                    return Err(format!("Enter {key} for this grant"));
                }
                if !value.is_empty() {
                    settings.push_str(&format!("{key}={value}\n"))
                }
            }
            if oauth_fields.iter().any(|(i, _)| *i == 14) {
                let destination = auth::https_endpoint(&endpoint, "token_url")?.origin();
                let secrets = oauth_fields.iter().filter_map(|(index, value)| {
                    (OAUTH_SECRETS.contains(index) && !value.is_empty()).then_some(*index)
                });
                if !confirmed
                    && secrets
                        .clone()
                        .any(|i| self.oauth_secret_origins.get(&i) != Some(&destination))
                {
                    if resume_send.is_some() {
                        self.refresh_on_send = None;
                        return Err("OAuth provider changed. Review the endpoint and refresh manually with Token.".into());
                    }
                    self.confirm = Some("Token");
                    self.message = format!(
                        "Confirm the OAuth provider. Click Token again to send the entered credentials to {}.",
                        destination.ascii_serialization()
                    );
                    return Ok(());
                }
                for i in secrets {
                    self.oauth_secret_origins.insert(i, destination.clone());
                }
            }
            let cancel = running.clone();
            self.job = Some(cancel.clone());
            self.message = "Requesting token…".into();
            cx.background_executor().spawn(async move {
                if let Some(mode) = browser {
                    browser_auth::browser(mode, &settings, &cancel)
                } else {
                    auth::token(&settings, &cancel)
                }
            })
        };
        let win = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = win.update(cx, |_, window, cx| {
                let _ = this.update(cx, |app, cx| {
                    let Some(cancelled) = app.finish_job(&running) else {
                        return;
                    };
                    app.capture(cx);
                    let r = app.data.editor_request();
                    let changed = pending.as_ref().is_some_and(|(key,request)| {
                        *key != app.schema_key(cx) || request.body != r.body || request.method != r.method
                        || request.body_mode != r.body_mode || request.name != r.name
                    });
                    let current_refresh = cached_refresh && app.data.refresh_for(scope.as_deref(),&id,&origin,&endpoint,&client_id)
                        .is_ok_and(|v|Some(v)==previous.as_deref());
                    let settings_changed = !netrc && (app.grant != grant
                        || app.fields[48].read(cx).value() != prefix
                        || oauth_fields.iter().any(|(i,v)| app.fields[*i].read(cx).value().as_ref() != v));
                    let owner_changed = r.id != id || app.data.environment_key(r) != environment_key
                        || app.fields[3].read(cx).value() != old
                        || if scope.is_some(){app.auth_ui.editor.as_ref().and_then(|e|e.origin(cx).ok()).as_ref()!=Some(&origin)}else{app.data.oauth_origin(r).as_ref() != Ok(&origin)}
                        || cached_refresh && !current_refresh;
                    app.message = match result {
                        _ if cancelled && (owner_changed || !current_refresh) => "Cancelled".into(),
                        _ if owner_changed => "Request changed. Token discarded.".into(),
                        Err(error) if current_refresh && error==auth::INVALID_GRANT => {
                            if let Some(token)=app.data.grant_mut(scope.as_deref(),&id) {
                                token.refresh=None;
                                if scope.is_some(){app.schedule_save(cx);}
                            }
                            app.refresh_on_send=None;
                            "Refresh token rejected. Enter a new refresh token or sign in again.".into()
                        }
                        Ok(auth::Grant{refresh:Some(rotated),..}) if (cancelled || settings_changed) && current_refresh => {
                            if let Some(token)=app.data.grant_mut(scope.as_deref(),&id).and_then(|t|t.refresh.as_mut()){
                                token.value=rotated;
                                if scope.is_some(){app.schedule_save(cx);}
                            }
                            app.refresh_on_send=None;
                            if cancelled {
                                "Cancelled. Kept the rotated refresh token for the original provider.".into()
                            } else {
                                "OAuth settings changed. Kept the rotated refresh token for the original provider. No request sent.".into()
                            }
                        }
                        _ if cancelled => "Cancelled".into(),
                        _ if settings_changed => "OAuth settings changed. Token discarded.".into(),
                        Err(error) => error,
                        Ok(auth::Grant {
                            value,
                            expires,
                            refresh,
                        }) => {
                            let refresh = refresh.or(previous).map(|value| model::RefreshToken {
                                url: endpoint,
                                client: client_id,
                                value,
                            });
                            if !netrc && grant == "Refresh token" {
                                app.fields[21].update(cx, |s, cx| s.set_value("", window, cx));
                            }
                            let token=model::SessionToken{environment_key,refresh,oauth_prefix:(!netrc).then(|| prefix.to_string()),origin,value,expires};
                            if let Some(collection) = scope {
                                app.data.set_collection_auth(&collection,token,&app.signing);
                                app.auth_ui=Default::default();
                                if let Err(error)=app.save_auth(false,cx) {app.message=format!("Collection OAuth not saved · {error}");}
                                cx.notify();
                                return;
                            }
                            app.data.tokens.insert(id,token);
                            app.fields[3].update(cx, |s, cx| {
                                s.set_value(
                                    if netrc {
                                        "{{ netrc }}"
                                    } else {
                                        "{{ oauth_token }}"
                                    },
                                    window,
                                    cx,
                                )
                            });
                            if resume_send.is_some() && changed {
                                "Token refreshed. Request changed, so nothing was sent.".into()
                            } else if let Some(action) = resume_send {
                                if let Err(error) = app.start(action, cx) {
                                    error
                                } else {
                                    cx.notify();
                                    return;
                                }
                            } else {
                                app.refresh_on_send=None;
                                "Credentials ready for this origin and session.".into()
                            }
                        }
                    };
                    cx.notify()
                });
            });
        })
        .detach();
        Ok(())
    }
    fn finish_job(&mut self, expected: &Arc<AtomicBool>) -> Option<bool> {
        let job = self.job.take_if(|running| Arc::ptr_eq(running, expected))?;
        self.dialog = false;
        Some(job.load(Ordering::Relaxed))
    }

    fn drop_files(
        &mut self,
        paths: &[std::path::PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.job.is_some() {
            self.message = "Wait for the active operation".into()
        } else if let Err(message) = self.check_auth_switch(cx) {
            self.message = message;
        } else if let [file] = paths {
            if file.is_dir() {
                if let Err(e) = self.open_collection(file, window, cx) {
                    self.message = e
                }
                cx.notify();
                return;
            }
            let path = file.to_owned();
            let cancel = Arc::new(AtomicBool::new(false));
            self.job = Some(cancel.clone());
            self.row_mode = false;
            self.picker = None;
            self.row = None;
            if self.pending.is_none() && self.har_review.is_none() {
                self.confirm = None;
            }
            self.message = "Reading dropped file…".into();
            let task = cx
                .background_executor()
                .spawn(async move { files::read_dropped(&path, &cancel).map(Some) });
            self.receive_input(5, task, window, cx)
        } else {
            self.message = "Drop one collection or API file".into()
        }
        cx.notify();
    }
    fn receive_input(
        &mut self,
        field: usize,
        task: Task<Result<Option<String>, String>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let win = window.window_handle();
        let target = self.fields[field].clone();
        let owner = self.data.editor_request().id.clone();
        let environment = self.data.environment_key(self.data.editor_request());
        let running = self.job.clone().expect("picker requires a job");
        let old = target.read(cx).value();
        let source = self.data.editor_request();
        let mode = source.body_mode.clone();
        let multipart = field == 0 && http::editor_mode(source) == "multipart";
        let headers = self.fields[1].read(cx).value();
        let kind = source.kind.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = win.update(cx, |_, window, cx| {
                let _ = this.update(cx, |app, cx| {
                    let Some(cancelled) = app.finish_job(&running) else {
                        return;
                    };
                    let current = app.data.editor_request();
                    if current.id != owner
                        || app.data.environment_key(current) != environment
                        || app.fields[field] != target
                    {
                        cx.notify();
                        return;
                    }
                    app.message = match result {
                        _ if cancelled => "Cancelled".into(),
                        Err(e) => e,
                        Ok(None) => "Cancelled".into(),
                        Ok(Some(_))
                            if app.fields[field].read(cx).value() != old
                                || (field == 0
                                    && (current.kind != kind
                                        || current.body_mode != mode
                                        || app.fields[1].read(cx).value() != headers)) =>
                        {
                            "Field changed. Kept your edits.".into()
                        }
                        Ok(Some(value)) => {
                            if field == 5 {
                                app.show_tool(Tool::Import);
                                app.restore_request_result();
                                app.env_review = None;
                                app.pending = None;
                                app.har_review = None;
                                app.confirm = None;
                            }
                            if field == 0 {
                                app.row_mode = false;
                                app.row = None;
                                let request = &mut app.data.requests[app.data.selected];
                                if !multipart {
                                    request.disabled_form.clear();
                                }
                                request.body_mode =
                                    if multipart { "multipart" } else { "binary" }.into()
                            }
                            let environment_file =
                                field == 5 && value.contains("\"_postman_variable_scope\"");
                            app.fields[field]
                                .update(cx, |state, cx| state.set_value(value, window, cx));
                            if environment_file {
                                app.ui.import_section = 1;
                                app.capture(cx);
                                if let Err(error) =
                                    app.import_environment("Import env", 0, window, cx)
                                {
                                    app.message = error;
                                }
                                cx.notify();
                                return;
                            }
                            match field {
                                0 if multipart => {
                                    "Appended file part. Edit its name and MIME type in Body."
                                }
                                0 => "File attached as Base64. Saving includes the file bytes.",
                                5 => "Review the editor contents before importing.",
                                _ => "Git folder selected.",
                            }
                            .into()
                        }
                    };
                    cx.notify()
                });
            });
        })
        .detach();
    }
    fn input_tags(&self) -> Vec<(String, String)> {
        let mut options = templates::suggestions(&self.data);
        options.extend(
            self.inputs
                .values
                .keys()
                .map(|key| (format!("{key} · Session"), key.clone())),
        );
        options.extend(self.output_tag_options());
        options.extend(templates::response_options(&self.data));
        options
    }

    fn edit_tag(
        &mut self,
        action: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self
            .picker
            .as_ref()
            .and_then(|picker| picker.session.as_ref())
            .is_some_and(|session| {
                !self
                    .job
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(session, job))
                    || session.load(Ordering::Relaxed)
            })
        {
            self.picker = None;
            return Err("Stream ended. Reopen the tag picker for this request.".into());
        }
        if action == "Pick tag" {
            if index == 3 && self.auth_override_field().is_none() {
                return Err("Choose Authorization header first".into());
            }
            if !matches!(index, 0..=3 | 9 | 33 | 47 | 56) {
                return Err("Select a request editor".into());
            }
            self.picker = Some(TagPicker {
                completion: None,
                chosen: None,
                error: None,
                page: 0,
                page_search: String::new(),
                target: index,
                options: self.input_tags(),
                session: self.job.clone(),
            });
            self.fields[52].update(cx, |field, cx| field.set_value("", window, cx));
            self.fields[51].update(cx, |field, cx| {
                field.set_value("", window, cx);
                field.focus(window, cx)
            });
            return Ok(());
        }
        let picker = self.picker.as_ref().ok_or("Reopen the tag picker")?;
        let target = picker.target;
        let input = if target == 3 {
            self.auth_override_field()
                .ok_or("Choose Authorization header first")?
        } else {
            &self.fields[target]
        }
        .clone();
        match action {
            "Tag page" => {
                let picker = self.picker.as_mut().unwrap();
                picker.page = index;
                picker.page_search = self.fields[51].read(cx).value().trim().to_lowercase();
                return Ok(());
            }
            "Choose tag" | "Edit tag" => {
                if picker.completion.is_some() {
                    return self.accept_output_completion(index, window, cx);
                }
                let (title, tag) = picker.options.get(index).ok_or("Choose a tag again")?;
                if !self
                    .input_tags()
                    .iter()
                    .any(|(name, current)| name == title && current == tag)
                {
                    return Err("Variable changed. Reopen the tag picker.".into());
                }
                self.fields[52].update(cx, |field, cx| {
                    field.set_value(tag.clone(), window, cx);
                    field.focus(window, cx)
                });
                self.picker.as_mut().unwrap().chosen = Some(index);
                if action == "Choose tag" {
                    return self.edit_tag("Insert expression", 0, window, cx);
                }
                return Ok(());
            }
            "Insert expression" => {
                let expression = self.fields[52].read(cx).value();
                let text = expression.trim();
                if text.is_empty() || text.len() > 16 * 1024 || text.contains(['\n', '\r', '\0']) {
                    return Err("Enter a single-line expression up to 16 KiB".into());
                }
                if let Some(chosen) = picker.chosen
                    && !self.input_tags().contains(&picker.options[chosen])
                {
                    return Err("Template source changed. Reopen the tag picker.".into());
                }
                let insertion = if let Some(content) = text.strip_prefix("{%") {
                    let (tag, rest) = templates::split_legacy(content)?;
                    if !rest.is_empty() || tag.trim().is_empty() {
                        return Err("Enter one complete legacy tag".into());
                    }
                    templates::legacy_response(tag)?;
                    text.to_owned()
                } else {
                    let wrapped = format!("{text} }}}}");
                    let (inside, rest) = templates::split_template(&wrapped)?;
                    let parts = templates::filter_parts(inside)?;
                    if !rest.is_empty() || parts.iter().any(|p| p.is_empty()) {
                        return Err("Enter one expression without outer braces".into());
                    }
                    if !parts[0].contains(" if ") {
                        templates::response_reference(parts[0].trim())?;
                    }
                    format!("{{{{ {text} }}}}")
                };
                input.update(cx, |field, cx| field.insert(insertion, window, cx));
            }
            "Dismiss tags" => {}
            _ => unreachable!(),
        }
        self.picker = None;
        input.update(cx, |field, cx| field.focus(window, cx));
        Ok(())
    }

    fn bind_input(
        &mut self,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let r = self.data.editor_request();
        let id = r.id.clone();
        let destination = self.data.input_destination(r)?;
        let name = self.fields[49].read(cx).value();
        if action == "Bind prompt" {
            if name.trim().is_empty()
                || name.chars().count() > 128
                || name.chars().any(char::is_control)
            {
                return Err("Use a prompt title or key of up to 128 characters on one line".into());
            }
        } else if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(
                "Use 1–128 letters, numbers, underscores, dots or hyphens for the input name"
                    .into(),
            );
        }
        let kind = match action {
            "Bind prompt" => "prompt",
            "Read OS" => "os",
            "OS info" => "os.info",
            "Bind cookie" => "cookie",
            "Text file" => "file",
            _ => "file.base64",
        };
        let tag = format!("{kind} {}", serde_json::Value::String(name.to_string()));
        if matches!(kind, "file" | "file.base64") {
            let cancel = Arc::new(AtomicBool::new(false));
            let scope = self.data.environment_key(r);
            let task = files::pick_import(cx, kind == "file.base64", cancel.clone());
            self.dialog = true;
            self.job = Some(cancel.clone());
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |app, cx| {
                    let Some(cancelled) = app.finish_job(&cancel) else {
                        return;
                    };
                    app.capture(cx);
                    let current = app.data.editor_request();
                    app.message = match result {
                        _ if cancelled => "Cancelled".into(),
                        Ok(None) => "Cancelled".into(),
                        Err(e) => e,
                        Ok(Some(_))
                            if current.id != id
                                || app.data.environment_key(current) != scope
                                || app.data.input_destination(current).as_ref()
                                    != Ok(&destination)
                                || app.fields[49].read(cx).value() != name =>
                        {
                            "Request or input changed. File discarded.".into()
                        }
                        Ok(Some(value)) => match app.inputs.insert(&id, &destination, tag, value) {
                            Ok(()) => "File bound. Choose Insert tag to use it.".into(),
                            Err(e) => e,
                        },
                    };
                    cx.notify();
                });
            })
            .detach();
            return Ok(());
        }
        let value = match kind {
            "prompt" => self.fields[50].read(cx).value().to_string(),
            "os.info" => os_info::snapshot(name.as_ref())?,
            "os" => std::env::var(name.as_ref())
                .map_err(|_| "OS variable unavailable or not Unicode")?,
            _ => cookies::inspect(&r.collection, &destination)?
                .split(';')
                .filter_map(|v| v.trim().split_once('='))
                .find(|(k, _)| *k == name.as_ref())
                .map(|(_, v)| v.to_string())
                .ok_or("No matching cookie for this destination")?,
        };
        self.inputs.insert(&id, &destination, tag, value)?;
        self.fields[50].update(cx, |s, cx| s.set_value("", window, cx));
        self.message = "Session input bound. Choose Insert tag to use it.".into();
        Ok(())
    }
    fn review_items(&self) -> Option<&[Request]> {
        if let Some((data, _)) = &self.har_review {
            return data.requests.get(self.data.requests.len()..);
        }
        self.pending.as_ref().map(|(_, r)| r.as_slice())
    }
    fn review_page(&mut self, page: usize) {
        if let Some(items) = self.review_items() {
            let total = items.len().div_ceil(review::PAGE_SIZE);
            let page = page.min(total.saturating_sub(1));
            let mut body = review::preview(items, page);
            let with_scripts = items
                .iter()
                .filter(|r| !r.imported_scripts.is_empty())
                .count();
            if with_scripts > 0 {
                body.insert_str(0,&format!("{with_scripts} requests with scripts · review in Script after import · never run automatically\n"));
            }
            let count = items.len();
            self.page = page;
            self.park_request_result();
            self.response_source = ResponseSource::Current;
            self.transcript = false;
            self.response = Some(
                Response {
                    status: format!("Review {} requests · {} / {}", count, self.page + 1, total),
                    body,
                    ..Default::default()
                }
                .into(),
            );
            self.headers = false;
            self.formatted = None;
        }
    }
    fn dispatch(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.exit_prompt.is_some() {
            self.exit_action(action, window, cx);
            return;
        }
        if self.ui.renaming.is_some() {
            if matches!(action, "Tree:apply" | "Tree:cancel") {
                self.finish_rename(action == "Tree:apply", window, cx);
                return;
            }
            self.finish_rename(true, window, cx);
        }
        if action == "Palette result" {
            self.palette_activate(index, window, cx);
            cx.notify();
            return;
        }
        if self.output_menu.is_some() {
            if let Err(e) = self.output_action(action, window, cx) {
                self.message = e;
            }
            cx.notify();
            return;
        }
        let result = self.navigate(action, index, window, cx);
        if let Some(picker) = self.picker.as_mut() {
            picker.error = result
                .as_ref()
                .err()
                .filter(|_| matches!(action, "Choose tag" | "Edit tag" | "Insert expression"))
                .cloned();
        }
        if let Err(error) = result {
            if self.git_ui.visible || !self.git_ui.dock.is_empty() {
                self.git_ui.output = error.clone();
            }
            self.message = error;
        }
        cx.notify();
    }

    fn act(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.collections.page.is_some()
            && matches!(
                action,
                "Send" | "Send raw query" | "Duplicate" | "Close tab"
            )
        {
            return Err("Open a request first".into());
        }
        if matches!(action, "Select" | "SelectTab")
            && index == self.data.selected
            && matches!(self.response_source, ResponseSource::Background)
        {
            return Ok(());
        }
        if action == "Insomnium menu" {
            if self.menu_open || self.command_enabled(action, index) {
                self.menu_open = !self.menu_open;
                self.ui.drawer = None;
                self.accessibility.focus_menu(window);
            }
            return Ok(());
        }
        if action == "Menu" {
            if !self.menu_open {
                return Ok(());
            }
            let command = *MENU_ACTIONS.get(index).ok_or("Unknown menu command")?;
            self.menu_open = false;
            self.accessibility.focus_menu(window);
            return self.navigate(command, 0, window, cx);
        }
        self.menu_open = false;
        if matches!(action, "Git:toggle" | "Git:close-diff") {
            return self.git_action(action, index, window, cx);
        }
        if self.collections.saving
            && matches!(
                action,
                "Save"
                    | "Repair"
                    | "Restore backup"
                    | "Rename collection"
                    | "Delete collection"
                    | "Collection:submit"
                    | "Collection:open"
                    | "Workspace:open"
                    | "Workspace:connect"
                    | "Workspace:clone"
            )
        {
            return Err("Saving collection…".into());
        }
        if matches!(action, "Fold" | "Collapse collection") {
            let path = self.sidebar.fold_paths.get(index).ok_or("Folder changed")?;
            let list = &mut self.data.preferences.collapsed;
            if list.contains(path) {
                list.retain(|p| p != path)
            } else {
                list.push(path.clone())
            }
            self.sidebar.invalidate();
            return Ok(());
        }
        if matches!(action, "Pause view" | "Follow") {
            if !self
                .channel
                .as_ref()
                .is_some_and(|(owner, _)| owner.is_current(self, cx))
            {
                return Err("Return to the active stream".into());
            }
            self.follow_stream = action == "Follow";
            self.message = if self.follow_stream {
                "Following the stream"
            } else {
                "View paused. Capture continues."
            }
            .into();
            if self.follow_stream {
                if matches!(self.response_source, ResponseSource::History { .. }) {
                    self.response_source = ResponseSource::Current;
                    self.response = None;
                    self.formatted = None;
                }
                self.resume_preview(cx);
                self.response_scroll.scroll_to_bottom()
            }
            return Ok(());
        }
        if matches!(
            action,
            "Recall" | "Store message" | "Duplicate message" | "Update message" | "Remove message"
        ) {
            let r = self
                .data
                .requests
                .get(self.data.selected)
                .ok_or("Select the active socket")?;
            if self.dialog
                || r.kind != "WebSocket"
                || self.job.is_some()
                    && !self
                        .channel
                        .as_ref()
                        .is_some_and(|(owner, _)| owner.id == r.id)
            {
                return Err("Select the active socket".into());
            }
            let messages = &mut self.data.preferences.socket_messages;
            if action == "Recall" {
                let item = messages
                    .get(&r.id)
                    .and_then(|list| list.get(index))
                    .ok_or("Message no longer available")?;
                self.fields[33].update(cx, |s, cx| s.set_value(item.clone(), window, cx));
                self.recalled = Some(index);
                self.message = "Message loaded. Choose a send type when ready.".into()
            } else {
                let value = self.fields[33].read(cx).value().to_string();
                if (action == "Store message" && value.is_empty()) || value.len() > 2 * 1024 * 1024
                {
                    return Err("Enter a message up to 2 MiB".into());
                }
                if matches!(action, "Store message" | "Duplicate message") {
                    let list = messages.entry(r.id.clone()).or_default();
                    if action == "Store message" && list.contains(&value) {
                        return Err("Message already stored".into());
                    }
                    if list.len() >= 32
                        || list.iter().map(String::len).sum::<usize>() + value.len()
                            > 4 * 1024 * 1024
                    {
                        return Err("Limit of 32 messages and 4 MiB per socket".into());
                    }
                    if action == "Duplicate message" {
                        let source = self
                            .recalled
                            .filter(|&i| list.get(i) == Some(&value))
                            .ok_or("Recall the original message before duplicating it")?;
                        let names = self
                            .data
                            .preferences
                            .socket_message_names
                            .entry(r.id.clone())
                            .or_default();
                        let original = names
                            .get(&source)
                            .cloned()
                            .unwrap_or_else(|| format!("#{}", source + 1));
                        let base = original.chars().take(112).collect::<String>();
                        let name = (1..=33)
                            .map(|n| format!("{base} (copy {n})"))
                            .find(|candidate| !names.values().any(|name| name == candidate))
                            .ok_or("Could not name the copied message")?;
                        names.insert(list.len(), name);
                    }
                    self.recalled = Some(list.len());
                    list.push(value);
                    self.message =
                        "Message stored in memory. Save encrypts it on this device.".into()
                } else if action == "Update message" {
                    let list = messages.get_mut(&r.id).ok_or("No messages stored")?;
                    let idx = self
                        .recalled
                        .filter(|&i| i < list.len())
                        .ok_or("Recall a message before updating it")?;
                    if list.iter().map(String::len).sum::<usize>() - list[idx].len() + value.len()
                        > 4 * 1024 * 1024
                    {
                        return Err("Limit of 4 MiB per socket".into());
                    }
                    let names = self.data.preferences.socket_message_names.get(&r.id);
                    let label = |i| names.and_then(|labels| labels.get(&i));
                    if list
                        .iter()
                        .enumerate()
                        .any(|(i, item)| i != idx && item == &value && label(i) == label(idx))
                    {
                        return Err("Message already stored".into());
                    }
                    list[idx] = value;
                    self.message = format!(
                        "Message #{} updated. Save encrypts it on this device.",
                        idx + 1
                    );
                } else {
                    let list = messages.get_mut(&r.id).ok_or("No messages stored")?;
                    let idx = self
                        .recalled
                        .filter(|&i| list.get(i) == Some(&value))
                        .ok_or("Recall a stored message before removing it")?;
                    list.remove(idx);
                    if list.is_empty() {
                        messages.remove(&r.id);
                    }
                    self.recalled = None;
                    let labels = &mut self.data.preferences.socket_message_names;
                    if let Some(names) = labels.get_mut(&r.id) {
                        names.remove(&idx);
                        for (index, label) in names.split_off(&(idx + 1)) {
                            names.insert(index - 1, label);
                        }
                        if names.is_empty() {
                            labels.remove(&r.id);
                        }
                    }
                    self.message = "Stored message removed".into()
                }
            }
            self.confirm = None;
            return Ok(());
        }
        if let Some((owner, tx)) = &self.channel {
            if matches!(
                action,
                "Commit" | "EOF" | "Text" | "JSON" | "Binary" | "Ping" | "Close WS"
            ) && self
                .job
                .as_ref()
                .is_some_and(|job| job.load(Ordering::Acquire))
            {
                return Err("Stream is stopping. Start a new session to send messages.".into());
            }
            if matches!(action, "Commit" | "EOF") {
                let r = self.data.editor_request();
                if owner.id != r.id || r.kind != "gRPC" || self.grpc_eof {
                    return Err("No active gRPC input stream".into());
                }
                let mut private = false;
                let payload = if action == "EOF" {
                    String::new()
                } else {
                    if self.schema_key(cx) != self.stream_identity {
                        return Err(
                            "Endpoint or environment changed. Start a new gRPC stream.".into()
                        );
                    }
                    let text = self.fields[56].read(cx).value();
                    if text.len() > 2 * 1024 * 1024 || text.trim().is_empty() {
                        return Err("Enter a gRPC JSON message up to 2 MiB".into());
                    }
                    let mut probe = r.clone();
                    probe.body = text.to_string();
                    let (rendered, sensitive) =
                        self.data.prepare_with_inputs(&probe, &self.inputs)?;
                    private = sensitive;
                    if self
                        .stream_destination
                        .as_ref()
                        .is_some_and(|url| url != &rendered.url)
                    {
                        return Err("Rendered endpoint changed. Start a new gRPC stream.".into());
                    }
                    let payload = rendered.body;
                    if payload.trim().is_empty() || payload.len() > 2 * 1024 * 1024 {
                        return Err("Invalid rendered message size".into());
                    }
                    serde_json::from_str::<serde_json::Value>(&payload)
                        .map_err(|_| "Expected one gRPC JSON message")?;
                    payload
                };
                tx.try_send(payload)
                    .map_err(|_| "Input queue full or gRPC stream closed")?;
                self.private_message |= private;
                self.grpc_eof = action == "EOF";
                self.message = if self.grpc_eof {
                    "Input closed. Waiting for the server."
                } else {
                    "Message queued"
                }
                .into();
                return Ok(());
            }
            if matches!(action, "Text" | "JSON" | "Binary" | "Ping" | "Close WS") {
                let request = self.data.editor_request();
                if owner.id != request.id || request.kind != "WebSocket" {
                    return Err("Return to the active socket".into());
                }
                let mut private = false;
                let mut message = if action == "Close WS" {
                    serde_json::json!({"type":"close","code":1000})
                } else {
                    if !owner.is_current(self, cx) || self.stream_identity != self.schema_key(cx) {
                        return Err(
                            "Endpoint or environment changed. Start a new WebSocket session."
                                .into(),
                        );
                    }
                    let mut payload = self.fields[33].read(cx).value();
                    let limit = 2 * 1024 * 1024usize;
                    if payload.contains("{{") || payload.contains("{%") {
                        if payload.len() > limit {
                            return Err("Message template exceeds 2 MiB".into());
                        }
                        let mut probe = request.clone();
                        probe.body = payload.to_string();
                        probe.body_mode = if action == "JSON" { "json" } else { "text" }.into();
                        let (rendered, sensitive) =
                            self.data.prepare_with_inputs(&probe, &self.inputs)?;
                        if self.stream_destination.as_ref() != Some(&rendered.url) {
                            return Err(
                                "Rendered endpoint changed. Start a new WebSocket session.".into(),
                            );
                        }
                        payload = rendered.body.into();
                        private = sensitive;
                    }
                    let kind = match action {
                        "Binary" => {
                            use base64::{Engine as _, engine::general_purpose::STANDARD};
                            if payload.len() > limit.div_ceil(3) * 4
                                || STANDARD
                                    .decode(payload.as_bytes())
                                    .map_err(|_| "Invalid WebSocket binary Base64")?
                                    .len()
                                    > limit
                            {
                                return Err("Binary message exceeds 2 MiB".into());
                            }
                            "binary"
                        }
                        "Ping" if payload.len() > 125 => {
                            return Err("Ping exceeds 125 bytes".into());
                        }
                        "Ping" => "ping",
                        _ if payload.len() > limit => return Err("Message exceeds 2 MiB".into()),
                        "JSON" => {
                            serde_json::from_str::<serde_json::Value>(payload.as_ref()).map_err(
                                |e| {
                                    format!(
                                        "Invalid JSON at line {}, column {}",
                                        e.line(),
                                        e.column()
                                    )
                                },
                            )?;
                            "text"
                        }
                        _ => "text",
                    };
                    serde_json::json!({"type":kind,"data":payload.as_ref()})
                };
                let sequence = self.ws_sequence + 1;
                message["sequence"] = sequence.into();
                message["queued_ms"] = stream::ws_clock_ms().into();
                tx.try_send(message.to_string())
                    .map_err(|_| "Message queue full or socket closed")?;
                self.private_message |= private;
                self.ws_sequence = sequence;
                self.message =
                    format!("Message {sequence} queued. See the transcript for delivery status.");
                return Ok(());
            }
            if (matches!(action, "Format" | "Copy") || action == "Preview" && index == 1)
                && matches!(self.response_source, ResponseSource::Live)
                && !owner.is_current(self, cx)
            {
                return Err("The live connection settings changed. Return to the original request or reconnect.".into());
            }
            if action == "Preview" && index == 1 && self.data.editor_request().id == owner.id {
                self.fields[10].update(cx, |field, cx| field.set_value("", window, cx));
                self.show_body();
                return Ok(());
            }
            if action == "Format" && self.data.editor_request().id == owner.id {
                return self.format_output(cx);
            }
            if action == "Copy" && self.data.editor_request().id == owner.id {
                self.copy_response(window)?;
                return Ok(());
            }
        }
        if self.dialog && action != "Cancel" {
            return Err("Finish or cancel the Windows file dialog.".into());
        }
        if action == "Response:page" {
            return self.load_response_page(index, window, cx);
        }
        if matches!(action, "Wider" | "Narrower") {
            let split = &mut self.data.preferences.split;
            let current = if *split == 0 { 50 } else { *split };
            *split = current
                .saturating_add_signed(if action == "Wider" { 5 } else { -5 })
                .clamp(30, 70);
            self.schedule_save(cx);
            return Ok(());
        }
        if action == "Cancel" {
            self.run_ui.replay = None;
            if let Some(c) = &self.job {
                c.store(true, Ordering::Relaxed);
                self.message = "Cancelling…".into()
            } else if self.confirm.take().is_some() {
                self.pending = None;
                self.har_review = None;
                self.backup_review = None;
                if self.ui.active_tool == Some(Tool::Import) {
                    self.restore_request_result();
                }
                self.message = "Cancelled".into();
            } else if self.panel == 5 && self.env_review.is_some() {
                self.import_environment("Env cancel", 0, window, cx)?;
            }
            return Ok(());
        }
        if self.job.is_some() && self.message_tag_action(action, index) {
            self.capture(cx);
            return self.edit_tag(action, index, window, cx);
        }
        if self.ui.runner_action.is_some() && action == "Report view" && matches!(index, 0 | 2 | 4)
        {
            self.report_view = match index {
                2 => ReportView::Failures,
                4 => ReportView::Passed,
                _ => ReportView::Results,
            };
            self.run_ui.page = 0;
            self.run_ui.expanded = None;
            return Ok(());
        }
        if self.ui.runner_action.is_some()
            && matches!(action, "Runner expand" | "Runner detail" | "Runner page")
        {
            return self.runner_event(action, index, window, cx);
        }
        if self.job.is_some()
            && !(self.switching
                && matches!(
                    action,
                    "Tab" | "Select" | "History" | "History scope" | "SelectTab"
                ))
        {
            return Err("Wait for the current operation or cancel it".into());
        }
        if matches!(action, "Previous" | "Next") {
            self.review_page(if action == "Next" {
                self.page + 1
            } else {
                self.page.saturating_sub(1)
            });
            return Ok(());
        }
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        if !matches!(
            action,
            "Tab" | "Select" | "SelectTab" | "Close tab" | "Close request"
        ) {
            for (i, field) in self.fields.0.iter().enumerate() {
                if let Some(field) = field {
                    // Hash UTF-8 directly, with the same field separator for lazy and live editors.
                    for chunk in field.read(cx).text().chunks() {
                        hash.write(chunk.as_bytes());
                    }
                } else if let Some((_, _, value, _)) = self
                    .pending_fields
                    .iter()
                    .find(|(_, index, _, _)| *index == i)
                {
                    hash.write(value.as_bytes());
                }
                hash.write_u8(0xff);
            }
            self.edited_scope.hash(&mut hash);
            self.tree.target.hash(&mut hash);
        }
        if self.fields[7].read(cx).value().as_str() != self.data.editor_request().folder {
            model::validate_folder_depth(&self.fields[7].read(cx).value())?;
        }
        self.capture(cx);
        let current_scope = Workspace::scope(self.data.editor_request());
        let collection_scope = format!("{}/", self.data.editor_request().collection);
        if self.ui.active_tool != Some(Tool::Manage)
            && self.edited_scope != collection_scope
            && self.edited_scope != current_scope
            && !current_scope
                .strip_prefix(&self.edited_scope)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            self.edit_scope(current_scope, window, cx);
        }
        if matches!(action, "Run all" | "Run + tests") {
            self.data.hydrate_all()?;
            let spec = self.run_spec(action, cx)?;
            spec.settings.hash(&mut hash);
            spec.csv.hash(&mut hash);
            spec.only.hash(&mut hash);
            spec.perf.hash(&mut hash);
            spec.vus.hash(&mut hash);
        }
        if matches!(
            action,
            "Run all"
                | "Collection:reload"
                | "Run + tests"
                | "Run script"
                | "Run with response"
                | "Send raw query"
        ) {
            fingerprint(&self.data).hash(&mut hash);
            self.inputs.values.hash(&mut hash);
            for request in &self.data.requests {
                self.network.requests.get(&request.id).hash(&mut hash);
                self.signing.get(&request.id).hash(&mut hash);
            }
        }
        if action == "Remove output" {
            index.hash(&mut hash);
            self.data.editor_request().id.hash(&mut hash);
            self.data.editor_request().outputs.hash(&mut hash);
        }
        if action == "Auth adopt" {
            index.hash(&mut hash);
            self.data.auth_choices.hash(&mut hash);
        }
        let previous = std::mem::replace(&mut self.review_hash, hash.finish());
        let confirmed = self.confirm.take() == Some(action) && previous == self.review_hash;
        if !confirmed {
            self.pending = None;
            self.har_review = None;
            self.backup_review = None;
        }
        if self.ui.active_tool != Some(Tool::Runner)
            && !matches!(
                action,
                "Copy"
                    | "PDF back"
                    | "PDF next"
                    | "Download"
                    | "Save view"
                    | "History scope"
                    | "History group"
                    | "History more"
                    | "Clear history"
            )
        {
            self.page_info = None;
            self.picture = None;
            self.player = None;
        }
        if matches!(
            action,
            "Pick tag"
                | "Choose tag"
                | "Edit tag"
                | "Tag page"
                | "Insert expression"
                | "Dismiss tags"
        ) {
            return self.edit_tag(action, index, window, cx);
        }
        self.picker = None;
        let selected = self.data.selected;
        let action = if action == "Import env" && self.fields[5].read(cx).value().trim().is_empty()
        {
            "Open"
        } else {
            action
        };
        if matches!(action, "Auth clear" | "Auth adopt") && !confirmed {
            self.confirm = Some(action);
            self.message = if action == "Auth adopt" {
                "Click again to use this credential for all environments and replace the other saved defaults."
            } else {
                "Requests inheriting this credential will stop using it in all environments."
            }.into();
            return Ok(());
        }
        if action.starts_with("Auth ") {
            return self.change_collection_auth(action, index, window, cx);
        }
        if action.starts_with("Runner ") {
            return self.runner_event(action, index, window, cx);
        }
        if action == "Choose CSV" {
            let cancel = Arc::new(AtomicBool::new(false));
            let task = files::pick_csv(cx, cancel.clone());
            self.dialog = true;
            self.job = Some(cancel.clone());
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |app, cx| {
                    let Some(cancelled) = app.finish_job(&cancel) else {
                        return;
                    };
                    app.message = match result {
                        _ if cancelled => "Cancelled".into(),
                        Ok(None) => "Cancelled".into(),
                        Err(error) => error,
                        Ok(Some(csv)) => {
                            app.runner_csv = Some(Arc::new(csv));
                            app.report_view = ReportView::Preview;
                            "CSV loaded for this session".into()
                        }
                    };
                    cx.notify();
                });
            })
            .detach();
            return Ok(());
        }
        if action == "Remove CSV" {
            self.runner_csv = None;
            self.report_view = ReportView::Preview;
            self.message = "Using saved collection variables".into();
            return Ok(());
        }
        if action == "Advanced settings" {
            self.ui.runner_advanced = !self.ui.runner_advanced;
            return Ok(());
        }
        if action == "Scope" && index != 0 {
            self.report_view = ReportView::Preview;
            self.ui.runner_picker = (self.ui.runner_picker != Some(index)).then_some(index);
            return Ok(());
        }
        if matches!(
            action,
            "Scope" | "Pick collection" | "Pick request" | "Rounds" | "Expected"
        ) {
            let (action, index, target) = match action {
                "Pick collection" => ("Scope", 1, index),
                "Pick request" => ("Scope", 2, index),
                _ => (action, index, selected),
            };
            let settings = runner::preset(
                &self.fields[18].read(cx).value(),
                action,
                index,
                self.data
                    .requests
                    .get(target)
                    .ok_or("Runner selection changed")?,
            )?;
            self.ui.runner_picker = None;
            if action == "Scope" {
                self.run_ui.items = None;
            }
            self.report_view = ReportView::Preview;
            self.fields[18].update(cx, |field, cx| field.set_value(settings, window, cx));
            self.message = "Runner settings updated".into();
            return Ok(());
        }
        if matches!(action, "Run all" | "Run + tests") && !confirmed {
            self.show_tool(Tool::Runner);
            if self.run_ui.replay.is_none() {
                self.report_view = ReportView::Preview;
            }
            self.ui.drawer = None;
            let spec = self.run_spec(action, cx)?;
            if action != "Run all"
                && runner::plan(&self.data, &spec.settings, spec.csv.as_deref())?
                    .requests
                    .iter()
                    .all(|&i| !self.data.requests[i].has_tests())
            {
                return Err(
                    "Open Scripts and add a test first, or choose Run for status checks only."
                        .into(),
                );
            }
        }
        if action == "Tab" {
            if self.panel == 3 && index == 3 {
                return Ok(());
            }
            self.auth_ui = Default::default();
            self.row_mode =
                matches!(index, 1 | 2) && row_kind(index, self.data.editor_request()).is_some();
            if self.row_mode {
                self.fields[47].update(cx, |s, cx| {
                    s.set_placeholder(
                        if index == 1 {
                            "Name: value"
                        } else {
                            "key=value"
                        },
                        window,
                        cx,
                    );
                    s.set_value("", window, cx);
                });
            }
            self.row = None;
            self.panel = index;
            return Ok(());
        }
        if action == "Collection:reload" {
            return self.review_reload(confirmed, window, cx);
        }
        if action == "Workspace:settings" {
            self.check_auth_switch(cx)?;
            self.load_workspace_list();
            self.show_tool(Tool::Workspace);
            return self.collection_action("Workspace:general", 0, window, cx);
        }
        if action == "Workspace:git" {
            return self.git_action("Git:settings", 0, window, cx);
        }
        if action.starts_with("Collection:") || action.starts_with("Workspace:") {
            return self.collection_action(action, index, window, cx);
        }
        if action.starts_with("Git:") {
            return self.git_action(action, index, window, cx);
        }
        let identity = self.schema_key(cx);
        let mut empty;
        let r = if let Some(request) = self.data.requests.get_mut(selected) {
            request
        } else {
            empty = Request::empty_editor();
            &mut empty
        };
        let group = self.tree.target.as_str();
        match action {
            "Read OS" | "OS info" | "Bind cookie" if !confirmed => {
                self.confirm = Some(action);
                self.message = if action == "OS info" {
                    "Click again to share this Windows snapshot with this request. Use arch, platform, hostname, release, freemem, cpus or userInfo."
                } else {
                    "Click again to make this value available to templates for this request."
                }.into();
            }
            "Session inputs" => self.ui.session_inputs_open = !self.ui.session_inputs_open,
            "Text file" | "Base64 file" | "Bind prompt" | "Read OS" | "OS info" | "Bind cookie" => {
                self.bind_input(action, window, cx)?
            }
            "Copy output" | "Remove output" | "Edit outputs" | "Add variable" => {
                return self.manage_outputs(action, index, confirmed, window, cx);
            }
            "Clear outputs" => {
                self.send_outputs
                    .remove(&self.data.environment_key(self.data.editor_request()));
                self.message = "Session outputs cleared".into();
            }
            "Clear inputs" => {
                self.inputs = Default::default();
                self.fields[50].update(cx, |s, cx| s.set_value("", window, cx));
                self.message = "Session inputs cleared".into()
            }
            "List tests" => {
                let source = self.fields[5].read(cx).value();
                let tests = runner::import_tests(&source)?;
                if tests.is_empty() {
                    return Err("No scripts found".into());
                }
                self.message = format!(
                    "{} scripts. Choose one to review without running it.",
                    tests.len()
                );
                self.test_pending = None;
                self.imported_tests = Some((source, tests))
            }
            "Insert example" | "Insert at cursor" => self.insert_example(index, window, cx)?,
            "Load test" | "Load hook" => {
                let script = if action == "Load hook" {
                    &self
                        .request_scripts
                        .get(&r.id)
                        .and_then(|entries| entries.get(index))
                        .ok_or("Imported script no longer available")?
                        .1
                } else {
                    let (_, tests) = self
                        .imported_tests
                        .as_ref()
                        .filter(|(source, _)| *source == self.fields[5].read(cx).value())
                        .ok_or("Import changed. List tests again.")?;
                    &tests.get(index).ok_or("Test no longer available")?.1
                };
                if !self.fields[26].read(cx).value().is_empty()
                    && (!confirmed || self.test_pending != Some(index))
                {
                    self.test_pending = Some(index);
                    self.confirm = Some(action);
                    self.message =
                        "Click the same script again to replace the current script.".into()
                } else {
                    self.fields[26].update(cx, |s, cx| s.set_value(script.clone(), window, cx));
                    self.schedule_save(cx);
                    self.test_pending = None;
                    self.panel = 8;
                    self.row_mode = false;
                    self.message = "Review the script before running it.".into()
                }
            }
            "Cancel tests" => {
                self.cancel_pending_tests();
                self.ui.test_result = Some("Cancelled".into());
            }
            "Run with response" if !confirmed => {
                let response = runner::recorded_response(&self.data).map_err(|error| {
                    self.ui.test_result = Some(format!("Tests not run\n{error}"));
                    self.ui.response_tab = Some("Test Results");
                    self.headers = false;
                    error
                })?;
                self.message = format!(
                    "Click again to share the latest saved {} headers and body ({} B) with this script.",
                    response.status,
                    response.headers.len() + response.body.len()
                );
                self.confirm = Some(action);
            }
            "Run script" if !confirmed => {
                self.confirm = Some(action);
                self.message = "Click Run script again to execute this script.".into()
            }
            "Run script" | "Run with response" => {
                if let Err(error) = self.start(action, cx) {
                    self.ui.test_result = Some(format!("Tests not run\n{error}"));
                    self.ui.response_tab = Some("Test Results");
                    self.headers = false;
                    return Err(error);
                }
            }

            "Pin" => {
                r.pinned = !r.pinned;
                self.sidebar.invalidate();
            }
            "Close tab" | "Close request" => {
                let closing = if action == "Close tab" {
                    selected
                } else {
                    index
                };
                let id = self
                    .data
                    .requests
                    .get(closing)
                    .ok_or("Request no longer exists")?
                    .id
                    .clone();
                self.data.preferences.tabs.retain(|v| v != &id);
                self.schedule_save(cx);
            }
            "Filter collection" => self.only_collection = !self.only_collection,
            "History group" => self.toggle_history_group(index, cx),
            "History scope" => {
                if index == 1
                    && let ResponseSource::History {
                        index: selected, ..
                    } = self.response_source
                    && self
                        .data
                        .history
                        .get(selected)
                        .is_none_or(|h| h.request.id != self.data.editor_request().id)
                {
                    self.restore_request_result();
                }
                self.request_history = index == 1;
                self.collections.history_page = 0;
            }
            "History more" => self.collections.history_page += 1,
            "Move" => {
                let name = self.fields[27].read(cx).value();
                let name = name.trim();
                if name.is_empty() || name.contains('/') || name.chars().any(char::is_control) {
                    return Err("Enter a valid collection name".into());
                }
                let old = r.collection.clone();
                if name == old {
                    return Ok(());
                }
                if !self.data.requests.iter().any(|r| r.collection == name)
                    && !self.data.library.empty_collections.contains(name)
                    && self.data.reserved_collection(name)
                {
                    return Err("That name is reserved by existing settings".into());
                }
                if !confirmed {
                    self.confirm = Some(action);
                    self.message = format!(
                        "Move to {name}? Inherited authentication and variables will change. Session credentials will be cleared."
                    );
                    return Ok(());
                }
                let r = &mut self.data.requests[selected];
                let id = r.id.clone();
                r.file_cookies.clear();
                r.collection = name.into();
                self.sidebar.invalidate();
                self.leave_collection(&id, &old);
                self.data.library.empty_collections.remove(name);
                self.open(selected, window, cx)
            }
            "Collection variables" => {
                let scope = format!("{}/", r.collection);
                self.edit_scope(scope, window, cx);
                self.message = "Editing collection variables.".into();
            }
            "Target folder" => {
                let path = model::canonical_folder(&r.folder);
                if path.is_empty() || index >= path.split('/').count() {
                    return Err("Choose a folder on the current request path.".into());
                }
                let folder = path
                    .split('/')
                    .take(index + 1)
                    .collect::<Vec<_>>()
                    .join("/");
                let scope = format!("{}/{folder}", r.collection);
                self.edit_scope(scope, window, cx);
                self.message = format!("Editing folder {folder} and its variables.");
            }
            "New folder" => {
                let next = self
                    .data
                    .new_folder_request(group, &self.fields[31].read(cx).value())?;
                let scope = Workspace::scope(&next);
                self.data.preferences.collapsed.retain(|path| {
                    !scope
                        .strip_prefix(path.trim_end_matches('/'))
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
                });
                self.fields[19].update(cx, |s, cx| s.set_value("", window, cx));
                self.data.library.empty_collections.remove(&next.collection);
                self.data.requests.push(next);
                self.sidebar.invalidate();
                self.message = "Created with a first request.".into();
            }
            "Delete collection" | "Remove env" if !confirmed => {
                let description = match action {
                    "Remove env" => {
                        let name = self.fields[28].read(cx).value();
                        if name.trim().is_empty() {
                            format!("base environment overrides in {}", self.ui.collection)
                        } else {
                            format!("environment {} in {}", name.trim(), self.ui.collection)
                        }
                    }
                    _ => format!(
                        "collection {} with {} requests, variables and cookies",
                        self.data.group_target(group)?.0,
                        self.data
                            .requests
                            .iter()
                            .filter(|r| r.collection == group.trim_end_matches('/'))
                            .count()
                    ),
                };
                self.confirm = Some(action);
                self.message = format!("This will remove {description}.")
            }
            "Collection up" | "Collection down" | "Folder up" | "Folder down" => {
                self.sidebar.invalidate();
                self.data.shift_group(group, action.ends_with("up"))?;
                self.message = "Sidebar order updated.".into()
            }
            "Move folder" | "Rename folder" | "Copy folder" | "Delete folder"
            | "Rename collection" | "Copy collection" | "Delete collection" => {
                self.check_auth_switch(cx)?;
                let (collection, selected_folder) = self.data.group_target(group)?;
                let owner = collection.to_owned();
                let deleting_open_folder = action == "Delete folder"
                    && self.ui.active_tool == Some(Tool::Manage)
                    && self
                        .edited_scope
                        .strip_prefix(group)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
                let current_id = self.data.editor_request().id.clone();
                let current_scope = Workspace::scope(self.data.editor_request());
                let target = if action.starts_with("Delete") {
                    SharedString::default()
                } else {
                    self.fields[31].read(cx).value()
                };
                if action == "Delete folder" && !confirmed {
                    let count = self
                        .data
                        .requests
                        .iter()
                        .filter(|r| {
                            r.collection == owner
                                && (model::canonical_folder(&r.folder) == selected_folder
                                    || model::canonical_folder(&r.folder)
                                        .strip_prefix(selected_folder)
                                        .is_some_and(|s| s.starts_with('/')))
                        })
                        .count();
                    self.confirm = Some(action);
                    self.message = format!(
                        "Remove {selected_folder}, its variables, subfolders and {count} requests? The collection will stay."
                    );
                    return Ok(());
                }
                if matches!(
                    action,
                    "Copy collection"
                        | "Copy folder"
                        | "Rename collection"
                        | "Move folder"
                        | "Rename folder"
                ) {
                    self.data.hydrate_all()?;
                }
                let next = self.data.group(action, &target, group)?;
                self.sidebar.invalidate();
                self.grpc_session.clear();
                if action.starts_with("Delete") {
                    self.schema_cache = Default::default();
                }
                let ids: std::collections::HashSet<_> =
                    self.data.requests.iter().map(|r| &r.id).collect();
                self.network.requests.retain(|id, _| ids.contains(id));
                self.request_scripts.retain(|id, _| ids.contains(id));
                self.signing.retain(|id, _| ids.contains(id));
                if action == "Rename collection" {
                    let target = target.trim();
                    self.data.library.rename(&owner, target);
                    if self.ui.collection == owner {
                        self.ui.collection = target.into();
                    }
                    if self.ui.environment_collection.as_deref() == Some(&owner) {
                        self.ui.environment_collection = Some(target.into());
                    }
                    for visit in &mut self.ui.visited {
                        if let tabs::Visit::Tool(Tool::Manage, name) = visit
                            && *name == owner
                        {
                            *name = target.into();
                        }
                    }
                    for t in &mut self.ui.tools {
                        if t.tool == Tool::Manage && t.name == owner {
                            t.name = target.into();
                            t.scope = t.scope.as_ref().and_then(|scope| {
                                scope
                                    .strip_prefix(&owner)
                                    .map(|suffix| format!("{target}{suffix}"))
                            });
                        }
                    }
                    let pending = &mut self.data.preferences.pending_no_auth;
                    if let Some(ids) = pending.remove(&owner) {
                        pending.insert(target.into(), ids);
                    }
                    if let Some(auth) = self.data.collection_auth.remove(&owner) {
                        self.data.collection_auth.insert(target.into(), auth);
                    }
                    if let Some(choices) = self.data.auth_choices.remove(&owner) {
                        self.data.auth_choices.insert(target.into(), choices);
                    }
                    cookies::rename_collection(&owner, target);
                    if let Some(saved) = self.data.preferences.saved_cookies.remove(&owner) {
                        self.data
                            .preferences
                            .saved_cookies
                            .insert(target.into(), saved);
                    }
                } else if action == "Delete folder" {
                    self.data.keep_empty(&owner);
                } else if action == "Delete collection" {
                    self.ui
                        .tools
                        .retain(|t| t.tool != Tool::Manage || t.name != owner);
                    if self.ui.environment_collection.as_deref() == Some(&owner) {
                        self.ui.environment_collection = None;
                    }
                    if self.ui.active_tool == Some(Tool::Manage) && self.ui.collection == owner {
                        self.return_to_request();
                    }
                    self.data.retire_collection(&owner);
                    cookies::clear_collection(&owner)
                }
                if let Some(index) = self.data.requests.iter().position(|r| r.id == current_id) {
                    self.data.selected = index;
                    if Workspace::scope(self.data.editor_request()) != current_scope {
                        self.load_editor(index, window, cx);
                    } else if self.ui.collection == owner && action == "Delete collection" {
                        self.ui
                            .collection
                            .clone_from(&self.data.editor_request().collection);
                        self.bind_environment(window, cx);
                    }
                } else {
                    self.load_surviving_editor(next, window, cx);
                }
                if deleting_open_folder {
                    self.edit_scope(format!("{owner}/"), window, cx);
                    self.manage_collection(&owner, 2, None, window, cx)?;
                }
            }
            "Use env" | "Remove env" | "Choose env" | "Base environment" => {
                let collection = self.ui.collection.clone();
                let p = &mut self.data.preferences;
                let prefix = format!("{}/", collection);
                let name = if action == "Base environment" {
                    String::new()
                } else if action == "Choose env" {
                    p.environments
                        .keys()
                        .filter_map(|k| k.strip_prefix(&prefix))
                        .filter(|name| !name.is_empty())
                        .nth(index)
                        .ok_or("Environment missing")?
                        .to_owned()
                } else {
                    self.fields[28].read(cx).value().trim().to_owned()
                };
                if name.contains('/') || name.chars().any(char::is_control) {
                    return Err("Enter a valid environment name".into());
                }
                if self.panel == 3 && matches!(action, "Base environment" | "Choose env") {
                    if p.selected_env.get(&collection).map_or("", String::as_str) == name {
                        return Ok(());
                    }
                    self.check_auth_switch(cx)?;
                }

                let p = &mut self.data.preferences;
                if action == "Remove env" {
                    if p.environments.remove(&format!("{prefix}{name}")).is_none() {
                        return Err("No saved environment with this name".into());
                    }
                    self.data
                        .tokens
                        .retain(|_, t| t.environment_key != format!("{prefix}{name}"));
                    for entry in &mut self.data.history {
                        if entry.request.collection == collection
                            && entry.environment.as_deref() == Some(name.as_str())
                        {
                            entry.detached = true;
                        }
                    }
                    if p.selected_env.get(&collection) == Some(&name) {
                        p.selected_env.remove(&collection);
                    }
                } else if name.is_empty() {
                    p.selected_env.remove(&collection);
                } else {
                    p.environments.entry(format!("{prefix}{name}")).or_default();
                    p.selected_env.insert(collection.clone(), name);
                }
                self.refresh_environment(window, cx);
            }
            "Renderer" if cfg!(insomnium_warp) => {
                let software = index == 1;
                if self.data.preferences.software_rendering != software {
                    self.data.preferences.software_rendering = software;
                    self.schedule_save(cx);
                    self.message = "Hardware acceleration changed. Restart after saving.".into();
                }
            }
            "Editor font +" | "Editor font −" => {
                let size = self.data.preferences.editor_size();
                let next = if action == "Editor font +" {
                    size + 1
                } else {
                    size - 1
                };
                self.data.preferences.editor_font_size = Some(next.clamp(10, 32));
                self.schedule_save(cx);
                window.refresh();
            }
            "Accent color" => {
                let accent = theme::ACCENTS.get(index).ok_or("Unknown accent color")?;
                self.data.preferences.accent_color = (index != 0).then(|| accent.name.to_owned());
                self.sidebar.invalidate();
                self.theme(window, cx);
                self.schedule_save(cx);
            }
            "Theme" | "Nocturne" | "Dark" | "Light" | "Zoom +" | "Zoom −" => {
                let p = &mut self.data.preferences;
                match action {
                    "Theme" => p.light = !p.light,
                    "Nocturne" | "Dark" | "Light" => {
                        p.light = action == "Light";
                        p.nocturne = action == "Nocturne";
                    }
                    "Zoom +" => p.zoom = p.zoom.saturating_add(1).min(6),
                    _ => p.zoom = p.zoom.saturating_sub(1).max(-4),
                }
                self.theme(window, cx);
                self.schedule_save(cx);
            }
            "Open URL" => {
                let raw = r.url.trim();
                if raw.contains(['{', '}']) || raw.chars().any(char::is_control) {
                    return Err("Use a literal HTTPS address".into());
                }
                let target = url::Url::parse(raw)
                    .ok()
                    .filter(|url| {
                        url.scheme() == "https"
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                    .ok_or("Use an HTTPS URL without credentials")?;
                if !confirmed {
                    self.confirm = Some(action);
                    self.message = format!(
                        "Open {} including its path and query in the default browser? Click Open URL again.",
                        target.origin().ascii_serialization()
                    );
                } else {
                    let running = Arc::new(AtomicBool::new(false));
                    self.job = Some(running.clone());
                    self.message = "Opening the default browser…".into();
                    let cancel = running.clone();
                    let task = cx.background_executor().spawn(async move {
                        if cancel.load(Ordering::Relaxed) {
                            return Err("Cancelled".to_string());
                        }
                        browser_auth::open_default_browser(&target)
                    });
                    cx.spawn(async move |this, cx| {
                        let result = task.await;
                        let _ = this.update(cx, |app, cx| {
                            if app.finish_job(&running).is_none() {
                                return;
                            }
                            app.message = match result {
                                Ok(()) => "Windows accepted the browser request".into(),
                                Err(error) => error,
                            };
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
            "ProtoJSON" | "Legacy Long" if r.kind == "gRPC" => {
                let schema = grpc::set_json_mode(&r.query, action == "Legacy Long")?;
                self.fields[2].update(cx, |s, cx| s.set_value(schema, window, cx));
                self.proto_review = None;
                self.message = format!("{action} selected. Body unchanged.")
            }
            "List sources" if r.kind == "gRPC" => {
                self.proto_list = Some((identity, protos::sources(&r.query)?, 0));
                self.message = "Choose a source to move or remove.".into()
            }
            "Select source" => {
                let (_, names, selected) = self
                    .proto_list
                    .as_mut()
                    .filter(|(key, names, _)| *key == identity && index < names.len())
                    .ok_or("List sources again after changing the request.")?;
                *selected = index;
                self.message = names[index].clone()
            }
            "Proto folder" | "Include folder" | "Move earlier" | "Move later" | "Remove source"
                if r.kind == "gRPC" =>
            {
                let cancel = Arc::new(AtomicBool::new(false));
                let task = if matches!(action, "Proto folder" | "Include folder") {
                    protos::pick(cx, r.clone(), action == "Include folder", cancel.clone())
                } else {
                    let name = self
                        .proto_list
                        .as_ref()
                        .filter(|(key, _, _)| *key == identity)
                        .and_then(|(_, names, i)| names.get(*i))
                        .cloned()
                        .ok_or("List sources again after changing the request.")?;
                    let edit = match action {
                        "Move earlier" => protos::SourceEdit::Earlier,
                        "Move later" => protos::SourceEdit::Later,
                        _ => protos::SourceEdit::Remove,
                    };
                    let req = r.clone();
                    let stop = cancel.clone();
                    cx.background_executor().spawn(async move {
                        protos::review_edit(req, &name, edit, &stop).map(Some)
                    })
                };
                self.proto_review = None;
                self.dialog = true;
                self.job = Some(cancel.clone());
                let executor = cx.background_executor().clone();
                cx.spawn(async move |this, cx| {
                    let result = match task.await {
                        Ok(Some(draft)) => {
                            let prepared = this.update(cx, |app, cx| {
                                if cancel.load(Ordering::Relaxed) || identity != app.schema_key(cx)
                                {
                                    return Err("Schema review discarded".to_string());
                                }
                                if !draft.query.contains("{{") && !draft.query.contains("{%") {
                                    return Ok((draft.query.clone(), false));
                                }
                                let mut request = app.data.requests[app.data.selected].clone();
                                request.query = draft.query.clone();
                                app.data.render_proto_sources(&request, &app.inputs)
                            });
                            match prepared {
                                Ok(Ok((rendered, private))) => {
                                    let stop = cancel.clone();
                                    executor
                                        .spawn(async move {
                                            draft.inspect(rendered, private, &stop).map(Some)
                                        })
                                        .await
                                }
                                Ok(Err(error)) => Err(error),
                                Err(_) => return,
                            }
                        }
                        Ok(None) => Ok(None),
                        Err(error) => Err(error),
                    };
                    let _ = this.update(cx, |app, cx| {
                        let Some(cancelled) = app.finish_job(&cancel) else {
                            return;
                        };
                        app.message = match result {
                            _ if cancelled || identity != app.schema_key(cx) => {
                                "Schema review discarded".into()
                            }
                            Ok(None) => "Cancelled".into(),
                            Err(e) => e,
                            Ok(Some((schema, response))) => {
                                app.proto_review = Some((identity, schema));
                                app.response_source = ResponseSource::Current;
                                app.transcript = false;
                                app.response = Some(response.into());
                                app.formatted = None;
                                app.headers = false;
                                "Review the source list and methods, then choose Apply sources."
                                    .into()
                            }
                        };
                        cx.notify();
                    });
                })
                .detach()
            }
            "Apply sources" if r.kind == "gRPC" => {
                let (_, schema) = self
                    .proto_review
                    .take()
                    .filter(|(key, _)| *key == identity)
                    .ok_or("Request changed. Review sources again.")?;
                self.fields[2].update(cx, |s, cx| s.set_value(schema, window, cx));
                self.proto_list = None;
                self.message = "Sources applied in memory. Save to keep them.".into();
            }
            "Clear sources" if r.kind == "gRPC" => {
                self.proto_list = None;
                self.proto_review = None;
                if confirmed {
                    self.fields[2].update(cx, |s, cx| s.set_value("", window, cx));
                    self.message = "Cleared schema and transport policy from Query.".into()
                } else {
                    self.confirm = Some(action);
                    self.message =
                        "Review Query. Click again to remove all schemas and policy settings."
                            .into()
                }
            }
            "Export messages" if r.kind == "WebSocket" => {
                let messages = self
                    .data
                    .preferences
                    .socket_messages
                    .get(&r.id)
                    .ok_or("No stored messages")?;
                let mut body = String::new();
                let names = self.data.preferences.socket_message_names.get(&r.id);
                for (index, item) in messages.iter().enumerate() {
                    let record = if let Some(name) = names.and_then(|names| names.get(&index)) {
                        serde_json::json!({"name":name,"value":item}).to_string()
                    } else {
                        serde_json::to_string(item).map_err(|e| e.to_string())?
                    };
                    body.push_str(&record);
                    body.push('\n')
                }
                self.response_source = ResponseSource::Current;
                self.transcript = false;
                self.response = Some(
                    Response {
                        status: format!("{} stored messages · JSON Lines", messages.len()),
                        body,
                        ..Default::default()
                    }
                    .into(),
                );
                self.headers = false;
                self.formatted = None;
                self.message =
                    "Use Copy or Save file. The export contains plaintext messages.".into()
            }
            "Import messages" if r.kind == "WebSocket" => {
                let raw = self.fields[5].read(cx).value();
                if raw.len() > 32 * 1024 * 1024 {
                    return Err("Message import exceeds 32 MiB".into());
                }
                let mut messages = self
                    .data
                    .preferences
                    .socket_messages
                    .get(&r.id)
                    .cloned()
                    .unwrap_or_default();
                #[derive(serde::Deserialize)]
                #[serde(untagged, deny_unknown_fields)]
                enum Draft {
                    Text(String),
                    Named { name: String, value: String },
                }
                let mut names = self
                    .data
                    .preferences
                    .socket_message_names
                    .get(&r.id)
                    .cloned()
                    .unwrap_or_default();
                let prior = messages.len();
                let mut total = messages.iter().map(String::len).sum::<usize>();
                for (i, line) in raw.lines().enumerate() {
                    if i >= 32 {
                        return Err("Import up to 32 messages at once".into());
                    }
                    let (name, value) = match serde_json::from_str::<Draft>(line) {
                        Ok(Draft::Text(value)) => (None, value),
                        Ok(Draft::Named { name, value }) if model::valid_draft_name(&name) => {
                            (Some(name), value)
                        }
                        _ => {
                            return Err(format!(
                                "Expected a JSON string or named message on line {}",
                                i + 1
                            ));
                        }
                    };
                    if value.len() > 2 * 1024 * 1024 {
                        return Err(format!("Invalid message length on line {}", i + 1));
                    }
                    if !messages
                        .iter()
                        .enumerate()
                        .any(|(index, v)| v == &value && names.get(&index) == name.as_ref())
                    {
                        total += value.len();
                        if total > 4 * 1024 * 1024 || messages.len() >= 32 {
                            return Err("Limit of 32 messages and 4 MiB per socket".into());
                        }
                        if let Some(name) = name {
                            names.insert(messages.len(), name);
                        }
                        messages.push(value);
                    }
                }
                let added = messages.len() - prior;
                if added == 0 {
                    return Err("No new messages".into());
                }
                if confirmed {
                    self.data
                        .preferences
                        .socket_messages
                        .insert(r.id.clone(), messages);
                    if !names.is_empty() {
                        self.data
                            .preferences
                            .socket_message_names
                            .insert(r.id.clone(), names);
                    }
                    self.message = format!("Added {added} messages. Save to keep them.")
                } else {
                    self.confirm = Some(action);
                    self.message = format!(
                        "Review {added} WebSocket messages for {} / {}. Choose Save messages to store them without sending.",
                        r.collection, r.name
                    )
                }
            }
            "Format body" => {
                self.ui.drawer = None;
                let pretty = response::format_body(&r.body, "")?;
                self.fields[0].update(cx, |input, cx| input.set_value(pretty, window, cx))
            }
            "Forget schema" => {
                self.schema_cache.remove(&r.id);
                self.completions = None;
                self.message = "Schema cache cleared for this request.".into()
            }
            "Choose completion" => {
                let (_, selector, names) = self
                    .completions
                    .take()
                    .filter(|(key, selector, _)| {
                        *key == identity && *selector == self.fields[38].read(cx).value()
                    })
                    .ok_or("Selector or request changed. Complete again.")?;
                let field = names.get(index).ok_or("Select a completion again")?;
                let schema = self
                    .schema_cache
                    .get(&r.id, identity)
                    .ok_or("Load or refresh a schema first")?;
                let (parent, _) = schema::completion_parts(schema, &selector);
                let path = if parent.is_empty() {
                    field.clone()
                } else {
                    format!("{parent}.{field}")
                };
                self.fields[38].update(cx, |input, cx| {
                    input.set_value(path, window, cx);
                    input.focus(window, cx);
                });
                self.message = "Selector updated.".into()
            }
            "Load schema" | "Describe" | "Complete" | "Generate" | "Use example" | "Operations"
            | "Lint query" | "Go to type" | "Choose operation" | "Apply query" => {
                let text = self.fields[39].read(cx).value();
                let name = self.fields[36].read(cx).value();
                let vars = self.fields[37].read(cx).value();
                let selector = self.fields[38].read(cx).value();
                if action == "Load schema" {
                    self.schema_cache.insert(&r.id, identity, &text)?;
                }
                self.completions = None;
                let schema = self.schema_cache.get(&r.id, identity);
                let selected = || schema.ok_or("Load or refresh a schema first");
                let body = match action {
                    "Load schema" => "Schema loaded for this endpoint".to_string(),
                    "Describe" => schema::describe(selected()?, &selector)?,
                    "Complete" => {
                        let schema = selected()?;
                        let (parent, prefix) = schema::completion_parts(schema, &selector);
                        let names = schema::complete(schema, parent, prefix)?;
                        let text = names.join("\n");
                        self.completions = Some((identity, selector.clone(), names));
                        text
                    }
                    "Generate" | "Use example" => {
                        let (kind, field) = selector
                            .split_once('.')
                            .ok_or("Enter query.field or mutation.field")?;
                        let operation = schema::build_operation(selected()?, kind, field)?;
                        if action == "Use example" {
                            let variables = schema::build_variables(selected()?, kind, field)?;
                            if !confirmed
                                && (!r.body.is_empty() || !vars.is_empty() || !name.is_empty())
                            {
                                self.confirm = Some(action);
                                self.message="Click Use example again to replace the query, operation and variables.".into()
                            } else {
                                for (i, value) in [
                                    (0, operation.clone()),
                                    (36, format!("Generated_{}", field.trim())),
                                    (37, variables),
                                ] {
                                    self.fields[i]
                                        .update(cx, |s, cx| s.set_value(value, window, cx))
                                }
                                self.fields[0].update(cx, |s, cx| s.focus(window, cx));
                                self.message =
                                    "Check generated values, then choose Apply query.".into()
                            }
                        }
                        operation
                    }
                    "Operations" => {
                        let names = graphql::operations(&r.body)?;
                        if names.is_empty() {
                            return Err("This query has no named operations".into());
                        }
                        let list = names.join("\n");
                        self.operations = Some((self.fields[0].read(cx).value(), names));
                        list
                    }
                    "Choose operation" => {
                        let (_, names) = self
                            .operations
                            .as_ref()
                            .filter(|(body, _)| body.as_ref() == r.body)
                            .ok_or("Query changed. List operations again.")?;
                        let operation = names
                            .get(index)
                            .ok_or("Operation no longer available")?
                            .clone();
                        self.fields[36]
                            .update(cx, |s, cx| s.set_value(operation.clone(), window, cx));
                        self.operations = None;
                        self.fields[0].update(cx, |s, cx| s.focus(window, cx));
                        operation
                    }
                    "Go to type" => {
                        let (line, column) = graphql::reference_cursor(
                            &r.body,
                            self.fields[0].read(cx).cursor(),
                            index == 1,
                        )
                        .ok_or("Place the cursor on a field in a raw query")?;
                        let target = graphql::referenced_type(selected()?, &r.body, line, column)?
                            .ok_or("Place the cursor on a field in a raw query")?;
                        let docs = schema::describe(selected()?, &target)?;
                        self.fields[38].update(cx, |s, cx| s.set_value(target, window, cx));
                        self.fields[0].update(cx, |s, cx| s.focus(window, cx));
                        docs
                    }
                    "Lint query" => graphql::lint(schema, &r.body, &name, &vars)?,
                    _ => {
                        let value = graphql::prepare(&r.body, &name, &vars)?;
                        self.fields[0].update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                        value
                    }
                };
                self.response_source = ResponseSource::Current;
                self.transcript = false;
                self.response = Some(
                    Response {
                        status: action.into(),
                        body,
                        ..Default::default()
                    }
                    .into(),
                );
                self.headers = false;
                self.formatted = None;
            }
            "Refresh on Send" => {
                self.refresh_on_send = if self.refresh_on_send.is_some() {
                    None
                } else {
                    Some(self.refresh_key(cx)?)
                };
                self.message = if self.refresh_on_send.is_some() {
                    "Send can refresh expired tokens until you leave this request.".into()
                } else {
                    "Refresh manually with Token.".into()
                };
            }
            "Grant" => {
                self.refresh_on_send = None;
                self.grant = match self.grant {
                    "Client credentials" => "Authorization code",
                    "Authorization code" => "Refresh token",
                    "Refresh token" => "Browser login",
                    "Browser login" => "Implicit",
                    "Implicit" => "Implicit (fragment)",
                    "Implicit (fragment)" => "Token exchange",
                    "Token exchange" => "Password",
                    _ => "Client credentials",
                }
            }
            "Forget token" => {
                self.refresh_on_send = None;
                self.data.tokens.remove(&r.id);
                self.fields[21].update(cx, |s, cx| s.set_value("", window, cx));
                if matches!(r.auth.trim(), "{{ oauth_token }}" | "{{ netrc }}") {
                    self.fields[3].update(cx, |s, cx| s.set_value("", window, cx));
                }
                self.message = "Session credentials removed.".into()
            }
            "Token" | "Select netrc" => {
                self.token(action == "Select netrc", None, confirmed, window, cx)?
            }
            "cURL files" | "Postman files" => {
                let postman = action == "Postman files";
                let source = self.fields[5].read(cx).value().to_string();
                if source.len() > 32 * 1024 * 1024
                    || !postman
                        && !matches!(source.split_whitespace().next(), Some("curl" | "curl.exe"))
                {
                    return Err("Enter a collection or cURL command of up to 32 MiB first".into());
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let task = files::pick_import_files(postman, cx, source.clone(), cancel.clone());
                self.dialog = true;
                self.job = Some(cancel.clone());
                let target = self.fields[5].clone();
                cx.spawn(async move|this,cx|{
                    let result=task.await;
                    let _=this.update(cx,|app,cx|{
                        let Some(cancelled)=app.finish_job(&cancel) else{return};
                        if app.fields[5]!=target{cx.notify();return}
                        app.message=match result{
                            _ if cancelled=>"Cancelled".into(),
                            Err(e)=>e,
                            Ok(None)=>"Cancelled".into(),
                            Ok(Some(_)) if app.fields[5].read(cx).value().as_ref()!=source=>"Import source changed. Files discarded.".into(),
                            Ok(Some(items))=>{
                                app.pending=Some((source,items));
                                app.review_page(0);
                                app.confirm=Some("Import");
                                "Review assets and destination. Import will include file contents in the workspace.".into()
                            }
                        };
                        cx.notify()
                    });
                }).detach()
            }
            "Add refs" => {
                let cancel = Arc::new(AtomicBool::new(false));
                let task = files::pick_references(
                    cx,
                    self.fields[5].read(cx).value().to_string(),
                    cancel.clone(),
                );
                self.job = Some(cancel);
                self.dialog = true;
                self.receive_input(5, task, window, cx)
            }
            "Attach" | "Open" => {
                let cancel = Arc::new(AtomicBool::new(false));
                let (field, task) = if action == "Open" {
                    (5, files::pick_import(cx, false, cancel.clone()))
                } else {
                    self.ui.drawer = None;
                    if http::editor_mode(r) == "multipart" {
                        (0, files::pick_part(cx, r.body.clone(), cancel.clone()))
                    } else {
                        (0, files::pick_import(cx, true, cancel.clone()))
                    }
                };
                self.dialog = true;
                self.job = Some(cancel);
                self.receive_input(field, task, window, cx);
            }
            "Cookies" => {
                let url = self.data.input_destination(&self.data.requests[selected])?;
                let body = cookies::inspect(&self.data.requests[selected].collection, &url)?
                    .split(';')
                    .filter_map(|pair| pair.split_once('=').map(|(name, _)| name.trim().to_owned()))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.ui.cookie_preview = Some(format!(
                    "{} rejected\n{body}",
                    cookies::rejected(&self.data.requests[selected].collection)
                ));
            }
            "Remember cookies" if !confirmed => {
                self.confirm = Some(action);
                self.message =
                    "Click again to save persistent cookies encrypted on this device.".into()
            }
            "Remember cookies" => {
                self.data
                    .preferences
                    .saved_cookies
                    .insert(self.ui.collection.clone(), "[]".into());
                cookies::snapshot(&mut self.data.preferences.saved_cookies)?;
                self.schedule_save(cx);
                self.message = "Persistent cookies will be included on Save.".into()
            }
            "Session only" => {
                self.data
                    .preferences
                    .saved_cookies
                    .remove(&self.ui.collection);
                self.schedule_save(cx);
                self.message =
                    "Save to remove stored cookies. Backups may retain old cookies.".into()
            }
            "Remove cookie" if !confirmed => {
                self.confirm = Some(action);
                self.message =
                    "This will remove matching cookies for this URL and collection.".into()
            }
            "Remove cookie" => {
                let req = &self.data.requests[selected];
                let url = self.data.input_destination(req)?;
                let name = self.fields[32].read(cx).value();
                let removed = cookies::remove(&req.collection, &url, name.trim())?;
                self.ui.cookie_preview = None;
                self.message = format!("Removed {removed} matching cookies")
            }
            "Drop file cookies" => {
                r.file_cookies.clear();
                self.message = "Removed selected cookies. Collection cookies apply again.".into()
            }
            "Clear cookies" if !confirmed => {
                self.confirm = Some(action);
                self.message = format!(
                    "This will clear session cookies for collection “{}” only.",
                    self.ui.collection
                )
            }
            "Set cookie" => {
                let req = &self.data.requests[selected];
                let url = self.data.input_destination(req)?;
                cookies::edit(&req.collection, &url, &self.fields[32].read(cx).value())?;
                self.ui.cookie_preview = None;
                self.message = "Cookie submitted. Inspect Cookies for applicable names.".into()
            }
            "Clear cookies" => {
                cookies::clear_collection(&self.ui.collection);
                cookies::snapshot(&mut self.data.preferences.saved_cookies)?;
                self.schedule_save(cx);
                self.ui.cookie_preview = None;
                self.message = "Cookies cleared".into()
            }
            "Rows" | "Bulk edit" | "Extract query" | "Clear row" | "Select row" | "Add row"
            | "Replace row" | "Earlier" | "Later" | "Remove row" | "Toggle row" => {
                let kind = row_kind(self.panel, r)
                    .ok_or("Choose Headers, Params or a URL-encoded form")?;
                let next;
                match action {
                    "Rows" | "Bulk edit" => {
                        self.row_mode = action == "Rows";
                        next = None;
                    }
                    "Extract query" if kind != RowKind::Query => return Err("Choose Params".into()),
                    "Extract query" => {
                        r.extract_query()?;
                        self.fields[9].update(cx, |s, cx| s.set_value(r.url.clone(), window, cx));
                        self.row_mode = true;
                        next = None;
                    }
                    "Clear row" => next = None,
                    "Select row" => next = Some(index),
                    _ => {
                        let cursor = if action == "Add row" {
                            r.rows(kind)?.len()
                        } else {
                            self.row.ok_or("Choose a row")?
                        };
                        r.change_row(kind, action, cursor, &self.fields[47].read(cx).value())?;
                        next = match action {
                            "Add row" | "Remove row" | "Replace row" => None,
                            "Earlier" => Some(cursor - 1),
                            "Later" => Some(cursor + 1),
                            _ => Some(cursor),
                        };
                    }
                }
                let value = match next {
                    Some(i) => r
                        .rows(kind)?
                        .get(i)
                        .ok_or("Row no longer exists")?
                        .1
                        .to_owned(),
                    None => String::new(),
                };
                self.fields[47].update(cx, |s, cx| s.set_value(value, window, cx));
                self.row = next;
                if matches!(
                    action,
                    "Select row" | "Add row" | "Replace row" | "Clear row"
                ) {
                    self.fields[47].read(cx).focus_handle(cx).focus(window);
                }
                if !matches!(action, "Select row" | "Clear row" | "Rows" | "Bulk edit") {
                    let raw = match kind {
                        RowKind::Headers => &r.headers,
                        RowKind::Query => &r.query,
                        RowKind::Form => &r.body,
                    };
                    self.fields[self.panel]
                        .update(cx, |s, cx| s.set_value(kind.bulk_text(raw), window, cx));
                }
                if action == "Toggle row" {
                    self.message =
                        "Disabled rows stay in the workspace and are omitted from sends.".into();
                }
            }
            "Select" | "SelectTab" => {
                if self.ui.active_tool.is_some() && index == selected {
                    return Ok(());
                }
                if index >= self.data.requests.len() {
                    return Err("Request selection changed".into());
                }
                self.open(index, window, cx)
            }
            "Repair" if !confirmed => {
                self.confirm = Some(action);
                self.message =
                    "Click again to preserve the original files and install the reviewed workspace."
                        .into()
            }
            "Repair" => {
                cookies::snapshot(&mut self.data.preferences.saved_cookies)?;
                self.data.repair_primary()?;
                self.storage_settings = Default::default();
                self.saved = fingerprint(&self.data);
                self.recovering = false;
                self.message = "Recovered. The original file was preserved.".into()
            }
            "Save" => {
                let current = placement(window);
                self.data.preferences.geometry = Some(current.0);
                self.data.preferences.monitor = window_menu::monitor_id(window, cx);
                self.data.preferences.maximized = current.1;
                cookies::snapshot(&mut self.data.preferences.saved_cookies)?;
                self.save_local()?;
                self.message = "Saved locally".into();
                self.notify_saved(cx);
                self.watch_collections(cx);
                self.git_refresh(cx);
            }
            "Up" | "Down" => {
                let current = self.data.editor_request();
                let siblings = self
                    .data
                    .sidebar()
                    .into_iter()
                    .filter(|(_, r)| {
                        r.collection == current.collection
                            && model::canonical_folder(&r.folder)
                                == model::canonical_folder(&current.folder)
                            && r.pinned == current.pinned
                    })
                    .map(|(_, r)| r.id.clone())
                    .collect::<Vec<_>>();
                let pos = siblings
                    .iter()
                    .position(|s| *s == current.id)
                    .ok_or("Request changed")?;
                let next = pos
                    .checked_add_signed(if action == "Up" { -1 } else { 1 })
                    .and_then(|i| siblings.get(i))
                    .ok_or("No more requests in this folder and pin group")?;
                self.data
                    .place_request(&siblings[pos], Some((next, action == "Down")));
                self.sidebar.invalidate();
            }
            "New" | "Duplicate" => {
                let next = if action == "Duplicate" {
                    let (copy, drafts) = self.data.duplicate_request(selected)?;
                    if let Some(messages) = drafts {
                        let labels = &mut self.data.preferences.socket_message_names;
                        if let Some(names) = labels.get(&self.data.requests[selected].id).cloned() {
                            labels.insert(copy.id.clone(), names);
                        }
                        self.data
                            .preferences
                            .socket_messages
                            .insert(copy.id.clone(), messages);
                    }
                    copy
                } else {
                    Request {
                        collection: self.ui.collection.clone(),
                        ..Request::new()
                    }
                };
                self.fields[19].update(cx, |state, cx| state.set_value("", window, cx));
                self.data.library.empty_collections.remove(&next.collection);
                self.data.requests.push(next);
                self.open(self.data.requests.len() - 1, window, cx)
            }
            "Restore backup" if !confirmed => {
                let candidate = Workspace::restore_backup()?;
                let identity = candidate.reviewed_backup.ok_or("No backup identity")?;
                self.confirm = Some(action);
                self.message = format!(
                    "Backup {:02x?} · {} requests · {} history. Click again to replace unsaved edits.",
                    &identity.digest[..4],
                    candidate.requests.len(),
                    candidate.history.len()
                );
                if identity.pending.is_some() {
                    self.message.push_str(" Interrupted save detected. Repair preserves the journal and current primary before replacement.");
                }
                self.backup_review = Some((identity, candidate.base))
            }
            "Delete" | "Run all" | "Run + tests" | "Clear history" | "Export YAML"
            | "Export collection"
                if !confirmed =>
            {
                self.confirm = Some(action);
                self.message = match action {

                    "Run + tests" => "Confirm to send the planned requests with configured credentials and run the saved assertions.",
                    "Run all" if self.run_ui.replay.as_ref().map_or(self.run_ui.perf, |r|r.perf) => "Confirm to send the planned requests with saved Auth, Signing and files and run the saved assertions.",
                    "Run all" => {
                        if self.signing.values().any(|s|http::uses_platform_auth(s)) || http::uses_proxy_auth(&self.network.defaults) || self.network.requests.values().any(|s| http::uses_proxy_auth(s)) {
                            "Click again to run with configured server and proxy credentials, including Digest, NTLM and Negotiate."
                        } else {
                            "Confirm to send the planned requests with configured credentials. Scripts will not run."
                        }
                    }
                    "Clear history" if self.request_history => "This will clear this request’s history in all environments.",
                    "Clear history" => "This will clear history for all requests and Runner reports.",
                    "Export collection"|"Export YAML" => "Copies public request data without authentication or private variables.",
                    "Delete" if self.data.requests.iter().filter(|item|item.collection==self.data.requests[selected].collection).count()==1=>"The collection, variables and cookies will be kept.",
                    _ => "This will remove the request from its collection.",
                }
                .into()
            }
            "Restore backup" => {
                let recovered = Workspace::restore_backup()?;
                if !self.backup_review.take().is_some_and(|(hash, base)| {
                    Some(hash) == recovered.reviewed_backup && base == recovered.base
                }) {
                    return Err("Profile files changed. Review the backup again.".into());
                }
                cookies::restore(&recovered.preferences.saved_cookies)?;
                self.schema_cache = Default::default();
                self.grpc_session.clear();
                self.background = None;
                self.send_outputs.clear();
                self.data = recovered;
                self.storage_settings = Default::default();
                self.sidebar.invalidate();
                self.pending = None;
                self.request_scripts.clear();
                self.signing.clear();
                self.network = Default::default();
                self.settings_editor = Default::default();

                self.recovering = true;
                self.open(self.data.selected, window, cx);
                self.message = if self.data.reviewed_backup.is_some_and(|review| review.pending.is_some()) {
                    "Interrupted save. Choose Repair to preserve the journal and any current primary before replacing it."
                } else {
                    "Review the backup. Save normally or choose Repair for a corrupt file."
                }.into()
            }
            "Delete" => self.remove_request(selected, window, cx)?,
            "Choose protocol" => {
                let kind = *navigation::PROTOCOLS.get(index).ok_or("Unknown protocol")?;
                if kind == r.kind {
                    return Ok(());
                }
                self.sidebar.invalidate();
                self.row_mode = false;
                self.row = None;
                self.recalled = None;
                self.grpc_session.retire(&r.id);
                self.request_network = Default::default();
                r.switch_protocol(kind, &mut self.data.preferences.body_drafts);
                self.fields[0].update(cx, |input, cx| {
                    let json = r.body_mode == "json" || r.body.trim_start().starts_with(['{', '[']);
                    input.set_highlighter(Syntax::body(json).language(), cx);
                    input.set_value(r.body.clone(), window, cx);
                });
                self.fields[2].update(cx, |input, cx| {
                    let pairs = row_kind(2, r).is_some();
                    input.set_placeholder(query_hint(&r.kind), window, cx);
                    input.set_highlighter(
                        if pairs { Syntax::Pairs } else { Syntax::Text }.language(),
                        cx,
                    );
                    input.set_value(
                        if pairs {
                            RowKind::Query.bulk_text(&r.query)
                        } else {
                            r.query.clone()
                        },
                        window,
                        cx,
                    );
                });
            }
            "Body type" => {
                self.row_mode = false;
                self.row = None;
                r.body_mode = navigation::MODES
                    .get(index)
                    .ok_or("Unknown body type")?
                    .to_string();
                self.fields[0].update(cx, |state, cx| {
                    state.set_highlighter(Syntax::body(r.body_mode == "json").language(), cx)
                });
            }
            "Send raw query" if !confirmed => {
                self.confirm = Some(action);
                self.message = "Click Send raw query again to send this body once without local GraphQL syntax and variable checks.".into();
            }
            "Send" | "Send raw query" | "Schema" | "Schema + metadata"
                if self.refresh_on_send.is_some() =>
            {
                match self.start(action, cx) {
                    Err(e) if e == model::TOKEN_EXPIRED => {
                        if Some(self.refresh_key(cx)?) != self.refresh_on_send {
                            return Err("OAuth settings changed. Re-enable Refresh on Send.".into());
                        }
                        self.token(false, Some(action), false, window, cx)?
                    }
                    result => result?,
                }
            }
            "Live + history" if !confirmed => {
                self.confirm = Some(action);
                self.message="Click again to record acknowledged messages and results in encrypted local history. Private sessions stay out.".into();
            }
            "Live gRPC" | "Live + history" | "Send" | "Send raw query" | "Run all"
            | "Run + tests" | "Schema" | "Schema + metadata" => self.start(action, cx)?,
            "History" => {
                if self.ui.runner_action.is_some() {
                    return Err("Wait for the run to finish before opening history.".into());
                }
                if index >= self.data.history.len() {
                    return Err("History selection changed".into());
                }
                let item = self.data.history_entry(&self.data.history[index])?;
                if item.request.kind == "Runner" {
                    self.run_ui.open_archive(&item);
                    self.index_report(item.response.clone());
                    self.show_tool(Tool::Runner);
                    self.message = "Runner report from history".into();
                    return Ok(());
                }
                let transcript = matches!(item.request.kind.as_str(), "WebSocket" | "SSE")
                    && item.response.body.trim_start().starts_with('{');
                let response = item.response.clone();
                self.message = format!("{} · {}", item.request.name, item.context_label());
                self.park_request_result();
                self.formatted = None;
                let resume_follow = match self.response_source {
                    ResponseSource::History { resume_follow, .. } => resume_follow,
                    _ => self.follow_stream,
                };
                self.response_source = ResponseSource::History {
                    resume_follow,
                    index,
                };
                self.response_scroll.set_offset(point(px(0.), px(0.)));
                if self.channel.is_some() {
                    self.follow_stream = false;
                }
                self.transcript = transcript;
                self.response = Some(response);
                self.headers = false;
                self.show_body()
            }
            "Clear history" => {
                if self.request_history {
                    let retained_selection = match self.response_source {
                        ResponseSource::History {
                            index,
                            resume_follow,
                        } if self
                            .data
                            .history
                            .get(index)
                            .is_some_and(|h| h.request.id != r.id) =>
                        {
                            Some(ResponseSource::History {
                                resume_follow,
                                index: self.data.history[..index]
                                    .iter()
                                    .filter(|h| h.request.id != r.id)
                                    .count(),
                            })
                        }
                        _ => None,
                    };
                    self.data.history.retain(|h| h.request.id != r.id);
                    if self
                        .background
                        .as_ref()
                        .is_some_and(|(owner, _)| owner.id == r.id)
                    {
                        self.background = None;
                    }
                    if let Some(selection) = retained_selection {
                        self.response_source = selection;
                        self.message = "Request history cleared in memory".into();
                        return Ok(());
                    }
                } else {
                    self.background = None;
                    self.data.history.clear();
                    self.runner_report = None;
                }
                self.picture = None;
                self.player = None;
                self.page_info = None;
                self.formatted = None;
                self.response_source = ResponseSource::Current;
                self.transcript = false;
                self.response = None;
                self.restore_request_result();
                self.message = "History cleared in memory".into()
            }
            "Stop audio" => self.message = "Playback stopped".into(),
            "Play audio" => {
                let res = self.response.as_ref().ok_or("No response")?;
                if !response::mime(res).starts_with("audio/") {
                    return Err("Choose an audio response".into());
                }
                let bytes = response::response_bytes(res)?;
                self.player = Some(audio::play(&bytes)?);
                self.message = "Playing audio…".into();
                cx.spawn(async move |this, cx| {
                    loop {
                        Timer::after(std::time::Duration::from_millis(250)).await;
                        if !matches!(
                            this.update(cx, |app, cx| {
                                let Some(player) = &app.player else {
                                    return false;
                                };
                                match player.finished() {
                                    Ok(false) => return true,
                                    Ok(true) => app.message = "Playback complete".into(),
                                    Err(e) => app.message = e,
                                }
                                app.player = None;
                                cx.notify();
                                false
                            }),
                            Ok(true)
                        ) {
                            break;
                        }
                    }
                })
                .detach();
            }
            "PDF back" | "PDF next" | "Media"
                if self
                    .response
                    .as_ref()
                    .is_some_and(|res| response::mime(res) == "application/pdf") =>
            {
                let page = match (self.page_info, action) {
                    (Some((i, _)), "PDF back") => i.saturating_sub(1),
                    (Some((i, n)), "PDF next") if i + 1 < n => i + 1,
                    _ => 0,
                };
                let raw = response::response_bytes(self.response.as_ref().unwrap())?.into_owned();
                let cancel = Arc::new(AtomicBool::new(false));
                self.job = Some(cancel.clone());
                self.message = "Rendering PDF…".into();
                let worker_cancel = cancel.clone();
                let task = cx
                    .background_executor()
                    .spawn(async move { pdf::render(&raw, page, &worker_cancel) });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |app, cx| {
                        let Some(cancelled) = app.finish_job(&cancel) else {
                            return;
                        };
                        match result {
                            _ if cancelled => app.message = "PDF preview cancelled".into(),
                            Err(e) => app.message = e,
                            Ok((png, n)) => {
                                app.headers = false;
                                app.page_info = Some((page, n));
                                app.picture =
                                    Some(Arc::new(gpui::Image::from_bytes(ImageFormat::Png, png)));
                                app.formatted = Some(format!("PDF · Page {} of {n}", page + 1));
                                app.message = "PDF preview".into()
                            }
                        }
                        cx.notify()
                    });
                })
                .detach();
            }
            "Media" => {
                let response = self.response.as_ref().ok_or("No response")?;
                self.formatted = Some(response::preview(response)?);
                self.headers = false;
                if response.binary {
                    use base64::{Engine as _, engine::general_purpose::STANDARD};
                    let mut raw = STANDARD
                        .decode(
                            response
                                .body
                                .strip_prefix("Base64:\n")
                                .ok_or("Invalid binary body")?,
                        )
                        .map_err(|_| "Invalid binary response")?;
                    if let Ok(format) = ::image::guess_format(&raw) {
                        let (w, h) =
                            ::image::ImageReader::with_format(std::io::Cursor::new(&raw), format)
                                .into_dimensions()
                                .map_err(|_| "Invalid image dimensions")?;
                        if u64::from(w) * u64::from(h) > 16_000_000 {
                            return Err("Image preview exceeds 16 megapixels".into());
                        }
                        let format = match format {
                            ::image::ImageFormat::Png => Some(ImageFormat::Png),
                            ::image::ImageFormat::Jpeg => Some(ImageFormat::Jpeg),
                            ::image::ImageFormat::WebP => Some(ImageFormat::Webp),
                            ::image::ImageFormat::Gif => {
                                // GPUI keeps every GIF frame resident, so bound the preview to the first.
                                let frame = ::image::load_from_memory_with_format(&raw, format)
                                    .map_err(|_| "Invalid GIF frame")?;
                                let mut png = std::io::Cursor::new(Vec::new());
                                frame
                                    .write_to(&mut png, ::image::ImageFormat::Png)
                                    .map_err(|_| "Could not render GIF preview")?;
                                raw = png.into_inner();
                                Some(ImageFormat::Png)
                            }
                            _ => None,
                        };
                        if let Some(format) = format {
                            self.picture = Some(Arc::new(gpui::Image::from_bytes(format, raw)))
                        }
                    }
                }
            }
            "Sent" => {
                let response = self
                    .response
                    .as_ref()
                    .filter(|r| !r.sent.is_empty())
                    .ok_or("No sent messages for this call")?;
                self.headers = false;
                self.formatted = Some(response.sent.clone());
                self.message =
                    "Locally acknowledged gRPC messages. Use Copy or Save view for the full array."
                        .into();
            }
            "Timeline" => {
                let response = self
                    .response
                    .as_ref()
                    .ok_or("Send a request to see its timeline.")?;
                self.headers = false;
                self.ui.drawer = None;
                self.formatted = Some(if response.timeline.is_empty() {
                    format!(
                        "* No timing events recorded · {} ms elapsed",
                        response.elapsed_ms
                    )
                } else {
                    timeline::display(&response.timeline)
                });
                self.response_scroll.set_offset(point(px(0.), px(0.)));
            }
            "Response cookies" => {
                let response = self
                    .response
                    .as_ref()
                    .ok_or("Send a request to inspect response cookies.")?;
                let mut cookies = response
                    .headers
                    .lines()
                    .filter_map(|s| s.split_once(':'))
                    .filter(|(k, _)| k.trim().eq_ignore_ascii_case("set-cookie"))
                    .map(|(_, v)| v.trim())
                    .collect::<Vec<_>>()
                    .join("\n");
                if cookies.is_empty() {
                    cookies =
                        "No cookies received. This response has no Set-Cookie headers.".into();
                }
                self.headers = false;
                self.formatted = Some(cookies);
            }
            "Report view" => {
                self.ui.runner_picker = None;
                self.run_ui.expanded = None;
                self.run_ui.page = 0;
                self.run_ui.recent = false;
                self.run_ui.replay = None;
                self.report_view = match index {
                    1 => ReportView::Text,
                    2 => ReportView::Failures,
                    3 => ReportView::Preview,
                    4 => ReportView::Passed,
                    _ => ReportView::Results,
                };
            }
            "Preview" => {
                if index == 1 {
                    self.fields[10].update(cx, |field, cx| field.set_value("", window, cx));
                }
                self.show_body()
            }
            "Raw" => {
                self.headers = false;
                self.formatted = None
            }
            "Format" => self.format_output(cx)?,
            "Download" | "Save view" => {
                let response = self.visible_response().ok_or("No response")?;
                let payload = if action == "Save view" {
                    Response {
                        body: self
                            .formatted
                            .as_ref()
                            .filter(|_| !self.headers)
                            .ok_or("Select a formatted response view first")?
                            .clone(),
                        ..Default::default()
                    }
                    .into()
                } else {
                    response.clone()
                };
                let filename = if action == "Save view" {
                    "response-view.txt".to_owned()
                } else {
                    response::suggested_name(response)
                };
                let selection = files::pick_save(cx, &filename);
                let running = Arc::new(AtomicBool::new(false));
                self.job = Some(running.clone());
                self.dialog = true;
                self.message = "Choose where to save the response…".into();
                cx.spawn(async move |this, cx| {
                    let result = match selection.await {
                        Ok(Some(path)) => {
                            let cancel = running.clone();
                            cx.background_executor()
                                .spawn(async move { response::save(&payload, &path, &cancel) })
                                .await
                        }
                        Ok(None) => Ok("Cancelled".into()),
                        Err(error) => Err(error),
                    };
                    let _ = this.update(cx, |app, cx| {
                        if app.finish_job(&running).is_some() {
                            app.message = result.unwrap_or_else(|e| e);
                            cx.notify();
                        }
                    });
                })
                .detach()
            }
            "Raw headers" | "Header text" => self.headers = true,
            "Test Results" | "Response variables" => self.headers = false,
            "cURL" | "PowerShell"
                if !confirmed
                    && (!r.auth.is_empty()
                        || !r.headers.is_empty()
                        || [&r.method, &r.url, &r.query, &r.body]
                            .iter()
                            .any(|v| v.contains("{{") || v.contains("{%"))) =>
            {
                self.confirm = Some(action);
                self.message = "Click again to copy the command with resolved public values and any explicit credentials.".into()
            }
            "Copy" => self.copy_response(window)?,
            "cURL" | "PowerShell" | "Export YAML" | "Export collection" => {
                let omitted = matches!(action, "cURL" | "PowerShell") && !r.file_cookies.is_empty();
                let text = match action {
                    "Export collection" => {
                        let owner = r.collection.clone();
                        self.data.hydrate_all()?;
                        let items = self
                            .data
                            .requests
                            .iter()
                            .filter(|r| r.collection == owner)
                            .cloned()
                            .collect::<Vec<_>>();
                        collection::export_requests(&items)?
                    }
                    "Export YAML" => {
                        self.data.hydrate_all()?;
                        collection::export_requests(&self.data.requests)?
                    }
                    _ => {
                        if !self.fields[34].read(cx).value().trim().is_empty() {
                            return Err("Command export does not support Signing. Clear Signing or enter explicit credentials in Auth before copying.".into());
                        }
                        let request = self
                            .data
                            .requests
                            .get(selected)
                            .ok_or("Open a request first")?;
                        let (prepared, private) = self.data.prepare(request)?;
                        if private {
                            return Err("Cannot copy commands that use private values, session credentials or response data.".into());
                        }
                        transfer::curl(
                            &prepared,
                            action == "PowerShell",
                            &self.network.settings(&prepared.id)?,
                        )?
                    }
                };
                clipboard::copy(window, &text)?;
                self.message = if omitted {
                    "Copied without session file cookies"
                } else {
                    "Copied to clipboard"
                }
                .into()
            }
            "HAR + history" if confirmed => {
                let (candidate, base) = self.har_review.take().ok_or("Review HAR first")?;
                if fingerprint(&self.data) != base {
                    return Err("Workspace changed. Review HAR again.".into());
                }
                self.grpc_session.clear();
                self.background = None;
                self.data = candidate;
                self.sidebar.invalidate();
                self.fields[19].update(cx, |state, cx| state.set_value("", window, cx));
                self.open(self.data.selected, window, cx);
                self.panel = 0;
                self.message = "Imported HAR requests and history.".into();
            }
            "HAR + history" => {
                let base = fingerprint(&self.data);
                let source = self.fields[5].read(cx).value().to_string();
                let mut candidate = self.data.clone();
                let stop = Arc::new(AtomicBool::new(false));
                self.job = Some(stop.clone());
                let cancel = stop.clone();
                let task = cx.background_executor().spawn(async move {
                    candidate.append_import(transfer::har_history(&source, &cancel)?)?;
                    Ok::<_, String>(candidate)
                });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |app, cx| {
                        let Some(cancelled) = app.finish_job(&stop) else {
                            return;
                        };
                        app.message = match result {
                            _ if cancelled => "Cancelled".into(),
                            Err(e) => e,
                            Ok(candidate) => {
                                app.har_review = Some((candidate, base));
                                app.review_page(0);
                                app.confirm = Some(action);
                                "Review the HAR, then choose Add requests and history.".into()
                            }
                        };
                        cx.notify();
                    });
                })
                .detach();
            }
            "Import env" | "Env destination" | "Env changes" | "Env policy" | "Env apply"
            | "Env undo" | "Env cancel" | "Env previous" | "Env next" => {
                self.import_environment(action, index, window, cx)?
            }
            "Import" => {
                let source = self.fields[5].read(cx).value().to_string();
                let items = if let Some((_, items)) =
                    self.pending.take().filter(|(old, _)| *old == source)
                {
                    items
                } else {
                    if source.len() > 32 * 1024 * 1024 {
                        return Err("Import exceeds 32 MiB".into());
                    }
                    let index = 5;
                    let field = self.fields[index].clone();
                    let owner = r.id.clone();
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.job = Some(cancel.clone());
                    self.message = "Preparing import review…".into();
                    let running = cancel.clone();
                    let task = cx.background_executor().spawn(async move {
                        let items = transfer::import(&cancel, &source);
                        (source, items)
                    });
                    cx.spawn(async move |this, cx| {
                        let (source, result) = task.await;
                        let _ = this.update(cx, |app, cx| {
                            let Some(cancelled) = app.finish_job(&running) else {
                                return;
                            };
                            app.message = if cancelled {
                                "Cancelled".into()
                            } else if app.data.editor_request().id != owner
                                || app.fields[index] != field
                                || field.read(cx).value().as_ref() != source
                            {
                                "Import source changed. Review again.".into()
                            } else {
                                match result {
                                    Err(error) => error,
                                    Ok(items) => {
                                        app.pending = Some((source, items));
                                        app.review_page(0);
                                        app.confirm = Some(action);
                                        "Review the list, then choose Import requests.".into()
                                    }
                                }
                            };
                            cx.notify();
                        });
                    })
                    .detach();
                    return Ok(());
                };
                let first = self.data.requests.len();
                self.message = format!(
                    "Imported {} requests  ·  Review before sending",
                    items.len()
                );
                if !items.is_empty() {
                    self.fields[19].update(cx, |state, cx| state.set_value("", window, cx));
                    for mut item in items {
                        if !item.imported_scripts.is_empty() {
                            self.request_scripts
                                .insert(item.id.clone(), item.imported_scripts.clone());
                            self.message =
                                "Imported scripts are available for review. Nothing has executed."
                                    .into();
                        }
                        if !item.imported_network.is_empty() {
                            self.network.requests.insert(
                                item.id.clone(),
                                std::mem::take(&mut item.imported_network),
                            );
                            self.message="Imported with session network options. Review Network before sending.".into();
                        }
                        self.data.requests.push(item);
                    }
                    self.open(first, window, cx);
                    self.panel = 0;
                }
            }
            "Rules" => self.recommended_rules = !self.recommended_rules,
            "Format spec" => {
                let source = self.fields[5].read(cx).value();
                let cancel = Arc::new(AtomicBool::new(false));
                self.job = Some(cancel.clone());
                self.message = "Formatting specification…".into();
                let task = cx.background_executor().spawn(async move {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Cancelled".into());
                    }
                    references::format_spec(&source).map(Some)
                });
                self.receive_input(5, task, window, cx);
            }
            "Lint" => {
                let field = self.fields[5].clone();
                let source = field.read(cx).value();
                let original = source.clone();
                let owner = r.id.clone();
                let recommended = self.recommended_rules;
                let cancel = Arc::new(AtomicBool::new(false));
                self.job = Some(cancel.clone());
                self.message = "Checking specification…".into();
                let running = cancel.clone();
                let task = cx
                    .background_executor()
                    .spawn(async move { runner::lint(&source, recommended, &cancel) });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |app, cx| {
                        let Some(cancelled) = app.finish_job(&running) else {
                            return;
                        };
                        app.message = if cancelled {
                            "Cancelled".into()
                        } else if app.data.editor_request().id != owner
                            || app.fields[5] != field
                            || field.read(cx).value() != original
                            || app.recommended_rules != recommended
                        {
                            "Specification changed. Run Lint again.".into()
                        } else {
                            match result {
                                Err(error) => error,
                                Ok(response) => {
                                    app.park_request_result();
                                    app.response_source = ResponseSource::Current;
                                    app.transcript = false;
                                    app.response = Some(response.into());
                                    app.formatted = None;
                                    app.headers = false;
                                    "Lint complete".into()
                                }
                            }
                        };
                        cx.notify();
                    });
                })
                .detach();
            }
            _ => unreachable!(),
        }
        Ok(())
    }
    fn show_body(&mut self) {
        self.headers = false;
        self.ui.filter_applied = false;
        self.ui.response_tab = None;
        // The transcript is app-generated UTF-8, regardless of the peer's charset.
        if self.transcript || self.response.as_ref().is_some_and(|r| r.large.is_some()) {
            self.formatted = None;
            return;
        }
        self.formatted =
            self.response
                .as_ref()
                .and_then(|response| match response::display_text(response) {
                    Ok(Some(text))
                        if text.len() <= 128 * 1024
                            && text.trim_start().starts_with(['{', '[']) =>
                    {
                        match response::format_body(&text, "") {
                            Ok(pretty) if pretty.len() <= 128 * 1024 => Some(pretty),
                            _ => (text.as_ref() != response.body).then(|| text.into_owned()),
                        }
                    }
                    Ok(Some(text)) if text.as_ref() != response.body => Some(text.into_owned()),
                    Ok(_) => None,
                    Err(error) => {
                        self.message = format!("{error}. Showing stored body.");
                        None
                    }
                });
    }
    fn format_output(&mut self, cx: &App) -> Result<(), String> {
        let response = self.response.as_ref().ok_or("No response")?;
        let filter = self.fields[10].read(cx).value();
        self.formatted = if self.transcript || (self.channel.is_some() && response.status == "Live")
        {
            (!filter.trim().is_empty()).then(|| stream::filter_transcript(&response.body, &filter))
        } else {
            Some(response::format_response(response, &filter)?)
        };
        self.ui.filter_applied = !filter.trim().is_empty();
        self.headers = false;
        Ok(())
    }

    fn copy_response(&mut self, window: &mut Window) -> Result<(), String> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let text = self.copy_body().ok_or("No response")?;
        self.message = if text.contains('\0') {
            clipboard::copy(window, &STANDARD.encode(text.as_bytes()))?;
            "Copied as Base64 to preserve embedded NUL bytes."
        } else {
            clipboard::copy(window, &text)?;
            "Copied to clipboard"
        }
        .into();
        Ok(())
    }
    fn visible_response(&self) -> Option<&Arc<Response>> {
        if self.ui.active_tool == Some(Tool::Runner) {
            self.runner_report
                .as_ref()
                .filter(|_| self.report_view != ReportView::Preview)
                .map(|r| &r.response)
        } else {
            self.response.as_ref()
        }
    }
    fn copy_body(&self) -> Option<String> {
        if self.ui.response_tab == Some("Test Results") {
            return self.ui.test_result.clone();
        }
        let response = self.visible_response()?;
        if self.ui.active_tool == Some(Tool::Runner) {
            return Some(response.body.clone());
        }
        if self.transcript && !self.headers && self.ui.response_tab.is_none() {
            if matches!(self.response_source, ResponseSource::Live)
                && let Some((owner, sender)) = &self.channel
                && owner.id == self.data.editor_request().id
            {
                return Some(sender.snapshot());
            }
            return Some(response.body.clone());
        }
        if self.paged_response().is_some() && response.large.is_none() {
            return Some(response.body.clone());
        }
        Some(self.output().to_owned())
    }
    fn output(&self) -> &str {
        if self.ui.response_tab == Some("Test Results") {
            return self
                .ui
                .test_result
                .as_deref()
                .unwrap_or("No tests have run for this request yet.");
        }
        if self.ui.active_tool == Some(Tool::Runner) {
            return self.visible_response().map_or("", |r| r.body.as_str());
        }
        self.response
            .as_ref()
            .map(|r| {
                if self.headers {
                    r.headers.as_str()
                } else if let Some((_, text)) = self.current_response_page() {
                    text
                } else {
                    self.formatted.as_deref().unwrap_or(&r.body)
                }
            })
            .unwrap_or("")
    }
    fn message_tag_action(&self, action: &str, index: usize) -> bool {
        let Some(job) = self.job.as_ref().filter(|job| !job.load(Ordering::Relaxed)) else {
            return false;
        };
        let request = self.data.editor_request();
        if self.dialog
            || !self
                .channel
                .as_ref()
                .is_some_and(|(owner, _)| owner.id == request.id)
        {
            return false;
        }
        let target = if action == "Pick tag" {
            index
        } else if matches!(
            action,
            "Choose tag" | "Edit tag" | "Tag page" | "Insert expression" | "Dismiss tags"
        ) {
            let Some(picker) = self.picker.as_ref().filter(|picker| {
                picker
                    .session
                    .as_ref()
                    .is_some_and(|session| Arc::ptr_eq(session, job))
            }) else {
                return false;
            };
            picker.target
        } else {
            return false;
        };
        matches!(
            (request.kind.as_str(), target),
            ("WebSocket", 33) | ("gRPC", 56)
        )
    }
    fn command_enabled(&self, action: &str, index: usize) -> bool {
        if self.exit_prompt.is_some() {
            return action.starts_with("Exit:");
        }
        if self.workspace_dialog_open()
            && !matches!(
                action,
                "Workspace:cancel"
                    | "Workspace:new-options"
                    | "Workspace:new-git"
                    | "Workspace:create"
                    | "Collection:browse"
                    | "Cancel"
            )
        {
            return false;
        }
        if matches!(
            action,
            "Choose method" | "Custom method" | "Apply method" | "Change type"
        ) && !self.data.editor_request().uses_http_method()
        {
            return false;
        }
        if action == "Dock:close" {
            return !self.dialog;
        }
        if matches!(action, "Git:quick" | "Dock:sync") {
            return self.git_ui.remote.is_some()
                && !self.data.preferences.git_disconnected
                && !self.git_ui.visible
                && !self.git_ui.recovery_pending
                && !self.git_ui.checking
                && !self.collections.saving
                && self.collections.page.is_none()
                && self.job.is_none()
                && !self.dialog
                && self.confirm.is_none();
        }
        if (self.git_ui.checking
            || self.git_ui.recovery_pending
                && !matches!(
                    action,
                    "Dock:diff"
                        | "Dock:history"
                        | "Dock:refresh"
                        | "Dock:branches"
                        | "Git:disconnect-confirm"
                ))
            && matches!(
                action,
                "Dock:commit"
                    | "Dock:commit-push"
                    | "Dock:pull"
                    | "Dock:push"
                    | "Dock:checkout"
                    | "Dock:branches"
                    | "Dock:diff"
                    | "Dock:history"
                    | "Dock:new-branch"
                    | "Dock:refresh"
                    | "Dock:connect"
                    | "Dock:setup"
                    | "Git:sync"
                    | "Git:checkout"
                    | "Git:merge"
                    | "Git:fetch"
                    | "Git:pull"
                    | "Git:push"
                    | "Git:commit"
                    | "Git:commit-push"
                    | "Git:commit-selected"
                    | "Git:amend"
                    | "Git:new-branch"
                    | "Git:disconnect-confirm"
                    | "Git:account-save"
                    | "Workspace:connect"
            )
        {
            return false;
        }
        if self.delete_prompt().is_some() && !matches!(action, "Confirm action" | "Cancel") {
            return false;
        }
        let action = if navigation::panel(action).is_some() {
            "Tab"
        } else {
            action
        };
        if self.dialog && action != "Cancel" {
            return false;
        }
        let active = self
            .channel
            .as_ref()
            .is_some_and(|(owner, _)| owner.id == self.data.editor_request().id);
        match action {
            "Pick tag" | "Choose tag" | "Edit tag" | "Tag page" | "Insert expression"
            | "Dismiss tags" => self.job.is_none() || self.message_tag_action(action, index),
            "Git:toggle" | "Git:close-diff" => true,
            "Cancel" => {
                self.job.is_some()
                    || self.confirm.is_some()
                    || (self.panel == 5 && self.env_review.is_some())
            }
            "Fold" | "Narrower" | "Wider" | "History panel" | "Console" | "Search commands"
            | "Response options" | "Expand response" | "Find response" => true,
            "Pause view" | "Follow" | "Text" | "JSON" | "Binary" | "Ping" | "Close WS" => active,
            "Commit" | "EOF" => active && !self.grpc_eof,
            "Recall" | "Store message" | "Duplicate message" | "Update message"
            | "Remove message" => self.job.is_none() || active,
            "Tool" | "Switch tool"
                if self
                    .ui
                    .tools
                    .get(index)
                    .is_some_and(|t| t.tool == Tool::Runner) =>
            {
                self.job.is_none() || self.ui.runner_action.is_some()
            }
            "Runner" => self.job.is_none() || self.ui.runner_action.is_some(),
            "Report view" if self.ui.runner_action.is_some() => matches!(index, 0 | 2 | 4),
            "History" if self.ui.runner_action.is_some() => false,
            "Runner expand" | "Runner detail" | "Runner page" => {
                self.ui.runner_action.is_some() || self.job.is_none()
            }
            "Editor font +" => self.data.preferences.editor_size() < 32 && self.job.is_none(),
            "Editor font −" => self.data.preferences.editor_size() > 10 && self.job.is_none(),
            "Timeline" => self.response.is_some() && self.job.is_none(),
            "Copy" if self.ui.response_tab == Some("Test Results") => self.ui.test_result.is_some(),
            "Preview" if index == 1 => self.job.is_none() || active,
            "Response:page" => self.job.is_none() && self.paged_response().is_some(),
            "Download" | "Save view" => self.visible_response().is_some() && self.job.is_none(),
            "Format" | "Copy" => {
                self.visible_response().is_some() && (self.job.is_none() || active)
            }
            "Tab" | "Select" | "SelectTab" | "History" | "History scope" => {
                self.job.is_none() || self.switching
            }
            _ => self.job.is_none(),
        }
    }
}

const BASE_REM_SIZE: f32 = 15.;

impl Render for Client {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.exit_prompt.is_none()
            && let Some(layer) = self.script_help_layer(window, cx)
        {
            return layer;
        }
        self.prepare_examples(window);
        self.git_prepare(window, cx);
        self.prepare_clone_dialog(window, cx);
        if self.ui.active_tool == Some(Tool::Manage) {
            match self.ui.manage_section {
                2 => self.prepare_variables(window, cx),
                3 => self.prepare_cookie_editor(window, cx),
                _ => {}
            }
        }

        if self.git_ui.visible && self.ui.active_tool != Some(Tool::Sync) {
            self.show_tool(Tool::Sync);
        }
        if matches!(
            self.ui.active_tool,
            Some(Tool::Collections | Tool::Manage | Tool::Workspace)
        ) && self.collections.page.is_none()
        {
            self.return_to_request();
        }
        if self.request_visible() && self.ui.collection != self.data.editor_request().collection {
            self.ui
                .collection
                .clone_from(&self.data.editor_request().collection);
            self.bind_environment(window, cx);
        }
        self.pending_fields.retain(|(panel, i, value, hint)| {
            let visible = match *i {
                27 => self.ui.drawer == Some("Request options"),
                31 => self.collections.page == Some(collection_ui::Page::Manage),
                32 => self.ui.active_tool == Some(Tool::Manage) && self.ui.manage_section == 3,
                40 => {
                    self.collections.page == Some(collection_ui::Page::Collections)
                        && self.collections.mode == "Collection:create"
                }
                _ => *panel == Some(self.panel),
            };
            if !visible {
                return true;
            }
            self.fields.0[*i] = Some(Self::editor(*i, value, hint, window, cx));
            false
        });
        if self.ui.active_tool == Some(Tool::Workspace) && self.collections.recent.is_empty() {
            self.load_workspace_list();
        }
        self.prepare_collection_preview(cx);
        self.settings_prepare(window, cx);
        self.environment_prepare(window, cx);
        self.track_tab();
        let tool = self.ui.active_tool;
        let request_view = self.request_visible();
        let width = f32::from(window.viewport_size().width);
        let narrow = width < 970.;
        let show_result = request_view
            || (tool == Some(Tool::Import) && self.ui.request_result.is_some())
            || (tool == Some(Tool::History)
                && matches!(self.response_source, ResponseSource::History { .. }));
        let live = self
            .channel
            .as_ref()
            .is_some_and(|(owner, _)| owner.id == self.data.editor_request().id);
        let live_preview = live && matches!(self.response_source, ResponseSource::Live);
        let variables_tab = request_view && self.ui.response_tab == Some("Response variables");
        let tests_tab = self.ui.response_tab == Some("Test Results");
        if show_result
            && !variables_tab
            && (self.response.is_some() || tests_tab)
            && !live_preview
            && self.picture.is_none()
        {
            let output = self.output();
            let preview = &output[..output.floor_char_boundary(128 * 1024)];
            let syntax = match self.ui.response_tab {
                Some("Timeline") => Syntax::Timeline,
                Some("Test Results") => Syntax::Results,
                Some("Header text") => Syntax::Pairs,
                _ if self
                    .paged_response()
                    .is_some_and(|r| r.body.trim_start().starts_with(['{', '['])) =>
                {
                    Syntax::Json
                }
                _ => Syntax::body(preview.trim_start().starts_with(['{', '['])),
            };
            if self
                .response_editor
                .as_ref()
                .is_none_or(|(text, mode, _)| *mode != syntax || text.as_ref() != preview)
            {
                let text = SharedString::from(preview.to_owned());
                let paged = self.paged_response().is_some();
                let display = if paged {
                    SharedString::from(large_body::preview(preview, syntax == Syntax::Json))
                } else {
                    text.clone()
                };
                let editor = cx.new(|cx| {
                    let state = code_editor::state(display, "", syntax, window, cx);
                    if paged { state.soft_wrap(false) } else { state }
                });
                self.ui.output_hover = None;
                self.response_editor = Some((text, syntax, editor));
            }
        } else {
            self.response_editor = None;
        }
        self.ui.update(&self.message);
        let scale = self.data.preferences.zoom;
        window.set_rem_size(px(BASE_REM_SIZE + f32::from(scale)));
        let r = self.data.editor_request();
        if request_view && r.kind == "gRPC" && self.panel == 0 {
            if self
                .grpc_summary
                .as_ref()
                .is_none_or(|(source, _)| source != &r.query)
            {
                self.grpc_summary = Some((r.query.clone(), grpc::editor_summary(&r.query)));
            }
        } else {
            self.grpc_summary = None;
        }

        self.accessibility.begin(
            self.menu_open,
            self.dialog,
            self.exit_prompt.is_some()
                || self.delete_prompt().is_some()
                || self.workspace_dialog_open()
                || self.clone_dialog_open(),
            window,
        );
        let search = if self.fields[19].read(cx).text().len() == 0 {
            String::new()
        } else {
            self.fields[19].read(cx).value().to_lowercase()
        };
        let changed = self
            .sidebar
            .update(&self.data, &search, self.only_collection);
        let enabled = self.command_enabled("Select", 0);
        let prefs = &self.data.preferences;
        let state = (
            if !request_view {
                usize::MAX
            } else {
                self.data.selected
            },
            enabled,
            self.dialog,
            prefs.light,
            prefs.nocturne,
            scale,
            self.tree.edit.is_some()
                || self
                    .ui
                    .renaming
                    .as_ref()
                    .is_some_and(|(source, _)| *source == "Select"),
            self.data.history.len(),
            self.data
                .history
                .first()
                .map_or(0, |h| Arc::as_ptr(&h.response) as usize),
            if self.data.history.is_empty() {
                0
            } else {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut key = DefaultHasher::new();
                prefs.selected_env.hash(&mut key);
                self.previous_method(cx).is_some().hash(&mut key);
                key.finish()
            },
        );
        let scroll = self.accessibility.requests(
            if matches!(
                tool,
                Some(Tool::Settings | Tool::Home | Tool::Workspace | Tool::Environment)
            ) {
                &[]
            } else {
                &self.sidebar.rows
            },
            changed,
            enabled,
            !self.dialog,
            cx,
        );
        if std::mem::take(&mut self.tree.reveal)
            && let Some(i) = self
                .sidebar
                .rows
                .iter()
                .position(|row| row.action == "Select" && row.index == self.data.selected)
        {
            scroll.scroll_to_item(i, gpui::ScrollStrategy::Top);
        }
        if changed
            || self.request_list.read(cx).state != state
            || scroll.0.borrow().deferred_scroll_to_item.is_some()
        {
            self.request_list.update(cx, |list, cx| {
                list.state = state;
                list.scroll = scroll;
                cx.notify();
            });
        }
        // AccessKit measures the collection action buttons on every active frame.
        let requests = AnyView::from(self.request_list.clone());
        let requests = if self.accessibility.active() {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(requests)
                .into_any_element()
        } else {
            requests
                .cached(StyleRefinement::default().flex_1().min_h_0().w_full())
                .into_any_element()
        };
        let topbar = self.topbar(window, cx);
        let editor_size = prefs.editor_size();
        let completion_offset = self.completion_offset(window, cx);
        let field = |i: usize| {
            self.accessibility
                .field(
                    if i == OUTPUTS_FIELD { 67 } else { i },
                    self.fields[i].read(cx).focus_handle(cx),
                    &r.kind,
                )
                .when(matches!(i, 0..=2 | 18 | 26), |d| d.size_full())
                .child(if matches!(i, 0..=2 | 18 | 26) {
                    code_editor::view(&self.fields[i], false, true, editor_size, cx)
                        .into_any_element()
                } else if matches!(i, 8 | 9) {
                    code_editor::address(&self.fields[i], i == 8, prefs.light, window, cx)
                } else if i == 29 {
                    Input::new(&self.fields[i]).h(px(128.)).into_any_element()
                } else if matches!(i, 19 | 51) {
                    Input::new(&self.fields[i])
                        .prefix(controls::icon("search"))
                        .into_any_element()
                } else {
                    Input::new(&self.fields[i]).into_any_element()
                })
                .relative()
                .children(self.completion_popup(i, completion_offset, cx))
        };
        // The outer editor scrolls when space runs out. Nested lists must retain a viewport.
        let nested = |pane, id| self.accessibility.pane(pane, id, cx).flex_shrink_0();
        let line = || h_flex().gap_1().w_full();
        let palette = theme::Palette::new(&self.data.preferences);
        let caption = |name: &'static str| div().text_xs().text_color(palette.muted).child(name);
        let key = |name: &'static str| self.button(name, 0, name, false, cx);
        let reveal = |button: Stateful<Div>, group: &'static str| {
            button
                .opacity(0.)
                .group_hover(group, |s| s.opacity(1.))
                .in_focus(|s| s.opacity(1.))
        };
        let drawer = |name| self.ui.drawer == Some(name);
        let tabs = if tool == Some(Tool::Home) {
            div()
        } else {
            self.tab_strip(&palette, cx)
        };
        let tags = |field: usize, label: &'static str| {
            self.button(
                "Pick tag",
                field,
                label,
                self.picker.as_ref().is_some_and(|p| p.target == field),
                cx,
            )
        };
        let sidebar_width = self
            .startup
            .sidebar_width
            .map(f32::from)
            .unwrap_or_else(|| (width * 0.216).clamp(220., 280.));
        let compact_settings = tool == Some(Tool::Settings) && self.settings_compact(window);
        let sidebar = if tool == Some(Tool::Home) {
            self.home_sidebar(cx)
        } else if tool == Some(Tool::Settings) {
            if compact_settings {
                div()
            } else {
                self.settings_sidebar(cx)
            }
        } else if tool == Some(Tool::History) {
            self.history_view(&palette, cx)
        } else if tool == Some(Tool::Workspace) {
            self.workspace_sidebar(cx)
        } else if tool == Some(Tool::Environment) {
            self.environment_sidebar(cx)
        } else {
            self.list_sidebar(
                "Collections",
                self.button("Collection:menu", 0, "Add", false, cx),
                cx,
            )
            .when(self.recovering, |d| {
                d.child(
                    line()
                        .flex_wrap()
                        .child(key("Restore backup"))
                        .child(key("Repair")),
                )
            })
            .child(
                line()
                    .px_2()
                    .child(div().flex_1().min_w_0().child(field(19)))
                    .when(
                        !self.sidebar.single_collection || self.only_collection,
                        |d| {
                            d.child(self.button(
                                "Filter collection",
                                0,
                                if self.only_collection {
                                    "Current"
                                } else {
                                    "All"
                                },
                                self.only_collection,
                                cx,
                            ))
                        },
                    ),
            )
            .when(
                self.sidebar.searching() || self.only_collection || self.data.requests.is_empty(),
                |d| d.child(self.sidebar_search_status(&palette, cx)),
            )
            .child(requests)
            .child(
                line()
                    .border_t_1()
                    .border_color(palette.divider)
                    .py_1()
                    .child(self.button(
                        "History panel",
                        0,
                        "History",
                        tool == Some(Tool::History),
                        cx,
                    )),
            )
        };
        let sidebar = div()
            .w(px(sidebar_width))
            .h_full()
            .flex_none()
            .bg(palette.sidebar)
            .relative()
            .child(sidebar)
            .child(
                div()
                    .id("sidebar-resize")
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(px(5.))
                    .cursor_col_resize()
                    .border_r_2()
                    .border_color(palette.accent)
                    .when(!self.home.resizing, |d| {
                        d.opacity(0.).hover(|d| d.opacity(1.))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count == 2 {
                                app.startup.sidebar_width = None;
                                app.save_sidebar_width();
                            } else {
                                app.home.resizing = true;
                            }
                            cx.notify();
                        }),
                    ),
            );
        let expanded = self.ui.response_expanded && show_result;
        let controls = (request_view && !expanded).then(|| {
            let actions = h_flex().flex_none().w(rems(7.5)).h(rems(2.25));
            line()
                .group("url-tools")
                .flex_none()
                .px_3()
                .py_4()
                .gap_2()
                .border_b_1()
                .border_color(palette.divider)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .rounded_md()
                        .border_1()
                        .border_color(palette.divider)
                        .hover(|d| d.border_color(palette.muted))
                        .bg(palette.editor)
                        .child(
                            self.button(
                                "Protocol",
                                0,
                                r.kind.clone(),
                                matches!(
                                    self.ui.drawer,
                                    Some("Protocol" | "Change type" | "Custom method")
                                ),
                                cx,
                            )
                            .flex_none()
                            .border_0()
                            .text_xs()
                            .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .border_l_1()
                                .border_color(palette.divider)
                                .child(field(9)),
                        )
                        .child(reveal(tags(9, "URL tags"), "url-tools")),
                )
                .child(
                    if self.job.is_some()
                        || matches!(self.confirm, Some("Read OS" | "OS info" | "Bind cookie"))
                    {
                        actions.child(key("Cancel").size_full())
                    } else {
                        actions
                            .child(self.button("Send", 0, "Send", true, cx).flex_1().h_full())
                            .child(key("Send options").h_full())
                    },
                )
        });
        let split = self.data.preferences.split;
        let fraction = if split == 0 {
            0.5
        } else {
            f32::from(split.clamp(30, 70)) / 100.
        };
        let compact_body = r.kind == "HTTP"
            && !narrow
            && (width - sidebar_width) * fraction < f32::from(window.rem_size()) * 18.;
        let can_format_body = r.kind != "HTTP"
            || !matches!(
                r.body_mode.as_str(),
                "binary" | "multipart" | "none" | "form"
            );
        let request_menu = (request_view && !expanded)
            .then(|| {
                let edge = if narrow {
                    width
                } else {
                    sidebar_width + (width - sidebar_width) * fraction
                };
                let menu = v_flex()
                    .id("request-menu")
                    .absolute()
                    .occlude()
                    .p_2()
                    .gap_1()
                    .max_h(relative(0.65))
                    .overflow_y_scroll()
                    .bg(palette.workspace)
                    .rounded_md()
                    .border_1()
                    .border_color(palette.divider)
                    .shadow_lg();
                let choices = match self.ui.drawer? {
                    "Protocol" if r.uses_http_method() => {
                        let selected = self.fields[8].read(cx).value();
                        menu.top(rems(8.4))
                            .left(px(sidebar_width) + window.rem_size() * 0.75)
                            .w(rems(10.))
                            .children(navigation::METHODS.iter().enumerate().map(|(i, name)| {
                                self.button(
                                    "Choose method",
                                    i,
                                    *name,
                                    selected.as_str() == *name,
                                    cx,
                                )
                                .text_color(theme::method(name, prefs.light))
                                .font_weight(FontWeight::SEMIBOLD)
                                .w_full()
                                .justify_start()
                            }))
                            .child(div().h(px(1.)).flex_none().bg(palette.divider))
                            .child(
                                self.button(
                                    "Custom method",
                                    0,
                                    "Custom…",
                                    !navigation::METHODS.contains(&selected.as_str()),
                                    cx,
                                )
                                .w_full()
                                .justify_start(),
                            )
                            .child(
                                self.button("Change type", 0, "Change type", false, cx)
                                    .w_full()
                                    .justify_between()
                                    .child(controls::icon("chevron-right")),
                            )
                    }
                    "Change type" | "Protocol" => menu
                        .top(rems(8.4))
                        .left(px(sidebar_width) + window.rem_size() * 0.75)
                        .w(rems(10.))
                        .when(r.uses_http_method(), |d| {
                            d.child(
                                self.button("Protocol", 1, "Methods", false, cx)
                                    .w_full()
                                    .justify_start(),
                            )
                        })
                        .children(navigation::PROTOCOLS.iter().enumerate().map(|(i, name)| {
                            self.button("Choose protocol", i, *name, r.kind == *name, cx)
                                .w_full()
                                .justify_start()
                        })),
                    "Custom method" if r.uses_http_method() => {
                        let draft = self.ui.custom_method.as_ref()?;
                        menu.top(rems(8.4))
                            .left(px(sidebar_width) + window.rem_size() * 0.75)
                            .w(rems(13.))
                            .gap_2()
                            .child(caption("Custom method"))
                            .child(
                                self.accessibility
                                    .field(8, draft.read(cx).focus_handle(cx), &r.kind)
                                    .child(Input::new(draft)),
                            )
                            .when(self.message == navigation::METHOD_ERROR, |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .whitespace_normal()
                                        .text_color(theme::method("DELETE", prefs.light))
                                        .child(navigation::METHOD_ERROR),
                                )
                            })
                            .child(
                                line()
                                    .justify_between()
                                    .child(self.button("Protocol", 1, "Methods", false, cx))
                                    .child(self.button("Apply method", 0, "Apply", false, cx)),
                            )
                    }
                    "Mode" => menu
                        .top(rems(13.3))
                        .left(px(sidebar_width) + window.rem_size() * 0.75)
                        .w(rems(if compact_body { 16. } else { 11. }))
                        .when(compact_body, |menu| {
                            menu.child(line().child(key("Attach")).child(caption(
                                if r.body_mode == "multipart" {
                                    "Append file"
                                } else {
                                    "Replace body with file"
                                },
                            )))
                            .when(can_format_body, |menu| menu.child(key("Format body")))
                            .child(caption("Body type"))
                        })
                        .children(navigation::MODES.iter().enumerate().map(|(i, name)| {
                            self.button("Body type", i, *name, r.body_mode == *name, cx)
                                .w_full()
                                .justify_start()
                        })),
                    "Send options" => menu
                        .top(rems(8.4))
                        .right_3()
                        .w(rems(13.))
                        .child(caption("Copy as"))
                        .child(key("cURL"))
                        .child(key("PowerShell")),
                    "Request options" => menu
                        .top(rems(11.4))
                        .right(px(width - edge + 5.))
                        .w(rems(22.))
                        .max_w(relative(0.92))
                        .p_3()
                        .gap_2()
                        .child(
                            line()
                                .child(
                                    div()
                                        .flex_1()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Request options"),
                                )
                                .child(key("Save")),
                        )
                        .child(caption("Request name"))
                        .child(field(6))
                        .child(caption("Folder"))
                        .child(field(7))
                        .child(
                            div()
                                .border_t_1()
                                .border_color(palette.divider)
                                .pt_2()
                                .child(caption("Move to collection")),
                        )
                        .child(
                            line()
                                .child(div().flex_1().min_w_0().child(field(27)))
                                .child(key("Move")),
                        )
                        .child(
                            line()
                                .flex_wrap()
                                .child(self.button("Tab", 11, PANELS[11], self.panel == 11, cx))
                                .when(!r.file_cookies.is_empty(), |row| {
                                    row.child(key("Drop file cookies"))
                                })
                                .child(key("Up"))
                                .child(key("Down")),
                        )
                        .child(
                            line()
                                .flex_wrap()
                                .child(key("Duplicate"))
                                .child(key("Open URL")),
                        )
                        .child(
                            line()
                                .border_t_1()
                                .border_color(palette.divider)
                                .pt_2()
                                .child(key("Delete").text_color(rgb(0xe36177))),
                        ),
                    _ => return None,
                };
                Some(self.floating_layer(cx).child(choices))
            })
            .flatten();
        let url_preview =
            (request_view && !expanded && r.has_query_rows()).then(|| self.url_preview(cx));
        let params_count = url_preview.as_ref().map_or(0, |result| match result {
            Ok((_, count)) => *count,
            Err(_) => self.fields[2]
                .read(cx)
                .value()
                .lines()
                .filter(|p| !p.trim().is_empty())
                .count(),
        });
        let form = self.panel != 0 || r.kind != "HTTP";
        let editor = match tool {
Some(Tool::Runner) if self.data.requests.is_empty() && self.runner_report.is_none() => v_flex().size_full().items_center().justify_center().gap_2()
    .child("Add a request before starting a run")
    .child(self.button("New", 0, "New request", false, cx)),
Some(Tool::Runner)=>div().size_full().child(self.runner_screen(field(18),&palette,narrow,cx).w_full()),
Some(Tool::Home)=>self.home_view(cx),
None if !request_view=>self.workspace_start_view(cx),
Some(Tool::Settings)=>self.settings_view(window,narrow,cx),
Some(Tool::Environment)=>self.environments_view(cx),
Some(Tool::Sync)=>self.git_overlay(cx),
Some(Tool::Import)=>self.import_view(cx),
Some(Tool::Workspace) if self.collections.mode=="Workspace:settings" && self.git_ui.settings=>self.git_overlay(cx),
Some(Tool::Workspace)=>self.workspace_view(cx),
Some(Tool::Collections)=>v_flex().size_full().child(self.collection_page(collection_ui::Page::Collections,cx)),
Some(Tool::Manage) if self.ui.manage_section!=1=>v_flex().size_full().child(self.collection_page(collection_ui::Page::Manage,cx)),
Some(Tool::History)=>v_flex().size_full().items_center().justify_center().gap_2()
    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Response history"))
    .child(caption(if self.data.history.is_empty() {"Send a request to see its response here."} else {"Select a saved response on the left."})),
Some(Tool::Console)=>self.console_view(cx),
_=>div().size_full().child(v_flex().w_full()
            .min_w_0()
            .h_full()
            .when(form,|d|d.px_3().pb_3().gap_3())
            .bg(palette.editor)
            .map(|pane| self.accessibility.pane(pane, "editor-pane", cx))
            .overflow_y_scroll()
            .when(request_view,|d|d.child(h_flex().group("tab-tools").h(rems(2.6)).when(form,|d|d.mx(rems(-0.75))).flex_none().px_1().border_b_1().border_color(palette.divider)
            .child(h_flex().id("request-panel-tabs").flex_1().min_w_0().h_full().overflow_x_scroll()
            .children([2,1,0,8].map(|i|self.button("Tab",i,PANELS[i],self.panel==i || i==1 && self.panel==3,cx)
                .when(i==2 && params_count>0, |d|d.gap_1().child(div().text_xs().bg(palette.hover).rounded_sm().px_1().child(params_count.to_string())))))
            .child(div().flex_1()).child(reveal(key("Signing"),"tab-tools")).child(if r.pinned {self.button("Pin",0,"Pin",true,cx)} else {reveal(key("Pin"),"tab-tools")})).child(key("Request options"))))
            .when(self.panel==2, |d|d.when_some(url_preview,|d,preview|d.child(v_flex().gap_1().flex_none()
                .child(caption("URL preview · before variable substitution"))
                .child(div().id("url-preview").overflow_x_scroll().whitespace_nowrap().text_sm().font_family("Consolas").child(preview.map(|(url,_)|url).unwrap_or_else(|_|"Check URL and parameters".into()))))))
            .when(!matches!(self.panel,0..=3|8),|d|d.child(div().font_weight(FontWeight::SEMIBOLD).child(PANELS[self.panel])))
            .when(self.panel==0,|d|d.child(line().group("body-tools").flex_wrap().px_2().min_h(rems(2.2)).flex_none().border_b_1().border_color(palette.divider).when(r.kind=="HTTP",|d|d.child(self.button("Mode",0,r.body_mode.to_uppercase(),drawer("Mode"),cx))).child(div().flex_1()).when(row_kind(0,r).is_none(),|d|d.child(tags(0,"Insert tag"))).when(r.kind=="HTTP" && !compact_body,|d|d.child(key("Attach"))).when(can_format_body && !compact_body,|d|d.child(key("Format body")))))
            .when(self.panel==2 && row_kind(self.panel,r).is_none(),|d|d.child(line().child(tags(2,"Insert tag"))))
            .when(self.panel==10,|d|d.child(div().text_xs().text_color(palette.accent).child(format!("{} · Session only · key=value per line",r.name))))
            .when(self.panel==10,|d|d.child(caption("Signing disables redirects.")))
            .when(self.panel==3,|d|d.child(div().relative().child(self.collection_auth_view(cx)).children(self.completion_popup(3,completion_offset,cx))).when(request_view&&self.auth_override_field().is_some(),|d|d.child(tags(3,"Insert tag"))))
            .when(self.panel == 3 && self.auth_ui.oauth, |d| {
                let implicit = matches!(self.grant, "Implicit" | "Implicit (fragment)");
                d.child(
                    line()
                        .child(caption("OAuth 2.0"))
                        .child(self.button("Grant", 0, self.grant, false, cx)),
                )
                .when(self.grant=="Browser login"||implicit,|d|d.child(field(35)))
                .when(self.grant=="Implicit",|d|d.child(caption("Requires form_post support")))
                .when(self.grant=="Implicit (fragment)",|d|d.child(caption("Requires browser JavaScript")))
                .when(!implicit,|d|d.child(field(14)))
                .child(field(15))
                .when(!implicit,|d|d.child(field(16)).child(field(55)))
                .when(self.grant != "Authorization code", |d| d.child(field(17)))
                .when(self.grant=="Client credentials",|d|d.child(field(43)).child(field(53)).child(field(54)))
                .when(self.grant=="Token exchange",|d|d.child(field(41)).child(field(42)).child(field(43)))
                .when(self.grant=="Password",|d|d.child(field(44)).child(field(45)))
                .when(self.grant == "Refresh token", |d| d.when(self.data.session_for(r).is_some_and(|t|t.refresh.is_some()),|d|d.child(caption("Leave refresh token blank to reuse this session’s token with the same provider")).child(self.button("Refresh on Send",0,if self.refresh_on_send.is_some() {"Refresh on Send · on"} else {"Refresh on Send · off"},self.refresh_on_send.is_some(),cx))).child(field(21)))
                .when(self.grant == "Authorization code", |d| {
                    d.child(field(22)).child(field(23)).child(field(24))
                })
                .child(field(48)).children(self.collection_auth_save_scope(cx)).child(self.button("Token",0,if self.auth_ui.editor.is_some(){"Get token for collection"}else{"Token"},false,cx))
            })
            .when(tool==Some(Tool::Manage)&&self.ui.manage_section==1,|d|d.child(self.auth_usage(cx)))
            .when(self.panel==0&&r.kind=="WebSocket",|d|{
                let messages=self.data.preferences.socket_messages.get(&r.id);
                d.child(caption("Message · Send manually after connecting. Saved messages are encrypted on this device."))
                    .child(field(33))
                    .child(line().flex_wrap().child(tags(33,"Message tags")).child(key("Store message")).when(self.recalled.is_some(),|d|d.child(key("Duplicate message")).child(key("Update message")).child(key("Remove message"))).when(messages.is_some(),|d|d.child(key("Export messages"))))
                    .when_some(messages,|d,list|d.child(line().flex_wrap().children(list.iter().enumerate().map(|(i,item)|{
                    let name=self.data.preferences.socket_message_names.get(&r.id).and_then(|labels|labels.get(&i));
                    let label=name.map_or_else(||format!("#{} · {} B",i+1,item.len()), |name|format!("#{} · {name} · {} B",i+1,item.len()));
                    self.button("Recall",i,label,self.recalled==Some(i),cx)
                }))))
                    .when(self.channel.as_ref().is_some_and(|(owner,_)|owner.id==r.id),|d|d.child(line().flex_wrap().child(caption("Send now")).child(key("Text")).child(key("JSON")).child(key("Binary")).child(key("Ping")).child(div().flex_1()).child(key("Close WS"))))
                    .child(div().border_t_1().border_color(palette.divider).pt_2().child(caption("Initial text · Sent automatically on connect. Leave empty to skip.")))
            })
            .when(self.panel==0&&r.kind=="gRPC",|d|{
                let d=d.when_some(self.grpc_summary.as_ref(),|d,(_,label)|d.child(div().text_xs().text_color(palette.secondary_text).child(label.clone())));
                if self.channel.as_ref().is_some_and(|(owner,_)|owner.id==r.id){
                    if self.grpc_eof{d.child(caption("Input closed"))}else{
                        d.child(caption("One gRPC JSON message per commit")).child(field(56)).child(line().flex_wrap().child(tags(56,"Message tags")).child(key("Commit")).child(div().flex_1()).child(key("EOF")))
                    }
                }else{d.child(line().flex_wrap().child(key("Live gRPC")).child(key("Live + history")).child(caption("Client or bidirectional stream")))}
            })
            .when(self.panel==11, |d|d.child(self.request_session_inputs(cx)))
.when(self.panel == 0 && matches!(r.kind.as_str(),"GraphQL"|"gRPC"), |d| {
                d.child(line().flex_wrap().child(key("Schema")).when(r.kind=="GraphQL",|d|d.child(key("Schema + metadata"))))
            })
            .when(self.panel==0&&r.kind=="GraphQL",|d|d.child(line().child(div().flex_1().child(field(36))).child(key("Operations")))
                .child(key("Send raw query")).child(caption("Send raw skips local GraphQL syntax and variable checks."))
                .when_some(self.operations.as_ref().filter(|(body,_)|*body==self.fields[0].read(cx).value()),|d,(_,names)|{
                    let selected=self.fields[36].read(cx).value();
                    d.child(v_flex().map(|pane| nested(pane, "operation-picker")).max_h(px(110.)).overflow_y_scroll().items_start()
                        .children(names.iter().enumerate().map(|(i,name)|self.button("Choose operation",i,name.clone(),name==selected.as_ref(),cx))))
                }).child(field(37)).child(line().flex_wrap().child(key("Lint query")).child(key("Apply query"))).child(field(38)).when_some(self.visible_completions(cx), |d,names|d.child(v_flex().map(|pane| nested(pane, "graphql-completions")).max_h(px(100.)).overflow_y_scroll().items_start().children(names.iter().enumerate().map(|(i,name)|self.button("Choose completion",i,name.clone(),false,cx))))).child(line().border_t_1().border_color(palette.divider).pt_2().flex_wrap().child(caption("Schema tools")).child(key("Go to type")).child(key("Describe")).child(key("Complete")).child(key("Generate")).child(key("Use example"))).child(line().flex_wrap().child(div().flex_1().min_w_0().child(field(39))).child(key("Load schema")).child(key("Forget schema"))))
            .when(self.panel==8,|d|d
                .when_some(self.request_scripts.get(&r.id),|d,scripts|{
                d.child(caption("IMPORTED SCRIPTS · select to review"))
                 .child(v_flex().map(|pane| nested(pane, "hook-picker")).max_h(px(120.)).overflow_y_scroll().items_start()
                    .children(scripts.iter().enumerate().map(|(i,entry)|self.button("Load hook",i,entry.0.clone(),self.test_pending==Some(i),cx))))
            }).child(self.assertion_controls(&palette, cx)))
            .when(self.panel == 2 && r.kind == "gRPC", |d| {
                d.child(caption("Schema and policy · blank uses server reflection"))
                    .child(line().flex_wrap().child(key("Proto folder")).child(key("Include folder")).child(key("Clear sources")).child(key("List sources"))
                        .when(self.proto_review.is_some(),|d|d.child(key("Apply sources"))))
                    .when_some(self.proto_list.as_ref(),|d,(_,names,selected)| d.child(line().flex_wrap().child(key("Move earlier")).child(key("Move later")).child(key("Remove source"))).child(v_flex().map(|pane| nested(pane, "proto-list")).h(px(120.)).overflow_y_scroll().items_start().children(names.iter().enumerate().map(|(i,name)|self.button("Select source",i,format!("{} · {}",i+1,name),*selected==i,cx)))))
.child(line().child(key("ProtoJSON")).child(key("Legacy Long")))
            })
            .when_some(row_kind(self.panel,r),|d,kind|d.child(self.request_rows_view(kind,&palette,cx)))
            .when(self.panel!=3&&!self.row_mode,|d|d.child(
                div()
                    .flex_1()
                    .min_h(px(80.))
                    .map(|pane| self.accessibility.pane(pane, "input", cx))
                    .when(self.panel==0&&r.kind=="GraphQL",|d|d
                        .on_mouse_up(MouseButton::Left,cx.listener(|app,event:&MouseUpEvent,window,cx|{
                            if event.modifiers.control{
                                app.dispatch("Go to type", 1, window, cx)
                            }
                        }))
                        .on_key_down(cx.listener(|app,event:&KeyDownEvent,window,cx|{
                            if event.keystroke.key=="f12"{
                                cx.stop_propagation();
                                app.dispatch("Go to type", 0, window, cx)
                            }
                        })))
                    .overflow_y_scroll()
                    .when(self.panel==11, |d|d.child(self.request_network_view(cx)))
                    .when(self.panel!=11, |d|d.child(field(match self.panel {
                        8=>26,10=>34,
                        _ => self.panel,
                    }))),
            ))
)}.w(relative(if narrow || !show_result {1.}else{fraction})).flex_shrink_0();
        let output = self.output();

        let preview = if live_preview && !self.headers {
            &output[output.ceil_char_boundary(output.len().saturating_sub(128 * 1024))..]
        } else {
            &output[..output.floor_char_boundary(128 * 1024)]
        };
        let result = show_result.then(|| {
            let pane = v_flex()
                .map(|pane| self.accessibility.pane(pane, "result-pane", cx))
                .overflow_y_scroll()
                .min_h_0()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(palette.response)
                .child(
                    line()
                        .flex_none()
                        .h(rems(2.6))
                        .px_3()
                        .border_b_1()
                        .border_color(palette.divider)
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .gap_3()
                                .when(self.visible_response().is_none(), |d| {
                                    d.child(caption("Response"))
                                })
                                .when_some(self.visible_response(), |d, r| {
                                    let tone = match r.status.as_bytes().first() {
                                        Some(b'2') => theme::method("GET", prefs.light),
                                        Some(b'4' | b'5') => theme::method("DELETE", prefs.light),
                                        _ => palette.accent.into(),
                                    };
                                    d.child(div().size(px(8.)).rounded_full().bg(tone))
                                        .child(
                                            div()
                                                .text_color(tone)
                                                .whitespace_nowrap()
                                                .child(r.status.clone()),
                                        )
                                        .child(
                                            div()
                                                .border_l_1()
                                                .border_color(palette.divider)
                                                .pl_3()
                                                .child(self.button(
                                                    "Timeline",
                                                    1,
                                                    format!("{} ms", r.elapsed_ms),
                                                    self.ui.response_tab == Some("Timeline"),
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .border_l_1()
                                                .border_color(palette.divider)
                                                .pl_3()
                                                .child(request_view::body_size(r)),
                                        )
                                }),
                        ),
                )
                .when_some(self.previous_method(cx), |d, method| {
                    d.child(
                        div()
                            .px_3()
                            .py_1()
                            .flex_none()
                            .text_sm()
                            .text_color(theme::method("POST", prefs.light))
                            .child(format!("Previous response · {method} · Request changed")),
                    )
                })
                .child(self.response_tabs(&palette, cx));
            if variables_tab {
                return pane.child(self.response_variables_view(
                    field(OUTPUTS_FIELD),
                    &palette,
                    cx,
                ));
            }
            pane.when(tests_tab && request_view, |d| {
                d.child(self.test_actions(&palette, cx))
            })
            .children(self.response_pager(&palette, cx))
            .when(
                self.ui.filter_applied
                    && self.ui.response_tab.is_none()
                    && !self.headers
                    && self.formatted.is_some(),
                |d| {
                    d.child(
                        line()
                            .px_2()
                            .child(caption("Filtered view"))
                            .child(self.button("Preview", 1, "Clear filter", false, cx)),
                    )
                },
            )
            .when(
                self.review_items()
                    .is_some_and(|items| items.len() > review::PAGE_SIZE),
                |d| d.child(line().child(key("Previous")).child(key("Next"))),
            )
            .when(
                drawer("Response options")
                    && self.visible_response().is_none_or(|r| r.large.is_none())
                    && !tests_tab
                    && !self.headers
                    && matches!(self.ui.response_tab, None | Some("Raw")),
                |d| {
                    d.when_some(
                        self.response.as_ref().filter(|r| !r.network.is_empty()),
                        |d, r| d.child(div().px_2().text_xs().child(r.network.clone())),
                    )
                    .child(
                        line()
                            .px_2()
                            .flex_wrap()
                            .child(div().flex_1().child(field(10)))
                            .child(key("Format"))
                            .when(
                                self.response.as_ref().is_some_and(|r| !r.sent.is_empty()),
                                |d| d.child(key("Sent")),
                            )
                            .when(!self.transcript, |d| d.child(key("Media"))),
                    )
                },
            )
            .when(
                self.ui.active_tool != Some(Tool::Runner)
                    && (self.page_info.is_some()
                        || live
                        || self
                            .response
                            .as_ref()
                            .is_some_and(|r| response::mime(r).starts_with("audio/"))),
                |d| {
                    d.child(
                        line()
                            .when_some(self.page_info, |d, (i, n)| {
                                d.child(div().text_xs().child(format!("Page {} of {n}", i + 1)))
                                    .when(i > 0, |d| d.child(key("PDF back")))
                                    .when(i + 1 < n, |d| d.child(key("PDF next")))
                            })
                            .when(
                                self.response
                                    .as_ref()
                                    .is_some_and(|r| response::mime(r).starts_with("audio/")),
                                |d| {
                                    d.child(key(if self.player.is_some() {
                                        "Stop audio"
                                    } else {
                                        "Play audio"
                                    }))
                                },
                            )
                            .when(live, |d| {
                                d.when(!self.follow_stream, |d| {
                                    d.child(caption("Still receiving · auto-scroll paused"))
                                })
                                .child(key(
                                    if self.follow_stream {
                                        "Pause view"
                                    } else {
                                        "Follow"
                                    },
                                ))
                            }),
                    )
                },
            )
            .when(
                preview.len() != output.len() && self.paged_response().is_none(),
                |d| {
                    d.child(caption(
                        "Preview limited to 128 KiB. Copy includes the full result.",
                    ))
                },
            )
            .map(|d| {
                d.child(
                    div()
                        .id("response")
                        .track_scroll(&self.response_scroll)
                        .flex_1()
                        .min_h(px(100.))
                        .w_full()
                        .overflow_scroll()
                        .when_some(
                            self.picture
                                .clone()
                                .filter(|_| self.ui.active_tool != Some(Tool::Runner)),
                            |d, p| {
                                d.child(
                                    img(p)
                                        .w_full()
                                        .h(px(if self.page_info.is_some() { 620. } else { 230. }))
                                        .object_fit(ObjectFit::Contain),
                                )
                            },
                        )
                        .font_family("Consolas")
                        .text_sm()
                        .child(if let Some((_, syntax, editor)) = &self.response_editor {
                            if self.headers && self.ui.response_tab != Some("Header text") {
                                self.header_list(editor, preview, &palette, cx)
                                    .into_any_element()
                            } else {
                                self.accessibility
                                    .response(editor.read(cx).focus_handle(cx))
                                    .capture_any_mouse_down(cx.listener(Self::pick_response))
                                    .child(code_editor::view(
                                        editor,
                                        true,
                                        syntax.numbered(),
                                        editor_size,
                                        cx,
                                    ))
                                    .map(|d| self.output_hover(d, cx))
                                    .id("output-hover-area")
                                    .on_hover(cx.listener(|app, inside: &bool, _, cx| {
                                        if !*inside && app.ui.output_hover.take().is_some() {
                                            cx.notify()
                                        }
                                    }))
                                    .into_any_element()
                            }
                        } else if self.response.is_none() {
                            div()
                                .p_4()
                                .text_color(palette.muted)
                                .child("Send a request to inspect the response.")
                                .into_any_element()
                        } else {
                            div().child(preview.to_owned()).into_any_element()
                        }),
                )
            })
        });
        let measured = self.split_bounds.clone();
        let divider = self
            .accessibility
            .divider(narrow, split)
            .id("workspace-divider")
            .when(!self.resizing, |d| {
                d.opacity(0.)
                    .hover(|d| d.opacity(1.))
                    .focus(|d| d.opacity(1.))
            })
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let action = match (narrow, event.keystroke.key.as_str()) {
                    (true, "up") | (false, "left") => "Narrower",
                    (true, "down") | (false, "right") => "Wider",
                    _ => return,
                };
                cx.stop_propagation();
                app.dispatch(action, 0, window, cx);
            }))
            .flex_shrink_0()
            .when(narrow, |d| d.h(px(9.)).w_full().cursor_row_resize())
            .when(!narrow, |d| d.w(px(9.)).h_full().cursor_col_resize())
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .bg(palette.accent)
                    .when(narrow, |d| d.h(px(2.)).w_full())
                    .when(!narrow, |d| d.w(px(2.)).h_full()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, _, cx| {
                    if event.click_count == 2 {
                        app.data.preferences.split = 50;
                        app.schedule_save(cx);
                        app.resizing = false
                    } else {
                        app.resizing = true
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        let workspace = self
            .accessibility
            .finish(v_flex())
            .capture_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                if app.exit_prompt.is_some() {
                    match event.keystroke.key.as_str() {
                        "escape" => app.exit_action("Exit:cancel", window, cx),
                        "tab" => app
                            .accessibility
                            .exit_tab(event.keystroke.modifiers.shift, window),
                        "enter" | "space" => {
                            if let Some(action) = app.accessibility.exit_command(window) {
                                app.exit_action(action, window, cx);
                            }
                        }
                        _ => {}
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if event.keystroke.key == "escape"
                    && matches!(app.ui.drawer, Some("Workspace:add" | "Workspace:actions"))
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    app.dispatch("Dismiss panel", 0, window, cx);
                    return;
                }
                if app.clone_dialog_open() {
                    if app.clone_keys(event, window, cx) {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    return;
                }
                if !app.workspace_dialog_open()
                    && let Some(action) = app.workspace_edit_key(&event.keystroke.key, window, cx)
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    app.dispatch(action, app.collections.workspace_index, window, cx);
                    return;
                }
                if app.workspace_dialog_open() {
                    let key = event.keystroke.key.as_str();
                    if key == "tab" && app.job.is_none() {
                        cx.stop_propagation();
                        window.prevent_default();
                        app.accessibility
                            .workspace_dialog_tab(event.keystroke.modifiers.shift, window);
                        return;
                    }
                    if key == "escape"
                        || (key == "enter" && app.workspace_input_focused(window, cx))
                    {
                        cx.stop_propagation();
                        window.prevent_default();
                        let action = if key == "enter" {
                            "Workspace:create"
                        } else if app.job.is_some() {
                            "Cancel"
                        } else {
                            "Workspace:cancel"
                        };
                        app.dispatch(action, 0, window, cx);
                    }
                    return;
                }
                if app.ui.active_tool == Some(Tool::Manage)
                    && app.ui.manage_section == 2
                    && app.tree.popup.is_none()
                    && app.tree.edit.is_none()
                    && app.confirm.is_none()
                    && app.ui.drawer.is_none()
                    && app.variable_keys(event, window, cx)
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                let key = event.keystroke.key.as_str();
                if !app.git_ui.dock.is_empty() && app.git_dock_keys(event, window, cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if app.ui.active_tool == Some(Tool::Settings)
                    && app.ui.drawer.is_none()
                    && app.confirm.is_none()
                    && app.settings_keys(event, window, cx)
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if key == "escape" && cx.stop_active_drag(window) {
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.modifiers.control
                    && event.keystroke.key == "f"
                    && app.can_find_response()
                    && app.ui.drawer.is_none()
                    && app.picker.is_none()
                    && app.ui.renaming.is_none()
                    && app.output_menu.is_none()
                    && (app.ui.response_expanded
                        || ![0, 1, 2, 26].iter().any(|&i: &usize| {
                            app.fields[i].read(cx).focus_handle(cx).is_focused(window)
                        }))
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    app.dispatch("Find response", 0, window, cx);
                    return;
                }
                if app.ui.renaming.is_some()
                    && matches!(event.keystroke.key.as_str(), "enter" | "escape")
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    app.finish_rename(event.keystroke.key == "enter", window, cx);
                    if event.keystroke.key == "enter" {
                        app.fields[9].read(cx).focus_handle(cx).focus(window);
                    }
                    return;
                }
                if let Some(picker) = app.picker.as_ref().filter(|p| p.completion.is_none())
                    && event.keystroke.key == "enter"
                    && event.keystroke.modifiers == Default::default()
                {
                    let search = app.fields[51].read(cx);
                    let action = if search.focus_handle(cx).is_focused(window) {
                        let (matches, page) = picker.results(&search.value());
                        matches
                            .get(page * review::PAGE_SIZE)
                            .map(|&i| ("Choose tag", i))
                    } else if app.fields[52].read(cx).focus_handle(cx).is_focused(window) {
                        Some(("Insert expression", 0))
                    } else {
                        None
                    };
                    if let Some((action, index)) = action {
                        cx.stop_propagation();
                        window.prevent_default();
                        app.dispatch(action, index, window, cx);
                        return;
                    }
                }
                if app.row_mode
                    && app.picker.is_none()
                    && app.fields[47].read(cx).focus_handle(cx).is_focused(window)
                    && matches!(event.keystroke.key.as_str(), "escape" | "enter")
                    && !event.keystroke.modifiers.control
                {
                    cx.stop_propagation();
                    window.prevent_default();
                    let action = if event.keystroke.key == "escape" {
                        "Clear row"
                    } else if app.row.is_some() {
                        "Replace row"
                    } else {
                        "Add row"
                    };
                    app.dispatch(action, 0, window, cx);
                    return;
                }
                if event.keystroke.key == "escape" && app.delete_prompt().is_some() {
                    cx.stop_propagation();
                    window.prevent_default();
                    app.dispatch("Cancel", 0, window, cx);
                }
            }))
            .on_action(|_: &NextControl, window, cx| {
                window.focus_next();
                cx.stop_propagation()
            })
            .on_action(|_: &PreviousControl, window, cx| {
                window.focus_prev();
                cx.stop_propagation()
            })
            .size_full()
            .text_sm()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, _, _, cx| {
                    if app.home.resizing {
                        app.home.resizing = false;
                        app.save_sidebar_width();
                        cx.notify();
                    }
                    if app.resizing {
                        app.resizing = false;
                        cx.notify()
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, _, cx| {
                if app.home.resizing {
                    if event.pressed_button == Some(MouseButton::Left) {
                        app.startup.sidebar_width =
                            Some(f32::from(event.position.x).round().clamp(220., 280.) as u16);
                    } else {
                        app.home.resizing = false;
                        app.save_sidebar_width();
                    }
                    cx.notify();
                    return;
                }
                if !app.resizing {
                    return;
                }
                if event.pressed_button != Some(MouseButton::Left) {
                    app.resizing = false;
                    cx.notify();
                    return;
                }
                let bounds = app.split_bounds.get();
                let (axis, extent) = if narrow {
                    (event.position.y - bounds.origin.y, bounds.size.height)
                } else {
                    (event.position.x - bounds.origin.x, bounds.size.width)
                };
                if extent > px(0.) {
                    let split = (100. * f32::from(axis) / f32::from(extent))
                        .round()
                        .clamp(30., 70.) as u8;
                    if app.data.preferences.split != split {
                        app.data.preferences.split = split;
                        app.schedule_save(cx);
                        cx.notify()
                    }
                }
            }))
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                if app.tree.edit.is_some()
                    && matches!(stroke.key.as_str(), "escape" | "enter")
                    && app.fields[31].read(cx).focus_handle(cx).is_focused(window)
                {
                    cx.stop_propagation();
                    app.dispatch(
                        if stroke.key == "enter" {
                            "Tree:apply"
                        } else {
                            "Tree:cancel"
                        },
                        0,
                        window,
                        cx,
                    );
                    return;
                }
                if stroke.key == "escape" && app.menu_open {
                    app.menu_open = false;
                    app.accessibility.focus_menu(window);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                let action = match stroke.key.as_str() {
                    "escape" if app.git_ui.visible && app.git_ui.show_diff => "Git:close-diff",
                    "enter"
                        if app.ui.drawer == Some("Custom method")
                            && app.ui.custom_method.as_ref().is_some_and(|draft| {
                                draft.read(cx).focus_handle(cx).is_focused(window)
                            }) =>
                    {
                        "Apply method"
                    }
                    "escape" if app.tree.popup.is_some() => "Dismiss panel",
                    "escape" if app.ui.examples.is_some() || app.ui.drawer.is_some() => {
                        "Dismiss panel"
                    }
                    "escape" if app.picker.is_some() => "Dismiss tags",
                    "escape" if app.ui.response_expanded => "Expand response",
                    "escape"
                        if app.job.is_some()
                            || app.confirm.is_some()
                            || (app.panel == 5 && app.env_review.is_some()) =>
                    {
                        "Cancel"
                    }
                    "escape" if app.ui.active_tool.is_some() => "Close tab",

                    _ if !stroke.modifiers.control => return,
                    "left" if stroke.modifiers.alt => "Narrower",
                    "right" if stroke.modifiers.alt => "Wider",
                    "k" => "Search commands",
                    "," => "Settings",
                    "s" => "Save",
                    "n" => "New",
                    "o" => "Import / Spec",
                    "w" => "Close tab",
                    "d" => "Duplicate",
                    "=" | "+" => "Zoom +",
                    "-" => "Zoom −",
                    "enter" => "Send",
                    _ => return,
                };
                cx.stop_propagation();
                app.dispatch(action, 0, window, cx);
            }))
            .bg(palette.workspace)
            .text_color(palette.text)
            .child(topbar)
            .child(
                h_flex()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .when(!expanded && !compact_settings, |d| d.child(sidebar))
                    .map(|d| {
                        d.child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .when(tool != Some(Tool::Home), |d| d.child(tabs))
                                .when(tool == Some(Tool::Manage), |d| {
                                    d.child(self.manage_header(&palette, cx))
                                })
                                .children(controls)
                                .child(
                                    line()
                                        .flex_1()
                                        .min_h_0()
                                        .relative()
                                        .gap_0()
                                        .when(narrow, |d| d.flex_col())
                                        .child(
                                            canvas(
                                                move |bounds, _, _| measured.set(bounds),
                                                |_, _, _, _| {},
                                            )
                                            .absolute()
                                            .size_full(),
                                        )
                                        .when(
                                            !expanded
                                                && (tool != Some(Tool::History) || !show_result),
                                            |d| {
                                                d.child(editor.when(narrow && show_result, |d| {
                                                    d.h(relative(fraction))
                                                }))
                                            },
                                        )
                                        .when_some(result, |d, result| {
                                            d.when(!expanded && tool != Some(Tool::History), |d| {
                                                d.child(divider)
                                            })
                                            .child(result.when(narrow, |d| d.w_full()))
                                        }),
                                ),
                        )
                    }),
            )
            .when(
                self.confirm.is_some()
                    && self.delete_prompt().is_none()
                    && self.run_confirmation().is_none(),
                |d| {
                    d.child(
                        div()
                            .px_3()
                            .py_1()
                            .bg(palette.selected)
                            .child(self.message.clone()),
                    )
                },
            )
            .child(
                line()
                    .h(rems(2.5))
                    .px_2()
                    .flex_none()
                    .border_t_1()
                    .border_color(palette.divider)
                    .child(self.git_footer(cx))
                    .when(
                        tool.is_some()
                            && !matches!(
                                tool,
                                Some(Tool::Collections | Tool::Workspace | Tool::Manage)
                            )
                            && self.delete_prompt().is_none()
                            && (self.job.is_some() || self.confirm.is_some()),
                        |d| d.child(key("Cancel")),
                    )
                    .child(
                        self.accessibility
                            .status(self.exit_error.as_deref().unwrap_or(&self.message))
                            .id("status-detail")
                            .when(!self.message.is_empty(), |d| {
                                let message = self.message.clone();
                                d.tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(message.clone())
                                        .build(window, cx)
                                })
                            })
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(palette.secondary_text)
                            .when(
                                self.run_confirmation().is_none()
                                    && !self.message.starts_with("Local workspace  ·")
                                    && (self.git_ui.dock.is_empty() || !self.git_ui.busy()),
                                |d| d.child(self.message.clone()),
                            ),
                    )
                    .child(self.button("Console", 0, "Console", tool == Some(Tool::Console), cx)),
            )
            .children(request_menu)
            .children(self.output_overlay(window, &palette, cx))
            .children(self.global_popover(cx))
            .children(self.tab_menu(cx))
            .children(self.tree_overlay(&palette, window, cx))
            .children(self.git_dock(cx))
            .children(self.examples_layer(&palette, window, cx))
            .children(self.dialog_layer(&palette, cx))
            .children(self.workspace_dialog(&palette, cx))
            .children(self.clone_dialog(&palette, cx))
            .children(self.exit_dialog(&palette, cx));
        workspace
    }
}
fn main() {
    let (ready, renderer) = std::sync::mpsc::channel();
    let loading = std::thread::spawn(move || {
        Workspace::load_with_renderer(move |software| {
            let _ = ready.send(software);
        })
    });
    #[cfg(insomnium_warp)]
    gpui::INSOMNIUM_WARP
        .set(renderer.recv().unwrap_or_default())
        .expect("renderer selected once before GPUI startup");
    #[cfg(not(insomnium_warp))]
    drop(renderer);
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            cx.bind_keys([KeyBinding::new("tab",NextControl,Some("Input")), KeyBinding::new("shift-tab",PreviousControl,Some("Input"))]);

            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            let loaded = loading.join().expect("workspace loader failed");
            let prefs = loaded.as_ref().ok().map(|data| &data.preferences);
            let (bounds, display_id) = prefs
                .and_then(|p| {
                    let geometry = p.geometry?;
                    cx.displays().iter().find_map(|display| {
                        if let Some(monitor) = &p.monitor
                            && display.uuid().ok()?.to_string() != *monitor
                        {
                            return None;
                        }
                        saved_bounds(geometry, display.bounds()).map(|bounds| (bounds, Some(display.id())))
                    })
                })
                .unwrap_or_else(|| {
                    let mut initial = size(px(1280.), px(800.));
                    if let Some(display) = cx.primary_display() {
                        let area = display.bounds().size;
                        initial.width = initial.width.min(area.width);
                        initial.height = initial.height.min((area.height - px(60.)).max(px(600.)));
                    }
                    (Bounds::centered(None, initial, cx), None)
                });
            let placement = if prefs.is_some_and(|p| p.maximized) {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            };
            let options = WindowOptions {
                display_id,
                window_bounds: Some(placement),
                window_min_size: Some(size(px(760.), px(600.))),
                titlebar: Some(TitlebarOptions {
                    appears_transparent: true,
                    title: Some("Insomnium".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let show = options.show;
            let options = WindowOptions {show:false,focus:false,..options};
            if let Err(error)=cx.open_window(options, |window, cx| {
                let client = cx.new(|cx| {
                    let accessibility = accessibility::Accessibility::new(window, cx);
                    let previous_error = loaded.as_ref().err().cloned();
                    let mut app = Client::new(loaded, window, cx, accessibility);
                    if let Err(e) = app.startup_view(previous_error.as_deref(), window, cx) {
                        app.message = match previous_error {
                            Some(previous) => format!("{e} Previous workspace: {previous}"),
                            None => e,
                        };
                    }
                    if let Err(e) = window_menu::file_drop::install(window, cx) {
                        app.message = format!("Windows file drop unavailable. Use Open. {e}")
                    }
                    if let Err(e) = window_menu::install(window, cx,app.stream_job.clone()) {
                        app.message = format!("Windows menu unavailable. Use the Insomnium menu. {e}")
                    }
                    app
                });
                if show {
                    window.activate_window();
                    if let Some(target) = display_id.and_then(|id|cx.find_display(id)) {
                        let owner = client.downgrade();
                        let handle = window.window_handle();
                        cx.spawn(async move |cx| {
                            for attempt in 0..4 {
                                let Ok(plan) = handle.update(cx, |_,window,_| {
                                    display_placement::prepare(window,target.as_ref(),bounds)
                                }) else { return };
                                if matches!(plan,Ok(display_placement::Placement::Hidden)) && attempt < 3 {
                                    Timer::after(std::time::Duration::from_millis(16)).await;
                                    continue;
                                }
                                if let Err(error) = plan.and_then(display_placement::Placement::apply) {
                                    let _ = owner.update(cx, |app,cx| {
                                        app.message = format!("Could not restore display placement: {error}");
                                        cx.notify();
                                    });
                                }
                                break;
                            }
                        }).detach();
                    }
                }
                let handle = client.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    handle
                        .update(cx, |app, cx| {
                            if app.exit_prompt.is_some() { return false; }
                            if app.collections.saving {app.close_after_save=true;app.message="Finishing collection save…".into();cx.notify();return false}
                            if let Some(job) = &app.job {
                                job.store(true, Ordering::Relaxed);
                                app.message = "Cancelling work. Close again when it stops.".into();
                                cx.notify();
                                return false;
                            }
                            if sandbox::busy() {
                                app.message="Runner cleanup is still in progress. Close again once it finishes.".into();
                                cx.notify();
                                return false;
                            }
                            app.capture(cx);
                            if let Err(e) =
                                cookies::snapshot(&mut app.data.preferences.saved_cookies)
                            {
                                app.message = e;
                                cx.notify();
                                return false;
                            }
                            let current = fingerprint(&app.data);
                            if app.discard.take() != Some(current) && current != app.saved {
                                app.exit_prompt = Some(current);
                                app.collections.timer = None;
                                app.ui.drawer = None;
                                app.menu_open = false;
                                app.tree.popup = None;
                                cx.notify();
                                return false;
                            }
                            if app.home.startup_ready && !app.home.skip_startup {
                                let home = app.ui.active_tool == Some(Tool::Home);
                                if app.startup.last_home != home {
                                    app.startup.last_home = home;
                                    if let Err(e) = app.startup.save() {
                                        app.startup.last_home = !home;
                                        app.home.skip_startup = true;
                                        app.message = format!("{e}. Close again to skip saving the startup view.");
                                        cx.notify();
                                        return false;
                                    }
                                }
                            }
                            if current==app.saved && !app.home.skip_index && let Err(e)=app.save_home_index(){
                                app.message=format!("Could not save recent requests: {e}. Close again to skip recent activity.");
                                cx.notify();
                                app.home.skip_index=true;
                                return false;
                            }
                            app.grpc_session.clear();
                            true
                        })
                        .unwrap_or_else(|_| !sandbox::busy())
                });
                cx.new(|cx| Root::new(client, window, cx))
            }){
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW,MB_OK,MB_ICONERROR};
                let message=windows::core::HSTRING::from(format!("Could not open the application window. Check the Windows graphics driver and available desktop resources, then restart Insomnium.\n\n{error}"));
                unsafe{let _=MessageBoxW(None,&message,windows::core::w!("Insomnium"),MB_OK|MB_ICONERROR);}
                cx.quit();
                return
            }
            cx.activate(true);
        });
}
