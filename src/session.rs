//! Running queries for one SQL editor tab: on a connection of its own, with
//! a cap on the rows kept and a way to stop.
//!
//! PostgreSQL and MySQL tabs each get their own server connection, opened
//! on the first run. A transaction, `SET`, `USE` or a temporary table then
//! lasts from one run to the next instead of landing on whichever pooled
//! connection is free. The other engines already have a single connection
//! (SQLite, DuckDB, SQL Server) or none at all (those reached over HTTP).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use sqlx::{ConnectOptions, Connection, MySqlConnection, PgConnection};
use tokio::sync::{Mutex, Notify};

use crate::config::{DbKind, Engine};
use crate::db::{
    decode_mysql, decode_pg, decode_sqlite, error_text, Database, Pool, ResultSet, StatementOutcome,
};
use crate::sql;

/// Shown for a statement the user stopped.
pub const STOPPED: &str = "Stopped.";
const STOPPED_REMOTE: &str =
    "Stopped waiting for the answer. The server may still finish this statement.";

/// A request to stop a run, shared between the UI and the running task.
#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Returns once [`Cancel::cancel`] has been called.
    pub async fn cancelled(&self) {
        loop {
            // Created before the check, so a call in between is not missed.
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// How a run is limited and stopped.
#[derive(Clone)]
pub struct RunOptions {
    /// Rows kept per statement; `usize::MAX` for all of them.
    pub max_rows: usize,
    pub cancel: Arc<Cancel>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            max_rows: usize::MAX,
            cancel: Arc::new(Cancel::default()),
        }
    }
}

/// A server connection that belongs to one tab.
enum Own {
    /// With the server process that serves it.
    Postgres(PgConnection, String),
    /// With the server's id for the connection.
    MySql(MySqlConnection, String),
}

pub struct QuerySession {
    db: Arc<Database>,
    own: Mutex<Option<(Own, Instant)>>,
    in_transaction: AtomicBool,
}

/// Runs `fut`; when cancelled, asks the server to stop and waits a little
/// for `fut` to end. `None` if it did not: the connection is unusable then.
async fn stoppable<F, K>(fut: F, cancel: &Cancel, stop: K) -> Option<F::Output>
where
    F: std::future::Future,
    K: std::future::Future<Output = bool>,
{
    tokio::pin!(fut);
    tokio::select! {
        r = &mut fut => return Some(r),
        _ = cancel.cancelled() => {}
    }
    let asked = tokio::time::timeout(Duration::from_secs(3), stop)
        .await
        .unwrap_or(false);
    let wait = Duration::from_secs(if asked { 5 } else { 0 });
    tokio::time::timeout(wait, fut).await.ok()
}

/// What to report for a statement that ended after a stop: the rows that
/// had arrived, if it was a plain query.
fn stopped(kind: DbKind, sql: &str, mut partial: ResultSet) -> Result<ResultSet, String> {
    if partial.returned_rows && !partial.rows.is_empty() && !sql::is_write(kind, sql) {
        partial.truncated = true;
        return Ok(partial);
    }
    Err(STOPPED.into())
}

/// Drops the rows above `max`.
fn cap(o: &mut StatementOutcome, max: usize) {
    if let Ok(rs) = &mut o.result {
        if rs.rows.len() > max {
            rs.rows.truncate(max);
            rs.truncated = true;
        }
    }
}

