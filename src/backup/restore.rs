//! Restoring a backup file into a connection.
//!
//! Recognised files, by content rather than name:
//!
//! * SQL scripts, plain or gzip-compressed: TableRustin backups,
//!   `mysqldump` output, `pg_dump` plain output, any `.sql` file.
//! * `pg_dump` custom-format archives (restored with `pg_restore`).
//! * SQLite and DuckDB database files (their contents are copied in).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;

use super::dump::{self, find_tool};
use crate::config::{ConnectionConfig, DbKind};
use crate::db::Database;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Sql { gzip: bool },
    PgCustom,
    SqliteFile,
    DuckDbFile,
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Sql { gzip: false } => "SQL script",
            SourceKind::Sql { gzip: true } => "SQL script (gzip)",
            SourceKind::PgCustom => "pg_dump archive",
            SourceKind::SqliteFile => "SQLite database file",
            SourceKind::DuckDbFile => "DuckDB database file",
        }
    }
}

/// Looks at the first bytes of `path` to tell what kind of backup it is.
pub fn detect(path: &Path) -> Result<SourceKind> {
    let mut head = [0u8; 16];
    let n = std::fs::File::open(path)
        .with_context(|| format!("could not open {}", path.display()))?
        .read(&mut head)?;
    let head = &head[..n];
    Ok(if head.starts_with(&[0x1f, 0x8b]) {
        SourceKind::Sql { gzip: true }
    } else if head.starts_with(b"PGDMP") {
        SourceKind::PgCustom
    } else if head.starts_with(b"SQLite format 3\0") {
        SourceKind::SqliteFile
    } else if crate::duck::is_duckdb_file(head) {
        SourceKind::DuckDbFile
    } else {
        SourceKind::Sql { gzip: false }
    })
}

#[derive(Debug, Default, Clone)]
pub struct RestoreReport {
    pub statements: usize,
    pub tool: Option<String>,
}

impl RestoreReport {
    pub fn summary(&self) -> String {
        match &self.tool {
            Some(t) => format!("with {t}"),
            None if self.statements == 1 => "1 statement".into(),
            None => format!("{} statements", self.statements),
        }
    }
}

/// Reads a SQL script, decompressing it if needed.
pub fn read_script(path: &Path, gzip: bool) -> Result<String> {
    String::from_utf8(read_bytes(path, gzip)?)
        .map_err(|_| anyhow::anyhow!("the file is not UTF-8 text"))
}

fn read_bytes(path: &Path, gzip: bool) -> Result<Vec<u8>> {
    let file =
        std::fs::File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let mut data = Vec::new();
    if gzip {
        GzDecoder::new(std::io::BufReader::new(file))
            .read_to_end(&mut data)
            .context("the file is not valid gzip data")?;
    } else {
        std::io::BufReader::new(file).read_to_end(&mut data)?;
    }
    Ok(data)
}

/// psql meta-commands and COPY ... FROM stdin need psql itself.
fn needs_psql(script: &str) -> bool {
    // In our own backups such a line is part of a value.
    !script.starts_with(dump::HEADER)
        && script.lines().any(|l| {
            let t = l.trim_start();
            t.starts_with('\\') || (t.starts_with("COPY ") && t.trim_end().ends_with("FROM stdin;"))
        })
}

fn is_mysqldump(script: &str) -> bool {
    let head: String = script.chars().take(400).collect();
    head.contains("-- MySQL dump") || head.contains("-- MariaDB dump")
}

