//! Cloudflare D1 over Cloudflare's REST API.
//!
//! Each statement is one POST to
//! `/accounts/{account}/d1/database/{database}/raw`, which answers with
//! column names and rows as arrays. Statements that must succeed or fail
//! together go as one `batch` request, which D1 runs in a single
//! transaction (it refuses BEGIN and COMMIT from outside a Worker).

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::config::DbKind;
use crate::db::{ResultSet, StatementOutcome};
use crate::sql::{quote_literal, Cell};

/// Cloudflare's API. `TABLERUSTIN_D1_API` points the tests at a local
/// stand-in.
/// The Cloudflare API, or the server `TABLERUSTIN_D1_API` names (for tests).
pub fn api_base() -> String {
    std::env::var("TABLERUSTIN_D1_API")
        .unwrap_or_else(|_| "https://api.cloudflare.com/client/v4".into())
        .trim_end_matches('/')
        .to_string()
}

pub struct D1 {
    client: reqwest::Client,
    base: String,
    account: String,
    token: String,
    /// The database's UUID.
    pub id: String,
    /// The database's name, as Cloudflare lists it.
    pub name: String,
}

/// A database in the account.
#[derive(Clone, Debug, PartialEq)]
pub struct D1Database {
    pub id: String,
    pub name: String,
}

fn looks_like_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

impl D1 {
    /// Connects to `database`, a UUID or a database name in the account.
    pub async fn connect(account: &str, token: &str, database: &str) -> Result<Self> {
        Self::connect_to(&api_base(), account, token, database).await
    }

    /// Like [`D1::connect`], against the API at `base`.
    pub async fn connect_to(
        base: &str,
        account: &str,
        token: &str,
        database: &str,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .user_agent("TableRustin")
            .build()?;
        let mut d1 = Self {
            client,
            base: base.trim_end_matches('/').to_string(),
            account: account.trim().to_string(),
            token: token.trim().to_string(),
            id: String::new(),
            name: String::new(),
        };
        if d1.account.is_empty() {
            bail!("enter your Cloudflare account ID");
        }
        if d1.token.is_empty() {
            bail!("enter a Cloudflare API token with D1 access");
        }
        let wanted = database.trim();
        let list = match d1.list().await {
            Ok(list) => list,
            // A token limited to one database may not be allowed to list.
            Err(_) if looks_like_uuid(wanted) => Vec::new(),
            Err(e) => return Err(e),
        };
        let found = list
            .iter()
            .find(|d| d.id.eq_ignore_ascii_case(wanted) || d.name == wanted);
        match (found, wanted.is_empty()) {
            (Some(d), _) => {
                d1.id = d.id.clone();
                d1.name = d.name.clone();
            }
            (None, true) if list.len() == 1 => {
                d1.id = list[0].id.clone();
                d1.name = list[0].name.clone();
            }
            (None, true) => bail!(
                "this account has {} D1 databases: enter the name or ID of one",
                list.len()
            ),
            // A token limited to one database may not list it.
            (None, false) if looks_like_uuid(wanted) => {
                d1.id = wanted.to_string();
                d1.name = wanted.to_string();
            }
            (None, false) => bail!("there is no D1 database named {wanted} in this account"),
        }
        // Nothing is opened until the first query: check now.
        d1.run("SELECT 1").await?;
        Ok(d1)
    }

