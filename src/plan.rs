//! Execution plans: read the showplan XML the server returns and draw it as a graph.

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind};

#[derive(Clone, Debug, Default)]
pub struct PlanNode {
    pub op: String,
    pub logical: String,
    pub object: String,
    pub own_cost: f64,
    pub subtree: f64,
    pub est_rows: f64,
    pub actual_rows: Option<f64>,
    pub executions: Option<f64>,
    pub props: Vec<(String, String)>,
    pub children: Vec<PlanNode>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Statement {
    pub text: String,
    pub cost: f64,
    pub root: Option<PlanNode>,
    pub missing: Vec<String>,
    pub actual: bool,
}

pub struct Plan {
    pub statements: Vec<Statement>,
    pub selected: Option<(usize, Vec<usize>)>,
    pub xml: String,
}

fn f(n: &roxmltree::Node, a: &str) -> f64 {
    n.attribute(a).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// RelOps directly below this one (not nested deeper inside another RelOp).
fn child_relops<'a, 'i>(n: roxmltree::Node<'a, 'i>, out: &mut Vec<roxmltree::Node<'a, 'i>>) {
    for c in n.children().filter(|c| c.is_element()) {
        if c.tag_name().name() == "RelOp" {
            out.push(c);
        } else {
            child_relops(c, out);
        }
    }
}

/// Elements below this RelOp but above its child RelOps.
fn own_descendants<'a, 'i>(n: roxmltree::Node<'a, 'i>, out: &mut Vec<roxmltree::Node<'a, 'i>>) {
    for c in n.children().filter(|c| c.is_element()) {
        if c.tag_name().name() == "RelOp" {
            continue;
        }
        out.push(c);
        own_descendants(c, out);
    }
}

fn read_relop(n: roxmltree::Node) -> PlanNode {
    let mut node = PlanNode {
        op: n.attribute("PhysicalOp").unwrap_or("?").to_string(),
        logical: n.attribute("LogicalOp").unwrap_or("").to_string(),
        subtree: f(&n, "EstimatedTotalSubtreeCost"),
        est_rows: f(&n, "EstimateRows"),
        ..Default::default()
    };
    for a in [
        "PhysicalOp",
        "LogicalOp",
        "EstimatedExecutionMode",
        "EstimateRows",
        "EstimatedRowsRead",
        "EstimateIO",
        "EstimateCPU",
        "AvgRowSize",
        "EstimatedTotalSubtreeCost",
        "EstimateRebinds",
        "EstimateRewinds",
        "Parallel",
        "NodeId",
    ] {
        if let Some(v) = n.attribute(a) {
            node.props.push((a.to_string(), v.to_string()));
        }
    }
    let mut own = Vec::new();
    own_descendants(n, &mut own);
    let mut actual = None::<f64>;
    let mut execs = None::<f64>;
    for e in &own {
        match e.tag_name().name() {
            "Object" if node.object.is_empty() => {
                let parts: Vec<&str> =
                    ["Schema", "Table", "Index"].iter().filter_map(|a| e.attribute(*a)).collect();
                node.object = parts.join(".");
            }
            "RunTimeCountersPerThread" => {
                *actual.get_or_insert(0.0) += f(e, "ActualRows");
                *execs.get_or_insert(0.0) += f(e, "ActualExecutions");
            }
            "Warnings" => {
                for w in e.children().filter(|c| c.is_element()) {
                    node.warnings.push(w.tag_name().name().to_string());
                }
                for a in e.attributes() {
                    if a.value() == "true" || a.value() == "1" {
                        node.warnings.push(a.name().to_string());
                    }
                }
            }
            _ => {}
        }
    }
    node.actual_rows = actual;
    node.executions = execs;
    if let Some(a) = actual {
        node.props.push(("ActualRows".into(), format!("{a}")));
    }
    if let Some(x) = execs {
        node.props.push(("ActualExecutions".into(), format!("{x}")));
    }
    if !node.object.is_empty() {
        node.props.push(("Object".into(), node.object.clone()));
    }
    let mut kids = Vec::new();
    child_relops(n, &mut kids);
    node.children = kids.into_iter().map(read_relop).collect();
    let child_cost: f64 = node.children.iter().map(|c| c.subtree).sum();
    node.own_cost = (node.subtree - child_cost).max(0.0);
    node
}

pub fn parse(xml: &str) -> Result<Vec<Statement>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for st in doc.descendants().filter(|n| n.tag_name().name() == "StmtSimple") {
        let mut s = Statement {
            text: st.attribute("StatementText").unwrap_or("").trim().to_string(),
            cost: f(&st, "StatementSubTreeCost"),
            ..Default::default()
        };
        if let Some(qp) = st.children().find(|c| c.tag_name().name() == "QueryPlan") {
            if let Some(r) = qp.children().find(|c| c.tag_name().name() == "RelOp") {
                s.root = Some(read_relop(r));
            }
            s.actual = qp.descendants().any(|d| d.tag_name().name() == "RunTimeCountersPerThread");
            for g in qp.descendants().filter(|d| d.tag_name().name() == "MissingIndexGroup") {
                let impact = g.attribute("Impact").unwrap_or("?");
                for mi in g.children().filter(|c| c.tag_name().name() == "MissingIndex") {
                    let table = format!(
                        "{}.{}",
                        mi.attribute("Schema").unwrap_or(""),
                        mi.attribute("Table").unwrap_or("")
                    );
                    let mut keys = Vec::new();
                    let mut incl = Vec::new();
                    for cg in mi.children().filter(|c| c.tag_name().name() == "ColumnGroup") {
                        let cols: Vec<String> = cg
                            .children()
                            .filter(|c| c.tag_name().name() == "Column")
                            .filter_map(|c| c.attribute("Name").map(str::to_string))
                            .collect();
                        if cg.attribute("Usage") == Some("INCLUDE") {
                            incl.extend(cols);
                        } else {
                            keys.extend(cols);
                        }
                    }
                    let mut sql = format!("CREATE NONCLUSTERED INDEX [<Name of Missing Index>] ON {table} ({})", keys.join(", "));
                    if !incl.is_empty() {
                        sql.push_str(&format!(" INCLUDE ({})", incl.join(", ")));
                    }
                    s.missing.push(format!("Missing Index (Impact {impact}): {sql}"));
                }
            }
        }
        out.push(s);
    }
    Ok(out)
}

impl Plan {
    pub fn new(xml: String) -> Result<Plan, String> {
        Ok(Plan { statements: parse(&xml)?, selected: None, xml })
    }
}

const BOX_W: f32 = 168.0;
const BOX_H: f32 = 74.0;
const GAP_X: f32 = 54.0;
const GAP_Y: f32 = 22.0;

struct Placed<'a> {
    node: &'a PlanNode,
    path: Vec<usize>,
    col: usize,
    row: usize,
    parent: Option<usize>,
}

