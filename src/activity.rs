//! Activity Monitor: live charts, processes, waits, file I/O and expensive queries.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Color32, RichText, Stroke};

use crate::db::{Cmd, ConnInfo, Reply, ResultSet, Session};
use crate::grid;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Section {
    Overview,
    Processes,
    Waits,
    FileIo,
    Expensive,
    Kill,
}

pub enum ActivityAction {
    OpenQuery(String, Option<String>),
    Copy(String),
}

pub struct Activity {
    pub uid: usize,
    pub server_uid: usize,
    pub info: ConnInfo,
    session: Option<Session>,
    pub ready: bool,
    pub error: Option<String>,
    pub interval: u64,
    pub paused: bool,
    last: Option<Instant>,
    inflight: HashMap<u64, Section>,
    next_id: u64,
    processes: ResultSet,
    waits: ResultSet,
    fileio: ResultSet,
    expensive: ResultSet,
    errors: HashMap<Section, String>,
    prev_counters: Option<(Instant, f64, f64)>,
    prev_waits: HashMap<String, f64>,
    prev_wait_at: Option<Instant>,
    history: VecDeque<[f32; 4]>,
    sel_proc: Option<(usize, usize)>,
    sel_exp: Option<(usize, usize)>,
    kill_confirm: Option<String>,
    updated: Option<chrono::DateTime<chrono::Local>>,
}

const HISTORY: usize = 60;

const OVERVIEW_SQL: &str = "SELECT \
 (SELECT TOP (1) x.value('(./Record/SchedulerMonitorEvent/SystemHealth/ProcessUtilization)[1]','int') \
    FROM (SELECT CAST(record AS xml) AS x, [timestamp] FROM sys.dm_os_ring_buffers \
          WHERE ring_buffer_type = N'RING_BUFFER_SCHEDULER_MONITOR' AND record LIKE N'%<SystemHealth>%') rb \
    ORDER BY rb.[timestamp] DESC) AS cpu, \
 (SELECT TOP (1) CAST(cntr_value AS bigint) FROM sys.dm_os_performance_counters WHERE counter_name = N'Batch Requests/sec') AS batches, \
 (SELECT COUNT(*) FROM sys.dm_os_waiting_tasks wt JOIN sys.dm_exec_sessions s ON s.session_id = wt.session_id WHERE s.is_user_process = 1) AS waiting, \
 (SELECT CAST(SUM(num_of_bytes_read + num_of_bytes_written) AS bigint) FROM sys.dm_io_virtual_file_stats(NULL, NULL)) AS io_bytes";

const PROCESSES_SQL: &str = "SELECT s.session_id AS [Session ID], s.login_name AS [Login], s.host_name AS [Host], \
 DB_NAME(COALESCE(r.database_id, s.database_id)) AS [Database], COALESCE(r.status, s.status) AS [Task State], \
 r.command AS [Command], s.program_name AS [Application], r.wait_time AS [Wait Time (ms)], r.wait_type AS [Wait Type], \
 NULLIF(r.blocking_session_id, 0) AS [Blocked By], \
 CASE WHEN EXISTS (SELECT 1 FROM sys.dm_exec_requests b WHERE b.blocking_session_id = s.session_id) \
      AND ISNULL(r.blocking_session_id, 0) = 0 THEN 1 END AS [Head Blocker], \
 s.cpu_time AS [CPU (ms)], CAST(s.memory_usage AS bigint) * 8 AS [Memory (KB)], s.reads + s.writes AS [I/O], \
 s.last_request_start_time AS [Last Request], t.text AS [Query] \
 FROM sys.dm_exec_sessions s LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id \
 OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) t WHERE s.is_user_process = 1 ORDER BY s.session_id";

