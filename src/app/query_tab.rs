//! A SQL query tab: an editor with highlighting and a result per statement.

use std::collections::BTreeMap;
use std::sync::Arc;

use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::{self, text::LayoutJob, Color32, FontId, Key, RichText, TextFormat};
use tablerustin::complete::{self, Catalog, Item, ItemKind};
use tablerustin::config::{DbKind, SafeMode};
use tablerustin::db::{Database, StatementOutcome};
use tablerustin::explain;
use tablerustin::history::QueryLog;
use tablerustin::multicursor::{self, Caret};
use tablerustin::params;
use tablerustin::relations::{ForeignKey, Link};
use tablerustin::session::{Cancel, QuerySession, RunOptions};
use tablerustin::source::Source;
use tablerustin::sql;

use super::dialogs::{Dialog, ExportDialog, ExportSource};
use super::icons::Icon;
use super::plan_ui::{self, PlanView};
use super::result_edit::ResultEdit;
use super::{grid, theme, Event, Worker};

/// The open autocomplete list.
struct Completion {
    items: Vec<complete::Item>,
    selected: usize,
    /// Char range of the word being replaced.
    start: usize,
    cursor: usize,
}

/// Statements waiting for the values of their parameters.
struct Ask {
    /// The text as written, for the history.
    text: String,
    statements: Vec<String>,
    names: Vec<String>,
    then: Then,
    /// Put the cursor in this field, or the next one that takes text.
    focus: Option<usize>,
}

