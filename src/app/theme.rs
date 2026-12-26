//! The look of the app: a macOS-style palette, fonts, and small widgets
//! (buttons, segmented controls, sidebar rows) shared by the screens.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Response,
    RichText, Sense, Shadow, Stroke, TextStyle, Vec2,
};
use tablerustin::config::{Engine, Tag};

use super::icons::{self, Icon};

/// Colours for one appearance (light or dark).
pub struct Palette {
    /// Content area: grids, editors.
    pub content: Color32,
    /// Window chrome: toolbars, tab bar, status bar.
    pub chrome: Color32,
    pub sidebar: Color32,
    pub separator: Color32,
    pub text: Color32,
    pub secondary: Color32,
    pub tertiary: Color32,
    pub accent: Color32,
    /// Control background (buttons, popup buttons).
    pub control: Color32,
    pub control_hover: Color32,
    pub control_stroke: Color32,
    pub field: Color32,
    pub stripe: Color32,
    pub hover: Color32,
    /// Selected row in a list that has focus.
    pub selection: Color32,
    pub red: Color32,
    pub green: Color32,
    pub orange: Color32,
}

pub const LIGHT: Palette = Palette {
    content: Color32::from_rgb(255, 255, 255),
    chrome: Color32::from_rgb(246, 246, 246),
    sidebar: Color32::from_rgb(237, 236, 239),
    separator: Color32::from_rgb(222, 222, 224),
    text: Color32::from_rgb(29, 29, 31),
    secondary: Color32::from_rgb(110, 110, 115),
    tertiary: Color32::from_rgb(162, 162, 168),
    accent: Color32::from_rgb(0, 122, 255),
    control: Color32::from_rgb(255, 255, 255),
    control_hover: Color32::from_rgb(242, 242, 244),
    control_stroke: Color32::from_rgb(208, 208, 213),
    field: Color32::from_rgb(255, 255, 255),
    stripe: Color32::from_rgb(244, 245, 247),
    hover: Color32::from_rgba_premultiplied(0, 0, 0, 12),
    selection: Color32::from_rgb(0, 100, 225),
    red: Color32::from_rgb(255, 59, 48),
    green: Color32::from_rgb(40, 167, 69),
    orange: Color32::from_rgb(255, 149, 0),
};

pub const DARK: Palette = Palette {
    content: Color32::from_rgb(30, 30, 30),
    chrome: Color32::from_rgb(40, 40, 42),
    sidebar: Color32::from_rgb(34, 34, 36),
    separator: Color32::from_rgb(56, 56, 58),
    text: Color32::from_rgb(229, 229, 231),
    secondary: Color32::from_rgb(152, 152, 157),
    tertiary: Color32::from_rgb(99, 99, 102),
    accent: Color32::from_rgb(10, 132, 255),
    control: Color32::from_rgb(66, 66, 69),
    control_hover: Color32::from_rgb(78, 78, 82),
    control_stroke: Color32::from_rgb(78, 78, 82),
    field: Color32::from_rgb(28, 28, 30),
    stripe: Color32::from_rgb(36, 36, 38),
    hover: Color32::from_rgba_premultiplied(16, 16, 16, 16),
    selection: Color32::from_rgb(0, 88, 208),
    red: Color32::from_rgb(255, 69, 58),
    green: Color32::from_rgb(48, 209, 88),
    orange: Color32::from_rgb(255, 159, 10),
};

pub fn pal(ui: &egui::Ui) -> &'static Palette {
    pal_ctx(ui.ctx())
}

pub fn pal_ctx(ctx: &egui::Context) -> &'static Palette {
    if ctx.global_style().visuals.dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

/// The semibold family, for titles and emphasis.
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub const RADIUS: u8 = 6;

pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    // Cmd+= / Cmd+- size the SQL editor font and Cmd+0 hides the sidebar,
    // as in TablePlus, so they do not zoom the whole window.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.style_mut_of(egui::Theme::Light, |s| style(s, &LIGHT, false));
    ctx.style_mut_of(egui::Theme::Dark, |s| style(s, &DARK, true));
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add(
        &mut fonts,
        "inter",
        include_bytes!("../../assets/fonts/Inter-Regular.otf"),
    );
    add(
        &mut fonts,
        "inter-semibold",
        include_bytes!("../../assets/fonts/Inter-SemiBold.otf"),
    );
    add(
        &mut fonts,
        "jetbrains-mono",
        include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf"),
    );
    // Keep egui's fonts as fallbacks for symbols Inter lacks.
    let fallback_prop = fonts.families[&FontFamily::Proportional].clone();
    let fallback_mono = fonts.families[&FontFamily::Monospace].clone();
    let with = |first: &str, rest: &[String]| {
        std::iter::once(first.to_string())
            .chain(rest.iter().cloned())
            .collect::<Vec<_>>()
    };
    fonts
        .families
        .insert(FontFamily::Proportional, with("inter", &fallback_prop));
    fonts.families.insert(
        FontFamily::Monospace,
        with("jetbrains-mono", &fallback_mono),
    );
    fonts
        .families
        .insert(semibold(), with("inter-semibold", &fallback_prop));
    ctx.set_fonts(fonts);
}

fn style(style: &mut egui::Style, p: &Palette, dark: bool) {
    use TextStyle::*;
    style.text_styles = [
        (Heading, FontId::new(20.0, semibold())),
        (Body, FontId::new(13.0, FontFamily::Proportional)),
        (Button, FontId::new(13.0, FontFamily::Proportional)),
        (Small, FontId::new(11.0, FontFamily::Proportional)),
        (Monospace, FontId::new(12.5, FontFamily::Monospace)),
    ]
    .into();

    let s = &mut style.spacing;
    s.item_spacing = Vec2::new(8.0, 6.0);
    s.button_padding = Vec2::new(10.0, 3.0);
    s.interact_size = Vec2::new(24.0, 22.0);
    s.window_margin = Margin::same(18);
    s.menu_margin = Margin::same(5);
    s.icon_width = 14.0;
    s.icon_width_inner = 8.0;
    s.combo_height = 300.0;
    s.scroll.bar_width = 8.0;
    s.scroll.floating = true;

    let v = &mut style.visuals;
    *v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.secondary);
    v.hyperlink_color = p.accent;
    v.panel_fill = p.chrome;
    v.window_fill = if dark {
        Color32::from_rgb(44, 44, 46)
    } else {
        Color32::from_rgb(250, 250, 250)
    };
    v.window_stroke = Stroke::new(1.0, p.separator);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow {
        offset: [0, 10],
        blur: 36,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 140 } else { 60 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 120 } else { 40 }),
    };
    v.extreme_bg_color = p.field;
    v.text_edit_bg_color = Some(p.field);
    v.faint_bg_color = p.stripe;
    v.error_fg_color = p.red;
    v.warn_fg_color = p.orange;
    v.selection.bg_fill = p.accent.gamma_multiply(if dark { 0.55 } else { 0.28 });
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.grid.striped = false;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.text_cursor.stroke = Stroke::new(1.5, p.accent);

    let r = CornerRadius::same(RADIUS);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.chrome;
    w.noninteractive.weak_bg_fill = p.chrome;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.separator);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = p.control;
    w.inactive.weak_bg_fill = p.control;
    w.inactive.bg_stroke = Stroke::new(1.0, p.control_stroke);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = r;
    w.inactive.expansion = 0.0;

    w.hovered.bg_fill = p.control_hover;
    w.hovered.weak_bg_fill = p.control_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.control_stroke);
    w.hovered.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.accent;
    w.active.weak_bg_fill = p.control_hover;
    w.active.bg_stroke = Stroke::new(1.0, p.control_stroke);
    w.active.fg_stroke = Stroke::new(1.0, p.text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open.bg_fill = p.control_hover;
    w.open.weak_bg_fill = p.control_hover;
    w.open.bg_stroke = Stroke::new(1.0, p.control_stroke);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = r;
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
    pal(ui)
        .orange
        .gamma_multiply(if is_dark(ui) { 0.30 } else { 0.22 })
}

