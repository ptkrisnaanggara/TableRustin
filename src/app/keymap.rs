//! Keyboard shortcuts: the list of commands, their default keys (the same
//! as TablePlus where TableRustin has the command), and the user's own keys
//! from `keymap.json`.
//!
//! Every handler asks [`pressed`] whether its command's keys were pressed
//! this frame. Matching is exact (Cmd+S does not fire on Cmd+Shift+S), and a
//! matched key press is consumed so that no other handler sees it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use eframe::egui::{self, Event, Key, Modifiers};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Application,
    Workspace,
    Navigation,
    TableData,
    SqlEditor,
}

impl Group {
    pub const ALL: [Group; 5] = [
        Group::Application,
        Group::Workspace,
        Group::Navigation,
        Group::TableData,
        Group::SqlEditor,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Group::Application => "Application",
            Group::Workspace => "Workspace",
            Group::Navigation => "Navigation",
            Group::TableData => "Table data",
            Group::SqlEditor => "SQL editor",
        }
    }

    /// Table data and SQL editor keys only work in their own kind of tab,
    /// so the same key may do one thing in each.
    fn context(self) -> u8 {
        match self {
            Group::TableData => 1,
            Group::SqlEditor => 2,
            _ => 0,
        }
    }
}

macro_rules! actions {
    ($($name:ident => ($id:literal, $group:ident, $label:literal, $mac:literal, $other:literal)),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Action { $($name),* }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$name),*];

            /// The name saved in keymap.json.
            pub fn id(self) -> &'static str {
                match self { $(Action::$name => $id),* }
            }

            pub fn group(self) -> Group {
                match self { $(Action::$name => Group::$group),* }
            }

            pub fn label(self) -> &'static str {
                match self { $(Action::$name => $label),* }
            }

            /// Default keys, comma separated, in the keymap.json format.
            fn default_spec(self) -> &'static str {
                match self {
                    $(Action::$name => if cfg!(target_os = "macos") { $mac } else { $other }),*
                }
            }
        }
    };
}

