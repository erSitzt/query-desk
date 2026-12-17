//! Talking to SQL Server. Every session (the object explorer and each query tab)
//! owns its own connection on its own background thread, like the original tool.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures_util::{FutureExt, TryStreamExt};

/// Start of the message for an internal error while reading results.
const INTERNAL: &str = "Query Desk could not read this result (internal error). The window will reconnect when you run again. Details: ";
use serde::{Deserialize, Serialize};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSql, QueryItem};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

/// How the app signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthKind {
    SqlLogin,
    /// Windows account typed in as DOMAIN\user + password (NTLM).
    Windows,
    /// Single sign-on: the Kerberos ticket the Mac/Linux machine holds (kinit), or the logged-on Windows account.
    Integrated,
    EntraToken,
}

impl AuthKind {
    pub const ALL: [AuthKind; 4] = [AuthKind::Windows, AuthKind::SqlLogin, AuthKind::Integrated, AuthKind::EntraToken];
    pub fn label(self) -> &'static str {
        match self {
            AuthKind::SqlLogin => "SQL Server Authentication",
            AuthKind::Windows => "Windows Authentication",
            AuthKind::Integrated if cfg!(windows) => "Windows Authentication (current user)",
            AuthKind::Integrated => "Windows Authentication (Kerberos ticket)",
            AuthKind::EntraToken => "Microsoft Entra access token",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encrypt {
    Mandatory,
    Optional,
    Strict,
    Off,
}

impl Encrypt {
    pub fn label(self) -> &'static str {
        match self {
            Encrypt::Mandatory => "Mandatory",
            Encrypt::Optional => "Optional",
            Encrypt::Strict => "Strict (TDS 8.0)",
            Encrypt::Off => "Off (login only)",
        }
    }
}

/// Everything needed to open a connection. The secret is never saved to disk.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnInfo {
    pub server: String,
    pub auth: AuthKind,
    pub user: String,
    #[serde(skip)]
    pub secret: String,
    pub database: String,
    pub encrypt: Encrypt,
    pub trust_cert: bool,
    pub timeout_secs: u64,
}

impl Default for ConnInfo {
    fn default() -> Self {
        Self {
            server: "localhost".into(),
            auth: AuthKind::SqlLogin,
            user: "sa".into(),
            secret: String::new(),
            database: String::new(),
            encrypt: Encrypt::Mandatory,
            trust_cert: true,
            timeout_secs: 15,
        }
    }
}

impl ConnInfo {
    /// Display name for the server node: "server (user)".
    pub fn title(&self) -> String {
        match self.auth {
            AuthKind::SqlLogin => format!("{} (SQL Server - {})", self.server, self.user),
            AuthKind::Windows => format!("{} (Windows - {})", self.server, self.user),
            AuthKind::Integrated => format!("{} (Kerberos)", self.server),
            AuthKind::EntraToken => format!("{} (Entra)", self.server),
        }
    }

    fn to_config(&self, database: Option<&str>, app: &str) -> Result<Config, String> {
        let mut cfg = Config::new();
        // Accept "host", "host,port", "host:port", "host\instance", "tcp:host,port".
        let raw = self.server.trim().trim_start_matches("tcp:");
        let (hostpart, port) = if let Some((h, p)) = raw.rsplit_once(',') {
            (h.trim(), p.trim().parse::<u16>().ok())
        } else if let (Some((h, p)), false) = (raw.rsplit_once(':'), raw.contains('\\')) {
            match p.parse::<u16>() {
                Ok(p) => (h.trim(), Some(p)),
                Err(_) => (raw, None),
            }
        } else {
            (raw, None)
        };
        let (host, instance) = match hostpart.split_once('\\') {
            Some((h, i)) => (h, Some(i)),
            None => (hostpart, None),
        };
        let host = if host == "." || host.eq_ignore_ascii_case("(local)") { "localhost" } else { host };
        cfg.host(host);
        if let Some(p) = port {
            cfg.port(p);
        }
        if let Some(i) = instance {
            cfg.instance_name(i);
        }
        let db = database.map(str::to_string).unwrap_or_else(|| self.database.trim().to_string());
        if !db.is_empty() {
            cfg.database(db);
        }
        cfg.application_name(app);
        cfg.encryption(match self.encrypt {
            Encrypt::Mandatory => EncryptionLevel::Required,
            Encrypt::Optional => EncryptionLevel::On,
            Encrypt::Strict => EncryptionLevel::Strict,
            Encrypt::Off => EncryptionLevel::Off,
        });
        if self.trust_cert {
            cfg.trust_cert();
        }
        cfg.handshake_timeout(Some(Duration::from_secs(self.timeout_secs.max(1))));
        cfg.authentication(match self.auth {
            AuthKind::SqlLogin => AuthMethod::sql_server(&self.user, &self.secret),
            // DOMAIN\user, user@domain.com or a bare user name all work.
            AuthKind::Windows => AuthMethod::windows(self.user.trim(), &self.secret),
            #[cfg(any(feature = "kerberos", windows))]
            AuthKind::Integrated => AuthMethod::Integrated,
            #[cfg(not(any(feature = "kerberos", windows)))]
            AuthKind::Integrated => {
                return Err("Single sign-on with a Kerberos ticket isn't available in this build. Use Windows Authentication with DOMAIN\\user and password.".into())
            }
            AuthKind::EntraToken => AuthMethod::aad_token(self.secret.trim()),
        });
        Ok(cfg)
    }
}

