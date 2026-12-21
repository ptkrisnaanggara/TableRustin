//! Text operations behind the SQL editor's shortcuts: the statement under
//! the cursor, comment toggles, one-line SQL, and find.
//!
//! Positions are char indices, as the editor's cursor uses them.

use crate::config::DbKind;
use crate::sql::split_statements;

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// The statement around char index `cursor`. With the cursor after the
/// last `;` of a statement (or in the blank space after it), that statement.
pub fn statement_at(kind: DbKind, text: &str, cursor: usize) -> Option<String> {
    const MARK: char = '\u{E000}';
    let cs = chars(text);
    // Put the mark at the start of the word under the cursor, so that it
    // does not split a keyword such as BEGIN.
    let mut at = cursor.min(cs.len());
    while at > 0 && (cs[at - 1].is_alphanumeric() || cs[at - 1] == '_') {
        at -= 1;
    }
    let mut marked: String = cs[..at].iter().collect();
    marked.push(MARK);
    marked.extend(&cs[at..]);
    let statements = split_statements(kind, &marked);
    let pos = statements.iter().position(|s| s.contains(MARK))?;
    let clean = |s: &str| s.replace(MARK, "").trim().to_string();
    let piece = &statements[pos];
    let (before, after) = piece.split_once(MARK).unwrap_or((piece, ""));
    let after_on_line = after.trim_start_matches([' ', '\t']);
    // On a blank line, or at the end of a line after a statement: the
    // statement before the cursor.
    let past_end =
        before.trim().is_empty() && (after_on_line.is_empty() || after_on_line.starts_with('\n'));
    if past_end && pos > 0 {
        return Some(clean(&statements[pos - 1])).filter(|s| !s.is_empty());
    }
    Some(clean(piece)).filter(|s| !s.is_empty())
}

/// Char index of the start of the line holding `i`.
fn line_start(cs: &[char], i: usize) -> usize {
    let mut j = i.min(cs.len());
    while j > 0 && cs[j - 1] != '\n' {
        j -= 1;
    }
    j
}

/// Adds `-- ` to every line from `start` to `end`, or removes it when all
/// of them (ignoring blank lines) already start with `--`. Returns the new
/// text and the new selection.
pub fn toggle_line_comment(text: &str, start: usize, end: usize) -> (String, usize, usize) {
    let cs = chars(text);
    let (start, end) = (start.min(end).min(cs.len()), start.max(end).min(cs.len()));
    let first = line_start(&cs, start);
    // A selection that ends at the start of a line does not include it.
    let last_pos = if end > start && end > 0 && cs[end - 1] == '\n' {
        end - 1
    } else {
        end
    };
    let mut lines: Vec<usize> = vec![first];
    let mut i = first;
    while i < last_pos {
        if cs[i] == '\n' {
            lines.push(i + 1);
        }
        i += 1;
    }
    let indent_of = |ls: usize| {
        let mut j = ls;
        while j < cs.len() && (cs[j] == ' ' || cs[j] == '\t') {
            j += 1;
        }
        j
    };
    let blank = |ls: usize| {
        let j = indent_of(ls);
        j >= cs.len() || cs[j] == '\n'
    };
    let commented = |ls: usize| {
        let j = indent_of(ls);
        cs.get(j) == Some(&'-') && cs.get(j + 1) == Some(&'-')
    };
    let filled: Vec<usize> = lines.iter().copied().filter(|l| !blank(*l)).collect();
    let remove = !filled.is_empty() && filled.iter().all(|l| commented(*l));
    let col = filled.iter().map(|l| indent_of(*l) - l).min().unwrap_or(0);
    // (position, chars removed, text inserted), applied back to front.
    let mut edits: Vec<(usize, usize, &str)> = Vec::new();
    for l in lines.iter().copied() {
        if remove {
            if blank(l) {
                continue;
            }
            let j = indent_of(l);
            let n = if cs.get(j + 2) == Some(&' ') { 3 } else { 2 };
            edits.push((j, n, ""));
        } else if !blank(l) || filled.is_empty() {
            edits.push((l + col, 0, "-- "));
        }
    }
    let mut out = cs.clone();
    let (mut s2, mut e2) = (start, end);
    for (pos, del, ins) in edits.iter().rev() {
        out.splice(*pos..*pos + *del, ins.chars());
        let delta = ins.chars().count() as isize - *del as isize;
        let shift = |x: usize| -> usize {
            if x > *pos {
                (x as isize + delta).max(*pos as isize) as usize
            } else {
                x
            }
        };
        s2 = shift(s2);
        e2 = shift(e2);
    }
    (out.into_iter().collect(), s2, e2)
}

