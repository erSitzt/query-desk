//! Generate Scripts: pick objects in a database and write one T-SQL script
//! that recreates them (schema, data or both).

use std::collections::BTreeMap;

use eframe::egui::{self, RichText};

use crate::db::{lit, quote, ResultSet};
use crate::explorer::{create_table_body, parse_columns, ColumnInfo};
use crate::task::{Cx, Done, Page};

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum ObjType {
    Schema,
    Sequence,
    Table,
    View,
    Function,
    Proc,
}

impl ObjType {
    fn label(self) -> &'static str {
        match self {
            ObjType::Schema => "Schemas",
            ObjType::Sequence => "Sequences",
            ObjType::Table => "Tables",
            ObjType::View => "Views",
            ObjType::Function => "Functions",
            ObjType::Proc => "Stored Procedures",
        }
    }
    fn from_code(t: &str) -> Option<ObjType> {
        Some(match t.trim() {
            "U" => ObjType::Table,
            "V" => ObjType::View,
            "P" => ObjType::Proc,
            "FN" | "IF" | "TF" => ObjType::Function,
            "SO" => ObjType::Sequence,
            "SCHEMA" => ObjType::Schema,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Obj {
    pub ty: ObjType,
    pub schema: String,
    pub name: String,
    pub on: bool,
}

impl Obj {
    fn key(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum What {
    Schema,
    Data,
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Output {
    NewQuery,
    File,
    Clipboard,
}

pub struct Options {
    pub what: What,
    pub drop: bool,
    pub use_db: bool,
    pub indexes: bool,
    pub foreign_keys: bool,
    pub checks: bool,
    pub triggers: bool,
    pub max_rows: usize,
    pub output: Output,
}

impl Default for Options {
    fn default() -> Self {
        Options { what: What::Schema, drop: false, use_db: true, indexes: true, foreign_keys: true, checks: true, triggers: true, max_rows: 10_000, output: Output::NewQuery }
    }
}

/// Everything read from the server for the chosen objects.
#[derive(Default)]
pub struct Meta {
    pub columns: BTreeMap<String, Vec<ColumnInfo>>,
    pub indexes: Vec<Vec<String>>,
    pub fks: Vec<Vec<String>>,
    pub checks: Vec<Vec<String>>,
    /// type, schema, name, definition, parent schema, parent name, ansi_nulls, quoted_identifier
    pub modules: Vec<Vec<String>>,
    pub sequences: Vec<Vec<String>>,
    pub schema_owners: BTreeMap<String, String>,
    pub data: BTreeMap<String, ResultSet>,
}

fn rows(set: &ResultSet) -> Vec<Vec<String>> {
    (0..set.rows.len()).map(|r| (0..set.columns.len()).map(|c| set.cell(r, c).to_string()).collect()).collect()
}

pub struct GenScripts {
    pub db: String,
    pub objects: Vec<Obj>,
    pub opts: Options,
    filter: String,
    pub step: usize,
    pending: usize,
    meta: Meta,
    errors: Vec<String>,
    status: String,
}

const META_SQL: &str = "SELECT OBJECT_SCHEMA_NAME(c.object_id), OBJECT_NAME(c.object_id), c.name, ty.name, CAST(c.max_length AS int), CAST(c.precision AS int), CAST(c.scale AS int), \
 CAST(c.is_nullable AS int), CAST(c.is_identity AS int), CAST(ic.seed_value AS bigint), CAST(ic.increment_value AS bigint), \
 dc.definition, pk.name, pk.type_desc, CAST(pkc.key_ordinal AS int), CAST(c.is_computed AS int), cc.definition \
 FROM sys.columns c JOIN sys.tables t ON t.object_id = c.object_id \
 JOIN sys.types ty ON ty.user_type_id = c.user_type_id \
 LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
 LEFT JOIN sys.default_constraints dc ON dc.parent_object_id = c.object_id AND dc.parent_column_id = c.column_id \
 LEFT JOIN sys.indexes pk ON pk.object_id = c.object_id AND pk.is_primary_key = 1 \
 LEFT JOIN sys.index_columns pkc ON pkc.object_id = pk.object_id AND pkc.index_id = pk.index_id AND pkc.column_id = c.column_id \
 LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
 WHERE t.is_ms_shipped = 0 ORDER BY 1, 2, c.column_id;\n\
SELECT s.name, t.name, i.name, CAST(i.is_unique AS int), i.type_desc, CAST(i.is_unique_constraint AS int), ISNULL(i.filter_definition, N''), \
 STUFF((SELECT N', ' + QUOTENAME(c.name) + CASE WHEN ic.is_descending_key = 1 THEN N' DESC' ELSE N' ASC' END FROM sys.index_columns ic JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.is_included_column = 0 ORDER BY ic.key_ordinal FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 2, N''), \
 ISNULL(STUFF((SELECT N', ' + QUOTENAME(c.name) FROM sys.index_columns ic JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.is_included_column = 1 ORDER BY ic.index_column_id FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 2, N''), N'') \
 FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id JOIN sys.schemas s ON s.schema_id = t.schema_id \
 WHERE i.is_primary_key = 0 AND i.type IN (1, 2) AND t.is_ms_shipped = 0 AND i.is_hypothetical = 0 ORDER BY s.name, t.name, i.index_id;\n\
SELECT s.name, t.name, fk.name, rs.name, rt.name, \
 STUFF((SELECT N', ' + QUOTENAME(c.name) FROM sys.foreign_key_columns fc JOIN sys.columns c ON c.object_id = fc.parent_object_id AND c.column_id = fc.parent_column_id WHERE fc.constraint_object_id = fk.object_id ORDER BY fc.constraint_column_id FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 2, N''), \
 STUFF((SELECT N', ' + QUOTENAME(c.name) FROM sys.foreign_key_columns fc JOIN sys.columns c ON c.object_id = fc.referenced_object_id AND c.column_id = fc.referenced_column_id WHERE fc.constraint_object_id = fk.object_id ORDER BY fc.constraint_column_id FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 2, N''), \
 fk.delete_referential_action_desc, fk.update_referential_action_desc, CAST(fk.is_disabled AS int) \
 FROM sys.foreign_keys fk JOIN sys.tables t ON t.object_id = fk.parent_object_id JOIN sys.schemas s ON s.schema_id = t.schema_id \
 JOIN sys.tables rt ON rt.object_id = fk.referenced_object_id JOIN sys.schemas rs ON rs.schema_id = rt.schema_id ORDER BY s.name, t.name, fk.name;\n\
SELECT s.name, t.name, cc.name, cc.definition FROM sys.check_constraints cc JOIN sys.tables t ON t.object_id = cc.parent_object_id JOIN sys.schemas s ON s.schema_id = t.schema_id ORDER BY s.name, t.name, cc.name;\n\
SELECT o.type, s.name, o.name, m.definition, ISNULL(OBJECT_SCHEMA_NAME(o.parent_object_id), N''), ISNULL(OBJECT_NAME(o.parent_object_id), N''), CAST(m.uses_ansi_nulls AS int), CAST(m.uses_quoted_identifier AS int) \
 FROM sys.sql_modules m JOIN sys.objects o ON o.object_id = m.object_id JOIN sys.schemas s ON s.schema_id = o.schema_id \
 WHERE o.is_ms_shipped = 0 AND o.type IN ('V', 'P', 'FN', 'IF', 'TF', 'TR') ORDER BY o.create_date, o.object_id;\n\
SELECT s.name, q.name, TYPE_NAME(q.user_type_id), CAST(q.start_value AS nvarchar(50)), CAST(q.increment AS nvarchar(50)), CAST(q.minimum_value AS nvarchar(50)), CAST(q.maximum_value AS nvarchar(50)), CAST(q.is_cycling AS int), CAST(q.is_cached AS int), ISNULL(CAST(q.cache_size AS nvarchar(20)), N'') \
 FROM sys.sequences q JOIN sys.schemas s ON s.schema_id = q.schema_id;\n\
SELECT s.name, p.name FROM sys.schemas s JOIN sys.database_principals p ON p.principal_id = s.principal_id WHERE s.schema_id BETWEEN 5 AND 16383";

impl GenScripts {
    pub fn new(db: &str) -> Self {
        GenScripts { db: db.into(), objects: Vec::new(), opts: Options::default(), filter: String::new(), step: 0, pending: 0, meta: Meta::default(), errors: Vec::new(), status: String::new() }
    }

    pub fn take_objects(&mut self, set: &ResultSet) {
        self.objects = (0..set.rows.len())
            .filter_map(|r| Some(Obj { ty: ObjType::from_code(set.cell(r, 0))?, schema: set.cell(r, 1).into(), name: set.cell(r, 2).into(), on: true }))
            .collect();
        self.objects.sort_by(|a, b| (a.ty, a.key().to_lowercase()).cmp(&(b.ty, b.key().to_lowercase())));
    }

    pub fn take_meta(&mut self, sets: &[ResultSet]) {
        let empty = ResultSet::default();
        let get = |i: usize| sets.get(i).unwrap_or(&empty);
        let cols = get(0);
        let mut by_table: BTreeMap<String, ResultSet> = BTreeMap::new();
        for r in &cols.rows {
            let key = format!("{}.{}", r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default());
            by_table.entry(key).or_default().rows.push(r[2..].to_vec());
        }
        self.meta.columns = by_table.into_iter().map(|(k, rs)| (k, parse_columns(&rs))).collect();
        self.meta.indexes = rows(get(1));
        self.meta.fks = rows(get(2));
        self.meta.checks = rows(get(3));
        self.meta.modules = rows(get(4));
        self.meta.sequences = rows(get(5));
        self.meta.schema_owners = rows(get(6)).into_iter().map(|r| (r[0].clone(), r[1].clone())).collect();
    }

    fn chosen(&self, ty: ObjType) -> Vec<&Obj> {
        self.objects.iter().filter(|o| o.on && o.ty == ty).collect()
    }

    fn is_chosen(&self, ty: ObjType, schema: &str, name: &str) -> bool {
        self.objects.iter().any(|o| o.on && o.ty == ty && o.schema == schema && o.name == name)
    }

    /// SELECT for one table's rows, with values shaped so they can go back into an INSERT.
    pub fn data_select(schema: &str, name: &str, cols: &[ColumnInfo]) -> Option<String> {
        let exprs: Vec<String> = cols
            .iter()
            .filter(|c| insertable(c))
            .map(|c| {
                let q = quote(&c.name);
                match c.ty.to_lowercase().as_str() {
                    "binary" | "varbinary" => format!("CONVERT(varchar(max), {q}, 1)"),
                    "image" => format!("CONVERT(varchar(max), CAST({q} AS varbinary(max)), 1)"),
                    "datetime" | "smalldatetime" => format!("CONVERT(varchar(33), {q}, 126)"),
                    "hierarchyid" | "geography" | "geometry" => format!("{q}.ToString()"),
                    "sql_variant" => format!("CAST({q} AS nvarchar(4000))"),
                    "float" | "real" => format!("CONVERT(varchar(40), {q}, 3)"),
                    _ => q,
                }
            })
            .collect();
        if exprs.is_empty() {
            return None;
        }
        Some(format!("SELECT {} FROM {}.{}", exprs.join(", "), quote(schema), quote(name)))
    }

    pub fn start_generate(&mut self, cx: &mut Cx) {
        self.errors.clear();
        self.meta = Meta::default();
        self.status = "Reading object definitions…".into();
        self.pending = 1;
        cx.run("meta", format!("USE {};\n{META_SQL}", quote(&self.db)));
    }

    fn after_meta(&mut self, cx: &mut Cx) {
        if self.opts.what != What::Schema {
            let tables: Vec<(String, String)> = self.chosen(ObjType::Table).iter().map(|o| (o.schema.clone(), o.name.clone())).collect();
            for (s, n) in tables {
                let key = format!("{s}.{n}");
                if let Some(sql) = self.meta.columns.get(&key).and_then(|c| Self::data_select(&s, &n, c)) {
                    self.pending += 1;
                    cx.run_batches(&format!("data:{key}"), vec![format!("USE {};\n{sql}", quote(&self.db))], self.opts.max_rows);
                }
            }
        }
        self.status = if self.pending > 0 { "Reading table data…".into() } else { String::new() };
        if self.pending == 0 {
            self.finish(cx);
        }
    }

    fn finish(&mut self, cx: &mut Cx) {
        let text = self.build();
        let objs = self.objects.iter().filter(|o| o.on).count();
        let title = format!("{} script.sql", self.db);
        match self.opts.output {
            Output::NewQuery => cx.script(Some(&self.db), text, &title),
            Output::Clipboard => cx.out.push(crate::task::TaskOut::Copy(text)),
            Output::File => {
                if let Some(path) = rfd::FileDialog::new().add_filter("SQL script", &["sql"]).set_file_name(&title).save_file() {
                    if let Err(e) = std::fs::write(&path, text) {
                        self.errors.push(format!("Could not save: {e}"));
                    }
                }
            }
        }
        let trunc: Vec<String> = self.meta.data.iter().filter(|(_, s)| s.truncated).map(|(k, _)| k.clone()).collect();
        self.status = if !self.errors.is_empty() {
            format!("Error: {}", self.errors.join("; "))
        } else if !trunc.is_empty() {
            format!("Scripted {objs} objects. Only the first {} rows of {} were included.", self.opts.max_rows, trunc.join(", "))
        } else {
            format!("Scripted {objs} objects.")
        };
    }

    /// The whole script, in an order that runs cleanly.
    pub fn build(&self) -> String {
        let o = &self.opts;
        let schema_on = o.what != What::Data;
        let mut out = format!("-- Script for database {} generated {}\n", self.db, chrono::Local::now().format("%Y-%m-%d %H:%M"));
        if o.use_db {
            out.push_str(&format!("USE {}\nGO\n", quote(&self.db)));
        }
        let tables = self.chosen(ObjType::Table);
        let module_types = |t: &str| match t {
            "V" => Some(ObjType::View),
            "P" => Some(ObjType::Proc),
            "FN" | "IF" | "TF" => Some(ObjType::Function),
            _ => None,
        };
        let modules: Vec<&Vec<String>> = self.meta.modules.iter().filter(|m| module_types(m[0].trim()).is_some_and(|t| self.is_chosen(t, &m[1], &m[2]))).collect();
        let triggers: Vec<&Vec<String>> = self.meta.modules.iter().filter(|m| m[0].trim() == "TR" && self.is_chosen(ObjType::Table, &m[4], &m[5])).collect();
        let fks: Vec<&Vec<String>> = self.meta.fks.iter().filter(|f| self.is_chosen(ObjType::Table, &f[0], &f[1])).collect();

        if schema_on && o.drop {
            out.push_str("\n-- Drop existing objects\n");
            for f in &fks {
                out.push_str(&format!(
                    "IF OBJECT_ID({}, 'F') IS NOT NULL ALTER TABLE {}.{} DROP CONSTRAINT {}\nGO\n",
                    lit(&format!("{}.{}", quote(&f[0]), quote(&f[2]))),
                    quote(&f[0]),
                    quote(&f[1]),
                    quote(&f[2])
                ));
            }
            for m in modules.iter().rev() {
                let kw = match m[0].trim() {
                    "V" => "VIEW",
                    "P" => "PROCEDURE",
                    _ => "FUNCTION",
                };
                out.push_str(&format!("DROP {kw} IF EXISTS {}.{}\nGO\n", quote(&m[1]), quote(&m[2])));
            }
            for t in &tables {
                out.push_str(&format!("DROP TABLE IF EXISTS {}.{}\nGO\n", quote(&t.schema), quote(&t.name)));
            }
            for s in self.chosen(ObjType::Sequence) {
                out.push_str(&format!("DROP SEQUENCE IF EXISTS {}.{}\nGO\n", quote(&s.schema), quote(&s.name)));
            }
        }
        if schema_on {
            for s in self.chosen(ObjType::Schema) {
                let owner = self.meta.schema_owners.get(&s.name).map(|o| format!(" AUTHORIZATION {}", quote(o))).unwrap_or_default();
                out.push_str(&format!(
                    "\nIF SCHEMA_ID({}) IS NULL EXEC(N'CREATE SCHEMA {}{}')\nGO\n",
                    lit(&s.name),
                    quote(&s.name).replace('\'', "''"),
                    owner.replace('\'', "''")
                ));
            }
            for q in &self.meta.sequences {
                if !self.is_chosen(ObjType::Sequence, &q[0], &q[1]) {
                    continue;
                }
                let cache = if q[8] == "1" { if q[9].is_empty() { " CACHE".to_string() } else { format!(" CACHE {}", q[9]) } } else { " NO CACHE".into() };
                out.push_str(&format!(
                    "\nCREATE SEQUENCE {}.{} AS {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {}{}{cache}\nGO\n",
                    quote(&q[0]),
                    quote(&q[1]),
                    q[2],
                    q[3],
                    q[4],
                    q[5],
                    q[6],
                    if q[7] == "1" { " CYCLE" } else { " NO CYCLE" }
                ));
            }
            for t in &tables {
                let Some(cols) = self.meta.columns.get(&t.key()) else { continue };
                out.push_str("\nSET ANSI_NULLS ON\nGO\nSET QUOTED_IDENTIFIER ON\nGO\n");
                out.push_str(&create_table_body(&t.schema, &t.name, cols));
                if o.checks {
                    for c in self.meta.checks.iter().filter(|c| c[0] == t.schema && c[1] == t.name) {
                        out.push_str(&format!("ALTER TABLE {}.{} WITH CHECK ADD CONSTRAINT {} CHECK {}\nGO\n", quote(&c[0]), quote(&c[1]), quote(&c[2]), c[3]));
                    }
                }
            }
        }
        if o.what != What::Schema {
            for t in &tables {
                let (Some(cols), Some(set)) = (self.meta.columns.get(&t.key()), self.meta.data.get(&t.key())) else { continue };
                out.push_str(&insert_script(&t.schema, &t.name, cols, set, o.what == What::Data));
            }
        }
        if schema_on {
            if o.indexes {
                for i in self.meta.indexes.iter().filter(|i| self.is_chosen(ObjType::Table, &i[0], &i[1])) {
                    let tbl = format!("{}.{}", quote(&i[0]), quote(&i[1]));
                    let incl = if i[8].is_empty() { String::new() } else { format!(" INCLUDE ({})", i[8]) };
                    let filt = if i[6].is_empty() { String::new() } else { format!(" WHERE {}", i[6]) };
                    let clustered = if i[4] == "CLUSTERED" { "CLUSTERED" } else { "NONCLUSTERED" };
                    if i[5] == "1" {
                        out.push_str(&format!("\nALTER TABLE {tbl} ADD CONSTRAINT {} UNIQUE {clustered} ({})\nGO\n", quote(&i[2]), i[7]));
                    } else {
                        let uq = if i[3] == "1" { "UNIQUE " } else { "" };
                        out.push_str(&format!("\nCREATE {uq}{clustered} INDEX {} ON {tbl} ({}){incl}{filt}\nGO\n", quote(&i[2]), i[7]));
                    }
                }
            }
            if o.foreign_keys {
                for f in &fks {
                    let act = |v: &str, what: &str| if v == "NO_ACTION" || v.is_empty() { String::new() } else { format!(" ON {what} {}", v.replace('_', " ")) };
                    out.push_str(&format!(
                        "\nALTER TABLE {}.{} WITH CHECK ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}){}{}\nGO\n",
                        quote(&f[0]),
                        quote(&f[1]),
                        quote(&f[2]),
                        f[5],
                        quote(&f[3]),
                        quote(&f[4]),
                        f[6],
                        act(&f[7], "DELETE"),
                        act(&f[8], "UPDATE")
                    ));
                    if f[9] == "1" {
                        out.push_str(&format!("ALTER TABLE {}.{} NOCHECK CONSTRAINT {}\nGO\n", quote(&f[0]), quote(&f[1]), quote(&f[2])));
                    }
                }
            }
            let mut mods = modules.clone();
            if o.triggers {
                mods.extend(triggers.iter());
            }
            for m in mods {
                out.push_str(&format!(
                    "\nSET ANSI_NULLS {}\nGO\nSET QUOTED_IDENTIFIER {}\nGO\n{}\nGO\n",
                    if m[6] == "1" { "ON" } else { "OFF" },
                    if m[7] == "1" { "ON" } else { "OFF" },
                    m[3].trim_end()
                ));
            }
        }
        out
    }
}

fn insertable(c: &ColumnInfo) -> bool {
    c.computed.is_none() && !matches!(c.ty.to_lowercase().as_str(), "timestamp" | "rowversion")
}

/// INSERT statements (1000 rows each) for one table's data.
pub fn insert_script(schema: &str, name: &str, cols: &[ColumnInfo], set: &ResultSet, data_only: bool) -> String {
    let cols: Vec<&ColumnInfo> = cols.iter().filter(|c| insertable(c)).collect();
    if set.rows.is_empty() || cols.is_empty() {
        return String::new();
    }
    let tbl = format!("{}.{}", quote(schema), quote(name));
    let ident = cols.iter().any(|c| c.identity.is_some());
    let mut out = format!("\n-- Data for {schema}.{name} ({} rows)\n", set.rows.len());
    if data_only {
        out.push_str(&format!("ALTER TABLE {tbl} NOCHECK CONSTRAINT ALL\nGO\n"));
    }
    if ident {
        out.push_str(&format!("SET IDENTITY_INSERT {tbl} ON\nGO\n"));
    }
    let names = cols.iter().map(|c| quote(&c.name)).collect::<Vec<_>>().join(", ");
    for chunk in set.rows.chunks(1000) {
        out.push_str(&format!("INSERT INTO {tbl} ({names}) VALUES\n"));
        let lines: Vec<String> = chunk
            .iter()
            .map(|r| {
                let vals: Vec<String> = cols.iter().enumerate().map(|(i, c)| literal(c, r.get(i).cloned().flatten())).collect();
                format!("({})", vals.join(", "))
            })
            .collect();
        out.push_str(&lines.join(",\n"));
        out.push_str("\nGO\n");
    }
    if ident {
        out.push_str(&format!("SET IDENTITY_INSERT {tbl} OFF\nGO\n"));
    }
    if data_only {
        out.push_str(&format!("ALTER TABLE {tbl} WITH CHECK CHECK CONSTRAINT ALL\nGO\n"));
    }
    out
}

fn literal(c: &ColumnInfo, v: Option<String>) -> String {
    let Some(v) = v else { return "NULL".into() };
    match c.ty.to_lowercase().as_str() {
        "int" | "bigint" | "smallint" | "tinyint" | "bit" | "decimal" | "numeric" | "money" | "smallmoney" => v,
        "float" | "real" => v,
        "binary" | "varbinary" | "image" => v,
        "char" | "varchar" | "text" => format!("'{}'", v.replace('\'', "''")),
        _ => lit(&v),
    }
}

impl Page for GenScripts {
    fn title(&self) -> String {
        format!("Generate Scripts – {}", self.db)
    }
    fn start(&mut self, cx: &mut Cx) {
        cx.run(
            "objects",
            format!(
                "USE {};\nSELECT o.type, s.name, o.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE o.is_ms_shipped = 0 AND o.type IN ('U','V','P','FN','IF','TF','SO') \
                 UNION ALL SELECT 'SCHEMA', N'', s.name FROM sys.schemas s WHERE s.schema_id BETWEEN 5 AND 16383",
                quote(&self.db)
            ),
        );
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        if let Some(e) = d.errors.first() {
            self.errors.push(e.clone());
        }
        match d.tag.as_str() {
            "objects" => self.take_objects(&d.set(0)),
            "meta" => {
                self.pending = self.pending.saturating_sub(1);
                if !d.ok() {
                    self.status = format!("Error: {}", d.errors.join("; "));
                    self.pending = 0;
                    return;
                }
                self.take_meta(&d.sets);
                self.after_meta(cx);
            }
            t if t.starts_with("data:") => {
                self.pending = self.pending.saturating_sub(1);
                self.meta.data.insert(t[5..].to_string(), d.set(0));
                if self.pending == 0 {
                    self.finish(cx);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.step, 0, "1. Choose objects");
            ui.label("›");
            ui.selectable_value(&mut self.step, 1, "2. Options and output");
        });
        ui.separator();
        let busy = self.pending > 0;
        let h = ui.available_height() - 48.0;
        egui::ScrollArea::vertical().id_salt("gens").max_height(h.max(100.0)).show(ui, |ui| {
            if self.step == 0 {
                self.objects_ui(ui);
            } else {
                self.options_ui(ui);
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            let n = self.objects.iter().filter(|o| o.on).count();
            if self.step == 0 {
                if ui.add_enabled(n > 0, egui::Button::new("Next ›")).clicked() {
                    self.step = 1;
                }
            } else {
                if ui.button("‹ Back").clicked() {
                    self.step = 0;
                }
                let go = egui::Button::new(RichText::new("Generate").strong().color(egui::Color32::WHITE)).fill(crate::ui::ACCENT);
                if ui.add_enabled(cx.ready && !busy && n > 0, go).clicked() {
                    self.start_generate(cx);
                }
            }
            ui.label(RichText::new(format!("{n} objects selected")).weak());
            if busy {
                ui.spinner();
            }
            if !self.status.is_empty() {
                let c = if self.status.starts_with("Error") { egui::Color32::from_rgb(0xC0, 0x40, 0x40) } else { ui.visuals().weak_text_color() };
                ui.colored_label(c, &self.status);
            }
        });
    }
}

impl GenScripts {
    fn objects_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_sized([280.0, 20.0], egui::TextEdit::singleline(&mut self.filter).hint_text("Filter…"));
            if ui.button("Select all").clicked() {
                self.objects.iter_mut().for_each(|o| o.on = true);
            }
            if ui.button("Select none").clicked() {
                self.objects.iter_mut().for_each(|o| o.on = false);
            }
        });
        if self.objects.is_empty() {
            ui.label(RichText::new("Loading objects…").weak());
        }
        let f = self.filter.to_lowercase();
        for ty in [ObjType::Schema, ObjType::Sequence, ObjType::Table, ObjType::View, ObjType::Function, ObjType::Proc] {
            let total = self.objects.iter().filter(|o| o.ty == ty).count();
            if total == 0 {
                continue;
            }
            let on = self.objects.iter().filter(|o| o.ty == ty && o.on).count();
            egui::CollapsingHeader::new(format!("{} ({on} of {total})", ty.label())).id_salt(ty.label()).default_open(ty == ObjType::Table).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("All").clicked() {
                        self.objects.iter_mut().filter(|o| o.ty == ty).for_each(|o| o.on = true);
                    }
                    if ui.small_button("None").clicked() {
                        self.objects.iter_mut().filter(|o| o.ty == ty).for_each(|o| o.on = false);
                    }
                });
                for o in self.objects.iter_mut().filter(|o| o.ty == ty && (f.is_empty() || o.key().to_lowercase().contains(&f))) {
                    let label = if o.schema.is_empty() { o.name.clone() } else { o.key() };
                    ui.checkbox(&mut o.on, label);
                }
            });
        }
    }

    fn options_ui(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.opts;
        ui.label(RichText::new("What to script").strong());
        ui.horizontal(|ui| {
            ui.radio_value(&mut o.what, What::Schema, "Schema only");
            ui.radio_value(&mut o.what, What::Both, "Schema and data");
            ui.radio_value(&mut o.what, What::Data, "Data only");
        });
        if o.what != What::Schema {
            ui.horizontal(|ui| {
                ui.label("At most");
                ui.add_sized([110.0, 20.0], egui::DragValue::new(&mut o.max_rows).range(1..=5_000_000).speed(100));
                ui.label("rows per table");
            });
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Options").strong());
        ui.checkbox(&mut o.use_db, "Start with USE database");
        ui.add_enabled_ui(o.what != What::Data, |ui| {
            ui.checkbox(&mut o.drop, "Drop objects first (DROP … IF EXISTS)");
            ui.checkbox(&mut o.indexes, "Indexes and unique constraints");
            ui.checkbox(&mut o.foreign_keys, "Foreign keys");
            ui.checkbox(&mut o.checks, "Check constraints");
            ui.checkbox(&mut o.triggers, "Table triggers");
        });
        ui.add_space(6.0);
        ui.label(RichText::new("Output").strong());
        ui.horizontal(|ui| {
            ui.radio_value(&mut o.output, Output::NewQuery, "New query window");
            ui.radio_value(&mut o.output, Output::File, "Save to file…");
            ui.radio_value(&mut o.output, Output::Clipboard, "Clipboard");
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rs(rows: &[&[&str]]) -> ResultSet {
        ResultSet { columns: vec!["c".into(); rows.first().map_or(0, |r| r.len())], types: vec![], rows: rows.iter().map(|r| r.iter().map(|v| if *v == "NULL" { None } else { Some(v.to_string()) }).collect()).collect(), truncated: false }
    }

    fn sample() -> GenScripts {
        let mut g = GenScripts::new("Shop");
        g.take_objects(&rs(&[&["U ", "dbo", "Customers"], &["U ", "dbo", "Orders"], &["V ", "dbo", "BigOrders"], &["P ", "dbo", "GetOrders"], &["SCHEMA", "", "sales"]]));
        g.take_meta(&[
            rs(&[
                &["dbo", "Customers", "Id", "int", "4", "10", "0", "0", "1", "1", "1", "NULL", "PK_Customers", "CLUSTERED", "1", "0", "NULL"],
                &["dbo", "Customers", "Name", "nvarchar", "200", "0", "0", "0", "0", "NULL", "NULL", "NULL", "PK_Customers", "CLUSTERED", "NULL", "0", "NULL"],
                &["dbo", "Orders", "Id", "int", "4", "10", "0", "0", "0", "NULL", "NULL", "NULL", "PK_Orders", "CLUSTERED", "1", "0", "NULL"],
                &["dbo", "Orders", "CustomerId", "int", "4", "10", "0", "0", "0", "NULL", "NULL", "NULL", "PK_Orders", "CLUSTERED", "NULL", "0", "NULL"],
                &["dbo", "Orders", "Total", "decimal", "9", "10", "2", "1", "0", "NULL", "NULL", "((0))", "PK_Orders", "CLUSTERED", "NULL", "0", "NULL"],
            ]),
            rs(&[&["dbo", "Orders", "IX_Orders_Customer", "0", "NONCLUSTERED", "0", "", "[CustomerId] ASC", "[Total]"]]),
            rs(&[&["dbo", "Orders", "FK_Orders_Customers", "dbo", "Customers", "[CustomerId]", "[Id]", "CASCADE", "NO_ACTION", "0"]]),
            rs(&[&["dbo", "Orders", "CK_Total", "([Total]>=(0))"]]),
            rs(&[&["V ", "dbo", "BigOrders", "CREATE VIEW dbo.BigOrders AS SELECT * FROM dbo.Orders WHERE Total > 100", "", "", "1", "1"], &["P ", "dbo", "GetOrders", "CREATE PROCEDURE dbo.GetOrders AS SELECT 1", "", "", "1", "1"]]),
            ResultSet::default(),
            rs(&[&["sales", "dbo"]]),
        ]);
        g
    }

    #[test]
    fn schema_script_in_dependency_order() {
        let g = sample();
        let s = g.build();
        let pos = |needle: &str| s.find(needle).unwrap_or_else(|| panic!("missing {needle}\n{s}"));
        assert!(pos("CREATE SCHEMA [sales] AUTHORIZATION [dbo]") < pos("CREATE TABLE [dbo].[Customers]"));
        assert!(pos("CREATE TABLE [dbo].[Orders]") < pos("CREATE NONCLUSTERED INDEX [IX_Orders_Customer] ON [dbo].[Orders] ([CustomerId] ASC) INCLUDE ([Total])"));
        assert!(pos("FOREIGN KEY ([CustomerId]) REFERENCES [dbo].[Customers] ([Id]) ON DELETE CASCADE") > pos("CREATE TABLE [dbo].[Orders]"));
        assert!(pos("ADD CONSTRAINT [CK_Total] CHECK ([Total]>=(0))") > 0);
        assert!(pos("CREATE VIEW dbo.BigOrders") < pos("CREATE PROCEDURE dbo.GetOrders"));
        assert!(!s.contains("DROP TABLE"));
    }

    #[test]
    fn drop_first_and_data() {
        let mut g = sample();
        g.opts.drop = true;
        g.opts.what = What::Both;
        g.objects.retain(|o| o.name == "Customers");
        let cols = g.meta.columns["dbo.Customers"].iter().collect::<Vec<_>>().len();
        assert_eq!(cols, 2);
        assert_eq!(GenScripts::data_select("dbo", "Customers", &g.meta.columns["dbo.Customers"]).unwrap(), "SELECT [Id], [Name] FROM [dbo].[Customers]");
        g.meta.data.insert("dbo.Customers".into(), rs(&[&["1", "O'Hara"], &["2", "NULL"]]));
        let s = g.build();
        assert!(s.contains("DROP TABLE IF EXISTS [dbo].[Customers]"));
        assert!(s.contains("SET IDENTITY_INSERT [dbo].[Customers] ON"));
        assert!(s.contains("INSERT INTO [dbo].[Customers] ([Id], [Name]) VALUES\n(1, N'O''Hara'),\n(2, NULL)\nGO"));
        assert!(!s.contains("FK_Orders_Customers"), "only chosen tables");
    }
}
