//! "Edit Top 200 Rows": an editable grid on one table. Each changed cell is saved
//! right away with an UPDATE that targets exactly that row.

use std::collections::HashMap;
use std::time::Duration;

use eframe::egui::{self, Align, Color32, FontId, Key, Layout, RichText};
use egui_extras::{Column, TableBuilder};

use crate::db::{lit, quote, Cmd, ConnInfo, Reply, ResultSet, Session};
use crate::explorer::{columns_query, parse_columns, ColumnInfo};
use crate::grid;

pub const EDIT_TOP: usize = 200;
const APP: &str = "Query Desk Editor";

#[derive(Clone, Debug)]
enum Op {
    Columns,
    Load,
    Update { row: usize, col: usize },
    Insert { values: Vec<Option<String>> },
    InsertPlain { values: Vec<Option<String>> },
    Delete { row: usize },
}

struct Row {
    /// Values as they are in the database (used to find the row).
    orig: Vec<Option<String>>,
    /// Values as shown, including an edit that is being saved.
    cur: Vec<Option<String>>,
    saving: bool,
    deleted: bool,
}

struct Editing {
    row: usize, // rows.len() means the new row
    col: usize,
    text: String,
    started: bool,
}

pub enum EditorAction {
    Copy(String),
}

pub struct TableEditor {
    pub uid: usize,
    pub server_uid: usize,
    pub db: String,
    pub schema: String,
    pub name: String,
    session: Option<Session>,
    ready: bool,
    cols: Vec<ColumnInfo>,
    rows: Vec<Row>,
    widths: Vec<f32>,
    new_row: Vec<Option<String>>,
    editing: Option<Editing>,
    sel_row: Option<usize>,
    confirm_delete: Option<usize>,
    inflight: HashMap<u64, Op>,
    collected: HashMap<u64, (Vec<ResultSet>, Vec<String>)>,
    next_id: u64,
    status: Option<(String, bool)>,
    loading: bool,
    /// Every statement sent, newest last (kept short; used by tests and the SQL log).
    pub sent: Vec<String>,
    /// Where each cell was drawn last frame (row, column).
    pub cell_rects: HashMap<(usize, usize), egui::Rect>,
}

/// Columns that can't be written to.
fn read_only_reason(c: &ColumnInfo) -> Option<&'static str> {
    let t = c.ty.to_lowercase();
    if c.identity.is_some() {
        Some("an identity column (the server fills it in)")
    } else if c.computed.is_some() {
        Some("a computed column")
    } else if t == "timestamp" || t == "rowversion" {
        Some("a row version column")
    } else if matches!(t.as_str(), "image" | "geography" | "geometry" | "hierarchyid" | "sql_variant") {
        Some("of a type that can't be edited as text")
    } else {
        None
    }
}

/// Can this column be used to find a row (compared with = )?
fn comparable(c: &ColumnInfo, v: &Option<String>) -> bool {
    let t = c.ty.to_lowercase();
    if matches!(t.as_str(), "text" | "ntext" | "image" | "xml" | "geography" | "geometry" | "hierarchyid" | "sql_variant") {
        return false;
    }
    // Long binary values are shortened for display, so they can't be matched.
    !(matches!(t.as_str(), "binary" | "varbinary") && v.as_ref().is_some_and(|s| s.len() > 8000))
}

/// The SQL for a value typed into a cell.
pub fn sql_value(c: &ColumnInfo, v: &Option<String>) -> Result<String, String> {
    let Some(s) = v else { return Ok("NULL".into()) };
    let t = c.ty.to_lowercase();
    match t.as_str() {
        "binary" | "varbinary" => {
            let hex = s.trim();
            let ok = hex.len() >= 2 && hex[..2].eq_ignore_ascii_case("0x") && hex[2..].chars().all(|ch| ch.is_ascii_hexdigit());
            if ok { Ok(hex.to_string()) } else { Err(format!("{} needs a hex value like 0x0A1B.", c.name)) }
        }
        "bit" => match s.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "ja" => Ok("1".into()),
            "0" | "false" | "no" | "nein" => Ok("0".into()),
            _ => Err(format!("{} takes 1 or 0 (true/false).", c.name)),
        },
        // Read dates the same way whatever the login's language is.
        "datetime" | "smalldatetime" => Ok(format!("CONVERT({t}, {}, 121)", lit(s.trim()))),
        _ => Ok(lit(s)),
    }
}

impl TableEditor {
    pub fn new(uid: usize, server_uid: usize, info: ConnInfo, db: String, schema: String, name: String, ctx: &egui::Context) -> Self {
        let c = ctx.clone();
        let session = Session::start(info, Some(db.clone()), APP, move || c.request_repaint());
        TableEditor {
            uid,
            server_uid,
            db,
            schema,
            name,
            session: Some(session),
            ready: false,
            cols: Vec::new(),
            rows: Vec::new(),
            widths: Vec::new(),
            new_row: Vec::new(),
            editing: None,
            sel_row: None,
            confirm_delete: None,
            inflight: HashMap::new(),
            collected: HashMap::new(),
            next_id: 1,
            status: None,
            loading: true,
            sent: Vec::new(),
            cell_rects: HashMap::new(),
        }
    }

    pub fn title(&self) -> String {
        format!("Edit {}.{}", self.schema, self.name)
    }

    fn table(&self) -> String {
        format!("{}.{}.{}", quote(&self.db), quote(&self.schema), quote(&self.name))
    }

