//! DuckDB, embedded in the process.
//!
//! One connection sits behind a mutex and every call runs on a blocking
//! thread, so the UI never waits on it. Values are read as text: a query
//! is wrapped in `SELECT COLUMNS(*)::VARCHAR FROM (...)`, which gives
//! DuckDB's own text form for every type (lists, structs, intervals...),
//! the same way the server drivers use the text protocol. Statements that
//! cannot be wrapped (DML, DDL, PRAGMA) run as they are.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use duckdb::types::Value;

use crate::db::{error_text, ResultSet, StatementOutcome};
use crate::session::{Cancel, STOPPED};
use crate::sql::{quote_literal, Cell};

#[derive(Clone)]
pub struct Duck {
    conn: Arc<Mutex<duckdb::Connection>>,
    interrupt: Arc<duckdb::InterruptHandle>,
}

impl Duck {
    /// Opens (or creates) the database file; `:memory:` for a throwaway one.
    pub fn open(path: &str) -> Result<Self> {
        let path = path.trim();
        let conn = if path == ":memory:" {
            duckdb::Connection::open_in_memory()?
        } else {
            duckdb::Connection::open(path)?
        };
        Ok(Self {
            interrupt: conn.interrupt_handle(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Opens a database file without the right to change it.
    pub fn open_read_only(path: &str) -> Result<Self> {
        let config = duckdb::Config::default().access_mode(duckdb::AccessMode::ReadOnly)?;
        let conn = duckdb::Connection::open_with_flags(path.trim(), config)?;
        Ok(Self {
            interrupt: conn.interrupt_handle(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Runs `f` with the connection on a blocking thread.
    async fn with<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut duckdb::Connection) -> Result<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = conn.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut c)
        })
        .await
        .map_err(|e| anyhow!("DuckDB worker stopped: {e}"))?
    }

    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        let sql = sql.to_string();
        self.with(move |c| run_on(c, &sql)).await
    }

    /// Streams rows to `f` as they are read; values are text.
    pub async fn for_each_row<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[Cell]) -> Result<()> + Send,
    {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Msg>(256);
        let sql = sql.to_string();
        let conn = self.conn.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap_or_else(|e| e.into_inner());
            let result = stream_on(&c, &sql, |msg| tx.blocking_send(msg).is_ok());
            if let Err(e) = result {
                let _ = tx.blocking_send(Msg::Error(error_text(&e)));
            }
        });
        let mut columns = Vec::new();
        let mut failed = None;
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Columns(c) => columns = c,
                Msg::Row(r) => {
                    if let Err(e) = f(&columns, &r) {
                        failed = Some(e);
                        break;
                    }
                }
                Msg::Error(e) => failed = Some(anyhow!(e)),
            }
        }
        drop(rx);
        let _ = worker.await;
        match failed {
            Some(e) => Err(e),
            None => Ok(columns),
        }
    }

    /// Like [`Duck::for_each_row`], with each value as an SQL literal.
    /// DuckDB casts a string literal to whatever type the column has, so
    /// the text form inserts back exactly.
    pub async fn for_each_row_literal<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[String]) -> Result<()> + Send,
    {
        self.for_each_row(sql, |cols, cells| {
            let lits: Vec<String> = cells
                .iter()
                .map(|c| quote_literal(crate::config::DbKind::DuckDb, c.as_deref()))
                .collect();
            f(cols, &lits)
        })
        .await
    }

    pub async fn run_script(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        let result = self
            .with(move |c| {
                let mut out = Vec::new();
                for sql in statements {
                    let result = run_on(c, &sql).map_err(|e| error_text(&e));
                    let failed = result.is_err();
                    out.push(StatementOutcome { sql, result });
                    if failed {
                        break;
                    }
                }
                Ok(out)
            })
            .await;
        result.unwrap_or_else(|e| {
            vec![StatementOutcome {
                sql: String::new(),
                result: Err(error_text(&e)),
            }]
        })
    }

    /// Like [`Duck::run_script`], keeping at most `max` rows of each result
    /// and stopping when `cancel` says so.
    pub async fn run_limited(
        &self,
        statements: Vec<String>,
        max: usize,
        cancel: Arc<Cancel>,
    ) -> Vec<StatementOutcome> {
        // Set while the script holds the connection: only then may it be
        // interrupted, as another tab may be using it before and after.
        let active = Arc::new(AtomicBool::new(false));
        let (busy, stop) = (active.clone(), cancel.clone());
        let work = self.with(move |c| {
            busy.store(true, Ordering::SeqCst);
            let mut out = Vec::new();
            for sql in statements {
                let result = if stop.is_cancelled() {
                    Err(STOPPED.to_string())
                } else {
                    run_on_max(c, &sql, max).map_err(|e| match stop.is_cancelled() {
                        true => STOPPED.to_string(),
                        false => error_text(&e),
                    })
                };
                let failed = result.is_err();
                out.push(StatementOutcome { sql, result });
                if failed {
                    break;
                }
            }
            busy.store(false, Ordering::SeqCst);
            Ok(out)
        });
        tokio::pin!(work);
        let result = tokio::select! {
            r = &mut work => r,
            _ = cancel.cancelled() => loop {
                if active.load(Ordering::SeqCst) {
                    self.interrupt.interrupt();
                }
                // Again, in case it came just before the statement started.
                if let Ok(r) = tokio::time::timeout(Duration::from_millis(200), &mut work).await {
                    break r;
                }
            },
        };
        result.unwrap_or_else(|e| {
            vec![StatementOutcome {
                sql: String::new(),
                result: Err(error_text(&e)),
            }]
        })
    }

    pub async fn run_transaction(&self, statements: Vec<String>, must_match: bool) -> Result<u64> {
        self.with(move |c| {
            c.execute_batch("BEGIN TRANSACTION")?;
            let mut affected = 0;
            for sql in statements {
                match run_on(c, &sql).and_then(|r| crate::db::check_match(must_match, &sql, r)) {
                    Ok(r) => affected += r.rows_affected,
                    Err(e) => {
                        let _ = c.execute_batch("ROLLBACK");
                        bail!(
                            "{}\n\nWhile running: {}\n\nNothing was changed.",
                            error_text(&e),
                            crate::sql::excerpt(&sql)
                        );
                    }
                }
            }
            c.execute_batch("COMMIT")?;
            Ok(affected)
        })
        .await
    }

    /// Writes a copy of the whole database into a new file.
    pub async fn copy_to_file(&self, path: &std::path::Path) -> Result<()> {
        let target = path.to_string_lossy().into_owned();
        self.with(move |c| {
            let lit = quote_literal(crate::config::DbKind::DuckDb, Some(&target));
            let current: String = c.query_row("SELECT current_database()", [], |r| r.get(0))?;
            let current = crate::sql::quote_ident(crate::config::DbKind::DuckDb, &current);
            c.execute_batch(&format!("ATTACH {lit} AS tr_backup_target"))?;
            let copied =
                c.execute_batch(&format!("COPY FROM DATABASE {current} TO tr_backup_target"));
            let detached = c.execute_batch("DETACH tr_backup_target");
            copied?;
            detached?;
            Ok(())
        })
        .await
    }
}

