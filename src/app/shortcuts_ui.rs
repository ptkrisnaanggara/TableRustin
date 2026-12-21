//! The Keyboard Shortcuts window: every command with its keys, a search
//! field, and a way to change, add, remove or reset keys.

use eframe::egui::{self, Event, Key, RichText};

use super::keymap::{self, Action, Chord, Group};
use super::theme;

#[derive(Default)]
pub struct Shortcuts {
    pub open: bool,
    search: String,
    /// The command waiting for a key, and whether the key is added to its
    /// keys instead of replacing them.
    recording: Option<(Action, bool)>,
    error: Option<String>,
    focus_search: bool,
}

impl Shortcuts {
    pub fn show(&mut self) {
        self.open = true;
        self.recording = None;
        self.error = None;
        self.focus_search = true;
    }

    /// Takes the key press being recorded before anything else sees it.
    /// Call before the rest of the window is drawn.
    pub fn capture(&mut self, ctx: &egui::Context) {
        let Some((action, append)) = self.recording else {
            return;
        };
        let mut got: Option<Option<Chord>> = None;
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                if got.is_some() {
                    return true;
                }
                match e {
                    Event::Key { key, .. } if is_modifier(*key) => true,
                    Event::Key {
                        key,
                        physical_key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        if *key == Key::Escape && modifiers.is_none() {
                            got = Some(None);
                        } else {
                            // Letters follow the printed key; for symbols
                            // and with Alt the key position is steadier.
                            let k = if key.name().len() == 1 {
                                *key
                            } else {
                                physical_key.unwrap_or(*key)
                            };
                            let mut mods = *modifiers;
                            if !cfg!(target_os = "macos") && mods.ctrl {
                                mods.ctrl = false;
                                mods.command = true;
                            }
                            if cfg!(target_os = "macos") && mods.mac_cmd {
                                mods.mac_cmd = false;
                                mods.command = true;
                            }
                            got = Some(Some(Chord { mods, key: k }));
                        }
                        false
                    }
                    // Copy, cut and paste arrive as their own events.
                    Event::Copy | Event::Cut | Event::Paste(_) => {
                        self.error = Some(
                            "Copy, cut and paste keep their usual keys. Choose another key.".into(),
                        );
                        false
                    }
                    _ => true,
                }
            });
        });
        match got {
            None => {}
            Some(None) => self.recording = None,
            Some(Some(chord)) => {
                let mut km = keymap::write();
                let mut chords = if append {
                    km.chords(action)
                } else {
                    Vec::new()
                };
                if !chords.contains(&chord) {
                    chords.push(chord);
                }
                km.set(action, chords);
                self.error = km.save().err().map(|e| format!("Could not save: {e}"));
                self.recording = None;
            }
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        self.capture(ctx);
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique("keyboard-shortcuts")).show(ctx, |ui| {
            ui.set_width(660.0);
            let p = theme::pal(ui);
            ui.horizontal(|ui| {
                ui.label(theme::title("Keyboard Shortcuts", 17.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = theme::search_field(ui, &mut self.search, "Search commands or keys");
                    if std::mem::take(&mut self.focus_search) {
                        r.request_focus();
                    }
                });
            });
            ui.label(
                RichText::new(
                    "Click a key to change it. The Table data keys work in table tabs and the SQL editor keys in query tabs.",
                )
                .color(p.secondary),
            );
            if let Some(e) = &self.error {
                ui.colored_label(theme::error_color(ui), e);
            }
            ui.add_space(8.0);
            let q = self.search.trim().to_lowercase();
            egui::ScrollArea::vertical()
                .max_height(440.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for group in Group::ALL {
                        self.group(ui, group, &q);
                    }
                });
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Done", true).clicked() {
                    close = true;
                }
                if theme::button(ui, "Restore All Defaults", true).clicked() {
                    let mut km = keymap::write();
                    km.reset_all();
                    self.error = km.save().err().map(|e| format!("Could not save: {e}"));
                }
            });
        });
        if (close || modal.should_close()) && self.recording.is_none() {
            self.open = false;
        }
    }

    fn group(&mut self, ui: &mut egui::Ui, group: Group, q: &str) {
        let p = theme::pal(ui);
        let rows: Vec<Action> = Action::ALL
            .iter()
            .copied()
            .filter(|a| a.group() == group)
            .filter(|a| {
                q.is_empty()
                    || a.label().to_lowercase().contains(q)
                    || keymap::read()
                        .chords(*a)
                        .iter()
                        .any(|c| c.display().to_lowercase().contains(q))
            })
            .collect();
        let fixed: Vec<_> = keymap::fixed()
            .into_iter()
            .filter(|(g, label, keys)| {
                *g == group
                    && (q.is_empty()
                        || label.to_lowercase().contains(q)
                        || keys.to_lowercase().contains(q))
            })
            .collect();
        if rows.is_empty() && fixed.is_empty() {
            return;
        }
        ui.add_space(6.0);
        theme::section_title(ui, group.label());
        for a in rows {
            self.row(ui, a);
        }
        for (_, label, keys) in fixed {
            ui.horizontal(|ui| {
                ui.set_min_height(26.0);
                name_cell(ui, RichText::new(label).color(p.secondary));
                key_chip(ui, &keys, false, false);
            });
        }
    }

    fn row(&mut self, ui: &mut egui::Ui, a: Action) {
        let (chords, custom) = {
            let km = keymap::read();
            (km.chords(a), km.is_custom(a))
        };
        let mut clash: Vec<Action> = Vec::new();
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            name_cell(ui, RichText::new(a.label()));
            let recording = self.recording.map(|(r, _)| r) == Some(a);
            if recording {
                key_chip(ui, "Press a key… (Esc cancels)", true, false);
            } else if chords.is_empty() {
                if key_chip(ui, "None", false, false).clicked() {
                    self.recording = Some((a, false));
                    self.error = None;
                }
            } else {
                for c in &chords {
                    let others = keymap::read().conflicts(a, *c);
                    let r = key_chip(ui, &c.display(), false, !others.is_empty())
                        .on_hover_text("Click to change");
                    if r.clicked() {
                        self.recording = Some((a, false));
                        self.error = None;
                    }
                    clash.extend(others);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if custom
                    && small(ui, "Reset")
                        .on_hover_text("Use the default keys")
                        .clicked()
                {
                    let mut km = keymap::write();
                    km.reset(a);
                    self.error = km.save().err().map(|e| format!("Could not save: {e}"));
                }
                if !chords.is_empty()
                    && small(ui, "Remove")
                        .on_hover_text("No keys for this command")
                        .clicked()
                {
                    let mut km = keymap::write();
                    km.set(a, Vec::new());
                    self.error = km.save().err().map(|e| format!("Could not save: {e}"));
                }
                if !chords.is_empty() && small(ui, "Add").on_hover_text("Add another key").clicked()
                {
                    self.recording = Some((a, true));
                    self.error = None;
                }
            });
        });
        if !clash.is_empty() {
            clash.dedup();
            let names: Vec<&str> = clash.iter().map(|c| c.label()).collect();
            ui.label(
                RichText::new(format!("Also used by: {}", names.join(", ")))
                    .size(11.5)
                    .color(theme::error_color(ui)),
            );
        }
    }
}

/// The command name, left-aligned in a fixed-width column.
fn name_cell(ui: &mut egui::Ui, text: RichText) {
    ui.allocate_ui_with_layout(
        egui::vec2(290.0, 20.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(290.0);
            ui.add(egui::Label::new(text).truncate());
        },
    );
}

fn small(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let color = theme::pal(ui).secondary;
    ui.add(
        egui::Button::new(RichText::new(text).size(11.5).color(color))
            .frame(false)
            .min_size(egui::vec2(0.0, 20.0)),
    )
}

/// A key cap: rounded box with the keys in it.
fn key_chip(ui: &mut egui::Ui, text: &str, active: bool, clash: bool) -> egui::Response {
    let p = theme::pal(ui);
    let stroke = if clash {
        theme::error_color(ui)
    } else if active {
        p.accent
    } else {
        p.separator
    };
    egui::Frame::new()
        .fill(p.control)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(5.0)
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .size(12.5)
                    .color(if active { p.accent } else { p.text }),
            );
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Shift, Ctrl, Alt and Cmd on their own wait for the rest of the chord.
fn is_modifier(k: Key) -> bool {
    matches!(
        k,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
    )
}
