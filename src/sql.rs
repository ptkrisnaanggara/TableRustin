//! SQL text generation: quoting, browsing, filters, row edits and splitting.
//!
//! Values are written into statements as quoted string literals. All three
//! supported databases coerce a quoted literal to the column's type, so the
//! text shown in the grid can be written back as it is, and the statements
//! shown in the review window are exactly the ones that run.

use crate::config::DbKind;

/// A cell value: `None` is SQL `NULL`.
pub type Cell = Option<String>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TableRef {
    pub schema: Option<String>,
    pub name: String,
}

impl TableRef {
    pub fn new(schema: Option<&str>, name: &str) -> Self {
        Self {
            schema: schema.map(str::to_string),
            name: name.to_string(),
        }
    }

    pub fn qualified(&self, kind: DbKind) -> String {
        match &self.schema {
            Some(s) if !s.is_empty() => {
                format!("{}.{}", quote_ident(kind, s), quote_ident(kind, &self.name))
            }
            _ => quote_ident(kind, &self.name),
        }
    }
}

/// Quotes an identifier (table or column name).
pub fn quote_ident(kind: DbKind, ident: &str) -> String {
    match kind {
        DbKind::MySql | DbKind::ClickHouse => format!("`{}`", ident.replace('`', "``")),
        DbKind::MsSql => format!("[{}]", ident.replace(']', "]]")),
        DbKind::Postgres
        | DbKind::Sqlite
        | DbKind::DuckDb
        | DbKind::Snowflake
        | DbKind::Redis
        | DbKind::MongoDb => {
            format!("\"{}\"", ident.replace('"', "\"\""))
        }
    }
}

