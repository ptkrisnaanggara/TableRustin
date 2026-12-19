//! Modal dialogs of the workspace: reviewing schema SQL before it runs,
//! editing columns and indexes, creating tables, exporting and importing.

use std::sync::Arc;

use eframe::egui::{self, RichText};
use tablerustin::config::DbKind;
use tablerustin::db::{ColumnInfo, Database};
use tablerustin::ddl::{self, Change, ColumnDef};
use tablerustin::export::{self, Format};
use tablerustin::sql::{self, Cell, TableRef};

use super::icons::Icon;
use super::{err_text, theme, Event, Worker};

/// What to do once a dialog's work has succeeded.
#[derive(Clone, Debug)]
pub enum After {
    /// Reload the table list (always done) and nothing else.
    Nothing,
    /// Reload the structure and data of this table's open tab.
    RefreshTable(TableRef),
    /// The table is gone or renamed: close its tab.
    CloseTable(TableRef),
}

pub enum Dialog {
    /// Statements to review, then run in one go.
    Sql {
        title: String,
        statements: Vec<String>,
        danger: bool,
        after: After,
    },
    Column(ColumnEditor),
    Index(IndexEditor),
    CreateTable(CreateTable),
    RenameTable {
        table: TableRef,
        name: String,
    },
    Export(ExportDialog),
    Import(ImportDialog),
}

/// State shared by every dialog: is work running, and its last error.
#[derive(Default)]
pub struct DialogState {
    pub running: bool,
    pub error: Option<String>,
    cancelled: bool,
}

pub enum Next {
    Stay,
    Close,
    Open(Box<Dialog>),
}

pub struct ColumnEditor {
    pub table: TableRef,
    /// The column being changed; `None` adds a new one.
    pub old: Option<ColumnDef>,
    pub def: ColumnDef,
}

impl ColumnEditor {
    pub fn new(table: TableRef, existing: Option<&ColumnInfo>) -> Self {
        let old = existing.map(|c| ColumnDef {
            name: c.name.clone(),
            data_type: c.data_type.clone(),
            nullable: c.nullable,
            default: c.default.clone().unwrap_or_default(),
            primary_key: c.primary_key,
        });
        let def = old.clone().unwrap_or(ColumnDef {
            nullable: true,
            ..Default::default()
        });
        Self { table, old, def }
    }
}

pub struct IndexEditor {
    pub table: TableRef,
    pub columns: Vec<(String, bool)>,
    pub name: String,
    pub unique: bool,
}

impl IndexEditor {
    pub fn new(table: TableRef, columns: &[ColumnInfo]) -> Self {
        Self {
            table,
            columns: columns.iter().map(|c| (c.name.clone(), false)).collect(),
            name: String::new(),
            unique: false,
        }
    }
}

pub struct CreateTable {
    pub schema: String,
    pub name: String,
    pub columns: Vec<ColumnDef>,
}

impl CreateTable {
    pub fn new(kind: DbKind) -> Self {
        let id_type = match kind {
            DbKind::Postgres => "bigserial",
            DbKind::MySql => "bigint AUTO_INCREMENT",
            DbKind::Sqlite => "integer",
        };
        Self {
            schema: if kind == DbKind::Postgres {
                "public".into()
            } else {
                String::new()
            },
            name: String::new(),
            columns: vec![ColumnDef {
                name: "id".into(),
                data_type: id_type.into(),
                nullable: false,
                default: String::new(),
                primary_key: true,
            }],
        }
    }
}

/// Where exported rows come from.
pub enum ExportSource {
    /// All rows of a table that match a WHERE clause, read when exporting.
    Table {
        table: TableRef,
        where_clause: Option<String>,
    },
    /// Rows already loaded, such as a query result.
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<Cell>>,
    },
}

pub struct ExportDialog {
    pub name: String,
    pub source: ExportSource,
    pub format: Format,
    pub path: String,
}

impl ExportDialog {
    pub fn new(name: &str, source: ExportSource) -> Self {
        let format = Format::Csv;
        Self {
            path: default_path(name, format.extension()),
            name: name.to_string(),
            source,
            format,
        }
    }
}

pub struct ImportDialog {
    pub table: TableRef,
    pub path: String,
    pub empty_is_null: bool,
}

fn default_path(name: &str, ext: &str) -> String {
    let dir = directories::UserDirs::new()
        .and_then(|d| d.download_dir().map(|p| p.to_path_buf()))
        .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()))
        .unwrap_or_default();
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{safe}.{ext}")).display().to_string()
}

