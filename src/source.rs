//! Finds the table behind a query's result, so that its rows can be edited
//! and its foreign keys followed.
//!
//! An edit must reach exactly the row it was made on, so this only accepts
//! queries it understands completely: one table, no grouping or set
//! operations, and result columns that match the table's own. Everything
//! else stays read-only.

use crate::config::DbKind;
use crate::db::ColumnInfo;
use crate::sql::TableRef;

/// A name in a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    pub quoted: bool,
}

impl Name {
    /// The name as the server stores it.
    pub fn folded(&self, kind: DbKind) -> String {
        match kind {
            DbKind::Postgres if !self.quoted => self.text.to_lowercase(),
            DbKind::Snowflake if !self.quoted => self.text.to_uppercase(),
            _ => self.text.clone(),
        }
    }

    fn matches(&self, kind: DbKind, other: &str) -> bool {
        match kind {
            DbKind::Postgres | DbKind::Snowflake => self.folded(kind) == other,
            _ => self.text.eq_ignore_ascii_case(other),
        }
    }
}

/// One entry of the select list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    /// `*` or `t.*`.
    Star,
    Column {
        column: Name,
        /// What the result calls it.
        label: Name,
    },
    /// Anything computed.
    Other,
}

/// A query on one table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleTable {
    pub schema: Option<Name>,
    pub table: Name,
    items: Vec<Item>,
}

/// Where a result's rows come from.
#[derive(Clone, Debug)]
pub struct Source {
    pub table: TableRef,
    pub columns: Vec<ColumnInfo>,
    /// For each result column, the table column it shows unchanged.
    pub map: Vec<Option<usize>>,
}

impl Source {
    /// The result columns that hold the primary key, or why rows cannot be
    /// told apart.
    pub fn key(&self) -> Result<Vec<usize>, String> {
        let mut at = Vec::new();
        let mut missing = Vec::new();
        for (i, c) in self.columns.iter().enumerate() {
            if !c.primary_key {
                continue;
            }
            match self.map.iter().position(|m| *m == Some(i)) {
                Some(p) => at.push(p),
                None => missing.push(c.name.as_str()),
            }
        }
        if !missing.is_empty() {
            return Err(format!(
                "To edit these rows, add the primary key to the query: {}.",
                missing.join(", ")
            ));
        }
        if at.is_empty() {
            return Err("This table has no primary key, so its rows cannot be edited here.".into());
        }
        if at.iter().any(|&p| self.is_binary(p)) {
            return Err("The primary key holds binary data, so rows cannot be edited here.".into());
        }
        Ok(at)
    }

    pub fn column(&self, result_column: usize) -> Option<&ColumnInfo> {
        self.columns
            .get(self.map.get(result_column).copied().flatten()?)
    }

    /// Binary values are shown as hex, which would be written back as text.
    pub fn is_binary(&self, result_column: usize) -> bool {
        self.column(result_column).is_some_and(|c| {
            let t = c.data_type.to_ascii_lowercase();
            ["blob", "binary", "bytea", "image", "rowversion"]
                .iter()
                .any(|b| t.contains(b))
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Name(Name),
    Number,
    Str,
    Sym(char),
}

/// Splits a statement into tokens, or `None` if it holds something whose
/// meaning is unclear.
fn tokens(kind: DbKind, sql: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '-' && next == Some('-') {
            // MySQL wants a blank after the dashes; `1--1` is arithmetic.
            if kind == DbKind::MySql && c.get(i + 2).is_some_and(|n| !n.is_whitespace()) {
                return None;
            }
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            // MySQL runs what is in some comments, and other engines nest
            // them: leave both alone.
            if matches!(c.get(i + 2), Some('!' | '+' | 'M')) {
                return None;
            }
            i += 2;
            while !(c.get(i) == Some(&'*') && c.get(i + 1) == Some(&'/')) {
                if i >= c.len() || (c[i] == '/' && c.get(i + 1) == Some(&'*')) {
                    return None;
                }
                i += 1;
            }
            i += 2;
        } else if ch == '\'' || ch == '"' || ch == '`' || (ch == '[' && kind == DbKind::MsSql) {
            let close = if ch == '[' { ']' } else { ch };
            // In MySQL a backslash escapes inside '...' and "...".
            let escapes = kind == DbKind::MySql && ch != '`';
            let mut text = String::new();
            i += 1;
            loop {
                let d = *c.get(i)?;
                if d == '\\' && escapes {
                    text.push(*c.get(i + 1)?);
                    i += 2;
                } else if d == '\\' && ch == '\'' {
                    // E'...' strings read it differently from plain ones.
                    return None;
                } else if d != close {
                    text.push(d);
                    i += 1;
                } else if c.get(i + 1) == Some(&close) {
                    text.push(close);
                    i += 2;
                } else {
                    i += 1;
                    break;
                }
            }
            // "..." is text in MySQL, and may be in SQL Server.
            let is_text =
                ch == '\'' || (ch == '"' && matches!(kind, DbKind::MySql | DbKind::MsSql));
            out.push(if is_text {
                Tok::Str
            } else {
                Tok::Name(Name { text, quoted: true })
            });
        } else if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '$')) {
                i += 1;
            }
            out.push(Tok::Name(Name {
                text: c[start..i].iter().collect(),
                quoted: false,
            }));
        } else if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '.') {
                i += 1;
            }
            out.push(Tok::Number);
        } else if ch == '#' || ch == '$' || ch == '\\' {
            return None;
        } else {
            out.push(Tok::Sym(ch));
            i += 1;
        }
    }
    while out.last() == Some(&Tok::Sym(';')) {
        out.pop();
    }
    (!out.contains(&Tok::Sym(';'))).then_some(out)
}

