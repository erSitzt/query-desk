//! SQL Server Agent: create and edit jobs (steps and schedules), and the
//! maintenance plan wizard, which builds Agent jobs from common tasks.

use eframe::egui::{self, RichText};

use crate::db::{lit, ResultSet};
use crate::perms::combo;
use crate::task::{buttons, page_list, Cx, Done, Page, TaskOut};

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub name: String,
    pub subsystem: String,
    pub database: String,
    pub command: String,
    /// 1 quit with success, 2 quit with failure, 3 go to the next step
    pub on_success: i32,
    pub on_fail: i32,
    pub retries: i32,
    pub retry_interval: i32,
}

impl Step {
    pub fn new(name: &str, db: &str, command: &str) -> Step {
        Step { name: name.into(), subsystem: "TSQL".into(), database: db.into(), command: command.into(), on_success: 3, on_fail: 2, retries: 0, retry_interval: 0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    pub id: Option<i64>,
    pub name: String,
    pub enabled: bool,
    /// 1 once, 4 daily, 8 weekly, 16 monthly, 64 when Agent starts
    pub freq: i32,
    /// every N days / weeks / months
    pub every: i32,
    /// weekly: bit mask Sun=1 Mon=2 Tue=4 Wed=8 Thu=16 Fri=32 Sat=64
    pub weekdays: i32,
    pub month_day: i32,
    /// 1 once at `start_time`, 4 every N minutes, 8 every N hours
    pub sub: i32,
    pub sub_every: i32,
    pub start_time: String,
    pub end_time: String,
    pub start_date: String,
}

impl Schedule {
    pub fn daily(name: &str, at: &str) -> Schedule {
        Schedule { id: None, name: name.into(), enabled: true, freq: 4, every: 1, weekdays: 2, month_day: 1, sub: 1, sub_every: 1, start_time: at.into(), end_time: "23:59:59".into(), start_date: chrono::Local::now().format("%Y-%m-%d").to_string() }
    }

    pub fn describe(&self) -> String {
        let when = match self.sub {
            4 => format!("every {} minute(s) between {} and {}", self.sub_every, self.start_time, self.end_time),
            8 => format!("every {} hour(s) between {} and {}", self.sub_every, self.start_time, self.end_time),
            _ => format!("at {}", self.start_time),
        };
        let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        match self.freq {
            1 => format!("Once on {} at {}", self.start_date, self.start_time),
            4 if self.every <= 1 => format!("Every day {when}"),
            4 => format!("Every {} days {when}", self.every),
            8 => {
                let d: Vec<&str> = (0..7).filter(|i| self.weekdays & (1 << i) != 0).map(|i| days[i]).collect();
                format!("Every {} week(s) on {} {when}", self.every.max(1), d.join(", "))
            }
            16 => format!("Day {} of every {} month(s) {when}", self.month_day, self.every.max(1)),
            64 => "When SQL Server Agent starts".into(),
            _ => format!("Schedule type {}", self.freq),
        }
    }

    fn args(&self) -> Result<String, String> {
        let t = |s: &str, what: &str| -> Result<i32, String> {
            let p: Vec<&str> = s.trim().split(':').collect();
            let n = |i: usize| p.get(i).and_then(|v| v.parse::<i32>().ok());
            match (n(0), n(1), p.get(2).map_or(Some(0), |v| v.parse::<i32>().ok())) {
                (Some(h), Some(m), Some(sec)) if (0..24).contains(&h) && (0..60).contains(&m) && (0..60).contains(&sec) => Ok(h * 10000 + m * 100 + sec),
                _ => Err(format!("{what} must look like 14:30 or 14:30:00.")),
            }
        };
        let start = t(&self.start_time, "Start time")?;
        let end = if self.sub == 1 { 235959 } else { t(&self.end_time, "End time")? };
        let date = chrono::NaiveDate::parse_from_str(self.start_date.trim(), "%Y-%m-%d").map_err(|_| "Start date must look like 2025-01-31.".to_string())?;
        let date = date.format("%Y%m%d").to_string();
        let (interval, factor) = match self.freq {
            4 => (self.every.max(1), 0),
            8 => {
                if self.weekdays == 0 {
                    return Err("Pick at least one weekday.".into());
                }
                (self.weekdays, self.every.max(1))
            }
            16 => (self.month_day.clamp(1, 31), self.every.max(1)),
            _ => (0, 0),
        };
        let (sub, sub_every) = if matches!(self.freq, 1 | 64) { (0, 0) } else if self.sub == 1 { (1, 0) } else { (self.sub, self.sub_every.max(1)) };
        Ok(format!(
            "@enabled = {}, @freq_type = {}, @freq_interval = {interval}, @freq_subday_type = {sub}, @freq_subday_interval = {sub_every}, @freq_relative_interval = 0, @freq_recurrence_factor = {factor}, @active_start_date = {date}, @active_end_date = 99991231, @active_start_time = {start}, @active_end_time = {end}",
            self.enabled as i32, self.freq
        ))
    }
}

fn hhmmss(v: &str) -> String {
    let n: i64 = v.parse().unwrap_or(0);
    format!("{:02}:{:02}:{:02}", n / 10000, (n / 100) % 100, n % 100)
}

fn yyyymmdd(v: &str) -> String {
    if v.len() == 8 {
        format!("{}-{}-{}", &v[0..4], &v[4..6], &v[6..8])
    } else {
        chrono::Local::now().format("%Y-%m-%d").to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct JobDef {
    pub name: String,
    pub enabled: bool,
    pub description: String,
    pub category: String,
    pub owner: String,
    pub steps: Vec<Step>,
    pub schedules: Vec<Schedule>,
}

impl JobDef {
    fn step_sql(&self, i: usize, s: &Step) -> String {
        let last = i + 1 == self.steps.len();
        let on_success = if last && s.on_success == 3 { 1 } else { s.on_success };
        let on_fail = if last && s.on_fail == 3 { 2 } else { s.on_fail };
        let db = if s.subsystem == "TSQL" { format!(", @database_name = {}", lit(if s.database.is_empty() { "master" } else { &s.database })) } else { String::new() };
        format!(
            "EXEC @rc = msdb.dbo.sp_add_jobstep @job_id = @jobId, @step_name = {}, @step_id = {}, @subsystem = N'{}'{db}, @command = {}, @on_success_action = {on_success}, @on_fail_action = {on_fail}, @retry_attempts = {}, @retry_interval = {};\nIF (@@ERROR <> 0 OR @rc <> 0) GOTO QuitWithRollback;\n",
            lit(&s.name),
            i + 1,
            s.subsystem,
            lit(&s.command),
            s.retries,
            s.retry_interval
        )
    }

    fn check(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Enter a job name.".into());
        }
        if self.steps.is_empty() {
            return Err("Add at least one step.".into());
        }
        if let Some(s) = self.steps.iter().find(|s| s.name.trim().is_empty() || s.command.trim().is_empty()) {
            return Err(format!("Step “{}” needs a name and a command.", s.name));
        }
        Ok(())
    }

    /// One batch that creates the job (or replaces `orig`'s settings when editing).
    pub fn script(&self, orig: Option<&JobDef>) -> Result<String, String> {
        self.check()?;
        let mut s = String::from("USE [msdb]\nGO\nBEGIN TRANSACTION;\nDECLARE @rc int = 0;\n");
        let cat = if self.category.trim().is_empty() { "[Uncategorized (Local)]".to_string() } else { self.category.trim().to_string() };
        s.push_str(&format!(
            "IF NOT EXISTS (SELECT 1 FROM msdb.dbo.syscategories WHERE name = {c} AND category_class = 1)\n    EXEC @rc = msdb.dbo.sp_add_category @class = N'JOB', @type = N'LOCAL', @name = {c};\n",
            c = lit(&cat)
        ));
        let owner = if self.owner.trim().is_empty() { String::new() } else { format!(", @owner_login_name = {}", lit(self.owner.trim())) };
        let (steps_changed, scheds_changed) = match orig {
            None => {
                s.push_str("DECLARE @jobId binary(16);\n");
                s.push_str(&format!(
                    "EXEC @rc = msdb.dbo.sp_add_job @job_name = {}, @enabled = {}, @description = {}, @category_name = {}{owner}, @job_id = @jobId OUTPUT;\nIF (@@ERROR <> 0 OR @rc <> 0) GOTO QuitWithRollback;\n",
                    lit(self.name.trim()),
                    self.enabled as i32,
                    lit(&self.description),
                    lit(&cat)
                ));
                (true, true)
            }
            Some(o) => {
                s.push_str(&format!("DECLARE @jobId binary(16) = (SELECT job_id FROM msdb.dbo.sysjobs WHERE name = {});\n", lit(&o.name)));
                s.push_str("IF @jobId IS NULL BEGIN RAISERROR(N'The job no longer exists.', 16, 1); GOTO QuitWithRollback; END\n");
                let rename = if o.name != self.name.trim() { format!(", @new_name = {}", lit(self.name.trim())) } else { String::new() };
                let owner = if o.owner != self.owner { owner.clone() } else { String::new() };
                s.push_str(&format!(
                    "EXEC @rc = msdb.dbo.sp_update_job @job_id = @jobId{rename}, @enabled = {}, @description = {}, @category_name = {}{owner};\nIF (@@ERROR <> 0 OR @rc <> 0) GOTO QuitWithRollback;\n",
                    self.enabled as i32,
                    lit(&self.description),
                    lit(&cat)
                ));
                (o.steps != self.steps, o.schedules != self.schedules)
            }
        };
        if steps_changed {
            if orig.is_some() {
                s.push_str("EXEC @rc = msdb.dbo.sp_delete_jobstep @job_id = @jobId, @step_id = 0;\n");
            }
            for (i, st) in self.steps.iter().enumerate() {
                s.push_str(&self.step_sql(i, st));
            }
            s.push_str("EXEC @rc = msdb.dbo.sp_update_job @job_id = @jobId, @start_step_id = 1;\n");
        }
        if scheds_changed {
            if let Some(o) = orig {
                for id in o.schedules.iter().filter_map(|x| x.id) {
                    s.push_str(&format!("EXEC @rc = msdb.dbo.sp_detach_schedule @job_id = @jobId, @schedule_id = {id}, @delete_unused_schedule = 1;\n"));
                }
            }
            for sc in &self.schedules {
                let name = if sc.name.trim().is_empty() { "Schedule".to_string() } else { sc.name.trim().to_string() };
                s.push_str(&format!("EXEC @rc = msdb.dbo.sp_add_jobschedule @job_id = @jobId, @name = {}, {};\nIF (@@ERROR <> 0 OR @rc <> 0) GOTO QuitWithRollback;\n", lit(&name), sc.args()?));
            }
        }
        if orig.is_none() {
            s.push_str("EXEC @rc = msdb.dbo.sp_add_jobserver @job_id = @jobId, @server_name = N'(local)';\nIF (@@ERROR <> 0 OR @rc <> 0) GOTO QuitWithRollback;\n");
        }
        s.push_str("COMMIT TRANSACTION;\nGOTO EndSave;\nQuitWithRollback:\n    IF (@@TRANCOUNT > 0) ROLLBACK TRANSACTION;\n    RAISERROR(N'The job was not saved.', 16, 1);\nEndSave:\nGO\n");
        Ok(s)
    }
}

// ---------------------------------------------------------------- editors shared by the job page and the wizard

fn schedule_ui(ui: &mut egui::Ui, id: &str, sc: &mut Schedule) {
    egui::Grid::new((id, "sched")).num_columns(2).show(ui, |ui| {
        ui.label("Name");
        ui.add_sized([240.0, 20.0], egui::TextEdit::singleline(&mut sc.name));
        ui.end_row();
        ui.label("Enabled");
        ui.checkbox(&mut sc.enabled, "");
        ui.end_row();
        ui.label("Occurs");
        egui::ComboBox::from_id_salt((id, "freq")).width(170.0).selected_text(match sc.freq {
            1 => "One time",
            8 => "Weekly",
            16 => "Monthly",
            64 => "When Agent starts",
            _ => "Daily",
        })
        .show_ui(ui, |ui| {
            for (v, l) in [(1, "One time"), (4, "Daily"), (8, "Weekly"), (16, "Monthly"), (64, "When Agent starts")] {
                ui.selectable_value(&mut sc.freq, v, l);
            }
        });
        ui.end_row();
        match sc.freq {
            1 => {
                ui.label("Date");
                ui.add_sized([170.0, 20.0], egui::TextEdit::singleline(&mut sc.start_date).hint_text("2025-01-31"));
                ui.end_row();
            }
            4 | 8 | 16 => {
                ui.label("Recurs every");
                ui.horizontal(|ui| {
                    ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut sc.every).range(1..=365));
                    ui.label(match sc.freq {
                        4 => "day(s)",
                        8 => "week(s)",
                        _ => "month(s)",
                    });
                });
                ui.end_row();
                if sc.freq == 8 {
                    ui.label("On");
                    ui.horizontal(|ui| {
                        for (i, d) in ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].iter().enumerate() {
                            let mut on = sc.weekdays & (1 << i) != 0;
                            if ui.checkbox(&mut on, *d).changed() {
                                sc.weekdays ^= 1 << i;
                            }
                        }
                    });
                    ui.end_row();
                }
                if sc.freq == 16 {
                    ui.label("Day of month");
                    ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut sc.month_day).range(1..=31));
                    ui.end_row();
                }
                ui.label("Daily frequency");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut sc.sub, 1, "Once at");
                    ui.radio_value(&mut sc.sub, 4, "Every N minutes");
                    ui.radio_value(&mut sc.sub, 8, "Every N hours");
                });
                ui.end_row();
                if sc.sub != 1 {
                    ui.label("Every");
                    ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut sc.sub_every).range(1..=1440));
                    ui.end_row();
                }
            }
            _ => {}
        }
        if sc.freq != 64 {
            ui.label(if sc.sub == 1 || sc.freq == 1 { "Time" } else { "Starting at" });
            ui.add_sized([120.0, 20.0], egui::TextEdit::singleline(&mut sc.start_time).hint_text("02:00:00"));
            ui.end_row();
            if sc.sub != 1 && sc.freq != 1 {
                ui.label("Ending at");
                ui.add_sized([120.0, 20.0], egui::TextEdit::singleline(&mut sc.end_time));
                ui.end_row();
            }
        }
    });
    ui.label(RichText::new(sc.describe()).weak().italics());
}

