//! Properties windows: server, database, table, login, database user and role.
//! Each one reads the current settings, lets the person change them, and
//! turns the differences into T-SQL that can be run or opened as a script.

use eframe::egui::{self, RichText};

use crate::db::{lit, quote, ResultSet};
use crate::perms::{combo, Perms};
use crate::task::{buttons, facts, page_list, row_map, Cx, Done, Page, TaskOut};

fn col(set: &ResultSet, c: usize) -> Vec<String> {
    set.rows.iter().map(|r| r.get(c).cloned().flatten().unwrap_or_default()).collect()
}

fn go(stmts: &[String]) -> String {
    stmts.iter().map(|s| format!("{s}\nGO\n")).collect()
}

/// Shared "apply" bookkeeping.
#[derive(Default)]
struct Apply {
    status: String,
    busy: bool,
}

impl Apply {
    fn run(&mut self, cx: &mut Cx, script: String) {
        if script.trim().is_empty() {
            self.status = "Nothing changed.".into();
            return;
        }
        self.busy = true;
        self.status = "Saving…".into();
        cx.run("apply", script);
    }
    /// Returns true when the change went through.
    fn done(&mut self, d: &Done) -> bool {
        self.busy = false;
        match d.errors.first() {
            Some(e) => {
                self.status = format!("Error: {e}");
                false
            }
            None => {
                self.status = "Saved.".into();
                true
            }
        }
    }
}

// ====================================================================== server

pub struct ServerProps {
    pub page: usize,
    info: Vec<(String, String)>,
    config: Vec<Config>,
    filter: String,
    apply: Apply,
}

#[derive(Clone)]
struct Config {
    name: String,
    value: i64,
    in_use: i64,
    min: i64,
    max: i64,
    dynamic: bool,
    advanced: bool,
    description: String,
    edit: String,
}

const SERVER_INFO_SQL: &str = "SELECT CAST(SERVERPROPERTY('ServerName') AS nvarchar(256)) AS [Name], CAST(SERVERPROPERTY('Edition') AS nvarchar(256)) AS [Edition], \
 CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(64)) AS [Version], CAST(SERVERPROPERTY('ProductLevel') AS nvarchar(64)) AS [Product Level], \
 CAST(SERVERPROPERTY('ProductUpdateLevel') AS nvarchar(64)) AS [Update Level], CAST(SERVERPROPERTY('Collation') AS nvarchar(128)) AS [Server Collation], \
 CASE CAST(SERVERPROPERTY('IsIntegratedSecurityOnly') AS int) WHEN 1 THEN N'Windows Authentication mode' ELSE N'SQL Server and Windows Authentication mode' END AS [Server Authentication], \
 CASE CAST(SERVERPROPERTY('IsClustered') AS int) WHEN 1 THEN N'Yes' ELSE N'No' END AS [Is Clustered], \
 CASE CAST(SERVERPROPERTY('IsHadrEnabled') AS int) WHEN 1 THEN N'Yes' ELSE N'No' END AS [Always On Enabled], @@LANGUAGE AS [Language]";
const SERVER_SYS_SQL: &str = "SELECT cpu_count AS [Processors], physical_memory_kb / 1024 AS [Memory (MB)], sqlserver_start_time AS [Started] FROM sys.dm_os_sys_info";
const SERVER_HOST_SQL: &str = "SELECT host_platform + N' ' + host_distribution + N' ' + host_release AS [Platform] FROM sys.dm_os_host_info";
const CONFIG_SQL: &str = "SELECT name, CAST(value AS bigint), CAST(value_in_use AS bigint), CAST(minimum AS bigint), CAST(maximum AS bigint), \
 CAST(is_dynamic AS int), CAST(is_advanced AS int), CAST(description AS nvarchar(400)) FROM sys.configurations ORDER BY name";

const KEY_SETTINGS: &[(&str, &str)] = &[
    ("min server memory (MB)", "Minimum server memory (MB)"),
    ("max server memory (MB)", "Maximum server memory (MB)"),
    ("max degree of parallelism", "Max degree of parallelism"),
    ("cost threshold for parallelism", "Cost threshold for parallelism"),
    ("optimize for ad hoc workloads", "Optimize for ad hoc workloads"),
    ("backup compression default", "Compress backups by default"),
    ("remote admin connections", "Remote dedicated admin connection"),
    ("user connections", "Maximum concurrent connections (0 = unlimited)"),
    ("remote query timeout (s)", "Remote query timeout (s)"),
    ("xp_cmdshell", "xp_cmdshell enabled"),
    ("clr enabled", "CLR enabled"),
    ("Database Mail XPs", "Database Mail enabled"),
    ("Agent XPs", "SQL Server Agent extended procedures"),
];

impl ServerProps {
    pub fn new() -> Self {
        ServerProps { page: 0, info: Vec::new(), config: Vec::new(), filter: String::new(), apply: Apply::default() }
    }

    pub fn take_config(&mut self, set: &ResultSet) {
        let n = |r: usize, c: usize| set.cell(r, c).parse::<i64>().unwrap_or(0);
        self.config = (0..set.rows.len())
            .map(|r| Config {
                name: set.cell(r, 0).to_string(),
                value: n(r, 1),
                in_use: n(r, 2),
                min: n(r, 3),
                max: n(r, 4),
                dynamic: n(r, 5) == 1,
                advanced: n(r, 6) == 1,
                description: set.cell(r, 7).to_string(),
                edit: n(r, 1).to_string(),
            })
            .collect();
    }

    pub fn script(&self) -> Result<String, String> {
        let mut changes = Vec::new();
        for c in &self.config {
            let Ok(v) = c.edit.trim().parse::<i64>() else { return Err(format!("“{}” must be a whole number.", c.name)) };
            if v != c.value {
                if v < c.min || v > c.max {
                    return Err(format!("“{}” must be between {} and {}.", c.name, c.min, c.max));
                }
                changes.push((c, v));
            }
        }
        if changes.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::new();
        let adv_on = self.config.iter().any(|c| c.name == "show advanced options" && c.in_use == 1);
        let need_adv = changes.iter().any(|(c, _)| c.advanced) && !adv_on;
        if need_adv {
            out.push_str("EXEC sys.sp_configure N'show advanced options', N'1';\nRECONFIGURE WITH OVERRIDE;\nGO\n");
        }
        for (c, v) in &changes {
            out.push_str(&format!("EXEC sys.sp_configure {}, N'{v}';\n", lit(&c.name)));
        }
        out.push_str("RECONFIGURE WITH OVERRIDE;\nGO\n");
        if need_adv {
            out.push_str("EXEC sys.sp_configure N'show advanced options', N'0';\nRECONFIGURE WITH OVERRIDE;\nGO\n");
        }
        let restart: Vec<&str> = changes.iter().filter(|(c, _)| !c.dynamic).map(|(c, _)| c.name.as_str()).collect();
        if !restart.is_empty() {
            out.push_str(&format!("-- Takes effect after the SQL Server service restarts: {}\n", restart.join(", ")));
        }
        Ok(out)
    }

    fn setting_row(ui: &mut egui::Ui, c: &mut Config, label: &str) {
        ui.label(label).on_hover_text(&c.description);
        let changed = c.edit.trim() != c.value.to_string();
        let mut te = egui::TextEdit::singleline(&mut c.edit);
        if changed {
            te = te.text_color(crate::ui::ACCENT);
        }
        ui.add_sized([170.0, 20.0], te);
        let note = if c.value != c.in_use { format!("running: {} (restart needed)", c.in_use) } else { format!("{} – {}", c.min, c.max) };
        ui.label(RichText::new(note).weak().small());
        ui.end_row();
    }
}

impl Page for ServerProps {
    fn title(&self) -> String {
        "Server Properties".into()
    }
    fn start(&mut self, cx: &mut Cx) {
        self.info.clear();
        cx.run("info", SERVER_INFO_SQL);
        cx.run("sys", SERVER_SYS_SQL);
        cx.run("host", SERVER_HOST_SQL);
        cx.run("config", CONFIG_SQL);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        match d.tag.as_str() {
            "info" | "sys" | "host" => {
                let set = d.set(0);
                if !set.rows.is_empty() {
                    let m = row_map(&set, 0);
                    for c in &set.columns {
                        self.info.push((c.clone(), m[c].clone()));
                    }
                }
            }
            "config" => self.take_config(&d.set(0)),
            "apply" => {
                if self.apply.done(&d) {
                    cx.run("config", CONFIG_SQL);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(format!("Server Properties – {}", cx.server));
        ui.separator();
        let mut save = None;
        ui.horizontal_top(|ui| {
            page_list(ui, &["General", "Memory & Processors", "All Settings"], &mut self.page);
            ui.separator();
            ui.vertical(|ui| {
                let h = ui.available_height() - 50.0;
                egui::ScrollArea::vertical().id_salt("srvprops").max_height(h.max(100.0)).show(ui, |ui| match self.page {
                    0 => facts(ui, "srvinfo", &self.info),
                    1 => {
                        egui::Grid::new("srvkey").num_columns(3).striped(true).show(ui, |ui| {
                            for (name, label) in KEY_SETTINGS {
                                if let Some(c) = self.config.iter_mut().find(|c| c.name == *name) {
                                    Self::setting_row(ui, c, label);
                                }
                            }
                        });
                    }
                    _ => {
                        ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.filter).hint_text("Filter settings…"));
                        let f = self.filter.to_lowercase();
                        egui::Grid::new("srvall").num_columns(3).striped(true).show(ui, |ui| {
                            for c in self.config.iter_mut().filter(|c| f.is_empty() || c.name.to_lowercase().contains(&f)) {
                                let label = c.name.clone();
                                Self::setting_row(ui, c, &label);
                            }
                        });
                    }
                });
                let b = buttons(ui, cx.ready && !self.apply.busy, "Apply", &self.apply.status);
                if b.script || b.apply {
                    save = Some(b.apply);
                }
            });
        });
        if let Some(apply) = save {
            match self.script() {
                Err(e) => self.apply.status = format!("Error: {e}"),
                Ok(s) if apply => self.apply.run(cx, s),
                Ok(s) if s.is_empty() => self.apply.status = "Nothing changed.".into(),
                Ok(s) => cx.script(Some("master"), s, "ServerSettings.sql"),
            }
        }
    }
}

// ====================================================================== database

pub struct DatabaseProps {
    pub db: String,
    pub page: usize,
    general: Vec<(String, String)>,
    files: Vec<DbFile>,
    orig: DbOptions,
    opts: DbOptions,
    qs_info: Vec<(String, String)>,
    loaded: bool,
    apply: Apply,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct DbOptions {
    pub owner: String,
    pub recovery: String,
    pub compat: String,
    pub page_verify: String,
    pub auto_close: bool,
    pub auto_shrink: bool,
    pub auto_create_stats: bool,
    pub auto_update_stats: bool,
    pub read_only: bool,
    pub access: String,
    pub rcsi: bool,
    pub snapshot: bool,
    pub qs_mode: String,
    pub qs_max_mb: String,
    pub qs_capture: String,
    pub qs_stale_days: String,
}

#[derive(Clone, Debug)]
pub struct DbFile {
    pub name: String,
    pub kind: String,
    pub group: String,
    pub size_mb: i64,
    pub used_mb: String,
    pub growth: String,
    pub path: String,
    pub new_size: String,
}

impl DatabaseProps {
    pub fn new(db: &str) -> Self {
        DatabaseProps { db: db.to_string(), page: 0, general: Vec::new(), files: Vec::new(), orig: DbOptions::default(), opts: DbOptions::default(), qs_info: Vec::new(), loaded: false, apply: Apply::default() }
    }

