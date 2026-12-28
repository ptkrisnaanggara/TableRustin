//! Named parameters in a query: `WHERE id = :id` asks for `id` when it runs.
//!
//! The values are written into the statement as literals, not bound: that
//! works alike on every database, several of which cannot bind by name.

use std::collections::BTreeMap;

use crate::config::DbKind;
use crate::sql;

/// How a parameter's value is written into the statement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// A quoted string.
    #[default]
    Text,
    Number,
    /// Anything, exactly as typed: `1, 2, 3` or `now()`.
    Sql,
    Null,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Value {
    pub kind: Kind,
    pub text: String,
}

impl Value {
    /// The value as SQL, or what is wrong with it.
    pub fn to_sql(&self, db: DbKind) -> Result<String, String> {
        let text = self.text.trim();
        match self.kind {
            Kind::Null => Ok("NULL".into()),
            // Blanks may be meant.
            Kind::Text => Ok(sql::quote_literal(db, Some(&self.text))),
            Kind::Number if text.is_empty() => Err("needs a number".into()),
            Kind::Number if !is_number(text) => Err(format!("\"{text}\" is not a number")),
            // In brackets, so that `5 -:n` does not become a `--` comment.
            Kind::Number if text.starts_with(['-', '+']) => Ok(format!("({text})")),
            Kind::Number => Ok(text.into()),
            Kind::Sql if text.is_empty() => Err("needs a value".into()),
            Kind::Sql => Ok(text.into()),
        }
    }
}

/// `12`, `-1.5`, `.5` or `2e10`; not `inf`, which Rust would also read.
fn is_number(s: &str) -> bool {
    s.parse::<f64>().is_ok()
        && s.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
}

/// A `:name` in a statement, as char indices with the colon.
struct Place {
    start: usize,
    end: usize,
    name: String,
    /// It follows LIMIT or OFFSET.
    count: bool,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether the colon at `at` can start a parameter. It cannot in `a::int`,
/// `list[1:n]`, `{'key':value}`, Snowflake's `column:path` or `label:`.
fn opens(c: &[char], at: usize) -> bool {
    let before = at.checked_sub(1).map(|i| c[i]);
    !before.is_some_and(|b| is_word(b) || matches!(b, ':' | '\'' | '"' | '`' | ']' | ')' | '}'))
}

fn places(db: DbKind, c: &[char]) -> Vec<Place> {
    let mut out = Vec::new();
    let mut last_word = String::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_whitespace() {
            i += 1;
        } else if sql::line_comment(db, c, i) {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            i = sql::comment_end(db, c, i);
        } else if let Some(end) = (ch == '$' && sql::dollar_quotes(db))
            .then(|| sql::dollar_quote_end(c, i))
            .flatten()
        {
            i = end;
        } else if opens_quote(db, ch) {
            i = quote_end(db, c, i);
            last_word.clear();
        } else if is_word(ch) {
            let start = i;
            while i < c.len() && is_word(c[i]) {
                i += 1;
            }
            last_word = c[start..i].iter().collect::<String>().to_ascii_uppercase();
        } else if ch == ':'
            && opens(c, i)
            && next.is_some_and(|n| is_word(n) && !n.is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < c.len() && is_word(c[i]) {
                i += 1;
            }
            out.push(Place {
                start,
                end: i,
                name: c[start + 1..i].iter().collect(),
                count: matches!(last_word.as_str(), "LIMIT" | "OFFSET"),
            });
            last_word.clear();
        } else {
            last_word.clear();
            i += 1;
        }
    }
    out
}

/// Whether a string or quoted name starts with `ch`.
pub(crate) fn opens_quote(db: DbKind, ch: char) -> bool {
    matches!(ch, '\'' | '"' | '`') || (ch == '[' && matches!(db, DbKind::MsSql | DbKind::Sqlite))
}

/// The index just past the string or quoted name that opens at `at`.
pub(crate) fn quote_end(db: DbKind, c: &[char], at: usize) -> usize {
    let close = if c[at] == '[' { ']' } else { c[at] };
    // SQLite has no way to write a `]` inside `[...]`.
    let doubles = close != ']' || db == DbKind::MsSql;
    let escapes = sql::quote_escapes(db, c, at);
    let mut i = at + 1;
    while i < c.len() {
        if c[i] == '\\' && escapes {
            i += 2;
        } else if c[i] != close {
            i += 1;
        } else if doubles && c.get(i + 1) == Some(&close) {
            i += 2;
        } else {
            return i + 1;
        }
    }
    c.len()
}

/// The parameters of these statements in order of appearance, each once,
/// with the kind of value to suggest.
pub fn find(db: DbKind, statements: &[String]) -> Vec<(String, Kind)> {
    let mut out: Vec<(String, Kind)> = Vec::new();
    for s in statements {
        let chars: Vec<char> = s.chars().collect();
        for p in places(db, &chars) {
            let at = out.iter().position(|(n, _)| *n == p.name);
            let at = at.unwrap_or_else(|| {
                out.push((p.name, Kind::Text));
                out.len() - 1
            });
            // Most databases refuse LIMIT '10'.
            if p.count {
                out[at].1 = Kind::Number;
            }
        }
    }
    out
}

