//! Several carets in the SQL editor: typing, deleting and moving at all of
//! them at once, adding carets above or below, selecting the next or every
//! occurrence, and column (block) selection.
//!
//! Positions are char indices. A caret is a selection from `anchor` to
//! `head`; an empty one is a plain caret. Lists of carets are kept sorted
//! and without overlaps.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    pub anchor: usize,
    pub head: usize,
}

impl Caret {
    pub fn at(i: usize) -> Caret {
        Caret { anchor: i, head: i }
    }

    pub fn range(a: usize, b: usize) -> Caret {
        Caret { anchor: a, head: b }
    }

    pub fn start(self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn end(self) -> usize {
        self.anchor.max(self.head)
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// Sorts the carets and merges those that touch or overlap.
pub fn normalize(carets: &mut Vec<Caret>) {
    carets.sort_by_key(|c| (c.start(), c.end()));
    let mut out: Vec<Caret> = Vec::with_capacity(carets.len());
    for c in carets.drain(..) {
        match out.last_mut() {
            Some(last) if c.start() < last.end() || (c.start() == last.start()) => {
                let (s, e) = (last.start(), last.end().max(c.end()));
                *last = Caret::range(s, e);
            }
            Some(last) if c.is_empty() && last.is_empty() && c.head == last.head => {}
            _ => out.push(c),
        }
    }
    *carets = out;
}

fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}

/// (line, column) of char index `i`.
pub fn line_col(cs: &[char], i: usize) -> (usize, usize) {
    let i = i.min(cs.len());
    let line = cs[..i].iter().filter(|c| **c == '\n').count();
    let start = cs[..i]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |p| p + 1);
    (line, i - start)
}

/// Char index of `line`, `col`; the column is clamped to the line's length.
/// `None` when there is no such line.
pub fn index_of(cs: &[char], line: usize, col: usize) -> Option<usize> {
    let mut start = 0;
    for _ in 0..line {
        start += cs[start..].iter().position(|c| *c == '\n')? + 1;
    }
    let len = cs[start..]
        .iter()
        .position(|c| *c == '\n')
        .unwrap_or(cs.len() - start);
    Some(start + col.min(len))
}

/// Replaces every caret's selection with `with(i)` for the i-th caret.
/// The carets end up after the inserted text.
pub fn replace_each(
    text: &str,
    carets: &[Caret],
    with: impl Fn(usize) -> String,
) -> (String, Vec<Caret>) {
    let cs = chars(text);
    let mut sorted = carets.to_vec();
    normalize(&mut sorted);
    let mut out: Vec<char> = Vec::with_capacity(cs.len());
    let mut new = Vec::with_capacity(sorted.len());
    let mut pos = 0;
    for (i, c) in sorted.iter().enumerate() {
        let s = c.start().max(pos).min(cs.len());
        out.extend(&cs[pos..s]);
        out.extend(with(i).chars());
        new.push(Caret::at(out.len()));
        pos = c.end().max(s).min(cs.len());
    }
    out.extend(&cs[pos..]);
    (out.into_iter().collect(), new)
}

/// Types `s` at every caret.
pub fn insert(text: &str, carets: &[Caret], s: &str) -> (String, Vec<Caret>) {
    replace_each(text, carets, |_| s.to_string())
}

/// Backspace (`forward` false) or Delete at every caret: a selection is
/// removed, otherwise the char before (or after) the caret.
pub fn delete(text: &str, carets: &[Caret], forward: bool) -> (String, Vec<Caret>) {
    let len = text.chars().count();
    let widened: Vec<Caret> = carets
        .iter()
        .map(|c| {
            if !c.is_empty() {
                *c
            } else if forward {
                Caret::range(c.head, (c.head + 1).min(len))
            } else {
                Caret::range(c.head.saturating_sub(1), c.head)
            }
        })
        .collect();
    replace_each(text, &widened, |_| String::new())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

/// Moves every caret; with `extend` the selections grow instead.
pub fn move_carets(text: &str, carets: &[Caret], m: Move, extend: bool) -> Vec<Caret> {
    let cs = chars(text);
    let mut out: Vec<Caret> = carets
        .iter()
        .map(|c| {
            // Left / Right on a selection just collapse it.
            if !extend && !c.is_empty() {
                match m {
                    Move::Left => return Caret::at(c.start()),
                    Move::Right => return Caret::at(c.end()),
                    _ => {}
                }
            }
            let (line, col) = line_col(&cs, c.head);
            let head = match m {
                Move::Left => c.head.saturating_sub(1),
                Move::Right => (c.head + 1).min(cs.len()),
                Move::Up if line == 0 => 0,
                Move::Up => index_of(&cs, line - 1, col).unwrap_or(0),
                Move::Down => index_of(&cs, line + 1, col).unwrap_or(cs.len()),
                Move::LineStart => c.head - col,
                Move::LineEnd => index_of(&cs, line, usize::MAX).unwrap_or(cs.len()),
            };
            if extend {
                Caret::range(c.anchor, head)
            } else {
                Caret::at(head)
            }
        })
        .collect();
    normalize(&mut out);
    out
}

/// Adds a caret on the line above the top caret (or below the bottom one),
/// in the same column.
pub fn add_vertical(text: &str, carets: &[Caret], up: bool) -> Vec<Caret> {
    let cs = chars(text);
    let mut out = carets.to_vec();
    let edge = if up {
        carets.iter().min_by_key(|c| c.head)
    } else {
        carets.iter().max_by_key(|c| c.head)
    };
    if let Some(c) = edge {
        let (line, col) = line_col(&cs, c.head);
        let target = if up {
            line.checked_sub(1)
        } else {
            Some(line + 1)
        };
        if let Some(i) = target.and_then(|l| index_of(&cs, l, col)) {
            out.push(Caret::at(i));
        }
    }
    normalize(&mut out);
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word around char index `i`.
pub fn word_at(text: &str, i: usize) -> Option<(usize, usize)> {
    let cs = chars(text);
    let i = i.min(cs.len());
    let mut s = i;
    while s > 0 && is_word(cs[s - 1]) {
        s -= 1;
    }
    let mut e = i;
    while e < cs.len() && is_word(cs[e]) {
        e += 1;
    }
    (s < e).then_some((s, e))
}

fn find_from(cs: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > cs.len() {
        return None;
    }
    (from..=cs.len() - needle.len()).find(|&i| cs[i..i + needle.len()] == *needle)
}

/// Cmd+D: with a plain caret, selects the word under it; otherwise adds a
/// selection on the next place the selected text occurs (wrapping round).
pub fn select_next(text: &str, carets: &[Caret]) -> Vec<Caret> {
    let cs = chars(text);
    let mut out = carets.to_vec();
    let Some(last) = carets.iter().copied().max_by_key(|c| c.end()) else {
        return out;
    };
    if last.is_empty() {
        // Every plain caret selects its word.
        out = carets
            .iter()
            .map(|c| match word_at(text, c.head) {
                Some((s, e)) if c.is_empty() => Caret::range(s, e),
                _ => *c,
            })
            .collect();
        normalize(&mut out);
        return out;
    }
    let needle: Vec<char> = cs[last.start()..last.end()].to_vec();
    let taken = |i: usize| carets.iter().any(|c| c.start() == i);
    let next = find_from(&cs, &needle, last.end())
        .filter(|i| !taken(*i))
        .or_else(|| find_from(&cs, &needle, 0).filter(|i| !taken(*i)));
    if let Some(i) = next {
        out.push(Caret::range(i, i + needle.len()));
    }
    normalize(&mut out);
    out
}

/// Selects every place the selected text (or the word under the caret)
/// occurs.
pub fn select_all(text: &str, carets: &[Caret]) -> Vec<Caret> {
    let cs = chars(text);
    let Some(c) = carets.last().copied() else {
        return Vec::new();
    };
    let (s, e) = if c.is_empty() {
        match word_at(text, c.head) {
            Some(r) => r,
            None => return carets.to_vec(),
        }
    } else {
        (c.start(), c.end())
    };
    let needle = &cs[s..e];
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(at) = find_from(&cs, needle, i) {
        out.push(Caret::range(at, at + needle.len()));
        i = at + needle.len();
    }
    out
}

/// A caret on every line from `from` to `to` (each a (line, column)),
/// selecting the columns between them: Alt+drag.
pub fn column_select(text: &str, from: (usize, usize), to: (usize, usize)) -> Vec<Caret> {
    let cs = chars(text);
    let (l1, l2) = (from.0.min(to.0), from.0.max(to.0));
    (l1..=l2)
        .filter_map(|l| {
            let a = index_of(&cs, l, from.1)?;
            let b = index_of(&cs, l, to.1)?;
            Some(Caret::range(a, b))
        })
        .collect()
}

/// The selected text of each caret.
pub fn selected(text: &str, carets: &[Caret]) -> Vec<String> {
    let cs = chars(text);
    carets
        .iter()
        .map(|c| {
            cs[c.start().min(cs.len())..c.end().min(cs.len())]
                .iter()
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(v: &[usize]) -> Vec<Caret> {
        v.iter().map(|i| Caret::at(*i)).collect()
    }

    #[test]
    fn typing_and_deleting_at_every_caret() {
        let (t, c) = insert("ab\ncd", &at(&[0, 3]), "x");
        assert_eq!(t, "xab\nxcd");
        assert_eq!(c, at(&[1, 5]));
        let (t, c) = delete(&t, &c, false);
        assert_eq!(t, "ab\ncd");
        assert_eq!(c, at(&[0, 3]));
        let (t, _) = delete("ab\ncd", &at(&[0, 3]), true);
        assert_eq!(t, "b\nd");
        // Selections are replaced.
        let (t, c) = insert(
            "foo bar foo",
            &[Caret::range(0, 3), Caret::range(8, 11)],
            "baz",
        );
        assert_eq!(t, "baz bar baz");
        assert_eq!(c, at(&[3, 11]));
    }

    #[test]
    fn moving_keeps_columns() {
        let text = "abcd\nef\nghij";
        assert_eq!(move_carets(text, &at(&[3]), Move::Down, false), at(&[7]));
        assert_eq!(move_carets(text, &at(&[7]), Move::Down, false), at(&[10]));
        assert_eq!(move_carets(text, &at(&[10]), Move::Up, false), at(&[7]));
        assert_eq!(move_carets(text, &at(&[6]), Move::LineEnd, false), at(&[7]));
        assert_eq!(
            move_carets(text, &at(&[6]), Move::LineStart, false),
            at(&[5])
        );
        assert_eq!(
            move_carets(text, &at(&[1]), Move::Right, true),
            vec![Caret::range(1, 2)]
        );
        // Two carets that meet become one.
        assert_eq!(move_carets(text, &at(&[0, 1]), Move::Left, false), at(&[0]));
    }

    #[test]
    fn carets_above_and_below() {
        let text = "select a\nfrom t\nwhere b";
        let c = add_vertical(text, &at(&[3]), false);
        assert_eq!(c, at(&[3, 12]));
        let c = add_vertical(text, &c, false);
        assert_eq!(c, at(&[3, 12, 19]));
        assert_eq!(add_vertical(text, &at(&[3]), true), at(&[3]));
    }

    #[test]
    fn next_and_all_occurrences() {
        let text = "id, name, id, x_id, id";
        let c = select_next(text, &at(&[1]));
        assert_eq!(c, vec![Caret::range(0, 2)]);
        let c = select_next(text, &c);
        assert_eq!(c, vec![Caret::range(0, 2), Caret::range(10, 12)]);
        let all = select_all(text, &at(&[0]));
        assert_eq!(all.len(), 4); // includes the "id" inside x_id
        let (t, _) = insert(text, &all, "uid");
        assert_eq!(t, "uid, name, uid, x_uid, uid");
    }

    #[test]
    fn block_selection() {
        let text = "abcd\nef\nghij";
        let c = column_select(text, (0, 1), (2, 3));
        assert_eq!(
            c,
            vec![Caret::range(1, 3), Caret::range(6, 7), Caret::range(9, 11)]
        );
        assert_eq!(selected(text, &c), vec!["bc", "f", "hi"]);
    }
}
