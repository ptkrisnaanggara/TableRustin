//! Quick open: a search box over a list (tables, saved queries, databases)
//! driven by the keyboard, for Open Anything (Cmd+P) and Open Database
//! (Cmd+K).

use eframe::egui::{self, Key, RichText};

use super::icons::{self, Icon};
use super::theme;

pub struct Item<T> {
    pub title: String,
    pub detail: String,
    pub icon: Icon,
    pub value: T,
}

pub struct Palette<T> {
    pub hint: &'static str,
    pub items: Vec<Item<T>>,
    query: String,
    selected: usize,
    focus: bool,
}

pub enum Outcome<T> {
    Open,
    Picked(T),
    Closed,
}

impl<T: Clone> Palette<T> {
    pub fn new(hint: &'static str, items: Vec<Item<T>>) -> Self {
        Self {
            hint,
            items,
            query: String::new(),
            selected: 0,
            focus: true,
        }
    }

    /// Items matching the query, best first.
    fn matches(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        let mut scored: Vec<(u32, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| score(&q, &it.title.to_lowercase()).map(|s| (s, i)))
            .collect();
        scored.sort_by_key(|(s, i)| (*s, *i));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Outcome<T> {
        let shown = self.matches();
        let (down, up, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
                i.consume_key(egui::Modifiers::NONE, Key::Escape),
            )
        });
        if esc {
            return Outcome::Closed;
        }
        if !shown.is_empty() {
            if down {
                self.selected = (self.selected + 1) % shown.len();
            }
            if up {
                self.selected = (self.selected + shown.len() - 1) % shown.len();
            }
            self.selected = self.selected.min(shown.len() - 1);
        }
        if enter {
            return match shown.get(self.selected) {
                Some(i) => Outcome::Picked(self.items[*i].value.clone()),
                None => Outcome::Closed,
            };
        }
        let mut picked = None;
        let modal = egui::Modal::new(egui::Id::unique("quick-open"))
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .inner_margin(egui::Margin::same(10))
                    .corner_radius(egui::CornerRadius::same(12)),
            )
            .show(ctx, |ui| {
                ui.set_width(520.0);
                let p = theme::pal(ui);
                let before = self.query.clone();
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(RichText::new(self.hint).color(p.tertiary))
                        .font(egui::FontId::proportional(16.0))
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                if self.query != before {
                    self.selected = 0;
                }
                ui.add_space(6.0);
                theme::hairline(ui);
                ui.add_space(4.0);
                if shown.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Nothing matches.").color(p.secondary));
                    ui.add_space(6.0);
                }
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        for (row, i) in shown.iter().enumerate() {
                            let it = &self.items[*i];
                            let on = row == self.selected;
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 28.0),
                                egui::Sense::click(),
                            );
                            if on {
                                ui.painter().rect_filled(rect, 6.0, p.accent);
                                resp.scroll_to_me(None);
                            } else if resp.hovered() {
                                ui.painter().rect_filled(rect, 6.0, p.hover);
                            }
                            let fg = if on { egui::Color32::WHITE } else { p.text };
                            let icon_rect = egui::Rect::from_center_size(
                                rect.left_center() + egui::vec2(16.0, 0.0),
                                egui::vec2(14.0, 14.0),
                            );
                            icons::paint(
                                ui.painter(),
                                icon_rect,
                                it.icon,
                                if on { fg } else { p.secondary },
                            );
                            ui.painter().text(
                                rect.left_center() + egui::vec2(32.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                &it.title,
                                egui::FontId::proportional(13.5),
                                fg,
                            );
                            ui.painter().text(
                                rect.right_center() - egui::vec2(10.0, 0.0),
                                egui::Align2::RIGHT_CENTER,
                                &it.detail,
                                egui::FontId::proportional(12.0),
                                if on {
                                    fg.gamma_multiply(0.8)
                                } else {
                                    p.tertiary
                                },
                            );
                            if resp.clicked() {
                                picked = Some(it.value.clone());
                            }
                        }
                    });
            });
        if let Some(v) = picked {
            return Outcome::Picked(v);
        }
        if modal.should_close() {
            return Outcome::Closed;
        }
        Outcome::Open
    }
}

/// Lower is better; `None` when `q` is not in `text` in order.
fn score(q: &str, text: &str) -> Option<u32> {
    if q.is_empty() {
        return Some(0);
    }
    if text == q {
        return Some(0);
    }
    if text.starts_with(q) {
        return Some(1);
    }
    if let Some(pos) = text.find(q) {
        return Some(2 + pos as u32);
    }
    // Letters in order, e.g. "ordit" finds "order_items".
    let mut gaps = 0u32;
    let mut chars = text.chars();
    for qc in q.chars() {
        loop {
            match chars.next() {
                Some(c) if c == qc => break,
                Some(_) => gaps += 1,
                None => return None,
            }
        }
    }
    Some(1000 + gaps)
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn exact_beats_prefix_beats_substring_beats_letters() {
        let s = |t| score("order", t);
        assert!(s("order") < s("orders"));
        assert!(s("orders") < s("old_orders"));
        assert!(s("old_orders") < s("o_r_d_e_r"));
        assert!(score("ordit", "order_items").is_some());
        assert_eq!(score("xyz", "orders"), None);
    }
}
