//! Snowflake over the Snowflake SQL API (`/api/v2/statements`).
//!
//! Every statement is one HTTPS request. The API keeps no session between
//! requests, so the database, schema, warehouse and role go with each one,
//! and `USE` or `ALTER SESSION` in one statement does not carry over to the
//! next.
//!
//! Sign-in is with a programmatic access token, or with a key pair: an RSA
//! private key signs a short-lived JWT, the way Snowflake's own drivers do.

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Map, Value};

use crate::config::DbKind;
use crate::db::{ResultSet, StatementOutcome};
use crate::sql::{quote_literal, Cell};

const K: DbKind = DbKind::Snowflake;

/// What a connection needs.
pub struct Login<'a> {
    /// The account identifier, a host, or a URL.
    pub account: &'a str,
    pub user: &'a str,
    /// A programmatic access token, or the key's passphrase with `key_file`.
    pub password: &'a str,
    /// A PEM private key file for key-pair sign-in; empty for a token.
    pub key_file: &'a str,
    pub warehouse: &'a str,
    pub role: &'a str,
    /// "DATABASE" or "DATABASE.SCHEMA"; empty for the user's defaults.
    pub database: &'a str,
}

enum Auth {
    Token(String),
    KeyPair {
        signer: Box<rsa::pkcs1v15::SigningKey<rsa::sha2::Sha256>>,
        issuer: String,
        subject: String,
        cached: Mutex<Option<(String, Instant)>>,
    },
}

pub struct Snowflake {
    client: reqwest::Client,
    base: String,
    auth: Auth,
    pub database: String,
    pub schema: String,
    warehouse: String,
    role: String,
}

/// The API's address: the account's, or `TABLERUSTIN_SNOWFLAKE_API` (tests).
pub fn api_base(account: &str) -> String {
    std::env::var("TABLERUSTIN_SNOWFLAKE_API")
        .unwrap_or_else(|_| format!("https://{account}.snowflakecomputing.com"))
        .trim_end_matches('/')
        .to_string()
}

