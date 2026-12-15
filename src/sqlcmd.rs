//! SQLCMD mode: script variables (:setvar, $(name)), :r includes, :on error,
//! :connect, !! shell commands, :listvar, :quit/:exit.

use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// One batch of T-SQL (variables already filled in).
    Sql(String),
    /// Switch the following batches to another server.
    Connect { server: String, user: Option<String>, password: Option<String>, database: Option<String> },
    /// true = stop at the first error.
    OnError(bool),
    Shell(String),
    Print(String),
    Quit,
}

struct State<'a> {
    vars: BTreeMap<String, String>,
    env: &'a dyn Fn(&str) -> Option<String>,
    read: &'a dyn Fn(&Path) -> Result<String, String>,
    items: Vec<Item>,
    batch: String,
    depth: usize,
}

/// Does this line look like a SQLCMD command?
pub fn is_command(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("!!") || (t.starts_with(':') && t[1..].chars().next().is_some_and(|c| c.is_ascii_alphabetic()))
}

/// Turn a SQLCMD-mode script into steps to run.
pub fn prepare(text: &str, base: Option<&Path>, env: &dyn Fn(&str) -> Option<String>, read: &dyn Fn(&Path) -> Result<String, String>) -> Result<Vec<Item>, String> {
    let mut st = State { vars: BTreeMap::new(), env, read, items: Vec::new(), batch: String::new(), depth: 0 };
    let quit = run_text(&mut st, text, base)?;
    if !quit {
        flush(&mut st, 1);
    }
    Ok(st.items)
}

fn flush(st: &mut State, times: usize) {
    if !st.batch.trim().is_empty() {
        for _ in 0..times {
            st.items.push(Item::Sql(st.batch.clone()));
        }
    }
    st.batch.clear();
}

