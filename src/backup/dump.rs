//! Writing a database to a backup file.
//!
//! Two kinds of backup:
//!
//! * **SQL** (built in, works everywhere): a gzip-compressed script of
//!   `DROP` / `CREATE` / `INSERT` statements written by TableRustin itself,
//!   restorable by TableRustin or any SQL client.
//! * **Native**: the engine's own tool. `pg_dump` in its custom format for
//!   PostgreSQL, `mysqldump` (or `mariadb-dump`) for MySQL, and a copy of
//!   the database file (`VACUUM INTO`) for SQLite. These keep everything
//!   the engine knows about (types, functions, permissions...).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use super::pg::in_order;
use crate::config::{ConnectionConfig, DbKind, SslMode};
use crate::db::Database;
use crate::sql::{quote_ident, quote_literal, TableRef};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BackupFormat {
    /// TableRustin's own SQL script, gzip-compressed.
    #[default]
    Sql,
    /// pg_dump custom format / mysqldump / SQLite file copy.
    Native,
}

impl BackupFormat {
    pub const ALL: [BackupFormat; 2] = [BackupFormat::Sql, BackupFormat::Native];

    /// The formats `engine` supports.
    pub fn available(engine: crate::config::Engine) -> Vec<BackupFormat> {
        if engine.native_backup() {
            Self::ALL.to_vec()
        } else {
            vec![BackupFormat::Sql]
        }
    }

    /// Like [`BackupFormat::describe`], for one engine.
    pub fn describe_for(self, engine: crate::config::Engine) -> &'static str {
        match (self, engine.kind()) {
            (BackupFormat::Sql, DbKind::Postgres) if !engine.native_backup() => {
                "Tables, data, sequences, indexes, constraints and views, written by TableRustin."
            }
            (_, kind) => self.describe(kind),
        }
    }

    pub fn label(self, kind: DbKind) -> &'static str {
        match (self, kind) {
            (BackupFormat::Native, DbKind::Redis | DbKind::MongoDb) => "",
            (BackupFormat::Sql, _) => "SQL script",
            (BackupFormat::Native, DbKind::Postgres) => "pg_dump",
            (BackupFormat::Native, DbKind::MySql) => "mysqldump",
            (BackupFormat::Native, DbKind::Sqlite) => "Database file",
            (BackupFormat::Native, DbKind::DuckDb) => "Database file",
            (BackupFormat::Native, DbKind::MsSql | DbKind::ClickHouse | DbKind::Snowflake) => {
                "Not available"
            }
        }
    }

    pub fn extension(self, kind: DbKind) -> &'static str {
        match (self, kind) {
            (BackupFormat::Native, DbKind::Redis | DbKind::MongoDb) => "",
            (BackupFormat::Sql, _) => "sql.gz",
            (BackupFormat::Native, DbKind::Postgres) => "dump",
            (BackupFormat::Native, DbKind::MySql) => "sql.gz",
            (BackupFormat::Native, DbKind::Sqlite) => "sqlite",
            (BackupFormat::Native, DbKind::DuckDb) => "duckdb",
            (BackupFormat::Native, DbKind::MsSql | DbKind::ClickHouse | DbKind::Snowflake) => {
                "sql.gz"
            }
        }
    }

    pub fn describe(self, kind: DbKind) -> &'static str {
        match (self, kind) {
            (_, DbKind::Redis | DbKind::MongoDb) => "",
            (BackupFormat::Sql, DbKind::Postgres) => {
                "Tables, data, types, functions, sequences, indexes, constraints, views and \
                 triggers, written by TableRustin. Users, permissions, policies and comments \
                 are not included: use pg_dump for those."
            }
            (BackupFormat::Sql, DbKind::MySql) => {
                "Tables, data and views, written by TableRustin. Routines and events are not included."
            }
            (BackupFormat::Sql, DbKind::Sqlite) => {
                "Tables, data, indexes, views and triggers as a SQL script."
            }
            (BackupFormat::Sql, DbKind::DuckDb) => {
                "Schemas, sequences, tables, data, indexes and views as a SQL script."
            }
            (BackupFormat::Native, DbKind::DuckDb) => {
                "A copy of the database in a new DuckDB file (COPY FROM DATABASE)."
            }
            (BackupFormat::Sql, DbKind::MsSql) => {
                "Tables, data, keys, indexes, constraints and views, written by TableRustin. \
                 Procedures, functions and triggers are not included."
            }
            (BackupFormat::Sql, DbKind::ClickHouse) => {
                "Tables (with their engine and settings), data and views, written by TableRustin."
            }
            (BackupFormat::Sql, DbKind::Snowflake) => {
                "Tables and views of every schema, with their data, written by TableRustin. \
                 Stages, pipes, tasks and procedures are not included."
            }
            (BackupFormat::Native, DbKind::MsSql | DbKind::ClickHouse | DbKind::Snowflake) => {
                "TableRustin has no native backup for this engine."
            }
            (BackupFormat::Native, DbKind::Postgres) => {
                "Runs pg_dump (custom format). Needs the PostgreSQL client tools installed."
            }
            (BackupFormat::Native, DbKind::MySql) => {
                "Runs mysqldump or mariadb-dump. Needs the MySQL or MariaDB client installed."
            }
            (BackupFormat::Native, DbKind::Sqlite) => {
                "A consistent copy of the database file (VACUUM INTO)."
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DumpStats {
    pub tables: usize,
    pub rows: u64,
    /// Size of the backup file.
    pub bytes: u64,
    /// The external tool used, if any.
    pub tool: Option<String>,
}

impl DumpStats {
    /// E.g. "12 tables, 3,400 rows" or "pg_dump".
    pub fn summary(&self) -> String {
        if let Some(tool) = &self.tool {
            let tool = Path::new(tool)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| tool.clone());
            return format!("{} {} · {tool}", self.tables, plural(self.tables, "table"));
        }
        format!(
            "{} {}, {} {}",
            self.tables,
            plural(self.tables, "table"),
            group_digits(self.rows),
            plural(self.rows as usize, "row")
        )
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Backs up the database `db` is connected to into `path`.
/// `cfg` supplies the credentials an external tool needs.
pub async fn backup_to_file(
    db: &Database,
    cfg: &ConnectionConfig,
    format: BackupFormat,
    path: &Path,
) -> Result<DumpStats> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
    }
    let mut stats = match (format, db.kind) {
        (_, DbKind::Redis | DbKind::MongoDb) => {
            bail!("Backups are not available for this database.")
        }
        (BackupFormat::Sql, _) => {
            let file = std::fs::File::create(path)
                .with_context(|| format!("could not create {}", path.display()))?;
            let mut gz = GzEncoder::new(std::io::BufWriter::new(file), Compression::default());
            let stats = write_sql(db, &mut gz).await?;
            gz.finish()?.flush()?;
            stats
        }
        (BackupFormat::Native, DbKind::Sqlite) => {
            // VACUUM INTO refuses to overwrite.
            let _ = std::fs::remove_file(path);
            let target = path.display().to_string();
            db.run(&format!(
                "VACUUM INTO {}",
                quote_literal(DbKind::Sqlite, Some(&target))
            ))
            .await?;
            DumpStats {
                tables: db.tables().await?.len(),
                tool: Some("file copy".into()),
                ..Default::default()
            }
        }
        (BackupFormat::Native, _) if !db.engine.native_backup() => bail!(
            "{} has no native backup here. Choose the SQL script format.",
            db.engine.label()
        ),
        (BackupFormat::Native, DbKind::DuckDb) => {
            let _ = std::fs::remove_file(path);
            let duck = db
                .duck()
                .ok_or_else(|| anyhow!("not a DuckDB connection"))?;
            duck.copy_to_file(path).await?;
            DumpStats {
                tables: db.tables().await?.iter().filter(|t| !t.is_view).count(),
                tool: Some("file copy".into()),
                ..Default::default()
            }
        }
        (BackupFormat::Native, DbKind::Postgres) => pg_dump(db, cfg, path).await?,
        (BackupFormat::Native, DbKind::MySql) => mysqldump(db, cfg, path).await?,
        (BackupFormat::Native, DbKind::MsSql | DbKind::ClickHouse | DbKind::Snowflake) => {
            unreachable!("no native backup")
        }
    };
    stats.bytes = std::fs::metadata(path)?.len();
    Ok(stats)
}

/// The name of the database `db` is connected to.
pub async fn current_database(db: &Database) -> Result<String> {
    let sql = match db.kind {
        DbKind::Redis | DbKind::MongoDb => bail!("Backups are not available for this database."),
        DbKind::Postgres => "SELECT current_database()",
        DbKind::MySql => "SELECT DATABASE()",
        DbKind::Sqlite if db.engine == crate::config::Engine::CloudflareD1 => {
            return Ok(db.databases().await?.1)
        }
        DbKind::Sqlite => return Ok("main".into()),
        DbKind::DuckDb => "SELECT current_database()",
        DbKind::MsSql => "SELECT DB_NAME()",
        DbKind::ClickHouse => "SELECT currentDatabase()",
        DbKind::Snowflake => "SELECT CURRENT_DATABASE()",
    };
    db.run(sql)
        .await?
        .cell(0, 0)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("no database is selected"))
}