    /// The databases in the account.
    pub async fn list(&self) -> Result<Vec<D1Database>> {
        let url = format!(
            "{}/accounts/{}/d1/database?per_page=1000",
            self.base, self.account
        );
        let v = self.send(self.client.get(url)).await?;
        Ok(v["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                Some(D1Database {
                    id: d["uuid"].as_str()?.to_string(),
                    name: d["name"].as_str().unwrap_or_default().to_string(),
                })
            })
            .collect())
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let resp = req
            .bearer_auth(&self.token)
            .send()
            .await
            .context("could not reach the Cloudflare API")?;
        let status = resp.status();
        let text = resp.text().await?;
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let ok = status.is_success() && v["success"].as_bool().unwrap_or(false);
        if ok {
            return Ok(v);
        }
        let detail = error_message(&v).unwrap_or_else(|| text.chars().take(300).collect());
        match status.as_u16() {
            401 | 403 => bail!(
                "Cloudflare refused the API token ({status}): {detail}. \
                 The token needs the D1 Read or D1 Write permission for this account."
            ),
            404 => bail!("not found ({status}): {detail}. Check the account ID and database."),
            _ => bail!("{detail}"),
        }
    }

    async fn raw(&self, body: Value) -> Result<Vec<Value>> {
        let url = format!(
            "{}/accounts/{}/d1/database/{}/raw",
            self.base, self.account, self.id
        );
        let v = self.send(self.client.post(url).json(&body)).await?;
        let results = v["result"]
            .as_array()
            .cloned()
            .ok_or_else(|| anyhow!("unexpected answer from Cloudflare"))?;
        for r in &results {
            if r["success"].as_bool() == Some(false) {
                bail!(error_message(r).unwrap_or_else(|| "the statement failed".into()));
            }
        }
        Ok(results)
    }

    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        let started = Instant::now();
        let results = self.raw(json!({ "sql": sql })).await?;
        // Several statements in one string come back one result each.
        let mut rs = results.last().map(result_set).unwrap_or_default();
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
        let results = self.raw(json!({ "sql": sql })).await?;
        let Some(r) = results.last() else {
            return Ok(Vec::new());
        };
        let columns = column_names(r);
        for row in r["results"]["rows"].as_array().into_iter().flatten() {
            let lits: Vec<String> = row.as_array().into_iter().flatten().map(literal).collect();
            f(&columns, &lits)?;
        }
        Ok(columns)
    }

    /// Runs statements one by one and stops at the first error. Each is its
    /// own request, so the ones before an error stay applied.
    pub async fn run_script(&self, statements: Vec<String>) -> Vec<StatementOutcome> {
        let mut out = Vec::new();
        for sql in statements {
            let result = self.run(&sql).await.map_err(|e| crate::db::error_text(&e));
            let failed = result.is_err();
            out.push(StatementOutcome { sql, result });
            if failed {
                break;
            }
        }
        out
    }

    /// Runs the statements as one batch: all of them, or none.
    pub async fn run_transaction(&self, statements: Vec<String>) -> Result<u64> {
        if statements.is_empty() {
            return Ok(0);
        }
        let batch: Vec<Value> = statements.iter().map(|s| json!({ "sql": s })).collect();
        let results = self
            .raw(json!({ "batch": batch }))
            .await
            .map_err(|e| anyhow!("{e}\n\nNothing was changed."))?;
        Ok(results
            .iter()
            .map(|r| r["meta"]["changes"].as_u64().unwrap_or(0))
            .sum())
    }
}

fn error_message(v: &Value) -> Option<String> {
    let msgs: Vec<String> = v["errors"]
        .as_array()?
        .iter()
        .filter_map(|e| {
            let m = e["message"].as_str()?;
            // "D1_ERROR: no such table: x: SQLITE_ERROR"
            let m = m.strip_prefix("D1_ERROR: ").unwrap_or(m);
            let m = m.strip_suffix(": SQLITE_ERROR").unwrap_or(m);
            Some(m.to_string())
        })
        .collect();
    (!msgs.is_empty()).then(|| msgs.join("; "))
}

fn column_names(r: &Value) -> Vec<String> {
    r["results"]["columns"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, c)| {
            c.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("column{}", i + 1))
        })
        .collect()
}

fn result_set(r: &Value) -> ResultSet {
    let columns = column_names(r);
    let rows: Vec<Vec<Cell>> = r["results"]["rows"]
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
        rows_affected: r["meta"]["changes"].as_u64().unwrap_or(0),
        elapsed: Duration::ZERO,
        truncated: false,
    }
}

/// A blob arrives as an array of byte values.
fn bytes(v: &Value) -> Option<Vec<u8>> {
    v.as_array()?
        .iter()
        .map(|b| b.as_u64().filter(|n| *n < 256).map(|n| n as u8))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// The value as the grid shows it.
fn cell(v: &Value) -> Cell {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
        Value::Array(_) => Some(match bytes(v) {
            Some(b) => match String::from_utf8(b) {
                Ok(s) => s,
                Err(e) => format!("0x{}", hex(e.as_bytes())),
            },
            None => v.to_string(),
        }),
        Value::Object(_) => Some(v.to_string()),
    }
}

/// The value as an SQL literal that inserts back exactly.
fn literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::String(s) => quote_literal(DbKind::Sqlite, Some(s)),
        Value::Array(_) => match bytes(v) {
            Some(b) => format!("X'{}'", hex(&b)),
            None => quote_literal(DbKind::Sqlite, Some(&v.to_string())),
        },
        Value::Object(_) => quote_literal(DbKind::Sqlite, Some(&v.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_decode() {
        assert_eq!(
            cell(&json!(9007199254740993i64)).as_deref(),
            Some("9007199254740993")
        );
        assert_eq!(cell(&json!(0.5)).as_deref(), Some("0.5"));
        assert_eq!(cell(&json!([0, 255])).as_deref(), Some("0x00FF"));
        assert_eq!(cell(&json!([104, 105])).as_deref(), Some("hi"));
        assert_eq!(cell(&Value::Null), None);
        assert_eq!(literal(&json!("it's")), "'it''s'");
        assert_eq!(literal(&json!([0, 255])), "X'00FF'");
        assert_eq!(literal(&Value::Null), "NULL");
    }

    #[test]
    fn errors_are_tidied() {
        let v = json!({"success": false, "errors": [{"code": 7500, "message": "D1_ERROR: no such table: nope: SQLITE_ERROR"}]});
        assert_eq!(error_message(&v).as_deref(), Some("no such table: nope"));
    }

    #[test]
    fn uuids_are_recognised() {
        assert!(looks_like_uuid("0b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0"));
        assert!(!looks_like_uuid("prod-db"));
    }
}