fn substitute(st: &State, line: &str, lineno: usize) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = line;
    while let Some(p) = rest.find("$(") {
        out.push_str(&rest[..p]);
        let after = &rest[p + 2..];
        let Some(end) = after.find(')') else {
            out.push_str(&rest[p..]);
            return Ok(out);
        };
        let name = &after[..end];
        let value = st.vars.get(&name.to_lowercase()).cloned().or_else(|| (st.env)(name));
        match value {
            Some(v) => out.push_str(&v),
            None => return Err(format!("Line {lineno}: '{name}' scripting variable not defined.")),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Split command arguments, keeping "quoted values" together.
fn args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Returns true if :quit/:exit was reached.
fn run_text(st: &mut State, text: &str, base: Option<&Path>) -> Result<bool, String> {
    for (i, raw) in text.lines().enumerate() {
        let lineno = i + 1;
        let line = substitute(st, raw, lineno)?;
        let t = line.trim();
        // GO [n]
        let mut words = t.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("go")) {
            let n = words.next();
            if words.next().is_none() && n.map_or(true, |n| n.parse::<usize>().is_ok()) {
                flush(st, n.and_then(|n| n.parse().ok()).unwrap_or(1).clamp(1, 1000));
                continue;
            }
        }
        if !is_command(t) {
            st.batch.push_str(&line);
            st.batch.push('\n');
            continue;
        }
        if let Some(cmd) = t.strip_prefix("!!") {
            flush(st, 1);
            st.items.push(Item::Shell(cmd.trim().to_string()));
            continue;
        }
        let body = &t[1..];
        let (name, rest) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        let rest = rest.trim();
        match name.to_lowercase().as_str() {
            "setvar" => {
                let a = args(rest);
                match a.as_slice() {
                    [] => return Err(format!("Line {lineno}: :setvar needs a variable name.")),
                    [n] => {
                        st.vars.remove(&n.to_lowercase());
                    }
                    [n, v, ..] => {
                        st.vars.insert(n.to_lowercase(), v.clone());
                    }
                }
            }
            "r" => {
                let file = args(rest).into_iter().next().ok_or(format!("Line {lineno}: :r needs a file name."))?;
                let p = Path::new(&file);
                let path = if p.is_absolute() { p.to_path_buf() } else { base.map(|b| b.join(p)).unwrap_or_else(|| p.to_path_buf()) };
                if st.depth > 10 {
                    return Err(format!("Line {lineno}: :r is nested too deeply."));
                }
                let inner = (st.read)(&path).map_err(|e| format!("Line {lineno}: could not read {}: {e}", path.display()))?;
                st.depth += 1;
                let quit = run_text(st, &inner, path.parent())?;
                st.depth -= 1;
                if quit {
                    return Ok(true);
                }
            }
            "on" => {
                let a = args(rest);
                match (a.first().map(|s| s.to_lowercase()), a.get(1).map(|s| s.to_lowercase())) {
                    (Some(e), Some(m)) if e == "error" && (m == "exit" || m == "ignore") => {
                        flush(st, 1);
                        st.items.push(Item::OnError(m == "exit"));
                    }
                    _ => return Err(format!("Line {lineno}: use “:on error exit” or “:on error ignore”.")),
                }
            }
            "connect" => {
                flush(st, 1);
                let a = args(rest);
                let server = a.first().cloned().ok_or(format!("Line {lineno}: :connect needs a server name."))?;
                let mut user = None;
                let mut password = None;
                let mut database = None;
                let mut k = 1;
                while k < a.len() {
                    let v = a.get(k + 1).cloned();
                    match a[k].as_str() {
                        "-U" => user = v,
                        "-P" => password = v,
                        "-d" => database = v,
                        "-l" | "-t" => {}
                        "-E" => {
                            k += 1;
                            continue;
                        }
                        other => return Err(format!("Line {lineno}: unknown :connect option {other}.")),
                    }
                    k += 2;
                }
                st.items.push(Item::Connect { server, user, password, database });
            }
            "listvar" => {
                flush(st, 1);
                let list: Vec<String> = st.vars.iter().map(|(k, v)| format!("{k} = \"{v}\"")).collect();
                st.items.push(Item::Print(if list.is_empty() { "(no scripting variables)".into() } else { list.join("\n") }));
            }
            "quit" | "exit" => {
                flush(st, 1);
                st.items.push(Item::Quit);
                return Ok(true);
            }
            "reset" => st.batch.clear(),
            "out" | "error" | "perftrace" | "serverlist" | "help" | "ed" | "xml" => {
                st.items.push(Item::Print(format!("Line {lineno}: :{name} is not supported here and was ignored.")));
            }
            _ => return Err(format!("Line {lineno}: unknown SQLCMD command :{name}.")),
        }
    }
    Ok(false)
}

/// Run a shell command for `!!` and return what it printed.
pub fn shell(cmd: &str) -> (String, bool) {
    #[cfg(windows)]
    let out = std::process::Command::new("cmd").arg("/C").arg(cmd).output();
    #[cfg(not(windows))]
    let out = std::process::Command::new("/bin/sh").arg("-c").arg(cmd).output();
    match out {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).to_string();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (s.trim_end().to_string(), o.status.success())
        }
        Err(e) => (format!("Could not run the command: {e}"), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str) -> Result<Vec<Item>, String> {
        let files = |p: &Path| -> Result<String, String> {
            match p.file_name().and_then(|f| f.to_str()) {
                Some("inc.sql") => Ok(":setvar Tbl Orders\nSELECT COUNT(*) FROM $(Tbl)\nGO\n".into()),
                _ => Err("not found".into()),
            }
        };
        let env = |n: &str| if n == "HOMEVAR" { Some("fromenv".to_string()) } else { None };
        prepare(text, Some(Path::new("/scripts")), &env, &files)
    }

    #[test]
    fn variables_includes_and_go_counts() {
        let items = run(":setvar DB \"My Shop\"\nUSE [$(DB)]\nGO\n:r inc.sql\nSELECT '$(Tbl)', '$(HOMEVAR)'\nGO 2\n").unwrap();
        assert_eq!(
            items,
            vec![
                Item::Sql("USE [My Shop]\n".into()),
                Item::Sql("SELECT COUNT(*) FROM Orders\n".into()),
                Item::Sql("SELECT 'Orders', 'fromenv'\n".into()),
                Item::Sql("SELECT 'Orders', 'fromenv'\n".into()),
            ]
        );
    }

    #[test]
    fn commands_and_errors() {
        let items = run(":on error exit\nSELECT 1\n:connect other-server -U sa -P \"p w\" -d master\nSELECT 2\n!! echo hi\n:listvar\n:quit\nSELECT 3\n").unwrap();
        assert_eq!(items[0], Item::OnError(true));
        assert_eq!(items[1], Item::Sql("SELECT 1\n".into()));
        assert_eq!(items[2], Item::Connect { server: "other-server".into(), user: Some("sa".into()), password: Some("p w".into()), database: Some("master".into()) });
        assert_eq!(items[3], Item::Sql("SELECT 2\n".into()));
        assert_eq!(items[4], Item::Shell("echo hi".into()));
        assert!(matches!(items[5], Item::Print(_)));
        assert_eq!(items[6], Item::Quit);
        assert_eq!(items.len(), 7, "nothing after :quit");
        assert!(run("SELECT $(Missing)").unwrap_err().contains("'Missing' scripting variable not defined"));
        assert!(run(":r nope.sql").unwrap_err().contains("could not read"));
        assert!(run(":bogus").is_err());
        assert!(!is_command("SELECT a::b"), "only at line start");
        assert!(is_command("  :setvar x 1"));
    }
}