    fn use_db(&self) -> String {
        format!("USE {};\n", quote(&self.db))
    }

    fn load(&mut self, cx: &mut Cx) {
        let u = self.use_db();
        let d = lit(&self.db);
        cx.run(
            "db",
            format!(
                "{u}SELECT d.name AS [Name], d.state_desc AS [Status], SUSER_SNAME(d.owner_sid) AS [Owner], d.create_date AS [Date Created], \
                 d.collation_name AS [Collation], d.recovery_model_desc, CAST(d.compatibility_level AS nvarchar(10)), d.page_verify_option_desc, \
                 CAST(d.is_auto_close_on AS int), CAST(d.is_auto_shrink_on AS int), CAST(d.is_auto_create_stats_on AS int), CAST(d.is_auto_update_stats_on AS int), \
                 CAST(d.is_read_only AS int), d.user_access_desc, CAST(d.is_read_committed_snapshot_on AS int), d.snapshot_isolation_state_desc, \
                 (SELECT COUNT(*) FROM sys.database_principals WHERE type IN ('S','U','G','E','X') AND principal_id > 4) AS [Number of Users], \
                 CAST((SELECT SUM(CAST(size AS bigint)) * 8 / 1024.0 FROM sys.database_files) AS decimal(18,2)) AS [Size (MB)], \
                 CAST((SELECT SUM(CAST(size - FILEPROPERTY(name, 'SpaceUsed') AS bigint)) * 8 / 1024.0 FROM sys.database_files WHERE type = 0) AS decimal(18,2)) AS [Space Available (MB)] \
                 FROM sys.databases d WHERE d.name = {d}"
            ),
        );
        cx.run(
            "files",
            format!(
                "{u}SELECT f.name, f.type_desc, ISNULL(fg.name, N'Not Applicable'), CAST(f.size AS bigint) * 8 / 1024, \
                 CAST(CAST(FILEPROPERTY(f.name, 'SpaceUsed') AS bigint) * 8 / 1024 AS nvarchar(20)), \
                 CASE WHEN f.growth = 0 THEN N'None' WHEN f.is_percent_growth = 1 THEN CAST(f.growth AS nvarchar(10)) + N'%' ELSE CAST(CAST(f.growth AS bigint) * 8 / 1024 AS nvarchar(20)) + N' MB' END \
                 + CASE WHEN f.max_size = -1 THEN N', unlimited' WHEN f.growth = 0 THEN N'' ELSE N', max ' + CAST(CAST(f.max_size AS bigint) * 8 / 1024 AS nvarchar(20)) + N' MB' END, \
                 f.physical_name FROM sys.database_files f LEFT JOIN sys.filegroups fg ON fg.data_space_id = f.data_space_id ORDER BY f.file_id"
            ),
        );
        cx.run(
            "backup",
            format!(
                "SELECT (SELECT MAX(backup_finish_date) FROM msdb.dbo.backupset WHERE database_name = {d} AND type = 'D') AS [Last Full Backup], \
                 (SELECT MAX(backup_finish_date) FROM msdb.dbo.backupset WHERE database_name = {d} AND type = 'L') AS [Last Log Backup]"
            ),
        );
        cx.run(
            "qs",
            format!(
                "{u}SELECT desired_state_desc, CAST(max_storage_size_mb AS nvarchar(20)), query_capture_mode_desc, CAST(stale_query_threshold_days AS nvarchar(20)), \
                 actual_state_desc AS [Actual State], CAST(current_storage_size_mb AS nvarchar(20)) AS [Current Size (MB)], readonly_reason AS [Read-Only Reason] \
                 FROM sys.database_query_store_options"
            ),
        );
    }

    pub fn take_db(&mut self, set: &ResultSet) {
        if set.rows.is_empty() {
            return;
        }
        let c = |i: usize| set.cell(0, i).to_string();
        let b = |i: usize| set.cell(0, i) == "1";
        let mut backups: Vec<(String, String)> = self.general.iter().filter(|(k, _)| k.starts_with("Last ")).cloned().collect();
        self.general = [0usize, 1, 2, 3, 4, 16, 17, 18].iter().map(|&i| (set.columns[i].clone(), c(i))).collect();
        self.general.append(&mut backups);
        let qs = (self.orig.qs_mode.clone(), self.orig.qs_max_mb.clone(), self.orig.qs_capture.clone(), self.orig.qs_stale_days.clone());
        self.orig = DbOptions {
            owner: c(2),
            recovery: c(5),
            compat: c(6),
            page_verify: c(7),
            auto_close: b(8),
            auto_shrink: b(9),
            auto_create_stats: b(10),
            auto_update_stats: b(11),
            read_only: b(12),
            access: c(13),
            rcsi: b(14),
            snapshot: c(15) == "ON",
            qs_mode: qs.0,
            qs_max_mb: qs.1,
            qs_capture: qs.2,
            qs_stale_days: qs.3,
        };
        self.opts = self.orig.clone();
        self.loaded = true;
    }

    pub fn take_qs(&mut self, set: &ResultSet) {
        let (m, x, c, s) = if set.rows.is_empty() {
            ("OFF".to_string(), "1000".to_string(), "AUTO".to_string(), "30".to_string())
        } else {
            (set.cell(0, 0).to_string(), set.cell(0, 1).to_string(), set.cell(0, 2).to_string(), set.cell(0, 3).to_string())
        };
        for o in [&mut self.orig, &mut self.opts] {
            o.qs_mode = m.clone();
            o.qs_max_mb = x.clone();
            o.qs_capture = c.clone();
            o.qs_stale_days = s.clone();
        }
        self.qs_info = (4..set.columns.len()).map(|i| (set.columns[i].clone(), set.cell(0, i).to_string())).collect();
    }

    pub fn take_files(&mut self, set: &ResultSet) {
        self.files = (0..set.rows.len())
            .map(|r| DbFile {
                name: set.cell(r, 0).to_string(),
                kind: set.cell(r, 1).to_string(),
                group: set.cell(r, 2).to_string(),
                size_mb: set.cell(r, 3).parse().unwrap_or(0),
                used_mb: set.cell(r, 4).to_string(),
                growth: set.cell(r, 5).to_string(),
                path: set.cell(r, 6).to_string(),
                new_size: set.cell(r, 3).to_string(),
            })
            .collect();
    }

