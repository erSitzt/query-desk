//! Import and export of flat files: export a table or query to CSV, and
//! import a CSV/text file into a new or existing table.

use eframe::egui::{self, RichText};

use crate::db::{lit, quote, ResultSet};
use crate::grid;
use crate::perms::combo;
use crate::task::{Cx, Done, Page, TaskOut};

// ================================================================ CSV reading and writing

/// Split delimited text into records, honouring quotes ("" inside quotes is one quote).
pub fn parse_delimited(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut at_start = true;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if at_start => {
                quoted = true;
                at_start = false;
            }
            c if c == delim => {
                row.push(std::mem::take(&mut field));
                at_start = true;
            }
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut row));
                at_start = true;
            }
            c => {
                field.push(c);
                at_start = false;
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        out.push(row);
    }
    out.retain(|r| !(r.len() == 1 && r[0].is_empty()));
    out
}

/// The delimiter that splits the first lines most consistently.
pub fn guess_delimiter(text: &str) -> char {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).take(10).collect();
    let mut best = (',', 0usize);
    for d in [',', ';', '\t', '|'] {
        let counts: Vec<usize> = lines.iter().map(|l| l.matches(d).count()).collect();
        let first = counts.first().copied().unwrap_or(0);
        if first > 0 && counts.iter().all(|c| *c == first) && first > best.1 {
            best = (d, first);
        }
    }
    if best.1 == 0 {
        // Not perfectly consistent: take whichever appears most on the first line.
        let first = lines.first().copied().unwrap_or("");
        return [',', ';', '\t', '|'].into_iter().max_by_key(|d| first.matches(*d).count()).unwrap_or(',');
    }
    best.0
}

pub fn write_delimited(set: &ResultSet, delim: char, header: bool) -> String {
    let field = |s: &str| {
        if s.contains(delim) || s.contains('"') || s.contains('\n') || s.contains('\r') || s.starts_with(' ') || s.ends_with(' ') {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_string()
        }
    };
    let sep = delim.to_string();
    let mut out = String::new();
    if header {
        out.push_str(&set.columns.iter().map(|c| field(c)).collect::<Vec<_>>().join(&sep));
        out.push_str("\r\n");
    }
    for r in &set.rows {
        out.push_str(&r.iter().map(|v| v.as_deref().map(field).unwrap_or_default()).collect::<Vec<_>>().join(&sep));
        out.push_str("\r\n");
    }
    out
}

// ================================================================ type guessing

#[derive(Clone, Debug, PartialEq)]
pub struct ImportCol {
    pub include: bool,
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    /// Numbers written with a decimal comma (1,5) are sent as 1.5.
    pub comma_decimal: bool,
}

fn is_int(v: &str) -> bool {
    let v = v.strip_prefix('-').unwrap_or(v);
    !v.is_empty() && v.len() < 19 && v.chars().all(|c| c.is_ascii_digit())
}

fn decimal_parts(v: &str, sep: char) -> Option<(usize, usize)> {
    let v = v.strip_prefix('-').unwrap_or(v);
    let (a, b) = v.split_once(sep)?;
    if a.is_empty() && b.is_empty() || !a.chars().all(|c| c.is_ascii_digit()) || !b.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((a.len().max(1), b.len()))
}

fn is_date(v: &str) -> bool {
    chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok()
}

fn is_datetime(v: &str) -> bool {
    ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"].iter().any(|f| chrono::NaiveDateTime::parse_from_str(v, f).is_ok())
}

