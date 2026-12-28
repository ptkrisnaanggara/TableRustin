//! Exporting rows to CSV, JSON or SQL, and reading CSV files to import.

use std::io::Write;
use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::config::DbKind;
use crate::db::{ColumnInfo, Database};
use crate::sql::{self, Cell, TableRef};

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

/// Writes rows in `format` as they come, without holding them in memory.
pub struct Writer<'a, W: Write> {
    out: W,
    format: Format,
    kind: DbKind,
    /// SQL output needs the table the rows go into.
    table: &'a TableRef,
    /// The columns that hold bytes, which SQL output writes in hex.
    binary: Vec<usize>,
    rows: usize,
}

impl<'a, W: Write> Writer<'a, W> {
    pub fn new(out: W, format: Format, kind: DbKind, table: &'a TableRef) -> Self {
        Self {
            out,
            format,
            kind,
            table,
            binary: Vec::new(),
            rows: 0,
        }
    }

    pub fn binary(mut self, columns: &[usize]) -> Self {
        self.binary = columns.to_vec();
        self
    }

    pub fn row(&mut self, columns: &[String], row: &[Cell]) -> Result<()> {
        if self.rows == 0 {
            self.start(columns)?;
        }
        match self.format {
            Format::Csv => sql::write_csv_row(&mut self.out, row.iter().map(|c| c.as_deref()))?,
            Format::Json => {
                let obj: serde_json::Map<_, _> = columns
                    .iter()
                    .zip(row)
                    .map(|(c, v)| {
                        let v = match v {
                            None => serde_json::Value::Null,
                            Some(s) => serde_json::Value::String(s.clone()),
                        };
                        (c.clone(), v)
                    })
                    .collect();
                let text = serde_json::to_string_pretty(&obj)?;
                self.out
                    .write_all(if self.rows == 0 { b"\n" } else { b",\n" })?;
                // Line breaks inside values are escaped, so every line here
                // is one of the object's own.
                let lines: Vec<String> = text.lines().map(|l| format!("  {l}")).collect();
                self.out.write_all(lines.join("\n").as_bytes())?;
            }
            Format::SqlInsert => {
                let values: Vec<String> = row
                    .iter()
                    .enumerate()
                    .map(|(i, v)| match self.binary.contains(&i) {
                        true => sql::binary_literal(self.kind, v.as_deref()),
                        false => sql::quote_literal(self.kind, v.as_deref()),
                    })
                    .collect();
                return self.insert(columns, &values);
            }
        }
        self.rows += 1;
        Ok(())
    }

    /// Writes one INSERT, of values that are SQL literals.
    fn insert(&mut self, columns: &[String], values: &[String]) -> Result<()> {
        let names: Vec<String> = columns
            .iter()
            .map(|c| sql::quote_ident(self.kind, c))
            .collect();
        writeln!(
            self.out,
            "INSERT INTO {} ({}) VALUES ({});",
            self.table.qualified(self.kind),
            names.join(", "),
            values.join(", ")
        )?;
        self.rows += 1;
        Ok(())
    }

    fn start(&mut self, columns: &[String]) -> Result<()> {
        match self.format {
            Format::Csv => {
                sql::write_csv_row(&mut self.out, columns.iter().map(|c| Some(c.as_str())))?
            }
            Format::Json => self.out.write_all(b"[")?,
            Format::SqlInsert => {}
        }
        Ok(())
    }

    /// Ends the file and returns the number of rows. `columns` heads a file
    /// that got no rows.
    pub fn finish(mut self, columns: &[String]) -> Result<usize> {
        if self.rows == 0 {
            self.start(columns)?;
        }
        if self.format == Format::Json {
            self.out
                .write_all(if self.rows == 0 { b"]\n" } else { b"\n]\n" })?;
        }
        self.out.flush()?;
        Ok(self.rows)
    }
}

