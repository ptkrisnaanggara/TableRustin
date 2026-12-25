//! Saved connections and where they are stored.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The SQL dialect a connection speaks. Several engines share one: the
/// query builders, quoting and backups follow the dialect, while the
/// [`Engine`] adds what differs between products on the same wire protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DbKind {
    Postgres,
    MySql,
    Sqlite,
    DuckDb,
    MsSql,
    ClickHouse,
    Snowflake,
    /// Not SQL: a key-value store with its own workspace.
    Redis,
    /// Not SQL: documents in collections, with its own workspace.
    MongoDb,
}

impl DbKind {
    pub fn label(self) -> &'static str {
        match self {
            DbKind::Postgres => "PostgreSQL",
            DbKind::MySql => "MySQL",
            DbKind::Sqlite => "SQLite",
            DbKind::DuckDb => "DuckDB",
            DbKind::MsSql => "SQL Server",
            DbKind::ClickHouse => "ClickHouse",
            DbKind::Snowflake => "Snowflake",
            DbKind::Redis => "Redis",
            DbKind::MongoDb => "MongoDB",
        }
    }

    /// Whether the connection speaks SQL (tables, the SQL editor, backups).
    pub fn is_sql(self) -> bool {
        !matches!(self, DbKind::Redis | DbKind::MongoDb)
    }
}

/// The product a connection points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Engine {
    Postgres,
    Redshift,
    CockroachDb,
    Greenplum,
    MySql,
    MariaDb,
    SingleStore,
    Sqlite,
    LibSql,
    CloudflareD1,
    DuckDb,
    SqlServer,
    ClickHouse,
    Snowflake,
    Redis,
    MongoDb,
}

impl Engine {
    /// In the order the picker shows them.
    pub const ALL: [Engine; 16] = [
        Engine::Postgres,
        Engine::MySql,
        Engine::MariaDb,
        Engine::SqlServer,
        Engine::Sqlite,
        Engine::DuckDb,
        Engine::ClickHouse,
        Engine::Snowflake,
        Engine::Redis,
        Engine::MongoDb,
        Engine::LibSql,
        Engine::CloudflareD1,
        Engine::CockroachDb,
        Engine::Redshift,
        Engine::Greenplum,
        Engine::SingleStore,
    ];

    pub fn kind(self) -> DbKind {
        match self {
            Engine::Postgres | Engine::Redshift | Engine::CockroachDb | Engine::Greenplum => {
                DbKind::Postgres
            }
            Engine::MySql | Engine::MariaDb | Engine::SingleStore => DbKind::MySql,
            Engine::Sqlite | Engine::LibSql | Engine::CloudflareD1 => DbKind::Sqlite,
            Engine::DuckDb => DbKind::DuckDb,
            Engine::SqlServer => DbKind::MsSql,
            Engine::ClickHouse => DbKind::ClickHouse,
            Engine::Snowflake => DbKind::Snowflake,
            Engine::Redis => DbKind::Redis,
            Engine::MongoDb => DbKind::MongoDb,
        }
    }

    /// The engine a connection saved before engines existed stands for.
    pub fn from_kind(kind: DbKind) -> Engine {
        match kind {
            DbKind::Postgres => Engine::Postgres,
            DbKind::MySql => Engine::MySql,
            DbKind::Sqlite => Engine::Sqlite,
            DbKind::DuckDb => Engine::DuckDb,
            DbKind::MsSql => Engine::SqlServer,
            DbKind::ClickHouse => Engine::ClickHouse,
            DbKind::Snowflake => Engine::Snowflake,
            DbKind::Redis => Engine::Redis,
            DbKind::MongoDb => Engine::MongoDb,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgres => "PostgreSQL",
            Engine::Redshift => "Amazon Redshift",
            Engine::CockroachDb => "CockroachDB",
            Engine::Greenplum => "Greenplum",
            Engine::MySql => "MySQL",
            Engine::MariaDb => "MariaDB",
            Engine::SingleStore => "SingleStore",
            Engine::Sqlite => "SQLite",
            Engine::LibSql => "LibSQL",
            Engine::CloudflareD1 => "Cloudflare D1",
            Engine::DuckDb => "DuckDB",
            Engine::SqlServer => "SQL Server",
            Engine::ClickHouse => "ClickHouse",
            Engine::Snowflake => "Snowflake",
            Engine::Redis => "Redis",
            Engine::MongoDb => "MongoDB",
        }
    }

