//! The welcome screen: saved connections and the connection form.

use eframe::egui::{self, RichText};
use tablerustin::config::{ConnectionConfig, ConnectionStore, DbKind, SafeMode, Tag};

use super::theme;

pub enum Action {
    Connect(ConnectionConfig),
    Test(ConnectionConfig),
}

pub struct ConnectionForm {
    pub cfg: ConnectionConfig,
    pub is_new: bool,
    pub testing: bool,
    pub test_result: Option<Result<String, String>>,
    port_text: String,
}

impl ConnectionForm {
    fn new(cfg: ConnectionConfig, is_new: bool) -> Self {
        let port_text = if cfg.port == 0 {
            String::new()
        } else {
            cfg.port.to_string()
        };
        Self {
            cfg,
            is_new,
            testing: false,
            test_result: None,
            port_text,
        }
    }
}

pub struct Welcome {
    pub store: ConnectionStore,
    pub form: Option<ConnectionForm>,
    pub connecting: Option<String>,
    pub error: Option<String>,
    selected: Option<String>,
    confirm_delete: Option<String>,
    search: String,
}

impl Welcome {
    pub fn new(store: ConnectionStore) -> Self {
        Self {
            store,
            form: None,
            connecting: None,
            error: None,
            selected: None,
            confirm_delete: None,
            search: String::new(),
        }
    }

