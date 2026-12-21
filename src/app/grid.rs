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

/// A virtualised, read-only grid of query results.
pub fn result_grid(
    ui: &mut egui::Ui,
    id: egui::Id,
    columns: &[String],
    rows: &[Vec<Cell>],
    selected: &mut Option<(usize, usize)>,
) {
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
                    let (_, resp) = row.col(|ui| cell_label(ui, Some(value)));
                    if resp.clicked() {
                        *selected = Some((r, c));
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
                    });
                }
            });
        });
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
