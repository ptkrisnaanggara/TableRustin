//! Foreign keys: how tables point at each other, and the links that lead
//! from a value to the row it names.

use anyhow::{bail, Result};

use crate::config::{DbKind, Engine};
use crate::db::Database;
use crate::sql::{Cell, Filter, FilterOp, TableRef};

/// A foreign key: `columns` of `table` name a row of `ref_table` by its
/// `ref_columns`, pair by pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub table: TableRef,
    pub columns: Vec<String>,
    pub ref_table: TableRef,
    pub ref_columns: Vec<String>,
}

/// Rows of a table to open.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub table: TableRef,
    pub filters: Vec<Filter>,
}

/// A filter for each pair, or `None` when a value is NULL or missing: such
/// a key points at nothing.
fn filters<'a>(
    pairs: impl Iterator<Item = (&'a String, &'a String)>,
    value: &dyn Fn(&str) -> Option<Cell>,
) -> Option<Vec<Filter>> {
    pairs
        .map(|(from, to)| {
            Some(Filter {
                enabled: true,
                column: to.clone(),
                op: FilterOp::Eq,
                value: value(from)??,
            })
        })
        .collect()
}

impl ForeignKey {
    /// The row a row of `table` points at. `value` gives the row's value in
    /// a column.
    pub fn target(&self, value: &dyn Fn(&str) -> Option<Cell>) -> Option<Link> {
        Some(Link {
            table: self.ref_table.clone(),
            filters: filters(self.columns.iter().zip(&self.ref_columns), value)?,
        })
    }

    /// The rows of `table` that point at a row of `ref_table`.
    pub fn users(&self, value: &dyn Fn(&str) -> Option<Cell>) -> Option<Link> {
        Some(Link {
            table: self.table.clone(),
            filters: filters(self.ref_columns.iter().zip(&self.columns), value)?,
        })
    }
}

/// The key to follow from a column: the one with the fewest columns, as a
/// key of its own says more about it than one it shares.
pub fn key_of_column<'a>(
    keys: &'a [ForeignKey],
    table: &TableRef,
    column: &str,
) -> Option<&'a ForeignKey> {
    keys.iter()
        .filter(|k| k.table == *table && k.columns.iter().any(|c| c == column))
        .min_by_key(|k| k.columns.len())
}

/// A column as a diagram shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnBrief {
    pub name: String,
    pub data_type: String,
    pub primary_key: bool,
}

fn truthy(c: &Cell) -> bool {
    matches!(c.as_deref(), Some("t" | "1" | "true"))
}