/// Quotes a value as a string literal, or writes `NULL`.
pub fn quote_literal(kind: DbKind, value: Option<&str>) -> String {
    let Some(v) = value else { return "NULL".into() };
    let mut escaped = v.replace('\'', "''");
    match kind {
        // MySQL, ClickHouse and Snowflake treat backslash as an escape
        // character inside literals.
        DbKind::MySql | DbKind::ClickHouse | DbKind::Snowflake => {
            escaped = escaped.replace('\\', "\\\\");
            format!("'{escaped}'")
        }
        // N'...' keeps characters outside the database's code page.
        DbKind::MsSql => format!("N'{escaped}'"),
        _ => format!("'{escaped}'"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterOp {
    Eq,
    NotEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
    Contains,
    NotContains,
    Like,
    NotLike,
    In,
    NotIn,
    IsNull,
    IsNotNull,
}

impl FilterOp {
    pub const ALL: [FilterOp; 14] = [
        FilterOp::Eq,
        FilterOp::NotEq,
        FilterOp::Lt,
        FilterOp::Gt,
        FilterOp::LtEq,
        FilterOp::GtEq,
        FilterOp::Contains,
        FilterOp::NotContains,
        FilterOp::Like,
        FilterOp::NotLike,
        FilterOp::In,
        FilterOp::NotIn,
        FilterOp::IsNull,
        FilterOp::IsNotNull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FilterOp::Eq => "=",
            FilterOp::NotEq => "<>",
            FilterOp::Lt => "<",
            FilterOp::Gt => ">",
            FilterOp::LtEq => "<=",
            FilterOp::GtEq => ">=",
            FilterOp::Contains => "contains",
            FilterOp::NotContains => "not contains",
            FilterOp::Like => "LIKE",
            FilterOp::NotLike => "NOT LIKE",
            FilterOp::In => "IN",
            FilterOp::NotIn => "NOT IN",
            FilterOp::IsNull => "IS NULL",
            FilterOp::IsNotNull => "IS NOT NULL",
        }
    }

    pub fn takes_value(self) -> bool {
        !matches!(self, FilterOp::IsNull | FilterOp::IsNotNull)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub enabled: bool,
    pub column: String,
    pub op: FilterOp,
    pub value: String,
}

impl Filter {
    pub fn to_sql(&self, kind: DbKind) -> String {
        let col = quote_ident(kind, &self.column);
        // Pattern operators on PostgreSQL need text, whatever the column type.
        let pg_like = matches!(kind, DbKind::Postgres | DbKind::DuckDb | DbKind::Snowflake);
        let text_col = match kind {
            _ if pg_like => format!("CAST({col} AS TEXT)"),
            DbKind::MsSql => format!("CAST({col} AS NVARCHAR(MAX))"),
            DbKind::ClickHouse => format!("toString({col})"),
            _ => col.clone(),
        };
        let like = if pg_like || kind == DbKind::ClickHouse {
            "ILIKE"
        } else {
            "LIKE"
        };
        // SQL Server has no default escape character for LIKE.
        let escape = if kind == DbKind::MsSql {
            " ESCAPE '\\'"
        } else {
            ""
        };
        let lit = |v: &str| quote_literal(kind, Some(v));
        let list = || {
            self.value
                .split(',')
                .map(|v| lit(v.trim()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut contains = format!("%{}%", escape_like(&self.value));
        if kind == DbKind::MsSql {
            // `[` opens a character class in SQL Server patterns.
            contains = format!("%{}%", escape_like(&self.value).replace('[', "\\["));
        }
        match self.op {
            FilterOp::Eq => format!("{col} = {}", lit(&self.value)),
            FilterOp::NotEq => format!("{col} <> {}", lit(&self.value)),
            FilterOp::Lt => format!("{col} < {}", lit(&self.value)),
            FilterOp::Gt => format!("{col} > {}", lit(&self.value)),
            FilterOp::LtEq => format!("{col} <= {}", lit(&self.value)),
            FilterOp::GtEq => format!("{col} >= {}", lit(&self.value)),
            FilterOp::Contains => format!("{text_col} {like} {}{escape}", lit(&contains)),
            FilterOp::NotContains => {
                format!("{text_col} NOT {like} {}{escape}", lit(&contains))
            }
            FilterOp::Like => format!("{text_col} LIKE {}", lit(&self.value)),
            FilterOp::NotLike => format!("{text_col} NOT LIKE {}", lit(&self.value)),
            FilterOp::In => format!("{col} IN ({})", list()),
            FilterOp::NotIn => format!("{col} NOT IN ({})", list()),
            FilterOp::IsNull => format!("{col} IS NULL"),
            FilterOp::IsNotNull => format!("{col} IS NOT NULL"),
        }
    }
}

/// Escapes `%` and `_` for a `contains` search. The backslash is the default
/// LIKE escape character in PostgreSQL and MySQL; SQLite has no default, so
/// there `%` and `_` stay wildcards, which only widens the match.
fn escape_like(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Joins the enabled filters, and an optional raw `WHERE` text, with `AND`.
pub fn where_clause(kind: DbKind, filters: &[Filter], raw: &str) -> Option<String> {
    let mut parts: Vec<String> = filters
        .iter()
        .filter(|f| f.enabled && !f.column.is_empty())
        .filter(|f| {
            !f.op.takes_value()
                || !f.value.is_empty()
                || matches!(f.op, FilterOp::Eq | FilterOp::NotEq)
        })
        .map(|f| f.to_sql(kind))
        .collect();
    let raw = raw.trim();
    if !raw.is_empty() {
        parts.push(format!("({raw})"));
    }
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

#[derive(Clone, Debug, Default)]
pub struct Browse {
    pub where_clause: Option<String>,
    /// Column name and ascending flag.
    pub order_by: Option<(String, bool)>,
    pub limit: usize,
    pub offset: usize,
}

pub fn select_sql(kind: DbKind, table: &TableRef, b: &Browse) -> String {
    let mut sql = format!("SELECT * FROM {}", table.qualified(kind));
    if let Some(w) = &b.where_clause {
        sql.push_str(&format!(" WHERE {w}"));
    }
    if let Some((col, asc)) = &b.order_by {
        sql.push_str(&format!(
            " ORDER BY {} {}",
            quote_ident(kind, col),
            if *asc { "ASC" } else { "DESC" }
        ));
    }
    if kind == DbKind::MsSql {
        // OFFSET ... FETCH needs an ORDER BY; (SELECT NULL) keeps the
        // server's own order.
        if b.limit > 0 {
            if b.order_by.is_none() {
                sql.push_str(" ORDER BY (SELECT NULL)");
            }
            sql.push_str(&format!(
                " OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                b.offset, b.limit
            ));
        }
        return sql;
    }
    if b.limit > 0 {
        sql.push_str(&format!(" LIMIT {} OFFSET {}", b.limit, b.offset));
    }
    sql
}

pub fn count_sql(kind: DbKind, table: &TableRef, where_clause: Option<&str>) -> String {
    let mut sql = format!("SELECT COUNT(*) FROM {}", table.qualified(kind));
    if let Some(w) = where_clause {
        sql.push_str(&format!(" WHERE {w}"));
    }
    sql
}

/// A change to one row, as made in the data grid.
#[derive(Clone, Debug, PartialEq)]
pub enum RowEdit {
    /// `key` identifies the row: its primary key columns, or every column
    /// when the table has no primary key.
    Update {
        key: Vec<(String, Cell)>,
        changes: Vec<(String, Cell)>,
    },
    /// Columns left out get their default value.
    Insert {
        values: Vec<(String, Cell)>,
    },
    Delete {
        key: Vec<(String, Cell)>,
    },
}

fn key_condition(kind: DbKind, key: &[(String, Cell)]) -> String {
    key.iter()
        .map(|(col, v)| match v {
            None => format!("{} IS NULL", quote_ident(kind, col)),
            Some(v) => format!(
                "{} = {}",
                quote_ident(kind, col),
                quote_literal(kind, Some(v))
            ),
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

pub fn edit_sql(kind: DbKind, table: &TableRef, edit: &RowEdit) -> String {
    let t = table.qualified(kind);
    match edit {
        RowEdit::Update { key, changes } => {
            let set = changes
                .iter()
                .map(|(c, v)| {
                    format!(
                        "{} = {}",
                        quote_ident(kind, c),
                        quote_literal(kind, v.as_deref())
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            match kind {
                // A mutation; mutations_sync makes it finish before the
                // statement returns, so the grid reloads the new values.
                DbKind::ClickHouse => format!(
                    "ALTER TABLE {t} UPDATE {set} WHERE {} SETTINGS mutations_sync = 2;",
                    key_condition(kind, key)
                ),
                _ => format!("UPDATE {t} SET {set} WHERE {};", key_condition(kind, key)),
            }
        }
        RowEdit::Insert { values } if values.is_empty() => match kind {
            DbKind::MySql => format!("INSERT INTO {t} () VALUES ();"),
            DbKind::ClickHouse => format!("INSERT INTO {t} FORMAT JSONEachRow {{}}"),
            _ => format!("INSERT INTO {t} DEFAULT VALUES;"),
        },
        RowEdit::Insert { values } => {
            let cols = values
                .iter()
                .map(|(c, _)| quote_ident(kind, c))
                .collect::<Vec<_>>()
                .join(", ");
            let vals = values
                .iter()
                .map(|(_, v)| quote_literal(kind, v.as_deref()))
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {t} ({cols}) VALUES ({vals});")
        }
        RowEdit::Delete { key } => format!("DELETE FROM {t} WHERE {};", key_condition(kind, key)),
    }
}

/// Splits a script into statements on `;`, ignoring semicolons inside
/// quotes, comments and PostgreSQL dollar-quoted bodies. `#` starts a
/// comment only in MySQL; PostgreSQL uses it as an operator.
pub fn split_statements(kind: DbKind, script: &str) -> Vec<String> {
    let chars: Vec<char> = script.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    // BEGIN ... END nesting inside a trigger or routine body, whose
    // statements end in `;` without ending the outer statement.
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[start..i]
                    .iter()
                    .collect::<String>()
                    .to_ascii_uppercase();
                let block = || has_body(&cur);
                // SQL Server's batch separator: GO alone on its line.
                if kind == DbKind::MsSql && word == "GO" && alone_on_line(&chars, start, i) {
                    push_statement(&mut out, &cur);
                    cur.clear();
                    depth = 0;
                    continue;
                }
                match word.as_str() {
                    "BEGIN" if block() => depth += 1,
                    "CASE" if depth > 0 => depth += 1,
                    "END" if depth > 0 => {
                        // MySQL's END IF / END LOOP / ... close no BEGIN.
                        let mut j = i;
                        while j < chars.len() && chars[j].is_whitespace() {
                            j += 1;
                        }
                        let mut k = j;
                        while k < chars.len() && (chars[k].is_alphanumeric() || chars[k] == '_') {
                            k += 1;
                        }
                        let after: String =
                            chars[j..k].iter().collect::<String>().to_ascii_uppercase();
                        if !matches!(after.as_str(), "IF" | "LOOP" | "WHILE" | "REPEAT") {
                            depth -= 1;
                        }
                    }
                    _ => {}
                }
                cur.extend(&chars[start..i]);
            }
            '[' if kind == DbKind::MsSql => {
                // [quoted identifier], with ]] for a literal bracket.
                cur.push(c);
                i += 1;
                while i < chars.len() {
                    cur.push(chars[i]);
                    if chars[i] == ']' {
                        if chars.get(i + 1) == Some(&']') {
                            cur.push(']');
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            '\'' | '"' | '`' => {
                cur.push(c);
                i += 1;
                while i < chars.len() {
                    cur.push(chars[i]);
                    if chars[i] == c {
                        // A doubled quote is an escaped quote: stay inside.
                        if chars.get(i + 1) == Some(&c) {
                            cur.push(c);
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    if chars[i] == '\\' && c == '\'' {
                        if let Some(&n) = chars.get(i + 1) {
                            cur.push(n);
                            i += 1;
                        }
                    }
                    i += 1;
                }
                i += 1;
            }
            '-' if next == Some('-') => {
                while i < chars.len() && chars[i] != '\n' {
                    cur.push(chars[i]);
                    i += 1;
                }
            }
            '#' if kind == DbKind::MySql => {
                while i < chars.len() && chars[i] != '\n' {
                    cur.push(chars[i]);
                    i += 1;
                }
            }
            '/' if next == Some('*') => {
                cur.push_str("/*");
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    cur.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    cur.push_str("*/");
                    i += 2;
                }
            }
            '$' => {
                // Dollar quote: $$ or $tag$ ... $tag$
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                if j < chars.len()
                    && chars[j] == '$'
                    && !chars[i + 1..j].first().is_some_and(char::is_ascii_digit)
                {
                    let tag: String = chars[i..=j].iter().collect();
                    cur.push_str(&tag);
                    i = j + 1;
                    let tag_chars: Vec<char> = tag.chars().collect();
                    while i < chars.len() && !chars[i..].starts_with(&tag_chars) {
                        cur.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() {
                        cur.push_str(&tag);
                        i += tag_chars.len();
                    }
                } else {
                    cur.push(c);
                    i += 1;
                }
            }
            ';' if depth > 0 => {
                cur.push(c);
                i += 1;
            }
            ';' => {
                push_statement(&mut out, &cur);
                cur.clear();
                i += 1;
            }
            _ => {
                cur.push(c);
                i += 1;
            }
        }
    }
    push_statement(&mut out, &cur);
    out
}

/// Whether only blanks surround `chars[start..end]` on its line.
fn alone_on_line(chars: &[char], start: usize, end: usize) -> bool {
    let before = chars[..start]
        .iter()
        .rev()
        .take_while(|c| **c != '\n')
        .all(|c| c.is_whitespace());
    let after = chars[end..]
        .iter()
        .take_while(|c| **c != '\n')
        .all(|c| c.is_whitespace());
    before && after
}

/// Whether the statement so far creates a trigger or routine, whose body
/// may be a BEGIN ... END block. (PostgreSQL bodies are dollar-quoted, and
/// its BEGIN starts a transaction.)
fn has_body(stmt_so_far: &str) -> bool {
    let head = strip_comments(stmt_so_far).to_ascii_uppercase();
    let mut words = head.split_whitespace();
    if words.next() != Some("CREATE") {
        return false;
    }
    for w in words.take(8) {
        match w {
            "TRIGGER" | "PROCEDURE" | "FUNCTION" | "EVENT" => return true,
            "TABLE" | "VIEW" | "INDEX" | "SCHEMA" | "DATABASE" | "SEQUENCE" | "TYPE" => {
                return false
            }
            _ => {}
        }
    }
    false
}

fn push_statement(out: &mut Vec<String>, stmt: &str) {
    let trimmed = stmt.trim();
    if !strip_comments(trimmed).trim().is_empty() {
        out.push(trimmed.to_string());
    }
}

/// Removes leading comments and returns the rest.
pub fn strip_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--").or_else(|| s.strip_prefix('#')) {
            s = rest.split_once('\n').map(|(_, r)| r).unwrap_or("");
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map(|(_, r)| r).unwrap_or("");
        } else {
            return s;
        }
    }
}

/// The first keyword of a statement, upper-cased.
pub fn first_keyword(stmt: &str) -> String {
    strip_comments(stmt)
        .trim_start_matches('(')
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .to_ascii_uppercase()
}

/// Whether a statement may change data or schema. Unknown statements count
/// as writes, so safe mode errs on the side of asking.
pub fn is_write(stmt: &str) -> bool {
    let kw = first_keyword(stmt);
    match kw.as_str() {
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" | "TABLE" | "PRAGMA" => {
            // `SELECT ... INTO new_table` creates a table in PostgreSQL.
            kw == "SELECT" && contains_word(stmt, "INTO")
        }
        "WITH" => ["INSERT", "UPDATE", "DELETE", "MERGE"]
            .iter()
            .any(|w| contains_word(stmt, w)),
        _ => true,
    }
}

fn contains_word(stmt: &str, word: &str) -> bool {
    stmt.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|w| w.eq_ignore_ascii_case(word))
}

/// Writes rows as CSV (RFC 4180). `NULL` becomes an empty field.
pub fn to_csv(columns: &[String], rows: &[Vec<Cell>]) -> String {
    fn field(s: &str) -> String {
        if s.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_string()
        }
    }
    let mut out = columns
        .iter()
        .map(|c| field(c))
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    for row in rows {
        let line = row
            .iter()
            .map(|c| c.as_deref().map(field).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote_ident(DbKind::Postgres, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(DbKind::MySql, "a`b"), "`a``b`");
        assert_eq!(quote_literal(DbKind::Sqlite, Some("it's")), "'it''s'");
        assert_eq!(quote_literal(DbKind::MySql, Some(r"a\b'")), r"'a\\b'''");
        assert_eq!(quote_literal(DbKind::Postgres, None), "NULL");
        let t = TableRef::new(Some("public"), "users");
        assert_eq!(t.qualified(DbKind::Postgres), "\"public\".\"users\"");
    }

    #[test]
    fn select_with_everything() {
        let t = TableRef::new(None, "users");
        let filters = vec![
            Filter {
                enabled: true,
                column: "name".into(),
                op: FilterOp::Contains,
                value: "an".into(),
            },
            Filter {
                enabled: false,
                column: "id".into(),
                op: FilterOp::Eq,
                value: "1".into(),
            },
            Filter {
                enabled: true,
                column: "age".into(),
                op: FilterOp::In,
                value: "1, 2".into(),
            },
            Filter {
                enabled: true,
                column: "x".into(),
                op: FilterOp::IsNull,
                value: String::new(),
            },
        ];
        let w = where_clause(DbKind::Postgres, &filters, "id > 3");
        let b = Browse {
            where_clause: w,
            order_by: Some(("id".into(), false)),
            limit: 100,
            offset: 200,
        };
        assert_eq!(
            select_sql(DbKind::Postgres, &t, &b),
            "SELECT * FROM \"users\" WHERE CAST(\"name\" AS TEXT) ILIKE '%an%' AND \"age\" IN ('1', '2') \
             AND \"x\" IS NULL AND (id > 3) ORDER BY \"id\" DESC LIMIT 100 OFFSET 200"
        );
        assert_eq!(where_clause(DbKind::Sqlite, &[], "  "), None);
    }

    #[test]
    fn contains_escapes_wildcards() {
        let f = Filter {
            enabled: true,
            column: "c".into(),
            op: FilterOp::Contains,
            value: "50%_off".into(),
        };
        assert_eq!(f.to_sql(DbKind::MySql), r"`c` LIKE '%50\\%\\_off%'");
    }

    #[test]
    fn row_edits() {
        let t = TableRef::new(None, "t");
        let up = RowEdit::Update {
            key: vec![("id".into(), Some("7".into())), ("k".into(), None)],
            changes: vec![
                ("name".into(), Some("O'Neil".into())),
                ("note".into(), None),
            ],
        };
        assert_eq!(
            edit_sql(DbKind::Sqlite, &t, &up),
            "UPDATE \"t\" SET \"name\" = 'O''Neil', \"note\" = NULL WHERE \"id\" = '7' AND \"k\" IS NULL;"
        );
        let ins = RowEdit::Insert {
            values: vec![("a".into(), Some("1".into()))],
        };
        assert_eq!(
            edit_sql(DbKind::MySql, &t, &ins),
            "INSERT INTO `t` (`a`) VALUES ('1');"
        );
        assert_eq!(
            edit_sql(DbKind::MySql, &t, &RowEdit::Insert { values: vec![] }),
            "INSERT INTO `t` () VALUES ();"
        );
        assert_eq!(
            edit_sql(DbKind::Postgres, &t, &RowEdit::Insert { values: vec![] }),
            "INSERT INTO \"t\" DEFAULT VALUES;"
        );
        let del = RowEdit::Delete {
            key: vec![("id".into(), Some("1".into()))],
        };
        assert_eq!(
            edit_sql(DbKind::Postgres, &t, &del),
            "DELETE FROM \"t\" WHERE \"id\" = '1';"
        );
    }

    #[test]
    fn splitting() {
        let script = "select 'a;b'; -- c;d\nselect \"x;\" from t;\n/* ; */ select 1;\n\
                      create function f() returns int as $$ begin return 1; end $$ language plpgsql;\n\
                      select 'it''s; fine'; select $1;  ;  -- trailing";
        let s = split_statements(DbKind::Postgres, script);
        assert_eq!(s.len(), 6, "{s:#?}");
        assert_eq!(s[0], "select 'a;b'");
        assert_eq!(s[1], "-- c;d\nselect \"x;\" from t");
        assert_eq!(s[2], "/* ; */ select 1");
        assert!(s[3].ends_with("end $$ language plpgsql"));
        assert_eq!(s[4], "select 'it''s; fine'");
        assert_eq!(s[5], "select $1");

        let my = split_statements(DbKind::MySql, "select 1 # x; y\n; select 2");
        assert_eq!(my, vec!["select 1 # x; y", "select 2"]);
        let pg = split_statements(DbKind::Postgres, "select 5 # 3; select 2");
        assert_eq!(pg, vec!["select 5 # 3", "select 2"]);
    }

    #[test]
    fn write_detection() {
        assert!(!is_write("  -- hi\n select * from t"));
        assert!(!is_write("(SELECT 1)"));
        assert!(!is_write("show tables"));
        assert!(!is_write("with x as (select 1) select * from x"));
        assert!(is_write("with x as (select 1) delete from t"));
        assert!(is_write("select * into backup from t"));
        assert!(is_write("UPDATE t SET a = 1"));
        assert!(is_write("drop table t"));
        assert!(is_write("vacuum"));
    }

    #[test]
    fn csv() {
        let cols = vec!["a".to_string(), "b,c".to_string()];
        let rows = vec![vec![Some("x\"y".into()), None]];
        assert_eq!(to_csv(&cols, &rows), "a,\"b,c\"\n\"x\"\"y\",\n");
    }

    #[test]
    fn splits_around_trigger_bodies() {
        let script = "CREATE TABLE t (event text, \"begin\" int);\n\
            CREATE TRIGGER tg AFTER UPDATE ON t BEGIN UPDATE t SET event = CASE WHEN 1 THEN 'a;' ELSE 'b' END; DELETE FROM t; END;\n\
            INSERT INTO t VALUES ('x', 1);";
        let s = split_statements(DbKind::Sqlite, script);
        assert_eq!(s.len(), 3, "{s:#?}");
        assert!(s[1].ends_with("DELETE FROM t; END"), "{}", s[1]);
        let mysql = "CREATE DEFINER=`root`@`%` PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; SELECT 2; END;\nSELECT 3";
        let m = split_statements(DbKind::MySql, mysql);
        assert_eq!(m.len(), 2, "{m:#?}");
        // A PostgreSQL BEGIN is a transaction, not a block.
        let pg = split_statements(DbKind::Postgres, "BEGIN; SELECT 1; COMMIT;");
        assert_eq!(pg.len(), 3);
    }
}