/// Background for a row marked for deletion.
pub fn deleted_bg(ui: &egui::Ui) -> Color32 {
    pal(ui)
        .red
        .gamma_multiply(if is_dark(ui) { 0.28 } else { 0.16 })
}

/// Background for a row added in the grid.
pub fn inserted_bg(ui: &egui::Ui) -> Color32 {
    pal(ui)
        .green
        .gamma_multiply(if is_dark(ui) { 0.26 } else { 0.16 })
}

pub fn error_color(ui: &egui::Ui) -> Color32 {
    pal(ui).red
}

pub fn secondary(ui: &egui::Ui) -> Color32 {
    pal(ui).secondary
}

pub fn dot(ui: &mut egui::Ui, color: Color32, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0 + 2.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

/// An uppercase section title in the sidebar.
pub fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text.to_uppercase())
            .size(10.5)
            .family(semibold())
            .color(pal(ui).tertiary),
    );
}

/// A title in semibold.
pub fn title(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).family(semibold())
}

/// The default button of a dialog: accent fill, white text.
pub fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> Response {
    let p = pal(ui);
    let fill = if enabled {
        p.accent
    } else {
        p.accent.gamma_multiply(0.45)
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(Color32::WHITE))
            .fill(fill)
            .stroke(Stroke::NONE)
            .min_size(Vec2::new(76.0, 24.0)),
    )
}

/// A plain dialog button with a minimum width, so button rows line up.
pub fn button(ui: &mut egui::Ui, text: &str, enabled: bool) -> Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(text).min_size(Vec2::new(76.0, 24.0)),
    )
}

/// A button that destroys something: red text.
pub fn destructive_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> Response {
    let p = pal(ui);
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(Color32::WHITE))
            .fill(p.red)
            .stroke(Stroke::NONE)
            .min_size(Vec2::new(76.0, 24.0)),
    )
}

/// A borderless toolbar button showing only an icon, with a hover tint.
pub fn icon_button(ui: &mut egui::Ui, icon: Icon, tooltip: &str) -> Response {
    icon_toggle(ui, icon, false, tooltip)
}

pub fn icon_toggle(ui: &mut egui::Ui, icon: Icon, on: bool, tooltip: &str) -> Response {
    let size = Vec2::new(26.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = pal(ui);
    let enabled = ui.is_enabled();
    if on {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS),
            p.accent.gamma_multiply(0.18),
        );
    } else if resp.hovered() && enabled {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), p.hover);
    }
    let color = if !enabled {
        p.tertiary
    } else if on {
        p.accent
    } else {
        p.secondary
    };
    icons::paint(ui.painter(), rect.shrink2(Vec2::new(6.0, 4.0)), icon, color);
    resp.on_hover_text(tooltip)
}

/// A borderless text button for toolbars (secondary colour, hover tint).
pub fn toolbar_button(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    text: &str,
    enabled: bool,
) -> Response {
    let p = pal(ui);
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(12.5),
        if enabled { p.text } else { p.tertiary },
    );
    let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
    let size = Vec2::new(galley.size().x + icon_w + 14.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if resp.hovered() && enabled {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), p.hover);
    }
    let mut x = rect.left() + 7.0;
    if let Some(icon) = icon {
        let r =
            egui::Rect::from_center_size(egui::pos2(x + 6.0, rect.center().y), Vec2::splat(12.0));
        icons::paint(
            ui.painter(),
            r,
            icon,
            if enabled { p.secondary } else { p.tertiary },
        );
        x += icon_w;
    }
    ui.painter().galley(
        egui::pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        p.text,
    );
    resp
}

