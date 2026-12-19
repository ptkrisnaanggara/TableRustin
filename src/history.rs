//! Query history and saved queries, kept in `queries.json` next to the
//! connections file.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// How many history entries are kept.
pub const HISTORY_LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub sql: String,
    /// Name of the connection the query ran on.
    pub connection: String,
    /// Local time, `YYYY-MM-DD HH:MM:SS`.
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedQuery {
    pub name: String,
    pub sql: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    history: Vec<HistoryEntry>,
    saved: Vec<SavedQuery>,
}

pub struct QueryLog {
    path: PathBuf,
    data: Data,
}

impl QueryLog {
    pub fn default_path() -> PathBuf {
        crate::config::ConnectionStore::default_path().with_file_name("queries.json")
    }

    /// Loads the log; a missing or unreadable file gives an empty log.
    pub fn load(path: PathBuf) -> Self {
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.data)?)
            .with_context(|| format!("could not write {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Newest first.
    pub fn history(&self) -> &[HistoryEntry] {
        &self.data.history
    }

    pub fn saved(&self) -> &[SavedQuery] {
        &self.data.saved
    }

    /// Records a query that ran. Running the same text again moves it to the top.
    pub fn record(&mut self, sql: &str, connection: &str) {
        let sql = sql.trim();
        if sql.is_empty() {
            return;
        }
        self.data
            .history
            .retain(|e| !(e.sql == sql && e.connection == connection));
        self.data.history.insert(
            0,
            HistoryEntry {
                sql: sql.to_string(),
                connection: connection.to_string(),
                at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            },
        );
        self.data.history.truncate(HISTORY_LIMIT);
    }

    pub fn clear_history(&mut self) {
        self.data.history.clear();
    }

    /// Saves a query under `name`, replacing one with the same name.
    pub fn save_query(&mut self, name: &str, sql: &str) {
        let name = name.trim().to_string();
        match self.data.saved.iter_mut().find(|q| q.name == name) {
            Some(q) => q.sql = sql.to_string(),
            None => self.data.saved.push(SavedQuery {
                name,
                sql: sql.to_string(),
            }),
        }
        self.data.saved.sort_by_key(|q| q.name.to_lowercase());
    }

    pub fn delete_saved(&mut self, name: &str) {
        self.data.saved.retain(|q| q.name != name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_save_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queries.json");
        let mut log = QueryLog::load(path.clone());
        log.record("SELECT 1", "local");
        log.record("SELECT 2", "local");
        log.record(" SELECT 1 ", "local");
        log.record("   ", "local");
        assert_eq!(log.history().len(), 2);
        assert_eq!(log.history()[0].sql, "SELECT 1");
        log.save_query("b", "SELECT 'b'");
        log.save_query("a", "SELECT 'a'");
        log.save_query("b", "SELECT 'b2'");
        log.save().unwrap();

        let log = QueryLog::load(path);
        assert_eq!(log.history().len(), 2);
        let names: Vec<_> = log.saved().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(log.saved()[1].sql, "SELECT 'b2'");
    }
}
