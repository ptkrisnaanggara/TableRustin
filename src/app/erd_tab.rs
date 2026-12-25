//! A diagram of the database's tables and the foreign keys between them.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect, RichText, Stroke, Vec2};
use tablerustin::db::Database;
use tablerustin::erd;
use tablerustin::relations::{ColumnBrief, ForeignKey};
use tablerustin::sql::TableRef;

use super::icons::Icon;
use super::{err_text, theme, Event, Worker};

/// Every table with its columns, and the keys between them.
pub type Schema = (Vec<(TableRef, Vec<ColumnBrief>)>, Vec<ForeignKey>);

const TITLE_H: f32 = 26.0;
const LINE_H: f32 = 18.0;
/// Columns shown per table; the rest are only counted.
const MAX_LINES: usize = 40;

/// A table as drawn, in diagram units.
struct Shape {
    table: usize,
    at: Pos2,
    size: Vec2,
    /// Indexes of the columns shown.
    lines: Vec<usize>,
    hidden: usize,
}

impl Shape {
    fn rect(&self) -> Rect {
        Rect::from_min_size(self.at, self.size)
    }
}

pub struct ErdTab {
    pub id: u64,
    loading: bool,
    error: Option<String>,
    schema: Schema,
    shapes: Vec<Shape>,
    /// Keys between the shapes: (from, its line, to, its line, key).
    links: Vec<(usize, f32, usize, f32, usize)>,
    search: String,
    /// Show only this schema.
    only: Option<String>,
    keys_only: bool,
    /// The diagram point at the middle of the view.
    center: Pos2,
    zoom: f32,
    fit: bool,
    selected: Option<usize>,
    dragging: Option<usize>,
    /// A table to open, for the workspace.
    pub open_table: Option<TableRef>,
}

fn row_height(lines: usize, hidden: usize) -> f32 {
    TITLE_H + (lines + usize::from(hidden > 0)) as f32 * LINE_H + 6.0
}

