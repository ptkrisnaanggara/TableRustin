//! Exporting rows to CSV, JSON or SQL, and reading CSV files to import.

use anyhow::{bail, Context, Result};

use crate::config::DbKind;
use crate::sql::{self, Cell, RowEdit, TableRef};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
    SqlInsert,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Csv, Format::Json, Format::SqlInsert];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Json => "JSON",
            Format::SqlInsert => "SQL INSERT statements",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
            Format::SqlInsert => "sql",
        }
    }
}

/// Renders rows in `format`. SQL output needs the table the rows go into.
pub fn render(
    format: Format,
    kind: DbKind,
    table: &TableRef,
    columns: &[String],
    rows: &[Vec<Cell>],
) -> String {
    match format {
        Format::Csv => sql::to_csv(columns, rows),
        Format::Json => {
            let list: Vec<serde_json::Value> = rows
                .iter()
                .map(|row| {
                    let obj = columns
                        .iter()
                        .zip(row)
                        .map(|(c, v)| {
                            let v = match v {
                                None => serde_json::Value::Null,
                                Some(s) => serde_json::Value::String(s.clone()),
                            };
                            (c.clone(), v)
                        })
                        .collect::<serde_json::Map<_, _>>();
                    serde_json::Value::Object(obj)
                })
                .collect();
            let mut s = serde_json::to_string_pretty(&list).unwrap_or_default();
            s.push('\n');
            s
        }
        Format::SqlInsert => {
            let mut out = String::new();
            for row in rows {
                out.push_str(&insert_for(kind, table, columns, row));
                out.push('\n');
            }
            out
        }
    }
}

fn insert_for(kind: DbKind, table: &TableRef, columns: &[String], row: &[Cell]) -> String {
    let values = columns.iter().cloned().zip(row.iter().cloned()).collect();
    sql::edit_sql(kind, table, &RowEdit::Insert { values })
}

/// A parsed CSV file: its header and rows.
#[derive(Debug, PartialEq)]
pub struct CsvData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

/// Reads CSV text whose first line is a header. With `empty_is_null`,
/// empty fields become NULL, matching what `to_csv` writes for NULL.
pub fn parse_csv(text: &str, empty_is_null: bool) -> Result<CsvData> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(false)
        .from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let columns: Vec<String> = reader
        .headers()
        .context("could not read the CSV header")?
        .iter()
        .map(|h| h.trim().to_string())
        .collect();
    if columns.is_empty() || columns.iter().all(|c| c.is_empty()) {
        bail!("the CSV file has no header row");
    }
    let mut rows = Vec::new();
    for (i, record) in reader.records().enumerate() {
        let record = record.with_context(|| format!("CSV line {}", i + 2))?;
        rows.push(
            record
                .iter()
                .map(|f| (!(empty_is_null && f.is_empty())).then(|| f.to_string()))
                .collect(),
        );
    }
    Ok(CsvData { columns, rows })
}

/// INSERT statements for importing `data` into a table with `table_columns`.
/// Every CSV column must exist in the table (matched without regard to case).
pub fn import_statements(
    kind: DbKind,
    table: &TableRef,
    table_columns: &[String],
    data: &CsvData,
) -> Result<Vec<String>> {
    let mut mapped = Vec::new();
    for c in &data.columns {
        match table_columns.iter().find(|t| t.eq_ignore_ascii_case(c)) {
            Some(t) => mapped.push(t.clone()),
            None => bail!("the table has no column named \"{c}\""),
        }
    }
    Ok(data
        .rows
        .iter()
        .map(|row| insert_for(kind, table, &mapped, row))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Vec<String>, Vec<Vec<Cell>>) {
        (
            vec!["id".into(), "name".into()],
            vec![
                vec![Some("1".into()), Some("a, \"b\"".into())],
                vec![Some("2".into()), None],
            ],
        )
    }

    #[test]
    fn json_and_sql() {
        let (cols, rows) = sample();
        let t = TableRef::new(None, "t");
        let json = render(Format::Json, DbKind::Sqlite, &t, &cols, &rows);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v[0]["name"], "a, \"b\"");
        assert!(v[1]["name"].is_null());
        let sql = render(Format::SqlInsert, DbKind::Sqlite, &t, &cols, &rows);
        assert_eq!(
            sql,
            "INSERT INTO \"t\" (\"id\", \"name\") VALUES ('1', 'a, \"b\"');\n\
             INSERT INTO \"t\" (\"id\", \"name\") VALUES ('2', NULL);\n"
        );
    }

    #[test]
    fn csv_round_trip_and_import() {
        let (cols, rows) = sample();
        let t = TableRef::new(None, "t");
        let text = render(Format::Csv, DbKind::Sqlite, &t, &cols, &rows);
        let data = parse_csv(&text, true).unwrap();
        assert_eq!(data.columns, cols);
        assert_eq!(data.rows, rows);
        let kept = parse_csv(&text, false).unwrap();
        assert_eq!(kept.rows[1][1].as_deref(), Some(""));

        let stmts =
            import_statements(DbKind::Sqlite, &t, &["ID".into(), "Name".into()], &data).unwrap();
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].starts_with("INSERT INTO \"t\" (\"ID\", \"Name\")"));
        let err = import_statements(DbKind::Sqlite, &t, &["id".into()], &data).unwrap_err();
        assert!(err.to_string().contains("name"));
        assert!(parse_csv("a,b\n1\n", true).is_err());
    }
}
