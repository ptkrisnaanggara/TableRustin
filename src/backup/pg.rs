//! The built-in SQL backup of PostgreSQL and its relatives: what to create,
//! in an order in which every object finds the ones it needs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;

use anyhow::Result;

use super::dump::{insert_selected, DumpStats, Out, Rows};
use crate::config::{DbKind, Engine};
use crate::db::Database;
use crate::sql::{quote_ident, quote_literal, TableRef};

const K: DbKind = DbKind::Postgres;
const SYSTEM: &str = "('pg_catalog', 'information_schema', 'crdb_internal', 'pg_extension')";

/// A column whose values the server makes itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Computed {
    /// What follows the type in CREATE TABLE.
    pub clause: String,
    /// GENERATED ALWAYS AS (expression): cannot be inserted into.
    pub generated: bool,
    /// GENERATED ALWAYS AS IDENTITY: inserting needs OVERRIDING SYSTEM VALUE.
    pub always_identity: bool,
}

/// What CREATE TABLE says beyond names, types and defaults.
#[derive(Clone, Debug, Default)]
pub struct TableExtras {
    pub columns: HashMap<String, Computed>,
    /// ` PARTITION BY ...`, or empty.
    pub partition_by: String,
    /// `parent FOR VALUES ...`, for a partition.
    pub partition_of: Option<String>,
}

async fn version(db: &Database) -> Result<u32> {
    if db.engine == Engine::Redshift {
        return Ok(0);
    }
    let rs = db.run("SHOW server_version_num").await?;
    Ok(rs.cell(0, 0).and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// PostgreSQL's whole catalog is there to read; the servers that only speak
/// its protocol have parts of it.
fn full_catalog(db: &Database) -> bool {
    matches!(db.engine, Engine::Postgres | Engine::Greenplum)
}

pub async fn table_extras(db: &Database, table: &TableRef) -> Result<TableExtras> {
    extras(db, table, version(db).await?).await
}

async fn extras(db: &Database, table: &TableRef, version: u32) -> Result<TableExtras> {
    let mut out = TableExtras::default();
    let full = full_catalog(db);
    let oid = format!("{}::regclass", quote_literal(K, Some(&table.qualified(K))));
    if version >= 120_000 {
        let rs = db
            .run(&format!(
                "SELECT a.attname, a.attgenerated::text, pg_get_expr(d.adbin, d.adrelid) \
                 FROM pg_attribute a \
                 JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped \
                 AND a.attgenerated::text <> ''"
            ))
            .await?;
        for r in rs.rows {
            let [Some(name), Some(how), Some(expr)] = r.as_slice() else {
                continue;
            };
            let how = if how == "v" { "VIRTUAL" } else { "STORED" };
            out.columns.insert(
                name.clone(),
                Computed {
                    clause: format!("GENERATED ALWAYS AS ({expr}) {how}"),
                    generated: true,
                    always_identity: false,
                },
            );
        }
    }
    if !full || version < 100_000 {
        return Ok(out);
    }
    let rs = db
        .run(&format!(
            "SELECT a.attname, a.attidentity::text, s.seqstart, s.seqincrement \
             FROM pg_attribute a \
             LEFT JOIN pg_depend d ON d.refclassid = 'pg_class'::regclass \
               AND d.refobjid = a.attrelid AND d.refobjsubid = a.attnum \
               AND d.classid = 'pg_class'::regclass AND d.deptype = 'i' \
             LEFT JOIN pg_sequence s ON s.seqrelid = d.objid \
             WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped \
             AND a.attidentity::text <> ''"
        ))
        .await?;
    for r in rs.rows {
        let [Some(name), Some(how), start, step] = r.as_slice() else {
            continue;
        };
        let always = how == "a";
        let mut clause = format!(
            "GENERATED {} AS IDENTITY",
            if always { "ALWAYS" } else { "BY DEFAULT" }
        );
        if let (Some(start), Some(step)) = (start, step) {
            if (start.as_str(), step.as_str()) != ("1", "1") {
                clause.push_str(&format!(" (START WITH {start} INCREMENT BY {step})"));
            }
        }
        out.columns.insert(
            name.clone(),
            Computed {
                clause,
                generated: false,
                always_identity: always,
            },
        );
    }
    let rs = db
        .run(&format!(
            "SELECT CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END, \
             CASE WHEN c.relispartition THEN pg_get_expr(c.relpartbound, c.oid) END, \
             n.nspname, p.relname \
             FROM pg_class c LEFT JOIN pg_inherits i ON i.inhrelid = c.oid AND c.relispartition \
             LEFT JOIN pg_class p ON p.oid = i.inhparent \
             LEFT JOIN pg_namespace n ON n.oid = p.relnamespace \
             WHERE c.oid = {oid}"
        ))
        .await?;
    if let Some(key) = rs.cell(0, 0) {
        out.partition_by = format!(" PARTITION BY {key}");
    }
    if let (Some(bound), Some(schema), Some(name)) = (rs.cell(0, 1), rs.cell(0, 2), rs.cell(0, 3)) {
        let parent = TableRef::new(Some(schema), name).qualified(K);
        out.partition_of = Some(format!("{parent} {bound}"));
    }
    Ok(out)
}

fn not_system(col: &str) -> String {
    format!("{col} NOT IN {SYSTEM} AND {col} NOT LIKE 'pg_toast%' AND {col} NOT LIKE 'pg_temp%'")
}

/// Left out: what an extension made comes back with the extension.
fn not_extension(catalog: &str, oid: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM pg_depend x WHERE x.classid = '{catalog}'::regclass \
         AND x.objid = {oid} AND x.deptype = 'e')"
    )
}