// ---- built-in SQL --------------------------------------------------------

pub(super) type Out<'a> = &'a mut (dyn Write + Send);

/// The first line of every SQL backup.
pub(super) const HEADER: &str = "-- TableRustin backup";

/// Writes a SQL script that recreates the database `db` is connected to.
pub async fn write_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let name = current_database(db).await.unwrap_or_default();
    writeln!(
        out,
        "{HEADER}\n-- Engine: {}\n-- Database: {name}\n-- Created: {}\n",
        db.engine.label(),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z")
    )?;
    match db.kind {
        DbKind::Redis | DbKind::MongoDb => bail!("Backups are not available for this database."),
        DbKind::Sqlite => sqlite_sql(db, out).await,
        DbKind::MySql => mysql_sql(db, out).await,
        DbKind::Postgres => super::pg::write(db, out).await,
        DbKind::DuckDb => duck_sql(db, out).await,
        DbKind::MsSql => mssql_sql(db, out).await,
        DbKind::ClickHouse => clickhouse_sql(db, out).await,
        DbKind::Snowflake => snowflake_sql(db, out).await,
    }
}

fn statement(sql: &str) -> String {
    let mut s = sql.trim();
    while let Some(rest) = s.strip_suffix(';') {
        s = rest.trim_end();
    }
    // A comment at the end would swallow the semicolon.
    let last = s.lines().last().unwrap_or_default();
    let end = if last.contains("--") { "\n;" } else { ";" };
    format!("{s}{end}")
}

async fn duck_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let k = DbKind::DuckDb;
    let mut stats = DumpStats::default();
    let here = "database_name = current_database() AND NOT internal AND NOT temporary";
    let q = |s: &str, n: &str| format!("{}.{}", quote_ident(k, s), quote_ident(k, n));
    let field = |r: &Vec<Option<String>>, i: usize| r[i].clone().unwrap_or_default();
    let tables = db
        .run(&format!(
            "SELECT schema_name, table_name, sql FROM duckdb_tables() WHERE {here} ORDER BY table_oid"
        ))
        .await?;
    let views = db
        .run(&format!(
            "SELECT schema_name, view_name, sql FROM duckdb_views() WHERE {here} ORDER BY view_oid"
        ))
        .await?;
    let sequences = db
        .run(
            "SELECT schema_name, sequence_name, COALESCE(last_value + increment_by, start_value), \
             increment_by, min_value, max_value, cycle FROM duckdb_sequences() \
             WHERE database_name = current_database() AND NOT temporary ORDER BY sequence_oid",
        )
        .await?;
    let schemas = db
        .run(
            "SELECT schema_name FROM duckdb_schemas() WHERE database_name = current_database() \
             AND NOT internal AND schema_name <> 'main' ORDER BY oid",
        )
        .await?;
    let indexes = db
        .run(
            "SELECT sql FROM duckdb_indexes() WHERE database_name = current_database() \
             AND sql IS NOT NULL ORDER BY index_oid",
        )
        .await?;

    for r in views.rows.iter().rev() {
        writeln!(
            out,
            "DROP VIEW IF EXISTS {};",
            q(&field(r, 0), &field(r, 1))
        )?;
    }
    for r in tables.rows.iter().rev() {
        writeln!(
            out,
            "DROP TABLE IF EXISTS {};",
            q(&field(r, 0), &field(r, 1))
        )?;
    }
    for r in &sequences.rows {
        writeln!(
            out,
            "DROP SEQUENCE IF EXISTS {};",
            q(&field(r, 0), &field(r, 1))
        )?;
    }
    writeln!(out)?;
    for r in &schemas.rows {
        writeln!(
            out,
            "CREATE SCHEMA IF NOT EXISTS {};",
            quote_ident(k, &field(r, 0))
        )?;
    }
    for r in &sequences.rows {
        let cycle = if field(r, 6) == "true" { " CYCLE" } else { "" };
        writeln!(
            out,
            "CREATE SEQUENCE {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {}{cycle};",
            q(&field(r, 0), &field(r, 1)),
            field(r, 2),
            field(r, 3),
            field(r, 4),
            field(r, 5)
        )?;
    }
    for r in &tables.rows {
        let (schema, name) = (field(r, 0), field(r, 1));
        writeln!(out, "\n-- Table {schema}.{name}")?;
        writeln!(out, "{}", statement(&field(r, 2)))?;
        insert_rows(db, &TableRef::new(Some(&schema), &name), out, &mut stats).await?;
        stats.tables += 1;
    }
    writeln!(out)?;
    for r in &indexes.rows {
        writeln!(out, "{}", statement(&field(r, 0)))?;
    }
    for r in &views.rows {
        writeln!(out, "{}", statement(&field(r, 2)))?;
    }
    Ok(stats)
}

