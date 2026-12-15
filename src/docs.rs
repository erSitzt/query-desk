//! The documents area: tab strip, SQL editor with find/replace, results, messages and plans.

use eframe::egui::{self, Align, Color32, FontId, Layout, RichText};

use crate::activity::ActivityAction;
use crate::app::{byte_to_char, char_to_byte, App, Doc, ResultView, Tab};
use crate::grid;
use crate::plan;
use crate::profiler::ProfilerAction;
use crate::sql;
use crate::ui::ACCENT;

impl App {
    pub fn documents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.docs.is_empty() {
            let mut act = 0;
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.label(RichText::new("No query windows open").size(18.0).weak());
                ui.add_space(10.0);
                if ui.button(crate::ui::keys("New Query   ⌘N")).clicked() {
                    act = 1;
                }
                if ui.button(crate::ui::keys("Open File…   ⌘O")).clicked() {
                    act = 2;
                }
                if ui.button("Connect to a server…").clicked() {
                    act = 3;
                }
            });
            match act {
                1 => self.new_query_here(ctx),
                2 => self.open_file(ctx),
                3 => self.open_connect(None),
                _ => {}
            }
            return;
        }

        // tab strip
        let mut close = None;
        let mut activate = None;
        egui::ScrollArea::horizontal().id_salt("tabstrip").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let dark = ui.visuals().dark_mode;
                let (tab_bg, tab_active_bg, tab_border, tab_hover) = if dark {
                    (Color32::from_rgb(0x32, 0x34, 0x3B), Color32::from_rgb(0x1C, 0x1D, 0x21), Color32::from_gray(78), Color32::from_rgb(0x3E, 0x41, 0x4A))
                } else {
                    (Color32::from_rgb(0xE2, 0xE5, 0xEC), Color32::WHITE, Color32::from_rgb(0xC6, 0xCB, 0xD5), Color32::from_rgb(0xD6, 0xDA, 0xE3))
                };
                for (i, d) in self.docs.iter().enumerate() {
                    let active = i == self.active;
                    let fill = if active { tab_active_bg } else { tab_bg };
                    let fr = egui::Frame::new()
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0, tab_border))
                        .inner_margin(egui::Margin { left: 10, right: 4, top: 4, bottom: 4 })
                        .corner_radius(egui::CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 });
                    let r = fr.show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let label = d.title();
                            let strong = ui.visuals().strong_text_color();
                            let txt = if active { RichText::new(&label).strong().color(strong) } else { RichText::new(&label) };
                            let l = ui.add(egui::Label::new(txt).sense(egui::Sense::click()).selectable(false));
                            if close_button(ui, active, tab_hover).on_hover_text(crate::ui::keys("Close (⌘W)")).clicked() {
                                close = Some(d.uid());
                            }
                            l
                        })
                        .inner
                    });
                    if active {
                        let rect = r.response.rect;
                        ui.painter().line_segment([rect.left_top() + egui::vec2(1.0, 1.0), rect.right_top() + egui::vec2(-1.0, 1.0)], egui::Stroke::new(3.0, ACCENT));
                    }
                    let tip = match d {
                        Doc::Query(t) => match &t.info {
                            Some(info) => format!("{} – {} ({})", info.server, t.database, t.login),
                            None => "Not connected".into(),
                        },
                        _ => d.title(),
                    };
                    if r.inner.on_hover_text(tip).clicked() {
                        activate = Some(i);
                    }
                }
            });
        });
        if let Some(i) = activate {
            self.active = i;
        }
        if let Some(uid) = close {
            self.close_doc(uid, false);
            if self.docs.is_empty() {
                return;
            }
        }

        let font_size = self.settings.font_size;
        let dark = self.settings.dark;
        let as_text = self.settings.results_as_text;
        let ai = self.active.min(self.docs.len() - 1);
        let catalog = match self.docs.get(ai) {
            Some(Doc::Query(t)) => t.server_uid.and_then(|u| self.catalogs.get(&(u, t.database.clone())).cloned()),
            _ => None,
        };
        let mut open_query: Option<(String, Option<String>, usize)> = None;
        let mut copy: Option<String> = None;
        let mut task_out = None;
        match &mut self.docs[ai] {
            Doc::Query(t) => {
                let total_h = ui.available_height();
                if t.show_results {
                    egui::Panel::bottom(format!("results{}", t.uid))
                        .resizable(true)
                        .default_size(total_h * 0.48)
                        .size_range(80.0..=(total_h - 60.0).max(100.0))
                        .frame(egui::Frame::new())
                        .show(ui, |ui| results_pane(ui, t, ctx, as_text));
                }
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    if t.find.open {
                        find_bar(ui, t, ctx);
                    }
                    editor(ui, t, font_size, dark, catalog.as_deref());
                    let font = FontId::monospace(font_size);
                    completion_popup(ui, t, &font);
                });
            }
            Doc::Activity(a) => {
                let suid = a.server_uid;
                match a.ui(ui) {
                    Some(ActivityAction::OpenQuery(q, db)) => open_query = Some((q, db, suid)),
                    Some(ActivityAction::Copy(c)) => copy = Some(c),
                    None => {}
                }
            }
            Doc::Task(t) => {
                let out = t.ui(ui);
                if !out.is_empty() {
                    task_out = Some((t.uid, t.server_uid, out));
                }
            }
            Doc::Edit(e) => match e.ui(ui) {
                Some(crate::editor::EditorAction::Copy(c)) => copy = Some(c),
                None => {}
            },
            Doc::Profiler(p) => {
                let suid = p.server_uid;
                match p.ui(ui) {
                    Some(ProfilerAction::OpenQuery(q, db)) => open_query = Some((q, db, suid)),
                    Some(ProfilerAction::Copy(c)) => copy = Some(c),
                    None => {}
                }
            }
        }
        if let Some(c) = copy {
            ctx.copy_text(c);
        }
        if let Some((uid, suid, out)) = task_out {
            self.task_out(ctx, uid, suid, out);
        }
        if let Some((q, db, suid)) = open_query {
            let suid = self.server_idx(suid).map(|_| suid);
            self.new_query(ctx, suid, db, q, None, false);
        }
    }
}

