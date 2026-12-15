//! The window frame: menus, toolbar, status bar, Object Explorer panel and shortcuts.

use std::sync::atomic::Ordering;
use std::time::Duration;

use eframe::egui::{self, Align, Color32, Key, Layout, Modifiers, RichText};

use crate::app::{App, ConnectDialog, Doc, Pending, RunKind, ScriptJob, SrvStatus, TabConn, RECENTS_KEY, SETTINGS_KEY};
use crate::db;
use crate::explorer::{self, ContextAction, Kind, Load, Node, TreeEvent};
use crate::scripts;

pub const ACCENT: Color32 = Color32::from_rgb(0x1F, 0x5F, 0xAD);

/// Shortcut text for this platform: ⌘ ⇧ ⌥ on the Mac, Ctrl+ Shift+ Alt+ elsewhere.
pub fn keys(s: &str) -> String {
    if cfg!(target_os = "macos") {
        return s.to_string();
    }
    s.replace("⇧⌘", "Ctrl+Shift+").replace("⌥⌘", "Ctrl+Alt+").replace('⌘', "Ctrl+").replace('↩', "Enter")
}

pub fn apply_visuals(ctx: &egui::Context, dark: bool) {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    if dark {
        v.panel_fill = Color32::from_rgb(0x25, 0x26, 0x2B);
        v.window_fill = Color32::from_rgb(0x2B, 0x2C, 0x32);
        v.extreme_bg_color = Color32::from_rgb(0x1C, 0x1D, 0x21);
        v.faint_bg_color = Color32::from_rgb(0x26, 0x28, 0x2E);
        v.selection.bg_fill = Color32::from_rgb(0x26, 0x4F, 0x78);
        v.selection.stroke.color = Color32::WHITE;
    } else {
        v.panel_fill = Color32::from_rgb(0xEE, 0xF0, 0xF5);
        v.window_fill = Color32::from_rgb(0xF7, 0xF8, 0xFB);
        v.extreme_bg_color = Color32::WHITE;
        v.faint_bg_color = Color32::from_rgb(0xF4, 0xF6, 0xFA);
        v.selection.bg_fill = Color32::from_rgb(0xC7, 0xDF, 0xF6);
        v.selection.stroke.color = Color32::from_rgb(0x10, 0x18, 0x28);
        v.widgets.noninteractive.bg_stroke.color = Color32::from_rgb(0xD2, 0xD6, 0xDF);
    }
    let theme = if dark { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_theme(theme);
    ctx.set_visuals_of(theme, v);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame += 1;
        if self.visuals_applied != Some(self.settings.dark) {
            apply_visuals(&ctx, self.settings.dark);
            self.visuals_applied = Some(self.settings.dark);
        }
        self.guarded(|app| {
            app.poll_servers(&ctx);
            app.poll_docs(&ctx);
        });
        self.screenshot_step(&ctx);
        self.shortcuts(&ctx);
        self.quit_guard(&ctx);

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui, &ctx));
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui, &ctx));
        let fill = self.status_color();
        egui::Panel::bottom("status").exact_size(24.0).frame(egui::Frame::new().fill(fill)).show(ui, |ui| self.status_bar(ui));
        if self.settings.show_explorer {
            egui::Panel::left("explorer")
                .resizable(true)
                .default_size(290.0)
                .size_range(180.0..=600.0)
                .show(ui, |ui| self.explorer_panel(ui, &ctx));
        }
        egui::CentralPanel::default_margins().show(ui, |ui| self.documents(ui, &ctx));

        self.dialogs(&ctx);

        let busy = self.docs.iter().any(|d| matches!(d, Doc::Query(t) if t.running.is_some() || t.conn == TabConn::Connecting))
            || self.servers.iter().any(|s| matches!(s.status, SrvStatus::Connecting) || !s.pending.is_empty());
        if busy {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.shot.is_some() {
            return;
        }
        if let Ok(s) = serde_json::to_string(&self.recents) {
            storage.set_string(RECENTS_KEY, s);
        }
        if let Ok(s) = serde_json::to_string(&self.settings) {
            storage.set_string(SETTINGS_KEY, s);
        }
        if let Ok(s) = serde_json::to_string(&self.registered) {
            storage.set_string(crate::registry::REGISTERED_KEY, s);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Stop live traces on the server before the app goes away.
        let mut any = false;
        for d in &mut self.docs {
            if let Doc::Profiler(p) = d {
                p.shutdown();
                any = true;
            }
        }
        self.docs.clear();
        if any {
            std::thread::sleep(Duration::from_millis(800));
        }
    }
}

