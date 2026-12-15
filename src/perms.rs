//! A permissions editor shared by users, roles and tables: what is granted or
//! denied now, what to revoke, and what to add.

use eframe::egui::{self, RichText};

use crate::db::{lit, quote, ResultSet};

pub const DB_PERMS: &[&str] = &[
    "ALTER", "ALTER ANY ROLE", "ALTER ANY SCHEMA", "ALTER ANY USER", "BACKUP DATABASE", "BACKUP LOG", "CONNECT", "CONTROL",
    "CREATE FUNCTION", "CREATE PROCEDURE", "CREATE SCHEMA", "CREATE TABLE", "CREATE VIEW", "DELETE", "EXECUTE", "INSERT",
    "REFERENCES", "SELECT", "SHOWPLAN", "UPDATE", "VIEW DATABASE STATE", "VIEW DEFINITION",
];
pub const OBJ_PERMS: &[&str] = &["ALTER", "CONTROL", "DELETE", "EXECUTE", "INSERT", "REFERENCES", "SELECT", "TAKE OWNERSHIP", "UPDATE", "VIEW DEFINITION"];
const STATES: &[&str] = &["Grant", "Grant (with grant option)", "Deny"];
const CLASSES: &[&str] = &["Database", "Schema", "Object"];

#[derive(Clone, Debug, PartialEq)]
pub struct PermRow {
    /// 0 database, 1 schema, 2 object
    pub class: usize,
    /// schema name, or schema.object (empty for the database)
    pub securable: String,
    pub column: String,
    pub grantee: String,
    pub perm: String,
    /// GRANT, GRANT_WITH_GRANT_OPTION or DENY
    pub state: String,
    pub revoke: bool,
}

#[derive(Default)]
pub struct Perms {
    /// The one object these permissions are on (table page), as schema.name;
    /// None on user/role pages.
    pub object: Option<String>,
    pub existing: Vec<PermRow>,
    pub added: Vec<PermRow>,
    pub schemas: Vec<String>,
    pub objects: Vec<String>,
    pub principals: Vec<String>,
    form_class: usize,
    form_target: String,
    form_perm: String,
    form_state: usize,
}

impl Perms {
    pub fn for_principal() -> Perms {
        Perms::default()
    }
    pub fn for_object(two_part: &str) -> Perms {
        Perms { object: Some(two_part.to_string()), form_class: 2, ..Default::default() }
    }

    /// What is granted now. `who` is the principal name or the object's two-part name.
    pub fn load_sql(&self, who: &str) -> String {
        let filter = if self.object.is_some() {
            format!("p.class = 1 AND p.major_id = OBJECT_ID({})", lit(who))
        } else {
            format!("p.grantee_principal_id = DATABASE_PRINCIPAL_ID({})", lit(who))
        };
        format!(
            "SELECT p.class, CASE p.class WHEN 1 THEN OBJECT_SCHEMA_NAME(p.major_id) + N'.' + OBJECT_NAME(p.major_id) WHEN 3 THEN SCHEMA_NAME(p.major_id) ELSE N'' END, \
             ISNULL(COL_NAME(p.major_id, NULLIF(p.minor_id, 0)), N''), USER_NAME(p.grantee_principal_id), p.permission_name, p.state_desc \
             FROM sys.database_permissions p WHERE {filter} AND p.class IN (0, 1, 3) AND NOT (p.class = 0 AND p.permission_name = N'CONNECT' AND p.state = 'G') \
             ORDER BY p.class, 2, p.permission_name"
        )
    }

    /// Schemas, objects and principals for the pickers.
    pub const LISTS_SQL: &'static str = "SELECT name FROM sys.schemas WHERE name NOT IN (N'sys', N'INFORMATION_SCHEMA') AND (schema_id < 16384) ORDER BY name;\n\
        SELECT s.name + N'.' + o.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE o.type IN ('U','V','P','FN','IF','TF') AND o.is_ms_shipped = 0 ORDER BY 1;\n\
        SELECT name FROM sys.database_principals WHERE type IN ('S','U','G','R','E','X','C','K') AND name NOT IN (N'sys', N'INFORMATION_SCHEMA') ORDER BY name";

