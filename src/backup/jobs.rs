//! Backup jobs: what to back up, where to, and when. Also the run log and
//! the scheduler that runs due jobs, both from the app and from the
//! background service (`tablerustin --backup-service`).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use super::dump::{backup_to_file, current_database, BackupFormat};
use super::storage::{DestKind, Destination};
use crate::config::{ConnectionConfig, ConnectionStore};
use crate::db::Database;

/// After a failed run, wait this long before trying again.
const RETRY_AFTER: chrono::Duration = chrono::Duration::minutes(15);
/// Runs kept in the log.
const LOG_LIMIT: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "every")]
pub enum Schedule {
    /// Only when started by hand.
    Manual,
    Hourly {
        hours: u32,
    },
    Daily {
        hour: u32,
        minute: u32,
    },
    /// `weekday` counts from Monday = 0.
    Weekly {
        weekday: u32,
        hour: u32,
        minute: u32,
    },
}

pub const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

impl Schedule {
    pub fn describe(&self) -> String {
        match *self {
            Schedule::Manual => "Manually".into(),
            Schedule::Hourly { hours: 1 } => "Every hour".into(),
            Schedule::Hourly { hours } => format!("Every {hours} hours"),
            Schedule::Daily { hour, minute } => format!("Daily at {hour:02}:{minute:02}"),
            Schedule::Weekly {
                weekday,
                hour,
                minute,
            } => format!(
                "{}s at {hour:02}:{minute:02}",
                WEEKDAYS[weekday as usize % 7]
            ),
        }
    }

    /// The latest scheduled moment at or before `now`.
    fn last_slot(&self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        let at = |date: chrono::NaiveDate, hour: u32, minute: u32| {
            let t = NaiveTime::from_hms_opt(hour.min(23), minute.min(59), 0)?;
            Local.from_local_datetime(&date.and_time(t)).earliest()
        };
        match *self {
            Schedule::Manual | Schedule::Hourly { .. } => None,
            Schedule::Daily { hour, minute } => {
                let today = at(now.date_naive(), hour, minute)?;
                if today <= now {
                    Some(today)
                } else {
                    at(now.date_naive().pred_opt()?, hour, minute)
                }
            }
            Schedule::Weekly {
                weekday,
                hour,
                minute,
            } => {
                let back = (now.weekday().num_days_from_monday() + 7 - weekday % 7) % 7;
                let date = now.date_naive() - chrono::Days::new(back as u64);
                let slot = at(date, hour, minute)?;
                if slot <= now {
                    Some(slot)
                } else {
                    at(date - chrono::Days::new(7), hour, minute)
                }
            }
        }
    }