fn step_ui(ui: &mut egui::Ui, st: &mut Step, dbs: &[String]) {
    egui::Grid::new("stepform").num_columns(2).show(ui, |ui| {
        ui.label("Step name");
        ui.add_sized([300.0, 20.0], egui::TextEdit::singleline(&mut st.name));
        ui.end_row();
        ui.label("Type");
        egui::ComboBox::from_id_salt("subsys").width(200.0).selected_text(match st.subsystem.as_str() {
            "CmdExec" => "Operating system (CmdExec)",
            "PowerShell" => "PowerShell",
            _ => "Transact-SQL script (T-SQL)",
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut st.subsystem, "TSQL".to_string(), "Transact-SQL script (T-SQL)");
            ui.selectable_value(&mut st.subsystem, "CmdExec".to_string(), "Operating system (CmdExec)");
            ui.selectable_value(&mut st.subsystem, "PowerShell".to_string(), "PowerShell");
        });
        ui.end_row();
        if st.subsystem == "TSQL" {
            ui.label("Database");
            combo(ui, "stepdb", "master", &mut st.database, dbs, 200.0);
            ui.end_row();
        }
        ui.label("On success");
        action_combo(ui, "onsucc", &mut st.on_success);
        ui.end_row();
        ui.label("On failure");
        action_combo(ui, "onfail", &mut st.on_fail);
        ui.end_row();
        ui.label("Retries");
        ui.horizontal(|ui| {
            ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut st.retries).range(0..=100));
            ui.label("every");
            ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut st.retry_interval).range(0..=1440));
            ui.label("minute(s)");
        });
        ui.end_row();
    });
    ui.label("Command");
    ui.add(egui::TextEdit::multiline(&mut st.command).code_editor().desired_rows(10).desired_width(f32::INFINITY));
}

