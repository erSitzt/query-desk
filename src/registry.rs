//! Registered Servers: a saved, grouped list of servers for people who work with many.
//! Double-click connects (using a password saved in the Keychain if there is one).

use eframe::egui::{self, Color32, RichText};
use serde::{Deserialize, Serialize};

use crate::app::{App, ConnectDialog, SrvStatus};
use crate::db::{AuthKind, ConnInfo};
use crate::keychain;

pub const REGISTERED_KEY: &str = "registered_servers";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registered {
    /// Group (folder) in the list; empty means "Ungrouped".
    pub group: String,
    pub info: ConnInfo,
    #[serde(default)]
    pub save_password: bool,
}

impl Registered {
    pub fn same_server(&self, info: &ConnInfo) -> bool {
        self.info.server.trim().eq_ignore_ascii_case(info.server.trim()) && self.info.auth == info.auth && self.info.user.eq_ignore_ascii_case(&info.user)
    }
}

/// "Add several servers" form.
pub struct BulkAdd {
    pub group: String,
    pub servers: String,
    pub template: ConnInfo,
    pub save_password: bool,
}

/// Split pasted text into server names (one per line, or separated by commas/semicolons).
pub fn parse_server_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split(['\n', ';', '\t']) {
        // "host,1433" is a port, so only split on commas followed by a space or when no digits follow.
        let pieces: Vec<&str> = if part.contains(", ") { part.split(", ").collect() } else { vec![part] };
        for p in pieces {
            let s = p.trim().trim_matches('"').trim();
            if !s.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(s)) {
                out.push(s.to_string());
            }
        }
    }
    out
}

pub fn groups(list: &[Registered]) -> Vec<String> {
    let mut g: Vec<String> = list.iter().map(|r| r.group.trim().to_string()).collect();
    g.sort_by_key(|s| (s.is_empty(), s.to_lowercase()));
    g.dedup();
    g
}

enum RegAction {
    Connect(usize),
    NewQuery(usize),
    Edit(usize),
    Remove(usize),
    ConnectGroup(String),
    Add,
    AddSeveral,
    ImportSsms,
}

impl App {
    fn is_connected(&self, info: &ConnInfo) -> bool {
        self.servers.iter().any(|s| {
            matches!(s.status, SrvStatus::Connected)
                && s.info.server.trim().eq_ignore_ascii_case(info.server.trim())
                && s.info.auth == info.auth
                && s.info.user.eq_ignore_ascii_case(&info.user)
        })
    }

    fn connected_uid(&self, info: &ConnInfo) -> Option<usize> {
        self.servers
            .iter()
            .find(|s| {
                !matches!(s.status, SrvStatus::Failed(_))
                    && s.info.server.trim().eq_ignore_ascii_case(info.server.trim())
                    && s.info.auth == info.auth
                    && s.info.user.eq_ignore_ascii_case(&info.user)
            })
            .map(|s| s.uid)
    }

    /// Put a saved password into the connect window (and tick "Save password").
    pub fn prefill(&self, d: &mut ConnectDialog) {
        if self.shot.is_some() || !d.info.secret.is_empty() {
            return;
        }
        if let Some(pw) = keychain::get(&d.info) {
            d.info.secret = pw;
            d.save_password = true;
            d.prefilled = true;
        }
    }

    /// Fill in a saved password, if the person chose to keep one.
    pub fn with_saved_secret(&self, mut info: ConnInfo) -> ConnInfo {
        if info.secret.is_empty() && self.shot.is_none() {
            if let Some(pw) = keychain::get(&info) {
                info.secret = pw;
            }
        }
        info
    }

    fn needs_secret(info: &ConnInfo) -> bool {
        matches!(info.auth, AuthKind::SqlLogin | AuthKind::Windows | AuthKind::EntraToken) && info.secret.is_empty()
    }

    /// Connect to a registered server: straight away if nothing is missing, otherwise ask.
    pub fn connect_registered(&mut self, ctx: &egui::Context, i: usize) {
        let Some(r) = self.registered.get(i).cloned() else { return };
        if let Some(uid) = self.connected_uid(&r.info) {
            if let Some(si) = self.server_idx(uid) {
                self.selected = Some((uid, self.servers[si].root.id));
            }
            self.toast(format!("Already connected to {}", r.info.server));
            return;
        }
        let mut d = ConnectDialog::new(r.info.clone(), None);
        d.save_password = r.save_password;
        self.prefill(&mut d);
        let info = d.info.clone();
        d.register = true;
        d.group = r.group.clone();
        d.editing = Some(i);
        if !Self::needs_secret(&info) {
            let uid = self.start_server(ctx, info);
            d.waiting_for = Some(uid);
        }
        self.connect = Some(d);
    }