    /// Short text shown in the engine's badge.
    pub fn badge(self) -> &'static str {
        match self {
            Engine::Postgres => "Pg",
            Engine::Redshift => "Rs",
            Engine::CockroachDb => "Cr",
            Engine::Greenplum => "Gp",
            Engine::MySql => "My",
            Engine::MariaDb => "Ma",
            Engine::SingleStore => "S2",
            Engine::Sqlite => "Lt",
            Engine::LibSql => "Ls",
            Engine::CloudflareD1 => "D1",
            Engine::DuckDb => "Dk",
            Engine::SqlServer => "Ms",
            Engine::ClickHouse => "Ch",
            Engine::Snowflake => "Sf",
            Engine::Redis => "Rd",
            Engine::MongoDb => "Mg",
        }
    }

    /// Badge colour.
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Engine::Postgres => [51, 103, 145],
            Engine::Redshift => [140, 79, 255],
            Engine::CockroachDb => [97, 80, 230],
            Engine::Greenplum => [0, 140, 110],
            Engine::MySql => [0, 117, 143],
            Engine::MariaDb => [192, 118, 94],
            Engine::SingleStore => [170, 0, 255],
            Engine::Sqlite => [15, 128, 204],
            Engine::LibSql => [20, 160, 140],
            Engine::CloudflareD1 => [243, 128, 32],
            Engine::DuckDb => [214, 170, 0],
            Engine::SqlServer => [196, 44, 44],
            Engine::ClickHouse => [250, 204, 21],
            Engine::Snowflake => [41, 181, 232],
            Engine::Redis => [214, 50, 40],
            Engine::MongoDb => [0, 132, 80],
        }
    }

    /// One line under the name in the picker.
    pub fn blurb(self) -> &'static str {
        match self {
            Engine::Postgres => "Server",
            Engine::Redshift => "PostgreSQL protocol · experimental",
            Engine::CockroachDb => "PostgreSQL protocol",
            Engine::Greenplum => "PostgreSQL protocol",
            Engine::MySql => "Server",
            Engine::MariaDb => "Server",
            Engine::SingleStore => "MySQL protocol · experimental",
            Engine::Sqlite => "Local file",
            Engine::LibSql => "Turso or sqld over HTTP",
            Engine::CloudflareD1 => "Serverless SQLite",
            Engine::DuckDb => "Local file",
            Engine::SqlServer => "Server",
            Engine::ClickHouse => "HTTP interface",
            Engine::Snowflake => "Cloud data warehouse",
            Engine::Redis => "Keys and values",
            Engine::MongoDb => "Documents",
        }
    }

    /// What connecting needs, shown under the picker's grid.
    pub fn description(self) -> &'static str {
        match self {
            Engine::Redshift | Engine::SingleStore => {
                "Experimental: works over its wire protocol, but has not been tested against a live server."
            }
            Engine::CockroachDb | Engine::Greenplum => {
                "Speaks the PostgreSQL protocol. Host, port, user and password, optionally over SSH."
            }
            Engine::Sqlite | Engine::DuckDb => "Opens a database file on this computer.",
            Engine::LibSql => "A Turso database or your own sqld server, by URL and auth token.",
            Engine::CloudflareD1 => {
                "A D1 database over the Cloudflare API: account ID, database name and an API token with D1 permission."
            }
            Engine::SqlServer => {
                "SQL Server 2017 or newer, or Azure SQL, with a SQL login. Optionally over SSH."
            }
            Engine::ClickHouse => {
                "Over the HTTP interface (port 8123, or 8443 with HTTPS). Optionally over SSH."
            }
            Engine::Snowflake => {
                "Over the Snowflake SQL API: account, user, warehouse, and a programmatic access token or a key pair."
            }
            Engine::Postgres | Engine::MySql | Engine::MariaDb => {
                "Host, port, user and password, optionally over an SSH tunnel."
            }
            Engine::Redis => {
                "Redis 6 or newer, or Valkey: browse keys and run commands. Optionally TLS or SSH."
            }
            Engine::MongoDb => {
                "A host and port, or a full mongodb:// or mongodb+srv:// URI. Optionally TLS or SSH."
            }
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Engine::Postgres | Engine::Greenplum => 5432,
            Engine::Redshift => 5439,
            Engine::CockroachDb => 26257,
            Engine::MySql | Engine::MariaDb | Engine::SingleStore => 3306,
            Engine::SqlServer => 1433,
            Engine::ClickHouse => 8123,
            Engine::Redis => 6379,
            Engine::MongoDb => 27017,
            Engine::Sqlite
            | Engine::LibSql
            | Engine::CloudflareD1
            | Engine::DuckDb
            | Engine::Snowflake => 0,
        }
    }

    fn default_user_and_database(self) -> (&'static str, &'static str) {
        match self {
            Engine::Postgres => ("postgres", "postgres"),
            Engine::Greenplum => ("gpadmin", "postgres"),
            Engine::Redshift => ("awsuser", "dev"),
            Engine::CockroachDb => ("root", "defaultdb"),
            Engine::MySql | Engine::MariaDb | Engine::SingleStore => ("root", ""),
            Engine::SqlServer => ("sa", "master"),
            Engine::ClickHouse => ("default", "default"),
            Engine::Redis => ("", "0"),
            Engine::MongoDb => ("", "test"),
            Engine::Snowflake => ("", ""),
            Engine::Sqlite | Engine::LibSql | Engine::CloudflareD1 | Engine::DuckDb => ("", ""),
        }
    }

    /// The database lives in a local file named by `database`.
    pub fn is_file_based(self) -> bool {
        matches!(self, Engine::Sqlite | Engine::DuckDb)
    }

    /// Reached by URL over HTTP rather than host and port.
    pub fn is_url_based(self) -> bool {
        matches!(self, Engine::LibSql)
    }

    /// Reached through a cloud provider's HTTPS API with an account and a
    /// token, rather than a host and port.
    pub fn is_cloud_api(self) -> bool {
        matches!(self, Engine::CloudflareD1 | Engine::Snowflake)
    }

    /// Whether a connection can be pointed at another database by name,
    /// as backups and restores offer.
    pub fn picks_database(self) -> bool {
        self.is_server() || self.is_cloud_api()
    }

    /// Whether a host, port and optional SSH tunnel apply.
    pub fn is_server(self) -> bool {
        !self.is_file_based() && !self.is_url_based() && !self.is_cloud_api()
    }

    /// SQLite or DuckDB, by the file's first bytes, else its extension.
    pub fn for_file(path: &str) -> Engine {
        use std::io::Read;
        let mut head = [0u8; 16];
        let n = std::fs::File::open(path.trim())
            .and_then(|mut f| f.read(&mut head))
            .unwrap_or(0);
        if crate::duck::is_duckdb_file(&head[..n]) {
            return Engine::DuckDb;
        }
        if head[..n].starts_with(b"SQLite format 3") {
            return Engine::Sqlite;
        }
        let ext = Path::new(path.trim())
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "duckdb" | "ddb") {
            Engine::DuckDb
        } else {
            Engine::Sqlite
        }
    }

    /// Whether the engine's own backup tool (or file copy) is available.
    pub fn native_backup(self) -> bool {
        !matches!(
            self,
            Engine::Redshift
                | Engine::CockroachDb
                | Engine::LibSql
                | Engine::CloudflareD1
                | Engine::SqlServer
                | Engine::ClickHouse
                | Engine::Snowflake
                | Engine::Redis
                | Engine::MongoDb
        )
    }
}