/// Renders rows in `format`. SQL output needs the table the rows go into.
pub fn render(
    format: Format,
    kind: DbKind,
    table: &TableRef,
    columns: &[String],
    rows: &[Vec<Cell>],
    binary: &[usize],
) -> Result<String> {
    let mut out = Vec::new();
    let mut w = Writer::new(&mut out, format, kind, table).binary(binary);
    for row in rows {
        w.row(columns, row)?;
    }
    w.finish(columns)?;
    Ok(String::from_utf8(out)?)
}

/// Exports the rows of `query` to `path`, writing them as they arrive. The
/// file only appears once it is complete.
pub async fn export_query(
    db: &Database,
    query: &str,
    table: &TableRef,
    format: Format,
    path: &Path,
) -> Result<usize> {
    let name = path.file_name().context("choose a file to export to")?;
    let part = path.with_file_name(format!(".{}.part", name.to_string_lossy()));
    let result = async {
        let file = std::fs::File::create(&part)
            .with_context(|| format!("could not write {}", part.display()))?;
        let mut w = Writer::new(std::io::BufWriter::new(file), format, db.kind, table);
        // Snowflake's exact literals do not fit in a VALUES list.
        let mut columns = if format == Format::SqlInsert && db.kind != DbKind::Snowflake {
            let kept = crate::backup::dump::insertable_columns(db, table).await?;
            let keep = |c: &String| kept.as_ref().is_none_or(|k| k.contains(c));
            db.for_each_row_literal(query, |cols, row| {
                let (names, values): (Vec<String>, Vec<String>) = cols
                    .iter()
                    .cloned()
                    .zip(row.iter().cloned())
                    .filter(|(c, _)| keep(c))
                    .unzip();
                w.insert(&names, &values)
            })
            .await?
        } else {
            db.for_each_row(query, |cols, row| w.row(cols, row)).await?
        };
        if columns.is_empty() {
            // Some servers name the columns only along with a row.
            columns = db
                .columns(table)
                .await?
                .into_iter()
                .map(|c| c.name)
                .collect();
        }
        let n = w.finish(&columns)?;
        std::fs::rename(&part, path)
            .with_context(|| format!("could not write {}", path.display()))?;
        Ok(n)
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// A parsed CSV file: its header and rows.
#[derive(Debug, PartialEq)]
pub struct CsvData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

/// The character between fields: a tab in `.tsv` files, and in others whose
/// first line has tabs but no comma.
pub fn delimiter(path: &Path, text: &str) -> u8 {
    let tsv = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"));
    let first = text.lines().next().unwrap_or("");
    if tsv || (first.contains('\t') && !first.contains(',')) {
        b'\t'
    } else {
        b','
    }
}

/// Reads CSV text whose first line is a header. With `empty_is_null`,
/// empty fields become NULL, matching what `to_csv` writes for NULL.
pub fn parse_csv(text: &str, delimiter: u8, empty_is_null: bool) -> Result<CsvData> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .delimiter(delimiter)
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

/// The most rows and (roughly) bytes in one INSERT. SQL Server takes no
/// more than 1000 rows, Cloudflare D1 no more than 100 KB.
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 64 * 1024;

/// INSERT statements, of many rows each, for importing `data` into a table with `table_columns`.
/// Every CSV column must exist in the table (matched without regard to case).
pub fn import_statements(
    kind: DbKind,
    table: &TableRef,
    table_columns: &[ColumnInfo],
    data: &CsvData,
) -> Result<Vec<String>> {
    let mut mapped = Vec::new();
    for c in &data.columns {
        match table_columns
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(c))
        {
            Some(t) => mapped.push(t),
            None => bail!("the table has no column named \"{c}\""),
        }
    }
    let head = format!(
        "INSERT INTO {} ({}) VALUES",
        table.qualified(kind),
        mapped
            .iter()
            .map(|c| sql::quote_ident(kind, &c.name))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut out = Vec::new();
    let mut batch = String::new();
    let mut count = 0;
    for row in &data.rows {
        let values = row
            .iter()
            .zip(&mapped)
            .map(|(v, c)| {
                // An export shows bytes as 0x...
                if sql::is_binary_type(&c.data_type) {
                    sql::binary_literal(kind, v.as_deref())
                } else {
                    sql::quote_literal(kind, v.as_deref())
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if count == BATCH_ROWS || (count > 0 && batch.len() + values.len() > BATCH_BYTES) {
            out.push(format!("{batch};"));
            count = 0;
        }
        if count == 0 {
            batch = head.clone();
        }
        batch.push_str(if count == 0 { "\n(" } else { ",\n(" });
        batch.push_str(&values);
        batch.push(')');
        count += 1;
    }
    if count > 0 {
        out.push(format!("{batch};"));
    }
    Ok(out)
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
        let json = render(Format::Json, DbKind::Sqlite, &t, &cols, &rows, &[]).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v[0]["name"], "a, \"b\"");
        assert!(v[1]["name"].is_null());
        let sql = render(Format::SqlInsert, DbKind::Sqlite, &t, &cols, &rows, &[]).unwrap();
        assert_eq!(
            sql,
            "INSERT INTO \"t\" (\"id\", \"name\") VALUES ('1', 'a, \"b\"');\n\
             INSERT INTO \"t\" (\"id\", \"name\") VALUES ('2', NULL);\n"
        );
    }

    fn table_columns(names: &[&str]) -> Vec<ColumnInfo> {
        names
            .iter()
            .map(|n| ColumnInfo {
                name: n.to_string(),
                data_type: "TEXT".into(),
                nullable: true,
                default: None,
                primary_key: false,
            })
            .collect()
    }

    #[test]
    fn one_empty_field_is_still_a_row() {
        let cols = ["x".to_string()];
        let rows = vec![vec![Some("a".to_string())], vec![None]];
        let text = sql::to_csv(&cols, &rows);
        assert_eq!(text, "x\na\n\"\"\n");
        assert_eq!(parse_csv(&text, b',', true).unwrap().rows, rows);
    }

    #[tokio::test]
    async fn bytes_come_back_from_csv() {
        let mut cfg = crate::config::ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = ":memory:".into();
        let db = Database::connect(&cfg).await.unwrap();
        db.run("CREATE TABLE b (id INTEGER, d BLOB)").await.unwrap();
        db.run("INSERT INTO b VALUES (1, X'89504E'), (2, X'4142'), (3, NULL)")
            .await
            .unwrap();
        let t = TableRef::new(None, "b");
        let select = "SELECT id, hex(d), typeof(d) FROM b ORDER BY id";
        let before = db.run(select).await.unwrap().rows;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.csv");
        export_query(&db, "SELECT * FROM b", &t, Format::Csv, &path)
            .await
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let data = parse_csv(&text, b',', true).unwrap();
        let columns = db.columns(&t).await.unwrap();
        let stmts = import_statements(DbKind::Sqlite, &t, &columns, &data).unwrap();
        db.run("DELETE FROM b").await.unwrap();
        db.run_transaction(stmts).await.unwrap();
        assert_eq!(db.run(select).await.unwrap().rows, before);
    }

    #[test]
    fn csv_round_trip_and_import() {
        let (cols, rows) = sample();
        let t = TableRef::new(None, "t");
        let text = render(Format::Csv, DbKind::Sqlite, &t, &cols, &rows, &[]).unwrap();
        let data = parse_csv(&text, b',', true).unwrap();
        assert_eq!(data.columns, cols);
        assert_eq!(data.rows, rows);
        let kept = parse_csv(&text, b',', false).unwrap();
        assert_eq!(kept.rows[1][1].as_deref(), Some(""));

        let stmts =
            import_statements(DbKind::Sqlite, &t, &table_columns(&["ID", "Name"]), &data).unwrap();
        assert_eq!(
            stmts,
            ["INSERT INTO \"t\" (\"ID\", \"Name\") VALUES\n('1', 'a, \"b\"'),\n('2', NULL);"]
        );
        let err =
            import_statements(DbKind::Sqlite, &t, &table_columns(&["id"]), &data).unwrap_err();
        assert!(err.to_string().contains("name"));
        assert!(parse_csv("a,b\n1\n", b',', true).is_err());
    }

    #[test]
    fn json_layout_is_unchanged() {
        let (cols, rows) = sample();
        let t = TableRef::new(None, "t");
        let json = render(Format::Json, DbKind::Sqlite, &t, &cols, &rows, &[]).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(json, serde_json::to_string_pretty(&v).unwrap() + "\n");
        let empty = render(Format::Json, DbKind::Sqlite, &t, &cols, &[], &[]).unwrap();
        assert_eq!(empty, "[]\n");
        let empty = render(Format::Csv, DbKind::Sqlite, &t, &cols, &[], &[]).unwrap();
        assert_eq!(empty, "id,name\n");
    }

    #[test]
    fn tab_separated_files() {
        let text = "id\tname\n1\ta, b\n";
        assert_eq!(delimiter(Path::new("x.TSV"), "id\n1\n"), b'\t');
        assert_eq!(delimiter(Path::new("x.txt"), text), b'\t');
        assert_eq!(delimiter(Path::new("x.csv"), "id,na\tme\n"), b',');
        let data = parse_csv(text, delimiter(Path::new("x.tsv"), text), true).unwrap();
        assert_eq!(data.columns, ["id", "name"]);
        assert_eq!(data.rows[0][1].as_deref(), Some("a, b"));
    }

    /// Imports many rows, then exports them again in every format.
    #[tokio::test]
    async fn import_in_batches_then_stream_out() {
        let mut cfg = crate::config::ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = ":memory:".into();
        let db = Database::connect(&cfg).await.unwrap();
        db.run("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
            .await
            .unwrap();
        let t = TableRef::new(None, "t");
        let cols: Vec<String> = vec!["id".into(), "name".into()];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.csv");
        let n = export_query(&db, "SELECT * FROM t", &t, Format::Csv, &path)
            .await
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "id,name\n");

        let data = CsvData {
            columns: cols.clone(),
            rows: (0..1201)
                .map(|i| vec![Some(i.to_string()), Some(format!("it's {i}"))])
                .collect(),
        };
        let stmts =
            import_statements(DbKind::Sqlite, &t, &db.columns(&t).await.unwrap(), &data).unwrap();
        assert_eq!(stmts.len(), 3);
        assert_eq!(db.run_transaction(stmts).await.unwrap(), 1201);
        for f in Format::ALL {
            let n = export_query(&db, "SELECT * FROM t ORDER BY id", &t, f, &path)
                .await
                .unwrap();
            assert_eq!(n, 1201);
            let all = render(f, DbKind::Sqlite, &t, &cols, &data.rows, &[]).unwrap();
            let mut text = std::fs::read_to_string(&path).unwrap();
            if f == Format::SqlInsert {
                // Read from the table, numbers are numbers.
                assert!(text.contains("VALUES (7, 'it''s 7')"));
                for i in 0..1201 {
                    text = text.replace(&format!("VALUES ({i}, "), &format!("VALUES ('{i}', "));
                }
            }
            assert_eq!(text, all);
        }
        // A failed export leaves the old file, and no half-written one.
        let bad = export_query(&db, "SELECT * FROM nope", &t, Format::Csv, &path).await;
        assert!(bad.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        let wide = CsvData {
            columns: cols.clone(),
            rows: vec![vec![Some("1".into()), Some("x".repeat(BATCH_BYTES))]; 3],
        };
        let stmts =
            import_statements(DbKind::Sqlite, &t, &db.columns(&t).await.unwrap(), &wide).unwrap();
        assert_eq!(stmts.len(), 3);
    }
}
