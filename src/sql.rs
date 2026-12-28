//! SQL text generation: quoting, browsing, filters, row edits and splitting.
//!
//! Values are written into statements as quoted string literals. All three
//! supported databases coerce a quoted literal to the column's type, so the
//! text shown in the grid can be written back as it is, and the statements
//! shown in the review window are exactly the ones that run.

use crate::config::DbKind;
use crate::db::ColumnInfo;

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
        // Only PostgreSQL, MySQL and ClickHouse take a backslash as the
        // escape character without being told.
        let escape = match kind {
            DbKind::MsSql | DbKind::Sqlite | DbKind::DuckDb => " ESCAPE '\\'",
            DbKind::Snowflake => " ESCAPE '\\\\'",
            _ => "",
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

/// Escapes `%` and `_` for a `contains` search, with a backslash.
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

/// Whether a column of this type holds bytes rather than text. The grid
/// shows such a value as `0x...` when it is not readable text.
pub fn is_binary_type(data_type: &str) -> bool {
    let t = data_type.to_ascii_lowercase();
    ["blob", "binary", "bytea", "image", "rowversion"]
        .iter()
        .any(|b| t.contains(b))
}

/// The bytes a binary value is shown for: `0x...` in hex, or its own text.
fn shown_bytes(v: &str) -> Vec<u8> {
    let hex = v
        .strip_prefix("0x")
        .filter(|h| h.len() % 2 == 0 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    match hex {
        Some(h) => (0..h.len())
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok())
            .collect(),
        None => v.as_bytes().to_vec(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// The literal of a value in a binary column, from the text it is shown as.
/// PostgreSQL and DuckDB read their own text form of bytes back.
pub fn binary_literal(kind: DbKind, value: Option<&str>) -> String {
    match (kind, value) {
        (DbKind::MySql | DbKind::Sqlite, Some(v)) => format!("X'{}'", hex(&shown_bytes(v))),
        (DbKind::MsSql, Some(v)) => format!("0x{}", hex(&shown_bytes(v))),
        _ => quote_literal(kind, value),
    }
}

/// The type of a column, lower-cased; empty when it is not known.
fn type_of(columns: &[ColumnInfo], name: &str) -> Option<String> {
    columns
        .iter()
        .find(|c| c.name == name)
        .map(|c| c.data_type.to_ascii_lowercase())
}

/// `column = value`, for a value as the grid shows it. A plain comparison
/// with quoted text finds nothing for some types, or is refused.
fn equals(kind: DbKind, col: &str, v: &str, ty: Option<&str>) -> String {
    let c = quote_ident(kind, col);
    let text = quote_literal(kind, Some(v));
    let Some(ty) = ty else {
        return format!("{c} = {text}");
    };
    let base = ty.split(['(', '[', ' ']).next().unwrap_or("");
    match kind {
        DbKind::Sqlite => {
            // SQLite converts the text to a number only for columns whose
            // type says so. Without one, a value may be stored in any form.
            let converts = ["int", "char", "clob", "text"]
                .iter()
                .any(|t| ty.contains(t));
            if converts || !(ty.is_empty() || ty.contains("blob")) {
                return format!("{c} = {text}");
            }
            let mut forms = vec![format!("{c} = {}", binary_literal(kind, Some(v)))];
            if !v.contains('\0') {
                forms.push(format!("{c} = {text}"));
            }
            let number = v
                .bytes()
                .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
            if number && v.parse::<f64>().is_ok() {
                forms.push(format!("{c} = {v}"));
            }
            format!("({})", forms.join(" OR "))
        }
        DbKind::MySql if is_binary_type(ty) => {
            format!("{c} = {}", binary_literal(kind, Some(v)))
        }
        // A FLOAT is not equal to the decimal it is shown as, and JSON is
        // not equal to its text.
        DbKind::MySql if matches!(base, "float" | "json") => {
            format!("CAST({c} AS CHAR) = {text}")
        }
        // Types without an `=`, or with one that means something else.
        DbKind::Postgres
            if matches!(
                base,
                "json" | "xml" | "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle"
            ) =>
        {
            format!("CAST({c} AS text) = {text}")
        }
        DbKind::MsSql if base == "image" => format!(
            "CAST({c} AS varbinary(max)) = {}",
            binary_literal(kind, Some(v))
        ),
        DbKind::MsSql if is_binary_type(ty) || base == "timestamp" => {
            format!("{c} = {}", binary_literal(kind, Some(v)))
        }
        DbKind::MsSql if matches!(base, "text" | "ntext" | "xml") => {
            format!("CAST({c} AS nvarchar(max)) = {text}")
        }
        _ => format!("{c} = {text}"),
    }
}

fn key_condition(kind: DbKind, key: &[(String, Cell)], columns: &[ColumnInfo]) -> String {
    key.iter()
        .map(|(col, v)| match v {
            None => format!("{} IS NULL", quote_ident(kind, col)),
            Some(v) => equals(kind, col, v, type_of(columns, col).as_deref()),
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// The statement that makes `edit`, with every value written as quoted text.
pub fn edit_sql(kind: DbKind, table: &TableRef, edit: &RowEdit) -> String {
    typed_edit_sql(kind, table, edit, &[])
}

/// Like [`edit_sql`], given the table's columns: values of types that need
/// more than quoted text (bytes, JSON, ...) are written and compared as such.
pub fn typed_edit_sql(
    kind: DbKind,
    table: &TableRef,
    edit: &RowEdit,
    columns: &[ColumnInfo],
) -> String {
    let t = table.qualified(kind);
    let key_condition = |kind, key: &[(String, Cell)]| key_condition(kind, key, columns);
    let literal = |c: &str, v: &Cell| {
        if type_of(columns, c).is_some_and(|t| is_binary_type(&t)) {
            binary_literal(kind, v.as_deref())
        } else {
            quote_literal(kind, v.as_deref())
        }
    };
    match edit {
        RowEdit::Update { key, changes } => {
            let set = changes
                .iter()
                .map(|(c, v)| format!("{} = {}", quote_ident(kind, c), literal(c, v)))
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
                .map(|(c, v)| literal(c, v))
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {t} ({cols}) VALUES ({vals});")
        }
        RowEdit::Delete { key } => format!("DELETE FROM {t} WHERE {};", key_condition(kind, key)),
    }
}

/// Splits a script into statements on `;`, ignoring semicolons inside
/// quotes, comments and PostgreSQL dollar-quoted bodies. `#` starts a
/// comment only in MySQL; PostgreSQL uses it as an operator. MySQL scripts
/// may choose another end mark with the client's `DELIMITER` command.
pub fn split_statements(kind: DbKind, script: &str) -> Vec<String> {
    split_pieces(kind, script)
        .into_iter()
        .filter(|p| p.is_statement())
        .map(|p| p.text.trim().to_string())
        .collect()
}

/// The text between two end marks of a script.
pub(crate) struct Piece {
    pub text: String,
    /// Where it starts and ends in the script, as char indices.
    pub start: usize,
    pub end: usize,
}

impl Piece {
    /// Whether it holds more than blanks and comments.
    pub fn is_statement(&self) -> bool {
        !strip_comments(&self.text).trim().is_empty()
    }
}

/// [`split_statements`], with the places in the script.
pub(crate) fn split_pieces(kind: DbKind, script: &str) -> Vec<Piece> {
    let chars: Vec<char> = script.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    // BEGIN ... END nesting inside a trigger or routine body, whose
    // statements end in `;` without ending the outer statement.
    let mut depth = 0usize;
    // The end mark set with DELIMITER, if not `;`.
    let mut mark: Option<Vec<char>> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if let Some(m) = &mark {
            if chars[i..].starts_with(m) {
                push_piece(&mut out, &mut cur, i);
                i += m.len();
                continue;
            }
        }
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
                if kind == DbKind::MySql
                    && word == "DELIMITER"
                    && strip_comments(&cur).trim().is_empty()
                    && chars.get(i).is_some_and(|c| *c == ' ' || *c == '\t')
                {
                    let end = (i..chars.len())
                        .find(|&j| chars[j] == '\n')
                        .unwrap_or(chars.len());
                    let line: String = chars[i..end].iter().collect();
                    let new = line.split_whitespace().next().unwrap_or(";");
                    mark = (new != ";").then(|| new.chars().collect());
                    cur.clear();
                    depth = 0;
                    i = end;
                    continue;
                }
                let block = || mark.is_none() && has_body(&cur);
                // SQL Server's batch separator: GO alone on its line.
                if kind == DbKind::MsSql && word == "GO" && alone_on_line(&chars, start, i) {
                    push_piece(&mut out, &mut cur, start);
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
                        if after == "CASE" {
                            // END CASE: this CASE opens nothing.
                            i = k;
                        }
                    }
                    _ => {}
                }
                cur.extend(&chars[start..i]);
            }
            '[' if matches!(kind, DbKind::MsSql | DbKind::Sqlite) => {
                // [quoted identifier]; ]] is a literal bracket in SQL Server.
                cur.push(c);
                i += 1;
                while i < chars.len() {
                    cur.push(chars[i]);
                    if chars[i] == ']' {
                        if kind == DbKind::MsSql && chars.get(i + 1) == Some(&']') {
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
                let escapes = quote_escapes(kind, &chars, i);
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
                    if chars[i] == '\\' && escapes {
                        if let Some(&n) = chars.get(i + 1) {
                            cur.push(n);
                            i += 1;
                        }
                    }
                    i += 1;
                }
                i += 1;
            }
            '-' | '#' if line_comment(kind, &chars, i) => {
                while i < chars.len() && chars[i] != '\n' {
                    cur.push(chars[i]);
                    i += 1;
                }
            }
            '/' if next == Some('*') => {
                let end = comment_end(kind, &chars, i);
                cur.extend(&chars[i..end]);
                i = end;
            }
            '$' if dollar_quotes(kind) => {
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
            ';' if depth > 0 || mark.is_some() => {
                cur.push(c);
                i += 1;
            }
            ';' => {
                push_piece(&mut out, &mut cur, i);
                i += 1;
            }
            _ => {
                cur.push(c);
                i += 1;
            }
        }
    }
    push_piece(&mut out, &mut cur, chars.len());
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

/// Ends the piece `cur`, of which `end` is the end.
fn push_piece(out: &mut Vec<Piece>, cur: &mut String, end: usize) {
    let text = std::mem::take(cur);
    let start = end - text.chars().count();
    out.push(Piece { text, start, end });
}

/// Whether a comment up to the end of the line starts at `at`. MySQL needs a
/// blank after `--`, so that `5--1` is arithmetic, and also knows `#`.
pub(crate) fn line_comment(kind: DbKind, c: &[char], at: usize) -> bool {
    match c[at] {
        '-' => {
            c.get(at + 1) == Some(&'-')
                && (kind != DbKind::MySql || c.get(at + 2).is_none_or(|n| n.is_whitespace()))
        }
        '#' => kind == DbKind::MySql,
        _ => false,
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

/// The unquoted words of a statement, upper-cased, with comments, string
/// literals and quoted names left out.
struct Words {
    words: Vec<String>,
    /// More text follows a `;`: the server may see several statements.
    several: bool,
}

/// Whether a backslash escapes the next character in a plain `'...'`.
fn backslash_escapes(kind: DbKind) -> bool {
    matches!(kind, DbKind::MySql | DbKind::ClickHouse | DbKind::Snowflake)
}

/// Whether a backslash escapes the next character in the string or quoted
/// name that opens at `at`.
pub(crate) fn quote_escapes(kind: DbKind, c: &[char], at: usize) -> bool {
    match c[at] {
        '\'' => backslash_escapes(kind) || is_escape_string(kind, c, at),
        '"' => backslash_escapes(kind) && kind != DbKind::Snowflake,
        _ => false,
    }
}

/// Whether `$$ ... $$` is a string.
pub(crate) fn dollar_quotes(kind: DbKind) -> bool {
    matches!(kind, DbKind::Postgres | DbKind::DuckDb | DbKind::Snowflake)
}

/// The index just past the comment whose `/*` is at `at`. PostgreSQL and
/// SQL Server allow a comment inside a comment; elsewhere the first `*/`
/// ends it, and reading on would hide a statement that does run.
pub(crate) fn comment_end(kind: DbKind, c: &[char], at: usize) -> usize {
    let nests = matches!(kind, DbKind::Postgres | DbKind::MsSql);
    let mut open = 1;
    let mut i = at + 2;
    while i < c.len() {
        let next = c.get(i + 1);
        if c[i] == '*' && next == Some(&'/') {
            open -= 1;
            i += 2;
            if open == 0 {
                return i;
            }
        } else if nests && c[i] == '/' && next == Some(&'*') {
            open += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    c.len()
}

fn words(kind: DbKind, stmt: &str) -> Words {
    let c: Vec<char> = stmt.chars().collect();
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '@';
    let mut out = Words {
        words: Vec::new(),
        several: false,
    };
    let mut ended = false;
    // Set after `name.`: what follows is a column or table, not a keyword.
    let mut qualified = false;
    let mut after_name = false;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        let name_before = std::mem::replace(&mut after_name, false);
        if ch.is_whitespace() {
            after_name = name_before;
            i += 1;
            continue;
        }
        // Comments. MySQL runs `/*! ... */`.
        if line_comment(kind, &c, i) {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && next == Some('*') {
            i += 2;
            let runs =
                c.get(i) == Some(&'!') || (c.get(i) == Some(&'M') && c.get(i + 1) == Some(&'!'));
            if kind == DbKind::MySql && runs {
                // Skip the `!` and version number; read the rest as SQL.
                while i < c.len() && (c[i] == 'M' || c[i] == '!' || c[i].is_ascii_digit()) {
                    i += 1;
                }
                continue;
            }
            i = comment_end(kind, &c, i - 2);
            continue;
        }
        if ch == ';' {
            ended = true;
            i += 1;
            continue;
        }
        out.several |= ended;
        // PostgreSQL's $$ ... $$ and $tag$ ... $tag$ strings.
        if ch == '$' && dollar_quotes(kind) {
            if let Some(end) = dollar_quote_end(&c, i) {
                i = end;
                continue;
            }
        }
        let close = match ch {
            '\'' | '"' => Some(ch),
            '`' if matches!(kind, DbKind::MySql | DbKind::ClickHouse | DbKind::Sqlite) => Some(ch),
            '[' if matches!(kind, DbKind::MsSql | DbKind::Sqlite) => Some(']'),
            _ => None,
        };
        if let Some(close) = close {
            let escapes = quote_escapes(kind, &c, i);
            i += 1;
            while i < c.len() {
                if c[i] == '\\' && escapes {
                    i += 2;
                } else if c[i] != close {
                    i += 1;
                } else if c.get(i + 1) == Some(&close) {
                    i += 2;
                } else {
                    break;
                }
            }
            i += 1;
            after_name = ch != '\'';
            qualified = false;
            continue;
        }
        if is_word(ch) {
            let start = i;
            while i < c.len() && is_word(c[i]) {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            // `1.` is a number, so a word after it is still a keyword.
            after_name = !word.starts_with(|d: char| d.is_ascii_digit());
            let word = word.to_uppercase();
            // A column may be called `t.update`, but `pg_catalog.setval`
            // is still the function.
            let name = std::mem::replace(&mut qualified, false);
            if !name || WRITE_FUNCTIONS.contains(&word.as_str()) {
                out.words.push(word);
            }
            continue;
        }
        qualified = ch == '.' && name_before;
        i += 1;
    }
    out
}

/// Whether the quote at `at` starts an `E'...'` string.
fn is_escape_string(kind: DbKind, c: &[char], at: usize) -> bool {
    matches!(kind, DbKind::Postgres | DbKind::DuckDb)
        && at > 0
        && matches!(c[at - 1], 'e' | 'E')
        && (at < 2 || !(c[at - 2].is_alphanumeric() || c[at - 2] == '_'))
}

/// The index just past the dollar-quoted string starting at `at`, if one
/// does.
pub(crate) fn dollar_quote_end(c: &[char], at: usize) -> Option<usize> {
    let mut j = at + 1;
    while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
        j += 1;
    }
    if c.get(j) != Some(&'$') || c[at + 1].is_ascii_digit() {
        return None;
    }
    let tag = &c[at..=j];
    let mut k = j + 1;
    while k < c.len() && !c[k..].starts_with(tag) {
        k += 1;
    }
    Some((k + tag.len()).min(c.len()))
}

/// Keywords that change data wherever they stand in a query.
const WRITE_WORDS: [&str; 5] = ["INSERT", "UPDATE", "DELETE", "MERGE", "INTO"];

/// Functions that change something although they are called from a SELECT.
const WRITE_FUNCTIONS: [&str; 18] = [
    "SETVAL",
    "NEXTVAL",
    "SET_CONFIG",
    "PG_TERMINATE_BACKEND",
    "PG_CANCEL_BACKEND",
    "PG_RELOAD_CONF",
    "PG_ROTATE_LOGFILE",
    "PG_SWITCH_WAL",
    "PG_PROMOTE",
    "LO_CREATE",
    "LO_CREAT",
    "LO_IMPORT",
    "LO_EXPORT",
    "LO_UNLINK",
    "LO_PUT",
    "LO_FROM_BYTEA",
    "DBLINK",
    "DBLINK_EXEC",
];

/// SQL Server runs the next statement without a `;` in between, so any of
/// these may start one. The OPEN... functions run SQL given as text.
const MSSQL_WRITE_WORDS: [&str; 35] = [
    "EXEC",
    "EXECUTE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "DENY",
    "BACKUP",
    "RESTORE",
    "BULK",
    "DBCC",
    "KILL",
    "SHUTDOWN",
    "RECONFIGURE",
    "WRITETEXT",
    "UPDATETEXT",
    "ENABLE",
    "DISABLE",
    "USE",
    "SET",
    "DECLARE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVE",
    "CHECKPOINT",
    "SEND",
    "RECEIVE",
    "REVERT",
    "ADD",
    "OPENQUERY",
    "OPENROWSET",
    "OPENDATASOURCE",
];

/// PRAGMAs that only read when given an argument in parentheses.
const READ_PRAGMAS: [&str; 12] = [
    "TABLE_INFO",
    "TABLE_XINFO",
    "TABLE_LIST",
    "INDEX_LIST",
    "INDEX_INFO",
    "INDEX_XINFO",
    "FOREIGN_KEY_LIST",
    "FOREIGN_KEY_CHECK",
    "INTEGRITY_CHECK",
    "QUICK_CHECK",
    "STORAGE_INFO",
    "SHOW",
];

/// PRAGMAs that change the file even without an argument.
const WRITE_PRAGMAS: [&str; 6] = [
    "WAL_CHECKPOINT",
    "OPTIMIZE",
    "INCREMENTAL_VACUUM",
    "CHECKPOINT",
    "FORCE_CHECKPOINT",
    "IMPORT_DATABASE",
];

/// Whether a statement may change data or schema. Unknown statements count
/// as writes, so safe mode errs on the side of asking. A user-defined
/// function that writes cannot be recognised here: read-only connections
/// are also opened read-only on the server where it has such a mode.
pub fn is_write(kind: DbKind, stmt: &str) -> bool {
    let w = words(kind, stmt);
    if w.several {
        return true;
    }
    let has = |list: &[&str]| w.words.iter().any(|x| list.contains(&x.as_str()));
    let in_query = || {
        has(&WRITE_WORDS)
            || has(&WRITE_FUNCTIONS)
            || (kind == DbKind::MsSql && has(&MSSQL_WRITE_WORDS))
    };
    match w.words.first().map_or("", String::as_str) {
        "SELECT" | "WITH" | "VALUES" | "TABLE" | "FROM" | "SUMMARIZE" => in_query(),
        "EXPLAIN" | "DESCRIBE" | "DESC" if kind != DbKind::MsSql => {
            // EXPLAIN only plans; EXPLAIN ANALYZE runs the statement.
            has(&["ANALYZE", "ANALYSE"])
                && (in_query()
                    || has(&["CREATE", "EXECUTE", "CALL", "REFRESH", "DECLARE", "REPLACE"]))
        }
        "SHOW" if kind != DbKind::MsSql => false,
        "PRAGMA" => {
            // `PRAGMA name` or `PRAGMA schema.name`.
            let text = strip_comments(stmt);
            let text = text.get("PRAGMA".len()..).unwrap_or("");
            let end = text.find(['(', '=']).unwrap_or(text.len());
            let name = text[..end].rsplit('.').next().unwrap_or("");
            let name = name
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(['"', '`', '[', ']', '\''])
                .to_ascii_uppercase();
            text.contains('=')
                || WRITE_PRAGMAS.contains(&name.as_str())
                || (text.contains('(') && !READ_PRAGMAS.contains(&name.as_str()))
        }
        _ => true,
    }
}

/// Whether a statement opens (`true`) or ends (`false`) a transaction.
pub fn transaction_effect(kind: DbKind, stmt: &str) -> Option<bool> {
    let w = words(kind, stmt).words;
    let second = w.get(1).map_or("", String::as_str);
    match w.first()?.as_str() {
        "BEGIN" => Some(true),
        "START" if second == "TRANSACTION" => Some(true),
        "COMMIT" | "END" | "ABORT" => Some(false),
        // ROLLBACK TO a savepoint keeps the transaction open.
        "ROLLBACK" if !w.iter().any(|x| x == "TO") => Some(false),
        _ => None,
    }
}

/// `stmt` with a LIMIT added, so the server does not send millions of rows
/// that would not be shown. `None` when that could change what it means.
pub fn limit_query(kind: DbKind, stmt: &str, rows: usize) -> Option<String> {
    if matches!(kind, DbKind::MsSql | DbKind::Redis | DbKind::MongoDb) || is_write(kind, stmt) {
        return None;
    }
    let w = words(kind, stmt).words;
    let plain = matches!(w.first()?.as_str(), "SELECT" | "WITH")
        && !w.iter().any(|x| {
            matches!(
                x.as_str(),
                "LIMIT"
                    | "OFFSET"
                    | "FETCH"
                    | "TOP"
                    | "FOR"
                    | "LOCK"
                    | "FORMAT"
                    | "SETTINGS"
                    | "SAMPLE"
                    | "PROCEDURE"
            )
        });
    // The newline ends a trailing `--` comment.
    let body = stmt.trim_end().trim_end_matches(';');
    plain.then(|| format!("{body}\nLIMIT {rows}"))
}

/// The start of a long statement, for error messages.
pub fn excerpt(sql: &str) -> String {
    const MAX: usize = 600;
    match sql.char_indices().nth(MAX) {
        Some((at, _)) => format!("{}…", &sql[..at]),
        None => sql.to_string(),
    }
}

/// Writes one line of CSV (RFC 4180). `NULL` becomes an empty field.
pub fn write_csv_row<'a>(
    out: &mut impl std::io::Write,
    fields: impl Iterator<Item = Option<&'a str>>,
) -> std::io::Result<()> {
    let mut blank = false;
    for (i, field) in fields.enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        let s = field.unwrap_or_default();
        blank = i == 0 && s.is_empty();
        if s.contains([',', '"', '\n', '\r']) {
            write!(out, "\"{}\"", s.replace('"', "\"\""))?;
        } else {
            out.write_all(s.as_bytes())?;
        }
    }
    if blank {
        // One empty field: readers skip a line with nothing on it.
        out.write_all(b"\"\"")?;
    }
    out.write_all(b"\n")
}

/// Writes rows as CSV with a header line.
pub fn to_csv(columns: &[String], rows: &[Vec<Cell>]) -> String {
    let mut out = Vec::new();
    // Writing to memory does not fail.
    let _ = write_csv_row(&mut out, columns.iter().map(|c| Some(c.as_str())));
    for row in rows {
        let _ = write_csv_row(&mut out, row.iter().map(|c| c.as_deref()));
    }
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_case_closes_one_block() {
        let body = "CREATE PROCEDURE p(x INT) BEGIN CASE x WHEN 1 THEN SELECT 1; \
                    ELSE SELECT CASE WHEN x THEN 2 END; END CASE; SELECT 3; END";
        let s = split_statements(DbKind::MySql, &format!("{body};\nCALL p(1);\nSELECT 4"));
        assert_eq!(s, [body, "CALL p(1)", "SELECT 4"]);
    }

    #[test]
    fn mysql_dashes_need_a_blank() {
        let two = |k| split_statements(k, "SELECT 5--1; SELECT 2").len();
        assert_eq!(two(DbKind::MySql), 2);
        assert_eq!(two(DbKind::Postgres), 1);
        assert_eq!(split_statements(DbKind::MySql, "SELECT 5 -- 1; 2").len(), 1);
    }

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
        use DbKind::*;
        let reads = [
            (Postgres, "  -- hi\n select * from t"),
            (Postgres, "(SELECT 1)"),
            (MySql, "show create table t"),
            (Postgres, "with x as (select 1) select * from x"),
            (
                Postgres,
                "SELECT 'insert into', \"delete\" FROM t -- update",
            ),
            (Postgres, "SELECT $$ delete from t; $$"),
            (Postgres, "SELECT t.update, 1 /* drop; delete */ FROM t;"),
            (Postgres, "EXPLAIN DELETE FROM t"),
            (Postgres, "EXPLAIN ANALYZE SELECT * FROM t"),
            (MsSql, "SELECT [delete], 'exec' FROM dbo.[update]"),
            (Sqlite, "PRAGMA table_info('t')"),
            (Sqlite, "PRAGMA main.user_version"),
            (MySql, r"SELECT 'a\'; delete from t'"),
            (DuckDb, "FROM t"),
        ];
        for (k, q) in reads {
            assert!(!is_write(k, q), "{k:?}: {q}");
        }
        let writes = [
            (Postgres, "with x as (select 1) delete from t"),
            (
                Postgres,
                "with x as (delete from t returning *) select * from x",
            ),
            (Postgres, "select * into backup from t"),
            (MsSql, "WITH x AS (SELECT 1 a) SELECT * INTO t2 FROM x"),
            (Postgres, "UPDATE t SET a = 1"),
            (Postgres, "drop table t"),
            (Sqlite, "vacuum"),
            (Postgres, "EXPLAIN ANALYZE DELETE FROM t"),
            (Postgres, "explain (analyze, buffers) update t set a = 1"),
            (Postgres, "EXPLAIN ANALYZE CREATE TABLE x AS SELECT 1"),
            (MsSql, "SELECT 1\nDELETE FROM t"),
            (MsSql, "SELECT 1 EXEC sp_who"),
            (MsSql, "SELECT 1.DROP TABLE t"),
            (MsSql, "SELECT * FROM OPENQUERY(srv, 'DELETE FROM t')"),
            (Sqlite, "PRAGMA user_version = 5"),
            (Sqlite, "PRAGMA user_version(5)"),
            (Sqlite, "PRAGMA wal_checkpoint"),
            (Postgres, "SELECT setval('s', 1)"),
            (
                Postgres,
                "SELECT pg_catalog . setval('s', 1), 1; DROP TABLE t",
            ),
            (Postgres, "SELECT 1; DELETE FROM t"),
            // Standard strings end at the quote, whatever is before it.
            (Postgres, r"SELECT '\'; DELETE FROM t; --'"),
            (MySql, "SELECT 1 /*!50000 INTO OUTFILE '/tmp/x' */"),
            (MySql, "SELECT * FROM t INTO OUTFILE '/tmp/x'"),
        ];
        for (k, q) in writes {
            assert!(is_write(k, q), "{k:?}: {q}");
        }
    }

    #[test]
    fn schema_qualified_functions_are_writes() {
        assert!(is_write(
            DbKind::Postgres,
            "SELECT pg_catalog.setval('s', 1)"
        ));
    }

    #[test]
    fn transactions_and_limits() {
        let k = DbKind::Postgres;
        assert_eq!(transaction_effect(k, "begin"), Some(true));
        assert_eq!(transaction_effect(k, "START TRANSACTION"), Some(true));
        assert_eq!(transaction_effect(k, "commit"), Some(false));
        assert_eq!(transaction_effect(k, "ROLLBACK TO a"), None);
        assert_eq!(transaction_effect(k, "select 1"), None);
        assert_eq!(
            limit_query(k, "SELECT * FROM t -- all", 11).as_deref(),
            Some("SELECT * FROM t -- all\nLIMIT 11")
        );
        for q in [
            "SELECT * FROM t LIMIT 5",
            "SELECT * FROM t FOR UPDATE",
            "DELETE FROM t",
            "SELECT 1; SELECT 2",
            "SHOW server_version",
        ] {
            assert_eq!(limit_query(k, q, 11), None, "{q}");
        }
        assert_eq!(limit_query(DbKind::MsSql, "SELECT * FROM t", 11), None);
    }

    #[test]
    fn backslashes_end_standard_strings() {
        let q = r"select '\'; select 2";
        assert_eq!(split_statements(DbKind::Postgres, q).len(), 2);
        assert_eq!(split_statements(DbKind::Sqlite, q).len(), 2);
        assert_eq!(
            split_statements(DbKind::MySql, r"select '\'; select 2'").len(),
            1
        );
        assert_eq!(
            split_statements(DbKind::Postgres, r"select E'\'; x'").len(),
            1
        );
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

    fn column(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default: None,
            primary_key: false,
        }
    }

    #[test]
    fn contains_names_the_escape_character_where_there_is_no_default() {
        let f = Filter {
            enabled: true,
            column: "c".into(),
            op: FilterOp::Contains,
            value: "a_b".into(),
        };
        assert_eq!(f.to_sql(DbKind::Sqlite), r#""c" LIKE '%a\_b%' ESCAPE '\'"#);
        assert_eq!(
            f.to_sql(DbKind::DuckDb),
            r#"CAST("c" AS TEXT) ILIKE '%a\_b%' ESCAPE '\'"#
        );
        assert_eq!(
            f.to_sql(DbKind::Snowflake),
            r#"CAST("c" AS TEXT) ILIKE '%a\\_b%' ESCAPE '\\'"#
        );
    }

    #[test]
    fn binary_values_are_written_as_bytes() {
        let t = TableRef::new(None, "t");
        let cols = [column("id", "int"), column("b", "varbinary(9)")];
        let ins = RowEdit::Insert {
            values: vec![
                ("id".into(), Some("1".into())),
                ("b".into(), Some("0xFF00AB".into())),
            ],
        };
        assert_eq!(
            typed_edit_sql(DbKind::MySql, &t, &ins, &cols),
            "INSERT INTO `t` (`id`, `b`) VALUES ('1', X'FF00AB');"
        );
        assert_eq!(
            typed_edit_sql(DbKind::MsSql, &t, &ins, &cols),
            "INSERT INTO [t] ([id], [b]) VALUES (N'1', 0xFF00AB);"
        );
        assert_eq!(binary_literal(DbKind::Sqlite, Some("hi")), "X'6869'");
        assert_eq!(binary_literal(DbKind::Sqlite, None), "NULL");
        assert_eq!(binary_literal(DbKind::Postgres, Some(r"\xff")), r"'\xff'");
    }

    #[test]
    fn keys_compare_by_column_type() {
        let eq = |k, ty: &str, v: &str| {
            key_condition(k, &[("c".into(), Some(v.into()))], &[column("c", ty)])
        };
        assert_eq!(
            eq(DbKind::Postgres, "json", "{}"),
            r#"CAST("c" AS text) = '{}'"#
        );
        assert_eq!(eq(DbKind::Postgres, "jsonb", "{}"), r#""c" = '{}'"#);
        assert_eq!(
            eq(DbKind::MySql, "float", "0.1"),
            "CAST(`c` AS CHAR) = '0.1'"
        );
        assert_eq!(eq(DbKind::Sqlite, "INTEGER", "5"), r#""c" = '5'"#);
        assert_eq!(
            eq(DbKind::Sqlite, "", "5"),
            r#"("c" = X'35' OR "c" = '5' OR "c" = 5)"#
        );
        // Nothing but a number goes in without quotes.
        assert_eq!(
            eq(DbKind::Sqlite, "", "1 OR 1"),
            r#"("c" = X'31204F522031' OR "c" = '1 OR 1')"#
        );
    }

    #[test]
    fn splits_mysql_scripts_with_their_own_delimiter() {
        let my = |s| split_statements(DbKind::MySql, s);
        assert_eq!(
            my(r#"SELECT "a\";b"; SELECT 2"#),
            [r#"SELECT "a\";b""#, "SELECT 2"]
        );
        assert_eq!(
            my(
                "SELECT 0;\nDELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END //\n\
                CREATE PROCEDURE q() SELECT '//';//\ndelimiter ;\nSELECT 2; SELECT 3"
            ),
            [
                "SELECT 0",
                "CREATE PROCEDURE p() BEGIN SELECT 1; END",
                "CREATE PROCEDURE q() SELECT '//';",
                "SELECT 2",
                "SELECT 3"
            ]
        );
        assert_eq!(
            my("DELIMITER $$\nSELECT 1$$\nSELECT 2$$"),
            ["SELECT 1", "SELECT 2"]
        );
        // Not a command inside a statement.
        assert_eq!(my("SELECT delimiter FROM t; SELECT 2").len(), 2);
    }

    #[test]
    fn splits_nested_comments_and_bracketed_names() {
        let s = "SELECT 1 /* a /* b */ ; c */; SELECT 2";
        assert_eq!(split_statements(DbKind::Postgres, s).len(), 2);
        assert_eq!(split_statements(DbKind::MsSql, s).len(), 2);
        assert!(!is_write(
            DbKind::Postgres,
            "SELECT 1 /* /* */ ; DROP TABLE t */"
        ));
        // The first end mark closes it here, so what follows would run.
        assert!(is_write(DbKind::MySql, "SELECT 1 /* /* */ ; DROP TABLE t"));
        assert!(is_write(DbKind::Sqlite, "SELECT 1 /* /* */ ; DROP TABLE t"));
        assert_eq!(
            split_statements(DbKind::Sqlite, "SELECT [a;b] FROM t; SELECT 2"),
            ["SELECT [a;b] FROM t", "SELECT 2"]
        );
    }
}
