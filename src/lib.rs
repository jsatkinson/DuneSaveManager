//! Core library for DuneSaveManager: save + character manager for Dune: Awakening solo mode.
//!
//! Solo save layout (as documented by the community, patch 1.5+):
//!   %LOCALAPPDATA%\DuneSandbox\Saved\Cloud\PlayerClientStorage\FLS_retail\<steamid>\
//!     game.db        8-byte header + zlib stream containing a SQLite database
//!     autosave, game_prepatch.db, SOLO\ (Level.json, WornItems.json, fog of war ...)
//!
//! One Steam account = one solo slot, so this tool snapshots/swaps the whole
//! <steamid> folder to give you as many named characters as you like.

use rusqlite::{types::Value, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant, SystemTime},
};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;
#[macro_export]
macro_rules! bail {
    ($($t:tt)*) => { return Err(format!($($t)*).into()) };
}

pub const APP_ID: &str = "1172710";
pub const STEAM64_BASE: u64 = 76561197960265728;
pub const IMG_EXT: [&str; 5] = ["png", "jpg", "jpeg", "bmp", "webp"];

// ───────────────────────── config ─────────────────────────

/// Theme choice for the GUI: follow the OS, or force dark / light.
#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    Auto,
    Dark,
    Light,
}

/// `[ui]` table of settings.toml.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
pub struct UiConfig {
    #[serde(default)]
    pub theme: ThemePref,
}

/// `[window]` table of settings.toml: GUI window geometry remembered between runs.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
pub struct WindowState {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub maximized: bool,
}

/// All settings live in one file: `<config dir>/DuneSaveManager/settings.toml`.
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Config {
    pub saves_root: Option<PathBuf>,
    pub profile: Option<String>,
    pub vault: Option<PathBuf>,
    #[serde(default)]
    pub screenshot_dirs: Vec<PathBuf>,
    pub name_sql: Option<String>,
    pub level_sql: Option<String>,
    /// Game log file (or its folder). Blank = auto-detect `Saved/Logs/DuneSandbox.log`.
    #[serde(default)]
    pub log_path: Option<PathBuf>,
    /// Screenshots on/off. Absent = on. When off, nothing screenshot-related is captured, stored or shown.
    #[serde(default)]
    pub screenshots: Option<bool>,
    /// Environment selected in the GUI (`retail`, `beta`, ...), remembered between runs. Absent = pick automatically.
    #[serde(default)]
    pub env: Option<String>,
    // Tables go last (TOML wants plain values before tables).
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub window: Option<WindowState>,
}

impl Config {
    /// Whether the screenshot feature is on (the default).
    pub fn screenshots_enabled(&self) -> bool {
        self.screenshots.unwrap_or(true)
    }
}

const CONFIG_FILE: &str = "settings.toml";
const CONFIG_HEADER: &str = "# DuneSaveManager settings (shared by the GUI and the CLI).\n\n";

fn config_dir() -> Res<PathBuf> {
    Ok(dirs::config_dir().ok_or("no config dir")?.join("DuneSaveManager"))
}

pub fn config_path() -> Res<PathBuf> {
    Ok(config_dir()?.join(CONFIG_FILE))
}

/// Loads settings.toml. If it does not exist yet but settings from an older version do (config.json, window.json,
/// and ui.json from v1.0.2 pre-releases), they are migrated into it first, silently.
pub fn load_config() -> Config {
    let Ok(dir) = config_dir() else { return Config::default() };
    migrate_legacy_config(&dir);
    fs::read_to_string(dir.join(CONFIG_FILE)).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
}

/// Writes the whole config (atomically: temp file + rename).
pub fn save_config(c: &Config) -> Res<()> {
    let p = config_path()?;
    fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension("toml.tmp");
    fs::write(&tmp, format!("{CONFIG_HEADER}{}", toml::to_string_pretty(c)?))?;
    fs::rename(&tmp, &p)?;
    Ok(())
}

/// Read-modify-write on the file as it is on disk, so independent writers (the settings form, the window tracker,
/// the theme switch, the CLI) don't overwrite each other's parts with stale copies.
pub fn update_config(f: impl FnOnce(&mut Config)) -> Res<()> {
    let mut c = load_config();
    f(&mut c);
    save_config(&c)
}

/// One-time migration from the old JSON files (v1.0.0: config.json + window.json; v1.0.2 pre-releases: ui.json).
/// Runs only when settings.toml is absent. Migrated files are renamed to `*.json.migrated` (kept as a backup, and
/// so the migration never runs twice). A legacy file that can't be parsed is skipped and left untouched.
/// Returns true if settings.toml was created.
pub fn migrate_legacy_config(dir: &Path) -> bool {
    let target = dir.join(CONFIG_FILE);
    if target.exists() {
        return false;
    }
    fn read<T: serde::de::DeserializeOwned>(p: &Path) -> Option<T> {
        serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
    }
    #[derive(Deserialize)]
    struct LegacyUi {
        #[serde(default)]
        theme: ThemePref,
    }
    let (f_cfg, f_win, f_ui) = (dir.join("config.json"), dir.join("window.json"), dir.join("ui.json"));
    let cfg_old: Option<Config> = read(&f_cfg);
    let win_old: Option<WindowState> = read(&f_win);
    let ui_old: Option<LegacyUi> = read(&f_ui);
    if cfg_old.is_none() && win_old.is_none() && ui_old.is_none() {
        return false;
    }
    let mut cfg = cfg_old.clone().unwrap_or_default();
    cfg.window = win_old.clone();
    if let Some(u) = &ui_old {
        cfg.ui.theme = u.theme;
    }
    let tmp = target.with_extension("toml.tmp");
    let written = toml::to_string_pretty(&cfg)
        .ok()
        .and_then(|t| fs::write(&tmp, format!("{CONFIG_HEADER}{t}")).ok())
        .and_then(|_| fs::rename(&tmp, &target).ok());
    if written.is_none() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    for (parsed, f) in [(cfg_old.is_some(), f_cfg), (win_old.is_some(), f_win), (ui_old.is_some(), f_ui)] {
        if parsed {
            let _ = fs::rename(&f, f.with_extension("json.migrated"));
        }
    }
    true
}

pub fn vault_dir(vault: &Option<PathBuf>, cfg: &Config) -> Res<PathBuf> {
    let v = vault
        .clone()
        .or_else(|| cfg.vault.clone())
        .or_else(|| dirs::data_local_dir().map(|d| d.join("DuneSaveManager").join("vault")))
        .ok_or("cannot determine vault folder; pass --vault")?;
    fs::create_dir_all(&v)?;
    Ok(v)
}

// ───────────────────────── detection ─────────────────────────

pub fn steam_roots() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = vec![];
    if cfg!(windows) {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(p) = std::env::var_os(var) {
                v.push(PathBuf::from(p).join("Steam"));
            }
        }
        v.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    }
    if let Some(h) = dirs::home_dir() {
        for rel in [".steam/steam", ".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
            v.push(h.join(rel));
        }
    }
    v.retain(|p| p.exists());
    v.dedup();
    v
}