fn place<'a>(n: &'a PlanNode, path: Vec<usize>, col: usize, row: &mut usize, parent: Option<usize>, out: &mut Vec<Placed<'a>>) {
    let me = out.len();
    out.push(Placed { node: n, path: path.clone(), col, row: *row, parent });
    for (i, c) in n.children.iter().enumerate() {
        if i > 0 {
            *row += 1;
        }
        let mut p = path.clone();
        p.push(i);
        place(c, p, col + 1, row, Some(me), out);
    }
}

pub fn node_at<'a>(root: &'a PlanNode, path: &[usize]) -> Option<&'a PlanNode> {
    let mut n = root;
    for i in path {
        n = n.children.get(*i)?;
    }
    Some(n)
}

fn fmt_rows(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("{:.1}M", v / 1_000_000.0)
    } else if v >= 10_000.0 {
        format!("{:.0}K", v / 1000.0)
    } else if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

fn op_color(op: &str) -> Color32 {
    let o = op.to_lowercase();
    if o.contains("scan") {
        Color32::from_rgb(0xD9, 0x8B, 0x2B)
    } else if o.contains("seek") || o.contains("lookup") {
        Color32::from_rgb(0x2E, 0x8B, 0x57)
    } else if o.contains("join") || o.contains("nested") || o.contains("match") {
        Color32::from_rgb(0x3D, 0x7E, 0xD8)
    } else if o.contains("sort") || o.contains("aggregate") || o.contains("spool") {
        Color32::from_rgb(0x8E, 0x5C, 0xC8)
    } else {
        Color32::from_rgb(0x6A, 0x74, 0x84)
    }
}

