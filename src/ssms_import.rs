//! Bring server lists over from SSMS on Windows:
//! - a Registered Servers export (.regsrvr) or the RegSrvr.xml file, with its groups;
//! - the recent-connections list in UserSettings.xml.
//! Saved passwords in those files are encrypted for the Windows account, so they are never read.

use roxmltree::{Document, Node};

use crate::db::{AuthKind, ConnInfo, Encrypt};
use crate::registry::Registered;
use crate::scripts::apply_conn_string;

/// What a file gave us.
#[derive(Debug, Default)]
pub struct Imported {
    pub servers: Vec<Registered>,
    /// Entries that were skipped (other server types such as Analysis Services).
    pub skipped: usize,
}

fn local(n: &Node) -> String {
    n.tag_name().name().to_string()
}

fn child_text(n: &Node, name: &str) -> Option<String> {
    n.children().find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case(name)).and_then(|c| c.text()).map(|t| t.trim().to_string())
}

fn descendant_text(n: &Node, name: &str) -> Option<String> {
    n.descendants()
        .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case(name))
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// "/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup/ServerGroup/Prod/ServerGroup/EU" -> "Prod/EU"
pub fn group_from_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let start = parts.iter().position(|p| p.eq_ignore_ascii_case("DatabaseEngineServerGroup")).map(|i| i + 1).unwrap_or(parts.len());
    let mut out = Vec::new();
    let mut i = start;
    while i < parts.len() {
        if parts[i].eq_ignore_ascii_case("ServerGroup") && i + 1 < parts.len() {
            out.push(unescape_segment(parts[i + 1]));
            i += 2;
        } else if parts[i].eq_ignore_ascii_case("RegisteredServer") {
            break;
        } else {
            i += 1;
        }
    }
    out.join("/")
}

/// Path segments are URL-style escaped ("My%20Group").
fn unescape_segment(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).replace('\'', "")
}

fn info_from(server: &str, conn: Option<&str>) -> ConnInfo {
    // SSMS writes "encrypt=False" for most older entries; Optional keeps those servers reachable.
    let mut info = ConnInfo { server: server.to_string(), user: String::new(), encrypt: Encrypt::Optional, trust_cert: true, ..Default::default() };
    if let Some(cs) = conn {
        let _ = apply_conn_string(cs, &mut info);
        let l = cs.to_lowercase();
        if l.contains("authentication=activedirectoryintegrated") {
            info.auth = AuthKind::Integrated;
        }
        if !l.contains("user id") && !l.contains("uid=") && !l.contains("integrated security") && !l.contains("trusted_connection") {
            info.auth = AuthKind::Windows;
        }
    } else {
        info.auth = AuthKind::Windows;
    }
    if !server.is_empty() {
        info.server = server.to_string();
    }
    info.secret.clear();
    info
}

/// A Registered Servers export / RegSrvr.xml.
fn parse_registered(doc: &Document) -> Imported {
    let mut out = Imported::default();
    for n in doc.descendants().filter(|n| n.is_element() && local(n) == "RegisteredServer") {
        // Skip the schema definitions part of the file (elements without a server name).
        let Some(server) = child_text(&n, "ServerName").filter(|s| !s.is_empty()) else { continue };
        if let Some(t) = child_text(&n, "ServerType") {
            if !t.eq_ignore_ascii_case("DatabaseEngine") {
                out.skipped += 1;
                continue;
            }
        }
        let conn = child_text(&n, "ConnectionStringWithEncryptedPassword").or_else(|| child_text(&n, "ConnectionString"));
        // The group comes from the parent reference, or from the document alias around this entry.
        let parent_uri = n
            .children()
            .find(|c| c.is_element() && local(c) == "Parent")
            .and_then(|p| p.descendants().find(|d| d.is_element() && local(d) == "Uri"))
            .and_then(|u| u.text())
            .map(str::to_string);
        let alias = n
            .ancestors()
            .find(|a| a.is_element() && local(a) == "document")
            .and_then(|d| d.descendants().find(|x| x.is_element() && local(x) == "alias"))
            .and_then(|a| a.text())
            .map(str::to_string);
        let group = parent_uri.or(alias).map(|p| group_from_path(&p)).unwrap_or_default();
        let info = info_from(&server, conn.as_deref());
        out.servers.push(Registered { group, info, save_password: false });
    }
    out
}

