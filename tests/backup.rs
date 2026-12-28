//! Backup and restore round trips.
//!
//! SQLite always runs. The server tests run when these are set:
//! - `TABLERUSTIN_TEST_PG` / `TABLERUSTIN_TEST_MYSQL` = `host:port:user:password:database`
//!   (the database is wiped: use a scratch one)
//! - `TABLERUSTIN_TEST_S3` = `endpoint:bucket` (path-style, any key works, e.g. moto)
//! - `TABLERUSTIN_TEST_SSH` = `host:port:user:password` (needs the sftp subsystem)
//! - `TABLERUSTIN_TEST_FTP` = `host:port:user:password`
//! - `TABLERUSTIN_TEST_COCKROACH` = like PostgreSQL
//! - `TABLERUSTIN_TEST_LIBSQL` = the sqld URL (the database is wiped)
//! - `TABLERUSTIN_TEST_MSSQL` / `TABLERUSTIN_TEST_CLICKHOUSE` = like PostgreSQL
//!   (ClickHouse on its HTTP port)

use std::path::Path;

use tablerustin::backup::dump::{backup_to_file, BackupFormat};
use tablerustin::backup::restore::{detect, restore_file, SourceKind};
use tablerustin::backup::storage::Destination;
use tablerustin::config::{ConnectionConfig, DbKind, Engine};
use tablerustin::db::Database;

fn server(var: &str, kind: DbKind) -> Option<ConnectionConfig> {
    let spec = std::env::var(var).ok()?;
    let p: Vec<&str> = spec.splitn(5, ':').collect();
    let mut cfg = ConnectionConfig::new(kind);
    cfg.host = p[0].into();
    cfg.port = p[1].parse().unwrap();
    cfg.user = p[2].into();
    cfg.password = p[3].into();
    cfg.database = p.get(4).unwrap_or(&"").to_string();
    Some(cfg)
}

fn sqlite(path: &Path) -> ConnectionConfig {
    let mut cfg = ConnectionConfig::new(DbKind::Sqlite);
    cfg.database = path.display().to_string();
    cfg
}

const PG_SEED: &str = "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
             CREATE TABLE customers (id serial PRIMARY KEY, name text NOT NULL, email text UNIQUE,
               born date, meta jsonb, balance numeric(10,2) DEFAULT 0, vip boolean DEFAULT false, photo bytea);
             CREATE TABLE orders (id bigserial PRIMARY KEY, customer_id int NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
               total numeric(10,2) CHECK (total >= 0), note text, placed timestamptz DEFAULT now());
             CREATE INDEX orders_customer_idx ON orders(customer_id);
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
             INSERT INTO customers (name, email, born, meta, balance, vip, photo) VALUES
               ('Zoë O''Brien', 'zoe@example.com', '1990-02-03', '{\"tier\": \"gold\"}', 12.50, true, '\\x00ff10'),
               ('Bob \"Tables\"; DROP', NULL, NULL, NULL, 0, false, NULL),
               (E'line\\nbreak\\ttab \\\\ slash', 'c@example.com', NULL, '[1,2]', -3.25, false, '\\x');
             INSERT INTO orders (customer_id, total, note) VALUES (1, 150.00, 'first'), (1, 20, NULL), (3, 101, '✓ unicode');
             DELETE FROM orders WHERE id = 2;";