/// A macOS segmented control. Returns true when the value changed.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let p = pal(ui);
    let font = FontId::proportional(12.5);
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), p.text)
                .size()
                .x
                + 22.0
        })
        .collect();
    let total: f32 = widths.iter().sum::<f32>() + 4.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(total, 24.0), Sense::hover());
    let painter = ui.painter();
    let track = if is_dark(ui) {
        Color32::from_rgb(58, 58, 60)
    } else {
        Color32::from_rgb(227, 227, 230)
    };
    painter.rect_filled(rect, CornerRadius::same(7), track);
    let mut changed = false;
    let mut x = rect.left() + 2.0;
    for (i, (opt, label)) in options.iter().enumerate() {
        let seg =
            egui::Rect::from_min_size(egui::pos2(x, rect.top() + 2.0), Vec2::new(widths[i], 20.0));
        let resp = ui.interact(seg, ui.scope_id().with(("seg", i, label)), Sense::click());
        let selected = *value == *opt;
        if selected {
            let fill = if is_dark(ui) {
                Color32::from_rgb(99, 99, 102)
            } else {
                Color32::WHITE
            };
            ui.painter().rect_filled(seg, CornerRadius::same(5), fill);
            if !is_dark(ui) {
                ui.painter().rect_stroke(
                    seg,
                    CornerRadius::same(5),
                    Stroke::new(0.5, Color32::from_black_alpha(30)),
                    egui::StrokeKind::Outside,
                );
            }
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(seg, CornerRadius::same(5), p.hover);
        }
        ui.painter().text(
            seg.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            font.clone(),
            if selected { p.text } else { p.secondary },
        );
        if resp.clicked() && !selected {
            *value = *opt;
            changed = true;
        }
        x += widths[i];
    }
    changed
}

/// A row of the sidebar list: icon, label, selection pill.
pub fn sidebar_row(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    selected: bool,
    indent: f32,
) -> Response {
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
    let pill = rect.shrink2(Vec2::new(0.0, 1.0));
    if selected {
        ui.painter()
            .rect_filled(pill, CornerRadius::same(RADIUS), p.selection);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(pill, CornerRadius::same(RADIUS), p.hover);
    }
    let fg = if selected { Color32::WHITE } else { p.text };
    let icon_color = if selected { Color32::WHITE } else { p.accent };
    let x = rect.left() + 8.0 + indent;
    let icon_rect =
        egui::Rect::from_center_size(egui::pos2(x + 6.0, rect.center().y), Vec2::splat(13.0));
    icons::paint(ui.painter(), icon_rect, icon, icon_color);
    let text_pos = egui::pos2(x + 20.0, rect.center().y);
    let max_w = rect.right() - text_pos.x - 6.0;
    let galley = ui.painter().layout(
        label.to_string(),
        FontId::proportional(13.0),
        fg,
        f32::INFINITY,
    );
    let clip = egui::Rect::from_min_max(
        egui::pos2(text_pos.x, rect.top()),
        egui::pos2(text_pos.x + max_w, rect.bottom()),
    );
    ui.painter().with_clip_rect(clip).galley(
        egui::pos2(text_pos.x, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    resp
}

/// A thin horizontal separator in the palette colour, with no spacing.
pub fn hairline(ui: &mut egui::Ui) {
    let rect = ui.available_rect_before_wrap();
    let y = ui.cursor().top();
    ui.painter().hline(
        rect.left()..=rect.right(),
        y,
        Stroke::new(1.0, pal(ui).separator),
    );
}

/// Status message colours: green for success, red for errors.
pub fn status_label(ui: &mut egui::Ui, text: &str, ok: bool) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        icons::paint(
            ui.painter(),
            rect.shrink(1.0),
            if ok { Icon::Check } else { Icon::Warning },
            if ok { p.green } else { p.red },
        );
        // Long messages of a server take several lines, not a wider window.
        let text = RichText::new(text).color(if ok { p.text } else { p.red });
        ui.add(egui::Label::new(text).wrap());
    });
}