/// Draw all statements of a plan.
pub fn show(ui: &mut egui::Ui, plan: &mut Plan, id: egui::Id) {
    let total: f64 = plan.statements.iter().map(|s| s.cost).sum::<f64>().max(1e-12);
    let mut clicked: Option<(usize, Vec<usize>)> = None;
    let sel = plan.selected.clone();
    let weak = ui.visuals().weak_text_color();
    let text_col = ui.visuals().text_color();
    let box_fill = ui.visuals().window_fill;
    let sel_col = ui.visuals().selection.bg_fill;
    let line_col = ui.visuals().widgets.noninteractive.fg_stroke.color.gamma_multiply(0.7);

    // Properties side panel for the selected operator.
    egui::Panel::right(id.with("props")).resizable(true).default_size(260.0).show(ui, |ui| {
        ui.add_space(4.0);
        ui.label(egui::RichText::new("Properties").strong());
        ui.separator();
        let node = sel.as_ref().and_then(|(si, path)| plan.statements.get(*si)?.root.as_ref().and_then(|r| node_at(r, path)));
        match node {
            Some(n) => {
                egui::ScrollArea::vertical().id_salt(id.with("pscroll")).show(ui, |ui| {
                    egui::Grid::new(id.with("pgrid")).striped(true).num_columns(2).show(ui, |ui| {
                        for (k, v) in &n.props {
                            ui.label(egui::RichText::new(k).weak());
                            ui.label(v);
                            ui.end_row();
                        }
                    });
                    for w in &n.warnings {
                        ui.colored_label(Color32::from_rgb(0xC0, 0x80, 0x10), format!("⚠ {w}"));
                    }
                });
            }
            None => {
                ui.label(egui::RichText::new("Click an operator to see its details.").weak());
            }
        }
    });

    egui::ScrollArea::both().id_salt(id.with("canvas")).auto_shrink([false, false]).show(ui, |ui| {
        for (si, st) in plan.statements.iter().enumerate() {
            let pct = st.cost / total * 100.0;
            ui.add_space(6.0);
            ui.label(egui::RichText::new(format!("Query {}: Query cost (relative to the batch): {:.0}%", si + 1, pct)).strong());
            let short: String = st.text.chars().take(300).collect();
            ui.label(egui::RichText::new(short).monospace().color(weak));
            for m in &st.missing {
                ui.label(egui::RichText::new(m).monospace().color(Color32::from_rgb(0x2E, 0x8B, 0x3E)));
            }
            let Some(root) = &st.root else {
                ui.label(egui::RichText::new("(no plan for this statement)").weak());
                continue;
            };
            let mut placed = Vec::new();
            let mut rows = 0usize;
            place(root, Vec::new(), 0, &mut rows, None, &mut placed);
            let cols = placed.iter().map(|p| p.col).max().unwrap_or(0) + 1;
            let size = vec2(cols as f32 * (BOX_W + GAP_X) + 20.0, (rows + 1) as f32 * (BOX_H + GAP_Y) + 10.0);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let origin = rect.min + vec2(10.0, 6.0);
            let box_rect = |p: &Placed| {
                Rect::from_min_size(origin + vec2(p.col as f32 * (BOX_W + GAP_X), p.row as f32 * (BOX_H + GAP_Y)), vec2(BOX_W, BOX_H))
            };
            let max_rows = placed.iter().map(|p| p.node.actual_rows.unwrap_or(p.node.est_rows)).fold(1.0, f64::max);
            let painter = ui.painter().clone();
            // edges (data flows right to left, from child to parent)
            for p in &placed {
                if let Some(pi) = p.parent {
                    let a = box_rect(p);
                    let b = box_rect(&placed[pi]);
                    let rows_here = p.node.actual_rows.unwrap_or(p.node.est_rows);
                    let w = 1.0 + 6.0 * ((rows_here + 1.0).ln() / (max_rows + 1.0).ln()).clamp(0.0, 1.0) as f32;
                    let from = pos2(a.left(), a.center().y.min(b.bottom() - 10.0).max(a.top() + 10.0));
                    let mid_x = b.right() + GAP_X / 2.0;
                    let to_y = if p.row == placed[pi].row { from.y } else { b.center().y + 8.0 };
                    let stroke = Stroke::new(w, line_col);
                    painter.line_segment([from, pos2(mid_x, from.y)], stroke);
                    painter.line_segment([pos2(mid_x, from.y), pos2(mid_x, to_y)], stroke);
                    painter.line_segment([pos2(mid_x, to_y), pos2(b.right(), to_y)], stroke);
                    painter.add(egui::Shape::convex_polygon(
                        vec![pos2(b.right(), to_y), pos2(b.right() + 7.0, to_y - 4.0), pos2(b.right() + 7.0, to_y + 4.0)],
                        line_col,
                        Stroke::NONE,
                    ));
                    painter.text(
                        pos2(mid_x + 4.0, from.y - 3.0),
                        Align2::LEFT_BOTTOM,
                        fmt_rows(rows_here),
                        FontId::proportional(10.0),
                        weak,
                    );
                }
            }
            for p in &placed {
                let r = box_rect(p);
                let resp = ui.interact(r, id.with(("op", si, p.path.clone())), Sense::click());
                let is_sel = sel.as_ref().is_some_and(|(s, path)| *s == si && *path == p.path);
                let fill = if is_sel { sel_col } else { box_fill };
                painter.rect_filled(r, 5.0, fill);
                let border = if resp.hovered() { Stroke::new(1.5, op_color(&p.node.op)) } else { Stroke::new(1.0, line_col) };
                painter.rect_stroke(r, 5.0, border, StrokeKind::Inside);
                painter.rect_filled(Rect::from_min_size(r.min, vec2(6.0, BOX_H)), 3.0, op_color(&p.node.op));
                let tx = r.left() + 12.0;
                painter.text(pos2(tx, r.top() + 6.0), Align2::LEFT_TOP, &p.node.op, FontId::proportional(13.0), text_col);
                let sub = if !p.node.object.is_empty() {
                    p.node.object.clone()
                } else if p.node.logical != p.node.op {
                    format!("({})", p.node.logical)
                } else {
                    String::new()
                };
                let sub: String = if sub.chars().count() > 24 { sub.chars().take(23).collect::<String>() + "…" } else { sub };
                painter.text(pos2(tx, r.top() + 24.0), Align2::LEFT_TOP, sub, FontId::proportional(11.0), weak);
                let pct = if st.cost > 0.0 { p.node.own_cost / st.cost * 100.0 } else { 0.0 };
                let cost_col = if pct >= 30.0 { Color32::from_rgb(0xC0, 0x3A, 0x3A) } else { text_col };
                painter.text(pos2(tx, r.top() + 40.0), Align2::LEFT_TOP, format!("Cost: {pct:.0} %"), FontId::proportional(11.5), cost_col);
                let rows_txt = match p.node.actual_rows {
                    Some(a) => format!("{} of {} rows", fmt_rows(a), fmt_rows(p.node.est_rows)),
                    None => format!("{} rows (est.)", fmt_rows(p.node.est_rows)),
                };
                painter.text(pos2(tx, r.top() + 56.0), Align2::LEFT_TOP, rows_txt, FontId::proportional(10.5), weak);
                if !p.node.warnings.is_empty() {
                    painter.text(r.right_top() + vec2(-6.0, 4.0), Align2::RIGHT_TOP, "⚠", FontId::proportional(13.0), Color32::from_rgb(0xD0, 0x90, 0x10));
                }
                if resp.clicked() {
                    clicked = Some((si, p.path.clone()));
                }
                resp.on_hover_text(format!("{}\nLogical: {}\nSubtree cost: {:.4}", p.node.op, p.node.logical, p.node.subtree));
            }
            ui.separator();
        }
    });
    if clicked.is_some() {
        plan.selected = clicked;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_simple_plan() {
        let xml = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan"><BatchSequence><Batch><Statements>
<StmtSimple StatementText="SELECT * FROM t WHERE a = 1" StatementSubTreeCost="1.0"><QueryPlan>
<RelOp PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="10" EstimatedTotalSubtreeCost="1.0"><NestedLoops>
<RelOp PhysicalOp="Index Seek" LogicalOp="Index Seek" EstimateRows="10" EstimatedTotalSubtreeCost="0.25"><IndexScan><Object Schema="[dbo]" Table="[t]" Index="[ix]"/></IndexScan></RelOp>
<RelOp PhysicalOp="Key Lookup" LogicalOp="Key Lookup" EstimateRows="1" EstimatedTotalSubtreeCost="0.5"><IndexScan><Object Schema="[dbo]" Table="[t]" Index="[pk]"/></IndexScan></RelOp>
</NestedLoops></RelOp></QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"#;
        let s = super::parse(xml).unwrap();
        assert_eq!(s.len(), 1);
        let root = s[0].root.as_ref().unwrap();
        assert_eq!(root.children.len(), 2);
        assert!((root.own_cost - 0.25).abs() < 1e-9);
        assert_eq!(root.children[0].object, "[dbo].[t].[ix]");
    }
}
