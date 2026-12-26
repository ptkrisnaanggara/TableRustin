//! The GUI: a welcome screen with saved connections, and a workspace per
//! open connection with a table list, table tabs and SQL query tabs.

mod about;
mod backups;
mod chrome;
mod dialogs;
mod erd_tab;
mod grid;
mod icons;
mod import_ui;
mod keymap;
mod mongo_ws;
mod palette;
mod pick;
mod plan_ui;
mod plugins_ui;
mod query_tab;
mod redis_ws;
mod result_edit;
mod shortcuts_ui;
mod table_tab;
mod theme;
mod welcome;
mod workspace;

use std::future::Future;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use eframe::egui;
use tablerustin::config::{ConnectionConfig, ConnectionStore};
use tablerustin::db::{ColumnInfo, Database, IndexInfo, ResultSet, StatementOutcome, TableInfo};

use welcome::Welcome;
use workspace::Workspace;

/// Results coming back from database work done off the UI thread.
#[allow(clippy::large_enum_variant)] // One at a time, moved once.
pub enum Event {
    Connected {
        cfg: ConnectionConfig,
        result: Result<(Conn, String), String>,
    },
    Tested(Result<String, String>),
    Tables(Result<Vec<TableInfo>, String>),
    TableLoaded {
        tab: u64,
        req: u64,
        result: Result<TableLoad, String>,
    },
    StructureLoaded {
        tab: u64,
        result: Result<Structure, String>,
    },
    QueryFinished {
        tab: u64,
        outcomes: Vec<StatementOutcome>,
    },
    Committed {
        tab: u64,
        result: Result<u64, String>,
    },
    /// The tables that results of run `run` come from, by result.
    Sources {
        tab: u64,
        run: u64,
        found: Vec<(usize, tablerustin::source::Source)>,
    },
    Plan {
        tab: u64,
        sql: String,
        result: Result<tablerustin::explain::Plan, String>,
    },
    /// The database's foreign keys.
    ForeignKeys(Result<Vec<tablerustin::relations::ForeignKey>, String>),
    Diagram {
        tab: u64,
        result: Result<erd_tab::Schema, String>,
    },
    /// Work started by a workspace dialog finished; Ok carries a message.
    DialogDone(Result<String, String>),
    Catalog(Result<tablerustin::complete::Catalog, String>),
    /// The server's databases and the current one.
    Databases(Result<(Vec<String>, String), String>),
    Backups(backups::BackupEvent),
    Redis(redis_ws::RedisEvent),
    Mongo(mongo_ws::MongoEvent),
}

/// An open connection, by kind.
pub enum Conn {
    Sql(Arc<Database>),
    Redis(Arc<tablerustin::redisdb::Redis>),
    Mongo(Arc<tablerustin::mongo::Mongo>),
}

impl Conn {
    pub async fn open(cfg: &ConnectionConfig) -> anyhow::Result<(Conn, String)> {
        use tablerustin::config::DbKind;
        Ok(match cfg.kind {
            DbKind::Redis => {
                let r = tablerustin::redisdb::Redis::connect(cfg).await?;
                let v = r.server_version().await.unwrap_or_default();
                (Conn::Redis(Arc::new(r)), v)
            }
            DbKind::MongoDb => {
                let m = tablerustin::mongo::Mongo::connect(cfg).await?;
                let v = m.server_version().await.unwrap_or_default();
                (Conn::Mongo(Arc::new(m)), v)
            }
            _ => {
                let db = Database::connect(cfg).await?;
                let v = db.server_version().await.unwrap_or_default();
                (Conn::Sql(db), v)
            }
        })
    }
}

/// The workspace of the open connection.
#[allow(clippy::large_enum_variant)] // There is only one.
enum Session {
    Sql(Workspace),
    Redis(redis_ws::RedisWorkspace),
    Mongo(mongo_ws::MongoWorkspace),
}

impl Session {
    /// Whether leaving the connection would lose something.
    fn unsaved(&self) -> bool {
        match self {
            Session::Sql(ws) => ws.unsaved(),
            Session::Redis(ws) => ws.unsaved(),
            Session::Mongo(ws) => ws.unsaved(),
        }
    }