type Conn = Client<Compat<TcpStream>>;

/// Where a connection attempt got to; used to explain failures in plain words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Settings,
    Lookup,
    Network,
    Instance,
    Handshake,
}

async fn open(info: &ConnInfo, database: Option<&str>, app: &str) -> Result<Conn, String> {
    open_staged(info, database, app).await.map_err(|(stage, raw)| explain(info, stage, &raw))
}

async fn open_staged(info: &ConnInfo, database: Option<&str>, app: &str) -> Result<Conn, (Stage, String)> {
    let mut config = info.to_config(database, app).map_err(|e| (Stage::Settings, e))?;
    let timeout = Duration::from_secs(info.timeout_secs.max(1));
    // Up to a couple of redirects (Azure SQL gateways route clients elsewhere).
    for _ in 0..3 {
        let tcp = if config_has_instance(&info.server) {
            use tiberius::SqlBrowser;
            tokio::time::timeout(timeout, TcpStream::connect_named(&config))
                .await
                .map_err(|_| (Stage::Instance, "timed out asking SQL Server Browser (UDP 1434) for the instance port".to_string()))?
                .map_err(|e| (Stage::Instance, e.to_string()))?
        } else {
            let addr = config.get_addr();
            let addrs: Vec<std::net::SocketAddr> = tokio::time::timeout(timeout, tokio::net::lookup_host(addr.clone()))
                .await
                .map_err(|_| (Stage::Lookup, format!("timed out looking up {addr}")))?
                .map_err(|e| (Stage::Lookup, format!("{addr}: {e}")))?
                .collect();
            if addrs.is_empty() {
                return Err((Stage::Lookup, format!("{addr}: no addresses")));
            }
            // Try every address (IPv4 and IPv6); keep the most useful error.
            let mut last = String::new();
            let mut stream = None;
            for a in &addrs {
                match tokio::time::timeout(timeout, TcpStream::connect(a)).await {
                    Ok(Ok(s)) => {
                        stream = Some(s);
                        break;
                    }
                    Ok(Err(e)) => last = format!("{a}: {e}"),
                    Err(_) => last = format!("{a}: timed out after {} s", timeout.as_secs()),
                }
            }
            stream.ok_or((Stage::Network, last))?
        };
        let _ = tcp.set_nodelay(true);
        // Ask the OS to keep the line alive and notice a dead one quickly.
        let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
        let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(&ka);
        match Client::connect(config.clone(), tcp.compat_write()).await {
            Ok(c) => return Ok(c),
            Err(tiberius::error::Error::Routing { host, port }) => {
                config.host(&host);
                config.port(port);
            }
            Err(e) => return Err((Stage::Handshake, format!("{e} [{e:?}]"))),
        }
    }
    Err((Stage::Handshake, "too many redirects from the server".into()))
}

