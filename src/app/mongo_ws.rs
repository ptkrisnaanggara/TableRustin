//! A MongoDB connection: collections in the sidebar, a document grid with
//! a document editor per collection, indexes, and shell tabs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, RichText};
use egui_extras::{Column, TableBuilder};
use mongodb::bson::{Bson, Document};
use tablerustin::config::{ConnectionConfig, SafeMode};
use tablerustin::mongo::{
    self, doc_to_shell, parse_document, to_shell, CollectionInfo, FindOptions, IndexInfo, Mongo,
    ShellOutput, PAGE_LIMIT,
};
use tablerustin::sql::Cell;

use super::icons::{self, Icon};
use super::{chrome, err_text, grid, theme, Event, Worker};

pub enum MongoEvent {
    Databases(Result<Vec<String>, String>),
    Collections {
        db: String,
        result: Result<Vec<CollectionInfo>, String>,
    },
    Page {
        tab: u64,
        req: u64,
        result: Result<(Vec<Document>, u64), String>,
    },
    Indexes {
        tab: u64,
        result: Result<Vec<IndexInfo>, String>,
    },
    Shell {
        tab: u64,
        result: Result<ShellOutput, String>,
        elapsed: Duration,
    },
    Wrote {
        tab: Option<u64>,
        result: Result<String, String>,
        op: Kind,
    },
}

/// A change made from the browser (not the shell).
#[derive(Clone, Debug)]
enum WriteOp {
    Replace {
        coll: String,
        id: Bson,
        doc: Document,
    },
    Insert {
        coll: String,
        doc: Document,
    },
    Delete {
        coll: String,
        ids: Vec<Bson>,
    },
    CreateIndex {
        coll: String,
        keys: Document,
        name: String,
        unique: bool,
    },
    DropIndex {
        coll: String,
        name: String,
    },
    CreateCollection(String),
    DropCollection(String),
    RenameCollection {
        from: String,
        to: String,
    },
}

/// What a finished write needs refreshed.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Documents,
    Indexes,
    Collections,
    Dropped(String),
    Renamed(String, String),
}

fn coll_ref(name: &str) -> String {
    let simple = name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    if simple {
        format!("db.{name}")
    } else {
        format!(
            "db.getCollection({})",
            to_shell(&Bson::String(name.into()), false)
        )
    }
}

impl WriteOp {
    /// The same change as shell text, shown before it runs.
    fn shell(&self) -> String {
        let d = |doc: &Document| to_shell(&Bson::Document(doc.clone()), false);
        match self {
            WriteOp::Replace { coll, id, doc } => format!(
                "{}.replaceOne({{ _id: {} }}, {})",
                coll_ref(coll),
                to_shell(id, false),
                d(doc)
            ),
            WriteOp::Insert { coll, doc } => format!("{}.insertOne({})", coll_ref(coll), d(doc)),
            WriteOp::Delete { coll, ids } => format!(
                "{}.deleteMany({{ _id: {{ $in: {} }} }})",
                coll_ref(coll),
                to_shell(&Bson::Array(ids.clone()), false)
            ),
            WriteOp::CreateIndex {
                coll,
                keys,
                name,
                unique,
            } => {
                let mut o = Document::new();
                if !name.trim().is_empty() {
                    o.insert("name", name.trim());
                }
                if *unique {
                    o.insert("unique", true);
                }
                format!("{}.createIndex({}, {})", coll_ref(coll), d(keys), d(&o))
            }
            WriteOp::DropIndex { coll, name } => {
                format!(
                    "{}.dropIndex({})",
                    coll_ref(coll),
                    to_shell(&Bson::String(name.clone()), false)
                )
            }
            WriteOp::CreateCollection(n) => {
                format!(
                    "db.createCollection({})",
                    to_shell(&Bson::String(n.clone()), false)
                )
            }
            WriteOp::DropCollection(n) => format!("{}.drop()", coll_ref(n)),
            WriteOp::RenameCollection { from, to } => format!(
                "db.adminCommand({{ renameCollection: \"<db>.{from}\", to: \"<db>.{to}\" }})"
            ),
        }
    }

    fn kind(&self) -> Kind {
        match self {
            WriteOp::Replace { .. } | WriteOp::Insert { .. } | WriteOp::Delete { .. } => {
                Kind::Documents
            }
            WriteOp::CreateIndex { .. } | WriteOp::DropIndex { .. } => Kind::Indexes,
            WriteOp::CreateCollection(_) => Kind::Collections,
            WriteOp::DropCollection(n) => Kind::Dropped(n.clone()),
            WriteOp::RenameCollection { from, to } => Kind::Renamed(from.clone(), to.clone()),
        }
    }