/// Pick a SQL type that fits every non-empty value in a column.
pub fn guess_type(values: &[&str], delim: char) -> (String, bool) {
    let vals: Vec<&str> = values.iter().map(|v| v.trim()).filter(|v| !v.is_empty()).collect();
    if vals.is_empty() {
        return ("nvarchar(50)".into(), false);
    }
    if vals.iter().all(|v| is_int(v)) {
        let big = vals.iter().any(|v| v.parse::<i64>().map_or(true, |n| n > i32::MAX as i64 || n < i32::MIN as i64));
        // Leading zeros (postcodes, ids) are text.
        if !vals.iter().any(|v| v.len() > 1 && v.trim_start_matches('-').starts_with('0')) {
            return (if big { "bigint" } else { "int" }.into(), false);
        }
    }
    for (sep, comma) in [('.', false), (',', true)] {
        if comma && delim == ',' {
            continue;
        }
        let parts: Option<Vec<(usize, usize)>> = vals.iter().map(|v| if is_int(v) { Some((v.trim_start_matches('-').len(), 0)) } else { decimal_parts(v, sep) }).collect();
        if let Some(p) = parts {
            if p.iter().any(|(_, s)| *s > 0) {
                let int = p.iter().map(|x| x.0).max().unwrap_or(1);
                let scale = p.iter().map(|x| x.1).max().unwrap_or(0).min(10);
                let prec = (int + scale).clamp(scale + 1, 38);
                return (format!("decimal({prec}, {scale})"), comma);
            }
        }
    }
    let lower: Vec<String> = vals.iter().map(|v| v.to_lowercase()).collect();
    if lower.iter().all(|v| v == "true" || v == "false") {
        return ("bit".into(), false);
    }
    if vals.iter().all(|v| is_date(v)) {
        return ("date".into(), false);
    }
    if vals.iter().all(|v| is_datetime(v) || is_date(v)) {
        return ("datetime2(7)".into(), false);
    }
    let max = vals.iter().map(|v| v.chars().count()).max().unwrap_or(1);
    let n = [10, 50, 100, 255, 500, 1000, 4000].into_iter().find(|n| *n >= max);
    (match n {
        Some(n) => format!("nvarchar({n})"),
        None => "nvarchar(max)".into(),
    }, false)
}

// ================================================================ import

pub struct Import {
    pub db: String,
    pub path: Option<std::path::PathBuf>,
    pub text: String,
    pub delim: char,
    pub header: bool,
    pub records: Vec<Vec<String>>,
    pub cols: Vec<ImportCol>,
    pub schema: String,
    pub table: String,
    pub append: bool,
    pub empty_is_null: bool,
    tables: Vec<String>,
    schemas: Vec<String>,
    queue: Vec<String>,
    sent: usize,
    total: usize,
    status: String,
    busy: bool,
    preview: ResultSet,
}

const ROWS_PER_INSERT: usize = 500;
const STATEMENTS_PER_REQUEST: usize = 10;

impl Import {
    pub fn new(db: &str, target: Option<(&str, &str)>) -> Self {
        Import {
            db: db.into(),
            path: None,
            text: String::new(),
            delim: ',',
            header: true,
            records: Vec::new(),
            cols: Vec::new(),
            schema: target.map_or("dbo", |t| t.0).into(),
            table: target.map(|t| t.1.to_string()).unwrap_or_default(),
            append: target.is_some(),
            empty_is_null: true,
            tables: Vec::new(),
            schemas: Vec::new(),
            queue: Vec::new(),
            sent: 0,
            total: 0,
            status: String::new(),
            busy: false,
            preview: ResultSet::default(),
        }
    }

    pub fn load_text(&mut self, text: String, file_stem: &str) {
        self.delim = guess_delimiter(&text);
        self.text = text;
        if self.table.is_empty() {
            self.table = file_stem.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
        }
        self.reparse();
    }

