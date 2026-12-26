//! Edits made in a query's result: which cells may change, the pending
//! changes, and the statements that write them.

use std::collections::{BTreeMap, BTreeSet};

use tablerustin::config::DbKind;
use tablerustin::db::ResultSet;
use tablerustin::relations::{key_of_column, ForeignKey, Link};
use tablerustin::source::Source;
use tablerustin::sql::{self, Cell, RowEdit};

use super::grid::{Act, Editing, Extras};

pub struct ResultEdit {
    source: Source,
    /// The result columns that hold the primary key, or why rows cannot be
    /// edited.
    key: Result<Vec<usize>, String>,
    edits: BTreeMap<(usize, usize), Cell>,
    editing: Option<Editing>,
}

impl ResultEdit {
    pub fn new(source: Source, read_only: bool) -> Self {
        let key = if read_only {
            Err("This connection is read-only.".into())
        } else {
            source.key()
        };
        Self {
            source,
            key,
            edits: BTreeMap::new(),
            editing: None,
        }
    }

    /// Why the rows cannot be edited, if they cannot.
    pub fn locked(&self) -> Option<&str> {
        self.key.as_ref().err().map(String::as_str)
    }

    /// Rows with changes.
    pub fn pending(&self) -> usize {
        self.edits
            .keys()
            .map(|(r, _)| r)
            .collect::<BTreeSet<_>>()
            .len()
    }

    pub fn discard(&mut self) {
        self.edits.clear();
        self.editing = None;
    }