    async fn run(self, m: &Mongo, db: &str) -> anyhow::Result<String> {
        Ok(match self {
            WriteOp::Replace { coll, id, doc } => {
                m.replace(db, &coll, &id, doc).await?;
                "Saved the document.".into()
            }
            WriteOp::Insert { coll, doc } => {
                let id = m.insert(db, &coll, doc).await?;
                format!("Inserted a document with _id {}.", to_shell(&id, false))
            }
            WriteOp::Delete { coll, ids } => {
                let n = m.delete(db, &coll, &ids).await?;
                format!("Deleted {n} document{}.", if n == 1 { "" } else { "s" })
            }
            WriteOp::CreateIndex {
                coll,
                keys,
                name,
                unique,
            } => {
                let n = m.create_index(db, &coll, keys, Some(name), unique).await?;
                format!("Created index {n}.")
            }
            WriteOp::DropIndex { coll, name } => {
                m.drop_index(db, &coll, &name).await?;
                format!("Dropped index {name}.")
            }
            WriteOp::CreateCollection(n) => {
                m.create_collection(db, &n).await?;
                format!("Created collection {n}.")
            }
            WriteOp::DropCollection(n) => {
                m.drop_collection(db, &n).await?;
                format!("Dropped collection {n}.")
            }
            WriteOp::RenameCollection { from, to } => {
                m.rename_collection(db, &from, &to).await?;
                format!("Renamed {from} to {to}.")
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Documents,
    Indexes,
}

/// The document being edited at the side of the grid.
struct DocEditor {
    /// `None` for a new document.
    id: Option<Bson>,
    text: String,
    original: String,
    error: Option<String>,
}

struct CollTab {
    id: u64,
    name: String,
    is_view: bool,
    view: View,
    filter: String,
    sort: String,
    applied: FindOptions,
    filter_error: Option<String>,
    docs: Vec<Document>,
    columns: Vec<String>,
    rows: Vec<Vec<Cell>>,
    total: u64,
    loading: bool,
    req: u64,
    error: Option<String>,
    selected: Option<(usize, usize)>,
    editor: Option<DocEditor>,
    indexes: Vec<IndexInfo>,
    indexes_loading: bool,
    index_keys: String,
    index_name: String,
    index_unique: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum OutView {
    Table,
    Json,
}

struct ShellTab {
    id: u64,
    title: String,
    text: String,
    output: Option<ShellOutput>,
    columns: Vec<String>,
    rows: Vec<Vec<Cell>>,
    error: Option<String>,
    running: bool,
    elapsed: Duration,
    view: OutView,
    selected: Option<(usize, usize)>,
    json: String,
}

enum Tab {
    Coll(Box<CollTab>),
    Shell(Box<ShellTab>),
}

impl Tab {
    fn id(&self) -> u64 {
        match self {
            Tab::Coll(t) => t.id,
            Tab::Shell(t) => t.id,
        }
    }

    fn title(&self) -> &str {
        match self {
            Tab::Coll(t) => &t.name,
            Tab::Shell(t) => &t.title,
        }
    }
}

enum Sheet {
    NewCollection(String),
    Rename {
        from: String,
        text: String,
    },
    Drop(String),
    DeleteDocs {
        tab: u64,
        ids: Vec<Bson>,
    },
    /// A write waiting for "confirm writes" safe mode.
    Confirm {
        tab: Option<u64>,
        op: WriteOp,
    },
    ConfirmShell {
        tab: u64,
        text: String,
    },
}

pub struct MongoWorkspace {
    pub cfg: ConnectionConfig,
    pub db: Arc<Mongo>,
    version: String,
    databases: Vec<String>,
    current_db: String,
    collections: Vec<CollectionInfo>,
    collections_loading: bool,
    collections_error: Option<String>,
    search: String,
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
    shells_opened: usize,
    pub disconnected: bool,
    status: Option<String>,
    sheet: Option<Sheet>,
    sheet_error: Option<String>,
}

fn grid_rows(docs: &[Document]) -> (Vec<String>, Vec<Vec<Cell>>) {
    let columns = mongo::columns(docs);
    let rows = docs
        .iter()
        .map(|d| columns.iter().map(|c| mongo::cell(d, c)).collect())
        .collect();
    (columns, rows)
}

impl MongoWorkspace {
    pub fn new(cfg: ConnectionConfig, db: Arc<Mongo>, version: String, worker: &Worker) -> Self {
        let current_db = db.database.clone();
        let mut ws = Self {
            cfg,
            db,
            version,
            databases: Vec::new(),
            current_db,
            collections: Vec::new(),
            collections_loading: false,
            collections_error: None,
            search: String::new(),
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            shells_opened: 0,
            disconnected: false,
            status: None,
            sheet: None,
            sheet_error: None,
        };
        ws.load_collections(worker);
        let db = ws.db.clone();
        worker.spawn(async move {
            Event::Mongo(MongoEvent::Databases(
                db.databases().await.map_err(err_text),
            ))
        });
        ws
    }

    fn read_only(&self) -> bool {
        self.cfg.safe_mode == SafeMode::ReadOnly
    }

    fn load_collections(&mut self, worker: &Worker) {
        self.collections_loading = true;
        let db = self.db.clone();
        let name = self.current_db.clone();
        worker.spawn(async move {
            let result = db.collections(&name).await.map_err(err_text);
            Event::Mongo(MongoEvent::Collections { db: name, result })
        });
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id() == id)
    }

    fn open_collection(&mut self, info: &CollectionInfo, worker: &Worker) {
        if let Some(t) = self
            .tabs
            .iter()
            .find(|t| matches!(t, Tab::Coll(c) if c.name == info.name))
        {
            self.active = Some(t.id());
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let tab = CollTab {
            id,
            name: info.name.clone(),
            is_view: info.kind == "view",
            view: View::Documents,
            filter: String::new(),
            sort: String::new(),
            applied: FindOptions {
                filter: Document::new(),
                sort: None,
                skip: 0,
                limit: PAGE_LIMIT,
            },
            filter_error: None,
            docs: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            total: 0,
            loading: false,
            req: 0,
            error: None,
            selected: None,
            editor: None,
            indexes: Vec::new(),
            indexes_loading: false,
            index_keys: String::new(),
            index_name: String::new(),
            index_unique: false,
        };
        self.tabs.push(Tab::Coll(Box::new(tab)));
        self.active = Some(id);
        self.load_page(id, worker);
    }

    fn new_shell(&mut self, text: String) {
        self.shells_opened += 1;
        let id = self.next_id;
        self.next_id += 1;
        let title = if self.shells_opened == 1 {
            "Shell".to_string()
        } else {
            format!("Shell {}", self.shells_opened)
        };
        self.tabs.push(Tab::Shell(Box::new(ShellTab {
            id,
            title,
            text,
            output: None,
            columns: Vec::new(),
            rows: Vec::new(),
            error: None,
            running: false,
            elapsed: Duration::ZERO,
            view: OutView::Table,
            selected: None,
            json: String::new(),
        })));
        self.active = Some(id);
    }

    fn load_page(&mut self, id: u64, worker: &Worker) {
        let db = self.db.clone();
        let name = self.current_db.clone();
        let Some(Tab::Coll(t)) = self.tab_mut(id) else {
            return;
        };
        t.req += 1;
        t.loading = true;
        t.error = None;
        let req = t.req;
        let coll = t.name.clone();
        let opts = t.applied.clone();
        worker.spawn(async move {
            let result = db.find(&name, &coll, &opts).await.map_err(err_text);
            Event::Mongo(MongoEvent::Page {
                tab: id,
                req,
                result,
            })
        });
    }

    fn load_indexes(&mut self, id: u64, worker: &Worker) {
        let db = self.db.clone();
        let name = self.current_db.clone();
        let Some(Tab::Coll(t)) = self.tab_mut(id) else {
            return;
        };
        t.indexes_loading = true;
        let coll = t.name.clone();
        worker.spawn(async move {
            let result = db.indexes(&name, &coll).await.map_err(err_text);
            Event::Mongo(MongoEvent::Indexes { tab: id, result })
        });
    }

    fn write(&mut self, worker: &Worker, tab: Option<u64>, op: WriteOp) {
        match self.cfg.safe_mode {
            SafeMode::ReadOnly => self.status = Some("This connection is read-only.".into()),
            SafeMode::ConfirmWrites => {
                self.sheet = Some(Sheet::Confirm { tab, op });
                self.sheet_error = None;
            }
            SafeMode::Off => self.run_write(worker, tab, op),
        }
    }

    fn run_write(&mut self, worker: &Worker, tab: Option<u64>, op: WriteOp) {
        let db = self.db.clone();
        let name = self.current_db.clone();
        let kind = op.kind();
        worker.spawn(async move {
            let result = op.run(&db, &name).await.map_err(err_text);
            Event::Mongo(MongoEvent::Wrote {
                tab,
                result,
                op: kind,
            })
        });
    }

    fn run_shell(&mut self, id: u64, worker: &Worker, confirmed: bool) {
        let safe = self.cfg.safe_mode;
        let db = self.db.clone();
        let name = self.current_db.clone();
        let Some(Tab::Shell(t)) = self.tab_mut(id) else {
            return;
        };
        let text = t.text.trim().to_string();
        if text.is_empty() || t.running {
            return;
        }
        let writes = !mongo::is_read_only(&text);
        if writes && safe == SafeMode::ReadOnly {
            t.error = Some("This connection is read-only: the command was not run.".into());
            return;
        }
        if writes && safe == SafeMode::ConfirmWrites && !confirmed {
            self.sheet = Some(Sheet::ConfirmShell { tab: id, text });
            return;
        }
        t.running = true;
        t.error = None;
        worker.spawn(async move {
            let start = Instant::now();
            let result = db.shell(&name, &text).await.map_err(err_text);
            Event::Mongo(MongoEvent::Shell {
                tab: id,
                result,
                elapsed: start.elapsed(),
            })
        });
    }

    pub fn handle_event(&mut self, event: MongoEvent, worker: &Worker) {
        match event {
            MongoEvent::Databases(Ok(list)) => self.databases = list,
            MongoEvent::Databases(Err(_)) => {}
            MongoEvent::Collections { db, result } => {
                if db != self.current_db {
                    return;
                }
                self.collections_loading = false;
                match result {
                    Ok(c) => {
                        self.collections = c;
                        self.collections_error = None;
                    }
                    Err(e) => self.collections_error = Some(e),
                }
            }
            MongoEvent::Page { tab, req, result } => {
                let Some(Tab::Coll(t)) = self.tab_mut(tab) else {
                    return;
                };
                if req != t.req {
                    return;
                }
                t.loading = false;
                match result {
                    Ok((docs, total)) => {
                        let (columns, rows) = grid_rows(&docs);
                        // Keep the selection on the same document if it is still shown.
                        let selected_id = t
                            .selected
                            .and_then(|(r, _)| t.docs.get(r))
                            .and_then(|d| d.get("_id").cloned());
                        t.selected = selected_id.and_then(|id| {
                            docs.iter()
                                .position(|d| d.get("_id") == Some(&id))
                                .map(|r| (r, 0))
                        });
                        if t.selected.is_none() && t.editor.as_ref().is_some_and(|e| e.id.is_some())
                        {
                            t.editor = None;
                        }
                        // Show the saved document as the server has it now.
                        if let (Some((r, _)), Some(ed)) = (t.selected, t.editor.as_mut()) {
                            if ed.text == ed.original && ed.id.is_some() {
                                ed.text = doc_to_shell(&docs[r]);
                                ed.original = ed.text.clone();
                            }
                        }
                        t.columns = columns;
                        t.rows = rows;
                        t.docs = docs;
                        t.total = total;
                    }
                    Err(e) => t.error = Some(e),
                }
            }
            MongoEvent::Indexes { tab, result } => {
                let Some(Tab::Coll(t)) = self.tab_mut(tab) else {
                    return;
                };
                t.indexes_loading = false;
                match result {
                    Ok(i) => t.indexes = i,
                    Err(e) => t.error = Some(e),
                }
            }
            MongoEvent::Shell {
                tab,
                result,
                elapsed,
            } => {
                let Some(Tab::Shell(t)) = self.tab_mut(tab) else {
                    return;
                };
                t.running = false;
                t.elapsed = elapsed;
                t.selected = None;
                match result {
                    Ok(out) => {
                        let (columns, rows) = grid_rows(&out.docs);
                        t.columns = columns;
                        t.rows = rows;
                        t.json = out
                            .docs
                            .iter()
                            .map(doc_to_shell)
                            .collect::<Vec<_>>()
                            .join("\n");
                        t.output = Some(out);
                        t.error = None;
                        // The shell may have changed collections.
                        self.load_collections(worker);
                    }
                    Err(e) => {
                        t.error = Some(e);
                        t.output = None;
                    }
                }
            }
            MongoEvent::Wrote { tab, result, op } => match result {
                Ok(msg) => {
                    self.status = Some(msg);
                    self.sheet = None;
                    self.sheet_error = None;
                    match op {
                        Kind::Documents => {
                            if let Some(id) = tab {
                                if let Some(Tab::Coll(t)) = self.tab_mut(id) {
                                    if t.editor.as_ref().is_some_and(|e| e.id.is_none()) {
                                        t.editor = None;
                                    } else if let Some(e) = &mut t.editor {
                                        e.original = e.text.clone();
                                    }
                                }
                                self.load_page(id, worker);
                            }
                        }
                        Kind::Indexes => {
                            if let Some(id) = tab {
                                if let Some(Tab::Coll(t)) = self.tab_mut(id) {
                                    t.index_keys.clear();
                                    t.index_name.clear();
                                    t.index_unique = false;
                                }
                                self.load_indexes(id, worker);
                            }
                        }
                        Kind::Collections => self.load_collections(worker),
                        Kind::Dropped(name) => {
                            self.close_collection_tabs(&name);
                            self.load_collections(worker);
                        }
                        Kind::Renamed(from, to) => {
                            for t in &mut self.tabs {
                                if let Tab::Coll(c) = t {
                                    if c.name == from {
                                        c.name = to.clone();
                                    }
                                }
                            }
                            self.load_collections(worker);
                        }
                    }
                }
                Err(e) => {
                    if self.sheet.is_some() {
                        self.sheet_error = Some(e);
                    } else {
                        let editor = tab.and_then(|id| match self.tab_mut(id) {
                            Some(Tab::Coll(t)) if op == Kind::Documents => t.editor.as_mut(),
                            _ => None,
                        });
                        match editor {
                            Some(ed) => ed.error = Some(e),
                            None => self.status = Some(e),
                        }
                    }
                }
            },
        }
    }

    fn close_collection_tabs(&mut self, name: &str) {
        self.tabs
            .retain(|t| !matches!(t, Tab::Coll(c) if c.name == name));
        if self
            .active
            .is_some_and(|a| !self.tabs.iter().any(|t| t.id() == a))
        {
            self.active = self.tabs.last().map(|t| t.id());
        }
    }

    fn close_tab(&mut self, id: u64) {
        let pos = self.tabs.iter().position(|t| t.id() == id);
        self.tabs.retain(|t| t.id() != id);
        if self.active == Some(id) {
            self.active = pos
                .and_then(|p| self.tabs.get(p.min(self.tabs.len().saturating_sub(1))))
                .map(|t| t.id());
        }
    }

    fn switch_database(&mut self, name: String, worker: &Worker) {
        self.current_db = name;
        self.tabs.clear();
        self.active = None;
        self.collections.clear();
        self.load_collections(worker);
    }

    /// Whether a document was edited and not saved.
    pub fn unsaved(&self) -> bool {
        self.tabs.iter().any(|t| match t {
            Tab::Coll(t) => t.editor.as_ref().is_some_and(|e| e.text != e.original),
            Tab::Shell(_) => false,
        })
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        self.shortcuts(ui, worker);
        self.top_bar(ui, worker);
        let n = self.collections.len();
        chrome::status_bar(
            ui,
            &format!("{n} collection{}", if n == 1 { "" } else { "s" }),
            self.status.as_deref(),
            &self.current_db,
        );
        let p = theme::pal(ui);
        egui::Panel::left("collections")
            .frame(
                egui::Frame::new()
                    .fill(p.sidebar)
                    .inner_margin(egui::Margin::symmetric(8, 8)),
            )
            .resizable(true)
            .default_size(240.0)
            .size_range(160.0..=480.0)
            .show(ui, |ui| self.sidebar(ui, worker));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.content))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if !self.tabs.is_empty() {
                    self.tab_strip(ui);
                }
                ui.spacing_mut().item_spacing.y = 6.0;
                let read_only = self.read_only();
                let mut action = None;
                match self
                    .active
                    .and_then(|id| self.tabs.iter_mut().find(|t| t.id() == id))
                {
                    Some(Tab::Coll(t)) => action = coll_ui(ui, t, read_only),
                    Some(Tab::Shell(t)) => action = shell_ui(ui, t),
                    None => {
                        chrome::empty_state(
                            ui,
                            Icon::Table,
                            "No Collection Selected",
                            "Choose a collection in the sidebar, or open a shell.",
                        );
                        ui.vertical_centered(|ui| {
                            ui.add_space(12.0);
                            if theme::button(ui, "New Shell", true).clicked() {
                                action = Some(Action::NewShell);
                            }
                        });
                    }
                }
                if let Some(a) = action {
                    self.act(a, worker);
                }
            });
        self.sheets(ui.ctx(), worker);
    }

    fn act(&mut self, action: Action, worker: &Worker) {
        let Some(id) = self.active else {
            if let Action::NewShell = action {
                self.new_shell(String::new());
            }
            return;
        };
        match action {
            Action::NewShell => self.new_shell(String::new()),
            Action::Reload => self.load_page(id, worker),
            Action::ReloadIndexes => self.load_indexes(id, worker),
            Action::Write(op) => self.write(worker, Some(id), op),
            Action::AskDelete(ids) => {
                self.sheet = Some(Sheet::DeleteDocs { tab: id, ids });
                self.sheet_error = None;
            }
            Action::RunShell => self.run_shell(id, worker, false),
        }
    }

    fn shortcuts(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        use super::keymap::{pressed, Action as K};
        if self.sheet.is_some() {
            return;
        }
        if ui.input_mut(|i| pressed(i, K::NewQuery) || pressed(i, K::NewTab)) {
            self.new_shell(String::new());
        }
        if ui.input_mut(|i| pressed(i, K::Disconnect) || pressed(i, K::ConnectionList)) {
            self.disconnected = true;
        }
        if ui.input_mut(|i| pressed(i, K::CloseTab)) {
            if let Some(id) = self.active {
                self.close_tab(id);
            }
        }
        let refresh = ui.input_mut(|i| pressed(i, K::ReloadWorkspace) || pressed(i, K::ReloadTab));
        if refresh {
            match self
                .active
                .and_then(|id| self.tabs.iter().find(|t| t.id() == id))
            {
                Some(Tab::Coll(t)) => {
                    let (id, view) = (t.id, t.view);
                    if view == View::Indexes {
                        self.load_indexes(id, worker);
                    } else {
                        self.load_page(id, worker);
                    }
                }
                _ => self.load_collections(worker),
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let current = self.current_db.clone();
        let databases = self.databases.clone();
        let mut picked = None;
        let mut disconnect = false;
        let mut shell = false;
        chrome::top_bar(
            ui,
            &self.cfg,
            &self.version,
            |ui| {
                if databases.len() > 1 {
                    chrome::database_icon(ui);
                    egui::ComboBox::from_id_salt("mongo-db")
                        .selected_text(&current)
                        .show_ui(ui, |ui| {
                            for d in &databases {
                                if ui.selectable_label(*d == current, d).clicked() {
                                    picked = Some(d.clone());
                                }
                            }
                        })
                        .response
                        .on_hover_text("Switch database");
                }
            },
            |ui| {
                if theme::toolbar_button(ui, None, "Disconnect", true)
                    .on_hover_text("Close this connection")
                    .clicked()
                {
                    disconnect = true;
                }
                if theme::toolbar_button(ui, Some(Icon::Query), "New Shell", true)
                    .on_hover_text(super::keymap::tip(
                        "Open a MongoDB shell",
                        super::keymap::Action::NewQuery,
                    ))
                    .clicked()
                {
                    shell = true;
                }
            },
        );
        if disconnect {
            self.disconnected = true;
        }
        if shell {
            self.new_shell(String::new());
        }
        if let Some(d) = picked.filter(|d| *d != current) {
            self.switch_database(d, worker);
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let p = theme::pal(ui);
        let read_only = self.read_only();
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            theme::section_title(ui, "Collections");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if theme::icon_button(
                    ui,
                    Icon::Reload,
                    &super::keymap::tip(
                        "Reload the collections",
                        super::keymap::Action::ReloadWorkspace,
                    ),
                )
                .clicked()
                {
                    self.load_collections(worker);
                }
                if !read_only && theme::icon_button(ui, Icon::Plus, "New collection").clicked() {
                    self.sheet = Some(Sheet::NewCollection(String::new()));
                    self.sheet_error = None;
                }
            });
        });
        ui.add_space(4.0);
        theme::search_field(ui, &mut self.search, "Search");
        ui.add_space(6.0);
        if let Some(e) = &self.collections_error {
            ui.label(RichText::new(e).color(theme::error_color(ui)).size(12.0));
        }
        let needle = self.search.to_lowercase();
        let active_name = self
            .active
            .and_then(|id| self.tabs.iter().find(|t| t.id() == id))
            .and_then(|t| match t {
                Tab::Coll(c) => Some(c.name.clone()),
                _ => None,
            });
        let mut open = None;
        let mut sheet = None;
        let mut shell = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for c in &self.collections {
                    if !needle.is_empty() && !c.name.to_lowercase().contains(&needle) {
                        continue;
                    }
                    let icon = if c.kind == "view" {
                        Icon::View
                    } else {
                        Icon::Table
                    };
                    let selected = active_name.as_deref() == Some(c.name.as_str());
                    let resp = theme::sidebar_row(ui, icon, &c.name, selected, 0.0);
                    if resp.clicked() {
                        open = Some(c.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Open").clicked() {
                            open = Some(c.clone());
                            ui.close();
                        }
                        if ui.button("Query in Shell").clicked() {
                            shell = Some(format!("{}.find({{}})", coll_ref(&c.name)));
                            ui.close();
                        }
                        if ui.button("Copy Name").clicked() {
                            ui.ctx().copy_text(c.name.clone());
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add_enabled(!read_only, egui::Button::new("Rename…"))
                            .clicked()
                        {
                            sheet = Some(Sheet::Rename {
                                from: c.name.clone(),
                                text: c.name.clone(),
                            });
                            ui.close();
                        }
                        if ui
                            .add_enabled(!read_only, egui::Button::new("Drop…"))
                            .clicked()
                        {
                            sheet = Some(Sheet::Drop(c.name.clone()));
                            ui.close();
                        }
                    });
                }
                if self.collections_loading && self.collections.is_empty() {
                    ui.add_space(8.0);
                    ui.spinner();
                } else if self.collections.is_empty() && self.collections_error.is_none() {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("No collections yet.").color(p.tertiary));
                    });
                }
            });
        if let Some(c) = open {
            self.open_collection(&c, worker);
        }
        if let Some(text) = shell {
            self.new_shell(text);
        }
        if let Some(s) = sheet {
            self.sheet = Some(s);
            self.sheet_error = None;
        }
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        let h = 30.0;
        let mut close = None;
        let mut activate = None;
        let avail = ui.available_width();
        let w = (avail / self.tabs.len().max(1) as f32).clamp(110.0, 220.0);
        let (strip, _) = ui.allocate_exact_size(egui::vec2(avail, h), egui::Sense::hover());
        let painter = ui.painter_at(strip);
        painter.rect_filled(strip, 0.0, p.chrome);
        painter.hline(
            strip.x_range(),
            strip.bottom() - 0.5,
            egui::Stroke::new(1.0, p.separator),
        );
        for (i, tab) in self.tabs.iter().enumerate() {
            let id = tab.id();
            let selected = self.active == Some(id);
            let rect = egui::Rect::from_min_size(
                egui::pos2(strip.left() + i as f32 * w, strip.top()),
                egui::vec2(w, h),
            );
            if !rect.intersects(strip) {
                continue;
            }
            let resp = ui.interact(
                rect.intersect(strip),
                ui.scope_id().with(("mtab", id)),
                egui::Sense::click(),
            );
            if selected {
                painter.rect_filled(rect, 0.0, p.content);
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
                    painter.rect_filled(rect, 0.0, p.hover);
                }
                painter.vline(
                    rect.right(),
                    (rect.top() + 8.0)..=(rect.bottom() - 8.0),
                    egui::Stroke::new(1.0, p.separator),
                );
            }
            if resp.clicked() {
                activate = Some(id);
            }
            if resp.middle_clicked() {
                close = Some(id);
            }
            let icon = match tab {
                Tab::Coll(c) if c.is_view => Icon::View,
                Tab::Coll(_) => Icon::Table,
                Tab::Shell(s) if s.running => Icon::Clock,
                Tab::Shell(_) => Icon::Query,
            };
            let fg = if selected { p.text } else { p.secondary };
            let font = egui::FontId::proportional(12.5);
            let mut title = tab.title().to_string();
            let mut galley = painter.layout_no_wrap(title.clone(), font.clone(), fg);
            while galley.size().x > w - 64.0 && title.chars().count() > 2 {
                title.pop();
                galley = painter.layout_no_wrap(format!("{}…", title.trim_end()), font.clone(), fg);
            }
            let x0 = rect.center().x - (18.0 + galley.size().x) / 2.0;
            icons::paint(
                &painter,
                egui::Rect::from_center_size(
                    egui::pos2(x0 + 6.0, rect.center().y),
                    egui::vec2(12.0, 12.0),
                ),
                icon,
                if selected { p.accent } else { p.secondary },
            );
            painter.galley(
                egui::pos2(x0 + 18.0, rect.center().y - galley.size().y / 2.0),
                galley,
                fg,
            );
            let close_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 15.0, rect.center().y),
                egui::vec2(18.0, 18.0),
            );
            let close_resp = ui.interact(
                close_rect.intersect(strip),
                ui.scope_id().with(("mtab-close", id)),
                egui::Sense::click(),
            );
            if resp.hovered() || close_resp.hovered() {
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
            self.active = Some(id);
        }
        if let Some(id) = close {
            self.close_tab(id);
        }
    }

    fn sheets(&mut self, ctx: &egui::Context, worker: &Worker) {
        let Some(sheet) = &mut self.sheet else { return };
        let error = self.sheet_error.clone();
        #[allow(clippy::large_enum_variant)]
        enum Out {
            Close,
            Error(String),
            Write(Option<u64>, WriteOp, bool),
            Shell(u64),
        }
        let mut out = None;
        match sheet {
            Sheet::NewCollection(text) => {
                if let Some(a) = chrome::prompt(
                    ctx,
                    "mongo-new-coll",
                    "New Collection",
                    "",
                    "Name",
                    text,
                    "orders",
                    "Create",
                    error.as_deref(),
                ) {
                    out = Some(match a {
                        None => Out::Close,
                        Some(t) if t.trim().is_empty() => {
                            Out::Error("Give the collection a name.".into())
                        }
                        Some(t) => {
                            Out::Write(None, WriteOp::CreateCollection(t.trim().into()), false)
                        }
                    });
                }
            }
            Sheet::Rename { from, text } => {
                let title = format!("Rename {from}");
                if let Some(a) = chrome::prompt(
                    ctx,
                    "mongo-rename",
                    &title,
                    "",
                    "New name",
                    text,
                    "",
                    "Rename",
                    error.as_deref(),
                ) {
                    out = Some(match a {
                        None => Out::Close,
                        Some(t) if t.trim() == from.as_str() => Out::Close,
                        Some(t) => Out::Write(
                            None,
                            WriteOp::RenameCollection {
                                from: from.clone(),
                                to: t.trim().into(),
                            },
                            false,
                        ),
                    });
                }
            }
            Sheet::Drop(name) => {
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "mongo-drop",
                    &format!("Drop {name}?"),
                    "The collection, its documents and its indexes are deleted. This cannot be undone.",
                    None,
                    "Drop",
                    true,
                ) {
                    out = Some(if yes {
                        Out::Write(None, WriteOp::DropCollection(name.clone()), true)
                    } else {
                        Out::Close
                    });
                }
            }
            Sheet::DeleteDocs { tab, ids } => {
                let n = ids.len();
                let coll = self
                    .tabs
                    .iter()
                    .find_map(|t| match t {
                        Tab::Coll(c) if c.id == *tab => Some(c.name.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "mongo-delete-docs",
                    &format!("Delete {n} document{}?", if n == 1 { "" } else { "s" }),
                    "This cannot be undone.",
                    None,
                    "Delete",
                    true,
                ) {
                    out = Some(if yes {
                        Out::Write(
                            Some(*tab),
                            WriteOp::Delete {
                                coll,
                                ids: ids.clone(),
                            },
                            true,
                        )
                    } else {
                        Out::Close
                    });
                }
            }
            Sheet::Confirm { tab, op } => {
                let code = op.shell();
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "mongo-confirm",
                    "Make this change?",
                    "This connection asks before changing data.",
                    Some(&code),
                    "Run",
                    false,
                ) {
                    out = Some(if yes {
                        Out::Write(*tab, op.clone(), true)
                    } else {
                        Out::Close
                    });
                }
            }
            Sheet::ConfirmShell { tab, text } => {
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "mongo-confirm-shell",
                    "Run this command?",
                    "It changes data, and this connection asks first.",
                    Some(text),
                    "Run",
                    false,
                ) {
                    out = Some(if yes { Out::Shell(*tab) } else { Out::Close });
                }
            }
        }
        match out {
            None => {}
            Some(Out::Close) => {
                self.sheet = None;
                self.sheet_error = None;
            }
            Some(Out::Error(e)) => self.sheet_error = Some(e),
            Some(Out::Write(tab, op, confirmed)) => {
                if confirmed {
                    self.sheet = None;
                    self.run_write(worker, tab, op);
                } else if self.cfg.safe_mode == SafeMode::Off {
                    // The sheet stays up until the change succeeds.
                    self.run_write(worker, tab, op);
                } else {
                    self.sheet = None;
                    self.write(worker, tab, op);
                }
            }
            Some(Out::Shell(id)) => {
                self.sheet = None;
                self.run_shell(id, worker, true);
            }
        }
    }
}

