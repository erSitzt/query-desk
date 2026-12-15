//! Profiler: a live trace built on Extended Events (the modern replacement for SQL Trace).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use crate::db::{lit, Cmd, ConnInfo, Reply, ResultSet, Session};
use crate::grid;

pub const PROFILER_APP: &str = "Query Desk Profiler";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PState {
    Idle,
    Starting,
    Running,
    Stopped,
}

#[derive(Clone)]
pub struct EventChoice {
    pub batches: bool,
    pub statements: bool,
    pub logins: bool,
    pub errors: bool,
    pub deadlocks: bool,
    pub exclude_self: bool,
}

pub enum ProfilerAction {
    OpenQuery(String, Option<String>),
    Copy(String),
}

pub struct Profiler {
    pub uid: usize,
    pub server_uid: usize,
    pub info: ConnInfo,
    session: Option<Session>,
    ready: bool,
    pub error: Option<String>,
    pub state: PState,
    xe_name: String,
    events: ResultSet,
    choice: EventChoice,
    f_db: String,
    f_login: String,
    f_app: String,
    f_text: String,
    f_min_ms: u64,
    sel: Option<(usize, usize)>,
    autoscroll: bool,
    last_ts: String,
    seen: HashSet<String>,
    start_id: Option<u64>,
    poll_id: Option<u64>,
    last_poll: Option<Instant>,
    next_id: u64,
    max_events: usize,
    dropped: usize,
}

const COLUMNS: [&str; 13] = [
    "EventClass",
    "TextData",
    "ApplicationName",
    "LoginName",
    "CPU (ms)",
    "Reads",
    "Writes",
    "Duration (ms)",
    "SPID",
    "StartTime",
    "DatabaseName",
    "RowCounts",
    "HostName",
];

impl Profiler {
    pub fn new(uid: usize, server_uid: usize, info: ConnInfo, ctx: &egui::Context) -> Self {
        let c = ctx.clone();
        let session = Session::start(info.clone(), Some("master".into()), PROFILER_APP, move || c.request_repaint());
        let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();
        Profiler {
            uid,
            server_uid,
            info,
            session: Some(session),
            ready: false,
            error: None,
            state: PState::Idle,
            xe_name: format!("QueryDesk_Profiler_{stamp}_{uid}"),
            events: ResultSet {
                columns: COLUMNS.iter().map(|s| s.to_string()).collect(),
                types: Vec::new(),
                rows: Vec::new(),
                truncated: false,
            },
            choice: EventChoice { batches: true, statements: false, logins: true, errors: true, deadlocks: true, exclude_self: true },
            f_db: String::new(),
            f_login: String::new(),
            f_app: String::new(),
            f_text: String::new(),
            f_min_ms: 0,
            sel: None,
            autoscroll: true,
            last_ts: "1900-01-01".into(),
            seen: HashSet::new(),
            start_id: None,
            poll_id: None,
            last_poll: None,
            next_id: 1,
            max_events: 20_000,
            dropped: 0,
        }
    }

    pub fn title(&self) -> String {
        format!("Profiler – {}", self.info.server)
    }

    fn run(&mut self, batches: Vec<String>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(s) = &self.session {
            s.send(Cmd::Run { id, batches, max_rows: 50_000 });
        }
        id
    }

    fn create_sql(&self) -> String {
        let name = &self.xe_name;
        let actions = "ACTION(sqlserver.client_app_name, sqlserver.client_hostname, sqlserver.database_name, sqlserver.server_principal_name, sqlserver.session_id)";
        let not_self = if self.choice.exclude_self {
            format!(" AND [sqlserver].[client_app_name] <> {}", lit(PROFILER_APP))
        } else {
            String::new()
        };
        let mut evs: Vec<String> = Vec::new();
        let user = format!("WHERE ([sqlserver].[is_system] = 0{not_self})");
        if self.choice.batches {
            evs.push(format!("ADD EVENT sqlserver.sql_batch_completed({actions} {user})"));
            evs.push(format!("ADD EVENT sqlserver.rpc_completed({actions} {user})"));
            evs.push(format!("ADD EVENT sqlserver.attention({actions} {user})"));
        }
        if self.choice.statements {
            evs.push(format!("ADD EVENT sqlserver.sql_statement_completed({actions} {user})"));
            evs.push(format!("ADD EVENT sqlserver.sp_statement_completed({actions} {user})"));
        }
        if self.choice.logins {
            evs.push(format!("ADD EVENT sqlserver.login({actions} {user})"));
            evs.push(format!("ADD EVENT sqlserver.logout({actions} {user})"));
        }
        if self.choice.errors {
            evs.push(format!("ADD EVENT sqlserver.error_reported({actions} WHERE ([severity] >= 11{not_self}))"));
        }
        if self.choice.deadlocks {
            evs.push("ADD EVENT sqlserver.xml_deadlock_report".into());
        }
        if evs.is_empty() {
            evs.push(format!("ADD EVENT sqlserver.sql_batch_completed({actions} {user})"));
        }
        format!(
            "CREATE EVENT SESSION [{name}] ON SERVER\n{}\nADD TARGET package0.ring_buffer(SET max_events_limit = 5000, max_memory = 16384)\n\
             WITH (MAX_DISPATCH_LATENCY = 1 SECONDS, EVENT_RETENTION_MODE = ALLOW_SINGLE_EVENT_LOSS, STARTUP_STATE = OFF)",
            evs.join(",\n")
        )
    }