    /// Takes the wish to leave: another database to open, or a disconnect.
    fn take_leave(&mut self) -> Option<Leave> {
        let (switch, disconnected, cfg) = match self {
            Session::Sql(ws) => (ws.switch_db.take(), &mut ws.disconnected, &ws.cfg),
            Session::Redis(ws) => (ws.switch_db.take(), &mut ws.disconnected, &ws.cfg),
            Session::Mongo(ws) => (None, &mut ws.disconnected, &ws.cfg),
        };
        let disconnect = std::mem::take(disconnected);
        match switch {
            Some(name) => {
                let mut cfg = cfg.clone();
                cfg.database = name;
                Some(Leave::Switch(Box::new(cfg)))
            }
            None => disconnect.then_some(Leave::Disconnect),
        }
    }
}

/// Ways to leave the open connection, with what is not saved in it.
enum Leave {
    Quit,
    Disconnect,
    /// Opens this connection (another database of the server) instead.
    Switch(Box<ConnectionConfig>),
}

impl Leave {
    /// The button that goes through with it.
    fn verb(&self) -> &'static str {
        match self {
            Leave::Quit => "Discard and Quit",
            Leave::Disconnect => "Discard",
            Leave::Switch(_) => "Discard and Switch",
        }
    }
}

pub struct TableLoad {
    /// Present when the columns were (re)loaded with the data.
    pub columns: Option<Vec<ColumnInfo>>,
    pub data: ResultSet,
    pub total: Option<u64>,
}

pub struct Structure {
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub ddl: String,
}

/// Runs futures on a Tokio runtime and hands their events back to the UI.
pub struct Worker {
    rt: tokio::runtime::Runtime,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    ctx: egui::Context,
}

impl Worker {
    fn new(ctx: egui::Context) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("could not start the async runtime");
        pick::init(rt.handle().clone());
        let (tx, rx) = channel();
        Self { rt, tx, rx, ctx }
    }

    pub fn context(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn spawn<F>(&self, fut: F)
    where
        F: Future<Output = Event> + Send + 'static,
    {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let event = fut.await;
            let _ = tx.send(event);
            ctx.request_repaint();
        });
    }

    /// Runs a future to completion in the background, ignoring its result.
    pub fn detach<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.rt.spawn(fut);
    }
}

/// Formats an error with its whole chain of causes.
pub fn err_text(e: anyhow::Error) -> String {
    tablerustin::db::error_text(&e)
}

pub struct TableRustinApp {
    worker: Worker,
    welcome: Welcome,
    about: about::About,
    shortcuts: shortcuts_ui::Shortcuts,
    workspace: Option<Session>,
    /// Waiting for "discard unsaved changes?" confirmation.
    leaving: Option<Leave>,
    /// The user agreed to lose them: let the window close.
    quit: bool,
    /// Held while this window runs scheduled backups, because no
    /// background service is running.
    scheduler: Option<tablerustin::backup::jobs::SchedulerLock>,
    next_tick: std::time::Instant,
    /// When to next offer the lock to an installed background service.
    yield_at: std::time::Instant,
    ticking: bool,
}