    pub fn script(&self) -> Result<String, String> {
        let (o, n) = (&self.orig, &self.opts);
        let q = quote(&self.db);
        let mut s: Vec<String> = Vec::new();
        let onoff = |b: bool| if b { "ON" } else { "OFF" };
        if n.owner != o.owner && !n.owner.trim().is_empty() {
            s.push(format!("ALTER AUTHORIZATION ON DATABASE::{q} TO {}", quote(n.owner.trim())));
        }
        if n.recovery != o.recovery {
            s.push(format!("ALTER DATABASE {q} SET RECOVERY {} WITH NO_WAIT", n.recovery));
        }
        if n.compat != o.compat {
            s.push(format!("ALTER DATABASE {q} SET COMPATIBILITY_LEVEL = {}", n.compat));
        }
        if n.page_verify != o.page_verify {
            s.push(format!("ALTER DATABASE {q} SET PAGE_VERIFY {} WITH NO_WAIT", n.page_verify));
        }
        for (a, b, word) in [
            (o.auto_close, n.auto_close, "AUTO_CLOSE"),
            (o.auto_shrink, n.auto_shrink, "AUTO_SHRINK"),
            (o.auto_create_stats, n.auto_create_stats, "AUTO_CREATE_STATISTICS"),
            (o.auto_update_stats, n.auto_update_stats, "AUTO_UPDATE_STATISTICS"),
        ] {
            if a != b {
                s.push(format!("ALTER DATABASE {q} SET {word} {} WITH NO_WAIT", onoff(b)));
            }
        }
        if n.rcsi != o.rcsi {
            s.push(format!("ALTER DATABASE {q} SET READ_COMMITTED_SNAPSHOT {} WITH NO_WAIT", onoff(n.rcsi)));
        }
        if n.snapshot != o.snapshot {
            s.push(format!("ALTER DATABASE {q} SET ALLOW_SNAPSHOT_ISOLATION {}", onoff(n.snapshot)));
        }
        if n.read_only != o.read_only {
            s.push(format!("ALTER DATABASE {q} SET {} WITH NO_WAIT", if n.read_only { "READ_ONLY" } else { "READ_WRITE" }));
        }
        if n.access != o.access {
            s.push(format!("ALTER DATABASE {q} SET {} WITH ROLLBACK IMMEDIATE", n.access));
        }
        let qs_changed = n.qs_mode != o.qs_mode || n.qs_max_mb != o.qs_max_mb || n.qs_capture != o.qs_capture || n.qs_stale_days != o.qs_stale_days;
        if qs_changed {
            if n.qs_mode == "OFF" {
                s.push(format!("ALTER DATABASE {q} SET QUERY_STORE = OFF"));
            } else {
                let num = |v: &str, what: &str| v.trim().parse::<i64>().map_err(|_| format!("{what} must be a whole number."));
                let max = num(&n.qs_max_mb, "Query Store max size")?;
                let stale = num(&n.qs_stale_days, "Stale query threshold")?;
                if o.qs_mode == "OFF" {
                    s.push(format!("ALTER DATABASE {q} SET QUERY_STORE = ON"));
                }
                s.push(format!(
                    "ALTER DATABASE {q} SET QUERY_STORE (OPERATION_MODE = {}, MAX_STORAGE_SIZE_MB = {max}, QUERY_CAPTURE_MODE = {}, CLEANUP_POLICY = (STALE_QUERY_THRESHOLD_DAYS = {stale}))",
                    n.qs_mode, n.qs_capture
                ));
            }
        }
        for f in &self.files {
            let Ok(v) = f.new_size.trim().parse::<i64>() else { return Err(format!("Size of {} must be a whole number of MB.", f.name)) };
            if v != f.size_mb {
                if v < f.size_mb {
                    s.push(format!("USE {q}"));
                    s.push(format!("DBCC SHRINKFILE ({}, {v})", lit(&f.name)));
                    s.push("USE [master]".into());
                } else {
                    s.push(format!("ALTER DATABASE {q} MODIFY FILE (NAME = {}, SIZE = {v}MB)", lit(&f.name)));
                }
            }
        }
        if s.is_empty() {
            return Ok(String::new());
        }
        Ok(format!("USE [master]\nGO\n{}", go(&s)))
    }
}

const COMPAT: &[(&str, &str)] = &[("100", "SQL Server 2008"), ("110", "SQL Server 2012"), ("120", "SQL Server 2014"), ("130", "SQL Server 2016"), ("140", "SQL Server 2017"), ("150", "SQL Server 2019"), ("160", "SQL Server 2022"), ("170", "SQL Server 2025")];

fn pick(ui: &mut egui::Ui, id: &str, v: &mut String, items: &[(&str, &str)]) {
    let shown = items.iter().find(|(k, _)| *k == v.as_str()).map(|(_, l)| l.to_string()).unwrap_or_else(|| v.clone());
    egui::ComboBox::from_id_salt(id).width(280.0).selected_text(shown).show_ui(ui, |ui| {
        for (k, l) in items {
            ui.selectable_value(v, k.to_string(), *l);
        }
    });
}

impl Page for DatabaseProps {
    fn title(&self) -> String {
        format!("Database Properties – {}", self.db)
    }
    fn start(&mut self, cx: &mut Cx) {
        self.load(cx);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        match d.tag.as_str() {
            "db" => {
                if let Some(e) = d.errors.first() {
                    self.apply.status = format!("Error: {e}");
                }
                self.take_db(&d.set(0));
            }
            "files" => self.take_files(&d.set(0)),
            "qs" if d.ok() => self.take_qs(&d.set(0)),
            "backup" => {
                let set = d.set(0);
                self.general.retain(|(k, _)| !k.starts_with("Last "));
                for (i, c) in set.columns.iter().enumerate() {
                    let v = set.cell(0, i);
                    self.general.push((c.clone(), if v.is_empty() { "None".into() } else { v.to_string() }));
                }
            }
            "apply" => {
                if self.apply.done(&d) {
                    self.load(cx);
                    cx.out.push(TaskOut::RefreshTree);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        let mut save = None;
        ui.horizontal_top(|ui| {
            page_list(ui, &["General", "Files", "Options", "Query Store"], &mut self.page);
            ui.separator();
            ui.vertical(|ui| {
                let h = ui.available_height() - 50.0;
                egui::ScrollArea::vertical().id_salt("dbprops").max_height(h.max(100.0)).show(ui, |ui| {
                    let o = &mut self.opts;
                    match self.page {
                        0 => {
                            facts(ui, "dbgen", &self.general);
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.label("Owner");
                                ui.add_sized([280.0, 20.0], egui::TextEdit::singleline(&mut o.owner));
                            });
                        }
                        1 => {
                            egui::Grid::new("dbfiles").striped(true).num_columns(7).show(ui, |ui| {
                                for h in ["Logical Name", "Type", "Filegroup", "Size (MB)", "Used (MB)", "Autogrowth / Max", "Path"] {
                                    ui.label(RichText::new(h).weak());
                                }
                                ui.end_row();
                                for f in &mut self.files {
                                    ui.label(&f.name);
                                    ui.label(&f.kind);
                                    ui.label(&f.group);
                                    ui.add_sized([110.0, 20.0], egui::TextEdit::singleline(&mut f.new_size));
                                    ui.label(&f.used_mb);
                                    ui.label(&f.growth);
                                    ui.label(RichText::new(&f.path).small());
                                    ui.end_row();
                                }
                            });
                            ui.label(RichText::new("A larger size grows the file; a smaller one shrinks it (DBCC SHRINKFILE).").weak().small());
                        }
                        2 => {
                            egui::Grid::new("dbopts").num_columns(2).striped(true).show(ui, |ui| {
                                ui.label("Recovery model");
                                pick(ui, "rec", &mut o.recovery, &[("FULL", "Full"), ("BULK_LOGGED", "Bulk-logged"), ("SIMPLE", "Simple")]);
                                ui.end_row();
                                ui.label("Compatibility level");
                                let items: Vec<(&str, String)> = COMPAT.iter().map(|(k, l)| (*k, format!("{l} ({k})"))).collect();
                                let refs: Vec<(&str, &str)> = items.iter().map(|(k, l)| (*k, l.as_str())).collect();
                                pick(ui, "compat", &mut o.compat, &refs);
                                ui.end_row();
                                ui.label("Page verify");
                                pick(ui, "pv", &mut o.page_verify, &[("CHECKSUM", "CHECKSUM"), ("TORN_PAGE_DETECTION", "TORN_PAGE_DETECTION"), ("NONE", "NONE")]);
                                ui.end_row();
                                ui.label("Restrict access");
                                pick(ui, "acc", &mut o.access, &[("MULTI_USER", "MULTI_USER"), ("RESTRICTED_USER", "RESTRICTED_USER"), ("SINGLE_USER", "SINGLE_USER")]);
                                ui.end_row();
                                for (label, v) in [
                                    ("Auto close", &mut o.auto_close),
                                    ("Auto shrink", &mut o.auto_shrink),
                                    ("Auto create statistics", &mut o.auto_create_stats),
                                    ("Auto update statistics", &mut o.auto_update_stats),
                                    ("Read committed snapshot", &mut o.rcsi),
                                    ("Allow snapshot isolation", &mut o.snapshot),
                                    ("Database read-only", &mut o.read_only),
                                ] {
                                    ui.label(label);
                                    ui.checkbox(v, "");
                                    ui.end_row();
                                }
                            });
                        }
                        _ => {
                            facts(ui, "qsinfo", &self.qs_info);
                            ui.add_space(8.0);
                            egui::Grid::new("qsopts").num_columns(2).striped(true).show(ui, |ui| {
                                ui.label("Operation mode");
                                pick(ui, "qsm", &mut o.qs_mode, &[("OFF", "Off"), ("READ_ONLY", "Read only"), ("READ_WRITE", "Read write")]);
                                ui.end_row();
                                ui.label("Max size (MB)");
                                ui.add_sized([150.0, 20.0], egui::TextEdit::singleline(&mut o.qs_max_mb));
                                ui.end_row();
                                ui.label("Capture mode");
                                pick(ui, "qsc", &mut o.qs_capture, &[("ALL", "All"), ("AUTO", "Auto"), ("NONE", "None")]);
                                ui.end_row();
                                ui.label("Stale query threshold (days)");
                                ui.add_sized([150.0, 20.0], egui::TextEdit::singleline(&mut o.qs_stale_days));
                                ui.end_row();
                            });
                            ui.label(RichText::new("Reports: expand the database › Query Store in Object Explorer.").weak().small());
                        }
                    }
                });
                let b = buttons(ui, cx.ready && self.loaded && !self.apply.busy, "OK", &self.apply.status);
                if b.script || b.apply {
                    save = Some(b.apply);
                }
            });
        });
        if let Some(apply) = save {
            match self.script() {
                Err(e) => self.apply.status = format!("Error: {e}"),
                Ok(s) if apply => self.apply.run(cx, s),
                Ok(s) if s.is_empty() => self.apply.status = "Nothing changed.".into(),
                Ok(s) => cx.script(Some("master"), s, &format!("{} options.sql", self.db)),
            }
        }
    }
}

// ====================================================================== table

pub struct TableProps {
    db: String,
    schema: String,
    name: String,
    pub page: usize,
    general: Vec<(String, String)>,
    storage: Vec<(String, String)>,
    perms: Perms,
    apply: Apply,
}

impl TableProps {
    pub fn new(db: &str, schema: &str, name: &str) -> Self {
        let two = format!("{schema}.{name}");
        TableProps { db: db.into(), schema: schema.into(), name: name.into(), page: 0, general: Vec::new(), storage: Vec::new(), perms: Perms::for_object(&two), apply: Apply::default() }
    }
    fn two_part(&self) -> String {
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }
    fn load(&mut self, cx: &mut Cx) {
        let u = format!("USE {};\n", quote(&self.db));
        let obj = lit(&self.two_part());
        cx.run(
            "general",
            format!(
                "{u}SELECT DB_NAME() AS [Database], s.name AS [Schema], t.name AS [Name], USER_NAME(OBJECTPROPERTY(t.object_id, 'OwnerId')) AS [Owner], \
                 t.create_date AS [Created], t.modify_date AS [Last Modified], t.lock_escalation_desc AS [Lock Escalation], \
                 CASE t.temporal_type WHEN 2 THEN N'System-versioned' WHEN 1 THEN N'History table' ELSE N'No' END AS [Temporal], \
                 CASE WHEN t.is_replicated = 1 THEN N'Yes' ELSE N'No' END AS [Replicated] \
                 FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.object_id = OBJECT_ID({obj})"
            ),
        );
        cx.run(
            "storage",
            format!(
                "{u}SELECT (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = OBJECT_ID({obj}) AND p.index_id IN (0, 1)) AS [Row Count], \
                 CAST((SELECT SUM(a.data_pages) * 8 / 1024.0 FROM sys.partitions p JOIN sys.allocation_units a ON a.container_id = p.partition_id WHERE p.object_id = OBJECT_ID({obj}) AND p.index_id IN (0, 1)) AS decimal(18,2)) AS [Data Space (MB)], \
                 CAST((SELECT (SUM(a.used_pages) - SUM(CASE WHEN p.index_id IN (0, 1) THEN a.data_pages ELSE 0 END)) * 8 / 1024.0 FROM sys.partitions p JOIN sys.allocation_units a ON a.container_id = p.partition_id WHERE p.object_id = OBJECT_ID({obj})) AS decimal(18,2)) AS [Index Space (MB)], \
                 CAST((SELECT SUM(a.total_pages) * 8 / 1024.0 FROM sys.partitions p JOIN sys.allocation_units a ON a.container_id = p.partition_id WHERE p.object_id = OBJECT_ID({obj})) AS decimal(18,2)) AS [Reserved (MB)], \
                 (SELECT TOP (1) p.data_compression_desc FROM sys.partitions p WHERE p.object_id = OBJECT_ID({obj}) AND p.index_id IN (0, 1)) AS [Compression], \
                 (SELECT COUNT(DISTINCT p.partition_number) FROM sys.partitions p WHERE p.object_id = OBJECT_ID({obj}) AND p.index_id IN (0, 1)) AS [Partitions], \
                 (SELECT TOP (1) ds.name FROM sys.indexes i JOIN sys.data_spaces ds ON ds.data_space_id = i.data_space_id WHERE i.object_id = OBJECT_ID({obj}) AND i.index_id IN (0, 1)) AS [Filegroup]"
            ),
        );
        cx.run("perms", format!("{u}{}", self.perms.load_sql(&self.two_part())));
        cx.run("lists", format!("{u}{}", Perms::LISTS_SQL));
    }
}

fn first_row_facts(set: &ResultSet) -> Vec<(String, String)> {
    set.columns.iter().enumerate().map(|(i, c)| (c.clone(), set.cell(0, i).to_string())).collect()
}

impl Page for TableProps {
    fn title(&self) -> String {
        format!("Table Properties – {}.{}", self.schema, self.name)
    }
    fn start(&mut self, cx: &mut Cx) {
        self.load(cx);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        match d.tag.as_str() {
            "general" => self.general = first_row_facts(&d.set(0)),
            "storage" => self.storage = first_row_facts(&d.set(0)),
            "perms" => self.perms.take(&d.set(0)),
            "lists" => self.perms.take_lists(&d.sets),
            "apply" => {
                if self.apply.done(&d) {
                    self.load(cx);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        let mut save = None;
        ui.horizontal_top(|ui| {
            page_list(ui, &["General", "Storage", "Permissions"], &mut self.page);
            ui.separator();
            ui.vertical(|ui| match self.page {
                0 => facts(ui, "tgen", &self.general),
                1 => facts(ui, "tsto", &self.storage),
                _ => {
                    self.perms.ui(ui, "tperms");
                    let b = buttons(ui, cx.ready && !self.apply.busy, "Apply", &self.apply.status);
                    if b.script || b.apply {
                        save = Some(b.apply);
                    }
                }
            });
        });
        if let Some(apply) = save {
            let stmts = self.perms.script("");
            let s = if stmts.is_empty() { String::new() } else { format!("USE {}\nGO\n{}", quote(&self.db), go(&stmts)) };
            if apply {
                self.apply.run(cx, s);
            } else if s.is_empty() {
                self.apply.status = "Nothing changed.".into();
            } else {
                cx.script(Some(&self.db), s, &format!("{}.{} permissions.sql", self.schema, self.name));
            }
        }
    }
}

// ====================================================================== login

pub struct LoginProps {
    /// None for "New Login".
    pub orig_name: Option<String>,
    pub page: usize,
    pub name: String,
    pub windows: bool,
    pub password: String,
    pub confirm: String,
    pub policy: bool,
    pub expiration: bool,
    pub default_db: String,
    pub language: String,
    pub enabled: bool,
    pub deny_connect: bool,
    pub locked: bool,
    pub unlock: bool,
    orig: Option<Box<LoginProps>>,
    pub databases: Vec<String>,
    pub server_roles: Vec<(String, bool)>,
    pub mapping: Vec<Mapping>,
    map_sel: Option<usize>,
    db_roles: std::collections::HashMap<String, Vec<String>>,
    apply: Apply,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mapping {
    pub db: String,
    pub mapped: bool,
    pub user: String,
    pub schema: String,
    pub roles: Vec<String>,
}

impl LoginProps {
    pub fn new(name: Option<&str>) -> Self {
        LoginProps {
            orig_name: name.map(str::to_string),
            page: 0,
            name: name.unwrap_or_default().to_string(),
            windows: false,
            password: String::new(),
            confirm: String::new(),
            policy: true,
            expiration: false,
            default_db: "master".into(),
            language: String::new(),
            enabled: true,
            deny_connect: false,
            locked: false,
            unlock: false,
            orig: None,
            databases: Vec::new(),
            server_roles: Vec::new(),
            mapping: Vec::new(),
            map_sel: None,
            db_roles: Default::default(),
            apply: Apply::default(),
        }
    }

    fn snapshot(&self) -> Box<LoginProps> {
        let mut c = LoginProps::new(self.orig_name.as_deref());
        c.name = self.name.clone();
        c.windows = self.windows;
        c.policy = self.policy;
        c.expiration = self.expiration;
        c.default_db = self.default_db.clone();
        c.language = self.language.clone();
        c.enabled = self.enabled;
        c.deny_connect = self.deny_connect;
        c.server_roles = self.server_roles.clone();
        c.mapping = self.mapping.clone();
        Box::new(c)
    }

    fn load(&mut self, cx: &mut Cx) {
        let n = lit(self.orig_name.as_deref().unwrap_or(""));
        cx.run("dbs", "SELECT name FROM sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1 ORDER BY name");
        cx.run(
            "roles",
            format!(
                "SELECT r.name, CAST(CASE WHEN m.member_principal_id IS NULL THEN 0 ELSE 1 END AS int) FROM sys.server_principals r \
                 LEFT JOIN sys.server_role_members m ON m.role_principal_id = r.principal_id AND m.member_principal_id = SUSER_ID({n}) \
                 WHERE r.type = 'R' AND r.name <> N'public' ORDER BY r.name"
            ),
        );
        if self.orig_name.is_some() {
            cx.run(
                "login",
                format!(
                    "SELECT p.name, p.type, CAST(p.is_disabled AS int), p.default_database_name, p.default_language_name, \
                     CAST(ISNULL(l.is_policy_checked, 0) AS int), CAST(ISNULL(l.is_expiration_checked, 0) AS int), \
                     CAST(ISNULL(LOGINPROPERTY(p.name, 'IsLocked'), 0) AS int), \
                     CASE WHEN EXISTS (SELECT 1 FROM sys.server_permissions sp WHERE sp.grantee_principal_id = p.principal_id AND sp.permission_name = N'CONNECT SQL' AND sp.state = 'D') THEN 1 ELSE 0 END \
                     FROM sys.server_principals p LEFT JOIN sys.sql_logins l ON l.principal_id = p.principal_id WHERE p.name = {n}"
                ),
            );
        }
        cx.run("mapping", mapping_sql(self.orig_name.as_deref().unwrap_or("")));
    }

    pub fn take_login(&mut self, set: &ResultSet) {
        if set.rows.is_empty() {
            return;
        }
        self.name = set.cell(0, 0).to_string();
        self.windows = matches!(set.cell(0, 1), "U" | "G");
        self.enabled = set.cell(0, 2) != "1";
        self.default_db = set.cell(0, 3).to_string();
        self.language = set.cell(0, 4).to_string();
        self.policy = set.cell(0, 5) == "1";
        self.expiration = set.cell(0, 6) == "1";
        self.locked = set.cell(0, 7) == "1";
        self.deny_connect = set.cell(0, 8) == "1";
    }

    pub fn take_mapping(&mut self, set: &ResultSet) {
        self.mapping = (0..set.rows.len())
            .map(|r| {
                let user = set.cell(r, 1).to_string();
                Mapping {
                    db: set.cell(r, 0).to_string(),
                    mapped: !user.is_empty(),
                    user,
                    schema: set.cell(r, 2).to_string(),
                    roles: set.cell(r, 3).split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
                }
            })
            .collect();
    }

    pub fn script(&self) -> Result<String, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Enter a login name.".into());
        }
        if !self.windows && (self.orig_name.is_none() || !self.password.is_empty()) && self.password != self.confirm {
            return Err("The passwords do not match.".into());
        }
        if !self.windows && self.orig_name.is_none() && self.password.is_empty() {
            return Err("Enter a password.".into());
        }
        let q = quote(name);
        let empty = LoginProps::new(None);
        let o: &LoginProps = self.orig.as_deref().unwrap_or(&empty);
        let onoff = |b: bool| if b { "ON" } else { "OFF" };
        let mut s: Vec<String> = Vec::new();
        let lang = if self.language.trim().is_empty() { String::new() } else { format!(", DEFAULT_LANGUAGE = {}", quote(self.language.trim())) };
        match &self.orig_name {
            None => {
                if self.windows {
                    s.push(format!("CREATE LOGIN {q} FROM WINDOWS WITH DEFAULT_DATABASE = {}{lang}", quote(&self.default_db)));
                } else {
                    s.push(format!(
                        "CREATE LOGIN {q} WITH PASSWORD = {}, DEFAULT_DATABASE = {}{lang}, CHECK_EXPIRATION = {}, CHECK_POLICY = {}",
                        lit(&self.password),
                        quote(&self.default_db),
                        onoff(self.expiration && self.policy),
                        onoff(self.policy)
                    ));
                }
            }
            Some(old) => {
                if old != name {
                    s.push(format!("ALTER LOGIN {} WITH NAME = {q}", quote(old)));
                }
                let mut with = Vec::new();
                if !self.windows && !self.password.is_empty() {
                    with.push(format!("PASSWORD = {}", lit(&self.password)));
                }
                if self.default_db != o.default_db {
                    with.push(format!("DEFAULT_DATABASE = {}", quote(&self.default_db)));
                }
                if self.language != o.language && !self.language.trim().is_empty() {
                    with.push(format!("DEFAULT_LANGUAGE = {}", quote(self.language.trim())));
                }
                if !self.windows && self.policy != o.policy {
                    with.push(format!("CHECK_POLICY = {}", onoff(self.policy)));
                }
                if !self.windows && self.expiration != o.expiration {
                    with.push(format!("CHECK_EXPIRATION = {}", onoff(self.expiration)));
                }
                if !with.is_empty() {
                    s.push(format!("ALTER LOGIN {q} WITH {}", with.join(", ")));
                }
                if self.unlock && self.locked && !self.windows {
                    s.push(format!("ALTER LOGIN {q} WITH CHECK_POLICY = OFF"));
                    s.push(format!("ALTER LOGIN {q} WITH CHECK_POLICY = {}", onoff(self.policy)));
                }
            }
        }
        if self.enabled != o.enabled || (self.orig_name.is_none() && !self.enabled) {
            s.push(format!("ALTER LOGIN {q} {}", if self.enabled { "ENABLE" } else { "DISABLE" }));
        }
        if self.deny_connect != o.deny_connect {
            s.push(format!("{} CONNECT SQL TO {q}", if self.deny_connect { "DENY" } else { "GRANT" }));
        }
        for (r, on) in &self.server_roles {
            let was = o.server_roles.iter().any(|(n, v)| n == r && *v);
            if *on != was {
                s.push(format!("ALTER SERVER ROLE {} {} MEMBER {q}", quote(r), if *on { "ADD" } else { "DROP" }));
            }
        }
        let mut per_db: Vec<String> = Vec::new();
        for m in &self.mapping {
            let before = o.mapping.iter().find(|x| x.db == m.db).cloned().unwrap_or(Mapping { db: m.db.clone(), mapped: false, user: String::new(), schema: String::new(), roles: Vec::new() });
            let user = if m.user.trim().is_empty() { name.to_string() } else { m.user.trim().to_string() };
            let uq = quote(&user);
            let mut db_s = Vec::new();
            if m.mapped && !before.mapped {
                let schema = if m.schema.trim().is_empty() { String::new() } else { format!(" WITH DEFAULT_SCHEMA = {}", quote(m.schema.trim())) };
                db_s.push(format!("CREATE USER {uq} FOR LOGIN {q}{schema}"));
            } else if !m.mapped && before.mapped {
                db_s.push(format!("{} USER {}", "DROP", quote(&before.user)));
            } else if m.mapped && m.schema != before.schema && !m.schema.trim().is_empty() && user != "dbo" {
                db_s.push(format!("ALTER USER {uq} WITH DEFAULT_SCHEMA = {}", quote(m.schema.trim())));
            }
            if m.mapped && user != "dbo" {
                for r in &m.roles {
                    if !before.mapped || !before.roles.contains(r) {
                        db_s.push(format!("ALTER ROLE {} ADD MEMBER {uq}", quote(r)));
                    }
                }
                for r in &before.roles {
                    if before.mapped && !m.roles.contains(r) {
                        db_s.push(format!("ALTER ROLE {} DROP MEMBER {uq}", quote(r)));
                    }
                }
            }
            if !db_s.is_empty() {
                per_db.push(format!("USE {}\nGO\n{}", quote(&m.db), go(&db_s)));
            }
        }
        if s.is_empty() && per_db.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::new();
        if !s.is_empty() {
            out.push_str("USE [master]\nGO\n");
            out.push_str(&go(&s));
        }
        for p in per_db {
            out.push_str(&p);
        }
        Ok(out)
    }
}

/// Which databases a login has a user in, with default schema and roles.
pub fn mapping_sql(login: &str) -> String {
    format!(
        "SET NOCOUNT ON;\nDECLARE @sid varbinary(85) = SUSER_SID({});\n\
         DECLARE @t TABLE (db sysname, usr sysname NULL, sch sysname NULL, roles nvarchar(max) NULL);\n\
         DECLARE @db sysname, @sql nvarchar(max);\n\
         DECLARE c CURSOR LOCAL FAST_FORWARD FOR SELECT name FROM sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1 ORDER BY name;\n\
         OPEN c; FETCH NEXT FROM c INTO @db;\n\
         WHILE @@FETCH_STATUS = 0\nBEGIN\n\
           SET @sql = N'SELECT @db, u.name, u.default_schema_name, STUFF((SELECT N'','' + r.name FROM ' + QUOTENAME(@db) + N'.sys.database_role_members m JOIN ' + QUOTENAME(@db) + N'.sys.database_principals r ON r.principal_id = m.role_principal_id WHERE m.member_principal_id = u.principal_id FOR XML PATH('''')), 1, 1, N'''') FROM ' + QUOTENAME(@db) + N'.sys.database_principals u WHERE @sid IS NOT NULL AND u.sid = @sid AND u.type IN (''S'',''U'',''G'',''E'',''X'')';\n\
           BEGIN TRY INSERT @t EXEC sys.sp_executesql @sql, N'@db sysname, @sid varbinary(85)', @db, @sid; END TRY BEGIN CATCH END CATCH;\n\
           IF NOT EXISTS (SELECT 1 FROM @t WHERE db = @db) INSERT @t (db) VALUES (@db);\n\
           FETCH NEXT FROM c INTO @db;\nEND\nCLOSE c; DEALLOCATE c;\n\
         SELECT db, usr, sch, roles FROM @t ORDER BY db;",
        lit(login)
    )
}

impl Page for LoginProps {
    fn title(&self) -> String {
        match &self.orig_name {
            Some(n) => format!("Login Properties – {n}"),
            None => "Login – New".into(),
        }
    }
    fn start(&mut self, cx: &mut Cx) {
        self.load(cx);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        match d.tag.as_str() {
            "dbs" => self.databases = col(&d.set(0), 0),
            "roles" => {
                let set = d.set(0);
                self.server_roles = (0..set.rows.len()).map(|r| (set.cell(r, 0).to_string(), set.cell(r, 1) == "1")).collect();
                self.orig = Some(self.snapshot());
            }
            "login" => {
                self.take_login(&d.set(0));
                self.orig = Some(self.snapshot());
            }
            "mapping" => {
                self.take_mapping(&d.set(0));
                self.orig = Some(self.snapshot());
            }
            t if t.starts_with("dbroles:") => {
                self.db_roles.insert(t["dbroles:".len()..].to_string(), col(&d.set(0), 0));
            }
            "apply" => {
                if self.apply.done(&d) {
                    self.orig_name = Some(self.name.trim().to_string());
                    self.password.clear();
                    self.confirm.clear();
                    self.unlock = false;
                    self.load(cx);
                    cx.out.push(TaskOut::RefreshTree);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        let mut save = None;
        ui.horizontal_top(|ui| {
            page_list(ui, &["General", "Server Roles", "User Mapping", "Status"], &mut self.page);
            ui.separator();
            ui.vertical(|ui| {
                let h = ui.available_height() - 50.0;
                egui::ScrollArea::vertical().id_salt("loginprops").max_height(h.max(100.0)).show(ui, |ui| match self.page {
                    0 => {
                        egui::Grid::new("lgen").num_columns(2).show(ui, |ui| {
                            ui.label("Login name");
                            ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.name).hint_text(if self.windows { "DOMAIN\\user" } else { "login name" }));
                            ui.end_row();
                            ui.label("Authentication");
                            ui.add_enabled_ui(self.orig_name.is_none(), |ui| {
                                ui.horizontal(|ui| {
                                    ui.radio_value(&mut self.windows, false, "SQL Server");
                                    ui.radio_value(&mut self.windows, true, "Windows");
                                });
                            });
                            ui.end_row();
                            if !self.windows {
                                ui.label("Password");
                                ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.password).password(true).hint_text(if self.orig_name.is_some() { "(unchanged)" } else { "" }));
                                ui.end_row();
                                ui.label("Confirm password");
                                ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.confirm).password(true));
                                ui.end_row();
                                ui.label("");
                                ui.checkbox(&mut self.policy, "Enforce password policy");
                                ui.end_row();
                                ui.label("");
                                ui.add_enabled(self.policy, egui::Checkbox::new(&mut self.expiration, "Enforce password expiration"));
                                ui.end_row();
                            }
                            ui.label("Default database");
                            combo(ui, "ldefdb", "master", &mut self.default_db, &self.databases, 320.0);
                            ui.end_row();
                            ui.label("Default language");
                            ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.language).hint_text("<default>"));
                            ui.end_row();
                        });
                    }
                    1 => {
                        ui.label(RichText::new("Server-wide security privileges for this login").weak());
                        for (r, on) in &mut self.server_roles {
                            ui.checkbox(on, r.as_str());
                        }
                    }
                    2 => self.mapping_ui(ui, cx),
                    _ => {
                        ui.label(RichText::new("Permission to connect to database engine").strong());
                        ui.radio_value(&mut self.deny_connect, false, "Grant");
                        ui.radio_value(&mut self.deny_connect, true, "Deny");
                        ui.add_space(6.0);
                        ui.label(RichText::new("Login").strong());
                        ui.radio_value(&mut self.enabled, true, "Enabled");
                        ui.radio_value(&mut self.enabled, false, "Disabled");
                        if self.locked {
                            ui.add_space(6.0);
                            ui.checkbox(&mut self.unlock, "Login is locked out – unlock it");
                        }
                    }
                });
                let b = buttons(ui, cx.ready && !self.apply.busy, "OK", &self.apply.status);
                if b.script || b.apply {
                    save = Some(b.apply);
                }
            });
        });
        if let Some(apply) = save {
            match self.script() {
                Err(e) => self.apply.status = format!("Error: {e}"),
                Ok(s) if apply => self.apply.run(cx, s),
                Ok(s) if s.is_empty() => self.apply.status = "Nothing changed.".into(),
                Ok(s) => cx.script(Some("master"), s, &format!("Login {}.sql", self.name.trim())),
            }
        }
    }
}