/// An environment tag. It colours the connection everywhere it is shown,
/// so a production database is hard to mistake for a local one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Tag {
    #[default]
    Local,
    Development,
    Testing,
    Staging,
    Production,
}

impl Tag {
    pub const ALL: [Tag; 5] = [
        Tag::Local,
        Tag::Development,
        Tag::Testing,
        Tag::Staging,
        Tag::Production,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tag::Local => "Local",
            Tag::Development => "Development",
            Tag::Testing => "Testing",
            Tag::Staging => "Staging",
            Tag::Production => "Production",
        }
    }

    /// RGB colour for the tag.
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Tag::Local => [110, 168, 96],
            Tag::Development => [74, 144, 226],
            Tag::Testing => [155, 109, 214],
            Tag::Staging => [230, 160, 50],
            Tag::Production => [222, 76, 76],
        }
    }
}

/// How careful the client is with statements that change data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SafeMode {
    /// Run everything straight away.
    #[default]
    Off,
    /// Ask before running a statement from the SQL editor that writes.
    ConfirmWrites,
    /// Refuse every statement that writes, and every grid edit.
    ReadOnly,
}

impl SafeMode {
    pub const ALL: [SafeMode; 3] = [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly];

    pub fn label(self) -> &'static str {
        match self {
            SafeMode::Off => "Off",
            SafeMode::ConfirmWrites => "Confirm writes",
            SafeMode::ReadOnly => "Read-only",
        }
    }
}