enum Msg {
    Columns(Vec<String>),
    Row(Vec<Cell>),
    Error(String),
}

/// The query wrapped so that every column comes back as text, or None if
/// DuckDB does not accept it as a subquery (so it is not a plain query).
fn prepare_as_text<'c>(c: &'c duckdb::Connection, sql: &str) -> Option<duckdb::Statement<'c>> {
    // One statement, without its semicolon and the comments after it.
    let parts = crate::sql::split_statements(crate::config::DbKind::DuckDb, sql);
    let [body] = parts.as_slice() else {
        return None;
    };
    let head = crate::sql::strip_comments(body);
    let first = head
        .trim_start()
        .trim_start_matches('(')
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    // Only queries can be wrapped; trying anything else would make DuckDB
    // abort an open transaction on the failed prepare.
    if !matches!(
        first.as_str(),
        "SELECT" | "WITH" | "FROM" | "VALUES" | "TABLE" | "SHOW" | "DESCRIBE" | "SUMMARIZE"
    ) {
        return None;
    }
    // The newline ends a trailing `--` comment before the parenthesis.
    c.prepare(&format!("SELECT COLUMNS(*)::VARCHAR FROM (\n{body}\n)"))
        .ok()
}

fn value_text(v: Value) -> Cell {
    Some(match v {
        Value::Null => return None,
        Value::Boolean(b) => b.to_string(),
        Value::TinyInt(n) => n.to_string(),
        Value::SmallInt(n) => n.to_string(),
        Value::Int(n) => n.to_string(),
        Value::BigInt(n) => n.to_string(),
        Value::HugeInt(n) => n.to_string(),
        Value::UTinyInt(n) => n.to_string(),
        Value::USmallInt(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::UBigInt(n) => n.to_string(),
        Value::Float(n) => n.to_string(),
        Value::Double(n) => n.to_string(),
        Value::Text(s) => s,
        Value::Blob(b) => match String::from_utf8(b) {
            Ok(s) => s,
            Err(e) => format!("{:02X?}", e.as_bytes()),
        },
        other => format!("{other:?}"),
    })
}

fn stream_on(c: &duckdb::Connection, sql: &str, mut send: impl FnMut(Msg) -> bool) -> Result<()> {
    if let Some(mut stmt) = prepare_as_text(c, sql) {
        let mut rows = stmt.query([])?;
        let mut sent_columns = false;
        while let Some(row) = rows.next()? {
            if !sent_columns {
                let names = row.as_ref().column_names();
                if !send(Msg::Columns(names)) {
                    return Ok(());
                }
                sent_columns = true;
            }
            let n = row.as_ref().column_count();
            let cells: Vec<Cell> = (0..n)
                .map(|i| row.get::<_, Option<String>>(i).ok().flatten())
                .collect();
            if !send(Msg::Row(cells)) {
                return Ok(());
            }
        }
        if !sent_columns {
            send(Msg::Columns(stmt.column_names()));
        }
        return Ok(());
    }
    let rs = run_on(c, sql)?;
    if send(Msg::Columns(rs.columns)) {
        for r in rs.rows {
            if !send(Msg::Row(r)) {
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn run_on(c: &duckdb::Connection, sql: &str) -> Result<ResultSet> {
    run_on_max(c, sql, usize::MAX)
}

/// Runs a statement, reading at most `max` rows of a query's result.
fn run_on_max(c: &duckdb::Connection, sql: &str, max: usize) -> Result<ResultSet> {
    let started = Instant::now();
    let mut out = ResultSet::default();
    if let Some(mut stmt) = prepare_as_text(c, sql) {
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if out.rows.len() >= max {
                out.truncated = true;
                break;
            }
            let n = row.as_ref().column_count();
            out.rows.push(
                (0..n)
                    .map(|i| row.get::<_, Option<String>>(i).ok().flatten())
                    .collect(),
            );
        }
        drop(rows);
        out.columns = stmt.column_names();
        out.returned_rows = true;
        out.elapsed = started.elapsed();
        return Ok(out);
    }
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut data: Vec<Vec<Cell>> = Vec::new();
    while let Some(row) = rows.next()? {
        if data.len() >= max {
            // Read on, so that a statement that writes finishes.
            out.truncated = true;
            continue;
        }
        let n = row.as_ref().column_count();
        data.push(
            (0..n)
                .map(|i| row.get::<_, Value>(i).ok().and_then(value_text))
                .collect(),
        );
    }
    drop(rows);
    let columns = stmt.column_names();
    // DML without RETURNING answers with one "Count" column; DDL and
    // settings with "Success" or nothing at all.
    match columns.as_slice() {
        [c] if c == "Count" => {
            out.rows_affected = data
                .first()
                .and_then(|r| r.first().cloned().flatten())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
        [c] if c == "Success" => {}
        [] => {}
        _ => {
            out.columns = columns;
            out.rows = data;
            out.returned_rows = true;
        }
    }
    out.elapsed = started.elapsed();
    Ok(out)
}

/// Whether `bytes` start like a DuckDB database file.
pub fn is_duckdb_file(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[8..12] == b"DUCK"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_every_type_as_text() {
        let d = Duck::open(":memory:").unwrap();
        let r = d
            .run(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, tags VARCHAR[], d DATE, b BLOB, \
                 m STRUCT(a INTEGER), amount DECIMAL(10,2))",
            )
            .await
            .unwrap();
        assert!(!r.returned_rows);
        let r = d
            .run(
                "INSERT INTO t VALUES (1, ['a','b'], '2024-02-29', '\\xAA\\x00z'::BLOB, {'a': 5}, 12.5), \
                 (2, NULL, NULL, NULL, NULL, NULL)",
            )
            .await
            .unwrap();
        assert_eq!(r.rows_affected, 2);
        assert!(!r.returned_rows);
        let r = d.run("SELECT * FROM t ORDER BY id; -- done").await.unwrap();
        assert_eq!(r.columns, ["id", "tags", "d", "b", "m", "amount"]);
        assert_eq!(r.rows[0][0].as_deref(), Some("1"));
        assert_eq!(r.rows[0][1].as_deref(), Some("[a, b]"));
        assert_eq!(r.rows[0][2].as_deref(), Some("2024-02-29"));
        assert_eq!(r.rows[0][3].as_deref(), Some("\\xAA\\x00z"));
        assert_eq!(r.rows[0][4].as_deref(), Some("{'a': 5}"));
        assert_eq!(r.rows[0][5].as_deref(), Some("12.50"));
        assert_eq!(r.rows[1][1], None);

        // Text literals read back into every type.
        let mut lits = Vec::new();
        d.for_each_row_literal("SELECT * FROM t WHERE id = 1", |_, l| {
            lits.push(l.to_vec());
            Ok(())
        })
        .await
        .unwrap();
        d.run(&format!(
            "INSERT INTO t VALUES (3, {})",
            lits[0][1..].join(", ")
        ))
        .await
        .unwrap();
        let same = d
            .run("SELECT count(DISTINCT (tags, d, b, m, amount)) FROM t WHERE id IN (1, 3)")
            .await
            .unwrap();
        assert_eq!(same.cell(0, 0), Some("1"));

        let r = d.run("UPDATE t SET d = NULL WHERE id > 1").await.unwrap();
        assert_eq!(r.rows_affected, 2);
        let r = d.run("PRAGMA table_info('t')").await.unwrap();
        assert!(r.returned_rows && r.rows.len() == 6);
        let r = d
            .run("INSERT INTO t (id) VALUES (9) RETURNING id")
            .await
            .unwrap();
        assert_eq!(r.cell(0, 0), Some("9"));
        assert!(d.run("SELECT nope FROM t").await.is_err());
    }

    #[tokio::test]
    async fn transaction_rolls_back() {
        let d = Duck::open(":memory:").unwrap();
        d.run("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .await
            .unwrap();
        let err = d
            .run_transaction(
                vec![
                    "INSERT INTO t VALUES (1)".into(),
                    "INSERT INTO t VALUES (1)".into(),
                ],
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Nothing was changed"));
        let r = d.run("SELECT count(*) FROM t").await.unwrap();
        assert_eq!(r.cell(0, 0), Some("0"));
        assert_eq!(
            d.run_transaction(vec!["INSERT INTO t VALUES (1)".into()], false)
                .await
                .unwrap(),
            1
        );
    }
}