#[derive(Clone, Copy)]
enum Then {
    Run,
    Explain { analyze: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum SidePanel {
    None,
    History,
    Saved,
}

pub struct QueryTab {
    pub id: u64,
    pub title: String,
    pub sql: String,
    /// The text as it was opened, saved or last run (which the history
    /// keeps): nothing is lost with it.
    kept: String,
    kind: DbKind,
    outcomes: Vec<StatementOutcome>,
    active_result: usize,
    pub running: bool,
    /// The tab's own connection, opened on the first run.
    session: Option<Arc<QuerySession>>,
    /// Stops the current run.
    cancel: Arc<Cancel>,
    /// Statements waiting for the user to confirm writes (safe mode).
    confirm: Option<Vec<String>>,
    ask: Option<Ask>,
    /// The values last given to parameters, by name.
    params: BTreeMap<String, params::Value>,
    /// Selected text in the editor, if any: runs instead of the whole script.
    selection: Option<String>,
    selected_cell: Option<(usize, usize)>,
    pub status: Option<String>,
    /// A dialog the workspace should open.
    pub request: Option<Dialog>,
    completion: Option<Completion>,
    editor_id: Option<egui::Id>,
    /// Where to put the cursor on the next frame, as a char index.
    move_cursor: Option<usize>,
    /// The editor's cursor last frame, as a char index.
    last_cursor: Option<usize>,
    side: SidePanel,
    history_filter: String,
    /// Name being typed in the "Save query" box.
    save_name: Option<String>,
    /// Text of the last run, recorded in the history when it finishes.
    last_run: Option<String>,
    /// Run everything on the next frame (e.g. the process list).
    pub run_now: bool,
    /// The file this query was opened from or saved to.
    pub file: Option<String>,
    /// The editor's selection last frame, as sorted char indices.
    sel_range: Option<(usize, usize)>,
    /// A selection to set on the next frame; `true` also focuses the editor.
    select_range: Option<(usize, usize, bool)>,
    /// Scroll the editor so that this char index shows.
    scroll_to_char: Option<usize>,
    find: Option<FindBar>,
    /// Every caret when there are several (the last is the main one, the
    /// one the text field itself shows); empty with one caret.
    carets: Vec<Caret>,
    /// Where an Alt+drag (block selection) started, as (line, column).
    block_from: Option<(usize, usize)>,
    /// The editor's text layout and where it was drawn, last frame.
    layout: Option<(Arc<egui::Galley>, egui::Pos2, egui::Rect)>,
    /// Counts the runs, to tell late answers about an earlier one.
    run_number: u64,
    /// Changes to the results whose table is known, by result.
    edits: BTreeMap<usize, ResultEdit>,
    /// The result whose changes are being reviewed.
    review: Option<usize>,
    committing: bool,
    commit_error: Option<String>,
    /// Shown instead of the results.
    plan: Option<PlanView>,
    /// Rows of a table to show, for the workspace.
    pub open_link: Option<Link>,
}

/// The most results of one run that are looked up for editing.
const MAX_EDITABLE: usize = 10;

/// Rows kept per result; the toolbar offers the choices.
const ROW_LIMITS: [usize; 4] = [1_000, 10_000, 100_000, usize::MAX];
const DEFAULT_ROW_LIMIT: usize = 10_000;

fn row_limit_id() -> egui::Id {
    egui::Id::unique("query-row-limit")
}

/// The chosen limit, shared by every query tab until the app closes.
fn row_limit(ctx: &egui::Context) -> usize {
    ctx.data(|d| d.get_temp(row_limit_id()))
        .unwrap_or(DEFAULT_ROW_LIMIT)
}

/// 10000 -> "10,000".
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn limit_label(n: usize) -> String {
    if n == usize::MAX {
        "All rows".into()
    } else {
        format!("{} rows", thousands(n))
    }
}

impl Drop for QueryTab {
    /// A closed tab leaves nothing running on the server.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
struct FindBar {
    query: String,
    replace: String,
    show_replace: bool,
    focus: bool,
}

impl QueryTab {
    pub fn new(id: u64, number: usize, kind: DbKind, sql: String) -> Self {
        let cursor = sql.chars().count();
        Self {
            id,
            title: format!("Query {number}"),
            kept: sql.clone(),
            sql,
            kind,
            outcomes: Vec::new(),
            active_result: 0,
            running: false,
            session: None,
            cancel: Arc::default(),
            confirm: None,
            ask: None,
            params: BTreeMap::new(),
            selection: None,
            selected_cell: None,
            status: None,
            request: None,
            completion: None,
            editor_id: None,
            // Focus the editor when the tab opens.
            move_cursor: Some(cursor),
            last_cursor: None,
            side: SidePanel::None,
            history_filter: String::new(),
            save_name: None,
            last_run: None,
            run_now: false,
            file: None,
            sel_range: None,
            select_range: None,
            scroll_to_char: None,
            find: None,
            carets: Vec::new(),
            block_from: None,
            layout: None,
            run_number: 0,
            edits: BTreeMap::new(),
            review: None,
            committing: false,
            commit_error: None,
            plan: None,
            open_link: None,
        }
    }

    /// Replaces the word being completed with the chosen item.
    fn accept_completion(&mut self) {
        let Some(c) = self.completion.take() else {
            return;
        };
        let Some(item) = c.items.get(c.selected) else {
            return;
        };
        let chars: Vec<char> = self.sql.chars().collect();
        let mut text = item.text.clone();
        if item.kind == ItemKind::Snippet {
            let reg = super::plugins_ui::read();
            if let Some(sn) = reg.snippets().into_iter().find(|s| s.trigger == item.text) {
                text = sn.body.clone();
            }
        }
        let needs_quotes = !matches!(item.kind, ItemKind::Keyword | ItemKind::Snippet)
            && !text
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_');
        if needs_quotes {
            text = sql::quote_ident(self.kind, &text);
        }
        let before: String = chars[..c.start.min(chars.len())].iter().collect();
        let after: String = chars[c.cursor.min(chars.len())..].iter().collect();
        self.sql = format!("{before}{text}{after}");
        self.move_cursor = Some(c.start + text.chars().count());
    }

    /// The Snippets menu: inserts a plugin snippet at the cursor.
    fn snippets_menu(&mut self, ui: &mut egui::Ui) {
        let reg = super::plugins_ui::read();
        let snippets: Vec<(String, String, String)> = reg
            .snippets()
            .into_iter()
            .map(|s| (s.title.clone(), s.trigger.clone(), s.body.clone()))
            .collect();
        drop(reg);
        if snippets.is_empty() {
            return;
        }
        let mut chosen = None;
        ui.menu_button("Snippets", |ui| {
            ui.set_min_width(240.0);
            for (title, trigger, body) in &snippets {
                let resp = ui.horizontal(|ui| {
                    let r = ui.button(title);
                    ui.label(
                        RichText::new(trigger)
                            .monospace()
                            .size(11.0)
                            .color(theme::pal(ui).tertiary),
                    );
                    r
                });
                if resp.inner.on_hover_text(body).clicked() {
                    chosen = Some(body.clone());
                    ui.close();
                }
            }
            ui.separator();
            ui.label(
                RichText::new("Tip: type a trigger in the editor")
                    .size(11.0)
                    .color(theme::pal(ui).tertiary),
            );
        })
        .response
        .on_hover_text("Insert a query template from your plugins");
        if let Some(body) = chosen {
            let chars: Vec<char> = self.sql.chars().collect();
            let at = self.last_cursor.unwrap_or(chars.len()).min(chars.len());
            let before: String = chars[..at].iter().collect();
            let after: String = chars[at..].iter().collect();
            let sep = if before.trim_end().is_empty() || before.ends_with("\n\n") {
                ""
            } else if before.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            };
            self.sql = format!("{before}{sep}{body}{after}");
            self.move_cursor = Some(at + sep.chars().count() + body.chars().count());
            self.completion = None;
        }
    }

    /// Whether the last run had a statement that may have changed the schema.
    pub fn on_finished(&mut self, outcomes: Vec<StatementOutcome>, worker: &Worker) -> bool {
        self.running = false;
        let wrote = outcomes
            .iter()
            .any(|o| o.result.is_ok() && sql::is_write(self.kind, &o.sql));
        // Show the first error, else the last statement that returned rows.
        self.active_result = outcomes
            .iter()
            .position(|o| o.result.is_err())
            .or_else(|| {
                outcomes
                    .iter()
                    .rposition(|o| o.result.as_ref().is_ok_and(|r| r.returned_rows))
            })
            .unwrap_or(outcomes.len().saturating_sub(1));
        self.outcomes = outcomes;
        self.selected_cell = None;
        let total: u128 = self
            .outcomes
            .iter()
            .filter_map(|o| o.result.as_ref().ok())
            .map(|r| r.elapsed.as_millis())
            .sum();
        self.status = Some(format!(
            "{} statement(s) in {total} ms",
            self.outcomes.len()
        ));
        self.find_sources(worker);
        wrote
    }

    /// Rows with changes that are not committed.
    /// Whether the editor has text that is neither saved nor in the history.
    pub fn unsaved_text(&self) -> bool {
        let text = self.sql.trim();
        !text.is_empty() && text != self.kept.trim()
    }

    pub fn pending(&self) -> usize {
        self.edits.values().map(ResultEdit::pending).sum()
    }

    /// Looks up which tables the results come from, so that their cells can
    /// be edited and their foreign keys followed.
    fn find_sources(&self, worker: &Worker) {
        let Some(session) = self.session.clone() else {
            return;
        };
        // An open transaction may show rows nobody else can see.
        if session.in_transaction() {
            return;
        }
        // What was read before a later statement wrote may be out of date.
        let first = self
            .outcomes
            .iter()
            .rposition(|o| sql::is_write(self.kind, &o.sql))
            .map_or(0, |i| i + 1);
        let wanted: Vec<(usize, String, Vec<String>)> = self.outcomes[first..]
            .iter()
            .enumerate()
            .filter_map(|(i, o)| {
                let rs = o.result.as_ref().ok().filter(|r| r.returned_rows)?;
                Some((first + i, o.sql.clone(), rs.columns.clone()))
            })
            .take(MAX_EDITABLE)
            .collect();
        if wanted.is_empty() {
            return;
        }
        let (tab, run) = (self.id, self.run_number);
        worker.spawn(async move {
            let mut found = Vec::new();
            for (i, sql, columns) in wanted {
                // Without an answer the result is simply not editable.
                if let Ok(Some(source)) = session.source(&sql, &columns).await {
                    found.push((i, source));
                }
            }
            Event::Sources { tab, run, found }
        });
    }

    pub fn on_sources(&mut self, run: u64, found: Vec<(usize, Source)>, safe_mode: SafeMode) {
        if run != self.run_number || self.running {
            return;
        }
        let read_only = safe_mode == SafeMode::ReadOnly;
        self.edits = found
            .into_iter()
            .filter(|(i, s)| {
                self.outcomes
                    .get(*i)
                    .and_then(|o| o.result.as_ref().ok())
                    .is_some_and(|r| r.columns.len() == s.map.len())
            })
            .map(|(i, s)| (i, ResultEdit::new(s, read_only)))
            .collect();
    }

    pub fn on_plan(&mut self, sql: String, result: Result<explain::Plan, String>) {
        self.running = false;
        self.plan = Some(PlanView::new(sql, result));
    }

    /// The statement at the cursor, or the selection.
    fn current(&self) -> String {
        if let Some(t) = self.selection.clone().filter(|s| !s.trim().is_empty()) {
            return t;
        }
        let cursor = self.last_cursor.unwrap_or(self.sql.chars().count());
        tablerustin::editing::statement_at(self.kind, &self.sql, cursor)
            .unwrap_or_else(|| self.sql.clone())
    }

    /// Shows how the server runs the current statement.
    fn explain(&mut self, worker: &Worker, db: &Arc<Database>, analyze: bool) {
        let mut statements = sql::split_statements(self.kind, &self.current());
        let Some(stmt) = statements.pop() else {
            return;
        };
        if !statements.is_empty() {
            let e = "Select one statement to explain, or put the cursor in it.";
            self.plan = Some(PlanView::new(self.current(), Err(e.into())));
            return;
        }
        let then = Then::Explain { analyze };
        if !self.ask_for_values(&stmt, std::slice::from_ref(&stmt), then) {
            self.explain_statement(worker, db, stmt, analyze);
        }
    }

    fn explain_statement(
        &mut self,
        worker: &Worker,
        db: &Arc<Database>,
        stmt: String,
        analyze: bool,
    ) {
        self.running = true;
        self.cancel = Arc::default();
        let (session, cancel, tab) = (self.session(db), self.cancel.clone(), self.id);
        worker.spawn(async move {
            let result = session.explain(&stmt, analyze, cancel).await;
            Event::Plan {
                tab,
                sql: stmt,
                result,
            }
        });
    }

    fn explain_menu(&mut self, ui: &mut egui::Ui, worker: &Worker, db: &Arc<Database>) {
        let mut chosen = None;
        ui.add_enabled_ui(!self.running, |ui| {
            ui.menu_button("Explain", |ui| {
                ui.set_min_width(200.0);
                if ui
                    .button("Show Plan")
                    .on_hover_text("How the server would run the statement. It is not run.")
                    .clicked()
                {
                    chosen = Some(false);
                    ui.close();
                }
                let can = explain::can_analyze(self.kind);
                if ui
                    .add_enabled(can, egui::Button::new("Run and Measure"))
                    .on_hover_text(
                        "Runs the statement and shows what each step took. \
                         Not for statements that change data.",
                    )
                    .on_disabled_hover_text("This database only gives estimates.")
                    .clicked()
                {
                    chosen = Some(true);
                    ui.close();
                }
            })
            .response
            .on_hover_text("How the server runs the statement at the cursor, or the selection");
        });
        if let Some(analyze) = chosen {
            self.explain(worker, db, analyze);
        }
    }

    fn commit(&mut self, index: usize, worker: &Worker, db: &Arc<Database>) {
        let open = self.session.as_ref().is_some_and(|s| s.in_transaction());
        if open {
            // It may hold locks on these very rows.
            self.commit_error =
                Some("Commit or roll back this tab's open transaction first.".into());
            return;
        }
        let Some((edit, Ok(rs))) = self
            .edits
            .get(&index)
            .zip(self.outcomes.get(index).map(|o| o.result.as_ref()))
        else {
            return;
        };
        let statements = edit.statements(self.kind, rs);
        self.committing = true;
        self.commit_error = None;
        let (db, tab) = (db.clone(), self.id);
        worker.spawn(async move {
            Event::Committed {
                tab,
                result: db.run_edits(statements).await.map_err(super::err_text),
            }
        });
    }

    /// Returns a message for the status bar.
    pub fn on_committed(&mut self, result: Result<u64, String>) -> Option<String> {
        self.committing = false;
        let index = self.review?;
        let edit = self.edits.get_mut(&index)?;
        match result {
            Err(e) => {
                self.commit_error = Some(e);
                None
            }
            Ok(n) => {
                self.review = None;
                self.status = None;
                let wanted = edit.pending() as u64;
                if n < wanted {
                    // Someone changed or deleted the others in the meantime.
                    edit.discard();
                    return Some(format!(
                        "Only {n} of {wanted} rows were changed: the others are no longer there. \
                         Run the query again to see the table as it is."
                    ));
                }
                if let Ok(rs) = &mut self.outcomes[index].result {
                    edit.applied(rs);
                }
                Some(format!(
                    "{wanted} row{} updated.",
                    if wanted == 1 { "" } else { "s" }
                ))
            }
        }
    }

    fn review_window(&mut self, ctx: &egui::Context, worker: &Worker, db: &Arc<Database>) {
        let Some(index) = self.review else {
            return;
        };
        let statements = match (
            self.edits.get(&index),
            self.outcomes.get(index).map(|o| &o.result),
        ) {
            (Some(edit), Some(Ok(rs))) => edit.statements(self.kind, rs),
            _ => Vec::new(),
        };
        if statements.is_empty() {
            self.review = None;
            return;
        }
        let (mut commit, mut discard, mut close) = (false, false, false);
        let id = egui::Id::unique(("review-result", self.id));
        let modal = theme::modal(ctx, id).show(ctx, |ui| {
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
            if let Some(e) = &self.commit_error {
                ui.add_space(4.0);
                theme::status_label(ui, e, false);
            }
            ui.add_space(10.0);
            theme::code_block(ui, &statements.join("\n"), 340.0);
            theme::dialog_buttons(ui, |ui| {
                commit = theme::primary_button(ui, "Commit", !self.committing).clicked();
                close = theme::button(ui, "Cancel", !self.committing).clicked();
                if self.committing {
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if theme::toolbar_button(ui, None, "Copy SQL", true).clicked() {
                        ui.ctx().copy_text(statements.join("\n"));
                    }
                    discard = theme::toolbar_button(ui, None, "Discard All", !self.committing)
                        .clicked();
                });
            });
        });
        if commit {
            self.commit(index, worker, db);
        }
        if discard {
            if let Some(e) = self.edits.get_mut(&index) {
                e.discard();
            }
        }
        if (close || modal.should_close()) && !self.committing {
            self.review = None;
            self.commit_error = None;
        }
    }

    /// Runs the selection; without one, everything (`all`) or the
    /// statement under the cursor.
    fn run(&mut self, worker: &Worker, db: &Arc<Database>, safe_mode: SafeMode, all: bool) {
        if self.committing {
            return;
        }
        if self.pending() > 0 {
            self.status = Some("Commit or discard your changes before running again.".into());
            return;
        }
        let selected = self
            .selection
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let text = if all && !selected {
            self.sql.clone()
        } else {
            self.current()
        };
        let statements = sql::split_statements(self.kind, &text);
        if statements.is_empty() || self.ask_for_values(&text, &statements, Then::Run) {
            return;
        }
        self.start(worker, db, safe_mode, &text, statements);
    }

    /// Opens the window for the parameters of `statements`, if they have any.
    fn ask_for_values(&mut self, text: &str, statements: &[String], then: Then) -> bool {
        // Already asking: keep what was typed.
        if self.ask.is_some() {
            return true;
        }
        let found = params::find(self.kind, statements);
        if found.is_empty() {
            return false;
        }
        for (name, kind) in &found {
            self.params
                .entry(name.clone())
                .or_insert_with(|| params::Value {
                    kind: *kind,
                    text: String::new(),
                });
        }
        self.ask = Some(Ask {
            text: text.to_string(),
            statements: statements.to_vec(),
            names: found.into_iter().map(|(name, _)| name).collect(),
            then,
            focus: Some(0),
        });
        true
    }

    /// Runs statements whose parameters are filled in. `text` is what the
    /// history keeps.
    fn start(
        &mut self,
        worker: &Worker,
        db: &Arc<Database>,
        safe_mode: SafeMode,
        text: &str,
        statements: Vec<String>,
    ) {
        self.last_run = Some(text.trim().to_string());
        let writes: Vec<&String> = statements
            .iter()
            .filter(|s| sql::is_write(self.kind, s))
            .collect();
        match safe_mode {
            SafeMode::ReadOnly if !writes.is_empty() => {
                self.outcomes = vec![StatementOutcome {
                    sql: writes[0].clone(),
                    result: Err(
                        "This connection is read-only (safe mode). The statement was not run."
                            .into(),
                    ),
                }];
                self.active_result = 0;
                self.forget_results();
            }
            SafeMode::ConfirmWrites if !writes.is_empty() => self.confirm = Some(statements),
            _ => self.execute(worker, db, statements),
        }
    }

    /// Drops what belongs to the results shown so far.
    fn forget_results(&mut self) {
        self.run_number += 1;
        self.edits.clear();
        self.review = None;
        self.commit_error = None;
        self.plan = None;
    }

    fn session(&mut self, db: &Arc<Database>) -> Arc<QuerySession> {
        match &self.session {
            Some(s) if s.is_for(db) => s.clone(),
            _ => {
                let s = Arc::new(QuerySession::new(db.clone()));
                self.session = Some(s.clone());
                s
            }
        }
    }

    fn execute(&mut self, worker: &Worker, db: &Arc<Database>, statements: Vec<String>) {
        self.running = true;
        self.status = None;
        self.forget_results();
        let session = self.session(db);
        self.cancel = Arc::default();
        let options = RunOptions {
            max_rows: row_limit(worker.context()),
            cancel: self.cancel.clone(),
        };
        let tab = self.id;
        worker.spawn(async move {
            let outcomes = session.run(statements, &options).await;
            Event::QueryFinished { tab, outcomes }
        });
    }

    /// The editor commands that change text, font, find or files.
    fn editor_keys(&mut self, ctx: &egui::Context, key: &dyn Fn(super::keymap::Action) -> bool) {
        use super::keymap::Action as K;
        use tablerustin::editing;
        if key(K::Uglify) {
            let kind = self.kind;
            self.transform(|s| editing::uglify(kind, s));
        }
        let line = key(K::LineComment);
        let block = key(K::BlockComment);
        if line || block {
            let cursor = self.last_cursor.unwrap_or(0);
            let (a, b) = self.sel_range.unwrap_or((cursor, cursor));
            let (text, a, b) = if line {
                editing::toggle_line_comment(&self.sql, a, b)
            } else {
                editing::toggle_block_comment(&self.sql, a, b)
            };
            self.sql = text;
            self.select_range = Some((a, b, true));
            self.completion = None;
        }
        let bigger = key(K::FontBigger);
        let smaller = key(K::FontSmaller);
        if bigger || smaller {
            let size = editor_font(ctx) + if bigger { 1.0 } else { -1.0 };
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::unique("sql-font-size"), size.clamp(9.0, 32.0))
            });
        }
        let find = key(K::Find);
        let replace = key(K::Replace);
        if find || replace {
            let selected = self.selection.clone().filter(|s| !s.contains('\n'));
            let bar = self.find.get_or_insert_with(FindBar::default);
            if let Some(sel) = selected.filter(|s| !s.is_empty()) {
                bar.query = sel;
            }
            bar.show_replace |= replace;
            bar.focus = true;
        }
        if key(K::FindNext) {
            self.find_step(true, true);
        }
        if key(K::FindPrevious) {
            self.find_step(false, true);
        }
        let save_id = egui::Id::unique(("save-sql", self.id));
        if key(K::SaveSql) {
            let suggested = self.file.clone().unwrap_or_else(|| {
                let name = self
                    .title
                    .trim_end_matches(".sql")
                    .replace(['/', '\\'], "_");
                format!("{name}.sql")
            });
            super::pick::request(
                ctx,
                save_id,
                "Save SQL",
                &suggested,
                super::pick::Mode::Save(super::pick::query_files()),
            );
        }
        if let Some(Some(path)) = super::pick::take(save_id) {
            match std::fs::write(&path, &self.sql) {
                Ok(()) => {
                    self.title = std::path::Path::new(&path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| self.title.clone());
                    self.status = Some(format!("Saved to {path}"));
                    self.kept = self.sql.clone();
                    self.file = Some(path);
                }
                Err(e) => self.status = Some(format!("Could not save {path}: {e}")),
            }
        }
        if key(K::Export) {
            match self.outcomes.get(self.active_result).map(|o| &o.result) {
                Some(Ok(rs)) if rs.returned_rows => {
                    self.request = Some(Dialog::Export(ExportDialog::new(
                        "result",
                        ExportSource::Rows {
                            columns: rs.columns.clone(),
                            rows: rs.rows.clone(),
                            binary: rs.binary.clone(),
                        },
                    )));
                }
                _ => self.status = Some("Run a query that returns rows to export it.".into()),
            }
        }
    }

    /// The carets to start from: the existing ones, or the text field's.
    fn base_carets(&self) -> Vec<Caret> {
        if self.carets.len() > 1 {
            return self.carets.clone();
        }
        let cursor = self.last_cursor.unwrap_or(0);
        let (a, b) = self.sel_range.unwrap_or((cursor, cursor));
        vec![Caret::range(a, b)]
    }

    /// Takes a new list of carets: several, or one shown by the text field.
    fn set_carets(&mut self, mut carets: Vec<Caret>) {
        multicursor::normalize(&mut carets);
        self.completion = None;
        if carets.len() > 1 {
            self.carets = carets;
        } else {
            self.carets.clear();
            if let Some(c) = carets.first() {
                self.select_range = Some((c.anchor, c.head, true));
            }
        }
    }

    /// Several carets: the keys that add them, the mouse (Cmd+click,
    /// Alt+drag), and typing, deleting and moving at all of them.
    fn multi_cursor_input(
        &mut self,
        ctx: &egui::Context,
        key: &dyn Fn(super::keymap::Action) -> bool,
        focused: bool,
    ) {
        use super::keymap::Action as K;
        use multicursor::Move;
        if focused {
            if key(K::SelectNext) {
                let c = multicursor::select_next(&self.sql, &self.base_carets());
                self.set_carets(c);
            }
            if key(K::SelectAllOccurrences) {
                let c = multicursor::select_all(&self.sql, &self.base_carets());
                self.set_carets(c);
            }
            let above = key(K::CaretAbove);
            let below = key(K::CaretBelow);
            if above || below {
                let c = multicursor::add_vertical(&self.sql, &self.base_carets(), above);
                self.set_carets(c);
            }
        }

        // The mouse, using last frame's layout.
        if let Some((galley, origin, rect)) = self.layout.clone() {
            let (pressed, down, pos, mods) = ctx.input(|i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.interact_pos(),
                    i.modifiers,
                )
            });
            let over = pos.is_some_and(|p| rect.contains(p));
            let at = |p: egui::Pos2| galley.cursor_from_pos(p - origin).index.0;
            if pressed && over {
                if mods.alt && !mods.command {
                    let cs: Vec<char> = self.sql.chars().collect();
                    self.block_from = pos.map(|p| multicursor::line_col(&cs, at(p)));
                } else if mods.command && !mods.alt {
                    if let Some(p) = pos {
                        let mut c = self.base_carets();
                        c.push(Caret::at(at(p)));
                        multicursor::normalize(&mut c);
                        if c.len() > 1 {
                            self.carets = c;
                            self.completion = None;
                        }
                    }
                } else {
                    self.carets.clear();
                }
            }
            if let Some(from) = self.block_from {
                match pos.filter(|_| down) {
                    Some(p) => {
                        let cs: Vec<char> = self.sql.chars().collect();
                        let to = multicursor::line_col(&cs, at(p));
                        let c = multicursor::column_select(&self.sql, from, to);
                        if c.len() > 1 {
                            self.carets = c;
                            self.completion = None;
                        } else if let Some(c) = c.first() {
                            self.carets.clear();
                            self.select_range = Some((c.anchor, c.head, true));
                        }
                    }
                    None => self.block_from = None,
                }
            }
        }

        if !focused || self.carets.len() < 2 {
            return;
        }
        self.completion = None;
        let mut carets = self.carets.clone();
        let mut text = self.sql.clone();
        let mut copied: Option<String> = None;
        let mut single = false;
        ctx.input_mut(|i| {
            let events = std::mem::take(&mut i.events);
            for e in events {
                let mut keep = false;
                match &e {
                    egui::Event::Text(t) => (text, carets) = multicursor::insert(&text, &carets, t),
                    egui::Event::Paste(t) => {
                        let lines: Vec<&str> = t.lines().collect();
                        (text, carets) = if lines.len() == carets.len() {
                            multicursor::replace_each(&text, &carets, |n| lines[n].to_string())
                        } else {
                            multicursor::insert(&text, &carets, t)
                        };
                    }
                    egui::Event::Copy => {
                        copied = Some(multicursor::selected(&text, &carets).join("\n"));
                    }
                    egui::Event::Cut => {
                        copied = Some(multicursor::selected(&text, &carets).join("\n"));
                        let sel: Vec<Caret> =
                            carets.iter().copied().filter(|c| !c.is_empty()).collect();
                        if !sel.is_empty() {
                            (text, carets) =
                                multicursor::replace_each(&text, &carets, |_| String::new());
                        }
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if !modifiers.command && !modifiers.ctrl => {
                        let extend = modifiers.shift;
                        let mv = |m| multicursor::move_carets(&text, &carets, m, extend);
                        match key {
                            Key::Backspace => {
                                (text, carets) = multicursor::delete(&text, &carets, false)
                            }
                            Key::Delete => {
                                (text, carets) = multicursor::delete(&text, &carets, true)
                            }
                            Key::Enter => {
                                (text, carets) = multicursor::insert(&text, &carets, "\n")
                            }
                            Key::Tab => (text, carets) = multicursor::insert(&text, &carets, "\t"),
                            Key::ArrowLeft => carets = mv(Move::Left),
                            Key::ArrowRight => carets = mv(Move::Right),
                            Key::ArrowUp => carets = mv(Move::Up),
                            Key::ArrowDown => carets = mv(Move::Down),
                            Key::Home => carets = mv(Move::LineStart),
                            Key::End => carets = mv(Move::LineEnd),
                            Key::Escape => single = true,
                            _ => keep = true,
                        }
                    }
                    // Released keys and the rest go on to the text field.
                    _ => keep = true,
                }
                if keep {
                    i.events.push(e);
                }
            }
        });
        if let Some(t) = copied {
            ctx.copy_text(t);
        }
        self.sql = text;
        if single {
            let main = carets.last().copied().unwrap_or(Caret::at(0));
            self.set_carets(vec![main]);
            return;
        }
        self.set_carets(carets);
        // Show the main caret in the text field.
        if let (Some(id), Some(main)) = (self.editor_id, self.carets.last().copied()) {
            if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
                state.cursor.set_char_range(Some(CCursorRange::two(
                    CCursor::new(main.anchor),
                    CCursor::new(main.head),
                )));
                state.store(ctx, id);
            }
        }
    }

    /// Draws the carets and selections the text field does not show.
    fn paint_carets(&self, ui: &egui::Ui, output: &egui::text_edit::TextEditOutput) {
        let painter = ui
            .ctx()
            .layer_painter(output.response.response.layer_id)
            .with_clip_rect(output.text_clip_rect);
        let v = ui.visuals();
        let sel = v.selection.bg_fill;
        let caret = v.text_cursor.stroke;
        let pos = |i: usize| {
            output
                .galley
                .pos_from_cursor(CCursor::new(i))
                .translate(output.galley_pos.to_vec2())
        };
        let n = self.carets.len();
        for c in &self.carets[..n.saturating_sub(1)] {
            for i in c.start()..c.end() {
                let (a, b) = (pos(i), pos(i + 1));
                let right = if (a.top() - b.top()).abs() < 1.0 {
                    b.left()
                } else {
                    a.left() + 6.0
                };
                painter.rect_filled(
                    egui::Rect::from_min_max(a.left_top(), egui::pos2(right, a.bottom())),
                    0.0,
                    sel,
                );
            }
            let h = pos(c.head);
            painter.line_segment(
                [h.center_top(), h.center_bottom()],
                egui::Stroke::new(caret.width.max(1.5), caret.color),
            );
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    }

    /// Applies `f` to the selection, or to all the SQL without one.
    fn transform(&mut self, f: impl Fn(&str) -> String) {
        match self.sel_range.filter(|(a, b)| a < b) {
            Some((a, b)) => {
                let part: String = self.sql.chars().skip(a).take(b - a).collect();
                let new = f(&part);
                let end = a + new.chars().count();
                self.sql = tablerustin::editing::replace_range(&self.sql, a, b, &new);
                self.select_range = Some((a, end, true));
            }
            None => self.sql = f(&self.sql),
        }
        self.completion = None;
    }

    /// Selects the next (or previous) match of the find text.
    fn find_step(&mut self, forward: bool, focus_editor: bool) {
        let Some(bar) = &self.find else {
            return;
        };
        let matches = tablerustin::editing::find_all(&self.sql, &bar.query);
        if matches.is_empty() {
            self.status = (!bar.query.is_empty()).then(|| "No matches.".to_string());
            return;
        }
        let cursor = self.last_cursor.unwrap_or(0);
        let (a, b) = self.sel_range.unwrap_or((cursor, cursor));
        let hit = if forward {
            matches
                .iter()
                .find(|m| m.0 >= b && (m.0, m.1) != (a, b))
                .or(matches.first())
        } else {
            matches.iter().rev().find(|m| m.1 <= a).or(matches.last())
        };
        if let Some(&(s, e)) = hit {
            self.select_range = Some((s, e, focus_editor));
            self.sel_range = Some((s, e));
            self.scroll_to_char = Some(s);
            let n = matches.iter().position(|m| *m == (s, e)).unwrap_or(0) + 1;
            self.status = Some(format!("Match {n} of {}", matches.len()));
        }
    }

    /// The bar above the editor for Find (Cmd+F) and Replace.
    fn find_bar(&mut self, ui: &mut egui::Ui) {
        use super::keymap::{self as km, Action as K};
        let Some(bar) = &mut self.find else {
            return;
        };
        let p = theme::pal(ui);
        let mut close = false;
        let mut step: Option<bool> = None;
        let mut replace_one = false;
        let mut replace_all = false;
        let count = tablerustin::editing::find_all(&self.sql, &bar.query).len();
        egui::Frame::new()
            .fill(p.chrome)
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut bar.query)
                            .hint_text("Find")
                            .desired_width(220.0),
                    );
                    if std::mem::take(&mut bar.focus) {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        step = Some(!ui.input(|i| i.modifiers.shift));
                        r.request_focus();
                    }
                    if (r.has_focus() || r.lost_focus()) && ui.input(|i| i.key_pressed(Key::Escape))
                    {
                        close = true;
                    }
                    ui.label(
                        RichText::new(match (bar.query.is_empty(), count) {
                            (true, _) => String::new(),
                            (false, 0) => "No matches".into(),
                            (false, 1) => "1 match".into(),
                            (false, n) => format!("{n} matches"),
                        })
                        .size(12.0)
                        .color(p.secondary),
                    );
                    if theme::icon_button(
                        ui,
                        Icon::ChevronUp,
                        &km::tip("Previous", K::FindPrevious),
                    )
                    .clicked()
                    {
                        step = Some(false);
                    }
                    if theme::icon_button(ui, Icon::ChevronDown, &km::tip("Next", K::FindNext))
                        .clicked()
                    {
                        step = Some(true);
                    }
                    if !bar.show_replace
                        && theme::toolbar_button(ui, None, "Replace…", true)
                            .on_hover_text(km::shortcut(K::Replace))
                            .clicked()
                    {
                        bar.show_replace = true;
                    }
                    if bar.show_replace {
                        ui.add_space(8.0);
                        let rr = ui.add(
                            egui::TextEdit::singleline(&mut bar.replace)
                                .hint_text("Replace with")
                                .desired_width(180.0),
                        );
                        if (rr.has_focus() || rr.lost_focus())
                            && ui.input(|i| i.key_pressed(Key::Escape))
                        {
                            close = true;
                        }
                        replace_one =
                            theme::toolbar_button(ui, None, "Replace", count > 0).clicked();
                        replace_all =
                            theme::toolbar_button(ui, None, "Replace All", count > 0).clicked();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Close, "Close (Esc)").clicked() {
                            close = true;
                        }
                    });
                });
            });
        theme::hairline(ui);
        if replace_one || replace_all {
            let (query, with) = (bar.query.clone(), bar.replace.clone());
            let matches = tablerustin::editing::find_all(&self.sql, &query);
            if replace_all {
                for (a, b) in matches.iter().rev() {
                    self.sql = tablerustin::editing::replace_range(&self.sql, *a, *b, &with);
                }
                self.status = Some(format!("Replaced {} match(es).", matches.len()));
                self.sel_range = None;
            } else {
                match self.sel_range.filter(|r| matches.contains(r)) {
                    Some((a, b)) => {
                        self.sql = tablerustin::editing::replace_range(&self.sql, a, b, &with);
                        let end = a + with.chars().count();
                        self.sel_range = Some((end, end));
                        self.last_cursor = Some(end);
                        self.find_step(true, false);
                    }
                    None => self.find_step(true, false),
                }
            }
            self.completion = None;
        }
        if let Some(forward) = step {
            self.find_step(forward, false);
        }
        if close {
            self.find = None;
            if let Some(id) = self.editor_id {
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        db: &Arc<Database>,
        safe_mode: SafeMode,
        catalog: &Catalog,
        log: &mut QueryLog,
        connection: &str,
        keys: &[ForeignKey],
    ) {
        use egui::Modifiers as M;
        // Record a finished run in the history.
        if !self.running && !self.outcomes.is_empty() {
            if let Some(text) = self.last_run.take() {
                log.record(&text, connection);
                self.kept = text;
                let _ = log.save();
            }
        }
        use super::keymap::{self as km, pressed, Action as K};
        let ctx = ui.ctx().clone();
        let keys_on = !km::blocked();
        let key = |a: K| keys_on && ctx.input_mut(|i| pressed(i, a));
        let run_key = key(K::RunCurrent);
        let run_all_key = key(K::RunAll) || std::mem::take(&mut self.run_now);
        let format_key = key(K::Beautify);
        self.editor_keys(&ctx, &key);
        let editor_focused = self
            .editor_id
            .is_some_and(|id| ui.memory(|m| m.has_focus(id)));
        self.multi_cursor_input(&ctx, &key, editor_focused);
        let force_complete = editor_focused && key(K::Suggest);
        if editor_focused && self.completion.is_some() {
            let (down, up, accept, close) = ui.input_mut(|i| {
                (
                    i.consume_key(M::NONE, Key::ArrowDown),
                    i.consume_key(M::NONE, Key::ArrowUp),
                    i.consume_key(M::NONE, Key::Tab) || i.consume_key(M::NONE, Key::Enter),
                    i.consume_key(M::NONE, Key::Escape),
                )
            });
            let down = down || key(K::NextSuggestion);
            let up = up || key(K::PreviousSuggestion);
            if let Some(c) = &mut self.completion {
                let n = c.items.len();
                if down {
                    c.selected = (c.selected + 1) % n;
                }
                if up {
                    c.selected = (c.selected + n - 1) % n;
                }
            }
            if accept {
                self.accept_completion();
            } else if close {
                self.completion = None;
            }
        }

        let p = theme::pal(ui);
        egui::Frame::new()
            .fill(p.content)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let label = if self
                        .selection
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        "Run Selection"
                    } else {
                        "Run"
                    };
                    let run =
                        theme::primary_button(ui, label, !self.running).on_hover_text(km::tip(
                            "Runs the statement at the cursor, or the selection",
                            K::RunCurrent,
                        ));
                    if (run.clicked() || run_key) && !self.running {
                        self.run(worker, db, safe_mode, false);
                    }
                    let all = theme::toolbar_button(ui, None, "Run All", !self.running)
                        .on_hover_text(km::tip("Runs every statement", K::RunAll));
                    if (all.clicked() || run_all_key) && !self.running {
                        self.run(worker, db, safe_mode, true);
                    }
                    ui.add_space(6.0);
                    if theme::toolbar_button(ui, Some(Icon::Wand), "Format", true)
                        .on_hover_text(km::tip("Beautify the SQL", K::Beautify))
                        .clicked()
                        || format_key
                    {
                        let kind = self.kind;
                        self.transform(|s| params::format(kind, s));
                    }
                    if theme::toolbar_button(ui, Some(Icon::Bookmark), "Save…", true)
                        .on_hover_text("Save this query by name")
                        .clicked()
                    {
                        self.save_name = Some(if self.title.starts_with("Query ") {
                            String::new()
                        } else {
                            self.title.clone()
                        });
                    }
                    self.explain_menu(ui, worker, db);
                    self.snippets_menu(ui);
                    let mut limit = row_limit(&ctx);
                    egui::ComboBox::from_id_salt(("row-limit", self.id))
                        .selected_text(limit_label(limit))
                        .show_ui(ui, |ui| {
                            for n in ROW_LIMITS {
                                if ui.selectable_value(&mut limit, n, limit_label(n)).clicked() {
                                    ctx.data_mut(|d| d.insert_temp(row_limit_id(), n));
                                }
                            }
                        })
                        .response
                        .on_hover_text("The most rows a query loads. The rest stay on the server.");
                    if self.running {
                        ui.add_space(8.0);
                        ui.spinner();
                        let stopping = self.cancel.is_cancelled();
                        let text = if stopping {
                            "Stopping…"
                        } else {
                            "Running…"
                        };
                        ui.label(RichText::new(text).color(p.secondary));
                        if theme::button(ui, "Stop", !stopping)
                            .on_hover_text("Stops the statement on the server")
                            .clicked()
                        {
                            self.cancel.cancel();
                        }
                    }
                    theme::toolbar_end(ui, ("query", self.id), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let saved_on = self.side == SidePanel::Saved;
                        if theme::icon_toggle(ui, Icon::Bookmark, saved_on, "Saved queries")
                            .clicked()
                        {
                            self.side = if saved_on {
                                SidePanel::None
                            } else {
                                SidePanel::Saved
                            };
                        }
                        let hist_on = self.side == SidePanel::History;
                        if theme::icon_toggle(ui, Icon::Clock, hist_on, "History").clicked() {
                            self.side = if hist_on {
                                SidePanel::None
                            } else {
                                SidePanel::History
                            };
                        }
                        if safe_mode != SafeMode::Off {
                            ui.add_space(6.0);
                            theme::capsule(ui, Icon::Lock, safe_mode.label());
                        }
                        if self.session.as_ref().is_some_and(|s| s.in_transaction()) {
                            ui.add_space(6.0);
                            theme::capsule(ui, Icon::Database, "Transaction open").on_hover_text(
                                "COMMIT keeps its changes. ROLLBACK undoes them, and so does \
                                 closing the connection.",
                            );
                        }
                        if let Some(s) = &self.status {
                            ui.add_space(6.0);
                            ui.add(
                                egui::Label::new(RichText::new(s).color(p.secondary)).truncate(),
                            );
                        }
                    });
                });
            });
        theme::hairline(ui);

        if let Some(sql) = self.side_panel(ui, log) {
            self.kept = sql.clone();
            self.sql = sql;
            self.completion = None;
        }
        self.find_bar(ui);
        let kind = self.kind;
        let font_size = editor_font(&ctx);
        let marks: Vec<(usize, usize)> = match &self.find {
            Some(f) => tablerustin::editing::find_all(&self.sql, &f.query),
            None => Vec::new(),
        };
        let current_mark = self.sel_range.filter(|r| marks.contains(r));
        let mut editor_output = None;
        egui::Panel::top(("editor", self.id))
            .frame(
                egui::Frame::new()
                    .fill(p.content)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .resizable(true)
            .default_size(ui.available_height() * 0.4)
            .size_range(80.0..=ui.available_height() - 80.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
                        let mut job = highlight(ui.visuals().dark_mode, ui.visuals().text_color(), kind, buf.as_str(), font_size);
                        mark_matches(&mut job, buf.as_str(), &marks, current_mark, ui.visuals().dark_mode);
                        job.wrap.max_width = wrap_width;
                        ui.fonts_mut(|f| f.layout_job(job))
                    };
                    let output = egui::TextEdit::multiline(&mut self.sql)
                        .id_salt(("sql", self.id))
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .lock_focus(true)
                        .desired_width(f32::INFINITY)
                        .desired_rows(4)
                        .min_size(egui::vec2(0.0, ui.available_height()))
                        .hint_text(format!(
                            "Write SQL here. {} runs the statement at the cursor (or the selection), {} runs everything.",
                            km::shortcut(K::RunCurrent),
                            km::shortcut(K::RunAll)
                        ))
                        .layouter(&mut layouter)
                        .show(ui);
                    if output.response.has_focus() || output.cursor_range.is_some() {
                        // With several carets there is no one selection
                        // to run: Run takes the statement instead.
                        let several = self.carets.len() > 1;
                        self.selection = output.cursor_range.filter(|r| !r.is_empty() && !several).map(|r| {
                            let range = r.as_sorted_char_range();
                            self.sql.chars().skip(range.start.0).take(range.end.0 - range.start.0).collect()
                        });
                        self.sel_range = output.cursor_range.map(|r| {
                            let range = r.as_sorted_char_range();
                            (range.start.0, range.end.0)
                        });
                    }
                    if let Some(c) = self.scroll_to_char.take() {
                        let rect = output
                            .galley
                            .pos_from_cursor(CCursor::new(c))
                            .translate(output.galley_pos.to_vec2());
                        ui.scroll_to_rect(rect.expand(20.0), Some(egui::Align::Center));
                    }
                    editor_output = Some(output);
                });
            });
        if let Some(output) = editor_output {
            let id = output.response.response.id;
            self.editor_id = Some(id);
            self.layout = Some((
                output.galley.clone(),
                output.galley_pos,
                output.response.response.rect,
            ));
            if self.carets.len() > 1 {
                self.paint_carets(ui, &output);
            }
            let target = self
                .move_cursor
                .take()
                .map(|p| (p, p, true))
                .or_else(|| self.select_range.take());
            if let Some((a, b, focus)) = target {
                self.carets.clear();
                let mut state = output.state.clone();
                state
                    .cursor
                    .set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
                state.store(ui.ctx(), id);
                self.sel_range = Some((a.min(b), a.max(b)));
                self.last_cursor = Some(b);
                if focus {
                    ui.ctx().memory_mut(|m| m.request_focus(id));
                }
            } else {
                let cursor = output
                    .cursor_range
                    .filter(|r| r.is_empty())
                    .map(|r| r.primary.index.0);
                if let Some(r) = output.cursor_range {
                    self.last_cursor = Some(r.primary.index.0);
                }
                let changed = output.response.response.changed();
                match cursor {
                    Some(cur) if changed || force_complete => {
                        let mut items = complete::suggest(catalog, &self.sql, cur, force_complete);
                        let (start, prefix, qualifier) = complete::word_at(&self.sql, cur);
                        if params::is_name(&self.sql, start) {
                            items.clear();
                        } else if qualifier.is_none() && (!prefix.is_empty() || force_complete) {
                            let lower = prefix.to_lowercase();
                            let reg = super::plugins_ui::read();
                            let snippets: Vec<Item> = reg
                                .snippets()
                                .into_iter()
                                .filter(|s| s.trigger.to_lowercase().starts_with(&lower))
                                .map(|s| Item {
                                    text: s.trigger.clone(),
                                    kind: ItemKind::Snippet,
                                    detail: s.title.clone(),
                                })
                                .collect();
                            items.splice(0..0, snippets);
                        }
                        self.completion = (!items.is_empty()).then_some(Completion {
                            items,
                            selected: 0,
                            start,
                            cursor: cur,
                        });
                    }
                    Some(cur) if self.completion.as_ref().is_some_and(|c| c.cursor != cur) => {
                        self.completion = None;
                    }
                    None => self.completion = None,
                    _ => {}
                }
            }
            if output.response.response.lost_focus() {
                self.completion = None;
            }
            // Escape closes the list, or goes back to one caret, and typing
            // goes on: without this egui also takes the focus away.
            let escape = self.completion.is_some() || self.carets.len() > 1;
            ui.ctx().memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape,
                    },
                )
            });
            if let Some(c) = &self.completion {
                let rect = output.galley.pos_from_cursor(CCursor::new(c.cursor));
                let at = output.galley_pos + rect.left_bottom().to_vec2();
                let mut clicked = None;
                egui::Area::new(egui::Id::unique(("completion", self.id)))
                    .order(egui::Order::Foreground)
                    .fixed_pos(at + egui::vec2(0.0, 2.0))
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_min_width(220.0);
                            // Size the list from its rows: an area keeps last
                            // frame's size, so a list that grows while typing
                            // would otherwise stay clipped to its old height.
                            let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
                            let height = (c.items.len().min(8) as f32 * row).min(220.0);
                            egui::ScrollArea::vertical()
                                .min_scrolled_height(height)
                                .max_height(height)
                                .show(ui, |ui| {
                                    for (i, item) in c.items.iter().enumerate() {
                                        let tag = match item.kind {
                                            ItemKind::Column => "col",
                                            ItemKind::Table => "table",
                                            ItemKind::Schema => "schema",
                                            ItemKind::Keyword => "kw",
                                            ItemKind::Snippet => "snippet",
                                        };
                                        let resp = ui.horizontal(|ui| {
                                            let r = ui.selectable_label(
                                                i == c.selected,
                                                RichText::new(&item.text).monospace(),
                                            );
                                            ui.label(
                                                RichText::new(format!("{tag}  {}", item.detail))
                                                    .size(11.0)
                                                    .color(theme::pal(ui).tertiary),
                                            );
                                            r
                                        });
                                        if i == c.selected {
                                            resp.inner.scroll_to_me(None);
                                        }
                                        if resp.inner.clicked() {
                                            clicked = Some(i);
                                        }
                                    }
                                });
                        });
                    });
                if let Some(i) = clicked {
                    if let Some(c) = &mut self.completion {
                        c.selected = i;
                    }
                    self.accept_completion();
                }
            }
        }
        self.save_window(ui.ctx(), log);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.content)
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ui, |ui| self.results(ui, keys));
        self.review_window(ui.ctx(), worker, db);
        self.ask_window(ui.ctx(), worker, db, safe_mode);
        self.confirm_window(ui.ctx(), worker, db);
    }

    fn results(&mut self, ui: &mut egui::Ui, keys: &[ForeignKey]) {
        if let Some(plan) = &mut self.plan {
            if plan.ui(ui, !self.outcomes.is_empty()) == plan_ui::Outcome::Close {
                self.plan = None;
            }
            return;
        }
        if self.outcomes.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("Run a query to see results").color(theme::pal(ui).tertiary),
                );
            });
            return;
        }
        if self.outcomes.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                for (i, o) in self.outcomes.iter().enumerate() {
                    let mut text = RichText::new(format!("{}. {}", i + 1, short(&o.sql)));
                    if o.result.is_err() {
                        text = text.color(theme::error_color(ui));
                    }
                    if ui
                        .selectable_label(self.active_result == i, text)
                        .on_hover_text(&o.sql)
                        .clicked()
                    {
                        self.active_result = i;
                        self.selected_cell = None;
                    }
                }
            });
            ui.separator();
        }
        let Some(o) = self.outcomes.get(self.active_result) else {
            return;
        };
        match &o.result {
            Err(e) => {
                theme::status_label(ui, e, false);
                ui.add_space(6.0);
                theme::code_block(ui, &o.sql, 200.0);
            }
            Ok(rs) if rs.returned_rows => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.label(
                        RichText::new(format!(
                            "{} {}  ·  {} ms",
                            rs.rows.len(),
                            if rs.rows.len() == 1 { "row" } else { "rows" },
                            rs.elapsed.as_millis()
                        ))
                        .color(theme::secondary(ui)),
                    );
                    if rs.truncated {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Not all rows are shown").color(theme::error_color(ui)),
                        )
                        .on_hover_text(
                            "The query has more rows. Copying and exporting take only the rows \
                             shown: choose a higher row limit in the toolbar and run it again.",
                        );
                    }
                    ui.add_space(8.0);
                    if theme::toolbar_button(ui, None, "Copy CSV", true).clicked() {
                        ui.ctx().copy_text(sql::to_csv(&rs.columns, &rs.rows));
                    }
                    if theme::toolbar_button(ui, Some(Icon::Download), "Export…", true).clicked()
                    {
                        self.request = Some(Dialog::Export(ExportDialog::new(
                            "result",
                            ExportSource::Rows {
                                columns: rs.columns.clone(),
                                rows: rs.rows.clone(),
                                binary: rs.binary.clone(),
                            },
                        )));
                    }
                    let Some(e) = self.edits.get_mut(&self.active_result) else {
                        return;
                    };
                    let p = theme::pal(ui);
                    ui.add_space(8.0);
                    let n = e.pending();
                    if n > 0 {
                        ui.label(
                            RichText::new(format!(
                                "{n} edited row{}",
                                if n == 1 { "" } else { "s" }
                            ))
                            .color(p.orange),
                        );
                        ui.add_space(4.0);
                        if theme::button(ui, "Review and Commit…", !self.running).clicked() {
                            self.review = Some(self.active_result);
                            self.commit_error = None;
                        }
                        if theme::toolbar_button(ui, None, "Discard", true).clicked() {
                            e.discard();
                        }
                    } else if let Some(why) = e.locked() {
                        ui.label(RichText::new("Not editable").color(p.tertiary))
                            .on_hover_text(why);
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "Double-click a cell to edit {}",
                                e.table_name()
                            ))
                            .color(p.tertiary),
                        );
                    }
                });
                let mut edit = self.edits.get_mut(&self.active_result);
                let acts = grid::result_grid_with(
                    ui,
                    egui::Id::unique(("result", self.id, self.active_result)),
                    &rs.columns,
                    &rs.rows,
                    &mut self.selected_cell,
                    edit.as_deref_mut().map(|e| e.extras(keys)),
                );
                if let Some(e) = edit {
                    for act in acts {
                        match e.act(rs, keys, act) {
                            Ok(Some(link)) => self.open_link = Some(link),
                            Ok(None) => {}
                            Err(why) => self.status = Some(why),
                        }
                    }
                }
            }
            Ok(rs) => {
                theme::status_label(
                    ui,
                    &format!(
                        "Done. {} {} affected  ·  {} ms",
                        rs.rows_affected,
                        if rs.rows_affected == 1 { "row" } else { "rows" },
                        rs.elapsed.as_millis()
                    ),
                    true,
                );
                ui.add_space(6.0);
                theme::code_block(ui, &o.sql, 200.0);
            }
        }
    }

    fn ask_window(
        &mut self,
        ctx: &egui::Context,
        worker: &Worker,
        db: &Arc<Database>,
        safe_mode: SafeMode,
    ) {
        let Some(mut ask) = self.ask.take() else {
            return;
        };
        let (mut run, mut as_written, mut close) = (false, false, false);
        let mut filled = Err(String::new());
        let id = egui::Id::unique(("query-parameters", self.id));
        let modal = theme::modal(ctx, id).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(theme::title("Query Parameters", 15.0));
            ui.add_space(10.0);
            egui::ScrollArea::vertical()
                .id_salt("fields")
                .max_height(260.0)
                .show(ui, |ui| {
                    egui::Grid::new("parameters")
                        .num_columns(3)
                        .spacing([10.0, 8.0])
                        .show(ui, |ui| {
                            let takes_text =
                                |params: &BTreeMap<String, params::Value>, name: &String| {
                                    params
                                        .get(name)
                                        .is_none_or(|v| v.kind != params::Kind::Null)
                                };
                            for (i, name) in ask.names.iter().enumerate() {
                                let last = !ask.names[i + 1..]
                                    .iter()
                                    .any(|n| takes_text(&self.params, n));
                                let value = self.params.entry(name.clone()).or_default();
                                ui.label(RichText::new(format!(":{name}")).monospace());
                                let null = value.kind == params::Kind::Null;
                                let hint = match value.kind {
                                    params::Kind::Null => "NULL",
                                    params::Kind::Sql => "1, 2, 3 or now()",
                                    _ => "",
                                };
                                let field = ui.add_enabled(
                                    !null,
                                    egui::TextEdit::singleline(&mut value.text)
                                        .hint_text(hint)
                                        .desired_width(220.0),
                                );
                                if !null && ask.focus.is_some_and(|f| i >= f) {
                                    ask.focus = None;
                                    field.request_focus();
                                }
                                if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                    if last {
                                        run = true;
                                    } else {
                                        ask.focus = Some(i + 1);
                                    }
                                }
                                ui.push_id(name, |ui| {
                                    theme::segmented(
                                        ui,
                                        &mut value.kind,
                                        &[
                                            (params::Kind::Text, "Text"),
                                            (params::Kind::Number, "Number"),
                                            (params::Kind::Sql, "SQL"),
                                            (params::Kind::Null, "NULL"),
                                        ],
                                    );
                                });
                                ui.end_row();
                            }
                        });
                });
            filled = ask
                .statements
                .iter()
                .map(|s| params::fill(self.kind, s, &self.params))
                .collect::<Result<Vec<_>, _>>();
            ui.add_space(10.0);
            match &filled {
                Ok(statements) => theme::code_block(ui, &statements.join(";\n"), 180.0),
                Err(e) => {
                    ui.label(RichText::new(e).color(theme::secondary(ui)));
                }
            }
            theme::dialog_buttons(ui, |ui| {
                run |= theme::primary_button(ui, "Run", filled.is_ok()).clicked();
                close = theme::button(ui, "Cancel", true).clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    as_written = theme::toolbar_button(ui, None, "Run as Written", true)
                        .on_hover_text("Changes nothing, for SQL where :name is not a parameter")
                        .clicked();
                });
            });
        });
        if close || modal.should_close() {
            return;
        }
        let statements = match filled {
            _ if as_written => ask.statements,
            // Split again: a value given as SQL may hold more statements,
            // which safe mode has to see one by one.
            Ok(s) if run => s
                .iter()
                .flat_map(|s| sql::split_statements(self.kind, s))
                .collect(),
            _ => {
                self.ask = Some(ask);
                return;
            }
        };
        match ask.then {
            Then::Run => self.start(worker, db, safe_mode, &ask.text, statements),
            Then::Explain { analyze } => match <[String; 1]>::try_from(statements) {
                Ok([stmt]) => self.explain_statement(worker, db, stmt, analyze),
                Err(all) => {
                    let e = "The values make this more than one statement.";
                    self.plan = Some(PlanView::new(all.join(";\n"), Err(e.into())));
                }
            },
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context, worker: &Worker, db: &Arc<Database>) {
        let Some(statements) = self.confirm.clone() else {
            return;
        };
        let mut run = false;
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique(("confirm-writes", self.id))).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(theme::title("Run statements that change data?", 15.0));
            ui.add_space(2.0);
            ui.label(
                RichText::new("This connection asks before writing. These statements may change data or schema:")
                    .color(theme::secondary(ui)),
            );
            ui.add_space(10.0);
            let writes: Vec<String> = statements.iter().filter(|s| sql::is_write(self.kind, s)).cloned().collect();
            theme::code_block(ui, &writes.join("\n"), 260.0);
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Run", true).clicked() {
                    run = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    close = true;
                }
            });
        });
        if run {
            self.confirm = None;
            self.execute(worker, db, statements);
        } else if close || modal.should_close() {
            self.confirm = None;
        }
    }
}