/// Turn a raw failure into: what went wrong, what to try, and the technical details.
pub fn explain(info: &ConnInfo, stage: Stage, raw: &str) -> String {
    let l = raw.to_lowercase();
    let server = info.server.trim();
    let (what, tip) = match stage {
        Stage::Settings => ("The connection settings aren't usable.".to_string(), String::new()),
        Stage::Lookup => (
            format!("This computer can't find a server called \"{server}\"."),
            "Check the spelling. Company servers often need the full name (e.g. sql01.corp.example.com) and the company VPN to be connected.".to_string(),
        ),
        Stage::Instance => (
            format!("Couldn't find the named instance on \"{server}\"."),
            "Named instances (server\\instance) are looked up through SQL Server Browser on UDP port 1434, which firewalls and VPNs often block. Ask for the instance's TCP port and enter it as server,port instead (e.g. sql01,1433).".to_string(),
        ),
        Stage::Network if l.contains("refused") => (
            format!("\"{server}\" answered, but nothing is listening on that port."),
            "SQL Server normally uses port 1433. If it uses another port, enter server,port. TCP/IP may also be switched off in SQL Server Configuration Manager.".to_string(),
        ),
        Stage::Network if l.contains("no route") || l.contains("unreachable") || l.contains("os error 65") || l.contains("os error 51") => (
            format!("The system couldn't open a network path to \"{server}\"."),
            "Connect the company VPN if the server is on the office network. On recent macOS, also allow this app under System Settings › Privacy & Security › Local Network (apps started from another app can be blocked there).".to_string(),
        ),
        Stage::Network => (
            format!("No answer from \"{server}\"."),
            "A firewall or the VPN is usually the cause. Check that port 1433 (or the port you entered) is open from this computer.".to_string(),
        ),
        Stage::Handshake if l.contains("login failed") => {
            let hint = match info.auth {
                AuthKind::SqlLogin if info.user.contains('\\') || info.user.contains('@') => {
                    "That looks like a Windows account: choose Windows Authentication instead of SQL Server Authentication."
                }
                AuthKind::SqlLogin => "Check the login and password. The server must also allow SQL Server logins (mixed mode), which is often off on company servers.",
                AuthKind::Windows => "Check DOMAIN\\user and the password. If your company has turned off NTLM, use \"Windows Authentication (Kerberos ticket)\" instead.",
                AuthKind::Integrated => "The server rejected your Kerberos identity. Check that your Windows account has a login on this server.",
                AuthKind::EntraToken => "The token was rejected. Tokens expire after about an hour; get a fresh one for https://database.windows.net/.",
            };
            ("The server rejected the sign-in.".to_string(), hint.to_string())
        }
        Stage::Handshake if info.auth == AuthKind::Integrated && (l.contains("gss") || l.contains("kerberos") || l.contains("credential") || l.contains("ticket")) => (
            "Kerberos sign-in didn't work.".to_string(),
            "Get a ticket first: open Terminal and run  kinit you@COMPANY.DOMAIN  (or use Ticket Viewer), make sure the VPN is on, and use the server's full name (e.g. sql01.corp.example.com).".to_string(),
        ),
        Stage::Handshake if info.auth == AuthKind::Windows && (l.contains("ntlm") || l.contains("sspi") || l.contains("logon")) => (
            "Windows (NTLM) sign-in didn't work.".to_string(),
            "Check DOMAIN\\user and the password. If your company has turned off NTLM, use \"Windows Authentication (Kerberos ticket)\" instead.".to_string(),
        ),
        Stage::Handshake if l.contains("timed out") || l.contains("timeout") => (
            format!("\"{server}\" accepted the connection but stopped answering while signing in."),
            "Try a longer timeout, or Encrypt: Optional. If it's a named instance or a non-default port, check that you're on the right port.".to_string(),
        ),
        Stage::Handshake if l.contains("reset") || l.contains("unexpected eof") || l.contains("broken pipe") || l.contains("closed") => (
            format!("\"{server}\" hung up during the sign-in handshake."),
            "Usually an encryption mismatch: try Encrypt: Optional (or Mandatory if it was Optional), and don't use Strict unless the server is SQL Server 2022+ set up for it. Also check this is really a SQL Server port.".to_string(),
        ),
        Stage::Handshake if l.contains("tls") || l.contains("ssl") || l.contains("certificate") || l.contains("handshake") || l.contains("-98") || l.contains("encrypt") => (
            "The secure (encrypted) connection couldn't be set up.".to_string(),
            "Tick \"Trust server certificate\" (needed for servers using their own self-signed certificate) and try Encrypt: Optional. Please send the Technical details if it still fails.".to_string(),
        ),
        Stage::Handshake => ("The server refused the connection while signing in.".to_string(), String::new()),
    };
    let mut out = what;
    if !tip.is_empty() {
        out.push_str("\n\n");
        out.push_str(&tip);
    }
    out.push_str("\n\nDetails: ");
    out.push_str(raw);
    out
}

fn config_has_instance(server: &str) -> bool {
    server.contains('\\') && !server.contains(',')
}

/// What the UI asks a session to do.
pub enum Cmd {
    /// Run batches (already split at GO). `id` tags the replies.
    Run { id: u64, batches: Vec<String>, max_rows: usize },
    /// Stop the running request.
    Cancel,
}

/// One grid of results.
#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub truncated: bool,
}

impl ResultSet {
    /// An execution plan the server sent as a one-column XML result.
    pub fn is_plan(&self) -> bool {
        self.columns.len() == 1 && self.columns[0].contains("Showplan")
    }
    /// Text of one cell ("" for NULL or out of range).
    pub fn cell(&self, row: usize, col: usize) -> &str {
        self.rows.get(row).and_then(|r| r.get(col)).and_then(|v| v.as_deref()).unwrap_or("")
    }
}

/// What a session reports back.
pub enum Reply {
    Connected { version: String, database: String, login: String, spid: i64 },
    ConnectFailed(String),
    Results { id: u64, set: ResultSet },
    Message { id: u64, text: String, error: bool },
    Finished { id: u64, elapsed: Duration, database: String, ok: bool },
    Lost(String),
}

pub struct Session {
    tx: tokio::sync::mpsc::UnboundedSender<Cmd>,
    pub rx: mpsc::Receiver<Reply>,
}

