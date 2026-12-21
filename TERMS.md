# Terms of Use and Privacy

Last updated: 21 December 2026

TableRustin is a free, open-source desktop database client made by
**ptkrisnaanggara**. These terms explain what you can expect from it and
what it does with your data. By using TableRustin you accept them.

## Using TableRustin

- TableRustin is free. You may use it for personal, educational and
  commercial work, and you may copy, change and share it under the
  [MIT License](LICENSE).
- There is no account, subscription or licence key, and none of its
  features are locked.
- The source code is public at
  <https://github.com/ptkrisnaanggara/TableRustin>.

## Your responsibility

TableRustin works directly on the databases you connect it to. Changes you
commit, queries you run, tables you drop and backups you restore act on
real data.

- Check what a change will do before you apply it. *Review changes* and the
  structure editor show the exact SQL first.
- *Confirm writes* and *Read-only* modes help prevent mistakes, but they
  are not a security boundary. Use database accounts with only the rights
  you need, especially for production.
- Test that your backups can be restored. A backup that has never been
  restored is not proven.
- Plugins you install are written by their authors, not by TableRustin.
  They run in a sandbox without access to your files, the network or your
  databases, but they can still suggest wrong SQL or edits. Install only
  plugins you trust, and check what they stage in *Review changes* before
  you commit.
- You are responsible for having permission to access the databases,
  servers and storage you connect to, and for following the rules that
  apply to the data in them.

## No warranty

TableRustin is provided **as is**, without warranty of any kind. The author
is not liable for lost or damaged data, downtime or any other harm that
comes from using it, as set out in the [MIT License](LICENSE). Keep your
own backups of anything that matters.

## Privacy

TableRustin does not collect, send or sell any information about you or
your data.

- **No telemetry.** There are no analytics, crash reports, tracking or
  advertising, and the app does not check for updates by itself.
- **Network connections** go only to the places you configure: your
  database servers, SSH hosts for tunnels, and your backup destinations
  (S3-compatible storage, SFTP or FTP servers). Nothing is sent to the
  author or to any other service.
- **Stored on your computer only:** saved connections, groups, query
  history, saved queries, backup jobs, the backup log, installed plugins
  and plugin settings. They are kept in
  TableRustin's settings folder (see *Where settings are stored* in the
  README).
- **Passwords and keys** you save (database, SSH and backup destination
  credentials) are encrypted before they are written to disk. The
  encryption key is kept in your system's keychain, or in a `secret.key`
  file in the settings folder when no keychain is available.
- **Notifications** about backups are shown by your operating system on
  your own computer.
- Uninstalling the app and deleting its settings folder removes everything
  it stored.

## Trademarks

TableRustin is an independent project. It is not affiliated with, endorsed
by or sponsored by the makers of any database or service it connects to, or
of any other database client.

PostgreSQL, MySQL, MariaDB, Microsoft SQL Server, SQLite, DuckDB,
ClickHouse, Snowflake, Cloudflare, Cloudflare D1, LibSQL, Turso, CockroachDB,
Amazon Redshift, Greenplum, SingleStore, Redis, MongoDB, Amazon S3 and other
names are trademarks of
their respective owners. Their names and logos are used only to show which
database a connection uses.

## Third-party software

TableRustin is built on open-source libraries, fonts and icons, each under
its own licence. They are listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and in the app under
*About TableRustin → Acknowledgements*.

## Questions and problems

Report bugs, security issues and questions at
<https://github.com/ptkrisnaanggara/TableRustin/issues>.

## Changes to these terms

These terms may be updated with new versions of TableRustin. The current
version is always in the repository and in the app's About window, with its
date at the top.