pub fn steam_libraries() -> Vec<PathBuf> {
    let mut libs = steam_roots();
    let roots = libs.clone();
    for r in roots {
        if let Ok(txt) = fs::read_to_string(r.join("steamapps").join("libraryfolders.vdf")) {
            for line in txt.lines() {
                let t = line.trim();
                if t.starts_with("\"path\"") {
                    let parts: Vec<&str> = t.split('"').collect();
                    if parts.len() > 3 {
                        let p = PathBuf::from(parts[3].replace("\\\\", "\\"));
                        if p.exists() && !libs.contains(&p) {
                            libs.push(p);
                        }
                    }
                }
            }
        }
    }
    libs
}

pub fn fls_candidates() -> Vec<PathBuf> {
    let rel = ["DuneSandbox", "Saved", "Cloud", "PlayerClientStorage", "FLS_retail"];
    let mut out = vec![];
    if cfg!(windows) {
        if let Some(l) = dirs::data_local_dir() {
            out.push(rel.iter().fold(l, |p, s| p.join(s)));
        }
    }
    for lib in steam_libraries() {
        let mut p = lib
            .join("steamapps")
            .join("compatdata")
            .join(APP_ID)
            .join("pfx/drive_c/users/steamuser/AppData/Local");
        for s in rel {
            p.push(s);
        }
        out.push(p);
    }
    out.retain(|p| p.exists());
    out
}

pub fn subdirs(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(p)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

// ───────────────────────── environments ─────────────────────────
//
// Dune keeps one save folder per Funcom Live Services environment, side by side:
//   .../PlayerClientStorage/FLS_retail/<steam id>/game.db
//   .../PlayerClientStorage/FLS_beta/<steam id>/game.db
// An *environment* is the part after `FLS_`, lower-cased ("retail", "beta"); `Retail` is always assumed to exist.
// Every snapshot remembers the environment it was taken from and loads back into it. Putting a snapshot into a
// different environment is an explicit extra step (`resolve_load_target` with another `env`).

pub const DEFAULT_ENV: &str = "retail";
const FLS_PREFIX: &str = "fls_";

fn strip_fls(s: &str) -> Option<&str> {
    let head = s.get(..FLS_PREFIX.len())?;
    head.eq_ignore_ascii_case(FLS_PREFIX).then(|| &s[FLS_PREFIX.len()..])
}

/// Normalizes user input to an environment key: "Beta", "beta" and "FLS_beta" all become "beta".
pub fn norm_env(s: &str) -> String {
    let t = s.trim();
    strip_fls(t).unwrap_or(t).to_lowercase()
}

/// Display name of an environment key: "beta" -> "Beta".
pub fn env_label(key: &str) -> String {
    let mut c = key.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// "FLS_beta" -> Some("beta"); anything else (including a bare "FLS_") -> None.
fn env_key_of_dir(name: &str) -> Option<String> {
    strip_fls(name).filter(|r| !r.is_empty()).map(|r| r.to_lowercase())
}

/// The nearest `FLS_*` folder among a path's ancestors (the path itself included) and its environment key.
fn fls_ancestor(p: &Path) -> Option<(&Path, String)> {
    p.ancestors().find_map(|a| {
        let k = a.file_name().and_then(|n| n.to_str()).and_then(env_key_of_dir)?;
        Some((a, k))
    })
}

/// Environment a save folder belongs to; anything outside an `FLS_*` folder counts as Retail.
pub fn env_of_path(p: &Path) -> String {
    fls_ancestor(p).map(|(_, k)| k).unwrap_or_else(|| DEFAULT_ENV.into())
}

/// Byte range of the environment name inside a path string (`retail` in `...\FLS_retail\123`), for highlighting.
pub fn env_span(path: &str) -> Option<(usize, usize)> {
    let at = path.to_ascii_lowercase().rfind(FLS_PREFIX)?;
    if at > 0 && !matches!(path.as_bytes()[at - 1], b'/' | b'\\') {
        return None;
    }
    let start = at + FLS_PREFIX.len();
    let end = path[start..].find(['/', '\\']).map_or(path.len(), |i| start + i);
    (end > start).then_some((start, end))
}

/// The save location the user configured (or passed with --saves), if any.
fn user_base(saves: &Option<PathBuf>, cfg: &Config) -> Option<PathBuf> {
    saves.clone().or_else(|| cfg.saves_root.clone())
}

fn base_root(saves: &Option<PathBuf>, cfg: &Config) -> Option<PathBuf> {
    user_base(saves, cfg).or_else(|| fls_candidates().into_iter().next())
}

/// The folder that holds the `FLS_*` environment folders (`PlayerClientStorage`), if the save location sits in one.
pub fn env_parent(saves: &Option<PathBuf>, cfg: &Config) -> Option<PathBuf> {
    let base = base_root(saves, cfg)?;
    fls_ancestor(&base)?.0.parent().map(|p| p.to_path_buf())
}

/// An existing `FLS_<env>` folder under `parent` (any letter case), or the path it would be created at.
fn env_dir_in(parent: &Path, key: &str) -> PathBuf {
    subdirs(parent)
        .into_iter()
        .find(|d| d.file_name().and_then(|n| n.to_str()).and_then(env_key_of_dir).as_deref() == Some(key))
        .unwrap_or_else(|| parent.join(format!("FLS_{key}")))
}

fn has_save(dir: &Path) -> bool {
    dir.join("game.db").exists() || subdirs(dir).iter().any(|p| p.join("game.db").exists())
}

/// Environments that currently have a live save on disk (a `game.db` directly in `FLS_<env>` or in a profile folder).
pub fn live_envs(saves: &Option<PathBuf>, cfg: &Config) -> Vec<String> {
    let Some(parent) = env_parent(saves, cfg) else { return vec![] };
    subdirs(&parent)
        .into_iter()
        .filter_map(|d| {
            let k = d.file_name().and_then(|n| n.to_str()).and_then(env_key_of_dir)?;
            has_save(&d).then_some(k)
        })
        .collect()
}

/// Every environment the app knows about: Retail (always), then the others (live save on disk or snapshots in the
/// vault), alphabetically. More than one entry switches the multi-environment features on.
pub fn detected_envs(saves: &Option<PathBuf>, cfg: &Config, metas: &[Meta]) -> Vec<String> {
    let mut others: Vec<String> = live_envs(saves, cfg);
    others.extend(metas.iter().map(|m| m.env()));
    others.retain(|k| k != DEFAULT_ENV);
    others.sort();
    others.dedup();
    let mut v = vec![DEFAULT_ENV.to_string()];
    v.extend(others);
    v
}

/// When the live `game.db` of an environment was last written.
fn env_stamp(saves: &Option<PathBuf>, cfg: &Config, env: &str) -> Option<std::time::SystemTime> {
    let p = resolve_live_in(saves, cfg, env).ok()?;
    fs::metadata(p.join("game.db")).ok()?.modified().ok()
}

/// Environment to start in when none is remembered: the one the configured save location points into (if it is not
/// Retail), else the one whose live `game.db` changed most recently, else Retail.
pub fn default_env(saves: &Option<PathBuf>, cfg: &Config) -> String {
    let live = live_envs(saves, cfg);
    if let Some(b) = user_base(saves, cfg) {
        let k = env_of_path(&b);
        if k != DEFAULT_ENV && live.contains(&k) {
            return k;
        }
    }
    live.into_iter()
        .filter_map(|k| env_stamp(saves, cfg, &k).map(|t| (t, k)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, k)| k)
        .unwrap_or_else(|| DEFAULT_ENV.into())
}

/// The remembered environment if it is still known, else `default_env`.
pub fn pick_env(saves: &Option<PathBuf>, cfg: &Config, envs: &[String]) -> String {
    if let Some(e) = cfg.env.as_deref().map(norm_env) {
        if envs.contains(&e) {
            return e;
        }
    }
    let d = default_env(saves, cfg);
    if envs.contains(&d) { d } else { DEFAULT_ENV.into() }
}

/// Picks the save folder inside `root`. `strict`: a configured profile that is missing is an error instead of
/// falling through to the hint / auto-detection (used for the environment the user configured explicitly).
fn pick_profile(root: &Path, configured: Option<&str>, hint: Option<&str>, strict: bool) -> Res<PathBuf> {
    if root.join("game.db").exists() {
        return Ok(root.to_path_buf());
    }
    if let Some(id) = configured {
        let p = root.join(id);
        if p.exists() {
            return Ok(p);
        }
        if strict {
            bail!("Configured profile {} not found under {}", id, root.display());
        }
    }
    if let Some(id) = hint {
        let p = root.join(id);
        if p.join("game.db").exists() {
            return Ok(p);
        }
    }
    let mut profs: Vec<PathBuf> = subdirs(root).into_iter().filter(|p| p.join("game.db").exists()).collect();
    match profs.len() {
        0 => bail!("No game.db under {} (have you created a solo character yet?)", root.display()),
        1 => Ok(profs.remove(0)),
        _ => {
            let names: Vec<String> = profs.iter().map(|p| p.file_name().unwrap().to_string_lossy().into()).collect();
            bail!("Several profiles found ({}). Choose one: config profile <id>", names.join(", "))
        }
    }
}

/// The live save folder of one environment. The environment the configured location points into resolves exactly as
/// before; the others are looked up next to it (`FLS_<env>`), preferring the same profile (Steam ID) folder.
pub fn resolve_live_in(saves: &Option<PathBuf>, cfg: &Config, env: &str) -> Res<PathBuf> {
    let env = norm_env(env);
    let base = base_root(saves, cfg)
        .ok_or("No Dune save folder found. Run `detect`, or set it with `config saves <path>` / --saves")?;
    let own = fls_ancestor(&base).map(|(d, k)| (d.to_path_buf(), k));
    let base_env = own.as_ref().map(|(_, k)| k.clone()).unwrap_or_else(|| DEFAULT_ENV.into());
    if env == base_env {
        return pick_profile(&base, cfg.profile.as_deref(), None, true);
    }
    let Some((fls, _)) = own else {
        bail!("Environment '{}' needs the standard FLS_* folder layout, but {} is not inside one", env_label(&env), base.display())
    };
    let parent = fls.parent().ok_or("The save location has no parent folder")?;
    let hint = if fls != base && base.join("game.db").exists() {
        base.file_name().and_then(|n| n.to_str()).map(String::from)
    } else {
        None
    };
    pick_profile(&env_dir_in(parent, &env), cfg.profile.as_deref(), hint.as_deref(), false)
}

/// The live save folder of the environment `pick_env` would choose without any GUI state (used by older callers).
pub fn resolve_live(saves: &Option<PathBuf>, cfg: &Config) -> Res<PathBuf> {
    let env = pick_env(saves, cfg, &detected_envs(saves, cfg, &[]));
    resolve_live_in(saves, cfg, &env)
}

/// Where a snapshot gets loaded to in `env`. Normally that is the environment's live save folder. For a non-Retail
/// environment that has no save yet (no `FLS_<env>` folder, or an empty one) the folder is created by `load_snapshot`
/// at the same place Retail uses: `FLS_<env>/<the Steam ID of the Retail save>` (falling back to the snapshot's own
/// profile id). An environment folder that already holds profiles is never guessed at.
pub fn resolve_load_target(saves: &Option<PathBuf>, cfg: &Config, env: &str, snapshot_profile: &str) -> Res<PathBuf> {
    let env = norm_env(env);
    let err = match resolve_live_in(saves, cfg, &env) {
        Ok(p) => return Ok(p),
        Err(e) => e,
    };
    if env == DEFAULT_ENV {
        return Err(err);
    }
    let Some(parent) = env_parent(saves, cfg) else { return Err(err) };
    let dir = env_dir_in(&parent, &env);
    if subdirs(&dir).iter().any(|p| p.join("game.db").exists()) {
        return Err(err);
    }
    let steam_id = match resolve_live_in(saves, cfg, DEFAULT_ENV) {
        // Retail's game.db sits directly in FLS_retail (no Steam ID folder): do the same here.
        Ok(r) if r.file_name().and_then(|n| n.to_str()).and_then(env_key_of_dir).is_some() => return Ok(dir),
        Ok(r) => r.file_name().and_then(|n| n.to_str()).map(String::from),
        Err(_) => None,
    }
    .or_else(|| Some(snapshot_profile.to_string()).filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())));
    match steam_id {
        Some(id) => Ok(dir.join(id)),
        None => bail!("Can't tell which Steam ID folder to create in {}: no Retail save was found to copy it from", dir.display()),
    }
}

