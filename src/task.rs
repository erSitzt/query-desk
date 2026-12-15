//! A document tab with its own connection that hosts one "page": a properties
//! window, a wizard or a report. Pages ask for queries by tag and get the
//! results back; they can open scripts in a new query window.

use std::collections::{HashMap, VecDeque};

use eframe::egui::{self, RichText};

use crate::db::{Cmd, ConnInfo, Reply, ResultSet, Session};

/// What a page asks the app to do.
#[allow(dead_code)] // Toast/Close/Open are handled by the app for pages that need them.
pub enum TaskOut {
    /// Open text in a new query window (database, text, title).
    Script(Option<String>, String, String),
    Toast(String),
    Copy(String),
    /// Refresh this server's Object Explorer.
    RefreshTree,
    Close,
    /// Open another page in a new tab on the same server.
    Open(Box<dyn Page>),
}

/// Requests and outputs a page makes during one frame.
pub struct Cx {
    pub ready: bool,
    pub busy: bool,
    pub server: String,
    reqs: Vec<(String, Vec<String>, usize)>,
    pub out: Vec<TaskOut>,
}

impl Cx {
    pub fn new(ready: bool, busy: bool, server: &str) -> Cx {
        Cx { ready, busy, server: server.to_string(), reqs: Vec::new(), out: Vec::new() }
    }
    /// Run a script (split at GO) and hand the results back under `tag`.
    pub fn run(&mut self, tag: &str, sql: impl Into<String>) {
        let sql = sql.into();
        let mut b = crate::db::split_batches(&sql);
        if b.is_empty() {
            b.push(sql);
        }
        self.reqs.push((tag.to_string(), b, 100_000));
    }
    /// Run already-split batches, keeping up to `max_rows` rows per result.
    pub fn run_batches(&mut self, tag: &str, batches: Vec<String>, max_rows: usize) {
        self.reqs.push((tag.to_string(), batches, max_rows));
    }
    pub fn script(&mut self, db: Option<&str>, text: String, title: &str) {
        self.out.push(TaskOut::Script(db.map(str::to_string), text, title.to_string()));
    }
    #[allow(dead_code)]
    pub fn toast(&mut self, s: impl Into<String>) {
        self.out.push(TaskOut::Toast(s.into()));
    }
    /// The requests made so far (for tests).
    #[cfg(test)]
    pub fn take_reqs(&mut self) -> Vec<(String, Vec<String>, usize)> {
        std::mem::take(&mut self.reqs)
    }
}

/// Results of one request.
pub struct Done {
    pub tag: String,
    pub sets: Vec<ResultSet>,
    pub errors: Vec<String>,
    pub messages: Vec<String>,
}

impl Done {
    pub fn set(&self, i: usize) -> ResultSet {
        self.sets.get(i).cloned().unwrap_or_default()
    }
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

pub trait Page {
    fn title(&self) -> String;
    /// Called once when the connection is ready: ask for what the page needs.
    fn start(&mut self, cx: &mut Cx);
    fn done(&mut self, d: Done, cx: &mut Cx);
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx);
    /// Called every frame (for timers and progress).
    fn tick(&mut self, _cx: &mut Cx) {}
}

pub struct TaskDoc {
    pub uid: usize,
    pub server_uid: usize,
    pub info: ConnInfo,
    session: Option<Session>,
    ready: bool,
    started: bool,
    error: Option<String>,
    next_id: u64,
    inflight: HashMap<u64, Done>,
    order: VecDeque<u64>,
    pub page: Box<dyn Page>,
}

impl TaskDoc {
    pub fn new(uid: usize, server_uid: usize, info: ConnInfo, db: Option<String>, page: Box<dyn Page>, ctx: &egui::Context) -> Self {
        let c = ctx.clone();
        let session = Session::start(info.clone(), db, crate::app::APP_NAME, move || c.request_repaint());
        TaskDoc { uid, server_uid, info, session: Some(session), ready: false, started: false, error: None, next_id: 0, inflight: HashMap::new(), order: VecDeque::new(), page }
    }

    /// A tab that never connects (screenshots and tests).
    pub fn offline(uid: usize, page: Box<dyn Page>) -> Self {
        TaskDoc { uid, server_uid: 0, info: ConnInfo::default(), session: None, ready: true, started: true, error: None, next_id: 0, inflight: HashMap::new(), order: VecDeque::new(), page }
    }

    pub fn title(&self) -> String {
        self.page.title()
    }