/// The recent-connections list in SSMS's UserSettings.xml.
fn parse_user_settings(doc: &Document) -> Imported {
    let mut out = Imported::default();
    for n in doc.descendants().filter(|n| n.is_element() && local(n) == "ServerConnectionItem") {
        let Some(server) = child_text(&n, "Instance").filter(|s| !s.is_empty()) else { continue };
        let user = descendant_text(&n, "UserName").unwrap_or_default();
        // 0 = Windows Authentication, 1 = SQL Server Authentication (others are Entra variants).
        let method = child_text(&n, "AuthenticationMethod").and_then(|m| m.parse::<i32>().ok()).unwrap_or(0);
        let mut info = info_from(&server, None);
        match method {
            1 => {
                info.auth = AuthKind::SqlLogin;
                info.user = user;
            }
            0 => {
                info.auth = AuthKind::Windows;
                info.user = user;
            }
            _ => {
                info.auth = AuthKind::EntraToken;
                info.user = user;
            }
        }
        if let Some(db) = descendant_text(&n, "Database").filter(|d| !d.starts_with('<')) {
            info.database = db;
        }
        if !out.servers.iter().any(|r: &Registered| r.same_server(&info)) {
            out.servers.push(Registered { group: "From SSMS (recent)".into(), info, save_password: false });
        }
    }
    out
}

/// Read any of the supported SSMS files.
pub fn parse(text: &str) -> Result<Imported, String> {
    let text = text.trim_start_matches('\u{feff}');
    let doc = Document::parse_with_options(text, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() })
        .map_err(|e| format!("This file isn't readable XML: {e}"))?;
    let mut got = parse_registered(&doc);
    if got.servers.is_empty() {
        got = parse_user_settings(&doc);
    }
    if got.servers.is_empty() {
        return Err("No SQL Server entries found. In SSMS: View › Registered Servers, right-click “Database Engine” › Tasks › Export…, then import that .regsrvr file here.".into());
    }
    Ok(got)
}

