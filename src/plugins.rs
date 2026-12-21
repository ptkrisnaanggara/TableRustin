//! Plugins: small Rhai scripts that add actions, value formatters, export
//! formats and SQL snippets.
//!
//! A plugin is a folder with a `plugin.toml` manifest and a `main.rhai`
//! script. Built-in plugins are compiled into the app; the rest live in
//! `<config dir>/plugins/<id>/`.
//!
//! Scripts run in a sandbox: Rhai has no file, network or process access, and
//! the engine caps how much work a call may do. A plugin never talks to the
//! database. It returns text to copy, SQL to open in an editor, or edits that
//! go through Review Changes like any other.

use std::cell::Cell as StdCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context as _, Result};
use rhai::{Array, Dynamic, Engine, Map, AST};
use serde::{Deserialize, Serialize};

use crate::config::DbKind;
use crate::sql::{self, Cell, TableRef};

/// The script file inside a plugin folder.
pub const SCRIPT_FILE: &str = "main.rhai";
/// The manifest file inside a plugin folder.
pub const MANIFEST_FILE: &str = "plugin.toml";

/// Plugins that ship with the app: (manifest, script).
const BUILTIN: &[(&str, &str)] = &[
    (
        include_str!("../plugins/data-tools/plugin.toml"),
        include_str!("../plugins/data-tools/main.rhai"),
    ),
    (
        include_str!("../plugins/value-formatters/plugin.toml"),
        include_str!("../plugins/value-formatters/main.rhai"),
    ),
    (
        include_str!("../plugins/export-formats/plugin.toml"),
        include_str!("../plugins/export-formats/main.rhai"),
    ),
    (
        include_str!("../plugins/sql-snippets/plugin.toml"),
        include_str!("../plugins/sql-snippets/main.rhai"),
    ),
];

// ---------------------------------------------------------------------------
// Manifest

#[derive(Clone, Debug, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "action")]
    pub actions: Vec<ActionDef>,
    #[serde(default, rename = "formatter")]
    pub formatters: Vec<FormatterDef>,
    #[serde(default, rename = "exporter")]
    pub exporters: Vec<ExporterDef>,
    #[serde(default, rename = "snippet")]
    pub snippets: Vec<Snippet>,
}

fn default_version() -> String {
    "0.1.0".into()
}