    fn send(&mut self, op: Op, sql: String) {
        self.sent.push(sql.clone());
        if self.sent.len() > 50 {
            self.sent.remove(0);
        }
        self.next_id += 1;
        let id = self.next_id;
        if let Some(s) = &self.session {
            if s.send(Cmd::Run { id, batches: vec![sql], max_rows: EDIT_TOP.max(1000) }) {
                self.inflight.insert(id, op);
            }
        }
    }

    fn reload(&mut self) {
        self.loading = true;
        self.editing = None;
        self.sel_row = None;
        let q = columns_query(&self.db, &format!("{}.{}.{}", quote(&self.db), quote(&self.schema), quote(&self.name)));
        self.send(Op::Columns, q);
    }

    fn has_key(&self) -> bool {
        self.cols.iter().any(|c| c.pk)
    }

    /// WHERE clause (and TOP for tables without a key) that finds one row by its original values.
    fn row_filter(&self, orig: &[Option<String>]) -> Result<(String, String), String> {
        let key = self.has_key();
        let mut parts = Vec::new();
        for (c, v) in self.cols.iter().zip(orig) {
            if (key && !c.pk) || (!key && !comparable(c, v)) {
                continue;
            }
            parts.push(match v {
                None => format!("{} IS NULL", quote(&c.name)),
                Some(_) => format!("{} = {}", quote(&c.name), sql_value(c, v)?),
            });
        }
        if parts.is_empty() {
            return Err("This row can't be identified (no key and no comparable columns).".into());
        }
        let top = if key { "" } else { "TOP (1) " };
        Ok((top.to_string(), parts.join(" AND ")))
    }

    fn save_cell(&mut self, row: usize, col: usize, value: Option<String>) {
        let Some(c) = self.cols.get(col) else { return };
        let v = match sql_value(c, &value) {
            Ok(v) => v,
            Err(e) => {
                self.status = Some((e, true));
                return;
            }
        };
        let (top, filter) = match self.row_filter(&self.rows[row].orig) {
            Ok(f) => f,
            Err(e) => {
                self.status = Some((e, true));
                return;
            }
        };
        let sql = format!(
            "SET NOCOUNT ON; UPDATE {top}{} SET {} = {v} WHERE {filter}; SELECT CAST(@@ROWCOUNT AS int) AS n;",
            self.table(),
            quote(&c.name)
        );
        let r = &mut self.rows[row];
        r.cur[col] = value;
        r.saving = true;
        self.send(Op::Update { row, col }, sql);
    }

    fn save_new_row(&mut self) {
        let mut names = Vec::new();
        let mut vals = Vec::new();
        for (c, v) in self.cols.iter().zip(&self.new_row) {
            if v.is_none() || read_only_reason(c).is_some() {
                continue; // left empty: the column's default (or NULL) applies
            }
            match sql_value(c, v) {
                Ok(s) => {
                    names.push(quote(&c.name));
                    vals.push(s);
                }
                Err(e) => {
                    self.status = Some((e, true));
                    return;
                }
            }
        }
        let values = self.new_row.clone();
        let out_cols = self.cols.iter().map(|c| format!("inserted.{}", quote(&c.name))).collect::<Vec<_>>().join(", ");
        let sql = if names.is_empty() {
            format!("INSERT INTO {} OUTPUT {out_cols} DEFAULT VALUES;", self.table())
        } else {
            format!("INSERT INTO {} ({}) OUTPUT {out_cols} VALUES ({});", self.table(), names.join(", "), vals.join(", "))
        };
        self.status = Some(("Saving new row…".into(), false));
        self.send(Op::Insert { values }, sql);
    }

    /// Insert without OUTPUT (needed for tables with triggers).
    fn save_new_row_plain(&mut self, values: Vec<Option<String>>) {
        let mut names = Vec::new();
        let mut vals = Vec::new();
        for (c, v) in self.cols.iter().zip(&values) {
            if v.is_none() || read_only_reason(c).is_some() {
                continue;
            }
            if let Ok(s) = sql_value(c, v) {
                names.push(quote(&c.name));
                vals.push(s);
            }
        }
        let sql = if names.is_empty() {
            format!("INSERT INTO {} DEFAULT VALUES;", self.table())
        } else {
            format!("INSERT INTO {} ({}) VALUES ({});", self.table(), names.join(", "), vals.join(", "))
        };
        self.send(Op::InsertPlain { values }, sql);
    }