/// A small rounded label with an icon, e.g. "Read-only".
pub fn capsule(ui: &mut egui::Ui, icon: Icon, text: &str) -> Response {
    let p = pal(ui);
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), FontId::proportional(11.5), p.secondary);
    let size = Vec2::new(galley.size().x + 28.0, 20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(10), p.hover);
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        Vec2::splat(10.0),
    );
    icons::paint(ui.painter(), icon_rect, icon, p.secondary);
    ui.painter().galley(
        egui::pos2(rect.left() + 21.0, rect.center().y - galley.size().y / 2.0),
        galley,
        p.secondary,
    );
    resp
}

/// A rounded search field with a magnifier and a clear button.
pub fn search_field(ui: &mut egui::Ui, text: &mut String, hint: &str) -> Response {
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::hover());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let resp = child.put(
        rect,
        egui::TextEdit::singleline(text)
            .hint_text(RichText::new(hint).color(p.tertiary))
            .margin(Margin {
                left: 24,
                right: 22,
                top: 4,
                bottom: 4,
            })
            .align(egui::Align2::LEFT_CENTER),
    );
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        Vec2::splat(11.0),
    );
    icons::paint(ui.painter(), icon_rect, Icon::Search, p.tertiary);
    if !text.is_empty() {
        let clear_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            Vec2::splat(14.0),
        );
        let clear = ui.interact(clear_rect, resp.id.with("clear"), Sense::click());
        ui.painter()
            .circle_filled(clear_rect.center(), 6.5, p.tertiary);
        icons::paint(ui.painter(), clear_rect.shrink(4.0), Icon::Close, p.content);
        if clear.clicked() {
            text.clear();
        }
    }
    resp
}

/// A collapsible group header in the sidebar (schema names).
pub fn group_row(ui: &mut egui::Ui, label: &str, open: bool) -> Response {
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::click());
    let chev = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 10.0, rect.center().y),
        Vec2::splat(9.0),
    );
    icons::paint(
        ui.painter(),
        chev,
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        p.tertiary,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 20.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::new(11.5, semibold()),
        p.secondary,
    );
    resp
}

/// Asks whether to lose unsaved changes: `Some(true)` for yes,
/// `Some(false)` for no, `None` while open.
pub fn discard_window(ctx: &egui::Context, text: &str, yes: &str) -> Option<bool> {
    let mut answer = None;
    let modal = modal(ctx, egui::Id::unique("discard-changes")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.label(title("Discard unsaved changes?", 15.0));
        ui.add_space(4.0);
        ui.label(RichText::new(text).color(secondary(ui)));
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if destructive_button(ui, yes, true).clicked() {
                answer = Some(true);
            }
            if button(ui, "Cancel", true).clicked() {
                answer = Some(false);
            }
        });
    });
    answer.or(modal.should_close().then_some(false))
}

/// Lays out a dialog's button row macOS-style: right-aligned, the
/// default action rightmost. `add` adds buttons from right to left.
pub fn dialog_buttons<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.add_space(12.0);
    // One row high: a bare right-to-left layout would take, and centre the
    // buttons in, all the height left in the sheet.
    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, egui::Layout::right_to_left(egui::Align::Center), add)
        .inner
}

/// The right-aligned end of a toolbar, last in a `horizontal_wrapped` row.
/// `add` adds widgets from right to left. They move to a row of their own
/// when the pane is too narrow, rather than being drawn over the others.
pub fn toolbar_end<R>(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    // How wide the widgets are is known from the last frame.
    let id = egui::Id::unique(("toolbar-end", id));
    let last: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    if ui.available_size_before_wrap().x < last {
        ui.end_row();
    }
    let size = egui::vec2(
        ui.available_size_before_wrap().x,
        ui.spacing().interact_size.y,
    );
    let r = ui.allocate_ui_with_layout(
        size,
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            let r = add(ui);
            (r, ui.min_rect().width())
        },
    );
    let (inner, width) = r.inner;
    if width != last {
        ui.data_mut(|d| d.insert_temp(id, width));
        ui.ctx().request_repaint();
    }
    inner
}

/// A rounded, bordered container, like a grouped table in macOS settings.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.content)
        .stroke(Stroke::new(1.0, p.separator))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Read-only, selectable monospaced text in a field-coloured box.