/// What an action works on: the cell, its row, or the loaded rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Cell,
    Row,
    Table,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ActionDef {
    pub title: String,
    pub target: Target,
    /// The script function to call with the context map.
    pub function: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct FormatterDef {
    pub title: String,
    pub function: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExporterDef {
    pub title: String,
    pub extension: String,
    pub function: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Snippet {
    /// Typed in the SQL editor, offered by autocomplete.
    pub trigger: String,
    pub title: String,
    pub body: String,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let m: Manifest = toml::from_str(text).context("plugin.toml")?;
        if m.id.is_empty()
            || !m
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        {
            bail!("plugin.toml: id must be letters, digits, '-', '_' or '.'");
        }
        if m.name.trim().is_empty() {
            bail!("plugin.toml: name is empty");
        }
        Ok(m)
    }

    /// What the plugin adds, for lists: "3 actions, 1 formatter".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |n: usize, one: &str, many: &str| {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        };
        add(self.actions.len(), "action", "actions");
        add(self.formatters.len(), "formatter", "formatters");
        add(self.exporters.len(), "export format", "export formats");
        add(self.snippets.len(), "snippet", "snippets");
        if parts.is_empty() {
            "Adds nothing yet".into()
        } else {
            parts.join(", ")
        }
    }
}

// ---------------------------------------------------------------------------
// Sandbox

thread_local! {
    /// The dialect `sql_quote` and `sql_ident` follow during a call.
    static KIND: StdCell<DbKind> = const { StdCell::new(DbKind::Postgres) };
    static SEED: StdCell<u64> = const { StdCell::new(0) };
}

fn next_random() -> u64 {
    SEED.with(|s| {
        let mut x = s.get();
        if x == 0 {
            use std::hash::{BuildHasher, Hasher};
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(0x5eed);
            x = h.finish() | 1;
        }
        // xorshift64*
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        s.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    })
}

/// The scripting engine with TableRustin's helpers and limits.
pub fn new_engine() -> Engine {
    let mut e = Engine::new();
    e.set_max_operations(5_000_000)
        .set_max_call_levels(64)
        .set_max_expr_depths(128, 64)
        .set_max_string_size(64 * 1024 * 1024)
        .set_max_array_size(2_000_000)
        .set_max_map_size(100_000);
    e.disable_symbol("eval");
    e.on_print(|_| {});
    e.on_debug(|_, _, _| {});

    e.register_fn("sql_quote", |s: &str| {
        sql::quote_literal(KIND.with(|k| k.get()), Some(s))
    });
    e.register_fn("sql_quote", |_: ()| "NULL".to_string());
    e.register_fn("sql_quote", |n: i64| n.to_string());
    e.register_fn("sql_quote", |n: f64| n.to_string());
    e.register_fn("sql_quote", |b: bool| {
        if b { "TRUE" } else { "FALSE" }.to_string()
    });
    e.register_fn("sql_ident", |s: &str| {
        sql::quote_ident(KIND.with(|k| k.get()), s)
    });
    e.register_fn("json_pretty", |s: &str| -> Dynamic {
        match serde_json::from_str::<serde_json::Value>(s.trim()) {
            Ok(v) if v.is_object() || v.is_array() => {
                serde_json::to_string_pretty(&v).unwrap_or_default().into()
            }
            _ => Dynamic::UNIT,
        }
    });
    e.register_fn("json_string", |s: &str| {
        serde_json::Value::String(s.to_string()).to_string()
    });
    e.register_fn("json_string", |_: ()| "null".to_string());
    e.register_fn("base64_decode", |s: &str| -> Dynamic {
        use base64::Engine as _;
        let t = s.trim();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(t)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(t))
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(t));
        match bytes.ok().and_then(|b| String::from_utf8(b).ok()) {
            Some(text) => text.into(),
            None => Dynamic::UNIT,
        }
    });
    e.register_fn("base64_encode", |s: &str| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(s)
    });
    e.register_fn("format_unix", |secs: i64| -> Dynamic {
        match chrono::DateTime::from_timestamp(secs, 0) {
            Some(t) => t.format("%Y-%m-%d %H:%M:%S UTC").to_string().into(),
            None => Dynamic::UNIT,
        }
    });
    e.register_fn("format_unix_ms", |ms: i64| -> Dynamic {
        match chrono::DateTime::from_timestamp_millis(ms) {
            Some(t) => t.format("%Y-%m-%d %H:%M:%S%.3f UTC").to_string().into(),
            None => Dynamic::UNIT,
        }
    });
    e.register_fn("now_iso", || {
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
    });
    e.register_fn("join", |a: Array, sep: &str| {
        a.iter()
            .map(|v| {
                v.clone()
                    .try_cast::<String>()
                    .unwrap_or_else(|| v.to_string())
            })
            .collect::<Vec<_>>()
            .join(sep)
    });
    e.register_fn("try_int", |s: &str| -> Dynamic {
        s.trim()
            .parse::<i64>()
            .map(Dynamic::from)
            .unwrap_or(Dynamic::UNIT)
    });
    e.register_fn("try_float", |s: &str| -> Dynamic {
        s.trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(Dynamic::from)
            .unwrap_or(Dynamic::UNIT)
    });
    e.register_fn("html_escape", |s: &str| escape_markup(s));
    e.register_fn("xml_escape", |s: &str| escape_markup(s));
    e.register_fn("csv_field", |s: &str| csv_field(s, ','));
    e.register_fn("csv_field", |_: ()| String::new());
    e.register_fn("rand_int", |lo: i64, hi: i64| -> i64 {
        if hi <= lo {
            return lo;
        }
        let span = (hi - lo + 1) as u64;
        lo + (next_random() % span) as i64
    });
    e.register_fn("rand_pick", |a: Array| -> Dynamic {
        if a.is_empty() {
            Dynamic::UNIT
        } else {
            a[(next_random() % a.len() as u64) as usize].clone()
        }
    });
    e
}

