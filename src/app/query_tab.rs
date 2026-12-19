//! A SQL query tab: an editor with highlighting and a result per statement.

use std::sync::Arc;

use eframe::egui::{self, text::LayoutJob, Color32, FontId, Key, RichText, TextFormat};
use tablerustin::config::{DbKind, SafeMode};
use tablerustin::db::{Database, StatementOutcome};
use tablerustin::sql;

use super::{grid, theme, Event, Worker};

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
}

impl QueryTab {
    pub fn new(id: u64, number: usize, kind: DbKind, sql: String) -> Self {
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

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        db: &Arc<Database>,
        safe_mode: SafeMode,
    ) {
        use egui::{KeyboardShortcut as Ks, Modifiers as M};
        let run_key = ui.input_mut(|i| i.consume_shortcut(&Ks::new(M::COMMAND, Key::Enter)));

        ui.horizontal(|ui| {
            let label = if self
                .selection
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                "▶ Run selection"
            } else {
                "▶ Run all"
            };
            let run = ui
                .add_enabled(
                    !self.running,
                    egui::Button::new(RichText::new(label).strong()),
                )
                .on_hover_text("Ctrl+Enter");
            if (run.clicked() || run_key) && !self.running {
                self.run(worker, db, safe_mode);
            }
            if self.running {
                ui.spinner();
                ui.label("Running…");
            }
            if safe_mode != SafeMode::Off {
                ui.label(RichText::new(format!("🔒 Safe mode: {}", safe_mode.label())).weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(s) = &self.status {
                    ui.label(RichText::new(s).weak());
                }
            });
        });

        let kind = self.kind;
        egui::Panel::top(("editor", self.id))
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
                });
            });

        egui::CentralPanel::default().show(ui, |ui| self.results(ui));
        self.confirm_window(ui.ctx(), worker, db);
    }

    fn results(&mut self, ui: &mut egui::Ui) {
        if self.outcomes.is_empty() {
            ui.label(RichText::new("Results appear here.").weak());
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
                ui.colored_label(theme::error_color(ui), RichText::new(e).monospace());
                ui.label(RichText::new(&o.sql).monospace().weak());
            }
            Ok(rs) if rs.returned_rows => {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} row(s) · {} ms",
                            rs.rows.len(),
                            rs.elapsed.as_millis()
                        ))
                        .weak(),
                    );
                    if ui.small_button("Copy CSV").clicked() {
                        ui.ctx().copy_text(sql::to_csv(&rs.columns, &rs.rows));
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
                ui.colored_label(
                    theme::ok_color(ui),
                    format!(
                        "✔ Done. {} row(s) affected · {} ms",
                        rs.rows_affected,
                        rs.elapsed.as_millis()
                    ),
                );
                ui.label(RichText::new(&o.sql).monospace().weak());
            }
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context, worker: &Worker, db: &Arc<Database>) {
        let Some(statements) = self.confirm.clone() else {
            return;
        };
        let mut run = false;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique(("confirm-writes", self.id))).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading("Run statements that change data?");
            ui.label("Safe mode is on for this connection. These statements may change data or schema:");
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for s in statements.iter().filter(|s| sql::is_write(s)) {
                    ui.label(RichText::new(s).monospace());
                    ui.separator();
                }
            });
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Run").strong()).clicked() {
                    run = true;
                }
                if ui.button("Cancel").clicked() {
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

const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "DATABASE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GRANT",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRIMARY",
    "REFERENCES",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SET",
    "SHOW",
    "TABLE",
    "THEN",
    "TO",
    "TRANSACTION",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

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
            let is_kw = KEYWORDS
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
        let mut sorted = KEYWORDS.to_vec();
        sorted.sort();
        assert_eq!(sorted, KEYWORDS);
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
