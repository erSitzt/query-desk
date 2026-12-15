//! Scripts the app writes for you: CREATE/ALTER/DROP, Execute, Back Up, templates.

use crate::app::ScriptJob;
use crate::db::{lit, quote, AuthKind, ConnInfo, Encrypt, ResultSet};
use crate::explorer;

pub fn build_script(job: &ScriptJob, set: &ResultSet) -> (String, String, String, bool) {
    match job {
        ScriptJob::CreateTable { db, schema, name } => {
            let cols = explorer::parse_columns(set);
            (db.clone(), explorer::create_table_script(db, schema, name, &cols), format!("{schema}.{name}.sql"), false)
        }
        ScriptJob::SelectTop { db, schema, name, run } => {
            let cols = explorer::parse_columns(set);
            let list = if cols.is_empty() {
                "*".to_string()
            } else {
                cols.iter().map(|c| quote(&c.name)).collect::<Vec<_>>().join("\n      ,")
            };
            let top = if *run { "TOP (1000) " } else { "" };
            let head = if *run { "/****** Script for SelectTopNRows command ******/\n" } else { "" };
            let text = format!("{head}SELECT {top}{list}\n  FROM {}.{}.{}\n", quote(db), quote(schema), quote(name));
            (db.clone(), text, format!("{schema}.{name}.sql"), *run)
        }
        ScriptJob::Definition { db, schema, name, alter } => {
            let def = set.rows.first().and_then(|r| r.first().cloned().flatten());
            let body = match def {
                Some(d) if *alter => replace_first_create(&d),
                Some(d) => d,
                None => "-- The definition is not available (it may be encrypted, or you lack VIEW DEFINITION permission).\n".into(),
            };
            let text = format!("USE {}\nGO\n\nSET ANSI_NULLS ON\nGO\n\nSET QUOTED_IDENTIFIER ON\nGO\n\n{}\nGO\n", quote(db), body.trim_end());
            (db.clone(), text, format!("{schema}.{name}.sql"), false)
        }
        ScriptJob::ExecProc { db, schema, name } => {
            let params = explorer::parse_params(set);
            let mut text = format!("USE {}\nGO\n\nDECLARE @return_value int\n", quote(db));
            let outs: Vec<_> = params.iter().filter(|p| p.output && !p.name.is_empty()).collect();
            for p in &outs {
                text.push_str(&format!("DECLARE {} {}\n", p.name, p.type_text));
            }
            text.push_str(&format!("\nEXEC @return_value = {}.{}", quote(schema), quote(name)));
            let args: Vec<String> = params
                .iter()
                .filter(|p| !p.name.is_empty())
                .map(|p| if p.output { format!("\t\t{0} = {0} OUTPUT", p.name) } else { format!("\t\t{} = NULL", p.name) })
                .collect();
            if !args.is_empty() {
                text.push('\n');
                text.push_str(&args.join(",\n"));
            }
            text.push_str("\n\n");
            for p in &outs {
                text.push_str(&format!("SELECT {0} AS N'{0}'\n", p.name));
            }
            text.push_str("SELECT 'Return Value' = @return_value\nGO\n");
            (db.clone(), text, format!("{schema}.{name}.sql"), false)
        }
    }
}

pub fn replace_first_create(def: &str) -> String {
    let up = def.to_uppercase();
    let mut from = 0;
    while let Some(pos) = up[from..].find("CREATE") {
        let p = from + pos;
        let before_ok = p == 0 || !up.as_bytes()[p - 1].is_ascii_alphanumeric();
        let after_ok = up.as_bytes().get(p + 6).is_none_or(|c| !c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            let mut s = def.to_string();
            s.replace_range(p..p + 6, "ALTER");
            if s[p..].to_uppercase().starts_with("ALTER OR ALTER") {
                s.replace_range(p..p + 14, "ALTER");
            }
            return s;
        }
        from = p + 6;
    }
    def.to_string()
}

pub fn backup(db: &str) -> String {
    format!(
        "-- Full backup of {q} to the server's default backup folder.\n\
         -- Review the options, then press Execute.\n\
         DECLARE @dir nvarchar(4000) = CAST(SERVERPROPERTY('InstanceDefaultBackupPath') AS nvarchar(4000));\n\
         DECLARE @sep nchar(1) = CASE WHEN @dir LIKE N'%/%' THEN N'/' ELSE N'\\' END;\n\
         DECLARE @file nvarchar(4000) = @dir + @sep + {base} + N'_' + FORMAT(SYSDATETIME(), 'yyyyMMdd_HHmmss') + N'.bak';\n\n\
         BACKUP DATABASE {q}\n  TO DISK = @file\n  WITH COPY_ONLY, COMPRESSION, CHECKSUM, NAME = {name}, STATS = 10;\n\n\
         SELECT @file AS [Backup file];\nGO\n",
        q = quote(db),
        base = lit(db),
        name = lit(&format!("{db}-Full Database Backup"))
    )
}

pub fn restore(db: Option<&str>) -> String {
    let target = db.unwrap_or("NewDatabase");
    format!(
        "-- Restore a database from a backup file on the SQL Server machine.\n\
         -- 1) Set the path, 2) run the FILELISTONLY line to see the logical file names,\n\
         -- 3) adjust the MOVE lines, then run the RESTORE.\n\
         DECLARE @file nvarchar(4000) = N'/var/opt/mssql/data/{target}.bak';\n\n\
         RESTORE FILELISTONLY FROM DISK = @file;\n\n\
         /*\nRESTORE DATABASE {q}\n  FROM DISK = @file\n  WITH MOVE N'{target}' TO N'/var/opt/mssql/data/{target}.mdf',\n       \
         MOVE N'{target}_log' TO N'/var/opt/mssql/data/{target}_log.ldf',\n       REPLACE, RECOVERY, STATS = 10;\n*/\nGO\n",
        q = quote(target)
    )
}