    fn save_store(&mut self) {
        if let Err(e) = self.store.save() {
            self.error = Some(format!(
                "Could not save connections: {}",
                tablerustin::db::error_text(&e)
            ));
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;

        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("TableRustin").size(30.0).strong());
                ui.label(RichText::new("A fast, native database client").weak());
            });
            ui.add_space(16.0);

            // A centred column using the full remaining height. (Inside
            // ui.horizontal the list would only get one row of height.)
            let avail = ui.available_rect_before_wrap();
            let width = avail.width().min(680.0);
            let column = egui::Rect::from_min_size(
                egui::pos2(avail.center().x - width / 2.0, avail.top()),
                egui::vec2(width, avail.height()),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(column), |ui| {
                action = self.list_ui(ui);
            });
        });

        if let Some(a) = self.form_ui(ui.ctx()) {
            action = Some(a);
        }
        self.confirm_delete_ui(ui.ctx());
        action
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        ui.horizontal(|ui| {
            if ui.button("＋ New connection").clicked() {
                self.form = Some(ConnectionForm::new(
                    ConnectionConfig::new(DbKind::Postgres),
                    true,
                ));
            }
            if ui.button("Open SQLite file…").clicked() {
                self.form = Some(ConnectionForm::new(
                    ConnectionConfig::new(DbKind::Sqlite),
                    true,
                ));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::widgets::global_theme_preference_buttons(ui);
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search connections")
                        .desired_width(200.0),
                );
            });
        });

        if let Some(name) = &self.connecting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Connecting to {name}…"));
            });
        }
        if let Some(err) = &self.error {
            ui.colored_label(theme::error_color(ui), err);
        }
        ui.separator();

        if self.store.connections.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No saved connections yet.").weak());
                ui.label(
                    RichText::new(
                        "Create one to get started: PostgreSQL, MySQL/MariaDB or SQLite.",
                    )
                    .weak(),
                );
            });
            return None;
        }

        let needle = self.search.to_lowercase();
        let busy = self.connecting.is_some();
        egui::ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height((ui.available_height() - 30.0).max(80.0))
            .show(ui, |ui| {
                let mut edit = None;
                let mut duplicate = None;
                for cfg in &self.store.connections {
                    let hay = format!(
                        "{} {} {}",
                        cfg.display_name(),
                        cfg.summary(),
                        cfg.kind.label()
                    )
                    .to_lowercase();
                    if !needle.is_empty() && !hay.contains(&needle) {
                        continue;
                    }
                    let selected = self.selected.as_deref() == Some(cfg.id.as_str());
                    let frame = egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .corner_radius(6.0)
                        .fill(if selected {
                            ui.visuals().selection.bg_fill.gamma_multiply(0.5)
                        } else {
                            ui.visuals().faint_bg_color
                        });
                    frame.show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(4.0, 36.0), egui::Sense::hover());
                            ui.painter()
                                .rect_filled(rect, 2.0, theme::tag_color(cfg.tag));
                            // Only the text is clickable: a click area over the whole
                            // card would sit on top of its buttons and take their clicks.
                            let text = ui
                                .vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(cfg.display_name()).strong());
                                        theme::tag_badge(ui, cfg.tag);
                                        if cfg.safe_mode != SafeMode::Off {
                                            ui.label(
                                                RichText::new(format!(
                                                    "🔒 {}",
                                                    cfg.safe_mode.label()
                                                ))
                                                .small()
                                                .weak(),
                                            );
                                        }
                                    });
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {}",
                                            cfg.kind.label(),
                                            cfg.summary()
                                        ))
                                        .small()
                                        .weak(),
                                    );
                                })
                                .response
                                .interact(egui::Sense::click())
                                .on_hover_text("Double-click to connect");
                            if text.clicked() {
                                self.selected = Some(cfg.id.clone());
                            }
                            if text.double_clicked() && !busy {
                                action = Some(Action::Connect(cfg.clone()));
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(!busy, egui::Button::new("Connect"))
                                        .clicked()
                                    {
                                        action = Some(Action::Connect(cfg.clone()));
                                    }
                                    ui.menu_button("⋯", |ui| {
                                        if ui.button("Edit…").clicked() {
                                            edit = Some(cfg.clone());
                                            ui.close();
                                        }
                                        if ui.button("Duplicate").clicked() {
                                            duplicate = Some(cfg.clone());
                                            ui.close();
                                        }
                                        if ui.button("Delete…").clicked() {
                                            self.confirm_delete = Some(cfg.id.clone());
                                            ui.close();
                                        }
                                    });
                                },
                            );
                        });
                    });
                    ui.add_space(4.0);
                }
                if let Some(cfg) = edit {
                    self.form = Some(ConnectionForm::new(cfg, false));
                }
                if let Some(mut cfg) = duplicate {
                    cfg.id = uuid::Uuid::new_v4().to_string();
                    cfg.name = format!("{} copy", cfg.display_name());
                    self.form = Some(ConnectionForm::new(cfg, true));
                }
            });

        ui.add_space(8.0);
        ui.label(
            RichText::new(format!(
                "Connections are saved in {}",
                self.store.path().display()
            ))
            .small()
            .weak(),
        );
        action
    }

    fn form_ui(&mut self, ctx: &egui::Context) -> Option<Action> {
        let form = self.form.as_mut()?;
        let mut action = None;
        let mut close = false;
        let mut save = false;
        let mut connect = false;

        let title = if form.is_new {
            "New connection"
        } else {
            "Edit connection"
        };
        let modal = egui::Modal::new(egui::Id::unique("connection-form")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(title);
            ui.add_space(6.0);
            egui::Grid::new("form-grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Name");
                    let placeholder = form.cfg.display_name();
                    ui.add(
                        egui::TextEdit::singleline(&mut form.cfg.name)
                            .hint_text(placeholder)
                            .desired_width(280.0),
                    );
                    ui.end_row();

                    ui.label("Type");
                    let before = form.cfg.kind;
                    egui::ComboBox::from_id_salt("kind")
                        .selected_text(form.cfg.kind.label())
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for k in DbKind::ALL {
                                ui.selectable_value(&mut form.cfg.kind, k, k.label());
                            }
                        });
                    if before != form.cfg.kind {
                        // Swap in the new engine's defaults, keeping what is shared.
                        let fresh = ConnectionConfig::new(form.cfg.kind);
                        form.cfg.port = fresh.port;
                        form.port_text = if fresh.port == 0 {
                            String::new()
                        } else {
                            fresh.port.to_string()
                        };
                        if form.cfg.user.is_empty()
                            || ConnectionConfig::new(before).user == form.cfg.user
                        {
                            form.cfg.user = fresh.user;
                        }
                        if form.cfg.host.is_empty() && !form.cfg.kind.is_file_based() {
                            form.cfg.host = fresh.host;
                        }
                        form.cfg.database = fresh.database;
                    }
                    ui.end_row();

                    ui.label("Tag");
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("tag")
                            .selected_text(form.cfg.tag.label())
                            .show_ui(ui, |ui| {
                                for t in Tag::ALL {
                                    ui.selectable_value(&mut form.cfg.tag, t, t.label());
                                }
                            });
                        theme::tag_badge(ui, form.cfg.tag);
                    });
                    ui.end_row();

                    if form.cfg.kind.is_file_based() {
                        ui.label("File");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.database)
                                .hint_text("/path/to/database.sqlite  or  :memory:")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    } else {
                        ui.label("Host");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut form.cfg.host).desired_width(200.0),
                            );
                            ui.label("Port");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut form.port_text)
                                        .desired_width(56.0),
                                )
                                .changed()
                            {
                                form.port_text.retain(|c| c.is_ascii_digit());
                                form.cfg.port = form.port_text.parse().unwrap_or(0);
                            }
                        });
                        ui.end_row();

                        ui.label("User");
                        ui.add(egui::TextEdit::singleline(&mut form.cfg.user).desired_width(280.0));
                        ui.end_row();

                        ui.label("Password");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.password)
                                .password(true)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        ui.label("Database");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.database)
                                .hint_text("optional")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    }

                    ui.label("Safe mode");
                    egui::ComboBox::from_id_salt("safe")
                        .selected_text(form.cfg.safe_mode.label())
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for m in SafeMode::ALL {
                                ui.selectable_value(&mut form.cfg.safe_mode, m, m.label());
                            }
                        });
                    ui.end_row();

                    if !form.cfg.kind.is_file_based() {
                        ssh_rows(ui, &mut form.cfg.ssh);
                    }
                });

            ui.add_space(4.0);
            ui.label(
                RichText::new(match form.cfg.safe_mode {
                    SafeMode::Off => "Statements run as soon as you run them.",
                    SafeMode::ConfirmWrites => {
                        "You are asked before a query that changes data runs."
                    }
                    SafeMode::ReadOnly => {
                        "Queries that change data are refused, and the grid cannot be edited."
                    }
                })
                .small()
                .weak(),
            );
            if !form.cfg.kind.is_file_based() {
                ui.label(
                    RichText::new(
                        "The password is stored in the connections file, readable only by you.",
                    )
                    .small()
                    .weak(),
                );
            }

            ui.add_space(6.0);
            if form.testing {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Testing…");
                });
            } else if let Some(r) = &form.test_result {
                match r {
                    Ok(v) => ui.colored_label(theme::ok_color(ui), format!("✔ Connected: {v}")),
                    Err(e) => ui.colored_label(theme::error_color(ui), format!("✖ {e}")),
                };
            }
            let invalid = form.cfg.validate().err();
            if let Some(why) = &invalid {
                ui.label(RichText::new(why).small().weak());
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        invalid.is_none() && !form.testing,
                        egui::Button::new("Test"),
                    )
                    .clicked()
                {
                    form.testing = true;
                    form.test_result = None;
                    action = Some(Action::Test(form.cfg.clone()));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            invalid.is_none(),
                            egui::Button::new(RichText::new("Connect").strong()),
                        )
                        .clicked()
                    {
                        save = true;
                        connect = true;
                    }
                    if ui
                        .add_enabled(invalid.is_none(), egui::Button::new("Save"))
                        .clicked()
                    {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        });
        if modal.should_close() {
            close = true;
        }

        if save {
            let cfg = form.cfg.clone();
            self.selected = Some(cfg.id.clone());
            self.store.upsert(cfg.clone());
            self.save_store();
            self.form = None;
            if connect {
                action = Some(Action::Connect(cfg));
            }
        } else if close {
            self.form = None;
        }
        action
    }

    fn confirm_delete_ui(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_delete.clone() else {
            return;
        };
        let name = self
            .store
            .get(&id)
            .map(|c| c.display_name())
            .unwrap_or_default();
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("confirm-delete")).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.heading("Delete connection?");
            ui.label(format!("“{name}” will be removed from your saved connections. The database itself is not touched."));
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() {
                    self.store.remove(&id);
                    close = true;
                    self.save_store();
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.confirm_delete = None;
        }
    }
}