/// "myorg-acct.eu-west-1" -> "MYORG-ACCT": the account as a JWT names it.
fn jwt_account(account: &str) -> String {
    account
        .split('.')
        .next()
        .unwrap_or(account)
        .to_ascii_uppercase()
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Reads a PEM private key (PKCS#8, encrypted PKCS#8 or PKCS#1) and
/// returns its signer and public key fingerprint, as Snowflake shows it in
/// `DESC USER` (`SHA256:...`).
pub fn load_key(
    pem: &str,
    passphrase: &str,
) -> Result<(rsa::pkcs1v15::SigningKey<rsa::sha2::Sha256>, String)> {
    use rsa::pkcs8::EncodePublicKey;
    use rsa::sha2::{Digest, Sha256};
    let pass = (!passphrase.is_empty()).then_some(passphrase);
    let key = russh::keys::decode_secret_key(pem, pass).or_else(|e| {
        // The SSH key reader knows AES, not the 3DES that Snowflake's
        // guide uses: decrypt that here, then read the plain key.
        match (pass, pem.contains("BEGIN ENCRYPTED PRIVATE KEY")) {
            (Some(p), true) => decrypt_pkcs8(pem, p)
                .and_then(|plain| Ok(russh::keys::decode_secret_key(&plain, None)?))
                .map_err(|_| e),
            _ => Err(e),
        }
    });
    let key = key.map_err(|e| {
        if pem.contains("ENCRYPTED") && pass.is_none() {
            anyhow!("the private key is encrypted: enter its passphrase in the Passphrase field")
        } else {
            anyhow!("could not read the private key: {e}")
        }
    })?;
    let pair = key
        .key_data()
        .rsa()
        .ok_or_else(|| anyhow!("Snowflake needs an RSA private key"))?;
    let private: rsa::PrivateKey = pair
        .try_into()
        .map_err(|e| anyhow!("could not use the private key: {e}"))?;
    let der = private
        .to_public_key()
        .to_public_key_der()
        .map_err(|e| anyhow!("could not encode the public key: {e}"))?;
    let fingerprint =
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(der.as_bytes()));
    Ok((
        rsa::pkcs1v15::SigningKey::<Sha256>::new(private),
        format!("SHA256:{fingerprint}"),
    ))
}

/// An encrypted PKCS#8 PEM key, decrypted, as a plain PEM key.
fn decrypt_pkcs8(pem: &str, passphrase: &str) -> Result<String> {
    let (_, der) =
        pkcs8::der::pem::decode_vec(pem.trim().as_bytes()).map_err(|e| anyhow!("{e}"))?;
    let encrypted =
        pkcs8::EncryptedPrivateKeyInfo::try_from(der.as_slice()).map_err(|e| anyhow!("{e}"))?;
    let plain = encrypted
        .decrypt(passphrase)
        .map_err(|_| anyhow!("wrong passphrase"))?;
    Ok(plain
        .to_pem("PRIVATE KEY", pkcs8::LineEnding::LF)
        .map_err(|e| anyhow!("{e}"))?
        .to_string())
}

impl Auth {
    fn header(&self) -> Result<(String, &'static str)> {
        match self {
            Auth::Token(t) => Ok((t.clone(), "PROGRAMMATIC_ACCESS_TOKEN")),
            Auth::KeyPair {
                signer,
                issuer,
                subject,
                cached,
            } => {
                let mut cached = cached.lock().unwrap();
                if let Some((jwt, made)) = cached.as_ref() {
                    if made.elapsed() < Duration::from_secs(50 * 60) {
                        return Ok((jwt.clone(), "KEYPAIR_JWT"));
                    }
                }
                use rsa::signature::{SignatureEncoding, Signer};
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                let head = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
                let claims = b64url(
                    json!({ "iss": issuer, "sub": subject, "iat": now, "exp": now + 59 * 60 })
                        .to_string()
                        .as_bytes(),
                );
                let signed = format!("{head}.{claims}");
                let sig = signer.try_sign(signed.as_bytes())?.to_vec();
                let jwt = format!("{signed}.{}", b64url(&sig));
                *cached = Some((jwt.clone(), Instant::now()));
                Ok((jwt, "KEYPAIR_JWT"))
            }
        }
    }
}

/// A column of a result, from `resultSetMetaData.rowType`.
#[derive(Clone, Debug)]
struct Column {
    name: String,
    ty: String,
    scale: u32,
}

/// A statement's answer, before the values are decoded.
struct Answer {
    columns: Vec<Column>,
    data: Vec<Vec<Option<String>>>,
    affected: u64,
}

impl Snowflake {
    pub async fn connect(login: &Login<'_>) -> Result<Self> {
        let account = crate::config::snowflake_account(login.account);
        if account.is_empty() {
            bail!("enter your Snowflake account identifier, such as myorg-myaccount");
        }
        let user = login.user.trim();
        let auth = if login.key_file.trim().is_empty() {
            if login.password.trim().is_empty() {
                bail!("enter a programmatic access token, or choose a private key file");
            }
            Auth::Token(login.password.trim().to_string())
        } else {
            if user.is_empty() {
                bail!("enter the Snowflake user the key belongs to");
            }
            let path = login.key_file.trim();
            let pem = std::fs::read_to_string(path)
                .with_context(|| format!("could not read the private key file {path}"))?;
            let (signer, fingerprint) = load_key(&pem, login.password)?;
            let subject = format!("{}.{}", jwt_account(&account), user.to_ascii_uppercase());
            Auth::KeyPair {
                signer: Box::new(signer),
                issuer: format!("{subject}.{fingerprint}"),
                subject,
                cached: Mutex::new(None),
            }
        };
        let (database, schema) = match login.database.trim().split_once('.') {
            Some((d, s)) => (d.trim().to_string(), s.trim().to_string()),
            None => (login.database.trim().to_string(), String::new()),
        };
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("TableRustin/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let sf = Self {
            client,
            base: api_base(&account),
            auth,
            database,
            schema,
            warehouse: login.warehouse.trim().to_string(),
            role: login.role.trim().to_string(),
        };
        // Checks the sign-in; no warehouse is needed for this.
        sf.run("SELECT CURRENT_VERSION()").await?;
        Ok(sf)
    }

    fn request(&self, req: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        let (token, kind) = self.auth.header()?;
        Ok(req
            .bearer_auth(token)
            .header("X-Snowflake-Authorization-Token-Type", kind)
            .header("Accept", "application/json"))
    }

    /// Sends a request, retrying when Snowflake is busy, and returns the
    /// status and the JSON answer.
    async fn send(&self, make: impl Fn() -> reqwest::RequestBuilder) -> Result<(u16, Value)> {
        let mut wait = Duration::from_millis(500);
        for attempt in 0.. {
            let resp = self
                .request(make())?
                .send()
                .await
                .context("could not reach Snowflake")?;
            let status = resp.status().as_u16();
            if matches!(status, 429 | 503 | 504) && attempt < 5 {
                tokio::time::sleep(wait).await;
                wait *= 2;
                continue;
            }
            let gzip = resp
                .headers()
                .get("content-encoding")
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"));
            let mut bytes = resp.bytes().await?.to_vec();
            // Later partitions of a large result come compressed.
            if gzip || bytes.starts_with(&[0x1f, 0x8b]) {
                use std::io::Read;
                let mut out = Vec::new();
                flate2::read::GzDecoder::new(&bytes[..]).read_to_end(&mut out)?;
                bytes = out;
            }
            let v: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(&bytes).chars().take(300).collect())
            });
            return Ok((status, v));
        }
        unreachable!()
    }

    fn fail(status: u16, v: &Value) -> anyhow::Error {
        let message = v["message"]
            .as_str()
            .or(v.as_str())
            .unwrap_or("no details")
            .trim()
            .to_string();
        let code = v["code"].as_str().unwrap_or_default();
        match status {
            401 | 403 => anyhow!(
                "Snowflake refused the sign-in ({status}): {message}. Check the account, \
                 user and token, or that the public key is set on the user."
            ),
            404 => anyhow!("not found ({status}): {message}. Check the account identifier."),
            _ if code == "000606" || message.contains("No active warehouse") => {
                anyhow!("{message}\n\nChoose a warehouse in the connection's settings.")
            }
            _ => anyhow!("{message}"),
        }
    }

    fn body(&self, sql: &str, count: usize) -> Value {
        let mut b = Map::new();
        b.insert("statement".into(), json!(sql));
        b.insert("timeout".into(), json!(3600));
        for (k, v) in [
            ("database", &self.database),
            ("schema", &self.schema),
            ("warehouse", &self.warehouse),
            ("role", &self.role),
        ] {
            if !v.is_empty() {
                b.insert(k.into(), json!(v));
            }
        }
        b.insert(
            "parameters".into(),
            json!({ "MULTI_STATEMENT_COUNT": count.to_string() }),
        );
        Value::Object(b)
    }

    /// Runs one statement (or `count` of them) and waits for the answer.
    async fn execute(&self, sql: &str, count: usize) -> Result<Value> {
        let url = format!(
            "{}/api/v2/statements?requestId={}",
            self.base,
            uuid::Uuid::new_v4()
        );
        let body = self.body(sql, count);
        let (mut status, mut v) = self.send(|| self.client.post(&url).json(&body)).await?;
        let mut wait = Duration::from_millis(200);
        // 202: still running. Ask again until it is done.
        while status == 202 {
            let handle = v["statementHandle"]
                .as_str()
                .ok_or_else(|| anyhow!("unexpected answer from Snowflake"))?
                .to_string();
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(2));
            let url = format!("{}/api/v2/statements/{handle}", self.base);
            (status, v) = self.send(|| self.client.get(&url)).await?;
        }
        if status != 200 {
            return Err(Self::fail(status, &v));
        }
        Ok(v)
    }

    /// Reads a finished statement's answer, fetching every partition.
    async fn answer(&self, v: Value) -> Result<Answer> {
        let meta = &v["resultSetMetaData"];
        let columns: Vec<Column> = meta["rowType"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| Column {
                name: c["name"].as_str().unwrap_or_default().to_string(),
                ty: c["type"].as_str().unwrap_or_default().to_ascii_lowercase(),
                scale: c["scale"].as_u64().unwrap_or(0).min(9) as u32,
            })
            .collect();
        let mut data = rows_of(&v["data"]);
        let partitions = meta["partitionInfo"].as_array().map_or(0, Vec::len);
        if partitions > 1 {
            let handle = v["statementHandle"].as_str().unwrap_or_default();
            for p in 1..partitions {
                let url = format!("{}/api/v2/statements/{handle}?partition={p}", self.base);
                let (status, part) = self.send(|| self.client.get(&url)).await?;
                if status != 200 {
                    return Err(Self::fail(status, &part));
                }
                // A partition may come as the bare data array.
                if part.is_array() {
                    data.extend(rows_of(&part));
                } else {
                    data.extend(rows_of(&part["data"]));
                }
            }
        }
        let stats = &v["stats"];
        let affected = ["numRowsInserted", "numRowsUpdated", "numRowsDeleted"]
            .iter()
            .map(|k| stats[k].as_u64().unwrap_or(0))
            .sum::<u64>();
        Ok(Answer {
            columns,
            data,
            affected,
        })
    }

    pub async fn run(&self, sql: &str) -> Result<ResultSet> {
        let started = Instant::now();
        let v = self.execute(sql, 1).await?;
        let a = self.answer(v).await?;
        let mut rs = result_set(&a);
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
        let v = self.execute(sql, 1).await?;
        let a = self.answer(v).await?;
        let names: Vec<String> = a.columns.iter().map(|c| c.name.clone()).collect();
        for row in &a.data {
            let lits: Vec<String> = a
                .columns
                .iter()
                .zip(row)
                .map(|(c, v)| literal(c, v.as_deref()))
                .collect();
            f(&names, &lits)?;
        }
        Ok(names)
    }

    /// Runs statements one by one and stops at the first error.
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

    /// Runs the statements in one transaction, as a Snowflake Scripting
    /// block that rolls back if any of them fails. Returns the rows changed.
    pub async fn run_transaction(&self, statements: Vec<String>) -> Result<u64> {
        if statements.is_empty() {
            return Ok(0);
        }
        let block = transaction_block(&statements)?;
        let rs = self
            .run(&block)
            .await
            .map_err(|e| anyhow!("{e}\n\nNothing was changed."))?;
        Ok(rs.cell(0, 0).and_then(|n| n.parse().ok()).unwrap_or(0))
    }
}