/// In SQLCMD mode, command lines (:setvar, :connect, !! …) get a grey background.
fn mark_sqlcmd_lines(job: &mut egui::text::LayoutJob, text: &str, dark: bool) {
    let mut ranges = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        if crate::sqlcmd::is_command(line) {
            ranges.push(at..at + line.len());
        }
        at += line.len() + 1;
    }
    if ranges.is_empty() {
        return;
    }
    let bg = if dark { Color32::from_gray(60) } else { Color32::from_gray(222) };
    for s in &mut job.sections {
        if ranges.iter().any(|r| r.contains(&s.byte_range.start.0)) {
            s.format.background = bg;
        }
    }
}

fn editor_id(t: &Tab) -> egui::Id {
    egui::Id::unique(("editor_text", t.uid))
}

/// Move the editor's selection to [a, b) (char indices) and give it focus.
fn select_range(ctx: &egui::Context, t: &Tab, a: usize, b: usize) {
    let id = editor_id(t);
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(a), egui::text::CCursor::new(b))));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

fn find_next(t: &mut Tab, from_char: usize) -> Option<(usize, usize)> {
    if t.find.needle.is_empty() {
        return None;
    }
    let (hay, needle) = if t.find.match_case {
        (t.text.clone(), t.find.needle.clone())
    } else {
        (t.text.to_ascii_lowercase(), t.find.needle.to_ascii_lowercase())
    };
    let start = char_to_byte(&t.text, from_char);
    let pos = hay[start..].find(&needle).map(|p| p + start).or_else(|| hay.find(&needle))?;
    let a = byte_to_char(&t.text, pos);
    Some((a, a + t.find.needle.chars().count()))
}

