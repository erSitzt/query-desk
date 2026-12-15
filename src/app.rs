//! App state: connected servers, open documents (query windows, Activity Monitor, Profiler).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::activity::Activity;
use crate::db::{self, Cmd, ConnInfo, Reply, ResultSet, Session};
use crate::explorer::{Ids, Load, Node};
use crate::plan::Plan;
use crate::profiler::Profiler;

pub const APP_NAME: &str = "Query Desk";

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub dark: bool,
    pub font_size: f32,
    pub max_rows: usize,
    pub show_explorer: bool,
    #[serde(default)]
    pub results_as_text: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { dark: false, font_size: 13.0, max_rows: 100_000, show_explorer: true, results_as_text: false }
    }
}

pub enum SrvStatus {
    Connecting,
    Connected,
    Failed(String),
}

pub enum Pending {
    Children(u64),
    DbList,
    Script(ScriptJob),
    Action(String),
    /// Bring a database online (true) or take it offline, then show its new state.
    DbOnline(String, bool),
    /// Re-read every database's state after a script may have changed it.
    DbStates,
    /// Names for IntelliSense in one database.
    Catalog(String),
    /// Report how it went, then reload a tree node.
    ActionRefresh(String, u64),
}

#[derive(Clone)]
pub enum ScriptJob {
    CreateTable { db: String, schema: String, name: String },
    SelectTop { db: String, schema: String, name: String, run: bool },
    Definition { db: String, schema: String, name: String, alter: bool },
    ExecProc { db: String, schema: String, name: String },
}

pub struct Server {
    pub uid: usize,
    pub info: ConnInfo,
    pub session: Option<Session>,
    pub status: SrvStatus,
    pub root: Node,
    pub pending: HashMap<u64, Pending>,
    pub collected: HashMap<u64, (Vec<ResultSet>, Vec<String>)>,
    pub databases: Vec<String>,
    pub version: String,
    /// A fresh connection is being opened after the old one was lost.
    pub reconnecting: bool,
}

impl Server {
    /// The connection is gone: stop waiting on its requests so nothing stays "loading…".
    fn fail_pending(&mut self, e: &str) {
        for (_, p) in self.pending.drain() {
            if let Pending::Children(nid) = p {
                if let Some(n) = self.root.find_mut(nid) {
                    n.load = Load::Failed(format!("{e} — expand again to retry."));
                    n.expanded = false;
                }
            }
        }
        self.collected.clear();
    }
}

#[derive(PartialEq)]
pub enum TabConn {
    None,
    Connecting,
    Ready,
    Failed(String),
}

#[derive(PartialEq, Clone, Copy)]
pub enum ResultView {
    Results,
    Messages,
    Plan,
}

#[derive(Clone, Copy, PartialEq)]
pub enum RunKind {
    Normal,
    Parse,
    EstimatedPlan,
}

pub struct Msg {
    pub text: String,
    pub error: bool,
}

#[derive(Default)]
pub struct FindState {
    pub open: bool,
    pub replace_open: bool,
    pub needle: String,
    pub replacement: String,
    pub match_case: bool,
    pub status: String,
    pub focus: bool,
}

pub struct Tab {
    pub uid: usize,
    pub title: String,
    pub path: Option<PathBuf>,
    pub text: String,
    pub saved_text: String,
    pub info: Option<ConnInfo>,
    pub server_uid: Option<usize>,
    pub session: Option<Session>,
    pub conn: TabConn,
    pub database: String,
    pub login: String,
    pub spid: i64,
    pub running: Option<(u64, Instant, RunKind)>,
    pub quiet: HashSet<u64>,
    pub results: Vec<ResultSet>,
    pub plans: Vec<Plan>,
    pub plan_errors: Vec<String>,
    pub messages: Vec<Msg>,
    pub view: ResultView,
    pub show_results: bool,
    pub elapsed: Option<Duration>,
    pub last_ok: Option<bool>,
    pub sel: Option<(usize, usize)>,
    pub run_after_connect: bool,
    pub cell_sel: Option<(usize, usize, usize)>,
    pub focus_editor: bool,
    pub include_actual_plan: bool,
    pub find: FindState,
    pub pending_cursor: Option<(usize, usize)>,
    /// A script that changes databases (create, drop, online, offline…) just finished.
    pub db_ddl_done: bool,
    /// The IntelliSense list, when open.
    pub completion: Option<crate::intellisense::Popup>,
    /// A script that may have changed tables/columns just finished (IntelliSense reloads).
    pub schema_changed: bool,
    /// SQLCMD mode is on for this window.
    pub sqlcmd: bool,
    /// SQLCMD steps still to run, and how the run is going.
    pub sq_queue: std::collections::VecDeque<crate::sqlcmd::Item>,
    pub sq_active: bool,
    pub sq_exit_on_error: bool,
    pub sq_ok: bool,
    pub sq_advance: bool,
    /// The connection opened by :connect, while a SQLCMD script runs.
    pub alt: Option<Session>,
    pub alt_server: String,
}

impl Tab {
    pub fn dirty(&self) -> bool {
        self.text != self.saved_text
    }
}