    fn follow_key<'a>(&self, keys: &'a [ForeignKey], col: usize) -> Option<&'a ForeignKey> {
        let column = self.source.column(col)?;
        let key = key_of_column(keys, &self.source.table, &column.name)?;
        // Every column of the key must be in the result.
        key.columns
            .iter()
            .all(|c| self.position(c).is_some())
            .then_some(key)
    }

    /// The result column that shows a column of the table.
    fn position(&self, column: &str) -> Option<usize> {
        (0..self.source.map.len())
            .find(|&i| self.source.column(i).is_some_and(|c| c.name == column))
    }

    pub fn extras(&mut self, keys: &[ForeignKey]) -> Extras<'_> {
        let n = self.source.map.len();
        Extras {
            editable: (0..n).map(|c| self.can_edit(c)).collect(),
            follow: (0..n)
                .map(|c| Some(self.follow_key(keys, c)?.ref_table.name.clone()))
                .collect(),
            edits: &self.edits,
            editing: &mut self.editing,
        }
    }

    fn is_editing(&self, r: usize, c: usize) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|e| (e.row, e.col) == (r, c))
    }

    pub fn table_name(&self) -> &str {
        &self.source.table.name
    }

    fn can_edit(&self, col: usize) -> bool {
        self.key.is_ok() && self.source.column(col).is_some() && !self.source.is_binary(col)
    }

    fn value<'a>(&'a self, rs: &'a ResultSet, r: usize, c: usize) -> &'a Cell {
        self.edits.get(&(r, c)).unwrap_or(&rs.rows[r][c])
    }

    fn set(&mut self, rs: &ResultSet, r: usize, c: usize, value: Cell) -> Result<(), String> {
        if !self.can_edit(c) {
            return Ok(());
        }
        // A key that is NULL may stand for several rows.
        if let Ok(key) = &self.key {
            if key.iter().any(|&k| rs.rows[r][k].is_none()) {
                return Err("This row's primary key is NULL, so it cannot be edited here.".into());
            }
        }
        // A column that is shown twice changes in both places.
        for i in 0..self.source.map.len() {
            if self.source.map[i] == self.source.map[c] {
                if rs.rows[r][i] == value {
                    self.edits.remove(&(r, i));
                } else {
                    self.edits.insert((r, i), value.clone());
                }
            }
        }
        Ok(())
    }

    /// Takes what is being typed as the cell's new value.
    pub fn finish_typing(&mut self, rs: &ResultSet) -> Result<(), String> {
        let Some(e) = self.editing.take() else {
            return Ok(());
        };
        let current = self.value(rs, e.row, e.col);
        // Leave NULL alone unless something was typed.
        if (current.is_none() && e.text.is_empty()) || current.as_ref() == Some(&e.text) {
            return Ok(());
        }
        self.set(rs, e.row, e.col, Some(e.text))
    }

    /// Applies what the user did in the grid. Returns a link to open.
    pub fn act(
        &mut self,
        rs: &ResultSet,
        keys: &[ForeignKey],
        act: Act,
    ) -> Result<Option<Link>, String> {
        match act {
            Act::Edit(r, c) => {
                self.finish_typing(rs)?;
                if self.can_edit(c) {
                    self.editing = Some(Editing {
                        row: r,
                        col: c,
                        text: self.value(rs, r, c).clone().unwrap_or_default(),
                        focus: true,
                    });
                }
            }
            // Another cell may have been opened in the meantime.
            Act::Commit(r, c) if self.is_editing(r, c) => self.finish_typing(rs)?,
            Act::Cancel(r, c) if self.is_editing(r, c) => self.editing = None,
            Act::Commit(..) | Act::Cancel(..) => {}
            Act::SetNull(r, c) => self.set(rs, r, c, None)?,
            Act::Revert(r, c) => {
                let original = rs.rows[r][c].clone();
                self.set(rs, r, c, original)?;
            }
            Act::Follow(r, c) => {
                let Some(key) = self.follow_key(keys, c) else {
                    return Ok(None);
                };
                let value = |name: &str| self.position(name).map(|i| self.value(rs, r, i).clone());
                return key
                    .target(&value)
                    .map(Some)
                    .ok_or_else(|| "Part of this key is NULL, so it points at no row.".into());
            }
        }
        Ok(None)
    }

    /// One UPDATE for every changed row.
    pub fn statements(&self, kind: DbKind, rs: &ResultSet) -> Vec<String> {
        let Ok(key) = &self.key else {
            return Vec::new();
        };
        let name = |c: usize| self.source.column(c).map(|x| x.name.clone());
        let mut rows: BTreeMap<usize, BTreeMap<String, Cell>> = BTreeMap::new();
        for ((r, c), v) in &self.edits {
            if let Some(n) = name(*c) {
                rows.entry(*r).or_default().insert(n, v.clone());
            }
        }
        rows.into_iter()
            .map(|(r, changes)| {
                let edit = RowEdit::Update {
                    key: key
                        .iter()
                        .filter_map(|&k| Some((name(k)?, rs.rows[r][k].clone())))
                        .collect(),
                    changes: changes.into_iter().collect(),
                };
                sql::typed_edit_sql(kind, &self.source.table, &edit, &self.source.columns)
            })
            .collect()
    }

    /// Shows the committed values as the rows' own.
    pub fn applied(&mut self, rs: &mut ResultSet) {
        for ((r, c), v) in std::mem::take(&mut self.edits) {
            rs.rows[r][c] = v;
        }
        self.editing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablerustin::db::ColumnInfo;
    use tablerustin::sql::TableRef;

    fn setup() -> (ResultEdit, ResultSet) {
        let column = |name: &str, primary_key| ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            default: None,
            primary_key,
        };
        let source = Source {
            table: TableRef::new(None, "t"),
            columns: vec![column("id", true), column("name", false)],
            // SELECT name AS n, id, upper(name), name
            map: vec![Some(1), Some(0), None, Some(1)],
        };
        let row = |n: Option<&str>, id: Option<&str>| {
            let n = n.map(str::to_string);
            vec![n.clone(), id.map(str::to_string), n.clone(), n]
        };
        let rs = ResultSet {
            columns: ["n", "id", "upper", "name"].map(String::from).to_vec(),
            rows: vec![
                row(Some("a"), Some("1")),
                row(None, Some("2")),
                row(Some("c"), None),
            ],
            ..Default::default()
        };
        (ResultEdit::new(source, false), rs)
    }

    fn type_in(e: &mut ResultEdit, rs: &ResultSet, r: usize, c: usize, text: &str) {
        e.act(rs, &[], Act::Edit(r, c)).unwrap();
        if let Some(ed) = &mut e.editing {
            ed.text = text.into();
        }
        e.act(rs, &[], Act::Commit(r, c)).unwrap();
    }

    #[test]
    fn edits_become_updates() {
        let (mut e, mut rs) = setup();
        type_in(&mut e, &rs, 0, 0, "it's");
        type_in(&mut e, &rs, 0, 2, "computed: ignored");
        type_in(&mut e, &rs, 1, 0, ""); // NULL stays NULL
        type_in(&mut e, &rs, 1, 1, "20");
        assert_eq!(e.pending(), 2);
        assert_eq!(
            e.statements(DbKind::Sqlite, &rs),
            [
                "UPDATE \"t\" SET \"name\" = 'it''s' WHERE \"id\" = '1';",
                "UPDATE \"t\" SET \"id\" = '20' WHERE \"id\" = '2';",
            ]
        );
        e.applied(&mut rs);
        assert_eq!(e.pending(), 0);
        // Both columns that show the name changed.
        assert_eq!(rs.cell(0, 0), Some("it's"));
        assert_eq!(rs.cell(0, 3), Some("it's"));
        // The next edit uses the new key.
        type_in(&mut e, &rs, 1, 0, "b");
        assert!(e.statements(DbKind::Sqlite, &rs)[0].ends_with("\"id\" = '20';"));
    }

    #[test]
    fn what_cannot_be_edited() {
        let (mut e, rs) = setup();
        assert!(e.act(&rs, &[], Act::SetNull(2, 0)).is_err(), "NULL key");
        e.act(&rs, &[], Act::SetNull(0, 0)).unwrap();
        assert_eq!(e.pending(), 1);
        e.act(&rs, &[], Act::Revert(0, 0)).unwrap();
        assert_eq!(e.pending(), 0);

        let (e, _) = setup();
        let mut locked = ResultEdit::new(e.source, true);
        locked.act(&rs, &[], Act::SetNull(0, 0)).unwrap();
        assert!(locked.locked().is_some() && locked.pending() == 0);
    }
}