/// What a tab asks the workspace to do.
enum Action {
    NewShell,
    Reload,
    ReloadIndexes,
    Write(WriteOp),
    AskDelete(Vec<Bson>),
    RunShell,
}

fn coll_ui(ui: &mut egui::Ui, t: &mut CollTab, read_only: bool) -> Option<Action> {
    let p = theme::pal(ui);
    let mut action = None;
    // Toolbar.
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let before = t.view;
                theme::segmented(
                    ui,
                    &mut t.view,
                    &[(View::Documents, "Documents"), (View::Indexes, "Indexes")],
                );
                if t.view != before && t.view == View::Indexes {
                    action = Some(Action::ReloadIndexes);
                }
                if t.view == View::Documents {
                    ui.add_space(8.0);
                    let mut apply = false;
                    let w = ((ui.available_width() - 300.0) * 0.6).max(140.0);
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut t.filter)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("Filter, e.g. { age: { $gt: 30 } }")
                            .desired_width(w),
                    );
                    apply |= r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut t.sort)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("Sort, e.g. { name: 1 }")
                            .desired_width((w * 0.5).max(100.0)),
                    );
                    apply |= r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if theme::button(ui, "Apply", true).clicked() {
                        apply = true;
                    }
                    if apply {
                        match (parse_document(&t.filter), parse_document(&t.sort)) {
                            (Ok(f), Ok(s)) => {
                                t.applied.filter = f;
                                t.applied.sort = (!s.is_empty()).then_some(s);
                                t.applied.skip = 0;
                                t.filter_error = None;
                                action = Some(Action::Reload);
                            }
                            (Err(e), _) => {
                                t.filter_error = Some(format!("Filter: {}", err_text(e)))
                            }
                            (_, Err(e)) => t.filter_error = Some(format!("Sort: {}", err_text(e))),
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if t.view == View::Indexes {
                        if theme::icon_button(
                            ui,
                            Icon::Reload,
                            &super::keymap::tip("Reload", super::keymap::Action::ReloadWorkspace),
                        )
                        .clicked()
                        {
                            action = Some(Action::ReloadIndexes);
                        }
                        return;
                    }
                    if theme::icon_button(
                        ui,
                        Icon::Reload,
                        &super::keymap::tip("Reload", super::keymap::Action::ReloadWorkspace),
                    )
                    .clicked()
                    {
                        action = Some(Action::Reload);
                    }
                    let last = t.applied.skip + t.docs.len() as u64;
                    let next = last < t.total;
                    if ui
                        .add_enabled_ui(next, |ui| {
                            theme::icon_button(ui, Icon::ChevronRight, "Next page")
                        })
                        .inner
                        .clicked()
                    {
                        t.applied.skip += PAGE_LIMIT;
                        action = Some(Action::Reload);
                    }
                    if ui
                        .add_enabled_ui(t.applied.skip > 0, |ui| {
                            theme::icon_button(ui, Icon::ChevronLeft, "Previous page")
                        })
                        .inner
                        .clicked()
                    {
                        t.applied.skip = t.applied.skip.saturating_sub(PAGE_LIMIT);
                        action = Some(Action::Reload);
                    }
                    let range = if t.docs.is_empty() {
                        format!("0 of {}", t.total)
                    } else {
                        format!("{}–{} of {}", t.applied.skip + 1, last, t.total)
                    };
                    ui.label(RichText::new(range).size(12.0).color(p.secondary));
                    ui.add_space(6.0);
                    let can_edit = !read_only && !t.is_view;
                    let sel_id = t
                        .selected
                        .and_then(|(r, _)| t.docs.get(r))
                        .and_then(|d| d.get("_id").cloned());
                    if theme::icon_button(ui, Icon::Trash, "Delete the selected document").clicked()
                        && can_edit
                    {
                        if let Some(id) = sel_id {
                            action = Some(Action::AskDelete(vec![id]));
                        }
                    }
                    if theme::toolbar_button(ui, Some(Icon::Plus), "Insert", can_edit)
                        .on_hover_text("Insert a new document")
                        .clicked()
                    {
                        t.selected = None;
                        let text = "{\n  \n}".to_string();
                        t.editor = Some(DocEditor {
                            id: None,
                            original: text.clone(),
                            text,
                            error: None,
                        });
                    }
                });
            });
            if let Some(e) = &t.filter_error {
                ui.label(RichText::new(e).size(12.0).color(theme::error_color(ui)));
            }
        });
    theme::hairline(ui);
    if t.view == View::Indexes {
        if let Some(a) = indexes_ui(ui, t, read_only) {
            action = Some(a);
        }
        return action;
    }
    if let Some(e) = &t.error {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(e).color(theme::error_color(ui)));
        });
    }
    // The document editor on the right.
    if t.editor.is_some() {
        egui::Panel::right("mongo-doc-editor")
            .frame(
                egui::Frame::new()
                    .fill(p.chrome)
                    .inner_margin(egui::Margin::symmetric(12, 10)),
            )
            .resizable(true)
            .default_size(400.0)
            .size_range(260.0..=900.0)
            .show(ui, |ui| {
                if let Some(a) = editor_ui(ui, t, read_only) {
                    action = Some(a);
                }
            });
    }
    if t.loading && t.docs.is_empty() {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| ui.spinner());
        return action;
    }
    if t.docs.is_empty() && t.error.is_none() {
        chrome::empty_state(
            ui,
            Icon::Rows,
            "No Documents",
            if t.applied.filter.is_empty() {
                "This collection is empty."
            } else {
                "No documents match the filter."
            },
        );
        return action;
    }
    let before = t.selected.map(|(r, _)| r);
    egui::ScrollArea::horizontal()
        .id_salt(("mongo-grid-scroll", t.id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            grid::result_grid(
                ui,
                egui::Id::unique(("mongo-grid", t.id)),
                &t.columns,
                &t.rows,
                &mut t.selected,
            );
        });
    let after = t.selected.map(|(r, _)| r);
    if after != before {
        if let Some(d) = after.and_then(|r| t.docs.get(r)) {
            let text = doc_to_shell(d);
            t.editor = Some(DocEditor {
                id: d.get("_id").cloned(),
                original: text.clone(),
                text,
                error: None,
            });
        }
    }
    action
}