fn is_word(t: Option<&Tok>, words: &[&str]) -> bool {
    matches!(t, Some(Tok::Name(n)) if !n.quoted && words.iter().any(|w| n.text.eq_ignore_ascii_case(w)))
}

/// Words that may follow the table: the rest of the query then only picks
/// and orders rows.
const AFTER_TABLE: [&str; 6] = ["WHERE", "ORDER", "LIMIT", "OFFSET", "FETCH", "AS"];

/// Words that change what a row of the result stands for.
const NOT_ROWS: [&str; 14] = [
    "GROUP",
    "HAVING",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "MINUS",
    "WINDOW",
    "QUALIFY",
    "INTO",
    "FOR",
    "PROCEDURE",
    "CONNECT",
    "START",
    "OPTION",
];

/// Reads a query on one table; `None` for every other statement.
pub fn single_table(kind: DbKind, sql: &str) -> Option<SingleTable> {
    // These two do not enforce their primary keys, so one key may name
    // several rows.
    if matches!(
        kind,
        DbKind::ClickHouse | DbKind::Snowflake | DbKind::Redis | DbKind::MongoDb
    ) {
        return None;
    }
    let t = tokens(kind, sql)?;
    if !is_word(t.first(), &["SELECT"]) {
        return None;
    }
    let mut i = 1;
    if kind == DbKind::MsSql && is_word(t.get(i), &["TOP"]) {
        i += match (t.get(i + 1)?, t.get(i + 2), t.get(i + 3)) {
            (Tok::Number, _, _) => 2,
            (Tok::Sym('('), Some(Tok::Number), Some(Tok::Sym(')'))) => 4,
            _ => return None,
        };
        if is_word(t.get(i), &["PERCENT", "WITH"]) {
            return None;
        }
    }
    if is_word(t.get(i), &["DISTINCT", "DISTINCTROW", "ALL", "TOP"]) {
        return None;
    }

    // The select list, up to FROM outside any parentheses.
    let mut lists: Vec<&[Tok]> = Vec::new();
    let mut depth = 0i32;
    let mut start = i;
    loop {
        match t.get(i)? {
            Tok::Sym('(' | '[' | '{') => depth += 1,
            Tok::Sym(')' | ']' | '}') => depth -= 1,
            Tok::Sym(',') if depth == 0 => {
                lists.push(&t[start..i]);
                start = i + 1;
            }
            _ if depth == 0 && is_word(t.get(i), &["FROM"]) => break,
            _ if depth == 0 && is_word(t.get(i), &["INTO"]) => return None,
            _ => {}
        }
        i += 1;
    }
    lists.push(&t[start..i]);
    i += 1;

    // The table: `name`, `schema.name`, each with an optional alias.
    let name = |i: usize| match t.get(i) {
        Some(Tok::Name(n)) => Some(n.clone()),
        _ => None,
    };
    let mut table = name(i)?;
    let mut schema = None;
    i += 1;
    if t.get(i) == Some(&Tok::Sym('.')) {
        schema = Some(table);
        table = name(i + 1)?;
        i += 2;
    }
    let mut alias = None;
    if is_word(t.get(i), &["AS"]) {
        alias = Some(name(i + 1)?);
        i += 2;
    } else if let Some(n) = name(i) {
        if n.quoted || !is_word(t.get(i), &AFTER_TABLE) {
            alias = Some(n);
            i += 1;
        }
    }
    // Nothing but conditions and ordering may follow: this leaves out
    // joins, more tables, table functions, hints and samples.
    if i < t.len() && !is_word(t.get(i), &AFTER_TABLE[..5]) {
        return None;
    }
    let mut depth = 0i32;
    while i < t.len() {
        match &t[i] {
            Tok::Sym('(') => depth += 1,
            Tok::Sym(')') => depth -= 1,
            _ if depth == 0
                && is_word(t.get(i), &NOT_ROWS)
                && t.get(i.wrapping_sub(1)) != Some(&Tok::Sym('.')) =>
            {
                return None
            }
            _ => {}
        }
        i += 1;
    }

    let shown = alias.as_ref().unwrap_or(&table);
    let is_ours = |q: &Name| q.matches(kind, &shown.folded(kind));
    let items = lists
        .iter()
        .map(|l| item(l, &is_ours))
        .collect::<Option<Vec<_>>>()?;
    Some(SingleTable {
        schema,
        table,
        items,
    })
}