/// Runs the statements in order on `$conn`, stopping at the first error.
/// `$stop` builds the future that asks the server to stop a statement.
/// Evaluates to whether the connection can be used again.
macro_rules! run_on_connection {
    ($self:ident, $conn:expr, $stmts:expr, $opts:expr, $out:ident, $decode:path, $stop:expr) => {{
        let mut usable = true;
        for sql in $stmts {
            if $opts.cancel.is_cancelled() {
                $out.push(StatementOutcome {
                    sql,
                    result: Err(STOPPED.into()),
                });
                break;
            }
            let sent = $self.limited(&sql, $opts);
            let started = Instant::now();
            let mut rs = ResultSet::default();
            let end = {
                let fetch = async {
                    crate::db::fetch_into!(&mut *$conn, &sent, $decode, $opts.max_rows, &mut rs)
                };
                stoppable(fetch, &$opts.cancel, $stop(sent.clone())).await
            };
            rs.elapsed = started.elapsed();
            let result = match end {
                Some(Ok(())) => {
                    $self.note_transaction(&sql);
                    // MySQL ends some stopped queries with a made-up value
                    // instead of an error.
                    rs.truncated |=
                        $opts.cancel.is_cancelled() && !sql::is_write($self.db.kind, &sql);
                    Ok(rs)
                }
                Some(Err(e)) => {
                    // Anything but an answer from the server means the
                    // connection itself is broken.
                    usable = matches!(
                        e.downcast_ref::<sqlx::Error>(),
                        Some(sqlx::Error::Database(_))
                    );
                    if $opts.cancel.is_cancelled() {
                        stopped($self.db.kind, &sql, rs)
                    } else {
                        Err(error_text(&e))
                    }
                }
                None => {
                    usable = false;
                    stopped($self.db.kind, &sql, rs)
                }
            };
            let failed = result.is_err();
            $out.push(StatementOutcome { sql, result });
            if failed || !usable {
                break;
            }
        }
        usable
    }};
}

