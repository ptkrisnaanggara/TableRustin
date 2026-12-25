//! The sheet that takes over connections from DBeaver and TablePlus.

use std::path::Path;

use eframe::egui::{self, RichText};
use tablerustin::config::{ConnectionConfig, ConnectionStore};
use tablerustin::import_conn::{self, Found};

use super::{err_text, pick, theme};

#[derive(Default)]
pub struct ImportSheet {
    /// Files found on this computer.
    files: Vec<String>,
    path: String,
    found: Option<Result<Found, String>>,
    /// One per connection found: whether to import it, and whether it is
    /// already in the list.
    rows: Vec<(bool, bool)>,
}

pub enum Outcome {
    Stay,
    Close,
    Import(Vec<ConnectionConfig>),
}

impl ImportSheet {
    pub fn new(store: &ConnectionStore) -> Self {
        let files: Vec<String> = import_conn::known_files()
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        let mut sheet = Self {
            files,
            ..Default::default()
        };
        if let Some(first) = sheet.files.first().cloned() {
            sheet.path = first;
            sheet.read(store);
        }
        sheet
    }

    fn read(&mut self, store: &ConnectionStore) {
        self.rows.clear();
        self.found = None;
        let path = self.path.trim();
        if path.is_empty() {
            return;
        }
        let found = import_conn::read(Path::new(path)).map_err(err_text);
        if let Ok(f) = &found {
            for (i, c) in f.connections.iter().enumerate() {
                let known = store
                    .connections
                    .iter()
                    .chain(&f.connections[..i])
                    .any(|o| import_conn::same_target(o, c));
                self.rows.push((!known, known));
            }
        }
        self.found = Some(found);
    }

    pub fn ui(&mut self, ctx: &egui::Context, store: &ConnectionStore) -> Outcome {
        let mut out = Outcome::Stay;
        let modal = theme::modal(ctx, egui::Id::unique("import-connections")).show(ctx, |ui| {
            let p = theme::pal(ui);
            ui.set_width(560.0);
            ui.label(theme::title("Import Connections", 15.0));
            ui.add_space(2.0);
            ui.label(
                RichText::new(
                    "From DBeaver (data-sources.json) or TablePlus (Connections.plist). \
                     The file is only read, never changed.",
                )
                .color(p.secondary),
            );
            ui.add_space(10.0);
            let mut again = false;
            if self.files.len() > 1 {
                egui::ComboBox::from_id_salt("import-files")
                    .width(540.0)
                    .selected_text(&self.path)
                    .show_ui(ui, |ui| {
                        for f in &self.files {
                            again |= ui.selectable_value(&mut self.path, f.clone(), f).clicked();
                        }
                    });
                ui.add_space(4.0);
            }
            again |= pick::path_field(
                ui,
                "import-file",
                &mut self.path,
                "Choose the file",
                560.0,
                pick::Mode::Open(vec![
                    ("Connections", vec!["json", "plist"]),
                    ("All files", vec!["*"]),
                ]),
            );
            if again {
                self.read(store);
            }
            ui.add_space(10.0);
            match &self.found {
                None => {}
                Some(Err(e)) => theme::status_label(ui, e, false),
                Some(Ok(f)) => {
                    ui.label(
                        RichText::new(format!(
                            "{} from {}",
                            match f.connections.len() {
                                1 => "1 connection".to_string(),
                                n => format!("{n} connections"),
                            },
                            f.app
                        ))
                        .color(p.secondary),
                    );
                    ui.add_space(4.0);
                    theme::card(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(260.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (c, (on, known)) in f.connections.iter().zip(&mut self.rows) {
                                    row(ui, c, on, *known);
                                }
                                for (name, why) in &f.skipped {
                                    ui.label(
                                        RichText::new(format!("{name}: {why}"))
                                            .size(12.0)
                                            .color(p.secondary),
                                    );
                                }
                            });
                    });
                    for n in &f.notes {
                        ui.add_space(4.0);
                        ui.label(RichText::new(n).size(12.0).color(p.secondary));
                    }
                    if f.connections.iter().any(|c| !c.password.is_empty()) {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Passwords in the file come along and are stored encrypted, \
                                 like those you type here.",
                            )
                            .size(12.0)
                            .color(p.secondary),
                        );
                    }
                }
            }
            let n = self.rows.iter().filter(|r| r.0).count();
            theme::dialog_buttons(ui, |ui| {
                let label = if n > 0 {
                    format!("Import {n}")
                } else {
                    "Import".into()
                };
                if theme::primary_button(ui, &label, n > 0).clicked() {
                    if let Some(Ok(f)) = &self.found {
                        let chosen = f.connections.iter().zip(&self.rows);
                        out = Outcome::Import(
                            chosen
                                .filter(|(_, r)| r.0)
                                .map(|(c, _)| c.clone())
                                .collect(),
                        );
                    }
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if modal.should_close() && matches!(out, Outcome::Stay) {
            out = Outcome::Close;
        }
        out
    }
}

fn row(ui: &mut egui::Ui, c: &ConnectionConfig, on: &mut bool, known: bool) {
    let p = theme::pal(ui);
    ui.horizontal(|ui| {
        ui.checkbox(on, "");
        let (r, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
        theme::engine_badge(ui, r, c.engine());
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(c.display_name());
            let mut detail = c.summary();
            if !c.group.is_empty() {
                detail = format!("{detail}  ·  {}", c.group);
            }
            if known {
                detail += "  ·  already in your list";
            }
            ui.add(
                egui::Label::new(RichText::new(detail).size(11.5).color(p.secondary)).truncate(),
            );
        });
    });
    ui.add_space(2.0);
}