impl Tab {
    /// A new, unconnected query window.
    pub fn new(uid: usize, title: String, text: String) -> Tab {
        Tab {
            uid,
            title,
            path: None,
            saved_text: text.clone(),
            text,
            info: None,
            server_uid: None,
            session: None,
            conn: TabConn::None,
            database: String::new(),
            login: String::new(),
            spid: 0,
            running: None,
            quiet: HashSet::new(),
            results: Vec::new(),
            plans: Vec::new(),
            plan_errors: Vec::new(),
            messages: Vec::new(),
            view: ResultView::Results,
            show_results: false,
            elapsed: None,
            last_ok: None,
            sel: None,
            run_after_connect: false,
            cell_sel: None,
            focus_editor: true,
            include_actual_plan: false,
            find: FindState::default(),
            pending_cursor: None,
            db_ddl_done: false,
            completion: None,
            schema_changed: false,
            sqlcmd: false,
            sq_queue: Default::default(),
            sq_active: false,
            sq_exit_on_error: false,
            sq_ok: true,
            sq_advance: false,
            alt: None,
            alt_server: String::new(),
        }
    }
}

pub enum Doc {
    Query(Box<Tab>),
    Activity(Box<Activity>),
    Profiler(Box<Profiler>),
    Edit(Box<crate::editor::TableEditor>),
    Task(Box<crate::task::TaskDoc>),
}

impl Doc {
    pub fn uid(&self) -> usize {
        match self {
            Doc::Query(t) => t.uid,
            Doc::Activity(a) => a.uid,
            Doc::Profiler(p) => p.uid,
            Doc::Edit(e) => e.uid,
            Doc::Task(t) => t.uid,
        }
    }
    pub fn title(&self) -> String {
        match self {
            Doc::Query(t) => format!("{}{}", t.title, if t.dirty() { " *" } else { "" }),
            Doc::Activity(a) => a.title(),
            Doc::Profiler(p) => p.title(),
            Doc::Edit(e) => e.title(),
            Doc::Task(t) => t.title(),
        }
    }
    pub fn dirty(&self) -> bool {
        matches!(self, Doc::Query(t) if t.dirty())
    }
    pub fn query(&self) -> Option<&Tab> {
        match self {
            Doc::Query(t) => Some(t),
            _ => None,
        }
    }
    pub fn query_mut(&mut self) -> Option<&mut Tab> {
        match self {
            Doc::Query(t) => Some(t),
            _ => None,
        }
    }
}

pub struct ConnectDialog {
    pub info: ConnInfo,
    pub remember: bool,
    pub target_tab: Option<usize>,
    pub conn_string: String,
    pub error: Option<String>,
    pub waiting_for: Option<usize>,
    pub focus_done: bool,
    /// Keep the password in the system password store after a successful connect.
    pub save_password: bool,
    /// Add (or update) this server in Registered Servers.
    pub register: bool,
    pub group: String,
    /// Which Registered Servers entry is being edited, if any.
    pub editing: Option<usize>,
    /// The password came from the Keychain (so unticking "Save password" removes it).
    pub prefilled: bool,
}

impl ConnectDialog {
    pub fn new(info: ConnInfo, target_tab: Option<usize>) -> Self {
        ConnectDialog {
            info,
            remember: true,
            target_tab,
            conn_string: String::new(),
            error: None,
            waiting_for: None,
            focus_done: false,
            save_password: false,
            register: false,
            group: String::new(),
            editing: None,
            prefilled: false,
        }
    }
}

pub struct Shot {
    pub path: PathBuf,
    pub requested: bool,
    pub done: Arc<AtomicBool>,
}

pub struct App {
    pub servers: Vec<Server>,
    pub docs: Vec<Doc>,
    pub active: usize,
    pub ids: Ids,
    pub next_uid: usize,
    pub next_req: u64,
    pub query_counter: usize,
    pub selected: Option<(usize, u64)>,
    pub filter: String,
    pub connect: Option<ConnectDialog>,
    pub recents: Vec<ConnInfo>,
    pub settings: Settings,
    pub confirm_close: Option<usize>,
    pub confirm_quit: bool,
    pub allow_quit: bool,
    pub about: bool,
    pub toast: Option<(String, Instant)>,
    pub shot: Option<Shot>,
    pub frame: u64,
    pub visuals_applied: Option<bool>,
    /// What went wrong if the app stopped unexpectedly last time.
    pub crash_report: Option<String>,
    pub ctx: egui::Context,
    pub registered: Vec<crate::registry::Registered>,
    pub reg_filter: String,
    pub bulk: Option<crate::registry::BulkAdd>,
    /// IntelliSense names per (server, database).
    pub catalogs: HashMap<(usize, String), Arc<crate::intellisense::Catalog>>,
    pub catalog_pending: HashSet<(usize, String)>,
}

pub const RECENTS_KEY: &str = "recent_connections";
pub const SETTINGS_KEY: &str = "settings";

