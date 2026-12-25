//! An open connection: the table list, the tabs and the status bar.

use std::sync::Arc;

use eframe::egui::{self, Key, RichText};
use tablerustin::config::{ConnectionConfig, SafeMode};
use tablerustin::db::{Database, TableInfo};
use tablerustin::relations::{ForeignKey, Link};
use tablerustin::sql::TableRef;

use tablerustin::complete::Catalog;
use tablerustin::history::QueryLog;

use super::dialogs::{
    After, BackupDialog, CreateTable, Dialog, DialogState, ExportDialog, ExportSource,
    ImportDialog, Next, RestoreDialog,
};
use super::erd_tab::ErdTab;
use super::icons::{self, Icon};
use super::query_tab::QueryTab;
use super::table_tab::{TableTab, View};
use super::{err_text, theme, Event, Worker};

pub enum Tab {
    Table(Box<TableTab>),
    Query(Box<QueryTab>),
    Diagram(Box<ErdTab>),
}

impl Tab {
    fn id(&self) -> u64 {
        match self {
            Tab::Table(t) => t.id,
            Tab::Query(q) => q.id,
            Tab::Diagram(d) => d.id,
        }
    }

    fn title(&self) -> String {
        match self {
            Tab::Table(t) => t.title(),
            Tab::Query(q) => q.title.clone(),
            Tab::Diagram(_) => "Diagram".into(),
        }
    }

    fn pending(&self) -> usize {
        match self {
            Tab::Table(t) => t.pending_count(),
            Tab::Query(q) => q.pending(),
            Tab::Diagram(_) => 0,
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
    /// Every foreign key of the database; empty until (or unless) loaded.
    keys: Vec<ForeignKey>,
    /// Rows to show in a tab of their own.
    pending_link: Option<Link>,
    databases: Vec<String>,
    current_db: String,
    /// Set when the user picks another database: the app reconnects.
    pub switch_db: Option<String>,
    log: QueryLog,
    show_sidebar: bool,
    focus_search: bool,
    /// Tabs to go back and forward to (Cmd+Ctrl+Left / Right).
    back: Vec<u64>,
    forward: Vec<u64>,
    last_active: Option<u64>,
    navigating: bool,
    quick: Option<Quick>,
    /// Two panes side by side, each with its own tabs.
    split: bool,
    /// The pane keys go to: 0 is the left one. `active` is its tab.
    focused: usize,
    /// The tab shown in the other pane.
    other_active: Option<u64>,
    /// The pane of each tab; tabs not listed are in pane 0.
    pane_of: std::collections::HashMap<u64, usize>,
}

/// What a quick-open entry does.
#[derive(Clone)]
enum Pick {
    Table(TableInfo),
    Saved(String, String),
    Tab(u64),
    Database(String),
}

struct Quick(super::palette::Palette<Pick>);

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
            keys: Vec::new(),
            pending_link: None,
            databases: Vec::new(),
            current_db: String::new(),
            switch_db: None,
            log: QueryLog::load(QueryLog::default_path()),
            show_sidebar: true,
            focus_search: false,
            back: Vec::new(),
            forward: Vec::new(),
            last_active: None,
            navigating: false,
            quick: None,
            split: false,
            focused: 0,
            other_active: None,
            pane_of: Default::default(),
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
        let db = self.db.clone();
        worker.spawn(async move { Event::ForeignKeys(db.foreign_keys().await.map_err(err_text)) });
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
            After::RefreshAll => {
                for tab in &mut self.tabs {
                    if let Tab::Table(t) = tab {
                        t.reload_all(worker, &db);
                    }
                }
            }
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
                let status = match self.tab_mut(tab) {
                    Some(Tab::Table(t)) => {
                        t.on_committed(result, worker, &db);
                        t.status.take()
                    }
                    Some(Tab::Query(q)) => q.on_committed(result),
                    _ => None,
                };
                self.status = status;
            }
            Event::QueryFinished { tab, outcomes } => {
                let mut wrote = false;
                if let Some(Tab::Query(q)) = self.tab_mut(tab) {
                    wrote = q.on_finished(outcomes, worker);
                }
                if wrote {
                    // The script may have created or dropped tables.
                    self.load_tables(worker);
                }
            }
            Event::Sources { tab, run, found } => {
                let safe_mode = self.safe_mode();
                if let Some(Tab::Query(q)) = self.tab_mut(tab) {
                    q.on_sources(run, found, safe_mode);
                }
            }
            Event::Plan { tab, sql, result } => {
                if let Some(Tab::Query(q)) = self.tab_mut(tab) {
                    q.on_plan(sql, result);
                }
            }
            // Without them there are no links; nothing else needs them.
            Event::ForeignKeys(result) => self.keys = result.unwrap_or_default(),
            Event::Diagram { tab, result } => {
                if let Some(Tab::Diagram(d)) = self.tab_mut(tab) {
                    d.on_loaded(result);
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
            Event::Connected { .. }
            | Event::Tested(_)
            | Event::Backups(_)
            | Event::Redis(_)
            | Event::Mongo(_) => {}
        }
    }