/// The rows of a query, with NULL as empty text.
async fn rows(db: &Database, sql: &str) -> Result<Vec<Vec<String>>> {
    Ok(db
        .run(sql)
        .await?
        .rows
        .into_iter()
        .map(|r| r.into_iter().map(Option::unwrap_or_default).collect())
        .collect())
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(K, schema), quote_ident(K, name))
}

/// Something to create with one statement and drop with another.
struct Object {
    create: String,
    drop: String,
}

/// Enums, domains, composite and range types, in the order they were made.
async fn types(db: &Database) -> Result<Vec<Object>> {
    let found = rows(
        db,
        &format!(
            "SELECT n.nspname, t.typname, t.typtype::text, \
             CASE t.typtype \
               WHEN 'e' THEN 'ENUM (' || (SELECT string_agg(quote_literal(e.enumlabel), ', ' \
                 ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid) || ')' \
               WHEN 'c' THEN '(' || (SELECT string_agg(quote_ident(a.attname) || ' ' || \
                 format_type(a.atttypid, a.atttypmod), ', ' ORDER BY a.attnum) FROM pg_attribute a \
                 WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped) || ')' \
               WHEN 'r' THEN 'RANGE (SUBTYPE = ' || (SELECT format_type(r.rngsubtype, NULL) \
                 FROM pg_range r WHERE r.rngtypid = t.oid) || ')' \
               ELSE format_type(t.typbasetype, t.typtypmod) \
                 || COALESCE(' DEFAULT ' || pg_get_expr(t.typdefaultbin, 0), '') \
                 || CASE WHEN t.typnotnull THEN ' NOT NULL' ELSE '' END \
                 || COALESCE((SELECT string_agg(' CONSTRAINT ' || quote_ident(k.conname) || ' ' \
                   || pg_get_constraintdef(k.oid), '' ORDER BY k.conname) FROM pg_constraint k \
                   WHERE k.contypid = t.oid AND k.contype = 'c'), '') \
             END \
             FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
             LEFT JOIN pg_class c ON c.oid = t.typrelid \
             WHERE {} AND (t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND c.relkind = 'c')) \
             AND {} ORDER BY t.oid",
            not_system("n.nspname"),
            not_extension("pg_type", "t.oid")
        ),
    )
    .await?;
    Ok(found
        .into_iter()
        .map(|r| {
            let name = qualified(&r[0], &r[1]);
            let (word, body) = match r[2].as_str() {
                // An enum may have no values, a type no attributes.
                "e" if r[3].is_empty() => ("TYPE", "ENUM ()"),
                "c" if r[3].is_empty() => ("TYPE", "()"),
                "d" => ("DOMAIN", r[3].as_str()),
                _ => ("TYPE", r[3].as_str()),
            };
            Object {
                create: format!("CREATE {word} {name} AS {body};"),
                drop: format!("DROP {word} IF EXISTS {name};"),
            }
        })
        .collect())
}

