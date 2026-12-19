//! The Backups page of the welcome screen: backup jobs, their schedule,
//! recent runs (with Restore), and the background service.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, RichText};
use tablerustin::backup::dump::BackupFormat;
use tablerustin::backup::jobs::{
    self, human_bytes, BackupJob, JobState, JobStore, Notify, RunLog, RunRecord, Schedule, WEEKDAYS,
};
use tablerustin::backup::service::{self, ServiceStatus};
use tablerustin::backup::storage::{DestKind, Destination};
use tablerustin::config::{ConnectionStore, Engine, SafeMode};
use tablerustin::db::Database;

use super::icons::{self, Icon};
use super::{err_text, theme, Event, Worker};

/// Events of the Backups page, carried by [`Event::Backups`].
pub enum BackupEvent {
    /// A job run started from this page finished.
    Ran(RunRecord),
    /// Scheduled runs finished.
    Scheduled(Vec<RunRecord>),
    DestinationTested(Result<String, String>),
    Restored(Result<String, String>),
    Service(Result<String, String>),
}

pub struct BackupsPage {
    jobs: JobStore,
    runs: Vec<RunRecord>,
    state: HashMap<String, JobState>,
    service: ServiceStatus,
    refreshed: Option<Instant>,
    running: HashSet<String>,
    progress: Arc<Mutex<HashMap<String, String>>>,
    editor: Option<JobEditor>,
    confirm_delete: Option<String>,
    restore: Option<RestoreRun>,
    service_busy: bool,
    /// The outcome of the last action, shown under the header.
    message: Option<Result<String, String>>,
}

struct JobEditor {
    job: BackupJob,
    is_new: bool,
    testing: bool,
    test_result: Option<Result<String, String>>,
}

struct RestoreRun {
    run: RunRecord,
    destination: Destination,
    connection_id: String,
    database: String,
    confirmed: bool,
    running: bool,
    error: Option<String>,
}

impl BackupsPage {
    pub fn new() -> Self {
        let (jobs, message) = match JobStore::load_default() {
            Ok(j) => (j, None),
            Err(e) => {
                // Keep the unreadable file so a later save cannot destroy it.
                let path = JobStore::default_path();
                let _ = std::fs::copy(&path, path.with_extension("json.bak"));
                (
                    JobStore::empty(path),
                    Some(Err(format!(
                        "{} A copy was kept as backups.json.bak.",
                        err_text(e)
                    ))),
                )
            }
        };
        let mut page = Self {
            jobs,
            runs: Vec::new(),
            state: HashMap::new(),
            service: ServiceStatus {
                installed: false,
                running: false,
                detail: String::new(),
            },
            refreshed: None,
            running: HashSet::new(),
            progress: Arc::default(),
            editor: None,
            confirm_delete: None,
            restore: None,
            service_busy: false,
            message,
        };
        page.refresh();
        page
    }

    /// Re-reads the run log and the service status, which another
    /// process may have changed.
    fn refresh(&mut self) {
        let log = RunLog::default_log();
        self.runs = log.runs();
        self.state = log.state();
        self.service = service::status();
        self.refreshed = Some(Instant::now());
    }

    pub fn jobs(&self) -> &[BackupJob] {
        &self.jobs.jobs
    }

    pub fn handle_event(&mut self, event: BackupEvent) {
        match event {
            BackupEvent::Ran(run) => {
                self.running.remove(&run.job_id);
                self.progress.lock().unwrap().remove(&run.job_id);
                self.message = Some(if run.ok {
                    Ok(format!(
                        "Backed up {}: {} ({}).",
                        run.job_name,
                        run.message,
                        human_bytes(run.bytes)
                    ))
                } else {
                    Err(format!("{} failed: {}", run.job_name, run.message))
                });
                self.refresh();
            }
            BackupEvent::Scheduled(runs) => {
                if let Some(run) = runs.last() {
                    self.message = Some(if run.ok {
                        Ok(format!("Scheduled backup of {} finished.", run.job_name))
                    } else {
                        Err(format!(
                            "Scheduled backup of {} failed: {}",
                            run.job_name, run.message
                        ))
                    });
                }
                self.refresh();
            }
            BackupEvent::DestinationTested(r) => {
                if let Some(ed) = &mut self.editor {
                    ed.testing = false;
                    ed.test_result = Some(r);
                }
            }
            BackupEvent::Restored(r) => {
                if let Some(rs) = &mut self.restore {
                    rs.running = false;
                    match r {
                        Ok(msg) => {
                            self.message = Some(Ok(msg));
                            self.restore = None;
                        }
                        Err(e) => rs.error = Some(e),
                    }
                }
            }
            BackupEvent::Service(r) => {
                self.service_busy = false;
                self.message = Some(r);
                self.refresh();
            }
        }
    }

