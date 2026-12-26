//! SQL for changing a table's structure, and for creating, emptying and
//! dropping tables.

use anyhow::{bail, Result};

use crate::config::DbKind;
use crate::sql::{quote_ident, quote_literal, TableRef};

/// A column as described in the structure editor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    /// An SQL expression, written as is (quote text yourself: `'abc'`).
    pub default: String,
    pub primary_key: bool,
}

impl ColumnDef {
    fn sql(&self, kind: DbKind, with_pk: bool) -> String {
        let mut s = format!(
            "{} {}",
            quote_ident(kind, &self.name),
            self.data_type.trim()
        );
        if kind == DbKind::ClickHouse {
            // Its ALTER TABLE takes neither NULL nor NOT NULL: the type says.
            s = format!(
                "{} {}",
                quote_ident(kind, self.name.trim()),
                clickhouse_type(self)
            );
        } else if !self.nullable {
            s.push_str(" NOT NULL");
        } else if kind == DbKind::MsSql {
            // SQL Server's default depends on session settings.
            s.push_str(" NULL");
        }
        if !self.default.trim().is_empty() {
            s.push_str(&format!(" DEFAULT {}", self.default.trim()));
        }
        if with_pk && self.primary_key {
            s.push_str(" PRIMARY KEY");
        }
        s
    }

    fn check(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("a column needs a name");
        }
        if self.data_type.trim().is_empty() {
            bail!("column \"{}\" needs a type", self.name);
        }
        Ok(())
    }
}

/// Whether a ClickHouse type already allows NULL.
fn is_nullable_type(ty: &str) -> bool {
    let t = ty.trim().to_ascii_lowercase();
    t.starts_with("nullable(") || t.starts_with("lowcardinality(nullable(")
}

/// A ClickHouse type that allows NULL when `nullable` says so.
fn clickhouse_type(c: &ColumnDef) -> String {
    let ty = c.data_type.trim();
    if c.nullable && !is_nullable_type(ty) {
        format!("Nullable({ty})")
    } else {
        ty.to_string()
    }
}

/// One SQL Server batch that drops the default constraint on `column`,
/// if it has one. Its statements end without semicolons so the script
/// splitter keeps them together.
fn mssql_drop_default(table: &TableRef, column: &str) -> String {
    let k = DbKind::MsSql;
    let t = table.qualified(k);
    format!(
        "DECLARE @df sysname, @drop nvarchar(max) SELECT @df = d.name FROM sys.default_constraints d \
         JOIN sys.columns c ON c.default_object_id = d.object_id \
         WHERE d.parent_object_id = OBJECT_ID({}) AND c.name = {} \
         SET @drop = {} + QUOTENAME(@df) IF @df IS NOT NULL EXEC(@drop)",
        quote_literal(k, Some(&t)),
        quote_literal(k, Some(column)),
        quote_literal(k, Some(&format!("ALTER TABLE {t} DROP CONSTRAINT ")))
    )
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    AddColumn(ColumnDef),
    DropColumn(String),
    RenameColumn {
        from: String,
        to: String,
    },
    /// Changes a column's type, NULL rule and default (not SQLite).
    AlterColumn {
        old: ColumnDef,
        new: ColumnDef,
    },
    AddIndex {
        name: String,
        columns: Vec<String>,
        unique: bool,
    },
    DropIndex(String),
    RenameTable(String),
}