/// Builds a small shop: two tables with a foreign key, an index, a view,
/// awkward values and an auto-increment counter part-way through.
async fn seed(db: &Database) {
    let cockroach;
    let script = match db.kind {
        // Plain sequences for serial columns, as in PostgreSQL.
        DbKind::Postgres if db.engine == Engine::CockroachDb => {
            cockroach = format!(
                "SET serial_normalization = 'sql_sequence'; {}",
                PG_SEED.replace("DROP TABLE IF EXISTS customers;", "DROP TABLE IF EXISTS customers; DROP SEQUENCE IF EXISTS customers_id_seq; DROP SEQUENCE IF EXISTS orders_id_seq;")
            );
            cockroach.as_str()
        }
        DbKind::Postgres => PG_SEED,
        DbKind::DuckDb => {
            "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
             DROP SEQUENCE IF EXISTS customers_id_seq; DROP SEQUENCE IF EXISTS orders_id_seq;
             CREATE SEQUENCE customers_id_seq; CREATE SEQUENCE orders_id_seq;
             CREATE TABLE customers (id INTEGER PRIMARY KEY DEFAULT nextval('customers_id_seq'), name VARCHAR NOT NULL,
               email VARCHAR UNIQUE, born DATE, meta VARCHAR, balance DECIMAL(10,2) DEFAULT 0, vip BOOLEAN DEFAULT false,
               photo BLOB, tags VARCHAR[]);
             CREATE TABLE orders (id BIGINT PRIMARY KEY DEFAULT nextval('orders_id_seq'),
               customer_id INTEGER NOT NULL REFERENCES customers(id),
               total DECIMAL(10,2) CHECK (total >= 0), note VARCHAR, placed TIMESTAMP DEFAULT current_timestamp);
             CREATE INDEX orders_customer_idx ON orders(customer_id);
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
             INSERT INTO customers (name, email, born, meta, balance, vip, photo, tags) VALUES
               ('Zoë O''Brien', 'zoe@example.com', '1990-02-03', '{\"tier\": \"gold\"}', 12.50, true, '\\x00\\xFF\\x10'::BLOB, ['a', 'b,c']),
               ('Bob \"Tables\"; DROP', NULL, NULL, NULL, 0, false, NULL, NULL),
               ('line' || chr(10) || 'break' || chr(9) || 'tab \\ slash', 'c@example.com', NULL, '[1,2]', -3.25, false, ''::BLOB, []);
             INSERT INTO orders (customer_id, total, note) VALUES (1, 150.00, 'first'), (1, 20, NULL), (3, 101, '✓ unicode');
             DELETE FROM orders WHERE id = 2;"
        }
        DbKind::MySql => {
            "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
             CREATE TABLE customers (id int AUTO_INCREMENT PRIMARY KEY, name varchar(200) NOT NULL, email varchar(200) UNIQUE,
               born date, meta json, balance decimal(10,2) DEFAULT 0, vip tinyint(1) DEFAULT 0, photo blob);
             CREATE TABLE orders (id bigint AUTO_INCREMENT PRIMARY KEY, customer_id int NOT NULL,
               total decimal(10,2), note text, placed datetime DEFAULT CURRENT_TIMESTAMP,
               KEY orders_customer_idx (customer_id),
               CONSTRAINT orders_customer_fk FOREIGN KEY (customer_id) REFERENCES customers(id) ON DELETE CASCADE);
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
             INSERT INTO customers (name, email, born, meta, balance, vip, photo) VALUES
               ('Zoë O''Brien', 'zoe@example.com', '1990-02-03', '{\"tier\": \"gold\"}', 12.50, 1, X'00ff10'),
               ('Bob \"Tables\"; DROP', NULL, NULL, NULL, 0, 0, NULL),
               ('line\\nbreak\\ttab \\\\ slash', 'c@example.com', NULL, '[1,2]', -3.25, 0, X'');
             INSERT INTO orders (customer_id, total, note) VALUES (1, 150.00, 'first'), (1, 20, NULL), (3, 101, '✓ unicode');
             DELETE FROM orders WHERE id = 2;"
        }
        DbKind::MsSql => {
            "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
             CREATE TABLE customers (id int IDENTITY(1,1) PRIMARY KEY, name nvarchar(200) NOT NULL,
               email nvarchar(200) UNIQUE, born date, meta nvarchar(max), balance decimal(10,2) DEFAULT 0,
               vip bit DEFAULT 0, photo varbinary(max), seen datetime DEFAULT GETDATE(),
               label AS (UPPER(name)), ver rowversion);
             CREATE TABLE orders (id bigint IDENTITY(1,1) PRIMARY KEY,
               customer_id int NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
               total decimal(10,2) CHECK (total >= 0), note nvarchar(max), placed datetime2 DEFAULT SYSDATETIME());
             CREATE INDEX orders_customer_idx ON orders(customer_id);
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
             INSERT INTO customers (name, email, born, meta, balance, vip, photo, seen) VALUES
               (N'Zoë O''Brien', 'zoe@example.com', '1990-02-03', N'{\"tier\": \"gold\"}', 12.50, 1, 0x00ff10, '2024-01-02T03:04:05.997'),
               (N'Bob \"Tables\"; DROP', NULL, NULL, NULL, 0, 0, NULL, NULL),
               (N'line' + CHAR(10) + N'break' + CHAR(9) + N'tab \\ slash', 'c@example.com', NULL, N'[1,2]', -3.25, 0, 0x, NULL);
             INSERT INTO orders (customer_id, total, note) VALUES (1, 150.00, N'first'), (1, 20, NULL), (3, 101, N'✓ unicode');
             DELETE FROM orders WHERE id = 2;"
        }
        DbKind::ClickHouse => {
            "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
             CREATE TABLE customers (id UInt32, name String, email Nullable(String), born Nullable(Date),
               meta Nullable(String), balance Decimal(10,2) DEFAULT 0, vip Bool DEFAULT false,
               photo Nullable(String), tags Array(String), attrs Map(String, UInt8))
               ENGINE = MergeTree ORDER BY id;
             CREATE TABLE orders (id UInt64, customer_id UInt32, total Decimal(10,2), note Nullable(String),
               placed DateTime DEFAULT now(), INDEX orders_customer_idx customer_id TYPE minmax GRANULARITY 1)
               ENGINE = MergeTree ORDER BY id;
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
             INSERT INTO customers (id, name, email, born, meta, balance, vip, photo, tags, attrs) VALUES
               (1, 'Zoë O''Brien', 'zoe@example.com', '1990-02-03', '{\"tier\": \"gold\"}', 12.50, true, unhex('00ff10'), ['a', 'b,c'], {'k': 1}),
               (2, 'Bob \"Tables\"; DROP', NULL, NULL, NULL, 0, false, NULL, [], {}),
               (3, 'line\\nbreak\\ttab \\\\ slash', 'c@example.com', NULL, '[1,2]', -3.25, false, '', ['(x)'], {});
             INSERT INTO orders (id, customer_id, total, note) VALUES (1, 1, 150.00, 'first'), (2, 1, 20, NULL), (3, 3, 101, '✓ unicode');
             DELETE FROM orders WHERE id = 2;"
        }
        DbKind::Sqlite => {
            "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
             CREATE TABLE customers (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, email TEXT UNIQUE,
               born TEXT, meta TEXT, balance REAL DEFAULT 0, vip INTEGER DEFAULT 0, photo BLOB);
             CREATE TABLE orders (id INTEGER PRIMARY KEY AUTOINCREMENT, customer_id INTEGER NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
               total REAL CHECK (total >= 0), note TEXT, placed TEXT DEFAULT CURRENT_TIMESTAMP);
             CREATE INDEX orders_customer_idx ON orders(customer_id);
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100;
             CREATE TRIGGER customers_touch AFTER UPDATE ON customers BEGIN UPDATE customers SET vip = vip WHERE id = NEW.id; END;
             INSERT INTO customers (name, email, born, meta, balance, vip, photo) VALUES
               ('Zoë O''Brien', 'zoe@example.com', '1990-02-03', '{\"tier\": \"gold\"}', 12.5, 1, X'00ff10'),
               ('Bob \"Tables\"; DROP', NULL, NULL, NULL, 0, 0, NULL),
               ('line' || char(10) || 'break' || char(9) || 'tab \\ slash', 'c@example.com', NULL, '[1,2]', -3.25, 0, X'');
             INSERT INTO orders (customer_id, total, note) VALUES (1, 150.0, 'first'), (1, 20, NULL), (3, 101, '✓ unicode');
             DELETE FROM orders WHERE id = 2;"
        }
        DbKind::Redis | DbKind::MongoDb => unreachable!("not a SQL database"),
        // Tested against a stand-in in tests/snowflake.rs.
        DbKind::Snowflake => unreachable!("no local Snowflake server"),
    };
    let statements = tablerustin::sql::split_statements(db.kind, script);
    for o in db.run_script(statements).await {
        if let Err(e) = &o.result {
            panic!("seed failed: {e}\n{}", o.sql);
        }
    }
}