/// The scripting block [`Snowflake::run_transaction`] runs.
fn transaction_block(statements: &[String]) -> Result<String> {
    let mut body = String::new();
    for s in statements {
        let s = s.trim().trim_end_matches(';').trim();
        if s.contains("$$") {
            bail!("a statement contains $$, which cannot run inside a transaction block");
        }
        body.push_str(&format!(
            "    {s};\n    n := n + COALESCE(SQLROWCOUNT, 0);\n"
        ));
    }
    Ok(format!(
        "EXECUTE IMMEDIATE $$\nDECLARE\n  n INTEGER DEFAULT 0;\nBEGIN\n  BEGIN TRANSACTION;\n{body}  COMMIT;\n  RETURN n;\nEXCEPTION\n  WHEN OTHER THEN\n    ROLLBACK;\n    RAISE;\nEND;\n$$"
    ))
}

fn rows_of(v: &Value) -> Vec<Vec<Option<String>>> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            row.as_array()
                .into_iter()
                .flatten()
                .map(|c| match c {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    other => Some(other.to_string()),
                })
                .collect()
        })
        .collect()
}

fn result_set(a: &Answer) -> ResultSet {
    let rows = a
        .data
        .iter()
        .map(|row| {
            a.columns
                .iter()
                .zip(row)
                .map(|(c, v)| v.as_deref().map(|v| display(c, v)))
                .collect()
        })
        .collect();
    // DML answers with a row like "number of rows inserted".
    let affected = if a.affected > 0 {
        a.affected
    } else if a
        .columns
        .iter()
        .all(|c| c.name.starts_with("number of rows"))
        && a.data.len() == 1
    {
        a.data[0]
            .iter()
            .flatten()
            .filter_map(|v| v.parse::<u64>().ok())
            .sum()
    } else {
        0
    };
    ResultSet {
        binary: Vec::new(),
        columns: a.columns.iter().map(|c| c.name.clone()).collect(),
        rows,
        rows_affected: affected,
        returned_rows: !a.columns.is_empty(),
        elapsed: Duration::ZERO,
        truncated: false,
    }
}

