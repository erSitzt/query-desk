//! Make the bundled OpenSSL accept what SQL Server actually offers.
//!
//! Many SQL Servers still use the 1024-bit SHA-1 certificate SQL Server makes for
//! itself, or only speak TLS 1.0/1.1. SSMS on Windows accepts those; a stock TLS
//! library on a Mac refuses them, so every sign-in fails during the handshake.
//! OpenSSL reads this configuration at start-up (OPENSSL_CONF).

const CONF: &str = "\
openssl_conf = openssl_init

[openssl_init]
ssl_conf = ssl_sect

[ssl_sect]
system_default = system_default_sect

[system_default_sect]
MinProtocol = TLSv1
CipherString = DEFAULT:@SECLEVEL=0
Options = UnsafeLegacyServerConnect
";

/// Call once at the very start of `main`, before any connection is made.
pub fn install() {
    if std::env::var_os("OPENSSL_CONF").is_some() {
        return; // someone chose their own OpenSSL settings
    }
    let path = std::env::temp_dir().join("query-desk-openssl.cnf");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(CONF) && std::fs::write(&path, CONF).is_err() {
        return;
    }
    // SAFETY: called at start-up before any other thread exists.
    unsafe { std::env::set_var("OPENSSL_CONF", &path) };
    #[cfg(windows)]
    windows_crt_env(&path);
}

/// On Windows the C runtime keeps its own copy of the environment, and OpenSSL reads
/// that copy, so the variable set above is invisible to it. Tell OpenSSL to read the
/// real process environment instead, and also put the value into the C runtime's copy.
#[cfg(windows)]
fn windows_crt_env(path: &std::path::Path) {
    use std::ffi::CString;
    extern "C" {
        fn _putenv_s(name: *const std::ffi::c_char, value: *const std::ffi::c_char) -> i32;
    }
    // SAFETY: start-up, single thread.
    unsafe { std::env::set_var("OPENSSL_WIN32_UTF8", "1") };
    if let (Ok(n), Some(Ok(v))) = (CString::new("OPENSSL_CONF"), path.to_str().map(CString::new)) {
        // SAFETY: both are valid NUL-terminated strings that outlive the call.
        unsafe { _putenv_s(n.as_ptr(), v.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use openssl::ssl::{SslAcceptor, SslConnector, SslFiletype, SslMethod, SslVerifyMode, SslVersion};

    /// Connect the way the SQL Server driver does with "Trust server certificate"
    /// to a stand-in for an old SQL Server: TLS 1.0 only, 1024-bit SHA-1 self-signed
    /// certificate (tests/certs). Returns the outcome as text.
    fn handshake_with_old_server() -> String {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/certs");
        let mut a = SslAcceptor::mozilla_intermediate(SslMethod::tls()).unwrap();
        a.set_security_level(0);
        a.set_cipher_list("DEFAULT:@SECLEVEL=0").unwrap();
        a.set_min_proto_version(Some(SslVersion::TLS1)).unwrap();
        a.set_max_proto_version(Some(SslVersion::TLS1)).unwrap();
        a.set_certificate_chain_file(format!("{dir}/c1024.pem")).unwrap();
        a.set_private_key_file(format!("{dir}/k1024.pem"), SslFiletype::PEM).unwrap();
        let acceptor = a.build();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((s, _)) = listener.accept() {
                let _ = acceptor.accept(s);
            }
        });
        let mut b = SslConnector::builder(SslMethod::tls()).unwrap();
        b.set_verify(SslVerifyMode::NONE);
        let c = b.build().configure().unwrap().use_server_name_indication(false).verify_hostname(false);
        let s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
        match c.connect("sqlhost", s) {
            Ok(t) => format!("OK {} {:?}", t.ssl().version_str(), t.ssl().current_cipher().map(|c| c.name())),
            Err(e) => format!("FAIL {e}"),
        }
    }

    #[test]
    fn old_sql_server_handshake_works() {
        // OpenSSL reads its settings once per process, so the "without" case runs
        // only when asked: TLS_NO_COMPAT=1 cargo test tls_compat -- --nocapture
        if std::env::var_os("TLS_NO_COMPAT").is_some() {
            println!("WITHOUT compat settings: {}", handshake_with_old_server());
            return;
        }
        super::install();
        let r = handshake_with_old_server();
        println!("WITH compat settings: {r}");
        assert!(r.starts_with("OK"), "{r}");
    }
}