fn find_bar(ui: &mut egui::Ui, t: &mut Tab, ctx: &egui::Context) {
    let mut go_next = false;
    let mut replace_one = false;
    let mut replace_all = false;
    egui::Frame::new().fill(ui.visuals().faint_bg_color).inner_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut t.find.needle).hint_text("Find").desired_width(220.0));
            if t.find.focus {
                r.request_focus();
                t.find.focus = false;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go_next = true;
            }
            if ui.button("Find Next").clicked() {
                go_next = true;
            }
            ui.checkbox(&mut t.find.match_case, "Match case");
            if ui.small_button(if t.find.replace_open { "Hide replace" } else { "Replace…" }).clicked() {
                t.find.replace_open = !t.find.replace_open;
            }
            ui.label(RichText::new(&t.find.status).weak());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("×").on_hover_text("Close (Esc)").clicked() {
                    t.find.open = false;
                }
            });
        });
        if t.find.replace_open {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut t.find.replacement).hint_text("Replace with").desired_width(220.0));
                if ui.button("Replace").clicked() {
                    replace_one = true;
                }
                if ui.button("Replace All").clicked() {
                    replace_all = true;
                }
            });
        }
    });
    if replace_all && !t.find.needle.is_empty() {
        let mut count = 0;
        let mut from = 0;
        while let Some((a, b)) = find_next(t, from) {
            if a < from && count > 0 {
                break;
            }
            let (ba, bb) = (char_to_byte(&t.text, a), char_to_byte(&t.text, b));
            t.text.replace_range(ba..bb, &t.find.replacement.clone());
            from = a + t.find.replacement.chars().count();
            count += 1;
            if count > 100_000 {
                break;
            }
        }
        t.find.status = format!("{count} replaced");
    }
    if replace_one {
        if let Some((a, b)) = t.sel.map(|(x, y)| (x.min(y), x.max(y))) {
            let (ba, bb) = (char_to_byte(&t.text, a), char_to_byte(&t.text, b));
            let cur = &t.text[ba..bb];
            let same = if t.find.match_case { cur == t.find.needle } else { cur.eq_ignore_ascii_case(&t.find.needle) };
            if same && b > a {
                t.text.replace_range(ba..bb, &t.find.replacement.clone());
                t.sel = Some((a, a + t.find.replacement.chars().count()));
            }
        }
        go_next = true;
    }
    if go_next {
        let from = t.sel.map(|(a, b)| a.max(b)).unwrap_or(0);
        match find_next(t, from) {
            Some((a, b)) => {
                t.find.status = String::new();
                t.pending_cursor = Some((a, b));
                select_range(ctx, t, a, b);
            }
            None => t.find.status = "Not found".into(),
        }
    }
}

/// Lines touched by the selection (or the cursor line), as byte ranges of line starts.
fn selected_lines(t: &Tab) -> (usize, usize) {
    let (a, b) = t.sel.map(|(x, y)| (x.min(y), x.max(y))).unwrap_or((0, 0));
    let ba = char_to_byte(&t.text, a);
    let mut bb = char_to_byte(&t.text, b);
    if bb > ba && t.text[..bb].ends_with('\n') {
        bb -= 1;
    }
    let start = t.text[..ba].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let end = t.text[bb..].find('\n').map(|p| p + bb).unwrap_or(t.text.len());
    (start, end)
}

pub fn toggle_comment(t: &mut Tab) {
    let (start, end) = selected_lines(t);
    let block = t.text[start..end].to_string();
    let lines: Vec<&str> = block.split('\n').collect();
    let all_commented = lines.iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with("--"));
    let new: Vec<String> = lines
        .iter()
        .map(|l| {
            if all_commented {
                let indent = l.len() - l.trim_start().len();
                let rest = &l[indent..];
                let rest = rest.strip_prefix("-- ").or_else(|| rest.strip_prefix("--")).unwrap_or(rest);
                format!("{}{}", &l[..indent], rest)
            } else if l.trim().is_empty() {
                l.to_string()
            } else {
                format!("--{l}")
            }
        })
        .collect();
    let new = new.join("\n");
    t.text.replace_range(start..end, &new);
    let a = byte_to_char(&t.text, start);
    let b = a + new.chars().count();
    t.pending_cursor = Some((a, b));
}

pub fn change_case(t: &mut Tab, upper: bool) {
    let Some((a, b)) = t.sel.map(|(x, y)| (x.min(y), x.max(y))) else { return };
    if a == b {
        return;
    }
    let (ba, bb) = (char_to_byte(&t.text, a), char_to_byte(&t.text, b));
    let s = &t.text[ba..bb];
    let new = if upper { s.to_uppercase() } else { s.to_lowercase() };
    t.text.replace_range(ba..bb, &new);
    t.pending_cursor = Some((a, a + new.chars().count()));
}