// "Cmd" is ⌘ on macOS and Ctrl elsewhere; "Ctrl" is the Control key.
// Where TablePlus uses ⌘⌃ on macOS, Windows and Linux get Ctrl+Alt.
actions! {
    // Application
    Keymap => ("app.keyboard_shortcuts", Application, "Keyboard shortcuts", "Cmd+,", "Cmd+,"),
    About => ("app.about", Application, "About TableRustin", "F1", "F1"),
    NewConnection => ("app.new_connection", Application, "New connection", "Cmd+N", "Cmd+N"),
    OpenSqlFile => ("app.open_sql_file", Application, "Open SQL file", "Cmd+O", "Cmd+O"),
    Fullscreen => ("app.fullscreen", Application, "Toggle full screen", "Cmd+Ctrl+F", "F11"),
    Quit => ("app.quit", Application, "Quit", "Cmd+Q", "Cmd+Q"),

    // Workspace
    OpenAnything => ("workspace.open_anything", Workspace, "Open anything", "Cmd+P", "Cmd+P"),
    OpenDatabase => ("workspace.open_database", Workspace, "Open database", "Cmd+K", "Cmd+K"),
    ConnectionList => ("workspace.connection_list", Workspace, "Back to the connection list", "Cmd+Shift+K", "Cmd+Shift+K"),
    NewQuery => ("workspace.new_query", Workspace, "New SQL query tab", "Cmd+E", "Cmd+E"),
    NewTab => ("workspace.new_tab", Workspace, "New tab", "Cmd+T", "Cmd+T"),
    CloseTab => ("workspace.close_tab", Workspace, "Close tab", "Cmd+W", "Cmd+W"),
    Commit => ("workspace.commit", Workspace, "Commit changes", "Cmd+S", "Cmd+S"),
    PreviewChanges => ("workspace.preview_changes", Workspace, "Preview the SQL of your changes", "Cmd+Shift+P", "Cmd+Shift+P"),
    DiscardChanges => ("workspace.discard_changes", Workspace, "Discard changes", "Cmd+Shift+Backspace", "Cmd+Shift+Delete"),
    Undo => ("workspace.undo", Workspace, "Undo a change in the grid", "Cmd+Z", "Cmd+Z"),
    Redo => ("workspace.redo", Workspace, "Redo a change in the grid", "Cmd+Shift+Z", "Cmd+Shift+Z, Cmd+Y"),
    ReloadWorkspace => ("workspace.reload", Workspace, "Reload tables and the current tab", "Cmd+R", "Cmd+R, F5"),
    ReloadTab => ("workspace.reload_tab", Workspace, "Reload the current tab", "Cmd+Alt+R", "Cmd+Alt+R"),
    Reconnect => ("workspace.reconnect", Workspace, "Reconnect", "Cmd+Shift+R", "Cmd+Shift+R"),
    Disconnect => ("workspace.disconnect", Workspace, "Close the connection", "Cmd+Alt+.", "Cmd+Alt+."),
    ProcessList => ("workspace.process_list", Workspace, "Show the process list", "Cmd+.", "Cmd+."),
    Export => ("workspace.export", Workspace, "Export", "Cmd+Shift+E", "Cmd+Shift+E"),

    // Navigation
    NextTab => ("navigation.next_tab", Navigation, "Next tab", "Cmd+], Ctrl+Tab", "Cmd+], Ctrl+Tab"),
    PreviousTab => ("navigation.previous_tab", Navigation, "Previous tab", "Cmd+[, Ctrl+Shift+Tab", "Cmd+[, Ctrl+Shift+Tab"),
    Back => ("navigation.back", Navigation, "Back to the previous tab", "Cmd+Ctrl+Left", "Cmd+Alt+Left"),
    Forward => ("navigation.forward", Navigation, "Forward", "Cmd+Ctrl+Right", "Cmd+Alt+Right"),
    DataView => ("navigation.data", Navigation, "Show table data", "Cmd+Ctrl+[", "Cmd+Alt+["),
    StructureView => ("navigation.structure", Navigation, "Show table structure", "Cmd+Ctrl+]", "Cmd+Alt+]"),
    ToggleSidebar => ("navigation.toggle_sidebar", Navigation, "Show or hide the sidebar", "Cmd+0", "Cmd+0"),
    SearchSidebar => ("navigation.search_sidebar", Navigation, "Search the sidebar", "Cmd+Shift+F", "Cmd+Shift+F"),
    SplitPane => ("navigation.split_pane", Navigation, "Split into two panes, or join them", "Cmd+Shift+D", "Cmd+Shift+D"),
    NextPane => ("navigation.next_pane", Navigation, "Next pane", "Cmd+Alt+]", "Cmd+Shift+]"),
    PreviousPane => ("navigation.previous_pane", Navigation, "Previous pane", "Cmd+Alt+[", "Cmd+Shift+["),

    // Table data
    AddRow => ("table.add_row", TableData, "Add row", "Cmd+I", "Cmd+I"),
    DuplicateRow => ("table.duplicate_row", TableData, "Duplicate row", "Cmd+D", "Cmd+D"),
    CopyCell => ("table.copy_cell", TableData, "Copy cell", "Cmd+Shift+C", "Cmd+Shift+C"),
    PasteCells => ("table.paste_cells", TableData, "Paste into cells", "Cmd+Shift+V", "Cmd+Shift+V"),
    DeleteRow => ("table.delete_row", TableData, "Delete row", "Backspace, Delete", "Delete, Backspace"),
    RowDetails => ("table.row_details", TableData, "Show or hide row details", "Space", "Space"),
    QuickLook => ("table.quick_look", TableData, "Quick look at the cell value", "Cmd+Enter", "Cmd+Enter"),
    FirstRow => ("table.first_row", TableData, "First row", "Cmd+Up", "Cmd+Up, Cmd+Home"),
    LastRow => ("table.last_row", TableData, "Last row", "Cmd+Down", "Cmd+Down, Cmd+End"),
    NextPage => ("table.next_page", TableData, "Next page", "Cmd+Right", "Cmd+Right, PageDown"),
    PreviousPage => ("table.previous_page", TableData, "Previous page", "Cmd+Left", "Cmd+Left, PageUp"),
    Filter => ("table.filter", TableData, "Show or hide filters", "Cmd+F", "Cmd+F"),

    // SQL editor
    RunCurrent => ("editor.run_current", SqlEditor, "Run the current statement or selection", "Cmd+Enter", "Cmd+Enter"),
    RunAll => ("editor.run_all", SqlEditor, "Run all statements", "Cmd+Shift+Enter", "Cmd+Shift+Enter"),
    Beautify => ("editor.beautify", SqlEditor, "Beautify SQL", "Cmd+I", "Cmd+I"),
    Uglify => ("editor.uglify", SqlEditor, "Uglify SQL (one line)", "Cmd+Shift+I", "Cmd+Shift+I"),
    LineComment => ("editor.line_comment", SqlEditor, "Toggle line comment", "Cmd+/", "Cmd+/"),
    BlockComment => ("editor.block_comment", SqlEditor, "Toggle block comment", "Cmd+Alt+/", "Cmd+Alt+/"),
    FontBigger => ("editor.font_bigger", SqlEditor, "Bigger editor font", "Cmd+=", "Cmd+="),
    FontSmaller => ("editor.font_smaller", SqlEditor, "Smaller editor font", "Cmd+-", "Cmd+-"),
    Find => ("editor.find", SqlEditor, "Find", "Cmd+F", "Cmd+F"),
    Replace => ("editor.replace", SqlEditor, "Find and replace", "Cmd+Alt+F", "Cmd+H"),
    FindNext => ("editor.find_next", SqlEditor, "Find next", "Cmd+G", "Cmd+G, F3"),
    FindPrevious => ("editor.find_previous", SqlEditor, "Find previous", "Cmd+Shift+G", "Cmd+Shift+G, Shift+F3"),
    SaveSql => ("editor.save_sql", SqlEditor, "Save SQL to a file", "Cmd+Shift+S", "Cmd+Shift+S"),
    Suggest => ("editor.suggest", SqlEditor, "Show suggestions", "Ctrl+Space", "Ctrl+Space"),
    SelectNext => ("editor.select_next", SqlEditor, "Select the next occurrence (adds a caret)", "Cmd+D", "Cmd+D"),
    SelectAllOccurrences => ("editor.select_all_occurrences", SqlEditor, "Select every occurrence", "Cmd+Ctrl+G", "Cmd+Shift+L"),
    CaretAbove => ("editor.caret_above", SqlEditor, "Add a caret above", "Ctrl+Shift+Up", "Cmd+Alt+Up"),
    CaretBelow => ("editor.caret_below", SqlEditor, "Add a caret below", "Ctrl+Shift+Down", "Cmd+Alt+Down"),
    NextSuggestion => ("editor.next_suggestion", SqlEditor, "Next suggestion", "Ctrl+N", ""),
    PreviousSuggestion => ("editor.previous_suggestion", SqlEditor, "Previous suggestion", "Ctrl+P", ""),
}