impl Session {
    /// Start a session on its own thread. Replies wake the UI through `wake`.
    pub fn start(info: ConnInfo, database: Option<String>, app: &'static str, wake: impl Fn() + Send + 'static) -> Self {
        let (tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
        let (reply_tx, rx) = mpsc::channel::<Reply>();
        std::thread::Builder::new()
            .name("sql-session".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let wake = std::sync::Arc::new(wake);
                let panic_tx = reply_tx.clone();
                let panic_wake = wake.clone();
                let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = reply_tx.send(Reply::ConnectFailed(e.to_string()));
                        wake();
                        return;
                    }
                };
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.block_on(async move {
                    let send = |r: Reply| {
                        let _ = reply_tx.send(r);
                        wake();
                    };
                    let mut client = match open(&info, database.as_deref(), app).await {
                        Ok(c) => c,
                        Err(e) => {
                            send(Reply::ConnectFailed(e));
                            return;
                        }
                    };
                    let (version, db, login, spid) = describe(&mut client).await;
                    let mut last_db = db.clone();
                    send(Reply::Connected { version, database: db, login, spid });
                    let mut client = Some(client);

                    // Requests that arrive while a query runs wait here instead of being lost.
                    let mut queued: std::collections::VecDeque<Cmd> = std::collections::VecDeque::new();
                    loop {
                        let cmd = match queued.pop_front() {
                            Some(c) => c,
                            None => tokio::select! {
                                c = cmd_rx.recv() => match c {
                                    Some(c) => c,
                                    None => break,
                                },
                                _ = tokio::time::sleep(KEEPALIVE) => {
                                    // Idle: keep the connection warm so firewalls and the server don't drop it.
                                    let alive = match client.as_mut() {
                                        Some(c) => ping(c).await,
                                        None => false,
                                    };
                                    if !alive {
                                        client = reopen(&info, &last_db, database.as_deref(), app).await.ok();
                                    }
                                    continue;
                                }
                            },
                        };
                        let Cmd::Run { id, batches, max_rows } = cmd else { continue };
                        let start = Instant::now();
                        if client.is_none() {
                            client = reopen(&info, &last_db, database.as_deref(), app).await.ok();
                        }
                        let mut retried = false;
                        loop {
                            let Some(c) = client.as_mut() else {
                                let e = "The connection to the server was lost and could not be re-established. Check the network or VPN, then try again.".to_string();
                                send(Reply::Message { id, text: e.clone(), error: true });
                                send(Reply::Finished { id, elapsed: start.elapsed(), database: String::new(), ok: false });
                                send(Reply::Lost(e));
                                return;
                            };
                            let sent_any = std::cell::Cell::new(false);
                            let tracked = |r: Reply| {
                                sent_any.set(true);
                                send(r);
                            };
                            let mut ok = true;
                            let mut cancelled = false;
                            let mut lost: Option<(usize, String)> = None;
                            for (bi, batch) in batches.iter().enumerate() {
                                // An internal error while reading rows ends this connection, not the app.
                                let fut = std::panic::AssertUnwindSafe(run_batch(c, batch, max_rows, id, &tracked)).catch_unwind();
                                let outcome = tokio::select! {
                                    r = fut => Some(r.unwrap_or_else(|p| Err(format!("{INTERNAL}{}", crate::crash::panic_text(&*p))))),
                                    c = wait_cancel(&mut cmd_rx, &mut queued) => { let _ = c; None }
                                };
                                match outcome {
                                    Some(Ok(())) => {}
                                    Some(Err(e)) if is_connection_error(&e) || e.starts_with(INTERNAL) => {
                                        lost = Some((bi, e));
                                        break;
                                    }
                                    Some(Err(e)) => {
                                        ok = false;
                                        let line = if batches.len() > 1 { format!(" (batch {})", bi + 1) } else { String::new() };
                                        tracked(Reply::Message { id, text: format!("{e}{line}"), error: true });
                                    }
                                    None => {
                                        cancelled = true;
                                        let _ = c.cancel_query().await;
                                        break;
                                    }
                                }
                            }
                            if let Some((bi, e)) = lost {
                                // Dropped while idle: nothing ran yet, so reconnect and run it again.
                                if !retried && bi == 0 && !sent_any.get() && !e.starts_with(INTERNAL) {
                                    retried = true;
                                    client = reopen(&info, &last_db, database.as_deref(), app).await.ok();
                                    if client.is_some() {
                                        send(Reply::Message { id, text: "The idle connection had been closed by the network or server; reconnected.".into(), error: false });
                                        continue;
                                    }
                                }
                                let line = if batches.len() > 1 { format!(" (batch {})", bi + 1) } else { String::new() };
                                send(Reply::Message { id, text: format!("{e}{line}"), error: true });
                                send(Reply::Finished { id, elapsed: start.elapsed(), database: String::new(), ok: false });
                                send(Reply::Lost(e));
                                return;
                            }
                            if cancelled {
                                ok = false;
                                send(Reply::Message { id, text: "Query was cancelled by user.".into(), error: true });
                            }
                            let db = current_db(c).await.unwrap_or_default();
                            if !db.is_empty() {
                                last_db = db.clone();
                            }
                            send(Reply::Finished { id, elapsed: start.elapsed(), database: db, ok });
                            break;
                        }
                    }
                    if let Some(c) = client {
                        let _ = c.close().await;
                    }
                })));
                if let Err(p) = ran {
                    let msg = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    let _ = panic_tx.send(Reply::ConnectFailed(format!("The connection stopped unexpectedly (internal error).\n\nDetails: {msg}")));
                    panic_wake();
                }
            })
            .expect("spawn session thread");
        Session { tx, rx }
    }

    pub fn send(&self, cmd: Cmd) -> bool {
        self.tx.send(cmd).is_ok()
    }
}

/// How long a connection may sit idle before it checks in with the server.
const KEEPALIVE: Duration = Duration::from_secs(45);