    pub fn start(&mut self) {
        if !self.ready {
            return;
        }
        let name = &self.xe_name;
        let drop = format!("IF EXISTS (SELECT 1 FROM sys.server_event_sessions WHERE name = {0}) DROP EVENT SESSION [{1}] ON SERVER", lit(name), name);
        // Tidy up stopped traces left behind by earlier runs of this app.
        let tidy = "DECLARE @n sysname, @s nvarchar(max) = N''; \
            SELECT @s = @s + N'DROP EVENT SESSION ' + QUOTENAME(name) + N' ON SERVER; ' FROM sys.server_event_sessions \
            WHERE name LIKE N'QueryDesk[_]Profiler[_]%' AND name NOT IN (SELECT name FROM sys.dm_xe_sessions); \
            IF @s <> N'' EXEC (@s);"
            .to_string();
        let start = format!("ALTER EVENT SESSION [{name}] ON SERVER STATE = START");
        self.last_ts = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
        self.seen.clear();
        self.error = None;
        let batches = vec![tidy, drop, self.create_sql(), start];
        self.start_id = Some(self.run(batches));
        self.state = PState::Starting;
    }

    pub fn stop_sql(&self) -> Vec<String> {
        let name = &self.xe_name;
        vec![
            format!("IF EXISTS (SELECT 1 FROM sys.dm_xe_sessions WHERE name = {0}) ALTER EVENT SESSION [{1}] ON SERVER STATE = STOP", lit(name), name),
            format!("IF EXISTS (SELECT 1 FROM sys.server_event_sessions WHERE name = {0}) DROP EVENT SESSION [{1}] ON SERVER", lit(name), name),
        ]
    }

    pub fn stop(&mut self) {
        if matches!(self.state, PState::Running | PState::Starting) {
            let b = self.stop_sql();
            self.run(b);
            self.state = PState::Stopped;
            self.poll_id = None;
        }
    }