    fn send(&mut self, reqs: Vec<(String, Vec<String>, usize)>) {
        for (tag, batches, max_rows) in reqs {
            self.next_id += 1;
            let id = self.next_id;
            let Some(s) = &self.session else { continue };
            if s.send(Cmd::Run { id, batches, max_rows }) {
                self.inflight.insert(id, Done { tag, sets: Vec::new(), errors: Vec::new(), messages: Vec::new() });
                self.order.push_back(id);
            }
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context) -> Vec<TaskOut> {
        let mut finished = Vec::new();
        if let Some(s) = &self.session {
            while let Ok(r) = s.rx.try_recv() {
                match r {
                    Reply::Connected { .. } => {
                        self.ready = true;
                        self.error = None;
                    }
                    Reply::ConnectFailed(e) | Reply::Lost(e) => {
                        self.error = Some(e);
                        self.ready = false;
                    }
                    Reply::Results { id, set } => {
                        if let Some(d) = self.inflight.get_mut(&id) {
                            d.sets.push(set);
                        }
                    }
                    Reply::Message { id, text, error } => {
                        if let Some(d) = self.inflight.get_mut(&id) {
                            if error {
                                d.errors.push(text);
                            } else {
                                d.messages.push(text);
                            }
                        }
                    }
                    Reply::Finished { id, .. } => finished.push(id),
                }
            }
        }
        if self.error.is_some() && !self.ready {
            self.session = None;
            // Whatever was waiting will not come back.
            for id in std::mem::take(&mut self.order) {
                if let Some(mut d) = self.inflight.remove(&id) {
                    d.errors.push(self.error.clone().unwrap_or_default());
                    let mut cx = Cx::new(false, false, &self.info.server);
                    self.page.done(d, &mut cx);
                }
            }
        }
        let mut cx = Cx::new(self.ready, !self.inflight.is_empty(), &self.info.server);
        if self.ready && !self.started {
            self.started = true;
            self.page.start(&mut cx);
        }
        for id in finished {
            if let Some(d) = self.inflight.remove(&id) {
                self.order.retain(|x| *x != id);
                self.page.done(d, &mut cx);
            }
        }
        self.page.tick(&mut cx);
        let Cx { reqs, out, .. } = cx;
        self.send(reqs);
        if !self.inflight.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        out
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<TaskOut> {
        if let Some(e) = &self.error {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::from_rgb(0xC0, 0x40, 0x40), format!("Not connected: {}", e.lines().next().unwrap_or("")));
            });
        } else if !self.ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(format!("Connecting to {}…", self.info.server)).weak());
            });
        }
        let mut cx = Cx::new(self.ready, !self.inflight.is_empty(), &self.info.server);
        self.page.ui(ui, &mut cx);
        let Cx { reqs, out, .. } = cx;
        self.send(reqs);
        out
    }
}

// ---------------------------------------------------------------- small UI helpers shared by pages

/// A left-hand list of pages, like the "Select a page" list in a properties window.
pub fn page_list(ui: &mut egui::Ui, pages: &[&str], current: &mut usize) {
    ui.vertical(|ui| {
        ui.set_width(170.0);
        ui.label(RichText::new("Select a page").weak().small());
        ui.add_space(2.0);
        for (i, p) in pages.iter().enumerate() {
            if ui.selectable_label(*current == i, *p).clicked() {
                *current = i;
            }
        }
    });
}

/// A two-column grid of read-only facts.
pub fn facts(ui: &mut egui::Ui, id: &str, rows: &[(String, String)]) {
    egui::Grid::new(id).striped(true).num_columns(2).min_col_width(160.0).show(ui, |ui| {
        for (k, v) in rows {
            ui.label(RichText::new(k).weak());
            ui.add(egui::Label::new(v).wrap());
            ui.end_row();
        }
    });
}

/// The usual bottom row: Script, OK/Apply, plus a status line.
pub struct Buttons {
    pub script: bool,
    pub apply: bool,
}

pub fn buttons(ui: &mut egui::Ui, enabled: bool, apply_label: &str, status: &str) -> Buttons {
    let mut b = Buttons { script: false, apply: false };
    ui.separator();
    ui.horizontal(|ui| {
        if ui.add_enabled(enabled, egui::Button::new("Script to New Query")).on_hover_text("Show the T-SQL without running it").clicked() {
            b.script = true;
        }
        let ok = egui::Button::new(RichText::new(apply_label).strong().color(egui::Color32::WHITE)).fill(crate::ui::ACCENT);
        if ui.add_enabled(enabled, ok).clicked() {
            b.apply = true;
        }
        if !status.is_empty() {
            let err = status.starts_with("Error") || status.contains("failed");
            let c = if err { egui::Color32::from_rgb(0xC0, 0x40, 0x40) } else { ui.visuals().weak_text_color() };
            ui.add(egui::Label::new(RichText::new(status).color(c)).wrap());
        }
    });
    b
}