/// Functions and procedures, each with what must exist before it: 0 for
/// nothing but types, 1 for tables, 2 for views.
async fn functions(db: &Database, version: u32) -> Result<Vec<(u8, Object)>> {
    let kind = if version >= 110_000 {
        "p.prokind::text"
    } else {
        "'f'"
    };
    let found = rows(
        db,
        &format!(
            "SELECT n.nspname, p.proname, {kind}, pg_get_function_identity_arguments(p.oid), \
             pg_get_functiondef(p.oid), \
             (SELECT max(CASE WHEN c.relkind IN ('v', 'm') THEN 2 ELSE 1 END) FROM pg_depend d \
              LEFT JOIN pg_type t ON d.refclassid = 'pg_type'::regclass AND t.oid = d.refobjid \
              LEFT JOIN pg_type e ON e.oid = t.typelem AND t.typcategory = 'A' \
              JOIN pg_class c ON c.oid = CASE WHEN d.refclassid = 'pg_class'::regclass \
                THEN d.refobjid ELSE COALESCE(NULLIF(e.typrelid, 0), t.typrelid) END \
              WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND c.relkind <> 'c') \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE {} AND NOT EXISTS (SELECT 1 FROM pg_aggregate g WHERE g.aggfnoid = p.oid) \
             AND {} ORDER BY p.oid",
            not_system("n.nspname"),
            not_extension("pg_proc", "p.oid")
        ),
    )
    .await?;
    Ok(found
        .into_iter()
        .map(|r| {
            let word = if r[2] == "p" { "PROCEDURE" } else { "FUNCTION" };
            let object = Object {
                create: format!("{};", r[4].trim_end()),
                drop: format!(
                    "DROP {word} IF EXISTS {}({});",
                    qualified(&r[0], &r[1]),
                    r[3]
                ),
            };
            (r[5].parse().unwrap_or(0), object)
        })
        .collect())
}

/// Views and materialized views, each after the ones it reads.
async fn views(db: &Database) -> Result<Vec<Object>> {
    let found = rows(
        db,
        &format!(
            "SELECT c.oid, n.nspname, c.relname, c.relkind::text, pg_get_viewdef(c.oid), \
             array_to_string(c.reloptions, ', ') \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('v', 'm') AND {} AND {} ORDER BY 2, 3",
            not_system("n.nspname"),
            not_extension("pg_class", "c.oid")
        ),
    )
    .await?;
    let mut reads: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows(
        db,
        "SELECT DISTINCT r.ev_class, d.refobjid FROM pg_rewrite r \
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid \
         WHERE d.refclassid = 'pg_class'::regclass AND d.refobjid <> r.ev_class",
    )
    .await?
    {
        reads.entry(r[0].clone()).or_default().push(r[1].clone());
    }
    let ids: Vec<&str> = found.iter().map(|r| r[0].as_str()).collect();
    Ok(in_order(&ids, &reads)
        .into_iter()
        .map(|i| {
            let r = &found[i];
            let name = qualified(&r[1], &r[2]);
            let word = if r[3] == "m" {
                "MATERIALIZED VIEW"
            } else {
                "VIEW"
            };
            let options = if r[5].is_empty() {
                String::new()
            } else {
                format!(" WITH ({})", r[5])
            };
            let body = r[4].trim().trim_end_matches(';');
            Object {
                create: format!("CREATE {word} {name}{options} AS\n{body};"),
                drop: format!("DROP {word} IF EXISTS {name} CASCADE;"),
            }
        })
        .collect())
}

/// The positions of `ids`, each after those it `needs`.
pub(super) fn in_order(ids: &[&str], needs: &BTreeMap<String, Vec<String>>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut done: BTreeSet<usize> = BTreeSet::new();
    while out.len() < ids.len() {
        let before = out.len();
        for (i, id) in ids.iter().enumerate() {
            let ready = needs.get(*id).into_iter().flatten().all(|n| {
                n == id
                    || ids
                        .iter()
                        .position(|x| x == n)
                        .is_none_or(|p| done.contains(&p))
            });
            if !done.contains(&i) && ready {
                done.insert(i);
                out.push(i);
            }
        }
        if out.len() == before {
            // A circle: keep the given order for the rest.
            out.extend((0..ids.len()).filter(|i| !done.contains(i)));
        }
    }
    out
}