/// Build a Command that never pops up a console window on Windows.
pub fn quiet_cmd(prog: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(prog);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

pub fn game_running() -> bool {
    if cfg!(windows) {
        quiet_cmd("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("dunesandbox"))
            .unwrap_or(false)
    } else if let Ok(rd) = fs::read_dir("/proc") {
        rd.filter_map(|e| e.ok()).any(|e| {
            // Only look at the program itself (argv[0]), not at every argument of every process.
            fs::read(e.path().join("cmdline"))
                .map(|b| {
                    let arg0 = b.split(|c| *c == 0).next().unwrap_or(&[]);
                    String::from_utf8_lossy(arg0).to_lowercase().contains("dunesandbox")
                })
                .unwrap_or(false)
        })
    } else {
        false
    }
}

// ───────────────────────── save database ─────────────────────────

/// Decompress game.db (8-byte header + zlib SQLite) into a temp file and open it.
pub struct TempDb {
    conn: Option<Connection>,
    path: PathBuf,
}
impl TempDb {
    fn open(game_db: &Path) -> Res<TempDb> {
        let bytes = fs::read(game_db)?;
        let raw = if bytes.starts_with(b"SQLite format 3\0") {
            bytes
        } else {
            if bytes.len() < 9 {
                bail!("game.db too small");
            }
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(&bytes[8..]).read_to_end(&mut out)?;
            if !out.starts_with(b"SQLite format 3\0") {
                bail!("game.db decompressed but is not SQLite (format changed?)");
            }
            out
        };
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("DuneSaveManager-{}-{}.db", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::write(&path, raw)?;
        let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        Ok(TempDb { conn: Some(conn), path })
    }
    fn c(&self) -> &Connection {
        self.conn.as_ref().unwrap()
    }
}
impl Drop for TempDb {
    fn drop(&mut self) {
        self.conn.take();
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = fs::remove_file(format!("{}{}", self.path.display(), suffix));
        }
    }
}

pub fn qi(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
pub fn first_value(c: &Connection, sql: &str) -> Option<Value> {
    c.query_row(sql, [], |r| r.get::<_, Value>(0)).ok()
}
pub fn v_str(v: Value) -> Option<String> {
    match v {
        Value::Text(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    }
}
pub fn v_int(v: Value) -> Option<i64> {
    match v {
        Value::Integer(i) => Some(i),
        Value::Real(f) => Some(f as i64),
        Value::Text(s) => s.trim().parse().ok(),
        _ => None,
    }
}
pub fn tables(c: &Connection) -> Vec<String> {
    let mut st = match c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name") {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    st.query_map([], |r| r.get::<_, String>(0)).map(|it| it.filter_map(|x| x.ok()).collect()).unwrap_or_default()
}
pub fn columns(c: &Connection, t: &str) -> Vec<String> {
    let mut st = match c.prepare(&format!("PRAGMA table_info({})", qi(t))) {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    st.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|x| x.ok()).collect()).unwrap_or_default()
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct CharInfo {
    pub name: Option<String>,
    pub level: Option<i64>,
    pub name_src: Option<String>,
    pub level_src: Option<String>,
}

pub fn table_score(t: &str) -> i32 {
    let l = t.to_lowercase();
    if ["faction", "guild", "landsraad", "permission", "simulated", "item", "inventor"].iter().any(|b| l.contains(b)) {
        return -1;
    }
    (l.contains("character") as i32) * 3 + (l.contains("player") as i32) * 2 + (l.contains("profile") as i32)
}

pub fn find_json_level(v: &serde_json::Value) -> Option<i64> {
    match v {
        serde_json::Value::Object(m) => {
            for (k, val) in m {
                if k.to_lowercase().contains("level") {
                    if let Some(n) = val.as_i64().or_else(|| val.as_f64().map(|f| f as i64)) {
                        return Some(n);
                    }
                }
            }
            m.values().find_map(find_json_level)
        }
        serde_json::Value::Array(a) => a.iter().find_map(find_json_level),
        _ => None,
    }
}

// ───────────────── property-container decoder (character blobs) ─────────────────
// Format (reverse-engineered by community editors): tag byte, hi nibble = length (or length-of-length),
// lo nibble = type: 3 int, 5 float, 7 string, 8 long string (all decimal/UTF-8 text), 11 array, 12 struct,
// 1/2 bool. Structs are key,value,key,value...; arrays are values.

enum PNode {
    Scalar(String),
    Struct(Vec<(String, PNode)>),
    Array(Vec<PNode>),
}

fn p_len(b: &[u8], i: &mut usize, hi: usize) -> Option<usize> {
    Some(match hi {
        0..=11 => hi,
        12 => {
            let v = *b.get(*i)? as usize;
            *i += 1;
            v
        }
        13 => {
            let v = u16::from_be_bytes(b.get(*i..*i + 2)?.try_into().ok()?) as usize;
            *i += 2;
            v
        }
        14 => {
            let v = u32::from_be_bytes(b.get(*i..*i + 4)?.try_into().ok()?) as usize;
            *i += 4;
            v
        }
        _ => return None,
    })
}

fn p_decode(b: &[u8], i: &mut usize, depth: u32) -> Option<PNode> {
    if depth > 64 {
        return None;
    }
    let t = *b.get(*i)?;
    *i += 1;
    let (hi, lo) = ((t >> 4) as usize, t & 15);
    match lo {
        1 | 2 if hi == 0 => Some(PNode::Scalar(lo.to_string())),
        3 | 5 | 7 | 8 => {
            let n = p_len(b, i, hi)?;
            let raw = b.get(*i..*i + n)?;
            *i += n;
            Some(PNode::Scalar(String::from_utf8_lossy(raw).into_owned()))
        }
        11 | 12 => {
            let n = p_len(b, i, hi)?;
            let end = i.checked_add(n)?;
            if end > b.len() {
                return None;
            }
            if lo == 12 {
                let mut items = vec![];
                while *i < end {
                    let k = match p_decode(b, i, depth + 1)? {
                        PNode::Scalar(k) => k,
                        _ => return None,
                    };
                    items.push((k, p_decode(b, i, depth + 1)?));
                }
                Some(PNode::Struct(items))
            } else {
                let mut items = vec![];
                while *i < end {
                    items.push(p_decode(b, i, depth + 1)?);
                }
                Some(PNode::Array(items))
            }
        }
        _ => None,
    }
}

/// Root struct -> FLevelComponent (array, element [1] is a struct) -> TotalSkillPoints.
pub fn total_skill_points(blob: &[u8]) -> Option<i64> {
    let mut i = 0;
    let root = p_decode(blob, &mut i, 0)?;
    let PNode::Struct(items) = root else { return None };
    let (_, lc) = items.into_iter().find(|(k, _)| k == "FLevelComponent")?;
    let PNode::Array(mut a) = lc else { return None };
    if a.len() < 2 {
        return None;
    }
    let PNode::Struct(st) = a.swap_remove(1) else { return None };
    match st.into_iter().find(|(k, _)| k == "TotalSkillPoints")?.1 {
        PNode::Scalar(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Best-effort extraction. Column names for the solo DB aren't publicly documented,
/// so this is heuristic; use `probe` + `config name-sql / level-sql` to pin it down.
pub fn inspect(profile_dir: &Path, cfg: &Config) -> Res<CharInfo> {
    let db = TempDb::open(&profile_dir.join("game.db"))?;
    let c = db.c();
    let mut info = CharInfo::default();

    if let Some(sql) = cfg.name_sql.as_deref().filter(|s| !s.is_empty()) {
        info.name = first_value(c, sql).and_then(v_str);
        info.name_src = Some("custom SQL".into());
    }
    if let Some(sql) = cfg.level_sql.as_deref().filter(|s| !s.is_empty()) {
        info.level = first_value(c, sql).and_then(v_int);
        info.level_src = Some("custom SQL".into());
    }

    // Exact path (verified by community save editors): the character's name lives in player_state,
    // and its level is TotalSkillPoints + 1 inside the FLevelComponent blob of the pawn's
    // "DuneCharacter" entity (fgl_entities.components).
    if let Some((name, pawn)) = c
        .query_row("SELECT character_name, player_pawn_id FROM player_state ORDER BY id LIMIT 1", [], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?))
        })
        .ok()
    {
        if info.name.is_none() {
            if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
                info.name = Some(n);
                info.name_src = Some("player_state.character_name".into());
            }
        }
        if info.level.is_none() {
            if let Some(pawn) = pawn {
                let blob: Option<Vec<u8>> = c
                    .query_row(
                        "SELECT e.components FROM fgl_entities e JOIN actor_fgl_entities a ON a.entity_id = e.entity_id \
                         WHERE a.actor_id = ?1 AND a.slot_name = 'DuneCharacter' LIMIT 1",
                        [pawn],
                        |r| r.get(0),
                    )
                    .ok();
                if let Some(pts) = blob.as_deref().and_then(total_skill_points) {
                    info.level = Some(pts + 1);
                    info.level_src = Some("FLevelComponent.TotalSkillPoints + 1".into());
                }
            }
        }
    }

    let mut ts: Vec<(i32, String)> = tables(c).into_iter().map(|t| (table_score(&t), t)).filter(|(s, _)| *s > 0).collect();
    ts.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, t) in &ts {
        let cols = columns(c, t);
        let pick = |prefs: &[&str]| prefs.iter().find_map(|p| cols.iter().find(|c| c.to_lowercase() == *p).cloned());
        if info.name.is_none() {
            if let Some(col) = pick(&["char_name", "character_name", "charactername", "player_name", "playername", "name"]) {
                let sql = format!("SELECT {c} FROM {t} WHERE typeof({c})='text' AND {c}<>'' LIMIT 1", c = qi(&col), t = qi(t));
                if let Some(s) = first_value(c, &sql).and_then(v_str) {
                    info.name = Some(s);
                    info.name_src = Some(format!("{t}.{col}"));
                }
            }
        }
    }
    Ok(info)
}

pub fn probe_text(profile_dir: &Path) -> Res<String> {
    use std::fmt::Write as _;
    let db = TempDb::open(&profile_dir.join("game.db"))?;
    let c = db.c();
    let ts = tables(c);
    let mut o = String::new();
    writeln!(o, "{} tables. Candidate columns (table.column = sample):\n", ts.len())?;
    let kw = ["name", "level", "xp", "exp", "char"];
    for t in &ts {
        for col in columns(c, t) {
            let l = col.to_lowercase();
            if kw.iter().any(|k| l.contains(k)) {
                let sample = first_value(c, &format!("SELECT {} FROM {} WHERE {} IS NOT NULL LIMIT 1", qi(&col), qi(t), qi(&col)))
                    .map(|v| match v {
                        Value::Text(s) => format!("{:?}", s.chars().take(40).collect::<String>()),
                        Value::Integer(i) => i.to_string(),
                        Value::Real(f) => f.to_string(),
                        Value::Blob(b) => format!("<blob {} bytes>", b.len()),
                        Value::Null => "NULL".into(),
                    })
                    .unwrap_or_else(|| "-".into());
                writeln!(o, "  {t}.{col} = {sample}")?;
            }
        }
    }
    writeln!(o, "\nAll tables:\n  {}", ts.join(", "))?;
    let solo = profile_dir.join("SOLO");
    if solo.exists() {
        writeln!(o, "\nSOLO/ files:")?;
        for e in fs::read_dir(&solo)?.filter_map(|e| e.ok()) {
            writeln!(o, "  {}", e.file_name().to_string_lossy())?;
        }
    }
    Ok(o)
}


// ───────────────────── game log: when is it safe to copy? ─────────────────────
// While the game runs it writes game.db every ~60 s and logs
//   [2026.11.14-07.20.05:771]...LogLowLevelPersistence: Display: DB(game.db:0): SaveDatabase - Database saved to disk. Saving again in 60 seconds.
// A copy is safe if the last logged save was < 45 s ago (the next one is still 15+ s away),
// or > 75 s ago (saving has stalled). In between, wait.

pub const SAFE_BEFORE: f64 = 45.0;
pub const SAFE_AFTER: f64 = 75.0;

pub fn log_dirs(live: &Path, cfg: &Config) -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(p) = &cfg.log_path {
        v.push(p.clone());
    }
    for a in live.ancestors() {
        if a.file_name().map_or(false, |n| n == "Saved") {
            v.push(a.join("Logs"));
        }
    }
    if let Some(l) = dirs::data_local_dir() {
        v.push(l.join("DuneSandbox").join("Saved").join("Logs"));
    }
    v
}

pub fn find_log(live: &Path, cfg: &Config) -> Option<PathBuf> {
    for d in log_dirs(live, cfg) {
        if d.is_file() {
            return Some(d);
        }
        let main = d.join("DuneSandbox.log");
        if main.is_file() {
            return Some(main);
        }
        let newest = fs::read_dir(&d).ok().and_then(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().map_or(false, |x| x == "log"))
                .filter(|p| !p.file_name().map_or(false, |n| n.to_string_lossy().to_lowercase().contains("backup")))
                .filter_map(|p| fs::metadata(&p).and_then(|m| m.modified()).ok().map(|t| (t, p)))
                .max_by_key(|(t, _)| *t)
                .map(|(_, p)| p)
        });
        if newest.is_some() {
            return newest;
        }
    }
    None
}