/// Common column types, offered in the column editor.
fn type_suggestions(kind: DbKind) -> &'static [&'static str] {
    match kind {
        DbKind::Postgres => &[
            "integer",
            "bigint",
            "bigserial",
            "numeric(12,2)",
            "text",
            "varchar(255)",
            "boolean",
            "date",
            "timestamp",
            "timestamptz",
            "jsonb",
            "uuid",
            "bytea",
        ],
        DbKind::MySql => &[
            "int",
            "bigint",
            "decimal(12,2)",
            "varchar(255)",
            "text",
            "tinyint(1)",
            "date",
            "datetime",
            "timestamp",
            "json",
            "blob",
        ],
        DbKind::Sqlite => &["integer", "real", "text", "blob", "numeric"],
    }
}

fn column_fields(ui: &mut egui::Ui, kind: DbKind, def: &mut ColumnDef, with_pk: bool) {
    egui::Grid::new("column-fields")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label(RichText::new("Name").color(theme::secondary(ui)));
            ui.add(egui::TextEdit::singleline(&mut def.name).desired_width(260.0));
            ui.end_row();
            ui.label(RichText::new("Type").color(theme::secondary(ui)));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut def.data_type).desired_width(200.0));
                egui::ComboBox::from_id_salt("type-pick")
                    .selected_text("…")
                    .width(40.0)
                    .show_ui(ui, |ui| {
                        for t in type_suggestions(kind) {
                            if ui.selectable_label(def.data_type == *t, *t).clicked() {
                                def.data_type = t.to_string();
                            }
                        }
                    });
            });
            ui.end_row();
            ui.label(RichText::new("Default").color(theme::secondary(ui)));
            ui.add(
                egui::TextEdit::singleline(&mut def.default)
                    .hint_text("SQL expression, e.g. 0 or 'text' or now()")
                    .desired_width(260.0),
            );
            ui.end_row();
            ui.label("");
            ui.horizontal(|ui| {
                ui.checkbox(&mut def.nullable, "Allow NULL");
                if with_pk {
                    ui.checkbox(&mut def.primary_key, "Primary key");
                }
            });
            ui.end_row();
        });
}

fn sql_block(ui: &mut egui::Ui, statements: &[String]) {
    theme::code_block(ui, &statements.join("\n"), 280.0);
}

fn dialog_title(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(theme::title(text, 15.0));
    ui.add_space(10.0);
}