impl TableRustinApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        // The engine icons are SVGs.
        egui_extras::install_image_loaders(&cc.egui_ctx);
        // If the saved list cannot be read, back it up before starting empty,
        // so a later save does not destroy it.
        let (store, load_error) = match ConnectionStore::load_default() {
            // Passwords saved by older versions are encrypted right away.
            Ok(s) if s.has_plaintext_secrets() => {
                let err = s
                    .save()
                    .err()
                    .map(|e| format!("Could not encrypt the saved passwords: {}", err_text(e)));
                (s, err)
            }
            Ok(s) => (s, None),
            Err(e) => {
                let path = ConnectionStore::default_path();
                let backup = path.with_extension("json.bak");
                let note = match std::fs::copy(&path, &backup) {
                    Ok(_) => format!("A copy was kept at {}.", backup.display()),
                    Err(_) => String::new(),
                };
                (
                    ConnectionStore::empty(path),
                    Some(format!("{} {note}", err_text(e))),
                )
            }
        };
        let mut welcome = Welcome::new(store);
        welcome.error = load_error;
        let mut app = Self {
            worker: Worker::new(cc.egui_ctx.clone()),
            welcome,
            about: about::About::default(),
            shortcuts: shortcuts_ui::Shortcuts::default(),
            workspace: None,
            leaving: None,
            quit: false,
            scheduler: None,
            next_tick: std::time::Instant::now() + std::time::Duration::from_secs(5),
            yield_at: std::time::Instant::now(),
            ticking: false,
        };
        // `tablerustin path/to/file.sqlite` (or .duckdb) opens it straight away.
        if let Some(path) = std::env::args().nth(1).filter(|a| !a.starts_with('-')) {
            let mut cfg =
                ConnectionConfig::for_engine(tablerustin::config::Engine::for_file(&path));
            cfg.database = path;
            app.connect(cfg);
        }
        app
    }

    fn handle_events(&mut self) {
        while let Ok(event) = self.worker.rx.try_recv() {
            match event {
                Event::Connected { cfg, result } => {
                    self.welcome.connecting = None;
                    match result {
                        Ok((conn, version)) => {
                            self.welcome.error = None;
                            let w = &self.worker;
                            self.workspace = Some(match conn {
                                Conn::Sql(db) => Session::Sql(Workspace::new(cfg, db, version, w)),
                                Conn::Redis(db) => Session::Redis(redis_ws::RedisWorkspace::new(
                                    cfg, db, version, w,
                                )),
                                Conn::Mongo(db) => Session::Mongo(mongo_ws::MongoWorkspace::new(
                                    cfg, db, version, w,
                                )),
                            });
                        }
                        Err(e) => {
                            self.welcome.error =
                                Some(format!("Could not connect to {}: {e}", cfg.display_name()))
                        }
                    }
                }
                Event::Tested(result) => {
                    if let Some(form) = &mut self.welcome.form {
                        form.testing = false;
                        form.test_result = Some(result);
                    }
                }
                Event::Backups(e) => {
                    if matches!(e, backups::BackupEvent::Scheduled(_)) {
                        self.ticking = false;
                    }
                    self.welcome.backups.handle_event(e);
                }
                Event::Redis(e) => {
                    if let Some(Session::Redis(ws)) = &mut self.workspace {
                        ws.handle_event(e, &self.worker);
                    }
                }
                Event::Mongo(e) => {
                    if let Some(Session::Mongo(ws)) = &mut self.workspace {
                        ws.handle_event(e, &self.worker);
                    }
                }
                other => {
                    if let Some(Session::Sql(ws)) = &mut self.workspace {
                        ws.handle_event(other, &self.worker);
                    }
                }
            }
        }
    }

    fn connect(&mut self, cfg: ConnectionConfig) {
        self.welcome.connecting = Some(cfg.display_name());
        self.welcome.error = None;
        self.worker.spawn(async move {
            let result = Conn::open(&cfg).await.map_err(err_text);
            Event::Connected { cfg, result }
        });
    }
}

impl TableRustinApp {
    /// Once a minute: run due backups here, unless the background service
    /// (or another window) is already doing it.
    fn schedule_tick(&mut self, ctx: &egui::Context) {
        use tablerustin::backup::jobs::{self, SchedulerLock};
        let now = std::time::Instant::now();
        if now >= self.next_tick && !self.ticking {
            self.next_tick = now + std::time::Duration::from_secs(60);
            if self.scheduler.is_none() {
                self.scheduler = SchedulerLock::try_acquire();
            }
            if self.scheduler.is_some() {
                // Let a running service take over; if it does not pick
                // the lock up, this window carries on.
                if now >= self.yield_at && tablerustin::backup::jobs::service_running() {
                    self.scheduler = None;
                    self.yield_at = now + std::time::Duration::from_secs(600);
                    self.next_tick = now + std::time::Duration::from_secs(15);
                } else {
                    self.ticking = true;
                    self.worker.spawn(async {
                        let runs = jobs::run_due_jobs(&jobs::notify_run).await;
                        Event::Backups(backups::BackupEvent::Scheduled(runs))
                    });
                }
            }
        }
        ctx.request_repaint_after(self.next_tick.saturating_duration_since(now));
    }
}

