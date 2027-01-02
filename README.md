# TableRustin

A fast, native database client written in Rust, in the spirit of TablePlus.
It connects to **PostgreSQL**, **MySQL**, **MariaDB**, **SQL Server**,
**SQLite**, **DuckDB**, **ClickHouse**, **Snowflake**, **Cloudflare D1**,
**LibSQL (Turso)**, **CockroachDB**, **Amazon Redshift**, **Greenplum**,
**SingleStore**, **Redis** and **MongoDB**. Browse, filter and edit data, review every change before it is
committed, run queries in a highlighted editor, back up on a schedule to
a folder, S3, SFTP or FTP, and add your own tools with small plugins.

Built with [egui/eframe](https://github.com/emilk/egui) for the UI,
[sqlx](https://github.com/launchbadge/sqlx) for the server databases,
[tiberius](https://github.com/prisma/tiberius) for SQL Server and
[duckdb-rs](https://github.com/duckdb/duckdb-rs) for DuckDB,
[redis-rs](https://github.com/redis-rs/redis-rs) for Redis and the official
[MongoDB Rust driver](https://github.com/mongodb/mongo-rust-driver).
Plugins are written in [Rhai](https://rhai.rs).

Made by [ptkrisnaanggara](https://github.com/ptkrisnaanggara). Free and open
source under the [MIT License](LICENSE).
Website: <https://ptkrisnaanggara.github.io/TableRustin/>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/connections-light.png">
  <img alt="The connection list, with connections grouped into Development, Production and Staging and each database shown with its logo" src="docs/screenshots/connections.png">
</picture>

## Download

Get the latest build for macOS, Windows or Linux from the
[Releases page](https://github.com/ptkrisnaanggara/TableRustin/releases/latest):

- **macOS** (Apple silicon and Intel): `…-macos-universal.dmg`. If macOS
  says the app could not be verified, choose *Done*, then *System Settings →
  Privacy & Security → Open Anyway*, or run
  `xattr -dr com.apple.quarantine /Applications/TableRustin.app` once.
- **Windows** (64-bit): `…-windows-x86_64.zip`, then run `TableRustin.exe`.
- **Linux** (x86_64 or arm64): `…-linux-<arch>.tar.gz`, then run
  `./tablerustin` or `./install.sh` for a menu entry.

To build it yourself, see [Build and run](#build-and-run).

## Supported databases

| Database | How it connects | Native backup | Tested here |
|---|---|---|---|
| PostgreSQL | sqlx | pg_dump | yes |
| MySQL, MariaDB | sqlx | mysqldump / mariadb-dump | MariaDB |
| SQL Server, Azure SQL | TDS (tiberius), TLS with rustls | – | SQL Server 2022 |
| ClickHouse | HTTP interface (port 8123, or 8443 with HTTPS) | – | yes |
| SQLite | sqlx, local file | file copy | yes |
| DuckDB | embedded, local file | file copy (`COPY FROM DATABASE`) | yes |
| LibSQL / Turso | Hrana over HTTP (URL + auth token) | – | local sqld |
| Cloudflare D1 | Cloudflare REST API (account ID + API token) | – | stand-in for the API |
| Snowflake | SQL API v2 (access token or key pair) | – | stand-in for the API |
| CockroachDB | PostgreSQL protocol | – | yes |
| Greenplum | PostgreSQL protocol | pg_dump | no |
| Amazon Redshift | PostgreSQL protocol | – | no (experimental) |
| SingleStore | MySQL protocol | mysqldump | no (experimental) |
| Redis, Valkey | RESP (redis-rs), TLS with rustls | – (no backups) | Redis 7.4 |
| MongoDB | official driver; host or `mongodb://` / `mongodb+srv://` URI | – (no backups) | MongoDB 7.0 |

Every SQL engine has the built-in *SQL script* backup; Redis and MongoDB
have none in TableRustin (use `redis-cli --rdb` or `mongodump`). Engines on another
engine's protocol use its SQL dialect, with their own catalog queries where
they differ (CockroachDB hides its system views and `system` database;
Redshift reads columns from `information_schema`).

Known limits:
- CockroachDB cannot change a column's type inside a transaction, so the
  structure editor's type change fails there with CockroachDB's message.
- DuckDB cannot change or drop an indexed column: drop the index first,
  commit, then change the column.
- LibSQL runs each request on a fresh connection, so settings such as
  `PRAGMA foreign_keys` do not carry over between queries.
- SQL Server logs in with a SQL login (user and password); Windows and
  Microsoft Entra sign-in are not supported. A server with only its own
  self-signed certificate needs *Trust server certificate*. In the SQL
  editor, a line with only `GO` separates batches.
- SQL Server's SQL script backup holds tables (identity, computed and
  default columns), data, keys, indexes, check and foreign-key constraints
  and views, but no procedures, functions or triggers.
- ClickHouse has no transactions: a commit or restore runs its statements
  in order and stops at the first error, so the ones before it stay.
  Grid edits become `ALTER TABLE … UPDATE` mutations (waited for) and
  lightweight `DELETE`s; key columns cannot be changed. Each HTTP request
  stands alone, so `SET` does not carry over between queries.
- Cloudflare D1 is reached over Cloudflare's REST API: each statement is
  one HTTPS request. The API token needs the *D1 Edit* permission (*D1
  Read* for browsing only). Grid edits and restores go as one D1 batch, so
  they apply all or nothing; D1 refuses `BEGIN` and `COMMIT` from outside a
  Worker. D1's own `_cf_` tables are hidden and left out of backups.
- Snowflake is reached over its SQL API with a programmatic access token,
  or a key pair (an unencrypted or encrypted PKCS#8 key, AES or 3DES, as
  Snowflake's guide makes it). Each request stands alone, so `USE` and
  `ALTER SESSION` do not carry over between queries: set the warehouse,
  role and `DATABASE.SCHEMA` in the connection instead. Grid edits run in
  one transaction (a Snowflake Scripting block that rolls back on error);
  restores stop at the first error, since each `CREATE` commits on its
  own. Snowflake has no indexes, so the structure view shows the
  clustering key; primary keys come from `SHOW PRIMARY KEYS` and are not
  enforced by Snowflake. The SQL script backup holds the tables and views
  of every schema, but no stages, pipes, tasks or procedures.
- Cloudflare D1 and Snowflake are tested against local stand-ins that
  answer the way the two APIs document, not against the real services.
- Redis shows at most the first 1000 items of a hash, list, set, sorted set
  or stream, and streams are read-only. Module types (JSON, time series…)
  are shown as text. Redis Cluster and Sentinel are not supported.
- MongoDB's shell understands the common `db.collection.method(…)` calls
  (see below), not arbitrary JavaScript. SSH tunnels do not work with
  `mongodb+srv://` URIs.

## Features

**Connections**
- *Create Connection…* opens a grid of databases to choose from (arrow keys
  and Enter work, and it can be searched); the form then shows only the
  fields that database needs. *Change…* switches a saved connection to
  another database. Every connection has a Test button.
- Groups: put connections into folders from the right-click menu (*Move to
  Group*) or the form's *Group* field. Groups are listed first and fold
  open and shut (remembered between runs); right-click a group to rename it,
  ungroup it, or create a connection inside it. Search looks inside folded
  groups.
- Each database is shown with its logo, as an app-style icon.
- Environment tags (Local, Development, Testing, Staging, Production), each
  with its own colour shown on the connection list and the workspace bar.
- Safe mode per connection:
  - *Confirm writes*: asks before a query that changes data runs.
  - *Read-only*: refuses queries that change data and locks the grid. The
    server is told to refuse writes too, which also covers functions that
    write, on PostgreSQL, CockroachDB, Greenplum, MySQL, MariaDB,
    ClickHouse, SQLite and DuckDB. The others have no such mode, so there
    TableRustin only checks the statement itself: use a database user
    without write permission as well.
- SSL mode for PostgreSQL and MySQL: *Disable*, *Prefer*, *Require*, *Verify
  CA* or *Verify full*, with your own CA file if you need one. *Prefer* is
  the default and connects without encryption when the server has none; the
  workspace bar then shows *Not encrypted* (not for this computer or an SSH
  tunnel).
- SSH tunnel for PostgreSQL and MySQL, with a password or a private key
  (OpenSSH, PEM or PuTTY; with or without a passphrase). Host keys are
  checked against `~/.ssh/known_hosts` and TableRustin's own list; a host
  seen for the first time is remembered, and a changed key is refused.
- *Import Connections…* takes over connections from DBeaver
  (`data-sources.json`, with the users and passwords in
  `credentials-config.json` beside it) and TablePlus (`Connections.plist`).
  Files in the usual places are found by themselves; you choose which
  connections to import, and those already in the list are left out.
  TablePlus keeps its passwords in the Mac's keychain, so type those again.
- Switch to another database on the same server from the top bar.
- `tablerustin path/to/file.sqlite` (or `.duckdb`) opens the file straight
  away; *Open Database File…* recognises SQLite and DuckDB files by content.
- *Choose…* buttons open the system's file and folder dialogs.


| Sixteen databases to choose from | Import from DBeaver or TablePlus |
|---|---|
| ![Choose a Database: a grid of the supported databases, each with its logo](docs/screenshots/engine-picker.png) | ![Import Connections: five connections found in a DBeaver file, four of them ticked; the one already in the list is left out](docs/screenshots/import-connections.png) |

**Browsing data**
- Table list with search; PostgreSQL, DuckDB and SQL Server schemas are grouped.
- Paged data grid (100 to 5000 rows per page) with total row count.
- Click a column header to sort (ascending, descending, off).
- Filter bar: any number of `column / operator / value` conditions
  (`=`, `<>`, `<`, `>`, `contains`, `LIKE`, `IN`, `IS NULL`, …) plus a raw
  `WHERE` clause. Right-click a cell → *Filter: column = this value*.
- Foreign keys are links: the arrow in a cell opens the row it points at,
  and right-click → *Referenced By* shows the rows of other tables that point
  at this one. Works in query results too, when they come from one table.
- *Diagram* draws the tables and the foreign keys between them. Drag to
  move, scroll or pinch, search to see one table with its
  neighbours, double-click to open a table.
- Row details panel showing the selected row as a form.
- Copy a value, a row or the whole page as CSV.
- Split panes: ⇧⌘D / Ctrl+Shift+D shows two tabs side by side (drag the
  divider to resize). Click a pane to make it the active one; keys and new
  tabs go to that pane. Right-click a tab to *Open in Split Pane* or *Move
  to Other Pane*; closing a pane's last tab joins the panes again.


![The orders table filtered to status = pending and total > 500, sorted by total](docs/screenshots/filter.png)

![The Diagram tab: customers, orders, order_items and products as boxes with their columns, joined by lines for the foreign keys](docs/screenshots/diagram.png)

**Structure and tables**
- Structure view: columns (type, nullable, default, primary key), indexes, foreign keys and DDL.
- Add, edit (rename, type, NULL, default) and drop columns; add and drop
  indexes. SQLite can only rename a column, which the editor says.
- Create a table (columns, types, defaults, primary key), rename, truncate
  or drop a table from the table list's right-click menu.
- Every structure change shows its SQL first and runs only when you apply it.
  Read-only connections hide these actions.


![Structure view of the orders table: columns, indexes, foreign keys and the CREATE TABLE statement](docs/screenshots/structure.png)

**Import and export**
- Export a whole table, the rows matching the current filter, or a query
  result to CSV, JSON or SQL `INSERT` statements. Tables are written to the
  file as the rows arrive, so large ones do not fill the memory.
- Import a CSV or TSV file into a table. The header row names the columns; all rows
  are inserted in one transaction, so a bad row leaves the table unchanged.

**Editing**
- Double-click or press Enter to edit a cell; Escape cancels.
- Add, duplicate and delete rows; set a value to NULL, empty or DEFAULT.
- Changed cells are yellow, new rows green, deleted rows red.
- *Review changes* shows the exact `INSERT` / `UPDATE` / `DELETE` statements.
  *Commit* (⌘S / Ctrl+S) runs them in one transaction: if one fails, nothing
  changes. ⌘Z / Ctrl+Z undoes a change in the grid, ⌘⇧Z / Ctrl+Shift+Z redoes it.
- Rows are matched by primary key; for tables without one, by all their
  values (the review window warns about this). If a changed row is no longer
  there, the commit fails and nothing changes; LibSQL, Cloudflare D1,
  Snowflake and ClickHouse can only say so afterwards.
- Changes are not lost by accident: reloading, filtering, closing a tab and
  quitting first ask you to commit or discard them. The same goes for SQL
  that was neither run nor saved.


| Pending changes in the grid | Review Changes before committing |
|---|---|
| ![An edited cell shown in yellow and a row marked for deletion in red](docs/screenshots/editing.png) | ![The Review Changes window listing the DELETE and UPDATE statements that will run in one transaction](docs/screenshots/review-changes.png) |

**SQL editor**
- Syntax highlighting. ⌘↩ / Ctrl+Enter runs the statement under the cursor
  (or the selection); ⌘⇧↩ / Ctrl+Shift+Enter runs them all.
- Scripts are split into statements correctly (quotes, comments,
  PostgreSQL `$$` bodies, MySQL's `DELIMITER`); each statement gets its own result tab.
- Edit cells right in a query's result: double-click, then *Review and
  Commit…* shows the SQL first. This works when the rows are those of one
  table and its primary key is among the columns, so not for joins, groups or
  computed columns, nor on ClickHouse and Snowflake (which do not enforce
  primary keys) or while the tab has a transaction open.
- *Explain → Show Plan* draws how the server would run the statement as a
  tree; *Run and Measure* runs it and marks the steps that took the most time.
  PostgreSQL, Greenplum, MySQL, MariaDB and DuckDB have both; SQLite, LibSQL,
  Cloudflare D1 and ClickHouse only the plan; the others neither yet.
- *Stop* ends a running query on the server. On Snowflake, Cloudflare D1,
  LibSQL and ClickHouse it only stops waiting, and the server may finish it.
- Results load at most 10,000 rows; the toolbar offers 1,000, 100,000 or all.
  A plain `SELECT` is sent with a matching `LIMIT`, and a result that was cut
  off says so.
- On PostgreSQL and MySQL every query tab has a connection of its own, so
  `BEGIN` … `COMMIT`, `SET` and temporary tables carry over from one run to
  the next. *Transaction open* is shown until you commit or roll back;
  closing the tab rolls back.
- Parameters: write `:name` in a query (`WHERE status = :status LIMIT :n`)
  and running it asks for the values, as text, a number, `NULL` or SQL (such
  as `1, 2, 3` for an `IN`), and shows the statement that will run. The tab
  remembers the values while it is open; *History* and *Saved* keep the names.
  A `:name` inside quotes or a comment is left alone, and *Run as Written*
  sends the query unchanged.
- Autocomplete for keywords, tables and columns, including `alias.column`
  and `schema.table`. It opens as you type (⌃Space / Ctrl+Space to open it by hand);
  arrows choose, Tab or Enter accepts, Escape closes.
- *Format* (⌘I / Ctrl+I) pretty-prints the SQL, or just the selection;
  ⌘⇧I / Ctrl+Shift+I puts it on one line.
- Find and replace (⌘F, ⌘⌥F / Ctrl+F, Ctrl+H), comment lines (⌘/ / Ctrl+/),
  open and save `.sql` files (⌘O, ⌘⇧S / Ctrl+O, Ctrl+Shift+S).
- Multiple cursors: ⌘D / Ctrl+D selects the next occurrence of the word or
  selection, ⌃⌘G / Ctrl+Shift+L selects all of them, ⌘-click / Ctrl+click
  adds a caret, ⌥-drag / Alt+drag selects a block (a column of text), and
  ⌃⇧↑↓ / Ctrl+Alt+↑↓ adds a caret above or below. Typing, deleting, arrows,
  Home/End, copy, cut and paste work at every caret (pasting as many lines
  as there are carets puts one line at each). Esc goes back to one caret.

![Split panes: the customers table on the left and a query on the right, where every "city" in three statements is selected at once for editing](docs/screenshots/split-multicursor.png)
- *History* keeps the last 500 queries you ran; *Save…* keeps a query under
  a name, listed under *Saved*. Both live in `queries.json` next to the
  connections file.


| Formatted query with results | Autocomplete through a table alias |
|---|---|
| ![A formatted SELECT with a join, and its results below](docs/screenshots/sql-editor.png) | ![Typing p. after FROM products p lists the columns of products](docs/screenshots/autocomplete.png) |

| Editing a query's result | Explain → Run and Measure |
|---|---|
| ![A query's result with two changed cells, and the Review and Commit button above the grid](docs/screenshots/edit-results.png) | ![The query plan as a tree: each step with its rows, its time and its share of the total, the slowest ones in orange](docs/screenshots/explain.png) |

**Redis**
- Key browser: search by pattern (a plain word matches anywhere in the key),
  filter by type, and load more keys as you scroll through large databases.
  Each key shows its type and whether it expires.
- Strings open in an editor (with *Format JSON*); hashes, lists, sets,
  sorted sets and streams open as tables where items can be added, edited
  and removed. Saving a string keeps its time to live.
- Create, rename, set or remove the time to live of, and delete keys.
- Switch between numbered databases from the top bar, with key counts.
- A console that runs any command, with redis-cli quoting and replies, and
  history on the Up and Down keys.
- Binary values are shown with `\xHH` escapes and written back the same way.


![The Redis key browser with a session hash open, showing its fields and time to live](docs/screenshots/redis.png)

**MongoDB**
- Collections in the sidebar; create, rename and drop them.
- Documents in a grid (one column per field), with a filter and a sort in
  shell syntax (`{ age: { $gt: 30 } }`) and paging.
- A document editor in shell syntax that keeps types: `ObjectId(…)`,
  `ISODate(…)`, `NumberLong(…)`, `NumberDecimal(…)`, `UUID(…)`,
  `BinData(…)` and the rest. Insert, save, duplicate and delete documents.
- Indexes: list, create (with *unique*) and drop.
- A shell: `find` (with `sort`, `limit`, `skip`, `projection`, `count`),
  `findOne`, `aggregate`, `countDocuments`, `distinct`, `insertOne/Many`,
  `updateOne/Many`, `replaceOne`, `deleteOne/Many`, `createIndex`,
  `dropIndex`, `getIndexes`, `drop`, `stats`, `db.runCommand(…)`,
  `show dbs` and `show collections`. Results show as a table or as JSON.

![MongoDB documents filtered with { stock: { $gt: 20 } }, sorted by price, with one document open in the editor](docs/screenshots/mongodb.png)

Safe mode works for both: *Read-only* refuses writes, *Confirm writes* shows
the commands before they run.

**Backup and restore**
- *Back Up* in the workspace saves the open database to a file:
  - *SQL script* (`.sql.gz`), written by TableRustin: tables, data,
    indexes, constraints, sequences and views; triggers too on SQLite. On
    PostgreSQL also types, functions, triggers, partitions and materialized
    views, but no users, permissions, policies, comments or aggregates.
  - *Native*: `pg_dump` custom format, `mysqldump`, or a copy of the SQLite
    or DuckDB file. pg_dump and mysqldump must be installed on the computer.
- *Restore* reads TableRustin backups, plain `.sql` / `.sql.gz` scripts,
  `pg_dump` archives (through `pg_restore`), `mysqldump` files and SQLite
  and DuckDB database files; the kind is detected from the file. Every
  engine except MySQL, ClickHouse and Snowflake restores in one transaction,
  so a failed restore changes nothing.
- Backup jobs (welcome screen → *Backups*) keep backups in a local folder,
  on S3 or any S3-compatible service (MinIO, R2, B2, Spaces…), over SFTP,
  or on an FTP / FTPS server, and delete all but the latest *N*. A job only
  deletes files it made itself, so jobs can share a folder.
- Schedules: by hand, every few hours, daily or weekly. A run that was
  missed while the computer was off or offline runs as soon as the
  database and the destination can be reached; a failed run is retried
  after 15 minutes.
- Desktop notifications when a backup finishes or fails (or only on
  failure, or never).
- The background service (*Install* on the Backups page) runs scheduled
  backups while the app is closed: a systemd user service on Linux (an
  autostart entry where there is no systemd), a LaunchAgent on macOS, and a
  sign-in entry on Windows. Without it, the app runs them while it is open.
- Every run is listed under *Recent Activity*, with *Restore…* to put that
  backup back into any saved connection.

| Jobs and recent activity | A job that backs up to S3 |
|---|---|
| ![The Backups page: two scheduled jobs and the recent runs, each with Restore](docs/screenshots/backups.png) | ![The New Backup window with S3 chosen: bucket, region, folder, keys, schedule and retention](docs/screenshots/backup-s3.png) |

**Plugins**

Plugins are small [Rhai](https://rhai.rs) scripts. They add four kinds of
things:

- *Actions* in the grid's right-click menu, under *Plugin Actions*, for a
  cell, its row or the loaded rows. An action can copy text, open SQL in a
  new query tab (it does not run until you click Run), or stage edits and
  new rows. Staged changes go through *Review Changes* like your own.
- *Formatters* that change how a column's values look: right-click the
  column header and pick one under *Display as*. Editing, copying and
  exporting still use the stored value.
- *Export formats* added to the Export dialog.
- *Snippets*: query templates offered by autocomplete when you type their
  trigger, and listed in the query toolbar's *Snippets* menu.

Four plugins are built in, and each can be turned off on the welcome
screen's *Plugins* page:

- *Data Tools*: copy a value as a SQL literal, change case, trim spaces,
  copy rows as JSON or INSERT statements, open an UPDATE for a row, add 10
  sample rows.
- *Value Formatters*: Unix time as a date, Base64 decoded, pretty JSON,
  bytes as a size, numbers with separators, masked values.
- *Export Formats*: Markdown, HTML, XML and TSV.
- *SQL Snippets*: `sel`, `cnt`, `dup`, `recent`, `join`, `upd` and `cte`.

Scripts run in a sandbox: no files, no network, no other programs and no
direct access to the database, with a cap on how much work one call may
do. *Install from Folder…* adds your own; [PLUGINS.md](PLUGINS.md)
explains how to write one, and
[`examples/plugins/starter`](examples/plugins/starter) has one of each kind
to copy.

| The Plugins page | Plugin actions in the grid |
|---|---|
| ![The Plugins page: Data Tools, Value Formatters, Export Formats and SQL Snippets, each with an on/off switch; Value Formatters expanded to list its six formatters](docs/screenshots/plugins.png) | ![Right-clicking a cell opens Plugin Actions, grouped into Cell, Row and Table actions; the email column is shown masked by a formatter](docs/screenshots/plugin-actions.png) |

## Keyboard shortcuts

TableRustin uses the same keys as TablePlus wherever it has the same
command. Press **⌘,** (Ctrl+, on Windows and Linux) or click *Keyboard
Shortcuts* on the welcome screen to see them all, search them, and change
any of them: click a key and press the new one. A key that another command
already uses is shown in red. Your keys are saved in `keymap.json`.

Keys under *Table data* work in table tabs and keys under *SQL editor* in
query tabs, so the same key can do one thing in each (⌘F filters a table
and finds text in a query).

![The Keyboard Shortcuts window: commands grouped by Application and Workspace, each with its keys and Add / Remove links](docs/screenshots/keyboard-shortcuts.png)

**Application**

| Command | macOS | Windows / Linux |
|---|---|---|
| Keyboard shortcuts | ⌘, | Ctrl+, |
| About TableRustin | F1 | F1 |
| New connection | ⌘N | Ctrl+N |
| Open SQL file | ⌘O | Ctrl+O |
| Toggle full screen | ⌃⌘F | F11 |
| Quit | ⌘Q | Ctrl+Q |

**Workspace**

| Command | macOS | Windows / Linux |
|---|---|---|
| Open anything | ⌘P | Ctrl+P |
| Open database | ⌘K | Ctrl+K |
| Back to the connection list | ⇧⌘K | Ctrl+Shift+K |
| New SQL query tab | ⌘E | Ctrl+E |
| New tab | ⌘T | Ctrl+T |
| Close tab | ⌘W | Ctrl+W |
| Commit changes | ⌘S | Ctrl+S |
| Preview the SQL of your changes | ⇧⌘P | Ctrl+Shift+P |
| Discard changes | ⇧⌘⌫ | Ctrl+Shift+Delete |
| Undo a change in the grid | ⌘Z | Ctrl+Z |
| Redo a change in the grid | ⇧⌘Z | Ctrl+Shift+Z or Ctrl+Y |
| Reload tables and the current tab | ⌘R | Ctrl+R or F5 |
| Reload the current tab | ⌥⌘R | Ctrl+Alt+R |
| Reconnect | ⇧⌘R | Ctrl+Shift+R |
| Close the connection | ⌥⌘. | Ctrl+Alt+. |
| Show the process list | ⌘. | Ctrl+. |
| Export | ⇧⌘E | Ctrl+Shift+E |

**Navigation**

| Command | macOS | Windows / Linux |
|---|---|---|
| Next tab | ⌘] or ⌃Tab | Ctrl+] or Ctrl+Tab |
| Previous tab | ⌘[ or ⌃⇧Tab | Ctrl+[ or Ctrl+Shift+Tab |
| Back to the previous tab | ⌃⌘← | Ctrl+Alt+← |
| Forward | ⌃⌘→ | Ctrl+Alt+→ |
| Show table data | ⌃⌘[ | Ctrl+Alt+[ |
| Show table structure | ⌃⌘] | Ctrl+Alt+] |
| Show or hide the sidebar | ⌘0 | Ctrl+0 |
| Search the sidebar | ⇧⌘F | Ctrl+Shift+F |
| Go to tab 1–8, or the last tab | ⌘1 … ⌘9 | Ctrl+1 … Ctrl+9 |
| Split into two panes, or join them | ⇧⌘D | Ctrl+Shift+D |
| Next pane | ⌥⌘] | Ctrl+Shift+] |
| Previous pane | ⌥⌘[ | Ctrl+Shift+[ |

**Table data**

| Command | macOS | Windows / Linux |
|---|---|---|
| Add row | ⌘I | Ctrl+I |
| Duplicate row | ⌘D | Ctrl+D |
| Copy cell | ⇧⌘C | Ctrl+Shift+C |
| Paste into cells | ⇧⌘V | Ctrl+Shift+V |
| Delete row | ⌫ or ⌦ | Delete or Backspace |
| Show or hide row details | Space | Space |
| Quick look at the cell value | ⌘↩ | Ctrl+Enter |
| First row | ⌘↑ | Ctrl+↑ or Ctrl+Home |
| Last row | ⌘↓ | Ctrl+↓ or Ctrl+End |
| Next page | ⌘→ | Ctrl+→ or PageDown |
| Previous page | ⌘← | Ctrl+← or PageUp |
| Show or hide filters | ⌘F | Ctrl+F |
| Copy rows (tab-separated) | ⌘C | Ctrl+C |
| Paste rows as new rows | ⌘V | Ctrl+V |
| Move between cells | Arrows, Tab | Arrows, Tab |
| Edit the cell | ↩ | Enter |
| Deselect | Esc | Esc |

**SQL editor**

| Command | macOS | Windows / Linux |
|---|---|---|
| Run the current statement or selection | ⌘↩ | Ctrl+Enter |
| Run all statements | ⇧⌘↩ | Ctrl+Shift+Enter |
| Beautify SQL | ⌘I | Ctrl+I |
| Uglify SQL (one line) | ⇧⌘I | Ctrl+Shift+I |
| Toggle line comment | ⌘/ | Ctrl+/ |
| Toggle block comment | ⌥⌘/ | Ctrl+Alt+/ |
| Bigger editor font | ⌘= | Ctrl+= |
| Smaller editor font | ⌘- | Ctrl+- |
| Find | ⌘F | Ctrl+F |
| Find and replace | ⌥⌘F | Ctrl+H |
| Find next | ⌘G | Ctrl+G or F3 |
| Find previous | ⇧⌘G | Ctrl+Shift+G or Shift+F3 |
| Save SQL to a file | ⇧⌘S | Ctrl+Shift+S |
| Show suggestions | ⌃Space | Ctrl+Space |
| Next suggestion | ⌃N | — |
| Previous suggestion | ⌃P | — |
| Accept / close a suggestion | Tab or ↩ / Esc | Tab or Enter / Esc |
| Select the next occurrence (adds a caret) | ⌘D | Ctrl+D |
| Select every occurrence | ⌃⌘G | Ctrl+Shift+L |
| Add a caret above | ⌃⇧↑ | Ctrl+Alt+↑ |
| Add a caret below | ⌃⇧↓ | Ctrl+Alt+↓ |
| Add a caret | ⌘-click | Ctrl+click |
| Block (column) selection | ⌥-drag | Alt+drag |
| Back to one caret | Esc | Esc |

Not available yet: several workspaces in one window, the console log and
the left-sidebar keys (open, delete and truncate the selected table; use
its right-click menu).

## Build and run

Requires a recent stable Rust toolchain and a C++ compiler: DuckDB is
compiled from source and linked in, which makes the first build take
several minutes.

```bash
cargo run --release
```

On Linux the window needs the usual desktop libraries (X11 or Wayland,
`libxkbcommon-x11`) and a Vulkan or OpenGL driver; any normal desktop has them.

## Releases

Releases are built by GitHub Actions (`.github/workflows/release.yml`) for
Linux (x86_64, arm64), macOS (one universal app) and Windows (x86_64). To
make one, raise the version in `Cargo.toml` (and `Cargo.lock`) and merge
into `main`. Once CI has passed there, the *Tag* workflow
(`.github/workflows/tag.yml`) tags that commit with the version and starts
the release. A merge that leaves the version alone releases nothing.

Tagging by hand also works:

```bash
git checkout main && git pull
git tag v0.2.0 && git push origin v0.2.0
```

The release workflow refuses a tag that is not on `main` or that does not
match `Cargo.toml`.

### Website

The site at <https://ptkrisnaanggara.github.io/TableRustin/> is plain HTML
and CSS in `site/`, with the screenshots, database icons and terms copied in
by `scripts/build_site.py`. Its download buttons read the latest release
from the GitHub API, so they need no change when a version is released.
The *Website* workflow publishes it on every push to `main` that touches
it. Preview locally:

```bash
python3 scripts/build_site.py && python3 -m http.server -d _site 8000
```

GitHub Pages must be switched on once: *Settings → Pages → Build and
deployment → Source: GitHub Actions*.

### Signing the macOS app

Without signing, macOS shows *"TableRustin" Not Opened* the first time.
To ship a build that opens without a warning, the app must be signed with
a Developer ID and notarized by Apple, which needs a paid Apple Developer
account. Add these repository secrets (*Settings → Secrets and variables →
Actions*) and the release workflow signs and notarizes automatically:

| Secret | What it holds |
|---|---|
| `APPLE_CERTIFICATE` | Your *Developer ID Application* certificate with its private key, exported from Keychain Access as `.p12`, then base64-encoded (`base64 -i cert.p12 \| pbcopy`) |
| `APPLE_CERTIFICATE_PASSWORD` | The password you gave the `.p12` export |
| `APPLE_ID` | The Apple ID email of the developer account |
| `APPLE_TEAM_ID` | The 10-character Team ID (developer.apple.com → Membership) |
| `APPLE_APP_PASSWORD` | An app-specific password for that Apple ID (account.apple.com → Sign-In and Security) |

## Where settings are stored

Saved connections live in a JSON file in your platform's config directory
(for example `~/.config/tablerustin/connections.json` on Linux), next to
`groups.json` (which groups are folded), `backups.json` (backup jobs),
`backup_log.json` (their runs), `keymap.json` (keyboard shortcuts you
changed), `plugins.json` (plugins turned off and the formatter chosen for
each column) and the `plugins/` folder with the
plugins you installed. Set
`TABLERUSTIN_CONFIG_DIR` to use another directory.

Passwords, SSH passwords, key passphrases and S3 secret keys are encrypted
with AES-256-GCM before they are written (`"enc:v1:…"`). The key is kept in
the system keychain (macOS Keychain, Windows Credential Manager, or the
Secret Service on Linux). Where there is no keychain, or when
`TABLERUSTIN_CONFIG_DIR` is set, it is kept in a `secret.key` file readable
only by you; that protects the files if they are copied or shared, but not
from someone who can read your whole config directory. Files written by
older versions are encrypted the first time the app starts.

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

The backup tests in `tests/backup.rs` also use, when set,
`TABLERUSTIN_TEST_S3=endpoint:bucket` (any S3-compatible server, such as
`moto_server` or MinIO, with path-style URLs) and
`TABLERUSTIN_TEST_FTP=host:port:user:password`. SFTP uses the SSH server
above, which needs the `sftp` subsystem. The PostgreSQL and MySQL backup
tests drop and recreate tables in the database you give them: use a
scratch database.

DuckDB tests always run (DuckDB is embedded). CockroachDB and LibSQL run
when given:

```bash
TABLERUSTIN_TEST_COCKROACH=127.0.0.1:26257:root::scratch \
TABLERUSTIN_TEST_LIBSQL="http://127.0.0.1:8080" \
cargo test
```

`TABLERUSTIN_TEST_LIBSQL` takes the sqld URL, optionally followed by a
space and an auth token.

SQL Server and ClickHouse (its HTTP port) are given like PostgreSQL; the
SQL Server test trusts the server's certificate:

```bash
TABLERUSTIN_TEST_MSSQL='127.0.0.1:1433:sa:Secret_123:scratch' \
TABLERUSTIN_TEST_CLICKHOUSE=127.0.0.1:8123:default::default \
cargo test
```

Cloudflare D1 and Snowflake need nothing: `tests/d1.rs` and
`tests/snowflake.rs` start their own stand-ins for the two APIs. The
Snowflake test signs in with the throwaway keys in `tests/fixtures/`, which
are for the tests only.

Redis and MongoDB take `host:port:user:password` (the user may be empty).
The Redis test uses database 3 and the MongoDB test the `trtest` database,
and both empty them:

```bash
TABLERUSTIN_TEST_REDIS=127.0.0.1:6379::secret \
TABLERUSTIN_TEST_MONGO=127.0.0.1:27017:root:secret \
cargo test
```

## Layout

| Path | What it holds |
|---|---|
| `src/config.rs` | Saved connections, engines, tags, safe mode |
| `src/sql.rs` | Quoting, filters, generated edit SQL, statement splitting |
| `src/multicursor.rs` | Multiple carets in the SQL editor: typing, moving, select next / all, block selection |
| `src/db.rs` | The database drivers: queries, schema, transactions |
| `src/duck.rs` | DuckDB, embedded, behind a blocking thread |
| `src/libsql.rs` | LibSQL / Turso over HTTP (Hrana v2 pipelines and batches) |
| `src/mssql.rs` | SQL Server over TDS: one connection, values as SQL Server prints them |
| `src/clickhouse.rs` | ClickHouse over HTTP: TabSeparated results, Values literals for backups |
| `src/d1.rs` | Cloudflare D1 over the Cloudflare REST API |
| `src/snowflake.rs` | Snowflake over the SQL API: key-pair JWTs, partitions, value decoding |
| `src/redisdb.rs` | Redis: key scanning, values, item edits as commands, the console |
| `src/mongo.rs` | MongoDB: documents, indexes, the shell syntax parser and printer |
| `src/ssh.rs` | SSH tunnels and host key checks |
| `src/ddl.rs` | SQL for structure changes and table management |
| `src/export.rs` | CSV / JSON / SQL export, CSV import |
| `src/complete.rs` | Autocomplete for the SQL editor |
| `src/history.rs` | Query history and saved queries |
| `src/secret.rs` | Encryption of stored passwords and keys |
| `src/backup/dump.rs` | Writing backups: SQL scripts, pg_dump, mysqldump, SQLite copies |
| `src/backup/restore.rs` | Detecting and restoring backup files |
| `src/backup/storage.rs` | Destinations: local folder, S3, SFTP, FTP |
| `src/backup/jobs.rs` | Backup jobs, schedules, the run log and the scheduler |
| `src/backup/service.rs` | Installing the background service on Linux, macOS and Windows |
| `src/params.rs` | Query parameters: finds `:name` in a statement and writes the values in |
| `src/plugins.rs` | Plugins: manifests, the Rhai sandbox and its helper functions, calling actions, formatters and exporters |
| `plugins/` | The built-in plugins, compiled into the app |
| `examples/plugins/starter/` | An example plugin with one of each kind |
| `PLUGINS.md` | How to write a plugin |
| `src/app/` | The GUI: welcome screen, workspace, table and query tabs |
| `src/app/redis_ws.rs`, `src/app/mongo_ws.rs` | The Redis and MongoDB workspaces |
| `src/app/theme.rs` | Light and dark palettes, fonts, and the shared widgets (segmented control, toolbar buttons, sidebar rows, dialogs) |
| `src/app/plugins_ui.rs` | The Plugins page and the plugin registry the GUI shares |
| `src/app/about.rs` | The About window: author, license, terms and privacy, acknowledgements (F1) |
| `src/app/icons.rs` | The line icons, drawn with vector strokes (no icon font or emoji) |
| `assets/fonts/` | Inter and JetBrains Mono, embedded in the binary |
| `assets/icon/` | The app icon and logo |
| `assets/engines/` | The database icons (SVG), with their sources and licence |
| `docs/screenshots/` | The screenshots in this README (2× PNG, taken from a demo setup) |
| `LICENSE`, `TERMS.md`, `THIRD_PARTY_NOTICES.md` | The MIT License, the terms of use and privacy notes, and the third-party licences (all shown in the About window) |
| `site/`, `scripts/build_site.py` | The website (GitHub Pages): `python3 scripts/build_site.py` builds it into `_site/`, and `.github/workflows/pages.yml` publishes it when `main` changes |
| `scripts/third_party_notices.py` | Regenerates `THIRD_PARTY_NOTICES.md` from `cargo metadata` |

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
server's own text form (dates, numerics, JSON, arrays, …). DuckDB queries
are wrapped in `SELECT COLUMNS(*)::VARCHAR FROM (…)` to the same effect. Edits are written
back as quoted literals, which the server converts to the column type. The SQL
in the review window is exactly what runs. Binary values are shown as hex.

## About, license and terms

- **Author:** [ptkrisnaanggara](https://github.com/ptkrisnaanggara).
- **License:** [MIT](LICENSE). You may use, copy, change and share
  TableRustin, including for commercial work, as long as the copyright
  notice is kept. It comes with no warranty.
- **Terms of use and privacy:** [TERMS.md](TERMS.md). In short: no account,
  no telemetry; TableRustin connects only to the databases, SSH hosts and
  backup destinations you set up, and stores its settings (with encrypted
  passwords) on your own computer. You are responsible for the changes you
  make to your databases and for testing your backups.
- **Third-party software:** [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
  lists the fonts, icons and every Rust crate with its licence. Regenerate it
  after changing dependencies with `python3 scripts/third_party_notices.py`.
- **Trademarks:** database names and logos belong to their owners.
  TableRustin is an independent project and is not affiliated with or
  endorsed by them.

All of this is also in the app: click *About TableRustin* under the version
on the welcome screen, click the app icon, or press F1.

![The About window: TableRustin's version, author ptkrisnaanggara, MIT License, links to the source, releases and issues, and the privacy and trademark notes](docs/screenshots/about.png)