/// The tables, each partition after the table it belongs to, and whether
/// the table only holds partitions.
async fn tables(db: &Database, version: u32) -> Result<Vec<(TableRef, bool)>> {
    if !full_catalog(db) {
        return Ok(db
            .tables()
            .await?
            .into_iter()
            .filter(|t| !t.is_view)
            .map(|t| (t.table_ref(), false))
            .collect());
    }
    let is_partition = if version >= 100_000 {
        "c.relispartition"
    } else {
        "false"
    };
    let found = rows(
        db,
        &format!(
            "SELECT c.oid, n.nspname, c.relname, c.relkind::text, i.inhparent \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN pg_inherits i ON i.inhrelid = c.oid AND {is_partition} \
             WHERE c.relkind IN ('r', 'p', 'f') AND c.relpersistence <> 't' AND {} AND {} \
             ORDER BY 2, 3",
            not_system("n.nspname"),
            not_extension("pg_class", "c.oid")
        ),
    )
    .await?;
    let needs = found
        .iter()
        .map(|r| (r[0].clone(), vec![r[4].clone()]))
        .collect();
    let ids: Vec<&str> = found.iter().map(|r| r[0].as_str()).collect();
    Ok(in_order(&ids, &needs)
        .into_iter()
        .map(|i| {
            let r = &found[i];
            (TableRef::new(Some(&r[1]), &r[2]), r[3] == "p")
        })
        .collect())
}

