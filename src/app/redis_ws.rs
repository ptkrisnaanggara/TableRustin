//! A Redis connection: a key browser with a value editor per type, and a
//! command console.

use std::sync::Arc;

use eframe::egui::{self, Key, RichText};
use egui_extras::{Column, TableBuilder};
use tablerustin::config::{ConnectionConfig, SafeMode};
use tablerustin::redisdb::{
    self, command_text, display, unescape, Cmd, Item, KeyDetail, KeyInfo, KeyType, KeyValue, Redis,
};

use super::icons::{self, Icon};
use super::{chrome, err_text, grid, theme, Event, Worker};

pub enum RedisEvent {
    Databases(Result<Vec<(u32, u64)>, String>),
    Scanned {
        req: u64,
        append: bool,
        /// Next cursor, the keys found, and the database's key count.
        result: Result<(u64, Vec<KeyInfo>, u64), String>,
    },
    Loaded {
        key: Vec<u8>,
        result: Result<KeyDetail, String>,
    },
    Wrote {
        result: Result<String, String>,
        after: After,
    },
    Console {
        command: String,
        result: Result<String, String>,
        wrote: bool,
    },
}

/// What to refresh once a write succeeded.
#[derive(Clone, Debug)]
pub enum After {
    ReloadKey(Vec<u8>),
    Removed(Vec<u8>),
    Renamed { from: Vec<u8>, to: Vec<u8> },
    Created(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Browser,
    Console,
}

struct NewKey {
    kind: KeyType,
    name: String,
    a: String,
    b: String,
    ttl: String,
}

enum Sheet {
    NewKey(NewKey),
    Rename {
        key: Vec<u8>,
        text: String,
    },
    Ttl {
        key: Vec<u8>,
        text: String,
    },
    DeleteKey(Vec<u8>),
    DeleteItem(Item),
    /// A write waiting for "confirm writes" safe mode.
    Confirm {
        commands: Vec<Cmd>,
        after: Option<After>,
    },
}

/// The item being edited below the value table.
struct ItemEdit {
    old: Option<Item>,
    a: String,
    b: String,
    at_head: bool,
}

pub struct RedisWorkspace {
    pub cfg: ConnectionConfig,
    pub db: Arc<Redis>,
    version: String,
    databases: Vec<(u32, u64)>,
    /// Set when the user picks another database: the app reconnects.
    pub switch_db: Option<String>,
    pub disconnected: bool,
    mode: Mode,
    pattern: String,
    type_filter: Option<KeyType>,
    keys: Vec<KeyInfo>,
    cursor: u64,
    dbsize: u64,
    scanning: bool,
    scan_req: u64,
    keys_error: Option<String>,
    selected: Option<Vec<u8>>,
    detail: Option<KeyDetail>,
    loading: bool,
    detail_error: Option<String>,
    string_text: String,
    string_dirty: bool,
    item_sel: Option<usize>,
    edit: Option<ItemEdit>,
    sheet: Option<Sheet>,
    sheet_error: Option<String>,
    busy: bool,
    console: Vec<(String, Result<String, String>)>,
    console_input: String,
    console_history: Vec<String>,
    history_pos: Option<usize>,
    console_running: bool,
    /// The console changed data: rescan when going back to the browser.
    stale: bool,
    status: Option<String>,
}

fn type_rgb(kind: KeyType) -> [u8; 3] {
    match kind {
        KeyType::String => [52, 120, 246],
        KeyType::Hash => [155, 89, 214],
        KeyType::List => [40, 167, 69],
        KeyType::Set => [230, 126, 34],
        KeyType::ZSet => [220, 53, 69],
        KeyType::Stream => [23, 162, 184],
        KeyType::Other => [128, 128, 128],
    }
}

fn type_short(kind: KeyType) -> &'static str {
    match kind {
        KeyType::String => "STR",
        KeyType::Hash => "HASH",
        KeyType::List => "LIST",
        KeyType::Set => "SET",
        KeyType::ZSet => "ZSET",
        KeyType::Stream => "XSTR",
        KeyType::Other => "MOD",
    }
}

fn type_name(kind: KeyType) -> &'static str {
    match kind {
        KeyType::String => "String",
        KeyType::Hash => "Hash",
        KeyType::List => "List",
        KeyType::Set => "Set",
        KeyType::ZSet => "Sorted Set",
        KeyType::Stream => "Stream",
        KeyType::Other => "Module type",
    }
}

impl RedisWorkspace {
    pub fn new(cfg: ConnectionConfig, db: Arc<Redis>, version: String, worker: &Worker) -> Self {
        let mut ws = Self {
            cfg,
            db,
            version,
            databases: Vec::new(),
            switch_db: None,
            disconnected: false,
            mode: Mode::Browser,
            pattern: String::new(),
            type_filter: None,
            keys: Vec::new(),
            cursor: 0,
            dbsize: 0,
            scanning: false,
            scan_req: 0,
            keys_error: None,
            selected: None,
            detail: None,
            loading: false,
            detail_error: None,
            string_text: String::new(),
            string_dirty: false,
            item_sel: None,
            edit: None,
            sheet: None,
            sheet_error: None,
            busy: false,
            console: Vec::new(),
            console_input: String::new(),
            console_history: Vec::new(),
            history_pos: None,
            console_running: false,
            stale: false,
            status: None,
        };
        ws.scan(worker, false);
        let db = ws.db.clone();
        worker.spawn(async move {
            Event::Redis(RedisEvent::Databases(
                db.databases().await.map_err(err_text),
            ))
        });
        ws
    }

    fn read_only(&self) -> bool {
        self.cfg.safe_mode == SafeMode::ReadOnly
    }

    fn scan(&mut self, worker: &Worker, append: bool) {
        self.scan_req += 1;
        let req = self.scan_req;
        let cursor = if append { self.cursor } else { 0 };
        if !append {
            self.keys.clear();
            self.cursor = 0;
        }
        self.scanning = true;
        self.keys_error = None;
        let db = self.db.clone();
        let pattern = self.pattern.clone();
        let kind = self.type_filter;
        worker.spawn(async move {
            let result = async {
                let mut cursor = cursor;
                let mut found = Vec::new();
                // Keep scanning until a screenful is found: with a pattern,
                // most SCAN steps may come back empty.
                for _ in 0..50 {
                    let (next, mut k) = db.scan(cursor, &pattern, kind, 1000).await?;
                    found.append(&mut k);
                    cursor = next;
                    if cursor == 0 || found.len() >= 200 {
                        break;
                    }
                }
                let size = db.dbsize().await?;
                Ok::<_, anyhow::Error>((cursor, found, size))
            }
            .await
            .map_err(err_text);
            Event::Redis(RedisEvent::Scanned {
                req,
                append,
                result,
            })
        });
    }

