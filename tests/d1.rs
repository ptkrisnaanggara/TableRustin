//! Cloudflare D1 against a stand-in for the Cloudflare API.
//!
//! The stand-in answers the two endpoints TableRustin uses (list databases,
//! and `/raw` queries) the way Cloudflare documents them, and runs the SQL
//! on a local SQLite database.

use std::sync::Arc;

use serde_json::{json, Value};
use tablerustin::config::{ConnectionConfig, DbKind};
use tablerustin::d1::D1;
use tablerustin::db::Database;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const ACCOUNT: &str = "acc123";
const TOKEN: &str = "secret-token";
const DB_ID: &str = "0b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0";

/// Starts the stand-in and returns its base URL.
async fn mock_cloudflare() -> String {
    let mut cfg = ConnectionConfig::new(DbKind::Sqlite);
    cfg.database = ":memory:".into();
    let db = Database::connect(&cfg).await.unwrap();
    db.run("CREATE TABLE _cf_KV (key TEXT PRIMARY KEY, value BLOB)")
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/client/v4", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let db = db.clone();
            tokio::spawn(async move {
                let _ = serve(sock, db).await;
            });
        }
    });
    base
}

async fn serve(mut sock: TcpStream, db: Arc<Database>) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let n = sock.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let length: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0);
    while buf.len() < head_end + length {
        let n = sock.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
    let first = head.lines().next().unwrap_or_default().to_string();
    let authorized = head
        .lines()
        .any(|l| l.eq_ignore_ascii_case(&format!("authorization: Bearer {TOKEN}")));
    let (status, answer) = if !authorized {
        (
            403,
            json!({"success": false, "errors": [{"code": 10000, "message": "Authentication error"}]}),
        )
    } else if first.starts_with(&format!("GET /client/v4/accounts/{ACCOUNT}/d1/database")) {
        (
            200,
            json!({"success": true, "errors": [], "result": [{"uuid": DB_ID, "name": "shop"}]}),
        )
    } else if first.starts_with(&format!(
        "POST /client/v4/accounts/{ACCOUNT}/d1/database/{DB_ID}/raw"
    )) {
        raw(&db, &body).await
    } else {
        (
            404,
            json!({"success": false, "errors": [{"code": 7404, "message": "not found"}]}),
        )
    };
    let text = answer.to_string();
    let reason = if status == 200 { "OK" } else { "Error" };
    sock.write_all(
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        )
        .as_bytes(),
    )
    .await?;
    sock.shutdown().await
}

fn failure(e: &anyhow::Error) -> (u16, Value) {
    let msg = format!("D1_ERROR: {}: SQLITE_ERROR", tablerustin::db::error_text(e));
    (
        400,
        json!({"success": false, "errors": [{"code": 7500, "message": msg}]}),
    )
}

async fn raw(db: &Database, body: &Value) -> (u16, Value) {
    let refused = |sql: &str| {
        let up = sql.trim_start().to_ascii_uppercase();
        up.starts_with("BEGIN") || up.starts_with("COMMIT") || up.contains("FROM _CF_")
    };
    if let Some(batch) = body["batch"].as_array() {
        let statements: Vec<String> = batch
            .iter()
            .map(|s| s["sql"].as_str().unwrap_or_default().to_string())
            .collect();
        if statements.iter().any(|s| refused(s)) {
            return failure(&anyhow::anyhow!("not authorized"));
        }
        return match db.run_transaction(statements.clone()).await {
            Ok(total) => {
                let result: Vec<Value> = statements
                    .iter()
                    .enumerate()
                    .map(|(i, _)| {
                        json!({"success": true, "results": {"columns": [], "rows": []},
                               "meta": {"changes": if i == 0 { total } else { 0 }}})
                    })
                    .collect();
                (
                    200,
                    json!({"success": true, "errors": [], "result": result}),
                )
            }
            Err(e) => failure(&e),
        };
    }
    let sql = body["sql"].as_str().unwrap_or_default();
    if refused(sql) {
        return failure(&anyhow::anyhow!("not authorized"));
    }
    match db.run(sql).await {
        Ok(rs) => {
            let rows: Vec<Value> = rs
                .rows
                .iter()
                .map(|r| Value::Array(r.iter().map(|c| json!(c)).collect()))
                .collect();
            (
                200,
                json!({"success": true, "errors": [], "result": [{
                    "success": true,
                    "results": {"columns": rs.columns, "rows": rows},
                    "meta": {"changes": rs.rows_affected}
                }]}),
            )
        }
        Err(e) => failure(&e),
    }
}

