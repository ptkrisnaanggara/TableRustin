//! Shows a query plan as a tree, with the steps that take the most marked.

use eframe::egui::{self, RichText};
use tablerustin::explain::{Node, Plan};

use super::icons::{self, Icon};
use super::theme;

pub struct PlanView {
    pub plan: Result<Plan, String>,
    pub sql: String,
    as_text: bool,
}

/// What the user wants after looking at the plan.
#[derive(PartialEq)]
pub enum Outcome {
    Stay,
    Close,
}

const ROW: f32 = 44.0;

/// 1234567 -> "1.2M".
fn short(n: f64) -> String {
    match n {
        n if n >= 1e9 => format!("{:.1}B", n / 1e9),
        n if n >= 1e6 => format!("{:.1}M", n / 1e6),
        n if n >= 1e4 => format!("{:.1}k", n / 1e3),
        n if n >= 10.0 || n.fract() == 0.0 => format!("{n:.0}"),
        n => format!("{n:.1}"),
    }
}

fn duration(ms: f64) -> String {
    match ms {
        ms if ms >= 1000.0 => format!("{:.2} s", ms / 1000.0),
        ms if ms >= 10.0 => format!("{ms:.0} ms"),
        ms if ms >= 0.01 => format!("{ms:.2} ms"),
        _ => "<0.01 ms".into(),
    }
}

/// The estimate was off by ten times or more, on more than a few rows.
fn misjudged(n: &Node) -> bool {
    match (n.rows, n.actual_rows) {
        (Some(e), Some(a)) => {
            let (low, high) = (e.min(a).max(1.0), e.max(a));
            high >= 100.0 && high / low >= 10.0
        }
        _ => false,
    }
}

impl PlanView {
    pub fn new(sql: String, plan: Result<Plan, String>) -> Self {
        Self {
            plan,
            sql,
            as_text: false,
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, back: bool) -> Outcome {
        let mut out = Outcome::Stay;
        let p = theme::pal(ui);
        let plan = match &self.plan {
            Ok(plan) => plan,
            Err(e) => {
                theme::status_label(ui, e, false);
                ui.add_space(6.0);
                theme::code_block(ui, &self.sql, 200.0);
                return out;
            }
        };
        ui.horizontal(|ui| {
            ui.label(theme::title("Query Plan", 13.5));
            let note = if plan.analyzed {
                "The query was run: times and rows are real."
            } else {
                "The query was not run: these are the planner's estimates."
            };
            ui.label(RichText::new(note).color(p.secondary));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if back && theme::toolbar_button(ui, None, "Back to Results", true).clicked() {
                    out = Outcome::Close;
                }
                if theme::toolbar_button(ui, None, "Copy", true)
                    .on_hover_text("Copy the plan as the server wrote it")
                    .clicked()
                {
                    ui.ctx().copy_text(plan.text.clone());
                }
                theme::segmented(ui, &mut self.as_text, &[(false, "Tree"), (true, "Text")]);
            });
        });
        ui.add_space(6.0);
        if self.as_text {
            theme::code_block(ui, &plan.text, f32::INFINITY);
            return out;
        }
        let mut rows = Vec::new();
        for r in &plan.roots {
            flatten(r, 0, &mut rows);
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW, rows.len(), |ui, range| {
                for i in range {
                    let (depth, node) = rows[i];
                    step(ui, plan, node, depth, i);
                }
            });
        out
    }
}

fn flatten<'a>(n: &'a Node, depth: usize, out: &mut Vec<(usize, &'a Node)>) {
    out.push((depth, n));
    for c in &n.children {
        flatten(c, depth + 1, out);
    }
}