    fn load_key(&mut self, worker: &Worker, key: Vec<u8>) {
        if self.selected.as_ref() != Some(&key) {
            self.detail = None;
            self.edit = None;
            self.item_sel = None;
        }
        self.selected = Some(key.clone());
        self.loading = true;
        self.detail_error = None;
        let db = self.db.clone();
        worker.spawn(async move {
            let result = db.load(&key).await.map_err(err_text);
            Event::Redis(RedisEvent::Loaded { key, result })
        });
    }

    /// Runs a write, after asking first in "confirm writes" mode.
    fn write(&mut self, worker: &Worker, commands: Vec<Cmd>, after: After) {
        match self.cfg.safe_mode {
            SafeMode::ReadOnly => {
                self.status = Some("This connection is read-only.".into());
            }
            SafeMode::ConfirmWrites => {
                self.sheet = Some(Sheet::Confirm {
                    commands,
                    after: Some(after),
                });
                self.sheet_error = None;
            }
            SafeMode::Off => self.run_write(worker, commands, after),
        }
    }

    fn run_write(&mut self, worker: &Worker, commands: Vec<Cmd>, after: After) {
        if commands.is_empty() {
            self.edit = None;
            return;
        }
        self.busy = true;
        let db = self.db.clone();
        let summary = commands
            .iter()
            .map(|c| command_text(c))
            .collect::<Vec<_>>()
            .join("; ");
        worker.spawn(async move {
            let result = async {
                if let After::Created(k) = &after {
                    if db.exists(k).await? {
                        anyhow::bail!("A key named {} already exists.", display(k));
                    }
                }
                if commands.len() == 1 {
                    let v = db.exec(&commands[0]).await?;
                    if let (After::Renamed { to, .. }, redis::Value::Int(0)) = (&after, &v) {
                        anyhow::bail!("A key named {} already exists.", display(to));
                    }
                } else {
                    db.exec_atomic(&commands).await?;
                }
                Ok(summary)
            }
            .await
            .map_err(err_text);
            Event::Redis(RedisEvent::Wrote { result, after })
        });
    }

    fn run_console(&mut self, worker: &Worker, args: Vec<Vec<u8>>, wrote: bool) {
        self.console_running = true;
        let db = self.db.clone();
        let command = command_text(&args);
        worker.spawn(async move {
            let result = db
                .exec(&args)
                .await
                .map(|v| redisdb::format_reply(&v))
                .map_err(err_text);
            Event::Redis(RedisEvent::Console {
                command,
                result,
                wrote,
            })
        });
    }

    pub fn handle_event(&mut self, event: RedisEvent, worker: &Worker) {
        match event {
            RedisEvent::Databases(Ok(list)) => self.databases = list,
            RedisEvent::Databases(Err(_)) => {}
            RedisEvent::Scanned {
                req,
                append,
                result,
            } => {
                if req != self.scan_req {
                    return;
                }
                self.scanning = false;
                match result {
                    Ok((cursor, found, size)) => {
                        if !append {
                            self.keys.clear();
                        }
                        for k in found {
                            if !self.keys.iter().any(|e| e.key == k.key) {
                                self.keys.push(k);
                            }
                        }
                        self.keys.sort_by(|a, b| a.key.cmp(&b.key));
                        self.cursor = cursor;
                        self.dbsize = size;
                    }
                    Err(e) => self.keys_error = Some(e),
                }
            }
            RedisEvent::Loaded { key, result } => {
                if self.selected.as_ref() != Some(&key) {
                    return;
                }
                self.loading = false;
                match result {
                    Ok(d) => {
                        if let Some(e) = self.keys.iter_mut().find(|e| e.key == key) {
                            *e = d.info.clone();
                        }
                        if let KeyValue::String(v) = &d.value {
                            self.string_text = display(v);
                            self.string_dirty = false;
                        }
                        // Keep the selected row when it is still there.
                        let n = item_count(&d.value);
                        if self.item_sel.is_some_and(|i| i >= n) {
                            self.item_sel = None;
                        }
                        self.detail = Some(d);
                    }
                    Err(e) => {
                        self.detail = None;
                        self.detail_error = Some(e);
                    }
                }
            }
            RedisEvent::Wrote { result, after } => {
                self.busy = false;
                match result {
                    Ok(summary) => {
                        self.status = Some(match &after {
                            After::ReloadKey(_) => "Saved.".into(),
                            After::Removed(k) => format!("Deleted {}.", shorten(&display(k), 60)),
                            After::Renamed { to, .. } => {
                                format!("Renamed to {}.", shorten(&display(to), 60))
                            }
                            After::Created(k) => format!("Created {}.", shorten(&display(k), 60)),
                        });
                        let _ = summary;
                        self.sheet = None;
                        self.sheet_error = None;
                        self.edit = None;
                        match after {
                            After::ReloadKey(k) => self.load_key(worker, k),
                            After::Removed(k) => {
                                self.keys.retain(|e| e.key != k);
                                self.dbsize = self.dbsize.saturating_sub(1);
                                if self.selected.as_ref() == Some(&k) {
                                    self.selected = None;
                                    self.detail = None;
                                }
                            }
                            After::Renamed { from, to } => {
                                if let Some(e) = self.keys.iter_mut().find(|e| e.key == from) {
                                    e.key = to.clone();
                                }
                                self.keys.sort_by(|a, b| a.key.cmp(&b.key));
                                self.load_key(worker, to);
                            }
                            After::Created(k) => {
                                self.scan(worker, false);
                                self.load_key(worker, k);
                            }
                        }
                    }
                    Err(e) => {
                        if self.sheet.is_some()
                            && !matches!(self.sheet, Some(Sheet::Confirm { .. }))
                        {
                            self.sheet_error = Some(e);
                        } else {
                            self.sheet = None;
                            self.status = Some(e);
                        }
                    }
                }
            }
            RedisEvent::Console {
                command,
                result,
                wrote,
            } => {
                self.console_running = false;
                if wrote && result.is_ok() {
                    self.stale = true;
                }
                self.console.push((command, result));
            }
        }
    }