/// Appends multi-row INSERTs for every row of `table`.
async fn insert_rows(
    db: &Database,
    table: &TableRef,
    out: Out<'_>,
    stats: &mut DumpStats,
) -> Result<()> {
    let kept = insertable_columns(db, table).await?;
    insert_columns(db, table, kept.as_deref(), out, stats).await
}

/// The columns a row can be inserted with, if some cannot: the server fills
/// in generated columns itself and refuses values for them.
pub async fn insertable_columns(db: &Database, table: &TableRef) -> Result<Option<Vec<String>>> {
    let name = quote_literal(db.kind, Some(&table.name));
    // (column, whether it is generated)
    let columns: Vec<(String, bool)> = match db.kind {
        DbKind::Sqlite => {
            let rs = db
                .run(&format!(
                    "SELECT name, hidden FROM pragma_table_xinfo({name}) WHERE hidden <> 1 ORDER BY cid"
                ))
                .await?;
            (0..rs.rows.len())
                .filter_map(|r| Some((rs.cell(r, 0)?.to_string(), rs.cell(r, 1) != Some("0"))))
                .collect()
        }
        DbKind::MySql => {
            // MySQL 8 also says DEFAULT_GENERATED, of a default.
            let rs = db
                .run(&format!(
                    "SELECT column_name, extra LIKE '%VIRTUAL%' OR extra LIKE '%STORED%' \
                     OR extra LIKE '%PERSISTENT%' FROM information_schema.columns \
                     WHERE table_schema = DATABASE() AND table_name = {name} ORDER BY ordinal_position"
                ))
                .await?;
            (0..rs.rows.len())
                .filter_map(|r| Some((rs.cell(r, 0)?.to_string(), rs.cell(r, 1) == Some("1"))))
                .collect()
        }
        DbKind::Postgres => {
            let extras = super::pg::table_extras(db, table).await?;
            db.columns(table)
                .await?
                .into_iter()
                .map(|c| {
                    let generated = extras.columns.get(&c.name).is_some_and(|x| x.generated);
                    (c.name, generated)
                })
                .collect()
        }
        DbKind::DuckDb => {
            // The catalog does not tell, but planning an INSERT does.
            let columns = db.columns(table).await?;
            let ddl = db.ddl(table, &columns).await?.to_ascii_uppercase();
            if !ddl.contains(" AS") {
                return Ok(None);
            }
            let t = table.qualified(db.kind);
            let mut out = Vec::new();
            for c in columns {
                let plan = db
                    .run(&format!(
                        "EXPLAIN INSERT INTO {t} ({}) VALUES (NULL)",
                        quote_ident(db.kind, &c.name)
                    ))
                    .await;
                let generated = plan
                    .err()
                    .is_some_and(|e| format!("{e:#}").contains("generated column"));
                out.push((c.name, generated));
            }
            out
        }
        _ => return Ok(None),
    };
    if !columns.iter().any(|(_, generated)| *generated) {
        return Ok(None);
    }
    Ok(Some(
        columns
            .into_iter()
            .filter(|(_, generated)| !generated)
            .map(|(name, _)| name)
            .collect(),
    ))
}

/// Like [`insert_rows`], for only some columns (`None`: all of them).
async fn insert_columns(
    db: &Database,
    table: &TableRef,
    columns: Option<&[String]>,
    out: Out<'_>,
    stats: &mut DumpStats,
) -> Result<()> {
    let source = Rows {
        columns,
        from: table.qualified(db.kind),
        clause: "",
    };
    insert_selected(db, table, source, out, stats).await
}

/// Which rows go into a table, and how.
pub(super) struct Rows<'a> {
    /// `None`: every column.
    pub columns: Option<&'a [String]>,
    /// What follows FROM.
    pub from: String,
    /// Stands between the column names and VALUES.
    pub clause: &'a str,
}

pub(super) async fn insert_selected(
    db: &Database,
    table: &TableRef,
    source: Rows<'_>,
    out: Out<'_>,
    stats: &mut DumpStats,
) -> Result<()> {
    let Rows {
        columns,
        from,
        clause,
    } = source;
    let kind = db.kind;
    // Every ClickHouse INSERT makes a new part on disk: fewer, bigger
    // ones. SQL Server takes at most 1000 rows in one VALUES list.
    let batch_size: usize = match kind {
        DbKind::ClickHouse => 10_000,
        _ => 200,
    };
    let qualified = table.qualified(kind);
    let select = match columns {
        Some(cols) => cols
            .iter()
            .map(|c| quote_ident(kind, c))
            .collect::<Vec<_>>()
            .join(", "),
        None => "*".into(),
    };
    let mut header = String::new();
    let mut batch: Vec<String> = Vec::with_capacity(batch_size);
    let mut rows = 0u64;
    // Snowflake refuses PARSE_JSON and the like in a VALUES list, so its
    // rows go in as SELECTs.
    let snowflake = kind == DbKind::Snowflake;
    let flush = |out: &mut (dyn Write + Send), header: &str, batch: &mut Vec<String>| {
        if batch.is_empty() {
            return Ok::<(), anyhow::Error>(());
        }
        let sep = if snowflake { "\nUNION ALL\n" } else { ",\n" };
        writeln!(out, "{header}{};", batch.join(sep))?;
        batch.clear();
        Ok(())
    };
    db.for_each_row_literal(
        &format!("SELECT {select} FROM {from}"),
        |cols, values: &[String]| {
            if header.is_empty() {
                let names: Vec<String> = cols.iter().map(|c| quote_ident(kind, c)).collect();
                header = if snowflake {
                    format!("INSERT INTO {qualified} ({})\n", names.join(", "))
                } else {
                    format!(
                        "INSERT INTO {qualified} ({}){clause} VALUES\n",
                        names.join(", ")
                    )
                };
            }
            batch.push(if snowflake {
                format!("SELECT {}", values.join(", "))
            } else {
                format!("({})", values.join(", "))
            });
            rows += 1;
            if batch.len() >= batch_size {
                flush(&mut *out, &header, &mut batch)?;
            }
            Ok(())
        },
    )
    .await?;
    flush(out, &header, &mut batch)?;
    stats.rows += rows;
    Ok(())
}

