//! Snowflake against a stand-in for the Snowflake SQL API.
//!
//! The stand-in answers `/api/v2/statements` the way Snowflake documents
//! it: still-running statements (202 and a handle to ask again), results
//! split into gzip-compressed partitions, errors as 422, and sign-in with a
//! programmatic access token or a key-pair JWT, whose signature it checks.

use std::io::Write as _;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde_json::{json, Value};
use tablerustin::config::{ConnectionConfig, Engine};
use tablerustin::db::Database;
use tablerustin::snowflake::{Login, Snowflake};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "pat-123";
const KEY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/snowflake_test_key.p8"
);
const KEY_ENC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/snowflake_test_key_enc.p8"
);
const KEY_DES3: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/snowflake_test_key_des3.p8"
);
/// From `openssl rsa -pubout -outform DER | openssl dgst -sha256 -binary | base64`.
const FINGERPRINT: &str = "SHA256:Um49l80DC7ZOZNsWieySCxfNcf6NJCF9sATY4ZkO4OI=";

#[derive(Default)]
struct State {
    /// Every statement request's body.
    bodies: Vec<Value>,
    /// Requests answered, by statement, to answer differently next time.
    seen: std::collections::HashMap<String, usize>,
    /// JWT claims of the last key-pair request.
    claims: Option<Value>,
}

type Shared = Arc<Mutex<State>>;

async fn mock_snowflake() -> (String, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state: Shared = Arc::default();
    let s = state.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let s = s.clone();
            tokio::spawn(async move {
                let _ = serve(sock, s).await;
            });
        }
    });
    (base, state)
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes).unwrap();
    e.finish().unwrap()
}

/// Checks a key-pair JWT's signature against the fixture key.
fn verify_jwt(jwt: &str) -> Option<Value> {
    use rsa::signature::{Keypair, Verifier};
    let mut parts = jwt.split('.');
    let (head, claims, sig) = (parts.next()?, parts.next()?, parts.next()?);
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let pem = std::fs::read_to_string(KEY).ok()?;
    let (signer, _) = tablerustin::snowflake::load_key(&pem, "").ok()?;
    let verifier = signer.verifying_key();
    let sig = rsa::pkcs1v15::Signature::try_from(b64.decode(sig).ok()?.as_slice()).ok()?;
    verifier
        .verify(format!("{head}.{claims}").as_bytes(), &sig)
        .ok()?;
    let header: Value = serde_json::from_slice(&b64.decode(head).ok()?).ok()?;
    (header["alg"] == "RS256").then_some(())?;
    serde_json::from_slice(&b64.decode(claims).ok()?).ok()
}

fn result(columns: &[(&str, &str, u32)], data: Value) -> Value {
    let row_type: Vec<Value> = columns
        .iter()
        .map(|(n, t, s)| json!({"name": n, "type": t, "scale": s, "nullable": true}))
        .collect();
    let rows = data.as_array().map_or(0, Vec::len);
    json!({
        "resultSetMetaData": {"numRows": rows, "format": "jsonv2", "rowType": row_type,
                              "partitionInfo": [{"rowCount": rows}]},
        "data": data,
        "code": "090001",
        "statementHandle": "h-done",
        "message": "Statement executed successfully."
    })
}

fn error(code: &str, message: &str) -> Value {
    json!({"code": code, "message": message, "sqlState": "02000", "statementHandle": "h-err"})
}

