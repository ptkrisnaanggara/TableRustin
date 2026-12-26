//! A table tab: browse rows with paging, sorting and filters; edit cells,
//! add and delete rows; review the generated SQL and commit it in one
//! transaction. A second view shows columns, indexes and DDL.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use eframe::egui::{self, Key, RichText};
use egui_extras::{Column, TableBuilder};
use tablerustin::config::DbKind;
use tablerustin::db::{ColumnInfo, Database, ResultSet};
use tablerustin::relations::{key_of_column, ForeignKey, Link};
use tablerustin::sql::{self, Browse, Cell, Filter, FilterOp, RowEdit, TableRef};

use super::dialogs::{
    After, ColumnEditor, Dialog, ExportDialog, ExportSource, ImportDialog, IndexEditor,
};
use super::grid::{self, Editing, ROW_HEIGHT};
use super::icons::{self, Icon};
use super::{err_text, plugins_ui, theme, Event, Structure, TableLoad, Worker};
use tablerustin::plugins;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Data,
    Structure,
}

pub struct TableTab {
    pub id: u64,
    pub table: TableRef,
    pub is_view: bool,
    pub view: View,
    kind: DbKind,
    read_only: bool,

    columns: Vec<ColumnInfo>,
    data: ResultSet,
    total: Option<u64>,
    page: usize,
    page_size: usize,
    sort: Option<(String, bool)>,

    pub filters: Vec<Filter>,
    raw_where: String,
    show_filters: bool,
    applied_where: Option<String>,

    loading: bool,
    req: u64,
    error: Option<String>,
    last_sql: String,

    /// Changed cells of loaded rows, by (row, column).
    edits: BTreeMap<(usize, usize), Cell>,
    deleted: BTreeSet<usize>,
    /// New rows; `None` in a cell means "use the column default".
    inserted: Vec<Vec<Option<Cell>>>,
    selected: Option<(usize, usize)>,
    /// Row to bring into view on the next frame (keyboard moves, new rows).
    scroll_to: Option<usize>,
    editing: Option<Editing>,
    show_details: bool,
    show_review: bool,
    committing: bool,
    /// The pending changes are in the database; the reload that shows them
    /// has not ended yet.
    committed: bool,
    pub status: Option<String>,
    /// SQL a plugin asked to open in a new query tab.
    pub open_query: Option<String>,
    /// Formatted values by (column, raw value), for plugin formatters.
    shown: std::collections::HashMap<(usize, String), Option<String>>,

    structure: Option<Structure>,
    structure_loading: bool,
    structure_error: Option<String>,
    /// A dialog the workspace should open.
    pub request: Option<Dialog>,
    /// Earlier states of the pending changes, for Undo and Redo.
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The cell last changed and when: typing in one cell is one undo step.
    last_change: Option<((usize, usize), std::time::Instant)>,
    /// The cell shown in the Quick Look window.
    quick_look: Option<(usize, usize)>,
    /// Rows of another table to show, for the workspace.
    pub open_link: Option<Link>,
    /// The filters of the link this tab was opened for. The sidebar opens
    /// the whole table in a tab of its own.
    pub link: Option<Vec<Filter>>,
}

/// The pending changes at one moment.
#[derive(Clone)]
struct Snapshot {
    edits: BTreeMap<(usize, usize), Cell>,
    deleted: BTreeSet<usize>,
    inserted: Vec<Vec<Option<Cell>>>,
}

impl TableTab {
    pub fn new(id: u64, table: TableRef, is_view: bool, kind: DbKind, read_only: bool) -> Self {
        Self {
            id,
            table,
            is_view,
            view: View::Data,
            kind,
            read_only: read_only || is_view,
            columns: Vec::new(),
            data: ResultSet::default(),
            total: None,
            page: 0,
            page_size: 300,
            sort: None,
            filters: Vec::new(),
            raw_where: String::new(),
            show_filters: false,
            applied_where: None,
            loading: false,
            req: 0,
            error: None,
            last_sql: String::new(),
            edits: BTreeMap::new(),
            deleted: BTreeSet::new(),
            inserted: Vec::new(),
            selected: None,
            scroll_to: None,
            editing: None,
            show_details: false,
            show_review: false,
            committing: false,
            committed: false,
            status: None,
            open_query: None,
            shown: Default::default(),
            structure: None,
            structure_loading: false,
            structure_error: None,
            request: None,
            undo: Vec::new(),
            redo: Vec::new(),
            last_change: None,
            quick_look: None,
            open_link: None,
            link: None,
        }
    }

    /// Starts with a link's filters applied.
    pub fn filter_by(&mut self, filters: Vec<Filter>) {
        self.filters = filters.clone();
        self.applied_where = sql::where_clause(self.kind, &self.filters, "");
        self.show_filters = true;
        self.link = Some(filters);
    }

    /// Reloads columns, data and (if it was shown) the structure, after the
    /// table was changed elsewhere. Pending changes are kept.
    pub fn reload_all(&mut self, worker: &Worker, db: &Arc<Database>) {
        if self.may_reload("loading the new rows") {
            self.load(worker, db, true);
        }
        if self.structure.is_some() || self.view == View::Structure {
            self.load_structure(worker, db);
        }
    }

    pub fn title(&self) -> String {
        match &self.link {
            Some(f) if *f == self.filters => {
                let values: Vec<&str> = f.iter().map(|f| f.value.as_str()).collect();
                format!("{} · {}", self.table.name, values.join(", "))
            }
            _ => self.table.name.clone(),
        }
    }

    pub fn pending_count(&self) -> usize {
        let edited_rows: BTreeSet<usize> = self
            .edits
            .keys()
            .map(|(r, _)| *r)
            .filter(|r| !self.deleted.contains(r))
            .collect();
        edited_rows.len() + self.deleted.len() + self.inserted.len()
    }

    fn column_names(&self) -> Vec<String> {
        if !self.data.columns.is_empty() {
            self.data.columns.clone()
        } else {
            self.columns.iter().map(|c| c.name.clone()).collect()
        }
    }

    fn loaded_rows(&self) -> usize {
        self.data.rows.len()
    }

    fn total_rows(&self) -> usize {
        self.data.rows.len() + self.inserted.len()
    }

    /// Loading rows drops the pending changes, so whatever loads them asks
    /// this first. If there are any, says so and returns false.
    fn may_reload(&mut self, before: &str) -> bool {
        // What is being typed counts too.
        self.commit_editing();
        if self.pending_count() == 0 {
            return true;
        }
        self.status = Some(format!("Commit or discard your changes before {before}."));
        false
    }

    /// Whether rows cannot be changed right now: changes made while others
    /// are on their way would be lost, or land on the wrong row.
    fn locked(&self) -> bool {
        self.read_only || self.loading || self.committing
    }

    // ---- loading -------------------------------------------------------

    /// Reloads the current page. With `reload_columns`, the column list too.
    pub fn load(&mut self, worker: &Worker, db: &Arc<Database>, reload_columns: bool) {
        self.req += 1;
        self.loading = true;
        self.error = None;
        let browse = Browse {
            where_clause: self.applied_where.clone(),
            order_by: self.sort.clone(),
            limit: self.page_size,
            offset: self.page * self.page_size,
        };
        let select = sql::select_sql(self.kind, &self.table, &browse);
        let count = sql::count_sql(self.kind, &self.table, self.applied_where.as_deref());
        self.last_sql = select.clone();
        let need_columns = reload_columns || self.columns.is_empty();
        let (db, table, tab, req) = (db.clone(), self.table.clone(), self.id, self.req);
        worker.spawn(async move {
            let result = async {
                let columns = if need_columns {
                    Some(db.columns(&table).await?)
                } else {
                    None
                };
                let data = db.run(&select).await?;
                let total = db
                    .run(&count)
                    .await
                    .ok()
                    .and_then(|r| r.rows.first()?.first()?.as_deref()?.parse().ok());
                Ok(TableLoad {
                    columns,
                    data,
                    total,
                })
            }
            .await
            .map_err(err_text);
            Event::TableLoaded { tab, req, result }
        });
    }

    pub fn load_structure(&mut self, worker: &Worker, db: &Arc<Database>) {
        self.structure_loading = true;
        self.structure_error = None;
        let (db, table, tab) = (db.clone(), self.table.clone(), self.id);
        worker.spawn(async move {
            let result = async {
                let columns = db.columns(&table).await?;
                let indexes = db.indexes(&table).await?;
                let ddl = db
                    .ddl(&table, &columns)
                    .await
                    .unwrap_or_else(|e| format!("-- {}", tablerustin::db::error_text(&e)));
                Ok(Structure {
                    columns,
                    indexes,
                    ddl,
                })
            }
            .await
            .map_err(err_text);
            Event::StructureLoaded { tab, result }
        });
    }

