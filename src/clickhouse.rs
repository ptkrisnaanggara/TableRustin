//! ClickHouse over its HTTP interface.
//!
//! Each statement is one POST. Results come back as `TabSeparatedWithNames`,
//! which is ClickHouse's own text form for every type (arrays, maps,
//! tuples...), streamed line by line. For backups, rows are read in the
//! `Values` format instead, which gives literals that insert back exactly.
//!
//! ClickHouse has no transactions: a "transaction" here runs its
//! statements in order and stops at the first error.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;

use crate::db::{error_text, ResultSet, StatementOutcome};
use crate::sql::Cell;

pub struct ClickHouse {
    client: reqwest::Client,
    /// e.g. `http://127.0.0.1:8123/`
    url: String,
    user: String,
    password: String,
    database: String,
    /// Send every request with the server's read-only setting.
    read_only: bool,
}

impl ClickHouse {
    pub fn new(
        host: &str,
        port: u16,
        https: bool,
        user: &str,
        password: &str,
        database: &str,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent("TableRustin")
            .build()?;
        let scheme = if https { "https" } else { "http" };
        let host = host.trim();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        Ok(Self {
            client,
            url: format!("{scheme}://{host}:{port}/"),
            user: user.trim().to_string(),
            password: password.to_string(),
            database: database.trim().to_string(),
            read_only: false,
        })
    }

    /// Has the server refuse writes. A user that is already read-only may
    /// not change the setting, and does not need it.
    pub async fn make_read_only(&mut self) {
        self.read_only = true;
        if let Err(e) = self.run("SELECT 1").await {
            if e.to_string().contains("readonly") {
                self.read_only = false;
            }
        }
    }

    /// Sends one statement and returns the response, failed or not.
    async fn send(&self, sql: &str, format: &str) -> Result<reqwest::Response> {
        let sql = trim_statement(sql);
        let mut params: Vec<(&str, &str)> = vec![("default_format", format)];
        if !self.database.is_empty() {
            params.push(("database", &self.database));
        }
        if self.read_only {
            // 2: no writes, but settings in a query are still allowed.
            params.push(("readonly", "2"));
        }
        let mut req = self
            .client
            .post(&self.url)
            .query(&params)
            .body(sql.to_string());
        if !self.user.is_empty() {
            req = req.header("X-ClickHouse-User", &self.user);
        }
        if !self.password.is_empty() {
            req = req.header("X-ClickHouse-Key", &self.password);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("could not reach {}", self.url))?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let text = text.trim();
        if text.is_empty() {
            bail!("the server answered {status}");
        }
        Err(anyhow!(clean_error(text)))
    }

    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        let started = Instant::now();
        let mut out = ResultSet::default();
        let resp = self.send(sql, "TabSeparatedWithNames").await?;
        out.rows_affected = written_rows(&resp);
        let mut lines = Lines::new(resp);
        if let Some(header) = lines.next().await? {
            out.returned_rows = true;
            out.columns = names(&header);
            while let Some(line) = lines.next().await? {
                out.rows.push(parse_row(&line));
            }
            out.rows_affected = 0;
        }
        out.elapsed = started.elapsed();
        Ok(out)
    }

    /// Streams rows to `f` as they arrive; values are text.
    pub async fn for_each_row<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[Cell]) -> Result<()> + Send,
    {
        let resp = self.send(sql, "TabSeparatedWithNames").await?;
        let mut lines = Lines::new(resp);
        let Some(header) = lines.next().await? else {
            return Ok(Vec::new());
        };
        let columns = names(&header);
        while let Some(line) = lines.next().await? {
            f(&columns, &parse_row(&line))?;
        }
        Ok(columns)
    }

    /// Like [`ClickHouse::for_each_row`], with each value as a literal, as
    /// ClickHouse writes them in its `Values` format.
    pub async fn for_each_row_literal<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[String]) -> Result<()> + Send,
    {
        let body = trim_statement(sql);
        let columns = self
            .run(&format!("SELECT * FROM (\n{body}\n) LIMIT 0"))
            .await?
            .columns;
        let resp = self
            .send(&format!("{body}\nFORMAT Values"), "Values")
            .await?;
        let mut stream = resp.bytes_stream();
        let mut parser = ValuesParser::default();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("the server stopped sending rows")?;
            for row in parser.feed(&chunk) {
                f(&columns, &row)?;
            }
        }
        if !parser.is_idle() {
            bail!("the server's row data ended in the middle of a row");
        }
        Ok(columns)
    }

    pub async fn run_script(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        let mut out = Vec::new();
        for sql in statements {
            let result = self.run(&sql).await.map_err(|e| error_text(&e));
            let failed = result.is_err();
            out.push(StatementOutcome { sql, result });
            if failed {
                break;
            }
        }
        out
    }

    /// ClickHouse cannot roll back: runs the statements in order and stops
    /// at the first error, saying how many were applied.
    pub async fn run_transaction(&self, statements: Vec<String>) -> Result<u64> {
        let n = statements.len();
        let mut affected = 0;
        for (i, sql) in statements.into_iter().enumerate() {
            match self.run(&sql).await {
                Ok(r) => affected += r.rows_affected,
                Err(e) => {
                    let applied = match i {
                        0 => "Nothing was changed.".to_string(),
                        1 => "The statement before it was applied: ClickHouse has no transactions."
                            .to_string(),
                        _ => format!(
                            "The {i} statements before it were applied (of {n}): ClickHouse has no transactions."
                        ),
                    };
                    bail!(
                        "{}\n\nWhile running: {}\n\n{applied}",
                        error_text(&e),
                        crate::sql::excerpt(&sql)
                    );
                }
            }
        }
        Ok(affected)
    }
}