impl QuerySession {
    pub fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            own: Mutex::new(None),
            in_transaction: AtomicBool::new(false),
        }
    }

    pub fn is_for(&self, db: &Arc<Database>) -> bool {
        Arc::ptr_eq(&self.db, db)
    }

    /// Whether the statements run so far left a transaction open.
    pub fn in_transaction(&self) -> bool {
        self.in_transaction.load(Ordering::SeqCst)
    }

    fn note_transaction(&self, sql: &str) {
        // Engines reached over HTTP have no session to keep one open in.
        let stateless = matches!(self.db.kind, DbKind::ClickHouse | DbKind::Snowflake)
            || matches!(self.db.engine, Engine::LibSql | Engine::CloudflareD1);
        if let (false, Some(open)) = (stateless, sql::transaction_effect(self.db.kind, sql)) {
            self.in_transaction.store(open, Ordering::SeqCst);
        }
    }

    /// The statement as sent: with a LIMIT one above the cap, to know
    /// whether there are more rows.
    fn limited(&self, sql: &str, opts: &RunOptions) -> String {
        if opts.max_rows == usize::MAX {
            return sql.to_string();
        }
        sql::limit_query(self.db.kind, sql, opts.max_rows + 1).unwrap_or_else(|| sql.to_string())
    }

    /// Runs statements in order and reports each; stops at the first error.
    pub async fn run(&self, statements: Vec<String>, opts: &RunOptions) -> Vec<StatementOutcome> {
        let mut out = Vec::new();
        match &self.db.pool {
            Pool::Postgres(_) | Pool::MySql(_) => {
                let mut slot = self.own.lock().await;
                if let Err(e) = self.ensure_open(&mut slot).await {
                    return vec![StatementOutcome {
                        sql: String::new(),
                        result: Err(error_text(&e)),
                    }];
                }
                let usable = match slot.as_mut() {
                    Some((Own::Postgres(conn, pid), _)) => {
                        let stop = |sent: String| self.stop_postgres(pid.clone(), sent);
                        run_on_connection!(self, conn, statements, opts, out, decode_pg, stop)
                    }
                    Some((Own::MySql(conn, id), _)) => {
                        let stop = |_sent: String| self.stop_mysql(id.clone());
                        run_on_connection!(self, conn, statements, opts, out, decode_mysql, stop)
                    }
                    None => false,
                };
                if usable {
                    if let Some((_, used)) = slot.as_mut() {
                        *used = Instant::now();
                    }
                } else {
                    // Closes the socket; the server rolls back what was open.
                    *slot = None;
                    if self.in_transaction.swap(false, Ordering::SeqCst) {
                        if let Some(Err(e)) = out.last_mut().map(|o| &mut o.result) {
                            e.push_str(
                                "\n\nThe connection was closed, so the open transaction was rolled back.",
                            );
                        }
                    }
                }
            }
            Pool::Sqlite(pool) => {
                let conn = tokio::select! {
                    c = pool.acquire() => c,
                    _ = opts.cancel.cancelled() => return self.none_ran(statements),
                };
                let mut conn = match conn {
                    Ok(c) => c,
                    Err(e) => {
                        return vec![StatementOutcome {
                            sql: String::new(),
                            result: Err(e.to_string()),
                        }]
                    }
                };
                // SQLite asks now and then whether to go on.
                if let Ok(mut handle) = conn.lock_handle().await {
                    let cancel = opts.cancel.clone();
                    handle.set_progress_handler(1000, move || !cancel.is_cancelled());
                }
                let stop = |_sent: String| async { true };
                run_on_connection!(self, conn, statements, opts, out, decode_sqlite, stop);
                if let Ok(mut handle) = conn.lock_handle().await {
                    handle.remove_progress_handler();
                };
            }
            Pool::DuckDb(d) => {
                out = d
                    .run_limited(statements, opts.max_rows, opts.cancel.clone())
                    .await;
                self.note_all(&out);
            }
            Pool::MsSql(m) => {
                let lost;
                (out, lost) = m.run_limited(statements, opts.max_rows, &opts.cancel).await;
                self.note_all(&out);
                if lost {
                    self.in_transaction.store(false, Ordering::SeqCst);
                }
            }
            Pool::LibSql(l) => {
                // One batch: a BEGIN in the script reaches its COMMIT.
                let sent = statements.iter().map(|s| self.limited(s, opts)).collect();
                out = tokio::select! {
                    r = l.run_script(sent) => r,
                    _ = opts.cancel.cancelled() => return vec![StatementOutcome {
                        sql: statements.into_iter().next().unwrap_or_default(),
                        result: Err(STOPPED_REMOTE.into()),
                    }],
                };
                for (o, sql) in out.iter_mut().zip(statements) {
                    o.sql = sql;
                    cap(o, opts.max_rows);
                }
            }
            Pool::D1(_) | Pool::Snowflake(_) | Pool::ClickHouse(_) => {
                for sql in statements {
                    let sent = self.limited(&sql, opts);
                    let result = tokio::select! {
                        r = self.db.run(&sent) => r.map_err(|e| error_text(&e)),
                        _ = opts.cancel.cancelled() => Err(STOPPED_REMOTE.to_string()),
                    };
                    let failed = result.is_err();
                    let mut o = StatementOutcome { sql, result };
                    cap(&mut o, opts.max_rows);
                    out.push(o);
                    if failed {
                        break;
                    }
                }
            }
        }
        out
    }

    fn note_all(&self, out: &[StatementOutcome]) {
        for o in out.iter().filter(|o| o.result.is_ok()) {
            self.note_transaction(&o.sql);
        }
    }

    fn none_ran(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        let first = statements.into_iter().next().unwrap_or_default();
        vec![StatementOutcome {
            sql: first,
            result: Err(STOPPED.into()),
        }]
    }

    /// Opens the tab's connection, or replaces one that died while idle.
    async fn ensure_open(&self, slot: &mut Option<(Own, Instant)>) -> anyhow::Result<()> {
        if let Some((own, used)) = slot {
            if used.elapsed() < Duration::from_secs(30) {
                return Ok(());
            }
            let ping = async {
                match own {
                    Own::Postgres(c, _) => c.ping().await.is_ok(),
                    Own::MySql(c, _) => c.ping().await.is_ok(),
                }
            };
            if tokio::time::timeout(Duration::from_secs(5), ping)
                .await
                .unwrap_or(false)
            {
                return Ok(());
            }
            *slot = None;
            if self.in_transaction.swap(false, Ordering::SeqCst) {
                anyhow::bail!(
                    "The connection was lost and its open transaction was rolled back. \
                     Nothing was run; run again to use a new connection."
                );
            }
        }
        let open = async {
            Ok::<Own, anyhow::Error>(match &self.db.pool {
                Pool::Postgres(p) => {
                    let mut c = p.connect_options().connect().await?;
                    self.db.prepare_postgres(&mut c).await?;
                    let mut rs = ResultSet::default();
                    crate::db::fetch_into!(
                        &mut c,
                        "SELECT pg_backend_pid()",
                        decode_pg,
                        1,
                        &mut rs
                    )?;
                    Own::Postgres(c, rs.cell(0, 0).unwrap_or_default().to_string())
                }
                Pool::MySql(p) => {
                    let mut c = p.connect_options().connect().await?;
                    self.db.prepare_mysql(&mut c).await?;
                    let mut rs = ResultSet::default();
                    crate::db::fetch_into!(
                        &mut c,
                        "SELECT CONNECTION_ID()",
                        decode_mysql,
                        1,
                        &mut rs
                    )?;
                    Own::MySql(c, rs.cell(0, 0).unwrap_or_default().to_string())
                }
                _ => anyhow::bail!("this engine has no connection per tab"),
            })
        };
        let own = tokio::time::timeout(Duration::from_secs(15), open)
            .await
            .map_err(|_| anyhow::anyhow!("timed out opening a connection for this tab"))??;
        *slot = Some((own, Instant::now()));
        Ok(())
    }

    /// Cancels the statement on another connection. A connection pooler may
    /// have handed our server process to someone else, so it must still be
    /// running this very statement.
    async fn stop_postgres(&self, pid: String, sent: String) -> bool {
        let Ok(pid) = pid.parse::<i64>() else {
            return false;
        };
        let query = if self.db.engine == Engine::Redshift {
            format!("SELECT pg_cancel_backend({pid})")
        } else {
            let start: String = sent.chars().take(200).collect();
            format!(
                "SELECT pg_cancel_backend(pid) FROM pg_stat_activity \
                 WHERE pid = {pid} AND state = 'active' AND left(query, 200) = {}",
                sql::quote_literal(DbKind::Postgres, Some(&start))
            )
        };
        self.db
            .run(&query)
            .await
            .is_ok_and(|rs| matches!(rs.cell(0, 0), Some("t" | "true" | "1")))
    }

    async fn stop_mysql(&self, id: String) -> bool {
        let Ok(id) = id.parse::<u64>() else {
            return false;
        };
        self.db.run(&format!("KILL QUERY {id}")).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConnectionConfig, SafeMode, SslMode};

    fn cfg(engine: Engine, path: &str) -> ConnectionConfig {
        ConnectionConfig {
            database: path.into(),
            ..ConnectionConfig::for_engine(engine)
        }
    }

    /// `host:port:user:password:database`, as in the tests of `db`.
    fn server(var: &str, engine: Engine) -> Option<ConnectionConfig> {
        let spec = std::env::var(var).ok()?;
        let p: Vec<&str> = spec.splitn(5, ':').collect();
        Some(ConnectionConfig {
            host: p[0].into(),
            port: p[1].parse().unwrap(),
            user: p[2].into(),
            password: p[3].into(),
            database: p[4].into(),
            ..ConnectionConfig::for_engine(engine)
        })
    }

    fn max(max_rows: usize) -> RunOptions {
        RunOptions {
            max_rows,
            ..Default::default()
        }
    }

    async fn one(s: &QuerySession, sql: &str, opts: &RunOptions) -> Result<ResultSet, String> {
        s.run(vec![sql.into()], opts).await.remove(0).result
    }

    /// Stops `sql` after a moment; it must end long before it would have.
    async fn stops(s: &QuerySession, sql: &str) -> Result<ResultSet, String> {
        let opts = RunOptions::default();
        let cancel = opts.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            cancel.cancel();
        });
        let started = Instant::now();
        let r = one(s, sql, &opts).await;
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300), "ended early: {r:?}");
        assert!(took < Duration::from_secs(5), "took {took:?}");
        r
    }

    const SERIES: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
                          WHERE i < 2000000000) SELECT count(*) FROM n";

    /// Limits, stopping and transactions, on any engine that keeps a session.
    async fn round_trip(db: Arc<Database>, long: &str) {
        let s = QuerySession::new(db.clone());
        for q in [
            "DROP TABLE IF EXISTS tr_session",
            "CREATE TABLE tr_session (id INTEGER PRIMARY KEY)",
            "INSERT INTO tr_session VALUES (1), (2), (3), (4), (5)",
        ] {
            one(&s, q, &max(2)).await.unwrap();
        }
        let q = "SELECT id FROM tr_session ORDER BY id";
        let r = one(&s, q, &max(2)).await.unwrap();
        assert_eq!((r.rows.len(), r.truncated), (2, true));
        let r = one(&s, q, &max(5)).await.unwrap();
        assert_eq!((r.rows.len(), r.truncated), (5, false));
        // With its own LIMIT the query is sent as it is, and still capped.
        let r = one(&s, &format!("{q} LIMIT 4"), &max(3)).await.unwrap();
        assert_eq!((r.rows.len(), r.truncated), (3, true));

        // One transaction over several runs.
        let all = RunOptions::default();
        one(&s, "BEGIN", &all).await.unwrap();
        assert!(s.in_transaction());
        one(&s, "DELETE FROM tr_session", &all).await.unwrap();
        one(&s, "ROLLBACK", &all).await.unwrap();
        assert!(!s.in_transaction());
        let r = one(&s, "SELECT count(*) FROM tr_session", &all).await;
        assert_eq!(r.unwrap().cell(0, 0), Some("5"));

        assert_eq!(stops(&s, long).await.unwrap_err(), STOPPED);
        // The session goes on, and nothing after a stop runs.
        let r = one(&s, "SELECT 7", &all).await.unwrap();
        assert_eq!(r.cell(0, 0), Some("7"));
        let opts = RunOptions::default();
        opts.cancel.cancel();
        let r = one(&s, "DROP TABLE tr_session", &opts).await;
        assert_eq!(r.unwrap_err(), STOPPED);
        one(&s, "DROP TABLE tr_session", &all).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sqlite() {
        let db = Database::connect(&cfg(Engine::Sqlite, ":memory:"))
            .await
            .unwrap();
        round_trip(db, SERIES).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn duckdb() {
        let db = Database::connect(&cfg(Engine::DuckDb, ":memory:"))
            .await
            .unwrap();
        round_trip(
            db,
            "SELECT count(*) FROM range(10000000) a, range(1000000) b WHERE a.range + b.range = 3",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn postgres() {
        let Some(c) = server("TABLERUSTIN_TEST_PG", Engine::Postgres) else {
            return;
        };
        let db = Database::connect(&c).await.unwrap();
        round_trip(db.clone(), "SELECT pg_sleep(30)").await;
        // Tabs do not see each other's settings or transactions.
        let all = RunOptions::default();
        let (a, b) = (QuerySession::new(db.clone()), QuerySession::new(db.clone()));
        one(&a, "SET application_name = 'tab a'", &all)
            .await
            .unwrap();
        one(&a, "BEGIN", &all).await.unwrap();
        let show = "SELECT current_setting('application_name')";
        assert_eq!(one(&a, show, &all).await.unwrap().cell(0, 0), Some("tab a"));
        assert_eq!(
            one(&b, show, &all).await.unwrap().cell(0, 0),
            Some("TableRustin")
        );
        // Stopping keeps the rows that had arrived.
        let r = stops(
            &b,
            "SELECT i, pg_sleep(0.01), repeat('x', 5000) FROM generate_series(1, 100000) i",
        )
        .await
        .unwrap();
        assert!(r.truncated && !r.rows.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mysql() {
        let Some(c) = server("TABLERUSTIN_TEST_MYSQL", Engine::MySql) else {
            return;
        };
        let db = Database::connect(&c).await.unwrap();
        round_trip(
            db,
            "SELECT count(*) FROM tr_session a, tr_session b, tr_session c, tr_session d, \
             tr_session e, tr_session f, tr_session g, tr_session h, tr_session i, tr_session j, \
             tr_session k, tr_session l, tr_session m, tr_session n WHERE a.id + b.id + c.id + \
             d.id + e.id + f.id + g.id + h.id + i.id + j.id + k.id + l.id + m.id + n.id = -1",
        )
        .await;
    }

    /// The server refuses writes even when they are not recognised.
    async fn refuses_writes(mut c: ConnectionConfig, write: &str) {
        c.safe_mode = SafeMode::ReadOnly;
        let db = Database::connect(&c).await.unwrap();
        assert!(db.run(write).await.is_err(), "pool: {:?}", c.engine());
        let s = QuerySession::new(db);
        let all = RunOptions::default();
        assert!(one(&s, write, &all).await.is_err(), "tab: {:?}", c.engine());
        assert!(one(&s, "SELECT 1", &all).await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn read_only_connections() {
        let dir = tempfile::tempdir().unwrap();
        for engine in [Engine::Sqlite, Engine::DuckDb] {
            let path = dir.path().join(format!("{engine:?}.db"));
            let c = cfg(engine, path.to_str().unwrap());
            let mut missing = c.clone();
            missing.safe_mode = SafeMode::ReadOnly;
            assert!(Database::connect(&missing).await.is_err());
            assert!(!path.exists());
            let db = Database::connect(&c).await.unwrap();
            db.run("CREATE TABLE t (id INTEGER)").await.unwrap();
            db.close().await;
            drop(db);
            refuses_writes(c, "INSERT INTO t VALUES (1)").await;
        }
        for (var, engine) in [
            ("TABLERUSTIN_TEST_PG", Engine::Postgres),
            ("TABLERUSTIN_TEST_MYSQL", Engine::MySql),
        ] {
            if let Some(c) = server(var, engine) {
                refuses_writes(c, "CREATE TABLE tr_ro (id INTEGER)").await;
            }
        }
        if let Some(c) = server("TABLERUSTIN_TEST_CLICKHOUSE", Engine::ClickHouse) {
            refuses_writes(c, "CREATE TABLE tr_ro (id Int32) ENGINE = Memory").await;
        }
    }

    /// Needs servers with TLS: `TABLERUSTIN_TEST_TLS_CA` names their CA file,
    /// and their certificates are for `localhost`.
    #[tokio::test(flavor = "multi_thread")]
    async fn ssl_modes() {
        crate::init_tls();
        for (var, engine) in [
            ("TABLERUSTIN_TEST_PG", Engine::Postgres),
            ("TABLERUSTIN_TEST_MYSQL", Engine::MySql),
        ] {
            let Some(mut c) = server(var, engine) else {
                continue;
            };
            c.ssl_mode = SslMode::Disable;
            assert!(Database::connect(&c).await.is_ok());
            let Ok(ca) = std::env::var("TABLERUSTIN_TEST_TLS_CA") else {
                // Without TLS on the server, Prefer connects and Require fails.
                c.ssl_mode = SslMode::Prefer;
                assert!(Database::connect(&c).await.is_ok());
                c.ssl_mode = SslMode::Require;
                assert!(Database::connect(&c).await.is_err());
                continue;
            };
            let mut check = |mode, ca: &str, host: &str| {
                (c.ssl_mode, c.ssl_ca, c.host) = (mode, ca.into(), host.into());
                let c = c.clone();
                async move { Database::connect(&c).await.is_ok() }
            };
            assert!(check(SslMode::Require, "", "127.0.0.1").await);
            assert!(!check(SslMode::VerifyCa, "", "localhost").await);
            assert!(check(SslMode::VerifyCa, &ca, "127.0.0.1").await);
            assert!(check(SslMode::VerifyFull, &ca, "localhost").await);
            assert!(!check(SslMode::VerifyFull, &ca, "127.0.0.1").await);
        }
    }
}