/// How PostgreSQL and MySQL connections are encrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SslMode {
    /// Never encrypt.
    Disable,
    /// Encrypt if the server can, else go on without.
    #[default]
    Prefer,
    /// Encrypt or fail, without checking who the server is.
    Require,
    /// Also check that a trusted authority signed the certificate.
    VerifyCa,
    /// Also check that the certificate is for this host.
    VerifyFull,
}

impl SslMode {
    pub const ALL: [SslMode; 5] = [
        SslMode::Disable,
        SslMode::Prefer,
        SslMode::Require,
        SslMode::VerifyCa,
        SslMode::VerifyFull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SslMode::Disable => "Disable",
            SslMode::Prefer => "Prefer",
            SslMode::Require => "Require",
            SslMode::VerifyCa => "Verify CA",
            SslMode::VerifyFull => "Verify full",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            SslMode::Disable => "Never encrypted: the password and data can be read on the way.",
            SslMode::Prefer => "Encrypted if the server supports it, otherwise not.",
            SslMode::Require => "Always encrypted. The server's certificate is not checked.",
            SslMode::VerifyCa => "Always encrypted, with a certificate from a trusted authority.",
            SslMode::VerifyFull => {
                "Always encrypted, with a trusted certificate issued for this host. The safest."
            }
        }
    }

    fn is_default(&self) -> bool {
        *self == SslMode::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub kind: DbKind,
    /// The product, for engines that share a dialect. Missing in files
    /// saved before engines existed: see [`ConnectionConfig::engine`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<Engine>,
    /// Server host, or the URL for LibSQL.
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Password, or the auth token for LibSQL.
    #[serde(with = "crate::secret::serde_secret")]
    pub password: String,
    /// Database name, or the file path for SQLite and DuckDB.
    pub database: String,
    pub tag: Tag,
    pub safe_mode: SafeMode,
    /// Optional SSH tunnel to reach the server (not used for SQLite).
    pub ssh: crate::ssh::SshConfig,
    /// SQL Server: accept the server's certificate without checking it
    /// (servers that only have a self-signed one).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub trust_server_cert: bool,
    /// ClickHouse: talk HTTPS instead of HTTP. Redis and MongoDB: use TLS.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub https: bool,
    /// PostgreSQL and MySQL: whether and how to encrypt.
    #[serde(skip_serializing_if = "SslMode::is_default")]
    pub ssl_mode: SslMode,
    /// PostgreSQL and MySQL: a PEM file with the authority to trust; empty
    /// for the well-known public ones.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssl_ca: String,
    /// The group the connection is listed under; empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// Snowflake: the warehouse queries run on; empty for the user's default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub warehouse: String,
    /// Snowflake: the role to use; empty for the user's default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// Snowflake: a private key file for key-pair sign-in. When set, the
    /// password field holds the key's passphrase, if it has one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_file: String,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self::new(DbKind::Postgres)
    }
}

impl ConnectionConfig {
    pub fn new(kind: DbKind) -> Self {
        Self::for_engine(Engine::from_kind(kind))
    }