    /// Whether a value was edited and not saved.
    pub fn unsaved(&self) -> bool {
        self.string_dirty
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        self.shortcuts(ui, worker);
        self.top_bar(ui, worker);
        let count = if self.dbsize == 0 && self.keys.is_empty() {
            "No keys".to_string()
        } else {
            let noun = if self.dbsize == 1 { "key" } else { "keys" };
            format!("{} of {} {noun}", self.keys.len(), self.dbsize)
        };
        chrome::status_bar(
            ui,
            &count,
            self.status.as_deref(),
            &format!("db{}", self.db.db),
        );
        let p = theme::pal(ui);
        if self.mode == Mode::Console {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(p.content))
                .show(ui, |ui| self.console_ui(ui, worker));
        } else {
            egui::Panel::left("keys")
                .frame(
                    egui::Frame::new()
                        .fill(p.sidebar)
                        .inner_margin(egui::Margin::symmetric(8, 8)),
                )
                .resizable(true)
                .default_size(280.0)
                .size_range(180.0..=520.0)
                .show(ui, |ui| self.sidebar(ui, worker));
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(p.content))
                .show(ui, |ui| self.detail_ui(ui, worker));
        }
        self.sheets(ui.ctx(), worker);
    }

    fn shortcuts(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        if self.sheet.is_some() {
            return;
        }
        use super::keymap::{pressed, Action as K};
        let refresh = ui.input_mut(|i| pressed(i, K::ReloadWorkspace) || pressed(i, K::ReloadTab));
        if refresh && self.mode == Mode::Browser {
            self.scan(worker, false);
            if let Some(k) = self.selected.clone() {
                self.load_key(worker, k);
            }
        }
        if ui.input_mut(|i| pressed(i, K::Commit)) {
            self.save_string(worker);
        }
        if ui.input_mut(|i| pressed(i, K::Disconnect) || pressed(i, K::ConnectionList)) {
            self.disconnected = true;
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let current = self.db.db;
        let databases = self.databases.clone();
        let mut picked = None;
        let mut mode = self.mode;
        let mut disconnect = false;
        chrome::top_bar(
            ui,
            &self.cfg,
            &self.version,
            |ui| {
                if databases.len() > 1 {
                    chrome::database_icon(ui);
                    egui::ComboBox::from_id_salt("redis-db")
                        .selected_text(format!("db{current}"))
                        .show_ui(ui, |ui| {
                            for (n, keys) in &databases {
                                let label = if *keys > 0 {
                                    format!(
                                        "db{n}  ·  {keys} {}",
                                        if *keys == 1 { "key" } else { "keys" }
                                    )
                                } else {
                                    format!("db{n}")
                                };
                                if ui.selectable_label(*n == current, label).clicked() {
                                    picked = Some(*n);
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
                ui.add_space(8.0);
                theme::segmented(
                    ui,
                    &mut mode,
                    &[(Mode::Browser, "Browser"), (Mode::Console, "Console")],
                );
            },
        );
        if disconnect {
            self.disconnected = true;
        }
        if let Some(n) = picked.filter(|n| *n != current) {
            self.switch_db = Some(n.to_string());
        }
        if mode != self.mode {
            self.mode = mode;
            if mode == Mode::Browser && self.stale {
                self.stale = false;
                self.scan(worker, false);
                if let Some(k) = self.selected.clone() {
                    self.load_key(worker, k);
                }
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            theme::section_title(ui, "Keys");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if theme::icon_button(
                    ui,
                    Icon::Reload,
                    &super::keymap::tip("Reload the keys", super::keymap::Action::ReloadWorkspace),
                )
                .clicked()
                {
                    self.scan(worker, false);
                }
                if !self.read_only() && theme::icon_button(ui, Icon::Plus, "New key").clicked() {
                    self.sheet = Some(Sheet::NewKey(NewKey {
                        kind: KeyType::String,
                        name: String::new(),
                        a: String::new(),
                        b: String::new(),
                        ttl: String::new(),
                    }));
                    self.sheet_error = None;
                }
            });
        });
        ui.add_space(4.0);
        if theme::search_field(ui, &mut self.pattern, "Filter, or a pattern like user:*").changed()
        {
            self.scan(worker, false);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let label = self.type_filter.map(type_name).unwrap_or("All types");
            let mut changed = false;
            egui::ComboBox::from_id_salt("redis-type-filter")
                .selected_text(label)
                .width(ui.available_width() - 4.0)
                .show_ui(ui, |ui| {
                    changed |= ui
                        .selectable_value(&mut self.type_filter, None, "All types")
                        .clicked();
                    for t in [
                        KeyType::String,
                        KeyType::Hash,
                        KeyType::List,
                        KeyType::Set,
                        KeyType::ZSet,
                        KeyType::Stream,
                    ] {
                        changed |= ui
                            .selectable_value(&mut self.type_filter, Some(t), type_name(t))
                            .clicked();
                    }
                });
            if changed {
                self.scan(worker, false);
            }
        });
        ui.add_space(6.0);
        if let Some(e) = &self.keys_error {
            ui.label(RichText::new(e).color(theme::error_color(ui)).size(12.0));
        }
        let mut clicked = None;
        let mut menu_action: Option<(Vec<u8>, &'static str)> = None;
        let read_only = self.read_only();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for k in &self.keys {
                    let selected = self.selected.as_ref() == Some(&k.key);
                    let resp = key_row(ui, k, selected);
                    if resp.clicked() {
                        clicked = Some(k.key.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Copy Key Name").clicked() {
                            ui.ctx().copy_text(display(&k.key));
                            ui.close();
                        }
                        ui.separator();
                        for (label, action) in [
                            ("Rename…", "rename"),
                            ("Set TTL…", "ttl"),
                            ("Delete…", "delete"),
                        ] {
                            if ui
                                .add_enabled(!read_only, egui::Button::new(label))
                                .clicked()
                            {
                                menu_action = Some((k.key.clone(), action));
                                ui.close();
                            }
                        }
                    });
                }
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.add_space(8.0);
                if self.scanning {
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.spinner();
                        ui.label(RichText::new("Scanning…").color(p.secondary).size(12.0));
                    });
                } else if self.cursor != 0 {
                    ui.vertical_centered(|ui| {
                        if theme::button(ui, "Load More", true).clicked() {
                            self.scan(worker, true);
                        }
                    });
                } else if self.keys.is_empty() && self.keys_error.is_none() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(20.0);
                        ui.label(
                            RichText::new(
                                if self.pattern.is_empty() && self.type_filter.is_none() {
                                    "This database is empty."
                                } else {
                                    "No keys match."
                                },
                            )
                            .color(p.tertiary),
                        );
                    });
                }
            });
        if let Some(k) = clicked {
            self.load_key(worker, k);
        }
        if let Some((key, action)) = menu_action {
            self.open_key_sheet(key, action);
        }
    }

    fn open_key_sheet(&mut self, key: Vec<u8>, action: &str) {
        self.sheet_error = None;
        self.sheet = Some(match action {
            "rename" => Sheet::Rename {
                text: display(&key),
                key,
            },
            "ttl" => {
                let current = self
                    .keys
                    .iter()
                    .find(|e| e.key == key)
                    .and_then(|e| e.ttl_ms)
                    .map(|ms| (ms / 1000).max(1).to_string())
                    .unwrap_or_default();
                Sheet::Ttl { key, text: current }
            }
            _ => Sheet::DeleteKey(key),
        });
    }

    fn detail_ui(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let p = theme::pal(ui);
        let Some(key) = self.selected.clone() else {
            chrome::empty_state(
                ui,
                Icon::Key,
                "No Key Selected",
                "Choose a key in the sidebar to see its value.",
            );
            return;
        };
        if let Some(e) = self.detail_error.clone() {
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(RichText::new(e).color(theme::error_color(ui)));
            });
            return;
        }
        let Some(detail) = self.detail.clone() else {
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.spinner();
            });
            return;
        };
        let read_only = self.read_only();
        // Header.
        egui::Frame::new()
            .fill(p.chrome)
            .inner_margin(egui::Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    chrome::type_tag(
                        ui,
                        type_short(detail.info.kind),
                        type_rgb(detail.info.kind),
                        40.0,
                    );
                    ui.add(
                        egui::Label::new(theme::title(display(&key), 15.0))
                            .truncate()
                            .selectable(true),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if theme::icon_button(ui, Icon::Reload, "Reload the value").clicked() {
                            self.load_key(worker, key.clone());
                        }
                        let actions = [
                            (Icon::Trash, "Delete", "delete"),
                            (Icon::Clock, "TTL", "ttl"),
                            (Icon::Wand, "Rename", "rename"),
                        ];
                        for (icon, label, action) in actions {
                            if theme::toolbar_button(ui, Some(icon), label, !read_only).clicked() {
                                self.open_key_sheet(key.clone(), action);
                            }
                        }
                    });
                });
                let mut facts = vec![type_name(detail.info.kind).to_string()];
                facts.push(match detail.info.ttl_ms {
                    Some(ms) => format!("expires in {}", redisdb::ttl_text(ms)),
                    None => "no expiry".into(),
                });
                match detail.info.kind {
                    KeyType::String => facts.push(redisdb::size_text(detail.len)),
                    KeyType::Other => {}
                    _ => facts.push(format!(
                        "{} item{}",
                        detail.len,
                        if detail.len == 1 { "" } else { "s" }
                    )),
                }
                if let Some(m) = detail.memory {
                    facts.push(format!("{} in memory", redisdb::size_text(m)));
                }
                ui.label(
                    RichText::new(facts.join("  ·  "))
                        .size(12.0)
                        .color(p.secondary),
                );
            });
        theme::hairline(ui);
        match &detail.value {
            KeyValue::String(v) => self.string_ui(ui, worker, v),
            KeyValue::Other(text) => {
                ui.add_space(10.0);
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 0))
                    .show(ui, |ui| theme::code_block(ui, text, f32::INFINITY));
            }
            value => self.items_ui(ui, worker, &key, &detail, value),
        }
    }

    fn save_string(&mut self, worker: &Worker) {
        if !self.string_dirty || self.read_only() {
            return;
        }
        let Some(key) = self.selected.clone() else {
            return;
        };
        if !matches!(
            self.detail.as_ref().map(|d| &d.value),
            Some(KeyValue::String(_))
        ) {
            return;
        }
        let cmd = vec![
            b"SET".to_vec(),
            key.clone(),
            unescape(&self.string_text),
            b"KEEPTTL".to_vec(),
        ];
        self.write(worker, vec![cmd], After::ReloadKey(key));
    }

    fn string_ui(&mut self, ui: &mut egui::Ui, worker: &Worker, value: &[u8]) {
        let p = theme::pal(ui);
        let read_only = self.read_only();
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let json: Option<serde_json::Value> =
                        serde_json::from_str(&self.string_text).ok();
                    if theme::toolbar_button(ui, Some(Icon::Wand), "Format JSON", json.is_some())
                        .on_hover_text("Pretty-print the value")
                        .clicked()
                    {
                        if let Some(j) = json {
                            let pretty = serde_json::to_string_pretty(&j).unwrap_or_default();
                            if pretty != self.string_text {
                                self.string_text = pretty;
                                self.string_dirty = true;
                            }
                        }
                    }
                    if theme::toolbar_button(ui, Some(Icon::Rows), "Copy", true).clicked() {
                        ui.ctx().copy_text(self.string_text.clone());
                    }
                    if redisdb::is_binary(value) {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "Binary data: bytes that are not text are shown as \\xHH.",
                            )
                            .size(11.5)
                            .color(p.tertiary),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let can = self.string_dirty && !read_only && !self.busy;
                        if theme::primary_button(ui, "Save", can)
                            .on_hover_text(super::keymap::tip(
                                "Save the value; the TTL is kept",
                                super::keymap::Action::Commit,
                            ))
                            .clicked()
                        {
                            self.save_string(worker);
                        }
                        if theme::button(ui, "Revert", self.string_dirty).clicked() {
                            self.string_text = display(value);
                            self.string_dirty = false;
                        }
                    });
                });
            });
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 16,
                right: 16,
                top: 0,
                bottom: 12,
            })
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(p.field)
                    .stroke(egui::Stroke::new(1.0, p.separator))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let r = ui.add_enabled(
                                    !read_only,
                                    egui::TextEdit::multiline(&mut self.string_text)
                                        .code_editor()
                                        .frame(egui::Frame::NONE)
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(20),
                                );
                                if r.changed() {
                                    self.string_dirty = true;
                                }
                            });
                    });
            });
    }

    fn items_ui(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        key: &[u8],
        detail: &KeyDetail,
        value: &KeyValue,
    ) {
        let p = theme::pal(ui);
        let read_only = self.read_only();
        let kind = detail.info.kind;
        let shown = item_count(value);
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let add_label = match kind {
                        KeyType::Hash => "Add Field",
                        KeyType::Stream => "Add Entry",
                        KeyType::Set | KeyType::ZSet => "Add Member",
                        _ => "Add Element",
                    };
                    if theme::toolbar_button(ui, Some(Icon::Plus), add_label, !read_only).clicked()
                    {
                        self.item_sel = None;
                        self.edit = Some(ItemEdit {
                            old: None,
                            a: String::new(),
                            b: if kind == KeyType::ZSet {
                                "0".into()
                            } else {
                                String::new()
                            },
                            at_head: false,
                        });
                    }
                    let sel = self.item_sel.and_then(|i| item_at(value, i));
                    if theme::toolbar_button(
                        ui,
                        Some(Icon::Trash),
                        "Delete",
                        !read_only && sel.is_some(),
                    )
                    .clicked()
                    {
                        if let Some(item) = sel {
                            self.sheet = Some(Sheet::DeleteItem(item));
                            self.sheet_error = None;
                        }
                    }
                    if (shown as u64) < detail.len {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Showing the first {shown} of {}", detail.len))
                                .size(11.5)
                                .color(p.tertiary),
                        );
                    }
                });
            });
        // The editor for the selected or new item sits at the bottom.
        if self.edit.is_some() {
            egui::Panel::bottom("redis-item-editor")
                .frame(
                    egui::Frame::new()
                        .fill(p.chrome)
                        .inner_margin(egui::Margin::symmetric(16, 12)),
                )
                .show(ui, |ui| self.item_editor(ui, worker, key, kind));
        }
        let headers: &[&str] = match kind {
            KeyType::Hash => &["Field", "Value"],
            KeyType::List => &["Value"],
            KeyType::Set => &["Member"],
            KeyType::ZSet => &["Member", "Score"],
            _ => &["ID", "Fields"],
        };
        let mut clicked = None;
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(ui.available_rect_before_wrap()));
        ui.set_clip_rect(ui.max_rect());
        let ui = &mut ui;
        TableBuilder::new(ui)
            .id_salt(("redis-items", key))
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .auto_shrink([false, false])
            .column(Column::exact(grid::row_number_width(shown)))
            .columns(
                Column::initial(260.0).at_least(60.0).clip(true),
                headers.len().saturating_sub(1),
            )
            .column(Column::remainder().at_least(60.0).clip(true))
            .header(grid::ROW_HEIGHT + 2.0, |mut header| {
                header.col(|ui| {
                    grid::header_bg(ui);
                    let label = if kind == KeyType::List { "Index" } else { "#" };
                    ui.label(
                        RichText::new(label)
                            .size(11.5)
                            .color(theme::pal(ui).tertiary),
                    );
                });
                for h in headers {
                    header.col(|ui| {
                        grid::header_bg(ui);
                        ui.label(RichText::new(*h).size(12.0).family(theme::semibold()));
                    });
                }
            })
            .body(|body| {
                body.rows(grid::ROW_HEIGHT, shown, |mut row| {
                    let i = row.index();
                    row.set_selected(self.item_sel == Some(i));
                    let number = if kind == KeyType::List { i } else { i + 1 };
                    row.col(|ui| {
                        ui.label(
                            RichText::new(number.to_string())
                                .size(11.0)
                                .color(theme::pal(ui).tertiary),
                        );
                    });
                    let cells: Vec<String> = match value {
                        KeyValue::Hash(v) => vec![display(&v[i].0), display(&v[i].1)],
                        KeyValue::List(v) | KeyValue::Set(v) => vec![display(&v[i])],
                        KeyValue::ZSet(v) => vec![display(&v[i].0), v[i].1.to_string()],
                        KeyValue::Stream(v) => vec![
                            v[i].0.clone(),
                            v[i].1
                                .iter()
                                .map(|(f, x)| format!("{}={}", display(f), display(x)))
                                .collect::<Vec<_>>()
                                .join("  "),
                        ],
                        _ => Vec::new(),
                    };
                    for c in &cells {
                        let (_, r) = row.col(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(grid::preview(c)).color(theme::pal(ui).text),
                                )
                                .truncate()
                                .selectable(false),
                            );
                        });
                        if r.clicked() {
                            clicked = Some(i);
                        }
                        r.context_menu(|ui| {
                            if ui.button("Copy Value").clicked() {
                                ui.ctx().copy_text(c.clone());
                                ui.close();
                            }
                        });
                    }
                    if row.response().clicked() {
                        clicked = Some(i);
                    }
                });
            });
        if let Some(i) = clicked {
            self.item_sel = Some(i);
            self.edit = item_at(value, i).and_then(|item| {
                let (a, b) = match (&item, value) {
                    (Item::Hash(f), KeyValue::Hash(v)) => (display(f), display(&v[i].1)),
                    (Item::List(_, x), _) => (display(x), String::new()),
                    (Item::Set(m), _) => (display(m), String::new()),
                    (Item::ZSet(m), KeyValue::ZSet(v)) => (display(m), v[i].1.to_string()),
                    _ => return None, // stream entries are not edited
                };
                Some(ItemEdit {
                    old: Some(item),
                    a,
                    b,
                    at_head: false,
                })
            });
        }
    }

    fn item_editor(&mut self, ui: &mut egui::Ui, worker: &Worker, key: &[u8], kind: KeyType) {
        let read_only = self.read_only();
        let Some(edit) = &mut self.edit else { return };
        let new = edit.old.is_none();
        let (label_a, label_b) = match kind {
            KeyType::Hash => ("Field", Some("Value")),
            KeyType::List => ("Value", None),
            KeyType::Set => ("Member", None),
            KeyType::ZSet => ("Member", Some("Score")),
            _ => ("Field", Some("Value")),
        };
        let title = match (new, kind) {
            (true, KeyType::Hash) => "New Field",
            (true, KeyType::Stream) => "New Entry",
            (true, KeyType::Set | KeyType::ZSet) => "New Member",
            (true, _) => "New Element",
            (false, KeyType::List) => "Edit Element",
            (false, KeyType::Hash) => "Edit Field",
            (false, _) => "Edit Member",
        };
        ui.label(theme::title(title, 13.0));
        ui.add_space(6.0);
        egui::Grid::new("redis-item-grid")
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                ui.label(RichText::new(label_a).color(theme::secondary(ui)));
                let multiline = label_b.is_none() || kind == KeyType::ZSet;
                if multiline && kind != KeyType::ZSet {
                    ui.add_enabled(
                        !read_only,
                        egui::TextEdit::multiline(&mut edit.a)
                            .code_editor()
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                } else {
                    ui.add_enabled(
                        !read_only,
                        egui::TextEdit::singleline(&mut edit.a).desired_width(f32::INFINITY),
                    );
                }
                ui.end_row();
                if let Some(lb) = label_b {
                    ui.label(RichText::new(lb).color(theme::secondary(ui)));
                    if kind == KeyType::ZSet {
                        ui.add_enabled(
                            !read_only,
                            egui::TextEdit::singleline(&mut edit.b).desired_width(120.0),
                        );
                    } else {
                        ui.add_enabled(
                            !read_only,
                            egui::TextEdit::multiline(&mut edit.b)
                                .code_editor()
                                .desired_rows(4)
                                .desired_width(f32::INFINITY),
                        );
                    }
                    ui.end_row();
                }
                if new && kind == KeyType::List {
                    ui.label(RichText::new("Add to").color(theme::secondary(ui)));
                    theme::segmented(ui, &mut edit.at_head, &[(false, "End"), (true, "Start")]);
                    ui.end_row();
                }
            });
        let mut save = false;
        let mut cancel = false;
        let mut delete = false;
        theme::dialog_buttons(ui, |ui| {
            save = theme::primary_button(
                ui,
                if new { "Add" } else { "Save" },
                !read_only && !self.busy,
            )
            .clicked();
            cancel = theme::button(ui, "Cancel", true).clicked();
            if !new {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    delete = theme::button(ui, "Delete…", !read_only).clicked();
                });
            }
        });
        if cancel {
            self.edit = None;
            self.item_sel = None;
            return;
        }
        if delete {
            if let Some(item) = edit.old.clone() {
                self.sheet = Some(Sheet::DeleteItem(item));
                self.sheet_error = None;
            }
            return;
        }
        if save {
            let r = redisdb::save_item_commands(
                kind,
                key,
                edit.old.as_ref(),
                &unescape(&edit.a),
                &unescape(&edit.b),
                edit.at_head,
            );
            match r {
                Ok(cmds) => self.write(worker, cmds, After::ReloadKey(key.to_vec())),
                Err(e) => self.status = Some(err_text(e)),
            }
        }
    }

    fn console_ui(&mut self, ui: &mut egui::Ui, worker: &Worker) {
        let p = theme::pal(ui);
        egui::Panel::bottom("redis-console-input")
            .frame(
                egui::Frame::new()
                    .fill(p.chrome)
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("db{}>", self.db.db))
                            .monospace()
                            .color(p.secondary),
                    );
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.console_input)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("Type a command, such as HGETALL user:1, and press Enter")
                            .desired_width(f32::INFINITY),
                    );
                    if self.sheet.is_none() && !r.has_focus() && !self.console_running {
                        r.request_focus();
                    }
                    if r.has_focus() {
                        let (up, down) = ui.input(|i| {
                            (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown))
                        });
                        if up && !self.console_history.is_empty() {
                            let pos = match self.history_pos {
                                Some(p) => p.saturating_sub(1),
                                None => self.console_history.len() - 1,
                            };
                            self.history_pos = Some(pos);
                            self.console_input = self.console_history[pos].clone();
                        }
                        if down {
                            if let Some(pos) = self.history_pos {
                                if pos + 1 < self.console_history.len() {
                                    self.history_pos = Some(pos + 1);
                                    self.console_input = self.console_history[pos + 1].clone();
                                } else {
                                    self.history_pos = None;
                                    self.console_input.clear();
                                }
                            }
                        }
                    }
                    if (r.has_focus() || r.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        self.submit_console(worker);
                    }
                });
            });
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if self.console.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Commands run on this connection's database. \
                                     Up and Down go through earlier commands.",
                                )
                                .color(p.tertiary),
                            );
                        }
                        for (cmd, result) in &self.console {
                            ui.label(
                                RichText::new(format!("> {cmd}"))
                                    .monospace()
                                    .color(p.accent),
                            );
                            let (text, color) = match result {
                                Ok(t) => (t.as_str(), p.text),
                                Err(e) => (e.as_str(), theme::error_color(ui)),
                            };
                            ui.add(
                                egui::Label::new(RichText::new(text).monospace().color(color))
                                    .selectable(true),
                            );
                            ui.add_space(6.0);
                        }
                        if self.console_running {
                            ui.spinner();
                        }
                    });
            });
    }

    fn submit_console(&mut self, worker: &Worker) {
        let line = self.console_input.trim().to_string();
        if line.is_empty() || self.console_running {
            return;
        }
        self.history_pos = None;
        if self.console_history.last() != Some(&line) {
            self.console_history.push(line.clone());
        }
        self.console_input.clear();
        if line.eq_ignore_ascii_case("clear") {
            self.console.clear();
            return;
        }
        let args = match redisdb::split_args(&line) {
            Ok(a) => a,
            Err(e) => {
                self.console.push((line, Err(err_text(e))));
                return;
            }
        };
        let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
        let refuse = match name.as_str() {
            "SELECT" => Some("Use the database menu at the top to switch databases."),
            "MONITOR" | "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "SYNC" | "PSYNC" => {
                Some("This command keeps the connection busy and is not supported here.")
            }
            "QUIT" | "RESET" => Some("Use Disconnect to close the connection."),
            _ => None,
        };
        if let Some(r) = refuse {
            self.console.push((line, Err(r.into())));
            return;
        }
        let writes = !redisdb::is_read_only_command(&name);
        match self.cfg.safe_mode {
            SafeMode::ReadOnly if writes => {
                self.console.push((
                    line,
                    Err("This connection is read-only: the command was not run.".into()),
                ));
            }
            SafeMode::ConfirmWrites if writes => {
                self.sheet = Some(Sheet::Confirm {
                    commands: vec![args],
                    after: None,
                });
            }
            _ => self.run_console(worker, args, writes),
        }
    }

    fn sheets(&mut self, ctx: &egui::Context, worker: &Worker) {
        let Some(sheet) = &mut self.sheet else { return };
        let error = self.sheet_error.clone();
        enum Out {
            Close,
            Run(Vec<Cmd>, After),
            Console(Vec<Vec<u8>>),
            Error(String),
        }
        let mut out = None;
        match sheet {
            Sheet::Rename { key, text } => {
                let title = format!("Rename {}", display(key));
                if let Some(answer) = chrome::prompt(
                    ctx,
                    "redis-rename",
                    &title,
                    "",
                    "New name",
                    text,
                    "",
                    "Rename",
                    error.as_deref(),
                ) {
                    out = Some(match answer {
                        None => Out::Close,
                        Some(t) if t.is_empty() => Out::Error("Give the key a name.".into()),
                        Some(t) => {
                            let to = unescape(&t);
                            if to == *key {
                                Out::Close
                            } else {
                                Out::Run(
                                    vec![vec![b"RENAMENX".to_vec(), key.clone(), to.clone()]],
                                    After::Renamed {
                                        from: key.clone(),
                                        to,
                                    },
                                )
                            }
                        }
                    });
                }
            }
            Sheet::Ttl { key, text } => {
                if let Some(answer) = chrome::prompt(
                    ctx,
                    "redis-ttl",
                    "Time to Live",
                    "Seconds, or a time such as 15m, 2h or 1d. Leave empty to keep the key forever.",
                    "Expire in",
                    text,
                    "never",
                    "Set",
                    error.as_deref(),
                ) {
                    out = Some(match answer {
                        None => Out::Close,
                        Some(t) if t.trim().is_empty() => Out::Run(
                            vec![vec![b"PERSIST".to_vec(), key.clone()]],
                            After::ReloadKey(key.clone()),
                        ),
                        Some(t) => match redisdb::parse_ttl(&t) {
                            Ok(s) => Out::Run(
                                vec![vec![b"EXPIRE".to_vec(), key.clone(), s.to_string().into_bytes()]],
                                After::ReloadKey(key.clone()),
                            ),
                            Err(e) => Out::Error(err_text(e)),
                        },
                    });
                }
            }
            Sheet::DeleteKey(key) => {
                let title = format!("Delete {}?", display(key));
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "redis-delete-key",
                    &title,
                    "The key and its value are removed. This cannot be undone.",
                    None,
                    "Delete",
                    true,
                ) {
                    out = Some(if yes {
                        Out::Run(
                            vec![vec![b"DEL".to_vec(), key.clone()]],
                            After::Removed(key.clone()),
                        )
                    } else {
                        Out::Close
                    });
                }
            }
            Sheet::DeleteItem(item) => {
                let what = match item {
                    Item::Hash(f) => format!("the field {}", shorten(&display(f), 40)),
                    Item::List(i, v) => format!("element {i} ({})", shorten(&display(v), 40)),
                    Item::Set(m) | Item::ZSet(m) => {
                        format!("the member {}", shorten(&display(m), 40))
                    }
                    Item::Stream(id) => format!("entry {id}"),
                };
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "redis-delete-item",
                    &format!("Delete {what}?"),
                    "This cannot be undone.",
                    None,
                    "Delete",
                    true,
                ) {
                    out = Some(match (yes, self.selected.clone()) {
                        (true, Some(key)) => Out::Run(
                            redisdb::delete_item_commands(&key, item),
                            After::ReloadKey(key),
                        ),
                        _ => Out::Close,
                    });
                }
            }
            Sheet::Confirm { commands, after } => {
                let code = commands
                    .iter()
                    .map(|c| command_text(c))
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Some(yes) = chrome::confirm(
                    ctx,
                    "redis-confirm",
                    "Run this command?",
                    "This connection asks before changing data.",
                    Some(&code),
                    "Run",
                    false,
                ) {
                    out = Some(match (yes, after.clone()) {
                        (false, _) => Out::Close,
                        (true, Some(a)) => Out::Run(commands.clone(), a),
                        (true, None) => Out::Console(commands[0].clone()),
                    });
                }
            }
            Sheet::NewKey(nk) => {
                let mut answer = None;
                let modal = theme::modal(ctx, egui::Id::unique("redis-new-key")).show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.label(theme::title("New Key", 15.0));
                    ui.add_space(10.0);
                    egui::Grid::new("redis-new-key-grid")
                        .num_columns(2)
                        .spacing([10.0, 8.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("Type").color(theme::secondary(ui)));
                            let opts: Vec<(KeyType, &str)> = KeyType::CREATABLE
                                .iter()
                                .map(|t| (*t, type_name(*t)))
                                .collect();
                            theme::segmented(ui, &mut nk.kind, &opts);
                            ui.end_row();
                            ui.label(RichText::new("Key").color(theme::secondary(ui)));
                            ui.add(
                                egui::TextEdit::singleline(&mut nk.name)
                                    .hint_text("user:42")
                                    .desired_width(f32::INFINITY),
                            );
                            ui.end_row();
                            let (la, lb) = match nk.kind {
                                KeyType::Hash => ("Field", Some("Value")),
                                KeyType::ZSet => ("Member", Some("Score")),
                                KeyType::Set => ("Member", None),
                                _ => ("Value", None),
                            };
                            ui.label(RichText::new(la).color(theme::secondary(ui)));
                            if nk.kind == KeyType::String {
                                ui.add(
                                    egui::TextEdit::multiline(&mut nk.a)
                                        .code_editor()
                                        .desired_rows(4)
                                        .desired_width(f32::INFINITY),
                                );
                            } else {
                                ui.add(
                                    egui::TextEdit::singleline(&mut nk.a)
                                        .desired_width(f32::INFINITY),
                                );
                            }
                            ui.end_row();
                            if let Some(lb) = lb {
                                ui.label(RichText::new(lb).color(theme::secondary(ui)));
                                ui.add(
                                    egui::TextEdit::singleline(&mut nk.b)
                                        .hint_text(if nk.kind == KeyType::ZSet { "0" } else { "" })
                                        .desired_width(f32::INFINITY),
                                );
                                ui.end_row();
                            }
                            ui.label(RichText::new("Expire in").color(theme::secondary(ui)));
                            ui.add(
                                egui::TextEdit::singleline(&mut nk.ttl)
                                    .hint_text("never, or 60, 15m, 2h, 1d")
                                    .desired_width(f32::INFINITY),
                            );
                            ui.end_row();
                        });
                    if let Some(e) = &error {
                        ui.add_space(6.0);
                        ui.label(RichText::new(e).color(theme::error_color(ui)));
                    }
                    theme::dialog_buttons(ui, |ui| {
                        if theme::primary_button(ui, "Create", true).clicked() {
                            answer = Some(true);
                        }
                        if theme::button(ui, "Cancel", true).clicked() {
                            answer = Some(false);
                        }
                    });
                });
                if answer.is_none() && modal.should_close() {
                    answer = Some(false);
                }
                out = match answer {
                    None => None,
                    Some(false) => Some(Out::Close),
                    Some(true) => Some((|| {
                        if nk.name.is_empty() {
                            return Out::Error("Give the key a name.".into());
                        }
                        let ttl = if nk.ttl.trim().is_empty() {
                            None
                        } else {
                            match redisdb::parse_ttl(&nk.ttl) {
                                Ok(s) => Some(s),
                                Err(e) => return Out::Error(err_text(e)),
                            }
                        };
                        let b = if nk.kind == KeyType::ZSet && nk.b.trim().is_empty() {
                            "0".to_string()
                        } else {
                            nk.b.clone()
                        };
                        let key = unescape(&nk.name);
                        match redisdb::create_commands(
                            nk.kind,
                            &key,
                            &unescape(&nk.a),
                            &unescape(&b),
                            ttl,
                        ) {
                            Ok(c) => Out::Run(c, After::Created(key)),
                            Err(e) => Out::Error(err_text(e)),
                        }
                    })()),
                };
            }
        }
        match out {
            None => {}
            Some(Out::Close) => {
                self.sheet = None;
                self.sheet_error = None;
            }
            Some(Out::Error(e)) => self.sheet_error = Some(e),
            Some(Out::Run(cmds, after)) => {
                let confirmed = matches!(self.sheet, Some(Sheet::Confirm { .. }));
                if confirmed {
                    self.sheet = None;
                    self.run_write(worker, cmds, after);
                } else {
                    // Destructive sheets were the confirmation already.
                    let asked =
                        matches!(self.sheet, Some(Sheet::DeleteKey(_) | Sheet::DeleteItem(_)));
                    if asked && self.cfg.safe_mode != SafeMode::ReadOnly {
                        self.sheet = None;
                        self.run_write(worker, cmds, after);
                    } else {
                        self.write(worker, cmds, after);
                    }
                }
            }
            Some(Out::Console(args)) => {
                self.sheet = None;
                self.run_console(worker, args, true);
            }
        }
    }
}