/// Restores `path` into the database `db` is connected to.
pub async fn restore_file(
    db: &Database,
    cfg: &ConnectionConfig,
    path: &Path,
) -> Result<RestoreReport> {
    let kind = detect(path)?;
    match kind {
        SourceKind::PgCustom => {
            if db.kind != DbKind::Postgres {
                bail!("A pg_dump archive can only be restored into PostgreSQL.");
            }
            pg_restore(db, cfg, path).await
        }
        SourceKind::SqliteFile => {
            if db.kind != DbKind::Sqlite {
                bail!("A SQLite database file can only be restored into SQLite.");
            }
            // Turn the file into a script, then run it like any other.
            let mut source = ConnectionConfig::new(DbKind::Sqlite);
            source.database = path.display().to_string();
            let src = Database::connect(&source).await?;
            let mut buf: Vec<u8> = Vec::new();
            dump::write_sql(&src, &mut buf).await?;
            src.close().await;
            let script = String::from_utf8(buf)?;
            run_builtin(db, &script).await
        }
        SourceKind::DuckDbFile => {
            if db.kind != DbKind::DuckDb {
                bail!("A DuckDB database file can only be restored into DuckDB.");
            }
            let path_text = path.display().to_string();
            let duck =
                tokio::task::spawn_blocking(move || crate::duck::Duck::open_read_only(&path_text))
                    .await??;
            let src = Database::from_duck(duck);
            let mut buf: Vec<u8> = Vec::new();
            dump::write_sql(&src, &mut buf).await?;
            drop(src);
            let script = String::from_utf8(buf)?;
            run_builtin(db, &script).await
        }
        SourceKind::Sql { gzip } => {
            let bytes = read_bytes(path, gzip)?;
            let script = match String::from_utf8(bytes) {
                Ok(s) => s,
                // An old mysqldump without --hex-blob writes raw bytes:
                // only the mysql client can read those.
                Err(e)
                    if db.kind == DbKind::MySql
                        && is_mysqldump(&String::from_utf8_lossy(e.as_bytes())) =>
                {
                    let Some(tool) = find_tool(&["mysql", "mariadb"]) else {
                        bail!("This mysqldump file contains binary data; restoring it needs the mysql command-line client.");
                    };
                    return mysql_client(db, cfg, tool, e.into_bytes()).await;
                }
                Err(_) => bail!("The file is not UTF-8 text."),
            };
            match db.kind {
                DbKind::Postgres if needs_psql(&script) => psql(db, cfg, path, gzip).await,
                DbKind::MySql if is_mysqldump(&script) => match find_tool(&["mysql", "mariadb"]) {
                    Some(tool) => mysql_client(db, cfg, tool, script.into_bytes()).await,
                    None => run_builtin(db, &script).await,
                },
                _ => run_builtin(db, &script).await,
            }
        }
    }
}

/// Runs a script with TableRustin's own statement splitter. PostgreSQL and
/// SQLite run it in one transaction: on error nothing is changed. MySQL
/// commits each schema change by itself, so it stops at the first error.
pub async fn run_builtin(db: &Database, script: &str) -> Result<RestoreReport> {
    let statements: Vec<String> = crate::sql::split_statements(db.kind, script)
        .into_iter()
        .filter(|s| !crate::sql::strip_comments(s).trim().is_empty())
        .filter(|s| !ends_our_transaction(db.kind, s))
        .collect();
    let n = statements.len();
    if n == 0 {
        bail!("The file has no SQL statements.");
    }
    match db.kind {
        DbKind::Redis | DbKind::MongoDb => bail!("Restore is not available for this database."),
        // The sqlite3 shell's .dump turns foreign keys off as well.
        DbKind::Sqlite
            if script.starts_with(dump::HEADER) || statements.iter().any(|s| is_keys_off(s)) =>
        {
            db.run_restore(statements).await?;
        }
        DbKind::Postgres | DbKind::Sqlite | DbKind::DuckDb | DbKind::MsSql => {
            db.run_transaction(statements).await?;
        }
        // Snowflake commits each CREATE on its own, so a transaction
        // would not cover the tables a script makes.
        DbKind::MySql | DbKind::ClickHouse | DbKind::Snowflake => {
            let outcomes = db.run_script(statements).await;
            if let Some((i, o)) = outcomes.iter().enumerate().find(|(_, o)| o.result.is_err()) {
                bail!(
                    "Statement {} of {n} failed: {}\n\nWhile running: {}\n\nThe {} statements before it were applied ({} cannot roll back table changes).",
                    i + 1,
                    o.result.as_ref().err().cloned().unwrap_or_default(),
                    short(&o.sql),
                    i,
                    db.engine.label()
                );
            }
        }
    }
    Ok(RestoreReport {
        statements: n,
        tool: None,
    })
}

/// Whether a statement is the BEGIN or COMMIT of a script such as sqlite3's
/// `.dump`: these engines refuse a transaction inside the restore's own.
fn ends_our_transaction(kind: DbKind, stmt: &str) -> bool {
    matches!(kind, DbKind::Sqlite | DbKind::DuckDb)
        && matches!(
            crate::sql::first_keyword(stmt).as_str(),
            "BEGIN" | "COMMIT" | "END"
        )
}