/// Puts `qualified` in place of the object name that follows `word` (TABLE
/// or VIEW) in a CREATE statement, so the object is restored into its own
/// schema rather than the session's.
fn qualify_create(ddl: &str, word: &str, qualified: &str) -> String {
    let upper = ddl.to_ascii_uppercase();
    let Some(at) = upper.find(&format!("{word} ")) else {
        return ddl.to_string();
    };
    let start = at + word.len() + 1;
    let rest = &ddl[start..];
    let skipped = rest.len() - rest.trim_start().len();
    let rest = rest.trim_start();
    let mut end = 0;
    let mut quoted = false;
    for (i, c) in rest.char_indices() {
        match c {
            '"' => quoted = !quoted,
            c if !quoted && (c.is_whitespace() || c == '(') => break,
            _ => {}
        }
        end = i + c.len_utf8();
    }
    format!("{}{qualified}{}", &ddl[..start + skipped], &rest[end..])
}

async fn snowflake_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let k = DbKind::Snowflake;
    let mut stats = DumpStats::default();
    let tables = db.tables().await?;
    let schemas: std::collections::BTreeSet<String> =
        tables.iter().filter_map(|t| t.schema.clone()).collect();
    for s in &schemas {
        writeln!(out, "CREATE SCHEMA IF NOT EXISTS {};", quote_ident(k, s))?;
    }
    writeln!(out)?;
    let ddl = |word: &'static str, t: &TableRef| {
        let name = t.qualified(k);
        async move {
            let rs = db
                .run(&format!(
                    "SELECT GET_DDL({}, {})",
                    quote_literal(k, Some(word)),
                    quote_literal(k, Some(&name))
                ))
                .await?;
            let text = rs.cell(0, 0).unwrap_or_default().to_string();
            Ok::<String, anyhow::Error>(statement(&qualify_create(&text, word, &name)))
        }
    };
    for t in tables.iter().filter(|t| !t.is_view) {
        let table = t.table_ref();
        writeln!(out, "-- Table {}", table.qualified(k))?;
        writeln!(out, "{}", ddl("TABLE", &table).await?)?;
        insert_rows(db, &table, out, &mut stats).await?;
        writeln!(out)?;
        stats.tables += 1;
    }
    for t in tables.iter().filter(|t| t.is_view) {
        let table = t.table_ref();
        writeln!(out, "-- View {}", table.qualified(k))?;
        writeln!(out, "{}\n", ddl("VIEW", &table).await?)?;
    }
    Ok(stats)
}

async fn sqlite_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let k = DbKind::Sqlite;
    let mut stats = DumpStats::default();
    // Checked at COMMIT, so tables can be filled in any order.
    writeln!(out, "PRAGMA defer_foreign_keys = ON;\n")?;
    // D1's own _cf_ tables cannot be read, and are not the user's.
    let d1 = if db.engine == crate::config::Engine::CloudflareD1 {
        " AND substr(name, 1, 4) <> '_cf_'"
    } else {
        ""
    };
    let objects = db
        .run(&format!(
            "SELECT type, name, sql FROM sqlite_master \
             WHERE sql IS NOT NULL AND substr(name, 1, 7) <> 'sqlite_'{d1} ORDER BY rowid"
        ))
        .await?;
    // Each table after those it refers to: LibSQL and D1 enforce foreign keys
    // while the script runs.
    let mut needs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in db
        .run(
            "SELECT m.name, p.name FROM sqlite_master m, pragma_foreign_key_list(m.name) f \
             JOIN sqlite_master p ON p.type = 'table' AND lower(p.name) = lower(f.\"table\") \
             WHERE m.type = 'table' AND substr(m.name, 1, 4) <> '_cf_'",
        )
        .await?
        .rows
    {
        if let [Some(table), Some(parent)] = r.as_slice() {
            needs.entry(table.clone()).or_default().push(parent.clone());
        }
    }
    let tables: Vec<_> = objects
        .rows
        .iter()
        .filter(|r| r[0].as_deref() == Some("table"))
        .collect();
    let names: Vec<&str> = tables
        .iter()
        .map(|r| r[1].as_deref().unwrap_or_default())
        .collect();
    for r in in_order(&names, &needs).into_iter().map(|i| tables[i]) {
        let name = r[1].clone().unwrap_or_default();
        let table = TableRef::new(None, &name);
        writeln!(out, "-- Table {name}")?;
        writeln!(out, "DROP TABLE IF EXISTS {};", quote_ident(k, &name))?;
        writeln!(out, "{}", statement(r[2].as_deref().unwrap_or_default()))?;
        insert_rows(db, &table, out, &mut stats).await?;
        writeln!(out)?;
        stats.tables += 1;
    }
    for r in objects
        .rows
        .iter()
        .filter(|r| r[0].as_deref() != Some("table"))
    {
        let (ty, name) = (
            r[0].clone().unwrap_or_default(),
            r[1].clone().unwrap_or_default(),
        );
        let what = match ty.as_str() {
            "view" => "VIEW",
            "trigger" => "TRIGGER",
            _ => "INDEX",
        };
        writeln!(out, "DROP {what} IF EXISTS {};", quote_ident(k, &name))?;
        writeln!(out, "{}", statement(r[2].as_deref().unwrap_or_default()))?;
    }
    Ok(stats)
}