    pub fn for_engine(engine: Engine) -> Self {
        let (user, database) = engine.default_user_and_database();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            kind: engine.kind(),
            engine: Some(engine),
            host: if engine.is_server() {
                "127.0.0.1".into()
            } else {
                String::new()
            },
            port: engine.default_port(),
            user: user.into(),
            password: String::new(),
            database: database.into(),
            tag: Tag::Local,
            safe_mode: SafeMode::Off,
            ssh: crate::ssh::SshConfig::default(),
            trust_server_cert: false,
            https: false,
            ssl_mode: SslMode::default(),
            ssl_ca: String::new(),
            group: String::new(),
            warehouse: String::new(),
            role: String::new(),
            key_file: String::new(),
        }
    }

    pub fn engine(&self) -> Engine {
        self.engine
            .filter(|e| e.kind() == self.kind)
            .unwrap_or_else(|| Engine::from_kind(self.kind))
    }

    /// Switches to another engine, resetting the fields whose defaults
    /// differ, but keeping what the user typed where it still applies.
    pub fn set_engine(&mut self, engine: Engine) {
        let old = self.engine();
        if old == engine {
            return;
        }
        let fresh = Self::for_engine(engine);
        let (old_user, old_db) = old.default_user_and_database();
        if self.port == old.default_port() || !engine.is_server() {
            self.port = fresh.port;
        }
        if self.user.is_empty() || self.user == old_user {
            self.user = fresh.user;
        }
        if old.is_server() != engine.is_server()
            || old.is_file_based() != engine.is_file_based()
            || self.database == old_db
        {
            self.database = fresh.database;
        }
        if old.is_server() != engine.is_server() {
            self.host = fresh.host;
        }
        self.kind = engine.kind();
        self.engine = Some(engine);
    }

    /// The name shown in lists: the saved name, else something derived.
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_string();
        }
        let engine = self.engine();
        if engine.is_file_based() {
            Path::new(&self.database)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| engine.label().into())
        } else if engine.is_url_based() {
            libsql_host(&self.host).to_string()
        } else if engine == Engine::Snowflake {
            let account = snowflake_account(&self.host);
            match (self.user.trim(), account.is_empty()) {
                (_, true) => engine.label().into(),
                ("", false) => account,
                (user, false) => format!("{user}@{account}"),
            }
        } else if engine.is_cloud_api() {
            if self.database.trim().is_empty() {
                engine.label().into()
            } else {
                self.database.trim().to_string()
            }
        } else if is_mongo_uri(&self.host) {
            engine.label().into()
        } else if self.user.trim().is_empty() {
            self.host.trim().to_string()
        } else {
            format!("{}@{}", self.user.trim(), self.host.trim())
        }
    }

    /// One line describing where the connection points.
    pub fn summary(&self) -> String {
        let engine = self.engine();
        let base = match engine {
            _ if engine.is_file_based() => return self.database.clone(),
            _ if engine.is_url_based() => return self.host.trim().to_string(),
            Engine::CloudflareD1 if self.database.trim().is_empty() => {
                return format!("Cloudflare account {}", self.host.trim())
            }
            Engine::CloudflareD1 => {
                return format!("{} · account {}", self.database.trim(), self.host.trim())
            }
            Engine::Snowflake => {
                let mut s = format!("{}@{}", self.user.trim(), snowflake_account(&self.host));
                if !self.database.trim().is_empty() {
                    s = format!("{s}/{}", self.database.trim());
                }
                if !self.warehouse.trim().is_empty() {
                    s = format!("{s} · {}", self.warehouse.trim());
                }
                return s;
            }
            _ if self.database.is_empty() => format!("{}:{}", self.host, self.port),
            _ => format!("{}:{}/{}", self.host, self.port, self.database),
        };
        if self.ssh.enabled {
            format!("{base} via SSH {}@{}", self.ssh.user, self.ssh.host)
        } else {
            base
        }
    }

    /// Whether [`ConnectionConfig::ssl_mode`] applies to this engine.
    pub fn uses_ssl_mode(&self) -> bool {
        matches!(self.kind, DbKind::Postgres | DbKind::MySql)
    }

    /// Checks the fields that must be filled in before connecting.
    pub fn validate(&self) -> Result<(), String> {
        let engine = self.engine();
        match engine {
            _ if engine.is_file_based() && self.database.trim().is_empty() => {
                Err("Choose a database file.".into())
            }
            _ if engine.is_file_based() => Ok(()),
            _ if engine.is_url_based() && self.host.trim().is_empty() => {
                Err("URL is required.".into())
            }
            _ if engine.is_url_based() => Ok(()),
            Engine::CloudflareD1 if self.host.trim().is_empty() => {
                Err("Account ID is required.".into())
            }
            Engine::CloudflareD1 if self.password.trim().is_empty() => {
                Err("API token is required.".into())
            }
            Engine::CloudflareD1 => Ok(()),
            Engine::Snowflake if snowflake_account(&self.host).is_empty() => {
                Err("Account is required.".into())
            }
            Engine::Snowflake
                if self.key_file.trim().is_empty() && self.password.trim().is_empty() =>
            {
                Err("Enter a programmatic access token, or choose a private key file.".into())
            }
            Engine::Snowflake
                if !self.key_file.trim().is_empty() && self.user.trim().is_empty() =>
            {
                Err("User is required for key-pair sign-in.".into())
            }
            Engine::Snowflake => Ok(()),
            Engine::MongoDb if is_mongo_uri(&self.host) => {
                if self.ssh.enabled && self.host.trim().starts_with("mongodb+srv:") {
                    Err("An SSH tunnel cannot be used with a mongodb+srv:// URI: use the host and port instead.".into())
                } else {
                    self.ssh.validate()
                }
            }
            Engine::Redis if self.database.trim().parse::<u32>().is_err() => {
                Err("Database must be a number, such as 0.".into())
            }
            _ if self.host.trim().is_empty() => Err("Host is required.".into()),
            _ if self.port == 0 => Err("Port is required.".into()),
            // The tunnel's end is this computer, which no certificate names.
            _ if self.uses_ssl_mode()
                && self.ssh.enabled
                && self.ssl_mode == SslMode::VerifyFull =>
            {
                Err("Verify full cannot be used through an SSH tunnel: use Verify CA.".into())
            }
            _ => self.ssh.validate(),
        }
    }
}