/// Put the chosen suggestion in place of the word being typed.
fn accept_completion(t: &mut Tab, index: usize) {
    let Some(p) = t.completion.take() else { return };
    let Some(item) = p.items.get(index) else { return };
    t.focus_editor = true;
    let cursor = t.sel.map(|s| s.0).unwrap_or(p.start).max(p.start);
    let a = char_to_byte(&t.text, p.start);
    let b = char_to_byte(&t.text, cursor);
    t.text.replace_range(a..b, &item.insert);
    let end = p.start + item.insert.chars().count();
    t.pending_cursor = Some((end, end));
}

/// Keys for the open suggestion list; taken before the text box sees them.
fn completion_keys(ui: &egui::Ui, t: &mut Tab) {
    let Some(p) = &mut t.completion else { return };
    if let Some(i) = p.clicked.take() {
        accept_completion(t, i);
        return;
    }
    let n = p.items.len().max(1);
    let key = |k: egui::Key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
    if key(egui::Key::ArrowDown) {
        p.sel = (p.sel + 1) % n;
    }
    if key(egui::Key::ArrowUp) {
        p.sel = (p.sel + n - 1) % n;
    }
    if key(egui::Key::Escape) {
        t.completion = None;
        return;
    }
    if key(egui::Key::Enter) || key(egui::Key::Tab) {
        let sel = p.sel;
        accept_completion(t, sel);
    }
}

fn completion_popup(ui: &egui::Ui, t: &mut Tab, font: &FontId) {
    let Some(p) = &mut t.completion else { return };
    let id = egui::Id::unique(("completion", t.uid));
    let weak = ui.visuals().weak_text_color();
    let sel_bg = ui.visuals().selection.bg_fill;
    let shown = egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(p.anchor).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).inner_margin(2).show(ui, |ui| {
            ui.set_min_width(300.0);
            egui::ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                for (i, it) in p.items.iter().enumerate() {
                    let selected = i == p.sel;
                    let r = ui
                        .horizontal(|ui| {
                            ui.set_min_width(296.0);
                            if selected {
                                ui.painter().rect_filled(ui.max_rect().expand2(egui::vec2(2.0, 1.0)), 2.0, sel_bg);
                            }
                            use crate::intellisense::ItemKind as K;
                            let color = match it.kind {
                                K::Keyword => Color32::from_rgb(0x3B, 0x7D, 0xD8),
                                K::Function => Color32::from_rgb(0xB0, 0x4C, 0xB0),
                                K::Column => Color32::from_rgb(0x2E, 0x8B, 0x57),
                                K::Table | K::View => Color32::from_rgb(0xC0, 0x7A, 0x10),
                                _ => ui.visuals().text_color(),
                            };
                            ui.label(RichText::new(&it.label).font(font.clone()).color(color));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(&it.detail).small().color(weak));
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if selected {
                        r.scroll_to_me(None);
                    }
                    if r.clicked() {
                        p.clicked = Some(i);
                    }
                }
            });
        });
    });
    p.rect = Some(shown.response.rect);
}