async fn mysql_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let k = DbKind::MySql;
    let mut stats = DumpStats::default();
    writeln!(out, "SET NAMES utf8mb4;\nSET FOREIGN_KEY_CHECKS = 0;")?;
    if db.engine != crate::config::Engine::SingleStore {
        // Rows may hold what a new row may not: zero dates, and a 0 in an
        // AUTO_INCREMENT column, which would become the next number.
        // TIMESTAMPs are read in UTC.
        writeln!(
            out,
            "SET time_zone = '+00:00';\nSET sql_mode = CONCAT(REPLACE(REPLACE(@@sql_mode, \
             'NO_ZERO_IN_DATE', ''), 'NO_ZERO_DATE', ''), ',NO_AUTO_VALUE_ON_ZERO');"
        )?;
    }
    writeln!(out)?;
    let tables = db.tables().await?;
    for t in tables.iter().filter(|t| !t.is_view) {
        let table = t.table_ref();
        let rs = db
            .run(&format!("SHOW CREATE TABLE {}", table.qualified(k)))
            .await?;
        let ddl = rs.cell(0, 1).unwrap_or_default().to_string();
        writeln!(out, "-- Table {}", t.name)?;
        writeln!(out, "DROP TABLE IF EXISTS {};", table.qualified(k))?;
        writeln!(out, "{ddl};")?;
        insert_rows(db, &table, out, &mut stats).await?;
        writeln!(out)?;
        stats.tables += 1;
    }
    let mut views = Vec::new();
    for t in tables.iter().filter(|t| t.is_view) {
        let rs = db
            .run(&format!("SHOW CREATE VIEW {}", t.table_ref().qualified(k)))
            .await?;
        let ddl = strip_definer(rs.cell(0, 1).unwrap_or_default());
        views.push((t.name.as_str(), ddl));
    }
    // Each view after the ones it reads.
    let names: Vec<&str> = views.iter().map(|(name, _)| *name).collect();
    let needs = views
        .iter()
        .map(|(name, ddl)| {
            let read = names.iter().filter(|n| reads(ddl, n));
            (name.to_string(), read.map(|n| n.to_string()).collect())
        })
        .collect();
    for i in in_order(&names, &needs) {
        let (name, ddl) = &views[i];
        writeln!(out, "DROP VIEW IF EXISTS {};", quote_ident(k, name))?;
        writeln!(out, "{ddl};")?;
    }
    writeln!(out, "\nSET FOREIGN_KEY_CHECKS = 1;")?;
    Ok(stats)
}

/// Whether a view, as SHOW CREATE VIEW writes it, reads `name`. MySQL has a
/// catalog of this only since version 8, and MariaDB has none.
fn reads(ddl: &str, name: &str) -> bool {
    let quoted = quote_ident(DbKind::MySql, name);
    ddl.match_indices(&quoted).any(|(at, _)| {
        let before = ddl[..at].trim_end_matches('(');
        before.ends_with("from ") || before.ends_with("join ")
    })
}

/// Removes `DEFINER=`user`@`host`` so a view restores under any account.
fn strip_definer(ddl: &str) -> String {
    let Some(start) = ddl.find("DEFINER=") else {
        return ddl.to_string();
    };
    let rest = &ddl[start..];
    let end = rest
        .find(" SQL SECURITY")
        .or_else(|| rest.find(" VIEW"))
        .unwrap_or(0);
    format!("{}{}", &ddl[..start], rest[end..].trim_start())
}

// ---- SQL Server -------------------------------------------------------------

/// A column of a SQL Server table, with what CREATE TABLE needs.
struct MsColumn {
    name: String,
    ty: String,
    nullable: bool,
    default: Option<String>,
    /// Seed and increment.
    identity: Option<(String, String)>,
    /// The expression of a computed column.
    computed: Option<String>,
    /// rowversion: set by the server, cannot be inserted.
    rowversion: bool,
}

async fn mssql_columns(db: &Database, table: &TableRef) -> Result<Vec<MsColumn>> {
    let k = DbKind::MsSql;
    let rs = db
        .run(&format!(
            "SELECT c.name, {}, c.is_nullable, OBJECT_DEFINITION(c.default_object_id), \
             CAST(ic.seed_value AS nvarchar(40)), CAST(ic.increment_value AS nvarchar(40)), \
             cc.definition, CAST(IIF(t.name = 'timestamp', 1, 0) AS bit) \
             FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.user_type_id \
             LEFT JOIN sys.identity_columns ic ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
             LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
             WHERE c.object_id = OBJECT_ID({}) ORDER BY c.column_id",
            crate::mssql::TYPE_SQL,
            quote_literal(k, Some(&table.qualified(k)))
        ))
        .await?;
    Ok(rs
        .rows
        .into_iter()
        .map(|r| MsColumn {
            name: r[0].clone().unwrap_or_default(),
            ty: r[1].clone().unwrap_or_default(),
            nullable: r[2].as_deref() == Some("1"),
            default: r[3].clone(),
            identity: r[4].clone().zip(r[5].clone()),
            computed: r[6].clone(),
            rowversion: r[7].as_deref() == Some("1"),
        })
        .collect())
}

/// CREATE TABLE (or the view's definition) for a SQL Server table: SQL
/// Server cannot print it, so it is rebuilt from the catalog.
pub async fn mssql_create_table(db: &Database, table: &TableRef) -> Result<String> {
    let k = DbKind::MsSql;
    let name = quote_literal(k, Some(&table.qualified(k)));
    let view = db
        .run(&format!("SELECT OBJECT_DEFINITION(OBJECT_ID({name}))"))
        .await?;
    if let Some(def) = view.cell(0, 0) {
        return Ok(statement(def));
    }
    let columns = mssql_columns(db, table).await?;
    let mut lines: Vec<String> = columns
        .iter()
        .map(|c| {
            let col = quote_ident(k, &c.name);
            if let Some(expr) = &c.computed {
                return format!("  {col} AS {expr}");
            }
            let mut l = format!("  {col} {}", c.ty);
            if let Some((seed, step)) = &c.identity {
                l.push_str(&format!(" IDENTITY({seed}, {step})"));
            }
            l.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
            if let Some(d) = &c.default {
                l.push_str(&format!(" DEFAULT {d}"));
            }
            l
        })
        .collect();
    let pk = db
        .run(&format!(
            "SELECT kc.name, c.name FROM sys.key_constraints kc \
             JOIN sys.index_columns ic ON ic.object_id = kc.parent_object_id AND ic.index_id = kc.unique_index_id \
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             WHERE kc.parent_object_id = OBJECT_ID({name}) AND kc.type = 'PK' ORDER BY ic.key_ordinal"
        ))
        .await?;
    if let Some(first) = pk.rows.first() {
        let cols: Vec<String> = pk
            .rows
            .iter()
            .map(|r| quote_ident(k, r[1].as_deref().unwrap_or("")))
            .collect();
        lines.push(format!(
            "  CONSTRAINT {} PRIMARY KEY ({})",
            quote_ident(k, first[0].as_deref().unwrap_or("")),
            cols.join(", ")
        ));
    }
    Ok(format!(
        "CREATE TABLE {} (\n{}\n);",
        table.qualified(k),
        lines.join(",\n")
    ))
}