impl LoginProps {
    fn mapping_ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.label(RichText::new("Users mapped to this login").weak());
        egui::Grid::new("lmap").striped(true).num_columns(4).show(ui, |ui| {
            for h in ["Map", "Database", "User", "Default Schema"] {
                ui.label(RichText::new(h).weak());
            }
            ui.end_row();
            let login = self.name.clone();
            for (i, m) in self.mapping.iter_mut().enumerate() {
                if ui.checkbox(&mut m.mapped, "").changed() && m.mapped && m.user.is_empty() {
                    m.user = login.clone();
                }
                if ui.selectable_label(self.map_sel == Some(i), &m.db).clicked() {
                    self.map_sel = Some(i);
                }
                ui.add_enabled_ui(m.mapped, |ui| ui.add_sized([220.0, 20.0], egui::TextEdit::singleline(&mut m.user)));
                ui.add_enabled_ui(m.mapped, |ui| ui.add_sized([170.0, 20.0], egui::TextEdit::singleline(&mut m.schema).hint_text("dbo")));
                ui.end_row();
            }
        });
        ui.add_space(8.0);
        let Some(i) = self.map_sel else {
            ui.label(RichText::new("Click a database name to choose its roles.").weak());
            return;
        };
        let Some(m) = self.mapping.get_mut(i) else { return };
        ui.label(RichText::new(format!("Database role membership for: {}", m.db)).strong());
        match self.db_roles.get(&m.db) {
            None => {
                self.db_roles.insert(m.db.clone(), Vec::new());
                cx.run(&format!("dbroles:{}", m.db), format!("SELECT name FROM {}.sys.database_principals WHERE type = 'R' AND name <> N'public' ORDER BY is_fixed_role DESC, name", quote(&m.db)));
            }
            Some(roles) => {
                ui.add_enabled_ui(m.mapped, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for r in roles {
                            let mut on = m.roles.contains(r);
                            if ui.checkbox(&mut on, r.as_str()).changed() {
                                if on {
                                    m.roles.push(r.clone());
                                } else {
                                    m.roles.retain(|x| x != r);
                                }
                            }
                        }
                    });
                });
            }
        }
    }
}