/// Everything a restore must bring back, as text.
async fn snapshot(db: &Database) -> String {
    let q = |sql: &str| sql.to_string();
    let photo = match db.kind {
        DbKind::Postgres => "encode(photo, 'hex')",
        DbKind::DuckDb => "hex(photo), tags",
        DbKind::MsSql => "CONVERT(varchar(max), photo, 2), seen, label",
        DbKind::ClickHouse => "hex(photo), tags, attrs",
        _ => "hex(photo)",
    };
    let queries = [
        q(&format!(
            "SELECT id, name, email, born, meta, balance, vip, {photo} FROM customers ORDER BY id"
        )),
        q("SELECT id, customer_id, total, note FROM orders ORDER BY id"),
        q("SELECT id, total FROM big_orders ORDER BY id"),
    ];
    let mut out = String::new();
    for sql in queries {
        let rs = db
            .run(&sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:#}"));
        for row in rs.rows {
            out.push_str(&format!("{row:?}\n"));
        }
    }
    out
}

/// Checks behaviour that only survives if constraints and counters were
/// restored too.
async fn check_constraints(db: &Database) {
    if db.kind == DbKind::ClickHouse {
        // No counters, keys or unique constraints: only the index.
        let idx = db
            .indexes(&tablerustin::sql::TableRef::new(None, "orders"))
            .await
            .unwrap();
        assert!(
            idx.iter().any(|i| i.name == "orders_customer_idx"),
            "index missing: {idx:?}"
        );
        return;
    }
    // The counter continues after the highest id.
    db.run("INSERT INTO orders (customer_id, total, note) VALUES (2, 5, 'after restore')")
        .await
        .unwrap();
    let rs = db.run("SELECT max(id) FROM orders").await.unwrap();
    assert_eq!(rs.cell(0, 0), Some("4"), "auto-increment was not restored");
    // Foreign key and unique constraint.
    if db.kind == DbKind::Sqlite {
        db.run("PRAGMA foreign_keys = ON").await.unwrap();
    }
    // Each LibSQL request runs on a fresh connection, where the pragma
    // above is off again.
    if db.engine != Engine::LibSql {
        assert!(
            db.run("INSERT INTO orders (customer_id, total) VALUES (999, 1)")
                .await
                .is_err(),
            "foreign key was not restored"
        );
    }
    assert!(
        db.run("INSERT INTO customers (name, email) VALUES ('dup', 'zoe@example.com')")
            .await
            .is_err(),
        "unique constraint was not restored"
    );
    let idx = db
        .indexes(&tablerustin::sql::TableRef::new(
            match db.kind {
                DbKind::Postgres => Some("public"),
                DbKind::DuckDb => Some("main"),
                DbKind::MsSql => Some("dbo"),
                _ => None,
            },
            "orders",
        ))
        .await
        .unwrap();
    assert!(
        idx.iter().any(|i| i.name == "orders_customer_idx"),
        "index missing: {idx:?}"
    );
}

async fn round_trip(cfg: &ConnectionConfig, format: BackupFormat, dir: &Path) {
    let db = Database::connect(cfg).await.unwrap();
    seed(&db).await;
    let before = snapshot(&db).await;
    let file = dir.join(format!("backup.{}", format.extension(db.kind)));
    let stats = backup_to_file(&db, cfg, format, &file).await.unwrap();
    assert!(stats.bytes > 0);

    // Wreck the database, then restore over the wreckage.
    let wreck = match db.kind {
        DbKind::ClickHouse => {
            "ALTER TABLE customers UPDATE name = 'changed' WHERE 1 SETTINGS mutations_sync = 2; \
             TRUNCATE TABLE orders; DROP VIEW big_orders"
        }
        _ => "UPDATE customers SET name = 'changed'; DELETE FROM orders; DROP VIEW big_orders",
    };
    for o in db
        .run_script(tablerustin::sql::split_statements(db.kind, wreck))
        .await
    {
        assert!(o.result.is_ok(), "{:?}", o.result.err());
    }
    let report = restore_file(&db, cfg, &file)
        .await
        .unwrap_or_else(|e| panic!("restore of {:?} {:?} failed: {e:#}", db.kind, format));
    assert!(!report.summary().is_empty());
    assert_eq!(snapshot(&db).await, before, "{:?} {:?}", db.kind, format);
    check_constraints(&db).await;
    db.close().await;
}

#[tokio::test]
async fn sqlite_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("shop.sqlite"));
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    round_trip(&cfg, BackupFormat::Native, dir.path()).await;
    assert_eq!(
        detect(&dir.path().join("backup.sqlite")).unwrap(),
        SourceKind::SqliteFile
    );
    assert_eq!(
        detect(&dir.path().join("backup.sql.gz")).unwrap(),
        SourceKind::Sql { gzip: true }
    );
}

#[tokio::test]
async fn sqlite_backup_restores_into_another_file() {
    let dir = tempfile::tempdir().unwrap();
    let a = sqlite(&dir.path().join("a.sqlite"));
    let b = sqlite(&dir.path().join("b.sqlite"));
    let src = Database::connect(&a).await.unwrap();
    seed(&src).await;
    let before = snapshot(&src).await;
    let file = dir.path().join("a.sql.gz");
    backup_to_file(&src, &a, BackupFormat::Sql, &file)
        .await
        .unwrap();
    let dst = Database::connect(&b).await.unwrap();
    restore_file(&dst, &b, &file).await.unwrap();
    assert_eq!(snapshot(&dst).await, before);

    // A plain .sql written by hand restores as well.
    let plain = dir.path().join("hand.sql");
    std::fs::write(&plain, "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);\nINSERT INTO notes VALUES (1, 'a;b');\n").unwrap();
    assert_eq!(detect(&plain).unwrap(), SourceKind::Sql { gzip: false });
    restore_file(&dst, &b, &plain).await.unwrap();
    let rs = dst.run("SELECT body FROM notes").await.unwrap();
    assert_eq!(rs.cell(0, 0), Some("a;b"));
}

#[tokio::test]
async fn failed_restore_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("shop.sqlite"));
    let db = Database::connect(&cfg).await.unwrap();
    seed(&db).await;
    let before = snapshot(&db).await;
    let bad = dir.path().join("bad.sql");
    std::fs::write(
        &bad,
        "DELETE FROM orders;\nINSERT INTO nowhere VALUES (1);\n",
    )
    .unwrap();
    assert!(restore_file(&db, &cfg, &bad).await.is_err());
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn postgres_round_trips() {
    let Some(cfg) = server("TABLERUSTIN_TEST_PG", DbKind::Postgres) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    if tablerustin::backup::dump::find_tool(&["pg_dump"]).is_some() {
        round_trip(&cfg, BackupFormat::Native, dir.path()).await;
        assert_eq!(
            detect(&dir.path().join("backup.dump")).unwrap(),
            SourceKind::PgCustom
        );
    }
}