    pub fn reparse(&mut self) {
        self.records = parse_delimited(&self.text, self.delim);
        let width = self.records.iter().map(|r| r.len()).max().unwrap_or(0);
        let names: Vec<String> = if self.header {
            let first = self.records.first().cloned().unwrap_or_default();
            (0..width).map(|i| first.get(i).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("Column{}", i + 1))).collect()
        } else {
            (0..width).map(|i| format!("Column{}", i + 1)).collect()
        };
        let body: Vec<Vec<String>> = self.body().to_vec();
        self.cols = (0..width)
            .map(|i| {
                let vals: Vec<&str> = body.iter().map(|r| r.get(i).map(String::as_str).unwrap_or("")).collect();
                let (ty, comma) = guess_type(&vals, self.delim);
                ImportCol { include: true, name: names[i].clone(), ty, nullable: true, comma_decimal: comma }
            })
            .collect();
        self.preview = ResultSet {
            columns: names,
            types: Vec::new(),
            rows: body.iter().take(50).map(|r| (0..width).map(|i| r.get(i).cloned()).collect()).collect(),
            truncated: false,
        };
    }

    fn body(&self) -> &[Vec<String>] {
        if self.header && !self.records.is_empty() {
            &self.records[1..]
        } else {
            &self.records
        }
    }

    /// CREATE TABLE (unless appending) and the INSERT statements.
    pub fn statements(&self) -> Result<Vec<String>, String> {
        if self.table.trim().is_empty() {
            return Err("Enter a table name.".into());
        }
        let cols: Vec<(usize, &ImportCol)> = self.cols.iter().enumerate().filter(|(_, c)| c.include).collect();
        if cols.is_empty() {
            return Err("Include at least one column.".into());
        }
        let tbl = format!("{}.{}", quote(self.schema.trim()), quote(self.table.trim()));
        let mut out = Vec::new();
        if !self.append {
            let defs: Vec<String> = cols.iter().map(|(_, c)| format!("    {} {} {}", quote(&c.name), c.ty, if c.nullable { "NULL" } else { "NOT NULL" })).collect();
            out.push(format!("CREATE TABLE {tbl} (\n{}\n)", defs.join(",\n")));
        }
        let names = cols.iter().map(|(_, c)| quote(&c.name)).collect::<Vec<_>>().join(", ");
        for chunk in self.body().chunks(ROWS_PER_INSERT) {
            let rows: Vec<String> = chunk
                .iter()
                .map(|r| {
                    let vals: Vec<String> = cols
                        .iter()
                        .map(|(i, c)| {
                            let v = r.get(*i).map(String::as_str).unwrap_or("");
                            if v.trim().is_empty() && (self.empty_is_null || !c.ty.starts_with("nvarchar")) {
                                return "NULL".to_string();
                            }
                            let v = if c.comma_decimal { v.trim().replace(',', ".") } else { v.to_string() };
                            if c.ty.starts_with("nvarchar") { lit(&v) } else { lit(v.trim()) }
                        })
                        .collect();
                    format!("({})", vals.join(", "))
                })
                .collect();
            out.push(format!("INSERT INTO {tbl} ({names}) VALUES\n{}", rows.join(",\n")));
        }
        Ok(out)
    }

    fn send_next(&mut self, cx: &mut Cx) {
        if self.queue.is_empty() {
            return;
        }
        let n = STATEMENTS_PER_REQUEST.min(self.queue.len());
        let mut batch: Vec<String> = self.queue.drain(..n).collect();
        batch.insert(0, format!("USE {}", quote(&self.db)));
        self.sent += n;
        cx.run_batches("insert", batch, 10);
    }
}

