//! Autocomplete for the SQL editor: keywords, tables and columns.

use std::collections::HashMap;

/// SQL keywords and common functions, sorted (used for highlighting too).
pub const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "AVG",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COALESCE",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "COUNT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FIRST",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GO",
    "GRANT",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTERVAL",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LATERAL",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOWER",
    "MAX",
    "MIN",
    "NATURAL",
    "NEXT",
    "NOT",
    "NOW",
    "NULL",
    "NULLIF",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRIMARY",
    "RECURSIVE",
    "REFERENCES",
    "RENAME",
    "REPLACE",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROWS",
    "SCHEMA",
    "SELECT",
    "SET",
    "SHOW",
    "SUM",
    "TABLE",
    "THEN",
    "TO",
    "TOP",
    "TRANSACTION",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "UPPER",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    Column,
    Table,
    Schema,
    Keyword,
    /// A plugin snippet: `text` is its trigger.
    Snippet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub kind: ItemKind,
    /// For a column, the table it belongs to.
    pub detail: String,
}

/// What the editor knows about the database, for completions.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    /// (schema, table)
    pub tables: Vec<(Option<String>, String)>,
    /// Lower-case table name → its columns.
    pub columns: HashMap<String, Vec<String>>,
}

/// The word being typed at `cursor` (a char index): where it starts, the
/// part typed so far, and the name before a `.` if there is one.
pub fn word_at(text: &str, cursor: usize) -> (usize, String, Option<String>) {
    let chars: Vec<char> = text.chars().take(cursor).collect();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = chars.len();
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let prefix: String = chars[start..].iter().collect();
    let mut qualifier = None;
    if start > 0 && chars[start - 1] == '.' {
        let mut q = start - 1;
        while q > 0 && (is_word(chars[q - 1]) || chars[q - 1] == '"' || chars[q - 1] == '`') {
            q -= 1;
        }
        let name: String = chars[q..start - 1]
            .iter()
            .filter(|c| **c != '"' && **c != '`')
            .collect();
        if !name.is_empty() {
            qualifier = Some(name);
        }
    }
    (start, prefix, qualifier)
}

/// Tables named after FROM, JOIN, UPDATE or INTO, with any alias:
/// alias (lower case) → table (lower case).
fn referenced_tables(text: &str) -> HashMap<String, String> {
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')' || c == ';')
        .filter(|w| !w.is_empty())
        .map(|w| w.replace(['"', '`'], "").to_lowercase())
        .collect();
    let mut out = HashMap::new();
    for (i, w) in words.iter().enumerate() {
        if !matches!(w.as_str(), "from" | "join" | "update" | "into") {
            continue;
        }
        let Some(table) = words.get(i + 1) else {
            continue;
        };
        let table = table.rsplit('.').next().unwrap_or(table).to_string();
        out.insert(table.clone(), table.clone());
        let mut j = i + 2;
        if words.get(j).is_some_and(|w| w == "as") {
            j += 1;
        }
        if let Some(alias) = words.get(j) {
            if !KEYWORDS.contains(&alias.to_uppercase().as_str()) {
                out.insert(alias.clone(), table);
            }
        }
    }
    out
}