fn step(ui: &mut egui::Ui, plan: &Plan, n: &Node, depth: usize, index: usize) {
    let p = theme::pal(ui);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    if index % 2 == 1 {
        painter.rect_filled(rect, 4.0, p.stripe);
    }
    if resp.hovered() {
        painter.rect_filled(rect, 4.0, p.hover);
    }
    // Guides for the levels above.
    let indent = 18.0;
    let deepest = (rect.width() * 0.4 / indent) as usize;
    for d in 0..depth.min(deepest) {
        let x = rect.left() + 14.0 + d as f32 * indent;
        painter.vline(x, rect.y_range(), egui::Stroke::new(1.0, p.separator));
    }
    let left = rect.left() + 10.0 + depth.min(deepest) as f32 * indent;
    let share = plan.share(n);
    let color = match share {
        Some(s) if s >= 0.5 => p.red,
        Some(s) if s >= 0.2 => p.orange,
        _ => p.accent,
    };

    // On the right: the step's part of the whole, its time or cost, rows.
    let wide = rect.width() > 560.0;
    let mut right = rect.right() - 10.0;
    let column = |right: &mut f32, width: f32, top: String, below: &str, c: egui::Color32| {
        let font = egui::FontId::proportional(12.5);
        let small = egui::FontId::proportional(10.5);
        let at = |y: f32| egui::pos2(*right, y);
        painter.text(
            at(rect.center().y - 7.0),
            egui::Align2::RIGHT_CENTER,
            top,
            font,
            c,
        );
        painter.text(
            at(rect.center().y + 9.0),
            egui::Align2::RIGHT_CENTER,
            below,
            small,
            p.tertiary,
        );
        *right -= width;
    };
    if let Some(s) = share {
        let bar = egui::Rect::from_min_size(
            egui::pos2(right - 70.0, rect.center().y + 5.0),
            egui::vec2(70.0, 5.0),
        );
        painter.text(
            egui::pos2(right, rect.center().y - 7.0),
            egui::Align2::RIGHT_CENTER,
            format!("{:.0}%", s * 100.0),
            egui::FontId::proportional(12.5),
            if s >= 0.2 { color } else { p.secondary },
        );
        painter.rect_filled(bar, 2.5, p.separator);
        let mut part = bar;
        part.set_width((bar.width() * s as f32).max(1.0));
        painter.rect_filled(part, 2.5, color);
        right -= 84.0;
    }
    if let (Some(t), true) = (n.time_ms, wide) {
        column(&mut right, 76.0, duration(t), "time", p.text);
    } else if let (Some(c), true) = (n.cost, wide) {
        column(&mut right, 76.0, short(c), "cost", p.text);
    }
    match (n.actual_rows, n.rows) {
        (Some(a), Some(e)) => column(
            &mut right,
            100.0,
            short(a),
            &format!("rows, {} expected", short(e)),
            if misjudged(n) { p.orange } else { p.text },
        ),
        (Some(a), None) => column(&mut right, 80.0, short(a), "rows", p.text),
        (None, Some(e)) => column(&mut right, 80.0, short(e), "rows expected", p.text),
        (None, None) => {}
    }

    let clip = painter.with_clip_rect(egui::Rect::from_min_max(
        rect.min,
        egui::pos2(right - 8.0, rect.bottom()),
    ));
    let mut x = left;
    if n.full_scan {
        let icon = egui::Rect::from_center_size(
            egui::pos2(x + 6.0, rect.center().y - 7.0),
            egui::vec2(11.0, 11.0),
        );
        icons::paint(&clip, icon, Icon::Warning, p.orange);
        x += 18.0;
    }
    clip.text(
        egui::pos2(x, rect.center().y - 7.0),
        egui::Align2::LEFT_CENTER,
        &n.title,
        egui::FontId::new(13.0, theme::semibold()),
        p.text,
    );
    let detail: Vec<String> = n
        .detail
        .iter()
        .filter(|(k, v)| !(k == "Loops" && v == "1"))
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    clip.text(
        egui::pos2(left, rect.center().y + 9.0),
        egui::Align2::LEFT_CENTER,
        detail.join("   ·   "),
        egui::FontId::proportional(11.5),
        p.secondary,
    );
    resp.on_hover_ui(|ui| {
        ui.set_max_width(520.0);
        ui.label(RichText::new(&n.title).family(theme::semibold()));
        for (k, v) in &n.detail {
            ui.label(format!("{k}: {v}"));
        }
        if n.full_scan {
            ui.label("Reads the whole table. If it is large and few rows are kept, an index may help.");
        }
        if misjudged(n) {
            ui.label("The planner expected a very different number of rows. ANALYZE refreshes its statistics.");
        }
    });
}