    fn save_jobs(&mut self) {
        if let Err(e) = self.jobs.save() {
            self.message = Some(Err(format!("Could not save backups: {}", err_text(e))));
        }
    }

    fn run_now(&mut self, job: &BackupJob, worker: &Worker) {
        if self.running.contains(&job.id) {
            return;
        }
        self.running.insert(job.id.clone());
        self.message = None;
        let job = job.clone();
        let progress = self.progress.clone();
        worker.spawn(async move {
            let connections = ConnectionStore::load_default()
                .unwrap_or_else(|_| ConnectionStore::empty(Default::default()));
            let id = job.id.clone();
            let report = move |s: &str| {
                progress.lock().unwrap().insert(id.clone(), s.to_string());
            };
            let run =
                jobs::run_job(&job, &connections, &RunLog::default_log(), false, &report).await;
            Event::Backups(BackupEvent::Ran(run))
        });
    }

    /// `scheduling_here`: the app itself runs scheduled backups (no
    /// background service is running).
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        worker: &Worker,
        connections: &ConnectionStore,
        scheduling_here: bool,
    ) {
        if self
            .refreshed
            .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
        {
            self.refresh();
        }
        // Keep "2 min ago" and the progress text current.
        // Also picks up runs and service changes made by other processes.
        ui.ctx()
            .request_repaint_after(Duration::from_secs(if self.running.is_empty() {
                5
            } else {
                1
            }));
        let p = theme::pal(ui);

        ui.horizontal(|ui| {
            ui.label(theme::title("Backups", 15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::toolbar_button(
                    ui,
                    Some(Icon::Plus),
                    "New Backup",
                    !connections.connections.is_empty(),
                )
                .on_hover_text("Back up a connection on a schedule")
                .clicked()
                {
                    let first = connections
                        .connections
                        .first()
                        .map(|c| c.id.clone())
                        .unwrap_or_default();
                    let mut job = BackupJob::new(&first);
                    job.name = connections
                        .connections
                        .first()
                        .map(|c| c.display_name())
                        .unwrap_or_default();
                    self.editor = Some(JobEditor {
                        job,
                        is_new: true,
                        testing: false,
                        test_result: None,
                    });
                }
            });
        });
        ui.add_space(10.0);
        if let Some(m) = &self.message {
            match m {
                Ok(t) => theme::status_label(ui, t, true),
                Err(e) => theme::status_label(ui, e, false),
            }
            ui.add_space(6.0);
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.service_card(ui, worker, scheduling_here);
                ui.add_space(18.0);
                theme::section_title(ui, "Jobs");
                ui.add_space(4.0);
                if self.jobs.jobs.is_empty() {
                    theme::card(ui, |ui| {
                        ui.add_space(14.0);
                        ui.vertical_centered(|ui| {
                            let (r, _) =
                                ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                            icons::paint(ui.painter(), r, Icon::Download, p.tertiary);
                            ui.add_space(8.0);
                            ui.label(theme::title("No Backups Yet", 14.0).color(p.secondary));
                            ui.label(
                                RichText::new(
                                    "Create one to back up a connection to this computer, S3, SFTP or FTP.",
                                )
                                .color(p.tertiary),
                            );
                        });
                        ui.add_space(14.0);
                    });
                } else {
                    let jobs = self.jobs.jobs.clone();
                    theme::card(ui, |ui| {
                        for (i, job) in jobs.iter().enumerate() {
                            if i > 0 {
                                separator(ui);
                            }
                            self.job_row(ui, job, connections, worker);
                        }
                    });
                }
                ui.add_space(18.0);
                theme::section_title(ui, "Recent Activity");
                ui.add_space(4.0);
                self.activity(ui, connections);
            });

        self.editor_ui(ui.ctx(), worker, connections);
        self.confirm_delete_ui(ui.ctx());
        self.restore_ui(ui.ctx(), worker, connections);
    }

    fn service_card(&mut self, ui: &mut egui::Ui, worker: &Worker, scheduling_here: bool) {
        let p = theme::pal(ui);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                let running = self.service.running;
                let (color, head, body) = if running {
                    (
                        p.green,
                        "Background service is running",
                        "Scheduled backups run even when TableRustin is closed, as soon as the computer is online.",
                    )
                } else if self.service.installed {
                    (
                        p.orange,
                        "Background service is installed but not running",
                        "It starts again when you next sign in.",
                    )
                } else if scheduling_here {
                    (
                        p.orange,
                        "Backups run only while TableRustin is open",
                        "Install the background service to run them when the app is closed.",
                    )
                } else {
                    (p.tertiary, "Background service is off", "Scheduled backups will not run.")
                };
                theme::dot(ui, color, 4.5);
                ui.vertical(|ui| {
                    ui.label(RichText::new(head).font(egui::FontId::new(13.0, theme::semibold())));
                    ui.label(RichText::new(body).size(11.5).color(p.secondary));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.service_busy {
                        ui.spinner();
                    } else if self.service.installed {
                        if theme::button(ui, "Uninstall", true)
                            .on_hover_text(self.service.detail.as_str())
                            .clicked()
                        {
                            self.service_busy = true;
                            worker.spawn(async {
                                let r = tokio::task::spawn_blocking(service::uninstall)
                                    .await
                                    .map_err(anyhow::Error::from)
                                    .and_then(|r| r)
                                    .map_err(err_text);
                                Event::Backups(BackupEvent::Service(r))
                            });
                        }
                    } else if theme::primary_button(ui, "Install", true)
                        .on_hover_text("Start the backup service with your computer")
                        .clicked()
                    {
                        self.service_busy = true;
                        worker.spawn(async {
                            let r = tokio::task::spawn_blocking(service::install)
                                .await
                                .map_err(anyhow::Error::from)
                                .and_then(|r| r)
                                .map_err(err_text);
                            Event::Backups(BackupEvent::Service(r))
                        });
                    }
                });
            });
        });
    }

    fn job_row(
        &mut self,
        ui: &mut egui::Ui,
        job: &BackupJob,
        connections: &ConnectionStore,
        worker: &Worker,
    ) {
        let p = theme::pal(ui);
        let cfg = connections.get(&job.connection_id);
        let now = Utc::now();
        let state_owned = self.state.get(&job.id).cloned();
        let state = state_owned.as_ref();
        ui.horizontal(|ui| {
            ui.set_min_height(46.0);
            // Badge in the connection's tag colour.
            let (badge, _) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
            let color = cfg.map(|c| theme::tag_color(c.tag)).unwrap_or(p.tertiary);
            ui.painter()
                .rect_filled(badge, egui::CornerRadius::same(7), color);
            icons::paint(
                ui.painter(),
                badge.shrink(7.0),
                Icon::Download,
                egui::Color32::WHITE,
            );
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&job.name).font(egui::FontId::new(13.5, theme::semibold())),
                    );
                    if !job.enabled {
                        ui.label(RichText::new("Paused").size(11.0).color(p.tertiary));
                    }
                });
                let conn = cfg
                    .map(|c| {
                        if job.database.trim().is_empty() {
                            c.display_name()
                        } else {
                            format!("{} / {}", c.display_name(), job.database.trim())
                        }
                    })
                    .unwrap_or_else(|| "Deleted connection".into());
                ui.label(
                    RichText::new(format!(
                        "{conn}  ·  {}  ·  {}",
                        job.schedule.describe(),
                        job.destination.summary()
                    ))
                    .size(11.5)
                    .color(p.secondary),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let more = theme::icon_button(ui, Icon::Ellipsis, "More");
                let mut edit = false;
                let mut delete = false;
                let mut toggle = false;
                egui::Popup::menu(&more).show(|ui| {
                    if ui.button("Edit…").clicked() {
                        edit = true;
                        ui.close();
                    }
                    if ui
                        .button(if job.enabled {
                            "Pause Schedule"
                        } else {
                            "Resume Schedule"
                        })
                        .clicked()
                    {
                        toggle = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(RichText::new("Delete…").color(p.red)).clicked() {
                        delete = true;
                        ui.close();
                    }
                });
                if edit {
                    self.editor = Some(JobEditor {
                        job: job.clone(),
                        is_new: false,
                        testing: false,
                        test_result: None,
                    });
                }
                if delete {
                    self.confirm_delete = Some(job.id.clone());
                }
                if toggle {
                    let mut j = job.clone();
                    j.enabled = !j.enabled;
                    self.jobs.upsert(j);
                    self.save_jobs();
                }
                if self.running.contains(&job.id) {
                    let text = self
                        .progress
                        .lock()
                        .unwrap()
                        .get(&job.id)
                        .cloned()
                        .unwrap_or_else(|| "Starting…".into());
                    ui.label(RichText::new(text).color(p.secondary));
                    ui.spinner();
                } else {
                    if theme::button(ui, "Back Up Now", cfg.is_some())
                        .on_hover_text("Run this backup now")
                        .clicked()
                    {
                        self.run_now(job, worker);
                    }
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                            let last = match state {
                                Some(JobState {
                                    last_error: Some(e),
                                    last_attempt: Some(at),
                                    ..
                                }) => Some((false, *at, e.clone())),
                                Some(JobState {
                                    last_success: Some(at),
                                    ..
                                }) => Some((true, *at, String::new())),
                                _ => None,
                            };
                            match last {
                                Some((ok, at, err)) => {
                                    let r = ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(
                                            RichText::new(if ok {
                                                format!("Backed up {}", ago(at, now))
                                            } else {
                                                format!("Failed {}", ago(at, now))
                                            })
                                            .size(11.5)
                                            .color(if ok { p.secondary } else { p.red }),
                                        );
                                        theme::dot(ui, if ok { p.green } else { p.red }, 3.0);
                                    });
                                    if !ok {
                                        r.response.on_hover_text(err);
                                    }
                                }
                                None => {
                                    ui.label(
                                        RichText::new("Never backed up")
                                            .size(11.5)
                                            .color(p.tertiary),
                                    );
                                }
                            }
                            if let Some(next) = jobs::next_run(job, state, now) {
                                let text = if next <= Local::now() + chrono::Duration::seconds(5) {
                                    "Next: waiting for the network".to_string()
                                } else {
                                    format!("Next: {}", when(next))
                                };
                                ui.label(RichText::new(text).size(11.5).color(p.tertiary));
                            }
                        });
                    });
                }
            });
        });
    }

    fn activity(&mut self, ui: &mut egui::Ui, connections: &ConnectionStore) {
        let p = theme::pal(ui);
        if self.runs.is_empty() {
            ui.label(RichText::new("Backups you run appear here.").color(p.tertiary));
            return;
        }
        let now = Utc::now();
        let runs: Vec<RunRecord> = self.runs.iter().take(30).cloned().collect();
        theme::card(ui, |ui| {
            for (i, run) in runs.iter().enumerate() {
                if i > 0 {
                    separator(ui);
                }
                ui.horizontal(|ui| {
                    ui.set_min_height(34.0);
                    theme::dot(ui, if run.ok { p.green } else { p.red }, 3.5);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&run.job_name)
                                    .font(egui::FontId::new(12.5, theme::semibold())),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{}{}",
                                    ago(run.started, now),
                                    if run.scheduled { " · scheduled" } else { "" }
                                ))
                                .size(11.5)
                                .color(p.tertiary),
                            );
                        });
                        let detail = if run.ok {
                            format!(
                                "{} · {}",
                                run.message,
                                run.location.clone().unwrap_or_default()
                            )
                        } else {
                            run.message.clone()
                        };
                        ui.add(
                            egui::Label::new(RichText::new(detail).size(11.5).color(if run.ok {
                                p.secondary
                            } else {
                                p.red
                            }))
                            .truncate(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let job = self.jobs.get(&run.job_id).cloned();
                        if let (true, Some(_), Some(job)) = (run.ok, &run.file, job) {
                            if theme::button(ui, "Restore…", true)
                                .on_hover_text("Restore this backup into a database")
                                .clicked()
                            {
                                let connection_id = if connections.get(&job.connection_id).is_some()
                                {
                                    job.connection_id.clone()
                                } else {
                                    connections
                                        .connections
                                        .first()
                                        .map(|c| c.id.clone())
                                        .unwrap_or_default()
                                };
                                self.restore = Some(RestoreRun {
                                    run: run.clone(),
                                    destination: job.destination.clone(),
                                    connection_id,
                                    database: job.database.clone(),
                                    confirmed: false,
                                    running: false,
                                    error: None,
                                });
                            }
                            ui.label(
                                RichText::new(human_bytes(run.bytes))
                                    .size(11.5)
                                    .color(p.tertiary),
                            );
                        }
                    });
                });
            }
        });
    }

    fn editor_ui(&mut self, ctx: &egui::Context, worker: &Worker, connections: &ConnectionStore) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let mut save = false;
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique("backup-job-editor")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(theme::title(
                if ed.is_new {
                    "New Backup"
                } else {
                    "Edit Backup"
                },
                15.0,
            ));
            ui.add_space(12.0);
            let job = &mut ed.job;
            let engine = connections
                .get(&job.connection_id)
                .map(|c| c.engine())
                .unwrap_or(Engine::Postgres);
            let kind = engine.kind();
            egui::Grid::new("job-grid")
                .num_columns(2)
                .min_col_width(96.0)
                .spacing([12.0, 9.0])
                .show(ui, |ui| {
                    form_label(ui, "Name");
                    ui.add(egui::TextEdit::singleline(&mut job.name).desired_width(320.0));
                    ui.end_row();

                    form_label(ui, "Connection");
                    let current = connections
                        .get(&job.connection_id)
                        .map(|c| c.display_name())
                        .unwrap_or_else(|| "Choose…".into());
                    let before = job.connection_id.clone();
                    egui::ComboBox::from_id_salt("job-connection")
                        .selected_text(current)
                        .width(320.0)
                        .show_ui(ui, |ui| {
                            for c in &connections.connections {
                                ui.selectable_value(
                                    &mut job.connection_id,
                                    c.id.clone(),
                                    c.display_name(),
                                );
                            }
                        });
                    if before != job.connection_id {
                        // Follow the connection in the name if it was never changed.
                        if let Some(old) = connections.get(&before) {
                            if job.name == old.display_name() || job.name.is_empty() {
                                job.name = connections
                                    .get(&job.connection_id)
                                    .map(|c| c.display_name())
                                    .unwrap_or_default();
                            }
                        }
                        job.database.clear();
                    }
                    ui.end_row();

                    if engine.is_server() {
                        form_label(ui, "Database");
                        ui.add(
                            egui::TextEdit::singleline(&mut job.database)
                                .hint_text("the connection's database")
                                .desired_width(320.0),
                        );
                        ui.end_row();
                    }

                    form_label(ui, "Format");
                    ui.vertical(|ui| {
                        let available = BackupFormat::available(engine);
                        if !available.contains(&job.format) {
                            job.format = BackupFormat::Sql;
                        }
                        let opts: Vec<(BackupFormat, &str)> =
                            available.iter().map(|f| (*f, f.label(kind))).collect();
                        if opts.len() > 1 {
                            theme::segmented(ui, &mut job.format, &opts);
                        } else {
                            ui.label(opts[0].1);
                        }
                        ui.label(
                            RichText::new(job.format.describe_for(engine))
                                .size(11.5)
                                .color(theme::pal(ui).tertiary),
                        );
                    });
                    ui.end_row();

                    form_label(ui, "Save to");
                    let mut dk = job.destination.kind();
                    let opts: Vec<(DestKind, &str)> =
                        DestKind::ALL.iter().map(|k| (*k, k.label())).collect();
                    if theme::segmented(ui, &mut dk, &opts) {
                        job.destination = dk.default_destination();
                        ed.test_result = None;
                    }
                    ui.end_row();
                    destination_rows(ui, &mut job.destination);

                    form_label(ui, "Schedule");
                    schedule_field(ui, &mut job.schedule);
                    ui.end_row();

                    form_label(ui, "Keep");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut job.keep).range(0..=9999));
                        ui.label(
                            RichText::new(if job.keep == 0 {
                                "all backups".to_string()
                            } else if job.keep == 1 {
                                "only the latest backup".to_string()
                            } else {
                                format!("the latest {} backups; older ones are deleted", job.keep)
                            })
                            .color(theme::secondary(ui)),
                        );
                    });
                    ui.end_row();

                    form_label(ui, "Notify");
                    let opts: Vec<(Notify, &str)> =
                        Notify::ALL.iter().map(|n| (*n, n.label())).collect();
                    theme::segmented(ui, &mut job.notify, &opts);
                    ui.end_row();

                    form_label(ui, "");
                    ui.checkbox(&mut job.enabled, "Run on schedule");
                    ui.end_row();
                });

            ui.add_space(8.0);
            if let Destination::Ftp { tls: false, .. } = job.destination {
                ui.label(
                    RichText::new(
                        "Without TLS, the FTP password and the backup travel unencrypted.",
                    )
                    .size(11.5)
                    .color(theme::pal(ui).orange),
                );
            }
            ui.label(
                RichText::new("Passwords and keys are stored encrypted.")
                    .size(11.5)
                    .color(theme::pal(ui).tertiary),
            );
            if ed.testing {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Checking the destination…").color(theme::secondary(ui)),
                    );
                });
            } else if let Some(r) = &ed.test_result {
                match r {
                    Ok(m) => theme::status_label(ui, m, true),
                    Err(e) => theme::status_label(ui, e, false),
                };
            }
            let invalid = ed.job.validate().err();
            if let Some(why) = &invalid {
                ui.label(RichText::new(why).size(11.5).color(theme::pal(ui).orange));
            }
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Save", invalid.is_none()).clicked() {
                    save = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let dest_ok = ed.job.destination.validate().is_ok();
                    if theme::button(ui, "Test Destination", dest_ok && !ed.testing)
                        .on_hover_text("Write and delete a small test file")
                        .clicked()
                    {
                        ed.testing = true;
                        ed.test_result = None;
                        let dest = ed.job.destination.clone();
                        worker.spawn(async move {
                            Event::Backups(BackupEvent::DestinationTested(
                                dest.test().await.map_err(err_text),
                            ))
                        });
                    }
                });
            });
        });
        if modal.should_close() {
            close = true;
        }
        if save {
            let mut job = ed.job.clone();
            job.name = job.name.trim().to_string();
            self.jobs.upsert(job);
            self.save_jobs();
            self.editor = None;
        } else if close {
            self.editor = None;
        }
    }

    fn confirm_delete_ui(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_delete.clone() else {
            return;
        };
        let Some(job) = self.jobs.get(&id).cloned() else {
            self.confirm_delete = None;
            return;
        };
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique("confirm-delete-job")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(theme::title(format!("Delete “{}”?", job.name), 15.0));
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "The schedule is removed. Backups already saved in {} are kept.",
                    job.destination.summary()
                ))
                .color(theme::secondary(ui)),
            );
            theme::dialog_buttons(ui, |ui| {
                if theme::destructive_button(ui, "Delete", true).clicked() {
                    self.jobs.remove(&id);
                    let _ = RunLog::default_log().forget(&id);
                    self.save_jobs();
                    close = true;
                }
                if theme::button(ui, "Cancel", true).clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.confirm_delete = None;
        }
    }

    fn restore_ui(&mut self, ctx: &egui::Context, worker: &Worker, connections: &ConnectionStore) {
        let Some(rs) = self.restore.as_mut() else {
            return;
        };
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique("restore-run")).show(ctx, |ui| {
            ui.set_width(500.0);
            let file = rs.run.file.clone().unwrap_or_default();
            ui.label(theme::title("Restore Backup", 15.0));
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{file}\n{} · {}",
                    rs.run.started.with_timezone(&Local).format("%e %b %Y, %H:%M"),
                    rs.destination.summary()
                ))
                .color(theme::secondary(ui)),
            );
            ui.add_space(10.0);
            let target = connections.get(&rs.connection_id).cloned();
            egui::Grid::new("restore-grid")
                .num_columns(2)
                .min_col_width(96.0)
                .spacing([12.0, 9.0])
                .show(ui, |ui| {
                    form_label(ui, "Into");
                    egui::ComboBox::from_id_salt("restore-connection")
                        .selected_text(target.as_ref().map(|c| c.display_name()).unwrap_or_else(|| "Choose…".into()))
                        .width(300.0)
                        .show_ui(ui, |ui| {
                            for c in &connections.connections {
                                ui.selectable_value(&mut rs.connection_id, c.id.clone(), c.display_name());
                            }
                        });
                    ui.end_row();
                    if target.as_ref().is_some_and(|c| c.engine().is_server()) {
                        form_label(ui, "Database");
                        ui.add(
                            egui::TextEdit::singleline(&mut rs.database)
                                .hint_text("the connection's database")
                                .desired_width(300.0),
                        );
                        ui.end_row();
                    }
                });
            ui.add_space(10.0);
            let read_only = target.as_ref().is_some_and(|c| c.safe_mode == SafeMode::ReadOnly);
            theme::card(ui, |ui| {
                ui.label(
                    RichText::new(
                        "Tables in the backup replace the tables of the same name in the target database. Their current data is lost.",
                    )
                    .color(theme::pal(ui).red),
                );
                ui.checkbox(&mut rs.confirmed, "I understand, replace the data");
            });
            if let Some(e) = &rs.error {
                ui.add_space(6.0);
                theme::status_label(ui, e, false);
            }
            theme::dialog_buttons(ui, |ui| {
                let ok = target.is_some() && rs.confirmed && !rs.running && !read_only;
                if theme::destructive_button(ui, "Restore", ok).clicked() {
                    rs.running = true;
                    rs.error = None;
                    let mut cfg = target.clone().unwrap();
                    if !rs.database.trim().is_empty() && cfg.engine().is_server() {
                        cfg.database = rs.database.trim().to_string();
                    }
                    let dest = rs.destination.clone();
                    worker.spawn(async move {
                        let result = async {
                            let tmp = tablerustin::backup::restore::tempfile_in_cache(&file)?;
                            dest.download(&file, &tmp).await?;
                            let restored = async {
                                let db = Database::connect(&cfg).await?;
                                let r = tablerustin::backup::restore::restore_file(&db, &cfg, &tmp).await;
                                db.close().await;
                                r
                            }
                            .await;
                            let _ = std::fs::remove_file(&tmp);
                            Ok::<_, anyhow::Error>(format!(
                                "Restored {file} into {} ({}).",
                                cfg.display_name(),
                                restored?.summary()
                            ))
                        }
                        .await
                        .map_err(err_text);
                        Event::Backups(BackupEvent::Restored(result))
                    });
                }
                if theme::button(ui, "Cancel", !rs.running).clicked() {
                    close = true;
                }
                if rs.running {
                    ui.spinner();
                }
                if read_only {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        theme::capsule(ui, Icon::Lock, "Read-only connection");
                    });
                }
            });
        });
        if (close || modal.should_close()) && !rs.running {
            self.restore = None;
        }
    }
}