/// "[2026.11.14-07.20.05:771]..." -> timestamp
pub fn parse_log_ts(line: &str) -> Option<chrono::NaiveDateTime> {
    let s = line.trim_start().strip_prefix('[')?;
    let ts = &s[..s.find(']')?];
    let (main, ms) = ts.rsplit_once(':')?;
    let dt = chrono::NaiveDateTime::parse_from_str(main, "%Y.%m.%d-%H.%M.%S").ok()?;
    let ms: i64 = ms.trim().parse().ok()?;
    Some(dt + chrono::Duration::milliseconds(ms))
}

pub fn is_db_save_line(line: &str) -> bool {
    // "...DB(game.db:0): SaveDatabase - Database saved to disk. Saving again in 60 seconds."
    // Lines tagged with some other database (DB(other.db:0)) are ignored.
    line.contains("SaveDatabase - Database saved to disk") && (line.contains("game.db") || !line.contains("DB("))
}

/// Timestamp of the most recent "Database saved to disk" line. Searches backwards from the end of the
/// log in growing windows (2 MB, 8 MB, ... up to the whole file), so a chatty log can't hide it.
pub fn last_db_save(log: &Path) -> Option<chrono::NaiveDateTime> {
    let mut f = fs::File::open(log).ok()?;
    let len = f.metadata().ok()?.len();
    let mut size: u64 = 2_000_000;
    loop {
        let start = len.saturating_sub(size);
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        (&mut f).take(len - start).read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        if let Some(ts) = text.lines().rev().filter(|l| is_db_save_line(l)).find_map(parse_log_ts) {
            return Some(ts);
        }
        if start == 0 || size >= 512_000_000 {
            return None;
        }
        size *= 4;
    }
}

