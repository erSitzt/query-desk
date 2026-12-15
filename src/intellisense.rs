//! IntelliSense: suggestions while typing, from the current database's objects and columns.

use std::collections::HashMap;

use crate::db::{quote, ResultSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Keyword,
    Function,
    Schema,
    Table,
    View,
    Proc,
    Func,
    Column,
    Database,
}

impl ItemKind {
    pub fn tag(self) -> &'static str {
        match self {
            ItemKind::Keyword => "keyword",
            ItemKind::Function => "function",
            ItemKind::Schema => "schema",
            ItemKind::Table => "table",
            ItemKind::View => "view",
            ItemKind::Proc => "procedure",
            ItemKind::Func => "function",
            ItemKind::Column => "column",
            ItemKind::Database => "database",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub insert: String,
    pub detail: String,
    pub kind: ItemKind,
}

#[derive(Clone, Debug)]
pub struct Obj {
    pub schema: String,
    pub name: String,
    pub kind: ItemKind,
}

/// Names known in one database.
#[derive(Default, Debug)]
pub struct Catalog {
    pub objects: Vec<Obj>,
    /// lower-case object name (and "schema.name") -> columns (name, type)
    pub columns: HashMap<String, Vec<(String, String)>>,
    pub schemas: Vec<String>,
    pub databases: Vec<String>,
}

/// The open suggestion list in a query window.
pub struct Popup {
    /// Character index where the word being completed starts.
    pub start: usize,
    pub items: Vec<Item>,
    pub sel: usize,
    pub anchor: eframe::egui::Pos2,
    /// An item clicked with the mouse, applied next frame.
    pub clicked: Option<usize>,
    /// Where the list was drawn (so a click on it doesn't close it).
    pub rect: Option<eframe::egui::Rect>,
}

/// One query that reads objects (first result) and columns (second result).
pub fn catalog_sql(db: &str) -> String {
    let d = quote(db);
    format!(
        "SELECT TOP (20000) s.name, o.name, o.type FROM {d}.sys.objects o JOIN {d}.sys.schemas s ON s.schema_id = o.schema_id \
         WHERE o.type IN ('U','V','P','FN','IF','TF','FS','FT','SN') AND o.is_ms_shipped = 0; \
         SELECT TOP (100000) s.name, o.name, c.name, ty.name FROM {d}.sys.columns c \
         JOIN {d}.sys.objects o ON o.object_id = c.object_id JOIN {d}.sys.schemas s ON s.schema_id = o.schema_id \
         JOIN {d}.sys.types ty ON ty.user_type_id = c.user_type_id \
         WHERE o.type IN ('U','V','IF','TF') AND o.is_ms_shipped = 0 ORDER BY o.object_id, c.column_id"
    )
}

impl Catalog {
    pub fn from_sets(sets: &[ResultSet], databases: Vec<String>) -> Catalog {
        let mut c = Catalog { databases, ..Default::default() };
        let s = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten().unwrap_or_default();
        if let Some(objs) = sets.first() {
            for r in &objs.rows {
                let kind = match s(r, 2).trim() {
                    "U" => ItemKind::Table,
                    "V" => ItemKind::View,
                    "P" => ItemKind::Proc,
                    "SN" => ItemKind::Table,
                    _ => ItemKind::Func,
                };
                let schema = s(r, 0);
                if !c.schemas.contains(&schema) {
                    c.schemas.push(schema.clone());
                }
                c.objects.push(Obj { schema, name: s(r, 1), kind });
            }
        }
        if let Some(cols) = sets.get(1) {
            for r in &cols.rows {
                let (schema, obj) = (s(r, 0), s(r, 1));
                let col = (s(r, 2), s(r, 3));
                c.columns.entry(obj.to_lowercase()).or_default().push(col.clone());
                c.columns.entry(format!("{}.{}", schema.to_lowercase(), obj.to_lowercase())).or_default().push(col);
            }
        }
        c.objects.sort_by_key(|o| o.name.to_lowercase());
        c
    }
}

const KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "NULL", "IS", "IN", "EXISTS", "BETWEEN", "LIKE", "JOIN", "INNER JOIN", "LEFT JOIN",
    "RIGHT JOIN", "FULL OUTER JOIN", "CROSS APPLY", "OUTER APPLY", "ON", "GROUP BY", "ORDER BY", "HAVING", "TOP", "DISTINCT", "AS",
    "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE", "MERGE", "CREATE", "ALTER", "DROP", "TABLE", "VIEW", "PROCEDURE", "FUNCTION",
    "INDEX", "BEGIN", "END", "BEGIN TRANSACTION", "COMMIT", "ROLLBACK", "DECLARE", "EXEC", "CASE", "WHEN", "THEN", "ELSE", "UNION ALL",
    "WITH", "OVER", "PARTITION BY", "ASC", "DESC", "OFFSET", "FETCH NEXT", "ROWS ONLY", "NOLOCK", "PRINT", "RETURN", "IF", "WHILE",
    "TRUNCATE TABLE", "USE", "GO", "OUTPUT", "INTO",
];