/// Whether a MongoDB host field holds a whole connection string.
pub fn is_mongo_uri(host: &str) -> bool {
    let h = host.trim();
    h.starts_with("mongodb://") || h.starts_with("mongodb+srv://")
}

/// The Snowflake account identifier from what the user typed: "myorg-acct",
/// "myorg-acct.snowflakecomputing.com" or a whole https:// URL.
pub fn snowflake_account(host: &str) -> String {
    let h = host.trim();
    let h = h.split_once("://").map(|(_, r)| r).unwrap_or(h);
    let h = h.split('/').next().unwrap_or(h);
    h.strip_suffix(".snowflakecomputing.com")
        .unwrap_or(h)
        .to_string()
}

/// "libsql://db-org.turso.io/" -> "db-org.turso.io".
pub fn libsql_host(url: &str) -> &str {
    let url = url.trim();
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split('/').next().unwrap_or(rest)
}

/// The list of saved connections, kept as JSON on disk.
pub struct ConnectionStore {
    path: PathBuf,
    pub connections: Vec<ConnectionConfig>,
    /// Groups folded shut in the list, kept in `groups.json` beside the
    /// connections file.
    pub collapsed: std::collections::BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct GroupState {
    #[serde(default)]
    collapsed: std::collections::BTreeSet<String>,
}

impl ConnectionStore {
    /// `$TABLERUSTIN_CONFIG_DIR` overrides the platform config directory.
    pub fn default_path() -> PathBuf {
        if let Some(dir) = std::env::var_os("TABLERUSTIN_CONFIG_DIR") {
            return PathBuf::from(dir).join("connections.json");
        }
        directories::ProjectDirs::from("dev", "TableRustin", "TableRustin")
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
            .join("connections.json")
    }

    /// SSH host keys TableRustin has accepted, next to the connections file.
    pub fn known_hosts_path() -> PathBuf {
        Self::default_path().with_file_name("known_hosts")
    }

    pub fn load_default() -> Result<Self> {
        Self::load(Self::default_path())
    }

