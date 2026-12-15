//! Crash notes: if the app stops on an internal error, write what happened so the
//! next start can show it and the person can send it on.

use std::io::Write;
use std::path::PathBuf;

fn dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library").join("Logs").join("Query Desk"))
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("Query Desk").join("Logs"))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("state")))?;
        Some(base.join("query-desk"))
    }
}

fn last_file() -> Option<PathBuf> {
    dir().map(|d| d.join("last-crash.txt"))
}

/// The panic message as text.
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "unknown internal error".into())
}

pub fn install() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let msg = panic_text(info.payload());
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture();
        let report = format!(
            "Query Desk {} — {}\nThread: {thread}\nError: {msg}\nWhere: {place}\n\n{bt}\n",
            env!("CARGO_PKG_VERSION"),
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        );
        if let Some(d) = dir() {
            let _ = std::fs::create_dir_all(&d);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join("crash.log")) {
                let _ = f.write_all(report.as_bytes());
            }
            // Only the window thread takes the whole app down; connection threads recover.
            if thread == "main" {
                let _ = std::fs::write(d.join("last-crash.txt"), &report);
            }
        }
        default(info);
    }));
}

/// The app caught the error and kept going, so don't report it as a crash next time.
pub fn recovered() {
    if let Some(path) = last_file() {
        let _ = std::fs::write(path, "");
    }
}

/// The report from a crash on the previous run, shown once.
pub fn take_last() -> Option<String> {
    let path = last_file()?;
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::write(&path, "");
    if text.trim().is_empty() { None } else { Some(text) }
}