fn action_combo(ui: &mut egui::Ui, id: &str, v: &mut i32) {
    let label = |v: i32| match v {
        1 => "Quit the job reporting success",
        2 => "Quit the job reporting failure",
        _ => "Go to the next step",
    };
    egui::ComboBox::from_id_salt(id).width(240.0).selected_text(label(*v)).show_ui(ui, |ui| {
        for x in [3, 1, 2] {
            ui.selectable_value(v, x, label(x));
        }
    });
}

// ================================================================ job properties / new job

pub struct JobEditor {
    pub orig: Option<JobDef>,
    pub job: JobDef,
    pub page: usize,
    sel_step: Option<usize>,
    sel_sched: Option<usize>,
    categories: Vec<String>,
    databases: Vec<String>,
    loaded: usize,
    status: String,
    busy: bool,
}

impl JobEditor {
    pub fn new(name: Option<&str>) -> Self {
        let job = JobDef { name: name.unwrap_or_default().into(), enabled: true, category: "[Uncategorized (Local)]".into(), ..Default::default() };
        JobEditor { orig: name.map(|n| JobDef { name: n.into(), ..Default::default() }), job, page: 0, sel_step: None, sel_sched: None, categories: Vec::new(), databases: Vec::new(), loaded: 0, status: String::new(), busy: false }
    }