    pub fn on_loaded(&mut self, req: u64, result: Result<TableLoad, String>) {
        if req != self.req {
            return; // An older request finished after a newer one started.
        }
        self.loading = false;
        let committed = std::mem::take(&mut self.committed);
        match result {
            Ok(load) => {
                if let Some(cols) = load.columns {
                    self.columns = cols;
                }
                self.data = load.data;
                self.total = load.total;
                self.discard_changes();
                // The old steps point at rows that may have moved.
                self.undo.clear();
                self.redo.clear();
                self.quick_look = None;
                if let Some((r, c)) = self.selected {
                    if r >= self.total_rows() || c >= self.column_names().len() {
                        self.selected = None;
                    }
                }
            }
            Err(e) => {
                self.error = Some(e);
                if committed {
                    // Already saved: a second commit would add rows twice.
                    self.discard_changes();
                    self.undo.clear();
                    self.redo.clear();
                }
            }
        }
    }

    pub fn on_structure(&mut self, result: Result<Structure, String>) {
        self.structure_loading = false;
        match result {
            Ok(s) => self.structure = Some(s),
            Err(e) => self.structure_error = Some(e),
        }
    }

    pub fn on_committed(
        &mut self,
        result: Result<u64, String>,
        worker: &Worker,
        db: &Arc<Database>,
    ) {
        self.committing = false;
        match result {
            Ok(n) => {
                self.show_review = false;
                self.committed = true;
                let changes = self.pending_count() as u64;
                // ClickHouse does not count the rows its mutations change.
                self.status = Some(if self.kind == DbKind::ClickHouse && n == 0 {
                    "Committed.".to_string()
                } else if n < changes {
                    format!(
                        "Committed, but only {n} of {changes} rows changed: \
                         the others were not found."
                    )
                } else {
                    format!("Committed. {n} row(s) affected.")
                });
                self.load(worker, db, false);
            }
            Err(e) => {
                self.show_review = true;
                self.error = Some(e);
            }
        }
    }

    pub fn refresh(&mut self, worker: &Worker, db: &Arc<Database>) {
        match self.view {
            View::Data => {
                if self.may_reload("reloading") {
                    self.load(worker, db, true)
                }
            }
            View::Structure => self.load_structure(worker, db),
        }
    }

    fn apply_filters(&mut self, worker: &Worker, db: &Arc<Database>) {
        if !self.may_reload("filtering") {
            return;
        }
        self.applied_where = sql::where_clause(self.kind, &self.filters, &self.raw_where);
        self.page = 0;
        self.load(worker, db, false);
    }

    // ---- editing -------------------------------------------------------

    /// The value shown in a cell: `None` means DEFAULT (new rows only).
    fn value(&self, row: usize, col: usize) -> Option<Cell> {
        if row < self.loaded_rows() {
            Some(
                self.edits
                    .get(&(row, col))
                    .cloned()
                    .unwrap_or_else(|| self.data.rows[row][col].clone()),
            )
        } else {
            self.inserted[row - self.loaded_rows()][col].clone()
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            edits: self.edits.clone(),
            deleted: self.deleted.clone(),
            inserted: self.inserted.clone(),
        }
    }

    /// Saves the current changes as an undo step. Changes to the same cell
    /// in quick succession (typing) make one step.
    fn remember(&mut self, cell: Option<(usize, usize)>) {
        let now = std::time::Instant::now();
        if let (Some(c), Some((last, at))) = (cell, self.last_change) {
            if c == last && now.duration_since(at) < std::time::Duration::from_secs(1) {
                self.last_change = Some((c, now));
                return;
            }
        }
        self.undo.push(self.snapshot());
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.last_change = cell.map(|c| (c, now));
    }

    fn restore(&mut self, s: Snapshot) {
        self.edits = s.edits;
        self.deleted = s.deleted;
        self.inserted = s.inserted;
        self.editing = None;
        self.last_change = None;
        if let Some((r, _)) = self.selected {
            if r >= self.total_rows() {
                self.selected = None;
            }
        }
    }

    fn undo(&mut self) -> bool {
        if self.locked() {
            return false;
        }
        let Some(s) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(s);
        true
    }

    fn redo(&mut self) -> bool {
        if self.locked() {
            return false;
        }
        let Some(s) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(s);
        true
    }

    fn set_value(&mut self, row: usize, col: usize, value: Cell) {
        if self.locked() {
            return;
        }
        self.remember(Some((row, col)));
        if row < self.loaded_rows() {
            if self.data.rows[row][col] == value {
                self.edits.remove(&(row, col));
            } else {
                self.edits.insert((row, col), value);
            }
        } else {
            let i = row - self.loaded_rows();
            if let Some(r) = self.inserted.get_mut(i) {
                r[col] = Some(value);
            }
        }
    }

    fn set_default(&mut self, row: usize, col: usize) {
        if row >= self.loaded_rows() && !self.locked() {
            self.remember(None);
            let i = row - self.loaded_rows();
            if let Some(r) = self.inserted.get_mut(i) {
                r[col] = None;
            }
        }
    }

    fn is_edited(&self, row: usize, col: usize) -> bool {
        self.edits.contains_key(&(row, col))
    }