/// Fields for the chosen kind of destination, as grid rows.
fn destination_rows(ui: &mut egui::Ui, dest: &mut Destination) {
    match dest {
        Destination::Local { folder } => {
            form_label(ui, "Folder");
            super::pick::path_field(
                ui,
                "backup-folder",
                folder,
                "~/Documents/TableRustin Backups",
                320.0,
                super::pick::Mode::Folder,
            );
            ui.end_row();
        }
        Destination::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
            secret_key,
            path_style,
        } => {
            form_label(ui, "Bucket");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(bucket).desired_width(170.0));
                ui.label(RichText::new("Region").color(theme::secondary(ui)));
                ui.add(egui::TextEdit::singleline(region).desired_width(90.0));
            });
            ui.end_row();
            form_label(ui, "Folder");
            ui.add(
                egui::TextEdit::singleline(prefix)
                    .hint_text("optional")
                    .desired_width(320.0),
            );
            ui.end_row();
            form_label(ui, "Access key");
            ui.add(egui::TextEdit::singleline(access_key).desired_width(320.0));
            ui.end_row();
            form_label(ui, "Secret key");
            ui.add(
                egui::TextEdit::singleline(secret_key)
                    .password(true)
                    .desired_width(320.0),
            );
            ui.end_row();
            form_label(ui, "Endpoint");
            ui.add(
                egui::TextEdit::singleline(endpoint)
                    .hint_text("empty for AWS; https://… for MinIO, R2, B2, Spaces")
                    .desired_width(320.0),
            );
            ui.end_row();
            form_label(ui, "");
            ui.checkbox(path_style, "Path-style URLs (most self-hosted services)");
            ui.end_row();
        }
        Destination::Sftp { ssh, folder } => {
            use tablerustin::ssh::SshAuth;
            form_label(ui, "Host");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut ssh.host).desired_width(200.0));
                ui.label(RichText::new("Port").color(theme::secondary(ui)));
                ui.add(egui::DragValue::new(&mut ssh.port).range(1..=65535));
            });
            ui.end_row();
            form_label(ui, "User");
            ui.add(egui::TextEdit::singleline(&mut ssh.user).desired_width(320.0));
            ui.end_row();
            form_label(ui, "Sign in with");
            theme::segmented(
                ui,
                &mut ssh.auth,
                &[
                    (SshAuth::Password, "Password"),
                    (SshAuth::PrivateKey, "Private Key"),
                ],
            );
            ui.end_row();
            match ssh.auth {
                SshAuth::Password => {
                    form_label(ui, "Password");
                    ui.add(
                        egui::TextEdit::singleline(&mut ssh.password)
                            .password(true)
                            .desired_width(320.0),
                    );
                    ui.end_row();
                }
                SshAuth::PrivateKey => {
                    form_label(ui, "Key file");
                    super::pick::path_field(
                        ui,
                        "sftp-key",
                        &mut ssh.key_path,
                        "~/.ssh/id_ed25519",
                        320.0,
                        super::pick::Mode::Open(vec![]),
                    );
                    ui.end_row();
                    form_label(ui, "Passphrase");
                    ui.add(
                        egui::TextEdit::singleline(&mut ssh.key_passphrase)
                            .password(true)
                            .hint_text("if the key has one")
                            .desired_width(320.0),
                    );
                    ui.end_row();
                }
            }
            form_label(ui, "Folder");
            ui.add(
                egui::TextEdit::singleline(folder)
                    .hint_text("relative to the home folder, or /absolute")
                    .desired_width(320.0),
            );
            ui.end_row();
        }
        Destination::Ftp {
            host,
            port,
            user,
            password,
            folder,
            tls,
        } => {
            form_label(ui, "Host");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(host).desired_width(200.0));
                ui.label(RichText::new("Port").color(theme::secondary(ui)));
                ui.add(egui::DragValue::new(port).range(1..=65535));
            });
            ui.end_row();
            form_label(ui, "User");
            ui.add(egui::TextEdit::singleline(user).desired_width(320.0));
            ui.end_row();
            form_label(ui, "Password");
            ui.add(
                egui::TextEdit::singleline(password)
                    .password(true)
                    .desired_width(320.0),
            );
            ui.end_row();
            form_label(ui, "Folder");
            ui.add(
                egui::TextEdit::singleline(folder)
                    .hint_text("optional")
                    .desired_width(320.0),
            );
            ui.end_row();
            form_label(ui, "");
            ui.checkbox(tls, "Encrypt with TLS (FTPS)");
            ui.end_row();
        }
    }
}

