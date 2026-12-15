//! Saved passwords, only when the person ticks "Save password": the Keychain on the Mac,
//! Credential Manager on Windows, the Secret Service keyring (GNOME/KDE) on Linux.
//! Windows logins share one entry per account (same domain password on every server);
//! SQL logins get one entry per server.

use crate::db::{AuthKind, ConnInfo};

const SERVICE: &str = "Query Desk";

/// What the password store is called on this system.
#[cfg(target_os = "macos")]
pub const STORE: &str = "Keychain";
#[cfg(windows)]
pub const STORE: &str = "Windows Credential Manager";
#[cfg(not(any(target_os = "macos", windows)))]
pub const STORE: &str = "system keyring";

/// The Keychain entry name for a connection, if its secret may be saved.
pub fn account(info: &ConnInfo) -> Option<String> {
    let user = info.user.trim();
    if user.is_empty() {
        return None;
    }
    match info.auth {
        AuthKind::Windows => Some(format!("windows:{}", user.to_lowercase())),
        AuthKind::SqlLogin => Some(format!("sql:{}@{}", user, info.server.trim().to_lowercase())),
        // Kerberos needs no password; Entra tokens expire, so they're never kept.
        AuthKind::Integrated | AuthKind::EntraToken => None,
    }
}

#[cfg(target_os = "macos")]
pub fn get(info: &ConnInfo) -> Option<String> {
    let acct = account(info)?;
    let bytes = security_framework::passwords::get_generic_password(SERVICE, &acct).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(target_os = "macos")]
pub fn set(info: &ConnInfo) -> Result<(), String> {
    let Some(acct) = account(info) else { return Ok(()) };
    if info.secret.is_empty() {
        return Ok(());
    }
    security_framework::passwords::set_generic_password(SERVICE, &acct, info.secret.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
pub fn forget(info: &ConnInfo) {
    if let Some(acct) = account(info) {
        let _ = security_framework::passwords::delete_generic_password(SERVICE, &acct);
    }
}

#[cfg(not(target_os = "macos"))]
fn entry(info: &ConnInfo) -> Option<keyring::Entry> {
    keyring::Entry::new(SERVICE, &account(info)?).ok()
}

#[cfg(not(target_os = "macos"))]
pub fn get(info: &ConnInfo) -> Option<String> {
    entry(info)?.get_password().ok()
}

#[cfg(not(target_os = "macos"))]
pub fn set(info: &ConnInfo) -> Result<(), String> {
    if info.secret.is_empty() {
        return Ok(());
    }
    let Some(e) = entry(info) else { return Ok(()) };
    e.set_password(&info.secret).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn forget(info: &ConnInfo) {
    if let Some(e) = entry(info) {
        let _ = e.delete_credential();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_logins_share_one_entry() {
        let mut a = ConnInfo { server: "sql1".into(), user: "CORP\\Anna".into(), auth: AuthKind::Windows, ..Default::default() };
        let one = account(&a);
        a.server = "sql2".into();
        assert_eq!(one, account(&a));
        a.auth = AuthKind::SqlLogin;
        assert_ne!(account(&a), account(&ConnInfo { server: "sql1".into(), ..a.clone() }));
        a.auth = AuthKind::EntraToken;
        assert_eq!(account(&a), None);
    }
}
