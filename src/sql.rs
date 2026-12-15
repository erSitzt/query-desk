//! SQL colouring for the editor.

use eframe::egui::{text::LayoutJob, Color32, FontId, TextFormat};

pub struct Palette {
    pub text: Color32,
    pub keyword: Color32,
    pub function: Color32,
    pub string: Color32,
    pub comment: Color32,
    pub number: Color32,
    pub operator: Color32,
    pub variable: Color32,
}

impl Palette {
    pub fn for_dark(dark: bool) -> Self {
        if dark {
            Palette {
                text: Color32::from_rgb(0xDC, 0xDC, 0xDC),
                keyword: Color32::from_rgb(0x56, 0x9C, 0xD6),
                function: Color32::from_rgb(0xD6, 0x7F, 0xD6),
                string: Color32::from_rgb(0xE0, 0x7A, 0x6A),
                comment: Color32::from_rgb(0x6A, 0x99, 0x55),
                number: Color32::from_rgb(0xB5, 0xCE, 0xA8),
                operator: Color32::from_rgb(0x9A, 0x9A, 0x9A),
                variable: Color32::from_rgb(0x9C, 0xDC, 0xFE),
            }
        } else {
            Palette {
                text: Color32::from_rgb(0x10, 0x10, 0x10),
                keyword: Color32::from_rgb(0x00, 0x00, 0xFF),
                function: Color32::from_rgb(0xC0, 0x00, 0xC0),
                string: Color32::from_rgb(0xC8, 0x00, 0x00),
                comment: Color32::from_rgb(0x00, 0x80, 0x00),
                number: Color32::from_rgb(0x10, 0x10, 0x10),
                operator: Color32::from_rgb(0x70, 0x70, 0x70),
                variable: Color32::from_rgb(0x10, 0x10, 0x10),
            }
        }
    }
}

const KEYWORDS: &[&str] = &[
    "ADD", "ALL", "ALTER", "AND", "ANY", "AS", "ASC", "AUTHORIZATION", "BACKUP", "BEGIN", "BETWEEN", "BREAK", "BY",
    "CASCADE", "CASE", "CATCH", "CHECK", "CHECKPOINT", "CLOSE", "CLUSTERED", "COLLATE", "COLUMN", "COMMIT", "CONSTRAINT",
    "CONTINUE", "CREATE", "CROSS", "CURSOR", "DATABASE", "DEALLOCATE", "DECLARE", "DEFAULT", "DELETE", "DENY", "DESC",
    "DISTINCT", "DROP", "ELSE", "END", "ESCAPE", "EXCEPT", "EXEC", "EXECUTE", "EXISTS", "FETCH", "FOR", "FOREIGN", "FROM",
    "FULL", "FUNCTION", "GO", "GOTO", "GRANT", "GROUP", "HAVING", "IDENTITY", "IF", "IN", "INDEX", "INNER", "INSERT",
    "INTERSECT", "INTO", "IS", "JOIN", "KEY", "LEFT", "LIKE", "MERGE", "NOCOUNT", "NOLOCK", "NONCLUSTERED", "NOT", "NULL",
    "OF", "OFF", "OFFSET", "ON", "OPEN", "OPTION", "OR", "ORDER", "OUTER", "OUTPUT", "OVER", "PARTITION", "PERCENT",
    "PRIMARY", "PRINT", "PROC", "PROCEDURE", "RAISERROR", "REFERENCES", "RESTORE", "RETURN", "RETURNS", "REVOKE", "RIGHT",
    "ROLLBACK", "ROWS", "SCHEMA", "SELECT", "SET", "TABLE", "THEN", "THROW", "TOP", "TRAN", "TRANSACTION", "TRIGGER",
    "TRUNCATE", "TRY", "UNION", "UNIQUE", "UPDATE", "USE", "USING", "VALUES", "VIEW", "WAITFOR", "WHEN", "WHERE", "WHILE",
    "WITH", "NEXT", "ONLY", "APPLY", "PIVOT", "UNPIVOT", "INT", "BIGINT", "SMALLINT", "TINYINT", "BIT", "DECIMAL",
    "NUMERIC", "MONEY", "FLOAT", "REAL", "DATE", "DATETIME", "DATETIME2", "DATETIMEOFFSET", "TIME", "CHAR", "VARCHAR",
    "NCHAR", "NVARCHAR", "TEXT", "NTEXT", "BINARY", "VARBINARY", "UNIQUEIDENTIFIER", "XML", "MAX", "SYSNAME",
];

const FUNCTIONS: &[&str] = &[
    "COUNT", "SUM", "AVG", "MIN", "MAX", "CAST", "CONVERT", "ISNULL", "COALESCE", "GETDATE", "GETUTCDATE",
    "SYSDATETIME", "DATEADD", "DATEDIFF", "DATEPART", "DATENAME", "LEN", "LEFT", "RIGHT", "SUBSTRING", "REPLACE", "UPPER",
    "LOWER", "LTRIM", "RTRIM", "TRIM", "CHARINDEX", "ROW_NUMBER", "RANK", "DENSE_RANK", "NEWID", "OBJECT_ID",
    "OBJECT_NAME", "DB_NAME", "DB_ID", "SCHEMA_NAME", "SUSER_SNAME", "SERVERPROPERTY", "STRING_AGG", "CONCAT",
    "FORMAT", "IIF", "TRY_CAST", "TRY_CONVERT", "NULLIF", "ABS", "ROUND", "OBJECT_DEFINITION", "STRING_SPLIT",
    "JSON_VALUE", "OPENJSON", "SCOPE_IDENTITY", "@@ROWCOUNT", "@@IDENTITY", "@@SPID", "@@VERSION", "@@ERROR",
    "@@TRANCOUNT", "@@SERVERNAME",
];

/// Colour a whole script.
pub fn highlight(text: &str, font: FontId, p: &Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |c: Color32| TextFormat { font_id: font.clone(), color: c, ..Default::default() };
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let start = i;
        let color;
        if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            color = p.comment;
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            color = p.comment;
        } else if c == b'\'' || ((c == b'N' || c == b'n') && bytes.get(i + 1) == Some(&b'\'')) {
            if c != b'\'' {
                i += 1;
            }
            i += 1;
            loop {
                if i >= bytes.len() {
                    break;
                }
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            color = p.string;
        } else if c == b'[' {
            while i < bytes.len() && bytes[i] != b']' && bytes[i] != b'\n' {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            color = p.text;
        } else if c.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            color = p.number;
        } else if c.is_ascii_alphabetic() || c == b'_' || c == b'@' || c == b'#' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'@' | b'#' | b'$')) {
                i += 1;
            }
            let word = text[start..i].to_ascii_uppercase();
            color = if FUNCTIONS.contains(&word.as_str()) {
                p.function
            } else if word.starts_with('@') {
                p.variable
            } else if KEYWORDS.contains(&word.as_str()) {
                p.keyword
            } else {
                p.text
            };
        } else if c.is_ascii_punctuation() {
            i += 1;
            color = p.operator;
        } else {
            // whitespace and anything else (including multi-byte characters)
            i += 1;
            while i < bytes.len() && !text.is_char_boundary(i) {
                i += 1;
            }
            color = p.text;
        }
        while i < bytes.len() && !text.is_char_boundary(i) {
            i += 1;
        }
        job.append(&text[start..i], 0.0, fmt(color));
    }
    job
}