fn editor_ui(ui: &mut egui::Ui, t: &mut CollTab, read_only: bool) -> Option<Action> {
    let p = theme::pal(ui);
    let mut action = None;
    let can_edit = !read_only && !t.is_view;
    let coll = t.name.clone();
    let mut close = false;
    let Some(ed) = &mut t.editor else { return None };
    let dirty = ed.text != ed.original;
    ui.horizontal(|ui| {
        ui.label(theme::title(
            if ed.id.is_none() {
                "New Document"
            } else {
                "Document"
            },
            13.5,
        ));
        if dirty {
            theme::dot(ui, p.orange, 3.5);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if theme::icon_button(ui, Icon::Close, "Close").clicked() {
                close = true;
            }
            if theme::icon_button(ui, Icon::Rows, "Copy the document").clicked() {
                ui.ctx().copy_text(ed.text.clone());
            }
        });
    });
    ui.add_space(6.0);
    let save = ui.input_mut(|i| super::keymap::pressed(i, super::keymap::Action::Commit));
    let mut do_save = save && dirty && can_edit;
    // Leave room for the buttons and, when there is one, a few lines of error.
    let footer_h = if ed.error.is_some() { 120.0 } else { 64.0 };
    egui::Frame::new()
        .fill(p.field)
        .stroke(egui::Stroke::new(1.0, p.separator))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - footer_h).max(80.0))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_enabled(
                        can_edit,
                        egui::TextEdit::multiline(&mut ed.text)
                            .code_editor()
                            .frame(egui::Frame::NONE)
                            .desired_width(f32::INFINITY)
                            .desired_rows(24),
                    );
                });
        });
    if let Some(e) = &ed.error {
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(e).size(12.0).color(theme::error_color(ui))).wrap());
    }
    theme::dialog_buttons(ui, |ui| {
        let label = if ed.id.is_none() { "Insert" } else { "Save" };
        if theme::primary_button(ui, label, dirty && can_edit)
            .on_hover_text(super::keymap::shortcut(super::keymap::Action::Commit))
            .clicked()
        {
            do_save = true;
        }
        if theme::button(ui, "Revert", dirty).clicked() {
            ed.text = ed.original.clone();
            ed.error = None;
        }
        if let Some(id) = ed.id.clone() {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if theme::button(ui, "Delete…", can_edit).clicked() {
                    action = Some(Action::AskDelete(vec![id.clone()]));
                }
                if theme::button(ui, "Duplicate", can_edit)
                    .on_hover_text("Insert a copy with a new _id")
                    .clicked()
                {
                    if let Ok(mut d) = parse_document(&ed.text) {
                        d.remove("_id");
                        let text = doc_to_shell(&d);
                        *ed = DocEditor {
                            id: None,
                            original: String::new(),
                            text,
                            error: None,
                        };
                    }
                }
            });
        }
    });
    if do_save {
        match parse_document(&ed.text) {
            Ok(doc) => {
                ed.error = None;
                action = Some(Action::Write(match ed.id.clone() {
                    Some(id) => WriteOp::Replace { coll, id, doc },
                    None => WriteOp::Insert { coll, doc },
                }));
            }
            Err(e) => ed.error = Some(err_text(e)),
        }
    }
    if close {
        t.editor = None;
        t.selected = None;
    }
    action
}