/// "1700000000.123456789" -> (1700000000, 123456789).
fn seconds(v: &str) -> Option<(i64, u32)> {
    let (whole, frac) = v.split_once('.').unwrap_or((v, ""));
    let secs: i64 = whole.parse().ok()?;
    let digits: String = frac.chars().take(9).collect();
    let mut nanos: u32 = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    for _ in digits.len()..9 {
        nanos *= 10;
    }
    // "-1.5" is one and a half seconds before the epoch.
    if whole.starts_with('-') && nanos > 0 {
        Some((secs - 1, 1_000_000_000 - nanos))
    } else {
        Some((secs, nanos))
    }
}

fn fraction(nanos: u32, scale: u32) -> String {
    if scale == 0 {
        return String::new();
    }
    let digits = format!("{nanos:09}");
    format!(".{}", &digits[..scale as usize])
}

/// The value as the grid shows it. Dates and times arrive as numbers
/// counted from 1970: days for dates, seconds for times and timestamps.
fn display(c: &Column, v: &str) -> String {
    let converted = match c.ty.as_str() {
        "date" => v
            .parse::<i64>()
            .ok()
            .and_then(|d| {
                chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?
                    .checked_add_signed(chrono::Duration::days(d))
            })
            .map(|d| d.format("%Y-%m-%d").to_string()),
        "time" => seconds(v).and_then(|(s, n)| {
            let t = chrono::NaiveTime::from_num_seconds_from_midnight_opt(
                s.rem_euclid(86_400) as u32,
                n,
            )?;
            Some(format!("{}{}", t.format("%H:%M:%S"), fraction(n, c.scale)))
        }),
        "timestamp_ntz" | "timestamp_ltz" => seconds(v).and_then(|(s, n)| {
            let t = chrono::DateTime::from_timestamp(s, n)?.naive_utc();
            let zone = if c.ty == "timestamp_ltz" {
                " +00:00"
            } else {
                ""
            };
            Some(format!(
                "{}{}{zone}",
                t.format("%Y-%m-%d %H:%M:%S"),
                fraction(n, c.scale)
            ))
        }),
        // "seconds offset", the offset in minutes plus 1440.
        "timestamp_tz" => v.split_once(' ').and_then(|(ts, off)| {
            let (s, n) = seconds(ts)?;
            let minutes = off.parse::<i32>().ok()? - 1440;
            let zone = chrono::FixedOffset::east_opt(minutes * 60)?;
            let t = chrono::DateTime::from_timestamp(s, n)?.with_timezone(&zone);
            Some(format!(
                "{}{} {}",
                t.format("%Y-%m-%d %H:%M:%S"),
                fraction(n, c.scale),
                t.format("%:z")
            ))
        }),
        "binary" => Some(format!("0x{}", v.to_ascii_uppercase())),
        _ => None,
    };
    converted.unwrap_or_else(|| v.to_string())
}

