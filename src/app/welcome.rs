//! The welcome screen: saved connections and the connection form.

use eframe::egui::{self, RichText};
use tablerustin::config::{ConnectionConfig, ConnectionStore, Engine, SafeMode, SslMode, Tag};

use super::chrome;
use super::icons::{self, Icon};
use super::import_ui::{ImportSheet, Outcome as Imported};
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
    /// Showing the engine grid instead of the form.
    choosing: bool,
    /// The engine highlighted in the grid.
    picked: Engine,
    /// The grid was opened from the form's "Change…" button, so Cancel
    /// goes back to the form rather than closing.
    back_to_form: bool,
    engine_search: String,
    /// Snowflake: signing in with a key pair rather than a token.
    key_pair: bool,
}

impl ConnectionForm {
    fn new(cfg: ConnectionConfig, is_new: bool) -> Self {
        let port_text = if cfg.port == 0 {
            String::new()
        } else {
            cfg.port.to_string()
        };
        let picked = cfg.engine();
        let key_pair = !cfg.key_file.trim().is_empty();
        Self {
            cfg,
            is_new,
            testing: false,
            test_result: None,
            port_text,
            choosing: false,
            picked,
            back_to_form: false,
            engine_search: String::new(),
            key_pair,
        }
    }

    /// A new connection that starts at the engine grid.
    fn choose_engine() -> Self {
        let mut f = Self::new(ConnectionConfig::for_engine(Engine::Postgres), true);
        f.choosing = true;
        f
    }

    fn set_engine(&mut self, engine: Engine) {
        self.cfg.set_engine(engine);
        self.port_text = if self.cfg.port == 0 {
            String::new()
        } else {
            self.cfg.port.to_string()
        };
        self.test_result = None;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Connections,
    Backups,
    Plugins,
}

pub struct Welcome {
    pub store: ConnectionStore,
    pub page: Page,
    pub backups: super::backups::BackupsPage,
    pub plugins: super::plugins_ui::PluginsPage,
    pub form: Option<ConnectionForm>,
    pub connecting: Option<String>,
    pub error: Option<String>,
    selected: Option<String>,
    confirm_delete: Option<String>,
    search: String,
    group_sheet: Option<GroupSheet>,
    import: Option<ImportSheet>,
    /// Set when the About window should open.
    pub show_about: bool,
    pub show_shortcuts: bool,
}

/// A sheet that names a group.
enum GroupSheet {
    /// Puts one connection into a new group.
    New {
        id: String,
        name: String,
    },
    Rename {
        from: String,
        name: String,
    },
}

impl Welcome {
    pub fn new(store: ConnectionStore) -> Self {
        Self {
            store,
            page: Page::Connections,
            backups: super::backups::BackupsPage::new(),
            plugins: Default::default(),
            form: None,
            connecting: None,
            error: None,
            selected: None,
            confirm_delete: None,
            search: String::new(),
            group_sheet: None,
            import: None,
            show_about: false,
            show_shortcuts: false,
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
        if self.form.is_none() && self.import.is_none() {
            use super::keymap::{pressed, Action as K};
            if ui.input_mut(|i| pressed(i, K::NewConnection)) {
                self.page = Page::Connections;
                self.form = Some(ConnectionForm::choose_engine());
            } else if ui.input_mut(|i| pressed(i, K::OpenSqlFile)) {
                self.page = Page::Connections;
                self.form = Some(ConnectionForm::new(
                    ConnectionConfig::for_engine(Engine::Sqlite),
                    true,
                ));
            }
        }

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
                Page::Plugins => self.plugins.ui(ui),
            });

        if let Some(a) = self.form_ui(ui.ctx()) {
            action = Some(a);
        }
        self.confirm_delete_ui(ui.ctx());
        self.group_sheet_ui(ui.ctx());
        if let Some(sheet) = &mut self.import {
            match sheet.ui(ui.ctx(), &self.store) {
                Imported::Stay => {}
                Imported::Close => self.import = None,
                Imported::Import(connections) => {
                    self.import = None;
                    for c in connections {
                        self.store.upsert(c);
                    }
                    self.save_store();
                }
            }
        }
        action
    }