/// A horizontal bar chart: label and value per row.
pub fn bar_chart(ui: &mut egui::Ui, rows: &[(String, f64)], unit: &str, color: egui::Color32) {
    let max = rows.iter().map(|r| r.1).fold(0.0f64, f64::max).max(1e-9);
    let label_w = 260.0;
    let width = (ui.available_width() - label_w - 110.0).max(80.0);
    for (label, v) in rows {
        ui.horizontal(|ui| {
            let short: String = label.chars().take(42).collect();
            let short = if label.chars().count() > 42 { format!("{short}…") } else { short };
            ui.add_sized([label_w, 18.0], egui::Label::new(RichText::new(short).small()).truncate()).on_hover_text(label);
            let (r, _) = ui.allocate_exact_size(egui::vec2(width, 14.0), egui::Sense::hover());
            ui.painter().rect_filled(r, 2.0, ui.visuals().faint_bg_color);
            let w = (v / max) as f32 * r.width();
            ui.painter().rect_filled(egui::Rect::from_min_size(r.min, egui::vec2(w.max(1.0), r.height())), 2.0, color);
            ui.label(RichText::new(format!("{} {unit}", fmt_num(*v))).small());
        });
    }
}

pub fn fmt_num(v: f64) -> String {
    if v.abs() >= 100.0 || v.fract() == 0.0 {
        let s = format!("{:.0}", v);
        // thousands separators
        let (neg, digits) = s.strip_prefix('-').map(|d| (true, d)).unwrap_or((false, s.as_str()));
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        if neg { format!("-{out}") } else { out }
    } else {
        format!("{v:.2}")
    }
}

/// A row as a name→value map (for reading one-row results).
pub fn row_map(set: &ResultSet, row: usize) -> HashMap<String, String> {
    set.columns.iter().enumerate().map(|(i, c)| (c.clone(), set.cell(row, i).to_string())).collect()
}

/// Run a page against a real server, answering its requests until it is idle.
#[cfg(test)]
pub mod live {
    use super::*;
    use std::time::Duration;

    pub struct Log {
        pub errors: Vec<(String, String)>,
        pub out: Vec<TaskOut>,
    }

    pub fn exec(s: &Session, id: u64, batches: Vec<String>, max_rows: usize) -> Done {
        assert!(s.send(Cmd::Run { id, batches, max_rows }));
        let mut d = Done { tag: String::new(), sets: Vec::new(), errors: Vec::new(), messages: Vec::new() };
        loop {
            match s.rx.recv_timeout(Duration::from_secs(120)).expect("reply") {
                Reply::Results { set, .. } => d.sets.push(set),
                Reply::Message { text, error: true, .. } => d.errors.push(text),
                Reply::Message { text, .. } => d.messages.push(text),
                Reply::Finished { id: done, .. } if done == id => return d,
                Reply::Lost(e) => panic!("connection lost: {e}"),
                _ => {}
            }
        }
    }

    pub fn drive(page: &mut dyn Page, s: &Session, server: &str, first: impl FnOnce(&mut dyn Page, &mut Cx)) -> Log {
        let mut cx = Cx::new(true, false, server);
        first(page, &mut cx);
        drive_cx(page, s, cx)
    }

    /// Continue from requests already made in `cx`.
    pub fn drive_cx(page: &mut dyn Page, s: &Session, mut cx: Cx) -> Log {
        let server = cx.server.clone();
        let server = server.as_str();
        let mut queue: std::collections::VecDeque<_> = cx.take_reqs().into();
        let mut log = Log { errors: Vec::new(), out: std::mem::take(&mut cx.out) };
        let mut id = 5000;
        while let Some((tag, batches, max)) = queue.pop_front() {
            id += 1;
            let mut d = exec(s, id, batches, max);
            d.tag = tag.clone();
            for e in &d.errors {
                log.errors.push((tag.clone(), e.clone()));
            }
            let mut cx = Cx::new(true, false, server);
            page.done(d, &mut cx);
            queue.extend(cx.take_reqs());
            log.out.extend(std::mem::take(&mut cx.out));
        }
        log
    }
}