    fn delete_row(&mut self, row: usize) {
        let (top, filter) = match self.row_filter(&self.rows[row].orig) {
            Ok(f) => f,
            Err(e) => {
                self.status = Some((e, true));
                return;
            }
        };
        let sql = format!("SET NOCOUNT ON; DELETE {top}FROM {} WHERE {filter}; SELECT CAST(@@ROWCOUNT AS int) AS n;", self.table());
        self.rows[row].saving = true;
        self.send(Op::Delete { row }, sql);
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        let mut done: Vec<(Op, Vec<ResultSet>, Vec<String>)> = Vec::new();
        let mut connected = false;
        if let Some(s) = &self.session {
            while let Ok(r) = s.rx.try_recv() {
                match r {
                    Reply::Connected { .. } => {
                        self.ready = true;
                        connected = true;
                    }
                    Reply::ConnectFailed(e) | Reply::Lost(e) => {
                        self.status = Some((e, true));
                        self.ready = false;
                        self.loading = false;
                    }
                    Reply::Results { id, set } => self.collected.entry(id).or_default().0.push(set),
                    Reply::Message { id, text, error: true } => self.collected.entry(id).or_default().1.push(text),
                    Reply::Message { .. } => {}
                    Reply::Finished { id, .. } => {
                        let (sets, errs) = self.collected.remove(&id).unwrap_or_default();
                        if let Some(op) = self.inflight.remove(&id) {
                            done.push((op, sets, errs));
                        }
                    }
                }
            }
        }
        if !self.ready && self.status.as_ref().is_some_and(|s| s.1) {
            self.session = None;
        }
        if connected {
            self.reload();
        }
        for (op, sets, errs) in done {
            self.finish(op, sets, errs);
        }
        if !self.inflight.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn finish(&mut self, op: Op, sets: Vec<ResultSet>, errs: Vec<String>) {
        let err = errs.first().cloned();
        let count = sets.last().and_then(|s| s.rows.first()).and_then(|r| r.first().cloned().flatten()).and_then(|n| n.parse::<i64>().ok());
        match op {
            Op::Columns => match err {
                Some(e) => {
                    self.loading = false;
                    self.status = Some((format!("Could not read the table's columns: {e}"), true));
                }
                None => {
                    self.cols = sets.first().map(parse_columns).unwrap_or_default();
                    if self.cols.is_empty() {
                        self.loading = false;
                        self.status = Some(("The table was not found or has no columns you can see.".into(), true));
                        return;
                    }
                    let list = self.cols.iter().map(|c| quote(&c.name)).collect::<Vec<_>>().join(", ");
                    let order = {
                        let mut pk: Vec<&ColumnInfo> = self.cols.iter().filter(|c| c.pk).collect();
                        pk.sort_by_key(|c| c.pk_ordinal.unwrap_or(0));
                        if pk.is_empty() { String::new() } else { format!(" ORDER BY {}", pk.iter().map(|c| quote(&c.name)).collect::<Vec<_>>().join(", ")) }
                    };
                    let sql = format!("SELECT TOP ({EDIT_TOP}) {list} FROM {}{order}", self.table());
                    self.send(Op::Load, sql);
                }
            },
            Op::Load => {
                self.loading = false;
                match err {
                    Some(e) => self.status = Some((format!("Could not read the rows: {e}"), true)),
                    None => {
                        let set = sets.into_iter().next().unwrap_or_default();
                        self.widths = grid::column_widths(&set).into_iter().map(|w| w.max(90.0)).collect();
                        self.rows = set.rows.into_iter().map(|r| Row { orig: r.clone(), cur: r, saving: false, deleted: false }).collect();
                        self.new_row = vec![None; self.cols.len()];
                        let n = self.rows.len();
                        self.status = Some((format!("{n} row{} loaded.", if n == 1 { "" } else { "s" }), false));
                    }
                }
            }
            Op::Update { row, col } => {
                let Some(r) = self.rows.get_mut(row) else { return };
                r.saving = false;
                match (err, count) {
                    (Some(e), _) => {
                        r.cur[col] = r.orig[col].clone();
                        self.status = Some((format!("Not saved: {e}"), true));
                    }
                    (None, Some(0)) => {
                        r.cur[col] = r.orig[col].clone();
                        self.status = Some(("Not saved: the row was not found. Someone may have changed or deleted it — press Refresh.".into(), true));
                    }
                    (None, n) => {
                        r.orig[col] = r.cur[col].clone();
                        let name = self.cols.get(col).map(|c| c.name.clone()).unwrap_or_default();
                        let more = match n {
                            Some(n) if n > 1 => format!(" ({n} identical rows were updated)"),
                            _ => String::new(),
                        };
                        self.status = Some((format!("Saved {name}.{more}"), false));
                    }
                }
            }
            Op::Insert { values } => match err {
                Some(e) if e.to_lowercase().contains("trigger") => self.save_new_row_plain(values),
                Some(e) => self.status = Some((format!("New row not saved: {e}"), true)),
                None => {
                    let row = sets.first().and_then(|s| s.rows.first().cloned()).unwrap_or(values);
                    self.rows.push(Row { orig: row.clone(), cur: row, saving: false, deleted: false });
                    self.new_row = vec![None; self.cols.len()];
                    self.status = Some(("New row saved.".into(), false));
                }
            },
            Op::InsertPlain { values } => match err {
                Some(e) => self.status = Some((format!("New row not saved: {e}"), true)),
                None => {
                    self.rows.push(Row { orig: values.clone(), cur: values, saving: false, deleted: false });
                    self.new_row = vec![None; self.cols.len()];
                    self.status = Some(("New row saved. Press Refresh to see values the server filled in.".into(), false));
                }
            },
            Op::Delete { row } => {
                let Some(r) = self.rows.get_mut(row) else { return };
                r.saving = false;
                match (err, count) {
                    (Some(e), _) => self.status = Some((format!("Not deleted: {e}"), true)),
                    (None, Some(0)) => self.status = Some(("Not deleted: the row was not found — press Refresh.".into(), true)),
                    (None, _) => {
                        r.deleted = true;
                        self.sel_row = None;
                        self.status = Some(("Row deleted.".into(), false));
                    }
                }
            }
        }
    }

    /// Fill the grid without a server (sample screens and tests).
    pub fn load_offline(&mut self, cols: &ResultSet, rows: ResultSet) {
        self.session = None;
        self.ready = true;
        self.finish(Op::Columns, vec![cols.clone()], Vec::new());
        self.finish(Op::Load, vec![rows], Vec::new());
    }

    /// For the sample screen: a half-typed new row (shows the Save new row bar).
    pub fn demo_new_row(&mut self) {
        if let Some(v) = self.new_row.get_mut(1) {
            *v = Some("Fresh Foods".into());
        }
    }

    /// For the sample screen: show a cell being edited.
    pub fn demo_edit(&mut self, row: usize, col: usize, text: &str) {
        self.start_edit(row, col);
        if let Some(ed) = &mut self.editing {
            ed.text = text.into();
        }
    }

    fn start_edit(&mut self, row: usize, col: usize) {
        let Some(c) = self.cols.get(col) else { return };
        if let Some(why) = read_only_reason(c) {
            if row < self.rows.len() {
                self.status = Some((format!("{} can't be edited: it is {why}.", c.name), true));
                return;
            }
        }
        if row < self.rows.len() && (self.rows[row].saving || self.rows[row].deleted) {
            return;
        }
        let v = if row < self.rows.len() { self.rows[row].cur[col].clone() } else { self.new_row.get(col).cloned().flatten() };
        let text = match v {
            Some(s) => s,
            None if row < self.rows.len() => "NULL".into(),
            None => String::new(),
        };
        self.editing = Some(Editing { row, col, text, started: false });
    }

    /// Apply the edit; returns true if it changed anything.
    fn commit_edit(&mut self) {
        let Some(ed) = self.editing.take() else { return };
        let is_new = ed.row >= self.rows.len();
        let value = if ed.text == "NULL" || (is_new && ed.text.is_empty()) { None } else { Some(ed.text) };
        if is_new {
            if let Some(slot) = self.new_row.get_mut(ed.col) {
                *slot = value;
            }
            return;
        }
        if self.rows[ed.row].cur[ed.col] != value {
            self.save_cell(ed.row, ed.col, value);
        }
    }

    fn next_editable(&self, col: usize, is_new: bool) -> Option<usize> {
        (col + 1..self.cols.len()).find(|&c| is_new || read_only_reason(&self.cols[c]).is_none())
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<EditorAction> {
        let mut action = None;
        let busy = !self.inflight.is_empty();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}.{}", self.schema, self.name)).strong().size(15.0));
            ui.label(RichText::new(format!("in {} — top {EDIT_TOP} rows", self.db)).weak());
            ui.separator();
            if ui.add_enabled(self.ready && !busy, egui::Button::new("⟳ Refresh")).on_hover_text("Reload the rows from the server").clicked() {
                self.reload();
            }
            let can_delete = self.sel_row.is_some_and(|r| r < self.rows.len() && !self.rows[r].deleted);
            if ui.add_enabled(can_delete && !busy, egui::Button::new("Delete row…")).clicked() {
                self.confirm_delete = self.sel_row;
            }
            if self.loading || busy {
                ui.add(egui::Spinner::new().size(14.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(crate::ui::keys("Double-click a cell to edit · Enter saves · Esc cancels · type NULL (or ⌘0) for NULL")).weak().size(11.5));
            });
        });
        if let Some((msg, err)) = &self.status {
            let color = if *err { Color32::from_rgb(0xD0, 0x3A, 0x3A) } else { Color32::from_rgb(0x2E, 0x8B, 0x3E) };
            ui.label(RichText::new(msg).color(color));
        }
        if !self.cols.is_empty() && !self.has_key() {
            ui.label(RichText::new("This table has no primary key: rows are found by all their values, and only one matching row is changed at a time.").weak().size(11.5));
        }
        ui.separator();