/// The "Over SSH" part of the connection form.
fn ssh_rows(ui: &mut egui::Ui, ssh: &mut tablerustin::ssh::SshConfig) {
    use tablerustin::ssh::SshAuth;
    ui.label("SSH tunnel");
    ui.checkbox(&mut ssh.enabled, "Connect through an SSH server");
    ui.end_row();
    if !ssh.enabled {
        return;
    }
    ui.label("SSH host");
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut ssh.host).desired_width(200.0));
        ui.label("Port");
        ui.add(egui::DragValue::new(&mut ssh.port).range(1..=65535));
    });
    ui.end_row();

    ui.label("SSH user");
    ui.add(egui::TextEdit::singleline(&mut ssh.user).desired_width(280.0));
    ui.end_row();

    ui.label("SSH auth");
    ui.horizontal(|ui| {
        ui.selectable_value(&mut ssh.auth, SshAuth::Password, "Password");
        ui.selectable_value(&mut ssh.auth, SshAuth::PrivateKey, "Private key");
    });
    ui.end_row();

    match ssh.auth {
        SshAuth::Password => {
            ui.label("SSH password");
            ui.add(
                egui::TextEdit::singleline(&mut ssh.password)
                    .password(true)
                    .desired_width(280.0),
            );
            ui.end_row();
        }
        SshAuth::PrivateKey => {
            ui.label("Key file");
            ui.add(
                egui::TextEdit::singleline(&mut ssh.key_path)
                    .hint_text("~/.ssh/id_ed25519")
                    .desired_width(280.0),
            );
            ui.end_row();
            ui.label("Passphrase");
            ui.add(
                egui::TextEdit::singleline(&mut ssh.key_passphrase)
                    .password(true)
                    .hint_text("if the key has one")
                    .desired_width(280.0),
            );
            ui.end_row();
        }
    }
}