fn shorten(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn item_count(v: &KeyValue) -> usize {
    match v {
        KeyValue::Hash(x) => x.len(),
        KeyValue::List(x) | KeyValue::Set(x) => x.len(),
        KeyValue::ZSet(x) => x.len(),
        KeyValue::Stream(x) => x.len(),
        _ => 0,
    }
}

fn item_at(v: &KeyValue, i: usize) -> Option<Item> {
    Some(match v {
        KeyValue::Hash(x) => Item::Hash(x.get(i)?.0.clone()),
        KeyValue::List(x) => Item::List(i, x.get(i)?.clone()),
        KeyValue::Set(x) => Item::Set(x.get(i)?.clone()),
        KeyValue::ZSet(x) => Item::ZSet(x.get(i)?.0.clone()),
        KeyValue::Stream(x) => Item::Stream(x.get(i)?.0.clone()),
        _ => return None,
    })
}

/// A row of the key list: type tag, then the key name.
fn key_row(ui: &mut egui::Ui, k: &KeyInfo, selected: bool) -> egui::Response {
    let p = theme::pal(ui);
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::click());
    let pill = rect.shrink2(egui::vec2(0.0, 1.0));
    if selected {
        ui.painter()
            .rect_filled(pill, egui::CornerRadius::same(theme::RADIUS), p.selection);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(pill, egui::CornerRadius::same(theme::RADIUS), p.hover);
    }
    let rgb = type_rgb(k.kind);
    let c = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    let tag = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 6.0, rect.center().y - 8.0),
        egui::vec2(36.0, 16.0),
    );
    let (tag_bg, tag_fg) = if selected {
        (egui::Color32::from_white_alpha(50), egui::Color32::WHITE)
    } else {
        (c.gamma_multiply(0.18), c)
    };
    ui.painter()
        .rect_filled(tag, egui::CornerRadius::same(4), tag_bg);
    ui.painter().text(
        tag.center(),
        egui::Align2::CENTER_CENTER,
        type_short(k.kind),
        egui::FontId::new(9.5, theme::semibold()),
        tag_fg,
    );
    let fg = if selected {
        egui::Color32::WHITE
    } else {
        p.text
    };
    let mut right = rect.right() - 6.0;
    if k.ttl_ms.is_some() {
        let r = egui::Rect::from_center_size(
            egui::pos2(right - 6.0, rect.center().y),
            egui::vec2(11.0, 11.0),
        );
        icons::paint(
            ui.painter(),
            r,
            Icon::Clock,
            if selected {
                egui::Color32::WHITE
            } else {
                p.tertiary
            },
        );
        right -= 16.0;
    }
    let text_x = tag.right() + 8.0;
    let galley = ui
        .painter()
        .layout_no_wrap(display(&k.key), egui::FontId::proportional(13.0), fg);
    let clip = egui::Rect::from_min_max(
        egui::pos2(text_x, rect.top()),
        egui::pos2(right, rect.bottom()),
    );
    ui.painter().with_clip_rect(clip).galley(
        egui::pos2(text_x, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    let resp = if let Some(ms) = k.ttl_ms {
        resp.on_hover_text(format!(
            "{}\nExpires in {}",
            display(&k.key),
            redisdb::ttl_text(ms)
        ))
    } else {
        resp
    };
    resp
}
