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
use crate::explain::{self, Plan};
use crate::source::{self, Source};
use crate::sql::{self, TableRef};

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
                if opts.cancel.is_cancelled() {
                    return self.none_ran(statements);
                }
                // Taken in a task of its own, which a stop leaves alone: a
                // connection that is dropped while the pool checks it is
                // closed, and an in-memory database goes with it.
                let pool = pool.clone();
                let taken = tokio::spawn(async move { pool.acquire().await });
                let conn = tokio::select! {
                    c = taken => c.map_err(|e| e.to_string()),
                    _ = opts.cancel.cancelled() => return self.none_ran(statements),
                };
                let mut conn = match conn.and_then(|c| c.map_err(|e| e.to_string())) {
                    Ok(c) => c,
                    Err(e) => {
                        return vec![StatementOutcome {
                            sql: String::new(),
                            result: Err(e),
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

    /// The table a result comes from, if `sql` reads just one and its rows
    /// show that table's own. Names are looked up on this tab's connection:
    /// `SET search_path`, `USE` and temporary tables may give them another
    /// meaning than they have elsewhere.
    pub async fn source(&self, sql: &str, result: &[String]) -> anyhow::Result<Option<Source>> {
        let kind = self.db.kind;
        let Some(query) = source::single_table(kind, sql) else {
            return Ok(None);
        };
        let name = query.table.folded(kind);
        let schema = query.schema.as_ref().map(|s| s.folded(kind));
        let text = |v: &str| sql::quote_literal(kind, Some(v));
        let written = TableRef {
            schema: schema.clone(),
            name: name.clone(),
        }
        .qualified(kind);
        let table = match kind {
            DbKind::Postgres => {
                // Edits write keys back as they are shown, so dates must
                // look the way other connections read them.
                let rs = self
                    .ask(format!(
                        "SELECT n.nspname, c.relname, current_setting('DateStyle') \
                         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE c.oid = to_regclass({}) AND c.relkind IN ('r', 'p') \
                         AND c.relpersistence <> 't'",
                        text(&written)
                    ))
                    .await?;
                match (rs.cell(0, 0), rs.cell(0, 1), rs.cell(0, 2)) {
                    (Some(s), Some(t), Some(style)) if style.starts_with("ISO") => {
                        TableRef::new(Some(s), t)
                    }
                    _ => return Ok(None),
                }
            }
            DbKind::MySql => {
                let here = self.ask("SELECT DATABASE()".into()).await?;
                let usual = self.db.run("SELECT DATABASE()").await?;
                let db = usual.cell(0, 0);
                if db.is_none()
                    || here.cell(0, 0) != db
                    || schema.as_deref().is_some_and(|s| Some(s) != db)
                {
                    return Ok(None);
                }
                let made = self.ask(format!("SHOW CREATE TABLE {written}")).await?;
                if !made
                    .cell(0, 1)
                    .is_some_and(|c| c.to_ascii_uppercase().starts_with("CREATE TABLE"))
                {
                    return Ok(None);
                }
                TableRef::new(None, &name)
            }
            DbKind::Sqlite => {
                let main = schema
                    .as_deref()
                    .is_none_or(|s| s.eq_ignore_ascii_case("main"));
                if !main {
                    return Ok(None);
                }
                // A temporary table hides one of the same name. Engines
                // reached over HTTP keep none.
                if matches!(self.db.pool, Pool::Sqlite(_)) {
                    let temp = self
                        .ask(format!(
                            "SELECT 1 FROM sqlite_temp_master WHERE lower(name) = lower({})",
                            text(&name)
                        ))
                        .await?;
                    if !temp.rows.is_empty() {
                        return Ok(None);
                    }
                }
                // The name as it was created, which foreign keys use.
                let rs = self
                    .ask(format!(
                        "SELECT name FROM sqlite_master WHERE type = 'table' \
                         AND lower(name) = lower({})",
                        text(&name)
                    ))
                    .await?;
                match rs.cell(0, 0) {
                    Some(n) => TableRef::new(None, n),
                    None => return Ok(None),
                }
            }
            DbKind::DuckDb => {
                let rs = self
                    .ask(format!(
                        "SELECT schema_name, table_name, temporary, schema_name = current_schema() \
                         FROM duckdb_tables() WHERE lower(table_name) = lower({}) \
                         AND (temporary OR database_name = current_database())",
                        text(&name)
                    ))
                    .await?;
                let yes = |r: usize, c: usize| matches!(rs.cell(r, c), Some("true" | "t" | "1"));
                if (0..rs.rows.len()).any(|r| yes(r, 2)) {
                    return Ok(None);
                }
                let found = (0..rs.rows.len()).find(|&r| match &schema {
                    Some(s) => rs.cell(r, 0).is_some_and(|x| x.eq_ignore_ascii_case(s)),
                    None => yes(r, 3),
                });
                match found.and_then(|r| rs.cell(r, 0).zip(rs.cell(r, 1))) {
                    Some((s, t)) => TableRef::new(Some(s), t),
                    None => return Ok(None),
                }
            }
            DbKind::MsSql => {
                let id = format!("OBJECT_ID({}, N'U')", text(&written));
                let rs = self
                    .ask(format!(
                        "SELECT OBJECT_SCHEMA_NAME({id}), OBJECT_NAME({id})"
                    ))
                    .await?;
                match (rs.cell(0, 0), rs.cell(0, 1)) {
                    (Some(s), Some(t)) => TableRef::new(Some(s), t),
                    _ => return Ok(None),
                }
            }
            DbKind::ClickHouse | DbKind::Snowflake | DbKind::Redis | DbKind::MongoDb => {
                return Ok(None)
            }
        };
        let columns = self.db.columns(&table).await?;
        Ok(query.map(kind, &columns, result).map(|map| Source {
            table,
            columns,
            map,
        }))
    }

    /// The plan of one statement. With `analyze` it is also run, which is
    /// refused for statements that write.
    pub async fn explain(
        &self,
        stmt: &str,
        analyze: bool,
        cancel: Arc<Cancel>,
    ) -> Result<Plan, String> {
        let kind = self.db.kind;
        let mariadb = analyze
            && kind == DbKind::MySql
            && self
                .ask("SELECT VERSION()".into())
                .await
                .is_ok_and(|v| v.cell(0, 0).is_some_and(|v| v.contains("MariaDB")));
        let query = explain::explain_sql(kind, self.db.engine, mariadb, stmt, analyze)?;
        let opts = RunOptions {
            max_rows: usize::MAX,
            cancel,
        };
        match self.run(vec![query], &opts).await.pop() {
            Some(o) => explain::parse(kind, &o.result?, analyze),
            None => Err("The server returned no plan.".into()),
        }
    }

    /// Runs one statement of our own on the tab's connection.
    async fn ask(&self, sql: String) -> anyhow::Result<ResultSet> {
        match self.run(vec![sql], &RunOptions::default()).await.pop() {
            Some(o) => o.result.map_err(anyhow::Error::msg),
            None => Ok(ResultSet::default()),
        }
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

    /// The table behind a result, and an edit made through it.
    async fn sources(db: Arc<Database>, schema: Option<&str>) {
        use crate::sql::{edit_sql, RowEdit};
        let s = QuerySession::new(db.clone());
        let opts = RunOptions::default();
        for q in [
            "DROP TABLE IF EXISTS tr_source",
            "CREATE TABLE tr_source (id INTEGER PRIMARY KEY, name VARCHAR(20))",
            "INSERT INTO tr_source VALUES (1, 'a'), (2, 'b')",
        ] {
            one(&s, q, &opts).await.unwrap();
        }
        let find = |q: &'static str| {
            let (s, opts) = (&s, &opts);
            async move {
                let rs = one(s, q, opts).await.unwrap();
                let source = s.source(q, &rs.columns).await.unwrap();
                (rs, source)
            }
        };
        let (rs, src) =
            find("SELECT upper(name) AS up, name AS n, id FROM tr_source x WHERE id = 2").await;
        let src = src.expect("one table");
        assert_eq!(src.table, TableRef::new(schema, "tr_source"));
        assert_eq!(src.map, [None, Some(1), Some(0)]);
        assert_eq!(src.key(), Ok(vec![2]));
        let edit = RowEdit::Update {
            key: vec![("id".into(), rs.rows[0][2].clone())],
            changes: vec![("name".into(), Some("it's \\ new".into()))],
        };
        db.run_transaction(vec![edit_sql(db.kind, &src.table, &edit)])
            .await
            .unwrap();
        let (rs, src) = find("SELECT name FROM tr_source ORDER BY id").await;
        assert_eq!(rs.rows[0][0].as_deref(), Some("a"));
        assert_eq!(rs.rows[1][0].as_deref(), Some("it's \\ new"));
        assert!(src.unwrap().key().is_err(), "the key is not shown");
        assert!(find("SELECT a.* FROM tr_source a, tr_source b")
            .await
            .1
            .is_none());

        // A temporary table of the same name hides the real one.
        one(
            &s,
            "CREATE TEMPORARY TABLE tr_source (id INTEGER PRIMARY KEY, name VARCHAR(20))",
            &opts,
        )
        .await
        .unwrap();
        assert!(find("SELECT * FROM tr_source").await.1.is_none());
        let drop = match db.kind {
            DbKind::MySql => "DROP TEMPORARY TABLE tr_source",
            DbKind::Postgres => "DROP TABLE pg_temp.tr_source",
            _ => "DROP TABLE temp.tr_source",
        };
        one(&s, drop, &opts).await.unwrap();
        assert!(find("SELECT * FROM tr_source").await.1.is_some());
        one(&s, "DROP TABLE tr_source", &opts).await.unwrap();
    }

    /// Real plans: every engine's output must read as a tree that names the
    /// table, and a write must not run.
    async fn plans(db: Arc<Database>) {
        let s = QuerySession::new(db.clone());
        let opts = RunOptions::default();
        let memory = if db.kind == DbKind::ClickHouse {
            "ENGINE = MergeTree ORDER BY id"
        } else {
            ""
        };
        one(&s, "DROP TABLE IF EXISTS tr_plan", &opts)
            .await
            .unwrap();
        one(
            &s,
            &format!("CREATE TABLE tr_plan (id INTEGER, name VARCHAR(20)) {memory}"),
            &opts,
        )
        .await
        .unwrap();
        one(
            &s,
            "INSERT INTO tr_plan VALUES (1, 'a'), (2, 'b'), (3, 'b')",
            &opts,
        )
        .await
        .unwrap();
        let q = "SELECT a.name, count(*) FROM tr_plan a JOIN tr_plan b ON a.name = b.name \
                 WHERE a.id > 1 GROUP BY a.name ORDER BY a.name";
        fn all(n: &explain::Node) -> Vec<&explain::Node> {
            let mut v = vec![n];
            v.extend(n.children.iter().flat_map(all));
            v
        }
        for analyze in [false, true] {
            if analyze && !explain::can_analyze(db.kind) {
                assert!(s.explain(q, true, Arc::default()).await.is_err());
                continue;
            }
            let plan = s.explain(q, analyze, Arc::default()).await.unwrap();
            let nodes: Vec<_> = plan.roots.iter().flat_map(all).collect();
            let seen = format!("{nodes:?}");
            // Shown with --nocapture, to read real plans by eye.
            println!("{:?} analyze={analyze}\n{plan:#?}", db.kind);
            assert!(nodes.len() >= 3, "{seen}");
            assert!(
                seen.contains("tr_plan") || seen.contains("SCAN a") || seen.contains(" on a\""),
                "{seen}"
            );
            if analyze {
                assert!(plan.by_time(), "{seen}");
                assert!(nodes.iter().any(|n| n.actual_rows.is_some()), "{seen}");
                let sum: f64 = nodes.iter().filter_map(|n| plan.share(n)).sum();
                assert!((sum - 1.0).abs() < 0.01, "{sum}");
            }
        }
        let write = "DELETE FROM tr_plan WHERE id = 1";
        assert!(s.explain(write, true, Arc::default()).await.is_err());
        if db.kind != DbKind::ClickHouse {
            s.explain(write, false, Arc::default()).await.unwrap();
        }
        let left = one(&s, "SELECT count(*) FROM tr_plan", &opts)
            .await
            .unwrap();
        assert_eq!(left.cell(0, 0), Some("3"));
        one(&s, "DROP TABLE tr_plan", &opts).await.unwrap();
    }

    #[tokio::test]
    async fn plans_embedded() {
        for engine in [Engine::Sqlite, Engine::DuckDb] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db").display().to_string();
            plans(Database::connect(&cfg(engine, &path)).await.unwrap()).await;
        }
    }

    #[tokio::test]
    async fn plans_servers() {
        crate::init_tls();
        for (var, engine) in [
            ("TABLERUSTIN_TEST_PG", Engine::Postgres),
            ("TABLERUSTIN_TEST_MYSQL", Engine::MySql),
            ("TABLERUSTIN_TEST_CLICKHOUSE", Engine::ClickHouse),
        ] {
            if let Some(c) = server(var, engine) {
                plans(Database::connect(&c).await.unwrap()).await;
            }
        }
    }

    #[tokio::test]
    async fn sources_embedded() {
        for (engine, schema) in [(Engine::Sqlite, None), (Engine::DuckDb, Some("main"))] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.db").display().to_string();
            let db = Database::connect(&cfg(engine, &path)).await.unwrap();
            sources(db, schema).await;
        }
    }

    #[tokio::test]
    async fn sources_servers() {
        crate::init_tls();
        if let Some(c) = server("TABLERUSTIN_TEST_PG", Engine::Postgres) {
            let db = Database::connect(&c).await.unwrap();
            sources(db.clone(), Some("public")).await;
            // The same name can mean another table in this tab.
            let s = QuerySession::new(db);
            let opts = RunOptions::default();
            for q in [
                "DROP SCHEMA IF EXISTS tr_other CASCADE",
                "CREATE SCHEMA tr_other",
                "CREATE TABLE tr_other.tr_path (id INTEGER PRIMARY KEY)",
                "SET search_path = tr_other",
            ] {
                one(&s, q, &opts).await.unwrap();
            }
            let q = "SELECT * FROM tr_path";
            let src = s.source(q, &["id".into()]).await.unwrap().unwrap();
            assert_eq!(src.table, TableRef::new(Some("tr_other"), "tr_path"));
            one(&s, "SET datestyle = 'German'", &opts).await.unwrap();
            assert!(s.source(q, &["id".into()]).await.unwrap().is_none());
            one(&s, "DROP SCHEMA tr_other CASCADE", &opts)
                .await
                .unwrap();
        }
        if let Some(c) = server("TABLERUSTIN_TEST_MYSQL", Engine::MySql) {
            let db = Database::connect(&c).await.unwrap();
            sources(db.clone(), None).await;
            let s = QuerySession::new(db);
            let opts = RunOptions::default();
            one(&s, "USE information_schema", &opts).await.unwrap();
            let src = s.source("SELECT * FROM tables", &["x".into()]).await;
            assert!(src.unwrap().is_none());
        }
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

    /// Stopping while the connection is being taken must not close it.
    #[tokio::test(flavor = "multi_thread")]
    async fn sqlite_stop_keeps_the_connection() {
        let db = Database::connect(&cfg(Engine::Sqlite, ":memory:"))
            .await
            .unwrap();
        db.run("CREATE TABLE kept (id INTEGER)").await.unwrap();
        let s = QuerySession::new(db);
        for i in 0..300 {
            let opts = RunOptions::default();
            let cancel = opts.cancel.clone();
            if i % 3 == 0 {
                cancel.cancel();
            }
            let stop = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_micros(i)).await;
                cancel.cancel();
            });
            let _ = one(&s, "SELECT 1", &opts).await;
            stop.await.unwrap();
        }
        let r = one(&s, "SELECT count(*) FROM kept", &RunOptions::default()).await;
        assert_eq!(r.unwrap().cell(0, 0), Some("0"));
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
                // Prefer connects either way, Require only with TLS.
                c.ssl_mode = SslMode::Prefer;
                let db = Database::connect(&c).await.unwrap();
                let tls = db.encrypted.expect("Prefer knows what it became");
                c.ssl_mode = SslMode::Require;
                assert_eq!(Database::connect(&c).await.is_ok(), tls);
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