impl Dialog {
    /// Shows the dialog. `read_only` blocks anything that changes data.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        state: &mut DialogState,
        worker: &Worker,
        db: &Arc<Database>,
        read_only: bool,
    ) -> Next {
        let kind = db.kind;
        let mut next = Next::Stay;
        let modal = theme::modal(ctx, egui::Id::unique("workspace-dialog")).show(ctx, |ui| {
            ui.set_width(560.0);
            match self {
                Dialog::Sql {
                    title,
                    statements,
                    danger,
                    ..
                } => {
                    dialog_title(ui, title.as_str());
                    ui.label(
                        RichText::new(if *danger {
                            "This cannot be undone. These statements will run:"
                        } else {
                            "These statements will run in one transaction:"
                        })
                        .color(theme::secondary(ui)),
                    );
                    ui.add_space(8.0);
                    sql_block(ui, statements);
                    let label = if *danger { "Run" } else { "Apply" };
                    if buttons_with(ui, state, label, read_only, *danger) {
                        state.running = true;
                        state.error = None;
                        let (db, stmts) = (db.clone(), statements.clone());
                        let msg = format!("{} — done.", title.trim_end_matches('?'));
                        worker.spawn(async move {
                            Event::DialogDone(
                                db.run_transaction(stmts)
                                    .await
                                    .map(|_| msg)
                                    .map_err(err_text),
                            )
                        });
                    }
                }
                Dialog::Column(ed) => {
                    dialog_title(ui, match &ed.old {
                        Some(c) => format!("Edit column {}", c.name),
                        None => format!("Add column to {}", ed.table.name),
                    });
                    column_fields(ui, kind, &mut ed.def, false);
                    if ed.old.is_some() && kind == DbKind::Sqlite {
                        ui.label(
                            RichText::new(
                                "SQLite can only rename a column; other changes need a new table.",
                            )
                            .size(11.5)
                            .color(theme::pal(ui).tertiary),
                        );
                    }
                    if buttons(ui, state, "Review SQL", read_only) {
                        state.error = None;
                        let mut renamed = ed.old.clone().unwrap_or_default();
                        renamed.name = ed.def.name.clone();
                        let title = if ed.old.is_some() { "Change column" } else { "Add column" };
                        let changes = match &ed.old {
                            None => vec![Change::AddColumn(ed.def.clone())],
                            Some(_) if kind == DbKind::Sqlite && renamed != ed.def => {
                                state.error = Some(
                                    "SQLite can only rename a column. Put the type, default and NULL back as they were."
                                        .into(),
                                );
                                vec![]
                            }
                            Some(old) if kind == DbKind::Sqlite || *old == ed.def => {
                                if old.name == ed.def.name {
                                    vec![]
                                } else {
                                    vec![Change::RenameColumn {
                                        from: old.name.clone(),
                                        to: ed.def.name.clone(),
                                    }]
                                }
                            }
                            Some(old) => vec![Change::AlterColumn {
                                old: old.clone(),
                                new: ed.def.clone(),
                            }],
                        };
                        if state.error.is_none() || !changes.is_empty() {
                            next = review(kind, &ed.table, title, changes, state);
                        }
                    }
                }
                Dialog::Index(ed) => {
                    dialog_title(ui, format!("Add index to {}", ed.table.name));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Name").color(theme::secondary(ui)));
                        ui.add(
                            egui::TextEdit::singleline(&mut ed.name)
                                .hint_text("generated if empty")
                                .desired_width(260.0),
                        );
                        ui.checkbox(&mut ed.unique, "Unique");
                    });
                    ui.label("Columns, in order of the checkboxes:");
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            for (name, on) in &mut ed.columns {
                                ui.checkbox(on, name.as_str());
                            }
                        });
                    if buttons(ui, state, "Review SQL", read_only) {
                        let change = Change::AddIndex {
                            name: ed.name.clone(),
                            columns: ed
                                .columns
                                .iter()
                                .filter(|(_, on)| *on)
                                .map(|(n, _)| n.clone())
                                .collect(),
                            unique: ed.unique,
                        };
                        next = review(kind, &ed.table, "Add index", vec![change], state);
                    }
                }
                Dialog::CreateTable(ct) => {
                    ui.set_width(720.0);
                    dialog_title(ui, "New table");
                    ui.horizontal(|ui| {
                        if kind == DbKind::Postgres {
                            ui.label(RichText::new("Schema").color(theme::secondary(ui)));
                            ui.add(egui::TextEdit::singleline(&mut ct.schema).desired_width(100.0));
                        }
                        ui.label(RichText::new("Name").color(theme::secondary(ui)));
                        ui.add(egui::TextEdit::singleline(&mut ct.name).desired_width(240.0));
                    });
                    ui.add_space(4.0);
                    let mut remove = None;
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            egui::Grid::new("new-table-cols")
                                .num_columns(6)
                                .spacing([8.0, 6.0])
                                .show(ui, |ui| {
                                    for h in ["Column", "Type", "Default", "NULL", "PK", ""] {
                                        ui.label(
                                            RichText::new(h)
                                                .size(11.5)
                                                .family(theme::semibold())
                                                .color(theme::secondary(ui)),
                                        );
                                    }
                                    ui.end_row();
                                    for (i, c) in ct.columns.iter_mut().enumerate() {
                                        ui.add_sized(
                                            [150.0, 20.0],
                                            egui::TextEdit::singleline(&mut c.name),
                                        );
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut c.data_type)
                                                    .desired_width(150.0),
                                            );
                                            egui::ComboBox::from_id_salt(("type", i))
                                                .selected_text("…")
                                                .width(30.0)
                                                .show_ui(ui, |ui| {
                                                    for t in type_suggestions(kind) {
                                                        if ui
                                                            .selectable_label(c.data_type == *t, *t)
                                                            .clicked()
                                                        {
                                                            c.data_type = t.to_string();
                                                        }
                                                    }
                                                });
                                        });
                                        ui.add_sized(
                                            [110.0, 20.0],
                                            egui::TextEdit::singleline(&mut c.default),
                                        );
                                        ui.checkbox(&mut c.nullable, "");
                                        ui.checkbox(&mut c.primary_key, "");
                                        if theme::icon_button(ui, Icon::Minus, "Remove column")
                                            .clicked()
                                        {
                                            remove = Some(i);
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                    if let Some(i) = remove {
                        ct.columns.remove(i);
                    }
                    ui.add_space(4.0);
                    if theme::toolbar_button(ui, Some(Icon::Plus), "Add Column", true).clicked() {
                        ct.columns.push(ColumnDef {
                            nullable: true,
                            data_type: type_suggestions(kind)[0].into(),
                            ..Default::default()
                        });
                    }
                    if buttons(ui, state, "Review SQL", read_only) {
                        let schema = Some(ct.schema.trim()).filter(|s| !s.is_empty());
                        let table = TableRef::new(schema, ct.name.trim());
                        match ddl::create_table_sql(kind, &table, &ct.columns) {
                            Ok(s) => {
                                next = Next::Open(Box::new(Dialog::Sql {
                                    title: format!("Create table {}", table.name),
                                    statements: vec![s],
                                    danger: false,
                                    after: After::Nothing,
                                }))
                            }
                            Err(e) => state.error = Some(e.to_string()),
                        }
                    }
                }
                Dialog::RenameTable { table, name } => {
                    dialog_title(ui, format!("Rename {}", table.name));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("New name").color(theme::secondary(ui)));
                        ui.add(egui::TextEdit::singleline(name).desired_width(300.0));
                    });
                    if buttons(ui, state, "Review SQL", read_only) {
                        match ddl::change_sql(kind, table, &Change::RenameTable(name.clone())) {
                            Ok(statements) => {
                                next = Next::Open(Box::new(Dialog::Sql {
                                    title: format!("Rename table {}", table.name),
                                    statements,
                                    danger: false,
                                    after: After::CloseTable(table.clone()),
                                }))
                            }
                            Err(e) => state.error = Some(e.to_string()),
                        }
                    }
                }
                Dialog::Export(ex) => {
                    dialog_title(ui, format!("Export {}", ex.name));
                    ui.label(match &ex.source {
                        ExportSource::Table {
                            where_clause: Some(w),
                            ..
                        } => {
                            format!("All rows where {w}.")
                        }
                        ExportSource::Table { .. } => "All rows of the table.".to_string(),
                        ExportSource::Rows { rows, .. } => {
                            format!("{} row(s) of the result.", rows.len())
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Format").color(theme::secondary(ui)));
                        let before = ex.format;
                        let opts: Vec<(Format, &str)> =
                            Format::ALL.iter().map(|f| (*f, f.label())).collect();
                        theme::segmented(ui, &mut ex.format, &opts);
                        if before != ex.format {
                            if let Some(stem) =
                                ex.path.strip_suffix(&format!(".{}", before.extension()))
                            {
                                ex.path = format!("{stem}.{}", ex.format.extension());
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("File").color(theme::secondary(ui)));
                        ui.add(egui::TextEdit::singleline(&mut ex.path).desired_width(460.0));
                    });
                    if buttons(ui, state, "Export", false) {
                        state.running = true;
                        state.error = None;
                        let (db, format) = (db.clone(), ex.format);
                        let path = tablerustin::ssh::expand_home(ex.path.trim());
                        let source = match &ex.source {
                            ExportSource::Table {
                                table,
                                where_clause,
                            } => ExportSource::Table {
                                table: table.clone(),
                                where_clause: where_clause.clone(),
                            },
                            ExportSource::Rows { columns, rows } => ExportSource::Rows {
                                columns: columns.clone(),
                                rows: rows.clone(),
                            },
                        };
                        let name = ex.name.clone();
                        worker.spawn(async move {
                            let result = async {
                                let (table, columns, rows) = match source {
                                    ExportSource::Table {
                                        table,
                                        where_clause,
                                    } => {
                                        let b = sql::Browse {
                                            where_clause,
                                            order_by: None,
                                            limit: 0,
                                            offset: 0,
                                        };
                                        let rs =
                                            db.run(&sql::select_sql(db.kind, &table, &b)).await?;
                                        (table, rs.columns, rs.rows)
                                    }
                                    ExportSource::Rows { columns, rows } => {
                                        (TableRef::new(None, &name), columns, rows)
                                    }
                                };
                                let text = export::render(format, db.kind, &table, &columns, &rows);
                                if let Some(dir) =
                                    path.parent().filter(|d| !d.as_os_str().is_empty())
                                {
                                    std::fs::create_dir_all(dir)?;
                                }
                                std::fs::write(&path, text)?;
                                Ok::<_, anyhow::Error>(format!(
                                    "Exported {} row(s) to {}.",
                                    rows.len(),
                                    path.display()
                                ))
                            }
                            .await
                            .map_err(err_text);
                            Event::DialogDone(result)
                        });
                    }
                }
                Dialog::Import(im) => {
                    dialog_title(ui, format!("Import CSV into {}", im.table.name));
                    ui.label(
                        "The first line must name the columns. Every row is inserted in one \
                         transaction: if one fails, none are kept.",
                    );
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("File").color(theme::secondary(ui)));
                        ui.add(
                            egui::TextEdit::singleline(&mut im.path)
                                .hint_text("/path/to/file.csv")
                                .desired_width(460.0),
                        );
                    });
                    ui.checkbox(&mut im.empty_is_null, "Treat empty fields as NULL");
                    if buttons(ui, state, "Import", read_only) {
                        state.running = true;
                        state.error = None;
                        let (db, table) = (db.clone(), im.table.clone());
                        let path = tablerustin::ssh::expand_home(im.path.trim());
                        let empty_is_null = im.empty_is_null;
                        worker.spawn(async move {
                            let result = async {
                                let text = std::fs::read_to_string(&path)?;
                                let data = export::parse_csv(&text, empty_is_null)?;
                                let cols: Vec<String> = db
                                    .columns(&table)
                                    .await?
                                    .into_iter()
                                    .map(|c| c.name)
                                    .collect();
                                let stmts =
                                    export::import_statements(db.kind, &table, &cols, &data)?;
                                let n = stmts.len();
                                db.run_transaction(stmts).await?;
                                Ok::<_, anyhow::Error>(format!(
                                    "Imported {n} row(s) into {}.",
                                    table.name
                                ))
                            }
                            .await
                            .map_err(err_text);
                            Event::DialogDone(result)
                        });
                    }
                }
            }
            if let Some(e) = &state.error {
                ui.add_space(8.0);
                theme::status_label(ui, e, false);
            }
            if state.cancelled {
                next = Next::Close;
            }
        });
        if modal.should_close() && !state.running {
            next = Next::Close;
        }
        state.cancelled = false;
        next
    }

    /// What follows when the work this dialog started has succeeded.
    pub fn after(&self) -> After {
        match self {
            Dialog::Sql { after, .. } => after.clone(),
            Dialog::Import(im) => After::RefreshTable(im.table.clone()),
            _ => After::Nothing,
        }
    }
}

