//! Database access for PostgreSQL, MySQL/MariaDB and SQLite (and the
//! engines that speak their protocols), DuckDB and LibSQL.
//!
//! Statements run through `sqlx::raw_sql`, which uses the text protocol on
//! PostgreSQL and MySQL. Every value then arrives as the server's own text
//! form, which is what the grid shows and what an edit writes back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

/// Returned by the SQL-only paths for Redis and MongoDB connections.
const NOT_SQL: &str = "This connection is not a SQL database.";
use either::Either;
use futures_util::TryStreamExt;
use sqlx::mysql::{
    MySqlConnectOptions, MySqlConnection, MySqlPool, MySqlPoolOptions, MySqlRow, MySqlSslMode,
};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions, PgRow, PgSslMode};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow};
use sqlx::{Column, Executor, Row, TypeInfo, ValueRef};

use crate::config::{ConnectionConfig, DbKind, Engine, SafeMode, SslMode};
use crate::sql::{quote_literal, Cell, TableRef};

/// The rows and columns a statement returned, or how many rows it changed.
#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub rows_affected: u64,
    /// True when the statement produced rows (even zero of them, if known).
    pub returned_rows: bool,
    /// There were more rows than are kept here.
    pub truncated: bool,
    /// The columns whose type holds bytes, where the driver tells.
    pub binary: Vec<usize>,
    pub elapsed: Duration,
}

impl ResultSet {
    pub fn cell(&self, row: usize, col: usize) -> Option<&str> {
        self.rows.get(row)?.get(col)?.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableInfo {
    pub schema: Option<String>,
    pub name: String,
    pub is_view: bool,
}

impl TableInfo {
    pub fn table_ref(&self) -> TableRef {
        TableRef {
            schema: self.schema.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    pub definition: String,
    /// Backs a primary key or unique constraint: dropped with the constraint,
    /// not on its own.
    pub constraint: bool,
}

/// The outcome of one statement from a script.
#[derive(Clone, Debug)]
pub struct StatementOutcome {
    pub sql: String,
    pub result: std::result::Result<ResultSet, String>,
}

pub(crate) enum Pool {
    Postgres(PgPool),
    MySql(MySqlPool),
    Sqlite(SqlitePool),
    DuckDb(crate::duck::Duck),
    LibSql(crate::libsql::LibSql),
    D1(crate::d1::D1),
    Snowflake(Box<crate::snowflake::Snowflake>),
    MsSql(crate::mssql::MsSql),
    ClickHouse(crate::clickhouse::ClickHouse),
}

/// An open connection pool to one database.
pub struct Database {
    pub kind: DbKind,
    pub engine: Engine,
    pub(crate) pool: Pool,
    /// Opened for a read-only connection: sessions refuse writes.
    read_only: bool,
    /// Whether the server is reached over TLS, when that was left open.
    pub(crate) encrypted: Option<bool>,
    /// Kept alive for as long as the pool uses it.
    tunnel: Option<crate::ssh::Tunnel>,
    /// Host and port the pool connects to (the local end of a tunnel).
    endpoint: (String, u16),
}

/// Streams the rows of one statement to `$f` without collecting them.
macro_rules! stream_rows {
    ($exec:expr, $sql:expr, $decode:path, $f:expr) => {
        async {
            let mut stream = sqlx::raw_sql(sqlx::AssertSqlSafe($sql)).fetch_many($exec);
            let mut columns: Option<Vec<String>> = None;
            while let Some(item) = stream.try_next().await? {
                if let Either::Right(row) = item {
                    let cols = columns.get_or_insert_with(|| {
                        row.columns().iter().map(|c| c.name().to_string()).collect()
                    });
                    let cells: Vec<_> = (0..row.len()).map(|i| $decode(&row, i)).collect();
                    ($f)(cols.as_slice(), cells.as_slice())?;
                }
            }
            Ok::<Vec<String>, anyhow::Error>(columns.unwrap_or_default())
        }
        .await
    };
}

/// Runs one raw statement through `$exec` and adds its results to `$out`,
/// decoding each value with `$decode`. Rows past `$max` are read (so that
/// the statement finishes) but not kept.
macro_rules! fetch_into {
    ($exec:expr, $sql:expr, $decode:path, $max:expr, $out:expr) => {{
        let out: &mut $crate::db::ResultSet = $out;
        let sql: &str = $sql;
        let mut stream = sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).fetch_many($exec);
        loop {
            match stream.try_next().await {
                Err(e) => break Err(anyhow::Error::from(e)),
                Ok(None) => break Ok(()),
                Ok(Some(either::Either::Left(done))) => out.rows_affected += done.rows_affected(),
                Ok(Some(either::Either::Right(row))) => {
                    use sqlx::{Column as _, Row as _};
                    if !out.returned_rows {
                        out.returned_rows = true;
                        out.columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                        out.binary = $crate::db::binary_columns(row.columns());
                    }
                    if out.rows.len() >= $max {
                        out.truncated = true;
                        continue;
                    }
                    out.rows
                        .push((0..row.len()).map(|i| $decode(&row, i)).collect());
                }
            }
        }
    }};
}
pub(crate) use fetch_into;

/// Fetches every result of one raw statement through `$exec`, decoding
/// each value with `$decode`.
macro_rules! fetch_raw {
    ($exec:expr, $sql:expr, $decode:path) => {
        async {
            let started = Instant::now();
            let mut out = ResultSet::default();
            fetch_into!($exec, $sql, $decode, usize::MAX, &mut out)?;
            out.elapsed = started.elapsed();
            Ok::<ResultSet, anyhow::Error>(out)
        }
        .await
    };
}

/// Runs statements one by one on a single connection, stopping at the
/// first error. Without `$keep` the connection is closed afterwards.
macro_rules! run_script_on {
    ($pool:expr, $stmts:expr, $decode:path, $keep:expr) => {{
        let mut out: Vec<StatementOutcome> = Vec::new();
        match $pool.acquire().await {
            Err(e) => out.push(StatementOutcome {
                sql: String::new(),
                result: Err(e.to_string()),
            }),
            Ok(mut conn) => {
                for sql in $stmts {
                    let result =
                        fetch_raw!(&mut *conn, sql.as_str(), $decode).map_err(|e| e.to_string());
                    let failed = result.is_err();
                    out.push(StatementOutcome { sql, result });
                    if failed {
                        break;
                    }
                }
                if !$keep {
                    drop(conn.detach());
                }
            }
        }
        out
    }};
}

/// Runs statements inside one transaction on one connection; rolls back
/// on any error. Uses explicit BEGIN/COMMIT so the same text-protocol path
/// as everything else runs the statements.
macro_rules! transaction_on {
    ($pool:expr, $stmts:expr, $decode:path, $must_match:expr) => {{
        let mut conn = $pool.acquire().await?;
        fetch_raw!(&mut *conn, "BEGIN", $decode)?;
        let mut affected = 0;
        for sql in $stmts {
            let result = fetch_raw!(&mut *conn, sql.as_str(), $decode);
            let result = result.and_then(|r| check_match($must_match, &sql, r));
            match result {
                Ok(r) => affected += r.rows_affected,
                Err(e) => {
                    if fetch_raw!(&mut *conn, "ROLLBACK", $decode).is_err() {
                        // Never hand a connection with an open transaction
                        // back to the pool.
                        drop(conn.detach());
                    }
                    bail!(
                        "{}\n\nWhile running: {}\n\nNothing was changed.",
                        error_text(&e),
                        crate::sql::excerpt(&sql)
                    );
                }
            }
        }
        if let Err(e) = fetch_raw!(&mut *conn, "COMMIT", $decode) {
            // SQLite keeps the transaction open when a deferred foreign key
            // makes the COMMIT fail.
            let _ = fetch_raw!(&mut *conn, "ROLLBACK", $decode);
            bail!("{}\n\nNothing was changed.", error_text(&e));
        }
        Ok(affected)
    }};
}

/// An error and its causes on one line, skipping causes whose text the
/// message already contains (sqlx repeats the database error as a cause).
pub fn error_text(e: &anyhow::Error) -> String {
    if let Some(text) = crate::mongo::error_text(e) {
        return text;
    }
    let mut out = e.to_string();
    for cause in e.chain().skip(1) {
        let c = cause.to_string();
        if !out.contains(&c) {
            out.push_str(": ");
            out.push_str(&c);
        }
    }
    out
}

/// The columns of a row whose type holds bytes.
pub(crate) fn binary_columns<C: Column>(columns: &[C]) -> Vec<usize> {
    columns
        .iter()
        .enumerate()
        .filter(|(_, c)| crate::sql::is_binary_type(c.type_info().name()))
        .map(|(i, _)| i)
        .collect()
}

/// With `must_match`, turns an UPDATE or DELETE that found no row into an
/// error. (A trigger may well store an inserted row elsewhere.)
pub(crate) fn check_match(must_match: bool, sql: &str, r: ResultSet) -> Result<ResultSet> {
    let edits = matches!(crate::sql::first_keyword(sql).as_str(), "UPDATE" | "DELETE");
    if must_match && edits && r.rows_affected == 0 {
        bail!(
            "No row matches this change. The row may have been changed or deleted in the \
             meantime, or it has a value that cannot be compared: reload the table and try again."
        );
    }
    Ok(r)
}

fn text_or_hex(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let mut s = String::with_capacity(2 + bytes.len() * 2);
            s.push_str("0x");
            for b in bytes {
                s.push_str(&format!("{b:02X}"));
            }
            s
        }
    }
}

fn hex_literal(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(3 + bytes.len() * 2);
    s.push_str("X'");
    for b in bytes {
        s.push_str(&format!("{b:02X}"));
    }
    s.push('\'');
    s
}

/// The value as an SQL literal that reads back exactly, for dumps.
/// PostgreSQL's text form round-trips for every type, bytea included.
fn literal_pg(row: &PgRow, i: usize) -> String {
    quote_literal(DbKind::Postgres, decode_pg(row, i).as_deref())
}

fn literal_mysql(row: &MySqlRow, i: usize) -> String {
    let Ok(raw) = row.try_get_raw(i) else {
        return "NULL".into();
    };
    if raw.is_null() {
        return "NULL".into();
    }
    let ty = raw.type_info().name().to_ascii_uppercase();
    let Ok(bytes) = row.try_get_unchecked::<Vec<u8>, _>(i) else {
        return "NULL".into();
    };
    let binary = ty.contains("BLOB") || ty.contains("BINARY") || ty == "BIT" || ty == "GEOMETRY";
    match std::str::from_utf8(&bytes) {
        Ok(text) if !binary => quote_literal(DbKind::MySql, Some(text)),
        _ if bytes.is_empty() => "''".into(),
        _ => hex_literal(&bytes),
    }
}

fn literal_sqlite(row: &SqliteRow, i: usize) -> String {
    let Ok(raw) = row.try_get_raw(i) else {
        return "NULL".into();
    };
    if raw.is_null() {
        return "NULL".into();
    }
    match raw.type_info().name().to_ascii_uppercase().as_str() {
        "INTEGER" => row
            .try_get_unchecked::<i64, _>(i)
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "NULL".into()),
        "REAL" => match row.try_get_unchecked::<f64, _>(i) {
            Ok(v) if v.is_finite() => format!("{v:?}"),
            Ok(v) if v.is_nan() => "NULL".into(),
            Ok(v) => (if v > 0.0 { "9e999" } else { "-9e999" }).into(),
            Err(_) => "NULL".into(),
        },
        "BLOB" => row
            .try_get_unchecked::<Vec<u8>, _>(i)
            .map(|b| hex_literal(&b))
            .unwrap_or_else(|_| "NULL".into()),
        _ => quote_literal(
            DbKind::Sqlite,
            row.try_get_unchecked::<String, _>(i).ok().as_deref(),
        ),
    }
}

