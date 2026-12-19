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
- SSH tunnel for PostgreSQL and MySQL, with a password or a private key
  (OpenSSH, PEM or PuTTY; with or without a passphrase). Host keys are
  checked against `~/.ssh/known_hosts` and TableRustin's own list; a host
  seen for the first time is remembered, and a changed key is refused.
- Switch to another database on the same server from the top bar.
- `tablerustin path/to/file.sqlite` opens a SQLite file straight away.

**Browsing data**
- Table list with search; PostgreSQL schemas are grouped.
- Paged data grid (100 to 5000 rows per page) with total row count.
- Click a column header to sort (ascending, descending, off).
- Filter bar: any number of `column / operator / value` conditions
  (`=`, `<>`, `<`, `>`, `contains`, `LIKE`, `IN`, `IS NULL`, …) plus a raw
  `WHERE` clause. Right-click a cell → *Filter: column = this value*.
- Row details panel showing the selected row as a form.
- Copy a value, a row or the whole page as CSV.

**Structure and tables**
- Structure view: columns (type, nullable, default, primary key), indexes and DDL.
- Add, edit (rename, type, NULL, default) and drop columns; add and drop
  indexes. SQLite can only rename a column, which the editor says.
- Create a table (columns, types, defaults, primary key), rename, truncate
  or drop a table from the table list's right-click menu.
- Every structure change shows its SQL first and runs only when you apply it.
  Read-only connections hide these actions.

**Import and export**
- Export a whole table, the rows matching the current filter, or a query
  result to CSV, JSON or SQL `INSERT` statements.
- Import a CSV file into a table. The header row names the columns; all rows
  are inserted in one transaction, so a bad row leaves the table unchanged.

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
- Autocomplete for keywords, tables and columns, including `alias.column`
  and `schema.table`. It opens as you type (Ctrl+Space to open it by hand);
  arrows choose, Tab or Enter accepts, Escape closes.
- *Format* (Ctrl+Shift+F) pretty-prints the SQL.
- *History* keeps the last 500 queries you ran; *Save…* keeps a query under
  a name, listed under *Saved*. Both live in `queries.json` next to the
  connections file.

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| Ctrl+T | New SQL query tab |
| Ctrl+W | Close tab |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+R or F5 | Reload |
| Ctrl+Enter | Run query (or the selection) |
| Ctrl+Space | Autocomplete |
| Ctrl+Shift+F | Format SQL |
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
written with owner-only permissions because it contains passwords (SSH
passwords and key passphrases included; nothing is encrypted). Set
`TABLERUSTIN_CONFIG_DIR` to use another directory.

## Tests

```bash
cargo test
```

The PostgreSQL and MySQL tests run only when a server is given, as
`host:port:user:password:database`; the SSH tunnel tests need an SSH server,
as `host:port:user:password` or `host:port:user:@/path/to/key`:

```bash
TABLERUSTIN_TEST_PG=127.0.0.1:5432:postgres:secret:postgres \
TABLERUSTIN_TEST_MYSQL=127.0.0.1:3306:root:secret:test \
TABLERUSTIN_TEST_SSH=127.0.0.1:22:me:@/home/me/.ssh/id_ed25519 \
cargo test
```

## Layout

| Path | What it holds |
|---|---|
| `src/config.rs` | Saved connections, tags, safe mode |
| `src/sql.rs` | Quoting, filters, generated edit SQL, statement splitting |
| `src/db.rs` | The three database drivers: queries, schema, transactions |
| `src/ssh.rs` | SSH tunnels and host key checks |
| `src/ddl.rs` | SQL for structure changes and table management |
| `src/export.rs` | CSV / JSON / SQL export, CSV import |
| `src/complete.rs` | Autocomplete for the SQL editor |
| `src/history.rs` | Query history and saved queries |
| `src/app/` | The GUI: welcome screen, workspace, table and query tabs |
| `src/app/theme.rs` | Light and dark palettes, fonts, and the shared widgets (segmented control, toolbar buttons, sidebar rows, dialogs) |
| `src/app/icons.rs` | The line icons, drawn with vector strokes (no icon font or emoji) |
| `assets/fonts/` | Inter and JetBrains Mono, embedded in the binary |

## Look and feel

The interface follows macOS conventions: a sidebar with selection pills,
Safari-style tabs, segmented controls, sheets with Cancel next to a blue
default button on the right (red when the action destroys data), and
right-aligned form labels. Light and dark themes switch with the system,
or from the welcome screen (Auto / Light / Dark).

Text is set in [Inter](https://github.com/rsms/inter) (SIL Open Font
License 1.1) and code in [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)
(Apache 2.0). Both are bundled in `assets/fonts/` with their licenses.

## How values are handled

Queries run over the databases' text protocol, so every value is shown in the
server's own text form (dates, numerics, JSON, arrays, …). Edits are written
back as quoted literals, which the server converts to the column type. The SQL
in the review window is exactly what runs. Binary values are shown as hex.
