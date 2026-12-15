//! Checks against a real server (run with --ignored and the QD_LIVE_* settings).
//! They only read, or create and remove their own tables in the `querydesk` schema;
//! scripts that would change the server are compiled with SET NOEXEC ON, never run.

#![cfg(test)]

use crate::db::live_tests::{connect, live_info};
use crate::db::{split_batches, Session};
use crate::task::live::{drive, exec};
use crate::task::{Page, TaskOut};

fn harmless(e: &str) -> bool {
    let l = e.to_lowercase();
    l.contains("permission") || l.contains("denied") || l.contains("view server state") || l.contains("default trace is turned off") || l.contains("not able to access the database")
}

fn check(name: &str, page: &mut dyn Page, s: &Session) -> Vec<TaskOut> {
    let log = drive(page, s, "live", |p, cx| p.start(cx));
    for (tag, e) in &log.errors {
        let first = e.lines().next().unwrap_or("");
        if harmless(e) {
            eprintln!("  {name} [{tag}]: (no permission) {first}");
        } else {
            panic!("{name} [{tag}] failed: {e}");
        }
    }
    eprintln!("ok {name}");
    log.out
}

/// Compile a script without running it.
fn compiles(s: &Session, label: &str, script: &str) {
    let mut batches = vec!["SET NOEXEC ON".to_string()];
    batches.extend(split_batches(script).into_iter().filter(|b| !b.trim_start().to_uppercase().starts_with("USE ")));
    batches.push("SET NOEXEC OFF".into());
    let d = exec(s, 900, batches, 10);
    let real: Vec<&String> = d.errors.iter().filter(|e| !harmless(e)).collect();
    assert!(real.is_empty(), "{label} does not compile: {real:?}\n{script}");
    eprintln!("compiles: {label}");
}

fn run_ok(s: &Session, sql: &str) -> crate::task::Done {
    let d = exec(s, 901, split_batches(sql), 100_000);
    assert!(d.errors.is_empty(), "{sql}\n{:?}", d.errors);
    d
}

#[test]
#[ignore]
fn live_properties_reports_jobs() {
    use crate::props::*;
    use crate::reports::*;
    let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
    let db = std::env::var("QD_LIVE_DB").unwrap_or_else(|_| "master".into());
    let s = connect(&info, Some(db.clone()));

    let mut sp = ServerProps::new();
    check("server properties", &mut sp, &s);
    assert_eq!(sp.script().unwrap(), "", "loading must not look like a change");

    let mut dp = DatabaseProps::new(&db);
    check("database properties", &mut dp, &s);
    assert_eq!(dp.script().unwrap(), "");

    let d = run_ok(&s, "SELECT TOP (1) s.name, t.name FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.is_ms_shipped = 0 ORDER BY t.name");
    let (sch, tbl) = (d.sets[0].cell(0, 0).to_string(), d.sets[0].cell(0, 1).to_string());
    check("table properties", &mut TableProps::new(&db, &sch, &tbl), &s);

    let mut lp = LoginProps::new(Some(&info.user));
    check("login properties", &mut lp, &s);
    eprintln!("  mapping: {:?}", lp.mapping.iter().filter(|m| m.mapped).map(|m| (&m.db, &m.user, &m.roles)).collect::<Vec<_>>());
    assert_eq!(lp.script().unwrap(), "");
    let mut up = UserProps::new(&db, Some(&info.user));
    check("user properties", &mut up, &s);
    assert_eq!(up.script().unwrap(), "");
    let mut rp = RoleProps::new(&db, Some("db_datareader"));
    check("database role", &mut rp, &s);
    assert_eq!(rp.script().unwrap(), "");
    check("server role", &mut RoleProps::new("", Some("sysadmin")), &s);

    for (k, name) in SERVER_REPORTS {
        check(name, &mut Report::new(*k, None), &s);
    }
    for (k, name) in DATABASE_REPORTS.iter().chain(QUERY_STORE_REPORTS) {
        check(name, &mut Report::new(*k, Some(&db)), &s);
    }

    check("new job", &mut crate::jobs::JobEditor::new(None), &s);
    check("maintenance wizard", &mut crate::jobs::MaintPlan::new(), &s);

    // Scripts that would change the server: compile only.
    let mut nl = LoginProps::new(None);
    nl.name = "qd_never_created".into();
    nl.password = "Compile-Only-1".into();
    nl.confirm = nl.password.clone();
    compiles(&s, "new login", &nl.script().unwrap());
    let mut m = crate::jobs::MaintPlan::new();
    m.log_backup = true;
    m.stats_fullscan = true;
    compiles(&s, "maintenance plan", &m.script().unwrap());
    for j in m.jobs().unwrap() {
        for st in &j.steps {
            compiles(&s, &format!("step {}", st.name), &st.command);
        }
    }
    let mut nu = UserProps::new(&db, None);
    nu.name = "qd_never_created".into();
    nu.kind = 1;
    compiles(&s, "new user", &nu.script().unwrap());
}