// ====================================================================== database user

pub struct UserProps {
    pub db: String,
    pub orig_name: Option<String>,
    pub page: usize,
    /// 0 with login, 1 without login, 2 Windows user
    pub kind: usize,
    pub name: String,
    pub login: String,
    pub schema: String,
    pub roles: Vec<(String, bool)>,
    pub owned: Vec<(String, bool)>,
    orig_login: String,
    orig_schema: String,
    orig_roles: Vec<(String, bool)>,
    orig_owned: Vec<(String, bool)>,
    logins: Vec<String>,
    pub perms: Perms,
    apply: Apply,
}

impl UserProps {
    pub fn new(db: &str, name: Option<&str>) -> Self {
        UserProps {
            db: db.into(),
            orig_name: name.map(str::to_string),
            page: 0,
            kind: 0,
            name: name.unwrap_or_default().into(),
            login: String::new(),
            schema: "dbo".into(),
            roles: Vec::new(),
            owned: Vec::new(),
            orig_login: String::new(),
            orig_schema: "dbo".into(),
            orig_roles: Vec::new(),
            orig_owned: Vec::new(),
            logins: Vec::new(),
            perms: Perms::for_principal(),
            apply: Apply::default(),
        }
    }

    fn load(&mut self, cx: &mut Cx) {
        let u = format!("USE {};\n", quote(&self.db));
        let n = lit(self.orig_name.as_deref().unwrap_or(""));
        if self.orig_name.is_some() {
            cx.run("user", format!("{u}SELECT u.name, u.type, ISNULL(u.default_schema_name, N''), ISNULL(SUSER_SNAME(u.sid), N'') FROM sys.database_principals u WHERE u.name = {n}"));
            cx.run("perms", format!("{u}{}", self.perms.load_sql(self.orig_name.as_deref().unwrap_or(""))));
        }
        cx.run(
            "roles",
            format!(
                "{u}SELECT r.name, CAST(CASE WHEN m.member_principal_id IS NULL THEN 0 ELSE 1 END AS int) FROM sys.database_principals r \
                 LEFT JOIN sys.database_role_members m ON m.role_principal_id = r.principal_id AND m.member_principal_id = DATABASE_PRINCIPAL_ID({n}) \
                 WHERE r.type = 'R' AND r.name <> N'public' ORDER BY r.is_fixed_role DESC, r.name"
            ),
        );
        cx.run("owned", format!("{u}SELECT s.name, CAST(CASE WHEN s.principal_id = DATABASE_PRINCIPAL_ID({n}) THEN 1 ELSE 0 END AS int) FROM sys.schemas s WHERE s.schema_id < 16384 AND s.name NOT IN (N'sys', N'INFORMATION_SCHEMA', N'guest') ORDER BY s.name"));
        cx.run("logins", "SELECT name FROM sys.server_principals WHERE type IN ('S','U','G') AND name NOT LIKE N'##%' ORDER BY name");
        cx.run("lists", format!("{u}{}", Perms::LISTS_SQL));
    }