async fn mssql_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let k = DbKind::MsSql;
    let mut stats = DumpStats::default();
    let all = db.tables().await?;
    let tables: Vec<TableRef> = all
        .iter()
        .filter(|t| !t.is_view)
        .map(|t| t.table_ref())
        .collect();
    let views = db
        .run(
            "SELECT OBJECT_SCHEMA_NAME(object_id), name, OBJECT_DEFINITION(object_id) \
             FROM sys.views WHERE is_ms_shipped = 0 ORDER BY create_date, object_id",
        )
        .await?;
    let id = |t: &TableRef| format!("OBJECT_ID({})", quote_literal(k, Some(&t.qualified(k))));

    // Foreign keys between the tables first, so they can be dropped in
    // any order. One batch: the variable lives only within it, so its
    // statements end without semicolons.
    if !tables.is_empty() {
        let ids = tables.iter().map(id).collect::<Vec<_>>().join(", ");
        writeln!(
            out,
            "DECLARE @drop_fks nvarchar(max) = N'' \
             SELECT @drop_fks = @drop_fks + N'ALTER TABLE ' + QUOTENAME(OBJECT_SCHEMA_NAME(parent_object_id)) \
             + N'.' + QUOTENAME(OBJECT_NAME(parent_object_id)) + N' DROP CONSTRAINT ' + QUOTENAME(name) + N'; ' \
             FROM sys.foreign_keys WHERE referenced_object_id IN ({ids}) OR parent_object_id IN ({ids}) \
             EXEC sp_executesql @drop_fks;"
        )?;
    }
    let field = |r: &Vec<Option<String>>, i: usize| r[i].clone().unwrap_or_default();
    for r in views.rows.iter().rev() {
        writeln!(
            out,
            "DROP VIEW IF EXISTS {};",
            TableRef::new(Some(&field(r, 0)), &field(r, 1)).qualified(k)
        )?;
    }
    for t in &tables {
        writeln!(out, "DROP TABLE IF EXISTS {};", t.qualified(k))?;
    }

    for t in &tables {
        writeln!(out, "\n-- Table {}", t.qualified(k))?;
        writeln!(out, "{}", mssql_create_table(db, t).await?)?;
        let columns = mssql_columns(db, t).await?;
        let insertable: Vec<String> = columns
            .iter()
            .filter(|c| c.computed.is_none() && !c.rowversion)
            .map(|c| c.name.clone())
            .collect();
        let identity = columns.iter().any(|c| c.identity.is_some());
        if identity {
            writeln!(out, "SET IDENTITY_INSERT {} ON;", t.qualified(k))?;
        }
        insert_columns(db, t, Some(&insertable), out, &mut stats).await?;
        if identity {
            writeln!(out, "SET IDENTITY_INSERT {} OFF;", t.qualified(k))?;
        }
        stats.tables += 1;
    }
    writeln!(out)?;

    for t in &tables {
        let name = id(t);
        let indexes = db
            .run(&format!(
                "SELECT i.name, i.is_unique, \
                 STRING_AGG(CAST(QUOTENAME(c.name) AS nvarchar(max)) + IIF(ic.is_descending_key = 1, ' DESC', ''), ', ') \
                 WITHIN GROUP (ORDER BY ic.key_ordinal), i.filter_definition, i.is_unique_constraint \
                 FROM sys.indexes i \
                 JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                   AND ic.is_included_column = 0 \
                 JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                 WHERE i.object_id = {name} AND i.is_primary_key = 0 AND i.type > 0 \
                 GROUP BY i.name, i.is_unique, i.filter_definition, i.is_unique_constraint ORDER BY i.name"
            ))
            .await?;
        for r in &indexes.rows {
            if field(r, 4) == "1" {
                writeln!(
                    out,
                    "ALTER TABLE {} ADD CONSTRAINT {} UNIQUE ({});",
                    t.qualified(k),
                    quote_ident(k, &field(r, 0)),
                    field(r, 2)
                )?;
                continue;
            }
            let unique = if field(r, 1) == "1" { "UNIQUE " } else { "" };
            let filter = r[3]
                .as_deref()
                .map(|f| format!(" WHERE {f}"))
                .unwrap_or_default();
            writeln!(
                out,
                "CREATE {unique}INDEX {} ON {} ({}){filter};",
                quote_ident(k, &field(r, 0)),
                t.qualified(k),
                field(r, 2)
            )?;
        }
        let checks = db
            .run(&format!(
                "SELECT name, definition FROM sys.check_constraints WHERE parent_object_id = {name} ORDER BY name"
            ))
            .await?;
        for r in &checks.rows {
            writeln!(
                out,
                "ALTER TABLE {} ADD CONSTRAINT {} CHECK {};",
                t.qualified(k),
                quote_ident(k, &field(r, 0)),
                field(r, 1)
            )?;
        }
    }
    for t in &tables {
        let fks = db
            .run(&format!(
                "SELECT fk.name, \
                 QUOTENAME(OBJECT_SCHEMA_NAME(fk.referenced_object_id)) + '.' + QUOTENAME(OBJECT_NAME(fk.referenced_object_id)), \
                 STRING_AGG(CAST(QUOTENAME(pc.name) AS nvarchar(max)), ', ') WITHIN GROUP (ORDER BY fkc.constraint_column_id), \
                 STRING_AGG(CAST(QUOTENAME(rc.name) AS nvarchar(max)), ', ') WITHIN GROUP (ORDER BY fkc.constraint_column_id), \
                 fk.delete_referential_action_desc, fk.update_referential_action_desc \
                 FROM sys.foreign_keys fk \
                 JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
                 JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
                 JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id \
                 WHERE fk.parent_object_id = {} \
                 GROUP BY fk.name, fk.referenced_object_id, fk.delete_referential_action_desc, \
                 fk.update_referential_action_desc ORDER BY fk.name",
                id(t)
            ))
            .await?;
        for r in &fks.rows {
            let action = |i: usize| field(r, i).replace('_', " ");
            writeln!(
                out,
                "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {} ON UPDATE {};",
                t.qualified(k),
                quote_ident(k, &field(r, 0)),
                field(r, 2),
                field(r, 1),
                field(r, 3),
                action(4),
                action(5)
            )?;
        }
    }
    // Each view by itself: CREATE VIEW must be alone in its batch.
    for r in &views.rows {
        writeln!(out, "{}", statement(&field(r, 2)))?;
    }
    Ok(stats)
}