impl App {
    /// Run a step; if it hits an internal error, say so instead of closing the app.
    fn guarded(&mut self, f: impl FnOnce(&mut App)) {
        if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))) {
            crate::crash::recovered();
            self.toast(format!("Something went wrong (internal error): {}", crate::crash::panic_text(&*p)));
        }
    }

    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        if shot.done.load(Ordering::SeqCst) {
            self.allow_quit = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.frame >= 120 && !shot.requested {
            shot.requested = true;
            let path = shot.path.clone();
            let done = shot.done.clone();
            let c2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.resolution();
                let mut bytes = Vec::with_capacity(w * h * 4);
                for p in img.pixels() {
                    bytes.extend_from_slice(&[p.r(), p.g(), p.b(), 255]);
                }
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Err(e) = image::save_buffer(&path, &bytes, w as u32, h as u32, image::ExtendedColorType::Rgba8) {
                    eprintln!("could not save screenshot: {e}");
                }
                done.store(true, Ordering::SeqCst);
                c2.request_repaint();
            });
        }
        if self.frame > 1200 {
            eprintln!("screenshot timed out");
            std::process::exit(2);
        }
    }

    fn quit_guard(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_quit && self.docs.iter().any(|d| d.dirty()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_quit = true;
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.connect.is_some() || self.confirm_close.is_some() || self.confirm_quit || self.about {
            return;
        }
        let cmd = Modifiers::COMMAND;
        let shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let pressed = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        if pressed(cmd, Key::Enter) || pressed(Modifiers::NONE, Key::F5) {
            self.execute(ctx, RunKind::Normal);
        }
        if pressed(cmd, Key::F5) {
            self.execute(ctx, RunKind::Parse);
        }
        if pressed(cmd, Key::L) {
            self.execute(ctx, RunKind::EstimatedPlan);
        }
        if pressed(cmd, Key::M) {
            if let Some(t) = self.tab_mut() {
                t.include_actual_plan = !t.include_actual_plan;
            }
        }
        if pressed(cmd, Key::Period) {
            self.cancel();
        }
        if pressed(cmd, Key::N) {
            self.new_query_here(ctx);
        }
        if pressed(cmd, Key::O) {
            self.open_file(ctx);
        }
        if pressed(shift, Key::S) {
            self.save_tab(None, true);
        }
        if pressed(cmd, Key::S) {
            self.save_tab(None, false);
        }
        if pressed(cmd, Key::W) {
            if let Some(d) = self.docs.get(self.active) {
                let uid = d.uid();
                self.close_doc(uid, false);
            }
        }
        if pressed(cmd, Key::R) {
            if let Some(t) = self.tab_mut() {
                t.show_results = !t.show_results;
            }
        }
        if pressed(cmd, Key::T) {
            self.settings.show_explorer = !self.settings.show_explorer;
        }
        if pressed(cmd, Key::F) {
            if let Some(t) = self.tab_mut() {
                t.find.open = true;
                t.find.focus = true;
            }
        }
        if pressed(Modifiers::COMMAND | Modifiers::ALT, Key::F) {
            if let Some(t) = self.tab_mut() {
                t.find.open = true;
                t.find.replace_open = true;
                t.find.focus = true;
            }
        }
        if pressed(cmd, Key::Slash) {
            if let Some(t) = self.tab_mut() {
                crate::docs::toggle_comment(t);
            }
        }
        if pressed(shift, Key::U) {
            if let Some(t) = self.tab_mut() {
                crate::docs::change_case(t, true);
            }
        }
        if pressed(shift, Key::L) {
            if let Some(t) = self.tab_mut() {
                crate::docs::change_case(t, false);
            }
        }
        if let Some(t) = self.tab_mut() {
            // With the IntelliSense list open, the editor handles Esc (and arrows/Enter/Tab) itself.
            if t.completion.is_none() && pressed(Modifiers::NONE, Key::Escape) {
                t.find.open = false;
            }
        }
        // Copy a selected result cell when no text box has focus.
        let copy = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        if copy && ctx.memory(|m| m.focused().is_none()) {
            if let Some(t) = self.tab() {
                if let Some((s, r, c)) = t.cell_sel {
                    if let Some(v) = t.results.get(s).and_then(|set| set.rows.get(r)).and_then(|row| row.get(c)) {
                        ctx.copy_text(v.clone().unwrap_or_else(|| "NULL".into()));
                    }
                }
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let sc = |k: Key| ctx.format_shortcut(&egui::KeyboardShortcut::new(Modifiers::COMMAND, k));
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Connect Object Explorer…").clicked() {
                    ui.close();
                    self.open_connect(None);
                }
                if ui.button("Disconnect All").clicked() {
                    ui.close();
                    self.servers.clear();
                    self.selected = None;
                }
                if ui.button("Import Servers from SSMS…").clicked() {
                    ui.close();
                    self.import_ssms();
                }
                ui.separator();
                if ui.add(egui::Button::new("New Query").shortcut_text(sc(Key::N))).clicked() {
                    ui.close();
                    self.new_query_here(ctx);
                }
                if ui.add(egui::Button::new("Open File…").shortcut_text(sc(Key::O))).clicked() {
                    ui.close();
                    self.open_file(ctx);
                }
                ui.separator();
                let q = self.tab().is_some();
                if ui.add_enabled(q, egui::Button::new("Save").shortcut_text(sc(Key::S))).clicked() {
                    ui.close();
                    self.save_tab(None, false);
                }
                if ui.add_enabled(q, egui::Button::new("Save As…")).clicked() {
                    ui.close();
                    self.save_tab(None, true);
                }
                if ui.add_enabled(!self.docs.is_empty(), egui::Button::new("Close").shortcut_text(sc(Key::W))).clicked() {
                    ui.close();
                    let uid = self.docs[self.active].uid();
                    self.close_doc(uid, false);
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.close();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                if ui.add(egui::Button::new("Find…").shortcut_text(sc(Key::F))).clicked() {
                    ui.close();
                    if let Some(t) = self.tab_mut() {
                        t.find.open = true;
                        t.find.focus = true;
                    }
                }
                if ui.add(egui::Button::new("Find and Replace…").shortcut_text(crate::ui::keys("⌥⌘F"))).clicked() {
                    ui.close();
                    if let Some(t) = self.tab_mut() {
                        t.find.open = true;
                        t.find.replace_open = true;
                        t.find.focus = true;
                    }
                }
                ui.separator();
                if ui.add(egui::Button::new("Comment / Uncomment Lines").shortcut_text(crate::ui::keys("⌘/"))).clicked() {
                    ui.close();
                    if let Some(t) = self.tab_mut() {
                        crate::docs::toggle_comment(t);
                    }
                }
                if ui.add(egui::Button::new("Make Uppercase").shortcut_text(crate::ui::keys("⇧⌘U"))).clicked() {
                    ui.close();
                    if let Some(t) = self.tab_mut() {
                        crate::docs::change_case(t, true);
                    }
                }
                if ui.add(egui::Button::new("Make Lowercase").shortcut_text(crate::ui::keys("⇧⌘L"))).clicked() {
                    ui.close();
                    if let Some(t) = self.tab_mut() {
                        crate::docs::change_case(t, false);
                    }
                }
            });
            ui.menu_button("View", |ui| {
                ui.checkbox(&mut self.settings.show_explorer, crate::ui::keys("Object Explorer  (⌘T)"));
                if let Some(t) = self.tab_mut() {
                    ui.checkbox(&mut t.show_results, crate::ui::keys("Results Pane  (⌘R)"));
                }
                ui.separator();
                ui.checkbox(&mut self.settings.dark, "Dark Theme");
                ui.horizontal(|ui| {
                    ui.label("Editor font size");
                    ui.add(egui::DragValue::new(&mut self.settings.font_size).range(9.0..=28.0).speed(0.2));
                });
            });
            ui.menu_button("Query", |ui| {
                if ui.add(egui::Button::new("Execute").shortcut_text(crate::ui::keys("F5 / ⌘↩"))).clicked() {
                    ui.close();
                    self.execute(ctx, RunKind::Normal);
                }
                if ui.add(egui::Button::new("Parse").shortcut_text(crate::ui::keys("⌘F5"))).clicked() {
                    ui.close();
                    self.execute(ctx, RunKind::Parse);
                }
                if ui.add(egui::Button::new("Cancel Executing Query").shortcut_text(crate::ui::keys("⌘."))).clicked() {
                    ui.close();
                    self.cancel();
                }
                ui.separator();
                if ui.add(egui::Button::new("Display Estimated Execution Plan").shortcut_text(crate::ui::keys("⌘L"))).clicked() {
                    ui.close();
                    self.execute(ctx, RunKind::EstimatedPlan);
                }
                if let Some(t) = self.tab_mut() {
                    ui.checkbox(&mut t.include_actual_plan, crate::ui::keys("Include Actual Execution Plan  (⌘M)"));
                }
                ui.checkbox(&mut self.settings.results_as_text, "Results to Text");
                if let Some(t) = self.tab_mut() {
                    ui.checkbox(&mut t.sqlcmd, "SQLCMD Mode").on_hover_text(":setvar, $(var), :r, :connect, :on error, !! commands");
                }
                ui.separator();
                if ui.button("Change Connection…").clicked() {
                    ui.close();
                    let tab = self.tab().map(|t| t.uid);
                    self.open_connect(tab);
                }
                ui.horizontal(|ui| {
                    ui.label("Max rows per result");
                    ui.add(egui::DragValue::new(&mut self.settings.max_rows).range(100..=5_000_000).speed(100));
                });
            });
            ui.menu_button("Tools", |ui| {
                let s = self.current_server_uid();
                if ui.add_enabled(s.is_some(), egui::Button::new("Activity Monitor")).clicked() {
                    ui.close();
                    if let Some(s) = s {
                        self.open_activity(ctx, s);
                    }
                }
                if ui.add_enabled(s.is_some(), egui::Button::new("Profiler (live trace)")).clicked() {
                    ui.close();
                    if let Some(s) = s {
                        self.open_profiler(ctx, s);
                    }
                }
                ui.separator();
                if ui.add_enabled(s.is_some(), egui::Button::new("Server Properties")).clicked() {
                    ui.close();
                    if let Some(s) = s {
                        self.open_task(ctx, s, None, Box::new(crate::props::ServerProps::new()));
                    }
                }
                ui.add_enabled_ui(s.is_some(), |ui| {
                    ui.menu_button("Server Reports", |ui| {
                        for (k, l) in crate::reports::SERVER_REPORTS {
                            if ui.button(*l).clicked() {
                                ui.close();
                                if let Some(s) = s {
                                    self.open_task(ctx, s, None, Box::new(crate::reports::Report::new(*k, None)));
                                }
                            }
                        }
                    });
                });
                if ui.add_enabled(s.is_some(), egui::Button::new("New Agent Job…")).clicked() {
                    ui.close();
                    if let Some(s) = s {
                        self.open_task(ctx, s, None, Box::new(crate::jobs::JobEditor::new(None)));
                    }
                }
                if ui.add_enabled(s.is_some(), egui::Button::new("Maintenance Plan Wizard…")).clicked() {
                    ui.close();
                    if let Some(s) = s {
                        self.open_task(ctx, s, None, Box::new(crate::jobs::MaintPlan::new()));
                    }
                }
                if s.is_none() {
                    ui.label(RichText::new("Connect to a server first.").weak());
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("Keyboard Shortcuts & About").clicked() {
                    ui.close();
                    self.about = true;
                }
            });
        });
    }

    pub fn open_connect(&mut self, tab: Option<usize>) {
        let info = self.recents.first().cloned().unwrap_or_default();
        let mut d = ConnectDialog::new(info, tab);
        self.prefill(&mut d);
        self.connect = Some(d);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            if ui.button("+ New Query").on_hover_text(crate::ui::keys("New query on the selected server (⌘N)")).clicked() {
                self.new_query_here(ctx);
            }
            if ui.button("Open…").on_hover_text(crate::ui::keys("Open a .sql file (⌘O)")).clicked() {
                self.open_file(ctx);
            }
            if ui.add_enabled(self.tab().is_some(), egui::Button::new("Save")).on_hover_text(crate::ui::keys("Save (⌘S)")).clicked() {
                self.save_tab(None, false);
            }
            ui.separator();

            let (dbs, cur, enabled, running, has_tab, actual) = match self.tab() {
                Some(t) => {
                    let dbs = t.server_uid.and_then(|s| self.server_idx(s)).map(|si| self.servers[si].databases.clone()).unwrap_or_default();
                    (dbs, t.database.clone(), t.conn == TabConn::Ready && t.running.is_none(), t.running.is_some(), true, t.include_actual_plan)
                }
                None => (Vec::new(), String::new(), false, false, false, false),
            };
            let mut choice = cur.clone();
            ui.add_enabled_ui(enabled, |ui| {
                egui::ComboBox::from_id_salt("dbpick")
                    .width(170.0)
                    .selected_text(if cur.is_empty() { "(no database)".to_string() } else { cur.clone() })
                    .show_ui(ui, |ui| {
                        for d in &dbs {
                            ui.selectable_value(&mut choice, d.clone(), d);
                        }
                    })
                    .response
                    .on_hover_text("Database for this query window");
            });
            if choice != cur {
                self.change_db(choice);
            }

            let exec = egui::Button::new(RichText::new("▶ Execute").color(Color32::WHITE).strong()).fill(Color32::from_rgb(0x2E, 0x8B, 0x3E));
            if ui.add_enabled(has_tab && !running, exec).on_hover_text(crate::ui::keys("Run the selection, or the whole script (F5 or ⌘↩)")).clicked() {
                self.execute(ctx, RunKind::Normal);
            }
            let cancel = egui::Button::new(RichText::new("■ Cancel").color(Color32::from_rgb(0xC0, 0x30, 0x30)));
            if ui.add_enabled(running, cancel).on_hover_text(crate::ui::keys("Cancel executing query (⌘.)")).clicked() {
                self.cancel();
            }
            if ui.add_enabled(has_tab && !running, egui::Button::new("✔ Parse")).on_hover_text(crate::ui::keys("Check syntax without running (⌘F5)")).clicked() {
                self.execute(ctx, RunKind::Parse);
            }
            if ui.add_enabled(has_tab && !running, egui::Button::new("Estimated Plan")).on_hover_text(crate::ui::keys("Display estimated execution plan (⌘L)")).clicked() {
                self.execute(ctx, RunKind::EstimatedPlan);
            }
            if ui.add_enabled(has_tab, egui::Button::new("Actual Plan").selected(actual)).on_hover_text(crate::ui::keys("Include actual execution plan when running (⌘M)")).clicked() {
                if let Some(t) = self.tab_mut() {
                    t.include_actual_plan = !t.include_actual_plan;
                }
            }
            ui.separator();
            let s = self.current_server_uid();
            if ui.add_enabled(s.is_some(), egui::Button::new("Activity Monitor")).on_hover_text("Live processes, waits and expensive queries").clicked() {
                if let Some(s) = s {
                    self.open_activity(ctx, s);
                }
            }
            if ui.add_enabled(s.is_some(), egui::Button::new("Profiler")).on_hover_text("Live trace of queries hitting the server").clicked() {
                if let Some(s) = s {
                    self.open_profiler(ctx, s);
                }
            }
        });
        ui.add_space(3.0);
    }

    fn status_color(&self) -> Color32 {
        match self.tab() {
            Some(t) if t.running.is_some() => Color32::from_rgb(0xB8, 0x86, 0x0B),
            Some(t) if t.last_ok == Some(false) || matches!(t.conn, TabConn::Failed(_)) => Color32::from_rgb(0xB0, 0x3A, 0x3A),
            Some(t) if t.conn == TabConn::Ready => ACCENT,
            _ => Color32::from_rgb(0x5A, 0x62, 0x70),
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let white = Color32::WHITE;
        ui.horizontal_centered(|ui| {
            ui.add_space(8.0);
            let Some(t) = self.tab() else {
                let txt = match self.docs.get(self.active) {
                    Some(d) => d.title(),
                    None if self.servers.is_empty() => "Not connected".into(),
                    None => "Ready".into(),
                };
                ui.label(RichText::new(txt).color(white));
                return;
            };
            let el = t.elapsed.unwrap_or_default();
            let (msg, elapsed) = match (&t.conn, t.running, t.last_ok) {
                (_, Some((_, st, _)), _) => ("Executing query…".to_string(), st.elapsed()),
                (TabConn::Failed(_), _, _) => ("Disconnected.".to_string(), el),
                (_, None, Some(true)) => ("Query executed successfully.".to_string(), el),
                (_, None, Some(false)) => ("Query completed with errors.".to_string(), el),
                (TabConn::Connecting, _, _) => ("Connecting…".to_string(), Duration::ZERO),
                (TabConn::Ready, _, _) => ("Connected.".to_string(), Duration::ZERO),
                (TabConn::None, _, _) => ("Not connected — press Execute to choose a server.".to_string(), Duration::ZERO),
            };
            if t.running.is_some() {
                ui.add(egui::Spinner::new().size(12.0).color(white));
            }
            ui.label(RichText::new(msg).color(white));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                let rows: usize = t.results.iter().map(|r| r.rows.len()).sum();
                let secs = elapsed.as_secs();
                let cells = [
                    format!("{rows} rows"),
                    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60),
                    if t.database.is_empty() { "-".into() } else { t.database.clone() },
                    if t.login.is_empty() { "-".into() } else { format!("{} ({})", t.login, t.spid) },
                    t.info.as_ref().map(|i| i.server.clone()).unwrap_or_else(|| "-".into()),
                ];
                for (i, c) in cells.iter().enumerate() {
                    if i > 0 {
                        ui.label(RichText::new("|").color(Color32::from_white_alpha(90)));
                    }
                    ui.label(RichText::new(c).color(white));
                }
            });
        });
    }

    fn explorer_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(4.0);
        self.registered_panel(ui, ctx);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Object Explorer").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("⟳").on_hover_text("Refresh the selected item").clicked() {
                    if let Some((suid, nid)) = self.selected {
                        if let Some(si) = self.server_idx(suid) {
                            self.refresh_node(si, nid);
                        }
                    }
                }
                if ui.small_button("Connect").on_hover_text("Connect to a server").clicked() {
                    self.open_connect(None);
                }
            });
        });
        ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Filter loaded items…").desired_width(f32::INFINITY));
        ui.separator();

        let mut events = Vec::new();
        let mut want_connect = false;
        let filter = self.filter.to_lowercase();
        egui::ScrollArea::both().id_salt("tree").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if self.servers.is_empty() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No servers connected").weak());
                    ui.add_space(6.0);
                    if ui.button("Connect to a server…").clicked() {
                        want_connect = true;
                    }
                });
            }
            for s in &self.servers {
                let sel = self.selected.filter(|(u, _)| *u == s.uid).map(|x| x.1);
                let mut ev = Vec::new();
                explorer::draw_tree(ui, &s.root, 0, sel, &filter, &mut ev);
                match &s.status {
                    SrvStatus::Connecting => {
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            ui.spinner();
                            ui.label(RichText::new("Connecting…").weak());
                        });
                    }
                    SrvStatus::Failed(e) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(24.0);
                            ui.colored_label(Color32::from_rgb(0xC0, 0x40, 0x40), format!("Disconnected: {e}"));
                        });
                    }
                    _ => {}
                }
                events.extend(ev.into_iter().map(|e| (s.uid, e)));
            }
        });
        if want_connect {
            self.open_connect(None);
        }
        for (suid, ev) in events {
            self.guarded(|app| app.tree_event(ctx, suid, ev));
        }
    }

    fn tree_event(&mut self, ctx: &egui::Context, suid: usize, ev: TreeEvent) {
        let Some(si) = self.server_idx(suid) else { return };
        match ev {
            TreeEvent::Select(id) => self.selected = Some((suid, id)),
            TreeEvent::Toggle(id) => {
                let mut load = false;
                if let Some(n) = self.servers[si].root.find_mut(id) {
                    n.expanded = !n.expanded;
                    load = n.expanded && matches!(n.load, Load::NotLoaded | Load::Failed(_));
                }
                if load {
                    self.load_node(si, id);
                }
            }
            TreeEvent::Context(id, action) => {
                let Some(n) = self.servers[si].root.find_mut(id).map(|n| n.clone()) else { return };
                self.context_action(ctx, si, &n, action);
            }
            TreeEvent::Open(id) => {
                let Some(n) = self.servers[si].root.find_mut(id).map(|n| n.clone()) else { return };
                if matches!(n.kind, Kind::Login | Kind::User | Kind::Role | Kind::ServerRole | Kind::Job | Kind::MaintPlan | Kind::QsReport) {
                    self.context_action(ctx, si, &n, ContextAction::Properties);
                }
            }
        }
    }

    fn context_action(&mut self, ctx: &egui::Context, si: usize, n: &Node, action: ContextAction) {
        let suid = self.servers[si].uid;
        let (db, schema, name) = (n.db.clone(), n.schema.clone(), n.name.clone());
        let script = |app: &mut App, db: Option<String>, text: String, title: &str| {
            app.new_query(ctx, Some(suid), db, text, Some(title.to_string()), false);
        };
        match action {
            ContextAction::NewQuery => {
                let db = if n.kind == Kind::Database { Some(n.db.clone()) } else { None };
                self.new_query(ctx, Some(suid), db, String::new(), None, false);
            }
            ContextAction::Refresh => self.refresh_node(si, n.id),
            ContextAction::Disconnect => {
                self.servers.remove(si);
                self.selected = None;
            }
            ContextAction::CopyName => {
                let text = match n.kind {
                    Kind::Table | Kind::View | Kind::Proc | Kind::Function => n.two_part(),
                    Kind::Database => db::quote(&n.db),
                    _ => db::quote(&n.label),
                };
                ctx.copy_text(text);
                self.toast("Copied name to clipboard");
            }
            ContextAction::EditTop => self.open_editor(ctx, suid, db, schema, name),
            ContextAction::SelectTop | ContextAction::ScriptSelect => {
                let run = action == ContextAction::SelectTop;
                let q = explorer::columns_query(&db, &n.full_name());
                self.server_request(si, q, Pending::Script(ScriptJob::SelectTop { db, schema, name, run }));
            }
            ContextAction::ScriptCreate if n.kind == Kind::Table => {
                let q = explorer::columns_query(&db, &n.full_name());
                self.server_request(si, q, Pending::Script(ScriptJob::CreateTable { db, schema, name }));
            }
            ContextAction::ScriptCreate | ContextAction::ScriptAlter => {
                let q = format!("SELECT m.definition FROM {}.sys.sql_modules m WHERE m.object_id = OBJECT_ID({})", db::quote(&db), db::lit(&n.full_name()));
                let alter = action == ContextAction::ScriptAlter;
                self.server_request(si, q, Pending::Script(ScriptJob::Definition { db, schema, name, alter }));
            }
            ContextAction::ScriptDrop => {
                let what = match n.kind {
                    Kind::Table => "TABLE",
                    Kind::View => "VIEW",
                    Kind::Proc => "PROCEDURE",
                    _ => "FUNCTION",
                };
                let text = format!("USE {}\nGO\n\nDROP {what} IF EXISTS {}\nGO\n", db::quote(&db), n.two_part());
                script(self, Some(db), text, &format!("{schema}.{name}.sql"));
            }
            ContextAction::ExecuteProc => {
                let q = explorer::params_query(&db, &n.full_name());
                self.server_request(si, q, Pending::Script(ScriptJob::ExecProc { db, schema, name }));
            }
            ContextAction::ActivityMonitor => self.open_activity(ctx, suid),
            ContextAction::Profiler => self.open_profiler(ctx, suid),
            ContextAction::BackUp => script(self, Some("master".into()), scripts::backup(&db), &format!("Backup {db}.sql")),
            ContextAction::Restore => {
                let d = if n.kind == Kind::Database { Some(db.as_str()) } else { None };
                script(self, Some("master".into()), scripts::restore(d), "Restore.sql")
            }
            ContextAction::TakeOffline => script(self, Some("master".into()), scripts::set_online(&db, false), &format!("Offline {db}.sql")),
            ContextAction::BringOnline => {
                self.server_request(si, format!("ALTER DATABASE {} SET ONLINE", db::quote(&db)), Pending::DbOnline(db.clone(), true));
                self.toast(format!("Bringing {db} online…"));
            }
            ContextAction::NewDatabase => script(self, Some("master".into()), scripts::new_database(), "NewDatabase.sql"),
            ContextAction::NewTable => script(self, Some(db.clone()), scripts::new_table(&db), "NewTable.sql"),
            ContextAction::NewView => script(self, Some(db.clone()), scripts::new_view(&db), "NewView.sql"),
            ContextAction::NewProc => script(self, Some(db.clone()), scripts::new_proc(&db), "NewProcedure.sql"),
            ContextAction::NewLogin => self.open_task(ctx, suid, None, Box::new(crate::props::LoginProps::new(None))),
            ContextAction::Properties => {
                use crate::props::*;
                let page: Box<dyn crate::task::Page> = match n.kind {
                    Kind::Server => Box::new(ServerProps::new()),
                    Kind::Database => Box::new(DatabaseProps::new(&db)),
                    Kind::Table => Box::new(TableProps::new(&db, &schema, &name)),
                    Kind::Login => Box::new(LoginProps::new(Some(&n.label))),
                    Kind::User => Box::new(UserProps::new(&db, Some(&name))),
                    Kind::Role => Box::new(RoleProps::new(&db, Some(&name))),
                    Kind::ServerRole => Box::new(RoleProps::new("", Some(&name))),
                    Kind::Job | Kind::MaintPlan => Box::new(crate::jobs::JobEditor::new(Some(&name))),
                    Kind::QsReport => match crate::reports::kind_from_key(&name) {
                        Some(k) => Box::new(crate::reports::Report::new(k, Some(&db))),
                        None => return,
                    },
                    _ => return,
                };
                let open_db = if db.is_empty() { None } else { Some(db.clone()) };
                self.open_task(ctx, suid, open_db, page);
            }
            ContextAction::NewUser => self.open_task(ctx, suid, Some(db.clone()), Box::new(crate::props::UserProps::new(&db, None))),
            ContextAction::NewRole => self.open_task(ctx, suid, Some(db.clone()), Box::new(crate::props::RoleProps::new(&db, None))),
            ContextAction::NewSchema => script(
                self,
                Some(db.clone()),
                format!("USE {}\nGO\n\nCREATE SCHEMA [new_schema] AUTHORIZATION [dbo];\nGO\n", db::quote(&db)),
                "NewSchema.sql",
            ),
            ContextAction::NewJob => self.open_task(ctx, suid, None, Box::new(crate::jobs::JobEditor::new(None))),
            ContextAction::NewMaintPlan => self.open_task(ctx, suid, None, Box::new(crate::jobs::MaintPlan::new())),
            ContextAction::StopJob => {
                let parent = self.servers[si].root.parent_of(n.id).unwrap_or(n.id);
                self.server_request(si, format!("EXEC msdb.dbo.sp_stop_job @job_name = {}", db::lit(&name)), Pending::ActionRefresh(format!("Stop job {name}"), parent));
            }
            ContextAction::EnableJob(on) => {
                let parent = self.servers[si].root.parent_of(n.id).unwrap_or(n.id);
                let label = format!("{} job {name}", if on { "Enable" } else { "Disable" });
                self.server_request(si, format!("EXEC msdb.dbo.sp_update_job @job_name = {}, @enabled = {}", db::lit(&name), on as i32), Pending::ActionRefresh(label, parent));
            }
            ContextAction::DeleteObject => {
                let (target_db, stmt) = match n.kind {
                    Kind::Login => ("master".to_string(), format!("DROP LOGIN {}", db::quote(&n.label))),
                    Kind::User => (db.clone(), format!("DROP USER {}", db::quote(&name))),
                    Kind::Role => (db.clone(), format!("DROP ROLE {}", db::quote(&name))),
                    Kind::Schema => (db.clone(), format!("DROP SCHEMA {}", db::quote(&name))),
                    Kind::Job | Kind::MaintPlan => ("msdb".to_string(), format!("EXEC msdb.dbo.sp_delete_job @job_name = {}, @delete_unused_schedule = 1", db::lit(&name))),
                    _ => return,
                };
                let text = format!("-- Review, then press Execute to delete.\nUSE {}\nGO\n\n{stmt};\nGO\n", db::quote(&target_db));
                script(self, Some(target_db), text, &format!("Delete {}.sql", n.label));
            }
            ContextAction::GenerateScripts => self.open_task(ctx, suid, Some(db.clone()), Box::new(crate::genscripts::GenScripts::new(&db))),
            ContextAction::ImportFlatFile => {
                let target = if n.kind == Kind::Table { Some((schema.as_str(), name.as_str())) } else { None };
                self.open_task(ctx, suid, Some(db.clone()), Box::new(crate::transfer::Import::new(&db, target)));
            }
            ContextAction::ExportData => {
                let two = if matches!(n.kind, Kind::Table | Kind::View) { Some(format!("{schema}.{name}")) } else { None };
                self.open_task(ctx, suid, Some(db.clone()), Box::new(crate::transfer::Export::new(&db, two.as_deref())));
            }
            ContextAction::Report(k) => {
                let rdb = if n.kind == Kind::Server { None } else { Some(db.clone()) };
                self.open_task(ctx, suid, rdb.clone(), Box::new(crate::reports::Report::new(k, rdb.as_deref())));
            }
            ContextAction::StartJob => {
                self.server_request(si, scripts::start_job(&n.name), Pending::Action(format!("Start job {}", n.name)));
            }
            ContextAction::JobHistory => {
                self.new_query(ctx, Some(suid), Some("msdb".into()), scripts::job_history(&n.name), Some(format!("{} history.sql", n.name)), true);
            }
        }
    }
}