    pub fn script(&self) -> Result<String, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Enter a user name.".into());
        }
        let q = quote(name);
        let mut s = Vec::new();
        let schema = self.schema.trim();
        match &self.orig_name {
            None => {
                let ds = format!(" WITH DEFAULT_SCHEMA = {}", quote(if schema.is_empty() { "dbo" } else { schema }));
                match self.kind {
                    0 => {
                        if self.login.trim().is_empty() {
                            return Err("Choose the login this user is for.".into());
                        }
                        s.push(format!("CREATE USER {q} FOR LOGIN {}{ds}", quote(self.login.trim())));
                    }
                    1 => s.push(format!("CREATE USER {q} WITHOUT LOGIN{ds}")),
                    _ => s.push(format!("CREATE USER {q}{ds}")),
                }
            }
            Some(old) => {
                let mut with = Vec::new();
                if old != name {
                    with.push(format!("NAME = {q}"));
                }
                if schema != self.orig_schema && !schema.is_empty() {
                    with.push(format!("DEFAULT_SCHEMA = {}", quote(schema)));
                }
                if self.kind == 0 && self.login.trim() != self.orig_login && !self.login.trim().is_empty() {
                    with.push(format!("LOGIN = {}", quote(self.login.trim())));
                }
                if !with.is_empty() {
                    s.push(format!("ALTER USER {} WITH {}", quote(old), with.join(", ")));
                }
            }
        }
        for (r, on) in &self.roles {
            let was = self.orig_roles.iter().any(|(n, v)| n == r && *v);
            if *on != was {
                s.push(format!("ALTER ROLE {} {} MEMBER {q}", quote(r), if *on { "ADD" } else { "DROP" }));
            }
        }
        for (sc, on) in &self.owned {
            let was = self.orig_owned.iter().any(|(n, v)| n == sc && *v);
            if *on != was {
                s.push(format!("ALTER AUTHORIZATION ON SCHEMA::{} TO {}", quote(sc), if *on { q.clone() } else { "[dbo]".into() }));
            }
        }
        s.extend(self.perms.script(name));
        if s.is_empty() {
            return Ok(String::new());
        }
        Ok(format!("USE {}\nGO\n{}", quote(&self.db), go(&s)))
    }
}