/// Whether a statement is `PRAGMA foreign_keys=OFF`.
fn is_keys_off(stmt: &str) -> bool {
    let text: String = crate::sql::strip_comments(stmt)
        .split_whitespace()
        .collect();
    text.eq_ignore_ascii_case("PRAGMAforeign_keys=OFF")
}

fn short(sql: &str) -> String {
    let s: String = sql.chars().take(300).collect();
    if s.len() < sql.len() {
        format!("{s}…")
    } else {
        s
    }
}

async fn pg_restore(db: &Database, cfg: &ConnectionConfig, path: &Path) -> Result<RestoreReport> {
    let tool = find_tool(&["pg_restore"]).ok_or_else(|| {
        anyhow!("pg_restore was not found. Install the PostgreSQL client tools to restore pg_dump archives.")
    })?;
    let database = dump::current_database(db).await?;
    let mut cmd = dump::pg_command(&tool, db, cfg);
    cmd.args([
        "--clean",
        "--if-exists",
        "--no-owner",
        "--no-privileges",
        "--single-transaction",
        "--exit-on-error",
    ])
    .arg("--dbname")
    .arg(&database)
    .arg(path);
    run(cmd, "pg_restore").await?;
    Ok(RestoreReport {
        statements: 0,
        tool: Some("pg_restore".into()),
    })
}

async fn psql(
    db: &Database,
    cfg: &ConnectionConfig,
    path: &Path,
    gzip: bool,
) -> Result<RestoreReport> {
    let tool = find_tool(&["psql"]).ok_or_else(|| {
        anyhow!("This script was written by pg_dump and needs psql (COPY data or \\ commands). Install the PostgreSQL client tools.")
    })?;
    let database = dump::current_database(db).await?;
    // psql reads files only; decompress to a temporary file first.
    let plain: PathBuf;
    let _tmp;
    if gzip {
        let t = tempfile_in_cache("restore.sql")?;
        let mut out = std::fs::File::create(&t)?;
        let file = std::fs::File::open(path)?;
        std::io::copy(&mut GzDecoder::new(std::io::BufReader::new(file)), &mut out)?;
        plain = t.clone();
        _tmp = Some(TempPath(t));
    } else {
        plain = path.to_path_buf();
        _tmp = None;
    }
    let mut cmd = dump::pg_command(&tool, db, cfg);
    cmd.args(["-v", "ON_ERROR_STOP=1", "--single-transaction", "-q"])
        .arg("--dbname")
        .arg(&database)
        .arg("-f")
        .arg(&plain);
    run(cmd, "psql").await?;
    Ok(RestoreReport {
        statements: 0,
        tool: Some("psql".into()),
    })
}

async fn mysql_client(
    db: &Database,
    cfg: &ConnectionConfig,
    tool: PathBuf,
    script: Vec<u8>,
) -> Result<RestoreReport> {
    let database = dump::current_database(db).await?;
    let mut cmd = dump::mysql_command(&tool, db, cfg);
    cmd.arg(&database)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut child = cmd.spawn().context("could not start the mysql client")?;
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut stdin, &script);
        });
        let out = child.wait_with_output()?;
        let _ = writer.join();
        if !out.status.success() {
            bail!(
                "mysql failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    })
    .await??;
    Ok(RestoreReport {
        statements: 0,
        tool: Some(
            tool.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        ),
    })
}

async fn run(mut cmd: tokio::process::Command, what: &str) -> Result<()> {
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("could not start {what}"))?;
    if !out.status.success() {
        bail!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// A file deleted when dropped.
struct TempPath(PathBuf);

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A fresh path in the system temporary directory.
pub fn tempfile_in_cache(name: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("tablerustin");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{}-{name}", uuid::Uuid::new_v4())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_a_backup_do_not_need_psql() {
        assert!(needs_psql("\\connect shop\nSELECT 1;"));
        assert!(needs_psql("COPY t (a) FROM stdin;\n1\n\\.\n"));
        let ours = format!("{}\nINSERT INTO t VALUES ('a\n\\b');", dump::HEADER);
        assert!(!needs_psql(&ours));
    }

    #[test]
    fn spots_psql_only_scripts() {
        assert!(needs_psql("COPY public.t (a) FROM stdin;\n1\n\\.\n"));
        assert!(needs_psql("\\connect shop\n"));
        assert!(!needs_psql("INSERT INTO t VALUES ('COPY x FROM stdin;');"));
    }
}