async fn serve(mut sock: TcpStream, state: Shared) -> std::io::Result<()> {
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
    let header = |name: &str| {
        head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };
    let length: usize = header("content-length")
        .and_then(|v| v.parse().ok())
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
    let path = first
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();

    let token = header("authorization").unwrap_or_default();
    let token = token.strip_prefix("Bearer ").unwrap_or_default();
    let authorized = match header("x-snowflake-authorization-token-type").as_deref() {
        Some("PROGRAMMATIC_ACCESS_TOKEN") => token == TOKEN,
        Some("KEYPAIR_JWT") => match verify_jwt(token) {
            Some(claims) => {
                state.lock().unwrap().claims = Some(claims);
                true
            }
            None => false,
        },
        _ => false,
    };

    let mut extra_headers = String::new();
    let (status, bytes): (u16, Vec<u8>) = if !authorized {
        (
            401,
            error("390303", "Invalid OAuth access token.")
                .to_string()
                .into_bytes(),
        )
    } else if path.starts_with("/api/v2/statements?") {
        let sql = body["statement"].as_str().unwrap_or_default().to_string();
        let times = {
            let mut st = state.lock().unwrap();
            st.bodies.push(body.clone());
            let n = st.seen.entry(sql.clone()).or_default();
            *n += 1;
            *n
        };
        let (status, v) = statement(&sql, times);
        (status, v.to_string().into_bytes())
    } else if path == "/api/v2/statements/h-slow" {
        let times = {
            let mut st = state.lock().unwrap();
            let n = st.seen.entry("poll".into()).or_default();
            *n += 1;
            *n
        };
        if times < 3 {
            (
                202,
                json!({"code": "333334", "statementHandle": "h-slow"})
                    .to_string()
                    .into_bytes(),
            )
        } else {
            (
                200,
                result(&[("DONE", "fixed", 0)], json!([["1"]]))
                    .to_string()
                    .into_bytes(),
            )
        }
    } else if path == "/api/v2/statements/h-big?partition=1" {
        extra_headers.push_str("Content-Encoding: gzip\r\n");
        (200, gzip(json!([["3"], ["4"]]).to_string().as_bytes()))
    } else if path == "/api/v2/statements/h-big?partition=2" {
        // Compressed, but not labelled so.
        (200, gzip(json!({"data": [["5"]]}).to_string().as_bytes()))
    } else {
        (404, error("390404", "not found").to_string().into_bytes())
    };
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        _ => "Error",
    };
    sock.write_all(
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
        .as_bytes(),
    )
    .await?;
    sock.write_all(&bytes).await?;
    sock.shutdown().await
}

/// The stand-in's answer to a statement, run for the `times`-th time.
fn statement(sql: &str, times: usize) -> (u16, Value) {
    match sql {
        "SELECT CURRENT_VERSION()" => (
            200,
            result(&[("CURRENT_VERSION()", "text", 0)], json!([["9.30.2"]])),
        ),
        "SELECT CURRENT_DATABASE()" => (
            200,
            result(&[("CURRENT_DATABASE()", "text", 0)], json!([["SHOP"]])),
        ),
        "SELECT 42" if times == 1 => (429, error("000000", "too many requests")),
        "SELECT 42" => (200, result(&[("42", "fixed", 0)], json!([["42"]]))),
        "SELECT * FROM slow" => (202, json!({"code": "333334", "statementHandle": "h-slow"})),
        "SELECT * FROM big" => {
            let mut v = result(&[("N", "fixed", 0)], json!([["1"], ["2"]]));
            v["resultSetMetaData"]["partitionInfo"] =
                json!([{"rowCount": 2}, {"rowCount": 2}, {"rowCount": 1}]);
            v["statementHandle"] = json!("h-big");
            (200, v)
        }
        "SELECT * FROM typed" => (
            200,
            result(
                &[
                    ("D", "date", 0),
                    ("T", "time", 3),
                    ("NTZ", "timestamp_ntz", 6),
                    ("TZ", "timestamp_tz", 0),
                    ("B", "boolean", 0),
                    ("BIN", "binary", 0),
                    ("V", "variant", 0),
                    ("S", "text", 0),
                    ("AMOUNT", "fixed", 2),
                ],
                json!([
                    [
                        "19723",
                        "45296.789000000",
                        "1704067200.123456000",
                        "1704067200.000000000 1860",
                        "true",
                        "00ff",
                        "{\n  \"a\": 1\n}",
                        "it's \\ here",
                        "12.50"
                    ],
                    [null, null, null, null, null, null, null, null, null]
                ]),
            ),
        ),
        "SELECT * FROM nope" => (
            422,
            error(
                "002003",
                "SQL compilation error:\nObject 'NOPE' does not exist or not authorized.",
            ),
        ),
        "SELECT * FROM need_warehouse" => (
            422,
            error(
                "000606",
                "No active warehouse selected in the current session.",
            ),
        ),
        "INSERT INTO items (name) VALUES ('tea'), ('coffee')" => {
            let mut v = result(&[("number of rows inserted", "fixed", 0)], json!([["2"]]));
            v["stats"] = json!({"numRowsInserted": 2});
            (200, v)
        }
        "SHOW TERSE DATABASES" => (
            200,
            result(
                &[
                    ("created_on", "timestamp_ltz", 3),
                    ("name", "text", 0),
                    ("kind", "text", 0),
                ],
                json!([
                    ["1704067200.000", "SHOP", "STANDARD"],
                    ["1704067200.000", "ANALYTICS", "STANDARD"]
                ]),
            ),
        ),
        s if s.starts_with("SELECT table_schema, table_name, table_type") => (
            200,
            result(
                &[
                    ("TABLE_SCHEMA", "text", 0),
                    ("TABLE_NAME", "text", 0),
                    ("TABLE_TYPE", "text", 0),
                ],
                json!([
                    ["PUBLIC", "ITEMS", "BASE TABLE"],
                    ["PUBLIC", "CHEAP", "VIEW"]
                ]),
            ),
        ),
        s if s.starts_with("SELECT column_name, CASE") => (
            200,
            result(
                &[
                    ("COLUMN_NAME", "text", 0),
                    ("TYPE", "text", 0),
                    ("NULLABLE", "boolean", 0),
                    ("COLUMN_DEFAULT", "text", 0),
                    ("PK", "boolean", 0),
                ],
                json!([
                    ["ID", "NUMBER(38,0)", "false", null, "false"],
                    ["NAME", "VARCHAR(100)", "true", null, "false"]
                ]),
            ),
        ),
        s if s.starts_with("SHOW PRIMARY KEYS IN TABLE") => (
            200,
            result(
                &[
                    ("created_on", "timestamp_ltz", 3),
                    ("table_name", "text", 0),
                    ("column_name", "text", 0),
                ],
                json!([["1704067200.000", "ITEMS", "ID"]]),
            ),
        ),
        s if s.starts_with("EXECUTE IMMEDIATE $$") && s.contains("nope") => (
            422,
            error(
                "002003",
                "Uncaught exception of type 'STATEMENT_ERROR': Object 'NOPE' does not exist.",
            ),
        ),
        s if s.starts_with("EXECUTE IMMEDIATE $$") => (
            200,
            result(&[("anonymous block", "fixed", 0)], json!([["3"]])),
        ),
        _ => (
            422,
            error("001003", &format!("unexpected statement: {sql}")),
        ),
    }
}