const FUNCTIONS: &[&str] = &[
    "COUNT(", "SUM(", "AVG(", "MIN(", "MAX(", "CAST(", "CONVERT(", "ISNULL(", "COALESCE(", "GETDATE()", "SYSDATETIME()", "DATEADD(",
    "DATEDIFF(", "DATEPART(", "FORMAT(", "LEN(", "LEFT(", "RIGHT(", "SUBSTRING(", "REPLACE(", "UPPER(", "LOWER(", "TRIM(", "CHARINDEX(",
    "ROW_NUMBER()", "RANK()", "DENSE_RANK()", "NEWID()", "OBJECT_ID(", "DB_NAME()", "STRING_AGG(", "CONCAT(", "IIF(", "TRY_CAST(",
    "TRY_CONVERT(", "NULLIF(", "ROUND(", "ABS(", "JSON_VALUE(", "@@ROWCOUNT", "@@SPID", "@@VERSION", "SCOPE_IDENTITY()",
];

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$')
}

/// Bracket a name only when it needs it.
fn name_text(n: &str) -> String {
    let plain = n.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && n.chars().all(|c| c.is_alphanumeric() || c == '_');
    let reserved = KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(n));
    if plain && !reserved { n.to_string() } else { quote(n) }
}

fn strip(n: &str) -> String {
    n.trim_matches(|c| c == '[' || c == ']' || c == '"').to_string()
}