fn escape_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn csv_field(s: &str, sep: char) -> String {
    if s.contains([sep, '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn cell_dynamic(c: &Cell) -> Dynamic {
    match c {
        None => Dynamic::UNIT,
        Some(s) => s.clone().into(),
    }
}

/// A script value as a cell: `()` is NULL, anything else its text.
fn dynamic_cell(v: &Dynamic) -> Cell {
    if v.is_unit() {
        None
    } else if let Some(s) = v.clone().try_cast::<String>() {
        Some(s)
    } else {
        Some(v.to_string())
    }
}

fn engine_id(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Postgres => "postgres",
        DbKind::MySql => "mysql",
        DbKind::Sqlite => "sqlite",
        DbKind::DuckDb => "duckdb",
        DbKind::MsSql => "sqlserver",
        DbKind::ClickHouse => "clickhouse",
        DbKind::Snowflake => "snowflake",
        DbKind::Redis => "redis",
        DbKind::MongoDb => "mongodb",
    }
}

// ---------------------------------------------------------------------------
// Calls

/// What an action or exporter is called with.
pub struct Context<'a> {
    pub kind: DbKind,
    pub table: &'a TableRef,
    pub columns: &'a [String],
    pub rows: &'a [Vec<Cell>],
    /// Primary key columns, if known.
    pub keys: &'a [String],
    /// The selected cell, as (row, column) into `rows` and `columns`.
    pub selected: Option<(usize, usize)>,
}

impl Context<'_> {
    fn to_map(&self) -> Map {
        let mut m = Map::new();
        m.insert("engine".into(), engine_id(self.kind).into());
        m.insert("engine_name".into(), self.kind.label().into());
        m.insert("table".into(), self.table.name.clone().into());
        m.insert(
            "schema".into(),
            self.table
                .schema
                .clone()
                .map(Dynamic::from)
                .unwrap_or(Dynamic::UNIT),
        );
        m.insert("table_sql".into(), self.table.qualified(self.kind).into());
        let cols: Array = self.columns.iter().map(|c| c.clone().into()).collect();
        m.insert("columns".into(), cols.into());
        let keys: Array = self.keys.iter().map(|c| c.clone().into()).collect();
        m.insert("keys".into(), keys.into());
        let rows: Array = self
            .rows
            .iter()
            .map(|r| r.iter().map(cell_dynamic).collect::<Array>().into())
            .collect();
        m.insert("rows".into(), rows.into());
        if let Some((r, c)) = self.selected {
            m.insert("row_index".into(), (r as i64).into());
            m.insert("column_index".into(), (c as i64).into());
            m.insert(
                "column".into(),
                self.columns.get(c).cloned().unwrap_or_default().into(),
            );
            let row = self.rows.get(r);
            m.insert(
                "value".into(),
                row.and_then(|row| row.get(c))
                    .map(cell_dynamic)
                    .unwrap_or(Dynamic::UNIT),
            );
            let mut rm = Map::new();
            if let Some(row) = row {
                for (name, v) in self.columns.iter().zip(row) {
                    rm.insert(name.as_str().into(), cell_dynamic(v));
                }
            }
            m.insert("row".into(), rm.into());
        }
        m
    }
}

/// A change an action asks for, staged in the grid for review.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub row: usize,
    pub column: usize,
    pub value: Cell,
}

/// What an action returned.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Outcome {
    pub copy: Option<String>,
    pub query: Option<String>,
    pub message: Option<String>,
    pub edits: Vec<Edit>,
    /// Rows to insert, one value per column; `None` leaves the default.
    pub new_rows: Vec<Vec<Option<Cell>>>,
}

impl Outcome {
    fn from_dynamic(v: Dynamic, columns: &[String]) -> Result<Self> {
        if v.is_unit() {
            return Ok(Self::default());
        }
        if let Some(s) = v.clone().try_cast::<String>() {
            return Ok(Self {
                copy: Some(s),
                ..Self::default()
            });
        }
        let Some(m) = v.try_cast::<Map>() else {
            bail!("the action must return a map, a string or ()");
        };
        let text = |k: &str| {
            m.get(k).filter(|v| !v.is_unit()).map(|v| {
                v.clone()
                    .try_cast::<String>()
                    .unwrap_or_else(|| v.to_string())
            })
        };
        let column_index = |v: &Dynamic| -> Result<usize> {
            if let Some(i) = v.clone().try_cast::<i64>() {
                if i >= 0 && (i as usize) < columns.len() {
                    return Ok(i as usize);
                }
            } else if let Some(name) = v.clone().try_cast::<String>() {
                if let Some(i) = columns.iter().position(|c| *c == name) {
                    return Ok(i);
                }
                bail!("no column named {name}");
            }
            bail!("column must be a name or an index")
        };
        let mut out = Self {
            copy: text("copy"),
            query: text("query"),
            message: text("message"),
            ..Self::default()
        };
        if let Some(list) = m.get("edits").and_then(|v| v.clone().try_cast::<Array>()) {
            for e in list {
                let e = e
                    .try_cast::<Map>()
                    .ok_or_else(|| anyhow!("each edit must be #{{row, column, value}}"))?;
                let row = e
                    .get("row")
                    .and_then(|v| v.clone().try_cast::<i64>())
                    .filter(|r| *r >= 0)
                    .ok_or_else(|| anyhow!("edit needs a row index"))?;
                let column = column_index(e.get("column").unwrap_or(&Dynamic::UNIT))?;
                let value = dynamic_cell(e.get("value").unwrap_or(&Dynamic::UNIT));
                out.edits.push(Edit {
                    row: row as usize,
                    column,
                    value,
                });
            }
        }
        if let Some(list) = m
            .get("new_rows")
            .and_then(|v| v.clone().try_cast::<Array>())
        {
            for r in list {
                let r = r
                    .try_cast::<Map>()
                    .ok_or_else(|| anyhow!("each new row must be a map of column to value"))?;
                let mut row = vec![None; columns.len()];
                for (k, v) in r {
                    let i = columns
                        .iter()
                        .position(|c| c.as_str() == k.as_str())
                        .ok_or_else(|| anyhow!("no column named {k}"))?;
                    row[i] = Some(dynamic_cell(&v));
                }
                out.new_rows.push(row);
            }
        }
        Ok(out)
    }
}