impl Page for UserProps {
    fn title(&self) -> String {
        match &self.orig_name {
            Some(n) => format!("Database User – {n} ({})", self.db),
            None => format!("Database User – New ({})", self.db),
        }
    }
    fn start(&mut self, cx: &mut Cx) {
        self.load(cx);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        let set = d.set(0);
        match d.tag.as_str() {
            "user" if !set.rows.is_empty() => {
                self.name = set.cell(0, 0).to_string();
                self.kind = match (set.cell(0, 1), set.cell(0, 3).is_empty()) {
                    ("U" | "G", _) => 2,
                    (_, true) => 1,
                    _ => 0,
                };
                self.schema = set.cell(0, 2).to_string();
                self.login = set.cell(0, 3).to_string();
                self.orig_schema = self.schema.clone();
                self.orig_login = self.login.clone();
            }
            "roles" => {
                self.roles = (0..set.rows.len()).map(|r| (set.cell(r, 0).to_string(), set.cell(r, 1) == "1")).collect();
                self.orig_roles = self.roles.clone();
            }
            "owned" => {
                self.owned = (0..set.rows.len()).map(|r| (set.cell(r, 0).to_string(), set.cell(r, 1) == "1")).collect();
                self.orig_owned = self.owned.clone();
            }
            "logins" => self.logins = col(&set, 0),
            "lists" => self.perms.take_lists(&d.sets),
            "perms" => self.perms.take(&set),
            "apply" => {
                if self.apply.done(&d) {
                    self.orig_name = Some(self.name.trim().to_string());
                    self.load(cx);
                    cx.out.push(TaskOut::RefreshTree);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        let mut save = None;
        ui.horizontal_top(|ui| {
            page_list(ui, &["General", "Owned Schemas", "Membership", "Securables"], &mut self.page);
            ui.separator();
            ui.vertical(|ui| {
                let h = ui.available_height() - 50.0;
                egui::ScrollArea::vertical().id_salt("userprops").max_height(h.max(100.0)).show(ui, |ui| match self.page {
                    0 => {
                        egui::Grid::new("ugen").num_columns(2).show(ui, |ui| {
                            ui.label("User type");
                            ui.add_enabled_ui(self.orig_name.is_none(), |ui| {
                                egui::ComboBox::from_id_salt("utype").width(320.0).selected_text(["SQL user with login", "SQL user without login", "Windows user"][self.kind]).show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.kind, 0, "SQL user with login");
                                    ui.selectable_value(&mut self.kind, 1, "SQL user without login");
                                    ui.selectable_value(&mut self.kind, 2, "Windows user");
                                });
                            });
                            ui.end_row();
                            ui.label("User name");
                            ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.name).hint_text(if self.kind == 2 { "DOMAIN\\user" } else { "" }));
                            ui.end_row();
                            if self.kind == 0 {
                                ui.label("Login name");
                                let before = self.login.clone();
                                combo(ui, "ulogin", "choose a login", &mut self.login, &self.logins, 320.0);
                                if self.name.is_empty() && before != self.login {
                                    self.name = self.login.clone();
                                }
                                ui.end_row();
                            }
                            ui.label("Default schema");
                            let schemas = self.perms.schemas.clone();
                            combo(ui, "uschema", "dbo", &mut self.schema, &schemas, 320.0);
                            ui.end_row();
                        });
                    }
                    1 => {
                        ui.label(RichText::new("Schemas owned by this user").weak());
                        for (s, on) in &mut self.owned {
                            ui.checkbox(on, s.as_str());
                        }
                    }
                    2 => {
                        ui.label(RichText::new("Database role membership").weak());
                        for (r, on) in &mut self.roles {
                            ui.checkbox(on, r.as_str());
                        }
                    }
                    _ => self.perms.ui(ui, "uperms"),
                });
                let b = buttons(ui, cx.ready && !self.apply.busy, "OK", &self.apply.status);
                if b.script || b.apply {
                    save = Some(b.apply);
                }
            });
        });
        if let Some(apply) = save {
            match self.script() {
                Err(e) => self.apply.status = format!("Error: {e}"),
                Ok(s) if apply => self.apply.run(cx, s),
                Ok(s) if s.is_empty() => self.apply.status = "Nothing changed.".into(),
                Ok(s) => cx.script(Some(&self.db), s, &format!("User {}.sql", self.name.trim())),
            }
        }
    }
}

// ====================================================================== roles (database or server)

pub struct RoleProps {
    /// Empty for a server role.
    pub db: String,
    pub orig_name: Option<String>,
    pub page: usize,
    pub name: String,
    pub owner: String,
    orig_owner: String,
    pub fixed: bool,
    pub members: Vec<(String, bool)>,
    pub added: Vec<String>,
    candidates: Vec<String>,
    pick: String,
    pub perms: Perms,
    apply: Apply,
}

impl RoleProps {
    pub fn new(db: &str, name: Option<&str>) -> Self {
        RoleProps {
            db: db.into(),
            orig_name: name.map(str::to_string),
            page: 0,
            name: name.unwrap_or_default().into(),
            owner: if db.is_empty() { String::new() } else { "dbo".into() },
            orig_owner: String::new(),
            fixed: false,
            members: Vec::new(),
            added: Vec::new(),
            candidates: Vec::new(),
            pick: String::new(),
            perms: Perms::for_principal(),
            apply: Apply::default(),
        }
    }
    fn server(&self) -> bool {
        self.db.is_empty()
    }

    fn load(&mut self, cx: &mut Cx) {
        let n = lit(self.orig_name.as_deref().unwrap_or(""));
        if self.server() {
            if self.orig_name.is_some() {
                cx.run("role", format!("SELECT r.name, ISNULL(SUSER_NAME(r.owning_principal_id), N''), CAST(r.is_fixed_role AS int) FROM sys.server_principals r WHERE r.name = {n} AND r.type = 'R'"));
                cx.run("members", format!("SELECT m.name FROM sys.server_role_members rm JOIN sys.server_principals m ON m.principal_id = rm.member_principal_id WHERE rm.role_principal_id = SUSER_ID({n}) ORDER BY m.name"));
            }
            cx.run("candidates", "SELECT name FROM sys.server_principals WHERE type IN ('S','U','G','R') AND name NOT LIKE N'##%' AND name <> N'public' ORDER BY name");
            return;
        }
        let u = format!("USE {};\n", quote(&self.db));
        if self.orig_name.is_some() {
            cx.run("role", format!("{u}SELECT r.name, ISNULL(USER_NAME(r.owning_principal_id), N''), CAST(r.is_fixed_role AS int) FROM sys.database_principals r WHERE r.name = {n} AND r.type = 'R'"));
            cx.run("members", format!("{u}SELECT m.name FROM sys.database_role_members rm JOIN sys.database_principals m ON m.principal_id = rm.member_principal_id WHERE rm.role_principal_id = DATABASE_PRINCIPAL_ID({n}) ORDER BY m.name"));
            cx.run("perms", format!("{u}{}", self.perms.load_sql(self.orig_name.as_deref().unwrap_or(""))));
        }
        cx.run(
            "candidates",
            format!("{u}SELECT name FROM sys.database_principals WHERE (type IN ('S','U','G','E','X','C','K') OR (type = 'R' AND is_fixed_role = 0)) AND name NOT IN (N'sys', N'INFORMATION_SCHEMA', N'public', N'guest') ORDER BY name"),
        );
        cx.run("lists", format!("{u}{}", Perms::LISTS_SQL));
    }

    pub fn script(&self) -> Result<String, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Enter a role name.".into());
        }
        let q = quote(name);
        let kw = if self.server() { "SERVER ROLE" } else { "ROLE" };
        let mut s = Vec::new();
        match &self.orig_name {
            None => {
                let auth = if self.owner.trim().is_empty() { String::new() } else { format!(" AUTHORIZATION {}", quote(self.owner.trim())) };
                s.push(format!("CREATE {kw} {q}{auth}"));
            }
            Some(old) => {
                if old != name {
                    s.push(format!("ALTER {kw} {} WITH NAME = {q}", quote(old)));
                }
                if self.owner.trim() != self.orig_owner && !self.owner.trim().is_empty() && !self.fixed {
                    s.push(format!("ALTER AUTHORIZATION ON {kw}::{q} TO {}", quote(self.owner.trim())));
                }
            }
        }
        for (m, keep) in &self.members {
            if !keep {
                s.push(format!("ALTER {kw} {q} DROP MEMBER {}", quote(m)));
            }
        }
        for m in &self.added {
            s.push(format!("ALTER {kw} {q} ADD MEMBER {}", quote(m)));
        }
        if !self.server() {
            s.extend(self.perms.script(name));
        }
        if s.is_empty() {
            return Ok(String::new());
        }
        let db = if self.server() { "master" } else { &self.db };
        Ok(format!("USE {}\nGO\n{}", quote(db), go(&s)))
    }
}