/// The statement with every parameter replaced by its value.
pub fn fill(
    db: DbKind,
    statement: &str,
    values: &BTreeMap<String, Value>,
) -> Result<String, String> {
    let chars: Vec<char> = statement.chars().collect();
    let mut out = String::with_capacity(statement.len());
    let mut from = 0;
    for p in places(db, &chars) {
        let value = values
            .get(&p.name)
            .ok_or_else(|| format!(":{} has no value", p.name))?
            .to_sql(db)
            .map_err(|e| format!(":{} {e}", p.name))?;
        out.extend(&chars[from..p.start]);
        out.push_str(&value);
        from = p.end;
    }
    out.extend(&chars[from..]);
    Ok(out)
}

/// Pretty-prints SQL. The formatter reads the `=:` of `a=:id` as one
/// operator and would write `a =: id`, so a blank goes in between first.
pub fn format(db: DbKind, text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut spaced = String::with_capacity(text.len());
    let mut from = 0;
    for p in places(db, &chars) {
        spaced.extend(&chars[from..p.start]);
        if p.start > 0 && "!<>=|-~*&@^?#/%+".contains(chars[p.start - 1]) {
            spaced.push(' ');
        }
        from = p.start;
    }
    spaced.extend(&chars[from..]);
    let (masked, texts) = mask(db, &spaced);
    unmask(&crate::format_sql(&masked), &texts).unwrap_or_else(|| text.to_string())
}

/// Starts and ends the number in a stand-in of [`mask`].
const MARK: char = '\u{E000}';

/// Puts a quoted name in place of every string and quoted name: the
/// formatter does not know what each database quotes, and would rewrite the
/// text inside `[Order Details]`, `$$ ... $$` or after `'C:\'`.
fn mask(db: DbKind, text: &str) -> (String, Vec<String>) {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut texts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let start = i;
        if sql::line_comment(db, &c, i) {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if c[i] == '/' && c.get(i + 1) == Some(&'*') {
            i = sql::comment_end(db, &c, i);
        } else {
            // The letter of N'...', E'...', X'...' and the like belongs to it.
            let letter = c[i].is_ascii_alphabetic() && c.get(i + 1) == Some(&'\'');
            let at = i + usize::from(letter);
            let end = if c[at] == '$' && sql::dollar_quotes(db) {
                sql::dollar_quote_end(&c, at)
            } else {
                opens_quote(db, c[at]).then(|| quote_end(db, &c, at))
            };
            if let Some(end) = end {
                // As long as the text, which decides where lines break.
                let head = format!("{MARK}{}{MARK}", texts.len());
                let width = (end - i).saturating_sub(2);
                out.push_str(&format!("\"{head:x<width$}\""));
                texts.push(c[i..end].iter().collect());
                i = end;
                continue;
            }
            // A word as a whole, so that its last letter is not taken for one.
            i += 1;
            while is_word(c[start]) && i < c.len() && is_word(c[i]) {
                i += 1;
            }
        }
        out.extend(&c[start..i]);
    }
    (out, texts)
}

/// Puts the texts back. `None` if the formatter did not leave each stand-in
/// in its place, as may happen with something that is no SQL.
fn unmask(text: &str, texts: &[String]) -> Option<String> {
    let open = format!("\"{MARK}");
    let mut parts = text.split(open.as_str());
    let mut out = parts.next()?.to_string();
    let mut left = texts.iter().enumerate();
    for part in parts {
        let (number, rest) = part.split_once(MARK)?;
        let (_, rest) = rest.split_once('"')?;
        let (i, original) = left.next()?;
        if number != i.to_string() {
            return None;
        }
        out.push_str(original);
        out.push_str(rest);
    }
    left.next().is_none().then_some(out)
}