    fn poll_sql(&self) -> String {
        format!(
            "DECLARE @x xml = (SELECT TOP (1) CAST(t.target_data AS xml) FROM sys.dm_xe_session_targets t \
               JOIN sys.dm_xe_sessions s ON s.address = t.event_session_address \
               WHERE s.name = {name} AND t.target_name = N'ring_buffer'); \
             SELECT ev.value('@name','nvarchar(64)') AS n, \
               CONVERT(nvarchar(40), ev.value('@timestamp','datetime2(7)'), 121) AS ts, \
               COALESCE(ev.value('(data[@name=\"batch_text\"]/value)[1]','nvarchar(max)'), \
                        ev.value('(data[@name=\"statement\"]/value)[1]','nvarchar(max)'), \
                        ev.value('(data[@name=\"message\"]/value)[1]','nvarchar(max)'), \
                        CAST(ev.query('(data[@name=\"xml_report\"]/value/*)[1]') AS nvarchar(max))) AS txt, \
               ev.value('(action[@name=\"client_app_name\"]/value)[1]','nvarchar(256)') AS app, \
               ev.value('(action[@name=\"server_principal_name\"]/value)[1]','nvarchar(256)') AS login, \
               ev.value('(data[@name=\"cpu_time\"]/value)[1]','bigint') / 1000 AS cpu, \
               ev.value('(data[@name=\"logical_reads\"]/value)[1]','bigint') AS reads, \
               ev.value('(data[@name=\"writes\"]/value)[1]','bigint') AS writes, \
               ev.value('(data[@name=\"duration\"]/value)[1]','bigint') AS dur_us, \
               ev.value('(action[@name=\"session_id\"]/value)[1]','int') AS spid, \
               ev.value('(action[@name=\"database_name\"]/value)[1]','nvarchar(256)') AS db, \
               ev.value('(data[@name=\"row_count\"]/value)[1]','bigint') AS row_count, \
               ev.value('(action[@name=\"client_hostname\"]/value)[1]','nvarchar(256)') AS host \
             FROM @x.nodes('/RingBufferTarget/event') q(ev) \
             WHERE ev.value('@timestamp','datetime2(7)') >= {last} ORDER BY ts",
            name = lit(&self.xe_name),
            last = lit(&self.last_ts)
        )
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        let mut sets = Vec::new();
        let mut errs: Vec<(u64, String)> = Vec::new();
        let mut finished = Vec::new();
        if let Some(s) = &self.session {
            while let Ok(r) = s.rx.try_recv() {
                match r {
                    Reply::Connected { .. } => self.ready = true,
                    Reply::ConnectFailed(e) | Reply::Lost(e) => {
                        self.error = Some(e);
                        self.ready = false;
                        self.state = PState::Stopped;
                    }
                    Reply::Results { id, set } => sets.push((id, set)),
                    Reply::Message { id, text, error: true } => errs.push((id, text)),
                    Reply::Message { .. } => {}
                    Reply::Finished { id, .. } => finished.push(id),
                }
            }
        }
        for (id, e) in errs {
            if Some(id) == self.start_id {
                self.error = Some(e);
            } else if Some(id) == self.poll_id && self.state == PState::Running {
                self.error = Some(e);
            }
        }
        for (id, set) in sets {
            if Some(id) == self.poll_id {
                self.ingest(set);
            }
        }
        for id in finished {
            if Some(id) == self.start_id {
                self.start_id = None;
                if self.error.is_none() {
                    self.state = PState::Running;
                } else {
                    self.state = PState::Stopped;
                    let b = self.stop_sql();
                    self.run(b);
                }
            }
            if Some(id) == self.poll_id {
                self.poll_id = None;
            }
        }
        if self.state == PState::Running && self.poll_id.is_none() && self.last_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(1000)) {
            self.last_poll = Some(Instant::now());
            let sql = self.poll_sql();
            self.poll_id = Some(self.run(vec![sql]));
        }
        if matches!(self.state, PState::Running | PState::Starting) || !self.ready {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }

    fn ingest(&mut self, set: ResultSet) {
        let lower = |s: &str| s.to_lowercase();
        let (fdb, flogin, fapp, ftext) = (lower(&self.f_db), lower(&self.f_login), lower(&self.f_app), lower(&self.f_text));
        let mut newest = self.last_ts.clone();
        let mut new_seen = HashSet::new();
        for r in 0..set.rows.len() {
            let c = |i: usize| set.cell(r, i).to_string();
            let ts = c(1);
            let key = format!("{ts}|{}|{}|{}", c(0), c(9), c(2).chars().take(80).collect::<String>());
            if self.seen.contains(&key) {
                continue;
            }
            if ts > newest {
                newest = ts.clone();
                new_seen.clear();
            }
            if ts == newest {
                new_seen.insert(key);
            }
            let dur_us: f64 = c(8).parse().unwrap_or(0.0);
            let dur_ms = dur_us / 1000.0;
            if self.f_min_ms > 0 && dur_ms < self.f_min_ms as f64 {
                continue;
            }
            if (!fdb.is_empty() && !lower(&c(10)).contains(&fdb))
                || (!flogin.is_empty() && !lower(&c(4)).contains(&flogin))
                || (!fapp.is_empty() && !lower(&c(3)).contains(&fapp))
                || (!ftext.is_empty() && !lower(&c(2)).contains(&ftext))
            {
                continue;
            }
            let start = local_start(&ts, dur_us);
            let class = event_class(&c(0)).to_string();
            let opt = |s: String| if s.is_empty() { None } else { Some(s) };
            let dur_txt = if set.cell(r, 8).is_empty() { None } else { Some(format!("{:.0}", dur_ms)) };
            self.events.rows.push(vec![
                Some(class),
                opt(c(2)),
                opt(c(3)),
                opt(c(4)),
                opt(c(5)),
                opt(c(6)),
                opt(c(7)),
                dur_txt,
                opt(c(9)),
                Some(start),
                opt(c(10)),
                opt(c(11)),
                opt(c(12)),
            ]);
        }
        if newest != self.last_ts {
            self.seen = new_seen;
        } else {
            self.seen.extend(new_seen);
        }
        self.last_ts = newest;
        if self.events.rows.len() > self.max_events {
            let extra = self.events.rows.len() - self.max_events;
            self.events.rows.drain(0..extra);
            self.dropped += extra;
            self.sel = None;
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<ProfilerAction> {
        let mut action = None;
        let editable = !matches!(self.state, PState::Running | PState::Starting);
        ui.horizontal(|ui| {
            let (dot, txt) = match self.state {
                PState::Running => (Color32::from_rgb(0x2E, 0xA0, 0x4E), "Trace running"),
                PState::Starting => (Color32::from_rgb(0xD0, 0x90, 0x10), "Starting…"),
                PState::Stopped => (Color32::from_rgb(0xB0, 0x3A, 0x3A), "Trace stopped"),
                PState::Idle => (Color32::GRAY, "Ready to start"),
            };
            ui.label(RichText::new(self.title()).size(16.0).strong());
            ui.separator();
            ui.label(RichText::new("●").color(dot));
            ui.label(txt);
            ui.separator();
            let can_start = self.ready && editable;
            let start_btn = egui::Button::new(RichText::new("▶ Start").color(Color32::WHITE).strong()).fill(Color32::from_rgb(0x2E, 0x8B, 0x3E));
            if ui.add_enabled(can_start, start_btn).clicked() {
                self.start();
            }
            if ui.add_enabled(!editable, egui::Button::new(RichText::new("■ Stop").color(Color32::from_rgb(0xC0, 0x30, 0x30)))).clicked() {
                self.stop();
            }
            if ui.button("Clear").clicked() {
                self.events.rows.clear();
                self.sel = None;
                self.dropped = 0;
            }
            ui.checkbox(&mut self.autoscroll, "Auto-scroll");
            ui.label(RichText::new(format!("{} events", self.events.rows.len())).weak());
            if !self.ready && self.error.is_none() {
                ui.spinner();
            }
        });
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(0xC0, 0x30, 0x30), e);
            if e.to_lowercase().contains("permission") {
                ui.label(RichText::new("A live trace needs the ALTER ANY EVENT SESSION permission on the server.").weak());
            }
        }
        egui::CollapsingHeader::new("Trace properties: events and filters").id_salt(("pf_props", self.uid)).default_open(self.state == PState::Idle).show(ui, |ui| {
            ui.add_enabled_ui(editable, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Events:").strong());
                    ui.checkbox(&mut self.choice.batches, "Batches & RPC completed");
                    ui.checkbox(&mut self.choice.statements, "Statements completed");
                    ui.checkbox(&mut self.choice.logins, "Logins / logouts");
                    ui.checkbox(&mut self.choice.errors, "Errors (severity ≥ 11)");
                    ui.checkbox(&mut self.choice.deadlocks, "Deadlock graphs");
                    ui.checkbox(&mut self.choice.exclude_self, "Hide this trace's own queries");
                });
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Show only:").strong());
                ui.label("Database");
                ui.add(egui::TextEdit::singleline(&mut self.f_db).desired_width(100.0));
                ui.label("Login");
                ui.add(egui::TextEdit::singleline(&mut self.f_login).desired_width(100.0));
                ui.label("Application");
                ui.add(egui::TextEdit::singleline(&mut self.f_app).desired_width(110.0));
                ui.label("Text contains");
                ui.add(egui::TextEdit::singleline(&mut self.f_text).desired_width(140.0));
                ui.label("Min duration");
                ui.add(egui::DragValue::new(&mut self.f_min_ms).suffix(" ms").range(0..=3_600_000));
            });
            ui.label(RichText::new("Filters apply to events as they arrive. Uses Extended Events; Azure SQL Database isn't supported.").weak().small());
        });
        ui.separator();

        let avail = ui.available_height();
        let detail_h = 130.0;
        let grid_h = (avail - detail_h - 10.0).max(120.0);
        let set = &self.events;
        let mut copy = None;
        let mut open = None;
        ui.push_id(("pf_grid_wrap", self.uid), |ui| {
            ui.set_height(grid_h);
            let out = grid::show(
                ui,
                egui::Id::unique(("pf_grid", self.uid)),
                set,
                grid_h,
                self.sel,
                &grid::GridOpts { row_select: true, stick_to_bottom: self.autoscroll, row_numbers: true },
                &mut |ui, r, c| {
                    if ui.button("Open TextData in Query Window").clicked() {
                        open = Some((set.cell(r, 1).to_string(), set.cell(r, 10).to_string()));
                        ui.close();
                    }
                    ui.separator();
                    if let Some(t) = grid::copy_menu(ui, set, r, c) {
                        copy = Some(t);
                    }
                },
            );
            if let Some(c) = out.clicked {
                self.sel = Some(c);
                self.autoscroll = false;
            }
            if let Some((r, _)) = out.double_clicked {
                open = Some((set.cell(r, 1).to_string(), set.cell(r, 10).to_string()));
            }
        });
        ui.separator();
        let text = self.sel.map(|(r, _)| self.events.cell(r, 1).to_string()).unwrap_or_default();
        egui::ScrollArea::vertical().id_salt(("pf_detail", self.uid)).max_height(detail_h).show(ui, |ui| {
            if text.is_empty() {
                ui.label(RichText::new("Select an event to see its full text.").weak());
            } else {
                let mut t = text.clone();
                ui.add(egui::TextEdit::multiline(&mut t).code_editor().desired_width(f32::INFINITY));
            }
        });
        if let Some((q, db)) = open {
            action = Some(ProfilerAction::OpenQuery(q, Some(db).filter(|d| !d.is_empty())));
        }
        if let Some(c) = copy {
            action = Some(ProfilerAction::Copy(c));
        }
        action
    }

    /// Stop the trace on the server when the window closes.
    pub fn shutdown(&mut self) {
        self.stop();
    }
}