pub fn set_online(db: &str, online: bool) -> String {
    if online {
        format!("ALTER DATABASE {} SET ONLINE;\nGO\n", quote(db))
    } else {
        format!("-- Disconnects other users and rolls back their open transactions.\nALTER DATABASE {} SET OFFLINE WITH ROLLBACK IMMEDIATE;\nGO\n", quote(db))
    }
}

pub fn new_database() -> String {
    "CREATE DATABASE [NewDatabase];\nGO\n\n-- Optional settings:\n-- ALTER DATABASE [NewDatabase] SET RECOVERY SIMPLE;\n-- ALTER DATABASE [NewDatabase] SET READ_COMMITTED_SNAPSHOT ON;\nGO\n".into()
}

pub fn new_table(db: &str) -> String {
    format!(
        "USE {}\nGO\n\nCREATE TABLE [dbo].[NewTable]\n(\n\t[Id] int IDENTITY(1,1) NOT NULL,\n\t[Name] nvarchar(100) NOT NULL,\n\t\
         [CreatedAt] datetime2(3) NOT NULL CONSTRAINT [DF_NewTable_CreatedAt] DEFAULT (SYSUTCDATETIME()),\n\t\
         CONSTRAINT [PK_NewTable] PRIMARY KEY CLUSTERED ([Id] ASC)\n);\nGO\n",
        quote(db)
    )
}

pub fn new_view(db: &str) -> String {
    format!("USE {}\nGO\n\nCREATE VIEW [dbo].[NewView]\nAS\nSELECT 1 AS [Column1];\nGO\n", quote(db))
}

pub fn new_proc(db: &str) -> String {
    format!(
        "USE {}\nGO\n\nCREATE PROCEDURE [dbo].[NewProcedure]\n\t@Param1 int = 0\nAS\nBEGIN\n\tSET NOCOUNT ON;\n\n\tSELECT @Param1 AS [Param1];\nEND\nGO\n",
        quote(db)
    )
}

pub fn start_job(name: &str) -> String {
    format!("EXEC msdb.dbo.sp_start_job @job_name = {}", lit(name))
}

pub fn job_history(name: &str) -> String {
    format!(
        "SELECT TOP (200)\n       msdb.dbo.agent_datetime(h.run_date, h.run_time) AS [Run At],\n       h.step_id AS [Step], h.step_name AS [Step Name],\n       \
         CASE h.run_status WHEN 0 THEN 'Failed' WHEN 1 THEN 'Succeeded' WHEN 2 THEN 'Retry' WHEN 3 THEN 'Canceled' ELSE 'In Progress' END AS [Status],\n       \
         STUFF(STUFF(RIGHT('000000' + CAST(h.run_duration AS varchar(6)), 6), 5, 0, ':'), 3, 0, ':') AS [Duration],\n       h.message AS [Message]\n  \
         FROM msdb.dbo.sysjobhistory h\n  JOIN msdb.dbo.sysjobs j ON j.job_id = h.job_id\n WHERE j.name = {}\n ORDER BY h.instance_id DESC;\n",
        lit(name)
    )
}

/// Fill a ConnInfo from an ADO.NET style connection string.
pub fn apply_conn_string(s: &str, info: &mut ConnInfo) -> Result<(), String> {
    let mut any = false;
    for part in s.split(';') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let key: String = k.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        let v = v.trim().trim_matches('"').trim_matches('\'').trim_matches('{').trim_matches('}').to_string();
        let yes = matches!(v.to_lowercase().as_str(), "true" | "yes" | "mandatory" | "1" | "sspi");
        match key.as_str() {
            "server" | "datasource" | "address" | "addr" | "networkaddress" => info.server = v,
            "database" | "initialcatalog" => info.database = v,
            "userid" | "uid" | "user" => {
                info.user = v;
                if info.auth != AuthKind::Windows {
                    info.auth = AuthKind::SqlLogin;
                }
            }
            "password" | "pwd" => info.secret = v,
            "integratedsecurity" | "trustedconnection" => {
                if yes {
                    info.auth = AuthKind::Windows;
                }
            }
            "encrypt" => {
                info.encrypt = if v.eq_ignore_ascii_case("strict") {
                    Encrypt::Strict
                } else if yes {
                    Encrypt::Mandatory
                } else {
                    Encrypt::Optional
                }
            }
            "trustservercertificate" => info.trust_cert = yes,
            "connecttimeout" | "connectiontimeout" | "timeout" => info.timeout_secs = v.parse().unwrap_or(15),
            _ => continue,
        }
        any = true;
    }
    if any { Ok(()) } else { Err("No recognised settings in that connection string.".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conn_string() {
        let mut i = ConnInfo::default();
        apply_conn_string("Server=tcp:db.example.com,1433;Initial Catalog=Sales;User ID=dev;Password=x;Encrypt=True;TrustServerCertificate=False", &mut i).unwrap();
        assert_eq!(i.server, "tcp:db.example.com,1433");
        assert_eq!(i.database, "Sales");
        assert_eq!(i.user, "dev");
        assert!(!i.trust_cert);
    }
    #[test]
    fn alter() {
        assert!(replace_first_create("-- x\nCREATE PROCEDURE a AS SELECT 1").contains("ALTER PROCEDURE"));
        assert!(replace_first_create("CREATE OR ALTER VIEW v AS SELECT 1").starts_with("ALTER VIEW"));
    }
}
