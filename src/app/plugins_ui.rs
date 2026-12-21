//! The plugin registry shared by the whole app, and the Plugins page.

use std::sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use eframe::egui::{self, RichText};
use tablerustin::plugins::{Registry, Target};

use super::icons::Icon;
use super::theme;

static REGISTRY: OnceLock<RwLock<Registry>> = OnceLock::new();

fn cell() -> &'static RwLock<Registry> {
    REGISTRY.get_or_init(|| RwLock::new(Registry::load_default()))
}

pub fn read() -> RwLockReadGuard<'static, Registry> {
    cell().read().unwrap_or_else(|e| e.into_inner())
}

pub fn write() -> RwLockWriteGuard<'static, Registry> {
    cell().write().unwrap_or_else(|e| e.into_inner())
}

/// Opens a folder in the system file manager.
pub fn reveal(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(path).spawn();
}

#[derive(Default)]
pub struct PluginsPage {
    message: Option<Result<String, String>>,
    /// Plugin index whose details are open.
    expanded: Option<String>,
    confirm_remove: Option<usize>,
}

impl PluginsPage {
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.label(theme::title("Plugins", 15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(dir) = super::pick::folder_button(
                    ui,
                    "install-plugin",
                    "Install from Folder…",
                    "Choose a plugin folder",
                ) {
                    let mut reg = write();
                    self.message = Some(
                        reg.install_folder(std::path::Path::new(&dir))
                            .map(|name| format!("Installed {name}."))
                            .map_err(|e| format!("Could not install the plugin: {e:#}")),
                    );
                }
                if ui
                    .button("Open Plugins Folder")
                    .on_hover_text(read().dir.display().to_string())
                    .clicked()
                {
                    reveal(&read().dir);
                }
                if ui
                    .button("Reload")
                    .on_hover_text("Read the plugins folder again")
                    .clicked()
                {
                    write().reload();
                    self.message = Some(Ok("Plugins reloaded.".into()));
                }
            });
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Plugins are small Rhai scripts. They add actions to the grid's right-click \
                 menu, ways to display values, export formats and SQL snippets. They run in a \
                 sandbox with no access to files or the network, and any change they make to \
                 data waits for you in Review Changes.",
            )
            .color(p.secondary),
        );
        ui.add_space(10.0);
        if let Some(m) = &self.message {
            match m {
                Ok(t) => theme::status_label(ui, t, true),
                Err(e) => theme::status_label(ui, e, false),
            }
            ui.add_space(6.0);
        }

        let mut toggle: Option<(usize, bool)> = None;
        let mut remove: Option<usize> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let reg = read();
                for (i, plugin) in reg.plugins.iter().enumerate() {
                    let m = &plugin.manifest;
                    theme::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui
                                .allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                            ui.painter().rect_filled(
                                r,
                                7.0,
                                if plugin.error.is_some() {
                                    p.red.gamma_multiply(0.15)
                                } else {
                                    p.accent.gamma_multiply(0.14)
                                },
                            );
                            super::icons::paint(
                                ui.painter(),
                                r.shrink(7.0),
                                if plugin.error.is_some() {
                                    Icon::Warning
                                } else {
                                    Icon::Puzzle
                                },
                                if plugin.error.is_some() {
                                    p.red
                                } else {
                                    p.accent
                                },
                            );
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    ui.label(theme::title(&m.name, 13.5));
                                    if !m.version.is_empty() {
                                        ui.label(
                                            RichText::new(&m.version).size(11.5).color(p.tertiary),
                                        );
                                    }
                                    if plugin.builtin() {
                                        tag(ui, "Built-in");
                                    }
                                });
                                let by = if m.author.is_empty() {
                                    m.summary()
                                } else {
                                    format!("{} · by {}", m.summary(), m.author)
                                };
                                ui.label(RichText::new(by).size(11.5).color(p.secondary));
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let mut on = plugin.enabled;
                                    if plugin.error.is_none() && switch(ui, &mut on).changed() {
                                        toggle = Some((i, on));
                                    }
                                    if !plugin.builtin() {
                                        if self.confirm_remove == Some(i) {
                                            if ui.button("Remove").clicked() {
                                                remove = Some(i);
                                            }
                                            if ui.button("Cancel").clicked() {
                                                self.confirm_remove = None;
                                            }
                                        } else if ui
                                            .add(egui::Button::new("Remove…").frame(false))
                                            .clicked()
                                        {
                                            self.confirm_remove = Some(i);
                                        }
                                    }
                                },
                            );
                        });
                        if !m.description.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new(&m.description).color(p.text));
                        }
                        if let Some(e) = &plugin.error {
                            ui.add_space(6.0);
                            ui.label(RichText::new(e).color(p.red).size(12.0));
                        }
                        let open = self.expanded.as_deref() == Some(m.id.as_str());
                        ui.add_space(4.0);
                        if ui
                            .add(
                                egui::Label::new(
                                    RichText::new(if open {
                                        "Hide details"
                                    } else {
                                        "Show what it adds"
                                    })
                                    .size(12.0)
                                    .color(p.accent),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.expanded = if open { None } else { Some(m.id.clone()) };
                        }
                        if open {
                            details(ui, plugin);
                        }
                    });
                    ui.add_space(8.0);
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Your plugins live in {}. See PLUGINS.md in the source code to write one.",
                        reg.dir.display()
                    ))
                    .size(11.5)
                    .color(p.tertiary),
                );
            });
        if let Some((i, on)) = toggle {
            if let Err(e) = write().set_enabled(i, on) {
                self.message = Some(Err(format!("Could not save: {e:#}")));
            }
        }
        if let Some(i) = remove {
            self.confirm_remove = None;
            let mut reg = write();
            let name = reg.plugins[i].manifest.name.clone();
            self.message = Some(
                reg.uninstall(i)
                    .map(|_| format!("Removed {name}."))
                    .map_err(|e| format!("Could not remove {name}: {e:#}")),
            );
        }
    }
}

