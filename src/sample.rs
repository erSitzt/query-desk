//! Offline sample content (set QUERY_DESK_SAMPLE=1 or =plan) to look at the layout without a server.

use std::collections::HashMap;
use std::time::Duration;

use eframe::egui;

use crate::app::{App, Msg, ResultView, Server, SrvStatus, TabConn};
use crate::db::{ConnInfo, ResultSet};
use crate::explorer::Node;
use crate::plan::Plan;

fn set(cols: &[&str], rows: &[&[&str]]) -> ResultSet {
    ResultSet {
        columns: cols.iter().map(|s| s.to_string()).collect(),
        types: Vec::new(),
        rows: rows.iter().map(|r| r.iter().map(|v| if *v == "NULL" { None } else { Some(v.to_string()) }).collect()).collect(),
        truncated: false,
    }
}

const PLAN: &str = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan"><BatchSequence><Batch><Statements>
<StmtSimple StatementText="SELECT o.OrderId, c.Name, o.Total FROM dbo.Orders o JOIN dbo.Customers c ON c.CustomerId = o.CustomerId WHERE o.OrderDate &gt;= '2026-01-01'" StatementSubTreeCost="0.84">
<QueryPlan><MissingIndexes><MissingIndexGroup Impact="71.3"><MissingIndex Database="[Sales]" Schema="[dbo]" Table="[Orders]"><ColumnGroup Usage="INEQUALITY"><Column Name="[OrderDate]"/></ColumnGroup><ColumnGroup Usage="INCLUDE"><Column Name="[CustomerId]"/><Column Name="[Total]"/></ColumnGroup></MissingIndex></MissingIndexGroup></MissingIndexes>
<RelOp PhysicalOp="Hash Match" LogicalOp="Inner Join" EstimateRows="1840" EstimatedTotalSubtreeCost="0.84"><Hash>
<RelOp PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="1840" EstimatedTotalSubtreeCost="0.61"><IndexScan><Object Schema="[dbo]" Table="[Orders]" Index="[PK_Orders]"/></IndexScan></RelOp>
<RelOp PhysicalOp="Index Seek" LogicalOp="Index Seek" EstimateRows="500" EstimatedTotalSubtreeCost="0.05"><IndexScan><Object Schema="[dbo]" Table="[Customers]" Index="[IX_Customers_Name]"/></IndexScan></RelOp>
</Hash></RelOp></QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"#;