/// Keys that always work and cannot be changed, for the reference list.
pub fn fixed() -> Vec<(Group, &'static str, String)> {
    let c = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };
    vec![
        (
            Group::Navigation,
            "Go to tab 1–8, or the last tab",
            format!("{c}1 … {c}9"),
        ),
        (Group::TableData, "Copy rows", format!("{c}C")),
        (Group::TableData, "Paste rows", format!("{c}V")),
        (Group::TableData, "Move between cells", "Arrows, Tab".into()),
        (
            Group::TableData,
            "Edit the cell",
            if cfg!(target_os = "macos") {
                "↩"
            } else {
                "Enter"
            }
            .into(),
        ),
        (Group::TableData, "Deselect", "Esc".into()),
        (
            Group::SqlEditor,
            "Add a caret where you click",
            format!("{c}Click"),
        ),
        (
            Group::SqlEditor,
            "Block (column) selection",
            if cfg!(target_os = "macos") {
                "⌥Drag"
            } else {
                "Alt+Drag"
            }
            .into(),
        ),
        (Group::SqlEditor, "Back to one caret", "Esc".into()),
        (Group::SqlEditor, "Accept a suggestion", "Tab, Enter".into()),
        (Group::SqlEditor, "Close suggestions", "Esc".into()),
    ]
}