/// Is the connection still usable? A quick round trip, with a time limit.
async fn ping(c: &mut Conn) -> bool {
    let check = async {
        let s = c.simple_query("SELECT 1").await?;
        s.into_results().await
    };
    matches!(tokio::time::timeout(Duration::from_secs(15), check).await, Ok(Ok(_)))
}

/// Open a fresh connection in the database the old one was using.
async fn reopen(info: &ConnInfo, last_db: &str, fallback: Option<&str>, app: &str) -> Result<Conn, String> {
    let db = if last_db.is_empty() { fallback } else { Some(last_db) };
    open(info, db, app).await
}

async fn wait_cancel(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Cmd>, queued: &mut std::collections::VecDeque<Cmd>) {
    loop {
        match rx.recv().await {
            Some(Cmd::Cancel) => return,
            Some(c) => queued.push_back(c), // run it after the current query
            None => std::future::pending::<()>().await,
        }
    }
}

fn is_connection_error(e: &str) -> bool {
    let l = e.to_lowercase();
    l.contains("broken pipe") || l.contains("poison") || l.contains("connection reset") || l.contains("unexpected eof") || l.contains("connection closed")
}

async fn describe(client: &mut Conn) -> (String, String, String, i64) {
    let sql = "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), DB_NAME(), SUSER_SNAME(), CAST(@@SPID AS bigint)";
    let row = match client.simple_query(sql).await {
        Ok(s) => s.into_row().await.ok().flatten(),
        Err(_) => None,
    };
    match row {
        Some(r) => (
            r.get::<&str, _>(0).unwrap_or("").to_string(),
            r.get::<&str, _>(1).unwrap_or("").to_string(),
            r.get::<&str, _>(2).unwrap_or("").to_string(),
            r.get::<i64, _>(3).unwrap_or(0),
        ),
        None => (String::new(), String::new(), String::new(), 0),
    }
}

async fn current_db(client: &mut Conn) -> Option<String> {
    let s = client.simple_query("SELECT DB_NAME()").await.ok()?;
    let r = s.into_row().await.ok()??;
    r.get::<&str, _>(0).map(str::to_string)
}

async fn run_batch(
    client: &mut Conn,
    batch: &str,
    max_rows: usize,
    id: u64,
    send: &impl Fn(Reply),
) -> Result<(), String> {
    let mut stream = client.simple_query(batch).await.map_err(|e| e.to_string())?;
    let mut current: Option<ResultSet> = None;
    let mut sets = 0usize;
    let flush = |set: ResultSet| {
        let n = set.rows.len();
        let trunc = set.truncated;
        let plan = set.is_plan();
        send(Reply::Results { id, set });
        if plan {
            return;
        }
        if trunc {
            send(Reply::Message { id, text: format!("Only the first {n} rows are shown."), error: false });
        } else {
            send(Reply::Message { id, text: format!("({n} row{} affected)", if n == 1 { "" } else { "s" }), error: false });
        }
    };
    while let Some(item) = stream.try_next().await.map_err(|e| e.to_string())? {
        match item {
            QueryItem::Metadata(meta) => {
                if let Some(set) = current.take() {
                    flush(set);
                }
                sets += 1;
                current = Some(ResultSet {
                    columns: meta.columns().iter().map(|c| c.name().to_string()).collect(),
                    types: meta.columns().iter().map(|c| format!("{:?}", c.column_type())).collect(),
                    rows: Vec::new(),
                    truncated: false,
                });
            }
            QueryItem::Row(row) => {
                if let Some(set) = current.as_mut() {
                    if set.rows.len() < max_rows {
                        set.rows.push(row.cells().map(|(_, d)| cell_text(d)).collect());
                    } else {
                        set.truncated = true;
                    }
                }
            }
        }
    }
    drop(stream);
    if let Some(set) = current.take() {
        flush(set);
    }
    if sets == 0 && is_option_batch(batch) {
        return Ok(());
    }
    if sets == 0 {
        // No grid: report how many rows the last statement touched.
        let n = match client.simple_query("SELECT CAST(@@ROWCOUNT AS bigint)").await {
            Ok(s) => s.into_row().await.ok().flatten().and_then(|r| r.get::<i64, _>(0)).unwrap_or(0),
            Err(_) => 0,
        };
        if n > 0 || looks_like_dml(batch) {
            send(Reply::Message { id, text: format!("({n} row{} affected)", if n == 1 { "" } else { "s" }), error: false });
        } else {
            send(Reply::Message { id, text: "Commands completed successfully.".into(), error: false });
        }
    }
    Ok(())
}

/// The SET switches the app wraps around a script for plans and parsing.
fn is_option_batch(batch: &str) -> bool {
    let up = batch.trim().to_uppercase();
    ["SET SHOWPLAN_XML", "SET STATISTICS XML", "SET PARSEONLY"].iter().any(|k| up.starts_with(k)) && !up.contains('\n')
}

fn looks_like_dml(batch: &str) -> bool {
    let up = batch.to_uppercase();
    ["INSERT ", "UPDATE ", "DELETE ", "MERGE "].iter().any(|k| up.contains(k))
}

/// Fractional seconds with seven digits, the way SQL Server shows them (".1234567").
pub fn frac7(nanos: u32) -> String {
    format!(".{:07}", (nanos % 1_000_000_000) / 100)
}