pub fn fill(app: &mut App, ctx: &egui::Context, mode: &str) {
    app.connect = None;
    let info = ConnInfo { server: "sql-dev01".into(), user: "dev".into(), ..Default::default() };
    let uid = app.uid();
    let mut root = Node::server(&mut app.ids, &info.title());
    let dbs_id = root.children[0].id;
    if let Some(n) = root.find_mut(dbs_id) {
        n.expanded = true;
        let s = set(
            &["name", "id", "state"],
            &[&["master", "1", "ONLINE"], &["model", "3", "ONLINE"], &["msdb", "4", "ONLINE"], &["tempdb", "2", "ONLINE"], &["Sales", "5", "ONLINE"], &["Archive", "6", "OFFLINE"]],
        );
        n.fill(&mut app.ids, &[s]);
        if let Some(sales) = n.children.iter_mut().find(|c| c.label == "Sales") {
            sales.expanded = true;
            let tables = &mut sales.children[0];
            tables.expanded = !TASK_MODES.contains(&mode);
            let t = set(&["s", "t", "temporal"], &[&["dbo", "Customers", "0"], &["dbo", "OrderLines", "0"], &["dbo", "Orders", "2"]]);
            tables.fill(&mut app.ids, &[t]);
            if TASK_MODES.contains(&mode) {
                // Show the new Security and Query Store folders.
                let sec = &mut sales.children[3];
                sec.expanded = true;
                let users = &mut sec.children[0];
                users.expanded = true;
                users.fill(&mut app.ids, &[set(&["n", "t"], &[&["app_reader", "SQL_USER"], &["CORP\\analysts", "WINDOWS_GROUP"], &["dbo", "SQL_USER"], &["report_svc", "SQL_USER"]])]);
                sales.children[4].expanded = true;
            }
        }
    }
    app.servers.push(Server {
        uid,
        info: info.clone(),
        session: None,
        status: SrvStatus::Connected,
        root,
        pending: HashMap::new(),
        collected: HashMap::new(),
        databases: vec!["master".into(), "Sales".into()],
        version: "16.0.4135.4".into(),
        reconnecting: false,
    });
    app.new_query(ctx, None, None, String::new(), None, false);
    let Some(t) = app.tab_mut() else { return };
    t.text = "-- Orders this year with customer names\nSELECT TOP (100) o.OrderId, c.Name, o.Total, o.OrderDate\n  FROM dbo.Orders AS o\n  JOIN dbo.Customers AS c ON c.CustomerId = o.CustomerId\n WHERE o.OrderDate >= '2026-01-01'\n ORDER BY o.Total DESC;\n\nSELECT COUNT(*) AS Orders, SUM(Total) AS Revenue FROM dbo.Orders;\n".into();
    t.saved_text = t.text.clone();
    t.info = Some(info);
    t.server_uid = Some(uid);
    t.conn = TabConn::Ready;
    t.database = "Sales".into();
    t.login = "dev".into();
    t.spid = 57;
    t.show_results = true;
    t.last_ok = Some(true);
    t.elapsed = Some(Duration::from_millis(1200));
    t.results.push(set(
        &["OrderId", "Name", "Total", "OrderDate"],
        &[
            &["10482", "Northwind Traders", "18420.50", "2026-11-02 09:14:22.000"],
            &["10391", "Blue Harbor Ltd", "12990.00", "2026-10-18 15:02:10.000"],
            &["10217", "Alpine Foods", "9875.25", "2026-08-07 11:45:00.000"],
            &["10198", "Cedar & Co", "NULL", "2026-07-30 08:00:00.000"],
            &["10044", "Riverbend Supply", "4410.10", "2026-03-12 13:31:45.000"],
        ],
    ));
    t.results.push(set(&["Orders", "Revenue"], &[&["1840", "2741982.35"]]));
    t.messages.push(Msg { text: "(5 rows affected)".into(), error: false });
    t.messages.push(Msg { text: "(1 row affected)".into(), error: false });
    if let Ok(p) = Plan::new(PLAN.to_string()) {
        t.plans.push(p);
    }
    if mode == "plan" {
        t.view = ResultView::Plan;
    }
    if mode == "selecttop" {
        select_top(app, ctx);
    }
    // A few saved servers, to show Registered Servers.
    use crate::registry::Registered;
    for (g, s) in [("Production", "sql-prod-01"), ("Production", "sql-prod-02,1533"), ("Test", "sql-test\\INST1"), ("", "sql-dev01")] {
        let info = ConnInfo { server: s.into(), user: "CORP\\dev".into(), auth: crate::db::AuthKind::Windows, ..Default::default() };
        app.registered.push(Registered { group: g.into(), info, save_password: true });
    }
    if mode == "edit" {
        edit_rows(app, ctx, uid);
        if let Some(crate::app::Doc::Edit(e)) = app.docs.last_mut() {
            e.demo_new_row();
        }
    }
    if TASK_MODES.contains(&mode) {
        task_sample(app, mode);
    }
    if mode == "sqlcmd" {
        if let Some(t) = app.tab_mut() {
            t.sqlcmd = true;
            t.text = ":setvar Region \"North\"\n:setvar Since 2026-01-01\n:on error exit\n\nSELECT N'$(Region)' AS Region, COUNT(*) AS Orders\n  FROM dbo.Orders\n WHERE OrderDate >= '$(Since)';\nGO\n\n:connect sql-report01\nSELECT @@SERVERNAME AS ReportServer;\nGO\n!! date\n".into();
            t.results.truncate(1);
            t.results[0] = set(&["Region", "Orders"], &[&["North", "1840"]]);
            t.messages = vec![Msg { text: "(1 row affected)".into(), error: false }, Msg { text: "Connecting to sql-report01…".into(), error: false }];
        }
    }
    if mode == "connect" {
        // The connect window at its tallest: registering, and showing a connection error.
        let info = ConnInfo { server: "srv-sql-01.corp.example".into(), user: "CORP\\dev".into(), auth: crate::db::AuthKind::Windows, ..Default::default() };
        let raw = "An error occurred during the attempt of performing I/O: unexpected EOF [Io { kind: UnexpectedEof, message: \"unexpected EOF\" }] while reading the pre-login response from the server after the TLS handshake started";
        let mut d = crate::app::ConnectDialog::new(info.clone(), None);
        d.register = true;
        d.group = "Production".into();
        d.error = Some(crate::db::explain(&info, crate::db::Stage::Handshake, raw));
        app.connect = Some(d);
    }
}

