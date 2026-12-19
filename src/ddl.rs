//! SQL for changing a table's structure, and for creating, emptying and
//! dropping tables.

use anyhow::{bail, Result};

use crate::config::DbKind;
use crate::sql::{quote_ident, TableRef};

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
        if !self.nullable {
            s.push_str(" NOT NULL");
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
            vec![format!(
                "ALTER TABLE {t} ADD COLUMN {};",
                c.sql(kind, false)
            )]
        }
        Change::DropColumn(c) => vec![format!("ALTER TABLE {t} DROP COLUMN {};", q(c))],
        Change::RenameColumn { from, to } => {
            if to.trim().is_empty() {
                bail!("the new column name is empty");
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
            let unique = if *unique { "UNIQUE " } else { "" };
            vec![format!(
                "CREATE {unique}INDEX {} ON {t} ({cols});",
                q(&name)
            )]
        }
        Change::DropIndex(name) => vec![match kind {
            DbKind::MySql => format!("DROP INDEX {} ON {t};", q(name)),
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
                DbKind::MySql => format!(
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
}