pub fn code_block(ui: &mut egui::Ui, text: &str, max_height: f32) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.field)
        .stroke(Stroke::new(1.0, p.separator))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let mut t = text.to_string();
                    ui.add(
                        egui::TextEdit::multiline(&mut t)
                            .code_editor()
                            .frame(egui::Frame::NONE)
                            .desired_width(f32::INFINITY)
                            .desired_rows(1),
                    );
                });
        });
}

/// A two-line clickable list entry (title over a secondary line).
pub fn list_entry(ui: &mut egui::Ui, title: &str, subtitle: &str, mono: bool) -> Response {
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 40.0), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), p.hover);
    }
    let clip = rect.shrink2(Vec2::new(8.0, 0.0));
    let painter = ui.painter().with_clip_rect(clip);
    painter.text(
        egui::pos2(clip.left(), rect.top() + 12.0),
        egui::Align2::LEFT_CENTER,
        title,
        if mono {
            FontId::monospace(12.0)
        } else {
            FontId::new(13.0, semibold())
        },
        p.text,
    );
    painter.text(
        egui::pos2(clip.left(), rect.top() + 29.0),
        egui::Align2::LEFT_CENTER,
        subtitle,
        FontId::proportional(11.0),
        p.tertiary,
    );
    resp
}

/// The app logo (the fox with a table), drawn `size` points wide.
pub fn app_icon(ui: &mut egui::Ui, size: f32) {
    let tex = logo_texture(ui.ctx());
    ui.add(egui::Image::new((tex.id(), Vec2::splat(size))));
}

fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::unique("tablerustin-logo");
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return t;
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon/icon-512.png"))
        .expect("the bundled logo is a valid PNG");
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    let tex = ctx.load_texture("tablerustin-logo", image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

/// The engine's icon: its logo on a rounded square in its colour, like an
/// app icon. The tiles are SVGs in `assets/engines/`, rasterised at the
/// size they are drawn.
pub fn engine_badge(ui: &egui::Ui, rect: egui::Rect, engine: Engine) {
    let (name, svg): (&str, &'static [u8]) = match engine {
        Engine::Postgres => (
            "postgres",
            include_bytes!("../../assets/engines/postgres.svg"),
        ),
        Engine::Redshift => (
            "redshift",
            include_bytes!("../../assets/engines/redshift.svg"),
        ),
        Engine::CockroachDb => (
            "cockroachdb",
            include_bytes!("../../assets/engines/cockroachdb.svg"),
        ),
        Engine::Greenplum => (
            "greenplum",
            include_bytes!("../../assets/engines/greenplum.svg"),
        ),
        Engine::MySql => ("mysql", include_bytes!("../../assets/engines/mysql.svg")),
        Engine::MariaDb => (
            "mariadb",
            include_bytes!("../../assets/engines/mariadb.svg"),
        ),
        Engine::SingleStore => (
            "singlestore",
            include_bytes!("../../assets/engines/singlestore.svg"),
        ),
        Engine::Sqlite => ("sqlite", include_bytes!("../../assets/engines/sqlite.svg")),
        Engine::LibSql => ("libsql", include_bytes!("../../assets/engines/libsql.svg")),
        Engine::Snowflake => (
            "snowflake",
            include_bytes!("../../assets/engines/snowflake.svg"),
        ),
        Engine::CloudflareD1 => (
            "cloudflare-d1",
            include_bytes!("../../assets/engines/cloudflare-d1.svg"),
        ),
        Engine::DuckDb => ("duckdb", include_bytes!("../../assets/engines/duckdb.svg")),
        Engine::SqlServer => (
            "sqlserver",
            include_bytes!("../../assets/engines/sqlserver.svg"),
        ),
        Engine::ClickHouse => (
            "clickhouse",
            include_bytes!("../../assets/engines/clickhouse.svg"),
        ),
        Engine::Redis => ("redis", include_bytes!("../../assets/engines/redis.svg")),
        Engine::MongoDb => (
            "mongodb",
            include_bytes!("../../assets/engines/mongodb.svg"),
        ),
    };
    egui::Image::from_bytes(format!("bytes://engine/{name}.svg"), svg).paint_at(ui, rect);
}

/// One tile of the engine picker: badge over name, as in Finder's icon
/// view. Selection draws a tinted rounded square behind it.
pub fn engine_tile(ui: &mut egui::Ui, engine: Engine, selected: bool) -> Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(100.0, 92.0), Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(10), p.accent.gamma_multiply(0.16));
        painter.rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.5, p.accent),
            egui::StrokeKind::Inside,
        );
    } else if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(10), p.hover);
    }
    let badge = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, rect.top() + 32.0),
        Vec2::splat(44.0),
    );
    engine_badge(ui, badge, engine);
    painter.text(
        egui::pos2(rect.center().x, badge.bottom() + 16.0),
        egui::Align2::CENTER_CENTER,
        engine.label(),
        FontId::new(12.5, semibold()),
        p.text,
    );
    resp.on_hover_text(engine.blurb())
}