fn secs_between(now: chrono::NaiveDateTime, ts: chrono::NaiveDateTime) -> f64 {
    (now - ts).num_milliseconds() as f64 / 1000.0
}

/// Seconds since `ts`. Unreal writes log timestamps in UTC; if that gives an implausible age,
/// fall back to reading them as local time.
pub fn secs_since(ts: chrono::NaiveDateTime) -> f64 {
    let ok = |x: f64| (-5.0..=3600.0).contains(&x);
    let utc = secs_between(chrono::Utc::now().naive_utc(), ts);
    if ok(utc) {
        return utc;
    }
    let local = secs_between(chrono::Local::now().naive_local(), ts);
    if ok(local) {
        local
    } else {
        utc
    }
}

#[derive(Debug, PartialEq)]
pub enum Timing {
    Safe,
    Wait(f64),
}

pub fn timing_for_age(age: f64) -> Timing {
    if age < SAFE_BEFORE || age > SAFE_AFTER {
        Timing::Safe
    } else {
        Timing::Wait(SAFE_AFTER - age)
    }
}

/// Decompress the copied game.db and run SQLite's quick_check (catches a torn copy).
///
/// quick_check returns one row per problem ("ok" when clean). Newer SQLite versions also report
/// NOT NULL constraint violations ("NULL value in table.column"). Those are not file corruption:
/// the game itself writes such rows, so they are ignored here. Only structural problems fail.
pub fn verify_db(profile_dir: &Path) -> Res<()> {
    let db = TempDb::open(&profile_dir.join("game.db"))?;
    let mut stmt = db.c().prepare("PRAGMA quick_check")?;
    let rows: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<_, _>>()?;
    drop(stmt);
    let problems: Vec<&String> = rows.iter().filter(|r| r.as_str() != "ok" && !r.starts_with("NULL value in ")).collect();
    if !problems.is_empty() {
        let shown: Vec<&str> = problems.iter().take(5).map(|s| s.as_str()).collect();
        bail!("database check failed: {}", shown.join("; "));
    }
    Ok(())
}