pub(crate) fn decode_pg(row: &PgRow, i: usize) -> Cell {
    let raw = row.try_get_raw(i).ok()?;
    if raw.is_null() {
        return None;
    }
    // Text protocol: the bytes are the server's text form for every type.
    // Asking for String keeps it as is; Vec<u8> would decode bytea's hex.
    row.try_get_unchecked::<String, _>(i)
        .or_else(|_| {
            row.try_get_unchecked::<Vec<u8>, _>(i)
                .map(|b| text_or_hex(&b))
        })
        .ok()
        .or(Some(String::from("<unreadable>")))
}

pub(crate) fn decode_mysql(row: &MySqlRow, i: usize) -> Cell {
    let raw = row.try_get_raw(i).ok()?;
    if raw.is_null() {
        return None;
    }
    row.try_get_unchecked::<Vec<u8>, _>(i)
        .map(|b| text_or_hex(&b))
        .ok()
        .or(Some(String::from("<unreadable>")))
}

pub(crate) fn decode_sqlite(row: &SqliteRow, i: usize) -> Cell {
    let raw = row.try_get_raw(i).ok()?;
    if raw.is_null() {
        return None;
    }
    // SQLite values carry their storage class at run time.
    let class = raw.type_info().name().to_ascii_uppercase();
    let value = match class.as_str() {
        "INTEGER" => row.try_get_unchecked::<i64, _>(i).map(|v| v.to_string()),
        "REAL" => row.try_get_unchecked::<f64, _>(i).map(|v| v.to_string()),
        "BLOB" => row
            .try_get_unchecked::<Vec<u8>, _>(i)
            .map(|b| text_or_hex(&b)),
        _ => row.try_get_unchecked::<String, _>(i),
    };
    value.ok().or(Some(String::from("<unreadable>")))
}

/// "PostgreSQL 16.4", "CockroachDB v25.2.2", "11.4.2-MariaDB"...
fn version_label(engine: Engine, v: &str) -> String {
    // The word after `name` in `v`, e.g. the version after "CockroachDB CCL".
    let after = |name: &str| {
        let rest = &v[v.find(name)? + name.len()..];
        rest.split_whitespace()
            .find(|w| w.starts_with(|c: char| c.is_ascii_digit() || c == 'v'))
            .map(|w| w.trim_end_matches([',', ')']).to_string())
    };
    match engine {
        Engine::Redis | Engine::MongoDb => v.to_string(),
        Engine::Postgres => format!("PostgreSQL {v}"),
        Engine::CockroachDb => format!("CockroachDB {}", after("CockroachDB").unwrap_or_default()),
        Engine::Redshift => format!("Redshift {}", after("Redshift").unwrap_or_default()),
        Engine::Greenplum => match after("Greenplum Database") {
            Some(n) => format!("Greenplum {n}"),
            None => format!("Greenplum ({})", after("PostgreSQL").unwrap_or_default()),
        },
        Engine::Sqlite => format!("SQLite {v}"),
        Engine::LibSql => format!("LibSQL · SQLite {v}"),
        Engine::CloudflareD1 => format!("Cloudflare D1 · SQLite {v}"),
        Engine::DuckDb => format!("DuckDB {v}"),
        Engine::SqlServer => {
            let release = match v.split('.').next() {
                Some("17") => "2025 ",
                Some("16") => "2022 ",
                Some("15") => "2019 ",
                Some("14") => "2017 ",
                _ => "",
            };
            format!("SQL Server {release}({v})")
        }
        Engine::ClickHouse => format!("ClickHouse {v}"),
        Engine::Snowflake => format!("Snowflake {v}"),
        Engine::MySql | Engine::MariaDb | Engine::SingleStore => v.to_string(),
    }
}

async fn prepare_postgres(
    conn: &mut PgConnection,
    engine: Engine,
    read_only: bool,
) -> sqlx::Result<()> {
    if engine == Engine::CockroachDb {
        // Keep DDL inside transactions, so a failed commit or restore
        // changes nothing (older versions lack the setting and always
        // behave this way).
        let _ = conn.execute("SET autocommit_before_ddl = false").await;
    }
    if read_only {
        let set = conn.execute("SET default_transaction_read_only = on").await;
        // Redshift has no such setting; the SQL editor's check remains.
        if engine != Engine::Redshift {
            set?;
        }
    }
    Ok(())
}

async fn prepare_mysql(
    conn: &mut MySqlConnection,
    engine: Engine,
    read_only: bool,
) -> sqlx::Result<()> {
    if read_only {
        let set = conn.execute("SET SESSION TRANSACTION READ ONLY").await;
        // SingleStore has no such setting; the SQL editor's check remains.
        if engine != Engine::SingleStore {
            set?;
        }
    }
    Ok(())
}