/// Read a file from disk (SSMS saves UTF-8 or UTF-16).
pub fn parse_file(path: &std::path::Path) -> Result<Imported, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not open the file: {e}"))?;
    parse(&crate::app::decode_text(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shaped like an SSMS Registered Servers export (written for this test).
    const REGSRVR: &str = r#"<?xml version="1.0"?>
<model xmlns="http://schemas.serviceml.org/smlif/2007/02">
  <identity><name>urn:uuid:96fe1236-abf6-4a57-b54d-e9baab394fd1</name><baseURI>http://documentcollection/</baseURI></identity>
  <instances>
    <document>
      <docinfo><aliases><alias>/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup/ServerGroup/Production/RegisteredServer/sql-prod-01</alias></aliases></docinfo>
      <data>
        <RegisteredServers:RegisteredServer xmlns:RegisteredServers="http://schemas.microsoft.com/sqlserver/RegisteredServers/2007/08" xmlns:sfc="http://schemas.microsoft.com/sqlserver/sfc/serialization/2007/08" xmlns:sml="http://schemas.serviceml.org/sml/2007/02">
          <RegisteredServers:Parent><sfc:Reference sml:ref="true"><sml:Uri>/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup/ServerGroup/Production</sml:Uri></sfc:Reference></RegisteredServers:Parent>
          <RegisteredServers:Name type="string">sql-prod-01</RegisteredServers:Name>
          <RegisteredServers:ServerName type="string">sql-prod-01.corp.example</RegisteredServers:ServerName>
          <RegisteredServers:ConnectionStringWithEncryptedPassword type="string">data source=sql-prod-01.corp.example;integrated security=True;pooling=False;multipleactiveresultsets=False;connect timeout=30;encrypt=False;trustservercertificate=False;packet size=4096</RegisteredServers:ConnectionStringWithEncryptedPassword>
          <RegisteredServers:ServerType type="ServerType">DatabaseEngine</RegisteredServers:ServerType>
        </RegisteredServers:RegisteredServer>
      </data>
    </document>
    <document>
      <docinfo><aliases><alias>/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup/ServerGroup/Test%20Servers/ServerGroup/EU/RegisteredServer/sql-test</alias></aliases></docinfo>
      <data>
        <RegisteredServers:RegisteredServer xmlns:RegisteredServers="http://schemas.microsoft.com/sqlserver/RegisteredServers/2007/08">
          <RegisteredServers:Name type="string">sql-test</RegisteredServers:Name>
          <RegisteredServers:ServerName type="string">sql-test\INST1</RegisteredServers:ServerName>
          <RegisteredServers:ConnectionStringWithEncryptedPassword type="string">data source=sql-test\INST1;user id=app_reader;password=AQAAANCMnd8BFdERjHoAwE;initial catalog=Sales;encrypt=True;trustservercertificate=True</RegisteredServers:ConnectionStringWithEncryptedPassword>
          <RegisteredServers:ServerType type="ServerType">DatabaseEngine</RegisteredServers:ServerType>
        </RegisteredServers:RegisteredServer>
      </data>
    </document>
    <document>
      <data>
        <RegisteredServers:RegisteredServer xmlns:RegisteredServers="http://schemas.microsoft.com/sqlserver/RegisteredServers/2007/08">
          <RegisteredServers:ServerName type="string">olap01</RegisteredServers:ServerName>
          <RegisteredServers:ServerType type="ServerType">AnalysisServices</RegisteredServers:ServerType>
        </RegisteredServers:RegisteredServer>
      </data>
    </document>
  </instances>
</model>"#;

    #[test]
    fn reads_registered_servers_with_groups() {
        let got = parse(REGSRVR).unwrap();
        assert_eq!(got.servers.len(), 2);
        assert_eq!(got.skipped, 1);
        let a = &got.servers[0];
        assert_eq!(a.group, "Production");
        assert_eq!(a.info.server, "sql-prod-01.corp.example");
        assert_eq!(a.info.auth, AuthKind::Windows);
        assert_eq!(a.info.encrypt, Encrypt::Optional);
        let b = &got.servers[1];
        assert_eq!(b.group, "Test Servers/EU");
        assert_eq!(b.info.server, "sql-test\\INST1");
        assert_eq!(b.info.auth, AuthKind::SqlLogin);
        assert_eq!(b.info.user, "app_reader");
        assert_eq!(b.info.database, "Sales");
        assert!(b.info.secret.is_empty(), "encrypted passwords are never kept");
    }

    #[test]
    fn reads_recent_connections_from_user_settings() {
        let xml = r#"<?xml version="1.0" encoding="utf-16"?>
<SqlStudio><SSMS><ConnectionOptions><ServerTypes><Element><Key>8c91a03d-f9b4-46c0-a305-b5dcc79ff907</Key><Value><ServerTypeItem><Servers>
  <Element><Time>1</Time><Item><ServerConnectionItem><Instance>srv-a.corp.example</Instance><AuthenticationMethod>0</AuthenticationMethod>
    <Connections><Element><Item><ServerConnectionSettings><UserName>CORP\anna</UserName><Database>&lt;default&gt;</Database></ServerConnectionSettings></Item></Element></Connections>
  </ServerConnectionItem></Item></Element>
  <Element><Time>2</Time><Item><ServerConnectionItem><Instance>srv-b,1533</Instance><AuthenticationMethod>1</AuthenticationMethod>
    <Connections><Element><Item><ServerConnectionSettings><UserName>sa</UserName><Database>Sales</Database></ServerConnectionSettings></Item></Element></Connections>
  </ServerConnectionItem></Item></Element>
</Servers></ServerTypeItem></Value></Element></ServerTypes></ConnectionOptions></SSMS></SqlStudio>"#;
        let got = parse(xml).unwrap();
        assert_eq!(got.servers.len(), 2);
        assert_eq!(got.servers[0].info.auth, AuthKind::Windows);
        assert_eq!(got.servers[0].info.user, "CORP\\anna");
        assert_eq!(got.servers[0].info.database, "");
        assert_eq!(got.servers[1].info.server, "srv-b,1533");
        assert_eq!(got.servers[1].info.auth, AuthKind::SqlLogin);
        assert_eq!(got.servers[1].info.database, "Sales");
    }

    #[test]
    fn explains_unknown_files() {
        assert!(parse("<root/>").unwrap_err().contains("Export"));
        assert!(parse("not xml").is_err());
    }

    #[test]
    fn group_paths() {
        assert_eq!(group_from_path("/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup"), "");
        assert_eq!(group_from_path("/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup/ServerGroup/A%20B/ServerGroup/C/RegisteredServer/x"), "A B/C");
    }
}
