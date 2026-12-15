//! The Object Explorer tree: nodes, the queries that fill them, and how they are drawn.

use eframe::egui::{self, pos2, vec2, Color32, Rect, Sense, Stroke, StrokeKind};

use crate::db::{lit, quote, ResultSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Server,
    Databases,
    SystemDatabases,
    Database,
    Tables,
    Views,
    Programmability,
    Procs,
    Functions,
    Table,
    View,
    Proc,
    Function,
    Columns,
    Column,
    Indexes,
    Index,
    Parameters,
    Parameter,
    Security,
    Logins,
    Login,
    Agent,
    Jobs,
    Job,
    Message,
    ServerRoles,
    ServerRole,
    DbSecurity,
    Users,
    User,
    Roles,
    Role,
    Schemas,
    Schema,
    Management,
    MaintPlans,
    MaintPlan,
    QueryStore,
    QsReport,
}

impl Kind {
    pub fn expandable(self) -> bool {
        !matches!(
            self,
            Kind::Column | Kind::Index | Kind::Parameter | Kind::Login | Kind::Job | Kind::Message | Kind::ServerRole | Kind::User | Kind::Role | Kind::Schema | Kind::MaintPlan | Kind::QsReport
        )
    }
    pub fn is_folder(self) -> bool {
        matches!(
            self,
            Kind::Databases
                | Kind::SystemDatabases
                | Kind::Tables
                | Kind::Views
                | Kind::Programmability
                | Kind::Procs
                | Kind::Functions
                | Kind::Columns
                | Kind::Indexes
                | Kind::Parameters
                | Kind::Security
                | Kind::Logins
                | Kind::Jobs
                | Kind::ServerRoles
                | Kind::DbSecurity
                | Kind::Users
                | Kind::Roles
                | Kind::Schemas
                | Kind::Management
                | Kind::MaintPlans
                | Kind::QueryStore
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Load {
    NotLoaded,
    Loading,
    Loaded,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: u64,
    pub kind: Kind,
    pub label: String,
    pub detail: String,
    pub db: String,
    pub schema: String,
    pub name: String,
    pub expanded: bool,
    pub load: Load,
    pub children: Vec<Node>,
}

pub struct Ids(pub u64);
impl Ids {
    pub fn next(&mut self) -> u64 {
        self.0 += 1;
        self.0
    }
}

impl Node {
    pub fn new(ids: &mut Ids, kind: Kind, label: impl Into<String>) -> Self {
        Node {
            id: ids.next(),
            kind,
            label: label.into(),
            detail: String::new(),
            db: String::new(),
            schema: String::new(),
            name: String::new(),
            expanded: false,
            load: if kind.expandable() { Load::NotLoaded } else { Load::Loaded },
            children: Vec::new(),
        }
    }
    fn in_db(mut self, db: &str) -> Self {
        self.db = db.to_string();
        self
    }
    fn obj(mut self, schema: &str, name: &str) -> Self {
        self.schema = schema.to_string();
        self.name = name.to_string();
        self
    }
    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }
    fn static_children(mut self, children: Vec<Node>) -> Self {
        self.children = children;
        self.load = Load::Loaded;
        self
    }

    pub fn server(ids: &mut Ids, title: &str) -> Node {
        let dbs = Node::new(ids, Kind::Databases, "Databases");
        let logins = Node::new(ids, Kind::Logins, "Logins");
        let roles = Node::new(ids, Kind::ServerRoles, "Server Roles");
        let sec = Node::new(ids, Kind::Security, "Security").static_children(vec![logins, roles]);
        let plans = Node::new(ids, Kind::MaintPlans, "Maintenance Plans");
        let mgmt = Node::new(ids, Kind::Management, "Management").static_children(vec![plans]);
        let jobs = Node::new(ids, Kind::Jobs, "Jobs");
        let agent = Node::new(ids, Kind::Agent, "SQL Server Agent").static_children(vec![jobs]);
        let mut n = Node::new(ids, Kind::Server, title).static_children(vec![dbs, sec, mgmt, agent]);
        n.expanded = true;
        n
    }

    /// Three-part name: [db].[schema].[name]
    pub fn full_name(&self) -> String {
        format!("{}.{}.{}", quote(&self.db), quote(&self.schema), quote(&self.name))
    }
    pub fn two_part(&self) -> String {
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }

    /// The id of the node that holds `id`.
    pub fn parent_of(&self, id: u64) -> Option<u64> {
        if self.children.iter().any(|c| c.id == id) {
            return Some(self.id);
        }
        self.children.iter().find_map(|c| c.parent_of(id))
    }

    pub fn find_mut(&mut self, id: u64) -> Option<&mut Node> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter_mut().find_map(|c| c.find_mut(id))
    }

    /// The query that fills this node, if it loads from the server.
    pub fn children_query(&self) -> Option<String> {
        let d = quote(&self.db);
        let obj = lit(&self.full_name());
        Some(match self.kind {
            Kind::Databases => "SELECT name, database_id, state_desc FROM sys.databases ORDER BY name".into(),
            Kind::Tables => format!(
                // Runs inside the database so OBJECTPROPERTY works; older servers just return NULL.
                "EXEC {d}.sys.sp_executesql N'SELECT s.name, t.name, CAST(OBJECTPROPERTY(t.object_id, ''TableTemporalType'') AS int) FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.is_ms_shipped = 0 ORDER BY s.name, t.name'"
            ),
            Kind::Views => format!(
                "SELECT s.name, v.name FROM {d}.sys.views v JOIN {d}.sys.schemas s ON s.schema_id = v.schema_id WHERE v.is_ms_shipped = 0 ORDER BY s.name, v.name"
            ),
            Kind::Procs => format!(
                "SELECT s.name, p.name FROM {d}.sys.procedures p JOIN {d}.sys.schemas s ON s.schema_id = p.schema_id WHERE p.is_ms_shipped = 0 ORDER BY s.name, p.name"
            ),
            Kind::Functions => format!(
                "SELECT s.name, o.name, o.type_desc FROM {d}.sys.objects o JOIN {d}.sys.schemas s ON s.schema_id = o.schema_id WHERE o.type IN ('FN','IF','TF','FS','FT','AF') AND o.is_ms_shipped = 0 ORDER BY s.name, o.name"
            ),
            Kind::Columns => columns_query(&self.db, &self.full_name()),
            Kind::Indexes => format!(
                "SELECT i.name, i.type_desc, CAST(i.is_primary_key AS int), CAST(i.is_unique AS int) FROM {d}.sys.indexes i WHERE i.object_id = OBJECT_ID({obj}) AND i.type > 0 ORDER BY i.index_id"
            ),
            Kind::Parameters => params_query(&self.db, &self.full_name()),
            Kind::Logins => "SELECT name, type_desc, CAST(is_disabled AS int) FROM sys.server_principals WHERE type IN ('S','U','G','E','X') AND name NOT LIKE '##%' ORDER BY name".into(),
            Kind::Jobs => "SELECT j.name, CAST(j.enabled AS int) FROM msdb.dbo.sysjobs j ORDER BY j.name".into(),
            Kind::MaintPlans => "SELECT j.name, CAST(j.enabled AS int) FROM msdb.dbo.sysjobs j JOIN msdb.dbo.syscategories c ON c.category_id = j.category_id WHERE c.name = N'Database Maintenance' ORDER BY j.name".into(),
            Kind::ServerRoles => "SELECT name, CAST(is_fixed_role AS int) FROM sys.server_principals WHERE type = 'R' ORDER BY is_fixed_role DESC, name".into(),
            Kind::Users => format!("SELECT name, type_desc FROM {d}.sys.database_principals WHERE type IN ('S','U','G','E','X','C','K') ORDER BY name"),
            Kind::Roles => format!("SELECT name, CAST(is_fixed_role AS int) FROM {d}.sys.database_principals WHERE type = 'R' ORDER BY is_fixed_role, name"),
            Kind::Schemas => format!("SELECT s.name, ISNULL(p.name, N'') FROM {d}.sys.schemas s LEFT JOIN {d}.sys.database_principals p ON p.principal_id = s.principal_id ORDER BY s.name"),
            _ => return None,
        })
    }

    /// Turn the query result into child nodes.
    pub fn fill(&mut self, ids: &mut Ids, sets: &[ResultSet]) {
        let empty = ResultSet::default();
        let set = sets.first().unwrap_or(&empty);
        let s = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        let db = self.db.clone();
        let mut kids = Vec::new();
        match self.kind {
            Kind::Databases => {
                let mut system = Vec::new();
                for r in &set.rows {
                    let name = s(r, 0);
                    let id: i64 = s(r, 1).parse().unwrap_or(99);
                    let state = s(r, 2);
                    let mut n = database_node(ids, &name);
                    if state != "ONLINE" && !state.is_empty() {
                        n.detail = format!("({})", title_case(&state));
                        n.load = Load::Loaded;
                        n.children.clear();
                    }
                    if id <= 4 {
                        system.push(n);
                    } else {
                        kids.push(n);
                    }
                }
                let mut sys = Node::new(ids, Kind::SystemDatabases, "System Databases").static_children(system);
                sys.expanded = false;
                kids.insert(0, sys);
            }
            Kind::Tables => {
                for r in &set.rows {
                    let (sc, nm) = (s(r, 0), s(r, 1));
                    let temporal = s(r, 2) == "2";
                    kids.push(object_node(ids, Kind::Table, &db, &sc, &nm).detail(if temporal { "(System-Versioned)" } else { "" }));
                }
            }
            Kind::Views => {
                for r in &set.rows {
                    kids.push(object_node(ids, Kind::View, &db, &s(r, 0), &s(r, 1)));
                }
            }
            Kind::Procs => {
                for r in &set.rows {
                    kids.push(object_node(ids, Kind::Proc, &db, &s(r, 0), &s(r, 1)));
                }
            }
            Kind::Functions => {
                for r in &set.rows {
                    let kind = match s(r, 2).as_str() {
                        "SQL_SCALAR_FUNCTION" | "CLR_SCALAR_FUNCTION" => "Scalar",
                        "SQL_INLINE_TABLE_VALUED_FUNCTION" | "SQL_TABLE_VALUED_FUNCTION" | "CLR_TABLE_VALUED_FUNCTION" => "Table-valued",
                        _ => "Aggregate",
                    };
                    kids.push(object_node(ids, Kind::Function, &db, &s(r, 0), &s(r, 1)).detail(format!("({kind})")));
                }
            }
            Kind::Columns => {
                for c in parse_columns(set) {
                    let key = if c.pk { "PK, " } else { "" };
                    let null = if c.nullable { "null" } else { "not null" };
                    kids.push(Node::new(ids, Kind::Column, c.name.clone()).detail(format!("({key}{}, {null})", c.type_text())));
                }
            }
            Kind::Indexes => {
                for r in &set.rows {
                    let pk = s(r, 2) == "1";
                    let uniq = s(r, 3) == "1";
                    let ty = title_case(&s(r, 1));
                    let what = if pk { "Primary Key".to_string() } else if uniq { "Unique".to_string() } else { "Non-Unique".to_string() };
                    kids.push(Node::new(ids, Kind::Index, s(r, 0)).detail(format!("({what}, {ty})")));
                }
            }
            Kind::Parameters => {
                for p in parse_params(set) {
                    let label = if p.name.is_empty() { "Returns".to_string() } else { p.name.clone() };
                    let dir = if p.output { "Output" } else { "Input" };
                    let detail = if p.name.is_empty() { format!("({})", p.type_text) } else { format!("({}, {dir})", p.type_text) };
                    kids.push(Node::new(ids, Kind::Parameter, label).detail(detail));
                }
            }
            Kind::Jobs => {
                for r in &set.rows {
                    let enabled = s(r, 1) == "1";
                    let mut n = Node::new(ids, Kind::Job, s(r, 0)).detail(if enabled { "" } else { "(disabled)" });
                    n.name = s(r, 0);
                    kids.push(n);
                }
            }
            Kind::Logins => {
                for r in &set.rows {
                    let disabled = s(r, 2) == "1";
                    let mut n = Node::new(ids, Kind::Login, s(r, 0)).detail(if disabled { "(disabled)" } else { "" });
                    n.name = s(r, 0);
                    kids.push(n);
                }
            }
            Kind::MaintPlans => {
                for r in &set.rows {
                    let mut n = Node::new(ids, Kind::MaintPlan, s(r, 0)).detail(if s(r, 1) == "1" { "" } else { "(disabled)" });
                    n.name = s(r, 0);
                    kids.push(n);
                }
            }
            Kind::ServerRoles => {
                for r in &set.rows {
                    let mut n = Node::new(ids, Kind::ServerRole, s(r, 0));
                    n.name = s(r, 0);
                    kids.push(n);
                }
            }
            Kind::Users | Kind::Roles | Kind::Schemas => {
                let kind = match self.kind {
                    Kind::Users => Kind::User,
                    Kind::Roles => Kind::Role,
                    _ => Kind::Schema,
                };
                for r in &set.rows {
                    let detail = match self.kind {
                        Kind::Users => format!("({})", title_case(&s(r, 1))),
                        Kind::Schemas if !s(r, 1).is_empty() => format!("(owner {})", s(r, 1)),
                        _ => String::new(),
                    };
                    let mut n = Node::new(ids, kind, s(r, 0)).in_db(&db).detail(detail);
                    n.name = s(r, 0);
                    kids.push(n);
                }
            }
            _ => {}
        }
        if kids.is_empty() && !matches!(self.kind, Kind::Databases) {
            kids.push(Node::new(ids, Kind::Message, "(empty)"));
        }
        self.children = kids;
        self.load = Load::Loaded;
    }

    /// Does this node or anything already loaded under it match the filter?
    pub fn matches(&self, filter: &str) -> bool {
        filter.is_empty()
            || self.label.to_lowercase().contains(filter)
            || self.children.iter().any(|c| c.matches(filter))
    }
}

impl Node {
    /// Update database nodes (under "Databases") from a fresh sys.databases read,
    /// keeping what's expanded. New databases are added, dropped ones removed.
    pub fn update_db_states(&mut self, ids: &mut Ids, set: &ResultSet) {
        let s = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        let rows: Vec<(String, i64, String)> = set.rows.iter().map(|r| (s(r, 0), s(r, 1).parse().unwrap_or(99), s(r, 2))).collect();
        if self.load != Load::Loaded {
            return;
        }
        let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        // Drop databases that are gone (in both the user list and System Databases).
        self.children.retain(|c| c.kind != Kind::Database || names.contains(&c.name.as_str()));
        for (name, id, state) in &rows {
            let online = state == "ONLINE" || state.is_empty();
            let detail = if online { String::new() } else { format!("({})", title_case(state)) };
            if let Some(n) = find_db(self, name) {
                if n.detail != detail {
                    if online {
                        *n = database_node(ids, name);
                    } else {
                        n.detail = detail;
                        n.children.clear();
                        n.load = Load::Loaded;
                        n.expanded = false;
                    }
                }
            } else if *id > 4 {
                let mut n = database_node(ids, name);
                if !online {
                    n.detail = detail;
                    n.children.clear();
                    n.load = Load::Loaded;
                }
                let at = self.children.iter().position(|c| c.kind == Kind::Database && c.name.to_lowercase() > name.to_lowercase()).unwrap_or(self.children.len());
                self.children.insert(at, n);
            }
        }
    }
}

fn find_db<'a>(dbs: &'a mut Node, name: &str) -> Option<&'a mut Node> {
    for c in dbs.children.iter_mut() {
        if c.kind == Kind::Database && c.name == name {
            return Some(c);
        }
        if c.kind == Kind::SystemDatabases {
            if let Some(n) = c.children.iter_mut().find(|n| n.name == name) {
                return Some(n);
            }
        }
    }
    None
}