        if self.cols.is_empty() {
            if self.loading {
                ui.label(RichText::new("Loading…").weak());
            }
            return None;
        }

        // Keys for the cell being edited (read before the text field takes them).
        let (enter, esc, set_null) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.modifiers.command && i.key_pressed(Key::Num0)));
        // Take Tab while a cell is open, so it moves to the next cell instead of moving keyboard focus away.
        let tab = self.editing.is_some() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab));
        if let Some(ed) = &mut self.editing {
            if set_null {
                ed.text = "NULL".into();
            }
        }
        if self.editing.is_some() {
            if esc {
                self.editing = None;
            } else if enter {
                self.commit_edit();
            } else if tab {
                let (row, col) = self.editing.as_ref().map(|e| (e.row, e.col)).unwrap_or_default();
                let is_new = row >= self.rows.len();
                self.commit_edit();
                if let Some(next) = self.next_editable(col, is_new) {
                    self.start_edit(row, next);
                }
            }
        }

        let font = FontId::monospace(12.5);
        let weak = ui.visuals().weak_text_color();
        let sel_bg = ui.visuals().selection.bg_fill;
        let saving_color = Color32::from_rgb(0xB8, 0x86, 0x0B);
        let visible: Vec<usize> = (0..self.rows.len()).filter(|&r| !self.rows[r].deleted).collect();
        let n_body = visible.len() + 1; // plus the row for new data
        let mut start: Option<(usize, usize)> = None;
        let mut select: Option<usize> = None;
        let mut lost_focus = false;
        let mut copy: Option<String> = None;
        let mut to_null: Option<(usize, usize)> = None;
        let mut rects: Vec<((usize, usize), egui::Rect)> = Vec::new();
        let new_index = self.rows.len();
        // The bar for a new row sits above the grid, so it can never be pushed out of the window.
        if self.new_row.iter().any(|v| v.is_some()) {
            ui.horizontal(|ui| {
                ui.label(RichText::new("New row (*):").strong());
                let save = egui::Button::new(RichText::new("Save new row").color(Color32::WHITE).strong()).fill(crate::ui::ACCENT);
                if ui.add_enabled(!busy, save).clicked() {
                    self.commit_edit();
                    self.save_new_row();
                }
                if ui.button("Discard").clicked() {
                    self.new_row = vec![None; self.cols.len()];
                    self.editing = None;
                }
                ui.label(RichText::new("Columns left empty get their default value.").weak());
            });
            ui.add_space(2.0);
        }

        // Leave room for the column header and the horizontal scroll bar.
        let avail_h = ui.available_height() - 34.0 - 22.0;
        egui::ScrollArea::horizontal().id_salt(("edit_h", self.uid)).auto_shrink([false, true]).show(ui, |ui| {
            let mut tb = TableBuilder::new(ui)
                .id_salt(("edit", self.uid))
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(Layout::left_to_right(Align::Center))
                .min_scrolled_height(0.0)
                .max_scroll_height(avail_h.max(80.0))
                .auto_shrink([false, false])
                .column(Column::exact(44.0));
            for i in 0..self.cols.len() {
                tb = tb.column(Column::initial(self.widths.get(i).copied().unwrap_or(120.0)).at_least(40.0).clip(true));
            }
            tb.header(34.0, |mut h| {
                h.col(|_| {});
                for c in &self.cols {
                    h.col(|ui| {
                        ui.vertical(|ui| {
                            let key = if c.pk { "🔑 " } else { "" };
                            ui.label(RichText::new(format!("{key}{}", c.name)).strong());
                            let ro = if read_only_reason(c).is_some() { ", read-only" } else { "" };
                            ui.label(RichText::new(format!("{}{}{ro}", c.type_text(), if c.nullable { ", null" } else { "" })).weak().size(10.5));
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, n_body, |mut row| {
                    let vi = row.index();
                    let ri = visible.get(vi).copied().unwrap_or(new_index);
                    let is_new = ri == new_index;
                    let selected = self.sel_row == Some(ri);
                    row.col(|ui| {
                        if selected {
                            ui.painter().rect_filled(ui.max_rect(), 0.0, sel_bg);
                        }
                        let label = if is_new { "*".to_string() } else { (vi + 1).to_string() };
                        let r = ui.add(egui::Label::new(RichText::new(label).font(font.clone()).color(weak)).sense(egui::Sense::click()).selectable(false));
                        if r.clicked() && !is_new {
                            select = Some(ri);
                        }
                    });
                    for ci in 0..self.cols.len() {
                        let editing_here = self.editing.as_ref().is_some_and(|e| e.row == ri && e.col == ci);
                        let (rect, resp) = row.col(|ui| {
                            if selected {
                                ui.painter().rect_filled(ui.max_rect(), 0.0, sel_bg.gamma_multiply(0.5));
                            }
                            if editing_here {
                                if let Some(ed) = &mut self.editing {
                                    let te = egui::TextEdit::singleline(&mut ed.text).font(font.clone()).desired_width(f32::INFINITY).lock_focus(true);
                                    let r = ui.add(te);
                                    if !ed.started {
                                        r.request_focus();
                                        ed.started = true;
                                    } else if r.lost_focus() {
                                        lost_focus = true;
                                    }
                                }
                                return;
                            }
                            let (val, saving) = if is_new {
                                (self.new_row.get(ci).cloned().flatten(), false)
                            } else {
                                (self.rows[ri].cur[ci].clone(), self.rows[ri].saving)
                            };
                            match val {
                                Some(s) => {
                                    let one: String = s.chars().take(500).map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
                                    let mut rt = RichText::new(one).font(font.clone());
                                    if saving {
                                        rt = rt.color(saving_color);
                                    }
                                    ui.add(egui::Label::new(rt).truncate().selectable(false));
                                }
                                None if is_new => {}
                                None => {
                                    ui.add(egui::Label::new(RichText::new("NULL").font(font.clone()).italics().color(weak)).selectable(false));
                                }
                            }
                        });
                        rects.push(((ri, ci), rect));
                        if resp.double_clicked() {
                            start = Some((ri, ci));
                        } else if resp.clicked() && !editing_here {
                            select = if is_new { None } else { Some(ri) };
                            if self.editing.is_some() {
                                lost_focus = true;
                            }
                        }
                        if !is_new {
                            let text = self.rows[ri].cur[ci].clone();
                            resp.context_menu(|ui| {
                                if ui.button("Edit cell").clicked() {
                                    start = Some((ri, ci));
                                    ui.close();
                                }
                                if ui.button("Copy").clicked() {
                                    copy = Some(text.clone().unwrap_or_else(|| "NULL".into()));
                                    ui.close();
                                }
                                if ui.button("Set to NULL").clicked() {
                                    to_null = Some((ri, ci));
                                    ui.close();
                                }
                            });
                        }
                    }
                });
            });
        });

        self.cell_rects = rects.into_iter().collect();
        if lost_focus && self.editing.as_ref().is_some_and(|e| e.started) && !enter && !tab && !esc {
            self.commit_edit();
        }
        if let Some(r) = select {
            self.sel_row = Some(r);
        }
        if let Some((r, c)) = start {
            self.commit_edit();
            self.sel_row = if r < self.rows.len() { Some(r) } else { None };
            self.start_edit(r, c);
        }
        if let Some(c) = copy {
            action = Some(EditorAction::Copy(c));
        }
        if let Some((r, c)) = to_null {
            match self.cols.get(c).and_then(read_only_reason) {
                Some(why) => self.status = Some((format!("{} can't be edited: it is {why}.", self.cols[c].name), true)),
                None if self.rows[r].cur[c].is_some() => self.save_cell(r, c, None),
                None => {}
            }
        }
        // Delete key removes the selected row (after asking).
        if self.editing.is_none() && self.confirm_delete.is_none() && self.sel_row.is_some() && ui.input(|i| i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace)) && !ui.ctx().egui_wants_keyboard_input() {
            self.confirm_delete = self.sel_row;
        }

        if let Some(r) = self.confirm_delete {
            let mut choice = None;
            egui::Modal::new(egui::Id::unique(("edit_delete", self.uid))).show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                ui.heading("Delete row?");
                ui.label(format!("This deletes the row from {}.{} on the server. It can't be undone.", self.schema, self.name));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Delete").color(Color32::from_rgb(0xC0, 0x30, 0x30))).clicked() {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
            match choice {
                Some(true) => {
                    self.confirm_delete = None;
                    if r < self.rows.len() {
                        self.delete_row(r);
                    }
                }
                Some(false) => self.confirm_delete = None,
                None => {}
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, ty: &str, pk: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            max_length: 0,
            precision: 0,
            scale: 0,
            nullable: true,
            identity: None,
            default: None,
            pk_name: None,
            pk_type: String::new(),
            pk_ordinal: if pk { Some(1) } else { None },
            computed: None,
            pk,
        }
    }

    #[test]
    fn values_become_safe_sql() {
        assert_eq!(sql_value(&col("a", "nvarchar", false), &Some("O'Brien".into())).unwrap(), "N'O''Brien'");
        assert_eq!(sql_value(&col("a", "int", false), &None).unwrap(), "NULL");
        assert_eq!(sql_value(&col("a", "bit", false), &Some("true".into())).unwrap(), "1");
        assert!(sql_value(&col("a", "varbinary", false), &Some("abc".into())).is_err());
        assert_eq!(sql_value(&col("a", "varbinary", false), &Some("0x0A1b".into())).unwrap(), "0x0A1b");
        assert_eq!(sql_value(&col("a", "datetime", false), &Some("2026-01-02 03:04:05.000".into())).unwrap(), "CONVERT(datetime, N'2026-01-02 03:04:05.000', 121)");
    }

    #[test]
    fn rows_are_found_by_key_or_all_values() {
        let ctx = egui::Context::default();
        let mut e = TableEditor::new(1, 1, ConnInfo::default(), "Sales".into(), "dbo".into(), "T".into(), &ctx);
        e.session = None;
        e.cols = vec![col("Id", "int", true), col("Name", "nvarchar", false)];
        let (top, f) = e.row_filter(&[Some("7".into()), Some("x".into())]).unwrap();
        assert_eq!((top.as_str(), f.as_str()), ("", "[Id] = N'7'"));
        e.cols = vec![col("Id", "int", false), col("Notes", "ntext", false), col("Name", "nvarchar", false)];
        let (top, f) = e.row_filter(&[Some("7".into()), Some("long".into()), None]).unwrap();
        assert_eq!(top, "TOP (1) ");
        assert_eq!(f, "[Id] = N'7' AND [Name] IS NULL");
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::db::live_tests::{connect, live_info, run};

    fn wait(e: &mut TableEditor, ctx: &egui::Context, what: &str) {
        let start = std::time::Instant::now();
        loop {
            e.tick(ctx);
            if !e.loading && e.inflight.is_empty() && e.ready {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "timed out: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn status(e: &TableEditor) -> String {
        e.status.as_ref().map(|s| format!("{}{}", if s.1 { "ERROR " } else { "" }, s.0)).unwrap_or_default()
    }

    #[test]
    #[ignore]
    fn live_edit_rows() {
        let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
        let db = std::env::var("QD_LIVE_DB").unwrap_or_else(|_| "master".into());
        let s = connect(&info, Some(db.clone()));
        let setup = "IF OBJECT_ID(N'querydesk.EditTest') IS NOT NULL DROP TABLE querydesk.EditTest; \
            IF OBJECT_ID(N'querydesk.EditNoKey') IS NOT NULL DROP TABLE querydesk.EditNoKey; \
            CREATE TABLE querydesk.EditTest (Id int IDENTITY(1,1) CONSTRAINT PK_qd_EditTest PRIMARY KEY, Name nvarchar(50) NOT NULL, \
              City nvarchar(50) NULL, Amount decimal(10,2) NULL, At datetime NULL, Flag bit NULL, Note ntext NULL); \
            INSERT querydesk.EditTest (Name, City, Amount, At, Flag, Note) VALUES (N'Northwind', N'Hamburg', 10.50, '20250314 09:12:44', 1, N'long'), (N'Blue Harbor', NULL, NULL, NULL, 0, NULL); \
            CREATE TABLE querydesk.EditNoKey (A int NULL, B nvarchar(10) NULL); \
            INSERT querydesk.EditNoKey VALUES (1, N'x'), (1, N'x'), (2, NULL);";
        let (_, errs) = run(&s, 1, setup);
        assert!(errs.is_empty(), "setup: {errs:?}");

        let ctx = egui::Context::default();
        let mut e = TableEditor::new(1, 1, info.clone(), db.clone(), "querydesk".into(), "EditTest".into(), &ctx);
        wait(&mut e, &ctx, "load");
        assert_eq!(e.rows.len(), 2, "{}", status(&e));
        eprintln!("loaded: {}", status(&e));

        e.save_cell(0, 1, Some("Contoso".into()));
        wait(&mut e, &ctx, "update text");
        eprintln!("text: {}", status(&e));
        e.save_cell(1, 2, Some("Bremen".into()));
        wait(&mut e, &ctx, "update null cell");
        e.save_cell(0, 4, Some("2026-02-03 04:05:06.000".into()));
        wait(&mut e, &ctx, "update datetime");
        eprintln!("datetime: {}", status(&e));
        e.save_cell(0, 3, Some("99.95".into()));
        wait(&mut e, &ctx, "update decimal");
        e.save_cell(1, 5, Some("true".into()));
        wait(&mut e, &ctx, "update bit");
        e.save_cell(0, 2, None);
        wait(&mut e, &ctx, "set null");
        assert!(!status(&e).starts_with("ERROR"), "{}", status(&e));

        e.new_row = vec![None, Some("Fresh Foods".into()), Some("Köln".into()), None, None, None, None];
        e.save_new_row();
        wait(&mut e, &ctx, "insert");
        eprintln!("insert: {}", status(&e));
        assert_eq!(e.rows.len(), 3, "{}", status(&e));
        assert!(e.rows[2].cur[0].is_some(), "the new identity value should come back");

        e.delete_row(1);
        wait(&mut e, &ctx, "delete");
        eprintln!("delete: {}", status(&e));
        assert!(e.rows[1].deleted, "{}", status(&e));

        let (sets, errs) = run(&s, 2, "SELECT Id, Name, City, CAST(Amount AS nvarchar(20)), CONVERT(nvarchar(30), At, 121), CAST(Flag AS int) FROM querydesk.EditTest ORDER BY Id");
        assert!(errs.is_empty(), "{errs:?}");
        let rows: Vec<Vec<Option<String>>> = sets[0].rows.clone();
        eprintln!("table now: {rows:?}");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1].as_deref(), Some("Contoso"));
        assert_eq!(rows[0][2], None);
        assert_eq!(rows[0][3].as_deref(), Some("99.95"));
        assert_eq!(rows[0][4].as_deref(), Some("2026-02-03 04:05:06.000"));
        assert_eq!(rows[1][1].as_deref(), Some("Fresh Foods"));
        assert_eq!(rows[1][2].as_deref(), Some("Köln"));

        // A table without a key: only one of two identical rows changes.
        let mut k = TableEditor::new(2, 1, info.clone(), db.clone(), "querydesk".into(), "EditNoKey".into(), &ctx);
        wait(&mut k, &ctx, "load nokey");
        assert_eq!(k.rows.len(), 3, "{}", status(&k));
        k.save_cell(0, 1, Some("y".into()));
        wait(&mut k, &ctx, "update nokey");
        k.save_cell(2, 0, Some("3".into()));
        wait(&mut k, &ctx, "update row with NULL");
        eprintln!("nokey: {}", status(&k));
        let (sets, _) = run(&s, 3, "SELECT A, B FROM querydesk.EditNoKey ORDER BY A, B");
        eprintln!("nokey now: {:?}", sets[0].rows);
        assert_eq!(sets[0].rows.iter().filter(|r| r[1].as_deref() == Some("y")).count(), 1);
        assert!(sets[0].rows.iter().any(|r| r[0].as_deref() == Some("3")));

        let (_, errs) = run(&s, 4, "DROP TABLE querydesk.EditTest; DROP TABLE querydesk.EditNoKey;");
        assert!(errs.is_empty(), "cleanup: {errs:?}");
    }
}

/// Drives the editor like a person would: real mouse clicks and key presses.
#[cfg(test)]
mod interaction_tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};

    fn rs(cols: &[&str], rows: &[&[&str]]) -> ResultSet {
        ResultSet {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            types: Vec::new(),
            rows: rows.iter().map(|r| r.iter().map(|v| if *v == "NULL" { None } else { Some(v.to_string()) }).collect()).collect(),
            truncated: false,
        }
    }

    fn editor(ctx: &egui::Context) -> TableEditor {
        let meta = rs(
            &["name", "type", "len", "prec", "scale", "null", "ident", "seed", "inc", "def", "pk", "pktype", "ord", "comp", "compdef"],
            &[
                &["Id", "int", "4", "10", "0", "0", "1", "1", "1", "NULL", "PK_T", "CLUSTERED", "1", "0", "NULL"],
                &["Name", "nvarchar", "200", "0", "0", "0", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
                &["City", "nvarchar", "100", "0", "0", "1", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
            ],
        );
        let rows = rs(&["Id", "Name", "City"], &[&["1", "Northwind", "Hamburg"], &["2", "Blue Harbor", "NULL"]]);
        let mut e = TableEditor::new(1, 1, ConnInfo::default(), "Sales".into(), "dbo".into(), "Customers".into(), ctx);
        e.load_offline(&meta, rows);
        e.sent.clear();
        e
    }

    struct Driver {
        ctx: egui::Context,
        t: f64,
    }

    impl Driver {
        fn frame(&mut self, e: &mut TableEditor, events: Vec<Event>) {
            self.t += 0.03;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 700.0))),
                time: Some(self.t),
                focused: true,
                events,
                ..Default::default()
            };
            let _ = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    e.ui(ui);
                });
            });
        }
        fn click(&mut self, e: &mut TableEditor, pos: Pos2) {
            let b = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(e, vec![Event::PointerMoved(pos)]);
            self.frame(e, vec![b(true)]);
            self.frame(e, vec![b(false)]);
        }
        fn double_click(&mut self, e: &mut TableEditor, cell: (usize, usize)) {
            let pos = e.cell_rects.get(&cell).unwrap_or_else(|| panic!("cell {cell:?} not drawn")).center();
            self.t += 1.0; // a person pauses between gestures
            self.click(e, pos);
            self.click(e, pos);
            self.frame(e, vec![]);
            self.frame(e, vec![]);
        }
        fn key(&mut self, e: &mut TableEditor, key: egui::Key, modifiers: Modifiers) {
            let k = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(e, vec![k(true)]);
            self.frame(e, vec![k(false)]);
        }
        fn type_text(&mut self, e: &mut TableEditor, text: &str) {
            self.frame(e, vec![Event::Text(text.into())]);
        }
        fn select_all(&mut self, e: &mut TableEditor) {
            self.key(e, egui::Key::A, Modifiers::COMMAND);
        }
    }

    fn setup() -> (Driver, TableEditor) {
        let ctx = egui::Context::default();
        let mut e = editor(&ctx);
        let mut d = Driver { ctx, t: 0.0 };
        d.frame(&mut e, vec![]);
        d.frame(&mut e, vec![]);
        (d, e)
    }

    #[test]
    fn double_click_type_enter_saves_the_cell() {
        let (mut d, mut e) = setup();
        d.double_click(&mut e, (0, 1));
        assert!(e.editing.is_some(), "double-click should open the cell for editing");
        d.select_all(&mut e);
        d.type_text(&mut e, "Contoso");
        d.key(&mut e, egui::Key::Enter, Modifiers::NONE);
        assert!(e.editing.is_none(), "Enter should close the editor");
        let sql = e.sent.last().expect("an UPDATE should have been sent");
        assert!(sql.contains("UPDATE [Sales].[dbo].[Customers] SET [Name] = N'Contoso' WHERE [Id] = N'1'"), "{sql}");
        assert_eq!(e.rows[0].cur[1].as_deref(), Some("Contoso"));
    }

    #[test]
    fn clicking_elsewhere_saves_and_escape_cancels() {
        let (mut d, mut e) = setup();
        d.double_click(&mut e, (1, 2));
        assert_eq!(e.editing.as_ref().map(|x| x.text.as_str()), Some("NULL"));
        d.select_all(&mut e);
        d.type_text(&mut e, "Bremen");
        let other = e.cell_rects[&(0, 1)].center();
        d.click(&mut e, other);
        let sql = e.sent.last().expect("leaving the cell should save it");
        assert!(sql.contains("SET [City] = N'Bremen' WHERE [Id] = N'2'"), "{sql}");

        let before = e.sent.len();
        d.double_click(&mut e, (0, 2));
        d.select_all(&mut e);
        d.type_text(&mut e, "Nope");
        d.key(&mut e, egui::Key::Escape, Modifiers::NONE);
        assert!(e.editing.is_none());
        assert_eq!(e.sent.len(), before, "Esc must not save");
        assert_eq!(e.rows[0].cur[2].as_deref(), Some("Hamburg"));
    }

    #[test]
    fn tab_moves_to_the_next_cell_and_identity_is_read_only() {
        let (mut d, mut e) = setup();
        d.double_click(&mut e, (0, 0));
        assert!(e.editing.is_none(), "identity column must not open for editing");
        d.double_click(&mut e, (0, 1));
        d.key(&mut e, egui::Key::Tab, Modifiers::NONE);
        d.frame(&mut e, vec![]);
        assert_eq!(e.editing.as_ref().map(|x| (x.row, x.col)), Some((0, 2)), "Tab moves to City");
    }

    #[test]
    fn pasting_into_a_cell_saves_the_pasted_text() {
        let (mut d, mut e) = setup();
        d.double_click(&mut e, (0, 2));
        d.select_all(&mut e);
        d.frame(&mut e, vec![Event::Paste("Lübeck".into())]);
        d.key(&mut e, egui::Key::Enter, Modifiers::NONE);
        let sql = e.sent.last().expect("paste then Enter should save");
        assert!(sql.contains("SET [City] = N'Lübeck' WHERE [Id] = N'1'"), "{sql}");
    }

    #[test]
    fn new_row_is_inserted() {
        let (mut d, mut e) = setup();
        let new_row = e.rows.len();
        d.double_click(&mut e, (new_row, 1));
        assert!(e.editing.is_some(), "the * row should be editable");
        d.type_text(&mut e, "Fresh Foods");
        d.key(&mut e, egui::Key::Enter, Modifiers::NONE);
        assert_eq!(e.new_row[1].as_deref(), Some("Fresh Foods"));
        e.save_new_row();
        let sql = e.sent.last().unwrap();
        assert!(sql.starts_with("INSERT INTO [Sales].[dbo].[Customers] ([Name]) OUTPUT"), "{sql}");
        assert!(sql.contains("VALUES (N'Fresh Foods')"), "{sql}");
    }
}