    fn load(&mut self, cx: &mut Cx) {
        cx.run("cats", "SELECT name FROM msdb.dbo.syscategories WHERE category_class = 1 ORDER BY name");
        cx.run("dbs", "SELECT name FROM sys.databases WHERE state = 0 ORDER BY name");
        let Some(o) = &self.orig else { return };
        let n = lit(&o.name);
        self.loaded = 0;
        cx.run("job", format!("SELECT j.name, CAST(j.enabled AS int), ISNULL(j.description, N''), ISNULL(c.name, N''), ISNULL(SUSER_SNAME(j.owner_sid), N'') FROM msdb.dbo.sysjobs j LEFT JOIN msdb.dbo.syscategories c ON c.category_id = j.category_id WHERE j.name = {n}"));
        cx.run("steps", format!("SELECT s.step_name, s.subsystem, ISNULL(s.database_name, N''), ISNULL(s.command, N''), s.on_success_action, s.on_fail_action, s.retry_attempts, s.retry_interval FROM msdb.dbo.sysjobsteps s JOIN msdb.dbo.sysjobs j ON j.job_id = s.job_id WHERE j.name = {n} ORDER BY s.step_id"));
        cx.run(
            "scheds",
            format!(
                "SELECT sc.schedule_id, sc.name, CAST(sc.enabled AS int), sc.freq_type, sc.freq_interval, sc.freq_subday_type, sc.freq_subday_interval, sc.freq_recurrence_factor, sc.active_start_date, sc.active_start_time, sc.active_end_time \
                 FROM msdb.dbo.sysschedules sc JOIN msdb.dbo.sysjobschedules js ON js.schedule_id = sc.schedule_id JOIN msdb.dbo.sysjobs j ON j.job_id = js.job_id WHERE j.name = {n} ORDER BY sc.schedule_id"
            ),
        );
    }

    pub fn take_steps(&mut self, set: &ResultSet) {
        let n = |r: usize, c: usize| set.cell(r, c).parse::<i32>().unwrap_or(0);
        self.job.steps = (0..set.rows.len())
            .map(|r| Step {
                name: set.cell(r, 0).into(),
                subsystem: set.cell(r, 1).into(),
                database: set.cell(r, 2).into(),
                command: set.cell(r, 3).into(),
                on_success: n(r, 4),
                on_fail: n(r, 5),
                retries: n(r, 6),
                retry_interval: n(r, 7),
            })
            .collect();
    }

    pub fn take_schedules(&mut self, set: &ResultSet) {
        let n = |r: usize, c: usize| set.cell(r, c).parse::<i32>().unwrap_or(0);
        self.job.schedules = (0..set.rows.len())
            .map(|r| {
                let freq = n(r, 3);
                let (every, weekdays, month_day) = match freq {
                    4 => (n(r, 4).max(1), 2, 1),
                    8 => (n(r, 7).max(1), n(r, 4), 1),
                    16 => (n(r, 7).max(1), 2, n(r, 4).max(1)),
                    _ => (1, 2, 1),
                };
                Schedule {
                    id: set.cell(r, 0).parse().ok(),
                    name: set.cell(r, 1).into(),
                    enabled: n(r, 2) == 1,
                    freq,
                    every,
                    weekdays,
                    month_day,
                    sub: match n(r, 5) {
                        4 | 8 => n(r, 5),
                        _ => 1,
                    },
                    sub_every: n(r, 6).max(1),
                    start_time: hhmmss(set.cell(r, 9)),
                    end_time: hhmmss(set.cell(r, 10)),
                    start_date: yyyymmdd(set.cell(r, 8)),
                }
            })
            .collect();
    }

    fn after_load(&mut self) {
        self.loaded += 1;
        if self.loaded >= 3 {
            self.orig = Some(self.job.clone());
        }
    }
}

impl Page for JobEditor {
    fn title(&self) -> String {
        match &self.orig {
            Some(o) => format!("Job Properties – {}", o.name),
            None => "New Job".into(),
        }
    }
    fn start(&mut self, cx: &mut Cx) {
        self.load(cx);
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        let set = d.set(0);
        match d.tag.as_str() {
            "cats" => self.categories = (0..set.rows.len()).map(|r| set.cell(r, 0).to_string()).collect(),
            "dbs" => self.databases = (0..set.rows.len()).map(|r| set.cell(r, 0).to_string()).collect(),
            "job" => {
                if let Some(e) = d.errors.first() {
                    self.status = format!("Error: {e}");
                }
                if !set.rows.is_empty() {
                    self.job.name = set.cell(0, 0).into();
                    self.job.enabled = set.cell(0, 1) == "1";
                    self.job.description = set.cell(0, 2).into();
                    self.job.category = set.cell(0, 3).into();
                    self.job.owner = set.cell(0, 4).into();
                }
                self.after_load();
            }
            "steps" => {
                self.take_steps(&set);
                self.after_load();
            }
            "scheds" => {
                self.take_schedules(&set);
                self.after_load();
            }
            "apply" => {
                self.busy = false;
                match d.errors.first() {
                    Some(e) => self.status = format!("Error: {e}"),
                    None => {
                        self.status = "Saved.".into();
                        self.orig = Some(JobDef { name: self.job.name.trim().into(), ..Default::default() });
                        self.load(cx);
                        cx.out.push(TaskOut::RefreshTree);
                    }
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
            page_list(ui, &["General", "Steps", "Schedules"], &mut self.page);
            ui.separator();
            ui.vertical(|ui| {
                let h = ui.available_height() - 50.0;
                egui::ScrollArea::vertical().id_salt("jobedit").max_height(h.max(100.0)).show(ui, |ui| match self.page {
                    0 => {
                        egui::Grid::new("jgen").num_columns(2).show(ui, |ui| {
                            ui.label("Name");
                            ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.job.name));
                            ui.end_row();
                            ui.label("Owner");
                            ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.job.owner).hint_text("(you)"));
                            ui.end_row();
                            ui.label("Category");
                            combo(ui, "jcat", "[Uncategorized (Local)]", &mut self.job.category, &self.categories, 300.0);
                            ui.end_row();
                            ui.label("Description");
                            ui.add(egui::TextEdit::multiline(&mut self.job.description).desired_rows(4).desired_width(400.0));
                            ui.end_row();
                            ui.label("");
                            ui.checkbox(&mut self.job.enabled, "Enabled");
                            ui.end_row();
                        });
                    }
                    1 => self.steps_ui(ui),
                    _ => self.schedules_ui(ui),
                });
                let b = buttons(ui, cx.ready && !self.busy, "OK", &self.status);
                if b.script || b.apply {
                    save = Some(b.apply);
                }
            });
        });
        if let Some(apply) = save {
            match self.job.script(self.orig.as_ref()) {
                Err(e) => self.status = format!("Error: {e}"),
                Ok(s) if apply => {
                    self.busy = true;
                    self.status = "Saving…".into();
                    cx.run("apply", s);
                }
                Ok(s) => cx.script(Some("msdb"), s, &format!("Job {}.sql", self.job.name.trim())),
            }
        }
    }
}

