//! An open connection: the table list, the tabs and the status bar.

use std::sync::Arc;

use eframe::egui::{self, Key, RichText};
use tablerustin::config::{ConnectionConfig, SafeMode};
use tablerustin::db::{Database, TableInfo};
use tablerustin::sql::TableRef;

use tablerustin::complete::Catalog;
use tablerustin::history::QueryLog;

use super::dialogs::{
    After, CreateTable, Dialog, DialogState, ExportDialog, ExportSource, ImportDialog, Next,
};
use super::query_tab::QueryTab;
use super::table_tab::{TableTab, View};
use super::{err_text, theme, Event, Worker};

pub enum Tab {
    Table(Box<TableTab>),
    Query(Box<QueryTab>),
}

impl Tab {
    fn id(&self) -> u64 {
        match self {
            Tab::Table(t) => t.id,
            Tab::Query(q) => q.id,
        }
    }

    fn title(&self) -> String {
        match self {
            Tab::Table(t) => t.title(),
            Tab::Query(q) => q.title.clone(),
        }
    }

    fn pending(&self) -> usize {
        match self {
            Tab::Table(t) => t.pending_count(),
            Tab::Query(_) => 0,
        }
    }
}

/// Something waiting for "discard unsaved changes?" confirmation.
#[derive(Clone, Copy)]
enum Closing {
    Tab(u64),
    Disconnect,
}

pub struct Workspace {
    pub cfg: ConnectionConfig,
    pub db: Arc<Database>,
    version: String,
    tables: Vec<TableInfo>,
    tables_loading: bool,
    tables_error: Option<String>,
    search: String,
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
    queries_opened: usize,
    closing: Option<Closing>,
    pub disconnected: bool,
    status: Option<String>,
    dialog: Option<Dialog>,
    dialog_state: DialogState,
    catalog: Catalog,
    databases: Vec<String>,
    current_db: String,
    /// Set when the user picks another database: the app reconnects.
    pub switch_db: Option<String>,
    log: QueryLog,
}

impl Workspace {
    pub fn new(cfg: ConnectionConfig, db: Arc<Database>, version: String, worker: &Worker) -> Self {
        let mut ws = Self {
            cfg,
            db,
            version,
            tables: Vec::new(),
            tables_loading: false,
            tables_error: None,
            search: String::new(),
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            queries_opened: 0,
            closing: None,
            disconnected: false,
            status: None,
            dialog: None,
            dialog_state: DialogState::default(),
            catalog: Catalog::default(),
            databases: Vec::new(),
            current_db: String::new(),
            switch_db: None,
            log: QueryLog::load(QueryLog::default_path()),
        };
        ws.load_tables(worker);
        let db = ws.db.clone();
        worker.spawn(async move { Event::Databases(db.databases().await.map_err(err_text)) });
        ws
    }

    fn safe_mode(&self) -> SafeMode {
        self.cfg.safe_mode
    }

    fn load_tables(&mut self, worker: &Worker) {
        self.tables_loading = true;
        let db = self.db.clone();
        worker.spawn(async move { Event::Tables(db.tables().await.map_err(err_text)) });
        let db = self.db.clone();
        worker.spawn(async move {
            let result = async {
                let mut catalog = Catalog::default();
                for t in db.tables().await? {
                    catalog.tables.push((t.schema, t.name));
                }
                for (_, table, column) in db.all_columns().await? {
                    catalog
                        .columns
                        .entry(table.to_lowercase())
                        .or_insert_with(Vec::new)
                        .push(column);
                }
                Ok::<_, anyhow::Error>(catalog)
            }
            .await
            .map_err(err_text);
            Event::Catalog(result)
        });
    }

    fn open_dialog(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.dialog_state = DialogState::default();
    }