/// Turn one value into the text the grid shows; `None` means NULL.
pub fn cell_text(d: &ColumnData<'static>) -> Option<String> {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
    match d {
        ColumnData::U8(v) => v.map(|x| x.to_string()),
        ColumnData::I16(v) => v.map(|x| x.to_string()),
        ColumnData::I32(v) => v.map(|x| x.to_string()),
        ColumnData::I64(v) => v.map(|x| x.to_string()),
        ColumnData::F32(v) => v.map(|x| x.to_string()),
        ColumnData::F64(v) => v.map(|x| x.to_string()),
        ColumnData::Bit(v) => v.map(|x| if x { "1".into() } else { "0".into() }),
        ColumnData::String(v) => v.as_ref().map(|s| s.to_string()),
        ColumnData::Guid(v) => v.map(|g| g.to_string().to_uppercase()),
        ColumnData::Binary(v) => v.as_ref().map(|b| {
            let mut s = String::with_capacity(2 + b.len().min(4096) * 2);
            s.push_str("0x");
            for byte in b.iter().take(4096) {
                s.push_str(&format!("{byte:02X}"));
            }
            s
        }),
        ColumnData::Numeric(v) => v.map(|n| n.to_string()),
        ColumnData::Xml(v) => v.as_ref().map(|x| x.to_string()),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) => NaiveDateTime::from_sql(d)
            .ok()
            .flatten()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S%.3f").to_string()),
        ColumnData::DateTime2(_) => NaiveDateTime::from_sql(d)
            .ok()
            .flatten()
            .map(|t| format!("{}{}", t.format("%Y-%m-%d %H:%M:%S"), frac7(t.nanosecond()))),
        ColumnData::Date(_) => NaiveDate::from_sql(d).ok().flatten().map(|t| t.format("%Y-%m-%d").to_string()),
        ColumnData::Time(_) => NaiveTime::from_sql(d).ok().flatten().map(|t| format!("{}{}", t.format("%H:%M:%S"), frac7(t.nanosecond()))),
        ColumnData::DateTimeOffset(_) => DateTime::<FixedOffset>::from_sql(d)
            .ok()
            .flatten()
            .map(|t| format!("{}{} {}", t.format("%Y-%m-%d %H:%M:%S"), frac7(t.nanosecond()), t.format("%:z"))),
        #[allow(unreachable_patterns)]
        _ => Some(format!("{d:?}")),
    }
}

/// Split a script at lines that hold only `GO` (optionally `GO n`).
pub fn split_batches(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in script.lines() {
        let t = line.trim();
        let mut parts = t.split_whitespace();
        let is_go = parts.next().is_some_and(|w| w.eq_ignore_ascii_case("go"))
            && parts.clone().count() <= 1
            && parts.next().map_or(true, |n| n.parse::<u32>().is_ok());
        if is_go {
            let reps = t.split_whitespace().nth(1).and_then(|n| n.parse::<usize>().ok()).unwrap_or(1).clamp(1, 1000);
            if !cur.trim().is_empty() {
                for _ in 0..reps {
                    out.push(cur.clone());
                }
            }
            cur.clear();
        } else {
            cur.push_str(line);
            cur.push('\n');
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Quote a name the way SQL Server expects: [name] with ] doubled.
pub fn quote(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// Quote a string literal: N'text' with ' doubled.
pub fn lit(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_split() {
        let b = split_batches("select 1\nGO\nselect 2\n go 2\n");
        assert_eq!(b.len(), 3);
        assert!(b[0].contains("select 1"));
        assert_eq!(split_batches("select 'go'").len(), 1);
    }

    #[test]
    fn requests_during_a_query_are_kept() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
            let mut queued = std::collections::VecDeque::new();
            tx.send(Cmd::Run { id: 7, batches: vec!["select 1".into()], max_rows: 10 }).unwrap();
            tx.send(Cmd::Cancel).unwrap();
            wait_cancel(&mut rx, &mut queued).await;
            assert!(matches!(queued.pop_front(), Some(Cmd::Run { id: 7, .. })));
        });
    }
}

#[cfg(test)]
mod connect_tests {
    use super::*;

    fn try_connect(server: &str, timeout: u64) -> String {
        let info = ConnInfo { server: server.into(), secret: "x".into(), timeout_secs: timeout, ..Default::default() };
        let s = Session::start(info, None, "test", || {});
        match s.rx.recv_timeout(Duration::from_secs(timeout + 10)) {
            Ok(Reply::ConnectFailed(e)) => e,
            Ok(_) => "unexpected success".into(),
            Err(_) => "NO REPLY (would spin forever)".into(),
        }
    }

    #[test]
    fn refused_port() {
        let e = try_connect("127.0.0.1,1", 3);
        println!("{e}");
        assert!(e.contains("nothing is listening"), "{e}");
    }

    #[test]
    fn unknown_name() {
        let e = try_connect("no-such-host.invalid", 5);
        println!("{e}");
        assert!(e.contains("can't find a server"), "{e}");
    }