fn database_node(ids: &mut Ids, name: &str) -> Node {
    let tables = Node::new(ids, Kind::Tables, "Tables").in_db(name);
    let views = Node::new(ids, Kind::Views, "Views").in_db(name);
    let procs = Node::new(ids, Kind::Procs, "Stored Procedures").in_db(name);
    let funcs = Node::new(ids, Kind::Functions, "Functions").in_db(name);
    let prog = Node::new(ids, Kind::Programmability, "Programmability").in_db(name).static_children(vec![procs, funcs]);
    let users = Node::new(ids, Kind::Users, "Users").in_db(name);
    let roles = Node::new(ids, Kind::Roles, "Roles").in_db(name);
    let schemas = Node::new(ids, Kind::Schemas, "Schemas").in_db(name);
    let sec = Node::new(ids, Kind::DbSecurity, "Security").in_db(name).static_children(vec![users, roles, schemas]);
    let reports: Vec<Node> = crate::reports::QUERY_STORE_REPORTS
        .iter()
        .map(|(k, label)| {
            let mut r = Node::new(ids, Kind::QsReport, *label).in_db(name);
            r.name = format!("{k:?}");
            r
        })
        .collect();
    let qs = Node::new(ids, Kind::QueryStore, "Query Store").in_db(name).static_children(reports);
    let mut n = Node::new(ids, Kind::Database, name).in_db(name).static_children(vec![tables, views, prog, sec, qs]);
    n.name = name.to_string();
    n
}