fn details(ui: &mut egui::Ui, plugin: &tablerustin::plugins::Plugin) {
    let p = theme::pal(ui);
    let m = &plugin.manifest;
    ui.add_space(6.0);
    let row = |ui: &mut egui::Ui, kind: &str, items: Vec<String>| {
        if items.is_empty() {
            return;
        }
        ui.horizontal_top(|ui| {
            ui.add_sized(
                [110.0, 16.0],
                egui::Label::new(RichText::new(kind).size(12.0).color(p.secondary)),
            );
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                for item in &items {
                    let (main, extra) = match item.split_once('\u{1f}') {
                        Some((m, e)) => (m, Some(e)),
                        None => (item.as_str(), None),
                    };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(main).size(12.0));
                        if let Some(e) = extra {
                            ui.label(RichText::new(e).size(11.0).color(p.tertiary));
                        }
                    });
                }
            });
        });
        ui.add_space(4.0);
    };
    let target = |t: Target| match t {
        Target::Cell => "cell",
        Target::Row => "row",
        Target::Table => "table",
    };
    row(
        ui,
        "Grid actions",
        m.actions
            .iter()
            .map(|a| format!("{}\u{1f}{}", a.title, target(a.target)))
            .collect(),
    );
    row(
        ui,
        "Display as",
        m.formatters.iter().map(|f| f.title.clone()).collect(),
    );
    row(
        ui,
        "Export formats",
        m.exporters
            .iter()
            .map(|x| format!("{}\u{1f}.{}", x.title, x.extension))
            .collect(),
    );
    row(
        ui,
        "Snippets",
        m.snippets
            .iter()
            .map(|s| format!("{}\u{1f}type {}", s.title, s.trigger))
            .collect(),
    );
    if let Some(d) = &plugin.dir {
        row(ui, "Folder", vec![d.display().to_string()]);
    }
}

fn tag(ui: &mut egui::Ui, text: &str) {
    let p = theme::pal(ui);
    egui::Frame::new()
        .fill(p.hover)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).color(p.secondary));
        });
}

/// A macOS-style on/off switch.
pub fn switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = egui::vec2(34.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let p = theme::pal(ui);
    let off_bg = if ui.visuals().dark_mode {
        egui::Color32::from_gray(70)
    } else {
        egui::Color32::from_gray(210)
    };
    let bg = egui::Color32::from_rgb(
        egui::lerp(off_bg.r() as f32..=p.green.r() as f32, t) as u8,
        egui::lerp(off_bg.g() as f32..=p.green.g() as f32, t) as u8,
        egui::lerp(off_bg.b() as f32..=p.green.b() as f32, t) as u8,
    );
    ui.painter().rect_filled(rect, rect.height() / 2.0, bg);
    let r = rect.height() / 2.0 - 2.0;
    let x = egui::lerp(rect.left() + r + 2.0..=rect.right() - r - 2.0, t);
    ui.painter().circle_filled(
        egui::pos2(x, rect.center().y + 0.5),
        r,
        egui::Color32::from_black_alpha(40),
    );
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), r, egui::Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
