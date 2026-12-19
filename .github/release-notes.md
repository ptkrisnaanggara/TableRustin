TableRustin is a fast, native database client written in Rust. One app for
PostgreSQL, MySQL, MariaDB, SQL Server, SQLite, DuckDB, ClickHouse, LibSQL
(Turso), CockroachDB, Redshift, Greenplum, SingleStore, Redis and MongoDB.

## Downloads

| System | File |
|---|---|
| macOS 11 or later (Apple silicon and Intel) | `TableRustin-…-macos-universal.dmg` (or `.zip`) |
| Windows 10 or 11 (64-bit) | `TableRustin-…-windows-x86_64.zip` |
| Linux x86_64 | `TableRustin-…-linux-x86_64.tar.gz` |
| Linux arm64 | `TableRustin-…-linux-aarch64.tar.gz` |

`SHA256SUMS.txt` holds the checksum of every file.

## Installing

**macOS.** Open the `.dmg` and drag TableRustin to Applications. The app is
not notarized by Apple yet, so the first time, right-click it and choose
*Open*, then *Open* again. If macOS says the app is damaged, run
`xattr -dr com.apple.quarantine /Applications/TableRustin.app` once.

**Windows.** Unzip and run `TableRustin.exe`. The app is not code-signed
yet, so SmartScreen may warn the first time: choose *More info*, then
*Run anyway*.

**Linux.** Unpack and run `./tablerustin`, or run `./install.sh` to put it
in `~/.local/bin` with a menu entry and icon. Needs a desktop with OpenGL
or Vulkan.

Native backups of PostgreSQL and MySQL use `pg_dump` and `mysqldump` when
they are installed; the built-in SQL script backup needs nothing extra.
