//! Dialogs: Connect to Server, save/quit confirmations, About, toasts.

use std::time::Duration;

use eframe::egui::{self, vec2, Align, Color32, Key, Layout, RichText};

use crate::app::App;
use crate::db::{AuthKind, Encrypt};
use crate::scripts;
use crate::ui::ACCENT;

impl App {
    pub fn dialogs(&mut self, ctx: &egui::Context) {
        self.connect_dialog(ctx);
        self.bulk_dialog(ctx);

        if let Some(uid) = self.confirm_close {
            let title = self.docs.iter().find(|d| d.uid() == uid).map(|d| d.title()).unwrap_or_default();
            let mut choice = None;
            egui::Modal::new(egui::Id::unique("confirm_close")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.heading("Save changes?");
                ui.label(format!("Save changes to {} before closing?", title.trim_end_matches(" *")));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        choice = Some(0);
                    }
                    if ui.button("Don't Save").clicked() {
                        choice = Some(1);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(2);
                    }
                });
            });
            match choice {
                Some(0) => {
                    self.confirm_close = None;
                    if self.save_tab(Some(uid), false) {
                        self.close_doc(uid, true);
                    }
                }
                Some(1) => {
                    self.confirm_close = None;
                    self.close_doc(uid, true);
                }
                Some(_) => self.confirm_close = None,
                None => {}
            }
        }

        if self.confirm_quit {
            let n = self.docs.iter().filter(|d| d.dirty()).count();
            let mut choice = None;
            egui::Modal::new(egui::Id::unique("confirm_quit")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading("Quit?");
                ui.label(format!("{n} query window{} unsaved changes.", if n == 1 { " has" } else { "s have" }));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Quit without saving").clicked() {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
            match choice {
                Some(true) => {
                    self.confirm_quit = false;
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Some(false) => self.confirm_quit = false,
                None => {}
            }
        }

        if self.about {
            let versions: Vec<String> =
                self.servers.iter().filter(|s| !s.version.is_empty()).map(|s| format!("{} — SQL Server {}", s.info.server, s.version)).collect();
            let r = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
                ui.set_width(440.0);
                ui.heading("Query Desk");
                ui.label("A native desktop client for Microsoft SQL Server and Azure SQL.");
                ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).weak());
                for v in &versions {
                    ui.label(RichText::new(v).weak());
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Keyboard shortcuts").strong());
                egui::Grid::new("keys").num_columns(2).striped(true).show(ui, |ui| {
                    for (k, what) in [
                        ("F5  or  ⌘↩", "Execute (selection or whole script)"),
                        ("⌘F5", "Parse"),
                        ("⌘.", "Cancel executing query"),
                        ("⌘L", "Display estimated execution plan"),
                        ("⌘M", "Include actual execution plan"),
                        ("⌘N / ⌘O / ⌘S / ⌘W", "New, open, save, close"),
                        ("⌘F / ⌥⌘F", "Find / Find and replace"),
                        ("⌘/", "Comment or uncomment lines"),
                        ("⇧⌘U / ⇧⌘L", "Uppercase / lowercase"),
                        ("⌘R / ⌘T", "Show or hide results / Object Explorer"),
                    ] {
                        ui.label(RichText::new(crate::ui::keys(k)).monospace());
                        ui.label(what);
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);
                ui.button("Close").clicked()
            });
            if r.inner || r.should_close() {
                self.about = false;
            }
        }

        if let Some(report) = self.crash_report.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("crash_report")).show(ctx, |ui| {
                ui.set_width(520.0);
                ui.heading("Query Desk closed unexpectedly last time");
                ui.label("Sorry about that. Please copy the details below and send them along so it can be fixed.");
                ui.add_space(6.0);
                let first: String = report.lines().take(4).collect::<Vec<_>>().join("\n");
                ui.label(RichText::new(first).monospace());
                egui::CollapsingHeader::new("Technical details").show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(&report).monospace().size(11.0)).wrap_mode(egui::TextWrapMode::Extend));
                    });
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Copy details").clicked() {
                        ctx.copy_text(report.clone());
                        close = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            if close {
                self.crash_report = None;
            }
        }

        if let Some((msg, at)) = &self.toast {
            if at.elapsed() > Duration::from_secs(4) {
                self.toast = None;
            } else {
                let msg = msg.clone();
                egui::Area::new(egui::Id::unique("toast")).anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -40.0)).show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(msg);
                    });
                });
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
    }

    fn connect_dialog(&mut self, ctx: &egui::Context) {
        let recents = self.recents.clone();
        let registered = self.registered.clone();
        let reg_groups = crate::registry::groups(&registered);
        let has_servers = !self.servers.is_empty();
        let screenshot = self.shot.is_some();
        let Some(d) = &mut self.connect else { return };
        let mut action: Option<bool> = None;
        let mut save_only = false;
        let busy = d.waiting_for.is_some();
        let resp = egui::Modal::new(egui::Id::unique("connect")).show(ctx, |ui| {
            ui.set_width(500.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 7.0, ACCENT);
                for i in 0..3 {
                    let y = r.top() + 8.0 + i as f32 * 6.0;
                    let rr = egui::Rect::from_min_size(egui::pos2(r.left() + 8.0, y), vec2(16.0, 4.0));
                    ui.painter().rect_filled(rr, 2.0, Color32::from_white_alpha(225));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new("Connect to Server").size(18.0).strong());
                    ui.label(RichText::new("Microsoft SQL Server · Azure SQL").weak());
                });
            });
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            // On small screens the middle scrolls, so the buttons below always stay on screen.
            let body_max = (ctx.content_rect().height() - 220.0).max(200.0);
            egui::ScrollArea::vertical().id_salt("conn_body").max_height(body_max).auto_shrink([false, true]).show(ui, |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                egui::Grid::new("conn_grid").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                    ui.label("Server type:");
                    ui.label(RichText::new("Database Engine").weak());
                    ui.end_row();

                    ui.label("Server name:");
                    ui.horizontal(|ui| {
                        let te = ui.add(egui::TextEdit::singleline(&mut d.info.server).hint_text("host, host,port or host\\instance").desired_width(250.0));
                        if !d.focus_done {
                            te.request_focus();
                            d.focus_done = true;
                        }
                        ui.add_enabled_ui(!recents.is_empty(), |ui| {
                            ui.menu_button("Recent", |ui| {
                                for r in &recents {
                                    if ui.button(r.title()).clicked() {
                                        d.info = r.clone();
                                        if !screenshot {
                                            if let Some(pw) = crate::keychain::get(&d.info) {
                                                d.info.secret = pw;
                                                d.save_password = true;
                                                d.prefilled = true;
                                            }
                                        }
                                        ui.close();
                                    }
                                }
                            })
                            .response
                            .on_hover_text("Recent servers");
                        });
                        ui.add_enabled_ui(!registered.is_empty(), |ui| {
                            ui.menu_button("Registered", |ui| {
                                for g in &reg_groups {
                                    let title = if g.is_empty() { "Ungrouped" } else { g.as_str() };
                                    ui.menu_button(title, |ui| {
                                        for (i, r) in registered.iter().enumerate().filter(|(_, r)| r.group.trim() == g) {
                                            if ui.button(r.info.title()).clicked() {
                                                d.info = r.info.clone();
                                                if !screenshot {
                                                    if let Some(pw) = crate::keychain::get(&d.info) {
                                                        d.info.secret = pw;
                                                        d.prefilled = true;
                                                    }
                                                }
                                                d.save_password = r.save_password || d.prefilled;
                                                d.register = true;
                                                d.group = r.group.clone();
                                                d.editing = Some(i);
                                                ui.close();
                                            }
                                        }
                                    });
                                }
                            })
                            .response
                            .on_hover_text("Registered Servers");
                        });
                    });
                    ui.end_row();

                    ui.label("Authentication:");
                    egui::ComboBox::from_id_salt("auth").width(316.0).selected_text(d.info.auth.label()).show_ui(ui, |ui| {
                        for a in AuthKind::ALL {
                            ui.selectable_value(&mut d.info.auth, a, a.label());
                        }
                    });
                    ui.end_row();

                    match d.info.auth {
                        AuthKind::SqlLogin | AuthKind::Windows => {
                            ui.label("Login:");
                            let hint = if d.info.auth == AuthKind::Windows { "DOMAIN\\user" } else { "sa" };
                            ui.add(egui::TextEdit::singleline(&mut d.info.user).hint_text(hint).desired_width(316.0));
                            ui.end_row();
                            ui.label("Password:");
                            let pw = ui.add(egui::TextEdit::singleline(&mut d.info.secret).password(true).desired_width(316.0));
                            if pw.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                action = Some(true);
                            }
                            ui.end_row();
                        }
                        AuthKind::Integrated => {
                            ui.label("");
                            ui.label(
                                RichText::new(if cfg!(windows) {
                                    "Signs in as the Windows account you are logged on with."
                                } else {
                                    "Uses the Kerberos ticket this computer already has (from kinit or Ticket Viewer). It must be able to reach the domain."
                                })
                                    .weak()
                                    .small(),
                            );
                            ui.end_row();
                        }
                        AuthKind::EntraToken => {
                            ui.label("Access token:");
                            ui.add(egui::TextEdit::singleline(&mut d.info.secret).password(true).hint_text("token for https://database.windows.net/").desired_width(316.0));
                            ui.end_row();
                        }
                    }

                    ui.label("Database:");
                    ui.add(egui::TextEdit::singleline(&mut d.info.database).hint_text("<default>").desired_width(316.0));
                    ui.end_row();

                    ui.label("Encrypt:");
                    egui::ComboBox::from_id_salt("enc").width(316.0).selected_text(d.info.encrypt.label()).show_ui(ui, |ui| {
                        for e in [Encrypt::Mandatory, Encrypt::Optional, Encrypt::Strict, Encrypt::Off] {
                            ui.selectable_value(&mut d.info.encrypt, e, e.label());
                        }
                    });
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(&mut d.info.trust_cert, "Trust server certificate");
                    ui.end_row();

                    ui.label("Timeout:");
                    ui.add(egui::DragValue::new(&mut d.info.timeout_secs).range(1..=300).suffix(" s"));
                    ui.end_row();

                    if matches!(d.info.auth, AuthKind::SqlLogin | AuthKind::Windows) {
                        ui.label("");
                        let store = crate::keychain::STORE;
                        let tip = if d.info.auth == AuthKind::Windows {
                            format!("Stored in the {store} once per Windows login, so every server using this login can use it.")
                        } else {
                            format!("Stored in the {store} for this login on this server.")
                        };
                        ui.checkbox(&mut d.save_password, format!("Save password in the {store}")).on_hover_text(tip);
                        ui.end_row();
                    }

                    ui.label("");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut d.register, "Add to Registered Servers");
                        if d.register {
                            ui.label("Group:");
                            ui.add(egui::TextEdit::singleline(&mut d.group).hint_text("e.g. Production").desired_width(120.0));
                            if !reg_groups.is_empty() {
                                ui.menu_button("Groups", |ui| {
                                    for g in reg_groups.iter().filter(|g| !g.is_empty()) {
                                        if ui.button(g).clicked() {
                                            d.group = g.clone();
                                            ui.close();
                                        }
                                    }
                                });
                            }
                        }
                    });
                    ui.end_row();
                });

                ui.add_space(4.0);
                egui::CollapsingHeader::new("Use a connection string").default_open(false).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut d.conn_string)
                            .hint_text("Server=myhost,1433;Database=Sales;User Id=dev;Password=…;TrustServerCertificate=True")
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    if ui.button("Fill in from connection string").clicked() {
                        match scripts::apply_conn_string(&d.conn_string, &mut d.info) {
                            Ok(()) => d.error = None,
                            Err(e) => d.error = Some(e),
                        }
                    }
                });
            });

            if let Some(e) = &d.error {
                ui.add_space(6.0);
                egui::Frame::new().fill(Color32::from_rgba_unmultiplied(0xC0, 0x30, 0x30, 30)).inner_margin(8).corner_radius(4).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.colored_label(Color32::from_rgb(0xC0, 0x30, 0x30), format!("Cannot connect to {}.", d.info.server));
                    let (main, details) = match e.split_once("\n\nDetails: ") {
                        Some((m, d)) => (m.to_string(), Some(d.to_string())),
                        None => (e.clone(), None),
                    };
                    ui.label(main);
                    if let Some(det) = &details {
                        ui.add_space(4.0);
                        egui::CollapsingHeader::new("Technical details").id_salt("conn_err_details").show(ui, |ui| {
                            ui.label(RichText::new(det).monospace().small());
                        });
                    }
                    if ui.small_button("Copy details").on_hover_text("Copy the full message to send to whoever helps you").clicked() {
                        ui.ctx().copy_text(format!("Server: {}\nAuthentication: {}\nEncrypt: {}\n\n{}", d.info.server, d.info.auth.label(), d.info.encrypt.label(), e));
                    }
                });
            }

            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if busy {
                    ui.spinner();
                    ui.label("Connecting…");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        action = Some(false);
                    }
                    let ok = !d.info.server.trim().is_empty();
                    let btn = egui::Button::new(RichText::new("Connect").color(Color32::WHITE).strong()).fill(ACCENT);
                    if ui.add_enabled(ok && !busy, btn).clicked() {
                        action = Some(true);
                    }
                    if d.register && ui.add_enabled(ok && !busy, egui::Button::new("Save to list")).on_hover_text("Save in Registered Servers without connecting").clicked() {
                        save_only = true;
                    }
                });
            });
        });
        if resp.should_close() && !busy && !screenshot && has_servers {
            action = Some(false);
        }
        if save_only {
            if let Some(d) = self.connect.take() {
                if d.save_password && !screenshot {
                    if let Err(e) = crate::keychain::set(&d.info) {
                        self.toast(format!("Could not save the password in the {}: {e}", crate::keychain::STORE));
                    }
                }
                self.upsert_registered(&d);
                self.toast(format!("Saved {} in Registered Servers", d.info.server));
            }
            return;
        }
        match action {
            Some(true) => {
                let info = d.info.clone();
                d.error = None;
                let uid = self.start_server(ctx, info);
                if let Some(d) = &mut self.connect {
                    d.waiting_for = Some(uid);
                }
            }
            Some(false) => {
                if let Some(uid) = d.waiting_for {
                    self.servers.retain(|s| s.uid != uid);
                }
                self.connect = None;
            }
            None => {}
        }
    }
}
