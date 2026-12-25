//! Small line icons drawn with the painter, so they look the same on every
//! platform and match the text colour (no emoji).

use eframe::egui::{
    pos2, vec2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Table,
    View,
    Query,
    Database,
    Plus,
    Minus,
    Close,
    Reload,
    Lock,
    Key,
    Filter,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    ChevronFirst,
    ChevronLast,
    Trash,
    Search,
    Check,
    Warning,
    Rows,
    Clock,
    Bookmark,
    Upload,
    Download,
    Wand,
    Ellipsis,
    Folder,
    Puzzle,
    Diagram,
    Follow,
}

/// Draws `icon` to fit inside `rect`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), vec2(s, s));
    let w = (s / 11.0).clamp(1.1, 1.6);
    let st = Stroke::new(w, color);
    let at = |x: f32, y: f32| pos2(r.left() + x * s, r.top() + y * s);
    let line = |a: Pos2, b: Pos2| {
        p.line_segment([a, b], st);
    };
    let poly = |pts: Vec<Pos2>| {
        let _ = p.add(Shape::line(pts, st));
    };
    match icon {
        Icon::Folder => {
            poly(vec![
                at(0.06, 0.80),
                at(0.06, 0.20),
                at(0.38, 0.20),
                at(0.48, 0.32),
                at(0.94, 0.32),
                at(0.94, 0.80),
                at(0.06, 0.80),
            ]);
            line(at(0.06, 0.42), at(0.94, 0.42));
        }
        Icon::Table => {
            let b = Rect::from_min_max(at(0.06, 0.14), at(0.94, 0.86));
            p.rect_stroke(b, CornerRadius::same(2), st, StrokeKind::Inside);
            line(at(0.06, 0.40), at(0.94, 0.40));
            line(at(0.06, 0.63), at(0.94, 0.63));
            line(at(0.40, 0.40), at(0.40, 0.86));
        }
        Icon::View => {
            let b = Rect::from_min_max(at(0.06, 0.14), at(0.94, 0.86));
            p.rect_stroke(b, CornerRadius::same(2), st, StrokeKind::Inside);
            p.circle_stroke(at(0.5, 0.5), s * 0.16, st);
            line(at(0.06, 0.5), at(0.30, 0.5));
            line(at(0.70, 0.5), at(0.94, 0.5));
        }
        Icon::Query => {
            let b = Rect::from_min_max(at(0.06, 0.12), at(0.94, 0.88));
            p.rect_stroke(b, CornerRadius::same(2), st, StrokeKind::Inside);
            poly(vec![at(0.24, 0.36), at(0.40, 0.50), at(0.24, 0.64)]);
            line(at(0.48, 0.66), at(0.74, 0.66));
        }
        Icon::Database => {
            let rx = s * 0.36;
            let ry = s * 0.12;
            let c = at(0.5, 0.2);
            let ellipse = |cy: f32, full: bool| {
                let n = 24;
                let range = if full { 0..=n } else { 0..=n / 2 };
                let pts: Vec<Pos2> = range
                    .map(|i| {
                        let t = std::f32::consts::TAU * i as f32 / n as f32;
                        pos2(c.x + rx * t.cos(), cy + ry * t.sin())
                    })
                    .collect();
                let _ = p.add(Shape::line(pts, st));
            };
            ellipse(c.y, true);
            ellipse(at(0.5, 0.5).y, false);
            ellipse(at(0.5, 0.8).y, false);
            line(pos2(c.x - rx, c.y), pos2(c.x - rx, at(0.5, 0.8).y));
            line(pos2(c.x + rx, c.y), pos2(c.x + rx, at(0.5, 0.8).y));
        }
        Icon::Plus => {
            line(at(0.5, 0.15), at(0.5, 0.85));
            line(at(0.15, 0.5), at(0.85, 0.5));
        }
        Icon::Minus => {
            line(at(0.15, 0.5), at(0.85, 0.5));
        }
        Icon::Close => {
            line(at(0.22, 0.22), at(0.78, 0.78));
            line(at(0.78, 0.22), at(0.22, 0.78));
        }
        Icon::Reload => {
            let c = at(0.5, 0.52);
            let rad = s * 0.34;
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let t = -0.9 + 4.9 * i as f32 / 20.0;
                    pos2(c.x + rad * t.cos(), c.y + rad * t.sin())
                })
                .collect();
            let end = pts[0];
            let _ = p.add(Shape::line(pts, st));
            poly(vec![
                pos2(end.x - s * 0.20, end.y - s * 0.02),
                end,
                pos2(end.x - s * 0.04, end.y + s * 0.20),
            ]);
        }
        Icon::Lock => {
            let b = Rect::from_min_max(at(0.18, 0.45), at(0.82, 0.90));
            p.rect_filled(b, CornerRadius::same(2), color);
            let pts: Vec<Pos2> = (0..=12)
                .map(|i| {
                    let t = std::f32::consts::PI * (1.0 + i as f32 / 12.0);
                    pos2(
                        at(0.5, 0.0).x + s * 0.21 * t.cos(),
                        at(0.0, 0.38).y + s * 0.24 * t.sin(),
                    )
                })
                .collect();
            let first = pts[0];
            let last = pts[12];
            let _ = p.add(Shape::line(pts, st));
            line(first, pos2(first.x, at(0.0, 0.46).y));
            line(last, pos2(last.x, at(0.0, 0.46).y));
        }
        Icon::Key => {
            p.circle_stroke(at(0.30, 0.5), s * 0.2, st);
            line(at(0.50, 0.5), at(0.92, 0.5));
            line(at(0.78, 0.5), at(0.78, 0.68));
            line(at(0.90, 0.5), at(0.90, 0.64));
        }
        Icon::Filter => {
            line(at(0.10, 0.25), at(0.90, 0.25));
            line(at(0.24, 0.50), at(0.76, 0.50));
            line(at(0.40, 0.75), at(0.60, 0.75));
        }
        Icon::ChevronLeft => poly(vec![at(0.62, 0.18), at(0.32, 0.5), at(0.62, 0.82)]),
        Icon::ChevronRight => poly(vec![at(0.38, 0.18), at(0.68, 0.5), at(0.38, 0.82)]),
        Icon::ChevronDown => poly(vec![at(0.18, 0.36), at(0.5, 0.66), at(0.82, 0.36)]),
        Icon::ChevronUp => poly(vec![at(0.18, 0.64), at(0.5, 0.34), at(0.82, 0.64)]),
        Icon::ChevronFirst => {
            poly(vec![at(0.70, 0.18), at(0.40, 0.5), at(0.70, 0.82)]);
            line(at(0.26, 0.18), at(0.26, 0.82));
        }
        Icon::ChevronLast => {
            poly(vec![at(0.30, 0.18), at(0.60, 0.5), at(0.30, 0.82)]);
            line(at(0.74, 0.18), at(0.74, 0.82));
        }
        Icon::Trash => {
            line(at(0.12, 0.24), at(0.88, 0.24));
            poly(vec![
                at(0.38, 0.24),
                at(0.40, 0.10),
                at(0.60, 0.10),
                at(0.62, 0.24),
            ]);
            poly(vec![
                at(0.22, 0.24),
                at(0.28, 0.90),
                at(0.72, 0.90),
                at(0.78, 0.24),
            ]);
            line(at(0.43, 0.40), at(0.44, 0.74));
            line(at(0.57, 0.40), at(0.56, 0.74));
        }
        Icon::Search => {
            p.circle_stroke(at(0.42, 0.42), s * 0.27, st);
            line(at(0.62, 0.62), at(0.88, 0.88));
        }
        Icon::Check => poly(vec![at(0.14, 0.52), at(0.40, 0.78), at(0.88, 0.24)]),
        Icon::Warning => {
            let _ = p.add(Shape::closed_line(
                vec![at(0.5, 0.08), at(0.94, 0.88), at(0.06, 0.88)],
                st,
            ));
            line(at(0.5, 0.36), at(0.5, 0.62));
            p.circle_filled(at(0.5, 0.75), w * 0.8, color);
        }
        Icon::Rows => {
            for y in [0.22, 0.5, 0.78] {
                line(at(0.10, y), at(0.90, y));
            }
        }
        Icon::Clock => {
            p.circle_stroke(at(0.5, 0.5), s * 0.42, st);
            poly(vec![at(0.5, 0.24), at(0.5, 0.5), at(0.68, 0.60)]);
        }
        Icon::Bookmark => {
            let _ = p.add(Shape::closed_line(
                vec![
                    at(0.24, 0.10),
                    at(0.76, 0.10),
                    at(0.76, 0.90),
                    at(0.5, 0.70),
                    at(0.24, 0.90),
                ],
                st,
            ));
        }
        Icon::Upload => {
            line(at(0.5, 0.12), at(0.5, 0.66));
            poly(vec![at(0.28, 0.32), at(0.5, 0.12), at(0.72, 0.32)]);
            poly(vec![
                at(0.14, 0.62),
                at(0.14, 0.88),
                at(0.86, 0.88),
                at(0.86, 0.62),
            ]);
        }
        Icon::Download => {
            line(at(0.5, 0.12), at(0.5, 0.66));
            poly(vec![at(0.28, 0.46), at(0.5, 0.66), at(0.72, 0.46)]);
            poly(vec![
                at(0.14, 0.62),
                at(0.14, 0.88),
                at(0.86, 0.88),
                at(0.86, 0.62),
            ]);
        }
        Icon::Wand => {
            line(at(0.14, 0.86), at(0.66, 0.34));
            line(at(0.70, 0.10), at(0.70, 0.24));
            line(at(0.84, 0.30), at(0.94, 0.30));
            line(at(0.80, 0.18), at(0.88, 0.12));
        }
        Icon::Puzzle => {
            // A jigsaw piece: a square with knobs on the top and right edges.
            poly(vec![
                at(0.37, 0.30),
                at(0.12, 0.30),
                at(0.12, 0.92),
                at(0.74, 0.92),
                at(0.74, 0.67),
            ]);
            poly(vec![at(0.51, 0.30), at(0.74, 0.30), at(0.74, 0.53)]);
            let _ = p.add(Shape::circle_stroke(at(0.44, 0.21), s * 0.10, st));
            let _ = p.add(Shape::circle_stroke(at(0.83, 0.60), s * 0.10, st));
        }
        Icon::Diagram => {
            // Two tables joined by a line.
            for (a, b) in [((0.06, 0.10), (0.46, 0.44)), ((0.54, 0.56), (0.94, 0.90))] {
                let b = Rect::from_min_max(at(a.0, a.1), at(b.0, b.1));
                p.rect_stroke(b, CornerRadius::same(1), st, StrokeKind::Inside);
            }
            poly(vec![at(0.26, 0.44), at(0.26, 0.73), at(0.54, 0.73)]);
        }
        Icon::Follow => {
            line(at(0.24, 0.76), at(0.78, 0.22));
            poly(vec![at(0.36, 0.22), at(0.78, 0.22), at(0.78, 0.64)]);
        }
        Icon::Ellipsis => {
            for x in [0.2, 0.5, 0.8] {
                p.circle_filled(at(x, 0.5), w * 1.1, color);
            }
        }
    }
}