impl Database {
    /// Every foreign key of the database. Empty for engines without them.
    pub async fn foreign_keys(&self) -> Result<Vec<ForeignKey>> {
        // One row per column pair: key id, key name, schema, table, column,
        // referenced schema, table and column, in the key's own order.
        let sql = match self.kind {
            DbKind::Redis | DbKind::MongoDb => bail!("This connection is not a SQL database."),
            DbKind::ClickHouse => return Ok(Vec::new()),
            DbKind::Snowflake => return self.snowflake_foreign_keys().await,
            // Its PostgreSQL is too old for the query below.
            DbKind::Postgres if self.engine == Engine::Redshift => return Ok(Vec::new()),
            DbKind::Postgres => {
                let query = |own: &str| {
                    format!(
                        "SELECT c.oid, c.conname, n.nspname, t.relname, a.attname, \
                         fn.nspname, ft.relname, fa.attname \
                         FROM pg_constraint c \
                         CROSS JOIN LATERAL unnest(c.conkey, c.confkey) WITH ORDINALITY AS k(col, ref, ord) \
                         JOIN pg_class t ON t.oid = c.conrelid \
                         JOIN pg_namespace n ON n.oid = t.relnamespace \
                         JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.col \
                         JOIN pg_class ft ON ft.oid = c.confrelid \
                         JOIN pg_namespace fn ON fn.oid = ft.relnamespace \
                         JOIN pg_attribute fa ON fa.attrelid = c.confrelid AND fa.attnum = k.ref \
                         WHERE c.contype = 'f' {own} \
                         ORDER BY n.nspname, t.relname, c.conname, c.oid, k.ord"
                    )
                };
                // Partitions repeat their parent's keys. Servers older than
                // PostgreSQL 11 have no such column, and no such copies.
                let rs = match self.run(&query("AND c.conparentid = 0")).await {
                    Ok(rs) => rs,
                    Err(_) => self.run(&query("")).await?,
                };
                return Ok(group(rs.rows));
            }
            DbKind::MySql => {
                "SELECT CONCAT(table_name, '.', constraint_name), constraint_name, NULL, table_name, \
                 column_name, NULL, referenced_table_name, referenced_column_name \
                 FROM information_schema.key_column_usage \
                 WHERE table_schema = DATABASE() AND referenced_table_schema = DATABASE() \
                 AND referenced_table_name IS NOT NULL \
                 ORDER BY table_name, constraint_name, ordinal_position"
            }
            // A key may leave out the columns it points at: the primary key.
            DbKind::Sqlite => {
                "SELECT m.name || '.' || f.id, '', NULL, m.name, f.\"from\", NULL, \
                 COALESCE((SELECT r.name FROM sqlite_master r WHERE r.type = 'table' \
                   AND lower(r.name) = lower(f.\"table\")), f.\"table\"), \
                 COALESCE(f.\"to\", (SELECT p.name FROM pragma_table_info(f.\"table\") p \
                   WHERE p.pk = f.seq + 1)) \
                 FROM sqlite_master m, pragma_foreign_key_list(m.name) f \
                 WHERE m.type = 'table' AND substr(m.name, 1, 7) <> 'sqlite_' \
                 AND substr(m.name, 1, 4) <> '_cf_' \
                 ORDER BY m.name, f.id, f.seq"
            }
            DbKind::DuckDb => {
                "SELECT table_oid || '.' || constraint_index, COALESCE(constraint_name, ''), schema_name, \
                 table_name, unnest(constraint_column_names), schema_name, referenced_table, \
                 unnest(referenced_column_names) FROM duckdb_constraints() \
                 WHERE constraint_type = 'FOREIGN KEY' AND database_name = current_database() \
                 ORDER BY schema_name, table_name, constraint_index"
            }
            DbKind::MsSql => {
                "SELECT k.object_id, k.name, SCHEMA_NAME(t.schema_id), t.name, c.name, \
                 SCHEMA_NAME(rt.schema_id), rt.name, rc.name \
                 FROM sys.foreign_keys k \
                 JOIN sys.foreign_key_columns kc ON kc.constraint_object_id = k.object_id \
                 JOIN sys.tables t ON t.object_id = k.parent_object_id \
                 JOIN sys.columns c ON c.object_id = kc.parent_object_id AND c.column_id = kc.parent_column_id \
                 JOIN sys.tables rt ON rt.object_id = k.referenced_object_id \
                 JOIN sys.columns rc ON rc.object_id = kc.referenced_object_id \
                   AND rc.column_id = kc.referenced_column_id \
                 ORDER BY SCHEMA_NAME(t.schema_id), t.name, k.name, kc.constraint_column_id"
            }
        };
        Ok(group(self.run(sql).await?.rows))
    }

    async fn snowflake_foreign_keys(&self) -> Result<Vec<ForeignKey>> {
        let rs = self.run("SHOW IMPORTED KEYS IN DATABASE").await?;
        let at: Option<Vec<usize>> = [
            "fk_name",
            "fk_schema_name",
            "fk_table_name",
            "fk_column_name",
            "pk_schema_name",
            "pk_table_name",
            "pk_column_name",
            "key_sequence",
        ]
        .iter()
        .map(|n| rs.columns.iter().position(|c| c == n))
        .collect();
        let Some(at) = at else {
            return Ok(Vec::new());
        };
        let cell = |r: &Vec<Cell>, i: usize| r.get(at[i]).cloned().flatten();
        let mut rows: Vec<(u32, Vec<Cell>)> = rs
            .rows
            .iter()
            .map(|r| {
                let id: Vec<String> = (0..3).map(|i| cell(r, i).unwrap_or_default()).collect();
                let mut row = vec![Some(id.join("."))];
                row.extend((0..7).map(|i| cell(r, i)));
                let seq = cell(r, 7).and_then(|s| s.parse().ok()).unwrap_or(0);
                (seq, row)
            })
            .collect();
        rows.sort_by(|a, b| (&a.1[0], a.0).cmp(&(&b.1[0], b.0)));
        Ok(group(rows.into_iter().map(|(_, r)| r).collect()))
    }

