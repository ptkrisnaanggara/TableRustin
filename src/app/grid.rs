//! Read-only result grid, plus cell helpers shared with the table grid.

use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};
use tablerustin::sql::Cell;

pub const ROW_HEIGHT: f32 = 22.0;
const MAX_CELL_CHARS: usize = 200;

/// Text for a cell in the grid: one line, shortened.
pub fn preview(value: &str) -> String {
    let line = value.lines().next().unwrap_or("");
    let more = line.len() < value.len();
    let mut s: String = line.chars().take(MAX_CELL_CHARS).collect();
    if more || s.len() < line.len() {
        s.push('…');
    }
    s
}

/// Shows a value, `NULL` or `DEFAULT` the way the grid does.
pub fn cell_label(ui: &mut egui::Ui, value: Option<&Cell>) {
    let text = match value {
        None => RichText::new("DEFAULT")
            .italics()
            .color(super::theme::pal(ui).tertiary),
        Some(None) => RichText::new("NULL")
            .italics()
            .color(super::theme::pal(ui).tertiary),
        Some(Some(v)) => RichText::new(preview(v)).color(super::theme::pal(ui).text),
    };
    ui.add(egui::Label::new(text).truncate().selectable(false));
}

/// A value shown through a plugin formatter, tinted so it reads as display
/// only. Hover shows the stored value.
pub fn formatted_label(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let p = super::theme::pal(ui);
    ui.add(
        egui::Label::new(RichText::new(preview(text)).color(p.accent))
            .truncate()
            .selectable(false)
            .sense(egui::Sense::hover()),
    )
}

/// Starting column width from the header and the first rows' content.
pub fn initial_width(header: &str, rows: &[Vec<Cell>], col: usize) -> f32 {
    let longest = rows
        .iter()
        .take(50)
        .filter_map(|r| r.get(col)?.as_deref())
        .map(|v| preview(v).chars().count())
        .max()
        .unwrap_or(4)
        .max(header.chars().count() + 2);
    (longest as f32 * 7.5 + 16.0).clamp(60.0, 360.0)
}

/// Leaves room at the right of a cell for an arrow to the row a foreign key
/// names. Draw the value in the space returned; true when it was clicked.
pub fn follow_button(ui: &mut egui::Ui, id: egui::Id, target: &str) -> (egui::Rect, bool) {
    let all = ui.max_rect();
    let p = super::theme::pal(ui);
    let at = egui::Rect::from_min_max(egui::pos2(all.right() - 18.0, all.top()), all.max);
    let resp = ui
        .interact(at, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Go to {target}"));
    let color = if resp.hovered() { p.accent } else { p.tertiary };
    let icon = egui::Rect::from_center_size(at.center(), egui::vec2(10.0, 10.0));
    super::icons::paint(ui.painter(), icon, super::icons::Icon::Follow, color);
    let rest = egui::Rect::from_min_max(all.min, egui::pos2(at.left(), all.bottom()));
    (rest, resp.clicked())
}

/// A cell being edited in place.
pub struct Editing {
    pub row: usize,
    pub col: usize,
    pub text: String,
    pub focus: bool,
}

/// What a result grid can do beyond showing values.
pub struct Extras<'a> {
    /// Changed cells, by (row, column).
    pub edits: &'a std::collections::BTreeMap<(usize, usize), Cell>,
    /// Which columns can be edited.
    pub editable: Vec<bool>,
    /// The table each column's values lead to.
    pub follow: Vec<Option<String>>,
    pub editing: &'a mut Option<Editing>,
}

/// What the user did in a result grid.
pub enum Act {
    Edit(usize, usize),
    /// The editor at this cell was left.
    Commit(usize, usize),
    Cancel(usize, usize),
    SetNull(usize, usize),
    Revert(usize, usize),
    Follow(usize, usize),
}

/// A virtualised, read-only grid of query results.
pub fn result_grid(
    ui: &mut egui::Ui,
    id: egui::Id,
    columns: &[String],
    rows: &[Vec<Cell>],
    selected: &mut Option<(usize, usize)>,
) {
    result_grid_with(ui, id, columns, rows, selected, None);
}

