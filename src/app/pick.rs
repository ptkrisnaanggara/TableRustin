//! Native open/save/folder dialogs behind a "Choose…" button.
//!
//! The dialog runs on the async runtime so the window keeps drawing while
//! it is open; the chosen path is handed back to the field that asked for
//! it on a later frame.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use eframe::egui;

use super::theme;

static RUNTIME: OnceLock<tokio::runtime::Handle> = OnceLock::new();
/// Finished dialogs by the id of the field that opened them;
/// `None` means the dialog was cancelled.
static DONE: Mutex<Option<HashMap<egui::Id, Option<String>>>> = Mutex::new(None);
static OPEN: Mutex<Option<egui::Id>> = Mutex::new(None);

pub fn init(rt: tokio::runtime::Handle) {
    let _ = RUNTIME.set(rt);
}

#[derive(Clone)]
pub enum Mode {
    /// Pick an existing file. Filters are (name, extensions).
    Open(Vec<(&'static str, Vec<&'static str>)>),
    /// Choose where to save; the default file name comes from the field.
    Save(Vec<(&'static str, Vec<&'static str>)>),
    Folder,
}

pub fn sql_files() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        (
            "Backups",
            vec!["sql", "gz", "dump", "backup", "sqlite", "db", "duckdb"],
        ),
        ("All files", vec!["*"]),
    ]
}

fn start(ctx: &egui::Context, id: egui::Id, title: &str, current: &str, mode: Mode) {
    let Some(rt) = RUNTIME.get() else { return };
    {
        let mut open = OPEN.lock().unwrap();
        if open.is_some() {
            return; // one dialog at a time
        }
        *open = Some(id);
    }
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    let current = tablerustin::ssh::expand_home(current.trim());
    let (dir, name) = split_current(&current, matches!(mode, Mode::Folder));
    if let Some(dir) = dir {
        dialog = dialog.set_directory(dir);
    }
    let filters = match &mode {
        Mode::Open(f) | Mode::Save(f) => f.clone(),
        Mode::Folder => Vec::new(),
    };
    for (label, exts) in filters {
        dialog = dialog.add_filter(label, &exts);
    }
    let ctx = ctx.clone();
    rt.spawn(async move {
        let picked: Option<PathBuf> = match mode {
            Mode::Open(_) => dialog.pick_file().await.map(|h| h.path().to_path_buf()),
            Mode::Save(_) => {
                let dialog = match name {
                    Some(n) => dialog.set_file_name(n),
                    None => dialog,
                };
                dialog.save_file().await.map(|h| h.path().to_path_buf())
            }
            Mode::Folder => dialog.pick_folder().await.map(|h| h.path().to_path_buf()),
        };
        DONE.lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(id, picked.map(|p| p.display().to_string()));
        *OPEN.lock().unwrap() = None;
        ctx.request_repaint();
    });
}

/// The directory to open the dialog in, and the file name to suggest.
fn split_current(current: &Path, folder: bool) -> (Option<PathBuf>, Option<String>) {
    if current.as_os_str().is_empty() {
        return (None, None);
    }
    if folder || current.is_dir() {
        return (Some(current.to_path_buf()), None);
    }
    let dir = current
        .parent()
        .filter(|d| d.is_dir())
        .map(|d| d.to_path_buf());
    let name = current
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    (dir, name)
}

/// A path text field with a "Choose…" button that opens a native dialog.
/// Returns true when the text changed (typed or picked).
pub fn path_field(
    ui: &mut egui::Ui,
    id_salt: &str,
    text: &mut String,
    hint: &str,
    width: f32,
    mode: Mode,
) -> bool {
    let id = ui.make_persistent_id(("pick", id_salt));
    let mut changed = false;
    if let Some(Some(path)) = DONE.lock().unwrap().as_mut().and_then(|m| m.remove(&id)) {
        *text = path;
        changed = true;
    }
    ui.horizontal(|ui| {
        let button_w = 84.0;
        let edit_w = (width - button_w - ui.spacing().item_spacing.x).max(80.0);
        if ui
            .add(
                egui::TextEdit::singleline(text)
                    .hint_text(hint)
                    .desired_width(edit_w),
            )
            .changed()
        {
            changed = true;
        }
        let waiting = OPEN.lock().unwrap().is_some();
        let title = match mode {
            Mode::Open(_) => "Open",
            Mode::Save(_) => "Save As",
            Mode::Folder => "Choose Folder",
        };
        if theme::button(ui, "Choose…", !waiting)
            .on_hover_text("Open the system file browser")
            .clicked()
        {
            start(ui.ctx(), id, title, text, mode);
        }
    });
    changed
}

/// A button that opens a native folder dialog. Returns the folder on the
/// frame after the user picks one.
pub fn folder_button(ui: &mut egui::Ui, id_salt: &str, label: &str, title: &str) -> Option<String> {
    let id = ui.make_persistent_id(("pick-button", id_salt));
    let picked = DONE
        .lock()
        .unwrap()
        .as_mut()
        .and_then(|m| m.remove(&id))
        .flatten();
    let waiting = OPEN.lock().unwrap().is_some();
    if ui.add_enabled(!waiting, egui::Button::new(label)).clicked() {
        start(ui.ctx(), id, title, "", Mode::Folder);
    }
    picked
}

/// Keeps a string for the life of the program, once per distinct value, for
/// file filters built from plugin data.
pub fn intern(s: &str) -> &'static str {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap();
    if let Some(found) = seen.iter().find(|x| **x == s) {
        return found;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    seen.push(leaked);
    leaked
}

/// Opens a dialog that is not tied to a path field, e.g. from a keyboard
/// shortcut. Collect the answer with [`take`] using the same id.
pub fn request(ctx: &egui::Context, id: egui::Id, title: &str, current: &str, mode: Mode) {
    start(ctx, id, title, current, mode);
}

/// The path chosen in the dialog opened with [`request`]: `Some(None)` when
/// it was cancelled, `None` while it is still open (or was never opened).
pub fn take(id: egui::Id) -> Option<Option<String>> {
    DONE.lock().unwrap().as_mut().and_then(|m| m.remove(&id))
}

pub fn query_files() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![("SQL", vec!["sql", "txt"]), ("All files", vec!["*"])]
}