impl TableRustinApp {
    /// Keys that work everywhere: shortcuts list, quit, full screen.
    fn app_shortcuts(&mut self, ctx: &egui::Context) {
        use keymap::{pressed, Action as K};
        keymap::block(self.about.open || self.shortcuts.open || self.leaving.is_some());
        if ctx.input_mut(|i| pressed(i, K::Keymap)) {
            self.shortcuts.show();
        }
        if ctx.input_mut(|i| pressed(i, K::Fullscreen)) {
            let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
        }
        if ctx.input_mut(|i| pressed(i, K::Quit)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl TableRustinApp {
    /// Leaves the connection, unless something in it is not saved: then
    /// asks first.
    fn request_leave(&mut self, how: Leave) {
        if self.workspace.as_ref().is_some_and(Session::unsaved) {
            self.leaving = Some(how);
        } else {
            self.leave(how);
        }
    }

    fn leave(&mut self, how: Leave) {
        if let Leave::Quit = how {
            self.quit = true;
            let ctx = self.worker.context();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if let Some(Session::Sql(ws)) = &self.workspace {
            let db = ws.db.clone();
            self.worker.detach(async move { db.close().await });
        }
        // Redis and MongoDB connections close when dropped.
        self.workspace = None;
        if let Leave::Switch(cfg) = how {
            self.connect(*cfg);
        }
    }

    /// Keeps the window open while something in it is not saved.
    fn check_close(&mut self, ctx: &egui::Context) {
        if self.quit || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.workspace.as_ref().is_some_and(Session::unsaved) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.leaving = Some(Leave::Quit);
        }
    }

    fn leaving_window(&mut self, ctx: &egui::Context) {
        let Some(how) = &self.leaving else { return };
        let text = "This connection has changes or SQL that were not saved. They will be lost.";
        if let Some(yes) = theme::discard_window(ctx, text, how.verb()) {
            let how = self.leaving.take();
            if let Some(how) = how.filter(|_| yes) {
                self.leave(how);
            }
        }
    }
}

impl eframe::App for TableRustinApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_events();
        self.check_close(ui.ctx());
        self.schedule_tick(ui.ctx());
        self.app_shortcuts(ui.ctx());
        if std::mem::take(&mut self.welcome.show_about) {
            self.about.show();
        }
        if std::mem::take(&mut self.welcome.show_shortcuts) {
            self.shortcuts.show();
        }
        self.about.ui(ui.ctx());
        self.shortcuts.ui(ui.ctx());
        // Keys go to the window in front, not to what is behind it.
        self.leaving_window(ui.ctx());
        keymap::block(self.about.open || self.shortcuts.open || self.leaving.is_some());

        if let Some(session) = &mut self.workspace {
            match session {
                Session::Sql(ws) => ws.ui(ui, &self.worker),
                Session::Redis(ws) => ws.ui(ui, &self.worker),
                Session::Mongo(ws) => ws.ui(ui, &self.worker),
            }
            if let Some(how) = session.take_leave() {
                self.request_leave(how);
            }
            return;
        }

        if let Some(action) = self.welcome.ui(ui, &self.worker, self.scheduler.is_some()) {
            match action {
                welcome::Action::Connect(cfg) => self.connect(cfg),
                welcome::Action::Test(cfg) => {
                    self.worker.spawn(async move {
                        let result = match Conn::open(&cfg).await {
                            Ok((Conn::Sql(db), v)) => {
                                db.close().await;
                                Ok(v)
                            }
                            // Redis and MongoDB connections close when dropped.
                            Ok((_, v)) => Ok(v),
                            Err(e) => Err(err_text(e)),
                        };
                        Event::Tested(result)
                    });
                }
            }
        }
    }
}