fn login<'a>(account: &'a str, password: &'a str, key_file: &'a str) -> Login<'a> {
    Login {
        account,
        user: "alice",
        password,
        key_file,
        warehouse: "COMPUTE_WH",
        role: "ANALYST",
        database: "SHOP.SALES",
    }
}

#[tokio::test]
async fn snowflake_against_a_stand_in() {
    let (base, state) = mock_snowflake().await;
    // Only this test file talks to Snowflake, so one address for all.
    std::env::set_var("TABLERUSTIN_SNOWFLAKE_API", &base);

    // A wrong token is explained.
    let err = Snowflake::connect(&login("myorg-acct", "wrong", ""))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("refused the sign-in (401)"), "{err}");

    let sf = Snowflake::connect(&login(
        "https://myorg-acct.snowflakecomputing.com/",
        TOKEN,
        "",
    ))
    .await
    .unwrap();
    // The context goes with every request.
    let body = state.lock().unwrap().bodies.last().cloned().unwrap();
    assert_eq!(body["database"], "SHOP");
    assert_eq!(body["schema"], "SALES");
    assert_eq!(body["warehouse"], "COMPUTE_WH");
    assert_eq!(body["role"], "ANALYST");
    assert_eq!(body["parameters"]["MULTI_STATEMENT_COUNT"], "1");

    // Busy: asked again.
    assert_eq!(sf.run("SELECT 42").await.unwrap().cell(0, 0), Some("42"));
    // Still running: polled until done.
    assert_eq!(
        sf.run("SELECT * FROM slow").await.unwrap().cell(0, 0),
        Some("1")
    );
    // Every partition is read, compressed or not.
    let big = sf.run("SELECT * FROM big").await.unwrap();
    let ns: Vec<&str> = big.rows.iter().map(|r| r[0].as_deref().unwrap()).collect();
    assert_eq!(ns, ["1", "2", "3", "4", "5"]);

    let typed = sf.run("SELECT * FROM typed").await.unwrap();
    let row: Vec<Option<&str>> = typed.rows[0].iter().map(|c| c.as_deref()).collect();
    assert_eq!(
        row,
        [
            Some("2024-01-01"),
            Some("12:34:56.789"),
            Some("2024-01-01 00:00:00.123456"),
            Some("2024-01-01 07:00:00 +07:00"),
            Some("true"),
            Some("0x00FF"),
            Some("{\n  \"a\": 1\n}"),
            Some("it's \\ here"),
            Some("12.50"),
        ]
    );
    assert!(typed.rows[1].iter().all(Option::is_none));

    let mut literals = Vec::new();
    sf.for_each_row_literal("SELECT * FROM typed", |_, r| {
        literals.push(r.to_vec());
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        literals[0],
        [
            "'2024-01-01'",
            "'12:34:56.789'",
            "'2024-01-01 00:00:00.123456'",
            "'2024-01-01 07:00:00 +07:00'",
            "TRUE",
            "X'00FF'",
            "PARSE_JSON('{\n  \"a\": 1\n}')",
            r"'it''s \\ here'",
            "12.50",
        ]
    );
    assert!(literals[1].iter().all(|l| l == "NULL"));

    let err = sf
        .run("SELECT * FROM nope")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.starts_with("SQL compilation error:"), "{err}");
    let err = sf
        .run("SELECT * FROM need_warehouse")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("Choose a warehouse"), "{err}");

    let ins = sf
        .run("INSERT INTO items (name) VALUES ('tea'), ('coffee')")
        .await
        .unwrap();
    assert_eq!(ins.rows_affected, 2);

    // Grid edits run as one scripting block that rolls back on error.
    let n = sf
        .run_transaction(vec![
            "UPDATE items SET name = 'x' WHERE id = 1;".into(),
            "DELETE FROM items WHERE id = 2".into(),
        ])
        .await
        .unwrap();
    assert_eq!(n, 3);
    let sent = state.lock().unwrap().bodies.last().unwrap()["statement"].clone();
    let sent = sent.as_str().unwrap();
    assert!(sent.contains("BEGIN TRANSACTION;"), "{sent}");
    assert!(
        sent.contains("    DELETE FROM items WHERE id = 2;\n"),
        "{sent}"
    );
    assert!(sent.contains("ROLLBACK;"), "{sent}");
    let err = sf
        .run_transaction(vec!["DELETE FROM nope".into()])
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.ends_with("Nothing was changed."), "{err}");

    // Key pair: the JWT is signed with the key and names its fingerprint.
    let sf = Snowflake::connect(&login("myorg-acct", "", KEY))
        .await
        .unwrap();
    let claims = state.lock().unwrap().claims.clone().unwrap();
    assert_eq!(claims["iss"], format!("MYORG-ACCT.ALICE.{FINGERPRINT}"));
    assert_eq!(claims["sub"], "MYORG-ACCT.ALICE");
    let lifetime = claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap();
    assert!(lifetime <= 3600, "{lifetime}");
    assert_eq!(
        sf.run("SELECT CURRENT_VERSION()").await.unwrap().cell(0, 0),
        Some("9.30.2")
    );

    // An encrypted key needs its passphrase.
    let err = Snowflake::connect(&login("myorg-acct", "", KEY_ENC))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("enter its passphrase"), "{err}");
    Snowflake::connect(&login("myorg-acct", "test-passphrase", KEY_ENC))
        .await
        .unwrap();
    // Encrypted with 3DES, as Snowflake's guide does it.
    Snowflake::connect(&login("myorg-acct", "test-passphrase", KEY_DES3))
        .await
        .unwrap();
    assert!(Snowflake::connect(&login("myorg-acct", "wrong", KEY_DES3))
        .await
        .is_err());

    // Through Database, as the app uses it.
    let mut cfg = ConnectionConfig::for_engine(Engine::Snowflake);
    cfg.host = "myorg-acct".into();
    cfg.user = "alice".into();
    cfg.password = TOKEN.into();
    cfg.database = "SHOP".into();
    let db = Database::connect(&cfg).await.unwrap();
    assert_eq!(db.server_version().await.unwrap(), "Snowflake 9.30.2");
    let tables = db.tables().await.unwrap();
    assert_eq!(tables.len(), 2);
    assert!(tables[1].is_view);
    let t = tables[0].table_ref();
    let cols = db.columns(&t).await.unwrap();
    assert_eq!(cols.len(), 2);
    assert!(cols[0].primary_key && !cols[0].nullable);
    assert!(!cols[1].primary_key && cols[1].nullable);
    let (names, current) = db.databases().await.unwrap();
    assert_eq!(names, ["ANALYTICS", "SHOP"]);
    assert_eq!(current, "SHOP");
}