impl Page for Import {
    fn title(&self) -> String {
        format!("Import Flat File – {}", self.db)
    }
    fn start(&mut self, cx: &mut Cx) {
        cx.run(
            "lists",
            format!(
                "USE {};\nSELECT s.name + N'.' + t.name FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.is_ms_shipped = 0 ORDER BY 1;\nSELECT name FROM sys.schemas WHERE schema_id < 16384 AND name NOT IN (N'sys', N'INFORMATION_SCHEMA', N'guest') ORDER BY name",
                quote(&self.db)
            ),
        );
    }
    fn done(&mut self, d: Done, cx: &mut Cx) {
        match d.tag.as_str() {
            "lists" => {
                let col = |s: &ResultSet| (0..s.rows.len()).map(|r| s.cell(r, 0).to_string()).collect::<Vec<_>>();
                self.tables = col(&d.set(0));
                self.schemas = col(&d.set(1));
            }
            "insert" => {
                if let Some(e) = d.errors.first() {
                    self.busy = false;
                    self.queue.clear();
                    self.status = format!("Error: {e} (stopped after about {} of {} statements; rows sent before this are kept)", self.sent, self.total);
                    cx.out.push(TaskOut::RefreshTree);
                    return;
                }
                if self.queue.is_empty() {
                    self.busy = false;
                    self.status = format!("Imported {} rows into {}.{}.", self.body().len(), self.schema.trim(), self.table.trim());
                    self.append = true;
                    cx.out.push(TaskOut::RefreshTree);
                } else {
                    self.status = format!("Importing… {} of {} statements", self.sent, self.total);
                    self.send_next(cx);
                }
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Choose File…").clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter("Delimited text", &["csv", "txt", "tsv", "tab"]).pick_file() {
                    match std::fs::read(&p) {
                        Ok(bytes) => {
                            let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                            self.load_text(crate::app::decode_text(&bytes), &stem);
                            self.path = Some(p);
                            self.status.clear();
                        }
                        Err(e) => self.status = format!("Error: could not read the file: {e}"),
                    }
                }
            }
            match &self.path {
                Some(p) => ui.label(p.display().to_string()),
                None => ui.label(RichText::new("No file chosen (CSV or other delimited text).").weak()),
            };
        });
        if self.text.is_empty() {
            return;
        }
        let mut reparse = false;
        ui.horizontal(|ui| {
            ui.label("Delimiter");
            for (d, l) in [(',', "Comma"), (';', "Semicolon"), ('\t', "Tab"), ('|', "Pipe")] {
                if ui.radio_value(&mut self.delim, d, l).changed() {
                    reparse = true;
                }
            }
            ui.separator();
            if ui.checkbox(&mut self.header, "First row has column names").changed() {
                reparse = true;
            }
            ui.checkbox(&mut self.empty_is_null, "Empty values become NULL");
        });
        if reparse {
            self.reparse();
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.append, false, "Create a new table");
            ui.radio_value(&mut self.append, true, "Add rows to an existing table");
        });
        ui.horizontal(|ui| {
            if self.append {
                let mut pick = format!("{}.{}", self.schema, self.table);
                combo(ui, "imp_tbl", "choose a table", &mut pick, &self.tables, 280.0);
                if let Some((s, t)) = pick.split_once('.') {
                    self.schema = s.into();
                    self.table = t.into();
                }
            } else {
                ui.label("Schema");
                combo(ui, "imp_sch", "dbo", &mut self.schema, &self.schemas, 120.0);
                ui.label("Table");
                ui.add_sized([280.0, 20.0], egui::TextEdit::singleline(&mut self.table));
            }
        });
        ui.label(RichText::new(format!("{} rows found", self.body().len())).weak());
        let h = (ui.available_height() - 60.0).max(160.0);
        egui::ScrollArea::vertical().id_salt("imp").max_height(h).show(ui, |ui| {
            ui.label(RichText::new("Columns").strong());
            egui::Grid::new("impcols").striped(true).num_columns(4).show(ui, |ui| {
                for h in ["Import", "Column name", "Type", "Allow nulls"] {
                    ui.label(RichText::new(h).weak());
                }
                ui.end_row();
                let append = self.append;
                for c in &mut self.cols {
                    ui.checkbox(&mut c.include, "");
                    ui.add_sized([260.0, 20.0], egui::TextEdit::singleline(&mut c.name));
                    ui.add_enabled_ui(!append, |ui| ui.add_sized([180.0, 20.0], egui::TextEdit::singleline(&mut c.ty)));
                    ui.add_enabled(!append, egui::Checkbox::new(&mut c.nullable, ""));
                    ui.end_row();
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Preview (first 50 rows)").strong());
            grid::show(ui, egui::Id::unique("imp_prev"), &self.preview, 240.0, None, &grid::GridOpts::default(), &mut |_, _, _| {});
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.busy, egui::Button::new("Script to New Query")).clicked() {
                match self.statements() {
                    Ok(s) => {
                        let text = format!("USE {}\nGO\n{}", quote(&self.db), s.iter().map(|x| format!("{x}\nGO\n")).collect::<String>());
                        cx.script(Some(&self.db), text, &format!("Import {}.sql", self.table.trim()));
                    }
                    Err(e) => self.status = format!("Error: {e}"),
                }
            }
            let go = egui::Button::new(RichText::new("Import").strong().color(egui::Color32::WHITE)).fill(crate::ui::ACCENT);
            if ui.add_enabled(cx.ready && !self.busy, go).clicked() {
                match self.statements() {
                    Ok(s) => {
                        self.total = s.len();
                        self.sent = 0;
                        self.queue = s;
                        self.busy = true;
                        self.status = "Importing…".into();
                        self.send_next(cx);
                    }
                    Err(e) => self.status = format!("Error: {e}"),
                }
            }
            if self.busy {
                ui.add(egui::ProgressBar::new(self.sent as f32 / self.total.max(1) as f32).desired_width(160.0));
            }
            if !self.status.is_empty() {
                let c = if self.status.starts_with("Error") { egui::Color32::from_rgb(0xC0, 0x40, 0x40) } else { ui.visuals().weak_text_color() };
                ui.add(egui::Label::new(RichText::new(&self.status).color(c)).wrap());
            }
        });
    }
}