/// One key with its modifiers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    pub mods: Modifiers,
    pub key: Key,
}

impl Chord {
    pub fn parse(spec: &str) -> Option<Chord> {
        let spec = spec.trim();
        if spec.is_empty() {
            return None;
        }
        // The key is the last part; "Cmd++" means Cmd and the + key.
        let (mods_part, key_part) = match spec.rfind('+') {
            Some(i) if i + 1 == spec.len() && i > 0 => (&spec[..i - 1], "+"),
            Some(i) if i + 1 < spec.len() => (&spec[..i], &spec[i + 1..]),
            _ => ("", spec),
        };
        let mut mods = Modifiers::NONE;
        for m in mods_part
            .split('+')
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            match m.to_ascii_lowercase().as_str() {
                "cmd" | "command" | "⌘" => mods |= Modifiers::COMMAND,
                "ctrl" | "control" | "⌃" => mods |= Modifiers::CTRL,
                "alt" | "option" | "opt" | "⌥" => mods |= Modifiers::ALT,
                "shift" | "⇧" => mods |= Modifiers::SHIFT,
                _ => return None,
            }
        }
        // On Windows and Linux Cmd is the Ctrl key.
        if !cfg!(target_os = "macos") && mods.ctrl {
            mods.ctrl = false;
            mods.command = true;
        }
        let key = Key::from_name(key_part).or(match key_part {
            "Return" => Some(Key::Enter),
            _ => None,
        })?;
        Some(Chord { mods, key })
    }

    /// The keymap.json form, e.g. "Cmd+Shift+K".
    pub fn spec(self) -> String {
        let mut s = String::new();
        if self.mods.command || self.mods.mac_cmd {
            s += "Cmd+";
        }
        if self.mods.ctrl && cfg!(target_os = "macos") {
            s += "Ctrl+";
        }
        if self.mods.alt {
            s += "Alt+";
        }
        if self.mods.shift {
            s += "Shift+";
        }
        s += match self.key {
            Key::ArrowUp => "Up",
            Key::ArrowDown => "Down",
            Key::ArrowLeft => "Left",
            Key::ArrowRight => "Right",
            Key::Minus => "-",
            k => k.symbol_or_name(),
        };
        s
    }

    /// How it is shown: "⌘⇧K" on macOS, "Ctrl+Shift+K" elsewhere.
    pub fn display(self) -> String {
        let mac = cfg!(target_os = "macos");
        let key = match self.key {
            Key::ArrowUp => "↑",
            Key::ArrowDown => "↓",
            Key::ArrowLeft => "←",
            Key::ArrowRight => "→",
            Key::Enter if mac => "↩",
            Key::Backspace if mac => "⌫",
            Key::Delete if mac => "⌦",
            Key::Escape => "Esc",
            Key::Minus => "-",
            Key::Num0 => "0",
            k => k.symbol_or_name(),
        };
        if mac {
            let mut s = String::new();
            if self.mods.ctrl {
                s.push('⌃');
            }
            if self.mods.alt {
                s.push('⌥');
            }
            if self.mods.shift {
                s.push('⇧');
            }
            if self.mods.command || self.mods.mac_cmd {
                s.push('⌘');
            }
            s + key
        } else {
            let mut s = String::new();
            if self.mods.command || self.mods.ctrl {
                s += "Ctrl+";
            }
            if self.mods.alt {
                s += "Alt+";
            }
            if self.mods.shift {
                s += "Shift+";
            }
            s + key
        }
    }

    fn matches(self, key: Key, physical: Option<Key>, mods: Modifiers) -> bool {
        // The printed key wins, so a shortcut follows the user's keyboard
        // layout. The key position is used for symbols and for Alt
        // combinations, where the printed key is often a different character.
        let letter_or_digit = key.name().len() == 1;
        let same_key = key == self.key || (!letter_or_digit && physical == Some(self.key));
        if self.key == Key::Equals && key == Key::Plus && mods.cmd_ctrl_matches(self.mods) {
            return mods.alt == self.mods.alt; // Cmd+= and Cmd++ both grow the font
        }
        same_key && mods.matches_exact(self.mods)
    }
}