/// Snapshot the live save. With the game closed it copies right away. With the game running it
/// waits for a safe moment (see above), copies, then re-checks that no database save landed during
/// the copy and that the copy is a valid database; otherwise it retries.
/// `wait = false` skips the timing and copies immediately (CLI --force).
pub fn safe_snapshot(
    vault: &Path,
    name: &str,
    live: &Path,
    cfg: &Config,
    note: Option<String>,
    shot: Shot,
    wait: bool,
    progress: &mut dyn FnMut(String),
) -> Res<Meta> {
    let snap = vault.join(name);
    if snap.exists() {
        bail!("Snapshot '{}' already exists (delete it first or pick another name)", name);
    }
    if !wait || !game_running() {
        let m = take_snapshot(vault, name, live, cfg, note, shot)?;
        if let Err(e) = verify_db(&snap.join("data")) {
            let _ = fs::remove_dir_all(&snap);
            bail!("Copied save failed verification: {e}");
        }
        return Ok(m);
    }
    let log = find_log(live, cfg).ok_or("The game is running but its log file wasn't found. Close the game, or set the log path in Settings.")?;
    let mut last_err = String::new();
    for attempt in 1..=3 {
        let deadline = Instant::now() + Duration::from_secs(150);
        // Only wait if the log shows a database save 45..75 s ago. No such line at all -> nothing to wait for.
        let before = loop {
            match last_db_save(&log) {
                None => break None,
                Some(ts) => match timing_for_age(secs_since(ts)) {
                    Timing::Safe => break Some(ts),
                    Timing::Wait(s) => progress(format!("Waiting for a safe moment to copy ({:.0} s)…", s)),
                },
            }
            if Instant::now() > deadline {
                bail!("Timed out waiting for the game's database save. Is the game paused or still loading?");
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        progress("Copying…".into());
        let r = take_snapshot(vault, name, live, cfg, note.clone(), shot.clone());
        let landed = last_db_save(&log) != before;
        match r {
            Ok(m) if !landed && verify_db(&snap.join("data")).is_ok() => return Ok(m),
            Ok(_) => last_err = "the game saved while copying".into(),
            Err(e) => last_err = e.to_string(),
        }
        let _ = fs::remove_dir_all(&snap);
        progress(format!("Copy was not clean ({last_err}); retrying ({attempt}/3)…"));
    }
    bail!("Couldn't get a clean copy after 3 tries ({last_err})")
}

// ───────────────────── screenshot of the running game window ─────────────────────

/// PIDs of running DuneSandbox processes (Windows), from `tasklist`.
#[cfg(windows)]
fn game_pids() -> Vec<u32> {
    let Ok(out) = quiet_cmd("tasklist").args(["/FO", "CSV", "/NH"]).output() else { return vec![] };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            // "DuneSandbox-Win64-Shipping.exe","12345","Console","1","1,234,567 K"
            let mut it = l.split("\",\"");
            let name = it.next()?.trim_matches('"').to_lowercase();
            let pid = it.next()?.trim_matches('"').parse::<u32>().ok()?;
            name.contains("dunesandbox").then_some(pid)
        })
        .collect()
}

/// Capture the Dune window (Windows only; uses Windows Graphics Capture, so it also works when the
/// window is covered by another one, but not when minimized). Returns a temporary JPEG path.
/// The error text says what was actually wrong.
pub fn capture_game_shot() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let pids = game_pids();
        if pids.is_empty() {
            return Err("no DuneSandbox process found".into());
        }
        let wins = xcap::Window::all().map_err(|e| format!("couldn't list windows: {e}"))?;
        let mut best: Option<(u64, xcap::Window)> = None;
        let (mut minimized, mut tiny) = (0, 0);
        let mut seen: Vec<String> = vec![];
        for w in wins {
            let pid = w.pid().unwrap_or(0);
            // xcap's app_name() is the exe's FileDescription ("Dune: Awakening"), not the file name, so match by PID.
            let by_pid = pids.contains(&pid);
            let by_name = w.app_name().unwrap_or_default().to_lowercase().contains("dune");
            if !by_pid && !by_name {
                continue;
            }
            let (ww, hh) = (w.width().unwrap_or(0), w.height().unwrap_or(0));
            seen.push(format!("'{}' {}x{}", w.title().unwrap_or_default(), ww, hh));
            if w.is_minimized().unwrap_or(false) {
                minimized += 1;
                continue;
            }
            if ww < 320 || hh < 200 {
                tiny += 1;
                continue;
            }
            let score = ww as u64 * hh as u64 + if by_pid { 1 << 40 } else { 0 };
            if best.as_ref().map_or(true, |(a, _)| score > *a) {
                best = Some((score, w));
            }
        }
        let Some((_, w)) = best else {
            return Err(if minimized > 0 {
                "the game window is minimized (restore it, or use borderless/windowed mode)".into()
            } else {
                format!("no capturable game window (game pids {:?}; candidate windows: {}; too small: {})", pids, if seen.is_empty() { "none".into() } else { seen.join(", ") }, tiny)
            });
        };
        let mut frame = None;
        let mut last = String::new();
        for _ in 0..3 {
            match w.capture_image() {
                Ok(f) => {
                    frame = Some(f);
                    break;
                }
                Err(e) => {
                    last = e.to_string();
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
        let frame = frame.ok_or_else(|| format!("Windows Graphics Capture failed: {last} (the game may not be presenting frames while unfocused; try borderless/windowed mode)"))?;
        let (fw, fh) = (frame.width(), frame.height());
        let img = image::RgbaImage::from_raw(fw, fh, frame.into_raw()).ok_or("unexpected frame size")?;
        let brightness: u64 = img.pixels().step_by(97).map(|p| p.0[0].max(p.0[1]).max(p.0[2]) as u64).sum();
        let samples = (img.pixels().len() as u64 / 97).max(1);
        if brightness / samples < 6 {
            return Err("the capture came back black (exclusive fullscreen can't be captured; use borderless/windowed mode)".into());
        }
        let rgb = image::DynamicImage::ImageRgba8(img).thumbnail(2560, 1440).to_rgb8();
        let path = std::env::temp_dir().join(format!("DuneSaveManager-shot-{}.jpg", std::process::id()));
        rgb.save(&path).map_err(|e| e.to_string())?;
        Ok(path)
    }
    #[cfg(not(windows))]
    {
        Err("window capture is only available on Windows".into())
    }
}

/// Screenshot choice for "automatic": the game window if it is running, else the newest Steam screenshot.
/// Returns (shot, temp file to delete afterwards, message if the window capture failed).
pub fn auto_shot(max_age_hours: u64) -> (Shot, Option<PathBuf>, Option<String>) {
    if game_running() {
        match capture_game_shot() {
            Ok(p) => return (Shot::File(p.clone()), Some(p), None),
            Err(e) => return (Shot::Auto(max_age_hours), None, Some(format!("Window capture failed: {e}"))),
        }
    }
    (Shot::Auto(max_age_hours), None, None)
}

// ───────────────────────── screenshots ─────────────────────────

pub fn screenshot_dirs(profile_dir: &Path, cfg: &Config) -> Vec<PathBuf> {
    let mut v = cfg.screenshot_dirs.clone();
    let acct = profile_dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|id| *id >= STEAM64_BASE)
        .map(|id| (id - STEAM64_BASE).to_string());
    for root in steam_roots() {
        let ud = root.join("userdata");
        let accts: Vec<PathBuf> = match &acct {
            Some(a) => vec![ud.join(a)],
            None => subdirs(&ud),
        };
        for a in accts {
            v.push(a.join("760").join("remote").join(APP_ID).join("screenshots"));
        }
    }
    // Unreal Engine default screenshot location
    if let Some(l) = dirs::data_local_dir() {
        v.push(l.join("DuneSandbox").join("Saved").join("Screenshots"));
    }
    if let Some(d) = dirs::document_dir() {
        v.push(d.join("DuneAwakening"));
    }
    v.retain(|p| p.exists());
    v
}