/// Show "Edit Top 200 Rows" with sample data, a cell being edited and a saved message.
fn edit_rows(app: &mut App, ctx: &egui::Context, server_uid: usize) {
    let cols = set(
        &["name", "type", "len", "prec", "scale", "null", "ident", "seed", "inc", "def", "pk", "pktype", "ord", "comp", "compdef"],
        &[
            &["CustomerId", "int", "4", "10", "0", "0", "1", "1", "1", "NULL", "PK_Customers", "CLUSTERED", "1", "0", "NULL"],
            &["Name", "nvarchar", "200", "0", "0", "0", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
            &["City", "nvarchar", "100", "0", "0", "1", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
            &["CreditLimit", "decimal", "9", "18", "2", "1", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
            &["CreatedAt", "datetime2", "8", "27", "7", "0", "0", "NULL", "NULL", "(sysdatetime())", "NULL", "", "NULL", "0", "NULL"],
        ],
    );
    let rows = set(
        &["CustomerId", "Name", "City", "CreditLimit", "CreatedAt"],
        &[
            &["1", "Northwind Traders", "Hamburg", "25000.00", "2025-03-14 09:12:44.1234567"],
            &["2", "Blue Harbor Ltd", "Bremen", "12000.00", "2025-04-02 16:40:01.0000000"],
            &["3", "Alpine Foods", "München", "NULL", "2025-05-21 08:05:13.5000000"],
            &["4", "Cedar & Co", "NULL", "5000.00", "2025-07-30 11:00:00.0000000"],
            &["5", "Riverbend Supply", "Köln", "18500.50", "2026-01-09 13:31:45.0000000"],
        ],
    );
    let uid = app.uid();
    let info = ConnInfo { server: "sql-dev01".into(), ..Default::default() };
    let mut e = crate::editor::TableEditor::new(uid, server_uid, info, "Sales".into(), "dbo".into(), "Customers".into(), ctx);
    e.load_offline(&cols, rows);
    e.demo_edit(2, 2, "Münch");
    app.docs.push(crate::app::Doc::Edit(Box::new(e)));
    app.active = app.docs.len() - 1;
}

/// Mimic "Select Top 1000 Rows" with awkward data, to check the window survives it.
fn select_top(app: &mut App, ctx: &egui::Context) {
    use crate::app::ScriptJob;
    let cols = set(
        &["name", "type", "len", "prec", "scale", "null", "ident", "seed", "inc", "def", "pk", "pktype", "ord", "comp", "compdef"],
        &[
            &["Id", "int", "4", "10", "0", "0", "1", "1", "1", "NULL", "PK_T", "CLUSTERED", "1", "0", "NULL"],
            &["Notes", "nvarchar", "-1", "0", "0", "1", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
            &["Größe ✓", "decimal", "9", "18", "2", "1", "0", "NULL", "NULL", "NULL", "NULL", "", "NULL", "0", "NULL"],
        ],
    );
    let job = ScriptJob::SelectTop { db: "Sales".into(), schema: "dbo".into(), name: "Orders".into(), run: true };
    let (db, text, title, _) = crate::scripts::build_script(&job, &cols);
    app.new_query(ctx, None, Some(db), text, Some(title), false);
    let Some(t) = app.tab_mut() else { return };
    let long: String = "Long text with ümlauts, 日本語 and emoji 🚀\ttab\r\nnew line ".repeat(400);
    let mut cols: Vec<String> = vec!["Id".into(), "Notes".into(), "Größe ✓".into(), "".into()];
    cols.extend((0..40).map(|i| format!("Col{i}")));
    let rows = (0..1000)
        .map(|r| {
            let mut row = vec![Some(r.to_string()), if r % 7 == 0 { None } else { Some(long.clone()) }, Some("12.50".into()), Some(String::new())];
            row.extend((0..40).map(|i| Some(format!("{r}-{i}"))));
            row
        })
        .collect();
    t.results.push(ResultSet { columns: cols, types: Vec::new(), rows, truncated: false });
    t.show_results = true;
    t.view = ResultView::Results;
}

const TASK_MODES: &[&str] = &["dbprops", "login", "report", "job", "maint", "gens", "import", "sqlcmd", "srvprops", "user", "role", "table"];

/// A properties window, wizard or report filled with sample data.
fn task_sample(app: &mut App, mode: &str) {
    use crate::task::{Page, TaskDoc};
    // QUERY_DESK_PAGE picks which page of a Properties window to show.
    let pg = |d: usize| std::env::var("QUERY_DESK_PAGE").ok().and_then(|s| s.parse().ok()).unwrap_or(d);
    let page: Box<dyn Page> = match mode {
        "srvprops" => {
            let mut p = crate::props::ServerProps::new();
            p.take_config(&set(&["a"; 8], &[&["max server memory (MB)", "8192", "8192", "128", "2147483647", "1", "0", "Maximum size of server memory"], &["cost threshold for parallelism", "50", "50", "0", "32767", "1", "1", "cost threshold"], &["max degree of parallelism", "4", "4", "0", "32767", "1", "1", "maxdop"]]));
            p.page = pg(1);
            Box::new(p)
        }
        "user" => {
            let mut p = crate::props::UserProps::new("Sales", Some("report_svc"));
            p.page = pg(0);
            Box::new(p)
        }
        "role" => {
            let mut p = crate::props::RoleProps::new("Sales", Some("reporting_role"));
            p.page = pg(0);
            Box::new(p)
        }
        "table" => {
            let mut p = crate::props::TableProps::new("Sales", "dbo", "Orders");
            p.page = pg(2);
            Box::new(p)
        }
        "dbprops" => {
            let mut p = crate::props::DatabaseProps::new("Sales");
            p.take_db(&set(
                &["Name", "Status", "Owner", "Date Created", "Collation", "r", "c", "pv", "ac", "as", "acs", "aus", "ro", "acc", "rcsi", "snap", "Number of Users", "Size (MB)", "Space Available (MB)"],
                &[&["Sales", "ONLINE", "CORP\\dba", "2024-02-11 10:31:07.000", "Latin1_General_CI_AS", "FULL", "160", "CHECKSUM", "0", "0", "1", "1", "0", "MULTI_USER", "1", "OFF", "4", "2048.00", "611.25"]],
            ));
            p.take_qs(&set(&["m", "x", "c", "s", "Actual State", "Current Size (MB)", "Read-Only Reason"], &[&["READ_WRITE", "1000", "AUTO", "30", "READ_WRITE", "112", "0"]]));
            p.take_files(&set(&["n", "t", "g", "s", "u", "gr", "p"], &[&["Sales", "ROWS", "PRIMARY", "1536", "1104", "64 MB, unlimited", "/var/opt/mssql/data/Sales.mdf"], &["Sales_log", "LOG", "Not Applicable", "512", "86", "10%, max 2097152 MB", "/var/opt/mssql/data/Sales_log.ldf"]]));
            p.page = pg(2);
            Box::new(p)
        }
        "login" => {
            let mut p = crate::props::LoginProps::new(Some("report_svc"));
            p.take_login(&set(&["a"; 9], &[&["report_svc", "S", "0", "Sales", "us_english", "1", "0", "0", "0"]]));
            p.take_mapping(&set(&["a"; 4], &[&["Archive", "", "", ""], &["master", "", "", ""], &["Sales", "report_svc", "reporting", "db_datareader"], &["Staging", "report_svc", "dbo", "db_datareader,db_datawriter"]]));
            p.page = pg(2);
            Box::new(p)
        }
        "report" => {
            let mut r = crate::reports::Report::new(crate::reports::Kind::QsTop, Some("Sales"));
            r.fill(0, set(
                &["Query", "Query ID", "Plan ID", "Object", "Executions", "Total Duration (ms)", "Total CPU (ms)", "Total Logical Reads", "Avg Duration (ms)", "Forced"],
                &[
                    &["SELECT o.OrderId, c.Name FROM dbo.Orders o JOIN dbo.Customers c ON …", "41", "77", "", "18220", "48211.4", "40102.9", "9120344", "2.65", ""],
                    &["UPDATE dbo.Stock SET Qty = Qty - @n WHERE ProductId = @p", "12", "13", "usp_Reserve", "92310", "30120.0", "12011.2", "1220931", "0.33", "Yes"],
                    &["SELECT * FROM dbo.OrderLines WHERE OrderId = @id", "8", "9", "", "240112", "21880.7", "18802.1", "2411200", "0.09", ""],
                    &["EXEC dbo.MonthlyRevenue @year = 2026", "55", "61", "MonthlyRevenue", "31", "9120.3", "8800.0", "880120", "294.20", ""],
                    &["INSERT INTO dbo.Audit (At, Who, What) VALUES (…)", "3", "3", "", "50110", "4120.9", "1203.4", "150330", "0.08", ""],
                ],
            ));
            Box::new(r)
        }
        "job" => {
            let mut j = crate::jobs::JobEditor::new(Some("Nightly ETL"));
            j.job.name = "Nightly ETL".into();
            j.job.enabled = true;
            j.job.category = "Data Collector".into();
            j.job.owner = "CORP\\dba".into();
            j.take_steps(&set(&["a"; 8], &[&["Load staging", "TSQL", "Staging", "EXEC dbo.LoadStaging @full = 0;", "3", "2", "1", "5"], &["Merge into Sales", "TSQL", "Sales", "EXEC dbo.MergeOrders;\nEXEC dbo.RefreshTotals;", "3", "2", "0", "0"], &["Notify", "CmdExec", "", "curl -s https://hooks.example/etl-done", "1", "2", "0", "0"]]));
            j.take_schedules(&set(&["a"; 11], &[&["7", "Weeknights", "1", "8", "62", "1", "0", "1", "20260101", "23000", "235959"]]));
            j.page = pg(1);
            Box::new(j)
        }
        "maint" => Box::new(crate::jobs::MaintPlan::new()),
        "gens" => {
            let mut g = crate::genscripts::GenScripts::new("Sales");
            g.take_objects(&set(&["t", "s", "n"], &[&["U", "dbo", "Customers"], &["U", "dbo", "Orders"], &["U", "dbo", "OrderLines"], &["V", "dbo", "BigOrders"], &["P", "dbo", "MonthlyRevenue"], &["FN", "dbo", "NetPrice"], &["SCHEMA", "", "reporting"]]));
            if let Some(o) = g.objects.iter_mut().find(|o| o.name == "OrderLines") {
                o.on = false;
            }
            Box::new(g)
        }
        "import" => {
            let mut i = crate::transfer::Import::new("Sales", None);
            i.load_text("CustomerNo;Name;City;Zip;CreditLimit;Since\n10001;Northwind Traders;Hamburg;20095;25000,00;2024-03-14\n10002;Blue Harbor Ltd;Bremen;28195;12000,50;2024-04-02\n10003;Alpine Foods;München;80331;;2025-05-21\n10004;Cedar & Co;Köln;50667;5000,00;2025-07-30\n".into(), "customers 2026");
            Box::new(i)
        }
        _ => return,
    };
    let uid = app.uid();
    app.docs.push(crate::app::Doc::Task(Box::new(TaskDoc::offline(uid, page))));
    app.active = app.docs.len() - 1;
}