    fn connect_group(&mut self, ctx: &egui::Context, group: &str) {
        let mut started = 0;
        let mut missing = Vec::new();
        for r in self.registered.clone() {
            if r.group.trim() != group {
                continue;
            }
            if self.connected_uid(&r.info).is_some() {
                continue;
            }
            let info = self.with_saved_secret(r.info.clone());
            if Self::needs_secret(&info) {
                missing.push(info.server.clone());
                continue;
            }
            self.start_server(ctx, info);
            started += 1;
        }
        let mut msg = format!("Connecting to {started} server{}", if started == 1 { "" } else { "s" });
        if !missing.is_empty() {
            msg.push_str(&format!("; {} need a password first (double-click them)", missing.len()));
        }
        self.toast(msg);
    }

    /// After a successful connect from the dialog: keep the password and the list entry if asked.
    pub fn after_dialog_connect(&mut self, d: &ConnectDialog) {
        if self.shot.is_some() {
            return;
        }
        if d.save_password {
            if let Err(e) = keychain::set(&d.info) {
                self.toast(format!("Could not save the password in the {}: {e}", crate::keychain::STORE));
            }
        } else if d.prefilled {
            keychain::forget(&d.info);
        }
        if d.register {
            self.upsert_registered(d);
        }
    }

    pub fn upsert_registered(&mut self, d: &ConnectDialog) {
        let mut info = d.info.clone();
        info.secret.clear();
        let entry = Registered { group: d.group.trim().to_string(), info, save_password: d.save_password };
        match d.editing.filter(|&i| i < self.registered.len()) {
            Some(i) => self.registered[i] = entry,
            None => match self.registered.iter().position(|r| r.same_server(&entry.info)) {
                Some(i) => self.registered[i] = entry,
                None => self.registered.push(entry),
            },
        }
    }