/// A compiled script, cheap to clone and safe to send to a worker thread.
#[derive(Clone)]
pub struct Script {
    engine: Arc<Engine>,
    ast: Arc<AST>,
}

impl Script {
    pub fn compile(engine: Arc<Engine>, source: &str) -> Result<Self> {
        let ast = engine
            .compile(source)
            .map_err(|e| anyhow!("{SCRIPT_FILE}: {e}"))?;
        Ok(Self {
            engine,
            ast: Arc::new(ast),
        })
    }

    fn call(&self, kind: DbKind, function: &str, args: impl rhai::FuncArgs) -> Result<Dynamic> {
        KIND.with(|k| k.set(kind));
        let mut scope = rhai::Scope::new();
        self.engine
            .call_fn::<Dynamic>(&mut scope, &self.ast, function, args)
            .map_err(|e| anyhow!("{function}: {e}"))
    }

    pub fn has_function(&self, name: &str) -> bool {
        self.ast.iter_functions().any(|f| f.name == name)
    }

    pub fn action(&self, function: &str, ctx: &Context) -> Result<Outcome> {
        let v = self.call(ctx.kind, function, (ctx.to_map(),))?;
        Outcome::from_dynamic(v, ctx.columns)
    }

    /// Formats one value. `None` means the formatter does not apply and the
    /// raw value should be shown.
    pub fn format(&self, kind: DbKind, function: &str, value: &str) -> Result<Option<String>> {
        let v = self.call(kind, function, (value.to_string(),))?;
        Ok(if v.is_unit() {
            None
        } else {
            Some(
                v.clone()
                    .try_cast::<String>()
                    .unwrap_or_else(|| v.to_string()),
            )
        })
    }

    pub fn export(&self, function: &str, ctx: &Context) -> Result<String> {
        let v = self.call(ctx.kind, function, (ctx.to_map(),))?;
        v.clone()
            .try_cast::<String>()
            .ok_or_else(|| anyhow!("{function} must return a string"))
    }
}

// ---------------------------------------------------------------------------
// Registry

pub struct Plugin {
    pub manifest: Manifest,
    /// Where an installed plugin lives; `None` for built-in ones.
    pub dir: Option<PathBuf>,
    pub enabled: bool,
    pub script: Option<Script>,
    /// Why the plugin could not be loaded.
    pub error: Option<String>,
}

impl Plugin {
    pub fn builtin(&self) -> bool {
        self.dir.is_none()
    }

    pub fn active(&self) -> bool {
        self.enabled && self.script.is_some()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    disabled: BTreeSet<String>,
    /// Formatter per column, "table.column" → "plugin/function".
    #[serde(default)]
    formats: std::collections::BTreeMap<String, String>,
}

/// One contribution of an enabled plugin, addressed by plugin index.
pub struct Contribution<'a, T> {
    pub plugin: usize,
    pub plugin_name: &'a str,
    pub item: &'a T,
}

pub struct Registry {
    pub plugins: Vec<Plugin>,
    pub dir: PathBuf,
    engine: Arc<Engine>,
    state: State,
}

/// `<config dir>/plugins`.
pub fn default_dir() -> PathBuf {
    crate::config::ConnectionStore::default_path().with_file_name("plugins")
}

fn state_path(dir: &Path) -> PathBuf {
    dir.with_file_name("plugins.json")
}