    fn side_ui(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            let icon = ui
                .scope(|ui| theme::app_icon(ui, 104.0))
                .response
                .interact(egui::Sense::click());
            if icon
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.show_about = true;
            }
            ui.add_space(14.0);
            ui.label(theme::title("TableRustin", 21.0));
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                    .size(12.0)
                    .color(p.secondary),
            );
            ui.add_space(2.0);
            if ui
                .add(
                    egui::Label::new(
                        RichText::new("About TableRustin")
                            .size(12.0)
                            .color(p.accent),
                    )
                    .sense(egui::Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(super::keymap::tip(
                    "Author, license, terms and privacy",
                    super::keymap::Action::About,
                ))
                .clicked()
            {
                self.show_about = true;
            }
            if ui
                .add(
                    egui::Label::new(
                        RichText::new("Keyboard Shortcuts")
                            .size(12.0)
                            .color(p.accent),
                    )
                    .sense(egui::Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(super::keymap::tip(
                    "See and change keys",
                    super::keymap::Action::Keymap,
                ))
                .clicked()
            {
                self.show_shortcuts = true;
            }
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
        let n = super::plugins_ui::read()
            .plugins
            .iter()
            .filter(|p| p.active())
            .count();
        if theme::sidebar_row(
            ui,
            Icon::Puzzle,
            &format!("Plugins ({n})"),
            self.page == Page::Plugins,
            0.0,
        )
        .clicked()
        {
            self.page = Page::Plugins;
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
                .add_sized([w, 28.0], egui::Button::new("Open Database File…"))
                .on_hover_text(super::keymap::tip(
                    "SQLite or DuckDB",
                    super::keymap::Action::OpenSqlFile,
                ))
                .clicked()
            {
                self.page = Page::Connections;
                self.form = Some(ConnectionForm::new(
                    ConnectionConfig::for_engine(Engine::Sqlite),
                    true,
                ));
            }
            ui.add_space(2.0);
            if ui
                .add_sized([w, 28.0], egui::Button::new("Import Connections…"))
                .on_hover_text("From DBeaver or TablePlus")
                .clicked()
            {
                self.page = Page::Connections;
                self.import = Some(ImportSheet::new(&self.store));
            }
            ui.add_space(2.0);
            if ui
                .add_sized([w, 28.0], egui::Button::new("Create Connection…"))
                .on_hover_text(super::keymap::shortcut(
                    super::keymap::Action::NewConnection,
                ))
                .clicked()
            {
                self.page = Page::Connections;
                self.form = Some(ConnectionForm::choose_engine());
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
                    RichText::new("Create one for PostgreSQL, MySQL, SQLite, DuckDB and more.")
                        .color(p.tertiary),
                );
            });
            return action;
        }

        // Groups first, by name, like folders; then the ungrouped. While
        // searching, every group is open.
        let needle = self.search.to_lowercase();
        let searching = !needle.is_empty();
        let matches = |cfg: &ConnectionConfig| {
            let hay = format!(
                "{} {} {} {}",
                cfg.display_name(),
                cfg.summary(),
                cfg.engine().label(),
                cfg.group
            )
            .to_lowercase();
            !searching || hay.contains(&needle)
        };
        let mut sections: Vec<(Option<String>, Vec<ConnectionConfig>)> = Vec::new();
        for group in self.store.groups() {
            let members: Vec<ConnectionConfig> = self
                .store
                .connections
                .iter()
                .filter(|c| c.group == group && matches(c))
                .cloned()
                .collect();
            if !members.is_empty() {
                sections.push((Some(group), members));
            }
        }
        sections.push((
            None,
            self.store
                .connections
                .iter()
                .filter(|c| c.group.is_empty() && matches(c))
                .cloned()
                .collect(),
        ));
        let is_open = |group: &Option<String>| match group {
            Some(g) => searching || !self.store.collapsed.contains(g),
            None => true,
        };
        // Enter connects the selected row; arrows move the selection.
        let visible: Vec<ConnectionConfig> = sections
            .iter()
            .filter(|(g, _)| is_open(g))
            .flat_map(|(_, members)| members.iter().cloned())
            .collect();
        let open: Vec<bool> = sections.iter().map(|(g, _)| is_open(g)).collect();
        let all_groups = self.store.groups();
        let modal_open =
            self.form.is_some() || self.confirm_delete.is_some() || self.group_sheet.is_some();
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
                if sections.iter().all(|(_, m)| m.is_empty()) {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("No results").color(p.tertiary));
                    });
                }
                let mut edit = None;
                let mut duplicate = None;
                let mut new_in_group = None;
                let mut toggle = None;
                let mut move_to: Option<(String, String)> = None;
                for ((group, members), open) in sections.iter().zip(open) {
                    if group.is_none() && !members.is_empty() && sections.len() > 1 {
                        ui.add_space(8.0);
                    }
                    if let Some(name) = group {
                        ui.add_space(4.0);
                        let header = theme::group_header(ui, name, members.len(), open);
                        if header.clicked() && !searching {
                            toggle = Some(name.clone());
                        }
                        header.context_menu(|ui| {
                            if ui.button("New Connection in Group…").clicked() {
                                new_in_group = Some(name.clone());
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("Rename Group…").clicked() {
                                self.group_sheet = Some(GroupSheet::Rename {
                                    from: name.clone(),
                                    name: name.clone(),
                                });
                                ui.close();
                            }
                            if ui
                                .button("Ungroup")
                                .on_hover_text("The connections stay, outside any group.")
                                .clicked()
                            {
                                self.store.ungroup(name);
                                self.save_store();
                                ui.close();
                            }
                        });
                        if !open {
                            continue;
                        }
                    }
                    for cfg in members {
                        let selected = self.selected.as_deref() == Some(cfg.id.as_str());
                        // Rows in a group sit under its header, indented.
                        let row = if group.is_some() {
                            ui.horizontal(|ui| {
                                ui.add_space(18.0);
                                theme::connection_row(ui, cfg, selected)
                            })
                            .inner
                        } else {
                            theme::connection_row(ui, cfg, selected)
                        };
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
                            ui.menu_button("Move to Group", |ui| {
                                for g in &all_groups {
                                    let current = *g == cfg.group;
                                    if ui
                                        .add_enabled(
                                            !current,
                                            egui::Button::new(g.as_str()).selected(current),
                                        )
                                        .clicked()
                                    {
                                        move_to = Some((cfg.id.clone(), g.clone()));
                                        ui.close();
                                    }
                                }
                                if !all_groups.is_empty() {
                                    ui.separator();
                                }
                                if ui.button("New Group…").clicked() {
                                    self.group_sheet = Some(GroupSheet::New {
                                        id: cfg.id.clone(),
                                        name: String::new(),
                                    });
                                    ui.close();
                                }
                                if !cfg.group.is_empty() && ui.button("Remove from Group").clicked()
                                {
                                    move_to = Some((cfg.id.clone(), String::new()));
                                    ui.close();
                                }
                            });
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
                }
                if let Some(g) = toggle {
                    if !self.store.collapsed.remove(&g) {
                        self.store.collapsed.insert(g);
                    }
                    self.save_store();
                }
                if let Some((id, group)) = move_to {
                    if let Some(c) = self.store.connections.iter_mut().find(|c| c.id == id) {
                        c.group = group;
                    }
                    self.save_store();
                }
                if let Some(group) = new_in_group {
                    let mut cfg = ConnectionConfig::new(tablerustin::config::DbKind::Postgres);
                    cfg.group = group;
                    let mut form = ConnectionForm::new(cfg, true);
                    form.choosing = true;
                    self.form = Some(form);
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
        if self.form.as_ref()?.choosing {
            self.engine_grid_ui(ctx);
            return None;
        }
        let groups = self.store.groups();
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
                    ui.horizontal(|ui| {
                        let engine = form.cfg.engine();
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                        theme::engine_badge(ui, r, engine);
                        ui.label(RichText::new(engine.label()).strong());
                        ui.add_space(4.0);
                        if ui.link("Change…").clicked() {
                            form.picked = engine;
                            form.back_to_form = true;
                            form.choosing = true;
                        }
                    });
                    ui.end_row();

                    form_label(ui, "Group");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.group)
                                .hint_text("None")
                                .desired_width(252.0),
                        );
                        if !groups.is_empty() {
                            let pick = theme::icon_button(ui, Icon::ChevronDown, "Choose a group");
                            egui::Popup::menu(&pick).show(|ui| {
                                for g in &groups {
                                    if ui
                                        .selectable_label(form.cfg.group == *g, g.as_str())
                                        .clicked()
                                    {
                                        form.cfg.group = g.clone();
                                        ui.close();
                                    }
                                }
                                ui.separator();
                                if ui.button("No Group").clicked() {
                                    form.cfg.group.clear();
                                    ui.close();
                                }
                            });
                        }
                    });
                    ui.end_row();

                    form_label(ui, "Tag");
                    ui.horizontal(|ui| {
                        theme::tag_picker(ui, &mut form.cfg.tag, &Tag::ALL);
                        ui.add_space(6.0);
                        ui.label(RichText::new(form.cfg.tag.label()).color(theme::secondary(ui)));
                    });
                    ui.end_row();

                    let engine = form.cfg.engine();
                    if engine.is_file_based() {
                        form_label(ui, "File");
                        let hint = if engine == Engine::DuckDb {
                            "/path/to/database.duckdb  or  :memory:"
                        } else {
                            "/path/to/database.sqlite  or  :memory:"
                        };
                        let before = form.cfg.database.clone();
                        super::pick::path_field(
                            ui,
                            "db-file",
                            &mut form.cfg.database,
                            hint,
                            300.0,
                            super::pick::Mode::Open(vec![
                                (
                                    "Database files",
                                    vec!["sqlite", "sqlite3", "db", "db3", "duckdb", "ddb"],
                                ),
                                ("All files", vec!["*"]),
                            ]),
                        );
                        // A DuckDB file picked in a SQLite form (or the
                        // other way round) switches the engine.
                        if form.cfg.database != before && form.cfg.database.trim() != ":memory:" {
                            let detected = Engine::for_file(&form.cfg.database);
                            if detected != engine
                                && std::path::Path::new(form.cfg.database.trim()).exists()
                            {
                                form.set_engine(detected);
                            }
                        }
                        ui.end_row();
                    } else if engine == Engine::Snowflake {
                        form_label(ui, "Account");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.host)
                                .hint_text("myorg-myaccount")
                                .desired_width(280.0),
                        )
                        .on_hover_text(
                            "The account identifier, as in myorg-myaccount.snowflakecomputing.com. \
                             The whole URL works too.",
                        );
                        ui.end_row();

                        form_label(ui, "User");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.user)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Sign in with");
                        let before = form.key_pair;
                        theme::segmented(
                            ui,
                            &mut form.key_pair,
                            &[(false, "Access token"), (true, "Key pair")],
                        );
                        if before != form.key_pair {
                            // The field holds a token for one, a passphrase
                            // for the other.
                            form.cfg.password.clear();
                            if !form.key_pair {
                                form.cfg.key_file.clear();
                            }
                        }
                        ui.end_row();

                        if form.key_pair {
                            form_label(ui, "Private key");
                            super::pick::path_field(
                                ui,
                                "snowflake-key",
                                &mut form.cfg.key_file,
                                "rsa_key.p8",
                                240.0,
                                super::pick::Mode::Open(vec![
                                    ("Private keys", vec!["p8", "pem", "key"]),
                                    ("All files", vec!["*"]),
                                ]),
                            );
                            ui.end_row();

                            form_label(ui, "Passphrase");
                            ui.add(
                                egui::TextEdit::singleline(&mut form.cfg.password)
                                    .password(true)
                                    .hint_text("only for an encrypted key")
                                    .desired_width(280.0),
                            );
                            ui.end_row();
                        } else {
                            form_label(ui, "Token");
                            ui.add(
                                egui::TextEdit::singleline(&mut form.cfg.password)
                                    .password(true)
                                    .hint_text("a programmatic access token")
                                    .desired_width(280.0),
                            );
                            ui.end_row();
                        }

                        form_label(ui, "Warehouse");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.warehouse)
                                .hint_text("the user's default")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Role");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.role)
                                .hint_text("the user's default")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Database");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.database)
                                .hint_text("DATABASE, or DATABASE.SCHEMA")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    } else if engine == Engine::CloudflareD1 {
                        form_label(ui, "Account ID");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.host)
                                .hint_text("from the Cloudflare dashboard's overview")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Database");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.database)
                                .hint_text("name or ID; empty if the account has one")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "API token");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.password)
                                .password(true)
                                .hint_text("with the D1 Edit permission")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    } else if engine.is_url_based() {
                        form_label(ui, "URL");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.host)
                                .hint_text("libsql://my-db-org.turso.io")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Auth token");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.password)
                                .password(true)
                                .hint_text("not needed for a local sqld")
                                .desired_width(280.0),
                        );
                        ui.end_row();
                    } else {
                        form_label(ui, "Host");
                        ui.horizontal(|ui| {
                            let hint = if engine == Engine::MongoDb {
                                "host, or a mongodb:// URI"
                            } else {
                                ""
                            };
                            ui.add(
                                egui::TextEdit::singleline(&mut form.cfg.host)
                                    .hint_text(hint)
                                    .desired_width(180.0),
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
                        let hint = match engine {
                            Engine::Redis => "optional, for ACL users",
                            Engine::MongoDb => "optional",
                            _ => "",
                        };
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.user)
                                .hint_text(hint)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Password");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.password)
                                .password(true)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        form_label(ui, "Database");
                        let hint = match engine {
                            Engine::Redis => "number, such as 0",
                            _ => "optional",
                        };
                        ui.add(
                            egui::TextEdit::singleline(&mut form.cfg.database)
                                .hint_text(hint)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        match form.cfg.engine() {
                            Engine::SqlServer => {
                                form_label(ui, "Encryption");
                                ui.checkbox(
                                    &mut form.cfg.trust_server_cert,
                                    "Trust server certificate",
                                )
                                .on_hover_text(
                                    "Accept a self-signed certificate without checking it. \
                                     The connection is still encrypted.",
                                );
                                ui.end_row();
                            }
                            Engine::ClickHouse => {
                                form_label(ui, "Encryption");
                                if ui.checkbox(&mut form.cfg.https, "Use HTTPS").changed() {
                                    // Follow the default ports, keep a custom one.
                                    let (from, to) = if form.cfg.https {
                                        (8123, 8443)
                                    } else {
                                        (8443, 8123)
                                    };
                                    if form.cfg.port == from {
                                        form.cfg.port = to;
                                        form.port_text = to.to_string();
                                    }
                                }
                                ui.end_row();
                            }
                            Engine::Redis | Engine::MongoDb => {
                                form_label(ui, "Encryption");
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut form.cfg.https, "Use TLS");
                                    ui.add_enabled(
                                        form.cfg.https,
                                        egui::Checkbox::new(
                                            &mut form.cfg.trust_server_cert,
                                            "Trust server certificate",
                                        ),
                                    )
                                    .on_hover_text(
                                        "Accept a self-signed certificate without checking it.",
                                    );
                                });
                                ui.end_row();
                            }
                            _ if form.cfg.uses_ssl_mode() => {
                                form_label(ui, "SSL mode");
                                ui.vertical(|ui| {
                                    let opts: Vec<(SslMode, &str)> =
                                        SslMode::ALL.iter().map(|m| (*m, m.label())).collect();
                                    theme::segmented(ui, &mut form.cfg.ssl_mode, &opts);
                                    ui.label(
                                        RichText::new(form.cfg.ssl_mode.hint())
                                            .size(11.5)
                                            .color(theme::secondary(ui)),
                                    );
                                });
                                ui.end_row();
                                if matches!(
                                    form.cfg.ssl_mode,
                                    SslMode::VerifyCa | SslMode::VerifyFull
                                ) {
                                    form_label(ui, "CA file");
                                    super::pick::path_field(
                                        ui,
                                        "ssl-ca",
                                        &mut form.cfg.ssl_ca,
                                        "optional, for a private authority",
                                        280.0,
                                        super::pick::Mode::Open(vec![
                                            ("Certificates", vec!["pem", "crt", "cer"]),
                                            ("All files", vec!["*"]),
                                        ]),
                                    );
                                    ui.end_row();
                                }
                            }
                            _ => {}
                        }
                    }

                    form_label(ui, "Safe mode");
                    let opts: Vec<(SafeMode, &str)> =
                        SafeMode::ALL.iter().map(|m| (*m, m.label())).collect();
                    theme::segmented(ui, &mut form.cfg.safe_mode, &opts);
                    ui.end_row();

                    if engine.is_server() {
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
            let engine = form.cfg.engine();
            if matches!(engine, Engine::Redshift | Engine::SingleStore) {
                ui.label(
                    RichText::new(format!(
                        "{} support is experimental: it has not been tested against a live server.",
                        engine.label()
                    ))
                    .size(11.5)
                    .color(theme::pal(ui).orange),
                );
            }
            if !engine.is_file_based() {
                ui.label(
                    RichText::new(if engine.is_url_based() {
                        "The auth token is stored encrypted."
                    } else if engine == Engine::Snowflake {
                        "The token or passphrase is stored encrypted. The key file stays where it is."
                    } else if engine.is_cloud_api() {
                        "The API token is stored encrypted."
                    } else {
                        "Passwords are stored encrypted."
                    })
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
            form.cfg.group = form.cfg.group.trim().to_string();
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

    /// The first step of a new connection: a grid of engines to pick from.
    fn engine_grid_ui(&mut self, ctx: &egui::Context) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let mut cont = false;
        let mut cancel = false;
        let modal = theme::modal(ctx, egui::Id::unique("engine-grid")).show(ctx, |ui| {
            ui.set_width(548.0);
            ui.horizontal(|ui| {
                ui.label(theme::title("Choose a Database", 15.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.allocate_ui(egui::vec2(180.0, 24.0), |ui| {
                        theme::search_field(ui, &mut form.engine_search, "Search");
                    });
                });
            });
            ui.add_space(14.0);
            let needle = form.engine_search.trim().to_lowercase();
            let shown: Vec<Engine> = Engine::ALL
                .into_iter()
                .filter(|e| {
                    needle.is_empty()
                        || e.label().to_lowercase().contains(&needle)
                        || e.blurb().to_lowercase().contains(&needle)
                })
                .collect();
            if !shown.contains(&form.picked) {
                if let Some(first) = shown.first() {
                    form.picked = *first;
                }
            }
            // Arrow keys move through the grid, Enter continues.
            let cols = 5;
            if let Some(pos) = shown.iter().position(|e| *e == form.picked) {
                let step = ui.input(|i| {
                    if i.key_pressed(egui::Key::ArrowRight) {
                        1
                    } else if i.key_pressed(egui::Key::ArrowLeft) {
                        -1
                    } else if i.key_pressed(egui::Key::ArrowDown) {
                        cols as i32
                    } else if i.key_pressed(egui::Key::ArrowUp) {
                        -(cols as i32)
                    } else {
                        0
                    }
                });
                let next = pos as i32 + step;
                if step != 0 && next >= 0 && (next as usize) < shown.len() {
                    form.picked = shown[next as usize];
                }
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) && !shown.is_empty() {
                cont = true;
            }
            // Room for every row, so the sheet keeps its size while searching.
            let rows = Engine::ALL.len().div_ceil(cols) as f32;
            let top = ui.cursor().top();
            egui::Grid::new("engine-grid-tiles")
                .spacing([9.0, 9.0])
                .show(ui, |ui| {
                    for (i, engine) in shown.iter().enumerate() {
                        let r = theme::engine_tile(ui, *engine, form.picked == *engine);
                        if r.clicked() {
                            form.picked = *engine;
                        }
                        if r.double_clicked() {
                            form.picked = *engine;
                            cont = true;
                        }
                        if (i + 1) % cols == 0 {
                            ui.end_row();
                        }
                    }
                });
            if shown.is_empty() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No matching database").color(theme::pal(ui).tertiary));
                });
            }
            let used = ui.cursor().top() - top;
            ui.add_space((rows * 92.0 + (rows - 1.0) * 9.0 - used).max(0.0));
            ui.add_space(12.0);
            theme::hairline(ui);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
                theme::engine_badge(ui, r, form.picked);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new(form.picked.label()).strong());
                    ui.label(
                        RichText::new(form.picked.description())
                            .size(11.5)
                            .color(theme::pal(ui).secondary),
                    );
                });
            });
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Continue", !shown.is_empty()).clicked() {
                    cont = true;
                }
                if theme::button(ui, if form.back_to_form { "Back" } else { "Cancel" }, true)
                    .clicked()
                {
                    cancel = true;
                }
            });
        });
        if modal.should_close() {
            cancel = true;
        }
        if cont {
            let engine = form.picked;
            form.set_engine(engine);
            form.choosing = false;
            form.back_to_form = false;
            form.engine_search.clear();
        } else if cancel {
            if form.back_to_form {
                form.choosing = false;
                form.back_to_form = false;
            } else {
                self.form = None;
            }
        }
    }

    fn group_sheet_ui(&mut self, ctx: &egui::Context) {
        let Some(sheet) = &mut self.group_sheet else {
            return;
        };
        let (title, text, value, action) = match sheet {
            GroupSheet::New { name, .. } => (
                "New Group",
                "The connection moves into the new group.",
                name,
                "Create",
            ),
            GroupSheet::Rename { name, .. } => (
                "Rename Group",
                "Using the name of another group merges the two.",
                name,
                "Rename",
            ),
        };
        let Some(answer) =
            chrome::prompt(ctx, "group", title, text, "Name", value, "", action, None)
        else {
            return;
        };
        let sheet = self.group_sheet.take();
        let Some(name) = answer
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
        else {
            return;
        };
        match sheet {
            Some(GroupSheet::New { id, .. }) => {
                if let Some(c) = self.store.connections.iter_mut().find(|c| c.id == id) {
                    c.group = name;
                }
            }
            Some(GroupSheet::Rename { from, .. }) => self.store.rename_group(&from, &name),
            None => return,
        }
        self.save_store();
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