/// Tables and aliases used in the statement around the cursor: alias (lower) -> object name (lower, maybe schema.name).
pub fn aliases(statement: &str) -> Vec<(String, String)> {
    let toks: Vec<String> = statement
        .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')' || c == ';')
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect();
    let mut out = Vec::new();
    let stop = |t: &str| {
        let u = t.to_uppercase();
        KEYWORDS.iter().any(|k| *k == u) || matches!(u.as_str(), "INNER" | "LEFT" | "RIGHT" | "FULL" | "CROSS" | "OUTER" | "WITH")
    };
    let mut i = 0;
    while i < toks.len() {
        let u = toks[i].to_uppercase();
        if matches!(u.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO" | "APPLY") && i + 1 < toks.len() {
            let obj = toks[i + 1].clone();
            if obj.starts_with('@') || obj.eq_ignore_ascii_case("SELECT") {
                i += 1;
                continue;
            }
            // Drop the database part of three-part names, keep schema.name.
            let parts: Vec<String> = obj.split('.').map(strip).collect();
            let full = parts.iter().rev().take(2).rev().cloned().collect::<Vec<_>>().join(".").to_lowercase();
            let bare = parts.last().cloned().unwrap_or_default().to_lowercase();
            let mut j = i + 2;
            if j < toks.len() && toks[j].eq_ignore_ascii_case("AS") {
                j += 1;
            }
            if j < toks.len() && !stop(&toks[j]) && toks[j].chars().all(|c| is_ident(c) || c == '[' || c == ']') {
                out.push((strip(&toks[j]).to_lowercase(), full.clone()));
            }
            out.push((bare.clone(), full.clone()));
            out.push((full.clone(), full));
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

/// The statement around a position: text between the previous and next blank line, GO or semicolon.
fn statement_at(text: &str, cursor_byte: usize) -> &str {
    let before = &text[..cursor_byte];
    let start = ["\n\n", ";", "\nGO\n", "\ngo\n"].iter().filter_map(|p| before.rfind(p).map(|i| i + p.len())).max().unwrap_or(0);
    let after = &text[cursor_byte..];
    let end = ["\n\n", ";", "\nGO", "\ngo"].iter().filter_map(|p| after.find(p)).min().map(|i| cursor_byte + i).unwrap_or(text.len());
    &text[start..end]
}

/// Suggestions at a cursor (character index). Returns the char index where the typed word starts, and the items.
pub fn suggest(text: &str, cursor: usize, cat: &Catalog, forced: bool) -> Option<(usize, Vec<Item>)> {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    // The word being typed (identifier characters and brackets).
    let mut start = cursor;
    while start > 0 && (is_ident(chars[start - 1]) || chars[start - 1] == '[' || chars[start - 1] == ']') {
        start -= 1;
    }
    let word: String = chars[start..cursor].iter().collect();
    let prefix = strip(&word).to_lowercase();
    // Inside a string or a comment: no suggestions.
    let before: String = chars[..start].iter().collect();
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    if before[line_start..].contains("--") || before.matches('\'').count() % 2 == 1 || before.matches("/*").count() > before.matches("*/").count() {
        return None;
    }
    // A qualifier before a dot: "o." / "dbo." / "Sales.dbo."
    let mut qualifier: Option<String> = None;
    if start > 0 && chars[start - 1] == '.' {
        let mut q = start - 1;
        while q > 0 && (is_ident(chars[q - 1]) || matches!(chars[q - 1], '[' | ']' | '.')) {
            q -= 1;
        }
        let qtext: String = chars[q..start - 1].iter().collect();
        qualifier = Some(qtext.split('.').map(strip).collect::<Vec<_>>().join(".").to_lowercase());
    }
    if qualifier.is_none() && prefix.is_empty() && !forced {
        return None;
    }
    let cursor_byte = text.char_indices().nth(cursor).map(|(b, _)| b).unwrap_or(text.len());
    let stmt = statement_at(text, cursor_byte);
    let used = aliases(stmt);
    let mut items: Vec<Item> = Vec::new();
    let matches = |label: &str| prefix.is_empty() || label.to_lowercase().starts_with(&prefix);
    let push_cols = |items: &mut Vec<Item>, key: &str, owner: &str| {
        if let Some(cols) = cat.columns.get(key) {
            for (c, ty) in cols {
                if matches(c) {
                    items.push(Item { label: c.clone(), insert: name_text(c), detail: format!("{ty} — {owner}"), kind: ItemKind::Column });
                }
            }
        }
    };
    match &qualifier {
        Some(q) => {
            // alias or table name -> its columns
            if let Some((_, obj)) = used.iter().find(|(a, _)| a == q) {
                push_cols(&mut items, obj, obj);
            } else if cat.columns.contains_key(q) {
                push_cols(&mut items, q, q);
            }
            // schema -> its objects (also "db.schema")
            let schema = q.rsplit('.').next().unwrap_or(q);
            for o in cat.objects.iter().filter(|o| o.schema.to_lowercase() == schema && matches(&o.name)) {
                items.push(Item { label: o.name.clone(), insert: name_text(&o.name), detail: format!("{} {}.{}", o.kind.tag(), o.schema, o.name), kind: o.kind });
            }
            // database -> its schemas (only the current catalog's schemas are known)
            if items.is_empty() && cat.databases.iter().any(|d| d.to_lowercase() == *q) {
                for s in cat.schemas.iter().filter(|s| matches(s)) {
                    items.push(Item { label: s.clone(), insert: name_text(s), detail: "schema".into(), kind: ItemKind::Schema });
                }
            }
        }
        None => {
            // Columns of the tables in this statement first.
            let mut seen = Vec::new();
            for (_, obj) in &used {
                if !seen.contains(obj) {
                    seen.push(obj.clone());
                    push_cols(&mut items, obj, obj);
                }
            }
            items.sort_by_key(|i| i.label.to_lowercase());
            items.dedup_by(|a, b| a.label == b.label);
            for o in cat.objects.iter().filter(|o| matches(&o.name)) {
                let insert = if o.schema.eq_ignore_ascii_case("dbo") { format!("dbo.{}", name_text(&o.name)) } else { format!("{}.{}", name_text(&o.schema), name_text(&o.name)) };
                items.push(Item { label: o.name.clone(), insert, detail: format!("{} {}.{}", o.kind.tag(), o.schema, o.name), kind: o.kind });
            }
            for s in cat.schemas.iter().filter(|s| matches(s)) {
                items.push(Item { label: s.clone(), insert: name_text(s), detail: "schema".into(), kind: ItemKind::Schema });
            }
            if !prefix.is_empty() {
                for k in KEYWORDS.iter().filter(|k| k.to_lowercase().starts_with(&prefix)) {
                    items.push(Item { label: k.to_string(), insert: k.to_string(), detail: "keyword".into(), kind: ItemKind::Keyword });
                }
                for f in FUNCTIONS.iter().filter(|f| f.to_lowercase().starts_with(&prefix)) {
                    items.push(Item { label: f.trim_end_matches('(').to_string(), insert: f.to_string(), detail: "function".into(), kind: ItemKind::Function });
                }
                for d in cat.databases.iter().filter(|d| d.to_lowercase().starts_with(&prefix)) {
                    items.push(Item { label: d.clone(), insert: name_text(d), detail: "database".into(), kind: ItemKind::Database });
                }
            }
        }
    }
    // Don't offer exactly what's already typed as the only choice.
    if items.len() == 1 && items[0].insert.eq_ignore_ascii_case(&word) {
        return None;
    }
    items.truncate(200);
    if items.is_empty() { None } else { Some((start, items)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> Catalog {
        let objs = ResultSet {
            columns: vec![],
            types: vec![],
            rows: vec![
                vec![Some("dbo".into()), Some("Orders".into()), Some("U ".into())],
                vec![Some("dbo".into()), Some("Customers".into()), Some("U ".into())],
                vec![Some("sales".into()), Some("Order Lines".into()), Some("U ".into())],
                vec![Some("dbo".into()), Some("usp_Orders".into()), Some("P ".into())],
            ],
            truncated: false,
        };
        let cols = ResultSet {
            columns: vec![],
            types: vec![],
            rows: vec![
                vec![Some("dbo".into()), Some("Orders".into()), Some("OrderId".into()), Some("int".into())],
                vec![Some("dbo".into()), Some("Orders".into()), Some("CustomerId".into()), Some("int".into())],
                vec![Some("dbo".into()), Some("Orders".into()), Some("Total".into()), Some("money".into())],
                vec![Some("dbo".into()), Some("Customers".into()), Some("CustomerId".into()), Some("int".into())],
                vec![Some("dbo".into()), Some("Customers".into()), Some("Name".into()), Some("nvarchar".into())],
            ],
            truncated: false,
        };
        Catalog::from_sets(&[objs, cols], vec!["Sales".into(), "master".into()])
    }

    fn labels(text: &str) -> Vec<String> {
        let cursor = text.find('|').unwrap();
        let t = text.replace('|', "");
        let cur = t[..cursor].chars().count();
        suggest(&t, cur, &cat(), false).map(|(_, v)| v.into_iter().map(|i| i.label).collect()).unwrap_or_default()
    }

    #[test]
    fn columns_after_an_alias() {
        let l = labels("SELECT o.| FROM dbo.Orders AS o JOIN dbo.Customers c ON c.CustomerId = o.CustomerId");
        assert_eq!(l, vec!["OrderId", "CustomerId", "Total"]);
        let l = labels("SELECT c.N| FROM dbo.Orders o JOIN Customers c ON 1=1");
        assert_eq!(l, vec!["Name"]);
    }

    #[test]
    fn tables_after_from_and_schema() {
        let l = labels("SELECT * FROM Ord|");
        assert!(l.contains(&"Orders".to_string()) && l.contains(&"Order Lines".to_string()), "{l:?}");
        let l = labels("SELECT * FROM sales.|");
        assert_eq!(l, vec!["Order Lines"]);
        let (_, items) = suggest("SELECT * FROM sales.", 20, &cat(), false).unwrap();
        assert_eq!(items[0].insert, "[Order Lines]");
    }

    #[test]
    fn keywords_functions_and_columns_in_scope() {
        let l = labels("SEL|");
        assert_eq!(l, vec!["SELECT"]);
        let l = labels("SELECT Tot| FROM dbo.Orders");
        assert_eq!(l[0], "Total");
        let l = labels("SELECT COU| FROM x");
        assert!(l.contains(&"COUNT".to_string()));
    }

    #[test]
    fn quiet_in_strings_comments_and_empty() {
        assert!(labels("SELECT 'Ord|").is_empty());
        assert!(labels("-- Ord|").is_empty());
        assert!(labels("SELECT |").is_empty());
    }

    #[test]
    fn aliases_found() {
        let a = aliases("select * from [dbo].[Orders] o left join Sales.dbo.Customers as c on 1=1 where x");
        assert!(a.contains(&("o".into(), "dbo.orders".into())));
        assert!(a.contains(&("c".into(), "dbo.customers".into())));
    }
}
