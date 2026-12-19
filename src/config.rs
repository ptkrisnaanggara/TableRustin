//! Saved connections and where they are stored.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DbKind {
    Postgres,
    MySql,
    Sqlite,
}

impl DbKind {
    pub const ALL: [DbKind; 3] = [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite];

    pub fn label(self) -> &'static str {
        match self {
            DbKind::Postgres => "PostgreSQL",
            DbKind::MySql => "MySQL / MariaDB",
            DbKind::Sqlite => "SQLite",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            DbKind::Postgres => "Pg",
            DbKind::MySql => "My",
            DbKind::Sqlite => "Lt",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            DbKind::Postgres => 5432,
            DbKind::MySql => 3306,
            DbKind::Sqlite => 0,
        }
    }

    pub fn is_file_based(self) -> bool {
        matches!(self, DbKind::Sqlite)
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(with = "crate::secret::serde_secret")]
    pub password: String,
    /// Database name, or the file path for SQLite.
    pub database: String,
    pub tag: Tag,
    pub safe_mode: SafeMode,
    /// Optional SSH tunnel to reach the server (not used for SQLite).
    pub ssh: crate::ssh::SshConfig,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self::new(DbKind::Postgres)
    }
}

impl ConnectionConfig {
    pub fn new(kind: DbKind) -> Self {
        let (user, database) = match kind {
            DbKind::Postgres => ("postgres", "postgres"),
            DbKind::MySql => ("root", ""),
            DbKind::Sqlite => ("", ""),
        };
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            kind,
            host: if kind.is_file_based() {
                String::new()
            } else {
                "127.0.0.1".into()
            },
            port: kind.default_port(),
            user: user.into(),
            password: String::new(),
            database: database.into(),
            tag: Tag::Local,
            safe_mode: SafeMode::Off,
            ssh: crate::ssh::SshConfig::default(),
        }
    }

    /// The name shown in lists: the saved name, else something derived.
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_string();
        }
        match self.kind {
            DbKind::Sqlite => Path::new(&self.database)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| "SQLite".into()),
            _ => format!("{}@{}", self.user, self.host),
        }
    }

    /// One line describing where the connection points.
    pub fn summary(&self) -> String {
        let base = match self.kind {
            DbKind::Sqlite => return self.database.clone(),
            _ if self.database.is_empty() => format!("{}:{}", self.host, self.port),
            _ => format!("{}:{}/{}", self.host, self.port, self.database),
        };
        if self.ssh.enabled {
            format!("{base} via SSH {}@{}", self.ssh.user, self.ssh.host)
        } else {
            base
        }
    }

    /// Checks the fields that must be filled in before connecting.
    pub fn validate(&self) -> Result<(), String> {
        match self.kind {
            DbKind::Sqlite if self.database.trim().is_empty() => {
                Err("Choose a database file.".into())
            }
            DbKind::Sqlite => Ok(()),
            _ if self.host.trim().is_empty() => Err("Host is required.".into()),
            _ if self.port == 0 => Err("Port is required.".into()),
            _ => self.ssh.validate(),
        }
    }
}

/// The list of saved connections, kept as JSON on disk.
pub struct ConnectionStore {
    path: PathBuf,
    pub connections: Vec<ConnectionConfig>,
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
        Ok(Self { path, connections })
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
        Ok(())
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
}