    #[test]
    fn server_hangs_up() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                drop(s);
            }
        });
        let e = try_connect(&format!("127.0.0.1,{port}"), 3);
        println!("{e}");
        assert!(e.contains("Details:"), "{e}");
    }

    #[test]
    fn server_never_answers() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut keep = Vec::new();
            for s in l.incoming() {
                keep.push(s);
            }
        });
        let e = try_connect(&format!("127.0.0.1,{port}"), 2);
        println!("{e}");
        assert!(e.contains("stopped answering"), "{e}");
    }
}

#[cfg(test)]
mod internal_error_tests {
    use super::*;
    #[test]
    fn panic_while_reading_becomes_a_message() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let r: Result<(), String> = rt.block_on(async {
            let fut = async { panic!("odd value") };
            std::panic::AssertUnwindSafe(fut).catch_unwind().await.unwrap_or_else(|p| Err(format!("{INTERNAL}{}", crate::crash::panic_text(&*p))))
        });
        let e = r.unwrap_err();
        assert!(e.starts_with(INTERNAL) && e.ends_with("odd value"));
    }
}

#[cfg(test)]
mod time_text_tests {
    use super::*;
    #[test]
    fn seven_digit_fractions() {
        assert_eq!(frac7(123_456_789), ".1234567");
        assert_eq!(frac7(0), ".0000000");
        let t = chrono::NaiveTime::from_hms_nano_opt(1, 2, 3, 500_000_000).unwrap();
        let d = ColumnData::Time(None);
        let _ = d;
        assert_eq!(format!("{}{}", t.format("%H:%M:%S"), frac7(500_000_000)), "01:02:03.5000000");
        assert!(crate::app::touches_databases("ALTER DATABASE [x] SET ONLINE;\nGO"));
        assert!(!crate::app::touches_databases("select * from dbo.Orders"));
    }
}

/// Checks against a real server. Off by default; run with
/// QD_LIVE_SERVER, QD_LIVE_USER, QD_LIVE_PASS (and optional QD_LIVE_DB) set:
///   cargo test --release live_ -- --ignored --nocapture
#[cfg(test)]
pub(crate) mod live_tests {
    use super::*;

    pub fn live_info() -> Option<ConnInfo> {
        let server = std::env::var("QD_LIVE_SERVER").ok()?;
        Some(ConnInfo {
            server,
            auth: AuthKind::SqlLogin,
            user: std::env::var("QD_LIVE_USER").ok()?,
            secret: std::env::var("QD_LIVE_PASS").ok()?,
            database: std::env::var("QD_LIVE_DB").unwrap_or_default(),
            encrypt: Encrypt::Mandatory,
            trust_cert: true,
            timeout_secs: 15,
        })
    }

    /// Run one request through a real session and collect what comes back.
    pub fn run(s: &Session, id: u64, sql: &str) -> (Vec<ResultSet>, Vec<String>) {
        assert!(s.send(Cmd::Run { id, batches: vec![sql.to_string()], max_rows: 1000 }));
        let mut sets = Vec::new();
        let mut errs = Vec::new();
        loop {
            match s.rx.recv_timeout(Duration::from_secs(60)).expect("reply") {
                Reply::Results { set, .. } => sets.push(set),
                Reply::Message { text, error: true, .. } => errs.push(text),
                Reply::Finished { id: done, .. } if done == id => return (sets, errs),
                Reply::Lost(e) => panic!("connection lost: {e}"),
                _ => {}
            }
        }
    }

    pub fn connect(info: &ConnInfo, db: Option<String>) -> Session {
        let s = Session::start(info.clone(), db, "Query Desk Live Test", || {});
        match s.rx.recv_timeout(Duration::from_secs(60)).expect("connect reply") {
            Reply::Connected { version, database, login, spid } => {
                eprintln!("connected: SQL Server {version}, login {login}, database {database}, spid {spid}");
            }
            Reply::ConnectFailed(e) => panic!("could not connect:\n{e}"),
            _ => panic!("unexpected first reply"),
        }
        s
    }

    #[test]
    #[ignore]
    fn live_sign_in_and_read() {
        let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
        let db = std::env::var("QD_LIVE_DB").ok();
        let s = connect(&info, db.clone());
        let (sets, errs) = run(&s, 1, "SELECT SUSER_SNAME(), DB_NAME(), IS_SRVROLEMEMBER('sysadmin'), HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER STATE'), HAS_PERMS_BY_NAME(NULL, NULL, 'ALTER ANY EVENT SESSION'), HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'CREATE TABLE'), SCHEMA_ID('querydesk')");
        assert!(errs.is_empty(), "{errs:?}");
        eprintln!("who/where/perms: {:?}", sets[0].rows[0]);
        let (sets, errs) = run(&s, 2, crate::app::DB_LIST);
        assert!(errs.is_empty(), "{errs:?}");
        eprintln!("databases visible: {}", sets[0].rows.len());
    }