fn editor(ui: &mut egui::Ui, t: &mut Tab, font_size: f32, dark: bool, catalog: Option<&crate::intellisense::Catalog>) {
    let font = FontId::monospace(font_size);
    let palette = sql::Palette::for_dark(dark);
    let bg = ui.visuals().extreme_bg_color;
    let has_focus = ui.memory(|m| m.has_focus(editor_id(t)));
    if has_focus || t.completion.as_ref().is_some_and(|p| p.clicked.is_some()) {
        completion_keys(ui, t);
    }
    let force = has_focus && ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Space));
    if let Some((a, b)) = t.pending_cursor.take() {
        select_range(ui.ctx(), t, a, b);
    }
    egui::Frame::new().fill(bg).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        egui::ScrollArea::both().id_salt(("editor", t.uid)).auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let lines = t.text.split('\n').count().max(1);
                let nums: String = (1..=lines).map(|n| format!("{n:>4} \n")).collect();
                let gutter = ui.visuals().weak_text_color();
                egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 6, top: 2, bottom: 0 }).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(nums.trim_end_matches('\n')).font(font.clone()).color(gutter)).selectable(false));
                });
                let sqlcmd = t.sqlcmd;
                let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
                    let mut job = sql::highlight(buf.as_str(), font.clone(), &palette);
                    if sqlcmd {
                        mark_sqlcmd_lines(&mut job, buf.as_str(), ui.visuals().dark_mode);
                    }
                    job.wrap.max_width = f32::INFINITY;
                    ui.ctx().fonts_mut(|f| f.layout_job(job))
                };
                let avail = ui.available_size();
                let ed_id = editor_id(t);
                let out = egui::TextEdit::multiline(&mut t.text)
                    .id(ed_id)
                    .code_editor()
                    .font(font.clone())
                    .frame(egui::Frame::NONE)
                    .desired_width(f32::INFINITY)
                    .min_size(avail)
                    .lock_focus(true)
                    .hint_text(crate::ui::keys("-- Write T-SQL here, then press F5 or ⌘↩ to run it.\n-- Select part of the script to run just that part."))
                    .layouter(&mut layouter)
                    .show(ui);
                if t.focus_editor {
                    out.response.request_focus();
                    t.focus_editor = false;
                }
                let before = t.sel;
                t.sel = out.cursor_range.map(|r| (r.primary.index.0, r.secondary.index.0));
                if out.response.has_focus() {
                    t.cell_sel = None;
                }
                // IntelliSense: refresh the list as the person types (or on Ctrl+Space).
                let cursor = t.sel.filter(|s| s.0 == s.1).map(|s| s.0);
                match (cursor, catalog) {
                    (Some(c), Some(cat)) if out.response.changed() || force || (t.completion.is_some() && before != t.sel) => {
                        let typed = t.text.chars().nth(c.wrapping_sub(1));
                        let wanted = force || t.completion.is_some() || typed.is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '.');
                        let found = if wanted { crate::intellisense::suggest(&t.text, c, cat, force) } else { None };
                        match found {
                            Some((start, items)) => {
                                let at = out.galley.pos_from_cursor(egui::text::CCursor::new(start));
                                let anchor = out.galley_pos + at.left_bottom().to_vec2() + egui::vec2(0.0, 2.0);
                                let sel = t.completion.as_ref().filter(|p| p.start == start).map(|p| p.sel.min(items.len() - 1)).unwrap_or(0);
                                t.completion = Some(crate::intellisense::Popup { start, items, sel, anchor, clicked: None, rect: None });
                            }
                            None => t.completion = None,
                        }
                    }
                    (None, _) => t.completion = None,
                    _ => {}
                }
                // Leaving the editor closes the list, unless the click was on the list itself.
                if out.response.lost_focus() {
                    let over_list = t.completion.as_ref().and_then(|p| p.rect).zip(ui.input(|i| i.pointer.interact_pos())).is_some_and(|(r, pos)| r.contains(pos));
                    if !over_list {
                        t.completion = None;
                    }
                }
            });
        });
    });
}

