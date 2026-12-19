# TableRustin

A fast, native database client written in Rust, in the spirit of TablePlus.
It connects to **PostgreSQL**, **MySQL / MariaDB** and **SQLite**, and lets you
browse, filter and edit data, review every change as SQL before it is
committed, and run queries in a highlighted SQL editor.

Built with [egui/eframe](https://github.com/emilk/egui) for the UI and
[sqlx](https://github.com/launchbadge/sqlx) for the databases.

## Features

**Connections**
- Saved connections for PostgreSQL, MySQL/MariaDB and SQLite, with a Test button.
- Environment tags (Local, Development, Testing, Staging, Production), each
  with its own colour shown on the connection list and the workspace bar.
- Safe mode per connection:
  - *Confirm writes*: asks before a query that changes data runs.
  - *Read-only*: refuses queries that change data and locks the grid.
- `tablerustin path/to/file.sqlite` opens a SQLite file straight away.

**Browsing data**
- Table list with search; PostgreSQL schemas are grouped.
- Paged data grid (100 to 5000 rows per page) with total row count.
- Click a column header to sort (ascending, descending, off).
- Filter bar: any number of `column / operator / value` conditions
  (`=`, `<>`, `<`, `>`, `contains`, `LIKE`, `IN`, `IS NULL`, …) plus a raw
  `WHERE` clause. Right-click a cell → *Filter: column = this value*.
- Row details panel showing the selected row as a form.
- Structure view: columns (type, nullable, default, primary key), indexes and DDL.
- Copy a value, a row or the whole page as CSV.

**Editing**
- Double-click or press Enter to edit a cell; Escape cancels.
- Add, duplicate and delete rows; set a value to NULL, empty or DEFAULT.
- Changed cells are yellow, new rows green, deleted rows red.
- *Review changes* shows the exact `INSERT` / `UPDATE` / `DELETE` statements.
  *Commit* (Ctrl+S) runs them in one transaction: if one fails, nothing changes.
- Rows are matched by primary key; for tables without one, by all their
  values (the review window warns about this).

**SQL editor**
- Syntax highlighting; Ctrl+Enter runs the script, or only the selection.
- Scripts are split into statements correctly (quotes, comments,
  PostgreSQL `$$` bodies); each statement gets its own result tab.

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| Ctrl+T | New SQL query tab |
| Ctrl+W | Close tab |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+R or F5 | Reload |
| Ctrl+Enter | Run query (or the selection) |
| Ctrl+S | Commit changes |
| Ctrl+F | Toggle the filter bar |
| Arrows, Tab | Move between cells |
| Enter | Edit cell |
| Delete / Backspace | Mark row for deletion (again to undo) |
| Ctrl+C | Copy cell value |

On macOS, Ctrl is Cmd.

## Build and run

Requires a recent stable Rust toolchain.

```bash
cargo run --release
```

On Linux the window needs the usual desktop libraries (X11 or Wayland,
`libxkbcommon-x11`) and a Vulkan or OpenGL driver; any normal desktop has them.

## Where connections are stored

Saved connections live in a JSON file in your platform's config directory
(for example `~/.config/tablerustin/connections.json` on Linux). The file is
written with owner-only permissions because it contains passwords. Set
`TABLERUSTIN_CONFIG_DIR` to use another directory.

## Tests

```bash
cargo test
```

The PostgreSQL and MySQL tests run only when a server is given, as
`host:port:user:password:database`:

```bash
TABLERUSTIN_TEST_PG=127.0.0.1:5432:postgres:secret:postgres \
TABLERUSTIN_TEST_MYSQL=127.0.0.1:3306:root:secret:test \
cargo test
```

## Layout

| Path | What it holds |
|---|---|
| `src/config.rs` | Saved connections, tags, safe mode |
| `src/sql.rs` | Quoting, filters, generated edit SQL, statement splitting |
| `src/db.rs` | The three database drivers: queries, schema, transactions |
| `src/app/` | The GUI: welcome screen, workspace, table and query tabs |

## How values are handled

Queries run over the databases' text protocol, so every value is shown in the
server's own text form (dates, numerics, JSON, arrays, …). Edits are written
back as quoted literals, which the server converts to the column type. The SQL
in the review window is exactly what runs. Binary values are shown as hex.