/// The value as an SQL literal that inserts back exactly.
fn literal(c: &Column, v: Option<&str>) -> String {
    let Some(v) = v else {
        return "NULL".into();
    };
    match c.ty.as_str() {
        "fixed" | "real" if v.parse::<f64>().is_ok_and(f64::is_finite) => v.to_string(),
        "boolean" => match v {
            "true" | "1" | "TRUE" => "TRUE".into(),
            _ => "FALSE".into(),
        },
        "binary" => format!("X'{}'", v.to_ascii_uppercase()),
        "variant" | "object" | "array" => {
            format!("PARSE_JSON({})", quote_literal(K, Some(v)))
        }
        "geography" | "geometry" => {
            format!(
                "TO_{}({})",
                c.ty.to_ascii_uppercase(),
                quote_literal(K, Some(v))
            )
        }
        _ => quote_literal(K, Some(&display(c, v))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(ty: &str, scale: u32) -> Column {
        Column {
            name: "c".into(),
            ty: ty.into(),
            scale,
        }
    }

    #[test]
    fn values_decode() {
        assert_eq!(display(&col("date", 0), "19723"), "2024-01-01");
        assert_eq!(display(&col("date", 0), "-1"), "1969-12-31");
        assert_eq!(display(&col("time", 3), "45296.789000000"), "12:34:56.789");
        assert_eq!(
            display(&col("timestamp_ntz", 6), "1704067200.123456000"),
            "2024-01-01 00:00:00.123456"
        );
        assert_eq!(
            display(&col("timestamp_ntz", 1), "-1.5"),
            "1969-12-31 23:59:58.5"
        );
        assert_eq!(
            display(&col("timestamp_tz", 0), "1704067200 1860"),
            "2024-01-01 07:00:00 +07:00"
        );
        assert_eq!(display(&col("binary", 0), "00ff"), "0x00FF");
        assert_eq!(display(&col("text", 0), "plain"), "plain");
        // Something unexpected is shown as it came.
        assert_eq!(display(&col("date", 0), "2024-01-01"), "2024-01-01");
    }

    #[test]
    fn literals_round_trip() {
        assert_eq!(literal(&col("fixed", 2), Some("12.50")), "12.50");
        assert_eq!(literal(&col("real", 0), Some("inf")), "'inf'");
        assert_eq!(
            literal(&col("text", 0), Some(r"it's a \ path")),
            r"'it''s a \\ path'"
        );
        assert_eq!(literal(&col("boolean", 0), Some("true")), "TRUE");
        assert_eq!(literal(&col("binary", 0), Some("00ff")), "X'00FF'");
        assert_eq!(
            literal(&col("variant", 0), Some(r#"{"a":1}"#)),
            r#"PARSE_JSON('{"a":1}')"#
        );
        assert_eq!(literal(&col("date", 0), Some("19723")), "'2024-01-01'");
        assert_eq!(literal(&col("text", 0), None), "NULL");
    }

    #[test]
    fn transaction_block_rolls_back() {
        let b = transaction_block(&["UPDATE t SET a = 1;".into(), "DELETE FROM t".into()]).unwrap();
        assert!(b.starts_with("EXECUTE IMMEDIATE $$"));
        assert!(b.contains("    UPDATE t SET a = 1;\n    n := n + COALESCE(SQLROWCOUNT, 0);"));
        assert!(b.contains("ROLLBACK;\n    RAISE;"));
        assert!(transaction_block(&["SELECT '$$'".into()]).is_err());
    }

    #[test]
    fn accounts_for_jwt() {
        assert_eq!(jwt_account("myorg-acct"), "MYORG-ACCT");
        assert_eq!(jwt_account("xy12345.us-east-2.aws"), "XY12345");
    }
}