/// The header of a group in the connection list: a disclosure chevron,
/// a folder, the name and how many connections it holds.
pub fn group_header(ui: &mut egui::Ui, name: &str, count: usize, open: bool) -> Response {
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(6), p.hover);
    }
    let chevron = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        Vec2::splat(10.0),
    );
    let icon = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    icons::paint(painter, chevron, icon, p.secondary);
    let folder = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 34.0, rect.center().y),
        Vec2::splat(16.0),
    );
    icons::paint(painter, folder, Icon::Folder, p.accent);
    let galley = painter.layout_no_wrap(name.to_string(), FontId::new(13.0, semibold()), p.text);
    let text_pos = egui::pos2(rect.left() + 50.0, rect.center().y - galley.size().y / 2.0);
    let name_width = galley.size().x;
    painter.galley(text_pos, galley, p.text);
    painter.text(
        egui::pos2(text_pos.x + name_width + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        count.to_string(),
        FontId::proportional(12.0),
        p.tertiary,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub struct ConnectionRow {
    pub response: Response,
    /// The "…" button, shown on hover or when selected.
    pub more: Option<Response>,
}

/// A row of the welcome screen's connection list.
pub fn connection_row(
    ui: &mut egui::Ui,
    cfg: &tablerustin::config::ConnectionConfig,
    selected: bool,
) -> ConnectionRow {
    use tablerustin::config::SafeMode;
    let p = pal(ui);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 52.0), Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter().clone();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(8), p.selection);
    } else if hovered {
        painter.rect_filled(rect, CornerRadius::same(8), p.hover);
    }
    let (fg, fg2) = if selected {
        (Color32::WHITE, Color32::from_white_alpha(200))
    } else {
        (p.text, p.secondary)
    };
    let badge = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        Vec2::splat(32.0),
    );
    engine_badge(ui, badge, cfg.engine());
    if selected {
        painter.rect_stroke(
            badge,
            CornerRadius::same(8),
            Stroke::new(1.0, Color32::from_white_alpha(120)),
            egui::StrokeKind::Inside,
        );
    }
    // Right side: tag, safe mode, "…".
    let mut right = rect.right() - 10.0;
    let show_more = hovered || selected;
    let more_rect = egui::Rect::from_center_size(
        egui::pos2(right - 12.0, rect.center().y),
        Vec2::new(24.0, 22.0),
    );
    let more = show_more.then(|| {
        let r = ui.interact(more_rect, response.id.with("more"), Sense::click());
        if r.hovered() {
            painter.rect_filled(
                more_rect,
                CornerRadius::same(RADIUS),
                if selected {
                    Color32::from_white_alpha(40)
                } else {
                    p.hover
                },
            );
        }
        icons::paint(
            &painter,
            more_rect.shrink2(Vec2::new(6.0, 5.0)),
            Icon::Ellipsis,
            fg2,
        );
        r.on_hover_text("More")
    });
    right -= 34.0;
    let tag_galley =
        painter.layout_no_wrap(cfg.tag.label().to_string(), FontId::proportional(11.5), fg2);
    let tag_x = right - tag_galley.size().x;
    painter.galley(
        egui::pos2(tag_x, rect.center().y - tag_galley.size().y / 2.0),
        tag_galley,
        fg2,
    );
    if !selected {
        painter.circle_filled(
            egui::pos2(tag_x - 8.0, rect.center().y),
            3.5,
            tag_color(cfg.tag),
        );
    }
    right = tag_x - 18.0;
    if cfg.safe_mode != SafeMode::Off {
        let lock = egui::Rect::from_center_size(
            egui::pos2(right - 6.0, rect.center().y),
            Vec2::splat(12.0),
        );
        icons::paint(&painter, lock, Icon::Lock, fg2);
        right -= 20.0;
    }
    // Name and summary.
    let text_left = badge.right() + 12.0;
    let clip = egui::Rect::from_min_max(
        egui::pos2(text_left, rect.top()),
        egui::pos2(right.max(text_left + 40.0), rect.bottom()),
    );
    let tp = painter.with_clip_rect(clip);
    tp.text(
        egui::pos2(text_left, rect.center().y - 8.0),
        egui::Align2::LEFT_CENTER,
        cfg.display_name(),
        FontId::new(13.5, semibold()),
        fg,
    );
    tp.text(
        egui::pos2(text_left, rect.center().y + 9.0),
        egui::Align2::LEFT_CENTER,
        format!("{}  ·  {}", cfg.engine().label(), cfg.summary()),
        FontId::proportional(12.0),
        fg2,
    );
    ConnectionRow { response, more }
}