fn indexes_ui(ui: &mut egui::Ui, t: &mut CollTab, read_only: bool) -> Option<Action> {
    let p = theme::pal(ui);
    let mut action = None;
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            if t.indexes_loading && t.indexes.is_empty() {
                ui.spinner();
            }
            theme::card(ui, |ui| {
                TableBuilder::new(ui)
                    .id_salt(("mongo-indexes", t.id))
                    .striped(true)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(200.0).at_least(80.0).clip(true))
                    .column(Column::remainder().at_least(120.0).clip(true))
                    .column(Column::exact(70.0))
                    .column(Column::exact(60.0))
                    .header(grid::ROW_HEIGHT, |mut h| {
                        for title in ["Name", "Keys", "Unique", ""] {
                            h.col(|ui| {
                                ui.label(RichText::new(title).size(12.0).family(theme::semibold()));
                            });
                        }
                    })
                    .body(|mut body| {
                        for idx in &t.indexes {
                            body.row(grid::ROW_HEIGHT + 2.0, |mut row| {
                                row.col(|ui| {
                                    ui.label(&idx.name);
                                });
                                row.col(|ui| {
                                    ui.label(
                                        RichText::new(to_shell(
                                            &Bson::Document(idx.keys.clone()),
                                            false,
                                        ))
                                        .monospace(),
                                    );
                                });
                                row.col(|ui| {
                                    if idx.unique || idx.name == "_id_" {
                                        let (r, _) = ui.allocate_exact_size(
                                            egui::vec2(12.0, 12.0),
                                            egui::Sense::hover(),
                                        );
                                        icons::paint(ui.painter(), r, Icon::Check, p.accent);
                                    }
                                });
                                row.col(|ui| {
                                    if idx.name != "_id_"
                                        && !read_only
                                        && theme::icon_button(ui, Icon::Trash, "Drop this index")
                                            .clicked()
                                    {
                                        action = Some(Action::Write(WriteOp::DropIndex {
                                            coll: t.name.clone(),
                                            name: idx.name.clone(),
                                        }));
                                    }
                                });
                            });
                        }
                    });
            });
            if read_only || t.is_view {
                return;
            }
            ui.add_space(16.0);
            theme::section_title(ui, "New Index");
            ui.add_space(6.0);
            theme::card(ui, |ui| {
                egui::Grid::new(("mongo-new-index", t.id))
                    .num_columns(2)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new("Keys").color(theme::secondary(ui)));
                        ui.add(
                            egui::TextEdit::singleline(&mut t.index_keys)
                                .font(egui::TextStyle::Monospace)
                                .hint_text("{ email: 1 }  or  { name: 1, born: -1 }")
                                .desired_width(320.0),
                        );
                        ui.end_row();
                        ui.label(RichText::new("Name").color(theme::secondary(ui)));
                        ui.add(
                            egui::TextEdit::singleline(&mut t.index_name)
                                .hint_text("optional")
                                .desired_width(320.0),
                        );
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(&mut t.index_unique, "Unique");
                        ui.end_row();
                    });
                theme::dialog_buttons(ui, |ui| {
                    if theme::primary_button(ui, "Create Index", !t.index_keys.trim().is_empty())
                        .clicked()
                    {
                        match parse_document(&t.index_keys) {
                            Ok(keys) => {
                                t.filter_error = None;
                                action = Some(Action::Write(WriteOp::CreateIndex {
                                    coll: t.name.clone(),
                                    keys,
                                    name: t.index_name.clone(),
                                    unique: t.index_unique,
                                }));
                            }
                            Err(e) => t.filter_error = Some(format!("Keys: {}", err_text(e))),
                        }
                    }
                });
            });
            if let Some(e) = &t.filter_error {
                ui.label(RichText::new(e).size(12.0).color(theme::error_color(ui)));
            }
        });
    action
}