/// Connects to PostgreSQL. Also returns whether the connection is
/// encrypted, when the settings leave that to the server.
async fn connect_postgres(
    cfg: &ConnectionConfig,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<(PgPool, Option<bool>)> {
    let engine = cfg.engine();
    let read_only = cfg.safe_mode == SafeMode::ReadOnly;
    let mut opts = PgConnectOptions::new()
        .host(host)
        .port(port)
        .username(&cfg.user)
        .application_name("TableRustin");
    if !cfg.password.is_empty() {
        opts = opts.password(&cfg.password);
    }
    if !cfg.database.is_empty() {
        opts = opts.database(&cfg.database);
    }
    if !cfg.ssl_ca.trim().is_empty() {
        opts = opts.ssl_root_cert(crate::ssh::expand_home(cfg.ssl_ca.trim()));
    }
    let pool = |opts: PgConnectOptions| {
        PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(timeout)
            .after_connect(move |conn, _| Box::pin(prepare_postgres(conn, engine, read_only)))
            .connect_with(opts)
    };
    let mode = match cfg.ssl_mode {
        // PGSSLMODE, which the options start from, decides when it is set.
        SslMode::Prefer if std::env::var_os("PGSSLMODE").is_some() => {
            return Ok((pool(opts).await?, None))
        }
        SslMode::Prefer => {
            // Ask for TLS first, to know which of the two it became.
            return match pool(opts.clone().ssl_mode(PgSslMode::Require)).await {
                Ok(p) => Ok((p, Some(true))),
                Err(sqlx::Error::Tls(_)) => {
                    let p = pool(opts.ssl_mode(PgSslMode::Prefer)).await?;
                    Ok((p, Some(false)))
                }
                Err(e) => Err(e.into()),
            };
        }
        SslMode::Disable => PgSslMode::Disable,
        SslMode::Require => PgSslMode::Require,
        SslMode::VerifyCa => PgSslMode::VerifyCa,
        SslMode::VerifyFull => PgSslMode::VerifyFull,
    };
    let pool = pool(opts.ssl_mode(mode)).await.map_err(tls_error)?;
    Ok((pool, Some(mode_encrypts(cfg.ssl_mode))))
}

/// Like [`connect_postgres`], for MySQL and MariaDB.
async fn connect_mysql(
    cfg: &ConnectionConfig,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<(MySqlPool, Option<bool>)> {
    let engine = cfg.engine();
    let read_only = cfg.safe_mode == SafeMode::ReadOnly;
    let mut opts = MySqlConnectOptions::new()
        .host(host)
        .port(port)
        .username(&cfg.user);
    if !cfg.password.is_empty() {
        opts = opts.password(&cfg.password);
    }
    if !cfg.database.is_empty() {
        opts = opts.database(&cfg.database);
    }
    if !cfg.ssl_ca.trim().is_empty() {
        opts = opts.ssl_ca(crate::ssh::expand_home(cfg.ssl_ca.trim()));
    }
    let pool = |opts: MySqlConnectOptions| {
        MySqlPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(timeout)
            .after_connect(move |conn, _| Box::pin(prepare_mysql(conn, engine, read_only)))
            .connect_with(opts)
    };
    let mode = match cfg.ssl_mode {
        SslMode::Prefer => {
            return match pool(opts.clone().ssl_mode(MySqlSslMode::Required)).await {
                Ok(p) => Ok((p, Some(true))),
                Err(sqlx::Error::Tls(_)) => {
                    let p = pool(opts.ssl_mode(MySqlSslMode::Preferred)).await?;
                    Ok((p, Some(false)))
                }
                Err(e) => Err(e.into()),
            };
        }
        SslMode::Disable => MySqlSslMode::Disabled,
        SslMode::Require => MySqlSslMode::Required,
        SslMode::VerifyCa => MySqlSslMode::VerifyCa,
        SslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
    };
    let pool = pool(opts.ssl_mode(mode)).await.map_err(tls_error)?;
    Ok((pool, Some(mode_encrypts(cfg.ssl_mode))))
}

fn mode_encrypts(mode: SslMode) -> bool {
    mode != SslMode::Disable
}

fn tls_error(e: sqlx::Error) -> anyhow::Error {
    let tls = matches!(e, sqlx::Error::Tls(_));
    let e = anyhow::Error::from(e);
    if tls {
        e.context("The connection could not be encrypted as the SSL mode asks")
    } else {
        e
    }
}

impl Database {
    pub async fn connect(cfg: &ConnectionConfig) -> Result<Arc<Self>> {
        cfg.validate().map_err(|e| anyhow!(e))?;
        if !cfg.kind.is_sql() {
            bail!(NOT_SQL);
        }
        let timeout = Duration::from_secs(10);
        let engine = cfg.engine();
        let tunnel = if cfg.ssh.enabled && engine.is_server() {
            let known_hosts = crate::config::ConnectionStore::known_hosts_path();
            Some(crate::ssh::open(&cfg.ssh, cfg.host.trim(), cfg.port, &known_hosts).await?)
        } else {
            None
        };
        // Through a tunnel, the database is reached on a local port.
        let (host, port) = match &tunnel {
            Some(t) => ("127.0.0.1".to_string(), t.local_port),
            None => (cfg.host.trim().to_string(), cfg.port),
        };
        let read_only = cfg.safe_mode == SafeMode::ReadOnly;
        let mut encrypted = None;
        let pool = match cfg.kind {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            _ if engine == Engine::LibSql => {
                Pool::LibSql(crate::libsql::LibSql::new(&cfg.host, &cfg.password)?)
            }
            DbKind::Snowflake => Pool::Snowflake(Box::new(
                crate::snowflake::Snowflake::connect(&crate::snowflake::Login {
                    account: &cfg.host,
                    user: &cfg.user,
                    password: &cfg.password,
                    key_file: &cfg.key_file,
                    warehouse: &cfg.warehouse,
                    role: &cfg.role,
                    database: &cfg.database,
                })
                .await?,
            )),
            _ if engine == Engine::CloudflareD1 => {
                Pool::D1(crate::d1::D1::connect(&cfg.host, &cfg.password, &cfg.database).await?)
            }
            DbKind::DuckDb => {
                let path = cfg.database.clone();
                Pool::DuckDb(
                    tokio::task::spawn_blocking(move || {
                        if read_only && path.trim() != ":memory:" {
                            crate::duck::Duck::open_read_only(&path)
                        } else {
                            crate::duck::Duck::open(&path)
                        }
                    })
                    .await??,
                )
            }
            DbKind::MsSql => Pool::MsSql(
                crate::mssql::MsSql::connect(&crate::mssql::Login {
                    host: &host,
                    port,
                    user: &cfg.user,
                    password: &cfg.password,
                    database: &cfg.database,
                    trust_cert: cfg.trust_server_cert,
                })
                .await?,
            ),
            DbKind::ClickHouse => {
                let mut ch = crate::clickhouse::ClickHouse::new(
                    &host,
                    port,
                    cfg.https,
                    &cfg.user,
                    &cfg.password,
                    &cfg.database,
                )?;
                // Nothing is opened until the first query: check now.
                if read_only {
                    ch.make_read_only().await;
                }
                ch.run("SELECT 1").await?;
                Pool::ClickHouse(ch)
            }
            DbKind::Postgres => {
                let (pool, tls) = connect_postgres(cfg, &host, port, timeout).await?;
                encrypted = tls;
                Pool::Postgres(pool)
            }
            DbKind::MySql => {
                let (pool, tls) = connect_mysql(cfg, &host, port, timeout).await?;
                encrypted = tls;
                Pool::MySql(pool)
            }
            DbKind::Sqlite => {
                let opts = if cfg.database.trim() == ":memory:" {
                    SqliteConnectOptions::new().in_memory(true)
                } else {
                    SqliteConnectOptions::new()
                        .filename(cfg.database.trim())
                        .create_if_missing(!read_only)
                };
                let opts = if read_only {
                    opts.pragma("query_only", "ON")
                } else {
                    opts
                };
                // One connection: an in-memory database lives in its connection,
                // and SQLite allows a single writer anyway.
                Pool::Sqlite(
                    SqlitePoolOptions::new()
                        .max_connections(1)
                        .acquire_timeout(timeout)
                        .connect_with(opts)
                        .await?,
                )
            }
        };
        Ok(Arc::new(Self {
            kind: cfg.kind,
            engine,
            pool,
            read_only,
            encrypted,
            tunnel,
            endpoint: (host, port),
        }))
    }

    /// Whether the traffic to the server crosses a network unencrypted.
    pub fn is_exposed(&self) -> bool {
        let host = self.endpoint.0.trim_matches(['[', ']']);
        let local = host == "localhost"
            || host.starts_with('/')
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        self.encrypted == Some(false) && !local
    }

    /// Settings every PostgreSQL session of this connection needs.
    pub(crate) async fn prepare_postgres(&self, conn: &mut PgConnection) -> sqlx::Result<()> {
        prepare_postgres(conn, self.engine, self.read_only).await
    }

    /// Settings every MySQL session of this connection needs.
    pub(crate) async fn prepare_mysql(&self, conn: &mut MySqlConnection) -> sqlx::Result<()> {
        prepare_mysql(conn, self.engine, self.read_only).await
    }

    /// Runs one statement (or a script the driver accepts as one).
    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        match &self.pool {
            Pool::Postgres(p) => fetch_raw!(p, sql, decode_pg),
            Pool::MySql(p) => fetch_raw!(p, sql, decode_mysql),
            Pool::Sqlite(p) => fetch_raw!(p, sql, decode_sqlite),
            Pool::DuckDb(d) => d.run(sql).await,
            Pool::LibSql(l) => l.run(sql).await,
            Pool::D1(d) => d.run(sql).await,
            Pool::Snowflake(sf) => sf.run(sql).await,
            Pool::MsSql(m) => m.run(sql).await,
            Pool::ClickHouse(c) => c.run(sql).await,
        }
    }

    /// Calls `f` with the column names and values of every row `sql`
    /// returns, one row at a time. Returns the column names.
    pub async fn for_each_row<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[Cell]) -> Result<()> + Send,
    {
        match &self.pool {
            Pool::Postgres(p) => stream_rows!(p, sql, decode_pg, &mut f),
            Pool::MySql(p) => stream_rows!(p, sql, decode_mysql, &mut f),
            Pool::Sqlite(p) => stream_rows!(p, sql, decode_sqlite, &mut f),
            Pool::DuckDb(d) => d.for_each_row(sql, f).await,
            Pool::LibSql(l) => l.for_each_row(sql, f).await,
            Pool::D1(d) => d.for_each_row(sql, f).await,
            Pool::Snowflake(sf) => sf.for_each_row(sql, f).await,
            Pool::MsSql(m) => m.for_each_row(sql, f).await,
            Pool::ClickHouse(c) => c.for_each_row(sql, f).await,
        }
    }

    /// Like [`Database::for_each_row`], but each value comes as an SQL
    /// literal that inserts back exactly (blobs as `X'..'`, numbers
    /// unquoted on SQLite). Used by backups.
    pub async fn for_each_row_literal<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[String]) -> Result<()> + Send,
    {
        match &self.pool {
            Pool::Postgres(p) => stream_rows!(p, sql, literal_pg, &mut f),
            Pool::MySql(p) => stream_rows!(p, sql, literal_mysql, &mut f),
            Pool::Sqlite(p) => stream_rows!(p, sql, literal_sqlite, &mut f),
            Pool::DuckDb(d) => d.for_each_row_literal(sql, f).await,
            Pool::LibSql(l) => l.for_each_row_literal(sql, f).await,
            Pool::D1(d) => d.for_each_row_literal(sql, f).await,
            Pool::Snowflake(sf) => sf.for_each_row_literal(sql, f).await,
            Pool::MsSql(m) => m.for_each_row_literal(sql, f).await,
            Pool::ClickHouse(c) => c.for_each_row_literal(sql, f).await,
        }
    }

    /// The host and port the database is reached on; for a tunnelled
    /// connection, the tunnel's local end. Used by pg_dump and friends.
    pub fn endpoint(&self) -> (String, u16) {
        self.endpoint.clone()
    }

    /// Runs statements in order on one connection and reports each.
    pub async fn run_script(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        match &self.pool {
            Pool::Postgres(p) => run_script_on!(p, statements, decode_pg, true),
            // What a script SETs, such as FOREIGN_KEY_CHECKS, ends with it.
            Pool::MySql(p) => run_script_on!(p, statements, decode_mysql, false),
            Pool::Sqlite(p) => run_script_on!(p, statements, decode_sqlite, true),
            Pool::DuckDb(d) => d.run_script(statements).await,
            Pool::LibSql(l) => l.run_script(statements).await,
            Pool::D1(d) => d.run_script(statements).await,
            Pool::Snowflake(sf) => sf.run_script(statements).await,
            Pool::MsSql(m) => m.run_script(statements).await,
            Pool::ClickHouse(c) => c.run_script(statements).await,
        }
    }

    /// Runs statements atomically and returns the rows affected in total.
    pub async fn run_transaction(&self, statements: Vec<String>) -> Result<u64> {
        self.transaction(statements, false).await
    }

    /// Like [`Database::run_transaction`], for a script that puts whole
    /// tables back: SQLite does not enforce foreign keys meanwhile, as the
    /// script may drop or fill a table before the one it refers to.
    pub async fn run_restore(&self, statements: Vec<String>) -> Result<u64> {
        if !matches!(self.pool, Pool::Sqlite(_)) {
            return self.run_transaction(statements).await;
        }
        // The setting cannot be changed inside a transaction.
        let before = self.run("PRAGMA foreign_keys").await?;
        self.run("PRAGMA foreign_keys = OFF").await?;
        let result = self.run_transaction(statements).await;
        if before.cell(0, 0) == Some("1") {
            self.run("PRAGMA foreign_keys = ON").await?;
        }
        result
    }

    /// Like [`Database::run_transaction`], for changes made in the grid:
    /// each must find its row, or nothing is changed. LibSQL, D1, Snowflake
    /// and ClickHouse only say afterwards how many rows were changed.
    pub async fn run_edits(&self, statements: Vec<String>) -> Result<u64> {
        self.transaction(statements, true).await
    }

    async fn transaction(&self, statements: Vec<String>, must_match: bool) -> Result<u64> {
        match &self.pool {
            Pool::Postgres(p) => transaction_on!(p, statements, decode_pg, must_match),
            Pool::MySql(p) => transaction_on!(p, statements, decode_mysql, must_match),
            Pool::Sqlite(p) => transaction_on!(p, statements, decode_sqlite, must_match),
            Pool::DuckDb(d) => d.run_transaction(statements, must_match).await,
            Pool::LibSql(l) => l.run_transaction(statements).await,
            Pool::D1(d) => d.run_transaction(statements).await,
            Pool::Snowflake(sf) => sf.run_transaction(statements).await,
            Pool::MsSql(m) => m.run_transaction(statements, must_match).await,
            Pool::ClickHouse(c) => c.run_transaction(statements).await,
        }
    }

    pub async fn server_version(&self) -> Result<String> {
        let sql = match (self.engine, self.kind) {
            (_, DbKind::Redis | DbKind::MongoDb) => bail!(NOT_SQL),
            (Engine::Postgres, _) => "SHOW server_version",
            (_, DbKind::Postgres) => "SELECT version()",
            (_, DbKind::MySql) => "SELECT VERSION()",
            (_, DbKind::Sqlite) => "SELECT sqlite_version()",
            (_, DbKind::DuckDb) => "SELECT version()",
            (_, DbKind::MsSql) => "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(64))",
            (_, DbKind::ClickHouse) => "SELECT version()",
            (_, DbKind::Snowflake) => "SELECT CURRENT_VERSION()",
        };
        let rs = self.run(sql).await?;
        let v = rs.cell(0, 0).unwrap_or("?").to_string();
        Ok(version_label(self.engine, &v))
    }

    pub async fn tables(&self) -> Result<Vec<TableInfo>> {
        let sql = match self.kind {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            DbKind::Postgres if self.engine == Engine::CockroachDb => {
                "SELECT table_schema, table_name, table_type FROM information_schema.tables \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema', 'crdb_internal', 'pg_extension') \
                 AND table_type NOT LIKE 'SYSTEM%' \
                 ORDER BY table_schema = 'public' DESC, table_schema, table_name"
            }
            DbKind::Postgres => {
                "SELECT table_schema, table_name, table_type FROM information_schema.tables \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
                 AND table_schema NOT LIKE 'pg_toast%' AND table_schema NOT LIKE 'pg_temp%' \
                 ORDER BY table_schema = 'public' DESC, table_schema, table_name"
            }
            DbKind::DuckDb => {
                "SELECT schema_name, table_name, 'TABLE' AS t FROM duckdb_tables() \
                 WHERE database_name = current_database() AND NOT internal AND NOT temporary \
                 UNION ALL SELECT schema_name, view_name, 'VIEW' FROM duckdb_views() \
                 WHERE database_name = current_database() AND NOT internal AND NOT temporary \
                 ORDER BY schema_name = 'main' DESC, schema_name, table_name"
            }
            DbKind::MySql => {
                "SELECT NULL, table_name, table_type FROM information_schema.tables \
                 WHERE table_schema = DATABASE() ORDER BY table_name"
            }
            // D1 keeps its own bookkeeping in _cf_ tables, which it will
            // not let anyone read.
            DbKind::Sqlite if self.engine == Engine::CloudflareD1 => {
                "SELECT NULL, name, type FROM sqlite_master \
                 WHERE type IN ('table', 'view') AND substr(name, 1, 7) <> 'sqlite_' \
                 AND substr(name, 1, 4) <> '_cf_' ORDER BY name"
            }
            DbKind::Sqlite => {
                "SELECT NULL, name, type FROM sqlite_master \
                 WHERE type IN ('table', 'view') AND substr(name, 1, 7) <> 'sqlite_' ORDER BY name"
            }
            DbKind::MsSql => {
                // Without the objects SQL Server ships (spt_values and co.).
                "SELECT s.name, o.name, IIF(o.type = 'V', 'VIEW', 'TABLE') FROM sys.objects o \
                 JOIN sys.schemas s ON s.schema_id = o.schema_id \
                 WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 \
                 ORDER BY IIF(s.name = 'dbo', 0, 1), s.name, o.name"
            }
            DbKind::ClickHouse => {
                "SELECT NULL, name, if(engine LIKE '%View', 'VIEW', 'TABLE') FROM system.tables \
                 WHERE database = currentDatabase() AND NOT is_temporary ORDER BY name"
            }
            DbKind::Snowflake => {
                "SELECT table_schema, table_name, table_type FROM information_schema.tables \
                 WHERE table_schema <> 'INFORMATION_SCHEMA' \
                 ORDER BY table_schema = 'PUBLIC' DESC, table_schema, table_name"
            }
        };
        let rs = self.run(sql).await?;
        Ok(rs
            .rows
            .iter()
            .map(|r| TableInfo {
                schema: r[0].clone(),
                name: r[1].clone().unwrap_or_default(),
                is_view: r[2]
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_uppercase().contains("VIEW")),
            })
            .collect())
    }

    pub async fn columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>> {
        let k = self.kind;
        let name = quote_literal(k, Some(&table.name));
        let sql = match k {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            DbKind::Postgres if self.engine == Engine::Redshift => {
                // Redshift has no usable pg_index; keys are informational.
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("public")));
                format!(
                    "SELECT column_name, data_type, is_nullable = 'YES', column_default, false \
                     FROM information_schema.columns WHERE table_schema = {schema} AND table_name = {name} \
                     ORDER BY ordinal_position"
                )
            }
            DbKind::Postgres => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("public")));
                format!(
                    "SELECT a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                     pg_get_expr(d.adbin, d.adrelid), \
                     COALESCE(a.attnum = ANY(i.indkey), false) \
                     FROM pg_attribute a \
                     JOIN pg_class c ON c.oid = a.attrelid \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                     LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
                     WHERE n.nspname = {schema} AND c.relname = {name} \
                     AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
                )
            }
            DbKind::DuckDb => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("main")));
                format!(
                    "SELECT c.column_name, c.data_type, c.is_nullable, c.column_default, \
                     list_contains(COALESCE((SELECT flatten(list(k.constraint_column_names)) \
                     FROM duckdb_constraints() k WHERE k.database_name = c.database_name \
                     AND k.schema_name = c.schema_name AND k.table_name = c.table_name \
                     AND k.constraint_type = 'PRIMARY KEY'), []), c.column_name) \
                     FROM duckdb_columns() c WHERE c.database_name = current_database() \
                     AND c.schema_name = {schema} AND c.table_name = {name} ORDER BY c.column_index"
                )
            }
            DbKind::MySql => format!(
                "SELECT column_name, column_type, is_nullable = 'YES', column_default, column_key = 'PRI' \
                 FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = {name} \
                 ORDER BY ordinal_position"
            ),
            DbKind::Sqlite => format!(
                "SELECT name, type, \"notnull\" = 0, dflt_value, pk > 0 FROM pragma_table_info({name}) ORDER BY cid"
            ),
            DbKind::MsSql => format!(
                "SELECT c.name, {}, \
                 c.is_nullable, OBJECT_DEFINITION(c.default_object_id), \
                 CAST(CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns ic JOIN sys.indexes i \
                   ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                   WHERE i.is_primary_key = 1 AND ic.object_id = c.object_id AND ic.column_id = c.column_id) \
                   THEN 1 ELSE 0 END AS bit) \
                 FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.user_type_id \
                 WHERE c.object_id = OBJECT_ID({}) ORDER BY c.column_id",
                crate::mssql::TYPE_SQL,
                quote_literal(k, Some(&table.qualified(k)))
            ),
            DbKind::ClickHouse => format!(
                "SELECT name, type, startsWith(type, 'Nullable('), nullIf(default_expression, ''), \
                 is_in_primary_key FROM system.columns \
                 WHERE database = currentDatabase() AND table = {name} ORDER BY position"
            ),
            DbKind::Snowflake => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("PUBLIC")));
                format!(
                    "SELECT column_name, CASE \
                     WHEN data_type = 'NUMBER' THEN 'NUMBER(' || numeric_precision || ',' || numeric_scale || ')' \
                     WHEN data_type = 'TEXT' AND character_maximum_length < 16777216 \
                       THEN 'VARCHAR(' || character_maximum_length || ')' \
                     WHEN data_type = 'TEXT' THEN 'VARCHAR' \
                     WHEN data_type LIKE 'TIMESTAMP%' OR data_type = 'TIME' \
                       THEN data_type || '(' || datetime_precision || ')' \
                     ELSE data_type END, \
                     is_nullable = 'YES', column_default, FALSE \
                     FROM information_schema.columns \
                     WHERE table_schema = {schema} AND table_name = {name} ORDER BY ordinal_position"
                )
            }
        };
        let rs = self.run(&sql).await?;
        let truthy = |c: &Cell| matches!(c.as_deref(), Some("t" | "1" | "true"));
        let mut cols = rs
            .rows
            .iter()
            .map(|r| ColumnInfo {
                name: r[0].clone().unwrap_or_default(),
                data_type: r[1].clone().unwrap_or_default(),
                nullable: truthy(&r[2]),
                default: r[3].clone(),
                primary_key: truthy(&r[4]),
            })
            .collect::<Vec<_>>();
        if k == DbKind::Snowflake {
            // INFORMATION_SCHEMA does not say which columns form the key;
            // SHOW PRIMARY KEYS does. Keys are not enforced, but the grid
            // uses them to find the row to change.
            let keys = self
                .run(&format!(
                    "SHOW PRIMARY KEYS IN TABLE {}",
                    table.qualified(k)
                ))
                .await?;
            if let Some(at) = keys.columns.iter().position(|c| c == "column_name") {
                for r in &keys.rows {
                    if let Some(name) = r.get(at).cloned().flatten() {
                        for c in cols.iter_mut().filter(|c| c.name == name) {
                            c.primary_key = true;
                        }
                    }
                }
            }
        }
        Ok(cols)
    }

    pub async fn indexes(&self, table: &TableRef) -> Result<Vec<IndexInfo>> {
        let k = self.kind;
        let name = quote_literal(k, Some(&table.name));
        let sql = match k {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            // No indexes: the clustering key, if any, is the nearest thing.
            DbKind::Snowflake => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("PUBLIC")));
                format!(
                    "SELECT 'clustering key', clustering_key, FALSE FROM information_schema.tables \
                     WHERE table_schema = {schema} AND table_name = {name} AND clustering_key IS NOT NULL"
                )
            }
            DbKind::Postgres if self.engine == Engine::Redshift => return Ok(Vec::new()),
            DbKind::Postgres => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("public")));
                format!(
                    "SELECT i.indexname, i.indexdef, EXISTS (SELECT 1 FROM pg_constraint c \
                     WHERE c.conindid = format('%I.%I', i.schemaname, i.indexname)::regclass) \
                     FROM pg_indexes i \
                     WHERE i.schemaname = {schema} AND i.tablename = {name} ORDER BY i.indexname"
                )
            }
            DbKind::DuckDb => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("main")));
                format!(
                    "SELECT index_name, sql, false FROM duckdb_indexes() \
                     WHERE database_name = current_database() AND schema_name = {schema} AND table_name = {name} \
                     UNION ALL SELECT COALESCE(constraint_name, lower(constraint_type)), constraint_text, true \
                     FROM duckdb_constraints() WHERE database_name = current_database() \
                     AND schema_name = {schema} AND table_name = {name} \
                     AND constraint_type IN ('PRIMARY KEY', 'UNIQUE') ORDER BY 1"
                )
            }
            DbKind::MySql => format!(
                "SELECT index_name, CONCAT(IF(MIN(non_unique) = 0, 'UNIQUE ', ''), index_type, ' (', \
                 GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR ', '), ')'), index_name = 'PRIMARY' \
                 FROM information_schema.statistics WHERE table_schema = DATABASE() AND table_name = {name} \
                 GROUP BY index_name, index_type ORDER BY index_name"
            ),
            DbKind::Sqlite => format!(
                "SELECT il.name, COALESCE(m.sql, CASE il.origin WHEN 'pk' THEN 'PRIMARY KEY' \
                 WHEN 'u' THEN 'UNIQUE constraint' ELSE 'automatic' END), il.origin <> 'c' \
                 FROM pragma_index_list({name}) il \
                 LEFT JOIN sqlite_master m ON m.type = 'index' AND m.name = il.name ORDER BY il.name"
            ),
            DbKind::MsSql => format!(
                "SELECT i.name, \
                 CASE WHEN i.is_primary_key = 1 THEN 'PRIMARY KEY ' WHEN i.is_unique = 1 THEN 'UNIQUE ' ELSE '' END \
                 + LOWER(i.type_desc) COLLATE DATABASE_DEFAULT + ' (' \
                 + STRING_AGG(CAST(c.name AS nvarchar(max)) + IIF(ic.is_descending_key = 1, ' DESC', ''), ', ') \
                   WITHIN GROUP (ORDER BY ic.key_ordinal) + ')', \
                 CAST(IIF(i.is_primary_key = 1 OR i.is_unique_constraint = 1, 1, 0) AS bit) \
                 FROM sys.indexes i \
                 JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                   AND ic.is_included_column = 0 \
                 JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                 WHERE i.object_id = OBJECT_ID({}) AND i.type > 0 \
                 GROUP BY i.name, i.is_primary_key, i.is_unique, i.is_unique_constraint, i.type_desc \
                 ORDER BY i.name",
                quote_literal(k, Some(&table.qualified(k)))
            ),
            // Data-skipping indexes, and the sorting key, which plays the
            // primary key's part.
            DbKind::ClickHouse => format!(
                "SELECT name, concat(type_full, ' (', expr, ')'), 0 FROM system.data_skipping_indices \
                 WHERE database = currentDatabase() AND table = {name} \
                 UNION ALL SELECT 'sorting key', concat('ORDER BY (', sorting_key, ')'), 1 FROM system.tables \
                 WHERE database = currentDatabase() AND name = {name} AND sorting_key <> '' \
                 ORDER BY 3 DESC, 1"
            ),
        };
        let rs = self.run(&sql).await?;
        Ok(rs
            .rows
            .iter()
            .map(|r| IndexInfo {
                name: r[0].clone().unwrap_or_default(),
                definition: r[1].clone().unwrap_or_default(),
                constraint: matches!(r[2].as_deref(), Some("t" | "1" | "true")),
            })
            .collect())
    }

    /// The statement that creates the table, where the server can say.
    pub async fn ddl(&self, table: &TableRef, columns: &[ColumnInfo]) -> Result<String> {
        let k = self.kind;
        match k {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            DbKind::Snowflake => {
                let word = if self
                    .tables()
                    .await?
                    .iter()
                    .any(|t| t.is_view && t.name == table.name && t.schema == table.schema)
                {
                    "VIEW"
                } else {
                    "TABLE"
                };
                let rs = self
                    .run(&format!(
                        "SELECT GET_DDL({}, {})",
                        quote_literal(k, Some(word)),
                        quote_literal(k, Some(&table.qualified(k)))
                    ))
                    .await?;
                Ok(rs.cell(0, 0).unwrap_or_default().trim().to_string())
            }
            DbKind::DuckDb => {
                let schema = quote_literal(k, Some(table.schema.as_deref().unwrap_or("main")));
                let name = quote_literal(k, Some(&table.name));
                let sql = format!(
                    "SELECT sql FROM duckdb_tables() WHERE database_name = current_database() \
                     AND schema_name = {schema} AND table_name = {name} \
                     UNION ALL SELECT sql FROM duckdb_views() WHERE database_name = current_database() \
                     AND schema_name = {schema} AND view_name = {name}"
                );
                let rs = self.run(&sql).await?;
                Ok(rs.cell(0, 0).unwrap_or_default().to_string())
            }
            DbKind::Sqlite => {
                let sql = format!(
                    "SELECT sql FROM sqlite_master WHERE name = {}",
                    quote_literal(k, Some(&table.name))
                );
                let rs = self.run(&sql).await?;
                Ok(rs.cell(0, 0).map(|s| format!("{s};")).unwrap_or_default())
            }
            DbKind::MySql => {
                let rs = self
                    .run(&format!("SHOW CREATE TABLE {}", table.qualified(k)))
                    .await?;
                Ok(rs.cell(0, 1).map(|s| format!("{s};")).unwrap_or_default())
            }
            DbKind::ClickHouse => {
                let rs = self
                    .run(&format!("SHOW CREATE TABLE {}", table.qualified(k)))
                    .await?;
                Ok(rs.cell(0, 0).map(|s| format!("{s};")).unwrap_or_default())
            }
            DbKind::MsSql => crate::backup::dump::mssql_create_table(self, table).await,
            DbKind::Postgres => {
                // PostgreSQL has no SHOW CREATE TABLE; rebuild the column list.
                let extras = crate::backup::pg::table_extras(self, table).await?;
                if let Some(of) = &extras.partition_of {
                    return Ok(format!(
                        "CREATE TABLE {} PARTITION OF {of}{};",
                        table.qualified(k),
                        extras.partition_by
                    ));
                }
                let mut lines: Vec<String> = columns
                    .iter()
                    .map(|c| {
                        let mut l =
                            format!("  {} {}", crate::sql::quote_ident(k, &c.name), c.data_type);
                        match (extras.columns.get(&c.name), &c.default) {
                            (Some(computed), _) => l.push_str(&format!(" {}", computed.clause)),
                            (None, Some(d)) => l.push_str(&format!(" DEFAULT {d}")),
                            (None, None) => {}
                        }
                        if !c.nullable {
                            l.push_str(" NOT NULL");
                        }
                        l
                    })
                    .collect();
                let pk: Vec<String> = columns
                    .iter()
                    .filter(|c| c.primary_key)
                    .map(|c| crate::sql::quote_ident(k, &c.name))
                    .collect();
                if !pk.is_empty() {
                    lines.push(format!("  PRIMARY KEY ({})", pk.join(", ")));
                }
                Ok(format!(
                    "CREATE TABLE {} (\n{}\n){};",
                    table.qualified(k),
                    lines.join(",\n"),
                    extras.partition_by
                ))
            }
        }
    }

    /// Every column of every table, for autocomplete: (schema, table, column).
    pub async fn all_columns(&self) -> Result<Vec<(Option<String>, String, String)>> {
        let sql = match self.kind {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            DbKind::Snowflake => {
                "SELECT table_schema, table_name, column_name FROM information_schema.columns \
                 WHERE table_schema <> 'INFORMATION_SCHEMA' \
                 ORDER BY table_schema, table_name, ordinal_position"
            }
            DbKind::Postgres => {
                "SELECT table_schema, table_name, column_name FROM information_schema.columns \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
                 ORDER BY table_schema, table_name, ordinal_position"
            }
            DbKind::DuckDb => {
                "SELECT schema_name, table_name, column_name FROM duckdb_columns() \
                 WHERE database_name = current_database() AND NOT internal \
                 ORDER BY schema_name, table_name, column_index"
            }
            DbKind::MySql => {
                "SELECT NULL, table_name, column_name FROM information_schema.columns \
                 WHERE table_schema = DATABASE() ORDER BY table_name, ordinal_position"
            }
            DbKind::Sqlite => {
                "SELECT NULL, m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p \
                 WHERE m.type IN ('table', 'view') AND substr(m.name, 1, 7) <> 'sqlite_' \
                 ORDER BY m.name, p.cid"
            }
            DbKind::MsSql => {
                "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS \
                 ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION"
            }
            DbKind::ClickHouse => {
                "SELECT NULL, table, name FROM system.columns WHERE database = currentDatabase() \
                 ORDER BY table, position"
            }
        };
        let rs = self.run(sql).await?;
        Ok(rs
            .rows
            .into_iter()
            .map(|mut r| {
                let col = r[2].take().unwrap_or_default();
                let table = r[1].take().unwrap_or_default();
                (r[0].take(), table, col)
            })
            .collect())
    }

    /// The databases on the server, and the current one. Empty for SQLite.
    pub async fn databases(&self) -> Result<(Vec<String>, String)> {
        let (list, current) = match self.kind {
            DbKind::Redis | DbKind::MongoDb => bail!(NOT_SQL),
            DbKind::Snowflake => {
                let rs = self.run("SHOW TERSE DATABASES").await?;
                let at = rs.columns.iter().position(|c| c == "name").unwrap_or(1);
                let mut names: Vec<String> =
                    rs.rows.iter().filter_map(|r| r.get(at).cloned().flatten()).collect();
                names.sort();
                let current = self
                    .run("SELECT CURRENT_DATABASE()")
                    .await?
                    .cell(0, 0)
                    .unwrap_or("")
                    .to_string();
                return Ok((names, current));
            }
            DbKind::Sqlite if self.engine == Engine::CloudflareD1 => {
                let Pool::D1(d1) = &self.pool else {
                    return Ok((Vec::new(), String::new()));
                };
                // A token limited to one database may not list the others.
                let mut names: Vec<String> = match d1.list().await {
                    Ok(list) => list.into_iter().map(|d| d.name).collect(),
                    Err(_) => vec![d1.name.clone()],
                };
                names.sort();
                return Ok((names, d1.name.clone()));
            }
            DbKind::Sqlite | DbKind::DuckDb => return Ok((Vec::new(), String::new())),
            DbKind::Postgres if self.engine == Engine::CockroachDb => (
                "SELECT datname FROM pg_database WHERE datname <> 'system' ORDER BY datname",
                "SELECT current_database()",
            ),
            DbKind::Postgres => (
                "SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY datname",
                "SELECT current_database()",
            ),
            DbKind::MySql => ("SHOW DATABASES", "SELECT DATABASE()"),
            DbKind::MsSql => (
                "SELECT name FROM sys.databases WHERE HAS_DBACCESS(name) = 1 AND state = 0 ORDER BY name",
                "SELECT DB_NAME()",
            ),
            DbKind::ClickHouse => (
                "SELECT name FROM system.databases \
                 WHERE name NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') ORDER BY name",
                "SELECT currentDatabase()",
            ),
        };
        let names = self
            .run(list)
            .await?
            .rows
            .into_iter()
            .filter_map(|mut r| r.first_mut()?.take())
            .collect();
        let current = self
            .run(current)
            .await?
            .cell(0, 0)
            .unwrap_or("")
            .to_string();
        Ok((names, current))
    }

    /// Wraps an open DuckDB database.
    pub fn from_duck(duck: crate::duck::Duck) -> Self {
        Self {
            kind: DbKind::DuckDb,
            engine: Engine::DuckDb,
            pool: Pool::DuckDb(duck),
            read_only: false,
            encrypted: None,
            tunnel: None,
            endpoint: (String::new(), 0),
        }
    }

    /// The DuckDB connection, for DuckDB-only operations.
    pub fn duck(&self) -> Option<&crate::duck::Duck> {
        match &self.pool {
            Pool::DuckDb(d) => Some(d),
            _ => None,
        }
    }

    /// Whether the SSH tunnel, if any, has dropped.
    pub fn tunnel_closed(&self) -> bool {
        self.tunnel.as_ref().is_some_and(|t| t.is_closed())
    }

    pub async fn close(&self) {
        match &self.pool {
            Pool::Postgres(p) => p.close().await,
            Pool::MySql(p) => p.close().await,
            Pool::Sqlite(p) => p.close().await,
            Pool::MsSql(m) => m.close().await,
            Pool::DuckDb(_)
            | Pool::LibSql(_)
            | Pool::D1(_)
            | Pool::Snowflake(_)
            | Pool::ClickHouse(_) => {}
        }
    }
}