    /// The columns of every table, with their types and keys, in one query.
    /// Views are left out where the server says which they are.
    pub async fn table_columns(&self) -> Result<Vec<(TableRef, Vec<ColumnBrief>)>> {
        let mssql;
        let sql = match self.kind {
            DbKind::Redis | DbKind::MongoDb => bail!("This connection is not a SQL database."),
            DbKind::Postgres if self.engine == Engine::Redshift => {
                "SELECT table_schema, table_name, column_name, data_type, false \
                 FROM information_schema.columns \
                 WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
                 ORDER BY table_schema, table_name, ordinal_position"
            }
            DbKind::Postgres => {
                "SELECT n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod), \
                 COALESCE(a.attnum = ANY(i.indkey), false) \
                 FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
                 WHERE c.relkind IN ('r', 'p', 'f') AND a.attnum > 0 AND NOT a.attisdropped \
                 AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'crdb_internal', 'pg_extension') \
                 AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%' \
                 ORDER BY n.nspname, c.relname, a.attnum"
            }
            DbKind::MySql => {
                "SELECT NULL, c.table_name, c.column_name, c.column_type, c.column_key = 'PRI' \
                 FROM information_schema.columns c JOIN information_schema.tables t \
                 ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
                 WHERE c.table_schema = DATABASE() AND t.table_type = 'BASE TABLE' \
                 ORDER BY c.table_name, c.ordinal_position"
            }
            DbKind::Sqlite => {
                "SELECT NULL, m.name, p.name, p.type, p.pk > 0 \
                 FROM sqlite_master m, pragma_table_info(m.name) p \
                 WHERE m.type = 'table' AND substr(m.name, 1, 7) <> 'sqlite_' \
                 AND substr(m.name, 1, 4) <> '_cf_' ORDER BY m.name, p.cid"
            }
            DbKind::DuckDb => {
                "SELECT c.schema_name, c.table_name, c.column_name, c.data_type, \
                 COALESCE(list_contains(k.cols, c.column_name), false) \
                 FROM duckdb_columns() c \
                 JOIN duckdb_tables() t ON t.table_oid = c.table_oid AND t.database_name = c.database_name \
                 LEFT JOIN (SELECT table_oid, database_name, any_value(constraint_column_names) AS cols \
                   FROM duckdb_constraints() WHERE constraint_type = 'PRIMARY KEY' GROUP BY ALL) k \
                 ON k.table_oid = c.table_oid AND k.database_name = c.database_name \
                 WHERE c.database_name = current_database() AND NOT c.internal AND NOT t.temporary \
                 ORDER BY c.schema_name, c.table_name, c.column_index"
            }
            DbKind::MsSql => {
                mssql = format!(
                    "SELECT SCHEMA_NAME(o.schema_id), o.name, c.name, {}, \
                     CAST(CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns ic JOIN sys.indexes i \
                       ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                       WHERE i.is_primary_key = 1 AND ic.object_id = c.object_id \
                       AND ic.column_id = c.column_id) THEN 1 ELSE 0 END AS bit) \
                     FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.user_type_id \
                     JOIN sys.tables o ON o.object_id = c.object_id WHERE o.is_ms_shipped = 0 \
                     ORDER BY SCHEMA_NAME(o.schema_id), o.name, c.column_id",
                    crate::mssql::TYPE_SQL
                );
                &mssql
            }
            DbKind::ClickHouse => {
                "SELECT NULL, c.table, c.name, c.type, c.is_in_primary_key FROM system.columns c \
                 JOIN system.tables t ON t.database = c.database AND t.name = c.table \
                 WHERE c.database = currentDatabase() AND t.engine NOT LIKE '%View' \
                 ORDER BY c.table, c.position"
            }
            DbKind::Snowflake => {
                "SELECT c.table_schema, c.table_name, c.column_name, c.data_type, FALSE \
                 FROM information_schema.columns c JOIN information_schema.tables t \
                 ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
                 WHERE c.table_schema <> 'INFORMATION_SCHEMA' AND t.table_type <> 'VIEW' \
                 ORDER BY c.table_schema, c.table_name, c.ordinal_position"
            }
        };
        let mut out: Vec<(TableRef, Vec<ColumnBrief>)> = Vec::new();
        for r in self.run(sql).await?.rows {
            let table = TableRef {
                schema: r[0].clone(),
                name: r[1].clone().unwrap_or_default(),
            };
            let column = ColumnBrief {
                name: r[2].clone().unwrap_or_default(),
                data_type: r[3].clone().unwrap_or_default(),
                primary_key: truthy(&r[4]),
            };
            match out.last_mut() {
                Some((t, cols)) if *t == table => cols.push(column),
                _ => out.push((table, vec![column])),
            }
        }
        Ok(out)
    }
}