// ================================================================ export

pub struct Export {
    pub db: String,
    pub from_query: bool,
    pub table: String,
    pub query: String,
    pub delim: char,
    pub header: bool,
    pub bom: bool,
    tables: Vec<String>,
    status: String,
    busy: bool,
    target: Option<std::path::PathBuf>,
}

impl Export {
    pub fn new(db: &str, table: Option<&str>) -> Self {
        Export { db: db.into(), from_query: false, table: table.unwrap_or_default().into(), query: String::new(), delim: ',', header: true, bom: true, tables: Vec::new(), status: String::new(), busy: false, target: None }
    }

    pub fn source_sql(&self) -> Result<String, String> {
        if self.from_query {
            if self.query.trim().is_empty() {
                return Err("Write the query to export.".into());
            }
            Ok(self.query.clone())
        } else {
            let (s, t) = self.table.split_once('.').ok_or("Choose a table.")?;
            Ok(format!("SELECT * FROM {}.{}", quote(s), quote(t)))
        }
    }
}

impl Page for Export {
    fn title(&self) -> String {
        format!("Export Data – {}", self.db)
    }
    fn start(&mut self, cx: &mut Cx) {
        cx.run(
            "tables",
            format!("USE {};\nSELECT s.name + N'.' + o.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 ORDER BY 1", quote(&self.db)),
        );
    }
    fn done(&mut self, d: Done, _cx: &mut Cx) {
        match d.tag.as_str() {
            "tables" => {
                let s = d.set(0);
                self.tables = (0..s.rows.len()).map(|r| s.cell(r, 0).to_string()).collect();
            }
            "export" => {
                self.busy = false;
                if let Some(e) = d.errors.first() {
                    self.status = format!("Error: {e}");
                    return;
                }
                let Some(set) = d.sets.into_iter().next() else {
                    self.status = "Error: the query returned no result set.".into();
                    return;
                };
                let mut text = write_delimited(&set, self.delim, self.header);
                if self.bom {
                    text.insert(0, '\u{FEFF}');
                }
                let Some(path) = self.target.take() else { return };
                self.status = match std::fs::write(&path, text) {
                    Ok(()) => format!("Exported {} rows to {}.", set.rows.len(), path.display()),
                    Err(e) => format!("Error: could not write the file: {e}"),
                };
            }
            _ => {}
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        ui.heading(self.title());
        ui.separator();
        ui.label(RichText::new("Source").strong());
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.from_query, false, "A table or view");
            ui.radio_value(&mut self.from_query, true, "The result of a query");
        });
        if self.from_query {
            ui.add(egui::TextEdit::multiline(&mut self.query).code_editor().desired_rows(8).desired_width(f32::INFINITY).hint_text("SELECT …"));
        } else {
            combo(ui, "exp_tbl", "choose a table or view", &mut self.table, &self.tables, 320.0);
        }
        ui.add_space(6.0);
        ui.label(RichText::new("File format").strong());
        ui.horizontal(|ui| {
            ui.label("Delimiter");
            for (d, l) in [(',', "Comma"), (';', "Semicolon"), ('\t', "Tab"), ('|', "Pipe")] {
                ui.radio_value(&mut self.delim, d, l);
            }
        });
        ui.checkbox(&mut self.header, "Column names in the first row");
        ui.checkbox(&mut self.bom, "UTF-8 with byte order mark (opens correctly in Excel)");
        ui.separator();
        ui.horizontal(|ui| {
            let go = egui::Button::new(RichText::new("Export…").strong().color(egui::Color32::WHITE)).fill(crate::ui::ACCENT);
            if ui.add_enabled(cx.ready && !self.busy, go).clicked() {
                match self.source_sql() {
                    Err(e) => self.status = format!("Error: {e}"),
                    Ok(sql) => {
                        let ext = if self.delim == '\t' { "tsv" } else { "csv" };
                        let name = if self.from_query { format!("export.{ext}") } else { format!("{}.{ext}", self.table) };
                        if let Some(p) = rfd::FileDialog::new().add_filter("Delimited text", &[ext, "txt"]).set_file_name(&name).save_file() {
                            self.target = Some(p);
                            self.busy = true;
                            self.status = "Exporting…".into();
                            cx.run_batches("export", vec![format!("USE {};\n{sql}", quote(&self.db))], usize::MAX);
                        }
                    }
                }
            }
            if self.busy {
                ui.spinner();
            }
            if !self.status.is_empty() {
                let c = if self.status.starts_with("Error") { egui::Color32::from_rgb(0xC0, 0x40, 0x40) } else { ui.visuals().weak_text_color() };
                ui.add(egui::Label::new(RichText::new(&self.status).color(c)).wrap());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quotes_newlines_and_guesses_delimiter() {
        let t = "id;name;note\r\n1;\"Smith; John\";\"said \"\"hi\"\"\nnext line\"\r\n2;Amy;\r\n";
        assert_eq!(guess_delimiter(t), ';');
        let r = parse_delimited(t, ';');
        assert_eq!(r.len(), 3);
        assert_eq!(r[1], vec!["1", "Smith; John", "said \"hi\"\nnext line"]);
        assert_eq!(r[2], vec!["2", "Amy", ""]);
    }

    #[test]
    fn guesses_types() {
        assert_eq!(guess_type(&["1", "22", ""], ',').0, "int");
        assert_eq!(guess_type(&["1", "9999999999"], ',').0, "bigint");
        assert_eq!(guess_type(&["01234", "55555"], ',').0, "nvarchar(10)", "postcodes keep leading zeros");
        assert_eq!(guess_type(&["1.5", "22.25"], ',').0, "decimal(4, 2)");
        assert_eq!(guess_type(&["1,5", "22,25"], ';'), ("decimal(4, 2)".into(), true));
        assert_eq!(guess_type(&["2024-01-31", "2023-12-01"], ',').0, "date");
        assert_eq!(guess_type(&["2024-01-31 10:00:00", "2024-01-31"], ',').0, "datetime2(7)");
        assert_eq!(guess_type(&["true", "FALSE"], ',').0, "bit");
        assert_eq!(guess_type(&["hello"], ',').0, "nvarchar(10)");
    }

    #[test]
    fn import_builds_create_and_inserts() {
        let mut i = Import::new("Shop", None);
        i.load_text("id;price;name\n1;2,50;Tea\n2;;O'Brien\n".into(), "my prices");
        assert_eq!(i.table, "my_prices");
        let s = i.statements().unwrap();
        assert_eq!(s.len(), 2);
        assert!(s[0].contains("CREATE TABLE [dbo].[my_prices]") && s[0].contains("[price] decimal(3, 2) NULL"), "{}", s[0]);
        assert!(s[1].contains("(N'1', N'2.50', N'Tea'),\n(N'2', NULL, N'O''Brien')"), "{}", s[1]);
    }

    #[test]
    fn export_round_trips() {
        let set = ResultSet { columns: vec!["a".into(), "b".into()], types: vec![], rows: vec![vec![Some("x,y".into()), None], vec![Some("q\"".into()), Some("1".into())]], truncated: false };
        let t = write_delimited(&set, ',', true);
        assert_eq!(t, "a,b\r\n\"x,y\",\r\n\"q\"\"\",1\r\n");
        assert_eq!(parse_delimited(&t, ','), vec![vec!["a", "b"], vec!["x,y", ""], vec!["q\"", "1"]]);
    }
}