/// Wraps the selection in `/* */`, or unwraps it when it already is. With
/// no selection, the line under the cursor.
pub fn toggle_block_comment(text: &str, start: usize, end: usize) -> (String, usize, usize) {
    let cs = chars(text);
    let (mut start, mut end) = (start.min(end).min(cs.len()), start.max(end).min(cs.len()));
    if start == end {
        start = line_start(&cs, start);
        while end < cs.len() && cs[end] != '\n' {
            end += 1;
        }
    }
    let inner: String = cs[start..end].iter().collect();
    let trimmed = inner.trim();
    let new_inner = if trimmed.starts_with("/*") && trimmed.ends_with("*/") && trimmed.len() >= 4 {
        let body = &trimmed[2..trimmed.len() - 2];
        let body = body.strip_prefix(' ').unwrap_or(body);
        let body = body.strip_suffix(' ').unwrap_or(body);
        let lead = &inner[..inner.len() - inner.trim_start().len()];
        let tail = &inner[inner.trim_end().len()..];
        format!("{lead}{body}{tail}")
    } else {
        format!("/* {inner} */")
    };
    let before: String = cs[..start].iter().collect();
    let after: String = cs[end..].iter().collect();
    let new_end = start + new_inner.chars().count();
    (format!("{before}{new_inner}{after}"), start, new_end)
}