    /// Loads the store; a missing file is an empty store.
    pub fn load(path: PathBuf) -> Result<Self> {
        let connections = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("could not parse {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        // Only how the list looks: a missing or broken file is ignored.
        let collapsed = std::fs::read_to_string(path.with_file_name("groups.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<GroupState>(&t).ok())
            .unwrap_or_default()
            .collapsed;
        Ok(Self {
            path,
            connections,
            collapsed,
        })
    }

    /// True when the file on disk still holds a secret in plain text
    /// (written by an older version); saving it again encrypts it.
    pub fn has_plaintext_secrets(&self) -> bool {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .is_some_and(|v| crate::secret::has_plaintext(&v))
    }

    pub fn empty(path: PathBuf) -> Self {
        Self {
            path,
            connections: Vec::new(),
            collapsed: Default::default(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(&self.connections)?;
        // Write to a temporary file first so a crash cannot truncate the list.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        restrict_permissions(&tmp);
        std::fs::rename(&tmp, &self.path)?;
        let groups = self.groups();
        let state = GroupState {
            collapsed: self
                .collapsed
                .iter()
                .filter(|g| groups.contains(g))
                .cloned()
                .collect(),
        };
        std::fs::write(
            self.path.with_file_name("groups.json"),
            serde_json::to_string_pretty(&state)?,
        )?;
        Ok(())
    }

    /// The groups in use, sorted by name (ignoring case).
    pub fn groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = self
            .connections
            .iter()
            .filter(|c| !c.group.is_empty())
            .map(|c| c.group.clone())
            .collect();
        groups.sort_by_key(|g| g.to_lowercase());
        groups.dedup();
        groups
    }

    /// Renames a group, merging it into another if that name is taken.
    pub fn rename_group(&mut self, from: &str, to: &str) {
        let to = to.trim();
        for c in &mut self.connections {
            if c.group == from {
                c.group = to.to_string();
            }
        }
        if self.collapsed.remove(from) && !to.is_empty() {
            self.collapsed.insert(to.to_string());
        }
    }

    /// Moves a group's connections out of it; the connections stay.
    pub fn ungroup(&mut self, name: &str) {
        self.rename_group(name, "");
    }

    /// Inserts a new connection or replaces the one with the same id.
    pub fn upsert(&mut self, cfg: ConnectionConfig) {
        match self.connections.iter_mut().find(|c| c.id == cfg.id) {
            Some(existing) => *existing = cfg,
            None => self.connections.push(cfg),
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.connections.retain(|c| c.id != id);
    }

    pub fn get(&self, id: &str) -> Option<&ConnectionConfig> {
        self.connections.iter().find(|c| c.id == id)
    }
}

/// The file holds passwords, so keep it readable by its owner only.
#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_load_from_old_files_and_switch() {
        // Saved before engines existed: the engine follows the kind.
        let old: ConnectionConfig =
            serde_json::from_str(r#"{"kind": "MySql", "host": "db", "port": 3306}"#).unwrap();
        assert_eq!(old.engine(), Engine::MySql);
        let crdb = ConnectionConfig::for_engine(Engine::CockroachDb);
        assert_eq!(
            (crdb.kind, crdb.port, crdb.user.as_str()),
            (DbKind::Postgres, 26257, "root")
        );
        let back: ConnectionConfig =
            serde_json::from_str(&serde_json::to_string(&crdb).unwrap()).unwrap();
        assert_eq!(back.engine(), Engine::CockroachDb);

        // Switching keeps what the user typed, resets defaults.
        let mut cfg = ConnectionConfig::for_engine(Engine::Postgres);
        cfg.host = "db.internal".into();
        cfg.set_engine(Engine::Redshift);
        assert_eq!((cfg.host.as_str(), cfg.port), ("db.internal", 5439));
        cfg.set_engine(Engine::DuckDb);
        assert!(cfg.host.is_empty() && cfg.database.is_empty() && cfg.port == 0);
        assert_eq!(cfg.kind, DbKind::DuckDb);
        cfg.database = "/data/x.duckdb".into();
        assert_eq!(cfg.display_name(), "x.duckdb");
        assert!(cfg.validate().is_ok());

        let mut lib = ConnectionConfig::for_engine(Engine::LibSql);
        assert!(lib.validate().is_err());
        lib.host = "libsql://shop-me.turso.io".into();
        assert_eq!(lib.display_name(), "shop-me.turso.io");
        assert_eq!(lib.kind, DbKind::Sqlite);
        assert!(!lib.engine().is_server() && !lib.engine().is_file_based());
        assert_eq!(Engine::for_file("notes.ddb"), Engine::DuckDb);
        assert_eq!(Engine::for_file("notes.db"), Engine::Sqlite);
    }

    #[test]
    fn groups_rename_ungroup_and_remember_folding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let mut store = ConnectionStore::empty(path.clone());
        for (name, group) in [("a", "Work"), ("b", "work"), ("c", ""), ("d", "Clients")] {
            let mut c = ConnectionConfig::new(DbKind::Sqlite);
            c.name = name.into();
            c.group = group.into();
            store.upsert(c);
        }
        assert_eq!(store.groups(), ["Clients", "Work", "work"]);
        store.collapsed.insert("Work".into());
        store.collapsed.insert("Gone".into());
        store.save().unwrap();
        let loaded = ConnectionStore::load(path.clone()).unwrap();
        // Folding of groups that no longer exist is dropped.
        assert_eq!(loaded.collapsed.iter().collect::<Vec<_>>(), ["Work"]);
        assert_eq!(loaded.connections[0].group, "Work");

        let mut store = loaded;
        store.rename_group("Work", "work");
        assert_eq!(store.groups(), ["Clients", "work"]);
        assert!(store.collapsed.contains("work"));
        store.ungroup("Clients");
        assert_eq!(store.groups(), ["work"]);
        assert!(store
            .connections
            .iter()
            .any(|c| c.name == "d" && c.group.is_empty()));
        // Old files without groups still load.
        let old: ConnectionConfig = serde_json::from_str(r#"{"kind": "Sqlite"}"#).unwrap();
        assert!(old.group.is_empty());
    }

    #[test]
    fn store_round_trips_and_upserts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("connections.json");
        let mut store = ConnectionStore::load(path.clone()).unwrap();
        assert!(store.connections.is_empty());

        let mut cfg = ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = "/tmp/app.db".into();
        store.upsert(cfg.clone());
        cfg.name = "App".into();
        store.upsert(cfg.clone());
        store.save().unwrap();

        let loaded = ConnectionStore::load(path).unwrap();
        assert_eq!(loaded.connections, vec![cfg.clone()]);
        assert_eq!(loaded.get(&cfg.id).unwrap().display_name(), "App");
    }

    #[test]
    fn passwords_are_encrypted_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let mut store = ConnectionStore::empty(path.clone());
        let mut cfg = ConnectionConfig::new(DbKind::Postgres);
        cfg.password = "db-secret-1".into();
        cfg.ssh.password = "ssh-secret-2".into();
        cfg.ssh.key_passphrase = "phrase-3".into();
        store.upsert(cfg.clone());
        store.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for s in ["db-secret-1", "ssh-secret-2", "phrase-3"] {
            assert!(!text.contains(s), "{s} is stored in plain text");
        }
        assert_eq!(
            ConnectionStore::load(path.clone()).unwrap().connections,
            vec![cfg]
        );
        // Files from older versions with plain-text passwords still load.
        let legacy = text.replacen(
            text.split('"').find(|p| p.starts_with("enc:v1:")).unwrap(),
            "plain-pw",
            1,
        );
        std::fs::write(&path, legacy).unwrap();
        let loaded = ConnectionStore::load(path).unwrap();
        assert_eq!(loaded.connections[0].password, "plain-pw");
    }

    #[test]
    fn display_name_falls_back() {
        let mut cfg = ConnectionConfig::new(DbKind::Sqlite);
        cfg.database = "/data/shop.sqlite".into();
        assert_eq!(cfg.display_name(), "shop.sqlite");
        let pg = ConnectionConfig::new(DbKind::Postgres);
        assert_eq!(pg.display_name(), "postgres@127.0.0.1");
    }

    #[test]
    fn validate_requires_fields() {
        let cfg = ConnectionConfig::new(DbKind::Sqlite);
        assert!(cfg.validate().is_err());
        let mut pg = ConnectionConfig::new(DbKind::Postgres);
        assert!(pg.validate().is_ok());
        pg.host.clear();
        assert!(pg.validate().is_err());
    }

    #[test]
    fn ssl_mode_is_kept_and_old_files_still_load() {
        let mut c = ConnectionConfig::new(DbKind::Postgres);
        let text = serde_json::to_string(&c).unwrap();
        assert!(!text.contains("ssl_"), "{text}");
        let old: ConnectionConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(old.ssl_mode, SslMode::Prefer);
        c.ssl_mode = SslMode::VerifyFull;
        c.ssl_ca = "/ca.pem".into();
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<ConnectionConfig>(&text).unwrap(), c);
        assert!(c.validate().is_ok());
        c.ssh.enabled = true;
        c.ssh.host = "bastion".into();
        c.ssh.user = "me".into();
        assert!(c.validate().unwrap_err().contains("Verify CA"));
        c.ssl_mode = SslMode::VerifyCa;
        assert!(c.validate().is_ok());
    }
}