/// A result grid whose cells may be edited and followed.
pub fn result_grid_with(
    ui: &mut egui::Ui,
    id: egui::Id,
    columns: &[String],
    rows: &[Vec<Cell>],
    selected: &mut Option<(usize, usize)>,
    mut extras: Option<Extras<'_>>,
) -> Vec<Act> {
    let mut acts = Vec::new();
    let mut builder = TableBuilder::new(ui)
        // Widths are remembered per id; include the columns so a new result
        // with different columns gets fresh widths.
        .id_salt((id, columns))
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .auto_shrink([false, false])
        .column(Column::exact(row_number_width(rows.len())));
    for (i, c) in columns.iter().enumerate() {
        builder = builder.column(
            Column::initial(initial_width(c, rows, i))
                .at_least(40.0)
                .clip(true),
        );
    }
    builder
        .header(ROW_HEIGHT + 2.0, |mut header| {
            header.col(|ui| {
                header_bg(ui);
                ui.label(
                    RichText::new("#")
                        .size(11.5)
                        .color(super::theme::pal(ui).tertiary),
                );
            });
            for c in columns {
                header.col(|ui| {
                    header_bg(ui);
                    ui.add(
                        egui::Label::new(
                            RichText::new(c).size(12.0).family(super::theme::semibold()),
                        )
                        .truncate(),
                    );
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, rows.len(), |mut row| {
                let r = row.index();
                row.set_selected(selected.is_some_and(|(sr, _)| sr == r));
                row.col(|ui| {
                    ui.label(
                        RichText::new((r + 1).to_string())
                            .size(11.0)
                            .color(super::theme::pal(ui).tertiary),
                    );
                });
                for (c, value) in rows[r].iter().enumerate() {
                    let edit = extras.as_ref().and_then(|x| x.edits.get(&(r, c)));
                    let edited = edit.is_some();
                    let value = edit.unwrap_or(value);
                    let can_edit = extras.as_ref().is_some_and(|x| x.editable[c]);
                    let follow = extras
                        .as_ref()
                        .and_then(|x| x.follow[c].clone())
                        .filter(|_| value.is_some());
                    let mut in_editor = false;
                    let (_, resp) = row.col(|ui| {
                        if edited {
                            let bg = super::theme::edited_bg(ui);
                            ui.painter().rect_filled(ui.max_rect(), 0.0, bg);
                        }
                        let editing = extras
                            .as_mut()
                            .and_then(|x| x.editing.as_mut().filter(|e| (e.row, e.col) == (r, c)));
                        if let Some(e) = editing {
                            in_editor = true;
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut e.text)
                                    .desired_width(f32::INFINITY)
                                    .margin(egui::Margin::symmetric(2, 0)),
                            );
                            if std::mem::take(&mut e.focus) {
                                resp.request_focus();
                            }
                            if resp.lost_focus() {
                                let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                acts.push(if cancel {
                                    Act::Cancel(r, c)
                                } else {
                                    Act::Commit(r, c)
                                });
                            }
                        } else if let Some(target) = &follow {
                            let (rest, clicked) =
                                follow_button(ui, ui.scope_id().with(("follow", r, c)), target);
                            if clicked {
                                acts.push(Act::Follow(r, c));
                            }
                            ui.scope_builder(egui::UiBuilder::new().max_rect(rest), |ui| {
                                cell_label(ui, Some(value))
                            });
                        } else {
                            cell_label(ui, Some(value));
                        }
                    });
                    if in_editor {
                        continue;
                    }
                    if resp.clicked() {
                        *selected = Some((r, c));
                    }
                    if resp.double_clicked() && can_edit {
                        acts.push(Act::Edit(r, c));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Copy value").clicked() {
                            ui.ctx().copy_text(value.clone().unwrap_or_default());
                            ui.close();
                        }
                        if ui.button("Copy row as CSV").clicked() {
                            ui.ctx().copy_text(tablerustin::sql::to_csv(
                                columns,
                                std::slice::from_ref(&rows[r]),
                            ));
                            ui.close();
                        }
                        if let Some(target) = &follow {
                            if ui.button(format!("Go to {target}")).clicked() {
                                acts.push(Act::Follow(r, c));
                                ui.close();
                            }
                        }
                        if !can_edit {
                            return;
                        }
                        ui.separator();
                        if ui.button("Edit").clicked() {
                            acts.push(Act::Edit(r, c));
                            ui.close();
                        }
                        if ui.button("Set NULL").clicked() {
                            acts.push(Act::SetNull(r, c));
                            ui.close();
                        }
                        if edited && ui.button("Revert cell").clicked() {
                            acts.push(Act::Revert(r, c));
                            ui.close();
                        }
                    });
                }
            });
        });
    acts
}

pub fn row_number_width(rows: usize) -> f32 {
    (rows.max(1).to_string().len() as f32 * 8.0 + 16.0).max(36.0)
}

/// Paints the header cell background of a grid.
pub fn header_bg(ui: &mut egui::Ui) {
    let rect = ui.max_rect().expand2(egui::vec2(4.0, 0.0));
    ui.painter()
        .rect_filled(rect, 0.0, super::theme::pal(ui).chrome);
}
