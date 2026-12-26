//! Microsoft SQL Server (and Azure SQL) over TDS, with tiberius.
//!
//! One connection, behind an async mutex: a TDS connection runs one
//! request at a time, and session state such as `SET IDENTITY_INSERT` or
//! an open transaction must stay on the connection that set it. Values
//! are turned into the text SQL Server itself would print, so the grid
//! can write them back as string literals.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::TryStreamExt;
use tiberius::{AuthMethod, Client, ColumnData, Config, FromSql, QueryItem};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::db::{error_text, ResultSet, StatementOutcome};
use crate::session::{Cancel, STOPPED};
use crate::sql::{quote_literal, Cell};

type Conn = Client<Compat<TcpStream>>;

/// A column's type as written in CREATE TABLE, from `sys.columns c`
/// joined to `sys.types t`.
pub const TYPE_SQL: &str = "CASE WHEN t.name IN ('varchar', 'char', 'varbinary', 'binary') \
    THEN t.name + '(' + IIF(c.max_length = -1, 'max', CAST(c.max_length AS varchar(10))) + ')' \
    WHEN t.name IN ('nvarchar', 'nchar') \
    THEN t.name + '(' + IIF(c.max_length = -1, 'max', CAST(c.max_length / 2 AS varchar(10))) + ')' \
    WHEN t.name IN ('decimal', 'numeric') \
    THEN t.name + '(' + CAST(c.precision AS varchar(10)) + ', ' + CAST(c.scale AS varchar(10)) + ')' \
    WHEN t.name IN ('datetime2', 'time', 'datetimeoffset') AND c.scale <> 7 \
    THEN t.name + '(' + CAST(c.scale AS varchar(10)) + ')' \
    ELSE t.name END";

#[derive(Clone)]
pub struct MsSql {
    conn: Arc<Mutex<Conn>>,
    /// To connect again when a stopped statement leaves no way back.
    config: Config,
}

/// Where and how to log in.
pub struct Login<'a> {
    pub host: &'a str,
    pub port: u16,
    pub user: &'a str,
    pub password: &'a str,
    pub database: &'a str,
    pub trust_cert: bool,
}