impl Page for RoleProps {
    fn title(&self) -> String {
        let what = if self.server() { "Server Role".to_string() } else { format!("Database Role ({})", self.db) };
        match &self.orig_name {
            Some(n) => format!("{what} – {n}"),
            None => format!("{what} – New"),
        }
    }
    fn start(&mut self, cx: &mut Cx) {
        self.load(cx);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        let set = d.set(0);
        match d.tag.as_str() {
            "role" if !set.rows.is_empty() => {
                self.name = set.cell(0, 0).to_string();
                self.owner = set.cell(0, 1).to_string();
                self.orig_owner = self.owner.clone();
                self.fixed = set.cell(0, 2) == "1";
            }
            "members" => {
                self.members = col(&set, 0).into_iter().map(|m| (m, true)).collect();
                self.added.clear();
            }
            "candidates" => self.candidates = col(&set, 0),
            "lists" => self.perms.take_lists(&d.sets),
            "perms" => self.perms.take(&set),
            "apply" => {
                if self.apply.done(&d) {
                    self.orig_name = Some(self.name.trim().to_string());
                    self.load(cx);
                    cx.out.push(TaskOut::RefreshTree);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        let mut save = None;
        let pages: &[&str] = if self.server() { &["General", "Members"] } else { &["General", "Members", "Securables"] };
        ui.horizontal_top(|ui| {
            page_list(ui, pages, &mut self.page);
            ui.separator();
            ui.vertical(|ui| {
                let h = ui.available_height() - 50.0;
                egui::ScrollArea::vertical().id_salt("roleprops").max_height(h.max(100.0)).show(ui, |ui| match self.page {
                    0 => {
                        egui::Grid::new("rgen").num_columns(2).show(ui, |ui| {
                            ui.label("Role name");
                            ui.add_enabled_ui(!self.fixed, |ui| ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.name)));
                            ui.end_row();
                            ui.label("Owner");
                            ui.add_enabled_ui(!self.fixed, |ui| ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.owner)));
                            ui.end_row();
                        });
                        if self.fixed {
                            ui.label(RichText::new("This is a built-in role; only its members can be changed.").weak());
                        }
                    }
                    1 => {
                        ui.label(RichText::new("Members of this role (untick to remove)").weak());
                        for (m, keep) in &mut self.members {
                            ui.checkbox(keep, m.as_str());
                        }
                        let mut remove = None;
                        for (i, m) in self.added.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("{m} (new)")).italics());
                                if ui.small_button("Remove").clicked() {
                                    remove = Some(i);
                                }
                            });
                        }
                        if let Some(i) = remove {
                            self.added.remove(i);
                        }
                        ui.horizontal(|ui| {
                            let list: Vec<String> = self.candidates.iter().filter(|c| **c != self.name && !self.members.iter().any(|(m, _)| m == *c) && !self.added.contains(c)).cloned().collect();
                            combo(ui, "radd", "choose a member", &mut self.pick, &list, 320.0);
                            if ui.add_enabled(!self.pick.is_empty(), egui::Button::new("Add")).clicked() {
                                self.added.push(std::mem::take(&mut self.pick));
                            }
                        });
                    }
                    _ => self.perms.ui(ui, "rperms"),
                });
                let b = buttons(ui, cx.ready && !self.apply.busy, "OK", &self.apply.status);
                if b.script || b.apply {
                    save = Some(b.apply);
                }
            });
        });
        if let Some(apply) = save {
            match self.script() {
                Err(e) => self.apply.status = format!("Error: {e}"),
                Ok(s) if apply => self.apply.run(cx, s),
                Ok(s) if s.is_empty() => self.apply.status = "Nothing changed.".into(),
                Ok(s) => {
                    let db = if self.db.is_empty() { "master".to_string() } else { self.db.clone() };
                    cx.script(Some(&db), s, &format!("Role {}.sql", self.name.trim()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rs(cols: &[&str], rows: &[&[&str]]) -> ResultSet {
        ResultSet {
            columns: cols.iter().map(|c| c.to_string()).collect(),
            types: Vec::new(),
            rows: rows.iter().map(|r| r.iter().map(|v| if v.is_empty() { None } else { Some(v.to_string()) }).collect()).collect(),
            truncated: false,
        }
    }

    #[test]
    fn server_settings_turn_on_advanced_options_when_needed() {
        let mut p = ServerProps::new();
        p.take_config(&rs(
            &["n", "v", "u", "min", "max", "d", "a", "desc"],
            &[&["max server memory (MB)", "2147483647", "2147483647", "128", "2147483647", "1", "1", "x"], &["show advanced options", "0", "0", "0", "1", "1", "0", "x"]],
        ));
        assert_eq!(p.script().unwrap(), "");
        p.config[0].edit = "8192".into();
        let s = p.script().unwrap();
        assert!(s.starts_with("EXEC sys.sp_configure N'show advanced options', N'1';"));
        assert!(s.contains("EXEC sys.sp_configure N'max server memory (MB)', N'8192';"));
        p.config[0].edit = "12".into();
        assert!(p.script().is_err(), "below the minimum");
    }

    #[test]
    fn database_options_become_alter_database() {
        let mut p = DatabaseProps::new("Sales");
        p.take_db(&rs(
            &["Name", "Status", "Owner", "Date Created", "Collation", "r", "c", "pv", "ac", "as", "acs", "aus", "ro", "acc", "rcsi", "snap", "Number of Users", "Size (MB)", "Space Available (MB)"],
            &[&["Sales", "ONLINE", "sa", "2024-01-01", "Latin1", "FULL", "150", "CHECKSUM", "0", "0", "1", "1", "0", "MULTI_USER", "0", "OFF", "3", "100", "20"]],
        ));
        p.take_files(&rs(&["n", "t", "g", "s", "u", "gr", "p"], &[&["Sales", "ROWS", "PRIMARY", "64", "10", "64 MB", "/d/Sales.mdf"]]));
        assert_eq!(p.script().unwrap(), "");
        p.opts.recovery = "SIMPLE".into();
        p.opts.rcsi = true;
        p.opts.qs_mode = "READ_WRITE".into();
        p.orig.qs_mode = "OFF".into();
        p.opts.qs_max_mb = "500".into();
        p.opts.qs_capture = "AUTO".into();
        p.opts.qs_stale_days = "30".into();
        p.files[0].new_size = "128".into();
        let s = p.script().unwrap();
        assert!(s.contains("ALTER DATABASE [Sales] SET RECOVERY SIMPLE WITH NO_WAIT"));
        assert!(s.contains("ALTER DATABASE [Sales] SET READ_COMMITTED_SNAPSHOT ON WITH NO_WAIT"));
        assert!(s.contains("ALTER DATABASE [Sales] SET QUERY_STORE = ON"));
        assert!(s.contains("OPERATION_MODE = READ_WRITE, MAX_STORAGE_SIZE_MB = 500"));
        assert!(s.contains("MODIFY FILE (NAME = N'Sales', SIZE = 128MB)"));
    }

    #[test]
    fn new_login_with_roles_and_mapping() {
        let mut p = LoginProps::new(None);
        p.server_roles = vec![("dbcreator".into(), false), ("sysadmin".into(), false)];
        p.mapping = vec![Mapping { db: "Sales".into(), mapped: false, user: String::new(), schema: String::new(), roles: vec![] }];
        p.orig = Some(p.snapshot());
        p.name = "app".into();
        p.password = "pw1".into();
        p.confirm = "pw2".into();
        assert!(p.script().is_err(), "passwords differ");
        p.confirm = "pw1".into();
        p.server_roles[0].1 = true;
        p.mapping[0].mapped = true;
        p.mapping[0].roles = vec!["db_datareader".into()];
        let s = p.script().unwrap();
        assert!(s.contains("CREATE LOGIN [app] WITH PASSWORD = N'pw1', DEFAULT_DATABASE = [master], CHECK_EXPIRATION = OFF, CHECK_POLICY = ON"));
        assert!(s.contains("ALTER SERVER ROLE [dbcreator] ADD MEMBER [app]"));
        assert!(s.contains("USE [Sales]\nGO\nCREATE USER [app] FOR LOGIN [app]\nGO\nALTER ROLE [db_datareader] ADD MEMBER [app]"));
    }

    #[test]
    fn editing_a_login_only_scripts_changes() {
        let mut p = LoginProps::new(Some("app"));
        p.take_login(&rs(&["a"; 9], &[&["app", "S", "0", "master", "us_english", "1", "0", "0", "0"]]));
        p.take_mapping(&rs(&["a"; 4], &[&["Sales", "app", "dbo", "db_datareader,db_datawriter"], &["Hr", "", "", ""]]));
        p.orig = Some(p.snapshot());
        assert_eq!(p.script().unwrap(), "");
        p.enabled = false;
        p.mapping[0].roles.retain(|r| r != "db_datawriter");
        p.mapping[1].mapped = true;
        p.mapping[1].user = "app".into();
        let s = p.script().unwrap();
        assert!(s.contains("ALTER LOGIN [app] DISABLE"));
        assert!(s.contains("ALTER ROLE [db_datawriter] DROP MEMBER [app]"));
        assert!(s.contains("USE [Hr]\nGO\nCREATE USER [app] FOR LOGIN [app]"));
        assert!(!s.contains("PASSWORD"));
    }

    #[test]
    fn user_and_role_scripts() {
        let mut u = UserProps::new("Sales", None);
        u.name = "report".into();
        u.kind = 1;
        u.roles = vec![("db_datareader".into(), true)];
        let s = u.script().unwrap();
        assert!(s.contains("CREATE USER [report] WITHOUT LOGIN WITH DEFAULT_SCHEMA = [dbo]"));
        assert!(s.contains("ALTER ROLE [db_datareader] ADD MEMBER [report]"));

        let mut r = RoleProps::new("Sales", Some("readers"));
        r.name = "readers".into();
        r.members = vec![("bob".into(), false), ("amy".into(), true)];
        r.added = vec!["carl".into()];
        let s = r.script().unwrap();
        assert!(s.contains("ALTER ROLE [readers] DROP MEMBER [bob]"));
        assert!(s.contains("ALTER ROLE [readers] ADD MEMBER [carl]"));
        assert!(!s.contains("[amy]"));

        let mut sr = RoleProps::new("", Some("sysadmin"));
        sr.name = "sysadmin".into();
        sr.fixed = true;
        sr.added = vec!["ops".into()];
        assert!(sr.script().unwrap().contains("ALTER SERVER ROLE [sysadmin] ADD MEMBER [ops]"));
    }
}