fn schedule_field(ui: &mut egui::Ui, schedule: &mut Schedule) {
    #[derive(Clone, Copy, PartialEq)]
    enum K {
        Manual,
        Hourly,
        Daily,
        Weekly,
    }
    let mut k = match schedule {
        Schedule::Manual => K::Manual,
        Schedule::Hourly { .. } => K::Hourly,
        Schedule::Daily { .. } => K::Daily,
        Schedule::Weekly { .. } => K::Weekly,
    };
    let (hour, minute) = match *schedule {
        Schedule::Daily { hour, minute } | Schedule::Weekly { hour, minute, .. } => (hour, minute),
        _ => (2, 0),
    };
    ui.horizontal(|ui| {
        let label = |k: K| match k {
            K::Manual => "Manually",
            K::Hourly => "Every few hours",
            K::Daily => "Every day",
            K::Weekly => "Every week",
        };
        let before = k;
        egui::ComboBox::from_id_salt("schedule-kind")
            .selected_text(label(k))
            .width(140.0)
            .show_ui(ui, |ui| {
                for opt in [K::Manual, K::Hourly, K::Daily, K::Weekly] {
                    ui.selectable_value(&mut k, opt, label(opt));
                }
            });
        if before != k {
            *schedule = match k {
                K::Manual => Schedule::Manual,
                K::Hourly => Schedule::Hourly { hours: 6 },
                K::Daily => Schedule::Daily { hour, minute },
                K::Weekly => Schedule::Weekly {
                    weekday: 6,
                    hour,
                    minute,
                },
            };
        }
        match schedule {
            Schedule::Manual => {}
            Schedule::Hourly { hours } => {
                ui.label(RichText::new("every").color(theme::secondary(ui)));
                ui.add(egui::DragValue::new(hours).range(1..=168).suffix(" h"));
            }
            Schedule::Daily { hour, minute } => {
                ui.label(RichText::new("at").color(theme::secondary(ui)));
                time_field(ui, hour, minute);
            }
            Schedule::Weekly {
                weekday,
                hour,
                minute,
            } => {
                ui.label(RichText::new("on").color(theme::secondary(ui)));
                egui::ComboBox::from_id_salt("schedule-day")
                    .selected_text(WEEKDAYS[*weekday as usize % 7])
                    .width(100.0)
                    .show_ui(ui, |ui| {
                        for (i, d) in WEEKDAYS.iter().enumerate() {
                            ui.selectable_value(weekday, i as u32, *d);
                        }
                    });
                ui.label(RichText::new("at").color(theme::secondary(ui)));
                time_field(ui, hour, minute);
            }
        }
    });
}