impl JobEditor {
    fn steps_ui(&mut self, ui: &mut egui::Ui) {
        let n = self.job.steps.len();
        egui::Grid::new("jsteps").striped(true).num_columns(4).show(ui, |ui| {
            for h in ["#", "Step", "Type", "On success / failure"] {
                ui.label(RichText::new(h).weak());
            }
            ui.end_row();
            for (i, s) in self.job.steps.iter().enumerate() {
                ui.label(format!("{}", i + 1));
                if ui.selectable_label(self.sel_step == Some(i), &s.name).clicked() {
                    self.sel_step = Some(i);
                }
                ui.label(&s.subsystem);
                let a = |v: i32| match v {
                    1 => "quit (success)",
                    2 => "quit (failure)",
                    _ => "next step",
                };
                ui.label(format!("{} / {}", a(s.on_success), a(s.on_fail)));
                ui.end_row();
            }
        });
        ui.horizontal(|ui| {
            if ui.button("New Step").clicked() {
                self.job.steps.push(Step::new(&format!("Step {}", n + 1), "master", ""));
                self.sel_step = Some(n);
            }
            let sel = self.sel_step.filter(|i| *i < n);
            if ui.add_enabled(sel.is_some_and(|i| i > 0), egui::Button::new("Move Up")).clicked() {
                let i = sel.unwrap();
                self.job.steps.swap(i, i - 1);
                self.sel_step = Some(i - 1);
            }
            if ui.add_enabled(sel.is_some_and(|i| i + 1 < n), egui::Button::new("Move Down")).clicked() {
                let i = sel.unwrap();
                self.job.steps.swap(i, i + 1);
                self.sel_step = Some(i + 1);
            }
            if ui.add_enabled(sel.is_some(), egui::Button::new("Remove")).clicked() {
                self.job.steps.remove(sel.unwrap());
                self.sel_step = None;
            }
        });
        ui.separator();
        let dbs = self.databases.clone();
        match self.sel_step.and_then(|i| self.job.steps.get_mut(i)) {
            Some(st) => step_ui(ui, st, &dbs),
            None => {
                ui.label(RichText::new("Pick a step to edit it, or add a new one.").weak());
            }
        }
    }

    fn schedules_ui(&mut self, ui: &mut egui::Ui) {
        let n = self.job.schedules.len();
        for (i, s) in self.job.schedules.iter().enumerate() {
            let text = format!("{} – {}{}", s.name, s.describe(), if s.enabled { "" } else { " (disabled)" });
            if ui.selectable_label(self.sel_sched == Some(i), text).clicked() {
                self.sel_sched = Some(i);
            }
        }
        if n == 0 {
            ui.label(RichText::new("This job has no schedule; it only runs when started by hand.").weak());
        }
        ui.horizontal(|ui| {
            if ui.button("New Schedule").clicked() {
                self.job.schedules.push(Schedule::daily(&format!("Schedule {}", n + 1), "02:00:00"));
                self.sel_sched = Some(n);
            }
            let sel = self.sel_sched.filter(|i| *i < n);
            if ui.add_enabled(sel.is_some(), egui::Button::new("Remove")).clicked() {
                self.job.schedules.remove(sel.unwrap());
                self.sel_sched = None;
            }
        });
        ui.separator();
        if let Some(sc) = self.sel_sched.and_then(|i| self.job.schedules.get_mut(i)) {
            schedule_ui(ui, "jsched", sc);
        }
    }
}

// ================================================================ maintenance plan wizard

pub struct MaintPlan {
    pub name: String,
    /// 0 all user databases, 1 system databases, 2 all databases, 3 these databases
    pub which: usize,
    pub picked: Vec<(String, bool)>,
    pub checkdb: bool,
    pub index: bool,
    pub reorganize_at: i32,
    pub rebuild_at: i32,
    pub min_pages: i32,
    pub stats: bool,
    pub stats_fullscan: bool,
    pub full_backup: bool,
    pub log_backup: bool,
    pub backup_dir: String,
    pub compress: bool,
    pub verify: bool,
    pub keep_days: i32,
    pub history: bool,
    pub history_weeks: i32,
    pub schedule: Schedule,
    pub log_schedule: Schedule,
    status: String,
    busy: bool,
}