/// Reads one entry of the select list. `None` if it may stand for several
/// columns that cannot be told here, such as `* EXCLUDE (a)`.
fn item(l: &[Tok], is_ours: &dyn Fn(&Name) -> bool) -> Option<Item> {
    use Tok::{Name as N, Sym};
    let (rest, column) = match l {
        [Sym('*')] => return Some(Item::Star),
        [N(q), Sym('.'), Sym('*')] => return is_ours(q).then_some(Item::Star),
        [Sym('*'), ..] | [N(_), Sym('.'), Sym('*'), ..] => return None,
        [N(q), Sym('.'), N(c), rest @ ..] if is_ours(q) => (rest, c),
        [N(c), rest @ ..] => (rest, c),
        _ => return Some(Item::Other),
    };
    let label = match rest {
        [] => column,
        [N(a)] => a,
        [N(w), N(a)] if !w.quoted && w.text.eq_ignore_ascii_case("AS") => a,
        _ => return Some(Item::Other),
    };
    Some(Item::Column {
        column: column.clone(),
        label: label.clone(),
    })
}

impl SingleTable {
    /// Matches the select list with the columns the result really has.
    /// `None` if they do not line up exactly.
    pub fn map(
        &self,
        kind: DbKind,
        columns: &[ColumnInfo],
        result: &[String],
    ) -> Option<Vec<Option<usize>>> {
        if columns.is_empty() {
            return None;
        }
        // (table column, name in the result)
        let mut out: Vec<(Option<usize>, Option<String>)> = Vec::new();
        for item in &self.items {
            match item {
                Item::Star => out.extend(
                    columns
                        .iter()
                        .enumerate()
                        .map(|(i, c)| (Some(i), Some(c.name.clone()))),
                ),
                Item::Column { column, label } => {
                    let mut hits =
                        (0..columns.len()).filter(|&i| column.matches(kind, &columns[i].name));
                    match (hits.next(), hits.next()) {
                        (Some(i), None) => out.push((Some(i), Some(label.folded(kind)))),
                        // Not a column: CURRENT_DATE, a string, ...
                        _ => out.push((None, None)),
                    }
                }
                Item::Other => out.push((None, None)),
            }
        }
        let same = out.len() == result.len()
            && out.iter().zip(result).all(|((_, name), shown)| {
                name.as_ref().is_none_or(|n| n.eq_ignore_ascii_case(shown))
            });
        same.then(|| out.into_iter().map(|(i, _)| i).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DbKind::*;

    fn columns() -> Vec<ColumnInfo> {
        ["id", "name", "from_date"]
            .iter()
            .map(|n| ColumnInfo {
                name: n.to_string(),
                data_type: "text".into(),
                nullable: true,
                default: None,
                primary_key: *n == "id",
            })
            .collect()
    }

    fn map(kind: DbKind, sql: &str, result: &[&str]) -> Option<Vec<Option<usize>>> {
        let result: Vec<String> = result.iter().map(|r| r.to_string()).collect();
        single_table(kind, sql)?.map(kind, &columns(), &result)
    }

    #[test]
    fn plain_queries() {
        let all = ["id", "name", "from_date"];
        for (kind, sql) in [
            (Postgres, "SELECT * FROM users"),
            (
                Postgres,
                "select * from public.users u where u.id > 3 order by name limit 5;",
            ),
            (Postgres, "SELECT u.* FROM users AS u -- all of them"),
            (
                Postgres,
                "SELECT * FROM users WHERE id IN (SELECT id FROM a GROUP BY id)",
            ),
            (
                MySql,
                "SELECT * FROM `users` WHERE name = 'it\\'s' LIMIT 5, 10",
            ),
            (MsSql, "SELECT TOP 10 * FROM [dbo].[users]"),
            (MsSql, "SELECT TOP (10) * FROM users"),
            (Sqlite, "SELECT /* x */ * FROM users WHERE name = 'a;b'"),
        ] {
            assert_eq!(
                map(kind, sql, &all),
                Some(vec![Some(0), Some(1), Some(2)]),
                "{sql}"
            );
        }
    }

    #[test]
    fn select_lists() {
        let m = |sql, result: &[&str]| map(Postgres, sql, result);
        assert_eq!(
            m(
                "SELECT name AS n, u.id, upper(name) FROM users u",
                &["n", "id", "upper"]
            ),
            Some(vec![Some(1), Some(0), None])
        );
        // An alias that hides another column's name.
        assert_eq!(
            m("SELECT id name FROM users", &["name"]),
            Some(vec![Some(0)])
        );
        assert_eq!(
            m(
                "SELECT CURRENT_DATE, ID FROM users",
                &["current_date", "id"]
            ),
            Some(vec![None, Some(0)])
        );
        // PostgreSQL keeps the case of quoted names.
        assert_eq!(m("SELECT \"ID\" FROM users", &["ID"]), Some(vec![None]));
        assert_eq!(
            m(
                "SELECT id + 1 AS id, 'x' AS name FROM users",
                &["id", "name"]
            ),
            Some(vec![None, None])
        );
        // In MySQL and SQL Server "name" may be a string.
        assert_eq!(
            map(MySql, "SELECT id, \"name\" FROM users", &["id", "name"]),
            Some(vec![Some(0), None])
        );
        // The result does not look as expected: hands off.
        assert_eq!(m("SELECT * FROM users", &["id", "name"]), None);
        assert_eq!(m("SELECT id FROM users", &["other"]), None);
    }

    #[test]
    fn everything_else_is_left_alone() {
        for (kind, sql) in [
            (Postgres, "SELECT * FROM a, b"),
            (Postgres, "SELECT * FROM a JOIN b ON a.id = b.id"),
            (Postgres, "SELECT * FROM a NATURAL JOIN b"),
            (Postgres, "SELECT * FROM a x CROSS JOIN b"),
            (Postgres, "SELECT DISTINCT id FROM a"),
            (Postgres, "SELECT id FROM a GROUP BY id"),
            (Postgres, "SELECT id FROM a WHERE x = 1 GROUP BY id"),
            (Postgres, "SELECT * FROM a UNION SELECT * FROM b"),
            (
                Postgres,
                "SELECT * FROM a WHERE id = 1 UNION ALL SELECT * FROM b",
            ),
            (Postgres, "SELECT * FROM (SELECT * FROM a) x"),
            (Postgres, "SELECT * FROM generate_series(1, 3)"),
            (Postgres, "WITH a AS (SELECT 1) SELECT * FROM a"),
            (Postgres, "SELECT * FROM a TABLESAMPLE SYSTEM (1)"),
            (Postgres, "SELECT id INTO b FROM a"),
            (Postgres, "SELECT b.* FROM a"),
            (Postgres, "SELECT * FROM a WHERE x = E'\\'' "),
            (Postgres, "SELECT 1"),
            (Postgres, "SELECT * FROM a; DELETE FROM a"),
            (Postgres, "TABLE a"),
            (Postgres, "UPDATE a SET id = 1 RETURNING *"),
            (DuckDb, "SELECT * EXCLUDE (id) FROM a"),
            (DuckDb, "SELECT * REPLACE (1 AS id) FROM a"),
            (MsSql, "SELECT * FROM #temp"),
            (MsSql, "SELECT * FROM other.dbo.a"),
            (MsSql, "SELECT TOP 5 PERCENT * FROM a"),
            (MsSql, "SELECT * FROM a WITH (NOLOCK)"),
            (MsSql, "SELECT * FROM a WHERE id = 1 FOR JSON AUTO"),
            (MySql, "SELECT * FROM a /*! JOIN b */"),
            (ClickHouse, "SELECT * FROM a"),
            (Snowflake, "SELECT * FROM a"),
        ] {
            assert_eq!(single_table(kind, sql), None, "{sql}");
        }
    }

    #[test]
    fn keys() {
        let source = |map: Vec<Option<usize>>| Source {
            table: TableRef::new(None, "users"),
            columns: columns(),
            map,
        };
        assert_eq!(source(vec![Some(1), Some(0)]).key(), Ok(vec![1]));
        assert!(source(vec![Some(1), None])
            .key()
            .unwrap_err()
            .contains("id"));
        let mut none = source(vec![Some(0)]);
        none.columns[0].primary_key = false;
        assert!(none.key().is_err());
        let mut binary = source(vec![Some(0)]);
        for t in ["BLOB", "varbinary(16)", "binary(16)", "longblob", "bytea"] {
            binary.columns[0].data_type = t.into();
            assert!(binary.key().is_err(), "{t}");
        }
        binary.columns[0].data_type = "timestamp".into();
        assert!(binary.key().is_ok());
    }
}