/// The statements that make `change` to `table`.
pub fn change_sql(kind: DbKind, table: &TableRef, change: &Change) -> Result<Vec<String>> {
    let t = table.qualified(kind);
    let q = |s: &str| quote_ident(kind, s);
    Ok(match change {
        Change::AddColumn(c) => {
            c.check()?;
            let add = if kind == DbKind::MsSql {
                "ADD"
            } else {
                "ADD COLUMN"
            };
            vec![format!("ALTER TABLE {t} {add} {};", c.sql(kind, false))]
        }
        Change::DropColumn(c) if kind == DbKind::MsSql => vec![
            // A default constraint would block the drop.
            mssql_drop_default(table, c),
            format!("ALTER TABLE {t} DROP COLUMN {};", q(c)),
        ],
        Change::DropColumn(c) => vec![format!("ALTER TABLE {t} DROP COLUMN {};", q(c))],
        Change::RenameColumn { from, to } => {
            if to.trim().is_empty() {
                bail!("the new column name is empty");
            }
            if kind == DbKind::MsSql {
                return Ok(vec![format!(
                    "EXEC sp_rename {}, {}, 'COLUMN';",
                    quote_literal(kind, Some(&format!("{t}.{}", q(from)))),
                    quote_literal(kind, Some(to.trim()))
                )]);
            }
            vec![format!(
                "ALTER TABLE {t} RENAME COLUMN {} TO {};",
                q(from),
                q(to.trim())
            )]
        }
        Change::AlterColumn { old, new } => {
            new.check()?;
            match kind {
                DbKind::Redis | DbKind::MongoDb => bail!("Not a SQL database."),
                DbKind::Sqlite => bail!(
                    "SQLite cannot change a column's type, NULL rule or default. \
                     Create a new table and copy the rows instead."
                ),
                DbKind::MySql => {
                    let mut new = new.clone();
                    new.primary_key = false;
                    vec![format!(
                        "ALTER TABLE {t} CHANGE COLUMN {} {};",
                        q(&old.name),
                        new.sql(kind, false)
                    )]
                }
                DbKind::MsSql => {
                    let mut out = Vec::new();
                    let col = q(&old.name);
                    let retype = old.data_type.trim() != new.data_type.trim()
                        || old.nullable != new.nullable;
                    let redefault = old.default.trim() != new.default.trim();
                    if retype || redefault {
                        // A default constraint blocks a type change, and
                        // SQL Server has no ALTER ... SET DEFAULT.
                        out.push(mssql_drop_default(table, &old.name));
                    }
                    if retype {
                        let null = if new.nullable { "NULL" } else { "NOT NULL" };
                        out.push(format!(
                            "ALTER TABLE {t} ALTER COLUMN {col} {} {null};",
                            new.data_type.trim()
                        ));
                    }
                    if (retype || redefault) && !new.default.trim().is_empty() {
                        out.push(format!(
                            "ALTER TABLE {t} ADD DEFAULT {} FOR {col};",
                            new.default.trim()
                        ));
                    }
                    if old.name != new.name {
                        out.push(format!(
                            "EXEC sp_rename {}, {}, 'COLUMN';",
                            quote_literal(kind, Some(&format!("{t}.{col}"))),
                            quote_literal(kind, Some(new.name.trim()))
                        ));
                    }
                    out
                }
                DbKind::ClickHouse => {
                    let mut out = Vec::new();
                    let col = q(&old.name);
                    if old.data_type.trim() != new.data_type.trim()
                        || old.nullable != new.nullable
                        || (old.default.trim() != new.default.trim()
                            && !new.default.trim().is_empty())
                    {
                        let mut def = String::new();
                        if !new.default.trim().is_empty() {
                            def = format!(" DEFAULT {}", new.default.trim());
                        }
                        out.push(format!(
                            "ALTER TABLE {t} MODIFY COLUMN {col} {}{def};",
                            clickhouse_type(new)
                        ));
                    }
                    if old.default.trim() != new.default.trim() && new.default.trim().is_empty() {
                        out.push(format!(
                            "ALTER TABLE {t} MODIFY COLUMN {col} REMOVE DEFAULT;"
                        ));
                    }
                    if old.name != new.name {
                        out.push(format!(
                            "ALTER TABLE {t} RENAME COLUMN {col} TO {};",
                            q(new.name.trim())
                        ));
                    }
                    out
                }
                DbKind::Snowflake => {
                    let mut out = Vec::new();
                    let col = q(&old.name);
                    if old.data_type.trim() != new.data_type.trim() {
                        out.push(format!(
                            "ALTER TABLE {t} ALTER COLUMN {col} SET DATA TYPE {};",
                            new.data_type.trim()
                        ));
                    }
                    if old.nullable != new.nullable {
                        let verb = if new.nullable { "DROP" } else { "SET" };
                        out.push(format!(
                            "ALTER TABLE {t} ALTER COLUMN {col} {verb} NOT NULL;"
                        ));
                    }
                    if old.default.trim() != new.default.trim() {
                        if new.default.trim().is_empty() {
                            out.push(format!("ALTER TABLE {t} ALTER COLUMN {col} DROP DEFAULT;"));
                        } else {
                            // Only a sequence's NEXTVAL can be set afterwards.
                            out.push(format!(
                                "ALTER TABLE {t} ALTER COLUMN {col} SET DEFAULT {};",
                                new.default.trim()
                            ));
                        }
                    }
                    if old.name != new.name {
                        out.push(format!(
                            "ALTER TABLE {t} RENAME COLUMN {col} TO {};",
                            q(new.name.trim())
                        ));
                    }
                    out
                }
                DbKind::Postgres | DbKind::DuckDb => {
                    let mut out = Vec::new();
                    let col = q(&old.name);
                    if old.data_type.trim() != new.data_type.trim() {
                        out.push(format!(
                            "ALTER TABLE {t} ALTER COLUMN {col} TYPE {} USING {col}::{};",
                            new.data_type.trim(),
                            new.data_type.trim()
                        ));
                    }
                    if old.nullable != new.nullable {
                        let verb = if new.nullable { "DROP" } else { "SET" };
                        out.push(format!(
                            "ALTER TABLE {t} ALTER COLUMN {col} {verb} NOT NULL;"
                        ));
                    }
                    if old.default.trim() != new.default.trim() {
                        out.push(if new.default.trim().is_empty() {
                            format!("ALTER TABLE {t} ALTER COLUMN {col} DROP DEFAULT;")
                        } else {
                            format!(
                                "ALTER TABLE {t} ALTER COLUMN {col} SET DEFAULT {};",
                                new.default.trim()
                            )
                        });
                    }
                    if old.name != new.name {
                        out.push(format!(
                            "ALTER TABLE {t} RENAME COLUMN {col} TO {};",
                            q(new.name.trim())
                        ));
                    }
                    out
                }
            }
        }
        Change::AddIndex {
            name,
            columns,
            unique,
        } => {
            if columns.is_empty() {
                bail!("choose at least one column for the index");
            }
            let name = if name.trim().is_empty() {
                format!("{}_{}_idx", table.name, columns.join("_"))
            } else {
                name.trim().to_string()
            };
            let cols = columns.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ");
            if kind == DbKind::Snowflake {
                bail!(
                    "Snowflake tables have no indexes: it prunes data by micro-partition instead."
                );
            }
            if kind == DbKind::ClickHouse {
                if *unique {
                    bail!("ClickHouse has no unique indexes.");
                }
                // A data-skipping index: lets the server skip granules.
                return Ok(vec![format!(
                    "ALTER TABLE {t} ADD INDEX {} ({cols}) TYPE minmax GRANULARITY 1;",
                    q(&name)
                )]);
            }
            let unique = if *unique { "UNIQUE " } else { "" };
            vec![format!(
                "CREATE {unique}INDEX {} ON {t} ({cols});",
                q(&name)
            )]
        }
        Change::DropIndex(name) => vec![match kind {
            DbKind::MySql | DbKind::MsSql => format!("DROP INDEX {} ON {t};", q(name)),
            DbKind::ClickHouse => format!("ALTER TABLE {t} DROP INDEX {};", q(name)),
            // Postgres and SQLite indexes live in the table's schema.
            _ => match &table.schema {
                Some(s) => format!("DROP INDEX {}.{};", q(s), q(name)),
                None => format!("DROP INDEX {};", q(name)),
            },
        }],
        Change::RenameTable(to) => {
            if to.trim().is_empty() {
                bail!("the new table name is empty");
            }
            vec![match kind {
                DbKind::MsSql => format!(
                    "EXEC sp_rename {}, {};",
                    quote_literal(kind, Some(&t)),
                    quote_literal(kind, Some(to.trim()))
                ),
                // Unqualified, the new name would move the table into the
                // session's schema.
                DbKind::Snowflake => format!(
                    "ALTER TABLE {t} RENAME TO {};",
                    TableRef::new(table.schema.as_deref(), to.trim()).qualified(kind)
                ),
                DbKind::MySql | DbKind::ClickHouse => format!(
                    "RENAME TABLE {t} TO {};",
                    TableRef::new(table.schema.as_deref(), to.trim()).qualified(kind)
                ),
                _ => format!("ALTER TABLE {t} RENAME TO {};", q(to.trim())),
            }]
        }
    })
}