impl QueryTab {
    /// The history or saved-queries panel. Returns SQL to put in the editor.
    fn side_panel(&mut self, ui: &mut egui::Ui, log: &mut QueryLog) -> Option<String> {
        if self.side == SidePanel::None {
            return None;
        }
        let mut chosen = None;
        let p = theme::pal(ui);
        egui::Panel::right(("query-side", self.id))
            .frame(
                egui::Frame::new()
                    .fill(p.chrome)
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .resizable(true)
            .default_size(300.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::section_title(
                        ui,
                        if self.side == SidePanel::History {
                            "History"
                        } else {
                            "Saved Queries"
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.side == SidePanel::History
                            && theme::toolbar_button(ui, None, "Clear", !log.history().is_empty())
                                .clicked()
                        {
                            log.clear_history();
                            let _ = log.save();
                        }
                    });
                });
                ui.add_space(4.0);
                theme::search_field(ui, &mut self.history_filter, "Search");
                ui.add_space(6.0);
                let needle = self.history_filter.to_lowercase();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.side == SidePanel::History {
                            if log.history().is_empty() {
                                ui.label(RichText::new("No queries run yet").color(p.tertiary));
                            }
                            for e in log
                                .history()
                                .iter()
                                .filter(|e| e.sql.to_lowercase().contains(&needle))
                            {
                                if theme::list_entry(
                                    ui,
                                    &short(&e.sql),
                                    &format!("{} · {}", e.at, e.connection),
                                    true,
                                )
                                .on_hover_text(&e.sql)
                                .clicked()
                                {
                                    chosen = Some(e.sql.clone());
                                }
                            }
                        } else {
                            if log.saved().is_empty() {
                                ui.label(RichText::new("No saved queries").color(p.tertiary));
                            }
                            let mut delete = None;
                            for q in log.saved().iter().filter(|q| {
                                q.name.to_lowercase().contains(&needle)
                                    || q.sql.to_lowercase().contains(&needle)
                            }) {
                                let resp = theme::list_entry(ui, &q.name, &short(&q.sql), false)
                                    .on_hover_text(&q.sql);
                                if resp.clicked() {
                                    chosen = Some(q.sql.clone());
                                    self.title = q.name.clone();
                                }
                                resp.context_menu(|ui| {
                                    if ui.button(RichText::new("Delete").color(p.red)).clicked() {
                                        delete = Some(q.name.clone());
                                        ui.close();
                                    }
                                });
                            }
                            if let Some(name) = delete {
                                log.delete_saved(&name);
                                let _ = log.save();
                            }
                        }
                    });
            });
        chosen
    }

    fn save_window(&mut self, ctx: &egui::Context, log: &mut QueryLog) {
        let Some(name) = &mut self.save_name else {
            return;
        };
        let mut save = false;
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique(("save-query", self.id))).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(theme::title("Save Query", 15.0));
            ui.add_space(8.0);
            let r = ui.add(
                egui::TextEdit::singleline(name)
                    .hint_text("Name")
                    .desired_width(f32::INFINITY),
            );
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                save = true;
            }
            if log.saved().iter().any(|q| q.name == name.trim()) {
                ui.label(
                    RichText::new("A saved query with this name will be replaced.")
                        .small()
                        .weak(),
                );
            }
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Save", !name.trim().is_empty()).clicked() {
                    save = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    close = true;
                }
            });
        });
        if save && !name.trim().is_empty() {
            let name = name.trim().to_string();
            log.save_query(&name, &self.sql);
            self.status = Some(match log.save() {
                Ok(()) => {
                    self.kept = self.sql.clone();
                    format!("Saved as \"{name}\".")
                }
                Err(e) => format!("Could not save: {e}"),
            });
            self.title = name;
            self.save_name = None;
        } else if close || modal.should_close() {
            self.save_name = None;
        }
    }
}