/// Suggestions at `cursor`. With `forced` (Ctrl+Space) an empty word lists
/// everything; otherwise nothing is offered until a letter is typed.
pub fn suggest(catalog: &Catalog, text: &str, cursor: usize, forced: bool) -> Vec<Item> {
    let (_, prefix, qualifier) = word_at(text, cursor);
    if prefix.is_empty() && qualifier.is_none() && !forced {
        return Vec::new();
    }
    if prefix.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Vec::new();
    }
    let p = prefix.to_lowercase();
    let matches = |s: &str| s.to_lowercase().starts_with(&p) && !s.eq_ignore_ascii_case(&prefix);
    let refs = referenced_tables(text);
    let mut items = Vec::new();
    let mut push = |text: &str, kind, detail: &str| {
        if matches(text)
            && !items
                .iter()
                .any(|i: &Item| i.text == text && i.kind == kind)
        {
            items.push(Item {
                text: text.to_string(),
                kind,
                detail: detail.to_string(),
            });
        }
    };

    if let Some(q) = qualifier {
        let q = q.to_lowercase();
        let table = refs.get(&q).cloned().unwrap_or(q.clone());
        if let Some(cols) = catalog.columns.get(&table) {
            for c in cols {
                push(c, ItemKind::Column, &table);
            }
        }
        for (schema, t) in &catalog.tables {
            if schema
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&q))
            {
                push(t, ItemKind::Table, schema.as_deref().unwrap_or(""));
            }
        }
    } else {
        let mut tables: Vec<&String> = refs.values().collect();
        tables.sort();
        tables.dedup();
        for t in tables {
            if let Some(cols) = catalog.columns.get(t) {
                for c in cols {
                    push(c, ItemKind::Column, t);
                }
            }
        }
        for (schema, t) in &catalog.tables {
            push(t, ItemKind::Table, schema.as_deref().unwrap_or(""));
        }
        let mut schemas: Vec<&String> = catalog
            .tables
            .iter()
            .filter_map(|(s, _)| s.as_ref())
            .collect();
        schemas.sort();
        schemas.dedup();
        for s in schemas {
            push(s, ItemKind::Schema, "");
        }
        for k in KEYWORDS {
            push(k, ItemKind::Keyword, "");
        }
    }
    items.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.text.to_lowercase().cmp(&b.text.to_lowercase()))
    });
    items.truncate(60);
    // Keep the case the user typed for keywords.
    if prefix.chars().next().is_some_and(|c| c.is_lowercase()) {
        for i in items.iter_mut().filter(|i| i.kind == ItemKind::Keyword) {
            i.text = i.text.to_lowercase();
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        let mut c = Catalog {
            tables: vec![
                (Some("public".into()), "customers".into()),
                (Some("public".into()), "orders".into()),
            ],
            ..Default::default()
        };
        c.columns.insert(
            "customers".into(),
            vec!["id".into(), "name".into(), "country".into()],
        );
        c.columns.insert(
            "orders".into(),
            vec!["id".into(), "customer_id".into(), "total".into()],
        );
        c
    }

    fn texts(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.text.as_str()).collect()
    }

    #[test]
    fn word_and_qualifier() {
        assert_eq!(
            word_at("SELECT o.cu", 11),
            (9, "cu".into(), Some("o".into()))
        );
        assert_eq!(
            word_at("SELECT \"t\".", 11),
            (11, "".into(), Some("t".into()))
        );
        assert_eq!(word_at("SEL", 3), (0, "SEL".into(), None));
    }

    #[test]
    fn suggestions() {
        let c = catalog();
        let sql = "SELECT o.cu FROM orders AS o JOIN customers c ON c.id = o.customer_id";
        assert_eq!(texts(&suggest(&c, sql, 11, false)), ["customer_id"]);
        let sql = "SELECT c. FROM customers c";
        assert_eq!(
            texts(&suggest(&c, sql, 9, false)),
            ["country", "id", "name"]
        );
        // Columns of referenced tables first, then tables, then keywords.
        let sql = "SELECT co FROM customers";
        assert_eq!(
            texts(&suggest(&c, sql, 9, false)),
            [
                "country",
                "coalesce",
                "column",
                "commit",
                "constraint",
                "count"
            ]
        );
        assert_eq!(
            texts(&suggest(&c, "select * from or", 16, false)),
            ["orders", "order"]
        );
        assert_eq!(
            texts(&suggest(&c, "SELECT * FROM public.", 21, false)),
            ["customers", "orders"]
        );
        assert!(suggest(&c, "SELECT ", 7, false).is_empty());
        assert!(!suggest(&c, "SELECT ", 7, true).is_empty());
        assert!(suggest(&c, "SELECT 12", 9, false).is_empty());
    }
}