impl Registry {
    pub fn load_default() -> Self {
        Self::load(default_dir())
    }

    /// Loads the built-in plugins and every folder in `dir`. A broken plugin
    /// is listed with its error instead of stopping the others.
    pub fn load(dir: PathBuf) -> Self {
        let state: State = std::fs::read_to_string(state_path(&dir))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut r = Self {
            plugins: Vec::new(),
            dir,
            engine: Arc::new(new_engine()),
            state,
        };
        for (manifest, script) in BUILTIN {
            let manifest = Manifest::parse(manifest).expect("built-in plugin manifest");
            r.add(manifest, None, Ok(script.to_string()));
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&r.dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        for d in dirs {
            match std::fs::read_to_string(d.join(MANIFEST_FILE))
                .with_context(|| format!("{} has no {MANIFEST_FILE}", d.display()))
                .and_then(|t| Manifest::parse(&t))
            {
                Ok(m) => {
                    if r.plugins.iter().any(|p| p.manifest.id == m.id) {
                        continue;
                    }
                    let src = std::fs::read_to_string(d.join(SCRIPT_FILE))
                        .map_err(|e| anyhow!("{SCRIPT_FILE}: {e}"));
                    r.add(m, Some(d), src);
                }
                Err(e) => {
                    let id = d
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    r.plugins.push(Plugin {
                        manifest: Manifest {
                            id: id.clone(),
                            name: id,
                            version: String::new(),
                            author: String::new(),
                            description: String::new(),
                            actions: vec![],
                            formatters: vec![],
                            exporters: vec![],
                            snippets: vec![],
                        },
                        dir: Some(d),
                        enabled: false,
                        script: None,
                        error: Some(format!("{e:#}")),
                    });
                }
            }
        }
        r
    }

    fn add(&mut self, manifest: Manifest, dir: Option<PathBuf>, source: Result<String>) {
        let compiled = source.and_then(|s| Script::compile(self.engine.clone(), &s));
        let (script, mut error) = match compiled {
            Ok(s) => (Some(s), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        if let Some(s) = &script {
            let missing: Vec<&str> = manifest
                .actions
                .iter()
                .map(|a| a.function.as_str())
                .chain(manifest.formatters.iter().map(|f| f.function.as_str()))
                .chain(manifest.exporters.iter().map(|f| f.function.as_str()))
                .filter(|f| !s.has_function(f))
                .collect();
            if !missing.is_empty() {
                error = Some(format!(
                    "{SCRIPT_FILE} has no function {}",
                    missing.join(", ")
                ));
            }
        }
        let enabled = !self.state.disabled.contains(&manifest.id);
        self.plugins.push(Plugin {
            script: if error.is_none() { script } else { None },
            enabled,
            manifest,
            dir,
            error,
        });
    }

    fn save(&self) -> Result<()> {
        let path = state_path(&self.dir);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(&self.state)?)?;
        Ok(())
    }

    pub fn set_enabled(&mut self, index: usize, enabled: bool) -> Result<()> {
        let p = &mut self.plugins[index];
        p.enabled = enabled;
        if enabled {
            self.state.disabled.remove(&p.manifest.id);
        } else {
            self.state.disabled.insert(p.manifest.id.clone());
        }
        self.save()
    }

    fn active(&self) -> impl Iterator<Item = (usize, &Plugin)> {
        self.plugins.iter().enumerate().filter(|(_, p)| p.active())
    }

    pub fn actions(&self, target: Target) -> Vec<Contribution<'_, ActionDef>> {
        self.active()
            .flat_map(|(i, p)| {
                p.manifest
                    .actions
                    .iter()
                    .filter(move |a| a.target == target)
                    .map(move |a| Contribution {
                        plugin: i,
                        plugin_name: &p.manifest.name,
                        item: a,
                    })
            })
            .collect()
    }

    pub fn formatters(&self) -> Vec<Contribution<'_, FormatterDef>> {
        self.active()
            .flat_map(|(i, p)| {
                p.manifest.formatters.iter().map(move |f| Contribution {
                    plugin: i,
                    plugin_name: &p.manifest.name,
                    item: f,
                })
            })
            .collect()
    }