impl MaintPlan {
    pub fn new() -> Self {
        let mut log = Schedule::daily("Every 15 minutes", "00:00:00");
        log.sub = 4;
        log.sub_every = 15;
        MaintPlan {
            name: "Nightly maintenance".into(),
            which: 0,
            picked: Vec::new(),
            checkdb: true,
            index: true,
            reorganize_at: 5,
            rebuild_at: 30,
            min_pages: 1000,
            stats: true,
            stats_fullscan: false,
            full_backup: true,
            log_backup: false,
            backup_dir: String::new(),
            compress: true,
            verify: true,
            keep_days: 14,
            history: true,
            history_weeks: 4,
            schedule: Schedule::daily("Nightly", "01:00:00"),
            log_schedule: log,
            status: String::new(),
            busy: false,
        }
    }

    fn filter(&self) -> Result<String, String> {
        Ok(match self.which {
            0 => "database_id > 4".into(),
            1 => "database_id <= 4 AND name <> N'tempdb'".into(),
            2 => "name <> N'tempdb'".into(),
            _ => {
                let names: Vec<String> = self.picked.iter().filter(|(_, on)| *on).map(|(n, _)| lit(n)).collect();
                if names.is_empty() {
                    return Err("Pick at least one database.".into());
                }
                format!("name IN ({})", names.join(", "))
            }
        })
    }

    /// Run `body` inside every chosen database, carrying on past failures.
    fn each_db(filter: &str, extra: &str, body: &str) -> String {
        format!(
            "SET NOCOUNT ON;\nDECLARE @db sysname, @proc nvarchar(300), @failed int = 0;\nDECLARE @body nvarchar(max) = {};\n\
             DECLARE dbs CURSOR LOCAL FAST_FORWARD FOR SELECT name FROM sys.databases WHERE {filter} AND state = 0{extra} ORDER BY name;\n\
             OPEN dbs; FETCH NEXT FROM dbs INTO @db;\nWHILE @@FETCH_STATUS = 0\nBEGIN\n    PRINT N'Database ' + @db;\n    SET @proc = QUOTENAME(@db) + N'.sys.sp_executesql';\n\
             BEGIN TRY\n        EXEC @proc @body;\n    END TRY\n    BEGIN CATCH\n        SET @failed += 1;\n        PRINT ERROR_MESSAGE();\n    END CATCH\n    FETCH NEXT FROM dbs INTO @db;\nEND\nCLOSE dbs; DEALLOCATE dbs;\n\
             IF @failed > 0 RAISERROR(N'%d database(s) failed; see the step history for details.', 16, 1, @failed);\n",
            lit(body)
        )
    }

    fn backup(&self, filter: &str, log: bool) -> String {
        let dir = if self.backup_dir.trim().is_empty() { "CAST(SERVERPROPERTY('InstanceDefaultBackupPath') AS nvarchar(4000))".to_string() } else { lit(self.backup_dir.trim()) };
        let (kind, ext, extra) = if log { ("LOG", "trn", " AND recovery_model_desc <> N'SIMPLE' AND name <> N'model'") } else { ("DATABASE", "bak", "") };
        let mut with = vec!["CHECKSUM"];
        if self.compress {
            with.push("COMPRESSION");
        }
        let verify = if self.verify { "\n        RESTORE VERIFYONLY FROM DISK = @file WITH CHECKSUM;" } else { "" };
        let mut s = format!(
            "SET NOCOUNT ON;\nDECLARE @dir nvarchar(4000) = {dir};\nDECLARE @sep nchar(1) = CASE WHEN @dir LIKE N'%/%' THEN N'/' ELSE N'\\' END;\n\
             IF RIGHT(@dir, 1) IN (N'/', N'\\') SET @dir = LEFT(@dir, LEN(@dir) - 1);\n\
             DECLARE @db sysname, @file nvarchar(4000), @failed int = 0;\n\
             DECLARE dbs CURSOR LOCAL FAST_FORWARD FOR SELECT name FROM sys.databases WHERE {filter} AND state = 0{extra} ORDER BY name;\n\
             OPEN dbs; FETCH NEXT FROM dbs INTO @db;\nWHILE @@FETCH_STATUS = 0\nBEGIN\n\
                 SET @file = @dir + @sep + @db + N'_{kind}_' + FORMAT(SYSDATETIME(), 'yyyyMMdd_HHmmss') + N'.{ext}';\n    BEGIN TRY\n\
                     BACKUP {kind} @db TO DISK = @file WITH {};{verify}\n    END TRY\n    BEGIN CATCH\n        SET @failed += 1;\n        PRINT @db + N': ' + ERROR_MESSAGE();\n    END CATCH\n\
                 FETCH NEXT FROM dbs INTO @db;\nEND\nCLOSE dbs; DEALLOCATE dbs;\n",
            with.join(", ")
        );
        if self.keep_days > 0 {
            s.push_str(&format!(
                "DECLARE @cutoff nvarchar(19) = CONVERT(nvarchar(19), DATEADD(DAY, -{}, GETDATE()), 126);\nEXEC master.dbo.xp_delete_file 0, @dir, N'{ext}', @cutoff, 1;\n",
                self.keep_days
            ));
        }
        s.push_str("IF @failed > 0 RAISERROR(N'%d backup(s) failed; see the step history for details.', 16, 1, @failed);\n");
        s
    }

