//! The welcome screen: saved connections and the connection form.

use eframe::egui::{self, RichText};
use tablerustin::config::{ConnectionConfig, ConnectionStore, DbKind, SafeMode, Tag};

use super::icons::{self, Icon};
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Connections,
    Backups,
}

pub struct Welcome {
    pub store: ConnectionStore,
    pub page: Page,
    pub backups: super::backups::BackupsPage,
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
            page: Page::Connections,
            backups: super::backups::BackupsPage::new(),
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

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        worker: &super::Worker,
        scheduling_here: bool,
    ) -> Option<Action> {
        let mut action = None;
        let p = theme::pal(ui);

        egui::Panel::left("welcome-side")
            .exact_size(260.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.sidebar)
                    .inner_margin(egui::Margin::symmetric(20, 24)),
            )
            .show(ui, |ui| self.side_ui(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.content)
                    .inner_margin(egui::Margin::symmetric(20, 18)),
            )
            .show(ui, |ui| match self.page {
                Page::Connections => action = self.list_ui(ui),
                Page::Backups => self.backups.ui(ui, worker, &self.store, scheduling_here),
            });

        if let Some(a) = self.form_ui(ui.ctx()) {
            action = Some(a);
        }
        self.confirm_delete_ui(ui.ctx());
        action
    }

    fn side_ui(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            theme::app_icon(ui, 104.0);
            ui.add_space(14.0);
            ui.label(theme::title("TableRustin", 21.0));
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                    .size(12.0)
                    .color(p.secondary),
            );
        });
        ui.add_space(28.0);
        if theme::sidebar_row(
            ui,
            Icon::Database,
            "Connections",
            self.page == Page::Connections,
            0.0,
        )
        .clicked()
        {
            self.page = Page::Connections;
        }
        let n = self.backups.jobs().len();
        let label = if n == 0 {
            "Backups".to_string()
        } else {
            format!("Backups ({n})")
        };
        if theme::sidebar_row(ui, Icon::Download, &label, self.page == Page::Backups, 0.0).clicked()
        {
            self.page = Page::Backups;
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            let mut pref = ui.ctx().options(|o| o.theme_preference);
            if theme::segmented(
                ui,
                &mut pref,
                &[
                    (egui::ThemePreference::System, "Auto"),
                    (egui::ThemePreference::Light, "Light"),
                    (egui::ThemePreference::Dark, "Dark"),
                ],
            ) {
                ui.ctx().set_theme(pref);
            }
            ui.add_space(16.0);
            let w = ui.available_width();
            if ui
                .add_sized([w, 28.0], egui::Button::new("Open SQLite File…"))
                .clicked()
            {
                self.page = Page::Connections;
                self.form = Some(ConnectionForm::new(
                    ConnectionConfig::new(DbKind::Sqlite),
                    true,
                ));
            }
            ui.add_space(2.0);
            if ui
                .add_sized([w, 28.0], egui::Button::new("Create Connection…"))
                .clicked()
            {
                self.page = Page::Connections;
                self.form = Some(ConnectionForm::new(
                    ConnectionConfig::new(DbKind::Postgres),
                    true,
                ));
            }
        });
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let p = theme::pal(ui);
        let mut action = None;
        let busy = self.connecting.is_some();

        // Footer first, so the list takes the space that is left.
        egui::Panel::bottom("welcome-footer")
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 0,
                right: 0,
                top: 10,
                bottom: 0,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(name) = &self.connecting {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!("Connecting to {name}…")).color(p.secondary),
                        );
                    } else {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Saved in {}", self.store.path().display()))
                                    .size(11.0)
                                    .color(p.tertiary),
                            )
                            .truncate(),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let selected = self
                            .selected
                            .as_deref()
                            .and_then(|id| self.store.get(id))
                            .cloned();
                        if theme::primary_button(ui, "Connect", selected.is_some() && !busy)
                            .on_hover_text("Enter")
                            .clicked()
                        {
                            if let Some(cfg) = selected {
                                action = Some(Action::Connect(cfg));
                            }
                        }
                    });
                });
            });

        ui.horizontal(|ui| {
            ui.label(theme::title("Connections", 15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.allocate_ui(egui::vec2(240.0, 24.0), |ui| {
                    theme::search_field(ui, &mut self.search, "Search");
                });
            });
        });
        ui.add_space(10.0);
        if let Some(err) = &self.error {
            theme::status_label(ui, err, false);
            ui.add_space(6.0);
        }

        if self.store.connections.is_empty() {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                icons::paint(ui.painter(), r, Icon::Database, p.tertiary);
                ui.add_space(10.0);
                ui.label(theme::title("No Connections", 15.0).color(p.secondary));
                ui.add_space(2.0);
                ui.label(
                    RichText::new("Create one for PostgreSQL, MySQL, MariaDB or SQLite.")
                        .color(p.tertiary),
                );
            });
            return action;
        }

        // Enter connects the selected row; arrows move the selection.
        let visible: Vec<ConnectionConfig> = {
            let needle = self.search.to_lowercase();
            self.store
                .connections
                .iter()
                .filter(|cfg| {
                    let hay = format!(
                        "{} {} {}",
                        cfg.display_name(),
                        cfg.summary(),
                        cfg.kind.label()
                    )
                    .to_lowercase();
                    needle.is_empty() || hay.contains(&needle)
                })
                .cloned()
                .collect()
        };
        let modal_open = self.form.is_some() || self.confirm_delete.is_some();
        if !modal_open && ui.memory(|m| m.focused().is_none()) && !visible.is_empty() {
            let pos = self
                .selected
                .as_deref()
                .and_then(|id| visible.iter().position(|c| c.id == id));
            let (down, up, enter) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::Enter),
                )
            });
            if down {
                let n = pos.map_or(0, |p| (p + 1).min(visible.len() - 1));
                self.selected = Some(visible[n].id.clone());
            }
            if up {
                let n = pos.map_or(0, |p| p.saturating_sub(1));
                self.selected = Some(visible[n].id.clone());
            }
            if enter && !busy {
                if let Some(p) = pos {
                    action = Some(Action::Connect(visible[p].clone()));
                }
            }
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if visible.is_empty() {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("No results").color(p.tertiary));
                    });
                }
                let mut edit = None;
                let mut duplicate = None;
                for cfg in &visible {
                    let selected = self.selected.as_deref() == Some(cfg.id.as_str());
                    let row = theme::connection_row(ui, cfg, selected);
                    if row.response.clicked() || row.response.secondary_clicked() {
                        self.selected = Some(cfg.id.clone());
                    }
                    if row.response.double_clicked() && !busy {
                        action = Some(Action::Connect(cfg.clone()));
                    }
                    let mut menu = |ui: &mut egui::Ui| {
                        if ui.button("Connect").clicked() {
                            action = Some(Action::Connect(cfg.clone()));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Edit…").clicked() {
                            edit = Some(cfg.clone());
                            ui.close();
                        }
                        if ui.button("Duplicate").clicked() {
                            duplicate = Some(cfg.clone());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button(RichText::new("Delete…").color(p.red)).clicked() {
                            self.confirm_delete = Some(cfg.id.clone());
                            ui.close();
                        }
                    };
                    if let Some(more) = &row.more {
                        egui::Popup::menu(more).show(&mut menu);
                    }
                    row.response.context_menu(menu);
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
        action
    }

    fn form_ui(&mut self, ctx: &egui::Context) -> Option<Action> {
        let form = self.form.as_mut()?;
        let mut action = None;
        let mut close = false;
        let mut save = false;
        let mut connect = false;

        let title = if form.is_new {
            "New Connection"
        } else {
            "Edit Connection"
        };
        let modal = theme::modal(ctx, egui::Id::unique("connection-form")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(theme::title(title, 15.0));
            ui.add_space(14.0);
            egui::Grid::new("form-grid")
                .num_columns(2)
                .min_col_width(96.0)
                .spacing([12.0, 9.0])
                .show(ui, |ui| {
                    form_label(ui, "Name");
                    let placeholder = form.cfg.display_name();
                    ui.add(
                        egui::TextEdit::singleline(&mut form.cfg.name)
                            .hint_text(placeholder)
                            .desired_width(280.0),
                    );
                    ui.end_row();

                    form_label(ui, "Type");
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

                    form_label(ui, "Tag");
                    ui.horizontal(|ui| {
                        theme::tag_picker(ui, &mut form.cfg.tag, &Tag::ALL);
                        ui.add_space(6.0);
                        ui.label(RichText::new(form.cfg.tag.label()).color(theme::secondary(ui)));
                    });
                    ui.end_row();

                    if form.cfg.kind.is_file_based() {
                        form_label(ui, "File");
                        super::pick::path_field(
                            ui,
                            "sqlite-file",
                            &mut form.cfg.database,
                            "/path/to/database.sqlite  or  :memory:",
                            300.0,
                            super::pick::Mode::Open(vec![
                                ("SQLite", vec!["sqlite", "sqlite3", "db", "db3"]),
                                ("All files", vec!["*"]),
                            ]),
                        );
                        ui.end_row();
                    } else {
                        form_label(ui, "Host");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut form.cfg.host).desired_width(180.0),
                            );
                            ui.label(RichText::new("Port").color(theme::secondary(ui)));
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

                        form_label(ui, "User");
                        ui.add(egui::TextEdit::singleline(&mut form.cfg.user).desired_width(280.0));
                        ui.end_row();

                        form_label(ui, "Password");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.password)
                                .password(true)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Database");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.database)
                                .hint_text("optional")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    }

                    form_label(ui, "Safe mode");
                    let opts: Vec<(SafeMode, &str)> =
                        SafeMode::ALL.iter().map(|m| (*m, m.label())).collect();
                    theme::segmented(ui, &mut form.cfg.safe_mode, &opts);
                    ui.end_row();

                    if !form.cfg.kind.is_file_based() {
                        ssh_rows(ui, &mut form.cfg.ssh);
                    }
                });

            ui.add_space(10.0);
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
                .size(11.5)
                .color(theme::pal(ui).tertiary),
            );
            if !form.cfg.kind.is_file_based() {
                ui.label(
                    RichText::new("Passwords are stored encrypted.")
                        .size(11.5)
                        .color(theme::pal(ui).tertiary),
                );
            }

            ui.add_space(6.0);
            if form.testing {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Testing…").color(theme::secondary(ui)));
                });
            } else if let Some(r) = &form.test_result {
                match r {
                    Ok(v) => theme::status_label(ui, &format!("Connected: {v}"), true),
                    Err(e) => theme::status_label(ui, e, false),
                };
            }
            let invalid = form.cfg.validate().err();
            if let Some(why) = &invalid {
                ui.label(RichText::new(why).size(11.5).color(theme::pal(ui).orange));
            }

            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Connect", invalid.is_none()).clicked() {
                    save = true;
                    connect = true;
                }
                if theme::button(ui, "Save", invalid.is_none()).clicked() {
                    save = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if theme::button(ui, "Test", invalid.is_none() && !form.testing).clicked() {
                        form.testing = true;
                        form.test_result = None;
                        action = Some(Action::Test(form.cfg.clone()));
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
        let modal = theme::modal(ctx, egui::Id::unique("confirm-delete")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(theme::title(format!("Delete “{name}”?"), 15.0));
            ui.add_space(4.0);
            ui.label(
                RichText::new("It is removed from your saved connections. The database itself is not touched.")
                    .color(theme::secondary(ui)),
            );
            theme::dialog_buttons(ui, |ui| {
                if theme::destructive_button(ui, "Delete", true).clicked() {
                    self.store.remove(&id);
                    close = true;
                    self.save_store();
                }
                if theme::button(ui, "Cancel", true).clicked() {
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
    form_label(ui, "SSH");
    ui.checkbox(&mut ssh.enabled, "Connect through an SSH tunnel");
    ui.end_row();
    if !ssh.enabled {
        return;
    }
    form_label(ui, "SSH host");
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut ssh.host).desired_width(200.0));
        ui.label(RichText::new("Port").color(theme::secondary(ui)));
        ui.add(egui::DragValue::new(&mut ssh.port).range(1..=65535));
    });
    ui.end_row();

    form_label(ui, "SSH user");
    ui.add(egui::TextEdit::singleline(&mut ssh.user).desired_width(280.0));
    ui.end_row();

    form_label(ui, "Authentication");
    theme::segmented(
        ui,
        &mut ssh.auth,
        &[
            (SshAuth::Password, "Password"),
            (SshAuth::PrivateKey, "Private Key"),
        ],
    );
    ui.end_row();

    match ssh.auth {
        SshAuth::Password => {
            form_label(ui, "SSH password");
            ui.add(
                egui::TextEdit::singleline(&mut ssh.password)
                    .password(true)
                    .desired_width(280.0),
            );
            ui.end_row();
        }
        SshAuth::PrivateKey => {
            form_label(ui, "Key file");
            super::pick::path_field(
                ui,
                "ssh-key",
                &mut ssh.key_path,
                "~/.ssh/id_ed25519",
                300.0,
                super::pick::Mode::Open(vec![]),
            );
            ui.end_row();
            form_label(ui, "Passphrase");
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

/// A right-aligned label for the left column of a form, as in macOS.
fn form_label(ui: &mut egui::Ui, text: &str) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.label(RichText::new(format!("{text}:")).color(theme::secondary(ui)));
    });
}