const WAITS_SQL: &str = "SELECT TOP (20) wait_type AS [Wait Type], wait_time_ms AS [Wait Time (ms)], \
 waiting_tasks_count AS [Waiting Tasks], CAST(wait_time_ms * 1.0 / NULLIF(waiting_tasks_count, 0) AS decimal(18,1)) AS [Avg Wait (ms)] \
 FROM sys.dm_os_wait_stats WHERE wait_time_ms > 0 AND wait_type NOT LIKE N'%SLEEP%' AND wait_type NOT LIKE N'%IDLE%' \
 AND wait_type NOT LIKE N'%QUEUE%' AND wait_type NOT LIKE N'XE[_]%' AND wait_type NOT LIKE N'BROKER[_]%' \
 AND wait_type NOT LIKE N'HADR[_]%' AND wait_type NOT LIKE N'PREEMPTIVE[_]XE%' AND wait_type NOT LIKE N'SQLTRACE[_]%' \
 AND wait_type NOT IN (N'CHECKPOINT_QUEUE', N'DIRTY_PAGE_POLL', N'DISPATCHER_QUEUE_SEMAPHORE', N'FT_IFTS_SCHEDULER_IDLE_WAIT', \
 N'LOGMGR_QUEUE', N'REQUEST_FOR_DEADLOCK_SEARCH', N'WAITFOR', N'CLR_AUTO_EVENT', N'CLR_MANUAL_EVENT', N'SP_SERVER_DIAGNOSTICS_SLEEP', \
 N'ONDEMAND_TASK_QUEUE', N'PWAIT_EXTENSIBILITY_CLEANUP_TASK', N'QDS_PERSIST_TASK_MAIN_LOOP_SLEEP', N'QDS_ASYNC_QUEUE') \
 ORDER BY wait_time_ms DESC";

const FILEIO_SQL: &str = "SELECT DB_NAME(vfs.database_id) AS [Database], mf.name AS [File], mf.physical_name AS [Path], \
 CAST(vfs.num_of_bytes_read / 1048576.0 AS decimal(18,1)) AS [MB Read], CAST(vfs.num_of_bytes_written / 1048576.0 AS decimal(18,1)) AS [MB Written], \
 CAST(vfs.io_stall * 1.0 / NULLIF(vfs.num_of_reads + vfs.num_of_writes, 0) AS decimal(18,1)) AS [Avg Response (ms)] \
 FROM sys.dm_io_virtual_file_stats(NULL, NULL) vfs JOIN sys.master_files mf ON mf.database_id = vfs.database_id AND mf.file_id = vfs.file_id \
 ORDER BY vfs.io_stall DESC";

const EXPENSIVE_SQL: &str = "SELECT TOP (25) \
 SUBSTRING(t.text, (qs.statement_start_offset / 2) + 1, ((CASE qs.statement_end_offset WHEN -1 THEN DATALENGTH(t.text) ELSE qs.statement_end_offset END - qs.statement_start_offset) / 2) + 1) AS [Query], \
 qs.execution_count AS [Executions], qs.total_worker_time / 1000 / qs.execution_count AS [Avg CPU (ms)], \
 qs.total_elapsed_time / 1000 / qs.execution_count AS [Avg Duration (ms)], qs.total_logical_reads / qs.execution_count AS [Avg Logical Reads], \
 qs.total_logical_writes / qs.execution_count AS [Avg Writes], DB_NAME(t.dbid) AS [Database], qs.last_execution_time AS [Last Run] \
 FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) t ORDER BY qs.total_worker_time DESC";

impl Activity {
    pub fn new(uid: usize, server_uid: usize, info: ConnInfo, ctx: &egui::Context) -> Self {
        let c = ctx.clone();
        let session = Session::start(info.clone(), Some("master".into()), "Query Desk Activity Monitor", move || c.request_repaint());
        Activity {
            uid,
            server_uid,
            info,
            session: Some(session),
            ready: false,
            error: None,
            interval: 5,
            paused: false,
            last: None,
            inflight: HashMap::new(),
            next_id: 1,
            processes: ResultSet::default(),
            waits: ResultSet::default(),
            fileio: ResultSet::default(),
            expensive: ResultSet::default(),
            errors: HashMap::new(),
            prev_counters: None,
            prev_waits: HashMap::new(),
            prev_wait_at: None,
            history: VecDeque::new(),
            sel_proc: None,
            sel_exp: None,
            kill_confirm: None,
            updated: None,
        }
    }

    pub fn title(&self) -> String {
        format!("Activity Monitor – {}", self.info.server)
    }