    /// The Agent job(s) this plan becomes.
    pub fn jobs(&self) -> Result<Vec<JobDef>, String> {
        if self.name.trim().is_empty() {
            return Err("Give the plan a name.".into());
        }
        let f = self.filter()?;
        let mut steps = Vec::new();
        if self.checkdb {
            steps.push(Step::new("Check Database Integrity", "master", &Self::each_db(&f, "", "DBCC CHECKDB WITH NO_INFOMSGS, ALL_ERRORMSGS;")));
        }
        if self.index {
            let body = format!(
                "DECLARE @s nvarchar(max) = N'';\n\
                 SELECT @s = @s + N'ALTER INDEX ' + QUOTENAME(i.name) + N' ON ' + QUOTENAME(s.name) + N'.' + QUOTENAME(o.name) + \
                 CASE WHEN ps.avg_fragmentation_in_percent >= {rb} THEN N' REBUILD' ELSE N' REORGANIZE' END + N';' + NCHAR(10) \
                 FROM sys.dm_db_index_physical_stats(DB_ID(), NULL, NULL, NULL, 'LIMITED') ps \
                 JOIN sys.indexes i ON i.object_id = ps.object_id AND i.index_id = ps.index_id \
                 JOIN sys.objects o ON o.object_id = i.object_id JOIN sys.schemas s ON s.schema_id = o.schema_id \
                 WHERE ps.avg_fragmentation_in_percent >= {ro} AND ps.page_count >= {mp} AND i.index_id > 0 AND i.is_disabled = 0 AND o.is_ms_shipped = 0 AND ps.alloc_unit_type_desc = N'IN_ROW_DATA';\n\
                 PRINT @s;\nEXEC (@s);",
                rb = self.rebuild_at,
                ro = self.reorganize_at,
                mp = self.min_pages
            );
            steps.push(Step::new("Rebuild or Reorganize Indexes", "master", &Self::each_db(&f, " AND is_read_only = 0", &body)));
        }
        if self.stats {
            let body = if self.stats_fullscan {
                "DECLARE @s nvarchar(max) = N'';\nSELECT @s = @s + N'UPDATE STATISTICS ' + QUOTENAME(s.name) + N'.' + QUOTENAME(t.name) + N' WITH FULLSCAN;' + NCHAR(10) FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.is_ms_shipped = 0;\nEXEC (@s);"
            } else {
                "EXEC sys.sp_updatestats;"
            };
            steps.push(Step::new("Update Statistics", "master", &Self::each_db(&f, " AND is_read_only = 0", body)));
        }
        if self.full_backup {
            steps.push(Step::new("Back Up Databases (Full)", "master", &self.backup(&f, false)));
        }
        if self.history {
            steps.push(Step::new(
                "Clean Up History",
                "msdb",
                &format!(
                    "DECLARE @d datetime = DATEADD(WEEK, -{}, GETDATE());\nEXEC msdb.dbo.sp_delete_backuphistory @oldest_date = @d;\nEXEC msdb.dbo.sp_purge_jobhistory @oldest_date = @d;\n",
                    self.history_weeks
                ),
            ));
        }
        let mut jobs = Vec::new();
        if !steps.is_empty() {
            jobs.push(JobDef {
                name: self.name.trim().into(),
                enabled: true,
                description: "Created by the maintenance plan wizard.".into(),
                category: "Database Maintenance".into(),
                owner: String::new(),
                steps,
                schedules: vec![self.schedule.clone()],
            });
        }
        if self.log_backup {
            jobs.push(JobDef {
                name: format!("{} – Log Backup", self.name.trim()),
                enabled: true,
                description: "Created by the maintenance plan wizard.".into(),
                category: "Database Maintenance".into(),
                owner: String::new(),
                steps: vec![Step::new("Back Up Transaction Logs", "master", &self.backup(&f, true))],
                schedules: vec![self.log_schedule.clone()],
            });
        }
        if jobs.is_empty() {
            return Err("Pick at least one task.".into());
        }
        Ok(jobs)
    }

    pub fn script(&self) -> Result<String, String> {
        let mut out = String::new();
        for j in self.jobs()? {
            out.push_str(&format!("-- Maintenance plan job: {}\n", j.name));
            out.push_str(&j.script(None)?);
        }
        Ok(out)
    }
}