#[test]
#[ignore]
fn live_generate_scripts_round_trip() {
    use crate::genscripts::{GenScripts, What};
    let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
    let db = std::env::var("QD_LIVE_DB").unwrap_or_else(|_| "master".into());
    let s = connect(&info, Some(db.clone()));
    let cleanup = "IF OBJECT_ID(N'querydesk.GsChild') IS NOT NULL DROP TABLE querydesk.GsChild;\nIF OBJECT_ID(N'querydesk.GsParent') IS NOT NULL DROP TABLE querydesk.GsParent;\nIF OBJECT_ID(N'querydesk.GsView') IS NOT NULL DROP VIEW querydesk.GsView;";
    run_ok(&s, cleanup);
    run_ok(
        &s,
        "CREATE TABLE querydesk.GsParent (Id int IDENTITY(1,1) CONSTRAINT PK_qd_GsParent PRIMARY KEY, Name nvarchar(50) NOT NULL CONSTRAINT DF_qd_GsParent_Name DEFAULT (N'x'), Score int NULL CONSTRAINT CK_qd_GsParent_Score CHECK (Score >= 0));\n\
         CREATE TABLE querydesk.GsChild (Id int NOT NULL CONSTRAINT PK_qd_GsChild PRIMARY KEY, ParentId int NOT NULL CONSTRAINT FK_qd_GsChild_Parent REFERENCES querydesk.GsParent (Id) ON DELETE CASCADE, Amount decimal(9,2) NULL, Data varbinary(10) NULL, At datetime NULL, Ratio float NULL, Code char(3) NULL);\n\
         CREATE INDEX IX_qd_GsChild_Parent ON querydesk.GsChild (ParentId) INCLUDE (Amount);\n\
         INSERT querydesk.GsParent (Name, Score) VALUES (N'Zoë''s', 5), (N'Second', NULL);\n\
         INSERT querydesk.GsChild VALUES (1, 1, 12.34, 0x00FF10, '20240131 23:59:58.997', 0.1, 'abc'), (2, 2, NULL, NULL, NULL, 1e-7, NULL);\nGO\n\
         CREATE VIEW querydesk.GsView AS SELECT p.Name, c.Amount FROM querydesk.GsParent p JOIN querydesk.GsChild c ON c.ParentId = p.Id;",
    );
    let before = run_ok(&s, "SELECT p.Id, p.Name, p.Score, c.Id, c.Amount, CONVERT(varchar(20), c.Data, 1), CONVERT(varchar(30), c.At, 126), CONVERT(varchar(30), c.Ratio, 3), c.Code FROM querydesk.GsParent p JOIN querydesk.GsChild c ON c.ParentId = p.Id ORDER BY c.Id").sets[0].clone();

    let mut g = GenScripts::new(&db);
    drive(&mut g, &s, "live", |p, cx| p.start(cx));
    assert!(g.objects.len() >= 3, "objects listed");
    for o in &mut g.objects {
        o.on = o.schema == "querydesk" && o.name.starts_with("Gs");
    }
    g.opts.what = What::Both;
    g.opts.drop = true;
    // Same as pressing Generate.
    let mut cx = crate::task::Cx::new(true, false, "live");
    g.start_generate(&mut cx);
    let log = crate::task::live::drive_cx(&mut g, &s, cx);
    assert!(log.errors.is_empty(), "{:?}", log.errors);
    let script = log.out.into_iter().find_map(|o| if let TaskOut::Script(_, t, _) = o { Some(t) } else { None }).expect("a script");
    eprintln!("generated {} lines", script.lines().count());
    assert!(script.contains("CREATE TABLE [querydesk].[GsParent]") && script.contains("FOREIGN KEY ([ParentId])") && script.contains("CREATE VIEW querydesk.GsView"));
    // Run it: it drops and recreates everything, data included.
    let d = exec(&s, 902, split_batches(&script), 10);
    assert!(d.errors.is_empty(), "generated script failed: {:?}\n{script}", d.errors);
    let after = run_ok(&s, "SELECT p.Id, p.Name, p.Score, c.Id, c.Amount, CONVERT(varchar(20), c.Data, 1), CONVERT(varchar(30), c.At, 126), CONVERT(varchar(30), c.Ratio, 3), c.Code FROM querydesk.GsParent p JOIN querydesk.GsChild c ON c.ParentId = p.Id ORDER BY c.Id").sets[0].clone();
    assert_eq!(before.rows, after.rows, "data survives the round trip");
    let fk = run_ok(&s, "SELECT delete_referential_action_desc FROM sys.foreign_keys WHERE name = N'FK_qd_GsChild_Parent'");
    assert_eq!(fk.sets[0].cell(0, 0), "CASCADE");
    run_ok(&s, cleanup);
}