fn results_pane(ui: &mut egui::Ui, t: &mut Tab, ctx: &egui::Context, as_text: bool) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let err_count = t.messages.iter().filter(|m| m.error).count();
        ui.selectable_value(&mut t.view, ResultView::Results, format!("Results ({})", t.results.len()));
        let mlabel = if err_count > 0 {
            RichText::new(format!("Messages ({err_count} error{})", if err_count == 1 { "" } else { "s" })).color(Color32::from_rgb(0xC0, 0x40, 0x40))
        } else {
            RichText::new("Messages")
        };
        ui.selectable_value(&mut t.view, ResultView::Messages, mlabel);
        if !t.plans.is_empty() || !t.plan_errors.is_empty() {
            ui.selectable_value(&mut t.view, ResultView::Plan, "Execution plan");
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if t.view == ResultView::Results && !t.results.is_empty() {
                let si = t.cell_sel.map(|c| c.0).unwrap_or(0);
                if ui.small_button("Save as CSV…").clicked() {
                    if let Some(set) = t.results.get(si) {
                        grid::save_csv(set);
                    }
                }
                if ui.small_button("Copy with headers").on_hover_text("Copy the selected (or first) result as tab-separated text").clicked() {
                    if let Some(set) = t.results.get(si) {
                        ctx.copy_text(grid::to_tsv(set, true));
                    }
                }
            }
            if t.view == ResultView::Plan && !t.plans.is_empty() && ui.small_button("Save plan as .sqlplan…").clicked() {
                if let Some(path) = rfd::FileDialog::new().add_filter("Execution plan", &["sqlplan"]).set_file_name("plan.sqlplan").save_file() {
                    let _ = std::fs::write(path, &t.plans[0].xml);
                }
            }
        });
    });
    ui.separator();
    let bg = ui.visuals().extreme_bg_color;
    egui::Frame::new().fill(bg).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        match t.view {
            ResultView::Messages => {
                egui::ScrollArea::both().id_salt(("msgs", t.uid)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.add_space(4.0);
                    for m in &t.messages {
                        let rt = RichText::new(format!(" {}", m.text)).monospace();
                        let rt = if m.error { rt.color(Color32::from_rgb(0xD0, 0x3A, 0x3A)) } else { rt };
                        ui.add(egui::Label::new(rt).wrap_mode(egui::TextWrapMode::Extend));
                    }
                    if t.messages.is_empty() {
                        ui.label(RichText::new(" No messages yet.").weak());
                    }
                });
            }
            ResultView::Plan => {
                for e in &t.plan_errors {
                    ui.colored_label(Color32::from_rgb(0xC0, 0x40, 0x40), format!("Could not read a plan: {e}"));
                }
                if t.plans.is_empty() {
                    let txt = if t.running.is_some() { " Waiting for the plan…" } else { " No plan. Use Estimated Plan, or turn on Actual Plan and Execute." };
                    ui.label(RichText::new(txt).weak());
                    return;
                }
                let n = t.plans.len();
                if n == 1 {
                    plan::show(ui, &mut t.plans[0], egui::Id::unique(("plan", t.uid, 0)));
                } else {
                    egui::ScrollArea::vertical().id_salt(("plans", t.uid)).auto_shrink([false, false]).show(ui, |ui| {
                        for (i, p) in t.plans.iter_mut().enumerate() {
                            ui.push_id(i, |ui| {
                                ui.set_height(320.0);
                                plan::show(ui, p, egui::Id::unique(("plan", t.uid, i)));
                            });
                            ui.separator();
                        }
                    });
                }
            }
            ResultView::Results => {
                if t.results.is_empty() {
                    ui.add_space(8.0);
                    let txt = if t.running.is_some() { " Waiting for results…" } else { " No result sets. See Messages." };
                    ui.label(RichText::new(txt).weak());
                    return;
                }
                if as_text {
                    let text: String = t.results.iter().map(grid::as_text).collect::<Vec<_>>().join("\n");
                    egui::ScrollArea::both().id_salt(("rtext", t.uid)).auto_shrink([false, false]).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(text).monospace()).wrap_mode(egui::TextWrapMode::Extend));
                    });
                    return;
                }
                let n = t.results.len();
                let avail = ui.available_height();
                let per = if n == 1 { avail - 4.0 } else { ((avail - 8.0) / n as f32).max(170.0) };
                let mut new_sel = None;
                let mut copy = None;
                egui::ScrollArea::vertical().id_salt(("sets", t.uid)).auto_shrink([false, false]).show(ui, |ui| {
                    for si in 0..n {
                        ui.push_id(si, |ui| {
                            ui.set_height(per);
                            let set = &t.results[si];
                            let sel = t.cell_sel.filter(|c| c.0 == si).map(|c| (c.1, c.2));
                            let out = grid::show(ui, egui::Id::unique(("grid", t.uid, si)), set, per, sel, &grid::GridOpts::default(), &mut |ui, r, c| {
                                if let Some(x) = grid::copy_menu(ui, set, r, c) {
                                    copy = Some(x);
                                }
                            });
                            if let Some((r, c)) = out.clicked {
                                new_sel = Some((si, r, c));
                            }
                        });
                        if si + 1 < n {
                            ui.separator();
                        }
                    }
                });
                if let Some(s) = new_sel {
                    t.cell_sel = Some(s);
                    ctx.memory_mut(|m| {
                        if let Some(f) = m.focused() {
                            m.surrender_focus(f);
                        }
                    });
                }
                if let Some(c) = copy {
                    ctx.copy_text(c);
                }
            }
        }
    });
}

/// Typing in the query editor like a person, with IntelliSense.
#[cfg(test)]
mod intellisense_ui_tests {
    use super::*;
    use crate::db::ResultSet;
    use crate::intellisense::Catalog;
    use egui::{Event, Key, Modifiers, Pos2, RawInput, Rect};