#[tokio::test]
async fn duckdb_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ConnectionConfig::for_engine(Engine::DuckDb);
    cfg.database = dir.path().join("shop.duckdb").display().to_string();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    round_trip(&cfg, BackupFormat::Native, dir.path()).await;
    assert_eq!(
        detect(&dir.path().join("backup.duckdb")).unwrap(),
        SourceKind::DuckDbFile
    );
    // A DuckDB file restores into a different DuckDB database.
    let mut copy = ConnectionConfig::for_engine(Engine::DuckDb);
    copy.database = dir.path().join("backup.duckdb").display().to_string();
    let src = Database::connect(&copy).await.unwrap();
    let before = snapshot(&src).await;
    drop(src);
    let mut other = ConnectionConfig::for_engine(Engine::DuckDb);
    other.database = dir.path().join("other.duckdb").display().to_string();
    let dst = Database::connect(&other).await.unwrap();
    restore_file(&dst, &other, &dir.path().join("backup.duckdb"))
        .await
        .unwrap();
    assert_eq!(snapshot(&dst).await, before);
    // ...but not into SQLite.
    let lite = sqlite(&dir.path().join("x.sqlite"));
    let lite_db = Database::connect(&lite).await.unwrap();
    assert!(
        restore_file(&lite_db, &lite, &dir.path().join("backup.duckdb"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cockroach_round_trips() {
    let Some(mut cfg) = server("TABLERUSTIN_TEST_COCKROACH", DbKind::Postgres) else {
        return;
    };
    cfg.set_engine(Engine::CockroachDb);
    let dir = tempfile::tempdir().unwrap();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    // No native tool for CockroachDB here.
    let db = Database::connect(&cfg).await.unwrap();
    assert!(
        backup_to_file(&db, &cfg, BackupFormat::Native, &dir.path().join("x.dump"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn libsql_round_trips() {
    let Ok(url) = std::env::var("TABLERUSTIN_TEST_LIBSQL") else {
        return;
    };
    let mut cfg = ConnectionConfig::for_engine(Engine::LibSql);
    cfg.host = url;
    let dir = tempfile::tempdir().unwrap();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    // A SQLite file restores into LibSQL.
    let file = dir.path().join("shop.sqlite");
    let lite = sqlite(&file);
    let lite_db = Database::connect(&lite).await.unwrap();
    seed(&lite_db).await;
    let before = snapshot(&lite_db).await;
    lite_db.close().await;
    let db = Database::connect(&cfg).await.unwrap();
    restore_file(&db, &cfg, &file).await.unwrap();
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn mysql_round_trips() {
    let Some(cfg) = server("TABLERUSTIN_TEST_MYSQL", DbKind::MySql) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    if tablerustin::backup::dump::find_tool(&["mysqldump", "mariadb-dump"]).is_some() {
        round_trip(&cfg, BackupFormat::Native, dir.path()).await;
    }
}

#[tokio::test]
async fn mssql_round_trips() {
    let Some(mut cfg) = server("TABLERUSTIN_TEST_MSSQL", DbKind::MsSql) else {
        return;
    };
    cfg.trust_server_cert = true;
    let dir = tempfile::tempdir().unwrap();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    // The unique constraint comes back as a constraint, not an index.
    let db = Database::connect(&cfg).await.unwrap();
    let idx = db
        .indexes(&tablerustin::sql::TableRef::new(Some("dbo"), "customers"))
        .await
        .unwrap();
    assert!(
        idx.iter().all(|i| i.constraint) && idx.len() == 2,
        "{idx:?}"
    );
    assert_eq!(
        BackupFormat::available(Engine::SqlServer),
        [BackupFormat::Sql]
    );
}

#[tokio::test]
async fn clickhouse_round_trips() {
    let Some(cfg) = server("TABLERUSTIN_TEST_CLICKHOUSE", DbKind::ClickHouse) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    round_trip(&cfg, BackupFormat::Sql, dir.path()).await;
    // The backup does not name the database, so it restores into another.
    let db = Database::connect(&cfg).await.unwrap();
    let before = snapshot(&db).await;
    db.run("CREATE DATABASE IF NOT EXISTS tr_copy")
        .await
        .unwrap();
    let mut other = cfg.clone();
    other.database = "tr_copy".into();
    let copy = Database::connect(&other).await.unwrap();
    restore_file(&copy, &other, &dir.path().join("backup.sql.gz"))
        .await
        .unwrap();
    assert_eq!(snapshot(&copy).await, before);
    db.run("DROP DATABASE tr_copy").await.unwrap();
}

async fn destination_round_trip(dest: Destination) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.bin");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let stamp = uuid::Uuid::new_v4().simple().to_string();
    let a = format!("job-{stamp}-1.sql.gz");
    let b = format!("job-{stamp}-2.sql.gz");
    dest.upload(&src, &a).await.unwrap();
    dest.upload(&src, &b).await.unwrap();
    let listed = dest.list(&format!("job-{stamp}-")).await.unwrap();
    assert_eq!(
        listed.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        [a.as_str(), b.as_str()]
    );
    assert!(
        listed.iter().all(|f| f.size == data.len() as u64),
        "{listed:?}"
    );
    let back = dir.path().join("back.bin");
    dest.download(&a, &back).await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), data);
    dest.delete(&a).await.unwrap();
    dest.delete(&b).await.unwrap();
    assert!(dest
        .list(&format!("job-{stamp}-"))
        .await
        .unwrap()
        .is_empty());
    dest.test().await.unwrap();
}

#[tokio::test]
async fn s3_destination() {
    let Ok(spec) = std::env::var("TABLERUSTIN_TEST_S3") else {
        return;
    };
    let (endpoint, bucket) = spec.rsplit_once(':').unwrap();
    destination_round_trip(Destination::S3 {
        endpoint: endpoint.into(),
        region: "us-east-1".into(),
        bucket: bucket.into(),
        prefix: "nightly/shop".into(),
        access_key: "test".into(),
        secret_key: "test".into(),
        path_style: true,
    })
    .await;
}

#[tokio::test]
async fn sftp_destination() {
    let Ok(spec) = std::env::var("TABLERUSTIN_TEST_SSH") else {
        return;
    };
    let p: Vec<&str> = spec.splitn(4, ':').collect();
    let ssh = tablerustin::ssh::SshConfig {
        enabled: true,
        host: p[0].into(),
        port: p[1].parse().unwrap(),
        user: p[2].into(),
        password: p[3].into(),
        ..Default::default()
    };
    destination_round_trip(Destination::Sftp {
        ssh,
        folder: format!("tr-backups/{}", uuid::Uuid::new_v4().simple()),
    })
    .await;
}

#[tokio::test]
async fn ftp_destination() {
    let Ok(spec) = std::env::var("TABLERUSTIN_TEST_FTP") else {
        return;
    };
    let p: Vec<&str> = spec.splitn(4, ':').collect();
    destination_round_trip(Destination::Ftp {
        host: p[0].into(),
        port: p[1].parse().unwrap(),
        user: p[2].into(),
        password: p[3].into(),
        folder: "nested/backups".into(),
        tls: false,
    })
    .await;
}

#[tokio::test]
async fn job_runs_uploads_and_prunes() {
    use tablerustin::backup::jobs::{run_job, BackupJob, RunLog, Schedule};
    use tablerustin::config::ConnectionStore;
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("shop.sqlite"));
    let db = Database::connect(&cfg).await.unwrap();
    seed(&db).await;
    let before = snapshot(&db).await;
    db.close().await;
    let mut store = ConnectionStore::empty(dir.path().join("connections.json"));
    store.upsert(cfg.clone());
    let folder = dir.path().join("backups");
    let mut job = BackupJob::new(&cfg.id);
    job.name = "Nightly shop".into();
    job.keep = 2;
    job.schedule = Schedule::Manual;
    job.destination = Destination::Local {
        folder: folder.display().to_string(),
    };
    let log = RunLog::at(dir.path());
    for _ in 0..3 {
        let run = run_job(&job, &store, &log, false, &|_| {}).await;
        assert!(run.ok, "{}", run.message);
        assert!(run.message.contains("2 tables"), "{}", run.message);
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }
    let files = job.destination.list(&job.file_prefix()).await.unwrap();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(
        files[0].name.starts_with("nightly-shop-shop-"),
        "{}",
        files[0].name
    );
    assert_eq!(log.runs().len(), 3);

    // The newest backup restores into a fresh database.
    let latest = folder.join(&files[1].name);
    let other = sqlite(&dir.path().join("restored.sqlite"));
    let db2 = Database::connect(&other).await.unwrap();
    restore_file(&db2, &other, &latest).await.unwrap();
    assert_eq!(snapshot(&db2).await, before);

    // A deleted connection fails with a clear message.
    job.connection_id = "gone".into();
    let run = run_job(&job, &store, &log, false, &|_| {}).await;
    assert!(!run.ok);
    assert!(run.message.contains("deleted"), "{}", run.message);
    assert!(log.state()[&job.id].last_error.is_some());
}

#[tokio::test]
async fn a_job_leaves_the_files_of_others_alone() {
    use tablerustin::backup::jobs::{run_job, BackupJob, RunLog, Schedule};
    use tablerustin::config::ConnectionStore;
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("db.sqlite"));
    std::fs::write(&cfg.database, b"").unwrap();
    let mut store = ConnectionStore::empty(dir.path().join("connections.json"));
    store.upsert(cfg.clone());
    let folder = dir.path().join("backups");
    let log = RunLog::at(dir.path());
    let job = |name: &str| {
        let mut job = BackupJob::new(&cfg.id);
        job.name = name.into();
        job.keep = 1;
        job.schedule = Schedule::Manual;
        job.destination = Destination::Local {
            folder: folder.display().to_string(),
        };
        job
    };
    // The last two only differ in their id.
    let jobs = [job("Shop prod"), job("Shop"), job("Shop")];
    let mut newest = Vec::new();
    for _ in 0..2 {
        newest.clear();
        for j in &jobs {
            let run = run_job(j, &store, &log, false, &|_| {}).await;
            assert!(run.ok, "{}", run.message);
            newest.push(run.file.unwrap());
        }
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }
    let mut left: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    newest.sort();
    assert_eq!(left, newest);
}

async fn run_all(db: &Database, script: &str) {
    for o in db
        .run_script(tablerustin::sql::split_statements(db.kind, script))
        .await
    {
        if let Err(e) = &o.result {
            panic!("{e}\n{}", o.sql);
        }
    }
}

async fn all_rows(db: &Database, sql: &str) -> Vec<Vec<Option<String>>> {
    db.run(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:#}"))
        .rows
}

/// Generated columns are computed again, not inserted, by a backup and by
/// an export as INSERT statements.
async fn generated_columns_round_trip(cfg: &ConnectionConfig, ddl: &str) {
    use tablerustin::export::{export_query, Format};
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(cfg).await.unwrap();
    run_all(&db, "DROP TABLE IF EXISTS tr_gen").await;
    run_all(&db, ddl).await;
    run_all(&db, "INSERT INTO tr_gen (a) VALUES (1), (2)").await;
    let select = "SELECT a, b FROM tr_gen ORDER BY a";
    let before = all_rows(&db, select).await;
    assert_eq!(before[1][1].as_deref(), Some("4"));
    let table = db
        .tables()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == "tr_gen")
        .unwrap()
        .table_ref();
    let script = dir.path().join("rows.sql");
    let query = format!("SELECT * FROM {}", table.qualified(db.kind));
    export_query(&db, &query, &table, Format::SqlInsert, &script)
        .await
        .unwrap();
    let file = dir.path().join("b.sql.gz");
    backup_to_file(&db, cfg, BackupFormat::Sql, &file)
        .await
        .unwrap();
    run_all(&db, "DELETE FROM tr_gen").await;
    run_all(&db, &std::fs::read_to_string(&script).unwrap()).await;
    assert_eq!(all_rows(&db, select).await, before, "export");
    run_all(&db, "DELETE FROM tr_gen").await;
    restore_file(&db, cfg, &file).await.unwrap();
    assert_eq!(all_rows(&db, select).await, before, "backup");
    // It still is a generated column.
    run_all(&db, "INSERT INTO tr_gen (a) VALUES (5)").await;
    let last = all_rows(&db, "SELECT b FROM tr_gen WHERE a = 5").await;
    assert_eq!(last[0][0].as_deref(), Some("10"));
    run_all(&db, "DROP TABLE tr_gen").await;
    db.close().await;
}

#[tokio::test]
async fn generated_columns_survive() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("g.sqlite"));
    std::fs::write(&cfg.database, b"").unwrap();
    let ddl = "CREATE TABLE tr_gen (a INTEGER, b INTEGER GENERATED ALWAYS AS (a * 2) STORED, c AS (a + 1))";
    generated_columns_round_trip(&cfg, ddl).await;
    let mut cfg = ConnectionConfig::new(DbKind::DuckDb);
    cfg.database = dir.path().join("g.duckdb").display().to_string();
    let ddl = "CREATE TABLE tr_gen (a INTEGER, b INTEGER GENERATED ALWAYS AS (a * 2))";
    generated_columns_round_trip(&cfg, ddl).await;
}

/// A scratch database of its own on the same server, so that this can run
/// beside the other tests.
async fn scratch(cfg: &ConnectionConfig, name: &str) -> ConnectionConfig {
    let db = Database::connect(cfg).await.unwrap();
    run_all(&db, &format!("DROP DATABASE IF EXISTS {name}")).await;
    run_all(&db, &format!("CREATE DATABASE {name}")).await;
    db.close().await;
    let mut cfg = cfg.clone();
    cfg.database = name.into();
    cfg
}

#[tokio::test]
async fn mysql_generated_columns_survive() {
    let Some(cfg) = server("TABLERUSTIN_TEST_MYSQL", DbKind::MySql) else {
        return;
    };
    let cfg = scratch(&cfg, "tr_generated").await;
    let ddl = "CREATE TABLE tr_gen (a INT, b INT GENERATED ALWAYS AS (a * 2) STORED, \
               c INT GENERATED ALWAYS AS (a + 1) VIRTUAL, d TIMESTAMP DEFAULT CURRENT_TIMESTAMP)";
    generated_columns_round_trip(&cfg, ddl).await;
}

const PG_OBJECTS: &str = r#"
CREATE SCHEMA other;
CREATE TYPE other.mood AS ENUM ('it''s ok', 'sad');
CREATE DOMAIN price AS numeric(10,2) DEFAULT 1 NOT NULL CONSTRAINT positive CHECK (VALUE > 0);
CREATE TYPE pair AS (a int, "B b" text);
CREATE FUNCTION twice(x int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT x * 2; $$;
CREATE TABLE things (
  id int GENERATED ALWAYS AS IDENTITY (START WITH 10 INCREMENT BY 5) PRIMARY KEY,
  n int DEFAULT twice(21), d int GENERATED ALWAYS AS (n + 1) STORED,
  m other.mood, p price, q pair, log text);
CREATE TABLE byd (id int GENERATED BY DEFAULT AS IDENTITY, v int);
CREATE FUNCTION all_things() RETURNS SETOF things LANGUAGE sql AS $$ SELECT * FROM things $$;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS
  $$ BEGIN NEW.log := 'touched; ' || NEW.n; RETURN NEW; END $$;
CREATE TRIGGER touch BEFORE UPDATE ON things FOR EACH ROW EXECUTE FUNCTION touch();
CREATE PROCEDURE clear_byd() LANGUAGE sql AS $$ DELETE FROM byd $$;
CREATE VIEW z_base AS SELECT id, d FROM things;
CREATE VIEW a_top AS SELECT * FROM z_base WHERE d > 0;
CREATE MATERIALIZED VIEW mv AS SELECT count(*) AS n FROM a_top;
CREATE UNIQUE INDEX mv_n ON mv(n);
CREATE FUNCTION tops() RETURNS SETOF a_top LANGUAGE sql AS $$ SELECT * FROM a_top $$;
CREATE TABLE parts (a int, b text, PRIMARY KEY (a)) PARTITION BY RANGE (a);
CREATE INDEX parts_b ON parts(b);
CREATE TABLE a_low PARTITION OF parts FOR VALUES FROM (0) TO (10);
CREATE TABLE a_high PARTITION OF parts FOR VALUES FROM (10) TO (99) PARTITION BY LIST (a);
CREATE TABLE a_a PARTITION OF a_high DEFAULT;
CREATE TABLE base (a int); CREATE TABLE kid (b int) INHERITS (base);
INSERT INTO base VALUES (1); INSERT INTO kid VALUES (2, 3);
INSERT INTO things (m, p, q) VALUES ('sad', 5, ROW(1, 'x')), ('it''s ok', 2, NULL);
INSERT INTO byd (id, v) VALUES (7, 1);
INSERT INTO parts VALUES (1, 'one'), (50, 'fifty');
REFRESH MATERIALIZED VIEW mv;
"#;

#[tokio::test]
async fn postgres_types_functions_and_partitions_survive() {
    let Some(cfg) = server("TABLERUSTIN_TEST_PG", DbKind::Postgres) else {
        return;
    };
    let from = scratch(&cfg, "tr_objects_a").await;
    let to = scratch(&cfg, "tr_objects_b").await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("b.sql.gz");
    let db = Database::connect(&from).await.unwrap();
    run_all(&db, PG_OBJECTS).await;
    let checks = [
        "SELECT id, n, d, m, p, q, log FROM things ORDER BY id",
        "SELECT * FROM a_top ORDER BY id",
        "SELECT * FROM mv",
        "SELECT id FROM tops() ORDER BY id",
        "SELECT id FROM all_things() ORDER BY id",
        "SELECT * FROM parts ORDER BY a",
        "SELECT * FROM ONLY base",
        "SELECT * FROM kid",
        "SELECT c.relname, c.relkind::text, c.relispartition FROM pg_class c \
         WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r','p','v','m','i','I') ORDER BY 1",
        "SELECT attrelid::regclass::text, attname, attidentity::text, attgenerated::text, attnotnull \
         FROM pg_attribute WHERE attnum > 0 AND attrelid IN (SELECT oid FROM pg_class \
         WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r','p')) ORDER BY 1, attnum",
        "SELECT conrelid::regclass::text, conname, pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE connamespace = 'public'::regnamespace ORDER BY 1, 2",
    ];
    let mut before = Vec::new();
    for c in checks {
        before.push(all_rows(&db, c).await);
    }
    backup_to_file(&db, &from, BackupFormat::Sql, &file)
        .await
        .unwrap();
    // Into an empty database, and over the one it came from.
    for cfg in [&to, &from] {
        let db = Database::connect(cfg).await.unwrap();
        restore_file(&db, cfg, &file)
            .await
            .unwrap_or_else(|e| panic!("{e:#}"));
        for (c, b) in checks.iter().zip(&before) {
            assert_eq!(&all_rows(&db, c).await, b, "{c}");
        }
        // Counters go on, the trigger fires, the enum and domain still check.
        run_all(
            &db,
            "INSERT INTO things (m, p) VALUES ('sad', 1); INSERT INTO byd (v) VALUES (1); \
             UPDATE things SET n = 3 WHERE id = 20; CALL clear_byd()",
        )
        .await;
        let r = all_rows(&db, "SELECT log FROM things WHERE id = 20").await;
        assert_eq!(r[0][0].as_deref(), Some("touched; 3"));
        assert!(db
            .run("INSERT INTO things (m, p) VALUES ('sad', 0)")
            .await
            .is_err());
        assert!(db
            .run("INSERT INTO things (m, p) VALUES ('glad', 1)")
            .await
            .is_err());
        db.close().await;
    }
    db.close().await;
}

/// Rows of tables without a primary key are found by all their values.
async fn edit_without_key(db: &Database, table: &str, column: &str, value: &str) {
    use tablerustin::sql::{typed_edit_sql, RowEdit, TableRef};
    let t = TableRef::new(None, table);
    let columns = db.columns(&t).await.unwrap();
    let rs = db.run(&format!("SELECT * FROM {table}")).await.unwrap();
    for row in &rs.rows {
        let key: Vec<_> = rs
            .columns
            .iter()
            .cloned()
            .zip(row.iter().cloned())
            .collect();
        let edit = RowEdit::Update {
            key: key.clone(),
            changes: vec![(column.into(), Some(value.into()))],
        };
        let sql = typed_edit_sql(db.kind, &t, &edit, &columns);
        let n = db
            .run_edits(vec![sql.clone()])
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:#}"));
        assert_eq!(n, 1, "{sql}");
        // A copy holds the same bytes, not their hex text.
        let copy = RowEdit::Insert {
            values: key.clone(),
        };
        let sql = typed_edit_sql(db.kind, &t, &copy, &columns);
        db.run_edits(vec![sql]).await.unwrap();
        // The row is not as it was: nothing matches, and that is an error.
        let gone = RowEdit::Update {
            key: vec![(rs.columns[0].clone(), Some("-12345".into()))],
            changes: vec![(column.into(), Some(value.into()))],
        };
        let sql = typed_edit_sql(db.kind, &t, &gone, &columns);
        let err = db.run_edits(vec![sql]).await.unwrap_err();
        assert!(err.to_string().contains("No row matches"), "{err}");
    }
}

#[tokio::test]
async fn rows_without_a_key_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("k.sqlite"));
    std::fs::write(&cfg.database, b"").unwrap();
    let db = Database::connect(&cfg).await.unwrap();
    run_all(
        &db,
        "CREATE TABLE tr_nokey (a, r REAL, b BLOB, note TEXT);
         INSERT INTO tr_nokey VALUES (5, 0.1, X'FF00AB', 'x'), ('5b', 1e300, X'00', 'y'), (1.5, 2, X'', 'z')",
    )
    .await;
    edit_without_key(&db, "tr_nokey", "note", "new").await;
    let blobs = all_rows(
        &db,
        "SELECT hex(b), typeof(b), count(*) FROM tr_nokey GROUP BY 1, 2 ORDER BY 1",
    )
    .await;
    let blobs: Vec<_> = blobs
        .iter()
        .map(|r| r.iter().flatten().cloned().collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(blobs, [" blob 2", "00 blob 2", "FF00AB blob 2"]);
    db.close().await;
}

#[tokio::test]
async fn postgres_rows_without_a_key_are_found() {
    let Some(cfg) = server("TABLERUSTIN_TEST_PG", DbKind::Postgres) else {
        return;
    };
    let cfg = scratch(&cfg, "tr_nokey_db").await;
    let db = Database::connect(&cfg).await.unwrap();
    run_all(
        &db,
        "CREATE TABLE tr_nokey (a int, j json, js json[], p point, x xml, c char(5), f real, b bytea, note text);
         INSERT INTO tr_nokey VALUES (1, '{\"a\": 1}', ARRAY['{}'::json], '(1,2)', '<a/>', 'ab', 0.1, '\\xff00', 'x')",
    )
    .await;
    edit_without_key(&db, "tr_nokey", "note", "new").await;
    db.close().await;
}

#[tokio::test]
async fn mysql_rows_without_a_key_are_found() {
    let Some(cfg) = server("TABLERUSTIN_TEST_MYSQL", DbKind::MySql) else {
        return;
    };
    let cfg = scratch(&cfg, "tr_nokey_db").await;
    let db = Database::connect(&cfg).await.unwrap();
    run_all(
        &db,
        "CREATE TABLE tr_nokey (a int, j json, f float, d double, b varbinary(9), bl blob, note varchar(20));
         INSERT INTO tr_nokey VALUES (1, '{\"a\": 1}', 0.1, 0.1, X'FF00AB', X'00', 'x')",
    )
    .await;
    edit_without_key(&db, "tr_nokey", "note", "new").await;
    let n = all_rows(
        &db,
        "SELECT count(*) FROM tr_nokey WHERE b = X'FF00AB' AND bl = X'00'",
    )
    .await;
    assert_eq!(n[0][0].as_deref(), Some("2"));
    // Scripts with their own delimiter, as the mysql client takes them.
    run_all(
        &db,
        "DELIMITER //\nCREATE PROCEDURE tr_p()\nBEGIN\n  SELECT 1;\n  SELECT ';';\nEND //\nDELIMITER ;\nCALL tr_p();",
    )
    .await;
    db.close().await;
}

#[tokio::test]
async fn contains_finds_wildcard_characters() {
    use tablerustin::sql::{Filter, FilterOp};
    let dir = tempfile::tempdir().unwrap();
    let mut duck = ConnectionConfig::new(DbKind::DuckDb);
    duck.database = dir.path().join("c.duckdb").display().to_string();
    let lite = sqlite(&dir.path().join("c.sqlite"));
    std::fs::write(&lite.database, b"").unwrap();
    let mut all = vec![lite, duck];
    for (var, kind) in [
        ("TABLERUSTIN_TEST_PG", DbKind::Postgres),
        ("TABLERUSTIN_TEST_MYSQL", DbKind::MySql),
    ] {
        if let Some(cfg) = server(var, kind) {
            all.push(scratch(&cfg, "tr_contains").await);
        }
    }
    for cfg in all {
        let db = Database::connect(&cfg).await.unwrap();
        let slash = tablerustin::sql::quote_literal(db.kind, Some("a\\b"));
        run_all(
            &db,
            &format!("CREATE TABLE c (v varchar(20)); INSERT INTO c VALUES ('first_name'), ('50% off'), ('plain'), ({slash})"),
        )
        .await;
        for (v, n) in [
            ("first_name", "1"),
            ("_", "1"),
            ("50%", "1"),
            ("lai", "1"),
            ("a\\b", "1"),
            ("x_y", "0"),
        ] {
            let f = Filter {
                enabled: true,
                column: "v".into(),
                op: FilterOp::Contains,
                value: v.into(),
            };
            let sql = format!("SELECT count(*) FROM c WHERE {}", f.to_sql(db.kind));
            assert_eq!(all_rows(&db, &sql).await[0][0].as_deref(), Some(n), "{sql}");
        }
        db.close().await;
    }
}

/// Backs up a database made by `ddl`, restores it over itself and into
/// `other`, and expects `queries` to answer the same.
async fn comes_back(cfg: &ConnectionConfig, other: &ConnectionConfig, ddl: &str, queries: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("b.sql.gz");
    let db = Database::connect(cfg).await.unwrap();
    run_all(&db, ddl).await;
    let mut before = Vec::new();
    for q in queries {
        before.push(all_rows(&db, q).await);
    }
    backup_to_file(&db, cfg, BackupFormat::Sql, &file)
        .await
        .unwrap();
    for to in [cfg, other] {
        let db = Database::connect(to).await.unwrap();
        restore_file(&db, to, &file).await.unwrap();
        for (q, rows) in queries.iter().zip(&before) {
            assert_eq!(&all_rows(&db, q).await, rows, "{q}");
        }
        db.close().await;
    }
    db.close().await;
}

#[tokio::test]
async fn sqlite_tables_in_any_order_survive() {
    let dir = tempfile::tempdir().unwrap();
    let ddl = "PRAGMA foreign_keys = OFF;
        CREATE TABLE child (id INTEGER PRIMARY KEY, p INT REFERENCES Parent(id) ON DELETE CASCADE);
        CREATE TABLE parent (id INTEGER PRIMARY KEY, up INT REFERENCES child(id));
        INSERT INTO parent VALUES (1, 10), (2, NULL);
        INSERT INTO child VALUES (10, 1), (11, 2), (12, 99);
        CREATE TABLE sqlite3_notes (x);
        INSERT INTO sqlite3_notes VALUES (1);
        CREATE VIEW v AS SELECT id FROM parent -- all of them
        ;
        CREATE VIEW w AS SELECT * FROM v;
        CREATE VIRTUAL TABLE words USING fts5(body);
        INSERT INTO words VALUES ('hello world');
        PRAGMA foreign_keys = ON;";
    let queries = [
        "SELECT * FROM child",
        "SELECT * FROM parent",
        "SELECT * FROM sqlite3_notes",
        "SELECT * FROM w",
        "SELECT * FROM words WHERE words MATCH 'hello'",
        "PRAGMA foreign_keys",
    ];
    let (a, b) = (dir.path().join("a.sqlite"), dir.path().join("b.sqlite"));
    std::fs::write(&a, b"").unwrap();
    comes_back(&sqlite(&a), &sqlite(&b), ddl, &queries).await;
    let db = Database::connect(&sqlite(&a)).await.unwrap();
    let tables = db.tables().await.unwrap();
    assert!(tables.iter().any(|t| t.name == "sqlite3_notes"));
}

#[tokio::test]
async fn sqlite_shell_dumps_restore() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = sqlite(&dir.path().join("a.sqlite"));
    let file = dir.path().join("dump.sql");
    let dump = "PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\n\
                CREATE TABLE c(p INT REFERENCES p(id));\nINSERT INTO c VALUES(1);\n\
                CREATE TABLE p(id INTEGER PRIMARY KEY);\nINSERT INTO p VALUES(1);\nCOMMIT;\n";
    std::fs::write(&file, dump).unwrap();
    let db = Database::connect(&cfg).await.unwrap();
    restore_file(&db, &cfg, &file).await.unwrap();
    assert_eq!(all_rows(&db, "SELECT * FROM c, p").await.len(), 1);
}