/// The SQL on one line: comments dropped (but not optimizer hints such as
/// `/*+ … */` and MySQL's `/*! … */`) and runs of white space made one space.
/// Quoted text is kept as it is.
pub fn uglify(text: &str) -> String {
    let cs = chars(text);
    let mut out = String::new();
    let mut space = false;
    let mut i = 0;
    let push_space = |out: &mut String, space: &mut bool| {
        if *space && !out.is_empty() {
            out.push(' ');
        }
        *space = false;
    };
    while i < cs.len() {
        let c = cs[i];
        let next = cs.get(i + 1).copied();
        match c {
            '\'' | '"' | '`' => {
                push_space(&mut out, &mut space);
                out.push(c);
                i += 1;
                while i < cs.len() {
                    out.push(cs[i]);
                    if cs[i] == '\\' && c == '\'' && i + 1 < cs.len() {
                        out.push(cs[i + 1]);
                        i += 2;
                        continue;
                    }
                    if cs[i] == c {
                        if cs.get(i + 1) == Some(&c) {
                            out.push(c);
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            '-' if next == Some('-') => {
                while i < cs.len() && cs[i] != '\n' {
                    i += 1;
                }
                space = true;
            }
            '/' if next == Some('*') => {
                let hint = matches!(cs.get(i + 2), Some('+') | Some('!'));
                let start = i;
                i += 2;
                while i + 1 < cs.len() && !(cs[i] == '*' && cs[i + 1] == '/') {
                    i += 1;
                }
                i = (i + 2).min(cs.len());
                if hint {
                    push_space(&mut out, &mut space);
                    out.extend(&cs[start..i]);
                } else {
                    space = true;
                }
            }
            c if c.is_whitespace() => {
                space = true;
                i += 1;
            }
            _ => {
                push_space(&mut out, &mut space);
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Every place `needle` occurs in `text`, ignoring case, as char ranges.
pub fn find_all(text: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let fold = |s: &str| -> Vec<char> {
        s.chars()
            .map(|c| {
                let mut l = c.to_lowercase();
                match (l.next(), l.next()) {
                    (Some(a), None) => a,
                    _ => c,
                }
            })
            .collect()
    };
    let hay = fold(text);
    let pat = fold(needle);
    let mut out = Vec::new();
    let mut i = 0;
    while i + pat.len() <= hay.len() {
        if hay[i..i + pat.len()] == pat[..] {
            out.push((i, i + pat.len()));
            i += pat.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Replaces the chars `start..end` of `text` with `with`.
pub fn replace_range(text: &str, start: usize, end: usize, with: &str) -> String {
    let cs = chars(text);
    let before: String = cs[..start.min(cs.len())].iter().collect();
    let after: String = cs[end.min(cs.len())..].iter().collect();
    format!("{before}{with}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PG: DbKind = DbKind::Postgres;

    #[test]
    fn statement_under_cursor() {
        let sql = "SELECT 1;\nSELECT 2;\n\nUPDATE t SET a = 1;";
        assert_eq!(statement_at(PG, sql, 3).as_deref(), Some("SELECT 1"));
        assert_eq!(statement_at(PG, sql, 14).as_deref(), Some("SELECT 2"));
        // Right after the semicolon, and on the blank line after it.
        assert_eq!(statement_at(PG, sql, 19).as_deref(), Some("SELECT 2"));
        assert_eq!(statement_at(PG, sql, 20).as_deref(), Some("SELECT 2"));
        assert_eq!(
            statement_at(PG, sql, sql.chars().count()).as_deref(),
            Some("UPDATE t SET a = 1")
        );
        assert_eq!(statement_at(PG, "", 0), None);
    }

    #[test]
    fn statement_with_semicolons_inside_quotes() {
        let sql = "SELECT ';' AS a;\nSELECT 2";
        assert_eq!(statement_at(PG, sql, 9).as_deref(), Some("SELECT ';' AS a"));
        assert_eq!(statement_at(PG, sql, 20).as_deref(), Some("SELECT 2"));
    }

    #[test]
    fn line_comments_toggle() {
        let sql = "SELECT 1\n  FROM t\nWHERE a";
        let (c, s, e) = toggle_line_comment(sql, 0, 16);
        assert_eq!(c, "-- SELECT 1\n--   FROM t\nWHERE a");
        assert_eq!((s, e), (0, 22));
        let (u, _, _) = toggle_line_comment(&c, 0, 22);
        assert_eq!(u, sql);
        // Just the cursor's line.
        let (c, s, _) = toggle_line_comment(sql, 12, 12);
        assert_eq!(c, "SELECT 1\n  -- FROM t\nWHERE a");
        assert_eq!(s, 15);
    }

    #[test]
    fn block_comments_toggle() {
        let (c, s, e) = toggle_block_comment("SELECT a, b FROM t", 7, 11);
        assert_eq!(c, "SELECT /* a, b */ FROM t");
        let (u, _, _) = toggle_block_comment(&c, s, e);
        assert_eq!(u, "SELECT a, b FROM t");
        let (line, _, _) = toggle_block_comment("SELECT 1\nSELECT 2", 12, 12);
        assert_eq!(line, "SELECT 1\n/* SELECT 2 */");
    }

    #[test]
    fn uglify_keeps_strings_and_hints() {
        let sql =
            "SELECT /*+ INDEX(t) */ a,  -- the a\n   'x  -- y'\nFROM t /* note */\nWHERE b = 1;";
        assert_eq!(
            uglify(sql),
            "SELECT /*+ INDEX(t) */ a, 'x  -- y' FROM t WHERE b = 1;"
        );
    }

    #[test]
    fn find_ignores_case() {
        assert_eq!(
            find_all("Select a FROM t; select", "SELECT"),
            vec![(0, 6), (17, 23)]
        );
        assert!(find_all("abc", "").is_empty());
        assert_eq!(replace_range("héllo", 1, 2, "e"), "hello");
    }
}
