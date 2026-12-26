//! LibSQL (Turso, sqld) over HTTP with the Hrana protocol, version 2.
//!
//! Each call is one POST to `/v2/pipeline`. Several statements that must
//! run together (a script, a transaction) go as one `batch`, where each
//! step runs only if the one before it succeeded, so they share a
//! connection on the server and stop at the first error.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};

use crate::db::{ResultSet, StatementOutcome};
use crate::sql::{quote_literal, Cell};

pub struct LibSql {
    client: reqwest::Client,
    /// Base URL, without a trailing slash.
    url: String,
    token: String,
}

/// `libsql://` and `wss://` URLs name the same server over HTTPS.
pub fn http_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    for (from, to) in [
        ("libsql://", "https://"),
        ("wss://", "https://"),
        ("ws://", "http://"),
    ] {
        if let Some(rest) = url.strip_prefix(from) {
            return format!("{to}{rest}");
        }
    }
    if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

impl LibSql {
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .user_agent("TableRustin")
            .build()?;
        Ok(Self {
            client,
            url: http_url(url),
            token: token.trim().to_string(),
        })
    }

    /// Sends one request (plus `close`) and returns its result.
    async fn request(&self, request: Value) -> Result<Value> {
        let body = json!({ "baton": null, "requests": [request, { "type": "close" }] });
        let mut req = self
            .client
            .post(format!("{}/v2/pipeline", self.url))
            .json(&body);
        if !self.token.is_empty() {
            req = req.bearer_auth(&self.token);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("could not reach {}", self.url))?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_string))
                .unwrap_or_else(|| text.chars().take(300).collect());
            if status.as_u16() == 401 || status.as_u16() == 403 {
                bail!("the server refused the auth token ({status}): {detail}");
            }
            bail!("server answered {status}: {detail}");
        }
        let v: Value = serde_json::from_str(&text).context("unexpected answer from the server")?;
        let first = v["results"]
            .get(0)
            .cloned()
            .ok_or_else(|| anyhow!("the server sent no result"))?;
        match first["type"].as_str() {
            Some("ok") => Ok(first["response"].clone()),
            _ => Err(anyhow!(error_message(&first["error"]))),
        }
    }

    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        let started = Instant::now();
        let resp = self
            .request(json!({ "type": "execute", "stmt": stmt(sql) }))
            .await?;
        let mut rs = result_set(&resp["result"]);
        rs.elapsed = started.elapsed();
        Ok(rs)
    }

    pub async fn for_each_row<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[Cell]) -> Result<()> + Send,
    {
        let rs = self.run(sql).await?;
        for row in &rs.rows {
            f(&rs.columns, row)?;
        }
        Ok(rs.columns)
    }

    pub async fn for_each_row_literal<F>(&self, sql: &str, mut f: F) -> Result<Vec<String>>
    where
        F: FnMut(&[String], &[String]) -> Result<()> + Send,
    {
        let resp = self
            .request(json!({ "type": "execute", "stmt": stmt(sql) }))
            .await?;
        let result = &resp["result"];
        let columns = column_names(result);
        for row in result["rows"].as_array().into_iter().flatten() {
            let lits: Vec<String> = row.as_array().into_iter().flatten().map(literal).collect();
            f(&columns, &lits)?;
        }
        Ok(columns)
    }

    /// Runs `steps` as one batch, each step only if the previous succeeded.
    /// Returns, per step, its result or error; `None` if it did not run.
    async fn batch(
        &self,
        steps: Vec<Value>,
    ) -> Result<Vec<Option<std::result::Result<Value, String>>>> {
        let n = steps.len();
        let resp = self
            .request(json!({ "type": "batch", "batch": { "steps": steps } }))
            .await?;
        let result = &resp["result"];
        Ok((0..n)
            .map(|i| {
                let err = &result["step_errors"][i];
                if !err.is_null() {
                    return Some(Err(error_message(err)));
                }
                let ok = &result["step_results"][i];
                (!ok.is_null()).then(|| Ok(ok.clone()))
            })
            .collect())
    }

    pub async fn run_script(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        let steps = statements
            .iter()
            .enumerate()
            .map(|(i, sql)| step(sql, (i > 0).then(|| ok_cond(i - 1))))
            .collect();
        let started = Instant::now();
        match self.batch(steps).await {
            Err(e) => vec![StatementOutcome {
                sql: String::new(),
                result: Err(crate::db::error_text(&e)),
            }],
            Ok(results) => {
                let elapsed = started.elapsed();
                let mut out = Vec::new();
                for (sql, r) in statements.into_iter().zip(results) {
                    let Some(r) = r else { break };
                    let failed = r.is_err();
                    out.push(StatementOutcome {
                        sql,
                        result: r.map(|v| {
                            let mut rs = result_set(&v);
                            rs.elapsed = elapsed;
                            rs
                        }),
                    });
                    if failed {
                        break;
                    }
                }
                out
            }
        }
    }

    pub async fn run_transaction(&self, statements: Vec<String>) -> Result<u64> {
        let n = statements.len();
        let mut steps = vec![step("BEGIN", None)];
        for (i, sql) in statements.iter().enumerate() {
            steps.push(step(sql, Some(ok_cond(i))));
        }
        let commit = n + 1;
        steps.push(step("COMMIT", Some(ok_cond(n))));
        steps.push(step(
            "ROLLBACK",
            Some(json!({ "type": "not", "cond": ok_cond(commit) })),
        ));
        let results = self.batch(steps).await?;
        if let Some(Some(Err(e))) = results.first() {
            bail!("{e}");
        }
        let mut affected = 0;
        for (i, sql) in statements.iter().enumerate() {
            match &results[i + 1] {
                Some(Ok(v)) => affected += v["affected_row_count"].as_u64().unwrap_or(0),
                Some(Err(e)) => bail!(
                    "{e}\n\nWhile running: {}\n\nNothing was changed.",
                    crate::sql::excerpt(sql)
                ),
                None => bail!("the server stopped before: {sql}\n\nNothing was changed."),
            }
        }
        match &results[commit] {
            Some(Ok(_)) => Ok(affected),
            Some(Err(e)) => bail!("{e}\n\nNothing was changed."),
            None => bail!("the transaction was not committed"),
        }
    }
}