fn shell_ui(ui: &mut egui::Ui, t: &mut ShellTab) -> Option<Action> {
    let p = theme::pal(ui);
    let mut action = None;
    egui::Panel::top(("mongo-shell-editor", t.id))
        .frame(
            egui::Frame::new()
                .fill(p.content)
                .inner_margin(egui::Margin::symmetric(10, 8)),
        )
        .resizable(true)
        .default_size(180.0)
        .size_range(90.0..=600.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let selected_run = !t.running;
                if theme::primary_button(ui, "Run", selected_run)
                    .on_hover_text(super::keymap::shortcut(super::keymap::Action::RunCurrent))
                    .clicked()
                {
                    action = Some(Action::RunShell);
                }
                ui.label(
                    RichText::new(
                        "db.users.find({ age: { $gt: 30 } }).sort({ name: 1 }).limit(20)",
                    )
                    .monospace()
                    .size(11.5)
                    .color(p.tertiary),
                );
            });
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(p.field)
                .stroke(egui::Stroke::new(1.0, p.separator))
                .corner_radius(egui::CornerRadius::same(theme::RADIUS))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let r = ui.add(
                                egui::TextEdit::multiline(&mut t.text)
                                    .code_editor()
                                    .frame(egui::Frame::NONE)
                                    .hint_text("db.collection.find({})")
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(5),
                            );
                            if t.text.is_empty() && !r.has_focus() && t.output.is_none() {
                                r.request_focus();
                            }
                        });
                });
        });
    let run = ui.input_mut(|i| {
        super::keymap::pressed(i, super::keymap::Action::RunCurrent)
            || super::keymap::pressed(i, super::keymap::Action::RunAll)
    });
    if run {
        action = Some(Action::RunShell);
    }
    theme::hairline(ui);
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if t.running {
                    ui.spinner();
                    ui.label(RichText::new("Running…").color(p.secondary));
                } else if let Some(e) = &t.error {
                    ui.add(egui::Label::new(RichText::new(e).color(theme::error_color(ui))).wrap());
                } else if let Some(out) = &t.output {
                    ui.label(
                        RichText::new(format!("{}  ·  {} ms", out.message, t.elapsed.as_millis()))
                            .color(p.secondary),
                    );
                }
                if t.output.as_ref().is_some_and(|o| !o.docs.is_empty()) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        theme::segmented(
                            ui,
                            &mut t.view,
                            &[(OutView::Table, "Table"), (OutView::Json, "JSON")],
                        );
                    });
                }
            });
        });
    if let Some(out) = &t.output {
        if !out.docs.is_empty() {
            match t.view {
                OutView::Table => {
                    egui::ScrollArea::horizontal()
                        .id_salt(("mongo-shell-scroll", t.id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            grid::result_grid(
                                ui,
                                egui::Id::unique(("mongo-shell-grid", t.id)),
                                &t.columns,
                                &t.rows,
                                &mut t.selected,
                            );
                        });
                }
                OutView::Json => {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(10, 0))
                        .show(ui, |ui| theme::code_block(ui, &t.json, f32::INFINITY));
                }
            }
        }
    }
    action
}