pub async fn write(db: &Database, out: Out<'_>) -> Result<DumpStats> {
    let mut stats = DumpStats::default();
    let full = full_catalog(db);
    let version = version(db).await?;
    writeln!(
        out,
        "SET client_encoding = 'UTF8';\nSET standard_conforming_strings = on;"
    )?;
    if full {
        // Bodies may name tables that only come later.
        writeln!(out, "SET check_function_bodies = off;")?;
    }
    writeln!(out)?;

    let own_schema = if full {
        not_extension("pg_namespace", "oid")
    } else {
        "true".into()
    };
    for r in rows(
        db,
        &format!(
            "SELECT nspname FROM pg_namespace WHERE {} AND nspname <> 'public' AND {own_schema} \
             ORDER BY 1",
            not_system("nspname")
        ),
    )
    .await?
    {
        writeln!(
            out,
            "CREATE SCHEMA IF NOT EXISTS {};",
            quote_ident(K, &r[0])
        )?;
    }

    let tables = tables(db, version).await?;
    let (mut types_, mut functions_) = (Vec::new(), Vec::new());
    let views = if full {
        types_ = types(db).await?;
        functions_ = functions(db, version).await?;
        views(db).await?
    } else {
        rows(
            db,
            &format!(
                "SELECT schemaname, viewname, definition FROM pg_views WHERE {} ORDER BY 1, 2",
                not_system("schemaname")
            ),
        )
        .await?
        .into_iter()
        .map(|r| {
            let name = qualified(&r[0], &r[1]);
            let body = r[2].trim().trim_end_matches(';');
            Object {
                create: format!("CREATE VIEW {name} AS\n{body};"),
                drop: format!("DROP VIEW IF EXISTS {name} CASCADE;"),
            }
        })
        .collect()
    };
    // The sequence of an identity column comes with the column.
    let own_sequence = if full {
        let oid = "(quote_ident(schemaname) || '.' || quote_ident(sequencename))::regclass";
        format!(
            "NOT EXISTS (SELECT 1 FROM pg_depend x WHERE x.classid = 'pg_class'::regclass \
             AND x.objid = {oid} AND x.deptype IN ('i', 'e'))"
        )
    } else {
        "true".into()
    };
    let sequences = rows(
        db,
        &format!(
            "SELECT schemaname, sequencename, format_type(data_type::oid, NULL), start_value, \
             increment_by, last_value, min_value, max_value, cycle::text FROM pg_sequences \
             WHERE {} AND {own_sequence} ORDER BY 1, 2",
            not_system("schemaname")
        ),
    )
    .await?;

    // Drop what exists first; CASCADE takes dependent objects along.
    // Functions and types go without it: something this backup does not
    // hold may use them, and must not lose a column to a restore.
    for v in views.iter().rev() {
        writeln!(out, "{}", v.drop)?;
    }
    for (t, _) in &tables {
        writeln!(out, "DROP TABLE IF EXISTS {} CASCADE;", t.qualified(K))?;
    }
    for r in &sequences {
        writeln!(
            out,
            "DROP SEQUENCE IF EXISTS {} CASCADE;",
            qualified(&r[0], &r[1])
        )?;
    }
    for (_, f) in functions_.iter().rev() {
        writeln!(out, "{}", f.drop)?;
    }
    for t in types_.iter().rev() {
        writeln!(out, "{}", t.drop)?;
    }
    writeln!(out)?;

    if full {
        for r in rows(
            db,
            "SELECT e.extname, n.nspname FROM pg_extension e \
             JOIN pg_namespace n ON n.oid = e.extnamespace WHERE e.extname <> 'plpgsql' ORDER BY e.oid",
        )
        .await?
        {
            // Not every extension is used by a table. If one that is
            // cannot be made here, the statement that needs it says so.
            writeln!(
                out,
                "DO $do$ BEGIN CREATE EXTENSION IF NOT EXISTS {} WITH SCHEMA {}; \
                 EXCEPTION WHEN OTHERS THEN RAISE NOTICE '%', SQLERRM; END $do$;",
                quote_ident(K, &r[0]),
                quote_ident(K, &r[1])
            )?;
        }
    }
    let write_functions = |out: &mut (dyn Write + Send), needs: u8| -> Result<()> {
        for (_, f) in functions_.iter().filter(|(n, _)| *n == needs) {
            writeln!(out, "{}", f.create)?;
        }
        Ok(())
    };
    for t in &types_ {
        writeln!(out, "{}", t.create)?;
    }
    write_functions(&mut *out, 0)?;
    for r in &sequences {
        let cycle = if r[8] == "true" { " CYCLE" } else { "" };
        writeln!(
            out,
            "CREATE SEQUENCE {} AS {} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {}{cycle};",
            qualified(&r[0], &r[1]),
            r[2],
            r[3],
            r[4],
            r[6],
            r[7],
        )?;
    }

    let mut identities: Vec<(TableRef, String)> = Vec::new();
    for (table, only_partitions) in &tables {
        let columns = db.columns(table).await?;
        let extras = extras(db, table, version).await?;
        let name = table.qualified(K);
        writeln!(out, "\n-- Table {name}")?;
        writeln!(out, "{}", db.ddl(table, &columns).await?)?;
        stats.tables += 1;
        for c in &columns {
            if extras.columns.get(&c.name).is_some_and(|x| !x.generated) {
                identities.push((table.clone(), c.name.clone()));
            }
        }
        // The rows are in the partitions, which are tables of their own.
        if *only_partitions {
            continue;
        }
        let generated = extras.columns.values().any(|c| c.generated);
        let kept: Vec<String> = columns
            .iter()
            .filter(|c| !extras.columns.get(&c.name).is_some_and(|x| x.generated))
            .map(|c| c.name.clone())
            .collect();
        let source = Rows {
            columns: generated.then_some(kept.as_slice()),
            // Without the rows of tables that inherit from this one.
            from: if full {
                format!("ONLY {name}")
            } else {
                name.clone()
            },
            clause: if extras.columns.values().any(|c| c.always_identity) {
                " OVERRIDING SYSTEM VALUE"
            } else {
                ""
            },
        };
        insert_selected(db, table, source, out, &mut stats).await?;
    }
    writeln!(out)?;
    write_functions(&mut *out, 1)?;

    for r in sequences.iter().filter(|r| !r[5].is_empty()) {
        writeln!(
            out,
            "SELECT setval({}, {}, true);",
            quote_literal(K, Some(&qualified(&r[0], &r[1]))),
            r[5]
        )?;
    }
    for (table, column) in &identities {
        let sequence = format!(
            "pg_get_serial_sequence({}, {})",
            quote_literal(K, Some(&table.qualified(K))),
            quote_literal(K, Some(column))
        );
        let last = rows(
            db,
            &format!(
                "SELECT last_value FROM pg_sequences WHERE \
                 (quote_ident(schemaname) || '.' || quote_ident(sequencename))::regclass \
                 = {sequence}::regclass"
            ),
        )
        .await?;
        if let Some(last) = last.first().map(|r| &r[0]).filter(|v| !v.is_empty()) {
            writeln!(out, "SELECT setval({sequence}, {last}, true);")?;
        }
    }
    // Sequences that belong to a column go when the table is dropped.
    for r in rows(
        db,
        &format!(
            "SELECT sn.nspname, s.relname, tn.nspname, t.relname, a.attname \
             FROM pg_depend d \
             JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' \
             JOIN pg_namespace sn ON sn.oid = s.relnamespace \
             JOIN pg_class t ON t.oid = d.refobjid \
             JOIN pg_namespace tn ON tn.oid = t.relnamespace \
             JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = d.refobjsubid \
             WHERE d.deptype = 'a' AND {}",
            not_system("sn.nspname")
        ),
    )
    .await?
    {
        writeln!(
            out,
            "ALTER SEQUENCE {} OWNED BY {}.{};",
            qualified(&r[0], &r[1]),
            qualified(&r[2], &r[3]),
            quote_ident(K, &r[4])
        )?;
    }

    // A partition gets its parent's constraints and indexes from the parent.
    let own_constraint = if full && version >= 110_000 {
        "con.conparentid = 0 AND con.conislocal AND (con.contype <> 'p' OR c.relispartition)"
    } else {
        "con.contype <> 'p'"
    };
    let no_extension_table = if full {
        not_extension("pg_class", "c.oid")
    } else {
        "true".into()
    };
    for r in rows(
        db,
        &format!(
            "SELECT n.nspname, c.relname, con.conname, pg_get_constraintdef(con.oid) \
             FROM pg_constraint con \
             JOIN pg_class c ON c.oid = con.conrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE con.contype IN ('p', 'u', 'c', 'x', 'f') AND {own_constraint} \
             AND {no_extension_table} AND {} \
             ORDER BY con.contype = 'f', n.nspname, c.relname, con.conname",
            not_system("n.nspname")
        ),
    )
    .await?
    {
        writeln!(
            out,
            "ALTER TABLE {} ADD CONSTRAINT {} {};",
            qualified(&r[0], &r[1]),
            quote_ident(K, &r[2]),
            r[3]
        )?;
    }
    let own_index = if full {
        format!(
            "NOT EXISTS (SELECT 1 FROM pg_inherits ii WHERE ii.inhrelid = ic.oid) AND {}",
            not_extension("pg_class", "t.oid")
        )
    } else {
        "true".into()
    };
    let indexes = rows(
        db,
        &format!(
            "SELECT i.indexdef, t.relkind::text FROM pg_indexes i \
             JOIN pg_class ic ON ic.relname = i.indexname \
             JOIN pg_namespace n ON n.oid = ic.relnamespace AND n.nspname = i.schemaname \
             JOIN pg_class t ON t.relname = i.tablename AND t.relnamespace = n.oid \
             WHERE {} AND {own_index} \
             AND NOT EXISTS (SELECT 1 FROM pg_constraint con WHERE con.conindid = ic.oid) \
             ORDER BY i.schemaname, i.tablename, i.indexname",
            not_system("i.schemaname")
        ),
    )
    .await?;
    // The index of a partitioned table is to reach its partitions too.
    let create_index = |r: &Vec<String>| match r[1].as_str() {
        "p" => format!("{};", r[0].replacen(" ON ONLY ", " ON ", 1)),
        _ => format!("{};", r[0]),
    };
    for r in indexes.iter().filter(|r| r[1] != "m") {
        writeln!(out, "{}", create_index(r))?;
    }
    for v in &views {
        writeln!(out, "{}", v.create)?;
    }
    for r in indexes.iter().filter(|r| r[1] == "m") {
        writeln!(out, "{}", create_index(r))?;
    }
    write_functions(&mut *out, 2)?;

    if full {
        for r in rows(
            db,
            &format!(
                "SELECT pg_get_triggerdef(t.oid), t.tgenabled::text, n.nspname, c.relname, t.tgname \
                 FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE NOT t.tgisinternal AND {} AND {} AND NOT EXISTS (SELECT 1 FROM pg_inherits i \
                   JOIN pg_class p ON p.oid = i.inhparent AND p.relkind = 'p' \
                   JOIN pg_trigger pt ON pt.tgrelid = p.oid AND pt.tgname = t.tgname \
                   WHERE i.inhrelid = t.tgrelid) \
                 ORDER BY t.oid",
                not_system("n.nspname"),
                not_extension("pg_class", "c.oid")
            ),
        )
        .await?
        {
            writeln!(out, "{};", r[0])?;
            if r[1] == "D" {
                writeln!(
                    out,
                    "ALTER TABLE {} DISABLE TRIGGER {};",
                    qualified(&r[2], &r[3]),
                    quote_ident(K, &r[4])
                )?;
            }
        }
        writeln!(out, "RESET check_function_bodies;")?;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_need() {
        let needs = BTreeMap::from([
            ("a".to_string(), vec!["c".to_string(), "table".to_string()]),
            ("c".to_string(), vec!["b".to_string()]),
        ]);
        assert_eq!(in_order(&["a", "b", "c"], &needs), [1, 2, 0]);
        let circle = BTreeMap::from([
            ("a".to_string(), vec!["b".to_string()]),
            ("b".to_string(), vec!["a".to_string()]),
        ]);
        assert_eq!(in_order(&["a", "b"], &circle), [0, 1]);
    }
}