    /// Runs the follow-up of a dialog whose work succeeded.
    fn after_dialog(&mut self, after: After, worker: &Worker) {
        self.load_tables(worker);
        let db = self.db.clone();
        match after {
            After::Nothing => {}
            After::RefreshTable(table) => {
                for tab in &mut self.tabs {
                    if let Tab::Table(t) = tab {
                        if t.table == table {
                            t.reload_all(worker, &db);
                        }
                    }
                }
            }
            After::CloseTable(table) => {
                let ids: Vec<u64> = self
                    .tabs
                    .iter()
                    .filter_map(|t| match t {
                        Tab::Table(tt) if tt.table == table => Some(tt.id),
                        _ => None,
                    })
                    .collect();
                for id in ids {
                    self.close_tab(id);
                }
            }
        }
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id() == id)
    }

    pub fn handle_event(&mut self, event: Event, worker: &Worker) {
        let db = self.db.clone();
        match event {
            Event::Tables(result) => {
                self.tables_loading = false;
                match result {
                    Ok(t) => {
                        self.tables = t;
                        self.tables_error = None;
                    }
                    Err(e) => self.tables_error = Some(e),
                }
            }
            Event::TableLoaded { tab, req, result } => {
                if let Some(Tab::Table(t)) = self.tab_mut(tab) {
                    t.on_loaded(req, result);
                }
            }
            Event::StructureLoaded { tab, result } => {
                if let Some(Tab::Table(t)) = self.tab_mut(tab) {
                    t.on_structure(result);
                }
            }
            Event::Committed { tab, result } => {
                if let Some(Tab::Table(t)) = self.tab_mut(tab) {
                    t.on_committed(result, worker, &db);
                    self.status = t.status.take();
                }
            }
            Event::QueryFinished { tab, outcomes } => {
                let mut wrote = false;
                if let Some(Tab::Query(q)) = self.tab_mut(tab) {
                    wrote = q.on_finished(outcomes);
                }
                if wrote {
                    // The script may have created or dropped tables.
                    self.load_tables(worker);
                }
            }
            Event::DialogDone(result) => {
                self.dialog_state.running = false;
                match result {
                    Ok(msg) => {
                        let after = self
                            .dialog
                            .take()
                            .map(|d| d.after())
                            .unwrap_or(After::Nothing);
                        self.status = Some(msg);
                        self.after_dialog(after, worker);
                    }
                    Err(e) => self.dialog_state.error = Some(e),
                }
            }
            Event::Catalog(result) => {
                if let Ok(c) = result {
                    self.catalog = c;
                }
            }
            Event::Databases(result) => {
                if let Ok((list, current)) = result {
                    self.databases = list;
                    self.current_db = current;
                }
            }
            Event::Connected { .. } | Event::Tested(_) => {}
        }
    }

    fn open_table(&mut self, info: &TableInfo, view: View, worker: &Worker) {
        let table = info.table_ref();
        let existing = self.tabs.iter().find_map(|t| match t {
            Tab::Table(tt) if tt.table == table => Some(tt.id),
            _ => None,
        });
        let id = match existing {
            Some(id) => id,
            None => {
                let id = self.next_id;
                self.next_id += 1;
                let read_only = self.safe_mode() == SafeMode::ReadOnly;
                let mut tab = TableTab::new(id, table, info.is_view, self.db.kind, read_only);
                tab.load(worker, &self.db, true);
                self.tabs.push(Tab::Table(Box::new(tab)));
                id
            }
        };
        let db = self.db.clone();
        if let Some(Tab::Table(t)) = self.tab_mut(id) {
            if view == View::Structure && t.view != View::Structure {
                t.view = View::Structure;
                t.load_structure(worker, &db);
            }
        }
        self.active = Some(id);
    }

    fn new_query(&mut self, sql: String) {
        let id = self.next_id;
        self.next_id += 1;
        self.queries_opened += 1;
        self.tabs.push(Tab::Query(Box::new(QueryTab::new(
            id,
            self.queries_opened,
            self.db.kind,
            sql,
        ))));
        self.active = Some(id);
    }

    fn request_close(&mut self, id: u64) {
        let pending = self
            .tabs
            .iter()
            .find(|t| t.id() == id)
            .map(Tab::pending)
            .unwrap_or(0);
        if pending > 0 {
            self.closing = Some(Closing::Tab(id));
        } else {
            self.close_tab(id);
        }
    }

    fn close_tab(&mut self, id: u64) {
        let Some(pos) = self.tabs.iter().position(|t| t.id() == id) else {
            return;
        };
        self.tabs.remove(pos);
        if self.active == Some(id) {
            self.active = self
                .tabs
                .get(pos.min(self.tabs.len().saturating_sub(1)))
                .map(Tab::id);
        }
    }

    fn request_disconnect(&mut self) {
        if self.tabs.iter().any(|t| t.pending() > 0) {
            self.closing = Some(Closing::Disconnect);
        } else {
            self.disconnected = true;
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        self.shortcuts(ui, worker);
        self.top_bar(ui);
        self.status_bar(ui);
        egui::Panel::left("tables")
            .resizable(true)
            .default_size(240.0)
            .size_range(160.0..=480.0)
            .show(ui, |ui| {
                self.sidebar(ui, worker);
            });
        let mut request: Option<Dialog> = None;
        egui::CentralPanel::default().show(ui, |ui| {
            self.tab_strip(ui);
            ui.separator();
            let db = self.db.clone();
            let safe_mode = self.safe_mode();
            match self
                .active
                .and_then(|id| self.tabs.iter_mut().find(|t| t.id() == id))
            {
                Some(Tab::Table(t)) => {
                    t.ui(ui, worker, &db);
                    if let Some(s) = t.status.take() {
                        self.status = Some(s);
                    }
                    if let Some(d) = t.request.take() {
                        request = Some(d);
                    }
                }
                Some(Tab::Query(q)) => {
                    let name = self.cfg.display_name();
                    q.ui(
                        ui,
                        worker,
                        &db,
                        safe_mode,
                        &self.catalog,
                        &mut self.log,
                        &name,
                    );
                    if let Some(d) = q.request.take() {
                        request = Some(d);
                    }
                }
                None => self.empty_state(ui),
            }
        });
        if let Some(d) = request {
            self.open_dialog(d);
        }
        self.closing_window(ui.ctx());
        if let Some(dialog) = &mut self.dialog {
            let read_only = self.cfg.safe_mode == SafeMode::ReadOnly;
            match dialog.ui(
                ui.ctx(),
                &mut self.dialog_state,
                worker,
                &self.db,
                read_only,
            ) {
                Next::Stay => {}
                Next::Close => self.dialog = None,
                Next::Open(d) => self.open_dialog(*d),
            }
        }
    }

    fn shortcuts(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        use egui::{KeyboardShortcut as Ks, Modifiers as M};
        if ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::COMMAND, Key::T))) {
            self.new_query(String::new());
        }
        if ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::COMMAND, Key::W))) {
            if let Some(id) = self.active {
                self.request_close(id);
            }
        }
        let refresh = ui.input_mut(|i| {
            i.consume_shortcut(&Ks::new(M::COMMAND, Key::R)) || i.consume_key(M::NONE, Key::F5)
        });
        if refresh {
            let db = self.db.clone();
            match self
                .active
                .and_then(|id| self.tabs.iter_mut().find(|t| t.id() == id))
            {
                Some(Tab::Table(t)) => t.refresh(worker, &db),
                _ => self.load_tables(worker),
            }
        }
        // Ctrl+Tab / Ctrl+Shift+Tab cycle through tabs.
        let next = ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::CTRL, Key::Tab)));
        let prev = ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::CTRL | M::SHIFT, Key::Tab)));
        if (next || prev) && !self.tabs.is_empty() {
            let pos = self
                .active
                .and_then(|id| self.tabs.iter().position(|t| t.id() == id))
                .unwrap_or(0);
            let n = self.tabs.len();
            let new = if next {
                (pos + 1) % n
            } else {
                (pos + n - 1) % n
            };
            self.active = Some(self.tabs[new].id());
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let color = theme::tag_color(self.cfg.tag);
        egui::Panel::top("connection-bar")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(4.0, 22.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 2.0, color);
                    ui.label(RichText::new(self.cfg.display_name()).strong());
                    theme::tag_badge(ui, self.cfg.tag);
                    ui.label(
                        RichText::new(format!("{} · {}", self.version, self.cfg.summary())).weak(),
                    );
                    if self.cfg.safe_mode != SafeMode::Off {
                        ui.label(
                            RichText::new(format!("🔒 {}", self.cfg.safe_mode.label())).weak(),
                        );
                    }
                    if self.databases.len() > 1 {
                        let mut picked = None;
                        egui::ComboBox::from_id_salt("database-switcher")
                            .selected_text(format!("🗄 {}", self.current_db))
                            .show_ui(ui, |ui| {
                                for d in &self.databases {
                                    if ui.selectable_label(*d == self.current_db, d).clicked() {
                                        picked = Some(d.clone());
                                    }
                                }
                            })
                            .response
                            .on_hover_text("Switch database");
                        if let Some(d) = picked.filter(|d| *d != self.current_db) {
                            if self.tabs.iter().any(|t| t.pending() > 0) {
                                self.status = Some(
                                    "Commit or discard your changes before switching databases."
                                        .into(),
                                );
                            } else {
                                self.switch_db = Some(d);
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Disconnect").clicked() {
                            self.request_disconnect();
                        }
                        if ui.button("＋ SQL query").on_hover_text("Ctrl+T").clicked() {
                            self.new_query(String::new());
                        }
                    });
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status-bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let n = self.tables.len();
                ui.label(RichText::new(format!("{n} table(s)")).small().weak());
                if let Some(s) = &self.status {
                    ui.separator();
                    ui.label(RichText::new(s).small());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("Ctrl+T new query · Ctrl+Enter run · Ctrl+Space complete · Ctrl+S commit · Ctrl+R reload · Ctrl+W close tab")
                            .small()
                            .weak(),
                    );
                });
            });
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        // Right-to-left so the search box takes exactly the space left over;
        // sizing it from available_width() made the panel creep wider.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), ui.spacing().interact_size.y),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .button("⟳")
                    .on_hover_text("Reload the table list")
                    .clicked()
                {
                    self.load_tables(worker);
                }
                if self.cfg.safe_mode != SafeMode::ReadOnly
                    && ui.button("＋").on_hover_text("New table").clicked()
                {
                    self.open_dialog(Dialog::CreateTable(CreateTable::new(self.db.kind)));
                }
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search tables")
                        .desired_width(ui.available_width()),
                );
            },
        );
        if self.tables_loading {
            ui.spinner();
        }
        if let Some(e) = &self.tables_error {
            ui.colored_label(theme::error_color(ui), e);
        }
        let needle = self.search.to_lowercase();
        let visible: Vec<TableInfo> = self
            .tables
            .iter()
            .filter(|t| needle.is_empty() || t.name.to_lowercase().contains(&needle))
            .cloned()
            .collect();
        let schemas: Vec<Option<String>> = {
            let mut s: Vec<Option<String>> = visible.iter().map(|t| t.schema.clone()).collect();
            s.dedup();
            s
        };
        let grouped = schemas.len() > 1;
        let active_table: Option<TableRef> = self.active.and_then(|id| {
            self.tabs.iter().find_map(|t| match t {
                Tab::Table(tt) if tt.id == id => Some(tt.table.clone()),
                _ => None,
            })
        });

        let mut open: Option<(TableInfo, View)> = None;
        let mut query: Option<String> = None;
        let mut dialog: Option<Dialog> = None;
        let kind = self.db.kind;
        let read_only = self.cfg.safe_mode == SafeMode::ReadOnly;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if visible.is_empty() && !self.tables_loading {
                    ui.label(
                        RichText::new(if self.tables.is_empty() {
                            "No tables."
                        } else {
                            "No match."
                        })
                        .weak(),
                    );
                }
                let mut table_row = |ui: &mut egui::Ui, t: &TableInfo| {
                    let icon = if t.is_view { "👁" } else { "▦" };
                    let selected = active_table.as_ref() == Some(&t.table_ref());
                    let resp = ui.selectable_label(selected, format!("{icon}  {}", t.name));
                    if resp.clicked() {
                        open = Some((t.clone(), View::Data));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Open data").clicked() {
                            open = Some((t.clone(), View::Data));
                            ui.close();
                        }
                        if ui.button("Open structure").clicked() {
                            open = Some((t.clone(), View::Structure));
                            ui.close();
                        }
                        if ui.button("Query in new tab").clicked() {
                            query = Some(format!(
                                "SELECT * FROM {} LIMIT 100;",
                                t.table_ref().qualified(self.db.kind)
                            ));
                            ui.close();
                        }
                        if ui.button("Copy name").clicked() {
                            ui.ctx().copy_text(t.name.clone());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Export…").clicked() {
                            dialog = Some(Dialog::Export(ExportDialog::new(
                                &t.name,
                                ExportSource::Table {
                                    table: t.table_ref(),
                                    where_clause: None,
                                },
                            )));
                            ui.close();
                        }
                        if !t.is_view && !read_only {
                            if ui.button("Import CSV…").clicked() {
                                dialog = Some(Dialog::Import(ImportDialog {
                                    table: t.table_ref(),
                                    path: String::new(),
                                    empty_is_null: true,
                                }));
                                ui.close();
                            }
                            if ui.button("Rename…").clicked() {
                                dialog = Some(Dialog::RenameTable {
                                    table: t.table_ref(),
                                    name: t.name.clone(),
                                });
                                ui.close();
                            }
                            if ui.button("Truncate…").clicked() {
                                dialog = Some(Dialog::Sql {
                                    title: format!("Delete every row of {}?", t.name),
                                    statements: vec![tablerustin::ddl::truncate_sql(
                                        kind,
                                        &t.table_ref(),
                                    )],
                                    danger: true,
                                    after: After::RefreshTable(t.table_ref()),
                                });
                                ui.close();
                            }
                        }
                        let what = if t.is_view { "view" } else { "table" };
                        if !read_only && ui.button(format!("Drop {what}…")).clicked() {
                            dialog = Some(Dialog::Sql {
                                title: format!("Drop {what} {}?", t.name),
                                statements: vec![tablerustin::ddl::drop_sql(
                                    kind,
                                    &t.table_ref(),
                                    t.is_view,
                                )],
                                danger: true,
                                after: After::CloseTable(t.table_ref()),
                            });
                            ui.close();
                        }
                    });
                };
                if grouped {
                    for schema in &schemas {
                        let name = schema.clone().unwrap_or_default();
                        egui::CollapsingHeader::new(RichText::new(&name).strong())
                            .id_salt(("schema", &name))
                            .default_open(name == "public" || !needle.is_empty())
                            .show(ui, |ui| {
                                for t in visible.iter().filter(|t| &t.schema == schema) {
                                    table_row(ui, t);
                                }
                            });
                    }
                } else {
                    for t in &visible {
                        table_row(ui, t);
                    }
                }
            });
        if let Some((t, view)) = open {
            self.open_table(&t, view, worker);
        }
        if let Some(sql) = query {
            self.new_query(sql);
        }
        if let Some(d) = dialog {
            self.open_dialog(d);
        }
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let mut close = None;
        egui::ScrollArea::horizontal()
            .id_salt("tab-strip")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for tab in &self.tabs {
                        let id = tab.id();
                        let icon = match tab {
                            Tab::Table(t) if t.is_view => "👁",
                            Tab::Table(_) => "▦",
                            Tab::Query(q) if q.running => "⏳",
                            Tab::Query(_) => "⌨",
                        };
                        let selected = self.active == Some(id);
                        let resp = ui.selectable_label(selected, format!("{icon} {}", tab.title()));
                        if resp.clicked() {
                            self.active = Some(id);
                        }
                        if resp.middle_clicked() {
                            close = Some(id);
                        }
                        if ui
                            .small_button("✕")
                            .on_hover_text("Close (Ctrl+W)")
                            .clicked()
                        {
                            close = Some(id);
                        }
                        ui.add_space(6.0);
                    }
                });
            });
        if let Some(id) = close {
            self.request_close(id);
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Pick a table on the left, or open a SQL query.").weak());
            ui.add_space(8.0);
            if ui.button("＋ SQL query").clicked() {
                self.new_query(String::new());
            }
        });
    }

    fn closing_window(&mut self, ctx: &egui::Context) {
        let Some(closing) = self.closing else { return };
        let mut done = false;
        let modal = egui::Modal::new(egui::Id::unique("discard-changes")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Discard unsaved changes?");
            ui.label(match closing {
                Closing::Tab(_) => "This tab has changes that were not committed.",
                Closing::Disconnect => "Some tabs have changes that were not committed.",
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Discard").clicked() {
                    match closing {
                        Closing::Tab(id) => self.close_tab(id),
                        Closing::Disconnect => self.disconnected = true,
                    }
                    done = true;
                }
                if ui.button("Cancel").clicked() {
                    done = true;
                }
            });
        });
        if done || modal.should_close() {
            self.closing = None;
        }
    }
}
