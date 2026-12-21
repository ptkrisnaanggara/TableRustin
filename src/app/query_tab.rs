//! A SQL query tab: an editor with highlighting and a result per statement.

use std::sync::Arc;

use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::{self, text::LayoutJob, Color32, FontId, Key, RichText, TextFormat};
use tablerustin::complete::{self, Catalog, Item, ItemKind};
use tablerustin::config::{DbKind, SafeMode};
use tablerustin::db::{Database, StatementOutcome};
use tablerustin::history::QueryLog;
use tablerustin::sql;

use super::dialogs::{Dialog, ExportDialog, ExportSource};
use super::icons::Icon;
use super::{grid, theme, Event, Worker};

/// The open autocomplete list.
struct Completion {
    items: Vec<complete::Item>,
    selected: usize,
    /// Char range of the word being replaced.
    start: usize,
    cursor: usize,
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
    kind: DbKind,
    outcomes: Vec<StatementOutcome>,
    active_result: usize,
    pub running: bool,
    /// Statements waiting for the user to confirm writes (safe mode).
    confirm: Option<Vec<String>>,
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
}

impl QueryTab {
    pub fn new(id: u64, number: usize, kind: DbKind, sql: String) -> Self {
        let cursor = sql.chars().count();
        Self {
            id,
            title: format!("Query {number}"),
            sql,
            kind,
            outcomes: Vec::new(),
            active_result: 0,
            running: false,
            confirm: None,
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
    pub fn on_finished(&mut self, outcomes: Vec<StatementOutcome>) -> bool {
        self.running = false;
        let wrote = outcomes
            .iter()
            .any(|o| o.result.is_ok() && sql::is_write(&o.sql));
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
        wrote
    }

    fn run(&mut self, worker: &Worker, db: &Arc<Database>, safe_mode: SafeMode) {
        let text = self
            .selection
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.sql.clone());
        let statements = sql::split_statements(self.kind, &text);
        if statements.is_empty() {
            return;
        }
        self.last_run = Some(text.trim().to_string());
        let writes: Vec<&String> = statements.iter().filter(|s| sql::is_write(s)).collect();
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
            }
            SafeMode::ConfirmWrites if !writes.is_empty() => self.confirm = Some(statements),
            _ => self.execute(worker, db, statements),
        }
    }

    fn execute(&mut self, worker: &Worker, db: &Arc<Database>, statements: Vec<String>) {
        self.running = true;
        self.status = None;
        let (db, tab) = (db.clone(), self.id);
        worker.spawn(async move {
            let outcomes = db.run_script(statements).await;
            Event::QueryFinished { tab, outcomes }
        });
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
    ) {
        use egui::{KeyboardShortcut as Ks, Modifiers as M};
        // Record a finished run in the history.
        if !self.running && !self.outcomes.is_empty() {
            if let Some(text) = self.last_run.take() {
                log.record(&text, connection);
                let _ = log.save();
            }
        }
        let run_key = ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::COMMAND, Key::Enter)));
        let format_key =
            ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::COMMAND | M::SHIFT, Key::F)));
        let editor_focused = self
            .editor_id
            .is_some_and(|id| ui.memory(|m| m.has_focus(id)));
        let force_complete =
            editor_focused && ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::CTRL, Key::Space)));
        if editor_focused && self.completion.is_some() {
            let (down, up, accept, close) = ui.input_mut(|i| {
                (
                    i.consume_key(M::NONE, Key::ArrowDown),
                    i.consume_key(M::NONE, Key::ArrowUp),
                    i.consume_key(M::NONE, Key::Tab) || i.consume_key(M::NONE, Key::Enter),
                    i.consume_key(M::NONE, Key::Escape),
                )
            });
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
                ui.horizontal(|ui| {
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
                    let run = theme::primary_button(ui, label, !self.running)
                        .on_hover_text("Ctrl+Enter. With text selected, runs only the selection.");
                    if (run.clicked() || run_key) && !self.running {
                        self.run(worker, db, safe_mode);
                    }
                    ui.add_space(6.0);
                    if theme::toolbar_button(ui, Some(Icon::Wand), "Format", true)
                        .on_hover_text("Ctrl+Shift+F")
                        .clicked()
                        || format_key
                    {
                        self.sql = tablerustin::format_sql(&self.sql);
                        self.completion = None;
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
                    self.snippets_menu(ui);
                    if self.running {
                        ui.add_space(8.0);
                        ui.spinner();
                        ui.label(RichText::new("Running…").color(p.secondary));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                        if let Some(s) = &self.status {
                            ui.add_space(6.0);
                            ui.label(RichText::new(s).color(p.secondary));
                        }
                    });
                });
            });
        theme::hairline(ui);

        if let Some(sql) = self.side_panel(ui, log) {
            self.sql = sql;
            self.completion = None;
        }
        let kind = self.kind;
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
                        let mut job = highlight(ui.visuals().dark_mode, ui.visuals().text_color(), kind, buf.as_str());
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
                        .hint_text("Write SQL here. Ctrl+Enter runs it; with a selection, only the selection.")
                        .layouter(&mut layouter)
                        .show(ui);
                    if output.response.has_focus() || output.cursor_range.is_some() {
                        self.selection = output.cursor_range.filter(|r| !r.is_empty()).map(|r| {
                            let range = r.as_sorted_char_range();
                            self.sql.chars().skip(range.start.0).take(range.end.0 - range.start.0).collect()
                        });
                    }
                    editor_output = Some(output);
                });
            });
        if let Some(output) = editor_output {
            let id = output.response.response.id;
            self.editor_id = Some(id);
            if let Some(pos) = self.move_cursor.take() {
                let mut state = output.state.clone();
                state
                    .cursor
                    .set_char_range(Some(CCursorRange::one(CCursor::new(pos))));
                state.store(ui.ctx(), id);
                ui.ctx().memory_mut(|m| m.request_focus(id));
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
                        if qualifier.is_none() && (!prefix.is_empty() || force_complete) {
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
            .show(ui, |ui| self.results(ui));
        self.confirm_window(ui.ctx(), worker, db);
    }

    fn results(&mut self, ui: &mut egui::Ui) {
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
                ui.horizontal(|ui| {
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
                            },
                        )));
                    }
                });
                grid::result_grid(
                    ui,
                    egui::Id::unique(("result", self.id, self.active_result)),
                    &rs.columns,
                    &rs.rows,
                    &mut self.selected_cell,
                );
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
            let writes: Vec<String> = statements.iter().filter(|s| sql::is_write(s)).cloned().collect();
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
                Ok(()) => format!("Saved as \"{name}\"."),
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
fn highlight(dark: bool, text_color: Color32, kind: DbKind, text: &str) -> LayoutJob {
    let font = FontId::monospace(13.0);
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
        let job = highlight(true, Color32::WHITE, DbKind::MySql, text);
        assert_eq!(job.text, text);
        // SELECT, the string, the number, the comments and FROM/WHERE are split out.
        assert!(job.sections.len() > 8);
    }
}