    /// The Registered Servers list shown above the Object Explorer tree.
    pub fn registered_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut act: Option<RegAction> = None;
        let n = self.registered.len();
        egui::CollapsingHeader::new(RichText::new(format!("Registered Servers ({n})")).strong())
            .id_salt("registered")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("+ Add…").on_hover_text("Add a server to this list").clicked() {
                        act = Some(RegAction::Add);
                    }
                    if ui.small_button("Add several…").on_hover_text("Paste a list of servers into a group").clicked() {
                        act = Some(RegAction::AddSeveral);
                    }
                    if ui
                        .small_button("Import from SSMS…")
                        .on_hover_text("Import a Registered Servers export (.regsrvr), RegSrvr.xml or UserSettings.xml from SSMS on Windows")
                        .clicked()
                    {
                        act = Some(RegAction::ImportSsms);
                    }
                });
                if n == 0 {
                    ui.label(RichText::new("Save servers here to connect with a double-click. Tick “Add to Registered Servers” when connecting, or paste a list.").weak().small());
                    return;
                }
                if n > 6 {
                    ui.add(egui::TextEdit::singleline(&mut self.reg_filter).hint_text("Find a server…").desired_width(f32::INFINITY));
                }
                let filter = self.reg_filter.to_lowercase();
                let green = Color32::from_rgb(0x2E, 0xA0, 0x4E);
                let grey = ui.visuals().weak_text_color();
                egui::ScrollArea::vertical().id_salt("reg_scroll").max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
                    for g in groups(&self.registered) {
                        let members: Vec<usize> = (0..n)
                            .filter(|&i| self.registered[i].group.trim() == g)
                            .filter(|&i| filter.is_empty() || self.registered[i].info.server.to_lowercase().contains(&filter) || g.to_lowercase().contains(&filter))
                            .collect();
                        if members.is_empty() {
                            continue;
                        }
                        let title = if g.is_empty() { "Ungrouped".to_string() } else { g.clone() };
                        let head = egui::CollapsingHeader::new(format!("{title} ({})", members.len()))
                            .id_salt(("reg_group", &g))
                            .default_open(true)
                            .open(if filter.is_empty() { None } else { Some(true) })
                            .show(ui, |ui| {
                                for i in members {
                                    let r = &self.registered[i];
                                    let on = self.is_connected(&r.info);
                                    ui.horizontal(|ui| {
                                        let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                                        ui.painter().circle_filled(dot.center(), 3.5, if on { green } else { grey });
                                        let who = match r.info.auth {
                                            AuthKind::Integrated => "Kerberos".to_string(),
                                            AuthKind::EntraToken => "Entra".to_string(),
                                            _ => r.info.user.clone(),
                                        };
                                        let resp = ui
                                            .add(egui::Label::new(RichText::new(&r.info.server)).sense(egui::Sense::click()).selectable(false))
                                            .on_hover_text(format!("{} — {}\nDouble-click to connect", r.info.server, who));
                                        if !who.is_empty() {
                                            ui.label(RichText::new(who).weak().small());
                                        }
                                        if resp.double_clicked() {
                                            act = Some(RegAction::Connect(i));
                                        }
                                        resp.context_menu(|ui| {
                                            if ui.button("Connect").clicked() {
                                                act = Some(RegAction::Connect(i));
                                                ui.close();
                                            }
                                            if ui.button("New Query").clicked() {
                                                act = Some(RegAction::NewQuery(i));
                                                ui.close();
                                            }
                                            if ui.button("Edit…").clicked() {
                                                act = Some(RegAction::Edit(i));
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui.button("Remove from list").clicked() {
                                                act = Some(RegAction::Remove(i));
                                                ui.close();
                                            }
                                        });
                                    });
                                }
                            });
                        head.header_response.context_menu(|ui| {
                            if ui.button("Connect to all in this group").clicked() {
                                act = Some(RegAction::ConnectGroup(g.clone()));
                                ui.close();
                            }
                        });
                    }
                });
            });
        match act {
            Some(RegAction::Connect(i)) => self.connect_registered(ctx, i),
            Some(RegAction::NewQuery(i)) => {
                let info = self.registered[i].info.clone();
                match self.connected_uid(&info) {
                    Some(uid) => self.new_query(ctx, Some(uid), None, String::new(), None, false),
                    None => self.connect_registered(ctx, i),
                }
            }
            Some(RegAction::Edit(i)) => {
                let r = self.registered[i].clone();
                let mut d = ConnectDialog::new(r.info, None);
                d.save_password = r.save_password;
                self.prefill(&mut d);
                d.register = true;
                d.group = r.group;
                d.editing = Some(i);
                self.connect = Some(d);
            }
            Some(RegAction::Remove(i)) => {
                let r = self.registered.remove(i);
                self.toast(format!("Removed {} from Registered Servers", r.info.server));
            }
            Some(RegAction::ConnectGroup(g)) => self.connect_group(ctx, &g),
            Some(RegAction::ImportSsms) => self.import_ssms(),
            Some(RegAction::Add) => {
                let mut info = self.recents.first().cloned().unwrap_or_default();
                info.server.clear();
                info.database.clear();
                let mut d = ConnectDialog::new(info, None);
                d.register = true;
                self.connect = Some(d);
            }
            Some(RegAction::AddSeveral) => {
                let mut template = self.recents.first().cloned().unwrap_or_default();
                template.server.clear();
                template.secret.clear();
                self.bulk = Some(BulkAdd { group: String::new(), servers: String::new(), template, save_password: false });
            }
            None => {}
        }
    }

    /// Pick an SSMS file and add its servers (keeping their groups).
    pub fn import_ssms(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Import servers from SSMS")
            .add_filter("SSMS server lists", &["regsrvr", "xml"])
            .pick_file()
        else {
            return;
        };
        match crate::ssms_import::parse_file(&path) {
            Ok(got) => {
                let (added, updated) = self.merge_imported(got.servers);
                let mut msg = format!("Imported {added} new server{}", if added == 1 { "" } else { "s" });
                if updated > 0 {
                    msg.push_str(&format!(", {updated} already listed"));
                }
                if got.skipped > 0 {
                    msg.push_str(&format!(", {} non-SQL entries skipped", got.skipped));
                }
                self.toast(msg);
            }
            Err(e) => self.toast(e),
        }
    }

    /// Add imported entries; Windows entries without a login get the Windows login already used here.
    pub fn merge_imported(&mut self, list: Vec<Registered>) -> (usize, usize) {
        let known_windows_login = self
            .recents
            .iter()
            .chain(self.registered.iter().map(|r| &r.info))
            .find(|i| i.auth == AuthKind::Windows && !i.user.trim().is_empty())
            .map(|i| i.user.clone());
        let (mut added, mut existing) = (0, 0);
        for mut r in list {
            if r.info.auth == AuthKind::Windows && r.info.user.trim().is_empty() {
                if let Some(u) = &known_windows_login {
                    r.info.user = u.clone();
                }
            }
            if self.registered.iter().any(|x| x.same_server(&r.info) || x.info.server.trim().eq_ignore_ascii_case(r.info.server.trim())) {
                existing += 1;
            } else {
                self.registered.push(r);
                added += 1;
            }
        }
        (added, existing)
    }

    /// The "Add several servers" window.
    pub fn bulk_dialog(&mut self, ctx: &egui::Context) {
        let existing = groups(&self.registered);
        let Some(b) = &mut self.bulk else { return };
        let mut done: Option<bool> = None;
        let list = parse_server_list(&b.servers);
        egui::Modal::new(egui::Id::unique("bulk_add")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Add several servers");
            ui.label(RichText::new("Paste server names, one per line (host, host,port or host\\instance). They all use the sign-in below.").weak());
            ui.add_space(6.0);
            egui::Grid::new("bulk_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label("Group:");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut b.group).hint_text("e.g. Production").desired_width(220.0));
                    if !existing.is_empty() {
                        ui.menu_button("Groups", |ui| {
                            for g in existing.iter().filter(|g| !g.is_empty()) {
                                if ui.button(g).clicked() {
                                    b.group = g.clone();
                                    ui.close();
                                }
                            }
                        });
                    }
                });
                ui.end_row();
                ui.label("Authentication:");
                egui::ComboBox::from_id_salt("bulk_auth").width(240.0).selected_text(b.template.auth.label()).show_ui(ui, |ui| {
                    for a in AuthKind::ALL {
                        ui.selectable_value(&mut b.template.auth, a, a.label());
                    }
                });
                ui.end_row();
                if matches!(b.template.auth, AuthKind::SqlLogin | AuthKind::Windows) {
                    ui.label("Login:");
                    ui.add(egui::TextEdit::singleline(&mut b.template.user).hint_text("DOMAIN\\user").desired_width(240.0));
                    ui.end_row();
                    ui.label("Password:");
                    ui.add(egui::TextEdit::singleline(&mut b.template.secret).password(true).hint_text("optional").desired_width(240.0));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut b.save_password, format!("Save password in the {}", crate::keychain::STORE));
                    ui.end_row();
                }
                ui.label("");
                ui.checkbox(&mut b.template.trust_cert, "Trust server certificate");
                ui.end_row();
            });
            ui.add_space(4.0);
            ui.add(egui::TextEdit::multiline(&mut b.servers).hint_text("sql-prod-01\nsql-prod-02,1533\nsql-test\\INST1").desired_rows(8).desired_width(f32::INFINITY).code_editor());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let label = format!("Add {} server{}", list.len(), if list.len() == 1 { "" } else { "s" });
                if ui.add_enabled(!list.is_empty(), egui::Button::new(label)).clicked() {
                    done = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    done = Some(false);
                }
            });
        });
        match done {
            Some(true) => {
                let Some(b) = self.bulk.take() else { return };
                if b.save_password && !b.template.secret.is_empty() && self.shot.is_none() {
                    // One entry covers every server for a Windows login; SQL logins get one each.
                    for s in &list {
                        let info = ConnInfo { server: s.clone(), ..b.template.clone() };
                        if let Err(e) = keychain::set(&info) {
                            self.toast(format!("Could not save the password in the {}: {e}", crate::keychain::STORE));
                            break;
                        }
                        if info.auth == AuthKind::Windows {
                            break;
                        }
                    }
                }
                let mut added = 0;
                for s in &list {
                    let mut info = b.template.clone();
                    info.server = s.clone();
                    info.secret.clear();
                    let entry = Registered { group: b.group.trim().to_string(), info, save_password: b.save_password };
                    match self.registered.iter().position(|r| r.same_server(&entry.info)) {
                        Some(i) => self.registered[i] = entry,
                        None => {
                            self.registered.push(entry);
                            added += 1;
                        }
                    }
                }
                self.toast(format!("Added {added} server{} to Registered Servers", if added == 1 { "" } else { "s" }));
            }
            Some(false) => self.bulk = None,
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pasted_lists_keep_ports_and_instances() {
        let l = parse_server_list("sql-prod-01\nsql-prod-02,1533\r\n  sql-test\\INST1 \n\nsql-prod-01; a, b\n\"quoted\"");
        assert_eq!(l, vec!["sql-prod-01", "sql-prod-02,1533", "sql-test\\INST1", "a", "b", "quoted"]);
    }
    #[test]
    fn groups_sorted_with_ungrouped_last() {
        let r = |g: &str| Registered { group: g.into(), info: ConnInfo::default(), save_password: false };
        assert_eq!(groups(&[r(""), r("Test"), r("prod"), r("Test")]), vec!["prod", "Test", ""]);
    }
}
