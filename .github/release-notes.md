TableRustin is a fast, native database client written in Rust. One app for
PostgreSQL, MySQL, MariaDB, SQL Server, SQLite, DuckDB, ClickHouse,
Snowflake, Cloudflare D1, LibSQL (Turso), CockroachDB, Redshift, Greenplum,
SingleStore, Redis and MongoDB.

## Downloads

| System | File |
|---|---|
| macOS 11 or later (Apple silicon and Intel) | `TableRustin-…-macos-universal.dmg` (or `.zip`) |
| Windows 10 or 11 (64-bit) | `TableRustin-…-windows-x86_64.zip` |
| Linux x86_64 | `TableRustin-…-linux-x86_64.tar.gz` |
| Linux arm64 | `TableRustin-…-linux-aarch64.tar.gz` |

`SHA256SUMS.txt` holds the checksum of every file.

## Installing

**macOS.** Open the `.dmg` and drag TableRustin to Applications.

If macOS says *"TableRustin" Not Opened* or *Apple could not verify…*, the
build was not notarized by Apple. Choose *Done* (not *Move to Trash*), then
either:

- open *System Settings → Privacy & Security*, scroll down to
  *"TableRustin" was blocked*, click *Open Anyway* and confirm; or
- run this once in Terminal, then open the app normally:
  `xattr -dr com.apple.quarantine /Applications/TableRustin.app`

**Windows.** Unzip and run `TableRustin.exe`. The app is not code-signed
yet, so SmartScreen may warn the first time: choose *More info*, then
*Run anyway*.

**Linux.** Unpack and run `./tablerustin`, or run `./install.sh` to put it
in `~/.local/bin` with a menu entry and icon. Needs a desktop with OpenGL
or Vulkan.

Native backups of PostgreSQL and MySQL use `pg_dump` and `mysqldump` when
they are installed; the built-in SQL script backup needs nothing extra.