    pub fn exporters(&self) -> Vec<Contribution<'_, ExporterDef>> {
        self.active()
            .flat_map(|(i, p)| {
                p.manifest.exporters.iter().map(move |f| Contribution {
                    plugin: i,
                    plugin_name: &p.manifest.name,
                    item: f,
                })
            })
            .collect()
    }

    pub fn snippets(&self) -> Vec<&Snippet> {
        self.active()
            .flat_map(|(_, p)| p.manifest.snippets.iter())
            .collect()
    }

    pub fn script(&self, plugin: usize) -> Option<&Script> {
        self.plugins.get(plugin).and_then(|p| p.script.as_ref())
    }

    /// The formatter chosen for a column, as (plugin index, function).
    pub fn column_format(&self, key: &str) -> Option<(usize, &FormatterDef)> {
        let (plugin_id, function) = self.state.formats.get(key)?.split_once('/')?;
        let (i, p) = self.active().find(|(_, p)| p.manifest.id == plugin_id)?;
        let f = p
            .manifest
            .formatters
            .iter()
            .find(|f| f.function == function)?;
        Some((i, f))
    }

    pub fn set_column_format(&mut self, key: &str, choice: Option<(usize, &str)>) {
        match choice {
            Some((plugin, function)) => {
                let id = self.plugins[plugin].manifest.id.clone();
                self.state
                    .formats
                    .insert(key.to_string(), format!("{id}/{function}"));
            }
            None => {
                self.state.formats.remove(key);
            }
        }
        let _ = self.save();
    }

    /// Copies a plugin folder into the plugins folder and loads it. Returns
    /// the plugin's name.
    pub fn install_folder(&mut self, src: &Path) -> Result<String> {
        let manifest = Manifest::parse(
            &std::fs::read_to_string(src.join(MANIFEST_FILE))
                .with_context(|| format!("{} has no {MANIFEST_FILE}", src.display()))?,
        )?;
        let source = std::fs::read_to_string(src.join(SCRIPT_FILE))
            .with_context(|| format!("{} has no {SCRIPT_FILE}", src.display()))?;
        Script::compile(self.engine.clone(), &source)?;
        if self
            .plugins
            .iter()
            .any(|p| p.builtin() && p.manifest.id == manifest.id)
        {
            bail!("{} is a built-in plugin id", manifest.id);
        }
        let dest = self.dir.join(&manifest.id);
        if dest != src {
            if dest.exists() {
                std::fs::remove_dir_all(&dest)?;
            }
            copy_dir(src, &dest)?;
        }
        self.state.disabled.remove(&manifest.id);
        self.save()?;
        let name = manifest.name.clone();
        self.reload();
        Ok(name)
    }

    /// Deletes an installed plugin's folder.
    pub fn uninstall(&mut self, index: usize) -> Result<()> {
        let Some(dir) = self.plugins[index].dir.clone() else {
            bail!("built-in plugins can only be turned off");
        };
        std::fs::remove_dir_all(&dir)?;
        self.reload();
        Ok(())
    }

    pub fn reload(&mut self) {
        *self = Self::load(self.dir.clone());
    }
}

