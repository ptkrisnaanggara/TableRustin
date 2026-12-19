//! Backup and restore round trips.
//!
//! SQLite always runs. The server tests run when these are set:
//! - `TABLERUSTIN_TEST_PG` / `TABLERUSTIN_TEST_MYSQL` = `host:port:user:password:database`
//!   (the database is wiped: use a scratch one)
//! - `TABLERUSTIN_TEST_S3` = `endpoint:bucket` (path-style, any key works, e.g. moto)
//! - `TABLERUSTIN_TEST_SSH` = `host:port:user:password` (needs the sftp subsystem)
//! - `TABLERUSTIN_TEST_FTP` = `host:port:user:password`

use std::path::Path;

use tablerustin::backup::dump::{backup_to_file, BackupFormat};
use tablerustin::backup::restore::{detect, restore_file, SourceKind};
use tablerustin::backup::storage::Destination;
use tablerustin::config::{ConnectionConfig, DbKind};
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

/// Builds a small shop: two tables with a foreign key, an index, a view,
/// awkward values and an auto-increment counter part-way through.
async fn seed(db: &Database) {
    let script = match db.kind {
        DbKind::Postgres => {
            "DROP VIEW IF EXISTS big_orders; DROP TABLE IF EXISTS orders; DROP TABLE IF EXISTS customers;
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
    assert!(
        db.run("INSERT INTO orders (customer_id, total) VALUES (999, 1)")
            .await
            .is_err(),
        "foreign key was not restored"
    );
    assert!(
        db.run("INSERT INTO customers (name, email) VALUES ('dup', 'zoe@example.com')")
            .await
            .is_err(),
        "unique constraint was not restored"
    );
    let idx = db
        .indexes(&tablerustin::sql::TableRef::new(
            (db.kind == DbKind::Postgres).then_some("public"),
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
    let wreck = "UPDATE customers SET name = 'changed'; DELETE FROM orders; DROP VIEW big_orders";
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