/// A row of coloured dots for picking a tag, like Finder's tag picker.
pub fn tag_picker(ui: &mut egui::Ui, value: &mut Tag, tags: &[Tag]) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for t in tags {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
            let c = rect.center();
            if *value == *t {
                ui.painter()
                    .circle_stroke(c, 9.0, Stroke::new(1.5, p.secondary));
            } else if resp.hovered() {
                ui.painter().circle_filled(c, 9.0, p.hover);
            }
            ui.painter().circle_filled(c, 6.5, tag_color(*t));
            if resp.on_hover_text(t.label()).clicked() {
                *value = *t;
            }
        }
    });
}

/// A modal sheet with macOS-like padding, corners and shadow.
pub fn modal(ctx: &egui::Context, id: egui::Id) -> egui::Modal {
    egui::Modal::new(id).frame(
        egui::Frame::window(&ctx.global_style())
            .inner_margin(Margin::same(20))
            .corner_radius(CornerRadius::same(12)),
    )
}

#[cfg(test)]
mod toolbar_tests {
    use super::*;

    /// Where a 200 point wide start and a 100 point wide end of a toolbar
    /// land in a window `width` points wide.
    fn rects(width: f32) -> (egui::Rect, egui::Rect) {
        let ctx = egui::Context::default();
        let mut found = (egui::Rect::NOTHING, egui::Rect::NOTHING);
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 300.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let size = egui::vec2(200.0, 22.0);
                    found.0 = ui.allocate_exact_size(size, Sense::hover()).0;
                    toolbar_end(ui, "test", |ui| {
                        let size = egui::vec2(100.0, 22.0);
                        found.1 = ui.allocate_exact_size(size, Sense::hover()).0;
                    });
                });
            });
            out.textures_delta.clear();
        }
        found
    }

    #[test]
    fn the_end_of_a_toolbar_never_covers_its_start() {
        let (a, b) = rects(500.0);
        assert!(b.top() < a.bottom(), "one row when there is room");
        assert!(b.left() > a.right());
        for width in [300.0, 250.0, 210.0] {
            let (a, b) = rects(width);
            assert!(b.top() >= a.bottom(), "{width}: {a} and {b}");
            assert!(b.right() <= width);
        }
    }
}