    fn send(&mut self, section: Section, sql: &str) {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(s) = &self.session {
            if s.send(Cmd::Run { id, batches: vec![sql.to_string()], max_rows: 5000 }) {
                self.inflight.insert(id, section);
            }
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        let mut sets: Vec<(u64, ResultSet)> = Vec::new();
        let mut errs: Vec<(u64, String)> = Vec::new();
        let mut finished: Vec<u64> = Vec::new();
        if let Some(s) = &self.session {
            while let Ok(r) = s.rx.try_recv() {
                match r {
                    Reply::Connected { .. } => {
                        self.ready = true;
                    }
                    Reply::ConnectFailed(e) | Reply::Lost(e) => {
                        self.error = Some(e);
                        self.ready = false;
                    }
                    Reply::Results { id, set } => sets.push((id, set)),
                    Reply::Message { id, text, error: true } => errs.push((id, text)),
                    Reply::Message { .. } => {}
                    Reply::Finished { id, .. } => finished.push(id),
                }
            }
        }
        if self.error.is_some() && !self.ready {
            self.session = None;
        }
        for (id, set) in sets {
            let Some(sec) = self.inflight.get(&id).copied() else { continue };
            self.errors.remove(&sec);
            match sec {
                Section::Overview => self.take_overview(&set),
                Section::Processes => self.processes = set,
                Section::Waits => self.take_waits(set),
                Section::FileIo => self.fileio = set,
                Section::Expensive => self.expensive = set,
                Section::Kill => {}
            }
        }
        for (id, e) in errs {
            if let Some(sec) = self.inflight.get(&id).copied() {
                self.errors.insert(sec, e);
            }
        }
        for id in finished {
            if self.inflight.remove(&id) == Some(Section::Kill) {
                self.last = None; // refresh right away
            }
            if self.inflight.is_empty() {
                self.updated = Some(chrono::Local::now());
            }
        }

        let due = self.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(self.interval));
        if self.ready && !self.paused && self.inflight.is_empty() && due {
            self.last = Some(Instant::now());
            self.send(Section::Overview, OVERVIEW_SQL);
            self.send(Section::Processes, PROCESSES_SQL);
            self.send(Section::Waits, WAITS_SQL);
            self.send(Section::FileIo, FILEIO_SQL);
            self.send(Section::Expensive, EXPENSIVE_SQL);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn take_overview(&mut self, set: &ResultSet) {
        let num = |c: usize| set.cell(0, c).parse::<f64>().unwrap_or(0.0);
        let (cpu, batches, waiting, io) = (num(0), num(1), num(2), num(3));
        let now = Instant::now();
        let (batch_rate, io_rate) = match self.prev_counters {
            Some((t, b, i)) => {
                let dt = now.duration_since(t).as_secs_f64().max(0.001);
                (((batches - b) / dt).max(0.0), ((io - i) / dt / 1_048_576.0).max(0.0))
            }
            None => (0.0, 0.0),
        };
        self.prev_counters = Some((now, batches, io));
        self.history.push_back([cpu as f32, waiting as f32, io_rate as f32, batch_rate as f32]);
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
    }

    fn take_waits(&mut self, mut set: ResultSet) {
        let now = Instant::now();
        let dt = self.prev_wait_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        set.columns.insert(1, "Recent (ms/sec)".into());
        set.types.insert(1, "computed".into());
        for row in &mut set.rows {
            let name = row.first().cloned().flatten().unwrap_or_default();
            let total: f64 = row.get(1).cloned().flatten().and_then(|v| v.parse().ok()).unwrap_or(0.0);
            let recent = match (self.prev_waits.get(&name), dt > 0.0) {
                (Some(prev), true) => format!("{:.0}", ((total - prev) / dt).max(0.0)),
                _ => "–".into(),
            };
            self.prev_waits.insert(name, total);
            row.insert(1, Some(recent));
        }
        self.prev_wait_at = Some(now);
        self.waits = set;
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<ActivityAction> {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.title()).size(16.0).strong());
            ui.separator();
            ui.label("Refresh every");
            egui::ComboBox::from_id_salt(("am_int", self.uid)).width(70.0).selected_text(format!("{} s", self.interval)).show_ui(ui, |ui| {
                for s in [1u64, 2, 5, 10, 30, 60] {
                    ui.selectable_value(&mut self.interval, s, format!("{s} s"));
                }
            });
            let label = if self.paused { "Resume" } else { "Pause" };
            if ui.button(label).clicked() {
                self.paused = !self.paused;
            }
            if ui.button("⟳ Refresh now").clicked() {
                self.last = None;
            }
            if let Some(t) = self.updated {
                ui.label(RichText::new(format!("Updated {}", t.format("%H:%M:%S"))).weak());
            }
            if !self.ready && self.error.is_none() {
                ui.spinner();
                ui.label("Connecting…");
            }
        });
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(0xC0, 0x30, 0x30), format!("Activity Monitor could not connect: {e}"));
            return None;
        }
        ui.separator();

        egui::ScrollArea::vertical().id_salt(("am_scroll", self.uid)).auto_shrink([false, false]).show(ui, |ui| {
            let err_line = |ui: &mut egui::Ui, e: Option<&String>| {
                if let Some(e) = e {
                    ui.colored_label(Color32::from_rgb(0xC0, 0x30, 0x30), e);
                    if e.contains("VIEW SERVER STATE") || e.to_lowercase().contains("permission") {
                        ui.label(RichText::new("Activity Monitor needs the VIEW SERVER STATE permission.").weak());
                    }
                }
            };
            egui::CollapsingHeader::new(RichText::new("Overview").strong()).id_salt(("am_ov", self.uid)).default_open(true).show(ui, |ui| {
                err_line(ui, self.errors.get(&Section::Overview));
                let w = ((ui.available_width() - 30.0) / 4.0).max(160.0);
                ui.horizontal(|ui| {
                    let titles = ["% Processor Time (SQL Server)", "Waiting Tasks", "Database I/O (MB/sec)", "Batch Requests/sec"];
                    let colors = [
                        Color32::from_rgb(0x2E, 0x8B, 0x3E),
                        Color32::from_rgb(0x3D, 0x7E, 0xD8),
                        Color32::from_rgb(0xD9, 0x8B, 0x2B),
                        Color32::from_rgb(0x8E, 0x5C, 0xC8),
                    ];
                    for k in 0..4 {
                        let vals: Vec<f32> = self.history.iter().map(|h| h[k]).collect();
                        let fixed = if k == 0 { Some(100.0) } else { None };
                        chart(ui, titles[k], &vals, fixed, colors[k], vec2(w, 130.0));
                    }
                });
            });

            egui::CollapsingHeader::new(RichText::new(format!("Processes ({})", self.processes.rows.len())).strong())
                .id_salt(("am_proc", self.uid))
                .default_open(true)
                .show(ui, |ui| {
                    err_line(ui, self.errors.get(&Section::Processes));
                    let set = &self.processes;
                    let mut kill = None;
                    let mut open = None;
                    let mut copy = None;
                    let out = grid::show(ui, egui::Id::unique(("am_pgrid", self.uid)), set, 280.0, self.sel_proc, &grid::GridOpts { row_select: true, ..Default::default() }, &mut |ui, r, c| {
                        if ui.button("Kill Process").clicked() {
                            kill = Some(set.cell(r, 0).to_string());
                            ui.close();
                        }
                        if ui.button("Open Query in New Window").clicked() {
                            open = Some((set.cell(r, 15).to_string(), set.cell(r, 3).to_string()));
                            ui.close();
                        }
                        ui.separator();
                        if let Some(t) = grid::copy_menu(ui, set, r, c) {
                            copy = Some(t);
                        }
                    });
                    if let Some(c) = out.clicked {
                        self.sel_proc = Some(c);
                    }
                    if let Some(k) = kill {
                        self.kill_confirm = Some(k);
                    }
                    if let Some((q, db)) = open {
                        action = Some(ActivityAction::OpenQuery(q, Some(db).filter(|d| !d.is_empty())));
                    }
                    if let Some(c) = copy {
                        action = Some(ActivityAction::Copy(c));
                    }
                    if let Some((r, _)) = self.sel_proc {
                        let q = self.processes.cell(r, 15);
                        if !q.is_empty() {
                            ui.label(RichText::new(format!("Session {} – current statement:", self.processes.cell(r, 0))).weak());
                            let mut q = q.to_string();
                            ui.add(egui::TextEdit::multiline(&mut q).code_editor().desired_rows(3).desired_width(f32::INFINITY).interactive(true));
                        }
                    }
                });

            for (sec, title, salt) in [
                (Section::Waits, "Resource Waits", "am_w"),
                (Section::FileIo, "Data File I/O", "am_f"),
                (Section::Expensive, "Recent Expensive Queries", "am_e"),
            ] {
                egui::CollapsingHeader::new(RichText::new(title).strong()).id_salt((salt, self.uid)).default_open(sec == Section::Waits).show(ui, |ui| {
                    err_line(ui, self.errors.get(&sec));
                    let set = match sec {
                        Section::Waits => &self.waits,
                        Section::FileIo => &self.fileio,
                        _ => &self.expensive,
                    };
                    let sel = if sec == Section::Expensive { self.sel_exp } else { None };
                    let mut open = None;
                    let mut copy = None;
                    let out = grid::show(ui, egui::Id::unique((salt, "grid", self.uid)), set, 230.0, sel, &grid::GridOpts { row_select: true, ..Default::default() }, &mut |ui, r, c| {
                        if sec == Section::Expensive && ui.button("Open Query in New Window").clicked() {
                            open = Some((set.cell(r, 0).to_string(), set.cell(r, 6).to_string()));
                            ui.close();
                        }
                        if let Some(t) = grid::copy_menu(ui, set, r, c) {
                            copy = Some(t);
                        }
                    });
                    if sec == Section::Expensive {
                        if let Some(c) = out.clicked {
                            self.sel_exp = Some(c);
                        }
                        if let Some((r, _)) = out.double_clicked {
                            open = Some((set.cell(r, 0).to_string(), set.cell(r, 6).to_string()));
                        }
                    }
                    if let Some((q, db)) = open {
                        action = Some(ActivityAction::OpenQuery(q, Some(db).filter(|d| !d.is_empty())));
                    }
                    if let Some(c) = copy {
                        action = Some(ActivityAction::Copy(c));
                    }
                });
            }
        });

        if let Some(spid) = self.kill_confirm.clone() {
            let mut choice = None;
            egui::Modal::new(egui::Id::unique(("kill", self.uid))).show(ui.ctx(), |ui| {
                ui.set_width(360.0);
                ui.heading("Kill process?");
                ui.label(format!("Session {spid} will be disconnected and its open transaction rolled back."));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Kill Process").color(Color32::from_rgb(0xC0, 0x30, 0x30))).clicked() {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
            match choice {
                Some(true) => {
                    self.kill_confirm = None;
                    if let Ok(n) = spid.parse::<i64>() {
                        self.send(Section::Kill, &format!("KILL {n}"));
                    }
                }
                Some(false) => self.kill_confirm = None,
                None => {}
            }
        }
        action
    }
}