    #[test]
    #[ignore]
    fn live_intellisense_catalog() {
        let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
        let target = std::env::var("QD_LIVE_DB").unwrap_or_else(|_| "master".into());
        let s = connect(&info, None);
        let started = std::time::Instant::now();
        let (sets, errs) = run(&s, 1, &crate::intellisense::catalog_sql(&target));
        assert!(errs.is_empty(), "{errs:?}");
        let cat = crate::intellisense::Catalog::from_sets(&sets, vec![target.clone()]);
        eprintln!("catalog: {} objects, {} column lists, schemas {:?}, in {:?}", cat.objects.len(), cat.columns.len() / 2, cat.schemas, started.elapsed());
        assert!(!cat.objects.is_empty() && !cat.columns.is_empty());
        let first = cat.objects.iter().find(|o| cat.columns.contains_key(&o.name.to_lowercase())).expect("a table with columns");
        let text = format!("SELECT x. FROM {}.{} x", first.schema, first.name);
        let (_, items) = crate::intellisense::suggest(&text, 9, &cat, false).expect("columns after alias");
        eprintln!("columns offered for {}: {}", first.name, items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(", "));
    }

    #[test]
    #[ignore]
    fn live_explorer_and_select_top() {
        use crate::explorer::{Ids, Kind, Node};
        let Some(info) = live_info() else { return eprintln!("QD_LIVE_* not set") };
        let target = std::env::var("QD_LIVE_DB").unwrap_or_else(|_| "master".into());
        let s = connect(&info, None);
        let mut ids = Ids(0);
        let mut id = 10;
        let mut load = |n: &mut Node, ids: &mut Ids| {
            let q = n.children_query().expect("query");
            id += 1;
            let (sets, errs) = run(&s, id, &q);
            assert!(errs.is_empty(), "{:?} failed: {errs:?}", n.kind);
            n.fill(ids, &sets);
        };
        let mut dbs = Node::new(&mut ids, Kind::Databases, "Databases");
        load(&mut dbs, &mut ids);
        let db = dbs.children.iter_mut().find(|c| c.name == target).expect("database listed");
        let mut tables_seen = Vec::new();
        for folder in db.children.iter_mut() {
            match folder.kind {
                Kind::Tables | Kind::Views => {
                    load(folder, &mut ids);
                    eprintln!("{:?}: {}", folder.kind, folder.children.len());
                    if folder.kind == Kind::Tables {
                        tables_seen = folder.children.iter().filter(|t| t.kind == Kind::Table).map(|t| (t.schema.clone(), t.name.clone())).collect();
                    }
                    if let Some(first) = folder.children.iter_mut().find(|c| c.kind == Kind::Table || c.kind == Kind::View) {
                        for sub in first.children.iter_mut() {
                            load(sub, &mut ids);
                            eprintln!("  {} {:?}: {}", first.label, sub.kind, sub.children.len());
                        }
                    }
                }
                Kind::Programmability => {
                    for sub in folder.children.iter_mut() {
                        load(sub, &mut ids);
                        eprintln!("{:?}: {}", sub.kind, sub.children.len());
                    }
                }
                _ => {}
            }
        }
        // Select Top through the same path as the context menu, on every table: checks every column type decodes.
        let qs = connect(&info, Some(target.clone()));
        let mut rows_total = 0;
        for (i, (schema, name)) in tables_seen.iter().enumerate() {
            let cols_q = crate::explorer::columns_query(&target, &format!("{}.{}.{}", quote(&target), quote(schema), quote(name)));
            let (cols, errs) = run(&s, 1000 + i as u64 * 2, &cols_q);
            assert!(errs.is_empty(), "columns of {schema}.{name}: {errs:?}");
            let job = crate::app::ScriptJob::SelectTop { db: target.clone(), schema: schema.clone(), name: name.clone(), run: true };
            let (_, text, _, _) = crate::scripts::build_script(&job, cols.first().unwrap_or(&ResultSet::default()));
            let text = text.replace("TOP (1000)", "TOP (25)");
            let (sets, errs) = run(&qs, 1001 + i as u64 * 2, &text);
            assert!(errs.is_empty(), "select top {schema}.{name}: {errs:?}");
            rows_total += sets.first().map(|s| s.rows.len()).unwrap_or(0);
        }
        eprintln!("select top on {} tables read {rows_total} rows without errors", tables_seen.len());
    }
}

#[cfg(test)]
mod collation_tests {
    /// Servers using SQL_Latin1_General_CP850_* (sort ID 42) or CP437 collations:
    /// varchar text must decode instead of failing with "unsupported encoding".
    #[test]
    fn dos_code_page_text_decodes() {
        let cp850 = tiberius::Collation::new(0x0409, 42);
        // "Größe Ä Ü ø" in code page 850
        assert_eq!(cp850.decode(&[0x47, 0x72, 0x94, 0xE1, 0x65, 0x20, 0x8E, 0x20, 0x9A, 0x20, 0x9B]).unwrap(), "Größe Ä Ü ø");
        let cp437 = tiberius::Collation::new(0x0409, 30);
        assert_eq!(cp437.decode(&[0x84, 0xC9, 0xCD, 0xBB]).unwrap(), "ä╔═╗");
        // Ordinary Windows-1252 collations still work.
        let latin1 = tiberius::Collation::new(0x0409, 52);
        assert_eq!(latin1.decode(&[0xE4, 0x80]).unwrap(), "ä€");
    }
}