    /// The first scheduled moment after `now`.
    fn next_slot(&self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        let step = match self {
            Schedule::Daily { .. } => chrono::Days::new(1),
            Schedule::Weekly { .. } => chrono::Days::new(7),
            _ => return None,
        };
        let last = self.last_slot(now)?;
        let naive = last.naive_local().checked_add_days(step)?;
        Local.from_local_datetime(&naive).earliest()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Notify {
    #[default]
    Always,
    FailuresOnly,
    Never,
}

impl Notify {
    pub const ALL: [Notify; 3] = [Notify::Always, Notify::FailuresOnly, Notify::Never];
    pub fn label(self) -> &'static str {
        match self {
            Notify::Always => "Always",
            Notify::FailuresOnly => "On failure",
            Notify::Never => "Never",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BackupJob {
    pub id: String,
    pub name: String,
    pub connection_id: String,
    /// Empty: the connection's own database.
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub format: BackupFormat,
    pub destination: Destination,
    pub schedule: Schedule,
    /// How many backups to keep at the destination; 0 keeps all.
    pub keep: u32,
    pub enabled: bool,
    #[serde(default)]
    pub notify: Notify,
    pub created: DateTime<Utc>,
}

impl BackupJob {
    pub fn new(connection_id: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            connection_id: connection_id.to_string(),
            database: String::new(),
            format: BackupFormat::Sql,
            destination: DestKind::Local.default_destination(),
            schedule: Schedule::Daily { hour: 2, minute: 0 },
            keep: 14,
            enabled: true,
            notify: Notify::Always,
            created: Utc::now(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Name is required.".into());
        }
        if self.connection_id.is_empty() {
            return Err("Choose a connection.".into());
        }
        if let Schedule::Hourly { hours } = self.schedule {
            if hours == 0 {
                return Err("Run at least every 1 hour.".into());
            }
        }
        self.destination.validate()
    }

    /// File names start with this. Another job's may too: "Shop" and
    /// "Shop prod".
    pub fn file_prefix(&self) -> String {
        format!("{}-", slug(&self.name))
    }

    /// What marks a file as this job's own.
    fn mark(&self) -> String {
        let id: String = self
            .id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        id[id.len().saturating_sub(8)..].to_ascii_lowercase()
    }

    /// The name of a backup of `database` made at `at`.
    fn file_name(&self, database: &str, at: DateTime<Local>, extension: &str) -> String {
        format!(
            "{}{}-{}-{}.{extension}",
            self.file_prefix(),
            slug(database),
            at.format("%Y%m%d-%H%M%S"),
            self.mark()
        )
    }

    /// The time in the name of a file, if this job made it. Names from
    /// before 0.3.2 carry no mark: those count only when they are among
    /// `logged`, the files this job is known to have made.
    fn made(&self, name: &str, logged: &HashSet<String>) -> Option<String> {
        let stem = name.split('.').next()?.strip_prefix(&self.file_prefix())?;
        let (rest, last) = stem.rsplit_once('-')?;
        let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
        let (date, time) = if digits(last, 6) && logged.contains(name) {
            (rest.rsplit('-').next()?, last)
        } else if last == self.mark() {
            let (rest, time) = rest.rsplit_once('-')?;
            (rest.rsplit('-').next()?, time)
        } else {
            return None;
        };
        (digits(date, 8) && digits(time, 6)).then(|| format!("{date}{time}"))
    }
}

/// Lower-case letters, digits and dashes.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "backup".into()
    } else {
        out
    }
}

/// When a job last ran.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JobState {
    pub last_attempt: Option<DateTime<Utc>>,
    pub last_success: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

/// One run of a job, for the activity list.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunRecord {
    pub job_id: String,
    pub job_name: String,
    pub started: DateTime<Utc>,
    pub finished: DateTime<Utc>,
    pub ok: bool,
    /// The error, or a summary such as "12 tables, 3,400 rows".
    pub message: String,
    /// The backup's file name at the destination.
    pub file: Option<String>,
    /// Where it ended up, for display.
    pub location: Option<String>,
    pub bytes: u64,
    /// Started by the schedule rather than by hand.
    pub scheduled: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct LogFile {
    state: HashMap<String, JobState>,
    runs: Vec<RunRecord>,
}

/// Where the job list and log live: next to `connections.json`.
pub fn config_dir() -> PathBuf {
    ConnectionStore::default_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The saved backup jobs.
pub struct JobStore {
    path: PathBuf,
    pub jobs: Vec<BackupJob>,
}

impl JobStore {
    pub fn default_path() -> PathBuf {
        config_dir().join("backups.json")
    }

    pub fn load_default() -> Result<Self> {
        Self::load(Self::default_path())
    }

    pub fn load(path: PathBuf) -> Result<Self> {
        let jobs = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("could not parse {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        Ok(Self { path, jobs })
    }

    pub fn empty(path: PathBuf) -> Self {
        Self {
            path,
            jobs: Vec::new(),
        }
    }

    pub fn save(&self) -> Result<()> {
        write_private(&self.path, &serde_json::to_string_pretty(&self.jobs)?)
    }

    pub fn upsert(&mut self, job: BackupJob) {
        match self.jobs.iter_mut().find(|j| j.id == job.id) {
            Some(existing) => *existing = job,
            None => self.jobs.push(job),
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.jobs.retain(|j| j.id != id);
    }

    pub fn get(&self, id: &str) -> Option<&BackupJob> {
        self.jobs.iter().find(|j| j.id == id)
    }
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The run log, shared between the app and the background service.
/// Every change is a locked read-modify-write of `backup_log.json`.
pub struct RunLog {
    path: PathBuf,
}

impl RunLog {
    pub fn default_log() -> Self {
        Self {
            path: config_dir().join("backup_log.json"),
        }
    }

    pub fn at(dir: &Path) -> Self {
        Self {
            path: dir.join("backup_log.json"),
        }
    }

    fn read(&self) -> LogFile {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn update(&self, f: impl FnOnce(&mut LogFile)) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let lock = File::create(self.path.with_extension("lock"))?;
        lock.lock()?;
        let mut log = self.read();
        f(&mut log);
        let result = write_private(&self.path, &serde_json::to_string_pretty(&log)?);
        let _ = lock.unlock();
        result
    }

    pub fn state(&self) -> HashMap<String, JobState> {
        self.read().state
    }

    /// Most recent first.
    pub fn runs(&self) -> Vec<RunRecord> {
        let mut runs = self.read().runs;
        runs.reverse();
        runs
    }

    pub fn record_attempt(&self, job_id: &str, at: DateTime<Utc>) -> Result<()> {
        self.update(|log| {
            log.state
                .entry(job_id.to_string())
                .or_default()
                .last_attempt = Some(at);
        })
    }

    pub fn record(&self, run: &RunRecord) -> Result<()> {
        self.update(|log| {
            let s = log.state.entry(run.job_id.clone()).or_default();
            s.last_attempt = Some(run.started);
            if run.ok {
                s.last_success = Some(run.started);
                s.last_error = None;
            } else {
                s.last_error = Some(run.message.clone());
            }
            log.runs.push(run.clone());
            let extra = log.runs.len().saturating_sub(LOG_LIMIT);
            log.runs.drain(..extra);
        })
    }

    pub fn forget(&self, job_id: &str) -> Result<()> {
        self.update(|log| {
            log.state.remove(job_id);
        })
    }
}

/// Whether a job should run now.
pub fn is_due(job: &BackupJob, state: Option<&JobState>, now: DateTime<Utc>) -> bool {
    if !job.enabled || job.schedule == Schedule::Manual {
        return false;
    }
    let state = state.cloned().unwrap_or_default();
    // A recent failure waits a little before the next try.
    if let (Some(attempt), true) = (state.last_attempt, state.last_error.is_some()) {
        if state.last_success.is_none_or(|s| s < attempt) && now - attempt < RETRY_AFTER {
            return false;
        }
    }
    let base = state.last_success.unwrap_or(job.created);
    match job.schedule {
        Schedule::Manual => false,
        Schedule::Hourly { hours } => {
            state.last_success.is_none()
                || now - base >= chrono::Duration::hours(hours.max(1) as i64)
        }
        s => s
            .last_slot(now.with_timezone(&Local))
            .is_some_and(|slot| base < slot.with_timezone(&Utc)),
    }
}

/// When the job will next run, for display. `None` for manual jobs.
pub fn next_run(
    job: &BackupJob,
    state: Option<&JobState>,
    now: DateTime<Utc>,
) -> Option<DateTime<Local>> {
    if !job.enabled {
        return None;
    }
    if is_due(job, state, now) {
        return Some(now.with_timezone(&Local));
    }
    let state = state.cloned().unwrap_or_default();
    if let (Some(attempt), Some(_)) = (state.last_attempt, &state.last_error) {
        if state.last_success.is_none_or(|s| s < attempt) && now - attempt < RETRY_AFTER {
            return Some((attempt + RETRY_AFTER).with_timezone(&Local));
        }
    }
    match job.schedule {
        Schedule::Manual => None,
        Schedule::Hourly { hours } => {
            let base = state.last_success.unwrap_or(now);
            Some((base + chrono::Duration::hours(hours.max(1) as i64)).with_timezone(&Local))
        }
        s => s.next_slot(now.with_timezone(&Local)),
    }
}

/// What a run reports back as it goes.
pub type Progress<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// Runs one job: dumps the database to a temporary file, uploads it and
/// prunes old backups. The result is also written to the run log.
pub async fn run_job(
    job: &BackupJob,
    connections: &ConnectionStore,
    log: &RunLog,
    scheduled: bool,
    progress: Progress<'_>,
) -> RunRecord {
    let started = Utc::now();
    let _ = log.record_attempt(&job.id, started);
    let mut run = RunRecord {
        job_id: job.id.clone(),
        job_name: job.name.clone(),
        started,
        finished: started,
        ok: false,
        message: String::new(),
        file: None,
        location: None,
        bytes: 0,
        scheduled,
    };
    match run_job_inner(job, connections, log, progress, &mut run).await {
        Ok(()) => run.ok = true,
        Err(e) => run.message = crate::db::error_text(&e),
    }
    run.finished = Utc::now();
    let _ = log.record(&run);
    run
}

async fn run_job_inner(
    job: &BackupJob,
    connections: &ConnectionStore,
    log: &RunLog,
    progress: Progress<'_>,
    run: &mut RunRecord,
) -> Result<()> {
    let cfg = job_connection(job, connections)?;
    progress("Connecting…");
    let db = Database::connect(&cfg).await?;
    let result = async {
        let engine = cfg.engine();
        let database = if engine.is_file_based() {
            Path::new(&cfg.database)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "database".into())
        } else if engine.is_url_based() {
            crate::config::libsql_host(&cfg.host)
                .split('.')
                .next()
                .unwrap_or("libsql")
                .to_string()
        } else {
            current_database(&db).await?
        };
        let name = job.file_name(&database, Local::now(), job.format.extension(db.kind));
        let tmp = super::restore::tempfile_in_cache(&name)?;
        progress("Backing up…");
        let stats = backup_to_file(&db, &cfg, job.format, &tmp).await;
        let stats = match stats {
            Ok(s) => s,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        progress("Uploading…");
        let uploaded = job.destination.upload(&tmp, &name).await;
        let _ = std::fs::remove_file(&tmp);
        let location = uploaded?;
        run.bytes = stats.bytes;
        run.message = stats.summary();
        run.file = Some(name);
        run.location = Some(location);
        if job.keep > 0 {
            progress("Removing old backups…");
            let logged = log
                .runs()
                .into_iter()
                .filter(|r| r.job_id == job.id)
                .filter_map(|r| r.file)
                .collect();
            prune(job, job.keep as usize, &logged).await?;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    db.close().await;
    result
}

/// Deletes this job's oldest backups beyond `keep`, and no other files.
async fn prune(job: &BackupJob, keep: usize, logged: &HashSet<String>) -> Result<()> {
    let mut files: Vec<_> = job
        .destination
        .list(&job.file_prefix())
        .await?
        .into_iter()
        .filter_map(|f| Some((job.made(&f.name, logged)?, f)))
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let extra = files.len().saturating_sub(keep);
    for (_, f) in files.iter().take(extra) {
        job.destination
            .delete(&f.name)
            .await
            .with_context(|| format!("could not delete old backup {}", f.name))?;
    }
    Ok(())
}

/// The job's connection, with its database swapped in if the job names one.
pub fn job_connection(job: &BackupJob, connections: &ConnectionStore) -> Result<ConnectionConfig> {
    let mut cfg = connections
        .get(&job.connection_id)
        .cloned()
        .ok_or_else(|| anyhow!("The connection for this backup was deleted."))?;
    if !job.database.trim().is_empty() && cfg.engine().picks_database() {
        cfg.database = job.database.trim().to_string();
    }
    Ok(cfg)
}

/// Whether the database and the destination can be reached right now.
/// Scheduled runs wait for this, so a laptop that is offline skips its
/// backup quietly and runs it once it is back online.
pub async fn reachable(job: &BackupJob, connections: &ConnectionStore) -> bool {
    let Ok(cfg) = job_connection(job, connections) else {
        // Let the run fail with a clear message.
        return true;
    };
    let mut targets: Vec<(String, u16)> = Vec::new();
    let engine = cfg.engine();
    if engine.is_url_based() {
        targets.push(host_port(&crate::libsql::http_url(&cfg.host)));
    } else if engine == crate::config::Engine::CloudflareD1 {
        targets.push(host_port(&crate::d1::api_base()));
    } else if engine == crate::config::Engine::Snowflake {
        let account = crate::config::snowflake_account(&cfg.host);
        targets.push(host_port(&crate::snowflake::api_base(&account)));
    } else if !engine.is_server() {
    } else if cfg.ssh.enabled {
        targets.push((cfg.ssh.host.clone(), cfg.ssh.port));
    } else {
        targets.push((cfg.host.clone(), cfg.port));
    }
    match &job.destination {
        Destination::Local { .. } => {}
        Destination::S3 {
            endpoint,
            region,
            bucket,
            ..
        } => {
            let (host, port) = if endpoint.trim().is_empty() {
                (format!("{bucket}.s3.{region}.amazonaws.com"), 443)
            } else {
                host_port(endpoint)
            };
            targets.push((host, port));
        }
        Destination::Sftp { ssh, .. } => targets.push((ssh.host.clone(), ssh.port)),
        Destination::Ftp { host, port, .. } => targets.push((host.clone(), *port)),
    }
    for (host, port) in targets {
        let addr = format!("{}:{port}", host.trim());
        let ok = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
            .await
            .is_ok_and(|r| r.is_ok());
        if !ok {
            return false;
        }
    }
    true
}

fn host_port(endpoint: &str) -> (String, u16) {
    let e = endpoint.trim();
    let (default, rest) = if let Some(r) = e.strip_prefix("https://") {
        (443, r)
    } else if let Some(r) = e.strip_prefix("http://") {
        (80, r)
    } else {
        (443, e)
    };
    let hostport = rest.split('/').next().unwrap_or(rest);
    match hostport.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.parse().unwrap()),
        _ => (hostport.to_string(), default),
    }
}

// ---- Scheduler ----

/// Only one process runs scheduled backups: whoever holds this lock. The
/// background service holds it while it runs; the app takes it when no
/// service is running.
pub struct SchedulerLock {
    _file: File,
}

impl SchedulerLock {
    pub fn try_acquire() -> Option<Self> {
        Self::try_acquire_in(&config_dir())
    }

    pub fn try_acquire_in(dir: &Path) -> Option<Self> {
        lock_file(dir, "backup-scheduler.lock").map(|f| Self { _file: f })
    }
}

fn lock_file(dir: &Path, name: &str) -> Option<File> {
    std::fs::create_dir_all(dir).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(name))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Held by the background service for as long as it runs, and by
/// nothing else: it tells whether a service is running, and keeps a
/// second one from starting.
const SERVICE_LOCK: &str = "backup-service.lock";

/// Whether a background service process is running.
pub fn service_running() -> bool {
    let path = config_dir().join(SERVICE_LOCK);
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

/// Runs every job that is due and reachable, one after another. Needs the
/// scheduler lock. `notify` is called with each finished run.
pub async fn run_due_jobs(
    notify: &(dyn Fn(&BackupJob, &RunRecord) + Send + Sync),
) -> Vec<RunRecord> {
    let (jobs, connections) = match (JobStore::load_default(), ConnectionStore::load_default()) {
        (Ok(j), Ok(c)) => (j, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("TableRustin backups: {}", crate::db::error_text(&e));
            return Vec::new();
        }
    };
    let log = RunLog::default_log();
    let mut done = Vec::new();
    for job in &jobs.jobs {
        let now = Utc::now();
        if !is_due(job, log.state().get(&job.id), now) {
            continue;
        }
        if !reachable(job, &connections).await {
            continue;
        }
        let run = run_job(job, &connections, &log, true, &|_| {}).await;
        notify(job, &run);
        done.push(run);
    }
    done
}

/// Shows a desktop notification for a finished run, if the job wants one.
pub fn notify_run(job: &BackupJob, run: &RunRecord) {
    let wanted = match job.notify {
        Notify::Always => true,
        Notify::FailuresOnly => !run.ok,
        Notify::Never => false,
    };
    if !wanted {
        return;
    }
    let (summary, body) = if run.ok {
        (
            format!("Backed up {}", job.name),
            format!(
                "{} · {}\n{}",
                human_bytes(run.bytes),
                run.message,
                run.location.clone().unwrap_or_default()
            ),
        )
    } else {
        (format!("Backup failed: {}", job.name), run.message.clone())
    };
    let mut n = notify_rust::Notification::new();
    n.appname("TableRustin").summary(&summary).body(&body);
    if let Some(icon) = notification_icon() {
        n.icon(&icon.display().to_string());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    n.urgency(if run.ok {
        notify_rust::Urgency::Normal
    } else {
        notify_rust::Urgency::Critical
    });
    let _ = n.show();
}

/// The app icon as a file, for notification servers that want a path.
fn notification_icon() -> Option<PathBuf> {
    if cfg!(target_os = "macos") || cfg!(windows) {
        return None;
    }
    let path = std::env::temp_dir().join("tablerustin-icon-256.png");
    if !path.exists() {
        std::fs::write(&path, include_bytes!("../../assets/icon/icon-256.png")).ok()?;
    }
    Some(path)
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// The background service: holds the scheduler lock and checks for due
/// jobs every minute. If another process (the app) holds the lock, waits
/// for it. Exits at once if another service is already running.
pub async fn run_service() -> Result<()> {
    let Some(_service) = lock_file(&config_dir(), SERVICE_LOCK) else {
        return Ok(());
    };
    let lock = loop {
        if let Some(l) = SchedulerLock::try_acquire() {
            break l;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    loop {
        run_due_jobs(&notify_run).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        // Keep the lock alive for the life of the loop.
        let _ = &lock;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(schedule: Schedule, created: DateTime<Utc>) -> BackupJob {
        BackupJob {
            schedule,
            created,
            name: "Nightly shop".into(),
            ..BackupJob::new("c1")
        }
    }

    fn local(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn daily_runs_once_per_slot() {
        let j = job(
            Schedule::Daily { hour: 2, minute: 0 },
            local(2026, 3, 9, 12, 0),
        );
        // Before the first 02:00 after creation: not due.
        assert!(!is_due(&j, None, local(2026, 3, 10, 1, 59)));
        // After it: due, also if the computer was off at 02:00.
        assert!(is_due(&j, None, local(2026, 3, 10, 2, 0)));
        assert!(is_due(&j, None, local(2026, 3, 10, 9, 30)));
        let done = JobState {
            last_attempt: Some(local(2026, 3, 10, 2, 1)),
            last_success: Some(local(2026, 3, 10, 2, 1)),
            last_error: None,
        };
        assert!(!is_due(&j, Some(&done), local(2026, 3, 10, 23, 0)));
        assert!(is_due(&j, Some(&done), local(2026, 3, 11, 2, 0)));
        assert_eq!(
            next_run(&j, Some(&done), local(2026, 3, 10, 23, 0)).unwrap(),
            local(2026, 3, 11, 2, 0).with_timezone(&Local)
        );
    }

    #[test]
    fn weekly_and_hourly() {
        // 2026-03-09 is a Monday.
        let j = job(
            Schedule::Weekly {
                weekday: 4,
                hour: 18,
                minute: 30,
            },
            local(2026, 3, 9, 8, 0),
        );
        assert!(!is_due(&j, None, local(2026, 3, 13, 18, 29)));
        assert!(is_due(&j, None, local(2026, 3, 13, 18, 30)));
        assert!(is_due(&j, None, local(2026, 3, 16, 7, 0)));
        let h = job(Schedule::Hourly { hours: 6 }, local(2026, 3, 9, 8, 0));
        assert!(is_due(&h, None, local(2026, 3, 9, 8, 0)));
        let ran = JobState {
            last_attempt: Some(local(2026, 3, 9, 8, 0)),
            last_success: Some(local(2026, 3, 9, 8, 0)),
            last_error: None,
        };
        assert!(!is_due(&h, Some(&ran), local(2026, 3, 9, 13, 59)));
        assert!(is_due(&h, Some(&ran), local(2026, 3, 9, 14, 0)));
    }

    #[test]
    fn failures_retry_after_a_pause_and_manual_never_runs() {
        let j = job(
            Schedule::Daily { hour: 2, minute: 0 },
            local(2026, 3, 9, 12, 0),
        );
        let failed = JobState {
            last_attempt: Some(local(2026, 3, 10, 2, 0)),
            last_success: None,
            last_error: Some("timeout".into()),
        };
        assert!(!is_due(&j, Some(&failed), local(2026, 3, 10, 2, 10)));
        assert!(is_due(&j, Some(&failed), local(2026, 3, 10, 2, 15)));
        let mut m = job(Schedule::Manual, local(2026, 3, 9, 12, 0));
        assert!(!is_due(&m, None, local(2027, 1, 1, 0, 0)));
        m.schedule = Schedule::Hourly { hours: 1 };
        m.enabled = false;
        assert!(!is_due(&m, None, local(2027, 1, 1, 0, 0)));
    }

    #[test]
    fn slugs_and_endpoints() {
        assert_eq!(slug("Nightly — Shop (prod)"), "nightly-shop-prod");
        assert_eq!(slug("!!!"), "backup");
        assert_eq!(
            host_port("https://s3.example.com/x"),
            ("s3.example.com".into(), 443)
        );
        assert_eq!(
            host_port("http://127.0.0.1:9000"),
            ("127.0.0.1".into(), 9000)
        );
    }

    #[test]
    fn only_a_jobs_own_files_are_its_own() {
        let mut shop = job(Schedule::Manual, local(2026, 3, 9, 8, 0));
        shop.name = "Shop".into();
        shop.id = "aaaaaaaa-0000-0000-0000-000011112222".into();
        let mut prod = shop.clone();
        prod.name = "Shop prod".into();
        prod.id = "aaaaaaaa-0000-0000-0000-000033334444".into();
        let at = local(2026, 3, 9, 8, 5).with_timezone(&Local);
        let none = HashSet::new();
        let mine = shop.file_name("db", at, "sql.gz");
        let theirs = prod.file_name("db", at, "sql.gz");
        assert!(mine.ends_with("-11112222.sql.gz"), "{mine}");
        assert!(theirs.starts_with(&shop.file_prefix()));
        assert!(shop.made(&mine, &none).is_some());
        assert_eq!(shop.made(&theirs, &none), None);
        // Two jobs of the same name are told apart as well.
        prod.name = "Shop".into();
        assert_eq!(shop.made(&prod.file_name("db", at, "sql.gz"), &none), None);
        // Older names: only what the log says this job made.
        let old = "shop-db-20250102-030405.sql.gz";
        assert_eq!(shop.made(old, &none), None);
        let logged = HashSet::from([old.to_string()]);
        assert_eq!(shop.made(old, &logged).as_deref(), Some("20250102030405"));
        assert_eq!(shop.made("shop-notes.txt", &none), None);
    }

    #[test]
    fn log_keeps_state_and_runs() {
        let dir = tempfile::tempdir().unwrap();
        let log = RunLog::at(dir.path());
        let mut run = RunRecord {
            job_id: "j".into(),
            job_name: "J".into(),
            started: Utc::now(),
            finished: Utc::now(),
            ok: false,
            message: "boom".into(),
            file: None,
            location: None,
            bytes: 0,
            scheduled: true,
        };
        log.record(&run).unwrap();
        assert_eq!(log.state()["j"].last_error.as_deref(), Some("boom"));
        run.ok = true;
        log.record(&run).unwrap();
        assert!(log.state()["j"].last_error.is_none());
        assert_eq!(log.runs().len(), 2);
        assert!(log.runs()[0].ok, "most recent first");
        // Two locks in one directory: the second fails.
        let a = SchedulerLock::try_acquire_in(dir.path());
        assert!(a.is_some());
        assert!(SchedulerLock::try_acquire_in(dir.path()).is_none());
        drop(a);
        assert!(SchedulerLock::try_acquire_in(dir.path()).is_some());
    }
}