/// Opens a connection once and closes it: used by the "Test" button.
pub async fn test_connection(cfg: &ConnectionConfig) -> Result<String> {
    let db = Database::connect(cfg).await?;
    let v = db.server_version().await;
    db.close().await;
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::{edit_sql, RowEdit};

    fn sqlite_cfg(path: &str) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(DbKind::Sqlite);
        c.database = path.into();
        c
    }

    /// Creates, changes, empties and drops a table on `db` with the SQL
    /// from `ddl`, checking the catalog queries along the way.
    async fn structure_round_trip(db: &Database, schema: Option<&str>) {
        use crate::ddl::{change_sql, create_table_sql, drop_sql, truncate_sql, Change, ColumnDef};
        let k = db.kind;
        let t = TableRef::new(schema, "tr_ddl");
        let _ = db
            .run(&drop_sql(k, &t, false).replace("DROP TABLE", "DROP TABLE IF EXISTS"))
            .await;
        let _ = db
            .run(
                &drop_sql(k, &TableRef::new(schema, "tr_ddl2"), false)
                    .replace("DROP TABLE", "DROP TABLE IF EXISTS"),
            )
            .await;
        let id = ColumnDef {
            name: "id".into(),
            data_type: "integer".into(),
            primary_key: true,
            ..Default::default()
        };
        let name = ColumnDef {
            name: "name".into(),
            data_type: "varchar(50)".into(),
            nullable: true,
            default: "'x'".into(),
            ..Default::default()
        };
        db.run(&create_table_sql(k, &t, &[id, name.clone()]).unwrap())
            .await
            .unwrap();
        let mut stmts = Vec::new();
        let age = ColumnDef {
            name: "age".into(),
            data_type: "integer".into(),
            nullable: true,
            ..Default::default()
        };
        for c in [
            Change::AddColumn(age.clone()),
            Change::RenameColumn {
                from: "name".into(),
                to: "full_name".into(),
            },
        ] {
            stmts.extend(change_sql(k, &t, &c).unwrap());
        }
        if k != DbKind::Sqlite {
            let mut bigger = age.clone();
            // CockroachDB cannot rewrite a column's type inside a
            // transaction (its integer is already 64-bit).
            if db.engine != Engine::CockroachDb {
                bigger.data_type = "bigint".into();
            }
            bigger.nullable = false;
            bigger.default = "0".into();
            stmts.extend(
                change_sql(
                    k,
                    &t,
                    &Change::AlterColumn {
                        old: age,
                        new: bigger,
                    },
                )
                .unwrap(),
            );
        }
        // After the type change: DuckDB cannot change an indexed column.
        stmts.extend(
            change_sql(
                k,
                &t,
                &Change::AddIndex {
                    name: String::new(),
                    columns: vec!["age".into()],
                    unique: false,
                },
            )
            .unwrap(),
        );
        db.run_transaction(stmts).await.unwrap();
        db.run("INSERT INTO tr_ddl (id, age) VALUES (1, 5)")
            .await
            .unwrap();
        let cols = db.columns(&t).await.unwrap();
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "full_name", "age"]);
        if k != DbKind::Sqlite {
            assert!(!cols[2].nullable, "{:?}", cols[2]);
            let ty = cols[2].data_type.to_lowercase();
            assert!(ty.starts_with("bigint") || ty == "int64", "{:?}", cols[2]);
        }
        let idx = db.indexes(&t).await.unwrap();
        assert!(idx.iter().any(|i| i.name == "tr_ddl_age_idx"), "{idx:?}");
        assert!(idx
            .iter()
            .any(|i| i.name == "tr_ddl_age_idx" && !i.constraint));
        if k != DbKind::Sqlite {
            // The primary key's index belongs to its constraint.
            assert!(idx.iter().any(|i| i.constraint), "{idx:?}");
        }
        let all = db.all_columns().await.unwrap();
        assert!(all
            .iter()
            .any(|(_, tb, c)| tb == "tr_ddl" && c == "full_name"));
        // One commit each: DuckDB still sees a dropped index until commit.
        for c in [
            Change::DropIndex("tr_ddl_age_idx".into()),
            Change::DropColumn("age".into()),
            Change::RenameTable("tr_ddl2".into()),
        ] {
            db.run_transaction(change_sql(k, &t, &c).unwrap())
                .await
                .unwrap();
        }
        let t2 = TableRef::new(schema, "tr_ddl2");
        db.run(&truncate_sql(k, &t2)).await.unwrap();
        let rs = db
            .run(&format!("SELECT COUNT(*) FROM {}", t2.qualified(k)))
            .await
            .unwrap();
        assert_eq!(rs.cell(0, 0), Some("0"));
        assert_eq!(db.columns(&t2).await.unwrap().len(), 2);
        db.run(&drop_sql(k, &t2, false)).await.unwrap();
        let (dbs, current) = db.databases().await.unwrap();
        if !matches!(k, DbKind::Sqlite | DbKind::DuckDb) {
            assert!(dbs.contains(&current), "{dbs:?} {current}");
        }
    }

    #[tokio::test]
    async fn structure_changes() {
        let db = Database::connect(&sqlite_cfg(":memory:")).await.unwrap();
        structure_round_trip(&db, None).await;
        if let Some(cfg) = server_from_env("TABLERUSTIN_TEST_PG", DbKind::Postgres) {
            let db = Database::connect(&cfg).await.unwrap();
            structure_round_trip(&db, Some("public")).await;
        }
        if let Some(cfg) = server_from_env("TABLERUSTIN_TEST_MYSQL", DbKind::MySql) {
            let db = Database::connect(&cfg).await.unwrap();
            structure_round_trip(&db, None).await;
        }
        let duck = ConnectionConfig {
            database: ":memory:".into(),
            ..ConnectionConfig::for_engine(Engine::DuckDb)
        };
        let db = Database::connect(&duck).await.unwrap();
        structure_round_trip(&db, Some("main")).await;
        if let Some(cfg) = cockroach_from_env() {
            let db = Database::connect(&cfg).await.unwrap();
            structure_round_trip(&db, Some("public")).await;
        }
        if let Some(cfg) = libsql_from_env() {
            let db = Database::connect(&cfg).await.unwrap();
            structure_round_trip(&db, None).await;
        }
        if let Some(cfg) = mssql_from_env() {
            let db = Database::connect(&cfg).await.unwrap();
            structure_round_trip(&db, Some("dbo")).await;
        }
        if let Some(cfg) = clickhouse_from_env() {
            let db = Database::connect(&cfg).await.unwrap();
            structure_round_trip(&db, None).await;
        }
    }

    /// `TABLERUSTIN_TEST_MSSQL` = `host:port:user:password:database`; the
    /// server's certificate is trusted as is.
    fn mssql_from_env() -> Option<ConnectionConfig> {
        let mut cfg = server_from_env("TABLERUSTIN_TEST_MSSQL", DbKind::MsSql)?;
        cfg.trust_server_cert = true;
        Some(cfg)
    }

    /// `TABLERUSTIN_TEST_CLICKHOUSE` = `host:port:user:password:database`,
    /// the HTTP port.
    fn clickhouse_from_env() -> Option<ConnectionConfig> {
        server_from_env("TABLERUSTIN_TEST_CLICKHOUSE", DbKind::ClickHouse)
    }

    /// Inserts a row through the grid's SQL, reads it, and writes every
    /// value back unchanged; returns the row as read.
    async fn grid_round_trip(db: &Database, t: &TableRef, values: Vec<(&str, &str)>) -> ResultSet {
        let k = db.kind;
        db.run_transaction(vec![edit_sql(
            k,
            t,
            &RowEdit::Insert {
                values: values
                    .iter()
                    .map(|(c, v)| (c.to_string(), Some(v.to_string())))
                    .collect(),
            },
        )])
        .await
        .unwrap();
        let rs = db
            .run(&format!("SELECT * FROM {}", t.qualified(k)))
            .await
            .unwrap();
        let key = vec![("id".to_string(), rs.rows[0][0].clone())];
        let changes = rs
            .columns
            .iter()
            .cloned()
            .zip(rs.rows[0].iter().cloned())
            .skip(1)
            .collect();
        db.run_transaction(vec![edit_sql(k, t, &RowEdit::Update { key, changes })])
            .await
            .unwrap();
        let again = db
            .run(&format!("SELECT * FROM {}", t.qualified(k)))
            .await
            .unwrap();
        assert_eq!(again.rows, rs.rows, "values changed when written back");
        rs
    }

    #[tokio::test]
    async fn mssql_end_to_end() {
        let Some(cfg) = mssql_from_env() else {
            return;
        };
        let db = Database::connect(&cfg).await.unwrap();
        let v = db.server_version().await.unwrap();
        assert!(v.starts_with("SQL Server"), "{v}");
        db.run("DROP TABLE IF EXISTS tr_test").await.unwrap();
        db.run(
            "CREATE TABLE tr_test (id int IDENTITY(1,1) PRIMARY KEY, name nvarchar(100) NOT NULL, \
             born date, at datetime, at2 datetime2(3), ofs datetimeoffset, n decimal(10,2), \
             ok bit DEFAULT 1, g uniqueidentifier, b varbinary(10), f float)",
        )
        .await
        .unwrap();
        let t = TableRef::new(Some("dbo"), "tr_test");
        let rs = grid_round_trip(
            &db,
            &t,
            vec![
                ("name", "Zoë [x] 50%_off"),
                ("born", "1990-02-03"),
                ("at", "2024-05-06 07:08:09.123"),
                ("at2", "2024-05-06 07:08:09.5"),
                ("ofs", "2024-05-06 07:08:09 +07:00"),
                ("n", "12.5"),
                ("g", "6F9619FF-8B86-D011-B42D-00C04FC964FF"),
                ("f", "0.1"),
            ],
        )
        .await;
        assert_eq!(
            rs.rows[0],
            vec![
                Some("1".into()),
                Some("Zoë [x] 50%_off".into()),
                Some("1990-02-03".into()),
                Some("2024-05-06 07:08:09.123".into()),
                Some("2024-05-06 07:08:09.5".into()),
                Some("2024-05-06 07:08:09 +07:00".into()),
                Some("12.50".into()),
                Some("1".into()),
                Some("6F9619FF-8B86-D011-B42D-00C04FC964FF".into()),
                None,
                Some("0.1".into()),
            ]
        );
        // An insert with nothing set takes every default.
        db.run_transaction(vec![
            "INSERT INTO [dbo].[tr_test] (name) VALUES (N'b')".into()
        ])
        .await
        .unwrap();
        let r = db
            .run("UPDATE tr_test SET b = 0xDEAD WHERE id = 2")
            .await
            .unwrap();
        assert_eq!(r.rows_affected, 1);
        assert_eq!(
            db.run("SELECT b FROM tr_test WHERE id = 2")
                .await
                .unwrap()
                .cell(0, 0),
            Some("0xDEAD")
        );

        // Paging and filters.
        let mut b = crate::sql::Browse {
            limit: 1,
            offset: 1,
            ..Default::default()
        };
        let rs = db
            .run(&crate::sql::select_sql(db.kind, &t, &b))
            .await
            .unwrap();
        assert_eq!(rs.rows.len(), 1);
        let f = crate::sql::Filter {
            enabled: true,
            column: "name".into(),
            op: crate::sql::FilterOp::Contains,
            value: "[x] 50%_".into(),
        };
        b.where_clause = crate::sql::where_clause(db.kind, &[f], "");
        b.offset = 0;
        b.limit = 10;
        b.order_by = Some(("id".into(), false));
        let rs = db
            .run(&crate::sql::select_sql(db.kind, &t, &b))
            .await
            .unwrap();
        assert_eq!(rs.rows.len(), 1, "{:?}", b.where_clause);

        let cols = db.columns(&t).await.unwrap();
        assert!(cols[0].primary_key && !cols[0].nullable);
        assert_eq!(cols[1].data_type, "nvarchar(100)");
        assert_eq!(cols[4].data_type, "datetime2(3)");
        assert_eq!(cols[6].data_type, "decimal(10, 2)");
        assert_eq!(cols[7].default.as_deref(), Some("((1))"));
        let ddl = db.ddl(&t, &cols).await.unwrap();
        assert!(ddl.contains("[id] int IDENTITY(1, 1) NOT NULL"), "{ddl}");
        assert!(ddl.contains("PRIMARY KEY ([id])"), "{ddl}");
        let (dbs, current) = db.databases().await.unwrap();
        assert!(dbs.contains(&current));
        assert!(db
            .all_columns()
            .await
            .unwrap()
            .iter()
            .any(|(s, t, c)| s.as_deref() == Some("dbo") && t == "tr_test" && c == "ofs"));

        // A failed transaction changes nothing; a GO-separated script runs.
        let err = db
            .run_transaction(vec![
                "DELETE FROM tr_test".into(),
                "INSERT INTO nope VALUES (1)".into(),
            ])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Invalid object name"), "{err}");
        let rs = db.run("SELECT COUNT(*) FROM tr_test").await.unwrap();
        assert_eq!(rs.cell(0, 0), Some("2"));
        let script = "CREATE OR ALTER VIEW tr_v AS SELECT id FROM tr_test\nGO\nSELECT COUNT(*) FROM tr_v\nGO";
        let stmts = crate::sql::split_statements(db.kind, script);
        assert_eq!(stmts.len(), 2);
        let out = db.run_script(stmts).await;
        assert_eq!(out[1].result.as_ref().unwrap().cell(0, 0), Some("2"));
        db.run("DROP VIEW tr_v").await.unwrap();
        let mut seen = 0;
        db.for_each_row("SELECT id, name FROM tr_test ORDER BY id", |cols, row| {
            assert_eq!(cols, ["id", "name"]);
            seen += row.len();
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(seen, 4);
        db.run("DROP TABLE tr_test").await.unwrap();
    }

    #[tokio::test]
    async fn clickhouse_end_to_end() {
        let Some(cfg) = clickhouse_from_env() else {
            return;
        };
        let db = Database::connect(&cfg).await.unwrap();
        assert!(db.server_version().await.unwrap().starts_with("ClickHouse"));
        db.run("DROP TABLE IF EXISTS tr_test").await.unwrap();
        db.run(
            "CREATE TABLE tr_test (id UInt32, name String, note Nullable(String), \
             tags Array(String), at DateTime64(3), n Decimal(10, 2), ok Bool DEFAULT true) \
             ENGINE = MergeTree ORDER BY id",
        )
        .await
        .unwrap();
        let t = TableRef::new(None, "tr_test");
        let rs = grid_round_trip(
            &db,
            &t,
            vec![
                ("id", "1"),
                ("name", "Zoë\ttab 'q' \\ 50%"),
                ("tags", "['a','b,c']"),
                ("at", "2024-05-06 07:08:09.123"),
                ("n", "12.5"),
            ],
        )
        .await;
        assert_eq!(
            rs.rows[0],
            vec![
                Some("1".into()),
                Some("Zoë\ttab 'q' \\ 50%".into()),
                None,
                Some("['a','b,c']".into()),
                Some("2024-05-06 07:08:09.123".into()),
                Some("12.5".into()),
                Some("true".into()),
            ]
        );
        // Insert with every default, then delete it again.
        db.run_transaction(vec![edit_sql(
            db.kind,
            &t,
            &RowEdit::Insert { values: vec![] },
        )])
        .await
        .unwrap();
        let r = db
            .run("INSERT INTO tr_test (id, name) VALUES (5, 'x'), (6, 'y')")
            .await
            .unwrap();
        assert_eq!(r.rows_affected, 2);
        db.run_transaction(vec![edit_sql(
            db.kind,
            &t,
            &RowEdit::Delete {
                key: vec![("id".into(), Some("0".into()))],
            },
        )])
        .await
        .unwrap();
        let f = crate::sql::Filter {
            enabled: true,
            column: "name".into(),
            op: crate::sql::FilterOp::Contains,
            value: "TAB 'Q' \\ 50%".into(),
        };
        let b = crate::sql::Browse {
            where_clause: crate::sql::where_clause(db.kind, &[f], ""),
            order_by: Some(("id".into(), true)),
            limit: 10,
            offset: 0,
        };
        let rs = db
            .run(&crate::sql::select_sql(db.kind, &t, &b))
            .await
            .unwrap();
        assert_eq!(rs.rows.len(), 1, "{:?}", b.where_clause);
        let rs = db
            .run(&crate::sql::count_sql(db.kind, &t, None))
            .await
            .unwrap();
        assert_eq!(rs.cell(0, 0), Some("3"));

        let cols = db.columns(&t).await.unwrap();
        assert!(cols[0].primary_key && !cols[0].nullable);
        assert!(cols[2].nullable);
        assert_eq!(cols[6].default.as_deref(), Some("true"));
        assert!(db
            .ddl(&t, &cols)
            .await
            .unwrap()
            .contains("ENGINE = MergeTree"));
        let (dbs, current) = db.databases().await.unwrap();
        assert!(dbs.contains(&current) && !dbs.contains(&"system".to_string()));
        let err = db.run("SELEC 1").await.unwrap_err().to_string();
        assert!(
            err.contains("Syntax error") && !err.contains("(version"),
            "{err}"
        );
        let mut lits = Vec::new();
        db.for_each_row_literal("SELECT * FROM tr_test WHERE id = 1", |_, l| {
            lits.push(l.to_vec());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(lits[0][3], "['a','b,c']");
        assert_eq!(lits[0][2], "NULL");
        db.run("DROP TABLE tr_test").await.unwrap();
    }

    /// `TABLERUSTIN_TEST_COCKROACH`, written like the PostgreSQL variable.
    fn cockroach_from_env() -> Option<ConnectionConfig> {
        let mut cfg = server_from_env("TABLERUSTIN_TEST_COCKROACH", DbKind::Postgres)?;
        cfg.set_engine(Engine::CockroachDb);
        Some(cfg)
    }

    /// `TABLERUSTIN_TEST_LIBSQL`: the server's URL, optionally followed by
    /// a space and an auth token.
    fn libsql_from_env() -> Option<ConnectionConfig> {
        let spec = std::env::var("TABLERUSTIN_TEST_LIBSQL").ok()?;
        let mut cfg = ConnectionConfig::for_engine(Engine::LibSql);
        let (url, token) = spec.split_once(' ').unwrap_or((spec.as_str(), ""));
        cfg.host = url.into();
        cfg.password = token.into();
        Some(cfg)
    }

    #[tokio::test]
    async fn sqlite_end_to_end() {
        let db = Database::connect(&sqlite_cfg(":memory:")).await.unwrap();
        sqlite_suite(&db).await;
    }

    #[tokio::test]
    async fn libsql_end_to_end() {
        let Some(cfg) = libsql_from_env() else {
            return;
        };
        let db = Database::connect(&cfg).await.unwrap();
        assert!(db.server_version().await.unwrap().starts_with("LibSQL"));
        sqlite_suite(&db).await;
        // A failed transaction changes nothing, and a script stops at
        // its first error.
        let err = db
            .run_transaction(vec![
                "DELETE FROM users".into(),
                "INSERT INTO nope VALUES (1)".into(),
            ])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no such table"), "{err}");
        let rs = db.run("SELECT COUNT(*) FROM users").await.unwrap();
        assert_eq!(rs.cell(0, 0), Some("2"));
        let out = db
            .run_script(vec![
                "SELECT 1".into(),
                "SELECT * FROM nope".into(),
                "SELECT 3".into(),
            ])
            .await;
        assert_eq!(out.len(), 2);
        assert!(out[1].result.is_err());
        // Literals read back exactly, blobs included.
        let mut lits = Vec::new();
        db.for_each_row_literal("SELECT avatar, score FROM users ORDER BY id", |_, l| {
            lits.push(l.join(" "));
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(lits, ["NULL 1.5", "X'FF00' NULL"]);
    }

    /// Checks the SQLite dialect on `db` (SQLite or LibSQL).
    async fn sqlite_suite(db: &Database) {
        let setup = crate::sql::split_statements(
            DbKind::Sqlite,
            "DROP VIEW IF EXISTS v; DROP TABLE IF EXISTS users;
             CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, avatar BLOB, note TEXT DEFAULT 'hi');
             CREATE INDEX users_name ON users(name);
             CREATE VIEW v AS SELECT name FROM users;",
        );
        for o in db.run_script(setup).await {
            o.result.unwrap();
        }
        let t = TableRef::new(None, "users");
        let stmts = vec![
            edit_sql(
                db.kind,
                &t,
                &RowEdit::Insert {
                    values: vec![
                        ("name".into(), Some("Ann".into())),
                        ("score".into(), Some("1.5".into())),
                    ],
                },
            ),
            "INSERT INTO users (name, avatar) VALUES ('Bob', x'FF00')".to_string(),
        ];
        assert_eq!(db.run_transaction(stmts).await.unwrap(), 2);

        let rs = db.run("SELECT * FROM users ORDER BY id").await.unwrap();
        assert_eq!(rs.columns, vec!["id", "name", "score", "avatar", "note"]);
        assert_eq!(
            rs.rows[0],
            vec![
                Some("1".into()),
                Some("Ann".into()),
                Some("1.5".into()),
                None,
                Some("hi".into())
            ]
        );
        assert_eq!(rs.rows[1][3].as_deref(), Some("0xFF00"));

        let tables = db.tables().await.unwrap();
        assert!(tables.iter().any(|t| t.name == "users" && !t.is_view));
        assert!(tables.iter().any(|t| t.name == "v" && t.is_view));

        let cols = db.columns(&t).await.unwrap();
        assert_eq!(cols.len(), 5);
        assert!(cols[0].primary_key && !cols[1].primary_key);
        assert!(!cols[1].nullable && cols[2].nullable);
        assert_eq!(cols[4].default.as_deref(), Some("'hi'"));

        let idx = db.indexes(&t).await.unwrap();
        assert!(idx
            .iter()
            .any(|i| i.name == "users_name" && i.definition.contains("CREATE INDEX")));
        assert!(db
            .ddl(&t, &cols)
            .await
            .unwrap()
            .starts_with("CREATE TABLE users"));
    }

    #[tokio::test]
    async fn transaction_rolls_back() {
        let db = Database::connect(&sqlite_cfg(":memory:")).await.unwrap();
        db.run("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .await
            .unwrap();
        let err = db
            .run_transaction(vec![
                "INSERT INTO t VALUES (1)".into(),
                "INSERT INTO t VALUES (1)".into(),
            ])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Nothing was changed"));
        let rs = db.run("SELECT COUNT(*) FROM t").await.unwrap();
        assert_eq!(rs.rows[0][0].as_deref(), Some("0"));
    }

    #[test]
    fn error_text_skips_repeated_causes() {
        let inner = anyhow::anyhow!("disk full");
        let e = inner.context("write failed: disk full").context("saving");
        assert_eq!(error_text(&e), "saving: write failed: disk full");
    }

    #[tokio::test]
    async fn script_stops_at_first_error() {
        let db = Database::connect(&sqlite_cfg(":memory:")).await.unwrap();
        let out = db
            .run_script(vec![
                "CREATE TABLE t (a)".into(),
                "INSERT INTO t VALUES (1), (2)".into(),
                "SELECT nope FROM t".into(),
                "SELECT 1".into(),
            ])
            .await;
        assert_eq!(out.len(), 3);
        assert_eq!(out[1].result.as_ref().unwrap().rows_affected, 2);
        assert!(out[2].result.is_err());
    }

    /// Reads a server from an environment variable written as
    /// `host:port:user:password:database`; the test is skipped without it.
    fn server_from_env(var: &str, kind: DbKind) -> Option<ConnectionConfig> {
        let spec = std::env::var(var).ok()?;
        let p: Vec<&str> = spec.split(':').collect();
        let mut cfg = ConnectionConfig::new(kind);
        cfg.host = p[0].into();
        cfg.port = p[1].parse().unwrap();
        cfg.user = p[2].into();
        cfg.password = p[3].into();
        cfg.database = p[4].into();
        Some(cfg)
    }

    #[tokio::test]
    async fn mysql_end_to_end() {
        let Some(cfg) = server_from_env("TABLERUSTIN_TEST_MYSQL", DbKind::MySql) else {
            return;
        };
        let db = Database::connect(&cfg).await.unwrap();
        db.run("DROP TABLE IF EXISTS tr_test").await.unwrap();
        db.run(
            "CREATE TABLE tr_test (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50) NOT NULL, \
                born DATE, n DECIMAL(10,2), path VARCHAR(50), b BLOB, UNIQUE KEY uq_name (name))",
        )
        .await
        .unwrap();
        let t = TableRef::new(None, "tr_test");
        db.run_transaction(vec![
            edit_sql(
                db.kind,
                &t,
                &RowEdit::Insert {
                    values: vec![
                        ("name".into(), Some("O'Brien".into())),
                        ("born".into(), Some("1990-02-03".into())),
                        ("n".into(), Some("3.5".into())),
                        ("path".into(), Some(r"C:\temp".into())),
                    ],
                },
            ),
            "INSERT INTO tr_test (name, b) VALUES ('x', X'FF00')".into(),
        ])
        .await
        .unwrap();
        let rs = db.run("SELECT * FROM tr_test ORDER BY id").await.unwrap();
        assert_eq!(
            rs.rows[0],
            vec![
                Some("1".into()),
                Some("O'Brien".into()),
                Some("1990-02-03".into()),
                Some("3.50".into()),
                Some(r"C:\temp".into()),
                None
            ]
        );
        assert_eq!(rs.rows[1][5].as_deref(), Some("0xFF00"));
        let cols = db.columns(&t).await.unwrap();
        assert!(cols[0].primary_key && !cols[1].nullable);
        assert_eq!(cols[3].data_type, "decimal(10,2)");
        let idx = db.indexes(&t).await.unwrap();
        assert!(idx
            .iter()
            .any(|i| i.name == "uq_name" && i.definition.starts_with("UNIQUE")));
        assert!(db
            .ddl(&t, &cols)
            .await
            .unwrap()
            .starts_with("CREATE TABLE `tr_test`"));
        assert!(db
            .tables()
            .await
            .unwrap()
            .iter()
            .any(|x| x.name == "tr_test"));
        db.run("DROP TABLE tr_test").await.unwrap();
    }

    /// Postgres through an SSH tunnel: needs both `TABLERUSTIN_TEST_PG` and
    /// `TABLERUSTIN_TEST_SSH` (see `ssh::tests`).
    #[tokio::test]
    async fn postgres_over_ssh() {
        let Some(mut cfg) = server_from_env("TABLERUSTIN_TEST_PG", DbKind::Postgres) else {
            return;
        };
        let Ok(spec) = std::env::var("TABLERUSTIN_TEST_SSH") else {
            return;
        };
        let p: Vec<&str> = spec.splitn(4, ':').collect();
        cfg.ssh = crate::ssh::SshConfig {
            enabled: true,
            host: p[0].into(),
            port: p[1].parse().unwrap(),
            user: p[2].into(),
            ..Default::default()
        };
        match p[3].strip_prefix('@') {
            Some(key) => {
                cfg.ssh.auth = crate::ssh::SshAuth::PrivateKey;
                cfg.ssh.key_path = key.into();
            }
            None => cfg.ssh.password = p[3].into(),
        }
        let db = Database::connect(&cfg).await.unwrap();
        let rs = db.run("SELECT inet_server_port()::text").await.unwrap();
        assert_eq!(
            rs.rows[0][0].as_deref(),
            Some(cfg.port.to_string().as_str())
        );
        assert!(!db.tunnel_closed());
        db.close().await;
    }

    #[tokio::test]
    async fn postgres_end_to_end() {
        let Some(cfg) = server_from_env("TABLERUSTIN_TEST_PG", DbKind::Postgres) else {
            return;
        };
        let db = Database::connect(&cfg).await.unwrap();
        db.run("DROP TABLE IF EXISTS tr_test; CREATE TABLE tr_test (id serial PRIMARY KEY, name text NOT NULL, \
                born date, meta jsonb, n numeric(10,2), ok boolean DEFAULT true, b bytea)")
            .await
            .unwrap();
        let t = TableRef::new(Some("public"), "tr_test");
        db.run_transaction(vec![edit_sql(
            db.kind,
            &t,
            &RowEdit::Insert {
                values: vec![
                    ("name".into(), Some("Zoë".into())),
                    ("born".into(), Some("1990-02-03".into())),
                    ("meta".into(), Some("{\"a\": 1}".into())),
                    ("n".into(), Some("12.5".into())),
                    ("b".into(), Some("\\xdead".into())),
                ],
            },
        )])
        .await
        .unwrap();
        let rs = db.run("SELECT * FROM tr_test").await.unwrap();
        assert_eq!(
            rs.rows[0],
            vec![
                Some("1".into()),
                Some("Zoë".into()),
                Some("1990-02-03".into()),
                Some("{\"a\": 1}".into()),
                Some("12.50".into()),
                Some("t".into()),
                Some("\\xdead".into())
            ]
        );
        // Values read back can be written back unchanged.
        let key = vec![("id".to_string(), rs.rows[0][0].clone())];
        let changes = rs
            .columns
            .iter()
            .cloned()
            .zip(rs.rows[0].iter().cloned())
            .skip(1)
            .collect();
        db.run_transaction(vec![edit_sql(
            db.kind,
            &t,
            &RowEdit::Update { key, changes },
        )])
        .await
        .unwrap();

        let cols = db.columns(&t).await.unwrap();
        assert!(cols[0].primary_key);
        assert_eq!(cols[4].data_type, "numeric(10,2)");
        assert!(db
            .tables()
            .await
            .unwrap()
            .iter()
            .any(|x| x.name == "tr_test"));
        assert!(db
            .ddl(&t, &cols)
            .await
            .unwrap()
            .contains("PRIMARY KEY (\"id\")"));
        let empty = db.run("SELECT * FROM tr_test WHERE false").await.unwrap();
        assert!(empty.rows.is_empty());
        db.run("DROP TABLE tr_test").await.unwrap();
    }

    #[tokio::test]
    async fn cockroach_end_to_end() {
        let Some(cfg) = cockroach_from_env() else {
            return;
        };
        let db = Database::connect(&cfg).await.unwrap();
        let v = db.server_version().await.unwrap();
        assert!(v.starts_with("CockroachDB v"), "{v}");
        db.run("DROP TABLE IF EXISTS tr_crdb").await.unwrap();
        db.run(
            "CREATE TABLE tr_crdb (id INT PRIMARY KEY, name STRING NOT NULL, born DATE, \
             meta JSONB, n DECIMAL(10,2), ok BOOL DEFAULT true, b BYTES)",
        )
        .await
        .unwrap();
        let t = TableRef::new(Some("public"), "tr_crdb");
        let insert = edit_sql(
            db.kind,
            &t,
            &RowEdit::Insert {
                values: vec![
                    ("id".into(), Some("1".into())),
                    ("name".into(), Some("Zoë".into())),
                    ("born".into(), Some("1990-02-03".into())),
                    ("meta".into(), Some("{\"a\": 1}".into())),
                    ("n".into(), Some("12.5".into())),
                    ("b".into(), Some("\\xdead".into())),
                ],
            },
        );
        db.run_transaction(vec![insert]).await.unwrap();
        let rs = db.run("SELECT * FROM tr_crdb").await.unwrap();
        assert_eq!(rs.rows[0][1].as_deref(), Some("Zoë"));
        assert_eq!(rs.rows[0][4].as_deref(), Some("12.50"));
        assert_eq!(rs.rows[0][6].as_deref(), Some("\\xdead"));
        let key = vec![("id".to_string(), rs.rows[0][0].clone())];
        let changes = rs
            .columns
            .iter()
            .cloned()
            .zip(rs.rows[0].iter().cloned())
            .skip(1)
            .collect();
        db.run_transaction(vec![edit_sql(
            db.kind,
            &t,
            &RowEdit::Update { key, changes },
        )])
        .await
        .unwrap();

        // DDL stays inside the transaction: a failure undoes it.
        let err = db
            .run_transaction(vec![
                "CREATE TABLE tr_crdb_tmp (id INT PRIMARY KEY)".into(),
                "INSERT INTO tr_crdb (id, name) VALUES (1, 'dup')".into(),
            ])
            .await;
        assert!(err.is_err());
        let tables = db.tables().await.unwrap();
        assert!(
            !tables.iter().any(|x| x.name == "tr_crdb_tmp"),
            "{tables:?}"
        );
        assert!(tables.iter().any(|x| x.name == "tr_crdb"));
        assert!(tables
            .iter()
            .all(|x| !matches!(x.schema.as_deref(), Some("crdb_internal" | "pg_extension"))));

        let cols = db.columns(&t).await.unwrap();
        assert!(cols[0].primary_key && !cols[1].primary_key);
        assert!(db.indexes(&t).await.unwrap().iter().any(|i| i.constraint));
        assert!(db
            .ddl(&t, &cols)
            .await
            .unwrap()
            .contains("PRIMARY KEY (\"id\")"));
        let (dbs, current) = db.databases().await.unwrap();
        assert!(dbs.contains(&current) && !dbs.iter().any(|d| d == "system"));
        db.run("DROP TABLE tr_crdb").await.unwrap();
    }
}