impl MsSql {
    pub async fn connect(login: &Login<'_>) -> Result<Self> {
        let mut config = Config::new();
        config.host(login.host);
        config.port(login.port);
        config.authentication(AuthMethod::sql_server(login.user, login.password));
        config.application_name("TableRustin");
        if !login.database.trim().is_empty() {
            config.database(login.database.trim());
        }
        if login.trust_cert {
            config.trust_cert();
        }
        let conn = tokio::time::timeout(Duration::from_secs(15), open(config.clone()))
            .await
            .map_err(|_| anyhow!("timed out connecting to {}:{}", login.host, login.port))??;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            config,
        })
    }

    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        let mut c = self.conn.lock().await;
        run_on(&mut c, sql).await
    }

    /// Streams rows to `f` as the server sends them; values are text.
    pub async fn for_each_row<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[Cell]) -> Result<()> + Send,
    {
        self.stream(sql, |cols, row| {
            let cells: Vec<Cell> = row.iter().map(text).collect();
            f(cols, &cells)
        })
        .await
    }

    /// Like [`MsSql::for_each_row`], with each value as an SQL literal.
    pub async fn for_each_row_literal<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[String]) -> Result<()> + Send,
    {
        self.stream(sql, |cols, row| {
            let lits: Vec<String> = row.iter().map(literal).collect();
            f(cols, &lits)
        })
        .await
    }

    async fn stream<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[ColumnData<'static>]) -> Result<()> + Send,
    {
        let mut c = self.conn.lock().await;
        let mut stream = c.simple_query(sql).await?;
        let mut columns: Option<Vec<String>> = None;
        let mut failed = None;
        // The stream must be read to its end before the connection can
        // take another request, even after `f` fails.
        while let Some(item) = stream.try_next().await? {
            match item {
                QueryItem::Metadata(m) if columns.is_none() => {
                    columns = Some(m.columns().iter().map(|c| c.name().to_string()).collect());
                }
                QueryItem::Metadata(_) => {}
                QueryItem::Row(row) if failed.is_none() && row.result_index() == 0 => {
                    let cols = columns.get_or_insert_with(Vec::new);
                    let data: Vec<ColumnData<'static>> = row.into_iter().collect();
                    if let Err(e) = f(cols, &data) {
                        failed = Some(e);
                    }
                }
                QueryItem::Row(_) => {}
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(columns.unwrap_or_default()),
        }
    }

    pub async fn run_script(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        let mut c = self.conn.lock().await;
        let mut out = Vec::new();
        for sql in statements {
            let result = run_on(&mut c, &sql).await.map_err(|e| error_text(&e));
            let failed = result.is_err();
            out.push(StatementOutcome { sql, result });
            if failed {
                break;
            }
        }
        out
    }

    /// Like [`MsSql::run_script`], keeping at most `max` rows of each result
    /// and stopping when `cancel` says so. Also returns whether the
    /// connection, and with it any open transaction, had to be replaced.
    pub async fn run_limited(
        &self,
        statements: Vec<String>,
        max: usize,
        cancel: &Cancel,
    ) -> (Vec<StatementOutcome>, bool) {
        let mut out = Vec::new();
        let mut lost = false;
        let mut conn = tokio::select! {
            c = self.conn.lock() => Some(c),
            _ = cancel.cancelled() => None,
        };
        for sql in statements {
            let result = match conn.as_deref_mut() {
                Some(c) if !cancel.is_cancelled() => {
                    let done = tokio::select! {
                        r = run_on_max(c, &sql, max) => Some(r),
                        _ = cancel.cancelled() => None,
                    };
                    match done {
                        Some(r) => r.map_err(|e| error_text(&e)),
                        None => match self.stop(c).await {
                            Ok(replaced) => {
                                lost = replaced;
                                Err(STOPPED.to_string())
                            }
                            Err(e) => {
                                lost = true;
                                Err(format!(
                                    "Stopped, but the connection was lost: {}. Reconnect to go on.",
                                    error_text(&e)
                                ))
                            }
                        },
                    }
                }
                _ => Err(STOPPED.to_string()),
            };
            let failed = result.is_err();
            out.push(StatementOutcome { sql, result });
            if failed {
                break;
            }
        }
        (out, lost)
    }

    /// Has the server stop the running statement. If it does not answer,
    /// opens a new connection instead and returns true.
    async fn stop(&self, conn: &mut Conn) -> Result<bool> {
        let wait = Duration::from_secs(5);
        if let Ok(Ok(())) = tokio::time::timeout(wait, conn.cancel_query()).await {
            return Ok(false);
        }
        *conn = tokio::time::timeout(Duration::from_secs(15), open(self.config.clone()))
            .await
            .map_err(|_| anyhow!("timed out connecting again"))??;
        Ok(true)
    }

    pub async fn run_transaction(&self, statements: Vec<String>, must_match: bool) -> Result<u64> {
        let mut c = self.conn.lock().await;
        run_on(&mut c, "BEGIN TRANSACTION").await?;
        let mut affected = 0;
        for sql in statements {
            let result = run_on(&mut c, &sql).await;
            match result.and_then(|r| crate::db::check_match(must_match, &sql, r)) {
                Ok(r) => affected += r.rows_affected,
                Err(e) => {
                    // Some errors end the transaction themselves.
                    let _ = run_on(&mut c, "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await;
                    bail!(
                        "{}\n\nWhile running: {}\n\nNothing was changed.",
                        error_text(&e),
                        crate::sql::excerpt(&sql)
                    );
                }
            }
        }
        run_on(&mut c, "COMMIT TRANSACTION").await?;
        Ok(affected)
    }

    pub async fn close(&self) {
        // Dropping the last handle closes the socket; nothing to flush.
    }
}

async fn open(config: Config) -> Result<Conn> {
    let tcp = TcpStream::connect(config.get_addr())
        .await
        .with_context(|| format!("could not reach {}", config.get_addr()))?;
    tcp.set_nodelay(true)?;
    match Client::connect(config.clone(), tcp.compat_write()).await {
        Ok(c) => Ok(c),
        // Azure SQL may send the client on to another server.
        Err(tiberius::error::Error::Routing { host, port }) => {
            let mut config = config;
            config.host(&host);
            config.port(port);
            let tcp = TcpStream::connect(config.get_addr()).await?;
            tcp.set_nodelay(true)?;
            Ok(Client::connect(config, tcp.compat_write()).await?)
        }
        Err(e) => Err(login_error(e)),
    }
}

/// Explains the errors people hit first.
fn login_error(e: tiberius::error::Error) -> anyhow::Error {
    let text = e.to_string();
    if text.contains("certificate") {
        // tiberius explains its own API here; keep only the reason.
        let reason = text
            .split_once("handshake: ")
            .map(|(_, r)| r.split(". ").next().unwrap_or(r))
            .unwrap_or("not trusted");
        // e.g. Other(OtherError(UnsupportedCertVersion))
        let code = reason
            .rsplit('(')
            .next()
            .unwrap_or(reason)
            .trim_end_matches(')');
        let reason = match code {
            "UnsupportedCertVersion" => "an old-style self-signed certificate",
            "UnknownIssuer" => "not signed by an authority this computer trusts",
            "NotValidForName" => "issued for another host name",
            "Expired" => "expired",
            _ => reason,
        };
        return anyhow!(
            "The server's certificate was not accepted ({reason}).\n\nIf the server only has \
             its own self-signed certificate, turn on \"Trust server certificate\"."
        );
    }
    anyhow!(e)
}

/// Whether a statement only changes rows, so `execute` can report how
/// many. Everything else goes through a plain batch, which keeps session
/// settings and can return rows.
fn is_plain_dml(sql: &str) -> bool {
    let first = crate::sql::first_keyword(sql);
    if !matches!(first.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
        return false;
    }
    let upper = crate::sql::strip_comments(sql).to_ascii_uppercase();
    !upper.contains("OUTPUT")
}

async fn run_on(c: &mut Conn, sql: &str) -> Result<ResultSet> {
    run_on_max(c, sql, usize::MAX).await
}

/// Runs a statement, keeping at most `max` rows; the rest are read (so that
/// the statement finishes) and dropped.
async fn run_on_max(c: &mut Conn, sql: &str, max: usize) -> Result<ResultSet> {
    let started = Instant::now();
    let mut out = ResultSet::default();
    if is_plain_dml(sql) {
        let r = c.execute(sql, &[]).await?;
        out.rows_affected = r.total();
        out.elapsed = started.elapsed();
        return Ok(out);
    }
    let mut stream = c.simple_query(sql).await?;
    // Only the first result set is shown; the rest are read and dropped.
    while let Some(item) = stream.try_next().await? {
        match item {
            QueryItem::Metadata(m) if m.result_index() == 0 => {
                out.returned_rows = true;
                out.columns = m.columns().iter().map(|c| c.name().to_string()).collect();
                let bytes = |c: &tiberius::Column| {
                    use tiberius::ColumnType as T;
                    matches!(c.column_type(), T::BigVarBin | T::BigBinary | T::Image)
                };
                out.binary = (0..m.columns().len())
                    .filter(|&i| bytes(&m.columns()[i]))
                    .collect();
            }
            QueryItem::Row(row) if row.result_index() == 0 => {
                if out.rows.len() >= max {
                    out.truncated = true;
                    continue;
                }
                out.rows.push(row.into_iter().map(|v| text(&v)).collect());
            }
            _ => {}
        }
    }
    out.elapsed = started.elapsed();
    Ok(out)
}

/// Fractional seconds with up to seven digits, as datetime2 keeps them.
fn fraction(nanos: u32, digits: usize) -> String {
    if nanos == 0 {
        return String::new();
    }
    let s = format!("{nanos:09}");
    let s = s[..digits.min(9)].trim_end_matches('0');
    if s.is_empty() {
        String::new()
    } else {
        format!(".{s}")
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02X}"));
    }
    s
}

/// The value as SQL Server would print it.
fn text(v: &ColumnData<'static>) -> Cell {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
    Some(match v {
        ColumnData::U8(n) => n.as_ref()?.to_string(),
        ColumnData::I16(n) => n.as_ref()?.to_string(),
        ColumnData::I32(n) => n.as_ref()?.to_string(),
        ColumnData::I64(n) => n.as_ref()?.to_string(),
        ColumnData::F32(n) => n.as_ref()?.to_string(),
        ColumnData::F64(n) => n.as_ref()?.to_string(),
        ColumnData::Bit(b) => (if (*b)? { "1" } else { "0" }).to_string(),
        ColumnData::String(s) => s.as_ref()?.to_string(),
        ColumnData::Guid(g) => g.as_ref()?.to_string().to_uppercase(),
        ColumnData::Binary(b) => hex(b.as_ref()?),
        ColumnData::Numeric(n) => n.as_ref()?.to_string(),
        ColumnData::Xml(x) => x.as_ref()?.to_string(),
        ColumnData::DateTime(_) => {
            let t = NaiveDateTime::from_sql(v).ok()??;
            // datetime keeps milliseconds (in steps of 1/300 s).
            format!(
                "{}{}",
                t.format("%Y-%m-%d %H:%M:%S"),
                fraction(t.nanosecond(), 3)
            )
        }
        ColumnData::SmallDateTime(_) => NaiveDateTime::from_sql(v)
            .ok()??
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        ColumnData::DateTime2(_) => {
            let t = NaiveDateTime::from_sql(v).ok()??;
            format!(
                "{}{}",
                t.format("%Y-%m-%d %H:%M:%S"),
                fraction(t.nanosecond(), 7)
            )
        }
        ColumnData::Date(_) => NaiveDate::from_sql(v).ok()??.to_string(),
        ColumnData::Time(_) => {
            let t = NaiveTime::from_sql(v).ok()??;
            format!("{}{}", t.format("%H:%M:%S"), fraction(t.nanosecond(), 7))
        }
        ColumnData::DateTimeOffset(_) => {
            let t = DateTime::<FixedOffset>::from_sql(v).ok()??;
            format!(
                "{}{} {}",
                t.format("%Y-%m-%d %H:%M:%S"),
                fraction(t.nanosecond(), 7),
                t.format("%:z")
            )
        }
    })
}

/// The value as a literal that inserts back exactly.
fn literal(v: &ColumnData<'static>) -> String {
    let Some(t) = text(v) else {
        return "NULL".into();
    };
    match v {
        ColumnData::U8(_)
        | ColumnData::I16(_)
        | ColumnData::I32(_)
        | ColumnData::I64(_)
        | ColumnData::Bit(_)
        | ColumnData::Numeric(_)
        | ColumnData::Binary(_) => t,
        // Rust prints floats in the shortest form that reads back exactly.
        ColumnData::F32(_) | ColumnData::F64(_) => t,
        ColumnData::String(_) | ColumnData::Xml(_) => {
            quote_literal(crate::config::DbKind::MsSql, Some(&t))
        }
        // ISO 8601 with a T reads the same whatever the session's
        // language and date format.
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) => {
            format!("'{}'", t.replacen(' ', "T", 1))
        }
        _ => format!("'{t}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractions() {
        assert_eq!(fraction(0, 7), "");
        assert_eq!(fraction(123_000_000, 7), ".123");
        assert_eq!(fraction(3_333_333, 3), ".003");
        assert_eq!(fraction(123_456_700, 7), ".1234567");
        assert_eq!(fraction(100, 7), ".0000001");
    }

    #[test]
    fn dml_detection() {
        assert!(is_plain_dml("insert into t values (1)"));
        assert!(is_plain_dml("-- x\nUPDATE t SET a = 1"));
        assert!(!is_plain_dml("DELETE FROM t OUTPUT deleted.id"));
        assert!(!is_plain_dml("SELECT 1"));
        assert!(!is_plain_dml("SET IDENTITY_INSERT t ON"));
    }

    #[test]
    fn literals() {
        assert_eq!(literal(&ColumnData::I32(Some(5))), "5");
        assert_eq!(literal(&ColumnData::I32(None)), "NULL");
        assert_eq!(literal(&ColumnData::Bit(Some(true))), "1");
        assert_eq!(
            literal(&ColumnData::String(Some("it's".into()))),
            "N'it''s'"
        );
        assert_eq!(
            literal(&ColumnData::Binary(Some(vec![0, 255].into()))),
            "0x00FF"
        );
        assert_eq!(literal(&ColumnData::Binary(Some(vec![].into()))), "0x");
    }
}