/// Builds the SQL for `changes` and moves on to reviewing it.
fn review(
    kind: DbKind,
    table: &TableRef,
    title: &str,
    changes: Vec<Change>,
    state: &mut DialogState,
) -> Next {
    if changes.is_empty() {
        return Next::Close;
    }
    let mut statements = Vec::new();
    for c in &changes {
        match ddl::change_sql(kind, table, c) {
            Ok(s) => statements.extend(s),
            Err(e) => {
                state.error = Some(e.to_string());
                return Next::Stay;
            }
        }
    }
    Next::Open(Box::new(Dialog::Sql {
        title: format!("{title} on {}", table.name),
        statements,
        danger: false,
        after: After::RefreshTable(table.clone()),
    }))
}

/// The OK / Cancel row. Returns true when OK was clicked.
fn buttons(ui: &mut egui::Ui, state: &mut DialogState, ok: &str, blocked: bool) -> bool {
    buttons_with(ui, state, ok, blocked, false)
}

/// The macOS button row: Cancel, then the default action on the right
/// (red when it destroys something).
fn buttons_with(
    ui: &mut egui::Ui,
    state: &mut DialogState,
    ok: &str,
    blocked: bool,
    danger: bool,
) -> bool {
    let mut clicked = false;
    theme::dialog_buttons(ui, |ui| {
        let enabled = !state.running && !blocked;
        let resp = if danger {
            theme::destructive_button(ui, ok, enabled)
        } else {
            theme::primary_button(ui, ok, enabled)
        };
        if resp.clicked() {
            clicked = true;
        }
        if theme::button(ui, "Cancel", !state.running).clicked() {
            state.cancelled = true;
        }
        if state.running {
            ui.spinner();
        }
        if blocked {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                theme::capsule(ui, Icon::Lock, "Read-only connection");
            });
        }
    });
    clicked
}