fn stmt(sql: &str) -> Value {
    json!({ "sql": sql, "want_rows": true })
}

fn step(sql: &str, condition: Option<Value>) -> Value {
    match condition {
        Some(c) => json!({ "condition": c, "stmt": stmt(sql) }),
        None => json!({ "stmt": stmt(sql) }),
    }
}

fn ok_cond(step: usize) -> Value {
    json!({ "type": "ok", "step": step })
}

fn error_message(err: &Value) -> String {
    let msg = err["message"].as_str().unwrap_or("unknown error");
    // sqld wraps SQLite's message: "SQLite error: no such table: x".
    msg.strip_prefix("SQLite error: ")
        .unwrap_or(msg)
        .to_string()
}

fn column_names(result: &Value) -> Vec<String> {
    result["cols"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, c)| {
            c["name"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("column{}", i + 1))
        })
        .collect()
}

fn result_set(result: &Value) -> ResultSet {
    let columns = column_names(result);
    let rows: Vec<Vec<Cell>> = result["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| row.as_array().into_iter().flatten().map(cell).collect())
        .collect();
    ResultSet {
        binary: Vec::new(),
        returned_rows: !columns.is_empty(),
        columns,
        rows,
        rows_affected: result["affected_row_count"].as_u64().unwrap_or(0),
        elapsed: Duration::ZERO,
        truncated: false,
    }
}

fn blob(v: &Value) -> Vec<u8> {
    let text = v["base64"].as_str().unwrap_or("");
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(text.trim_end_matches('='))
        .unwrap_or_default()
}

/// The value as the grid shows it.
fn cell(v: &Value) -> Cell {
    match v["type"].as_str() {
        Some("null") | None => None,
        Some("integer") | Some("text") => v["value"].as_str().map(str::to_string),
        Some("float") => v["value"].as_f64().map(|f| f.to_string()),
        Some("blob") => {
            let bytes = blob(v);
            Some(match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(e) => {
                    let mut s = String::from("0x");
                    for b in e.as_bytes() {
                        s.push_str(&format!("{b:02X}"));
                    }
                    s
                }
            })
        }
        Some(_) => Some(v.to_string()),
    }
}

/// The value as an SQL literal that inserts back exactly.
fn literal(v: &Value) -> String {
    match v["type"].as_str() {
        Some("integer") => v["value"]
            .as_str()
            .filter(|s| s.parse::<i64>().is_ok())
            .unwrap_or("NULL")
            .to_string(),
        Some("float") => match v["value"].as_f64() {
            Some(f) if f.is_finite() => format!("{f:?}"),
            Some(f) if f.is_infinite() => (if f > 0.0 { "9e999" } else { "-9e999" }).into(),
            _ => "NULL".into(),
        },
        Some("text") => quote_literal(crate::config::DbKind::Sqlite, v["value"].as_str()),
        Some("blob") => {
            let mut s = String::from("X'");
            for b in blob(v) {
                s.push_str(&format!("{b:02X}"));
            }
            s.push('\'');
            s
        }
        _ => "NULL".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_map_to_http() {
        assert_eq!(
            http_url("libsql://db-me.turso.io/"),
            "https://db-me.turso.io"
        );
        assert_eq!(http_url("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(http_url("db.example.com"), "https://db.example.com");
    }

    #[test]
    fn values_decode() {
        let int = json!({"type": "integer", "value": "9007199254740993"});
        assert_eq!(cell(&int).as_deref(), Some("9007199254740993"));
        assert_eq!(literal(&int), "9007199254740993");
        let b = json!({"type": "blob", "base64": "AP8"});
        assert_eq!(cell(&b).as_deref(), Some("0x00FF"));
        assert_eq!(literal(&b), "X'00FF'");
        let t = json!({"type": "text", "value": "it's"});
        assert_eq!(literal(&t), "'it''s'");
        assert_eq!(literal(&json!({"type": "float", "value": 0.5})), "0.5");
        assert_eq!(cell(&json!({"type": "null"})), None);
    }
}