impl Drop for Profiler {
    fn drop(&mut self) {
        self.stop();
    }
}

fn event_class(n: &str) -> &str {
    match n {
        "sql_batch_completed" => "SQL:BatchCompleted",
        "rpc_completed" => "RPC:Completed",
        "sql_statement_completed" => "SQL:StmtCompleted",
        "sp_statement_completed" => "SP:StmtCompleted",
        "login" => "Audit Login",
        "logout" => "Audit Logout",
        "error_reported" => "User Error Message",
        "xml_deadlock_report" => "Deadlock graph",
        "attention" => "Attention",
        other => other,
    }
}

/// The event's end timestamp is UTC; show the start time in local time.
fn local_start(ts_utc: &str, dur_us: f64) -> String {
    match chrono::NaiveDateTime::parse_from_str(ts_utc, "%Y-%m-%d %H:%M:%S%.f") {
        Ok(t) => {
            let start = t - chrono::Duration::microseconds(dur_us as i64);
            let local = chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(start, chrono::Utc).with_timezone(&chrono::Local);
            local.format("%Y-%m-%d %H:%M:%S%.3f").to_string()
        }
        Err(_) => ts_utc.to_string(),
    }
}


#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::db::live_tests::{connect, live_info, run};

    #[test]
    #[ignore]
    fn live_profiler_trace() {
        let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
        let ctx = egui::Context::default();
        let mut p = Profiler::new(1, 1, info.clone(), &ctx);
        let t0 = Instant::now();
        while !p.ready {
            p.tick(&ctx);
            assert!(p.error.is_none(), "{:?}", p.error);
            assert!(t0.elapsed() < Duration::from_secs(30), "no connection");
            std::thread::sleep(Duration::from_millis(50));
        }
        p.start();
        while p.state != PState::Running {
            p.tick(&ctx);
            assert!(p.error.is_none(), "start failed: {:?}", p.error);
            assert!(t0.elapsed() < Duration::from_secs(40), "trace did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        // Some traffic from another connection for the trace to see.
        let other = connect(&info, None);
        for i in 0..3 {
            let _ = run(&other, 100 + i, &format!("SELECT {i} AS querydesk_profiler_probe"));
        }
        let t1 = Instant::now();
        while t1.elapsed() < Duration::from_secs(8) {
            p.tick(&ctx);
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(p.error.is_none(), "{:?}", p.error);
        let probe = (0..p.events.rows.len()).filter(|&r| p.events.rows[r].iter().any(|c| c.as_deref().is_some_and(|t| t.contains("querydesk_profiler_probe")))).count();
        eprintln!("events captured: {} (probe queries seen: {probe})", p.events.rows.len());
        assert!(probe >= 1, "the trace should see the probe queries");
        let name = p.xe_name.clone();
        p.stop();
        let t2 = Instant::now();
        while t2.elapsed() < Duration::from_secs(3) {
            p.tick(&ctx);
            std::thread::sleep(Duration::from_millis(100));
        }
        let (sets, _) = run(&other, 200, &format!("SELECT COUNT(*) FROM sys.server_event_sessions WHERE name = N'{name}'"));
        assert_eq!(sets[0].rows[0][0].as_deref(), Some("0"), "the trace should be removed from the server");
    }
}