    pub fn take_lists(&mut self, sets: &[ResultSet]) {
        let col = |i: usize| sets.get(i).map(|s| s.rows.iter().filter_map(|r| r.first().cloned().flatten()).collect()).unwrap_or_default();
        self.schemas = col(0);
        self.objects = col(1);
        self.principals = col(2);
    }

    pub fn take(&mut self, set: &ResultSet) {
        self.existing = set
            .rows
            .iter()
            .enumerate()
            .map(|(i, _)| PermRow {
                class: match set.cell(i, 0) {
                    "1" => 2,
                    "3" => 1,
                    _ => 0,
                },
                securable: set.cell(i, 1).to_string(),
                column: set.cell(i, 2).to_string(),
                grantee: set.cell(i, 3).to_string(),
                perm: set.cell(i, 4).to_string(),
                state: set.cell(i, 5).to_string(),
                revoke: false,
            })
            .collect();
        self.added.clear();
    }

    /// GRANT/DENY/REVOKE statements. `grantee` fills in the principal for user/role pages.
    pub fn script(&self, grantee: &str) -> Vec<String> {
        let mut out = Vec::new();
        for r in self.existing.iter().filter(|r| r.revoke) {
            let cascade = if r.state == "GRANT_WITH_GRANT_OPTION" { " CASCADE" } else { "" };
            out.push(format!("REVOKE {}{} FROM {}{cascade}", r.perm, on_clause(r), quote(who(r, grantee))));
        }
        for r in &self.added {
            let (verb, opt) = match r.state.as_str() {
                "DENY" => ("DENY", ""),
                "GRANT_WITH_GRANT_OPTION" => ("GRANT", " WITH GRANT OPTION"),
                _ => ("GRANT", ""),
            };
            out.push(format!("{verb} {}{} TO {}{opt}", r.perm, on_clause(r), quote(who(r, grantee))));
        }
        out
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, id: &str) {
        let by_object = self.object.is_some();
        ui.label(RichText::new(if by_object { "Who has permissions on this object" } else { "Explicit permissions" }).strong());
        egui::ScrollArea::vertical().id_salt((id, "existing")).max_height(220.0).show(ui, |ui| {
            egui::Grid::new((id, "pgrid")).striped(true).num_columns(4).show(ui, |ui| {
                ui.label(RichText::new(if by_object { "Grantee" } else { "Securable" }).weak());
                ui.label(RichText::new("Permission").weak());
                ui.label(RichText::new("State").weak());
                ui.label(RichText::new("Revoke").weak());
                ui.end_row();
                if self.existing.is_empty() && self.added.is_empty() {
                    ui.label(RichText::new("(none)").weak());
                    ui.end_row();
                }
                for r in &mut self.existing {
                    ui.label(if by_object { r.grantee.clone() } else { securable_text(r) });
                    ui.label(&r.perm);
                    ui.label(state_text(&r.state));
                    ui.checkbox(&mut r.revoke, "");
                    ui.end_row();
                }
                let mut remove = None;
                for (i, r) in self.added.iter().enumerate() {
                    ui.label(RichText::new(if by_object { r.grantee.clone() } else { securable_text(r) }).italics());
                    ui.label(RichText::new(&r.perm).italics());
                    ui.label(RichText::new(format!("{} (new)", state_text(&r.state))).italics());
                    if ui.small_button("Remove").clicked() {
                        remove = Some(i);
                    }
                    ui.end_row();
                }
                if let Some(i) = remove {
                    self.added.remove(i);
                }
            });
        });
        ui.add_space(6.0);
        ui.label(RichText::new("Add a permission").strong());
        ui.horizontal_wrapped(|ui| {
            if by_object {
                combo(ui, (id, "who"), "Grantee", &mut self.form_target, &self.principals, 220.0);
            } else {
                let before = self.form_class;
                egui::ComboBox::from_id_salt((id, "class")).width(120.0).selected_text(CLASSES[self.form_class]).show_ui(ui, |ui| {
                    for (i, c) in CLASSES.iter().enumerate() {
                        ui.selectable_value(&mut self.form_class, i, *c);
                    }
                });
                if before != self.form_class {
                    self.form_target.clear();
                    self.form_perm.clear();
                }
                match self.form_class {
                    1 => combo(ui, (id, "sch"), "Schema", &mut self.form_target, &self.schemas, 220.0),
                    2 => combo(ui, (id, "obj"), "Object", &mut self.form_target, &self.objects, 280.0),
                    _ => {}
                }
            }
            let list: Vec<String> = if self.form_class == 0 { DB_PERMS } else { OBJ_PERMS }.iter().map(|s| s.to_string()).collect();
            combo(ui, (id, "perm"), "Permission", &mut self.form_perm, &list, 220.0);
            egui::ComboBox::from_id_salt((id, "state")).width(170.0).selected_text(STATES[self.form_state]).show_ui(ui, |ui| {
                for (i, s) in STATES.iter().enumerate() {
                    ui.selectable_value(&mut self.form_state, i, *s);
                }
            });
            let need_target = by_object || self.form_class > 0;
            let ok = !self.form_perm.is_empty() && (!need_target || !self.form_target.is_empty());
            if ui.add_enabled(ok, egui::Button::new("Add")).clicked() {
                let state = ["GRANT", "GRANT_WITH_GRANT_OPTION", "DENY"][self.form_state].to_string();
                let row = if by_object {
                    PermRow { class: 2, securable: self.object.clone().unwrap_or_default(), column: String::new(), grantee: self.form_target.clone(), perm: self.form_perm.clone(), state, revoke: false }
                } else {
                    PermRow { class: self.form_class, securable: self.form_target.clone(), column: String::new(), grantee: String::new(), perm: self.form_perm.clone(), state, revoke: false }
                };
                if !self.added.contains(&row) {
                    self.added.push(row);
                }
                self.form_perm.clear();
            }
        });
    }
}

