//! The GUI: a welcome screen with saved connections, and a workspace per
//! open connection with a table list, table tabs and SQL query tabs.

mod dialogs;
mod grid;
mod icons;
mod query_tab;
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
pub enum Event {
    Connected {
        cfg: ConnectionConfig,
        result: Result<(Arc<Database>, String), String>,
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
    /// Work started by a workspace dialog finished; Ok carries a message.
    DialogDone(Result<String, String>),
    Catalog(Result<tablerustin::complete::Catalog, String>),
    /// The server's databases and the current one.
    Databases(Result<(Vec<String>, String), String>),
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
        let (tx, rx) = channel();
        Self { rt, tx, rx, ctx }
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
    workspace: Option<Workspace>,
}

impl TableRustinApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        // If the saved list cannot be read, back it up before starting empty,
        // so a later save does not destroy it.
        let (store, load_error) = match ConnectionStore::load_default() {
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
            workspace: None,
        };
        // `tablerustin path/to/file.sqlite` opens that file straight away.
        if let Some(path) = std::env::args().nth(1).filter(|a| !a.starts_with('-')) {
            let mut cfg = ConnectionConfig::new(tablerustin::config::DbKind::Sqlite);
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
                        Ok((db, version)) => {
                            self.welcome.error = None;
                            self.workspace = Some(Workspace::new(cfg, db, version, &self.worker));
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
                other => {
                    if let Some(ws) = &mut self.workspace {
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
            let result = async {
                let db = Database::connect(&cfg).await?;
                let version = db.server_version().await.unwrap_or_default();
                Ok::<_, anyhow::Error>((db, version))
            }
            .await
            .map_err(err_text);
            Event::Connected { cfg, result }
        });
    }
}

impl eframe::App for TableRustinApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_events();

        if let Some(ws) = &mut self.workspace {
            ws.ui(ui, &self.worker);
            if let Some(name) = ws.switch_db.take() {
                // Reconnect to the chosen database with the same settings.
                let mut cfg = ws.cfg.clone();
                cfg.database = name;
                let db = ws.db.clone();
                self.worker.detach(async move { db.close().await });
                self.workspace = None;
                self.connect(cfg);
                return;
            }
            if ws.disconnected {
                let db = ws.db.clone();
                self.worker.detach(async move { db.close().await });
                self.workspace = None;
            }
            return;
        }

        if let Some(action) = self.welcome.ui(ui) {
            match action {
                welcome::Action::Connect(cfg) => self.connect(cfg),
                welcome::Action::Test(cfg) => {
                    self.worker.spawn(async move {
                        Event::Tested(
                            tablerustin::db::test_connection(&cfg)
                                .await
                                .map_err(err_text),
                        )
                    });
                }
            }
        }
    }
}
