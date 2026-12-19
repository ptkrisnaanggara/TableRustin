//! Colours and spacing shared by the screens.

use eframe::egui::{self, Color32};
use tablerustin::config::Tag;

pub fn apply(ctx: &egui::Context) {
    // Both the dark and the light style, so switching theme keeps the spacing.
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        style.spacing.interact_size.y = 24.0;
    });
}

pub fn tag_color(tag: Tag) -> Color32 {
    let [r, g, b] = tag.rgb();
    Color32::from_rgb(r, g, b)
}

pub fn is_dark(ui: &egui::Ui) -> bool {
    ui.visuals().dark_mode
}

/// Background for a cell changed in the grid but not yet committed.
pub fn edited_bg(ui: &egui::Ui) -> Color32 {
    if is_dark(ui) {
        Color32::from_rgb(92, 78, 20)
    } else {
        Color32::from_rgb(255, 238, 170)
    }
}

/// Background for a row marked for deletion.
pub fn deleted_bg(ui: &egui::Ui) -> Color32 {
    if is_dark(ui) {
        Color32::from_rgb(96, 34, 34)
    } else {
        Color32::from_rgb(255, 205, 205)
    }
}

/// Background for a row added in the grid.
pub fn inserted_bg(ui: &egui::Ui) -> Color32 {
    if is_dark(ui) {
        Color32::from_rgb(30, 80, 44)
    } else {
        Color32::from_rgb(205, 245, 210)
    }
}

pub fn error_color(ui: &egui::Ui) -> Color32 {
    ui.visuals().error_fg_color
}

pub fn ok_color(ui: &egui::Ui) -> Color32 {
    if is_dark(ui) {
        Color32::from_rgb(120, 200, 120)
    } else {
        Color32::from_rgb(30, 130, 50)
    }
}

/// A small coloured pill showing a connection's environment tag.
pub fn tag_badge(ui: &mut egui::Ui, tag: Tag) {
    let text = egui::RichText::new(tag.label())
        .small()
        .color(Color32::WHITE);
    egui::Frame::new()
        .fill(tag_color(tag))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(text));
}