pub fn waker(ctx: &egui::Context) -> impl Fn() + Send + 'static {
    let ctx = ctx.clone();
    move || ctx.request_repaint()
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, shot: Option<Shot>) -> Self {
        let mut recents: Vec<ConnInfo> = Vec::new();
        let mut settings = Settings::default();
        let mut registered: Vec<crate::registry::Registered> = Vec::new();
        if let Some(st) = cc.storage {
            if shot.is_none() {
                if let Some(s) = st.get_string(crate::registry::REGISTERED_KEY) {
                    registered = serde_json::from_str(&s).unwrap_or_default();
                }
                if let Some(s) = st.get_string(RECENTS_KEY) {
                    recents = serde_json::from_str(&s).unwrap_or_default();
                }
                if let Some(s) = st.get_string(SETTINGS_KEY) {
                    settings = serde_json::from_str(&s).unwrap_or_default();
                }
            }
        }
        let mut app = App::blank(&cc.egui_ctx, shot);
        app.connect = Some(ConnectDialog::new(recents.first().cloned().unwrap_or_default(), None));
        app.recents = recents;
        app.settings = settings;
        app.registered = registered;
        if app.shot.is_none() {
            if let Some(mut d) = app.connect.take() {
                app.prefill(&mut d);
                app.connect = Some(d);
            }
        }
        if app.shot.is_none() {
            app.crash_report = crate::crash::take_last();
        }
        if let Ok(mode) = std::env::var("QUERY_DESK_SAMPLE") {
            if app.shot.is_some() && std::env::var("QUERY_DESK_DARK").is_ok() {
                app.settings.dark = true;
            }
            crate::sample::fill(&mut app, &cc.egui_ctx, &mode);
        }
        app
    }

    /// An app with nothing loaded (also used by tests).
    pub fn blank(ctx: &egui::Context, shot: Option<Shot>) -> Self {
        App {
            servers: Vec::new(),
            docs: Vec::new(),
            active: 0,
            ids: Ids(0),
            next_uid: 1,
            next_req: 1,
            query_counter: 0,
            selected: None,
            filter: String::new(),
            connect: None,
            recents: Vec::new(),
            settings: Settings::default(),
            confirm_close: None,
            confirm_quit: false,
            allow_quit: false,
            about: false,
            toast: None,
            shot,
            frame: 0,
            visuals_applied: None,
            crash_report: None,
            ctx: ctx.clone(),
            registered: Vec::new(),
            reg_filter: String::new(),
            bulk: None,
            catalogs: HashMap::new(),
            catalog_pending: HashSet::new(),
        }
    }

    pub fn uid(&mut self) -> usize {
        self.next_uid += 1;
        self.next_uid
    }

    pub fn req(&mut self) -> u64 {
        self.next_req += 1;
        self.next_req
    }

    pub fn toast(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), Instant::now()));
    }

    pub fn tab(&self) -> Option<&Tab> {
        self.docs.get(self.active).and_then(|d| d.query())
    }

    pub fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.docs.get_mut(self.active).and_then(|d| d.query_mut())
    }

    pub fn tab_by_uid(&mut self, uid: usize) -> Option<&mut Tab> {
        self.docs.iter_mut().filter_map(|d| d.query_mut()).find(|t| t.uid == uid)
    }

    // ------------------------------------------------------------- servers

    pub fn start_server(&mut self, ctx: &egui::Context, info: ConnInfo) -> usize {
        let uid = self.uid();
        let root = Node::server(&mut self.ids, &info.title());
        let session = Session::start(info.clone(), None, APP_NAME, waker(ctx));
        self.servers.push(Server {
            uid,
            info,
            session: Some(session),
            status: SrvStatus::Connecting,
            root,
            pending: HashMap::new(),
            collected: HashMap::new(),
            databases: Vec::new(),
            version: String::new(),
            reconnecting: false,
        });
        uid
    }

    pub fn server_idx(&self, uid: usize) -> Option<usize> {
        self.servers.iter().position(|s| s.uid == uid)
    }

    pub fn server_request(&mut self, si: usize, sql: String, p: Pending) {
        let id = self.req();
        let max_rows = self.settings.max_rows;
        let s = &mut self.servers[si];
        if s.session.is_none() {
            // The connection was lost earlier: open a new one; the request waits for it.
            s.session = Some(Session::start(s.info.clone(), None, APP_NAME, waker(&self.ctx)));
            s.status = SrvStatus::Connecting;
            s.reconnecting = true;
        }
        if let Some(sess) = &s.session {
            if sess.send(Cmd::Run { id, batches: vec![sql], max_rows }) {
                s.pending.insert(id, p);
            }
        }
    }

    /// Load IntelliSense names for the active query window's database, once.
    pub fn ensure_catalog(&mut self) {
        let Some(t) = self.tab() else { return };
        let (Some(uid), db) = (t.server_uid, t.database.clone()) else { return };
        if db.is_empty() || t.conn != TabConn::Ready {
            return;
        }
        let key = (uid, db.clone());
        if self.catalogs.contains_key(&key) || self.catalog_pending.contains(&key) {
            return;
        }
        let Some(si) = self.server_idx(uid) else { return };
        if !matches!(self.servers[si].status, SrvStatus::Connected) {
            return;
        }
        self.catalog_pending.insert(key);
        self.server_request(si, crate::intellisense::catalog_sql(&db), Pending::Catalog(db));
    }

    /// Ask the server for every database's state and update the tree in place.
    pub fn refresh_db_states(&mut self, server_uid: usize) {
        let Some(si) = self.server_idx(server_uid) else { return };
        if self.servers[si].session.is_none() {
            return;
        }
        let q = Node::new(&mut Ids(0), crate::explorer::Kind::Databases, "").children_query().unwrap_or_default();
        self.server_request(si, q, Pending::DbStates);
        self.server_request(si, DB_LIST.into(), Pending::DbList);
    }

    pub fn load_node(&mut self, si: usize, node_id: u64) {
        let Some(node) = self.servers[si].root.find_mut(node_id) else { return };
        let Some(q) = node.children_query() else { return };
        node.load = Load::Loading;
        self.server_request(si, q, Pending::Children(node_id));
    }

    /// Reset a node (and loaded folders under it) and reload what is open.
    pub fn refresh_node(&mut self, si: usize, node_id: u64) {
        let uid = self.servers[si].uid;
        self.catalogs.retain(|(u, _), _| *u != uid);
        fn reset(n: &mut Node, out: &mut Vec<u64>) {
            if n.children_query().is_some() {
                n.children.clear();
                n.load = Load::NotLoaded;
                if n.expanded {
                    out.push(n.id);
                }
            } else {
                for c in &mut n.children {
                    reset(c, out);
                }
            }
        }
        let mut reload = Vec::new();
        if let Some(n) = self.servers[si].root.find_mut(node_id) {
            reset(n, &mut reload);
        }
        for id in reload {
            self.load_node(si, id);
        }
        if self.servers[si].root.id == node_id {
            self.server_request(si, DB_LIST.into(), Pending::DbList);
        }
    }

    pub fn poll_servers(&mut self, ctx: &egui::Context) {
        let mut new_tabs: Vec<(usize, Option<String>, String, String, bool)> = Vec::new();
        let mut connected: Vec<usize> = Vec::new();
        let mut failed: Vec<(usize, String)> = Vec::new();
        let mut toasts: Vec<String> = Vec::new();
        let mut states: Vec<usize> = Vec::new();
        let mut catalogs_done: Vec<(usize, String, crate::intellisense::Catalog)> = Vec::new();
        let mut reload: Vec<(usize, u64)> = Vec::new();
        for si in 0..self.servers.len() {
            loop {
                let Some(sess) = &self.servers[si].session else { break };
                let Ok(reply) = sess.rx.try_recv() else { break };
                let s = &mut self.servers[si];
                match reply {
                    Reply::Connected { version, .. } => {
                        s.status = SrvStatus::Connected;
                        s.version = version;
                        if s.reconnecting {
                            s.reconnecting = false;
                        } else {
                            connected.push(s.uid);
                        }
                    }
                    Reply::ConnectFailed(e) => {
                        s.status = SrvStatus::Failed(e.clone());
                        s.session = None;
                        s.reconnecting = false;
                        s.fail_pending("Could not reconnect");
                        failed.push((s.uid, e));
                        break;
                    }
                    Reply::Results { id, set } => s.collected.entry(id).or_default().0.push(set),
                    Reply::Message { id, text, error } => {
                        if error {
                            s.collected.entry(id).or_default().1.push(text);
                        }
                    }
                    Reply::Finished { id, .. } => {
                        let (sets, errs) = s.collected.remove(&id).unwrap_or_default();
                        let Some(p) = s.pending.remove(&id) else { continue };
                        match p {
                            Pending::Children(nid) => {
                                if let Some(n) = s.root.find_mut(nid) {
                                    if let Some(e) = errs.first() {
                                        n.load = Load::Failed(e.clone());
                                    } else {
                                        n.fill(&mut self.ids, &sets);
                                    }
                                }
                            }
                            Pending::DbList => {
                                s.databases = sets
                                    .first()
                                    .map(|r| r.rows.iter().filter_map(|row| row.first().cloned().flatten()).collect())
                                    .unwrap_or_default();
                            }
                            Pending::Script(job) => {
                                if let Some(e) = errs.first() {
                                    toasts.push(format!("Scripting failed: {e}"));
                                    continue;
                                }
                                let set = sets.first().cloned().unwrap_or_default();
                                let (db, text, title, run) = crate::scripts::build_script(&job, &set);
                                new_tabs.push((s.uid, Some(db), text, title, run));
                            }
                            Pending::DbOnline(name, online) => {
                                match errs.first() {
                                    Some(e) => toasts.push(format!("Could not bring {name} {}: {e}", if online { "online" } else { "offline" })),
                                    None => toasts.push(format!("{name} is now {}", if online { "online" } else { "offline" })),
                                }
                                states.push(s.uid);
                            }
                            Pending::Catalog(db) => {
                                let cat = crate::intellisense::Catalog::from_sets(&sets, s.databases.clone());
                                catalogs_done.push((s.uid, db, cat));
                            }
                            Pending::DbStates => {
                                if let Some(set) = sets.first() {
                                    let dbs_id = s.root.children[0].id;
                                    if let Some(n) = s.root.find_mut(dbs_id) {
                                        n.update_db_states(&mut self.ids, set);
                                    }
                                }
                            }
                            Pending::Action(label) => match errs.first() {
                                Some(e) => toasts.push(format!("{label} failed: {e}")),
                                None => toasts.push(format!("{label}: done")),
                            },
                            Pending::ActionRefresh(label, nid) => {
                                match errs.first() {
                                    Some(e) => toasts.push(format!("{label} failed: {e}")),
                                    None => toasts.push(format!("{label}: done")),
                                }
                                reload.push((s.uid, nid));
                            }
                        }
                    }
                    Reply::Lost(e) => {
                        s.status = SrvStatus::Failed(e);
                        s.session = None;
                        s.fail_pending("Connection lost");
                        let uid = s.uid;
                        self.catalog_pending.retain(|(u, _)| *u != uid);
                        break;
                    }
                }
            }
        }
        for t in toasts {
            self.toast(t);
        }
        for (uid, nid) in reload {
            if let Some(si) = self.server_idx(uid) {
                self.refresh_node(si, nid);
            }
        }
        for uid in states {
            self.refresh_db_states(uid);
        }
        for (uid, db, cat) in catalogs_done {
            self.catalog_pending.remove(&(uid, db.clone()));
            self.catalogs.insert((uid, db), Arc::new(cat));
        }
        for uid in connected {
            if let Some(si) = self.server_idx(uid) {
                self.server_request(si, DB_LIST.into(), Pending::DbList);
                let dbs_id = self.servers[si].root.children[0].id;
                if let Some(n) = self.servers[si].root.find_mut(dbs_id) {
                    n.expanded = true;
                }
                self.load_node(si, dbs_id);
                self.selected = Some((uid, self.servers[si].root.id));
            }
            if self.connect.as_ref().is_some_and(|d| d.waiting_for == Some(uid)) {
                let d = self.connect.take().unwrap();
                if d.remember {
                    self.remember(d.info.clone());
                }
                self.after_dialog_connect(&d);
                match d.target_tab {
                    Some(t) => self.bind_tab(ctx, t, uid, None),
                    None => {
                        if self.docs.is_empty() {
                            self.new_query(ctx, Some(uid), None, String::new(), None, false);
                        }
                    }
                }
            }
        }
        for (uid, e) in failed {
            if let Some(d) = &mut self.connect {
                if d.waiting_for == Some(uid) {
                    d.waiting_for = None;
                    d.error = Some(e);
                    self.servers.retain(|s| s.uid != uid);
                }
            }
        }
        for (suid, db, text, title, run) in new_tabs {
            self.new_query(ctx, Some(suid), db, text, Some(title), run);
        }
    }

    pub fn remember(&mut self, info: ConnInfo) {
        self.recents.retain(|r| !(r.server.eq_ignore_ascii_case(&info.server) && r.user == info.user && r.auth == info.auth));
        self.recents.insert(0, info);
        self.recents.truncate(12);
    }

    // ------------------------------------------------------------- documents

    pub fn new_query(&mut self, ctx: &egui::Context, server_uid: Option<usize>, db: Option<String>, text: String, title: Option<String>, run: bool) {
        self.query_counter += 1;
        let uid = self.uid();
        let title = title.unwrap_or_else(|| format!("SQLQuery{}.sql", self.query_counter));
        self.docs.push(Doc::Query(Box::new(Tab::new(uid, title, text))));
        self.active = self.docs.len() - 1;
        if let Some(suid) = server_uid {
            self.bind_tab(ctx, uid, suid, db);
            if run {
                if let Some(t) = self.tab_by_uid(uid) {
                    t.run_after_connect = true;
                }
            }
        }
    }

    /// Give a query window its own connection to a server.
    pub fn bind_tab(&mut self, ctx: &egui::Context, tab_uid: usize, server_uid: usize, db: Option<String>) {
        let Some(si) = self.server_idx(server_uid) else { return };
        let info = self.servers[si].info.clone();
        let Some(t) = self.tab_by_uid(tab_uid) else { return };
        let db = db.or_else(|| if t.database.is_empty() { None } else { Some(t.database.clone()) });
        t.session = Some(Session::start(info.clone(), db, APP_NAME, waker(ctx)));
        t.info = Some(info);
        t.server_uid = Some(server_uid);
        t.conn = TabConn::Connecting;
    }

    pub fn open_activity(&mut self, ctx: &egui::Context, server_uid: usize) {
        let Some(si) = self.server_idx(server_uid) else { return };
        let info = self.servers[si].info.clone();
        let uid = self.uid();
        self.docs.push(Doc::Activity(Box::new(Activity::new(uid, server_uid, info, ctx))));
        self.active = self.docs.len() - 1;
    }

    pub fn open_profiler(&mut self, ctx: &egui::Context, server_uid: usize) {
        let Some(si) = self.server_idx(server_uid) else { return };
        let info = self.servers[si].info.clone();
        let uid = self.uid();
        self.docs.push(Doc::Profiler(Box::new(Profiler::new(uid, server_uid, info, ctx))));
        self.active = self.docs.len() - 1;
    }

    /// Open a properties window, wizard or report in its own tab.
    pub fn open_task(&mut self, ctx: &egui::Context, server_uid: usize, db: Option<String>, page: Box<dyn crate::task::Page>) {
        let Some(si) = self.server_idx(server_uid) else { return };
        let info = self.servers[si].info.clone();
        let uid = self.uid();
        self.docs.push(Doc::Task(Box::new(crate::task::TaskDoc::new(uid, server_uid, info, db, page, ctx))));
        self.active = self.docs.len() - 1;
    }

    /// Do what a properties window, wizard or report asked for.
    pub fn task_out(&mut self, ctx: &egui::Context, uid: usize, server_uid: usize, out: Vec<crate::task::TaskOut>) {
        use crate::task::TaskOut;
        for o in out {
            match o {
                TaskOut::Script(db, text, title) => {
                    let s = self.server_idx(server_uid).map(|_| server_uid);
                    self.new_query(ctx, s, db, text, Some(title), false);
                }
                TaskOut::Toast(t) => self.toast(t),
                TaskOut::Copy(t) => ctx.copy_text(t),
                TaskOut::RefreshTree => {
                    if let Some(si) = self.server_idx(server_uid) {
                        let root = self.servers[si].root.id;
                        self.refresh_node(si, root);
                    }
                }
                TaskOut::Close => self.close_doc(uid, true),
                TaskOut::Open(page) => self.open_task(ctx, server_uid, None, page),
            }
        }
    }

    /// "Edit Top 200 Rows" on a table.
    pub fn open_editor(&mut self, ctx: &egui::Context, server_uid: usize, db: String, schema: String, name: String) {
        let Some(si) = self.server_idx(server_uid) else { return };
        let info = self.servers[si].info.clone();
        let uid = self.uid();
        self.docs.push(Doc::Edit(Box::new(crate::editor::TableEditor::new(uid, server_uid, info, db, schema, name, ctx))));
        self.active = self.docs.len() - 1;
    }

    pub fn current_server_uid(&self) -> Option<usize> {
        if let Some((suid, _)) = self.selected {
            if self.server_idx(suid).is_some() {
                return Some(suid);
            }
        }
        let doc_server = match self.docs.get(self.active) {
            Some(Doc::Query(t)) => t.server_uid,
            Some(Doc::Activity(a)) => Some(a.server_uid),
            Some(Doc::Profiler(p)) => Some(p.server_uid),
            Some(Doc::Edit(e)) => Some(e.server_uid),
            Some(Doc::Task(t)) => Some(t.server_uid),
            None => None,
        };
        if let Some(s) = doc_server.filter(|s| self.server_idx(*s).is_some()) {
            return Some(s);
        }
        self.servers.iter().find(|s| matches!(s.status, SrvStatus::Connected)).map(|s| s.uid)
    }

    pub fn selected_db(&mut self) -> Option<String> {
        let (suid, nid) = self.selected?;
        let si = self.server_idx(suid)?;
        let n = self.servers[si].root.find_mut(nid)?;
        if n.db.is_empty() { None } else { Some(n.db.clone()) }
    }

    pub fn new_query_here(&mut self, ctx: &egui::Context) {
        let s = self.current_server_uid();
        let db = self.selected_db().or_else(|| self.tab().map(|t| t.database.clone()).filter(|d| !d.is_empty()));
        self.new_query(ctx, s, db, String::new(), None, false);
    }

    // ------------------------------------------------------------- running queries

    pub fn execute(&mut self, ctx: &egui::Context, kind: RunKind) {
        let max_rows = self.settings.max_rows;
        let Some(t) = self.tab_mut() else { return };
        if t.running.is_some() {
            return;
        }
        let tab_uid = t.uid;
        match t.conn {
            TabConn::Ready => {}
            TabConn::Connecting => {
                t.run_after_connect = true;
                return;
            }
            _ => {
                let suid = t.server_uid;
                let suid = suid.filter(|s| self.servers.iter().any(|x| x.uid == *s));
                match suid {
                    Some(s) => {
                        self.bind_tab(ctx, tab_uid, s, None);
                        if let Some(t) = self.tab_mut() {
                            t.run_after_connect = true;
                        }
                    }
                    None => {
                        let info = self.recents.first().cloned().unwrap_or_default();
                        self.connect = Some(ConnectDialog::new(info, Some(tab_uid)));
                    }
                }
                return;
            }
        }
        self.next_req += 1;
        let id = self.next_req;
        let Some(t) = self.tab_mut() else { return };
        let script = match t.sel {
            Some((a, b)) if a != b => {
                let (a, b) = (a.min(b), a.max(b));
                let ba = char_to_byte(&t.text, a);
                let bb = char_to_byte(&t.text, b);
                t.text[ba..bb].to_string()
            }
            _ => t.text.clone(),
        };
        let mut sq_items = None;
        let mut batches = if t.sqlcmd {
            let base = t.path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
            let env = |n: &str| std::env::var(n).ok();
            let read = |p: &std::path::Path| std::fs::read(p).map(|b| decode_text(&b)).map_err(|e| e.to_string());
            match crate::sqlcmd::prepare(&script, base.as_deref(), &env, &read) {
                Err(e) => {
                    t.messages.clear();
                    t.results.clear();
                    t.messages.push(Msg { text: e, error: true });
                    t.view = ResultView::Messages;
                    t.show_results = true;
                    t.last_ok = Some(false);
                    return;
                }
                Ok(items) => {
                    let sql: Vec<String> = items.iter().filter_map(|i| if let crate::sqlcmd::Item::Sql(s) = i { Some(s.clone()) } else { None }).collect();
                    if kind == RunKind::Normal {
                        sq_items = Some(items);
                    }
                    sql
                }
            }
        } else {
            db::split_batches(&script)
        };
        if batches.is_empty() && sq_items.as_ref().is_none_or(|i| i.is_empty()) {
            return;
        }
        let (on, off) = match kind {
            RunKind::Parse => (Some("SET PARSEONLY ON"), Some("SET PARSEONLY OFF")),
            RunKind::EstimatedPlan => (Some("SET SHOWPLAN_XML ON"), Some("SET SHOWPLAN_XML OFF")),
            RunKind::Normal if t.include_actual_plan => (Some("SET STATISTICS XML ON"), Some("SET STATISTICS XML OFF")),
            RunKind::Normal => (None, None),
        };
        if let (Some(on), Some(off)) = (on, off) {
            batches.insert(0, on.to_string());
            batches.push(off.to_string());
        }
        t.results.clear();
        t.plans.clear();
        t.plan_errors.clear();
        t.messages.clear();
        t.cell_sel = None;
        t.view = if kind == RunKind::EstimatedPlan { ResultView::Plan } else { ResultView::Results };
        t.show_results = true;
        t.last_ok = None;
        t.running = Some((id, Instant::now(), kind));
        if let Some(items) = sq_items {
            t.sq_queue = items.into();
            t.sq_active = true;
            t.sq_ok = true;
            t.sq_exit_on_error = false;
            let uid = t.uid;
            self.sqlcmd_advance(ctx, uid);
            return;
        }
        if let Some(s) = &t.session {
            s.send(Cmd::Run { id, batches, max_rows });
        }
    }

    /// Run SQLCMD steps until one batch is sent to a server (or the script ends).
    pub fn sqlcmd_advance(&mut self, ctx: &egui::Context, tab_uid: usize) {
        use crate::sqlcmd::Item;
        let max_rows = self.settings.max_rows;
        loop {
            let id = self.req();
            let Some(t) = self.tab_by_uid(tab_uid) else { return };
            t.sq_advance = false;
            let Some(item) = t.sq_queue.pop_front() else {
                let ok = t.sq_ok;
                finish_run(t, ok);
                return;
            };
            match item {
                Item::Sql(b) => {
                    let sent = match t.alt.as_ref().or(t.session.as_ref()) {
                        Some(s) => s.send(Cmd::Run { id, batches: vec![b], max_rows }),
                        None => false,
                    };
                    if !sent {
                        t.messages.push(Msg { text: "Not connected.".into(), error: true });
                        t.sq_queue.clear();
                        finish_run(t, false);
                        return;
                    }
                    if let Some(r) = &mut t.running {
                        r.0 = id;
                    }
                    return;
                }
                Item::Connect { server, user, password, database } => {
                    let Some(mut info) = t.info.clone() else { continue };
                    let same_login = user.as_deref().is_none_or(|u| u == info.user);
                    info.server = server.clone();
                    if let Some(u) = user {
                        info.auth = db::AuthKind::SqlLogin;
                        info.user = u;
                    }
                    match password {
                        Some(p) => info.secret = p,
                        None if !same_login => info.secret = crate::keychain::get(&info).unwrap_or_default(),
                        None => {}
                    }
                    t.messages.push(Msg { text: format!("Connecting to {server}…"), error: false });
                    t.alt = Some(Session::start(info, database, APP_NAME, waker(ctx)));
                    t.alt_server = server;
                }
                Item::OnError(exit) => t.sq_exit_on_error = exit,
                Item::Shell(cmd) => {
                    let (out, ok) = crate::sqlcmd::shell(&cmd);
                    if !out.is_empty() {
                        t.messages.push(Msg { text: out, error: !ok });
                    }
                    if !ok {
                        t.sq_ok = false;
                        if t.sq_exit_on_error {
                            t.sq_queue.clear();
                        }
                    }
                }
                Item::Print(s) => t.messages.push(Msg { text: s, error: false }),
                Item::Quit => t.sq_queue.clear(),
            }
        }
    }

    pub fn cancel(&mut self) {
        if let Some(t) = self.tab_mut() {
            if t.running.is_some() {
                t.sq_queue.clear();
                for s in [&t.session, &t.alt].into_iter().flatten() {
                    s.send(Cmd::Cancel);
                }
            }
        }
    }

    pub fn change_db(&mut self, db: String) {
        self.next_req += 1;
        let id = self.next_req;
        let Some(t) = self.tab_mut() else { return };
        if t.database == db || t.running.is_some() {
            return;
        }
        t.quiet.insert(id);
        t.database = db.clone();
        if let Some(s) = &t.session {
            s.send(Cmd::Run { id, batches: vec![format!("USE {}", db::quote(&db))], max_rows: 1 });
        }
    }

    pub fn poll_docs(&mut self, ctx: &egui::Context) {
        let mut to_run = Vec::new();
        let mut task_outs = Vec::new();
        for (ti, d) in self.docs.iter_mut().enumerate() {
            match d {
                Doc::Query(t) => {
                    if poll_tab(t) {
                        to_run.push(ti);
                    }
                }
                Doc::Activity(a) => a.tick(ctx),
                Doc::Profiler(p) => p.tick(ctx),
                Doc::Edit(e) => e.tick(ctx),
                Doc::Task(t) => {
                    let out = t.tick(ctx);
                    if !out.is_empty() {
                        task_outs.push((t.uid, t.server_uid, out));
                    }
                }
            }
        }
        for (uid, suid, out) in task_outs {
            self.task_out(ctx, uid, suid, out);
        }
        let touched: Vec<usize> = self
            .docs
            .iter_mut()
            .filter_map(|d| match d {
                Doc::Query(t) => {
                    if std::mem::take(&mut t.db_ddl_done) {
                        t.server_uid
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect();
        for uid in touched {
            self.refresh_db_states(uid);
        }
        let stale: Vec<(usize, String)> = self
            .docs
            .iter_mut()
            .filter_map(|d| match d {
                Doc::Query(t) => {
                    if std::mem::take(&mut t.schema_changed) {
                        t.server_uid.map(|u| (u, t.database.clone()))
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect();
        for key in stale {
            self.catalogs.remove(&key);
        }
        self.ensure_catalog();
        let advance: Vec<usize> = self.docs.iter().filter_map(|d| d.query().filter(|t| t.sq_advance).map(|t| t.uid)).collect();
        for uid in advance {
            self.sqlcmd_advance(ctx, uid);
        }
        for ti in to_run {
            let prev = self.active;
            self.active = ti;
            self.execute(ctx, RunKind::Normal);
            self.active = prev;
        }
    }

    pub fn close_doc(&mut self, uid: usize, force: bool) {
        let Some(i) = self.docs.iter().position(|d| d.uid() == uid) else { return };
        if !force && self.docs[i].dirty() {
            self.confirm_close = Some(uid);
            return;
        }
        if let Doc::Profiler(p) = &mut self.docs[i] {
            p.shutdown();
        }
        self.docs.remove(i);
        if self.active >= self.docs.len() {
            self.active = self.docs.len().saturating_sub(1);
        }
    }

    pub fn save_tab(&mut self, uid: Option<usize>, save_as: bool) -> bool {
        let t = match uid {
            Some(u) => self.tab_by_uid(u),
            None => self.tab_mut(),
        };
        let Some(t) = t else { return false };
        let path = match (&t.path, save_as) {
            (Some(p), false) => Some(p.clone()),
            _ => rfd::FileDialog::new().add_filter("SQL script", &["sql"]).set_file_name(&t.title).save_file(),
        };
        let Some(path) = path else { return false };
        match std::fs::write(&path, &t.text) {
            Ok(()) => {
                t.saved_text = t.text.clone();
                t.title = path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                t.path = Some(path);
                true
            }
            Err(e) => {
                self.toast(format!("Could not save: {e}"));
                false
            }
        }
    }

    pub fn open_file(&mut self, ctx: &egui::Context) {
        let Some(path) = rfd::FileDialog::new().add_filter("SQL script", &["sql", "txt"]).pick_file() else { return };
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = decode_text(&bytes);
                let title = path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                let suid = self.current_server_uid();
                self.new_query(ctx, suid, None, text, Some(title), false);
                if let Some(t) = self.tab_mut() {
                    t.path = Some(path);
                }
            }
            Err(e) => self.toast(format!("Could not open: {e}")),
        }
    }
}

/// Read replies for one query window. Returns true if it should run now.
fn poll_tab(t: &mut Tab) -> bool {
    let mut run = false;
    let mut replies: Vec<(bool, Reply)> = Vec::new();
    if let Some(s) = &t.session {
        while let Ok(r) = s.rx.try_recv() {
            replies.push((false, r));
        }
    }
    if let Some(s) = &t.alt {
        while let Ok(r) = s.rx.try_recv() {
            replies.push((true, r));
        }
    }
    for (alt, reply) in replies {
        if alt {
            match reply {
                Reply::Connected { .. } => {
                    t.messages.push(Msg { text: format!("Connected to {}.", t.alt_server), error: false });
                    continue;
                }
                Reply::ConnectFailed(e) | Reply::Lost(e) => {
                    t.messages.push(Msg { text: format!("{}: {e}", t.alt_server), error: true });
                    t.alt = None;
                    t.sq_queue.clear();
                    if t.running.is_some() {
                        finish_run(t, false);
                    }
                    continue;
                }
                _ => {}
            }
        }
        match reply {
            Reply::Connected { database, login, spid, .. } => {
                t.conn = TabConn::Ready;
                t.database = database;
                t.login = login;
                t.spid = spid;
                if t.run_after_connect {
                    t.run_after_connect = false;
                    run = true;
                }
            }
            Reply::ConnectFailed(e) => {
                t.conn = TabConn::Failed(e.clone());
                t.session = None;
                t.run_after_connect = false;
                t.messages.push(Msg { text: format!("Could not connect: {e}"), error: true });
                t.view = ResultView::Messages;
                t.show_results = true;
            }
            Reply::Results { id, set } => {
                if t.running.map(|r| r.0) == Some(id) {
                    if set.is_plan() {
                        let xml = set.cell(0, 0).to_string();
                        match Plan::new(xml) {
                            Ok(p) => t.plans.push(p),
                            Err(e) => t.plan_errors.push(e),
                        }
                    } else {
                        t.results.push(set);
                    }
                }
            }
            Reply::Message { id, text, error } => {
                if t.quiet.contains(&id) {
                    if error {
                        t.messages.push(Msg { text, error });
                        t.show_results = true;
                        t.view = ResultView::Messages;
                    }
                } else {
                    t.messages.push(Msg { text, error });
                }
            }
            Reply::Finished { id, elapsed, database, ok } => {
                if !database.is_empty() && !alt {
                    t.database = database;
                }
                if t.quiet.remove(&id) {
                    continue;
                }
                if t.sq_active {
                    if t.running.map(|r| r.0) != Some(id) {
                        continue;
                    }
                    t.sq_ok &= ok;
                    if !ok && t.sq_exit_on_error {
                        t.sq_queue.clear();
                        t.messages.push(Msg { text: "Stopped: an error occurred and :on error exit is set.".into(), error: true });
                    }
                    if !t.sq_queue.is_empty() {
                        t.sq_advance = true;
                        continue;
                    }
                    let ok = t.sq_ok;
                    finish_run(t, ok);
                    continue;
                }
                let _ = elapsed;
                finish_run(t, ok);
            }
            Reply::Lost(e) => {
                t.conn = TabConn::Failed(e);
                t.session = None;
                t.running = None;
            }
        }
    }
    run
}

/// A run is over: record the outcome and the completion time.
fn finish_run(t: &mut Tab, ok: bool) {
    let elapsed = t.running.map(|r| r.1.elapsed()).unwrap_or_default();
    let kind = t.running.map(|r| r.2);
    t.running = None;
    t.sq_active = false;
    t.sq_advance = false;
    t.alt = None;
    t.db_ddl_done = touches_databases(&t.text);
    t.schema_changed = {
        let up = t.text.to_uppercase();
        ["CREATE ", "ALTER ", "DROP ", "SP_RENAME", "SELECT INTO", " INTO "].iter().any(|k| up.contains(k))
    };
    t.elapsed = Some(elapsed);
    t.last_ok = Some(ok);
    t.messages.push(Msg { text: String::new(), error: false });
    t.messages.push(Msg {
        text: {
            use chrono::Timelike;
            let now = chrono::Local::now();
            format!("Completion time: {}{}{}", now.format("%Y-%m-%dT%H:%M:%S"), db::frac7(now.nanosecond()), now.format("%:z"))
        },
        error: false,
    });
    if kind == Some(RunKind::EstimatedPlan) && !t.plans.is_empty() {
        t.view = ResultView::Plan;
    } else if t.results.is_empty() {
        t.view = ResultView::Messages;
    }
}

/// Does a script create, drop, rename or change the state of a database?
pub fn touches_databases(text: &str) -> bool {
    let up = text.to_uppercase();
    let words: Vec<&str> = up.split_whitespace().collect();
    words.windows(2).any(|w| matches!(w[0], "CREATE" | "DROP" | "ALTER" | "RESTORE") && w[1] == "DATABASE")
}

pub const DB_LIST: &str = "SELECT name FROM sys.databases WHERE state = 0 ORDER BY CASE WHEN database_id <= 4 THEN 0 ELSE 1 END, name";

/// SQL files saved on Windows are often UTF-16 with a byte-order mark.
pub fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u).replace("\r\n", "\n");
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let u: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u).replace("\r\n", "\n");
    }
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(b).replace("\r\n", "\n")
}

pub fn char_to_byte(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(s.len())
}

pub fn byte_to_char(s: &str, b: usize) -> usize {
    s[..b.min(s.len())].chars().count()
}