fn copy_dir(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> (tempdir::Dir, Registry) {
        let d = tempdir::Dir::new();
        let r = Registry::load(d.0.join("plugins"));
        (d, r)
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static N: AtomicU32 = AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!(
                    "tr-plugins-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::SeqCst)
                ));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn sample() -> (TableRef, Vec<String>, Vec<Vec<Cell>>) {
        (
            TableRef::new(Some("public"), "users"),
            vec!["id".into(), "name".into(), "email".into()],
            vec![
                vec![Some("1".into()), Some("Ann O'Neil".into()), None],
                vec![Some("2".into()), Some("bob".into()), Some("b@x.io".into())],
            ],
        )
    }

    #[test]
    fn builtins_load_without_errors() {
        let (_d, r) = registry();
        assert_eq!(r.plugins.len(), BUILTIN.len());
        for p in &r.plugins {
            assert!(p.error.is_none(), "{}: {:?}", p.manifest.id, p.error);
            assert!(p.active());
        }
        assert!(!r.actions(Target::Cell).is_empty());
        assert!(!r.actions(Target::Row).is_empty());
        assert!(!r.actions(Target::Table).is_empty());
        assert!(r.formatters().len() >= 5);
        assert!(r.exporters().len() >= 4);
        assert!(r.snippets().len() >= 5);
    }

    #[test]
    fn every_builtin_action_and_exporter_runs() {
        let (_d, r) = registry();
        let (table, columns, rows) = sample();
        for kind in [DbKind::Postgres, DbKind::MySql, DbKind::MsSql] {
            let ctx = Context {
                kind,
                table: &table,
                columns: &columns,
                rows: &rows,
                keys: &[],
                selected: Some((0, 1)),
            };
            for t in [Target::Cell, Target::Row, Target::Table] {
                for a in r.actions(t) {
                    r.script(a.plugin)
                        .unwrap()
                        .action(&a.item.function, &ctx)
                        .unwrap_or_else(|e| panic!("{}: {e}", a.item.title));
                }
            }
            let sample = r
                .actions(Target::Table)
                .into_iter()
                .find(|a| a.item.function == "sample_rows")
                .unwrap();
            let o = r
                .script(sample.plugin)
                .unwrap()
                .action("sample_rows", &ctx)
                .unwrap();
            assert_eq!(o.new_rows.len(), 10);
            assert!(o.new_rows[0][0].is_none() && o.new_rows[0][2].is_some());
            for x in r.exporters() {
                let out = r
                    .script(x.plugin)
                    .unwrap()
                    .export(&x.item.function, &ctx)
                    .unwrap();
                assert!(out.contains("Ann"), "{}: {out}", x.item.title);
            }
        }
    }

    #[test]
    fn insert_action_quotes_for_the_dialect() {
        let (_d, r) = registry();
        let (table, columns, rows) = sample();
        let ctx = Context {
            kind: DbKind::MySql,
            table: &table,
            columns: &columns,
            rows: &rows,
            keys: &[],
            selected: Some((0, 1)),
        };
        let a = r
            .actions(Target::Row)
            .into_iter()
            .find(|a| a.item.function == "copy_insert")
            .unwrap();
        let out = r
            .script(a.plugin)
            .unwrap()
            .action("copy_insert", &ctx)
            .unwrap();
        let sql = out.copy.unwrap();
        assert!(
            sql.starts_with("INSERT INTO `public`.`users` (`id`, `name`, `email`)"),
            "{sql}"
        );
        assert!(
            sql.contains("'Ann O''Neil'") || sql.contains("'Ann O\\'Neil'"),
            "{sql}"
        );
        assert!(sql.contains("NULL"), "{sql}");
    }

    #[test]
    fn update_matches_on_the_primary_key() {
        let (_d, r) = registry();
        let (table, columns, rows) = sample();
        let keys = vec!["email".to_string()];
        let ctx = Context {
            kind: DbKind::Postgres,
            table: &table,
            columns: &columns,
            rows: &rows,
            keys: &keys,
            selected: Some((1, 0)),
        };
        let a = r
            .actions(Target::Row)
            .into_iter()
            .find(|a| a.item.function == "open_update")
            .unwrap();
        let q = r
            .script(a.plugin)
            .unwrap()
            .action("open_update", &ctx)
            .unwrap()
            .query
            .unwrap();
        assert!(q.ends_with("WHERE \"email\" = 'b@x.io';"), "{q}");
        assert!(q.contains("\"id\" = '2'"), "{q}");
    }

    #[test]
    fn edits_and_new_rows_are_parsed() {
        let cols: Vec<String> = vec!["id".into(), "name".into()];
        let engine = Arc::new(new_engine());
        let s = Script::compile(
            engine,
            r#"fn stage(ctx) { #{ edits: [#{row: 1, column: "name", value: "X"}, #{row: 0, column: 0, value: ()}],
                            new_rows: [#{name: "new"}], message: "ok" } }"#,
        )
        .unwrap();
        let table = TableRef::new(None, "t");
        let rows = vec![vec![None, None], vec![None, None]];
        let ctx = Context {
            kind: DbKind::Sqlite,
            table: &table,
            columns: &cols,
            rows: &rows,
            keys: &[],
            selected: None,
        };
        let o = s.action("stage", &ctx).unwrap();
        assert_eq!(
            o.edits,
            vec![
                Edit {
                    row: 1,
                    column: 1,
                    value: Some("X".into())
                },
                Edit {
                    row: 0,
                    column: 0,
                    value: None
                }
            ]
        );
        assert_eq!(o.new_rows, vec![vec![None, Some(Some("new".into()))]]);
        assert_eq!(o.message.as_deref(), Some("ok"));
    }

    #[test]
    fn runaway_scripts_are_stopped() {
        let s = Script::compile(Arc::new(new_engine()), "fn spin(v) { loop {} }").unwrap();
        let err = s
            .format(DbKind::Sqlite, "spin", "x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("spin"), "{err}");
    }

    #[test]
    fn formatters_work() {
        let (_d, r) = registry();
        let f = |func: &str, v: &str| {
            let c = r
                .formatters()
                .into_iter()
                .find(|f| f.item.function == func)
                .unwrap();
            r.script(c.plugin)
                .unwrap()
                .format(DbKind::Postgres, func, v)
                .unwrap()
        };
        assert_eq!(
            f("unix_time", "0").as_deref(),
            Some("1970-01-01 00:00:00 UTC")
        );
        assert_eq!(
            f("unix_time", "1700000000000").as_deref(),
            Some("2023-11-14 22:13:20.000 UTC")
        );
        assert_eq!(f("unix_time", "hello"), None);
        assert_eq!(f("base64", "aGVsbG8=").as_deref(), Some("hello"));
        assert_eq!(f("bytes", "1536").as_deref(), Some("1.5 KB"));
        assert!(f("json", r#"{"a":1}"#).unwrap().contains("\n"));
        assert_eq!(
            f("thousands", "-1234567.5").as_deref(),
            Some("-1,234,567.5")
        );
        assert_eq!(f("thousands", "abc"), None);
        assert_eq!(
            f("masked", "bob@example.com").as_deref(),
            Some("b•••@example.com")
        );
        assert_eq!(
            f("masked", "4111111111111111").as_deref(),
            Some("•••• 1111")
        );
    }

    #[test]
    fn install_disable_and_uninstall() {
        let (d, mut r) = registry();
        let src = d.0.join("src-plugin");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join(MANIFEST_FILE),
            "id = \"shout\"\nname = \"Shout\"\n[[formatter]]\ntitle = \"Upper\"\nfunction = \"up\"\n",
        )
        .unwrap();
        std::fs::write(src.join(SCRIPT_FILE), "fn up(v) { v.to_upper() }").unwrap();
        assert_eq!(r.install_folder(&src).unwrap(), "Shout");
        let i = r
            .plugins
            .iter()
            .position(|p| p.manifest.id == "shout")
            .unwrap();
        assert!(r.plugins[i].active());
        r.set_column_format("t.c", Some((i, "up")));
        assert_eq!(r.column_format("t.c").unwrap().1.title, "Upper");
        r.set_enabled(i, false).unwrap();
        r.reload();
        let i = r
            .plugins
            .iter()
            .position(|p| p.manifest.id == "shout")
            .unwrap();
        assert!(!r.plugins[i].enabled);
        assert!(r.column_format("t.c").is_none());
        r.uninstall(i).unwrap();
        assert!(!r.plugins.iter().any(|p| p.manifest.id == "shout"));
    }

    #[test]
    fn the_starter_example_installs_and_runs() {
        let (_d, mut r) = registry();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/plugins/starter");
        assert_eq!(r.install_folder(&src).unwrap(), "Starter Plugin");
        let i = r
            .plugins
            .iter()
            .position(|p| p.manifest.id == "starter")
            .unwrap();
        assert!(r.plugins[i].error.is_none(), "{:?}", r.plugins[i].error);
        let s = r.script(i).unwrap().clone();
        let table = TableRef::new(None, "posts");
        let columns = vec!["title".to_string(), "note".to_string()];
        let rows = vec![vec![Some("Hello, World! 2026".into()), Some("a;b".into())]];
        let ctx = Context {
            kind: DbKind::Sqlite,
            table: &table,
            columns: &columns,
            rows: &rows,
            keys: &[],
            selected: Some((0, 0)),
        };
        let out = s.action("slugify", &ctx).unwrap();
        assert_eq!(out.edits[0].value.as_deref(), Some("hello-world-2026"));
        assert_eq!(
            s.format(DbKind::Sqlite, "length", "abc")
                .unwrap()
                .as_deref(),
            Some("3 characters")
        );
        assert_eq!(
            s.export("semicolon_csv", &ctx).unwrap(),
            "title;note\nHello, World! 2026;\"a;b\"\n"
        );
        assert!(r.snippets().iter().any(|s| s.trigger == "today"));
    }

    #[test]
    fn broken_plugins_are_listed_with_an_error() {
        let (_d, r0) = registry();
        let bad = r0.dir.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(
            bad.join(MANIFEST_FILE),
            "id = \"bad\"\nname = \"Bad\"\n[[formatter]]\ntitle = \"X\"\nfunction = \"missing\"\n",
        )
        .unwrap();
        std::fs::write(bad.join(SCRIPT_FILE), "fn other(v) { v }").unwrap();
        let r = Registry::load(r0.dir.clone());
        let p = r.plugins.iter().find(|p| p.manifest.id == "bad").unwrap();
        assert!(p.error.as_deref().unwrap().contains("missing"));
        assert!(!p.active());
    }
}