    fn add_row(&mut self, copy_from: Option<usize>) {
        if self.locked() {
            return;
        }
        let names = self.column_names();
        let pk: BTreeSet<&str> = self
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.as_str())
            .collect();
        let row: Vec<Option<Cell>> = match copy_from {
            // Copy every value except the primary key, which must differ.
            Some(src) => (0..names.len())
                .map(|c| {
                    if pk.contains(names[c].as_str()) {
                        None
                    } else {
                        self.value(src, c)
                    }
                })
                .collect(),
            None => vec![None; names.len()],
        };
        self.remember(None);
        self.inserted.push(row);
        let r = self.total_rows() - 1;
        self.selected = Some((r, 0));
        self.scroll_to = Some(r);
    }

    fn toggle_delete(&mut self, row: usize) {
        if self.locked() {
            return;
        }
        self.remember(None);
        if row >= self.loaded_rows() {
            self.inserted.remove(row - self.loaded_rows());
            self.selected = None;
            self.editing = None;
        } else if !self.deleted.remove(&row) {
            self.deleted.insert(row);
        }
    }

    pub fn discard_changes(&mut self) {
        if self.pending_count() > 0 {
            self.remember(None);
        }
        self.edits.clear();
        self.deleted.clear();
        self.inserted.clear();
        self.editing = None;
        self.show_review = false;
    }

    fn key_columns(&self) -> (Vec<usize>, bool) {
        let names = self.column_names();
        let pk: Vec<usize> = self
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .filter_map(|c| names.iter().position(|n| *n == c.name))
            .collect();
        if pk.is_empty() {
            ((0..names.len()).collect(), false)
        } else {
            (pk, true)
        }
    }

    /// The edits waiting to be committed, in the order they will run.
    fn pending_edits(&self) -> Vec<RowEdit> {
        let names = self.column_names();
        let (key_cols, _) = self.key_columns();
        let key = |r: usize| -> Vec<(String, Cell)> {
            key_cols
                .iter()
                .map(|&c| (names[c].clone(), self.data.rows[r][c].clone()))
                .collect()
        };
        let mut out = Vec::new();
        for &r in &self.deleted {
            out.push(RowEdit::Delete { key: key(r) });
        }
        let mut by_row: BTreeMap<usize, Vec<(String, Cell)>> = BTreeMap::new();
        for ((r, c), v) in &self.edits {
            if !self.deleted.contains(r) {
                by_row
                    .entry(*r)
                    .or_default()
                    .push((names[*c].clone(), v.clone()));
            }
        }
        for (r, changes) in by_row {
            out.push(RowEdit::Update {
                key: key(r),
                changes,
            });
        }
        for row in &self.inserted {
            let values = row
                .iter()
                .enumerate()
                .filter_map(|(c, v)| v.clone().map(|v| (names[c].clone(), v)))
                .collect();
            out.push(RowEdit::Insert { values });
        }
        out
    }

    pub fn pending_sql(&self) -> Vec<String> {
        self.pending_edits()
            .iter()
            .map(|e| sql::typed_edit_sql(self.kind, &self.table, e, &self.columns))
            .collect()
    }

    pub fn commit(&mut self, worker: &Worker, db: &Arc<Database>) {
        if self.read_only || self.committing {
            return;
        }
        self.commit_editing();
        let statements = self.pending_sql();
        if statements.is_empty() {
            return;
        }
        self.committing = true;
        self.error = None;
        let (db, tab) = (db.clone(), self.id);
        worker.spawn(async move {
            let result = db.run_edits(statements).await.map_err(err_text);
            Event::Committed { tab, result }
        });
    }

    fn start_editing(&mut self, row: usize, col: usize) {
        if self.locked() || self.deleted.contains(&row) {
            return;
        }
        let text = self.value(row, col).flatten().unwrap_or_default();
        self.editing = Some(Editing {
            row,
            col,
            text,
            focus: true,
        });
        self.selected = Some((row, col));
    }

    fn commit_editing(&mut self) {
        if let Some(e) = self.editing.take() {
            let current = self.value(e.row, e.col);
            // Leave NULL and DEFAULT alone unless something was typed.
            let unchanged_null = matches!(current, None | Some(None)) && e.text.is_empty();
            if !unchanged_null && current != Some(Some(e.text.clone())) {
                self.set_value(e.row, e.col, Some(e.text));
            }
        }
    }

    // ---- UI ------------------------------------------------------------

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        db: &Arc<Database>,
        keys: &[ForeignKey],
    ) {
        self.shortcuts(ui, worker, db);
        self.toolbar(ui, worker, db);
        match self.view {
            View::Data => self.data_view(ui, worker, db, keys),
            View::Structure => {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| self.structure_view(ui, db.kind, keys));
            }
        }
        self.review_window(ui.ctx(), worker, db);
        self.quick_look_window(ui.ctx());
    }

    pub fn structure_missing(&self) -> bool {
        self.structure.is_none() && !self.structure_loading
    }

    fn shortcuts(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        use super::keymap::{self as km, pressed, Action as K};
        if km::blocked() {
            return;
        }
        let ctx = ui.ctx().clone();
        let key = |a: K| ctx.input_mut(|i| pressed(i, a));
        let free = ctx.memory(|m| m.focused().is_none()) && self.editing.is_none();

        if key(K::Commit) && self.view == View::Data && self.pending_count() > 0 {
            self.commit(worker, db);
        }
        if key(K::PreviewChanges) && self.pending_count() > 0 {
            self.show_review = true;
        }
        if key(K::DiscardChanges) && self.pending_count() > 0 {
            self.discard_changes();
            self.status = Some("Changes discarded. Undo brings them back.".into());
        }
        // In a text field Cmd+Z undoes typing, so only take it otherwise.
        if free && key(K::Undo) && !self.undo() {
            self.status = Some("Nothing to undo.".into());
        }
        if free && key(K::Redo) && !self.redo() {
            self.status = Some("Nothing to redo.".into());
        }
        if key(K::Filter) {
            self.show_filters = !self.show_filters;
            self.view = View::Data;
        }
        if key(K::Export) {
            self.request = Some(Dialog::Export(ExportDialog::new(
                &self.table.name,
                ExportSource::Table {
                    table: self.table.clone(),
                    where_clause: self.applied_where.clone(),
                },
            )));
        }
        if self.view != View::Data || !free {
            return;
        }
        let (rows, cols) = (self.total_rows(), self.column_names().len());
        let can_edit = !self.locked();
        if key(K::AddRow) && can_edit {
            self.add_row(None);
        }
        let next_page = key(K::NextPage);
        let prev_page = key(K::PreviousPage);
        if next_page || prev_page {
            let pages = self
                .total
                .map(|t| (t as usize).div_ceil(self.page_size).max(1));
            let target = if next_page {
                let more = match pages {
                    Some(p) => self.page + 1 < p,
                    None => self.data.rows.len() == self.page_size,
                };
                more.then_some(self.page + 1)
            } else {
                self.page.checked_sub(1)
            };
            match target {
                Some(_) if self.pending_count() > 0 => {
                    self.status =
                        Some("Commit or discard your changes before changing page.".into());
                }
                Some(p) => {
                    self.page = p;
                    self.load(worker, db, false);
                }
                None => {}
            }
        }
        if key(K::RowDetails) {
            self.show_details = !self.show_details;
        }
        // Paste rows: Cmd+V arrives as a paste event, not as a key.
        let pasted = ctx.input_mut(|i| {
            let mut text = None;
            i.events.retain(|e| match e {
                egui::Event::Paste(t) if text.is_none() => {
                    text = Some(t.clone());
                    false
                }
                _ => true,
            });
            text
        });
        if let Some(text) = pasted.filter(|_| can_edit && cols > 0) {
            let n = self.paste_rows(&text);
            self.status = Some(format!("Pasted {n} new row(s)."));
        }
        if key(K::PasteCells) && can_edit {
            if let Some((r, c)) = self.selected {
                match arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
                    Ok(text) => {
                        let n = self.paste_cells(r, c, &text);
                        self.status = Some(format!("Pasted into {n} cell(s)."));
                    }
                    Err(e) => self.status = Some(format!("Could not read the clipboard: {e}")),
                }
            }
        }

        let Some((r, c)) = self.selected else { return };
        if rows == 0 || cols == 0 || r >= rows {
            return;
        }
        if key(K::DuplicateRow) && can_edit {
            self.add_row(Some(r));
            return;
        }
        if key(K::QuickLook) {
            self.quick_look = Some((r, c));
        }
        if key(K::CopyCell) {
            ctx.copy_text(self.value(r, c).flatten().unwrap_or_default());
            self.status = Some("Copied the cell.".into());
        }
        // Copy rows: Cmd+C arrives as a copy event.
        let copy = ctx.input_mut(|i| {
            let n = i.events.len();
            i.events.retain(|e| !matches!(e, egui::Event::Copy));
            i.events.len() != n
        });
        if copy {
            let line: Vec<String> = (0..cols)
                .map(|c| self.value(r, c).flatten().unwrap_or_default())
                .collect();
            ctx.copy_text(line.join("\t"));
            self.status = Some("Copied the row (tab-separated).".into());
        }
        if key(K::DeleteRow) {
            self.toggle_delete(r);
            return;
        }
        let mut next = (r, c);
        if key(K::FirstRow) {
            next.0 = 0;
        }
        if key(K::LastRow) {
            next.0 = rows - 1;
        }
        let pressed_plain = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        if pressed_plain(Key::ArrowDown) {
            next.0 = (r + 1).min(rows - 1);
        }
        if pressed_plain(Key::ArrowUp) {
            next.0 = r.saturating_sub(1);
        }
        if pressed_plain(Key::ArrowRight) || pressed_plain(Key::Tab) {
            next.1 = (c + 1).min(cols - 1);
        }
        if pressed_plain(Key::ArrowLeft) {
            next.1 = c.saturating_sub(1);
        }
        if next != (r, c) {
            self.selected = Some(next);
            self.scroll_to = Some(next.0);
        }
        if pressed_plain(Key::Enter) {
            self.start_editing(r, c);
        }
        if pressed_plain(Key::Escape) {
            self.selected = None;
            self.quick_look = None;
        }
    }

    /// Adds a new row for every line of tab-separated text. Returns how
    /// many rows were added.
    fn paste_rows(&mut self, text: &str) -> usize {
        let cols = self.column_names().len();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            return 0;
        }
        self.remember(None);
        for line in &lines {
            let mut row: Vec<Option<Cell>> = vec![None; cols];
            for (c, v) in line.split('\t').take(cols).enumerate() {
                row[c] = Some(Some(v.to_string()));
            }
            self.inserted.push(row);
        }
        let r = self.total_rows() - 1;
        self.selected = Some((r, 0));
        self.scroll_to = Some(r);
        lines.len()
    }

    /// Writes tab-separated text into the cells from (`row`, `col`) on:
    /// columns across, lines down. Returns how many cells changed.
    fn paste_cells(&mut self, row: usize, col: usize, text: &str) -> usize {
        let (rows, cols) = (self.total_rows(), self.column_names().len());
        self.remember(None);
        // One undo step for the whole paste.
        self.last_change = None;
        let saved = self.undo.len();
        let mut n = 0;
        for (dr, line) in text.lines().enumerate() {
            let r = row + dr;
            if r >= rows {
                break;
            }
            if self.deleted.contains(&r) {
                continue;
            }
            for (dc, v) in line.split('\t').enumerate() {
                let c = col + dc;
                if c >= cols {
                    break;
                }
                self.set_value(r, c, Some(v.to_string()));
                n += 1;
            }
        }
        self.undo.truncate(saved);
        self.last_change = None;
        n
    }

    /// A window with the whole value of one cell.
    fn quick_look_window(&mut self, ctx: &egui::Context) {
        let Some((r, c)) = self.quick_look else {
            return;
        };
        if r >= self.total_rows() || c >= self.column_names().len() {
            self.quick_look = None;
            return;
        }
        let name = self.column_names()[c].clone();
        let value = self.value(r, c);
        let text = match &value {
            None => "DEFAULT".to_string(),
            Some(None) => "NULL".to_string(),
            Some(Some(v)) => pretty_json(v).unwrap_or_else(|| v.clone()),
        };
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique(("quick-look", self.id))).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.horizontal(|ui| {
                ui.label(theme::title(&name, 15.0));
                ui.label(
                    RichText::new(format!("row {}", self.page * self.page_size + r + 1))
                        .color(theme::pal(ui).secondary),
                );
            });
            ui.add_space(8.0);
            theme::code_block(ui, &text, 360.0);
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Done", true).clicked() {
                    close = true;
                }
                if theme::button(ui, "Copy", true).clicked() {
                    ui.ctx().copy_text(text.clone());
                }
            });
        });
        if close || modal.should_close() {
            self.quick_look = None;
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        let p = theme::pal(ui);
        egui::Frame::new()
            .fill(p.content)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let before = self.view;
                    theme::segmented(
                        ui,
                        &mut self.view,
                        &[(View::Data, "Data"), (View::Structure, "Structure")],
                    );
                    if before != self.view
                        && self.view == View::Structure
                        && self.structure.is_none()
                    {
                        self.load_structure(worker, db);
                    }
                    ui.add_space(10.0);
                    if theme::icon_button(
                        ui,
                        Icon::Reload,
                        &super::keymap::tip("Reload", super::keymap::Action::ReloadWorkspace),
                    )
                    .clicked()
                    {
                        self.refresh(worker, db);
                    }
                    if self.view == View::Data {
                        let filter_on = self.show_filters || self.applied_where.is_some();
                        let tip = if self.applied_where.is_some() {
                            super::keymap::tip("Filter is applied", super::keymap::Action::Filter)
                        } else {
                            super::keymap::tip("Filter rows", super::keymap::Action::Filter)
                        };
                        if theme::icon_toggle(ui, Icon::Filter, filter_on, &tip).clicked() {
                            self.show_filters = !self.show_filters;
                            if self.show_filters && self.filters.is_empty() {
                                self.add_filter(None, None);
                            }
                        }
                        if theme::icon_toggle(ui, Icon::Rows, self.show_details, "Row details")
                            .clicked()
                        {
                            self.show_details = !self.show_details;
                        }
                        ui.add_space(8.0);
                        let editable = !self.read_only && !self.column_names().is_empty();
                        let sel_row = self.selected.map(|(r, _)| r);
                        // Groups do not wrap by themselves.
                        if ui.available_size_before_wrap().x < 54.0 {
                            ui.end_row();
                        }
                        ui.add_enabled_ui(editable, |ui| {
                            if theme::icon_button(ui, Icon::Plus, "Add row").clicked() {
                                self.add_row(None);
                            }
                        });
                        let undo = sel_row.is_some_and(|r| self.deleted.contains(&r));
                        ui.add_enabled_ui(editable && sel_row.is_some(), |ui| {
                            let tip = if undo { "Restore row" } else { "Delete row" };
                            if theme::icon_toggle(ui, Icon::Minus, undo, tip).clicked() {
                                if let Some(r) = sel_row {
                                    self.toggle_delete(r);
                                }
                            }
                        });
                        if self.read_only {
                            ui.add_space(8.0);
                            theme::capsule(
                                ui,
                                Icon::Lock,
                                if self.is_view { "View" } else { "Read-only" },
                            );
                        }
                        let n = self.pending_count();
                        if n > 0 {
                            ui.add_space(12.0);
                            ui.spacing_mut().item_spacing.x = 6.0;
                            theme::dot(ui, p.orange, 3.5);
                            let noun = if n == 1 { "change" } else { "changes" };
                            ui.label(RichText::new(format!("{n} {noun}")).color(p.secondary));
                            if theme::toolbar_button(ui, None, "Discard", true).clicked() {
                                self.discard_changes();
                            }
                            if theme::toolbar_button(ui, None, "Review…", true)
                                .on_hover_text("See the SQL that will run")
                                .clicked()
                            {
                                self.commit_editing();
                                self.show_review = true;
                            }
                            if theme::primary_button(ui, "Commit", !self.committing)
                                .on_hover_text(super::keymap::shortcut(
                                    super::keymap::Action::Commit,
                                ))
                                .clicked()
                            {
                                self.commit(worker, db);
                            }
                        }
                    }
                    theme::toolbar_end(ui, ("table", self.id), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if self.view == View::Data {
                            if !self.read_only
                                && theme::icon_button(
                                    ui,
                                    Icon::Upload,
                                    "Import rows from a CSV file",
                                )
                                .clicked()
                            {
                                self.request = Some(Dialog::Import(ImportDialog {
                                    table: self.table.clone(),
                                    path: String::new(),
                                    empty_is_null: true,
                                }));
                            }
                            if theme::icon_button(
                                ui,
                                Icon::Download,
                                "Export every matching row to a file",
                            )
                            .clicked()
                            {
                                self.request = Some(Dialog::Export(ExportDialog::new(
                                    &self.table.name,
                                    ExportSource::Table {
                                        table: self.table.clone(),
                                        where_clause: self.applied_where.clone(),
                                    },
                                )));
                            }
                            if theme::toolbar_button(ui, None, "Copy CSV", true)
                                .on_hover_text("Copy this page as CSV")
                                .clicked()
                            {
                                ui.ctx()
                                    .copy_text(sql::to_csv(&self.data.columns, &self.data.rows));
                                self.status =
                                    Some(format!("Copied {} row(s) as CSV.", self.data.rows.len()));
                            }
                        }
                        if self.loading || self.committing || self.structure_loading {
                            ui.add_space(6.0);
                            ui.spinner();
                        }
                    });
                });
                if self.view == View::Data && self.show_filters {
                    ui.add_space(6.0);
                    self.filter_bar(ui, worker, db);
                }
                if let Some(e) = &self.error {
                    ui.add_space(4.0);
                    theme::status_label(ui, e, false);
                }
            });
        theme::hairline(ui);
    }

    fn add_filter(&mut self, column: Option<String>, value: Option<Cell>) {
        let column = column
            .or_else(|| self.column_names().first().cloned())
            .unwrap_or_default();
        let (op, value) = match value {
            Some(None) => (FilterOp::IsNull, String::new()),
            Some(Some(v)) => (FilterOp::Eq, v),
            None => (FilterOp::Contains, String::new()),
        };
        self.filters.push(Filter {
            enabled: true,
            column,
            op,
            value,
        });
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        let names = self.column_names();
        let mut apply = false;
        let mut remove = None;
        for (i, f) in self.filters.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.checkbox(&mut f.enabled, "");
                egui::ComboBox::from_id_salt(("fcol", i))
                    .selected_text(&f.column)
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for n in &names {
                            ui.selectable_value(&mut f.column, n.clone(), n);
                        }
                    });
                egui::ComboBox::from_id_salt(("fop", i))
                    .selected_text(f.op.label())
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        for op in FilterOp::ALL {
                            ui.selectable_value(&mut f.op, op, op.label());
                        }
                    });
                if f.op.takes_value() {
                    let hint = if matches!(f.op, FilterOp::In | FilterOp::NotIn) {
                        "a, b, c"
                    } else {
                        "value"
                    };
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut f.value)
                            .hint_text(hint)
                            .desired_width(220.0),
                    );
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        apply = true;
                    }
                }
                if theme::icon_button(ui, Icon::Minus, "Remove condition").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.filters.remove(i);
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("WHERE")
                    .monospace()
                    .color(theme::secondary(ui)),
            );
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.raw_where)
                    .hint_text("raw SQL condition, e.g. created_at > now() - interval '1 day'")
                    .code_editor()
                    .desired_width((ui.available_width() - 230.0).max(120.0)),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                apply = true;
            }
            if theme::icon_button(ui, Icon::Plus, "Add condition").clicked() {
                self.add_filter(None, None);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::primary_button(ui, "Apply", true).clicked() {
                    apply = true;
                }
                if theme::button(ui, "Clear", true).clicked() {
                    self.filters.clear();
                    self.raw_where.clear();
                    apply = true;
                }
            });
        });
        if apply {
            self.apply_filters(worker, db);
        }
    }

    fn data_view(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        db: &Arc<Database>,
        keys: &[ForeignKey],
    ) {
        let p = theme::pal(ui);
        egui::Panel::bottom(("pager", self.id))
            .frame(
                egui::Frame::new()
                    .fill(p.chrome)
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| self.pager(ui, worker, db));
        if self.show_details {
            egui::Panel::right(("details", self.id))
                .frame(
                    egui::Frame::new()
                        .fill(p.chrome)
                        .inner_margin(egui::Margin::symmetric(12, 10)),
                )
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| self.details(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.content))
            .show(ui, |ui| {
                if self.column_names().is_empty() {
                    if !self.loading {
                        ui.add_space(20.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("No columns").color(p.tertiary));
                        });
                    }
                    return;
                }
                egui::ScrollArea::horizontal()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.grid(ui, worker, db, keys);
                    });
            });
    }

    fn pager(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let pages = self
                .total
                .map(|t| (t as usize).div_ceil(self.page_size).max(1));
            let can_next = match pages {
                Some(p) => self.page + 1 < p,
                None => self.data.rows.len() == self.page_size,
            };
            let mut go = None;
            ui.add_enabled_ui(self.page > 0, |ui| {
                if theme::icon_button(ui, Icon::ChevronFirst, "First page").clicked() {
                    go = Some(0);
                }
                if theme::icon_button(ui, Icon::ChevronLeft, "Previous page").clicked() {
                    go = Some(self.page - 1);
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(match pages {
                    Some(p) => format!("Page {} of {p}", self.page + 1),
                    None => format!("Page {}", self.page + 1),
                })
                .size(12.0)
                .color(p.secondary),
            );
            ui.add_space(4.0);
            ui.add_enabled_ui(can_next, |ui| {
                if theme::icon_button(ui, Icon::ChevronRight, "Next page").clicked() {
                    go = Some(self.page + 1);
                }
                if let Some(p) = pages {
                    if theme::icon_button(ui, Icon::ChevronLast, "Last page").clicked() {
                        go = Some(p - 1);
                    }
                }
            });
            ui.add_space(8.0);
            let before = self.page_size;
            egui::ComboBox::from_id_salt(("pagesize", self.id))
                .selected_text(format!("{} rows", self.page_size))
                .width(84.0)
                .show_ui(ui, |ui| {
                    for n in [100, 300, 1000, 5000] {
                        ui.selectable_value(&mut self.page_size, n, format!("{n} rows"));
                    }
                });
            if before != self.page_size {
                go = Some(0);
            }
            if let Some(p) = go {
                if self.may_reload("changing page") {
                    self.page = p;
                    self.load(worker, db, false);
                } else {
                    self.page_size = before;
                }
            }

            ui.add_space(10.0);
            let start = self.page * self.page_size;
            let shown = self.data.rows.len();
            let range = if shown == 0 {
                "No rows".to_string()
            } else {
                format!("{}–{}", start + 1, start + shown)
            };
            let of = self
                .total
                .map(|t| format!(" of {t} rows"))
                .unwrap_or_default();
            ui.label(
                RichText::new(format!(
                    "{range}{of}  ·  {} ms",
                    self.data.elapsed.as_millis()
                ))
                .size(12.0)
                .color(p.secondary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(&self.last_sql)
                            .monospace()
                            .size(11.0)
                            .color(p.tertiary),
                    )
                    .truncate(),
                )
                .on_hover_text(&self.last_sql);
            });
        });
    }

    /// The row a key leads to from a row of this grid (or, with `users`, the
    /// rows that lead here).
    fn link_from(&self, r: usize, key: &ForeignKey, users: bool) -> Option<Link> {
        let names = self.column_names();
        let value = |c: &str| {
            let i = names.iter().position(|n| n == c)?;
            self.value(r, i)
        };
        if users {
            key.users(&value)
        } else {
            key.target(&value)
        }
    }

    fn grid(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        db: &Arc<Database>,
        keys: &[ForeignKey],
    ) {
        let names = self.column_names();
        let follow: Vec<Option<&ForeignKey>> = names
            .iter()
            .map(|n| key_of_column(keys, &self.table, n))
            .collect();
        let users: Vec<&ForeignKey> = keys.iter().filter(|k| k.ref_table == self.table).collect();
        let types: Vec<String> = names
            .iter()
            .map(|n| {
                self.columns
                    .iter()
                    .find(|c| &c.name == n)
                    .map(|c| c.data_type.clone())
                    .unwrap_or_default()
            })
            .collect();
        let pks: Vec<bool> = names
            .iter()
            .map(|n| self.columns.iter().any(|c| &c.name == n && c.primary_key))
            .collect();
        let total = self.total_rows();
        let loaded = self.loaded_rows();
        let kind = self.kind;
        // The plugin formatter chosen for each column, as (plugin, function).
        let formats: Vec<Option<(usize, String)>> = {
            let reg = plugins_ui::read();
            (0..names.len())
                .map(|c| {
                    reg.column_format(&self.format_key(c))
                        .map(|(p, f)| (p, f.function.clone()))
                })
                .collect()
        };
        if self.shown.len() > 50_000 {
            self.shown.clear();
        }

        let mut builder = TableBuilder::new(ui)
            // Column widths are remembered by this id, so it names the table
            // and its columns: tab ids repeat across connections.
            .id_salt(("grid", &self.table, &names))
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .auto_shrink([false, false])
            .column(Column::exact(grid::row_number_width(total)));
        for (i, n) in names.iter().enumerate() {
            builder = builder.column(
                Column::initial(grid::initial_width(n, &self.data.rows, i))
                    .at_least(48.0)
                    .clip(true),
            );
        }
        if let Some(r) = self.scroll_to.take() {
            builder = builder.scroll_to_row(r, None);
        }

        let mut sort_click = None;
        let mut actions: Vec<CellAction> = Vec::new();
        builder
            .header(ROW_HEIGHT + 4.0, |mut header| {
                header.col(|ui| {
                    grid::header_bg(ui);
                    ui.label(RichText::new("#").size(11.5).color(theme::pal(ui).tertiary));
                });
                for (i, n) in names.iter().enumerate() {
                    header.col(|ui| {
                        let p = theme::pal(ui);
                        grid::header_bg(ui);
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if pks[i] {
                            let (r, _) = ui
                                .allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
                            icons::paint(ui.painter(), r, Icon::Key, p.orange);
                        }
                        let sorted = match &self.sort {
                            Some((c, asc)) if c == n => Some(*asc),
                            _ => None,
                        };
                        let text = RichText::new(n.as_str())
                            .size(12.0)
                            .family(theme::semibold());
                        let resp = ui
                            .add(
                                egui::Label::new(text)
                                    .truncate()
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text(match follow[i] {
                                Some(k) => format!(
                                    "{n}\n{}\nPoints at {}\nClick to sort",
                                    types[i], k.ref_table.name
                                ),
                                None => format!("{n}\n{}\nClick to sort", types[i]),
                            });
                        if let Some(asc) = sorted {
                            let (r, _) =
                                ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                            icons::paint(
                                ui.painter(),
                                r,
                                if asc {
                                    Icon::ChevronUp
                                } else {
                                    Icon::ChevronDown
                                },
                                p.accent,
                            );
                        }
                        if resp.clicked() {
                            sort_click = Some(n.clone());
                        }
                        let current = formats[i].as_ref().map(|(p, f)| (*p, f.clone()));
                        resp.context_menu(|ui| {
                            column_menu(ui, i, n, current.as_ref(), &mut actions)
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, total, |mut row| {
                    let r = row.index();
                    let is_new = r >= loaded;
                    let is_deleted = self.deleted.contains(&r);
                    row.set_selected(self.selected.is_some_and(|(sr, _)| sr == r));
                    let (_, num) = row.col(|ui| {
                        if is_new || is_deleted {
                            let bg = if is_new {
                                theme::inserted_bg(ui)
                            } else {
                                theme::deleted_bg(ui)
                            };
                            ui.painter().rect_filled(ui.max_rect(), 0.0, bg);
                        }
                        let label = if is_new {
                            "new".to_string()
                        } else {
                            (self.page * self.page_size + r + 1).to_string()
                        };
                        ui.label(
                            RichText::new(label)
                                .size(11.0)
                                .color(theme::pal(ui).tertiary),
                        );
                    });
                    if num.clicked() {
                        actions.push(CellAction::Select(r, 0));
                    }
                    for (c, follow) in follow.iter().copied().enumerate() {
                        let editing_here = self
                            .editing
                            .as_ref()
                            .is_some_and(|e| e.row == r && e.col == c);
                        let selected = self.selected == Some((r, c));
                        let (_, resp) = row.col(|ui| {
                            let bg = if is_deleted {
                                Some(theme::deleted_bg(ui))
                            } else if is_new {
                                Some(theme::inserted_bg(ui))
                            } else if self.is_edited(r, c) {
                                Some(theme::edited_bg(ui))
                            } else {
                                None
                            };
                            if let Some(bg) = bg {
                                ui.painter().rect_filled(ui.max_rect(), 0.0, bg);
                            }
                            if selected && !editing_here {
                                ui.painter().rect_stroke(
                                    ui.max_rect().shrink(1.0),
                                    2.0,
                                    egui::Stroke::new(1.5, ui.visuals().selection.stroke.color),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            // The arrow of a foreign key, right of its value.
                            let link = follow.filter(|_| {
                                !editing_here && matches!(self.value(r, c), Some(Some(_)))
                            });
                            let rest = match link {
                                Some(key) => {
                                    let id = ui.scope_id().with(("follow", r, c));
                                    let (rest, clicked) =
                                        grid::follow_button(ui, id, &key.ref_table.name);
                                    if clicked {
                                        actions.push(CellAction::Follow(
                                            self.link_from(r, key, false),
                                        ));
                                    }
                                    rest
                                }
                                None => ui.max_rect(),
                            };
                            let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(rest));
                            let ui = &mut inside;
                            if editing_here {
                                let e = self.editing.as_mut().unwrap();
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut e.text)
                                        .desired_width(f32::INFINITY)
                                        .margin(egui::Margin::symmetric(2, 0)),
                                );
                                if e.focus {
                                    resp.request_focus();
                                    e.focus = false;
                                }
                                if resp.lost_focus() {
                                    if ui.input(|i| i.key_pressed(Key::Escape)) {
                                        actions.push(CellAction::CancelEdit);
                                    } else {
                                        actions.push(CellAction::CommitEdit);
                                    }
                                }
                            } else if let (Some(Some(raw)), Some((plugin, function))) =
                                (self.value(r, c), formats.get(c).and_then(Option::as_ref))
                            {
                                let shown = self
                                    .shown
                                    .entry((c, raw.clone()))
                                    .or_insert_with(|| {
                                        let reg = plugins_ui::read();
                                        reg.script(*plugin).and_then(|s| {
                                            s.format(kind, function, &raw).ok().flatten()
                                        })
                                    })
                                    .clone();
                                match shown {
                                    Some(text) => {
                                        grid::formatted_label(ui, &text)
                                            .on_hover_text(grid::preview(&raw));
                                    }
                                    None => grid::cell_label(ui, Some(&Some(raw))),
                                }
                            } else {
                                grid::cell_label(ui, self.value(r, c).as_ref());
                            }
                        });
                        if editing_here {
                            continue;
                        }
                        if resp.clicked() {
                            actions.push(CellAction::Select(r, c));
                        }
                        if resp.double_clicked() {
                            actions.push(CellAction::Edit(r, c));
                        }
                        resp.context_menu(|ui| {
                            self.link_menu(ui, r, follow, &users, &mut actions);
                            self.cell_menu(ui, r, c, &names, &mut actions)
                        });
                    }
                });
            });

        if let Some(col) = sort_click {
            if self.may_reload("sorting") {
                self.sort = match &self.sort {
                    Some((c, true)) if *c == col => Some((col, false)),
                    Some((c, false)) if *c == col => None,
                    _ => Some((col, true)),
                };
                self.page = 0;
                self.load(worker, db, false);
            }
        }
        for a in actions {
            match a {
                CellAction::Select(r, c) => {
                    self.commit_editing();
                    self.selected = Some((r, c));
                }
                CellAction::Edit(r, c) => {
                    self.commit_editing();
                    self.start_editing(r, c);
                }
                CellAction::CommitEdit => self.commit_editing(),
                CellAction::CancelEdit => self.editing = None,
                CellAction::SetNull(r, c) => self.set_value(r, c, None),
                CellAction::SetEmpty(r, c) => self.set_value(r, c, Some(String::new())),
                CellAction::SetDefault(r, c) => self.set_default(r, c),
                CellAction::Revert(r, c) => {
                    self.edits.remove(&(r, c));
                }
                CellAction::Delete(r) => self.toggle_delete(r),
                CellAction::Follow(Some(link)) => self.open_link = Some(link),
                CellAction::Follow(None) => {
                    self.status = Some("Part of this key is NULL, so it points at no row.".into())
                }
                CellAction::Duplicate(r) => self.add_row(Some(r)),
                CellAction::Plugin(plugin, function, target, r, c) => {
                    self.run_plugin(ui.ctx(), plugin, &function, target, r, c)
                }
                CellAction::Display(c, choice) => {
                    let key = self.format_key(c);
                    plugins_ui::write()
                        .set_column_format(&key, choice.as_ref().map(|(p, f)| (*p, f.as_str())));
                    self.shown.clear();
                }
                CellAction::FilterBy(col, value) => {
                    if self.may_reload("filtering") {
                        self.filters.retain(|f| f.column != col);
                        self.add_filter(Some(col), Some(value));
                        self.show_filters = true;
                        self.apply_filters(worker, db);
                    }
                }
            }
        }
    }

    /// Where a cell's foreign key leads, and what leads to its row.
    fn link_menu(
        &self,
        ui: &mut egui::Ui,
        r: usize,
        follow: Option<&ForeignKey>,
        users: &[&ForeignKey],
        actions: &mut Vec<CellAction>,
    ) {
        let mut shown = false;
        if let Some(link) = follow.and_then(|k| self.link_from(r, k, false)) {
            shown = true;
            if ui.button(format!("Go to {}", link.table.name)).clicked() {
                actions.push(CellAction::Follow(Some(link)));
                ui.close();
            }
        }
        if !users.is_empty() && r < self.loaded_rows() {
            shown = true;
            ui.menu_button("Referenced By", |ui| {
                ui.set_min_width(200.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for k in users {
                            let label = format!("{} ({})", k.table.name, k.columns.join(", "));
                            if ui.button(label).clicked() {
                                actions.push(CellAction::Follow(self.link_from(r, k, true)));
                                ui.close();
                            }
                        }
                    });
            });
        }
        if shown {
            ui.separator();
        }
    }

    fn cell_menu(
        &self,
        ui: &mut egui::Ui,
        r: usize,
        c: usize,
        names: &[String],
        actions: &mut Vec<CellAction>,
    ) {
        let value = self.value(r, c);
        let is_new = r >= self.loaded_rows();
        if ui.button("Copy value").clicked() {
            ui.ctx()
                .copy_text(value.clone().flatten().unwrap_or_default());
            ui.close();
        }
        if ui.button("Copy column name").clicked() {
            ui.ctx().copy_text(names[c].clone());
            ui.close();
        }
        if !is_new && ui.button("Copy row as CSV").clicked() {
            let row: Vec<Cell> = (0..names.len())
                .map(|c| self.value(r, c).flatten())
                .collect();
            ui.ctx().copy_text(sql::to_csv(names, &[row]));
            ui.close();
        }
        if !is_new
            && ui
                .button(format!("Filter: {} = this value", names[c]))
                .clicked()
        {
            actions.push(CellAction::FilterBy(
                names[c].clone(),
                value.clone().flatten(),
            ));
            ui.close();
        }
        self.plugin_menu(ui, r, c, is_new, actions);
        if self.read_only {
            return;
        }
        ui.separator();
        if ui.button("Edit").clicked() {
            actions.push(CellAction::Edit(r, c));
            ui.close();
        }
        if ui.button("Set NULL").clicked() {
            actions.push(CellAction::SetNull(r, c));
            ui.close();
        }
        if ui.button("Set empty string").clicked() {
            actions.push(CellAction::SetEmpty(r, c));
            ui.close();
        }
        if is_new && ui.button("Set DEFAULT").clicked() {
            actions.push(CellAction::SetDefault(r, c));
            ui.close();
        }
        if self.is_edited(r, c) && ui.button("Revert cell").clicked() {
            actions.push(CellAction::Revert(r, c));
            ui.close();
        }
        ui.separator();
        if ui.button("Duplicate row").clicked() {
            actions.push(CellAction::Duplicate(r));
            ui.close();
        }
        let del = if self.deleted.contains(&r) {
            "Undo delete"
        } else {
            "Delete row"
        };
        if ui.button(del).clicked() {
            actions.push(CellAction::Delete(r));
            ui.close();
        }
    }

    /// Plugin actions for the cell, its row and the loaded rows.
    fn plugin_menu(
        &self,
        ui: &mut egui::Ui,
        r: usize,
        c: usize,
        is_new: bool,
        actions: &mut Vec<CellAction>,
    ) {
        let reg = plugins_ui::read();
        let mut groups = Vec::new();
        if !is_new {
            groups.push(("Cell", reg.actions(plugins::Target::Cell)));
            groups.push(("Row", reg.actions(plugins::Target::Row)));
        }
        groups.push(("Table", reg.actions(plugins::Target::Table)));
        if groups.iter().all(|(_, a)| a.is_empty()) {
            return;
        }
        ui.separator();
        ui.menu_button("Plugin Actions", |ui| {
            ui.set_min_width(220.0);
            let mut first = true;
            for (label, list) in &groups {
                if list.is_empty() {
                    continue;
                }
                if !first {
                    ui.separator();
                }
                first = false;
                ui.label(
                    RichText::new(*label)
                        .size(11.0)
                        .color(theme::pal(ui).tertiary),
                );
                for a in list {
                    let target = a.item.target;
                    if ui.button(&a.item.title).clicked() {
                        actions.push(CellAction::Plugin(
                            a.plugin,
                            a.item.function.clone(),
                            target,
                            r,
                            c,
                        ));
                        ui.close();
                    }
                }
            }
        });
    }

    /// The key a column's formatter is saved under.
    fn format_key(&self, c: usize) -> String {
        let column = self.column_names().get(c).cloned().unwrap_or_default();
        format!(
            "{}.{}.{}",
            self.table.schema.as_deref().unwrap_or(""),
            self.table.name,
            column
        )
    }

    /// Runs a plugin action and applies what it returned: text to copy, SQL
    /// to open, or edits and rows staged for Review Changes.
    fn run_plugin(
        &mut self,
        ctx: &egui::Context,
        plugin: usize,
        function: &str,
        target: plugins::Target,
        r: usize,
        c: usize,
    ) {
        let names = self.column_names();
        let loaded = self.loaded_rows();
        let rows: Vec<Vec<Cell>> = (0..loaded)
            .map(|r| {
                (0..names.len())
                    .map(|c| self.value(r, c).flatten())
                    .collect()
            })
            .collect();
        let selected = (target != plugins::Target::Table && r < loaded).then_some((r, c));
        let keys: Vec<String> = self
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.clone())
            .collect();
        let result = {
            let reg = plugins_ui::read();
            let Some(script) = reg.script(plugin) else {
                return;
            };
            script.action(
                function,
                &plugins::Context {
                    kind: self.kind,
                    table: &self.table,
                    columns: &names,
                    rows: &rows,
                    keys: &keys,
                    selected,
                },
            )
        };
        let out = match result {
            Ok(o) => o,
            Err(e) => {
                self.status = Some(format!("Plugin error: {e:#}"));
                return;
            }
        };
        let mut said = Vec::new();
        if let Some(text) = out.copy {
            ctx.copy_text(text);
            said.push("Copied to the clipboard.".to_string());
        }
        if let Some(sql) = out.query {
            self.open_query = Some(sql);
        }
        let staged = out.edits.len() + out.new_rows.len();
        if staged > 0 && self.loading {
            self.status = Some(
                "The rows are still loading, so the plugin's changes were not applied.".into(),
            );
            return;
        }
        if staged > 0 && self.locked() {
            self.status =
                Some("This table is read-only, so the plugin's changes were not applied.".into());
            return;
        }
        for e in out.edits {
            if e.row < loaded && e.column < names.len() {
                self.set_value(e.row, e.column, e.value);
            }
        }
        for row in out.new_rows {
            self.inserted.push(row);
        }
        if staged > 0 {
            said.push(format!(
                "Staged {staged} change(s). Review them before you commit."
            ));
        }
        self.status = out
            .message
            .or_else(|| (!said.is_empty()).then(|| said.join(" ")));
    }

    fn details(&mut self, ui: &mut egui::Ui) {
        let Some((r, _)) = self.selected.filter(|(r, _)| *r < self.total_rows()) else {
            ui.label(RichText::new("Select a row to see it here.").color(theme::pal(ui).tertiary));
            return;
        };
        let names = self.column_names();
        let is_new = r >= self.loaded_rows();
        ui.label(
            RichText::new(if is_new {
                "New row".to_string()
            } else {
                format!("Row {}", self.page * self.page_size + r + 1)
            })
            .size(13.5)
            .family(theme::semibold()),
        );
        ui.add_space(8.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (c, name) in names.iter().enumerate() {
                    let ty = self
                        .columns
                        .iter()
                        .find(|x| &x.name == name)
                        .map(|x| x.data_type.clone())
                        .unwrap_or_default();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(name).size(12.0).family(theme::semibold()));
                        ui.label(RichText::new(ty).size(11.0).color(theme::pal(ui).tertiary));
                    });
                    let current = self.value(r, c);
                    let mut text = current.clone().flatten().unwrap_or_default();
                    let hint = match current {
                        None => "DEFAULT",
                        Some(None) => "NULL",
                        Some(Some(_)) => "",
                    };
                    let editable = !self.read_only && !self.deleted.contains(&r);
                    let resp = ui.add_enabled(
                        editable,
                        egui::TextEdit::multiline(&mut text)
                            .hint_text(hint)
                            .desired_rows(1)
                            .desired_width(f32::INFINITY),
                    );
                    if resp.changed() {
                        self.set_value(r, c, Some(text));
                    }
                    if editable {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            if theme::toolbar_button(ui, None, "Set NULL", true).clicked() {
                                self.set_value(r, c, None);
                            }
                            if is_new
                                && theme::toolbar_button(ui, None, "Set DEFAULT", true).clicked()
                            {
                                self.set_default(r, c);
                            }
                        });
                    }
                    ui.add_space(8.0);
                }
            });
    }

    fn review_window(&mut self, ctx: &egui::Context, worker: &Worker, db: &Arc<Database>) {
        if !self.show_review {
            return;
        }
        let statements = self.pending_sql();
        if statements.is_empty() {
            self.show_review = false;
            return;
        }
        let (_, has_pk) = self.key_columns();
        let mut commit = false;
        let mut discard = false;
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique(("review", self.id))).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.label(theme::title("Review Changes", 15.0));
            ui.add_space(2.0);
            let n = statements.len();
            ui.label(
                RichText::new(format!(
                    "{n} statement{} will run in one transaction. If one fails, nothing is changed.",
                    if n == 1 { "" } else { "s" }
                ))
                .color(theme::secondary(ui)),
            );
            if !has_pk && (!self.edits.is_empty() || !self.deleted.is_empty()) {
                ui.add_space(4.0);
                theme::status_label(
                    ui,
                    "This table has no primary key: rows are matched on all their values, so identical rows change together.",
                    false,
                );
            }
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                theme::status_label(ui, e, false);
            }
            ui.add_space(10.0);
            theme::code_block(ui, &statements.join("\n"), 340.0);
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Commit", !self.committing).clicked() {
                    commit = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    close = true;
                }
                if self.committing {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if theme::toolbar_button(ui, None, "Copy SQL", true).clicked() {
                        ui.ctx().copy_text(statements.join("\n"));
                    }
                    if theme::toolbar_button(ui, None, "Discard All", true).clicked() {
                        discard = true;
                    }
                });
            });
        });
        if commit {
            self.commit(worker, db);
        }
        if discard {
            self.discard_changes();
        }
        if close || modal.should_close() {
            self.show_review = false;
        }
    }

    fn structure_view(&mut self, ui: &mut egui::Ui, kind: DbKind, keys: &[ForeignKey]) {
        let p = theme::pal(ui);
        if self.structure_loading {
            ui.spinner();
        }
        if let Some(e) = &self.structure_error {
            theme::status_label(ui, e, false);
        }
        let Some(s) = &self.structure else { return };
        let editable = !self.read_only;
        let table = self.table.clone();
        let mut request = None;
        let section =
            |ui: &mut egui::Ui, title: &str, count: Option<usize>, add: Option<&str>| -> bool {
                let mut clicked = false;
                ui.horizontal(|ui| {
                    ui.label(theme::title(title, 13.5));
                    if let Some(n) = count {
                        ui.label(RichText::new(n.to_string()).color(theme::pal(ui).tertiary));
                    }
                    if let Some(tip) = add {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            clicked =
                                theme::toolbar_button(ui, Some(Icon::Plus), tip, true).clicked();
                        });
                    }
                });
                ui.add_space(4.0);
                clicked
            };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if section(
                    ui,
                    "Columns",
                    Some(s.columns.len()),
                    editable.then_some("Add Column"),
                ) {
                    request = Some(Dialog::Column(ColumnEditor::new(table.clone(), None)));
                }
                theme::card(ui, |ui| {
                    egui::Grid::new(("structure-cols", self.id))
                        .striped(true)
                        .num_columns(6)
                        .min_col_width(60.0)
                        .spacing([20.0, 8.0])
                        .show(ui, |ui| {
                            for h in ["Name", "Type", "Nullable", "Default", "Key", ""] {
                                ui.label(
                                    RichText::new(h)
                                        .size(11.5)
                                        .family(theme::semibold())
                                        .color(p.secondary),
                                );
                            }
                            ui.end_row();
                            for c in &s.columns {
                                ui.label(RichText::new(&c.name).family(theme::semibold()));
                                ui.label(
                                    RichText::new(&c.data_type).monospace().color(p.secondary),
                                );
                                ui.label(
                                    RichText::new(if c.nullable { "Yes" } else { "No" })
                                        .color(p.secondary),
                                );
                                // Blank, not NULL: "no default" is not "DEFAULT NULL".
                                ui.label(
                                    RichText::new(c.default.clone().unwrap_or_default())
                                        .monospace()
                                        .color(p.secondary),
                                );
                                if c.primary_key {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let (r, _) = ui.allocate_exact_size(
                                            egui::vec2(12.0, 12.0),
                                            egui::Sense::hover(),
                                        );
                                        icons::paint(ui.painter(), r, Icon::Key, p.orange);
                                        ui.label(RichText::new("Primary").color(p.secondary));
                                    });
                                } else {
                                    ui.label("");
                                }
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    if editable
                                        && theme::toolbar_button(ui, None, "Edit", true).clicked()
                                    {
                                        request = Some(Dialog::Column(ColumnEditor::new(
                                            table.clone(),
                                            Some(c),
                                        )));
                                    }
                                    if editable
                                        && theme::icon_button(ui, Icon::Trash, "Drop column")
                                            .clicked()
                                    {
                                        request = Some(Dialog::Sql {
                                            title: format!("Drop column {}?", c.name),
                                            statements: tablerustin::ddl::change_sql(
                                                kind,
                                                &table,
                                                &tablerustin::ddl::Change::DropColumn(
                                                    c.name.clone(),
                                                ),
                                            )
                                            .unwrap_or_default(),
                                            danger: true,
                                            after: After::RefreshTable(table.clone()),
                                        });
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });
                ui.add_space(20.0);
                if section(
                    ui,
                    "Indexes",
                    Some(s.indexes.len()),
                    editable.then_some("Add Index"),
                ) {
                    request = Some(Dialog::Index(IndexEditor::new(table.clone(), &s.columns)));
                }
                theme::card(ui, |ui| {
                    if s.indexes.is_empty() {
                        ui.label(RichText::new("No indexes").color(p.tertiary));
                    }
                    egui::Grid::new(("structure-idx", self.id))
                        .striped(true)
                        .num_columns(3)
                        .spacing([20.0, 8.0])
                        .show(ui, |ui| {
                            for i in &s.indexes {
                                ui.label(RichText::new(&i.name).family(theme::semibold()));
                                ui.label(
                                    RichText::new(&i.definition).monospace().color(p.secondary),
                                );
                                // Indexes behind a primary key or constraint are dropped with it.
                                if i.constraint {
                                    ui.label(RichText::new("Constraint").small().color(p.tertiary));
                                } else if editable {
                                    if theme::icon_button(ui, Icon::Trash, "Drop index").clicked() {
                                        request = Some(Dialog::Sql {
                                            title: format!("Drop index {}?", i.name),
                                            statements: tablerustin::ddl::change_sql(
                                                kind,
                                                &table,
                                                &tablerustin::ddl::Change::DropIndex(
                                                    i.name.clone(),
                                                ),
                                            )
                                            .unwrap_or_default(),
                                            danger: true,
                                            after: After::RefreshTable(table.clone()),
                                        });
                                    }
                                } else {
                                    ui.label("");
                                }
                                ui.end_row();
                            }
                        });
                });
                let own: Vec<&ForeignKey> = keys
                    .iter()
                    .filter(|k| k.table == table || k.ref_table == table)
                    .collect();
                if !own.is_empty() {
                    ui.add_space(20.0);
                    section(ui, "Foreign Keys", Some(own.len()), None);
                    theme::card(ui, |ui| {
                        egui::Grid::new(("structure-keys", self.id))
                            .striped(true)
                            .num_columns(3)
                            .spacing([20.0, 8.0])
                            .show(ui, |ui| {
                                for k in own {
                                    let side = |t: &TableRef, c: &[String]| {
                                        format!("{} ({})", t.name, c.join(", "))
                                    };
                                    ui.label(RichText::new(side(&k.table, &k.columns)).monospace());
                                    ui.label(
                                        RichText::new(format!(
                                            "→ {}",
                                            side(&k.ref_table, &k.ref_columns)
                                        ))
                                        .monospace()
                                        .color(p.secondary),
                                    );
                                    ui.label(RichText::new(&k.name).small().color(p.tertiary));
                                    ui.end_row();
                                }
                            });
                    });
                }
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.label(theme::title("Definition", 13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::toolbar_button(ui, None, "Copy", true).clicked() {
                            ui.ctx().copy_text(s.ddl.clone());
                        }
                    });
                });
                ui.add_space(4.0);
                theme::code_block(ui, &s.ddl, f32::INFINITY);
                ui.add_space(12.0);
            });
        if request.is_some() {
            self.request = request;
        }
    }
}

