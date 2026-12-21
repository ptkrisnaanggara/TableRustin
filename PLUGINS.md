# Writing TableRustin plugins

A plugin is a folder with two files:

```
my-plugin/
├── plugin.toml   what the plugin adds, and its name
└── main.rhai     the functions that do the work
```

Scripts are written in [Rhai](https://rhai.rs), a small scripting language
with syntax close to JavaScript and Rust. The
[Rhai book](https://rhai.rs/book/) covers the language. This guide covers
what TableRustin gives a script and what it expects back.

A plugin can add four kinds of things:

| Kind | Where it shows up | What the function gets | What it returns |
|---|---|---|---|
| Action | The grid's right-click menu, under **Plugin Actions** | `ctx`: the table, its rows and the selected cell | Text to copy, SQL to open, or changes to stage |
| Formatter | A column header's right-click menu, under **Display as** | The cell's text | The text to show, or `()` |
| Export format | The **Export** dialog's Format list | `ctx`: the table and every row to export | The whole file, as text |
| Snippet | Autocomplete in the SQL editor, and the **Snippets** menu | Nothing (plain text in `plugin.toml`) | Nothing |

[`examples/plugins/starter`](examples/plugins/starter) has one of each. Copy
it to start your own.

## Installing

On the welcome screen, open **Plugins** and click **Install from Folder…**.
TableRustin checks the manifest and compiles the script first, then copies
the folder into your plugins folder:

| System | Plugins folder |
|---|---|
| Linux | `~/.config/tablerustin/plugins/` |
| macOS | `~/Library/Application Support/dev.TableRustin.TableRustin/plugins/` |
| Windows | `%APPDATA%\TableRustin\TableRustin\config\plugins\` |

With `TABLERUSTIN_CONFIG_DIR` set, it is `$TABLERUSTIN_CONFIG_DIR/plugins/`.

You can also put a folder there yourself and click **Reload**. While you
work on a plugin, edit the files in the plugins folder and click **Reload**
to load your changes.

A plugin that fails to load stays in the list with the error in red, and
the others keep working. The switch next to each plugin turns it off
without removing it.

## plugin.toml

```toml
id = "text-tools"            # letters, digits, '-', '_' or '.'; also the folder name
name = "Text Tools"
version = "1.0.0"
author = "Your Name"
description = "One or two sentences shown on the Plugins page."

[[action]]
title = "Make a URL Slug"    # the menu item
target = "cell"              # "cell", "row" or "table"
function = "slugify"         # a function in main.rhai

[[formatter]]
title = "Text Length"
function = "length"

[[exporter]]
title = "CSV with Semicolons"
extension = "csv"            # without the dot
function = "semicolon_csv"

[[snippet]]
trigger = "today"            # typed in the SQL editor
title = "Rows created today"
body = "SELECT *\nFROM table_name\nWHERE created_at >= CURRENT_DATE;"
```

Repeat a `[[...]]` table to add more of that kind. Every `function` must be
defined in `main.rhai`, or the plugin is not loaded. A plugin with only
snippets still needs a `main.rhai`; it can be empty.

## Actions

```rhai
fn slugify(ctx) {
    if ctx.value == () { return #{ message: "The cell is NULL." }; }
    let slug = ctx.value.to_lower();
    slug.replace(" ", "-");
    #{ edits: [#{ row: ctx.row_index, column: ctx.column_index, value: slug }] }
}
```

The target decides when an action is offered:

- `cell` and `row` actions appear when you right-click a loaded row (not a
  new one you have not committed yet).
- `table` actions appear on any cell, and work on all the loaded rows.

### What `ctx` holds

| Key | Type | Value |
|---|---|---|
| `engine` | string | `postgres`, `mysql`, `sqlite`, `duckdb`, `sqlserver`, `clickhouse` |
| `engine_name` | string | The product name, such as `PostgreSQL` |
| `table` | string | The table name |
| `schema` | string or `()` | The schema, where the database has them |
| `table_sql` | string | The table name quoted for this database, schema included |
| `columns` | array of strings | Column names, in grid order |
| `keys` | array of strings | Primary key columns; empty if the table has none |
| `rows` | array of arrays | The loaded page of rows. Each value is a string, or `()` for NULL. Your pending edits are already applied |
| `row_index` | integer | The right-clicked row, an index into `rows` (cell and row actions) |
| `column_index` | integer | The right-clicked column, an index into `columns` (cell and row actions) |
| `column` | string | That column's name (cell and row actions) |
| `value` | string or `()` | That cell's value (cell and row actions) |
| `row` | map | That row as column name → value (cell and row actions) |

Every value is text, the way the database prints it: numbers, dates and
JSON arrive as strings. Use `try_int` or `try_float` to read a number.

### What an action returns

Return a map with any of these keys:

| Key | What happens |
|---|---|
| `copy` | The text is copied to the clipboard |
| `query` | The SQL opens in a new query tab. It does **not** run until you click Run |
| `edits` | An array of `#{ row, column, value }`. Each is staged in the grid like an edit you typed. `row` is an index into `ctx.rows`, `column` a name or an index, `value` a string or `()` for NULL |
| `new_rows` | An array of maps from column name to value. Each becomes a new row in the grid. Columns you leave out get their default |
| `message` | Shown in the status bar. Without it, TableRustin says what happened |

Returning a plain string is the same as `#{ copy: ... }`. Returning `()`
does nothing.

Edits and new rows are never written straight away. They are shown in the
grid like your own changes, and only go to the database after you check
them in **Review Changes** and commit. On a read-only connection they are
refused.

## Formatters

```rhai
fn unix_time(value) {
    let n = try_int(value);
    if n == () { return (); }      // not a number: show the value as it is
    format_unix(n)
}
```

A formatter gets one cell's text, never NULL, and returns the text to show
instead. Return `()` when the formatter does not apply to that value, and
the stored value is shown. Formatted values are drawn in blue, and hovering
one shows the stored value.

A formatter changes only how the value looks in the grid. Editing,
copying and exporting still use the stored value. The choice is
remembered per table and column.

Results are cached per value, so a formatter runs once for each distinct
value, not on every frame.

## Export formats

```rhai
fn markdown(ctx) {
    let lines = ["| " + ctx.columns.join(" | ") + " |"];
    for row in ctx.rows {
        lines.push("| " + row.map(|v| if v == () { "NULL" } else { v }).join(" | ") + " |");
    }
    lines.join("\n") + "\n"
}
```

An exporter gets the same `ctx` as a table action, with every row being
exported, which can be the whole table and not only the loaded page. It
returns the whole file as a string. It runs in the background, so the
window stays responsive while it works.

## Snippets

Snippets need no code. When you type the start of a trigger in the SQL
editor, autocomplete offers it, marked `snippet`. Accepting it replaces
what you typed with the body. The **Snippets** menu in the query toolbar
lists every snippet and inserts the chosen one at the cursor.

## Functions TableRustin adds

Beyond Rhai's own functions for strings, arrays, maps and numbers:

| Function | Returns |
|---|---|
| `sql_quote(value)` | A SQL literal for the current database: `'it''s'`, `N'…'` on SQL Server, `NULL` for `()`, numbers and booleans as they are |
| `sql_ident(name)` | A quoted identifier for the current database: `"name"`, `` `name` `` or `[name]` |
| `json_string(value)` | A JSON string literal, or `null` for `()` |
| `json_pretty(text)` | The JSON object or array indented, or `()` if the text is not one |
| `base64_encode(text)` | The Base64 encoding |
| `base64_decode(text)` | The decoded text, or `()` if it is not Base64 of UTF-8 text. Standard and URL-safe alphabets, with or without padding |
| `format_unix(seconds)` | `2026-01-31 09:30:00 UTC`, or `()` if out of range |
| `format_unix_ms(millis)` | The same with milliseconds |
| `now_iso()` | The current time in UTC, `2026-01-31T09:30:00Z` |
| `try_int(text)` | The integer, or `()` if the text is not one |
| `try_float(text)` | The number, or `()` if the text is not one |
| `array.join(separator)` | The items joined into one string |
| `html_escape(text)`, `xml_escape(text)` | The text with `& < > " '` escaped |
| `csv_field(value)` | The value quoted for CSV if it needs to be; empty for `()` |
| `rand_int(low, high)` | A random integer from `low` to `high`, both included |
| `rand_pick(array)` | A random item |

Rhai's own `parse_int` and `parse_float` stop the script with an error on
bad input. `try_int` and `try_float` return `()` instead, which suits
database values better.

Many of Rhai's string methods change the string in place and return
nothing. Write `s.replace("a", "b");` on its own line, then use `s`.
`let t = s.replace(...)` leaves `t` empty.

`print` and `debug` do nothing.

## The sandbox

Scripts cannot read or write files, open network connections, start
programs, or reach the database. A script only sees what TableRustin passes
it and only acts through what it returns. Every change to data goes through
Review Changes. `eval` is turned off.

Each call is limited:

- 5 million operations, so an endless loop stops with an error instead of
  freezing the app
- 64 nested function calls
- strings up to 64 MB, arrays up to 2 million items, maps up to 100,000 keys

When a call fails, the error is shown in the status bar with the function
name and line.

Only install plugins you trust. The sandbox keeps a plugin away from your
files and the network, but a plugin can still produce misleading SQL or
edits. Read them in Review Changes before you commit, as you would your
own.

## The built-in plugins

TableRustin ships four plugins. You can turn each one off on the Plugins
page. Their source is in [`plugins/`](plugins) and makes a good set of
examples:

- **Data Tools** (`plugins/data-tools`): copy a value as a SQL literal,
  change case, trim spaces in a column, copy rows as JSON or INSERT
  statements, open an UPDATE for a row, add 10 sample rows.
- **Value Formatters** (`plugins/value-formatters`): Unix time as a date,
  Base64 decoded, pretty JSON, bytes as a size, numbers with separators,
  masked values.
- **Export Formats** (`plugins/export-formats`): Markdown, HTML, XML, TSV.
- **SQL Snippets** (`plugins/sql-snippets`): `sel`, `cnt`, `dup`, `recent`,
  `join`, `upd`, `cte`.