    fn catalog() -> Catalog {
        let row = |v: &[&str]| v.iter().map(|s| Some(s.to_string())).collect::<Vec<_>>();
        let objs = ResultSet { columns: vec![], types: vec![], rows: vec![row(&["dbo", "Orders", "U"]), row(&["dbo", "Customers", "U"])], truncated: false };
        let cols = ResultSet {
            columns: vec![],
            types: vec![],
            rows: vec![row(&["dbo", "Orders", "OrderId", "int"]), row(&["dbo", "Orders", "Total", "money"])],
            truncated: false,
        };
        Catalog::from_sets(&[objs, cols], vec!["Sales".into()])
    }

    struct Driver {
        ctx: egui::Context,
        t: f64,
        cat: Catalog,
    }

    impl Driver {
        fn frame(&mut self, tab: &mut Tab, events: Vec<Event>) {
            self.t += 0.05;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 600.0))), time: Some(self.t), focused: true, events, ..Default::default() };
            let cat = &self.cat;
            let _ = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    editor(ui, tab, 13.0, false, Some(cat));
                    completion_popup(ui, tab, &FontId::monospace(13.0));
                });
            });
        }
        fn typ(&mut self, tab: &mut Tab, s: &str) {
            for ch in s.chars() {
                self.frame(tab, vec![Event::Text(ch.to_string())]);
            }
        }
        fn key(&mut self, tab: &mut Tab, k: Key) {
            self.frame(tab, vec![Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
            self.frame(tab, vec![Event::Key { key: k, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE }]);
        }
    }

    fn setup() -> (Driver, Tab) {
        let mut tab = Tab::new(7, "q.sql".into(), String::new());
        let mut d = Driver { ctx: egui::Context::default(), t: 0.0, cat: catalog() };
        d.frame(&mut tab, vec![]);
        d.frame(&mut tab, vec![]);
        (d, tab)
    }

    #[test]
    fn typing_a_table_name_and_pressing_enter_completes_it() {
        let (mut d, mut tab) = setup();
        d.typ(&mut tab, "SELECT * FROM Ord");
        let p = tab.completion.as_ref().expect("the list should open while typing");
        assert_eq!(p.items[0].label, "Orders");
        d.key(&mut tab, Key::Enter);
        d.frame(&mut tab, vec![]);
        assert_eq!(tab.text, "SELECT * FROM dbo.Orders", "Enter should insert the suggestion, not a new line");
        assert!(tab.completion.is_none());
        // Keep typing after the inserted name: the cursor sits at its end.
        d.typ(&mut tab, " o");
        assert_eq!(tab.text, "SELECT * FROM dbo.Orders o");
    }

    #[test]
    fn columns_after_alias_dot_and_escape_closes() {
        let (mut d, mut tab) = setup();
        d.typ(&mut tab, "SELECT o.");
        assert!(tab.completion.is_none(), "no alias known yet");
        tab.text = "SELECT  FROM dbo.Orders o".into();
        tab.pending_cursor = Some((7, 7));
        d.frame(&mut tab, vec![]);
        d.typ(&mut tab, "o.");
        let labels: Vec<String> = tab.completion.as_ref().expect("columns list").items.iter().map(|i| i.label.clone()).collect();
        assert_eq!(labels, vec!["OrderId", "Total"]);
        d.key(&mut tab, Key::ArrowDown);
        d.key(&mut tab, Key::Tab);
        d.frame(&mut tab, vec![]);
        assert_eq!(tab.text, "SELECT o.Total FROM dbo.Orders o");
        d.typ(&mut tab, ", o.");
        assert!(tab.completion.is_some());
        d.key(&mut tab, Key::Escape);
        assert!(tab.completion.is_none());
        assert_eq!(tab.text, "SELECT o.Total, o. FROM dbo.Orders o");
    }
}

/// The close button on a tab: a clearly visible 18×18 "x" with a hover highlight.
fn close_button(ui: &mut egui::Ui, active: bool, hover_fill: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    let v = ui.visuals();
    let color = if resp.hovered() || active { v.strong_text_color() } else { v.text_color() };
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, 3.0, hover_fill);
    }
    let c = rect.center();
    let d = 4.0;
    let stroke = egui::Stroke::new(1.6, color);
    p.line_segment([c + egui::vec2(-d, -d), c + egui::vec2(d, d)], stroke);
    p.line_segment([c + egui::vec2(-d, d), c + egui::vec2(d, -d)], stroke);
    resp
}