fn object_node(ids: &mut Ids, kind: Kind, db: &str, schema: &str, name: &str) -> Node {
    let label = format!("{schema}.{name}");
    let base = Node::new(ids, kind, label).in_db(db).obj(schema, name);
    let child = |ids: &mut Ids, k: Kind, l: &str| Node::new(ids, k, l).in_db(db).obj(schema, name);
    match kind {
        Kind::Table => {
            let c = child(ids, Kind::Columns, "Columns");
            let i = child(ids, Kind::Indexes, "Indexes");
            base.static_children(vec![c, i])
        }
        Kind::View => {
            let c = child(ids, Kind::Columns, "Columns");
            base.static_children(vec![c])
        }
        Kind::Proc | Kind::Function => {
            let p = child(ids, Kind::Parameters, "Parameters");
            base.static_children(vec![p])
        }
        _ => base,
    }
}

fn title_case(s: &str) -> String {
    s.split('_')
        .map(|w| {
            let lw = w.to_lowercase();
            let mut c = lw.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------- columns & params

pub fn columns_query(db: &str, full: &str) -> String {
    let d = quote(db);
    let obj = lit(full);
    format!(
        "SELECT c.name, ty.name, CAST(c.max_length AS int), CAST(c.precision AS int), CAST(c.scale AS int), \
         CAST(c.is_nullable AS int), CAST(c.is_identity AS int), CAST(ic.seed_value AS bigint), CAST(ic.increment_value AS bigint), \
         dc.definition, pk.name, pk.type_desc, CAST(pkc.key_ordinal AS int), CAST(c.is_computed AS int), cc.definition \
         FROM {d}.sys.columns c \
         JOIN {d}.sys.types ty ON ty.user_type_id = c.user_type_id \
         LEFT JOIN {d}.sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
         LEFT JOIN {d}.sys.default_constraints dc ON dc.parent_object_id = c.object_id AND dc.parent_column_id = c.column_id \
         LEFT JOIN {d}.sys.indexes pk ON pk.object_id = c.object_id AND pk.is_primary_key = 1 \
         LEFT JOIN {d}.sys.index_columns pkc ON pkc.object_id = pk.object_id AND pkc.index_id = pk.index_id AND pkc.column_id = c.column_id \
         LEFT JOIN {d}.sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
         WHERE c.object_id = OBJECT_ID({obj}) ORDER BY c.column_id"
    )
}

pub struct ColumnInfo {
    pub name: String,
    pub ty: String,
    pub max_length: i64,
    pub precision: i64,
    pub scale: i64,
    pub nullable: bool,
    pub identity: Option<(i64, i64)>,
    pub default: Option<String>,
    pub pk_name: Option<String>,
    pub pk_type: String,
    pub pk_ordinal: Option<i64>,
    pub computed: Option<String>,
    pub pk: bool,
}

impl ColumnInfo {
    pub fn type_text(&self) -> String {
        let t = self.ty.to_lowercase();
        match t.as_str() {
            "varchar" | "char" | "varbinary" | "binary" => {
                if self.max_length < 0 { format!("{t}(max)") } else { format!("{t}({})", self.max_length) }
            }
            "nvarchar" | "nchar" => {
                if self.max_length < 0 { format!("{t}(max)") } else { format!("{t}({})", self.max_length / 2) }
            }
            "decimal" | "numeric" => format!("{t}({}, {})", self.precision, self.scale),
            "datetime2" | "time" | "datetimeoffset" => format!("{t}({})", self.scale),
            _ => t,
        }
    }
    /// Type as written in a CREATE script: [nvarchar](50)
    pub fn script_type(&self) -> String {
        let tt = self.type_text();
        match tt.split_once('(') {
            Some((base, rest)) => format!("[{base}]({rest}"),
            None => format!("[{tt}]"),
        }
    }
}

pub fn parse_columns(set: &ResultSet) -> Vec<ColumnInfo> {
    let s = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten();
    let n = |r: &Vec<Option<String>>, i: usize| s(r, i).and_then(|v| v.parse::<i64>().ok());
    set.rows
        .iter()
        .map(|r| {
            let ident = if n(r, 6) == Some(1) { Some((n(r, 7).unwrap_or(1), n(r, 8).unwrap_or(1))) } else { None };
            ColumnInfo {
                name: s(r, 0).unwrap_or_default(),
                ty: s(r, 1).unwrap_or_default(),
                max_length: n(r, 2).unwrap_or(0),
                precision: n(r, 3).unwrap_or(0),
                scale: n(r, 4).unwrap_or(0),
                nullable: n(r, 5) == Some(1),
                identity: ident,
                default: s(r, 9),
                pk_name: s(r, 10),
                pk_type: s(r, 11).unwrap_or_default(),
                pk_ordinal: n(r, 12),
                computed: if n(r, 13) == Some(1) { s(r, 14) } else { None },
                pk: n(r, 12).is_some(),
            }
        })
        .collect()
}

pub fn params_query(db: &str, full: &str) -> String {
    let d = quote(db);
    let obj = lit(full);
    format!(
        "SELECT p.name, ty.name, CAST(p.max_length AS int), CAST(p.precision AS int), CAST(p.scale AS int), CAST(p.is_output AS int) \
         FROM {d}.sys.parameters p JOIN {d}.sys.types ty ON ty.user_type_id = p.user_type_id \
         WHERE p.object_id = OBJECT_ID({obj}) ORDER BY p.parameter_id"
    )
}

pub struct ParamInfo {
    pub name: String,
    pub type_text: String,
    pub output: bool,
}

pub fn parse_params(set: &ResultSet) -> Vec<ParamInfo> {
    let s = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten();
    let n = |r: &Vec<Option<String>>, i: usize| s(r, i).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    set.rows
        .iter()
        .map(|r| {
            let c = ColumnInfo {
                name: String::new(),
                ty: s(r, 1).unwrap_or_default(),
                max_length: n(r, 2),
                precision: n(r, 3),
                scale: n(r, 4),
                nullable: true,
                identity: None,
                default: None,
                pk_name: None,
                pk_type: String::new(),
                pk_ordinal: None,
                computed: None,
                pk: false,
            };
            ParamInfo { name: s(r, 0).unwrap_or_default(), type_text: c.type_text(), output: n(r, 5) == 1 }
        })
        .collect()
}

/// A CREATE TABLE script built from column metadata.
pub fn create_table_script(db: &str, schema: &str, name: &str, cols: &[ColumnInfo]) -> String {
    let mut out = format!("USE {}\nGO\n\nSET ANSI_NULLS ON\nGO\n\nSET QUOTED_IDENTIFIER ON\nGO\n\n", quote(db));
    out.push_str(&create_table_body(schema, name, cols));
    out
}

/// CREATE TABLE (columns, primary key) plus its defaults, each followed by GO.
pub fn create_table_body(schema: &str, name: &str, cols: &[ColumnInfo]) -> String {
    let mut out = format!("CREATE TABLE {}.{}(\n", quote(schema), quote(name));
    let mut lines: Vec<String> = cols
        .iter()
        .map(|c| {
            if let Some(expr) = &c.computed {
                return format!("\t{} AS {}", quote(&c.name), expr);
            }
            let mut l = format!("\t{} {}", quote(&c.name), c.script_type());
            if let Some((seed, inc)) = c.identity {
                l.push_str(&format!(" IDENTITY({seed},{inc})"));
            }
            l.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
            l
        })
        .collect();
    let mut pk: Vec<&ColumnInfo> = cols.iter().filter(|c| c.pk).collect();
    pk.sort_by_key(|c| c.pk_ordinal.unwrap_or(0));
    if let Some(first) = pk.first() {
        let kind = if first.pk_type.eq_ignore_ascii_case("CLUSTERED") { "CLUSTERED" } else { "NONCLUSTERED" };
        let keys = pk.iter().map(|c| format!("\t{} ASC", quote(&c.name))).collect::<Vec<_>>().join(",\n");
        lines.push(format!(
            " CONSTRAINT {} PRIMARY KEY {kind} \n(\n{keys}\n)",
            quote(first.pk_name.as_deref().unwrap_or("PK"))
        ));
    }
    out.push_str(&lines.join(",\n"));
    out.push_str("\n)\nGO\n");
    for c in cols {
        if let Some(def) = &c.default {
            out.push_str(&format!(
                "\nALTER TABLE {}.{} ADD DEFAULT {} FOR {}\nGO\n",
                quote(schema),
                quote(name),
                def,
                quote(&c.name)
            ));
        }
    }
    out
}

// ---------------------------------------------------------------- drawing

/// What a click in the tree asks for.
pub enum TreeEvent {
    Toggle(u64),
    Select(u64),
    Context(u64, ContextAction),
    /// Double-click on an item that does not expand (opens its properties or report).
    Open(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextAction {
    NewQuery,
    Refresh,
    Disconnect,
    SelectTop,
    EditTop,
    ScriptCreate,
    ScriptAlter,
    ScriptDrop,
    ScriptSelect,
    ExecuteProc,
    CopyName,
    ActivityMonitor,
    Profiler,
    BackUp,
    Restore,
    TakeOffline,
    BringOnline,
    NewDatabase,
    NewTable,
    NewView,
    NewProc,
    NewLogin,
    StartJob,
    JobHistory,
    Properties,
    NewUser,
    NewRole,
    NewSchema,
    NewJob,
    StopJob,
    EnableJob(bool),
    DeleteObject,
    GenerateScripts,
    ImportFlatFile,
    ExportData,
    NewMaintPlan,
    Report(crate::reports::Kind),
}

pub fn context_actions(kind: Kind) -> Vec<(ContextAction, String)> {
    use crate::reports::{DATABASE_REPORTS, QUERY_STORE_REPORTS, SERVER_REPORTS};
    use ContextAction::*;
    let reports = |prefix: &str, list: &[(crate::reports::Kind, &str)]| -> Vec<(ContextAction, String)> { list.iter().map(|(k, l)| (Report(*k), format!("{prefix} › {l}"))).collect() };
    let v = |items: &[(ContextAction, &str)]| -> Vec<(ContextAction, String)> { items.iter().map(|(a, l)| (*a, l.to_string())).collect() };
    match kind {
        Kind::Server => {
            let mut out = v(&[(NewQuery, "New Query"), (ActivityMonitor, "Activity Monitor"), (Profiler, "Profiler (live trace)")]);
            out.extend(reports("Reports", SERVER_REPORTS));
            out.extend(v(&[(Properties, "Properties"), (Refresh, "Refresh"), (Disconnect, "Disconnect")]));
            out
        }
        Kind::Database => {
            let mut out = v(&[
                (NewQuery, "New Query"),
                (BackUp, "Tasks › Back Up…"),
                (Restore, "Tasks › Restore…"),
                (TakeOffline, "Tasks › Take Offline"),
                (BringOnline, "Tasks › Bring Online"),
                (GenerateScripts, "Tasks › Generate Scripts…"),
                (ImportFlatFile, "Tasks › Import Flat File…"),
                (ExportData, "Tasks › Export Data…"),
            ]);
            out.extend(reports("Reports", DATABASE_REPORTS));
            out.extend(reports("Query Store", QUERY_STORE_REPORTS));
            out.extend(v(&[(Properties, "Properties"), (Refresh, "Refresh"), (CopyName, "Copy Name")]));
            out
        }
        Kind::QueryStore => reports("Open", QUERY_STORE_REPORTS).into_iter().map(|(a, l)| (a, l.replace("Open › ", ""))).collect(),
        Kind::QsReport => v(&[(Properties, "Open Report")]),
        Kind::Databases => v(&[(NewDatabase, "New Database…"), (Restore, "Restore Database…"), (Refresh, "Refresh")]),
        Kind::Tables => v(&[(NewTable, "New Table…"), (ImportFlatFile, "Import Flat File…"), (Refresh, "Refresh")]),
        Kind::Views => v(&[(NewView, "New View…"), (Refresh, "Refresh")]),
        Kind::Procs => v(&[(NewProc, "New Stored Procedure…"), (Refresh, "Refresh")]),
        Kind::Logins => v(&[(NewLogin, "New Login…"), (Refresh, "Refresh")]),
        Kind::Login => v(&[(Properties, "Properties"), (DeleteObject, "Delete…"), (CopyName, "Copy Name")]),
        Kind::ServerRole => v(&[(Properties, "Properties"), (CopyName, "Copy Name")]),
        Kind::Users => v(&[(NewUser, "New User…"), (Refresh, "Refresh")]),
        Kind::User => v(&[(Properties, "Properties"), (DeleteObject, "Delete…"), (CopyName, "Copy Name")]),
        Kind::Roles => v(&[(NewRole, "New Database Role…"), (Refresh, "Refresh")]),
        Kind::Role => v(&[(Properties, "Properties"), (DeleteObject, "Delete…"), (CopyName, "Copy Name")]),
        Kind::Schemas => v(&[(NewSchema, "New Schema…"), (Refresh, "Refresh")]),
        Kind::Schema => v(&[(DeleteObject, "Delete…"), (CopyName, "Copy Name")]),
        Kind::Jobs => v(&[(NewJob, "New Job…"), (Refresh, "Refresh")]),
        Kind::Job => v(&[
            (Properties, "Properties"),
            (StartJob, "Start Job"),
            (StopJob, "Stop Job"),
            (EnableJob(true), "Enable"),
            (EnableJob(false), "Disable"),
            (JobHistory, "View History"),
            (DeleteObject, "Delete…"),
            (CopyName, "Copy Name"),
        ]),
        Kind::MaintPlans => v(&[(NewMaintPlan, "New Maintenance Plan…"), (Refresh, "Refresh")]),
        Kind::MaintPlan => v(&[(Properties, "Modify"), (StartJob, "Execute"), (JobHistory, "View History"), (DeleteObject, "Delete…")]),
        Kind::Table => v(&[
            (SelectTop, "Select Top 1000 Rows"),
            (EditTop, "Edit Top 200 Rows"),
            (ScriptCreate, "Script Table as › CREATE To New Query"),
            (ScriptSelect, "Script Table as › SELECT To New Query"),
            (ScriptDrop, "Script Table as › DROP To New Query"),
            (ImportFlatFile, "Import Data from File…"),
            (ExportData, "Export Data…"),
            (Properties, "Properties"),
            (CopyName, "Copy Name"),
            (Refresh, "Refresh"),
        ]),
        Kind::View => v(&[
            (SelectTop, "Select Top 1000 Rows"),
            (ScriptCreate, "Script View as › CREATE To New Query"),
            (ScriptAlter, "Script View as › ALTER To New Query"),
            (ScriptDrop, "Script View as › DROP To New Query"),
            (ExportData, "Export Data…"),
            (CopyName, "Copy Name"),
            (Refresh, "Refresh"),
        ]),
        Kind::Proc => v(&[
            (ExecuteProc, "Execute Stored Procedure…"),
            (ScriptAlter, "Modify"),
            (ScriptCreate, "Script as › CREATE To New Query"),
            (ScriptDrop, "Script as › DROP To New Query"),
            (CopyName, "Copy Name"),
        ]),
        Kind::Function => v(&[
            (ScriptAlter, "Modify"),
            (ScriptCreate, "Script as › CREATE To New Query"),
            (ScriptDrop, "Script as › DROP To New Query"),
            (CopyName, "Copy Name"),
        ]),
        Kind::Column | Kind::Index | Kind::Parameter => v(&[(CopyName, "Copy Name")]),
        Kind::Agent | Kind::Message | Kind::Security | Kind::DbSecurity | Kind::Management | Kind::Programmability | Kind::SystemDatabases => vec![],
        _ => v(&[(Refresh, "Refresh")]),
    }
}

/// Context menu items; "Group › Item" labels become submenus.
fn context_menu_items(ui: &mut egui::Ui, node_id: u64, actions: &[(ContextAction, String)], out: &mut Vec<TreeEvent>) {
    let mut done_groups: Vec<&str> = Vec::new();
    for (i, (a, label)) in actions.iter().enumerate() {
        let group_start = matches!(a, ContextAction::Disconnect | ContextAction::CopyName | ContextAction::Refresh | ContextAction::Properties | ContextAction::ActivityMonitor);
        if group_start && i > 0 && !matches!(actions[i - 1].0, ContextAction::Properties | ContextAction::CopyName | ContextAction::Refresh) {
            ui.separator();
        }
        match label.split_once(" › ") {
            Some((group, _)) => {
                if done_groups.contains(&group) {
                    continue;
                }
                done_groups.push(group);
                ui.menu_button(group, |ui| {
                    for (a2, l2) in actions.iter() {
                        if let Some((g2, item)) = l2.split_once(" › ") {
                            if g2 == group && ui.button(item).clicked() {
                                out.push(TreeEvent::Context(node_id, *a2));
                                ui.close();
                            }
                        }
                    }
                });
            }
            None => {
                if ui.button(label.as_str()).clicked() {
                    out.push(TreeEvent::Context(node_id, *a));
                    ui.close();
                }
            }
        }
    }
}

pub fn draw_tree(ui: &mut egui::Ui, node: &Node, depth: usize, selected: Option<u64>, filter: &str, out: &mut Vec<TreeEvent>) {
    if !filter.is_empty() && depth > 1 && !node.matches(filter) {
        return;
    }
    let row_h = 20.0;
    let indent = 16.0;
    let width = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    let visuals = ui.visuals().clone();
    let is_sel = selected == Some(node.id);
    if is_sel {
        ui.painter().rect_filled(rect, 2.0, visuals.selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 2.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let x0 = rect.left() + 4.0 + depth as f32 * indent;
    let cy = rect.center().y;
    // expand arrow
    let arrow_rect = Rect::from_center_size(pos2(x0 + 6.0, cy), vec2(14.0, 14.0));
    let text_col = if is_sel { visuals.selection.stroke.color } else { visuals.text_color() };
    let open = node.expanded || (!filter.is_empty() && node.load == Load::Loaded && depth > 0);
    if node.kind.expandable() {
        let c = visuals.weak_text_color();
        let p = arrow_rect.center();
        let pts = if open {
            vec![pos2(p.x - 4.0, p.y - 2.0), pos2(p.x + 4.0, p.y - 2.0), pos2(p.x, p.y + 3.0)]
        } else {
            vec![pos2(p.x - 2.0, p.y - 4.0), pos2(p.x + 3.0, p.y), pos2(p.x - 2.0, p.y + 4.0)]
        };
        ui.painter().add(egui::Shape::convex_polygon(pts, c, Stroke::NONE));
    }
    // icon
    let icon_rect = Rect::from_center_size(pos2(x0 + 22.0, cy), vec2(14.0, 14.0));
    paint_icon(ui.painter(), icon_rect, node.kind, ui.visuals().dark_mode);
    // label
    let font = egui::FontId::proportional(13.0);
    let mut x = x0 + 34.0;
    let color = if node.kind == Kind::Message { visuals.weak_text_color() } else { text_col };
    let g = ui.painter().layout_no_wrap(node.label.clone(), font.clone(), color);
    let gw = g.size().x;
    ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, color);
    x += gw + 5.0;
    if !node.detail.is_empty() {
        let g = ui.painter().layout_no_wrap(node.detail.clone(), font.clone(), visuals.weak_text_color());
        let gw2 = g.size().x;
        ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, visuals.weak_text_color());
        x += gw2 + 5.0;
    }
    if node.load == Load::Loading {
        let g = ui.painter().layout_no_wrap("loading…".into(), font, visuals.weak_text_color());
        ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, visuals.weak_text_color());
    }
    if x > rect.right() {
        // keep wide rows scrollable horizontally
        ui.allocate_exact_size(vec2(x - rect.right(), 0.0), Sense::hover());
    }

    if resp.clicked() {
        let on_arrow = resp.interact_pointer_pos().is_some_and(|p| p.x < x0 + 14.0);
        if on_arrow && node.kind.expandable() {
            out.push(TreeEvent::Toggle(node.id));
        }
        out.push(TreeEvent::Select(node.id));
    }
    if resp.double_clicked() {
        out.push(if node.kind.expandable() { TreeEvent::Toggle(node.id) } else { TreeEvent::Open(node.id) });
    }
    let actions = context_actions(node.kind);
    if !actions.is_empty() {
        resp.context_menu(|ui| {
            out.push(TreeEvent::Select(node.id));
            context_menu_items(ui, node.id, &actions, out);
        });
    }

    if open {
        match &node.load {
            Load::Failed(e) => {
                let r = ui.allocate_exact_size(vec2(width, row_h), Sense::hover()).0;
                let g = ui.painter().layout_no_wrap(
                    format!("Error: {}", e.lines().next().unwrap_or("")),
                    egui::FontId::proportional(12.0),
                    Color32::from_rgb(0xD0, 0x40, 0x40),
                );
                ui.painter().galley(pos2(x0 + indent + 20.0, r.center().y - g.size().y / 2.0), g, Color32::RED);
            }
            _ => {
                for c in &node.children {
                    draw_tree(ui, c, depth + 1, selected, filter, out);
                }
            }
        }
    }
}

fn paint_icon(p: &egui::Painter, r: Rect, kind: Kind, dark: bool) {
    let folder = Color32::from_rgb(0xE8, 0xB8, 0x4A);
    let blue = Color32::from_rgb(0x3D, 0x7E, 0xD8);
    let teal = Color32::from_rgb(0x2E, 0xA0, 0x8E);
    let purple = Color32::from_rgb(0x8E, 0x5C, 0xC8);
    let grey = if dark { Color32::from_gray(170) } else { Color32::from_gray(110) };
    let stroke = Stroke::new(1.0, if dark { Color32::from_gray(30) } else { Color32::WHITE });
    match kind {
        k if k.is_folder() => {
            let tab = Rect::from_min_size(r.min + vec2(0.0, 2.0), vec2(6.0, 3.0));
            p.rect_filled(tab, 1.0, folder);
            p.rect_filled(Rect::from_min_max(r.min + vec2(0.0, 4.0), r.max - vec2(0.0, 1.0)), 1.5, folder);
        }
        Kind::Server => {
            p.rect_filled(r.shrink2(vec2(2.0, 0.0)), 2.0, grey);
            for i in 0..3 {
                let y = r.top() + 3.5 + i as f32 * 3.5;
                p.line_segment([pos2(r.left() + 4.0, y), pos2(r.right() - 4.0, y)], stroke);
            }
            p.circle_filled(pos2(r.right() - 4.5, r.bottom() - 2.5), 1.2, Color32::from_rgb(0x40, 0xC0, 0x60));
        }
        Kind::Database => {
            let body = Rect::from_min_max(r.min + vec2(2.0, 2.5), r.max - vec2(2.0, 1.0));
            p.rect_filled(body, 3.0, blue);
            p.line_segment([pos2(body.left(), body.top() + 3.0), pos2(body.right(), body.top() + 3.0)], stroke);
        }
        Kind::Table | Kind::View => {
            let c = if kind == Kind::Table { blue } else { teal };
            let b = r.shrink(1.0);
            p.rect_filled(b, 1.0, c);
            let s = Stroke::new(1.0, if dark { Color32::from_gray(40) } else { Color32::WHITE });
            p.line_segment([pos2(b.left(), b.top() + 4.0), pos2(b.right(), b.top() + 4.0)], s);
            p.line_segment([pos2(b.left(), b.top() + 8.0), pos2(b.right(), b.top() + 8.0)], s);
            p.line_segment([pos2(b.center().x, b.top() + 4.0), pos2(b.center().x, b.bottom())], s);
        }
        Kind::Proc | Kind::Function => {
            let c = if kind == Kind::Proc { purple } else { Color32::from_rgb(0xC8, 0x6A, 0x2E) };
            p.rect_filled(r.shrink(2.0), 2.0, c);
            p.rect_stroke(r.shrink(4.5), 0.0, stroke, StrokeKind::Middle);
        }
        Kind::Column | Kind::Parameter => {
            p.rect_filled(Rect::from_center_size(r.center(), vec2(5.0, 11.0)), 1.0, teal);
        }
        Kind::Index => {
            p.circle_filled(r.center(), 4.0, purple);
        }
        Kind::Agent | Kind::Job => {
            p.circle_filled(r.center(), 5.5, if kind == Kind::Agent { grey } else { teal });
            p.line_segment([r.center(), r.center() - vec2(0.0, 3.5)], stroke);
            p.line_segment([r.center(), r.center() + vec2(2.5, 0.0)], stroke);
        }
        Kind::Login | Kind::User => {
            let c = if kind == Kind::User { blue } else { grey };
            p.circle_filled(r.center() - vec2(0.0, 3.0), 2.8, c);
            p.rect_filled(Rect::from_center_size(r.center() + vec2(0.0, 3.5), vec2(9.0, 5.0)), 2.5, c);
        }
        Kind::Role | Kind::ServerRole => {
            for dx in [-3.0, 3.0] {
                p.circle_filled(r.center() + vec2(dx, -3.0), 2.2, teal);
                p.rect_filled(Rect::from_center_size(r.center() + vec2(dx, 3.0), vec2(5.0, 4.5)), 2.0, teal);
            }
        }
        Kind::Schema => {
            p.rect_stroke(r.shrink(2.5), 1.5, Stroke::new(1.5, purple), StrokeKind::Middle);
        }
        Kind::MaintPlan => {
            p.circle_filled(r.center(), 5.5, Color32::from_rgb(0xC8, 0x6A, 0x2E));
            p.line_segment([r.center(), r.center() - vec2(0.0, 3.5)], stroke);
            p.line_segment([r.center(), r.center() + vec2(2.5, 0.0)], stroke);
        }
        Kind::QsReport => {
            for (i, h) in [5.0, 9.0, 7.0].iter().enumerate() {
                let x = r.left() + 2.5 + i as f32 * 3.8;
                p.rect_filled(Rect::from_min_max(pos2(x, r.bottom() - 1.5 - h), pos2(x + 2.6, r.bottom() - 1.5)), 0.5, blue);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod db_state_tests {
    use super::*;
    fn rs(rows: &[(&str, &str, &str)]) -> ResultSet {
        ResultSet {
            columns: vec!["name".into(), "id".into(), "state".into()],
            types: Vec::new(),
            rows: rows.iter().map(|(a, b, c)| vec![Some(a.to_string()), Some(b.to_string()), Some(c.to_string())]).collect(),
            truncated: false,
        }
    }
    #[test]
    fn online_offline_and_new_databases_update_in_place() {
        let mut ids = Ids(0);
        let mut dbs = Node::new(&mut ids, Kind::Databases, "Databases");
        dbs.fill(&mut ids, &[rs(&[("master", "1", "ONLINE"), ("Sales", "5", "OFFLINE"), ("Hr", "6", "ONLINE")])]);
        let hr = dbs.children.iter_mut().find(|c| c.name == "Hr").unwrap();
        hr.expanded = true;
        dbs.update_db_states(&mut ids, &rs(&[("master", "1", "ONLINE"), ("Sales", "5", "ONLINE"), ("Hr", "6", "ONLINE"), ("New", "7", "ONLINE")]));
        let sales = dbs.children.iter().find(|c| c.name == "Sales").unwrap();
        assert_eq!(sales.detail, "");
        assert_eq!(sales.children.len(), 5, "an online database gets its folders back");
        assert!(dbs.children.iter().find(|c| c.name == "Hr").unwrap().expanded, "untouched databases keep their state");
        assert!(dbs.children.iter().any(|c| c.name == "New"));
        dbs.update_db_states(&mut ids, &rs(&[("master", "1", "ONLINE"), ("Sales", "5", "OFFLINE")]));
        assert_eq!(dbs.children.iter().find(|c| c.name == "Sales").unwrap().detail, "(Offline)");
        assert!(!dbs.children.iter().any(|c| c.name == "Hr"));
    }
}