// ---- ClickHouse ----------------------------------------------------------------

/// Removes the database from `CREATE TABLE db.t`, so the statement creates
/// the table in whichever database it is restored into.
fn strip_database(ddl: &str, database: &str) -> String {
    let quoted = quote_ident(DbKind::ClickHouse, database);
    for head in [
        "CREATE TABLE ",
        "CREATE VIEW ",
        "CREATE MATERIALIZED VIEW ",
        "CREATE DICTIONARY ",
    ] {
        if let Some(rest) = ddl.strip_prefix(head) {
            for prefix in [format!("{database}."), format!("{quoted}.")] {
                if let Some(name) = rest.strip_prefix(&prefix) {
                    return format!("{head}{name}");
                }
            }
        }
    }
    ddl.to_string()
}

async fn clickhouse_sql(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let k = DbKind::ClickHouse;
    let mut stats = DumpStats::default();
    let database = current_database(db).await?;
    let objects = db
        .run(
            "SELECT name, engine LIKE '%View' FROM system.tables \
             WHERE database = currentDatabase() AND NOT is_temporary AND name NOT LIKE '.inner%' \
             ORDER BY metadata_modification_time, name",
        )
        .await?;
    let create = |name: &str| {
        let t = TableRef::new(None, name);
        format!("SHOW CREATE TABLE {}", t.qualified(k))
    };
    for r in objects.rows.iter().filter(|r| r[1].as_deref() != Some("1")) {
        let name = r[0].clone().unwrap_or_default();
        let t = TableRef::new(None, &name);
        let ddl = db.run(&create(&name)).await?;
        writeln!(out, "-- Table {name}")?;
        writeln!(out, "DROP TABLE IF EXISTS {};", t.qualified(k))?;
        writeln!(
            out,
            "{}",
            statement(&strip_database(
                ddl.cell(0, 0).unwrap_or_default(),
                &database
            ))
        )?;
        insert_rows(db, &t, out, &mut stats).await?;
        writeln!(out)?;
        stats.tables += 1;
    }
    for r in objects.rows.iter().filter(|r| r[1].as_deref() == Some("1")) {
        let name = r[0].clone().unwrap_or_default();
        let ddl = db.run(&create(&name)).await?;
        writeln!(
            out,
            "DROP VIEW IF EXISTS {};",
            TableRef::new(None, &name).qualified(k)
        )?;
        writeln!(
            out,
            "{}",
            statement(&strip_database(
                ddl.cell(0, 0).unwrap_or_default(),
                &database
            ))
        )?;
    }
    Ok(stats)
}

// ---- external tools -------------------------------------------------------