enum CellAction {
    Select(usize, usize),
    Edit(usize, usize),
    CommitEdit,
    CancelEdit,
    SetNull(usize, usize),
    SetEmpty(usize, usize),
    SetDefault(usize, usize),
    Revert(usize, usize),
    Delete(usize),
    /// Open the row a foreign key names; `None` if the key is incomplete.
    Follow(Option<Link>),
    Duplicate(usize),
    FilterBy(String, Cell),
    /// Run a plugin action: (plugin, function, target, cell).
    Plugin(usize, String, plugins::Target, usize, usize),
    /// Pick a plugin formatter for a column, or `None` for the raw value.
    Display(usize, Option<(usize, String)>),
}

/// The right-click menu of a column header: how to display its values.
fn column_menu(
    ui: &mut egui::Ui,
    col: usize,
    name: &str,
    current: Option<&(usize, String)>,
    actions: &mut Vec<CellAction>,
) {
    ui.set_min_width(200.0);
    if ui.button("Copy column name").clicked() {
        ui.ctx().copy_text(name.to_string());
        ui.close();
    }
    let reg = plugins_ui::read();
    let formatters = reg.formatters();
    if formatters.is_empty() {
        return;
    }
    ui.separator();
    ui.label(
        RichText::new("Display as")
            .size(11.0)
            .color(theme::pal(ui).tertiary),
    );
    if ui
        .selectable_label(current.is_none(), "Raw value")
        .clicked()
    {
        actions.push(CellAction::Display(col, None));
        ui.close();
    }
    for f in formatters {
        let on = current.is_some_and(|(p, func)| *p == f.plugin && *func == f.item.function);
        if ui.selectable_label(on, &f.item.title).clicked() {
            actions.push(CellAction::Display(
                col,
                Some((f.plugin, f.item.function.clone())),
            ));
            ui.close();
        }
    }
}