    fn open_table(&mut self, info: &TableInfo, view: View, worker: &Worker) {
        let table = info.table_ref();
        let existing = self.tabs.iter().find_map(|t| match t {
            // A link's tab shows some of the rows only.
            Tab::Table(tt) if tt.table == table && tt.link.is_none() => Some(tt.id),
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
                self.pane_of.insert(id, self.new_tab_pane());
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
        self.activate(id);
    }

    /// Shows the rows a foreign key leads to.
    fn follow(&mut self, link: Link, worker: &Worker) {
        let existing = self.tabs.iter().find_map(|t| match t {
            Tab::Table(tt)
                if tt.table == link.table
                    && tt.link.as_ref() == Some(&link.filters)
                    && tt.filters == link.filters =>
            {
                Some(tt.id)
            }
            _ => None,
        });
        if let Some(id) = existing {
            return self.activate(id);
        }
        let id = self.next_id;
        self.next_id += 1;
        let is_view = self
            .tables
            .iter()
            .any(|t| t.is_view && t.table_ref() == link.table);
        let read_only = self.safe_mode() == SafeMode::ReadOnly;
        let mut tab = TableTab::new(id, link.table, is_view, self.db.kind, read_only);
        tab.filter_by(link.filters);
        tab.load(worker, &self.db, true);
        self.tabs.push(Tab::Table(Box::new(tab)));
        self.pane_of.insert(id, self.new_tab_pane());
        self.activate(id);
    }

    fn open_diagram(&mut self, worker: &Worker) {
        let open = self
            .tabs
            .iter()
            .find(|t| matches!(t, Tab::Diagram(_)))
            .map(Tab::id);
        if let Some(id) = open {
            return self.activate(id);
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = ErdTab::new(id);
        tab.load(worker, &self.db);
        self.tabs.push(Tab::Diagram(Box::new(tab)));
        self.pane_of.insert(id, self.new_tab_pane());
        self.activate(id);
    }

    fn new_query(&mut self, sql: String) {
        let id = self.push_query(sql, self.new_tab_pane());
        self.active = Some(id);
    }

    /// Adds a query tab to `pane` without showing it.
    fn push_query(&mut self, sql: String, pane: usize) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.queries_opened += 1;
        self.tabs.push(Tab::Query(Box::new(QueryTab::new(
            id,
            self.queries_opened,
            self.db.kind,
            sql,
        ))));
        self.pane_of.insert(id, pane);
        id
    }

    // ---- panes ---------------------------------------------------------

    fn new_tab_pane(&self) -> usize {
        if self.split {
            self.focused
        } else {
            0
        }
    }

    fn pane(&self, id: u64) -> usize {
        self.pane_of.get(&id).copied().unwrap_or(0)
    }

    fn pane_tabs(&self, pane: usize) -> Vec<u64> {
        self.tabs
            .iter()
            .map(Tab::id)
            .filter(|id| self.pane(*id) == pane)
            .collect()
    }

    fn active_of(&self, pane: usize) -> Option<u64> {
        if pane == self.focused {
            self.active
        } else {
            self.other_active
        }
    }

    /// Sends the keys to `pane`.
    fn focus_pane(&mut self, pane: usize) {
        if self.split && pane != self.focused {
            std::mem::swap(&mut self.active, &mut self.other_active);
            self.focused = pane;
        }
    }

    /// Shows tab `id`, in whichever pane it is.
    fn activate(&mut self, id: u64) {
        let pane = self.pane(id);
        self.focus_pane(pane);
        self.active = Some(id);
    }

    /// Split (Cmd+Shift+D): the current tab moves to a new pane on the
    /// right, or a new query opens there. Again: one pane.
    fn toggle_split(&mut self) {
        if self.split {
            self.join_panes();
            return;
        }
        if self.tabs.is_empty() {
            self.new_query(String::new());
        }
        let left = self.pane_tabs(0);
        match self.active {
            Some(id) if left.len() >= 2 => self.move_to_other(id),
            _ => {
                let q = self.push_query(String::new(), 1);
                self.split = true;
                self.other_active = self.active.or(left.first().copied());
                self.active = Some(q);
                self.focused = 1;
            }
        }
    }

    /// Moves tab `id` to the other pane (splitting if needed).
    fn move_to_other(&mut self, id: u64) {
        let from = self.pane(id);
        let to = if self.split { 1 - from } else { 1 };
        let from_shown = self.active_of(from);
        self.split = true;
        self.pane_of.insert(id, to);
        let mut rest = self.pane_tabs(from);
        if rest.is_empty() {
            rest.push(self.push_query(String::new(), from));
        }
        let keep = from_shown.filter(|t| *t != id && rest.contains(t));
        let from_active = keep.or(rest.first().copied());
        self.focused = to;
        self.active = Some(id);
        self.other_active = from_active;
    }

    /// Back to one pane, keeping every tab.
    fn join_panes(&mut self) {
        let shown = self.active.or(self.other_active);
        self.pane_of.clear();
        self.split = false;
        self.focused = 0;
        self.other_active = None;
        self.active = shown;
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
        let pane = self.pane(id);
        let siblings = self.pane_tabs(pane);
        let at = siblings.iter().position(|t| *t == id).unwrap_or(0);
        self.tabs.remove(pos);
        self.pane_of.remove(&id);
        let rest = self.pane_tabs(pane);
        let next = rest.get(at.min(rest.len().saturating_sub(1))).copied();
        if self.active == Some(id) {
            self.active = next;
        }
        if self.other_active == Some(id) {
            self.other_active = next;
        }
        // A pane with no tabs left closes.
        if self.split && rest.is_empty() {
            self.join_panes();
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
        self.top_bar(ui, worker);
        self.status_bar(ui);
        let p = theme::pal(ui);
        if self.show_sidebar {
            egui::Panel::left("tables")
                .frame(
                    egui::Frame::new()
                        .fill(p.sidebar)
                        .inner_margin(egui::Margin::symmetric(8, 8)),
                )
                .resizable(true)
                .default_size(240.0)
                .size_range(160.0..=480.0)
                .show(ui, |ui| {
                    self.sidebar(ui, worker);
                });
        }
        let mut request: Option<Dialog> = None;
        let mut open_query: Option<String> = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.content))
            .show(ui, |ui| {
                if self.split {
                    let width = ui.available_width();
                    egui::Panel::right("pane-right")
                        .frame(egui::Frame::new().fill(p.content))
                        .resizable(true)
                        .default_size(width / 2.0)
                        .size_range(260.0..=(width - 260.0).max(260.0))
                        .show(ui, |ui| {
                            self.pane_ui(ui, 1, worker, &mut request, &mut open_query);
                        });
                }
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(p.content))
                    .show(ui, |ui| {
                        self.pane_ui(ui, 0, worker, &mut request, &mut open_query);
                    });
            });
        if let Some(d) = request {
            self.open_dialog(d);
        }
        if let Some(sql) = open_query {
            self.new_query(sql);
        }
        if let Some(link) = self.pending_link.take() {
            self.follow(link, worker);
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

    /// One pane: its tab strip and its shown tab. Keys go only to the
    /// focused pane; a click in a pane focuses it.
    fn pane_ui(
        &mut self,
        ui: &mut egui::Ui,
        pane: usize,
        worker: &Worker,
        request: &mut Option<Dialog>,
        open_query: &mut Option<String>,
    ) {
        if self.split
            && pane != self.focused
            && ui.input(|i| i.pointer.any_pressed())
            && ui.rect_contains_pointer(ui.max_rect())
        {
            self.focus_pane(pane);
        }
        let was_blocked = super::keymap::blocked();
        let unfocused = self.split && pane != self.focused;
        if unfocused {
            super::keymap::block(true);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        if !self.pane_tabs(pane).is_empty() {
            self.tab_strip(ui, pane);
        }
        ui.spacing_mut().item_spacing.y = 6.0;
        let db = self.db.clone();
        let safe_mode = self.safe_mode();
        let shown = self.active_of(pane);
        match shown.and_then(|id| self.tabs.iter_mut().find(|t| t.id() == id)) {
            Some(Tab::Table(t)) => {
                t.ui(ui, worker, &db, &self.keys);
                if let Some(l) = t.open_link.take() {
                    self.pending_link = Some(l);
                }
                if let Some(s) = t.status.take() {
                    self.status = Some(s);
                }
                if let Some(d) = t.request.take() {
                    *request = Some(d);
                }
                if let Some(sql) = t.open_query.take() {
                    *open_query = Some(sql);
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
                    &self.keys,
                );
                if let Some(l) = q.open_link.take() {
                    self.pending_link = Some(l);
                }
                if let Some(d) = q.request.take() {
                    *request = Some(d);
                }
            }
            Some(Tab::Diagram(d)) => {
                d.ui(ui, worker, &db);
                // Reuses the tab the sidebar would open.
                if let Some(table) = d.open_table.take() {
                    let info = TableInfo {
                        schema: table.schema,
                        name: table.name,
                        is_view: false,
                    };
                    self.open_table(&info, View::Data, worker);
                }
            }
            None => self.empty_state(ui),
        }
        if unfocused {
            super::keymap::block(was_blocked);
        }
    }

    fn shortcuts(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        use super::keymap::{pressed, Action as K};
        self.track_history();
        self.quick_open(ui.ctx(), worker);
        self.open_file_result(ui.ctx());
        if self.dialog.is_some() || self.closing.is_some() || self.quick.is_some() {
            super::keymap::block(true);
            return;
        }
        let ctx = ui.ctx().clone();
        let key = |a: K| ctx.input_mut(|i| pressed(i, a));

        if key(K::NewQuery) || key(K::NewTab) {
            self.new_query(String::new());
        }
        if key(K::CloseTab) {
            if let Some(id) = self.active {
                self.request_close(id);
            }
        }
        let reload_all = key(K::ReloadWorkspace);
        let reload_tab = key(K::ReloadTab);
        if reload_all {
            self.load_tables(worker);
        }
        if reload_all || reload_tab {
            let db = self.db.clone();
            if let Some(Tab::Table(t)) = self
                .active
                .and_then(|id| self.tabs.iter_mut().find(|t| t.id() == id))
            {
                t.refresh(worker, &db);
            }
        }
        if key(K::Reconnect) {
            if self.tabs.iter().any(|t| t.pending() > 0) {
                self.status = Some("Commit or discard your changes before reconnecting.".into());
            } else if self.databases.len() > 1 && !self.current_db.is_empty() {
                self.switch_db = Some(self.current_db.clone());
            } else {
                self.switch_db = Some(self.cfg.database.clone());
            }
        }
        if key(K::Disconnect) || key(K::ConnectionList) {
            self.request_disconnect();
        }
        if key(K::ProcessList) {
            match process_list_sql(&self.cfg) {
                Some(sql) => {
                    self.new_query(sql.to_string());
                    if let Some(Tab::Query(q)) = self.tabs.last_mut() {
                        q.title = "Processes".into();
                        q.run_now = true;
                    }
                }
                None => {
                    self.status = Some(format!(
                        "{} has no process list.",
                        self.cfg.engine().label()
                    ))
                }
            }
        }
        if key(K::OpenAnything) {
            self.quick = Some(Quick(super::palette::Palette::new(
                "Open a table, view, saved query or tab",
                self.anything(),
            )));
        }
        if key(K::OpenDatabase) {
            if self.databases.len() > 1 {
                let items = self
                    .databases
                    .iter()
                    .map(|d| super::palette::Item {
                        title: d.clone(),
                        detail: if *d == self.current_db {
                            "current".into()
                        } else {
                            String::new()
                        },
                        icon: Icon::Database,
                        value: Pick::Database(d.clone()),
                    })
                    .collect();
                self.quick = Some(Quick(super::palette::Palette::new(
                    "Open a database",
                    items,
                )));
            } else {
                self.status = Some("This connection has one database.".into());
            }
        }
        if key(K::OpenSqlFile) {
            super::pick::request(
                &ctx,
                egui::Id::unique("open-sql-file"),
                "Open SQL File",
                "",
                super::pick::Mode::Open(super::pick::query_files()),
            );
        }
        if key(K::ToggleSidebar) {
            self.show_sidebar = !self.show_sidebar;
        }
        if key(K::SearchSidebar) {
            self.show_sidebar = true;
            self.focus_search = true;
        }
        let data = key(K::DataView);
        let structure = key(K::StructureView);
        if data || structure {
            let db = self.db.clone();
            if let Some(Tab::Table(t)) = self
                .active
                .and_then(|id| self.tabs.iter_mut().find(|t| t.id() == id))
            {
                if structure {
                    t.view = View::Structure;
                    if t.structure_missing() {
                        t.load_structure(worker, &db);
                    }
                } else {
                    t.view = View::Data;
                }
            }
        }
        if key(K::Back) {
            self.go(true);
        }
        if key(K::Forward) {
            self.go(false);
        }

        if key(K::SplitPane) {
            self.toggle_split();
        }
        if (key(K::NextPane) || key(K::PreviousPane)) && self.split {
            self.focus_pane(1 - self.focused);
        }
        let ids = self.pane_tabs(self.focused);
        let next = key(K::NextTab);
        let prev = key(K::PreviousTab);
        if (next || prev) && !ids.is_empty() {
            let pos = self
                .active
                .and_then(|id| ids.iter().position(|t| *t == id))
                .unwrap_or(0);
            let n = ids.len();
            let new = if next {
                (pos + 1) % n
            } else {
                (pos + n - 1) % n
            };
            self.active = Some(ids[new]);
        }
        // Cmd+1 … Cmd+8 pick a tab, Cmd+9 the last one.
        const DIGITS: [Key; 9] = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        for (n, k) in DIGITS.iter().enumerate() {
            let hit = ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, *k))
            });
            if hit && !ids.is_empty() {
                let idx = if n == 8 { ids.len() - 1 } else { n };
                if let Some(t) = ids.get(idx) {
                    self.active = Some(*t);
                }
            }
        }
    }

    /// Remembers the tab that was left, for Back and Forward.
    fn track_history(&mut self) {
        if self.active == self.last_active {
            return;
        }
        if let Some(prev) = self.last_active {
            if !self.navigating {
                self.back.push(prev);
                self.forward.clear();
            }
        }
        self.navigating = false;
        self.last_active = self.active;
    }

    fn go(&mut self, back: bool) {
        let open: Vec<u64> = self.tabs.iter().map(Tab::id).collect();
        let (from, to) = if back {
            (&mut self.back, &mut self.forward)
        } else {
            (&mut self.forward, &mut self.back)
        };
        while let Some(id) = from.pop() {
            if open.contains(&id) && Some(id) != self.active {
                if let Some(cur) = self.active {
                    to.push(cur);
                }
                self.activate(id);
                self.last_active = self.active;
                return;
            }
        }
    }

    /// Tables, views, saved queries and open tabs for Open Anything.
    fn anything(&self) -> Vec<super::palette::Item<Pick>> {
        let mut items = Vec::new();
        for t in &self.tabs {
            items.push(super::palette::Item {
                title: t.title(),
                detail: "open tab".into(),
                icon: match t {
                    Tab::Table(_) => Icon::Table,
                    Tab::Query(_) => Icon::Query,
                    Tab::Diagram(_) => Icon::Diagram,
                },
                value: Pick::Tab(t.id()),
            });
        }
        for t in &self.tables {
            items.push(super::palette::Item {
                title: t.name.clone(),
                detail: match (&t.schema, t.is_view) {
                    (Some(s), true) => format!("view · {s}"),
                    (Some(s), false) => format!("table · {s}"),
                    (None, true) => "view".into(),
                    (None, false) => "table".into(),
                },
                icon: if t.is_view { Icon::View } else { Icon::Table },
                value: Pick::Table(t.clone()),
            });
        }
        for q in self.log.saved() {
            items.push(super::palette::Item {
                title: q.name.clone(),
                detail: "saved query".into(),
                icon: Icon::Bookmark,
                value: Pick::Saved(q.name.clone(), q.sql.clone()),
            });
        }
        items
    }

    fn quick_open(&mut self, ctx: &egui::Context, worker: &Worker) {
        let Some(Quick(palette)) = &mut self.quick else {
            return;
        };
        match palette.ui(ctx) {
            super::palette::Outcome::Open => {}
            super::palette::Outcome::Closed => self.quick = None,
            super::palette::Outcome::Picked(pick) => {
                self.quick = None;
                match pick {
                    Pick::Table(t) => self.open_table(&t, View::Data, worker),
                    Pick::Tab(id) => self.activate(id),
                    Pick::Saved(name, sql) => {
                        self.new_query(sql);
                        if let Some(Tab::Query(q)) = self.tabs.last_mut() {
                            q.title = name;
                        }
                    }
                    Pick::Database(d) if d == self.current_db => {}
                    Pick::Database(d) => {
                        if self.tabs.iter().any(|t| t.pending() > 0) {
                            self.status = Some(
                                "Commit or discard your changes before switching databases.".into(),
                            );
                        } else {
                            self.switch_db = Some(d);
                        }
                    }
                }
            }
        }
    }

    /// A .sql file picked with Cmd+O opens in a new query tab.
    fn open_file_result(&mut self, _ctx: &egui::Context) {
        let Some(Some(path)) = super::pick::take(egui::Id::unique("open-sql-file")) else {
            return;
        };
        match std::fs::read_to_string(&path) {
            Ok(sql) => {
                self.new_query(sql);
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if let Some(Tab::Query(q)) = self.tabs.last_mut() {
                    q.title = name;
                    q.file = Some(path);
                }
            }
            Err(e) => self.status = Some(format!("Could not open {path}: {e}")),
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let p = theme::pal(ui);
        let color = theme::tag_color(self.cfg.tag);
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
                    ui.label(theme::title(self.cfg.display_name(), 13.5));
                    ui.label(
                        RichText::new(format!(
                            "{} · {}",
                            self.version.split(" (").next().unwrap_or_default(),
                            self.cfg.summary()
                        ))
                        .size(12.0)
                        .color(p.secondary),
                    );
                    if self.cfg.safe_mode != SafeMode::Off {
                        theme::capsule(ui, Icon::Lock, self.cfg.safe_mode.label());
                    }
                    if self.db.is_exposed() {
                        ui.label(RichText::new("Not encrypted").size(12.0).color(p.red))
                            .on_hover_text(
                                "The server does not offer TLS, so the password and data can be \
                                 read on the way. Turn on TLS on the server, or use an SSH tunnel. \
                                 SSL mode Require refuses such connections.",
                            );
                    }
                    if self.databases.len() > 1 {
                        ui.add_space(4.0);
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        icons::paint(ui.painter(), r, Icon::Database, p.secondary);
                        let mut picked = None;
                        egui::ComboBox::from_id_salt("database-switcher")
                            .selected_text(&self.current_db)
                            .show_ui(ui, |ui| {
                                for d in &self.databases {
                                    if ui.selectable_label(*d == self.current_db, d).clicked() {
                                        picked = Some(d.clone());
                                    }
                                }
                            })
                            .response
                            .on_hover_text(super::keymap::tip(
                                "Switch database",
                                super::keymap::Action::OpenDatabase,
                            ));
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
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if theme::toolbar_button(ui, None, "Disconnect", true)
                            .on_hover_text(super::keymap::tip(
                                "Close this connection",
                                super::keymap::Action::Disconnect,
                            ))
                            .clicked()
                        {
                            self.request_disconnect();
                        }
                        if theme::toolbar_button(ui, Some(Icon::Query), "New Query", true)
                            .on_hover_text(super::keymap::tip(
                                "Open a SQL editor",
                                super::keymap::Action::NewQuery,
                            ))
                            .clicked()
                        {
                            self.new_query(String::new());
                        }
                        if theme::toolbar_button(ui, Some(Icon::Diagram), "Diagram", true)
                            .on_hover_text("The tables and the foreign keys between them")
                            .clicked()
                        {
                            self.open_diagram(worker);
                        }
                        let read_only = self.cfg.safe_mode == SafeMode::ReadOnly;
                        if theme::toolbar_button(ui, Some(Icon::Upload), "Restore", !read_only)
                            .on_hover_text(if read_only {
                                "Read-only connection"
                            } else {
                                "Restore a backup into this database"
                            })
                            .clicked()
                        {
                            if self.tabs.iter().any(|t| t.pending() > 0) {
                                self.status =
                                    Some("Commit or discard your changes before restoring.".into());
                            } else {
                                let d = RestoreDialog::new(self.cfg.clone(), &self.current_db);
                                self.open_dialog(Dialog::Restore(d));
                            }
                        }
                        if theme::toolbar_button(ui, Some(Icon::Download), "Back Up", true)
                            .on_hover_text("Save this database to a backup file")
                            .clicked()
                        {
                            let d = BackupDialog::new(self.cfg.clone(), &self.current_db);
                            self.open_dialog(Dialog::Backup(d));
                        }
                    });
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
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
                    let n = self.tables.len();
                    let noun = if n == 1 { "table" } else { "tables" };
                    ui.label(
                        RichText::new(format!("{n} {noun}"))
                            .small()
                            .color(p.secondary),
                    );
                    if let Some(s) = &self.status {
                        ui.label(RichText::new(s).small().color(p.text));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let label = if self.current_db.is_empty() {
                            "Connected"
                        } else {
                            self.current_db.as_str()
                        };
                        ui.label(RichText::new(label).small().color(p.secondary));
                        theme::dot(ui, p.green, 3.0);
                    });
                });
            });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let p = theme::pal(ui);
        let read_only = self.cfg.safe_mode == SafeMode::ReadOnly;
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            theme::section_title(ui, "Tables");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if theme::icon_button(
                    ui,
                    Icon::Reload,
                    &super::keymap::tip(
                        "Reload the table list",
                        super::keymap::Action::ReloadWorkspace,
                    ),
                )
                .clicked()
                {
                    self.load_tables(worker);
                }
                if !read_only && theme::icon_button(ui, Icon::Plus, "New table").clicked() {
                    self.open_dialog(Dialog::CreateTable(CreateTable::new(self.db.kind)));
                }
            });
        });
        ui.add_space(2.0);
        let search = theme::search_field(ui, &mut self.search, "Search");
        if std::mem::take(&mut self.focus_search) {
            search.request_focus();
        }
        ui.add_space(6.0);
        if self.tables_loading {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.spinner();
            });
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
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if visible.is_empty() && !self.tables_loading {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if self.tables.is_empty() {
                                "No tables"
                            } else {
                                "No results"
                            })
                            .color(p.tertiary),
                        );
                    });
                }
                let mut table_row = |ui: &mut egui::Ui, t: &TableInfo, indent: f32| {
                    let icon = if t.is_view { Icon::View } else { Icon::Table };
                    let selected = active_table.as_ref() == Some(&t.table_ref());
                    let resp = theme::sidebar_row(ui, icon, &t.name, selected, indent);
                    if resp.clicked() {
                        open = Some((t.clone(), View::Data));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Open Data").clicked() {
                            open = Some((t.clone(), View::Data));
                            ui.close();
                        }
                        if ui.button("Open Structure").clicked() {
                            open = Some((t.clone(), View::Structure));
                            ui.close();
                        }
                        if ui.button("Query in New Tab").clicked() {
                            query = Some(format!(
                                "SELECT * FROM {} LIMIT 100;",
                                t.table_ref().qualified(self.db.kind)
                            ));
                            ui.close();
                        }
                        if ui.button("Copy Name").clicked() {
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
                            ui.separator();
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
                        let what = if t.is_view { "View" } else { "Table" };
                        if !read_only
                            && ui
                                .button(RichText::new(format!("Drop {what}…")).color(p.red))
                                .clicked()
                        {
                            dialog = Some(Dialog::Sql {
                                title: format!("Drop {} {}?", what.to_lowercase(), t.name),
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
                        let id = ui.make_persistent_id(("schema", &name));
                        let default_open = matches!(name.as_str(), "public" | "main" | "dbo")
                            || !needle.is_empty();
                        let mut state =
                            egui::collapsing_header::CollapsingState::load_with_default_open(
                                ui.ctx(),
                                id,
                                default_open,
                            );
                        if !needle.is_empty() {
                            state.set_open(true);
                        }
                        let open_now = state.is_open();
                        let resp = theme::group_row(ui, &name, open_now);
                        if resp.clicked() {
                            state.toggle(ui);
                        }
                        state.store(ui.ctx());
                        if open_now {
                            for t in visible.iter().filter(|t| &t.schema == schema) {
                                table_row(ui, t, 12.0);
                            }
                        }
                        ui.add_space(4.0);
                    }
                } else {
                    for t in &visible {
                        table_row(ui, t, 0.0);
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

    /// Safari-style tabs: equal widths, the active tab merges into the
    /// content below, the close button shows on hover at the left.
    fn tab_strip(&mut self, ui: &mut egui::Ui, pane: usize) {
        let p = theme::pal(ui);
        let h = 30.0;
        let mut close = None;
        let mut activate = None;
        let mut move_other = None;
        let ids = self.pane_tabs(pane);
        let shown = self.active_of(pane);
        let focused = !self.split || pane == self.focused;
        let n = ids.len().max(1);
        let avail = ui.available_width();
        let w = (avail / n as f32).clamp(120.0, 240.0);
        let (strip, _) = ui.allocate_exact_size(egui::vec2(avail, h), egui::Sense::hover());
        let painter = ui.painter_at(strip);
        painter.rect_filled(strip, 0.0, p.chrome);
        painter.hline(
            strip.x_range(),
            strip.bottom() - 0.5,
            egui::Stroke::new(1.0, p.separator),
        );
        let scroll_id = ui.make_persistent_id(("tab-scroll", pane));
        let mut offset: f32 = ui.data(|d| d.get_temp(scroll_id)).unwrap_or(0.0);
        let total = w * ids.len() as f32;
        let max_off = (total - avail).max(0.0);
        if ui.rect_contains_pointer(strip) {
            let d = ui.input(|i| i.smooth_scroll_delta);
            offset -= d.x + d.y;
        }
        offset = offset.clamp(0.0, max_off);
        ui.data_mut(|d| d.insert_temp(scroll_id, offset));
        let in_pane = self.tabs.iter().filter(|t| ids.contains(&t.id()));
        for (i, tab) in in_pane.enumerate() {
            let id = tab.id();
            let selected = shown == Some(id);
            let rect = egui::Rect::from_min_size(
                egui::pos2(strip.left() + i as f32 * w - offset, strip.top()),
                egui::vec2(w, h),
            );
            if !rect.intersects(strip) {
                continue;
            }
            let resp = ui.interact(
                rect.intersect(strip),
                ui.scope_id().with(("tab", id)),
                egui::Sense::click(),
            );
            if selected {
                painter.rect_filled(rect, 0.0, p.content);
                // With two panes, the one that gets the keys is marked.
                if self.split && focused {
                    painter.hline(
                        rect.x_range(),
                        rect.top() + 1.0,
                        egui::Stroke::new(2.0, p.accent),
                    );
                }
                painter.vline(
                    rect.left(),
                    rect.y_range(),
                    egui::Stroke::new(1.0, p.separator),
                );
                painter.vline(
                    rect.right(),
                    rect.y_range(),
                    egui::Stroke::new(1.0, p.separator),
                );
            } else {
                if resp.hovered() {
                    painter.rect_filled(rect.shrink2(egui::vec2(0.0, 0.0)), 0.0, p.hover);
                }
                let next_selected = ids.get(i + 1).is_some_and(|t| shown == Some(*t));
                if !next_selected {
                    painter.vline(
                        rect.right(),
                        (rect.top() + 8.0)..=(rect.bottom() - 8.0),
                        egui::Stroke::new(1.0, p.separator),
                    );
                }
            }
            if resp.clicked() {
                activate = Some(id);
            }
            let split = self.split;
            resp.context_menu(|ui| {
                let label = if split {
                    "Move to Other Pane"
                } else {
                    "Open in Split Pane"
                };
                if ui.button(label).clicked() {
                    move_other = Some(id);
                    ui.close();
                }
                if ui.button("Close Tab").clicked() {
                    close = Some(id);
                    ui.close();
                }
            });
            if resp.middle_clicked() {
                close = Some(id);
            }
            // Title with icon, centred.
            let icon = match tab {
                Tab::Table(t) if t.is_view => Icon::View,
                Tab::Table(_) => Icon::Table,
                Tab::Query(q) if q.running => Icon::Clock,
                Tab::Query(_) => Icon::Query,
                Tab::Diagram(_) => Icon::Diagram,
            };
            let fg = if selected { p.text } else { p.secondary };
            let font = egui::FontId::proportional(12.5);
            let max_text = w - 64.0;
            let mut title = tab.title();
            let mut galley = painter.layout_no_wrap(title.clone(), font.clone(), fg);
            while galley.size().x > max_text && title.chars().count() > 2 {
                title.pop();
                let t = format!("{}…", title.trim_end());
                galley = painter.layout_no_wrap(t, font.clone(), fg);
            }
            let content_w = 18.0 + galley.size().x;
            let x0 = rect.center().x - content_w / 2.0;
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(x0 + 6.0, rect.center().y),
                egui::vec2(12.0, 12.0),
            );
            let icon_color = if selected && focused {
                p.accent
            } else {
                p.secondary
            };
            icons::paint(&painter, icon_rect, icon, icon_color);
            painter.galley(
                egui::pos2(x0 + 18.0, rect.center().y - galley.size().y / 2.0),
                galley,
                fg,
            );
            if tab.pending() > 0 {
                painter.circle_filled(
                    egui::pos2(rect.right() - 14.0, rect.center().y),
                    3.5,
                    p.orange,
                );
            }
            // Close button on hover.
            let close_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 15.0, rect.center().y),
                egui::vec2(18.0, 18.0),
            );
            let close_resp = ui.interact(
                close_rect.intersect(strip),
                ui.scope_id().with(("tab-close", id)),
                egui::Sense::click(),
            );
            let row_hovered = resp.hovered() || close_resp.hovered();
            if row_hovered {
                if close_resp.hovered() {
                    painter.rect_filled(close_rect, 4.0, p.hover);
                }
                icons::paint(&painter, close_rect.shrink(5.0), Icon::Close, p.secondary);
            }
            if close_resp
                .on_hover_text(super::keymap::tip(
                    "Close tab",
                    super::keymap::Action::CloseTab,
                ))
                .clicked()
            {
                close = Some(id);
            }
        }
        if let Some(id) = activate {
            self.activate(id);
        }
        if let Some(id) = move_other {
            self.move_to_other(id);
        }
        if let Some(id) = close {
            self.request_close(id);
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.add_space((ui.available_height() / 2.0 - 80.0).max(40.0));
        ui.vertical_centered(|ui| {
            let (r, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
            icons::paint(ui.painter(), r, Icon::Table, p.tertiary);
            ui.add_space(10.0);
            ui.label(theme::title("No Table Selected", 15.0).color(p.secondary));
            ui.add_space(2.0);
            ui.label(
                RichText::new("Choose a table in the sidebar, or write a query.").color(p.tertiary),
            );
            ui.add_space(12.0);
            if theme::button(ui, "New Query", true).clicked() {
                self.new_query(String::new());
            }
        });
    }

    fn closing_window(&mut self, ctx: &egui::Context) {
        let Some(closing) = self.closing else { return };
        let mut done = false;
        let modal = theme::modal(ctx, egui::Id::unique("discard-changes")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(theme::title("Discard unsaved changes?", 15.0));
            ui.add_space(4.0);
            ui.label(
                RichText::new(match closing {
                    Closing::Tab(_) => {
                        "This tab has edits that were not committed. They will be lost."
                    }
                    Closing::Disconnect => {
                        "Some tabs have edits that were not committed. They will be lost."
                    }
                })
                .color(theme::secondary(ui)),
            );
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::destructive_button(ui, "Discard", true).clicked() {
                    match closing {
                        Closing::Tab(id) => self.close_tab(id),
                        Closing::Disconnect => self.disconnected = true,
                    }
                    done = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    done = true;
                }
            });
        });
        if done || modal.should_close() {
            self.closing = None;
        }
    }
}

/// The query that lists running sessions, for Cmd+. (Process List).
fn process_list_sql(cfg: &ConnectionConfig) -> Option<&'static str> {
    use tablerustin::config::DbKind;
    Some(match cfg.kind {
        DbKind::Postgres => {
            "SELECT pid, usename AS user, datname AS database, client_addr, state, \
             now() - query_start AS running_for, query\nFROM pg_stat_activity\nORDER BY query_start;"
        }
        DbKind::MySql => "SHOW FULL PROCESSLIST;",
        DbKind::MsSql => {
            "SELECT session_id, login_name, host_name, status, DB_NAME(database_id) AS database_name, \
             last_request_start_time\nFROM sys.dm_exec_sessions\nWHERE is_user_process = 1;"
        }
        DbKind::ClickHouse => "SELECT query_id, user, elapsed, read_rows, memory_usage, query\nFROM system.processes;",
        DbKind::Snowflake => {
            "SELECT query_id, user_name, warehouse_name, execution_status, start_time, query_text\n\
             FROM TABLE(information_schema.query_history(result_limit => 100))\n\
             WHERE execution_status IN ('RUNNING', 'QUEUED', 'BLOCKED');"
        }
        _ => return None,
    })
}