#[tokio::test]
async fn a_failed_commit_leaves_no_transaction_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(&sqlite(&dir.path().join("a.sqlite")))
        .await
        .unwrap();
    run_all(
        &db,
        "CREATE TABLE p (id INTEGER PRIMARY KEY);
         CREATE TABLE c (p INT REFERENCES p(id) DEFERRABLE INITIALLY DEFERRED);",
    )
    .await;
    let insert = |n: i32| vec![format!("INSERT INTO c VALUES ({n})")];
    let e = db.run_edits(insert(9)).await.unwrap_err().to_string();
    assert!(e.contains("Nothing was changed"), "{e}");
    assert!(all_rows(&db, "SELECT * FROM c").await.is_empty());
    run_all(&db, "INSERT INTO p VALUES (1)").await;
    db.run_edits(insert(1)).await.unwrap();
}

#[tokio::test]
async fn mysql_views_and_zeros_survive() {
    let Some(cfg) = server("TABLERUSTIN_TEST_MYSQL", DbKind::MySql) else {
        return;
    };
    let a = scratch(&cfg, "tr_zeros").await;
    let b = scratch(&cfg, "tr_zeros_copy").await;
    let ddl = "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, d DATE);
        SET sql_mode = 'NO_AUTO_VALUE_ON_ZERO';
        INSERT INTO t VALUES (1, NULL), (0, '0000-00-00');
        CREATE VIEW z AS SELECT id FROM t;
        CREATE VIEW m AS SELECT t.id FROM (t JOIN z b ON b.id = t.id);
        CREATE VIEW a AS SELECT z.id, 'm' AS m FROM z JOIN m ON m.id = z.id;";
    let queries = ["SELECT * FROM t ORDER BY id", "SELECT * FROM a ORDER BY id"];
    comes_back(&a, &b, ddl, &queries).await;

    // What a script sets does not outlive it, even if it fails.
    let db = Database::connect(&a).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.sql");
    std::fs::write(&bad, "SET FOREIGN_KEY_CHECKS = 0; SELECT * FROM nope;").unwrap();
    assert!(restore_file(&db, &a, &bad).await.is_err());
    let rows = all_rows(&db, "SELECT @@foreign_key_checks").await;
    assert_eq!(rows[0][0].as_deref(), Some("1"));
}

#[tokio::test]
async fn postgres_sequences_keep_their_limits() {
    let Some(cfg) = server("TABLERUSTIN_TEST_PG", DbKind::Postgres) else {
        return;
    };
    let a = scratch(&cfg, "tr_sequences").await;
    let b = scratch(&cfg, "tr_sequences_copy").await;
    let ddl = "CREATE SEQUENCE s MINVALUE 5 MAXVALUE 7 CYCLE; SELECT nextval('s');
        CREATE SEQUENCE down INCREMENT -1; CREATE SEQUENCE small AS smallint;";
    let queries = ["SELECT * FROM pg_sequences ORDER BY sequencename"];
    comes_back(&a, &b, ddl, &queries).await;
}