#[test]
#[ignore]
fn live_import_export_and_sqlcmd() {
    use crate::transfer::*;
    let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
    let db = std::env::var("QD_LIVE_DB").unwrap_or_else(|_| "master".into());
    let s = connect(&info, Some(db.clone()));
    run_ok(&s, "IF OBJECT_ID(N'querydesk.ImportTest') IS NOT NULL DROP TABLE querydesk.ImportTest;");
    let mut imp = Import::new(&db, None);
    let mut csv = String::from("Id;Name;Price;Day;Zip\n");
    for i in 1..=1203 {
        csv.push_str(&format!("{i};\"Item {i}; \"\"special\"\"\";{},{:02};2024-02-{:02};0{}\n", i, i % 100, i % 28 + 1, 1000 + i));
    }
    imp.load_text(csv, "ImportTest");
    imp.schema = "querydesk".into();
    let types: Vec<String> = imp.cols.iter().map(|c| c.ty.clone()).collect();
    assert_eq!(types, vec!["int", "nvarchar(50)", "decimal(6, 2)", "date", "nvarchar(10)"]);
    let stmts = imp.statements().unwrap();
    let d = exec(&s, 910, stmts, 10);
    assert!(d.errors.is_empty(), "{:?}", d.errors);
    let c = run_ok(&s, "SELECT COUNT(*), SUM(Price), MAX(Name), MIN(Zip) FROM querydesk.ImportTest");
    eprintln!("imported: {:?}", c.sets[0].rows[0]);
    assert_eq!(c.sets[0].cell(0, 0), "1203");
    assert!(c.sets[0].cell(0, 2).contains("\"special\""));
    assert_eq!(c.sets[0].cell(0, 3), "01001", "leading zeros kept");

    let mut ex = Export::new(&db, Some("querydesk.ImportTest"));
    ex.delim = ';';
    let set = exec(&s, 911, vec![ex.source_sql().unwrap()], usize::MAX).sets.remove(0);
    let text = write_delimited(&set, ';', true);
    let back = parse_delimited(&text, ';');
    assert_eq!(back.len(), 1204);
    assert_eq!(back[1][1], "Item 1; \"special\"");

    // SQLCMD: variables, GO n and a include-free script, run batch by batch like the editor does.
    let script = ":setvar T querydesk.ImportTest\n:on error exit\nDELETE FROM $(T) WHERE Id > 3\nGO\nINSERT $(T) (Id, Name) VALUES (99, N'$(T)')\nGO 2\nSELECT COUNT(*) FROM $(T)\nGO\n";
    let items = crate::sqlcmd::prepare(script, None, &|_| None, &|_| Err("no files".into())).unwrap();
    let mut last = None;
    for it in items {
        if let crate::sqlcmd::Item::Sql(b) = it {
            let d = exec(&s, 912, vec![b], 10);
            assert!(d.errors.is_empty(), "{:?}", d.errors);
            last = d.sets.into_iter().next();
        }
    }
    assert_eq!(last.unwrap().cell(0, 0), "5");
    run_ok(&s, "DROP TABLE querydesk.ImportTest;");
}

/// The whole SQLCMD path through a real query window: :setvar, :connect, !!, :on error exit.
#[test]
#[ignore]
fn live_sqlcmd_query_window() {
    use crate::app::{App, RunKind, TabConn};
    let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
    let ctx = eframe::egui::Context::default();
    let mut app = App::blank(&ctx, None);
    let text = format!(
        ":setvar Who \"live check\"\nSELECT N'$(Who)' AS greeting\nGO\n!! echo from-shell\n:connect {}\nSELECT @@SERVERNAME AS other\nGO\n:on error exit\nSELECT 1/0\nGO\nSELECT N'never'\n",
        info.server
    );
    app.new_query(&ctx, None, None, text, None, false);
    {
        let t = app.tab_mut().unwrap();
        t.session = Some(connect(&info, None));
        t.info = Some(info.clone());
        t.conn = TabConn::Ready;
        t.sqlcmd = true;
    }
    app.execute(&ctx, RunKind::Normal);
    let start = std::time::Instant::now();
    while app.tab().unwrap().running.is_some() {
        assert!(start.elapsed().as_secs() < 90, "SQLCMD run did not finish");
        std::thread::sleep(std::time::Duration::from_millis(50));
        app.poll_docs(&ctx);
    }
    let t = app.tab().unwrap();
    let msgs: Vec<String> = t.messages.iter().map(|m| format!("{}{}", if m.error { "ERR " } else { "" }, m.text)).collect();
    eprintln!("{}", msgs.join("\n"));
    assert_eq!(t.results.len(), 2, "greeting and the :connect result; nothing after the error");
    assert_eq!(t.results[0].cell(0, 0), "live check");
    assert!(msgs.iter().any(|m| m == "from-shell"));
    assert!(msgs.iter().any(|m| m.starts_with("Connected to ")));
    assert!(msgs.iter().any(|m| m.contains("Divide by zero")));
    assert_eq!(t.last_ok, Some(false));
    assert!(t.alt.is_none() && !t.sq_active);
}