pub fn collect_images(dir: &Path, depth: u32, out: &mut Vec<(SystemTime, PathBuf)>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                if depth > 0 && p.file_name().map(|n| n != "thumbnails").unwrap_or(true) {
                    collect_images(&p, depth - 1, out);
                }
            } else if p.extension().and_then(|x| x.to_str()).map(|x| IMG_EXT.contains(&x.to_lowercase().as_str())).unwrap_or(false) {
                if let Ok(m) = e.metadata().and_then(|m| m.modified()) {
                    out.push((m, p));
                }
            }
        }
    }
}

pub fn newest_screenshot(profile_dir: &Path, cfg: &Config, max_age_hours: u64) -> Option<PathBuf> {
    let mut imgs = vec![];
    for d in screenshot_dirs(profile_dir, cfg) {
        collect_images(&d, 2, &mut imgs);
    }
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(max_age_hours * 3600))?;
    imgs.into_iter().filter(|(t, _)| *t >= cutoff).max_by_key(|(t, _)| *t).map(|(_, p)| p)
}

// ───────────────────────── vault ─────────────────────────

#[derive(Serialize, Deserialize, Clone)]
pub struct Meta {
    pub name: String,
    pub created: String,
    pub unix: i64,
    pub note: Option<String>,
    pub character: CharInfo,
    pub screenshot: Option<String>,
    pub bytes: u64,
    pub source_profile: String,
    /// Environment (`retail`, `beta`, ...) the snapshot was taken from. Absent in snapshots made before environments
    /// existed; those count as Retail.
    #[serde(default)]
    pub source_env: Option<String>,
}

impl Meta {
    /// The environment this snapshot belongs to (Retail when unknown).
    pub fn env(&self) -> String {
        self.source_env.as_deref().map(norm_env).filter(|e| !e.is_empty()).unwrap_or_else(|| DEFAULT_ENV.into())
    }
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with('.')
        && n.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c))
}

pub fn copy_dir(src: &Path, dst: &Path) -> Res<u64> {
    fs::create_dir_all(dst)?;
    let mut total = 0;
    for e in fs::read_dir(src)? {
        let e = e?;
        let (s, d) = (e.path(), dst.join(e.file_name()));
        if s.is_dir() {
            total += copy_dir(&s, &d)?;
        } else {
            total += fs::copy(&s, &d)?;
        }
    }
    Ok(total)
}
pub fn clear_dir(dir: &Path) -> Res<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            fs::remove_dir_all(&p)?;
        } else {
            fs::remove_file(&p)?;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub enum Shot {
    None,
    Auto(u64),
    File(PathBuf),
}

/// Small JPEG next to the screenshot, so the GUI never uploads a full 4K texture per card.
pub fn ensure_thumb(snap: &Path, shot: &str) -> Option<PathBuf> {
    let t = snap.join("thumb.jpg");
    if t.exists() {
        return Some(t);
    }
    let img = image::open(snap.join(shot)).ok()?;
    img.thumbnail(560, 315).to_rgb8().save_with_format(&t, image::ImageFormat::Jpeg).ok()?;
    Some(t)
}

pub fn attach_shot(snap: &Path, file: &Path) -> Res<String> {
    let _ = fs::remove_file(snap.join("thumb.jpg"));
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("png").to_lowercase();
    for e in IMG_EXT {
        let _ = fs::remove_file(snap.join(format!("screenshot.{e}")));
    }
    let name = format!("screenshot.{ext}");
    fs::copy(file, snap.join(&name))?;
    Ok(name)
}

pub fn take_snapshot(vault: &Path, name: &str, live: &Path, cfg: &Config, note: Option<String>, shot: Shot) -> Res<Meta> {
    let snap = vault.join(name);
    if snap.exists() {
        bail!("Snapshot '{}' already exists (delete it first or pick another name)", name);
    }
    fs::create_dir_all(&snap)?;
    let bytes = match copy_dir(live, &snap.join("data")) {
        Ok(b) => b,
        Err(e) => {
            let _ = fs::remove_dir_all(&snap);
            return Err(e);
        }
    };
    // Read name/level from the copy: the live game.db may be mid-write while the game runs.
    let character = match inspect(&snap.join("data"), cfg) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("warning: couldn't read game.db ({e}); saved files anyway without character info");
            CharInfo::default()
        }
    };
    let shot = if cfg.screenshots_enabled() { shot } else { Shot::None };
    let screenshot = match shot {
        Shot::None => None,
        Shot::File(f) => match attach_shot(&snap, &f) {
            Ok(n) => Some(n),
            Err(e) => {
                let _ = fs::remove_dir_all(&snap);
                return Err(e);
            }
        },
        Shot::Auto(h) => newest_screenshot(live, cfg, h).and_then(|f| attach_shot(&snap, &f).ok()),
    };
    let now = chrono::Local::now();
    let meta = Meta {
        name: name.into(),
        created: now.format("%Y-%m-%d %H:%M").to_string(),
        unix: now.timestamp(),
        note,
        character,
        screenshot,
        bytes,
        source_profile: live.file_name().map(|n| n.to_string_lossy().into()).unwrap_or_default(),
        source_env: Some(env_of_path(live)),
    };
    if let Err(e) = fs::write(snap.join("meta.json"), serde_json::to_string_pretty(&meta)?) {
        let _ = fs::remove_dir_all(&snap);
        return Err(e.into());
    }
    Ok(meta)
}