fn chart(ui: &mut egui::Ui, title: &str, vals: &[f32], fixed_max: Option<f32>, color: Color32, size: egui::Vec2) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(size.x);
        let last = vals.last().copied().unwrap_or(0.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).small());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(format!("{last:.0}")).strong().color(color));
            });
        });
        let (rect, _) = ui.allocate_exact_size(vec2(size.x, size.y - 30.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
        let grid_col = ui.visuals().widgets.noninteractive.bg_stroke.color;
        for i in 1..4 {
            let y = rect.top() + rect.height() * i as f32 / 4.0;
            p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(0.5, grid_col));
        }
        let max = fixed_max.unwrap_or_else(|| vals.iter().copied().fold(1.0, f32::max) * 1.2);
        if vals.len() >= 2 {
            let step = rect.width() / (HISTORY as f32 - 1.0);
            let start = rect.right() - step * (vals.len() as f32 - 1.0);
            let pts: Vec<egui::Pos2> = vals
                .iter()
                .enumerate()
                .map(|(i, v)| pos2(start + i as f32 * step, rect.bottom() - (v / max).clamp(0.0, 1.0) * rect.height()))
                .collect();
            let mut fill = pts.clone();
            fill.push(pos2(pts.last().unwrap().x, rect.bottom()));
            fill.push(pos2(pts[0].x, rect.bottom()));
            for w in pts.windows(2) {
                let quad = vec![w[0], w[1], pos2(w[1].x, rect.bottom()), pos2(w[0].x, rect.bottom())];
                p.add(egui::Shape::convex_polygon(quad, color.gamma_multiply(0.18), Stroke::NONE));
            }
            p.add(egui::Shape::line(pts, Stroke::new(1.6, color)));
        } else {
            p.text(rect.center(), egui::Align2::CENTER_CENTER, "collecting…", egui::FontId::proportional(11.0), ui.visuals().weak_text_color());
        }
        p.text(rect.left_top() + vec2(3.0, 2.0), egui::Align2::LEFT_TOP, format!("{max:.0}"), egui::FontId::proportional(9.0), ui.visuals().weak_text_color());
    });
}


#[cfg(test)]
mod live_tests {
    use super::*;

    #[test]
    #[ignore]
    fn live_activity_monitor() {
        let Some(info) = crate::db::live_tests::live_info() else { return eprintln!("QD_LIVE_* not set") };
        let ctx = egui::Context::default();
        let mut a = Activity::new(1, 1, info, &ctx);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(14) {
            a.tick(&ctx);
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(a.error.is_none(), "{:?}", a.error);
        assert!(a.errors.is_empty(), "section errors: {:?}", a.errors.values().collect::<Vec<_>>());
        eprintln!(
            "processes {} waits {} file io {} expensive {} history points {}",
            a.processes.rows.len(),
            a.waits.rows.len(),
            a.fileio.rows.len(),
            a.expensive.rows.len(),
            a.history.len()
        );
        assert!(!a.processes.rows.is_empty());
        assert!(a.history.len() >= 2, "overview should have refreshed at least twice");
    }
}