fn parse_list(spec: &str) -> Vec<Chord> {
    spec.split(", ").filter_map(Chord::parse).collect()
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    /// Command id to its keys. A command that is not listed uses its default
    /// keys; an empty list turns its keys off.
    #[serde(default)]
    bindings: BTreeMap<String, Vec<String>>,
}

pub struct Keymap {
    custom: BTreeMap<Action, Vec<Chord>>,
    path: PathBuf,
}

// BTreeMap needs an order.
impl PartialOrd for Action {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Action {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (*self as usize).cmp(&(*other as usize))
    }
}

impl Keymap {
    pub fn default_path() -> PathBuf {
        tablerustin::config::ConnectionStore::default_path().with_file_name("keymap.json")
    }

    pub fn load(path: PathBuf) -> Keymap {
        let file: File = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut custom = BTreeMap::new();
        for a in Action::ALL {
            if let Some(list) = file.bindings.get(a.id()) {
                custom.insert(*a, list.iter().filter_map(|s| Chord::parse(s)).collect());
            }
        }
        Keymap { custom, path }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let file = File {
            bindings: self
                .custom
                .iter()
                .map(|(a, c)| (a.id().to_string(), c.iter().map(|c| c.spec()).collect()))
                .collect(),
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(&file)?)?;
        Ok(())
    }

    pub fn chords(&self, a: Action) -> Vec<Chord> {
        match self.custom.get(&a) {
            Some(c) => c.clone(),
            None => parse_list(a.default_spec()),
        }
    }

    pub fn is_custom(&self, a: Action) -> bool {
        self.custom.contains_key(&a)
    }

    pub fn set(&mut self, a: Action, chords: Vec<Chord>) {
        if chords == parse_list(a.default_spec()) {
            self.custom.remove(&a);
        } else {
            self.custom.insert(a, chords);
        }
    }

    pub fn reset(&mut self, a: Action) {
        self.custom.remove(&a);
    }

    pub fn reset_all(&mut self) {
        self.custom.clear();
    }

    /// Other commands that use `chord` where `a` works too.
    pub fn conflicts(&self, a: Action, chord: Chord) -> Vec<Action> {
        let ctx = a.group().context();
        Action::ALL
            .iter()
            .copied()
            .filter(|b| *b != a)
            .filter(|b| {
                let other = b.group().context();
                ctx == 0 || other == 0 || ctx == other
            })
            .filter(|b| self.chords(*b).contains(&chord))
            .collect()
    }
}

static KEYMAP: OnceLock<RwLock<Keymap>> = OnceLock::new();

fn cell() -> &'static RwLock<Keymap> {
    KEYMAP.get_or_init(|| RwLock::new(Keymap::load(Keymap::default_path())))
}

pub fn read() -> std::sync::RwLockReadGuard<'static, Keymap> {
    cell().read().unwrap_or_else(|e| e.into_inner())
}

pub fn write() -> std::sync::RwLockWriteGuard<'static, Keymap> {
    cell().write().unwrap_or_else(|e| e.into_inner())
}

static BLOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// While a window such as About or a dialog is in front, the commands
/// behind it do not react to keys. Reset at the start of every frame.
pub fn block(on: bool) {
    BLOCKED.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn blocked() -> bool {
    BLOCKED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Were the keys of `a` pressed this frame? The key press is consumed.
pub fn pressed(i: &mut egui::InputState, a: Action) -> bool {
    if blocked() {
        return false;
    }
    let chords = read().chords(a);
    if chords.is_empty() {
        return false;
    }
    let mut hit = false;
    i.events.retain(|e| match e {
        Event::Key {
            key,
            physical_key,
            pressed: true,
            modifiers,
            ..
        } if chords
            .iter()
            .any(|c| c.matches(*key, *physical_key, *modifiers)) =>
        {
            hit = true;
            false
        }
        _ => true,
    });
    hit
}

/// The first key of `a` for menus and tooltips, or "" when it has none.
pub fn shortcut(a: Action) -> String {
    read()
        .chords(a)
        .first()
        .map(|c| c.display())
        .unwrap_or_default()
}

/// "Label (keys)" for a tooltip.
pub fn tip(label: &str, a: Action) -> String {
    match shortcut(a) {
        s if s.is_empty() => label.to_string(),
        s => format!("{label} ({s})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_parses() {
        for a in Action::ALL {
            let spec = a.default_spec();
            let parsed = parse_list(spec);
            assert_eq!(
                parsed.len(),
                spec.split(", ").filter(|s| !s.is_empty()).count(),
                "{}: {spec}",
                a.id()
            );
        }
    }

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<_> = Action::ALL.iter().map(|a| a.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), Action::ALL.len());
    }

    #[test]
    fn specs_round_trip() {
        for a in Action::ALL {
            for c in parse_list(a.default_spec()) {
                assert_eq!(Chord::parse(&c.spec()), Some(c), "{}", c.spec());
            }
        }
        assert_eq!(Chord::parse("Cmd++").map(|c| c.key), Some(Key::Plus));
    }

    #[test]
    fn defaults_do_not_clash() {
        let km = Keymap {
            custom: BTreeMap::new(),
            path: PathBuf::new(),
        };
        for a in Action::ALL {
            for c in km.chords(*a) {
                let clash = km.conflicts(*a, c);
                assert!(clash.is_empty(), "{} clashes with {clash:?}", a.id());
            }
        }
    }

    #[test]
    fn matching_is_exact() {
        let save = Chord::parse("Cmd+S").unwrap();
        let cmd = if cfg!(target_os = "macos") {
            Modifiers::MAC_CMD | Modifiers::COMMAND
        } else {
            Modifiers::CTRL | Modifiers::COMMAND
        };
        assert!(save.matches(Key::S, Some(Key::S), cmd));
        assert!(!save.matches(Key::S, Some(Key::S), cmd | Modifiers::SHIFT));
        assert!(!save.matches(Key::S, Some(Key::S), Modifiers::NONE));
        // A letter follows the printed key, not the key position.
        let w = Chord::parse("Cmd+W").unwrap();
        assert!(!w.matches(Key::Z, Some(Key::W), cmd));
        // Cmd++ grows the font like Cmd+=.
        let bigger = Chord::parse("Cmd+=").unwrap();
        assert!(bigger.matches(Key::Plus, Some(Key::Equals), cmd | Modifiers::SHIFT));
    }

    #[test]
    fn saved_keys_override_defaults() {
        let dir = std::env::temp_dir().join(format!("tr-keymap-{}", std::process::id()));
        let path = dir.join("keymap.json");
        let mut km = Keymap::load(path.clone());
        km.set(Action::NewQuery, vec![Chord::parse("Cmd+Shift+N").unwrap()]);
        km.set(Action::Quit, vec![]);
        km.save().unwrap();
        let km = Keymap::load(path);
        assert_eq!(km.chords(Action::NewQuery)[0].spec(), "Cmd+Shift+N");
        assert!(km.chords(Action::Quit).is_empty());
        assert_eq!(km.chords(Action::CloseTab)[0].spec(), "Cmd+W");
        let _ = std::fs::remove_dir_all(dir);
    }
}
