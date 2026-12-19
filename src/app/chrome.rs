//! Window chrome shared by the SQL, Redis and MongoDB workspaces.

use eframe::egui::{self, RichText};
use tablerustin::config::{ConnectionConfig, SafeMode};

use super::icons::{self, Icon};
use super::theme;

/// The bar at the top of a workspace: connection name, server version,
/// safe mode, then `middle` (a database picker...) and, right-aligned,
/// `right` (laid out right to left).
pub fn top_bar(
    ui: &mut egui::Ui,
    cfg: &ConnectionConfig,
    version: &str,
    middle: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    let p = theme::pal(ui);
    let color = theme::tag_color(cfg.tag);
    egui::Panel::top("connection-bar")
        .frame(
            egui::Frame::new()
                .fill(p.chrome)
                .inner_margin(egui::Margin::symmetric(12, 7)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                theme::dot(ui, color, 4.5);
                ui.label(theme::title(cfg.display_name(), 13.5));
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        version.split(" (").next().unwrap_or_default(),
                        cfg.summary()
                    ))
                    .size(12.0)
                    .color(p.secondary),
                );
                if cfg.safe_mode != SafeMode::Off {
                    theme::capsule(ui, Icon::Lock, cfg.safe_mode.label());
                }
                middle(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    right(ui);
                });
            });
        });
}

/// The database icon in front of a database picker.
pub fn database_icon(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
    icons::paint(ui.painter(), r, Icon::Database, theme::pal(ui).secondary);
}

/// The bar at the bottom: a count, the last status message, and the
/// current database with a green dot.
pub fn status_bar(ui: &mut egui::Ui, count: &str, status: Option<&str>, current: &str) {
    let p = theme::pal(ui);
    egui::Panel::bottom("status-bar")
        .frame(
            egui::Frame::new()
                .fill(p.chrome)
                .inner_margin(egui::Margin::symmetric(12, 4)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(RichText::new(count).small().color(p.secondary));
                if let Some(s) = status {
                    ui.add(egui::Label::new(RichText::new(s).small().color(p.text)).truncate());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(RichText::new(current).small().color(p.secondary));
                    theme::dot(ui, p.green, 3.0);
                });
            });
        });
}

/// A centred placeholder for an empty content area.
pub fn empty_state(ui: &mut egui::Ui, icon: Icon, title: &str, text: &str) {
    let p = theme::pal(ui);
    ui.add_space((ui.available_height() / 2.0 - 80.0).max(40.0));
    ui.vertical_centered(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
        icons::paint(ui.painter(), r, icon, p.tertiary);
        ui.add_space(10.0);
        ui.label(theme::title(title, 15.0).color(p.secondary));
        ui.add_space(2.0);
        ui.label(RichText::new(text).color(p.tertiary));
    });
}

/// A confirmation sheet. Returns `Some(true)` when confirmed, `Some(false)`
/// when cancelled, `None` while open.
pub fn confirm(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    text: &str,
    code: Option<&str>,
    action: &str,
    destructive: bool,
) -> Option<bool> {
    let mut answer = None;
    let modal = theme::modal(ctx, egui::Id::unique(("confirm", id))).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.label(theme::title(title, 15.0));
        ui.add_space(4.0);
        ui.label(RichText::new(text).color(theme::secondary(ui)));
        if let Some(code) = code {
            ui.add_space(8.0);
            theme::code_block(ui, code, 160.0);
        }
        theme::dialog_buttons(ui, |ui| {
            let ok = if destructive {
                theme::destructive_button(ui, action, true)
            } else {
                theme::primary_button(ui, action, true)
            };
            if ok.clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                answer = Some(true);
            }
            if theme::button(ui, "Cancel", true).clicked() {
                answer = Some(false);
            }
        });
    });
    if answer.is_none() && modal.should_close() {
        answer = Some(false);
    }
    answer
}

/// A one-field sheet (a name, a TTL...). Returns `Some(Some(text))` when
/// confirmed, `Some(None)` when cancelled.
#[allow(clippy::too_many_arguments)]
pub fn prompt(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    text: &str,
    label: &str,
    value: &mut String,
    hint: &str,
    action: &str,
    error: Option<&str>,
) -> Option<Option<String>> {
    let mut answer = None;
    let modal = theme::modal(ctx, egui::Id::unique(("prompt", id))).show(ctx, |ui| {
        ui.set_width(400.0);
        ui.label(theme::title(title, 15.0));
        if !text.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(text).color(theme::secondary(ui)));
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(label);
            let r = ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY),
            );
            if !r.has_focus() && !ui.ctx().memory(|m| m.focused().is_some()) {
                r.request_focus();
            }
        });
        if let Some(e) = error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(theme::error_color(ui)));
        }
        theme::dialog_buttons(ui, |ui| {
            if theme::primary_button(ui, action, true).clicked()
                || ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                answer = Some(Some(value.clone()));
            }
            if theme::button(ui, "Cancel", true).clicked() {
                answer = Some(None);
            }
        });
    });
    if answer.is_none() && modal.should_close() {
        answer = Some(None);
    }
    answer
}

/// A small coloured tag with short text, such as a Redis key's type.
pub fn type_tag(ui: &mut egui::Ui, text: &str, rgb: [u8; 3], width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::hover());
    let c = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(4), c.gamma_multiply(0.18));
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::new(10.0, theme::semibold()),
        c,
    );
}