fn short(sql: &str) -> String {
    let one_line = sql::strip_comments(sql)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut s: String = one_line.chars().take(40).collect();
    if s.len() < one_line.len() {
        s.push('…');
    }
    s
}

/// Colours keywords, strings, numbers and comments.
fn highlight(dark: bool, text_color: Color32, kind: DbKind, text: &str, size: f32) -> LayoutJob {
    let font = FontId::monospace(size);
    let fmt = |color: Color32| TextFormat {
        font_id: font.clone(),
        color,
        ..Default::default()
    };
    let plain = fmt(text_color);
    let keyword = fmt(if dark {
        Color32::from_rgb(110, 170, 255)
    } else {
        Color32::from_rgb(20, 80, 200)
    });
    let string = fmt(if dark {
        Color32::from_rgb(230, 170, 100)
    } else {
        Color32::from_rgb(170, 80, 0)
    });
    let number = fmt(if dark {
        Color32::from_rgb(180, 220, 140)
    } else {
        Color32::from_rgb(30, 130, 50)
    });
    let comment = fmt(Color32::GRAY);

    let mut job = LayoutJob::default();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let c = rest.chars().next().unwrap();
        let (len, format) = if rest.starts_with("--") || (kind == DbKind::MySql && c == '#') {
            (rest.find('\n').unwrap_or(rest.len()), &comment)
        } else if rest.starts_with("/*") {
            (
                rest.find("*/").map(|p| p + 2).unwrap_or(rest.len()),
                &comment,
            )
        } else if c == '\'' || c == '"' || c == '`' {
            let mut end = 1;
            loop {
                match rest[end..].find(c) {
                    None => break end = rest.len(),
                    Some(p) => {
                        end += p + 1;
                        if rest[end..].starts_with(c) {
                            end += 1; // doubled quote
                        } else {
                            break;
                        }
                    }
                }
            }
            (end, if c == '\'' { &string } else { &plain })
        } else if c.is_ascii_digit() && (i == 0 || !is_word(bytes[i - 1] as char)) {
            (
                rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.'))
                    .unwrap_or(rest.len()),
                &number,
            )
        } else if is_word(c) {
            let len = rest.find(|ch: char| !is_word(ch)).unwrap_or(rest.len());
            let word = &rest[..len];
            let is_kw = tablerustin::complete::KEYWORDS
                .binary_search(&word.to_ascii_uppercase().as_str())
                .is_ok();
            (len, if is_kw { &keyword } else { &plain })
        } else {
            (c.len_utf8(), &plain)
        };
        job.append(&rest[..len.max(c.len_utf8())], 0.0, format.clone());
        i += len.max(c.len_utf8());
    }
    job
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The SQL editor's font size, changed with Cmd+= and Cmd+-.
fn editor_font(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("sql-font-size")))
        .unwrap_or(13.0)
}