/// Whether the word that starts at char `start` is a parameter's name, for
/// which there is nothing to suggest.
pub fn is_name(text: &str, start: usize) -> bool {
    let c: Vec<char> = text.chars().take(start).collect();
    c.last() == Some(&':') && opens(&c, c.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(db: DbKind, s: &str) -> Vec<String> {
        find(db, &[s.to_string()])
            .into_iter()
            .map(|(n, _)| n)
            .collect()
    }

    fn values(v: &[(&str, Kind, &str)]) -> BTreeMap<String, Value> {
        v.iter()
            .map(|(n, kind, text)| {
                let text = text.to_string();
                (n.to_string(), Value { kind: *kind, text })
            })
            .collect()
    }

    #[test]
    fn finds_each_name_once() {
        let s = "SELECT * FROM t WHERE a=:id AND b IN (:x,:_y2) OR c = :id";
        assert_eq!(names(DbKind::Postgres, s), ["id", "x", "_y2"]);
    }

    #[test]
    fn other_colons_are_left_alone() {
        for (db, s) in [
            (DbKind::Postgres, "SELECT a::int, '1'::text, b :: text"),
            (DbKind::Postgres, "SELECT list[1:n], '12:mm :ss'"),
            (DbKind::Postgres, "SELECT 1 -- :a\n/* /* :b */ :c */"),
            (DbKind::Postgres, "DO $$ BEGIN x := :y; END $$"),
            (DbKind::Postgres, r"SELECT E'\' :a', ':b', "),
            (
                DbKind::Snowflake,
                "SELECT src:customer.name, \"s\":x FROM t",
            ),
            (DbKind::DuckDb, "SELECT {'a':b, c: 1}"),
            (DbKind::ClickHouse, "SELECT {id:UInt32}"),
            (DbKind::MySql, "SELECT @a := 1, 'it\\' :b', `:c` # :d"),
            (DbKind::MsSql, "SELECT [a]] :b], geography::Point(1, 2, 3)"),
            (DbKind::Sqlite, "SELECT [a :b], ':' || 12"),
        ] {
            assert!(names(db, s).is_empty(), "{s}: {:?}", names(db, s));
        }
        // The cast after a parameter stays.
        assert_eq!(names(DbKind::Postgres, "SELECT :a::int"), ["a"]);
    }

    #[test]
    fn limits_want_numbers() {
        let s = ["SELECT :a, :n".to_string(), "SELECT 1 LIMIT :n".to_string()];
        assert_eq!(
            find(DbKind::MySql, &s),
            [("a".into(), Kind::Text), ("n".into(), Kind::Number)]
        );
    }

    #[test]
    fn values_are_quoted_for_the_database() {
        let v = values(&[("a", Kind::Text, r"x' OR :b \' é")]);
        // A value that looks like a parameter is not replaced again.
        assert_eq!(
            fill(DbKind::Postgres, "SELECT 'é', :a::text", &v).unwrap(),
            r"SELECT 'é', 'x'' OR :b \'' é'::text"
        );
        assert_eq!(
            fill(DbKind::MySql, "SELECT :a", &v).unwrap(),
            r"SELECT 'x'' OR :b \\'' é'"
        );
    }

    #[test]
    fn kinds_of_values() {
        let v = values(&[
            ("n", Kind::Number, " -5 "),
            ("list", Kind::Sql, "1, 2"),
            ("z", Kind::Null, "ignored"),
        ]);
        assert_eq!(
            fill(DbKind::Sqlite, "SELECT 1 -:n, :z WHERE 1 IN (:list)", &v).unwrap(),
            "SELECT 1 -(-5), NULL WHERE 1 IN (1, 2)"
        );
        for bad in ["", "1,5", "inf", "nan", "1; DROP TABLE t", "0x10", "1-1"] {
            let v = values(&[("n", Kind::Number, bad)]);
            assert!(fill(DbKind::Sqlite, "SELECT :n", &v).is_err(), "{bad}");
        }
        assert!(fill(DbKind::Sqlite, "SELECT :missing", &v).is_err());
    }

    #[test]
    fn no_suggestions_for_names() {
        assert!(is_name("a = :cu", 5));
        assert!(!is_name("a::te", 3));
        assert!(!is_name("cu", 0));
        assert!(!is_name("src:cu", 4));
    }

    #[test]
    fn formatting_keeps_quoted_text() {
        for (db, parts) in [
            (
                DbKind::MsSql,
                &["[Order  Details]", "[from]", "N'a  b'", "[a]]  b]"][..],
            ),
            (DbKind::Sqlite, &["[a  b]", "x'00ff'", "`c  d`"]),
            (
                DbKind::Postgres,
                &[r"'C:\'", "'c  d'", "$$a  select$$", r"E'\'  x'", "\"A  b\""],
            ),
            (DbKind::MySql, &[r"'it\'s  a'", r#""b\"  c""#]),
        ] {
            let text = format!("select {} from t", parts.join(", "));
            let s = format(db, &text);
            assert!(s.starts_with("SELECT\n"), "{s}");
            for part in parts {
                assert!(s.contains(part), "{part}: {s}");
            }
        }
        let s = format(DbKind::MySql, "select a # it's\nfrom t where b='x  y'");
        assert!(s.contains("# it's\n") && s.contains("'x  y'"), "{s}");
    }

    #[test]
    fn formatting_keeps_parameters() {
        let text = "select :id::int from t where a=:order and b>=:n and c = 'x=:y' limit :n";
        let s = format(DbKind::Postgres, text);
        assert_eq!(names(DbKind::Postgres, &s), ["id", "order", "n"], "{s}");
        for part in ["a = :order", "b >= :n", "'x=:y'"] {
            assert!(s.contains(part), "{part}: {s}");
        }
    }
}