fn time_field(ui: &mut egui::Ui, hour: &mut u32, minute: &mut u32) {
    ui.spacing_mut().item_spacing.x = 2.0;
    ui.add(
        egui::DragValue::new(hour)
            .range(0..=23)
            .custom_formatter(|v, _| format!("{:02}", v as u32)),
    );
    ui.label(":");
    ui.add(
        egui::DragValue::new(minute)
            .range(0..=59)
            .speed(0.5)
            .custom_formatter(|v, _| format!("{:02}", v as u32)),
    );
}

fn form_label(ui: &mut egui::Ui, text: &str) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if !text.is_empty() {
            ui.label(RichText::new(format!("{text}:")).color(theme::secondary(ui)));
        }
    });
}

/// A hairline between rows of a card.
fn separator(ui: &mut egui::Ui) {
    let p = theme::pal(ui);
    ui.add_space(4.0);
    let (r, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().hline(
        r.x_range(),
        r.center().y,
        egui::Stroke::new(1.0, p.separator),
    );
    ui.add_space(4.0);
}

/// "just now", "5 min ago", "3 h ago", "yesterday 14:03", "9 Mar 14:03".
fn ago(t: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let d = now - t;
    if d.num_seconds() < 60 {
        return "just now".into();
    }
    if d.num_minutes() < 60 {
        return format!("{} min ago", d.num_minutes());
    }
    if d.num_hours() < 12 {
        return format!("{} h ago", d.num_hours());
    }
    let local = t.with_timezone(&Local);
    let today = Local::now().date_naive();
    if local.date_naive() == today {
        format!("today {}", local.format("%H:%M"))
    } else if Some(local.date_naive()) == today.pred_opt() {
        format!("yesterday {}", local.format("%H:%M"))
    } else {
        local.format("%e %b %H:%M").to_string().trim().to_string()
    }
}

/// "today 02:00", "tomorrow 02:00", "Fri 18:30", "9 Mar 02:00".
fn when(t: DateTime<Local>) -> String {
    let today = Local::now().date_naive();
    let d = t.date_naive();
    if d == today {
        format!("today {}", t.format("%H:%M"))
    } else if Some(d) == today.succ_opt() {
        format!("tomorrow {}", t.format("%H:%M"))
    } else if (d - today).num_days() < 7 {
        t.format("%a %H:%M").to_string()
    } else {
        t.format("%e %b %H:%M").to_string().trim().to_string()
    }
}