/// Without a trailing semicolon: one statement per request.
fn trim_statement(sql: &str) -> &str {
    let mut s = sql.trim();
    while let Some(rest) = s.strip_suffix(';') {
        s = rest.trim_end();
    }
    s
}

/// "Code: 60. DB::Exception: Unknown table ... (UNKNOWN_TABLE) (version ...)"
/// without the version.
fn clean_error(text: &str) -> String {
    let text = match text.rfind(" (version ") {
        Some(i) => &text[..i],
        None => text,
    };
    text.replace("DB::Exception: ", "").trim().to_string()
}

fn written_rows(resp: &reqwest::Response) -> u64 {
    resp.headers()
        .get("X-ClickHouse-Summary")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
        .and_then(|v| v["written_rows"].as_str()?.parse().ok())
        .unwrap_or(0)
}

/// Reads a response body one line at a time.
struct Lines {
    stream: futures_util::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>,
    buf: Vec<u8>,
    done: bool,
}

impl Lines {
    fn new(resp: reqwest::Response) -> Self {
        Self {
            stream: resp.bytes_stream().boxed(),
            buf: Vec::new(),
            done: false,
        }
    }

    async fn next(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=i).collect();
                line.pop();
                return Ok(Some(line));
            }
            if self.done {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(std::mem::take(&mut self.buf)));
            }
            match self.stream.next().await {
                Some(chunk) => self
                    .buf
                    .extend_from_slice(&chunk.context("the server stopped sending rows")?),
                None => self.done = true,
            }
        }
    }
}

fn parse_row(line: &[u8]) -> Vec<Cell> {
    line.split(|b| *b == b'\t')
        .map(|f| (f != b"\\N").then(|| text(&unescape(f))))
        .collect()
}

fn names(line: &[u8]) -> Vec<String> {
    parse_row(line)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

/// A String column may hold any bytes: those that are not UTF-8 are shown
/// in hex, as the other drivers show binary values.
fn text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let mut s = String::from("0x");
            for b in bytes {
                s.push_str(&format!("{b:02X}"));
            }
            s
        }
    }
}