pub fn read_meta(vault: &Path, name: &str) -> Res<Meta> {
    let p = vault.join(name).join("meta.json");
    let s = fs::read_to_string(&p).map_err(|_| format!("No snapshot named '{name}'"))?;
    Ok(serde_json::from_str(&s)?)
}
pub fn all_meta(vault: &Path) -> Vec<Meta> {
    let mut v: Vec<Meta> = subdirs(vault)
        .iter()
        .filter_map(|d| fs::read_to_string(d.join("meta.json")).ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    v.sort_by_key(|m| std::cmp::Reverse(m.unix));
    v
}

/// Replace the save in `live` with a snapshot; returns the name of the auto-backup of what was there (tagged with the
/// environment of `live`), or None when `live` was missing or empty and there was nothing to back up. A missing `live`
/// folder is created.
pub fn load_snapshot(vault: &Path, name: &str, live: &Path, cfg: &Config) -> Res<Option<String>> {
    read_meta(vault, name)?;
    let data = vault.join(name).join("data");
    if !data.exists() {
        bail!("Snapshot data folder is missing");
    }
    let has_live = fs::read_dir(live).map_or(false, |mut d| d.next().is_some());
    let auto = if has_live {
        let auto = format!("_auto-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        take_snapshot(vault, &auto, live, cfg, Some(format!("auto-backup before loading '{name}'")), Shot::None)?;
        Some(auto)
    } else {
        None
    };
    fs::create_dir_all(live)?;
    clear_dir(live)?;
    copy_dir(&data, live)?;
    Ok(auto)
}

/// Default snapshot name: "<character>-NN" with the next free two-digit number (01, 02, ...).
pub fn suggest_name(vault: &Path, character: Option<&str>) -> String {
    let cleaned: String = character
        .unwrap_or("")
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || " ._-".contains(c) { c } else { '_' })
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == '.' || c == ' ').to_string();
    let base = if cleaned.is_empty() || cleaned.starts_with("_auto") { "save".to_string() } else { cleaned };
    let prefix = format!("{}-", base.to_lowercase());
    let max = subdirs(vault)
        .iter()
        .filter_map(|d| d.file_name().and_then(|n| n.to_str()).map(|n| n.to_lowercase()))
        .filter_map(|n| n.strip_prefix(&prefix).and_then(|r| r.parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    format!("{base}-{:02}", max + 1)
}

/// Delete every automatic backup (`_auto-*`); returns how many were removed.
pub fn delete_autosaves(vault: &Path) -> Res<usize> {
    let mut n = 0;
    for d in subdirs(vault) {
        if d.file_name().and_then(|f| f.to_str()).map_or(false, |f| f.starts_with("_auto-")) {
            fs::remove_dir_all(&d)?;
            n += 1;
        }
    }
    Ok(n)
}

/// Like `delete_autosaves`, but only the automatic backups that belong to one environment.
pub fn delete_autosaves_in(vault: &Path, env: &str) -> Res<usize> {
    let env = norm_env(env);
    let mut n = 0;
    for m in all_meta(vault).into_iter().filter(|m| m.name.starts_with("_auto-") && m.env() == env) {
        fs::remove_dir_all(vault.join(&m.name))?;
        n += 1;
    }
    Ok(n)
}

pub fn delete_snapshot(vault: &Path, name: &str) -> Res<()> {
    read_meta(vault, name)?;
    fs::remove_dir_all(vault.join(name))?;
    Ok(())
}

/// Rename a snapshot (its folder and the name stored in meta.json). Fails if the new name is invalid,
/// reserved for automatic backups, or already taken.
pub fn rename_snapshot(vault: &Path, old: &str, new: &str) -> Res<()> {
    let new = new.trim();
    let mut meta = read_meta(vault, old)?;
    if new == old {
        return Ok(());
    }
    if !valid_name(new) {
        bail!("Name may only contain letters, digits, spaces, . _ -");
    }
    if new.starts_with("_auto-") {
        bail!("'_auto-' is reserved for automatic backups");
    }
    // A name that differs only in case is the same folder on Windows; allow it as a plain case change.
    let taken = |n: &str| subdirs(vault).iter().any(|d| d.file_name().and_then(|f| f.to_str()).map_or(false, |f| f == n));
    if taken(new) || (!new.eq_ignore_ascii_case(old) && vault.join(new).exists()) {
        bail!("Snapshot '{}' already exists", new);
    }
    fs::rename(vault.join(old), vault.join(new))?;
    meta.name = new.to_string();
    let written = serde_json::to_string_pretty(&meta)
        .map_err(|e| e.to_string())
        .and_then(|j| fs::write(vault.join(new).join("meta.json"), j).map_err(|e| e.to_string()));
    if let Err(e) = written {
        let _ = fs::rename(vault.join(new), vault.join(old));
        bail!("Couldn't update the snapshot's metadata: {e}");
    }
    Ok(())
}

pub fn set_screenshot(vault: &Path, name: &str, file: &Path) -> Res<()> {
    let mut m = read_meta(vault, name)?;
    m.screenshot = Some(attach_shot(&vault.join(name), file)?);
    fs::write(vault.join(name).join("meta.json"), serde_json::to_string_pretty(&m)?)?;
    Ok(())
}

pub fn confirm(q: &str) -> bool {
    print!("{q} [y/N] ");
    let _ = io::stdout().flush();
    let mut s = String::new();
    io::stdin().read_line(&mut s).is_ok() && s.trim().eq_ignore_ascii_case("y")
}
pub fn fmt_char(c: &CharInfo) -> (String, String) {
    (
        c.name.clone().unwrap_or_else(|| "?".into()),
        c.level.map(|l| l.to_string()).unwrap_or_else(|| "?".into()),
    )
}
pub fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// HTML gallery of the snapshots; `with_shots = false` leaves the screenshots (and their placeholders) out.
pub fn gallery(vault: &Path, with_shots: bool) -> Res<PathBuf> {
    let mut cards = String::new();
    for m in all_meta(vault) {
        let (n, l) = fmt_char(&m.character);
        let img = match &m.screenshot {
            _ if !with_shots => String::new(),
            Some(s) => format!("<img src=\"{}/{}\" loading=\"lazy\">", esc(&m.name), esc(s)),
            None => "<div class=\"noshot\">no screenshot</div>".into(),
        };
        cards.push_str(&format!(
            "<div class=\"card\">{img}<div class=\"b\"><h2>{}</h2><p class=\"c\">{} &middot; Level {}</p><p class=\"m\">{} &middot; {}</p>{}</div></div>\n",
            esc(&m.name), esc(&n), esc(&l), esc(&m.created), mb(m.bytes),
            m.note.as_deref().map(|x| format!("<p class=\"n\">{}</p>", esc(x))).unwrap_or_default()
        ));
    }
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>Dune solo saves</title><style>\
        body{{margin:0;padding:2rem;background:#1b1612;color:#e9dcc3;font:15px system-ui,sans-serif}}\
        h1{{margin:0 0 1.5rem;color:#e0a458;letter-spacing:.05em}}\
        .grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(300px,1fr));gap:1.2rem}}\
        .card{{background:#2a221b;border:1px solid #4a3b2c;border-radius:10px;overflow:hidden}}\
        img,.noshot{{width:100%;aspect-ratio:16/9;object-fit:cover;display:block;background:#120e0b}}\
        .noshot{{display:flex;align-items:center;justify-content:center;color:#7d6c58}}\
        .b{{padding:.8rem 1rem}}h2{{margin:0;font-size:1.1rem}}.c{{margin:.3rem 0;color:#e0a458}}\
        .m{{margin:0;color:#9c8a74;font-size:.85rem}}.n{{margin:.5rem 0 0;font-style:italic}}\
        </style><h1>Dune: Awakening &mdash; solo characters</h1><div class=grid>\n{cards}</div>"
    );
    let p = vault.join("gallery.html");
    fs::write(&p, html)?;
    Ok(p)
}

pub fn open_path(p: &Path) {
    let _ = if cfg!(windows) {
        quiet_cmd("explorer").arg(p).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(p).spawn()
    } else {
        Command::new("xdg-open").arg(p).spawn()
    };
}