fn who<'a>(r: &'a PermRow, grantee: &'a str) -> &'a str {
    if r.grantee.is_empty() { grantee } else { &r.grantee }
}

fn on_clause(r: &PermRow) -> String {
    match r.class {
        0 => String::new(),
        1 => format!(" ON SCHEMA::{}", quote(&r.securable)),
        _ => {
            let obj = match r.securable.split_once('.') {
                Some((s, n)) => format!("{}.{}", quote(s), quote(n)),
                None => quote(&r.securable),
            };
            let col = if r.column.is_empty() { String::new() } else { format!(" ({})", quote(&r.column)) };
            format!(" ON OBJECT::{obj}{col}")
        }
    }
}

fn securable_text(r: &PermRow) -> String {
    match r.class {
        0 => "(this database)".into(),
        1 => format!("Schema {}", r.securable),
        _ if r.column.is_empty() => r.securable.clone(),
        _ => format!("{} ({})", r.securable, r.column),
    }
}

fn state_text(s: &str) -> &'static str {
    match s {
        "DENY" => "Deny",
        "GRANT_WITH_GRANT_OPTION" => "Grant (with grant)",
        _ => "Grant",
    }
}

/// A combo box over a list of names, with a hint when empty.
pub fn combo(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, hint: &str, value: &mut String, items: &[String], width: f32) {
    let text = if value.is_empty() { RichText::new(hint).weak() } else { RichText::new(value.as_str()) };
    egui::ComboBox::from_id_salt(id).width(width).selected_text(text).height(320.0).show_ui(ui, |ui| {
        for it in items {
            ui.selectable_value(value, it.clone(), it);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_revokes_and_denies() {
        let mut p = Perms::for_principal();
        p.existing.push(PermRow { class: 1, securable: "sales".into(), column: String::new(), grantee: "bob".into(), perm: "SELECT".into(), state: "GRANT_WITH_GRANT_OPTION".into(), revoke: true });
        p.added.push(PermRow { class: 0, securable: String::new(), column: String::new(), grantee: String::new(), perm: "CREATE TABLE".into(), state: "GRANT".into(), revoke: false });
        p.added.push(PermRow { class: 2, securable: "dbo.Orders".into(), column: String::new(), grantee: String::new(), perm: "DELETE".into(), state: "DENY".into(), revoke: false });
        assert_eq!(
            p.script("bob"),
            vec![
                "REVOKE SELECT ON SCHEMA::[sales] FROM [bob] CASCADE".to_string(),
                "GRANT CREATE TABLE TO [bob]".to_string(),
                "DENY DELETE ON OBJECT::[dbo].[Orders] TO [bob]".to_string(),
            ]
        );
    }
}