/// Undoes TabSeparated escaping.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut bytes = field.iter();
    while let Some(&c) = bytes.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        match bytes.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b't') => out.push(b'\t'),
            Some(b'r') => out.push(b'\r'),
            Some(b'b') => out.push(8),
            Some(b'f') => out.push(12),
            Some(b'0') => out.push(0),
            Some(b'a') => out.push(7),
            Some(b'v') => out.push(11),
            Some(&other) => out.push(other),
            None => out.push(b'\\'),
        }
    }
    out
}

/// Splits `(1,'a',[1,2]),(2,'b',[])` into rows of literals, across chunk
/// boundaries.
#[derive(Default)]
struct ValuesParser {
    /// Bracket depth: 1 inside a row's parentheses.
    depth: usize,
    quote: Option<u8>,
    escaped: bool,
    field: Vec<u8>,
    row: Vec<String>,
}

impl ValuesParser {
    fn feed(&mut self, bytes: &[u8]) -> Vec<Vec<String>> {
        let mut rows = Vec::new();
        for &b in bytes {
            if let Some(q) = self.quote {
                self.field.push(b);
                if self.escaped {
                    self.escaped = false;
                } else if b == b'\\' {
                    self.escaped = true;
                } else if b == q {
                    self.quote = None;
                }
                continue;
            }
            match b {
                b'\'' | b'`' | b'"' if self.depth > 0 => {
                    self.quote = Some(b);
                    self.field.push(b);
                }
                b'(' if self.depth == 0 => self.depth = 1,
                b'(' | b'[' | b'{' => {
                    self.depth += 1;
                    self.field.push(b);
                }
                b')' if self.depth == 1 => {
                    self.depth = 0;
                    self.end_field();
                    rows.push(std::mem::take(&mut self.row));
                }
                b')' | b']' | b'}' => {
                    self.depth = self.depth.saturating_sub(1);
                    self.field.push(b);
                }
                b',' if self.depth == 1 => self.end_field(),
                _ if self.depth == 0 => {} // the commas and newlines between rows
                _ => self.field.push(b),
            }
        }
        rows
    }

    fn end_field(&mut self) {
        let f = std::mem::take(&mut self.field);
        self.row.push(literal_text(&f).trim().to_string());
    }

    fn is_idle(&self) -> bool {
        self.depth == 0 && self.quote.is_none()
    }
}

/// A literal as text. A ClickHouse String may hold any bytes, which the
/// Values format writes out raw: those that are not UTF-8 become `\xHH`
/// escapes, which read back as the same bytes.
fn literal_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_split_across_chunks() {
        let mut p = ValuesParser::default();
        let data = b"(1,'a,\\'b)',[1,2],(3,'x')),(2,NULL,[],(0,''))";
        let mut rows = Vec::new();
        for chunk in data.chunks(3) {
            rows.extend(p.feed(chunk));
        }
        assert!(p.is_idle());
        assert_eq!(
            rows,
            vec![
                vec!["1", "'a,\\'b)'", "[1,2]", "(3,'x')"],
                vec!["2", "NULL", "[]", "(0,'')"],
            ]
        );
    }

    #[test]
    fn tab_separated() {
        assert_eq!(
            parse_row(b"1\t\\N\ta\\tb\\nc\\\\d\t\\\\N"),
            vec![
                Some("1".to_string()),
                None,
                Some("a\tb\nc\\d".to_string()),
                Some("\\N".to_string())
            ]
        );
        assert_eq!(
            clean_error("Code: 60. DB::Exception: Unknown table x. (UNKNOWN_TABLE) (version 26.1)"),
            "Code: 60. Unknown table x. (UNKNOWN_TABLE)"
        );
        assert_eq!(trim_statement(" SELECT 1 ; ;"), "SELECT 1");
        assert_eq!(parse_row(b"\x00\xff"), vec![Some("0x00FF".to_string())]);
        assert_eq!(
            literal_text(b"'\x00\xff\x10\xc3\xab'"),
            "'\x00\\xFF\x10\u{eb}'"
        );
    }
}