/// Finds a client tool by name: on PATH, or where installers usually put
/// it. With several versions of a PostgreSQL tool, the newest wins (it can
/// talk to older servers).
pub fn find_tool(names: &[&str]) -> Option<PathBuf> {
    let exe = |n: &str| {
        if cfg!(windows) {
            format!("{n}.exe")
        } else {
            n.to_string()
        }
    };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let mut globbed: Vec<PathBuf> = Vec::new();
    for parent in [
        "/usr/lib/postgresql",
        "/usr/pgsql",
        "/Library/PostgreSQL",
        "/Applications/Postgres.app/Contents/Versions",
        "C:\\Program Files\\PostgreSQL",
        "C:\\Program Files\\MySQL",
        "C:\\Program Files\\MariaDB",
    ] {
        if let Ok(entries) = std::fs::read_dir(parent) {
            for e in entries.flatten() {
                globbed.push(e.path().join("bin"));
            }
        }
    }
    // Highest version directory first.
    globbed.sort_by_key(|p| std::cmp::Reverse(version_key(p)));
    dirs.splice(0..0, globbed);
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/opt/homebrew/opt/libpq/bin",
            "/usr/local/opt/libpq/bin",
            "/opt/homebrew/opt/mysql-client/bin",
            "/usr/local/opt/mysql-client/bin",
        ]
        .map(PathBuf::from),
    );
    for name in names {
        for d in &dirs {
            let p = d.join(exe(name));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn version_key(p: &Path) -> Vec<u32> {
    p.parent()
        .and_then(|d| d.file_name())
        .map(|n| {
            n.to_string_lossy()
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|s| s.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

async fn run_tool(mut cmd: tokio::process::Command, what: &str) -> Result<()> {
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

pub fn pg_command(tool: &Path, db: &Database, cfg: &ConnectionConfig) -> tokio::process::Command {
    let (host, port) = db.endpoint();
    let mut cmd = tokio::process::Command::new(tool);
    cmd.arg("-h")
        .arg(host)
        .arg("-p")
        .arg(port.to_string())
        .arg("-U")
        .arg(&cfg.user)
        .env("PGAPPNAME", "TableRustin")
        .env("PGCONNECT_TIMEOUT", "15");
    if !cfg.password.is_empty() {
        cmd.env("PGPASSWORD", &cfg.password);
    }
    let ca = cfg.ssl_ca.trim();
    if !ca.is_empty() {
        cmd.env("PGSSLROOTCERT", crate::ssh::expand_home(ca));
    }
    match cfg.ssl_mode {
        // The tools' own default, or PGSSLMODE.
        SslMode::Prefer => {}
        SslMode::Disable => {
            cmd.env("PGSSLMODE", "disable");
        }
        SslMode::Require => {
            cmd.env("PGSSLMODE", "require");
        }
        SslMode::VerifyCa => {
            cmd.env("PGSSLMODE", "verify-ca");
        }
        SslMode::VerifyFull => {
            cmd.env("PGSSLMODE", "verify-full");
            if ca.is_empty() {
                // The computer's own list of authorities (PostgreSQL 16+).
                cmd.env("PGSSLROOTCERT", "system");
            }
        }
    }
    cmd.kill_on_drop(true);
    // No console window flashing up on Windows.
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Whether a MySQL client program comes from MariaDB, which has its own
/// TLS options (and may go by MySQL's names).
fn is_mariadb_tool(tool: &Path) -> bool {
    std::process::Command::new(tool)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("MariaDB"))
}

fn mysql_ssl_args(cfg: &ConnectionConfig, mariadb: bool) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if mariadb {
        // MariaDB has no way to check the authority but not the host name,
        // so Verify CA is as strict as Verify full.
        let options: &[&str] = match cfg.ssl_mode {
            SslMode::Prefer => &[],
            SslMode::Disable => &["--skip-ssl"],
            SslMode::Require => &["--ssl", "--skip-ssl-verify-server-cert"],
            SslMode::VerifyCa | SslMode::VerifyFull => &["--ssl", "--ssl-verify-server-cert"],
        };
        args.extend(options.iter().map(|s| s.to_string()));
    } else {
        let mode = match cfg.ssl_mode {
            SslMode::Prefer => "PREFERRED",
            SslMode::Disable => "DISABLED",
            SslMode::Require => "REQUIRED",
            SslMode::VerifyCa => "VERIFY_CA",
            SslMode::VerifyFull => "VERIFY_IDENTITY",
        };
        args.push(format!("--ssl-mode={mode}"));
    }
    if !cfg.ssl_ca.trim().is_empty() && cfg.ssl_mode != SslMode::Disable {
        let ca = crate::ssh::expand_home(cfg.ssl_ca.trim());
        args.push(format!("--ssl-ca={}", ca.display()));
    }
    args
}

pub fn mysql_command(tool: &Path, db: &Database, cfg: &ConnectionConfig) -> std::process::Command {
    let (host, port) = db.endpoint();
    let mut cmd = std::process::Command::new(tool);
    cmd.arg("--protocol=TCP")
        .arg(format!("--host={host}"))
        .arg(format!("--port={port}"))
        .arg(format!("--user={}", cfg.user));
    if !cfg.password.is_empty() {
        // Read by the client; keeps the password off the command line.
        cmd.env("MYSQL_PWD", &cfg.password);
    }
    if cfg.ssl_mode != SslMode::Prefer {
        cmd.args(mysql_ssl_args(cfg, is_mariadb_tool(tool)));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

async fn pg_dump(db: &Database, cfg: &ConnectionConfig, path: &Path) -> Result<DumpStats> {
    let tool = find_tool(&["pg_dump"]).ok_or_else(|| {
        anyhow!("pg_dump was not found. Install the PostgreSQL client tools, or choose the SQL script format.")
    })?;
    let database = current_database(db).await?;
    let mut cmd = pg_command(&tool, db, cfg);
    cmd.arg("--format=custom")
        .arg("--file")
        .arg(path)
        .arg("--dbname")
        .arg(&database);
    run_tool(cmd, "pg_dump").await?;
    Ok(DumpStats {
        tables: db.tables().await?.len(),
        tool: Some(tool.display().to_string()),
        ..Default::default()
    })
}

async fn mysqldump(db: &Database, cfg: &ConnectionConfig, path: &Path) -> Result<DumpStats> {
    let tool = find_tool(&["mysqldump", "mariadb-dump"]).ok_or_else(|| {
        anyhow!("mysqldump was not found. Install the MySQL or MariaDB client, or choose the SQL script format.")
    })?;
    let database = current_database(db).await?;
    let mut cmd = mysql_command(&tool, db, cfg);
    cmd.args([
        "--single-transaction",
        "--routines",
        // Binary columns as 0x.. so the file stays valid UTF-8.
        "--hex-blob",
        "--triggers",
        "--add-drop-table",
        "--default-character-set=utf8mb4",
    ])
    .arg(&database)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let path = path.to_path_buf();
    let tool_name = tool.display().to_string();
    // Stream the dump through gzip without holding it in memory.
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut child = cmd.spawn().context("could not start mysqldump")?;
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
            s
        });
        let file = std::fs::File::create(&path)?;
        let mut gz = GzEncoder::new(std::io::BufWriter::new(file), Compression::default());
        std::io::copy(&mut stdout, &mut gz)?;
        gz.finish()?.flush()?;
        let status = child.wait()?;
        let err = err_thread.join().unwrap_or_default();
        if !status.success() {
            bail!("mysqldump failed: {}", err.trim());
        }
        Ok(())
    })
    .await??;
    Ok(DumpStats {
        tables: db.tables().await?.len(),
        tool: Some(tool_name),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snowflake_ddl_is_qualified() {
        assert_eq!(
            qualify_create(
                "create or replace TABLE ITEMS (\n\tID NUMBER(38,0)\n);",
                "TABLE",
                "\"SALES\".\"ITEMS\""
            ),
            "create or replace TABLE \"SALES\".\"ITEMS\" (\n\tID NUMBER(38,0)\n);"
        );
        assert_eq!(
            qualify_create(
                "create or replace view \"My View\"(A) as select 1 as a;",
                "VIEW",
                "\"S\".\"My View\""
            ),
            "create or replace view \"S\".\"My View\"(A) as select 1 as a;"
        );
    }

    #[test]
    fn strips_view_definer() {
        let ddl =
            "CREATE ALGORITHM=UNDEFINED DEFINER=`tr`@`%` SQL SECURITY DEFINER VIEW `v` AS select 1";
        assert_eq!(
            strip_definer(ddl),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(
            strip_definer("CREATE VIEW v AS select 1"),
            "CREATE VIEW v AS select 1"
        );
    }

    #[test]
    fn version_dirs_sort_newest_first() {
        assert!(
            version_key(Path::new("/usr/lib/postgresql/17/bin"))
                > version_key(Path::new("/usr/lib/postgresql/16/bin"))
        );
    }

    #[test]
    fn mysql_tools_get_the_ssl_mode() {
        let mut cfg = ConnectionConfig::new(DbKind::MySql);
        cfg.ssl_mode = SslMode::VerifyCa;
        cfg.ssl_ca = "/ca.pem".into();
        assert_eq!(
            mysql_ssl_args(&cfg, false),
            ["--ssl-mode=VERIFY_CA", "--ssl-ca=/ca.pem"]
        );
        assert_eq!(
            mysql_ssl_args(&cfg, true),
            ["--ssl", "--ssl-verify-server-cert", "--ssl-ca=/ca.pem"]
        );
        cfg.ssl_mode = SslMode::Disable;
        assert_eq!(mysql_ssl_args(&cfg, true), ["--skip-ssl"]);
    }
}
