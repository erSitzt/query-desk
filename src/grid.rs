//! A results grid shared by query results, Activity Monitor and Profiler.

use eframe::egui::{self, vec2, Align, FontId, Layout, RichText};
use egui_extras::{Column, TableBuilder};

use crate::db::ResultSet;

/// What the person did in the grid this frame.
#[derive(Default)]
pub struct GridOut {
    pub clicked: Option<(usize, usize)>,
    pub double_clicked: Option<(usize, usize)>,
}

pub struct GridOpts {
    /// Highlight a whole row instead of a single cell.
    pub row_select: bool,
    pub stick_to_bottom: bool,
    pub row_numbers: bool,
}

impl Default for GridOpts {
    fn default() -> Self {
        GridOpts { row_select: false, stick_to_bottom: false, row_numbers: true }
    }
}

pub fn column_widths(set: &ResultSet) -> Vec<f32> {
    let ch_w = 7.6;
    set.columns
        .iter()
        .enumerate()
        .map(|(ci, c)| {
            let mut w = c.chars().count() + 1;
            for r in set.rows.iter().take(60) {
                w = w.max(r.get(ci).and_then(|v| v.as_ref()).map(|v| v.chars().count().min(60)).unwrap_or(4));
            }
            (w as f32 * ch_w + 18.0).clamp(48.0, 420.0)
        })
        .collect()
}

pub fn show(
    ui: &mut egui::Ui,
    id: egui::Id,
    set: &ResultSet,
    height: f32,
    sel: Option<(usize, usize)>,
    opts: &GridOpts,
    menu: &mut dyn FnMut(&mut egui::Ui, usize, usize),
) -> GridOut {
    let font = FontId::monospace(12.5);
    let widths = column_widths(set);
    let rn_w = (set.rows.len().max(1).to_string().len() as f32 * 7.6 + 14.0).max(34.0);
    let sel_bg = ui.visuals().selection.bg_fill;
    let weak = ui.visuals().weak_text_color();
    let mut out = GridOut::default();
    egui::ScrollArea::horizontal().id_salt(id.with("h")).auto_shrink([false, true]).show(ui, |ui| {
        let mut tb = TableBuilder::new(ui)
            .id_salt(id)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .min_scrolled_height(0.0)
            .max_scroll_height((height - 26.0).max(40.0))
            .stick_to_bottom(opts.stick_to_bottom)
            .auto_shrink([false, false]);
        if opts.row_numbers {
            tb = tb.column(Column::exact(rn_w));
        }
        for w in &widths {
            tb = tb.column(Column::initial(*w).at_least(30.0).clip(true));
        }
        tb.header(22.0, |mut h| {
            if opts.row_numbers {
                h.col(|_| {});
            }
            for (ci, c) in set.columns.iter().enumerate() {
                h.col(|ui| {
                    let name = if c.is_empty() { "(No column name)".to_string() } else { c.clone() };
                    let r = ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
                    if let Some(t) = set.types.get(ci) {
                        r.on_hover_text(t);
                    }
                });
            }
        })
        .body(|body| {
            body.rows(20.0, set.rows.len(), |mut row| {
                let ri = row.index();
                if opts.row_select {
                    row.set_selected(sel.map(|s| s.0) == Some(ri));
                }
                if opts.row_numbers {
                    row.col(|ui| {
                        ui.label(RichText::new((ri + 1).to_string()).font(font.clone()).color(weak));
                    });
                }
                for (ci, v) in set.rows[ri].iter().enumerate() {
                    let selected = !opts.row_select && sel == Some((ri, ci));
                    let (_, resp) = row.col(|ui| {
                        if selected {
                            ui.painter().rect_filled(ui.max_rect().expand2(vec2(4.0, 2.0)), 0.0, sel_bg);
                        }
                        match v {
                            Some(s) => {
                                let one_line: String = s.chars().take(2000).map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
                                ui.add(egui::Label::new(RichText::new(one_line).font(font.clone())).truncate().selectable(false));
                            }
                            None => {
                                ui.add(egui::Label::new(RichText::new("NULL").font(font.clone()).italics().color(weak)).selectable(false));
                            }
                        }
                    });
                    if resp.clicked() || resp.secondary_clicked() {
                        out.clicked = Some((ri, ci));
                    }
                    if resp.double_clicked() {
                        out.double_clicked = Some((ri, ci));
                    }
                    resp.context_menu(|ui| menu(ui, ri, ci));
                }
            });
        });
    });
    out
}

/// Results as fixed-width text, like "Results to Text".
pub fn as_text(set: &ResultSet) -> String {
    let widths: Vec<usize> = set
        .columns
        .iter()
        .enumerate()
        .map(|(ci, c)| {
            let mut w = c.chars().count().max(4);
            for r in &set.rows {
                w = w.max(r.get(ci).and_then(|v| v.as_ref()).map(|v| v.chars().count().min(256)).unwrap_or(4));
            }
            w
        })
        .collect();
    let mut out = String::new();
    let line = |vals: Vec<String>| -> String {
        vals.iter()
            .zip(&widths)
            .map(|(v, w)| {
                let v: String = v.chars().take(*w).map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
                format!("{v:<w$}", w = *w)
            })
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end()
            .to_string()
    };
    out.push_str(&line(set.columns.clone()));
    out.push('\n');
    out.push_str(&widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join(" "));
    out.push('\n');
    for r in &set.rows {
        out.push_str(&line(r.iter().map(|v| v.clone().unwrap_or_else(|| "NULL".into())).collect()));
        out.push('\n');
    }
    out.push_str(&format!("\n({} row{} affected)\n", set.rows.len(), if set.rows.len() == 1 { "" } else { "s" }));
    out
}

pub fn to_tsv(set: &ResultSet, headers: bool) -> String {
    let mut out = String::new();
    if headers {
        out.push_str(&set.columns.join("\t"));
        out.push('\n');
    }
    for r in &set.rows {
        out.push_str(&r.iter().map(|v| v.clone().unwrap_or_else(|| "NULL".into())).collect::<Vec<_>>().join("\t"));
        out.push('\n');
    }
    out
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn to_csv(set: &ResultSet) -> String {
    let mut out = set.columns.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(",");
    out.push('\n');
    for r in &set.rows {
        out.push_str(&r.iter().map(|v| v.as_deref().map(csv_field).unwrap_or_default()).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

pub fn save_csv(set: &ResultSet) {
    let Some(path) = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("results.csv").save_file() else { return };
    let _ = std::fs::write(path, to_csv(set));
}

/// The usual copy menu for a grid cell. Returns text to put on the clipboard.
pub fn copy_menu(ui: &mut egui::Ui, set: &ResultSet, ri: usize, ci: usize) -> Option<String> {
    let mut out = None;
    if ui.button("Copy").clicked() {
        out = Some(set.rows[ri][ci].clone().unwrap_or_else(|| "NULL".into()));
        ui.close();
    }
    if ui.button("Copy Row").clicked() {
        out = Some(set.rows[ri].iter().map(|v| v.clone().unwrap_or_else(|| "NULL".into())).collect::<Vec<_>>().join("\t"));
        ui.close();
    }
    if ui.button("Copy with Headers (all rows)").clicked() {
        out = Some(to_tsv(set, true));
        ui.close();
    }
    ui.separator();
    if ui.button("Save Results As CSV…").clicked() {
        ui.close();
        save_csv(set);
    }
    out
}