impl Page for MaintPlan {
    fn title(&self) -> String {
        "Maintenance Plan Wizard".into()
    }
    fn start(&mut self, cx: &mut Cx) {
        cx.run("dbs", "SELECT name FROM sys.databases WHERE name <> N'tempdb' AND state = 0 ORDER BY name");
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        match d.tag.as_str() {
            "dbs" => {
                let set = d.set(0);
                self.picked = (0..set.rows.len()).map(|r| (set.cell(r, 0).to_string(), false)).collect();
            }
            "apply" => {
                self.busy = false;
                match d.errors.first() {
                    Some(e) => self.status = format!("Error: {e}"),
                    None => {
                        self.status = "Created. The plan runs as SQL Server Agent job(s); see Management › Maintenance Plans.".into();
                        cx.out.push(TaskOut::RefreshTree);
                    }
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading("Maintenance Plan Wizard");
        ui.label(RichText::new("Builds SQL Server Agent jobs that look after your databases on a schedule.").weak());
        ui.separator();
        let mut save = None;
        let h = ui.available_height() - 50.0;
        egui::ScrollArea::vertical().id_salt("maint").max_height(h.max(100.0)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Plan name");
                ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut self.name));
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Databases").strong());
            ui.horizontal(|ui| {
                for (i, l) in ["All user databases", "System databases", "All databases", "These databases:"].iter().enumerate() {
                    ui.radio_value(&mut self.which, i, *l);
                }
            });
            if self.which == 3 {
                ui.horizontal_wrapped(|ui| {
                    for (n, on) in &mut self.picked {
                        ui.checkbox(on, n.as_str());
                    }
                });
            }
            ui.add_space(6.0);
            ui.label(RichText::new("Tasks (run in this order)").strong());
            ui.checkbox(&mut self.checkdb, "Check database integrity (DBCC CHECKDB)");
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.index, "Reorganize indexes from");
                ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut self.reorganize_at).range(1..=99).suffix(" %"));
                ui.label("and rebuild from");
                ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut self.rebuild_at).range(1..=100).suffix(" %"));
                ui.label("fragmentation, if at least");
                ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut self.min_pages).range(0..=1_000_000));
                ui.label("pages");
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.stats, "Update statistics");
                ui.add_enabled(self.stats, egui::Checkbox::new(&mut self.stats_fullscan, "full scan (slower)"));
            });
            ui.checkbox(&mut self.full_backup, "Back up databases (full)");
            ui.checkbox(&mut self.log_backup, "Back up transaction logs (databases not in SIMPLE recovery), on their own schedule");
            if self.full_backup || self.log_backup {
                ui.indent("bk", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Backup folder on the server");
                        ui.add_sized([300.0, 20.0], egui::TextEdit::singleline(&mut self.backup_dir).hint_text("(server's default backup folder)"));
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.compress, "Compress");
                        ui.checkbox(&mut self.verify, "Verify backup");
                        ui.label("Delete backup files older than");
                        ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut self.keep_days).range(0..=3650));
                        ui.label("days (0 = keep)");
                    });
                });
            }
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.history, "Clean up backup and job history older than");
                ui.add_sized([90.0, 20.0], egui::DragValue::new(&mut self.history_weeks).range(1..=520));
                ui.label("weeks");
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Schedule").strong());
            schedule_ui(ui, "mainsched", &mut self.schedule);
            if self.log_backup {
                ui.add_space(6.0);
                ui.label(RichText::new("Log backup schedule").strong());
                schedule_ui(ui, "logsched", &mut self.log_schedule);
            }
        });
        let b = buttons(ui, cx.ready && !self.busy, "Create Plan", &self.status);
        if b.script || b.apply {
            save = Some(b.apply);
        }
        if let Some(apply) = save {
            match self.script() {
                Err(e) => self.status = format!("Error: {e}"),
                Ok(s) if apply => {
                    self.busy = true;
                    self.status = "Creating…".into();
                    cx.run("apply", s);
                }
                Ok(s) => cx.script(Some("msdb"), s, &format!("{}.sql", self.name.trim())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_job_script_has_steps_schedule_and_server() {
        let mut j = JobDef { name: "Nightly ETL".into(), enabled: true, category: String::new(), ..Default::default() };
        assert!(j.script(None).is_err(), "needs a step");
        j.steps.push(Step::new("Load", "Sales", "EXEC dbo.Load 'x';"));
        let mut sc = Schedule::daily("Nightly", "02:30");
        sc.freq = 8;
        sc.weekdays = 2 | 32;
        j.schedules.push(sc);
        let s = j.script(None).unwrap();
        assert!(s.contains("sp_add_job @job_name = N'Nightly ETL', @enabled = 1"));
        assert!(s.contains("@step_name = N'Load', @step_id = 1, @subsystem = N'TSQL', @database_name = N'Sales', @command = N'EXEC dbo.Load ''x'';', @on_success_action = 1"), "last step quits with success:\n{s}");
        assert!(s.contains("@freq_type = 8, @freq_interval = 34, @freq_subday_type = 1, @freq_subday_interval = 0, @freq_relative_interval = 0, @freq_recurrence_factor = 1"));
        assert!(s.contains("@active_start_time = 23000"));
        assert!(s.contains("sp_add_jobserver"));
        assert_eq!(crate::db::split_batches(&s).len(), 2, "USE plus one batch (labels need a single batch)");
    }

    #[test]
    fn editing_only_touches_what_changed() {
        let mut ed = JobEditor::new(Some("Nightly"));
        ed.job.name = "Nightly".into();
        ed.job.enabled = true;
        ed.take_steps(&ResultSet { columns: vec!["a".into(); 8], types: vec![], rows: vec![["One", "TSQL", "master", "SELECT 1", "1", "2", "0", "0"].iter().map(|v| Some(v.to_string())).collect()], truncated: false });
        ed.take_schedules(&ResultSet { columns: vec!["a".into(); 11], types: vec![], rows: vec![["7", "Daily", "1", "4", "1", "1", "0", "0", "20240101", "20000", "235959"].iter().map(|v| Some(v.to_string())).collect()], truncated: false });
        assert_eq!(ed.job.schedules[0].start_time, "02:00:00");
        ed.orig = Some(ed.job.clone());
        ed.job.enabled = false;
        let s = ed.job.script(ed.orig.as_ref()).unwrap();
        assert!(s.contains("sp_update_job @job_id = @jobId, @enabled = 0"));
        assert!(!s.contains("sp_delete_jobstep") && !s.contains("sp_detach_schedule"));
        ed.job.schedules[0].start_time = "03:00".into();
        let s = ed.job.script(ed.orig.as_ref()).unwrap();
        assert!(s.contains("sp_detach_schedule @job_id = @jobId, @schedule_id = 7"));
        assert!(s.contains("@active_start_time = 30000"));
    }

    #[test]
    fn maintenance_plan_builds_jobs() {
        let mut m = MaintPlan::new();
        m.log_backup = true;
        let jobs = m.jobs().unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].steps.len(), 5);
        assert!(jobs[0].steps[0].command.contains("DBCC CHECKDB WITH NO_INFOMSGS"));
        assert!(jobs[0].steps[1].command.contains("REBUILD"));
        assert!(jobs[0].steps[3].command.contains("BACKUP DATABASE @db TO DISK = @file WITH CHECKSUM, COMPRESSION;"));
        assert!(jobs[1].steps[0].command.contains("BACKUP LOG @db") && jobs[1].steps[0].command.contains("recovery_model_desc <> N'SIMPLE'"));
        assert_eq!(jobs[1].schedules[0].sub, 4);
        m.which = 3;
        assert!(m.jobs().is_err(), "no database picked");
        m.picked = vec![("Sales".into(), true)];
        assert!(m.jobs().unwrap()[0].steps[0].command.contains("name IN (N'Sales')"));
        let s = m.script().unwrap();
        assert!(s.contains("@category_name = N'Database Maintenance'"));
    }
}