impl ErdTab {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            loading: false,
            error: None,
            schema: Default::default(),
            shapes: Vec::new(),
            links: Vec::new(),
            search: String::new(),
            only: None,
            keys_only: false,
            center: Pos2::ZERO,
            zoom: 1.0,
            fit: true,
            selected: None,
            dragging: None,
            open_table: None,
        }
    }

    pub fn load(&mut self, worker: &Worker, db: &Arc<Database>) {
        self.loading = true;
        self.error = None;
        let (db, tab) = (db.clone(), self.id);
        worker.spawn(async move {
            let result = async { Ok((db.table_columns().await?, db.foreign_keys().await?)) };
            Event::Diagram {
                tab,
                result: result.await.map_err(err_text),
            }
        });
    }

    pub fn on_loaded(&mut self, result: Result<Schema, String>) {
        self.loading = false;
        match result {
            Ok(s) => {
                self.schema = s;
                self.arrange();
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Chooses what to show and places it.
    fn arrange(&mut self) {
        let (tables, keys) = &self.schema;
        let index: HashMap<&TableRef, usize> =
            tables.iter().enumerate().map(|(i, t)| (&t.0, i)).collect();
        let pairs: Vec<(usize, usize, usize)> = keys
            .iter()
            .enumerate()
            .filter_map(|(k, f)| Some((*index.get(&f.table)?, *index.get(&f.ref_table)?, k)))
            .collect();
        let needle = self.search.trim().to_lowercase();
        let matches = |i: usize| {
            let t = &tables[i].0;
            (self.only.is_none() || t.schema == self.only)
                && t.name.to_lowercase().contains(&needle)
        };
        let mut shown: BTreeSet<usize> = (0..tables.len()).filter(|&i| matches(i)).collect();
        if !needle.is_empty() {
            // The tables next to those found give them their meaning.
            for (a, b, _) in &pairs {
                if matches(*a) || matches(*b) {
                    shown.extend([*a, *b]);
                }
            }
        }
        self.shapes = shown
            .iter()
            .map(|&i| {
                let (table, columns) = &tables[i];
                let foreign: BTreeSet<&String> = keys
                    .iter()
                    .filter(|k| k.table == *table)
                    .flat_map(|k| &k.columns)
                    .collect();
                let mut lines: Vec<usize> = (0..columns.len())
                    .filter(|&c| {
                        !self.keys_only
                            || columns[c].primary_key
                            || foreign.contains(&columns[c].name)
                    })
                    .collect();
                let hidden = lines.len().saturating_sub(MAX_LINES);
                lines.truncate(MAX_LINES);
                let chars = lines
                    .iter()
                    .map(|&c| {
                        columns[c].name.chars().count() + columns[c].data_type.chars().count()
                    })
                    .max()
                    .unwrap_or(0);
                let width = (chars as f32 * 6.8 + 48.0)
                    .max(table.name.chars().count() as f32 * 8.0 + 24.0)
                    .clamp(130.0, 340.0);
                Shape {
                    table: i,
                    at: Pos2::ZERO,
                    size: vec2(width, row_height(lines.len(), hidden)),
                    lines,
                    hidden,
                }
            })
            .collect();
        let place: HashMap<usize, usize> = self
            .shapes
            .iter()
            .enumerate()
            .map(|(s, x)| (x.table, s))
            .collect();
        let line = |s: usize, column: Option<&String>| {
            let shape = &self.shapes[s];
            let columns = &tables[shape.table].1;
            let n = shape
                .lines
                .iter()
                .position(|&c| Some(&columns[c].name) == column);
            match n {
                Some(n) => TITLE_H + (n as f32 + 0.5) * LINE_H,
                None => TITLE_H / 2.0,
            }
        };
        self.links = pairs
            .iter()
            .filter_map(|&(a, b, k)| {
                let (a, b) = (*place.get(&a)?, *place.get(&b)?);
                let key = &keys[k];
                Some((
                    a,
                    line(a, key.columns.first()),
                    b,
                    line(b, key.ref_columns.first()),
                    k,
                ))
            })
            .collect();
        let sizes: Vec<(f32, f32)> = self.shapes.iter().map(|s| (s.size.x, s.size.y)).collect();
        let edges: Vec<(usize, usize)> = self.links.iter().map(|l| (l.0, l.2)).collect();
        for (s, (x, y)) in self.shapes.iter_mut().zip(erd::layout(&sizes, &edges)) {
            s.at = pos2(x, y);
        }
        self.selected = None;
        self.dragging = None;
        self.fit = true;
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        let p = theme::pal(ui);
        let mut again = false;
        ui.horizontal(|ui| {
            ui.scope(|ui| {
                ui.set_max_width(200.0);
                again |= theme::search_field(ui, &mut self.search, "Find a table").changed();
            });
            let mut schemas: Vec<&String> = self
                .schema
                .0
                .iter()
                .filter_map(|t| t.0.schema.as_ref())
                .collect();
            schemas.sort();
            schemas.dedup();
            if schemas.len() > 1 {
                let label = self.only.as_deref().unwrap_or("All schemas");
                let mut only = self.only.clone();
                egui::ComboBox::from_id_salt(("erd-schema", self.id))
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut only, None, "All schemas");
                        for s in schemas {
                            ui.selectable_value(&mut only, Some(s.clone()), s);
                        }
                    });
                if only != self.only {
                    self.only = only;
                    again = true;
                }
            }
            again |= ui
                .checkbox(&mut self.keys_only, "Only keys")
                .on_hover_text("Show only the columns of primary and foreign keys")
                .changed();
            if self.loading {
                ui.spinner();
            } else {
                let (n, k) = (self.shapes.len(), self.links.len());
                ui.label(
                    RichText::new(format!(
                        "{n} table{}, {k} foreign key{}",
                        if n == 1 { "" } else { "s" },
                        if k == 1 { "" } else { "s" }
                    ))
                    .color(p.secondary),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if theme::icon_button(ui, Icon::Reload, "Read the tables again").clicked() {
                    self.load(worker, db);
                }
                if theme::toolbar_button(ui, None, "Fit", true)
                    .on_hover_text("Show the whole diagram")
                    .clicked()
                {
                    self.fit = true;
                }
                if theme::icon_button(ui, Icon::Plus, "Zoom in").clicked() {
                    self.zoom_to(self.zoom * 1.25);
                }
                ui.label(
                    RichText::new(format!("{:.0}%", self.zoom * 100.0))
                        .small()
                        .color(p.secondary),
                );
                if theme::toolbar_button(ui, None, "−", true)
                    .on_hover_text("Zoom out")
                    .clicked()
                {
                    self.zoom_to(self.zoom / 1.25);
                }
            });
        });
        if again {
            self.arrange();
        }
    }

    fn zoom_to(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(0.05, 2.5);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| self.toolbar(ui, worker, db));
        if let Some(e) = &self.error {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 0))
                .show(ui, |ui| theme::status_label(ui, e, false));
        }
        let (view, resp) = ui.allocate_exact_size(
            ui.available_size().max(vec2(50.0, 50.0)),
            egui::Sense::click_and_drag(),
        );
        let p = theme::pal(ui);
        let painter = ui.painter_at(view);
        painter.rect_filled(view, 0.0, p.chrome);
        if self.shapes.is_empty() {
            if !self.loading && self.error.is_none() {
                painter.text(
                    view.center(),
                    egui::Align2::CENTER_CENTER,
                    "No tables to show",
                    egui::FontId::proportional(14.0),
                    p.tertiary,
                );
            }
            return;
        }
        if std::mem::take(&mut self.fit) {
            let all = self
                .shapes
                .iter()
                .fold(Rect::NOTHING, |r, s| r.union(s.rect()))
                .expand(24.0);
            self.center = all.center();
            let whole = (view.width() / all.width()).min(view.height() / all.height());
            self.zoom_to(whole.min(1.0));
        }
        self.input(ui, view, &resp);

        let (center, zoom) = (self.center, self.zoom);
        let to = |q: Pos2| view.center() + (q - center) * zoom;
        let hovered = resp
            .hover_pos()
            .and_then(|m| self.shape_at(center + (m - view.center()) / zoom));
        let marked = self.selected.or(hovered);

        for pass in [false, true] {
            for &(a, ya, b, yb, k) in &self.links {
                let strong = marked.is_some_and(|m| m == a || m == b);
                if strong == pass {
                    let color = if strong { p.accent } else { p.tertiary };
                    self.link(&painter, view, &to, (a, ya, b, yb), color, strong);
                    let _ = k;
                }
            }
        }
        for (i, s) in self.shapes.iter().enumerate() {
            let rect = Rect::from_min_max(to(s.at), to(s.at + s.size));
            if rect.intersects(view) {
                self.shape(&painter, s, rect, marked == Some(i), p);
            }
        }
        if let Some(i) = hovered.filter(|_| self.dragging.is_none()) {
            let t = &self.schema.0[self.shapes[i].table].0;
            let name = match &t.schema {
                Some(s) => format!("{s}.{}", t.name),
                None => t.name.clone(),
            };
            resp.on_hover_text_at_pointer(format!("{name}\nDouble-click to open"));
        }
    }

    fn shape_at(&self, q: Pos2) -> Option<usize> {
        self.shapes.iter().rposition(|s| s.rect().contains(q))
    }

    fn input(&mut self, ui: &egui::Ui, view: Rect, resp: &egui::Response) {
        let world = |s: &Self, m: Pos2| s.center + (m - view.center()) / s.zoom;
        if resp.drag_started() {
            let from = ui.input(|i| i.pointer.press_origin());
            self.dragging = from.and_then(|m| self.shape_at(world(self, m)));
        }
        if resp.dragged() {
            let d = resp.drag_delta() / self.zoom;
            match self.dragging {
                Some(i) => self.shapes[i].at += d,
                None => self.center -= d,
            }
        }
        if resp.drag_stopped() {
            self.dragging = None;
        }
        let at = resp
            .interact_pointer_pos()
            .and_then(|m| self.shape_at(world(self, m)));
        if resp.double_clicked() {
            self.open_table = at.map(|i| self.schema.0[self.shapes[i].table].0.clone());
        } else if resp.clicked() {
            self.selected = at;
        }
        if let Some(m) = resp.hover_pos() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if pinch != 1.0 {
                // The point under the pointer stays where it is.
                let before = world(self, m);
                self.zoom_to(self.zoom * pinch);
                self.center += before - world(self, m);
            } else {
                self.center -= scroll / self.zoom;
            }
        }
    }

    /// A curve from a foreign key's column to the column it points at.
    fn link(
        &self,
        painter: &egui::Painter,
        view: Rect,
        to: &dyn Fn(Pos2) -> Pos2,
        (a, ya, b, yb): (usize, f32, usize, f32),
        color: Color32,
        strong: bool,
    ) {
        let (ra, rb) = (self.shapes[a].rect(), self.shapes[b].rect());
        // Leave from the sides that face each other; -1 is the left side.
        let (sa, sb) = if a == b || (ra.left() < rb.right() && rb.left() < ra.right()) {
            (1.0, 1.0)
        } else if rb.right() <= ra.left() {
            (-1.0, 1.0)
        } else {
            (1.0, -1.0)
        };
        let side = |r: Rect, s: f32| if s < 0.0 { r.left() } else { r.right() };
        let from = pos2(side(ra, sa), ra.top() + ya);
        let end = pos2(side(rb, sb), rb.top() + yb);
        let bend = ((from.x - end.x).abs() * 0.4).clamp(28.0, 140.0);
        let points = [
            to(from),
            to(from + vec2(bend * sa, 0.0)),
            to(end + vec2(bend * sb, 0.0)),
            to(end),
        ];
        if !Rect::from_points(&points).intersects(view) {
            return;
        }
        let stroke = Stroke::new(if strong { 2.0 } else { 1.2 }, color);
        painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            stroke,
        ));
        let tip = points[3];
        let w = 6.0 * self.zoom.clamp(0.5, 1.2);
        painter.add(egui::Shape::convex_polygon(
            vec![
                tip,
                tip + vec2(w * sb, -w * 0.6),
                tip + vec2(w * sb, w * 0.6),
            ],
            color,
            Stroke::NONE,
        ));
    }

    fn shape(
        &self,
        painter: &egui::Painter,
        s: &Shape,
        rect: Rect,
        marked: bool,
        p: &theme::Palette,
    ) {
        let z = self.zoom;
        let (table, columns) = &self.schema.0[s.table];
        // Whole and half sizes only: every size fills the font texture.
        let font = |size: f32| (size * z * 2.0).round() / 2.0;
        let radius = 5.0 * z.min(1.0);
        painter.rect_filled(rect, radius, p.content);
        let title = Rect::from_min_size(rect.min, vec2(rect.width(), TITLE_H * z));
        painter.rect_filled(title, radius, p.control_stroke.gamma_multiply(0.6));
        let border = if marked { p.accent } else { p.separator };
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(if marked { 2.0 } else { 1.0 }, border),
            egui::StrokeKind::Outside,
        );
        let clip = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        if font(13.0) >= 4.0 {
            clip.text(
                pos2(rect.left() + 9.0 * z, title.center().y),
                egui::Align2::LEFT_CENTER,
                &table.name,
                egui::FontId::new(font(13.0), theme::semibold()),
                p.text,
            );
        }
        if font(11.5) < 5.0 {
            return;
        }
        let foreign: BTreeSet<&String> = self
            .schema
            .1
            .iter()
            .filter(|k| k.table == *table)
            .flat_map(|k| &k.columns)
            .collect();
        for (n, &c) in s.lines.iter().enumerate() {
            let col = &columns[c];
            let y = rect.top() + (TITLE_H + (n as f32 + 0.5) * LINE_H + 2.0) * z;
            let key = foreign.contains(&col.name);
            // A full dot for the primary key, a ring for a foreign key.
            let dot = pos2(rect.left() + 12.0 * z, y);
            if col.primary_key {
                clip.circle_filled(dot, 3.2 * z, p.orange);
            }
            if key {
                clip.circle_stroke(dot, 4.6 * z, Stroke::new(1.3 * z, p.accent));
            }
            let left = rect.left() + 22.0 * z;
            let name = clip.text(
                pos2(left, y),
                egui::Align2::LEFT_CENTER,
                &col.name,
                egui::FontId::monospace(font(11.5)),
                p.text,
            );
            let rest = clip.with_clip_rect(
                Rect::from_min_max(pos2(name.right() + 8.0 * z, rect.top()), rect.max)
                    .intersect(clip.clip_rect()),
            );
            rest.text(
                pos2(rect.right() - 8.0 * z, y),
                egui::Align2::RIGHT_CENTER,
                &col.data_type,
                egui::FontId::monospace(font(10.0)),
                p.tertiary,
            );
        }
        if s.hidden > 0 {
            let y = rect.top() + (TITLE_H + (s.lines.len() as f32 + 0.5) * LINE_H + 2.0) * z;
            clip.text(
                pos2(rect.left() + 22.0 * z, y),
                egui::Align2::LEFT_CENTER,
                format!("{} more", s.hidden),
                egui::FontId::proportional(font(11.0)),
                p.secondary,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        let column = |name: &str, primary_key| ColumnBrief {
            name: name.into(),
            data_type: "int".into(),
            primary_key,
        };
        let table = |s: &str, n: &str, extra: usize| {
            let mut c = vec![column("id", true), column("ref", false)];
            c.extend((0..extra).map(|i| column(&format!("c{i}"), false)));
            (TableRef::new(Some(s), n), c)
        };
        let key = |a: &str, b: &str| ForeignKey {
            name: String::new(),
            table: TableRef::new(Some("s"), a),
            columns: vec!["ref".into()],
            ref_table: TableRef::new(Some("s"), b),
            ref_columns: vec!["id".into()],
        };
        (
            vec![
                table("s", "orders", 60),
                table("s", "customers", 0),
                table("s", "lonely", 0),
                table("x", "other", 0),
            ],
            // The last key leads to a table that is not listed.
            vec![key("orders", "customers"), key("orders", "gone")],
        )
    }

    #[test]
    fn chooses_what_to_show() {
        let mut t = ErdTab::new(1);
        t.on_loaded(Ok(schema()));
        assert_eq!((t.shapes.len(), t.links.len()), (4, 1));
        assert_eq!((t.shapes[0].lines.len(), t.shapes[0].hidden), (40, 22));
        t.search = "custom".into();
        t.arrange();
        assert_eq!(t.shapes.len(), 2, "with the tables linked to it");
        t.keys_only = true;
        t.arrange();
        assert_eq!((t.shapes[0].lines.len(), t.shapes[0].hidden), (2, 0));
        t.search.clear();
        t.only = Some("x".into());
        t.arrange();
        assert_eq!((t.shapes.len(), t.links.len()), (1, 0));
    }
}