pub fn create_table_sql(kind: DbKind, table: &TableRef, columns: &[ColumnDef]) -> Result<String> {
    if table.name.trim().is_empty() {
        bail!("the table needs a name");
    }
    if columns.is_empty() {
        bail!("add at least one column");
    }
    for c in columns {
        c.check()?;
    }
    let pk: Vec<&ColumnDef> = columns.iter().filter(|c| c.primary_key).collect();
    if kind == DbKind::ClickHouse {
        // No inline keys: the primary key is the MergeTree sorting key.
        let parts: Vec<String> = columns
            .iter()
            .map(|c| format!("  {}", c.sql(kind, false)))
            .collect();
        let order = match pk.as_slice() {
            [] => "tuple()".to_string(),
            [one] => quote_ident(kind, &one.name),
            many => format!(
                "({})",
                many.iter()
                    .map(|c| quote_ident(kind, &c.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        return Ok(format!(
            "CREATE TABLE {} (\n{}\n)\nENGINE = MergeTree\nORDER BY {order};",
            table.qualified(kind),
            parts.join(",\n")
        ));
    }
    let single_pk = pk.len() == 1;
    let mut parts: Vec<String> = columns
        .iter()
        .map(|c| format!("  {}", c.sql(kind, single_pk)))
        .collect();
    if pk.len() > 1 {
        let cols = pk
            .iter()
            .map(|c| quote_ident(kind, &c.name))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("  PRIMARY KEY ({cols})"));
    }
    Ok(format!(
        "CREATE TABLE {} (\n{}\n);",
        table.qualified(kind),
        parts.join(",\n")
    ))
}

pub fn truncate_sql(kind: DbKind, table: &TableRef) -> String {
    match kind {
        DbKind::Sqlite => format!("DELETE FROM {};", table.qualified(kind)),
        _ => format!("TRUNCATE TABLE {};", table.qualified(kind)),
    }
}

pub fn drop_sql(kind: DbKind, table: &TableRef, is_view: bool) -> String {
    let what = if is_view { "VIEW" } else { "TABLE" };
    format!("DROP {what} {};", table.qualified(kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            nullable: true,
            ..Default::default()
        }
    }

    #[test]
    fn create_table() {
        let mut id = col("id", "integer");
        id.primary_key = true;
        id.nullable = false;
        let mut name = col("name", "text");
        name.default = "'x'".into();
        let t = TableRef::new(None, "people");
        assert_eq!(
            create_table_sql(DbKind::Sqlite, &t, &[id.clone(), name.clone()]).unwrap(),
            "CREATE TABLE \"people\" (\n  \"id\" integer NOT NULL PRIMARY KEY,\n  \"name\" text DEFAULT 'x'\n);"
        );
        let mut name_pk = name;
        name_pk.primary_key = true;
        let sql = create_table_sql(DbKind::MySql, &t, &[id, name_pk]).unwrap();
        assert!(sql.ends_with("  PRIMARY KEY (`id`, `name`)\n);"));
        assert!(create_table_sql(DbKind::MySql, &t, &[col("", "int")]).is_err());
    }

    #[test]
    fn changes() {
        let t = TableRef::new(Some("public"), "t");
        let pg = |c| change_sql(DbKind::Postgres, &t, &c).unwrap();
        assert_eq!(
            pg(Change::AddColumn(col("n", "int"))),
            ["ALTER TABLE \"public\".\"t\" ADD COLUMN \"n\" int;"]
        );
        assert_eq!(
            pg(Change::DropIndex("i".into())),
            ["DROP INDEX \"public\".\"i\";"]
        );
        let mut new = col("m", "bigint");
        new.nullable = false;
        let out = pg(Change::AlterColumn {
            old: col("n", "int"),
            new,
        });
        assert_eq!(out.len(), 3);
        assert!(out[0].contains("TYPE bigint USING \"n\"::bigint"));
        assert!(out[1].ends_with("SET NOT NULL;"));
        assert!(out[2].ends_with("RENAME COLUMN \"n\" TO \"m\";"));

        let my = TableRef::new(None, "t");
        assert_eq!(
            change_sql(
                DbKind::MySql,
                &my,
                &Change::AddIndex {
                    name: String::new(),
                    columns: vec!["a".into(), "b".into()],
                    unique: true
                }
            )
            .unwrap(),
            ["CREATE UNIQUE INDEX `t_a_b_idx` ON `t` (`a`, `b`);"]
        );
        assert!(change_sql(
            DbKind::Sqlite,
            &my,
            &Change::AlterColumn {
                old: col("a", "int"),
                new: col("a", "text")
            }
        )
        .is_err());
        assert_eq!(truncate_sql(DbKind::Sqlite, &my), "DELETE FROM \"t\";");
    }

    #[test]
    fn sql_server_and_clickhouse() {
        let t = TableRef::new(Some("dbo"), "t");
        let ms = |c| change_sql(DbKind::MsSql, &t, &c).unwrap();
        assert_eq!(
            ms(Change::AddColumn(col("n", "int"))),
            ["ALTER TABLE [dbo].[t] ADD [n] int NULL;"]
        );
        assert_eq!(
            ms(Change::RenameColumn {
                from: "n".into(),
                to: "m".into()
            }),
            ["EXEC sp_rename N'[dbo].[t].[n]', N'm', 'COLUMN';"]
        );
        let mut new = col("n", "bigint");
        new.nullable = false;
        new.default = "0".into();
        let out = ms(Change::AlterColumn {
            old: col("n", "int"),
            new,
        });
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(out[0].starts_with("DECLARE @df sysname"));
        assert!(!out[0].contains(';'));
        assert_eq!(
            out[1],
            "ALTER TABLE [dbo].[t] ALTER COLUMN [n] bigint NOT NULL;"
        );
        assert_eq!(out[2], "ALTER TABLE [dbo].[t] ADD DEFAULT 0 FOR [n];");

        let ch = TableRef::new(None, "t");
        let mut id = col("id", "UInt64");
        id.primary_key = true;
        id.nullable = false;
        assert_eq!(
            create_table_sql(DbKind::ClickHouse, &ch, &[id, col("s", "String")]).unwrap(),
            "CREATE TABLE `t` (\n  `id` UInt64,\n  `s` Nullable(String)\n)\nENGINE = MergeTree\nORDER BY `id`;"
        );
        let out = change_sql(
            DbKind::ClickHouse,
            &ch,
            &Change::AlterColumn {
                old: col("s", "String"),
                new: col("s", "Int32"),
            },
        )
        .unwrap();
        assert_eq!(out, ["ALTER TABLE `t` MODIFY COLUMN `s` Nullable(Int32);"]);
    }
}