/// Gives the find matches (char ranges) a background; the current one
/// stronger.
fn mark_matches(
    job: &mut LayoutJob,
    text: &str,
    marks: &[(usize, usize)],
    current: Option<(usize, usize)>,
    dark: bool,
) {
    if marks.is_empty() {
        return;
    }
    // Char index to byte offset.
    let mut offsets: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    offsets.push(text.len());
    let byte = |c: usize| offsets[c.min(offsets.len() - 1)];
    let ranges: Vec<(usize, usize, bool)> = marks
        .iter()
        .map(|&(a, b)| (byte(a), byte(b), Some((a, b)) == current))
        .collect();
    let (soft, strong) = if dark {
        (
            Color32::from_rgba_unmultiplied(255, 214, 10, 60),
            Color32::from_rgba_unmultiplied(255, 159, 10, 150),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(255, 214, 10, 110),
            Color32::from_rgba_unmultiplied(255, 159, 10, 190),
        )
    };
    let mut out = Vec::new();
    for sec in std::mem::take(&mut job.sections) {
        let (start, end) = (sec.byte_range.start.0, sec.byte_range.end.0);
        let mut cuts = vec![start, end];
        for &(a, b, _) in &ranges {
            for x in [a, b] {
                if x > start && x < end {
                    cuts.push(x);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let mut part = sec.clone();
            part.byte_range = egui::text::ByteIndex(w[0])..egui::text::ByteIndex(w[1]);
            if let Some(&(_, _, cur)) = ranges.iter().find(|(a, b, _)| w[0] >= *a && w[1] <= *b) {
                part.format.background = if cur { strong } else { soft };
            }
            out.push(part);
        }
    }
    job.sections = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_are_sorted_for_binary_search() {
        let kw = tablerustin::complete::KEYWORDS;
        let mut sorted = kw.to_vec();
        sorted.sort();
        assert_eq!(sorted, kw);
    }

    #[test]
    fn highlight_keeps_all_text() {
        let text = "SELECT 'a''b', 1.5 -- é\n/* c */ FROM \"t\" WHERE x # y 'open";
        let job = highlight(true, Color32::WHITE, DbKind::MySql, text, 13.0);
        assert_eq!(job.text, text);
        // SELECT, the string, the number, the comments and FROM/WHERE are split out.
        assert!(job.sections.len() > 8);
    }

    /// Draws `tab` in a window `width` points wide, after `events`.
    fn frame(
        tab: &mut QueryTab,
        worker: &Worker,
        db: &Arc<Database>,
        width: f32,
        events: Vec<egui::Event>,
    ) {
        frame_in(tab, worker, db, SafeMode::Off, width, events);
    }

    fn frame_in(
        tab: &mut QueryTab,
        worker: &Worker,
        db: &Arc<Database>,
        safe_mode: SafeMode,
        width: f32,
        events: Vec<egui::Event>,
    ) {
        let catalog = Catalog {
            tables: vec![(None, "customers".into())],
            ..Default::default()
        };
        let mut log = QueryLog::load(std::path::PathBuf::from("/nonexistent/queries.json"));
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = worker.context().run_ui(input, |ui| {
            tab.ui(ui, worker, db, safe_mode, &catalog, &mut log, "test", &[])
        });
        out.textures_delta.clear();
    }

    fn escape() -> Vec<egui::Event> {
        [true, false]
            .map(|pressed| egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Default::default(),
            })
            .into()
    }

    fn tab_with_focus(sql: &str) -> (QueryTab, Worker, Arc<Database>) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let worker = Worker::new(ctx);
        let mut cfg = tablerustin::config::ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = ":memory:".into();
        let db = worker.rt.block_on(Database::connect(&cfg)).unwrap();
        let mut tab = QueryTab::new(1, 1, DbKind::Sqlite, sql.into());
        for _ in 0..2 {
            frame(&mut tab, &worker, &db, 900.0, Vec::new());
        }
        let id = tab.editor_id.unwrap();
        worker.context().memory_mut(|m| m.request_focus(id));
        for _ in 0..2 {
            frame(&mut tab, &worker, &db, 900.0, Vec::new());
        }
        (tab, worker, db)
    }

    #[test]
    fn escape_closes_the_suggestions_and_keeps_typing() {
        let (mut tab, worker, db) = tab_with_focus("");
        let text = |t: &str| vec![egui::Event::Text(t.into())];
        frame(&mut tab, &worker, &db, 900.0, text("cus"));
        assert!(tab.completion.is_some());
        frame(&mut tab, &worker, &db, 900.0, escape());
        assert!(tab.completion.is_none());
        frame(&mut tab, &worker, &db, 900.0, text("t"));
        assert_eq!(tab.sql, "cust");
        // With nothing to close, Escape leaves the editor as before.
        tab.completion = None;
        frame(&mut tab, &worker, &db, 900.0, Vec::new());
        frame(&mut tab, &worker, &db, 900.0, escape());
        frame(&mut tab, &worker, &db, 900.0, text("x"));
        assert_eq!(tab.sql, "cust");
    }

    #[test]
    fn escape_goes_back_to_one_caret() {
        let (mut tab, worker, db) = tab_with_focus("a\nb");
        tab.set_carets(vec![Caret::at(1), Caret::at(3)]);
        frame(&mut tab, &worker, &db, 900.0, Vec::new());
        assert_eq!(tab.carets.len(), 2);
        frame(&mut tab, &worker, &db, 900.0, escape());
        assert!(tab.carets.len() < 2);
        let id = tab.editor_id.unwrap();
        assert!(worker.context().memory(|m| m.has_focus(id)));
    }

    #[test]
    fn unsaved_text_is_what_is_kept_nowhere() {
        let mut q = QueryTab::new(1, 1, DbKind::Sqlite, String::new());
        assert!(!q.unsaved_text());
        q.sql = "SELECT 1".into();
        assert!(q.unsaved_text());
        // Run: the history has it.
        q.kept = "SELECT 1".into();
        q.sql.push('\n');
        assert!(!q.unsaved_text());
        // Text the app opened is not the user's to lose.
        assert!(!QueryTab::new(2, 2, DbKind::Sqlite, "SELECT 2".into()).unsaved_text());
    }

    fn enter() -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]
    }

    /// The statements the worker answers a run of.
    fn answer(tab: &mut QueryTab, worker: &Worker) -> Vec<String> {
        let wait = std::time::Duration::from_secs(20);
        let Ok(Event::QueryFinished { outcomes, .. }) = worker.rx.recv_timeout(wait) else {
            panic!("the query did not finish");
        };
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
        let sent = outcomes.iter().map(|o| o.sql.clone()).collect();
        tab.on_finished(outcomes, worker);
        sent
    }

    #[test]
    fn parameters_are_asked_for_and_filled_in() {
        let sql = "SELECT :a, :b";
        let (mut tab, worker, db) = tab_with_focus(sql);
        tab.run(&worker, &db, SafeMode::Off, true);
        assert!(tab.ask.is_some() && !tab.running);
        for _ in 0..2 {
            frame(&mut tab, &worker, &db, 900.0, Vec::new());
        }
        let text = |t: &str| vec![egui::Event::Text(t.into())];
        frame(&mut tab, &worker, &db, 900.0, text("it's"));
        // Enter goes on to the next field, and runs from the last.
        frame(&mut tab, &worker, &db, 900.0, enter());
        assert!(tab.ask.is_some() && !tab.running);
        frame(&mut tab, &worker, &db, 900.0, text(":a"));
        frame(&mut tab, &worker, &db, 900.0, enter());
        assert!(tab.ask.is_none() && tab.running);
        assert_eq!(answer(&mut tab, &worker), ["SELECT 'it''s', ':a'"]);
        // The history keeps the query as written, and the tab the values.
        assert_eq!(tab.last_run.as_deref(), Some(sql));
        assert_eq!(tab.params["a"].text, "it's");
        assert_eq!(tab.sql, sql);
    }

    #[test]
    fn escape_cancels_the_parameters() {
        let (mut tab, worker, db) = tab_with_focus("SELECT :a");
        tab.run(&worker, &db, SafeMode::Off, true);
        for _ in 0..2 {
            frame(&mut tab, &worker, &db, 900.0, Vec::new());
        }
        for _ in 0..3 {
            frame(&mut tab, &worker, &db, 900.0, escape());
        }
        assert!(tab.ask.is_none() && !tab.running);
        assert_eq!(tab.last_run, None);
    }

    /// Runs with `:a` given as SQL text, by Enter in its field.
    fn run_with(sql: &str, value: &str, safe_mode: SafeMode, explain: bool) -> QueryTab {
        let (mut tab, worker, db) = tab_with_focus(sql);
        let kind = params::Kind::Sql;
        let text = value.to_string();
        tab.params.insert("a".into(), params::Value { kind, text });
        if explain {
            tab.explain(&worker, &db, false);
        } else {
            tab.run(&worker, &db, safe_mode, true);
        }
        for events in [Vec::new(), Vec::new(), enter()] {
            frame_in(&mut tab, &worker, &db, safe_mode, 900.0, events);
        }
        assert!(tab.ask.is_none());
        tab
    }

    #[test]
    fn safe_mode_sees_the_values() {
        let value = "1; DELETE FROM t";
        let tab = run_with("SELECT :a", value, SafeMode::ReadOnly, false);
        assert!(!tab.running);
        assert!(tab.outcomes[0].result.is_err());
        let tab = run_with("SELECT :a", value, SafeMode::ConfirmWrites, false);
        assert!(!tab.running);
        assert_eq!(tab.confirm.as_ref().unwrap().len(), 2);
        // Explaining runs nothing that was slipped in either.
        let tab = run_with("SELECT :a", value, SafeMode::Off, true);
        assert!(!tab.running && tab.plan.is_some());
    }
}