/// JSON values are easier to read indented.
fn pretty_json(v: &str) -> Option<String> {
    let t = v.trim_start();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(v).ok()?;
    serde_json::to_string_pretty(&parsed).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab_with(rows: Vec<Vec<Cell>>, pk: bool) -> TableTab {
        let mut t = TableTab::new(1, TableRef::new(None, "t"), false, DbKind::Sqlite, false);
        t.columns = vec![
            ColumnInfo {
                name: "id".into(),
                data_type: "INTEGER".into(),
                nullable: false,
                default: None,
                primary_key: pk,
            },
            ColumnInfo {
                name: "name".into(),
                data_type: "TEXT".into(),
                nullable: true,
                default: None,
                primary_key: false,
            },
        ];
        t.data = ResultSet {
            columns: vec!["id".into(), "name".into()],
            rows,
            ..Default::default()
        };
        t
    }

    #[test]
    fn pending_sql_covers_all_edit_kinds() {
        let mut t = tab_with(
            vec![
                vec![Some("1".into()), Some("a".into())],
                vec![Some("2".into()), Some("b".into())],
            ],
            true,
        );
        t.set_value(0, 1, Some("A".into()));
        t.set_value(1, 1, Some("x".into()));
        t.toggle_delete(1); // deleting a row drops its edits from the SQL
        t.add_row(Some(0)); // copy of row 0, without the primary key
        t.add_row(None);
        assert_eq!(t.pending_count(), 4);
        assert_eq!(
            t.pending_sql(),
            vec![
                "DELETE FROM \"t\" WHERE \"id\" = '2';",
                "UPDATE \"t\" SET \"name\" = 'A' WHERE \"id\" = '1';",
                "INSERT INTO \"t\" (\"name\") VALUES ('A');",
                "INSERT INTO \"t\" DEFAULT VALUES;",
            ]
        );
    }

    #[test]
    fn links_open_filtered() {
        let mut t = tab_with(vec![vec![Some("1".into()), Some("7".into())]], true);
        let key = ForeignKey {
            name: String::new(),
            table: t.table.clone(),
            columns: vec!["name".into()],
            ref_table: TableRef::new(None, "names"),
            ref_columns: vec!["id".into()],
        };
        let link = t.link_from(0, &key, false).unwrap();
        assert_eq!(link.table.name, "names");
        let mut to = TableTab::new(2, link.table, false, DbKind::Sqlite, false);
        to.filter_by(link.filters);
        assert_eq!(to.applied_where.as_deref(), Some("\"id\" = '7'"));
        assert_eq!(to.title(), "names · 7");
        // An edit that is not committed yet is followed too; NULL is not.
        t.set_value(0, 1, None);
        assert_eq!(t.link_from(0, &key, false), None);
    }

    #[test]
    fn setting_original_value_clears_edit() {
        let mut t = tab_with(vec![vec![Some("1".into()), None]], true);
        t.set_value(0, 1, Some("x".into()));
        assert_eq!(t.pending_count(), 1);
        t.set_value(0, 1, None);
        assert_eq!(t.pending_count(), 0);
    }

    #[test]
    fn no_primary_key_matches_all_columns() {
        let mut t = tab_with(vec![vec![Some("1".into()), None]], false);
        t.set_value(0, 0, Some("5".into()));
        assert_eq!(
            t.pending_sql(),
            vec!["UPDATE \"t\" SET \"id\" = '5' WHERE \"id\" = '1' AND \"name\" IS NULL;"]
        );
    }

    #[test]
    fn read_only_ignores_edits() {
        let mut t = tab_with(vec![vec![Some("1".into()), None]], true);
        t.read_only = true;
        t.set_value(0, 1, Some("x".into()));
        t.toggle_delete(0);
        t.add_row(None);
        assert_eq!(t.pending_count(), 0);
    }

    #[test]
    fn editing_empty_null_cell_keeps_null() {
        let mut t = tab_with(vec![vec![Some("1".into()), None]], true);
        t.start_editing(0, 1);
        t.commit_editing();
        assert_eq!(t.pending_count(), 0);
        t.start_editing(0, 1);
        t.editing.as_mut().unwrap().text = "hi".into();
        t.commit_editing();
        assert_eq!(t.value(0, 1), Some(Some("hi".into())));
    }

    #[test]
    fn reloading_keeps_pending_changes() {
        let w = Worker::new(egui::Context::default());
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = tablerustin::config::ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = dir.path().join("t.sqlite").display().to_string();
        std::fs::write(&cfg.database, b"").unwrap();
        let db = w.rt.block_on(Database::connect(&cfg)).unwrap();
        let mut t = tab_with(vec![vec![Some("1".into()), Some("a".into())]], true);
        // A cell still being typed in counts as a change.
        t.start_editing(0, 1);
        t.editing.as_mut().unwrap().text = "typed".into();
        t.refresh(&w, &db);
        t.apply_filters(&w, &db);
        t.reload_all(&w, &db);
        assert!(!t.loading);
        assert_eq!(t.value(0, 1), Some(Some("typed".into())));
        assert!(t
            .status
            .as_deref()
            .unwrap()
            .starts_with("Commit or discard"));
        assert!(t.undo());
        assert_eq!(t.pending_count(), 0);
        // Nothing pending: it loads, and no change can slip in meanwhile.
        t.refresh(&w, &db);
        assert!(t.loading);
        t.set_value(0, 1, Some("lost".into()));
        t.add_row(None);
        t.toggle_delete(0);
        assert_eq!(t.pending_count(), 0);
    }

    #[test]
    fn a_failed_reload_after_a_commit_does_not_offer_it_again() {
        let mut t = tab_with(vec![vec![Some("1".into()), Some("a".into())]], true);
        t.add_row(None);
        t.committed = true;
        t.on_loaded(t.req, Err("gone".into()));
        assert_eq!(t.pending_count(), 0);
        assert!(!t.undo());
    }
}