/// Gathers one row per column pair into one key each.
fn group(rows: Vec<Vec<Cell>>) -> Vec<ForeignKey> {
    let mut out: Vec<ForeignKey> = Vec::new();
    let mut last = None;
    // Set for a key that names a column its table does not have (SQLite
    // does not check): there is nothing to follow.
    let mut broken = false;
    for mut r in rows {
        let mut take = |i: usize| r.get_mut(i).and_then(Option::take);
        let id = take(0);
        let (name, schema, table, column) = (take(1), take(2), take(3), take(4));
        let (ref_schema, ref_table, ref_column) = (take(5), take(6), take(7));
        if id != last {
            if std::mem::take(&mut broken) {
                out.pop();
            }
            out.push(ForeignKey {
                name: name.unwrap_or_default(),
                table: TableRef {
                    schema,
                    name: table.unwrap_or_default(),
                },
                columns: Vec::new(),
                ref_table: TableRef {
                    schema: ref_schema,
                    name: ref_table.unwrap_or_default(),
                },
                ref_columns: Vec::new(),
            });
            last = id;
        }
        let Some(key) = out.last_mut() else { continue };
        match (column, ref_column) {
            (Some(c), Some(r)) => {
                key.columns.push(c);
                key.ref_columns.push(r);
            }
            _ => broken = true,
        }
    }
    if broken {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionConfig;

    fn server(var: &str, engine: Engine) -> Option<ConnectionConfig> {
        let spec = std::env::var(var).ok()?;
        let p: Vec<&str> = spec.splitn(5, ':').collect();
        Some(ConnectionConfig {
            host: p[0].into(),
            port: p[1].parse().unwrap(),
            user: p[2].into(),
            password: p[3].into(),
            database: p[4].into(),
            ..ConnectionConfig::for_engine(engine)
        })
    }

    async fn round_trip(cfg: ConnectionConfig, schema: Option<&str>) {
        let db = Database::connect(&cfg).await.unwrap();
        let drop = ["tr_fk_line", "tr_fk_order", "tr_fk_person"];
        for t in drop {
            db.run(&format!("DROP TABLE IF EXISTS {t}")).await.unwrap();
        }
        for q in [
            "CREATE TABLE tr_fk_person (id INTEGER PRIMARY KEY, name VARCHAR(20), boss INTEGER, \
             FOREIGN KEY (boss) REFERENCES tr_fk_person (id))",
            "CREATE TABLE tr_fk_order (shop INTEGER, num INTEGER, person INTEGER, \
             PRIMARY KEY (shop, num), FOREIGN KEY (person) REFERENCES tr_fk_person (id))",
            // The pair is out of column order on purpose.
            "CREATE TABLE tr_fk_line (id INTEGER PRIMARY KEY, order_num INTEGER, order_shop INTEGER, \
             FOREIGN KEY (order_shop, order_num) REFERENCES tr_fk_order (shop, num))",
        ] {
            db.run(q).await.unwrap();
        }
        let all = db.foreign_keys().await.unwrap();
        let t = |n: &str| TableRef::new(schema, n);
        let of = |n: &str| -> Vec<&ForeignKey> { all.iter().filter(|k| k.table == t(n)).collect() };

        let boss = of("tr_fk_person");
        assert_eq!(boss.len(), 1, "{all:?}");
        assert_eq!(boss[0].ref_table, t("tr_fk_person"));
        let line = of("tr_fk_line");
        assert_eq!(line.len(), 1, "{all:?}");
        assert_eq!(line[0].columns, ["order_shop", "order_num"]);
        assert_eq!(line[0].ref_columns, ["shop", "num"]);
        assert_eq!(line[0].ref_table, t("tr_fk_order"));

        let cols = db.table_columns().await.unwrap();
        let order = &cols.iter().find(|(x, _)| *x == t("tr_fk_order")).unwrap().1;
        let keys: Vec<(&str, bool)> = order
            .iter()
            .map(|c| (c.name.as_str(), c.primary_key))
            .collect();
        assert_eq!(keys, [("shop", true), ("num", true), ("person", false)]);
        assert!(order.iter().all(|c| !c.data_type.is_empty()));
        for t in drop {
            db.run(&format!("DROP TABLE {t}")).await.unwrap();
        }
    }

    #[tokio::test]
    async fn embedded() {
        for engine in [Engine::Sqlite, Engine::DuckDb] {
            let dir = tempfile::tempdir().unwrap();
            let cfg = ConnectionConfig {
                database: dir.path().join("t.db").display().to_string(),
                ..ConnectionConfig::for_engine(engine)
            };
            let schema = (engine == Engine::DuckDb).then_some("main");
            round_trip(cfg, schema).await;
        }
    }

    #[tokio::test]
    async fn servers() {
        crate::init_tls();
        if let Some(c) = server("TABLERUSTIN_TEST_PG", Engine::Postgres) {
            round_trip(c, Some("public")).await;
        }
        if let Some(c) = server("TABLERUSTIN_TEST_MYSQL", Engine::MySql) {
            round_trip(c, None).await;
        }
        if let Some(c) = server("TABLERUSTIN_TEST_CLICKHOUSE", Engine::ClickHouse) {
            let db = Database::connect(&c).await.unwrap();
            assert!(db.foreign_keys().await.unwrap().is_empty());
            db.table_columns().await.unwrap();
        }
    }

    /// SQLite lets a key leave its target columns out, spell the table in
    /// another case, or point at nothing at all.
    #[tokio::test]
    async fn sqlite_short_forms() {
        let mut cfg = ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = ":memory:".into();
        let db = Database::connect(&cfg).await.unwrap();
        for q in [
            "CREATE TABLE Parent (a INTEGER, b INTEGER, PRIMARY KEY (b, a))",
            "CREATE TABLE child (x INTEGER, y INTEGER, FOREIGN KEY (x, y) REFERENCES PARENT)",
            "CREATE TABLE lost (z INTEGER REFERENCES nowhere)",
        ] {
            db.run(q).await.unwrap();
        }
        let keys = db.foreign_keys().await.unwrap();
        assert_eq!(keys.len(), 1, "{keys:?}");
        assert_eq!(keys[0].ref_table, TableRef::new(None, "Parent"));
        assert_eq!(keys[0].ref_columns, ["b", "a"]);
    }

    #[test]
    fn links() {
        let key = |columns: &[&str], to: &str| ForeignKey {
            name: String::new(),
            table: TableRef::new(None, "line"),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            ref_table: TableRef::new(None, to),
            ref_columns: columns.iter().map(|c| format!("{c}_id")).collect(),
        };
        let keys = [key(&["shop", "num"], "orders"), key(&["shop"], "shops")];
        let table = TableRef::new(None, "line");
        let shop = key_of_column(&keys, &table, "shop").unwrap();
        assert_eq!(shop.ref_table.name, "shops");
        assert!(key_of_column(&keys, &table, "id").is_none());

        let value = |c: &str| match c {
            "shop" | "shop_id" => Some(Some("7".to_string())),
            _ => Some(None),
        };
        let link = shop.target(&value).unwrap();
        assert_eq!(link.table.name, "shops");
        assert_eq!(link.filters[0].column, "shop_id");
        assert_eq!(link.filters[0].value, "7");
        // Part of the key is NULL: it points at nothing.
        assert!(keys[0].target(&value).is_none());
        assert_eq!(shop.users(&value).unwrap().filters[0].column, "shop");
    }
}