#[tokio::test]
async fn d1_against_a_stand_in() {
    let base = mock_cloudflare().await;

    // A wrong token is explained.
    let err = D1::connect_to(&base, ACCOUNT, "nope", "shop")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("D1 Read or D1 Write"), "{err}");

    // By name, by ID, or alone in the account.
    for wanted in ["shop", DB_ID, ""] {
        let d1 = D1::connect_to(&base, ACCOUNT, TOKEN, wanted).await.unwrap();
        assert_eq!((d1.id.as_str(), d1.name.as_str()), (DB_ID, "shop"));
    }
    let err = D1::connect_to(&base, ACCOUNT, TOKEN, "other")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("no D1 database named other"), "{err}");

    let d1 = D1::connect_to(&base, ACCOUNT, TOKEN, "shop").await.unwrap();
    d1.run("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, price REAL)")
        .await
        .unwrap();
    let n = d1
        .run_transaction(vec![
            "INSERT INTO items (name, price) VALUES ('tea', 2.5)".into(),
            "INSERT INTO items (name, price) VALUES ('it''s', NULL)".into(),
        ])
        .await
        .unwrap();
    assert_eq!(n, 2);

    // A failing batch changes nothing, and says so.
    let err = d1
        .run_transaction(vec![
            "INSERT INTO items (name) VALUES ('lost')".into(),
            "INSERT INTO nope VALUES (1)".into(),
        ])
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("no such table: nope"), "{err}");
    assert!(err.contains("Nothing was changed."), "{err}");

    let rs = d1
        .run("SELECT name, price FROM items ORDER BY id")
        .await
        .unwrap();
    assert_eq!(rs.columns, ["name", "price"]);
    assert_eq!(rs.rows.len(), 2);
    assert_eq!(rs.rows[1][0].as_deref(), Some("it's"));
    assert_eq!(rs.rows[1][1], None);

    let mut literals = Vec::new();
    d1.for_each_row_literal("SELECT name, price FROM items ORDER BY id", |_, r| {
        literals.push(r.join(", "));
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(literals[1], "'it''s', NULL");

    // A script stops at the first error.
    let out = d1
        .run_script(vec![
            "UPDATE items SET price = 3 WHERE name = 'tea'".into(),
            "SELECT * FROM nope".into(),
            "DELETE FROM items".into(),
        ])
        .await;
    assert_eq!(out.len(), 2);
    assert!(out[1].result.is_err());
}

#[tokio::test]
async fn d1_through_database() {
    let base = mock_cloudflare().await;
    // Database::connect reads the API address from the environment; only
    // this test sets it.
    std::env::set_var("TABLERUSTIN_D1_API", &base);
    let mut cfg = ConnectionConfig::for_engine(tablerustin::config::Engine::CloudflareD1);
    cfg.host = ACCOUNT.into();
    cfg.password = TOKEN.into();
    cfg.database = "shop".into();
    let db = Database::connect(&cfg).await.unwrap();
    db.run("CREATE TABLE a (x INTEGER)").await.unwrap();
    db.run("CREATE VIEW v AS SELECT x FROM a").await.unwrap();
    let tables: Vec<String> = db
        .tables()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    // D1's own _cf_KV table is left out.
    assert_eq!(tables, ["a", "v"]);
    // D1 enforces foreign keys during a restore, so a table must come after
    // the one it refers to, whichever was made first.
    db.run("CREATE TABLE child (p INTEGER REFERENCES parent(id) ON DELETE CASCADE)")
        .await
        .unwrap();
    db.run("CREATE TABLE parent (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    db.run_transaction(vec![
        "INSERT INTO parent VALUES (1)".into(),
        "INSERT INTO child VALUES (1)".into(),
    ])
    .await
    .unwrap();
    let mut script = Vec::new();
    tablerustin::backup::dump::write_sql(&db, &mut script)
        .await
        .unwrap();
    let script = String::from_utf8(script).unwrap();
    tablerustin::backup::restore::run_builtin(&db, &script)
        .await
        .unwrap();
    let rs = db.run("SELECT p FROM child").await.unwrap();
    assert_eq!(rs.cell(0, 0), Some("1"));
    let (names, current) = db.databases().await.unwrap();
    assert_eq!(
        (names, current.as_str()),
        (vec!["shop".to_string()], "shop")
    );
    assert!(db
        .server_version()
        .await
        .unwrap()
        .starts_with("Cloudflare D1 · SQLite "));
    let summary = tablerustin::db::test_connection(&cfg).await.unwrap();
    assert!(summary.contains("Cloudflare D1"), "{summary}");
}
