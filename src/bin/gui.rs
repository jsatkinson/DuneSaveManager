#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use dune_save_manager::*;
use eframe::egui::{self, Align2, Color32, FontId, RichText, Sense, Vec2};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

/// Colors that can't come from egui's own visuals (accent text, status colors, colored buttons).
/// Every entry has a dark and a light variant so both themes keep readable contrast
/// (text colors target >= 4.5:1 on the panel background, button fills >= 4.5:1 against white text).
#[derive(Clone, Copy)]
struct Palette {
    accent: Color32,
    running: Color32,
    ok: Color32,
    err: Color32,
    muted: Color32,
    save_fill: Color32,
    delete_fill: Color32,
    load_fill: Color32,
    no_shot_bg: Color32,
}

impl Palette {
    fn for_visuals(v: &egui::Visuals) -> Self {
        if v.dark_mode {
            Self {
                accent: Color32::from_rgb(224, 164, 88),
                running: Color32::from_rgb(220, 150, 60),
                ok: Color32::from_rgb(90, 190, 110),
                err: Color32::from_rgb(230, 100, 80),
                muted: Color32::from_gray(150),
                save_fill: Color32::from_rgb(168, 112, 36),
                delete_fill: Color32::from_rgb(176, 48, 48),
                load_fill: Color32::from_rgb(40, 130, 85),
                no_shot_bg: Color32::from_gray(24),
            }
        } else {
            Self {
                accent: Color32::from_rgb(140, 84, 0),
                running: Color32::from_rgb(176, 70, 0),
                ok: Color32::from_rgb(20, 120, 50),
                err: Color32::from_rgb(190, 40, 30),
                muted: Color32::from_gray(90),
                save_fill: Color32::from_rgb(140, 82, 8),
                delete_fill: Color32::from_rgb(170, 40, 40),
                load_fill: Color32::from_rgb(20, 110, 65),
                no_shot_bg: Color32::from_gray(225),
            }
        }
    }
}

/// Highlight shown for a moment after an alt+click load switches the environment (dropdown + name in the path).
const ENV_GLOW: Color32 = Color32::from_rgb(0x3B, 0x7D, 0xD8);
const GLOW_SECS: f32 = 1.5;

/// Blend two opaque colors (t = 0 gives `a`, t = 1 gives `b`).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// 1.0 right after a trigger, fading smoothly to 0.0 over `GLOW_SECS`; keeps repainting while it runs.
fn fade(ctx: &egui::Context, slot: &mut Option<Instant>) -> f32 {
    let Some(t0) = *slot else { return 0.0 };
    let t = t0.elapsed().as_secs_f32() / GLOW_SECS;
    if t >= 1.0 {
        *slot = None;
        return 0.0;
    }
    ctx.request_repaint();
    let k = 1.0 - t;
    k * k * (3.0 - 2.0 * k)
}

/// A few concentric blue outlines inside `rect`, strongest on the outside: the "glow" around a block.
fn glow_ring(
    painter: &egui::Painter,
    rect: egui::Rect,
    glow: f32,
    bg: Color32,
    rounding: f32,
    rings: usize,
) {
    for i in 0..rings {
        let k = glow * (1.0 - 0.3 * i as f32);
        painter.rect_stroke(
            rect.shrink(0.75 + 1.25 * i as f32),
            rounding,
            egui::Stroke::new(1.5_f32, mix(bg, ENV_GLOW, k)),
        );
    }
}

/// The save path as one label with the environment name (`retail` in `...\FLS_retail\<id>`) brighter than the rest.
fn path_job(ui: &egui::Ui, path: &str, bright: Color32) -> egui::text::LayoutJob {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let fmt = |color| egui::text::TextFormat {
        font_id: font.clone(),
        color,
        ..Default::default()
    };
    let weak = ui.visuals().weak_text_color();
    let mut job = egui::text::LayoutJob::default();
    match env_span(path) {
        Some((a, b)) => {
            job.append(&path[..a], 0.0, fmt(weak));
            job.append(&path[a..b], 0.0, fmt(bright));
            job.append(&path[b..], 0.0, fmt(weak));
        }
        None => job.append(path, 0.0, fmt(weak)),
    }
    job
}

/// Small "note" glyph (plain lines, not a button) drawn with the painter, so it needs no emoji font.
fn note_icon(ui: &mut egui::Ui) -> egui::Response {
    let size = Vec2::splat(ui.spacing().interact_size.y);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let color = if resp.hovered() {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let r = rect.shrink(size.x * 0.2);
    let stroke = egui::Stroke::new(1.5_f32, color);
    for i in 0..4 {
        let y = r.top() + r.height() * (i as f32 / 3.0);
        let x2 = if i == 3 { r.center().x } else { r.right() };
        ui.painter()
            .line_segment([egui::pos2(r.left(), y), egui::pos2(x2, y)], stroke);
    }
    resp
}

/// Small pen glyph drawn with the painter (no emoji font needed), as a clickable button with the usual hover frame.
fn pen_button(ui: &mut egui::Ui) -> egui::Response {
    let size = Vec2::splat(ui.spacing().interact_size.y);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let vis = *ui.style().interact(&resp);
    ui.painter()
        .rect(rect, vis.rounding, vis.weak_bg_fill, vis.bg_stroke);
    let r = rect.shrink(size.x * 0.27);
    let (tip, end) = (
        egui::pos2(r.left(), r.bottom()),
        egui::pos2(r.right(), r.top()),
    );
    let at = |t: f32| tip + (end - tip) * t;
    let color = vis.fg_stroke.color;
    ui.painter()
        .line_segment([at(0.3), end], egui::Stroke::new(3.0_f32, color)); // barrel
    ui.painter()
        .line_segment([tip, at(0.3)], egui::Stroke::new(1.2_f32, color)); // nib
    ui.painter().line_segment(
        [
            egui::pos2(r.left() - 1.0, r.bottom() + 1.5),
            egui::pos2(r.left() + r.width() * 0.45, r.bottom() + 1.5),
        ],
        egui::Stroke::new(1.0_f32, color),
    ); // ink line
    resp
}

fn char_label(m: &Meta) -> String {
    m.character
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Unknown".into())
}

/// Default window width: left panel and margins (362) + exactly two cards (2 x 292) + their gap (10),
/// plus ~2 px of slack for rounding on scaled displays. Narrower windows fall back to one column.
const DEFAULT_WIDTH: f32 = 958.0;

/// Default window height: chrome (95) + exactly two card rows (2 x 233 + 10 gap) + ~2 px slack.
/// The character tab row (shown when there is more than one character) adds 23.
const DEFAULT_HEIGHT: f32 = 95.0 + 476.0 + 2.0;
const TABS_ROW: f32 = 23.0;

fn default_height() -> f32 {
    let cfg = load_config();
    let mut names: Vec<String> = vec![];
    if let Ok(v) = vault_dir(&None, &cfg) {
        let metas = all_meta(&v);
        let env = pick_env(&None, &cfg, &detected_envs(&None, &cfg, &metas));
        for m in metas
            .iter()
            .filter(|m| !m.name.starts_with("_auto-") && m.env() == env)
        {
            let n = char_label(m);
            if !names.contains(&n) {
                names.push(n);
            }
        }
    }
    DEFAULT_HEIGHT + if names.len() > 1 { TABS_ROW } else { 0.0 }
}

/// Persist the theme choice into settings.toml ([ui] theme).
fn save_theme_pref(theme: ThemePref) {
    let _ = update_config(|c| c.ui.theme = theme);
}

/// Whether the UI should be dark for this preference. `system` is what Windows reports (None = unknown -> dark).
fn wants_dark(pref: ThemePref, system: Option<eframe::Theme>) -> bool {
    match pref {
        ThemePref::Dark => true,
        ThemePref::Light => false,
        ThemePref::Auto => system.map_or(true, |t| t == eframe::Theme::Dark),
    }
}

fn visuals_for(dark: bool) -> egui::Visuals {
    if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    }
}

/// Window geometry remembered between runs (settings.toml, [window]).
fn load_window_state() -> Option<WindowState> {
    let w = load_config().window?;
    // Ignore obviously bogus values (e.g. a minimized window parked at -32000).
    let sane_pos = |v: Option<f32>| v.map_or(true, |v| (-4000.0..=9000.0).contains(&v));
    ((800.0..=8000.0).contains(&w.w)
        && (500.0..=6000.0).contains(&w.h)
        && sane_pos(w.x)
        && sane_pos(w.y))
    .then_some(w)
}

fn save_window_state(w: &WindowState) {
    let _ = update_config(|c| c.window = Some(w.clone()));
}

/// Write only the fields the Settings window owns, so the theme and window geometry kept in the same file
/// (written independently) are not overwritten with stale copies.
fn save_settings(cfg: &Config) -> Res<()> {
    update_config(|d| {
        d.saves_root = cfg.saves_root.clone();
        d.profile = cfg.profile.clone();
        d.vault = cfg.vault.clone();
        d.screenshot_dirs = cfg.screenshot_dirs.clone();
        d.name_sql = cfg.name_sql.clone();
        d.level_sql = cfg.level_sql.clone();
        d.log_path = cfg.log_path.clone();
    })
}

const THUMB: Vec2 = Vec2::new(280.0, 157.0);

#[derive(PartialEq, Clone, Copy)]
enum ShotMode {
    Auto,
    Off,
    File,
}

enum Pending {
    /// Load snapshot `name` into environment `into` (its own environment unless alt+click picked another one).
    Load {
        name: String,
        into: String,
    },
    Delete(String),
    DeleteAutos,
}

/// State of the "Rename snapshot" dialog.
struct RenameDlg {
    old: String,
    new: String,
    err: Option<String>,
    focus: bool,
}

enum Msg {
    Status(String),
    Warn(String),
    Done(Result<Meta, String>),
}

struct Job {
    rx: mpsc::Receiver<Msg>,
    status: String,
    warn: Option<String>,
}

struct App {
    cfg: Config,
    live: Result<PathBuf, String>,
    info: Option<CharInfo>,
    info_err: Option<String>,
    vault: PathBuf,
    metas: Vec<Meta>,
    status: (String, bool),
    // save form
    new_name: String,
    new_note: String,
    shot_mode: ShotMode,
    shot_file: String,
    max_age: u64,
    show_auto: bool,
    // dialogs
    pending: Option<Pending>,
    attach_for: Option<(String, String)>,
    rename_for: Option<RenameDlg>,
    settings_open: bool,
    theme: ThemePref,
    /// (preference, dark?) last pushed to egui and the window's title bar.
    theme_applied: Option<(ThemePref, bool)>,
    probe_out: Option<String>,
    // game process
    running: Arc<AtomicBool>,
    thumbs: std::collections::HashMap<String, PathBuf>,
    job: Option<Job>,
    /// Selected character tab in the snapshots list (None = all characters).
    char_tab: Option<String>,
    /// Known environments (Retail first) and the one being worked in. More than one entry = multi-environment mode.
    envs: Vec<String>,
    env: String,
    /// When the last alt+click load switched environments (drives the glow).
    env_glow: Option<Instant>,
    /// When the last load finished (glow around the character name and level).
    live_glow: Option<Instant>,
    /// When the environment last changed, by any means (glow around the snapshot cards).
    grid_glow: Option<Instant>,
    /// Snapshot waiting for the user to pick a target environment (alt+click with three or more environments).
    pick_env_for: Option<String>,
    win: Option<WindowState>,
    win_written: Option<WindowState>,
    win_last_write: Instant,
    log_edit: String,
    log_found: Option<PathBuf>,
    // cached so Settings doesn't hit the disk every frame
    cands: Vec<PathBuf>,
    profiles: Vec<String>,
    // settings edit buffers
    saves_edit: String,
    vault_edit: String,
    shots_edit: String,
    name_sql: String,
    level_sql: String,
}

impl App {
    fn new() -> Self {
        let cfg = load_config();
        let theme = cfg.ui.theme;
        let mut a = App {
            saves_edit: cfg
                .saves_root
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            vault_edit: cfg
                .vault
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            shots_edit: String::new(),
            name_sql: cfg.name_sql.clone().unwrap_or_default(),
            level_sql: cfg.level_sql.clone().unwrap_or_default(),
            log_edit: cfg
                .log_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            cfg,
            live: Err("not loaded".into()),
            info: None,
            info_err: None,
            vault: PathBuf::new(),
            metas: vec![],
            status: (String::new(), false),
            new_name: String::new(),
            new_note: String::new(),
            shot_mode: ShotMode::Auto,
            shot_file: String::new(),
            max_age: 24,
            show_auto: false,
            pending: None,
            attach_for: None,
            rename_for: None,
            settings_open: false,
            theme,
            theme_applied: None,
            probe_out: None,
            thumbs: Default::default(),
            job: None,
            char_tab: None,
            envs: vec![DEFAULT_ENV.to_string()],
            env: DEFAULT_ENV.to_string(),
            env_glow: None,
            live_glow: None,
            grid_glow: None,
            pick_env_for: None,
            win: None,
            win_written: None,
            win_last_write: Instant::now(),
            log_found: None,
            running: Arc::new(AtomicBool::new(false)),
            cands: vec![],
            profiles: vec![],
        };
        a.refresh();
        a
    }

    fn start_watcher(&self, ctx: egui::Context) {
        let flag = self.running.clone();
        std::thread::spawn(move || loop {
            let now = game_running();
            if flag.swap(now, Ordering::Relaxed) != now {
                ctx.request_repaint();
            }
            std::thread::sleep(Duration::from_secs(3));
        });
    }

    fn refresh_settings_cache(&mut self) {
        self.cands = fls_candidates();
        self.profiles = self.profile_choices();
        self.log_found = self.live_path().and_then(|l| find_log(&l, &self.cfg));
    }

    fn say(&mut self, msg: impl ToString, err: bool) {
        self.status = (msg.to_string(), err);
    }

    fn refresh(&mut self) {
        let vault = vault_dir(&None, &self.cfg);
        let metas = vault.as_ref().map(|v| all_meta(v)).unwrap_or_default();
        self.envs = detected_envs(&None, &self.cfg, &metas);
        self.env = pick_env(&None, &self.cfg, &self.envs);
        self.live = resolve_live_in(&None, &self.cfg, &self.env).map_err(|e| e.to_string());
        self.info = None;
        self.info_err = None;
        if let Ok(p) = &self.live {
            match inspect(p, &self.cfg) {
                Ok(i) => self.info = Some(i),
                Err(e) => self.info_err = Some(e.to_string()),
            }
        }
        match vault {
            Ok(v) => {
                self.metas = metas;
                self.thumbs.clear();
                let shots_on = self.cfg.screenshots_enabled();
                for m in &self.metas {
                    if let Some(shot) = m.screenshot.as_ref().filter(|_| shots_on) {
                        if let Some(t) = ensure_thumb(&v.join(&m.name), shot) {
                            self.thumbs.insert(m.name.clone(), t);
                        }
                    }
                }
                self.vault = v;
            }
            Err(e) => self.say(e, true),
        }
    }

    /// Work in another environment (remembered for the next start). `glow` highlights the change for a moment.
    fn set_env(&mut self, env: &str, glow: bool) {
        let env = norm_env(env);
        self.cfg.env = Some(env.clone());
        if let Err(e) = update_config(|c| c.env = Some(env)) {
            self.say(e, true);
        }
        self.char_tab = None;
        self.refresh();
        self.grid_glow = Some(Instant::now());
        if glow {
            self.env_glow = Some(Instant::now());
        }
    }

    fn live_path(&self) -> Option<PathBuf> {
        self.live.as_ref().ok().cloned()
    }

    /// Remember the window's normal (not minimized / maximized) size and position; written at most once a second
    /// while it changes, and always on exit.
    fn track_window(&mut self, ctx: &egui::Context) {
        let (inner, outer, maxi, mini) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.inner_rect,
                v.outer_rect,
                v.maximized.unwrap_or(false),
                v.minimized.unwrap_or(false),
            )
        });
        if mini {
            return;
        }
        let mut w = self.win.clone().unwrap_or_default();
        if !maxi {
            if let Some(r) = inner {
                w.w = r.width().round();
                w.h = r.height().round();
            }
            if let Some(o) = outer {
                w.x = Some(o.min.x.round());
                w.y = Some(o.min.y.round());
            }
        }
        w.maximized = maxi;
        self.win = Some(w.clone());
        if w.w >= 800.0 && w.h >= 500.0 && self.win_written.as_ref() != Some(&w) {
            if self.win_last_write.elapsed() > Duration::from_secs(1) {
                save_window_state(&w);
                self.win_written = Some(w);
                self.win_last_write = Instant::now();
            } else {
                // An idle app renders no frames; make sure one comes after the 1 s throttle so the change is saved.
                ctx.request_repaint_after(Duration::from_millis(1100));
            }
        }
    }

    fn auto_name(&self) -> String {
        suggest_name(
            &self.vault,
            self.info.as_ref().and_then(|i| i.name.as_deref()),
        )
    }

    fn do_save(&mut self, ctx: &egui::Context) {
        let typed = self.new_name.trim().to_string();
        let name = if typed.is_empty() {
            self.auto_name()
        } else {
            typed
        };
        if !valid_name(&name) {
            return self.say("Name may only contain letters, digits, spaces, . _ -", true);
        }
        if name.starts_with("_auto-") {
            return self.say("'_auto-' is reserved for automatic backups", true);
        }
        let Some(live) = self.live_path() else {
            return self.say("No live save found; open Settings.", true);
        };
        let (cfg, vault) = (self.cfg.clone(), self.vault.clone());
        let note = Some(self.new_note.trim().to_string()).filter(|s| !s.is_empty());
        let mode = if self.cfg.screenshots_enabled() {
            self.shot_mode
        } else {
            ShotMode::Off
        };
        let (max_age, shot_file) = (self.max_age, PathBuf::from(self.shot_file.trim()));
        let (tx, rx) = mpsc::channel::<Msg>();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let say = |s: String| {
                let _ = tx.send(Msg::Status(s));
                ctx2.request_repaint();
            };
            // Screenshot first, at the moment the user pressed Save.
            let (shot, tmp, warn) = match mode {
                ShotMode::Off => (Shot::None, None, None),
                ShotMode::File => (Shot::File(shot_file), None, None),
                ShotMode::Auto => {
                    say("Taking screenshot…".into());
                    auto_shot(max_age)
                }
            };
            if let Some(w) = warn {
                let _ = tx.send(Msg::Warn(w.clone()));
                say(format!("{w} - using the newest Steam screenshot instead."));
            }
            let mut progress = |s: String| say(s);
            let res = safe_snapshot(&vault, &name, &live, &cfg, note, shot, true, &mut progress)
                .map_err(|e| e.to_string());
            if let Some(t) = tmp {
                let _ = std::fs::remove_file(t);
            }
            let _ = tx.send(Msg::Done(res));
            ctx2.request_repaint();
        });
        self.job = Some(Job {
            rx,
            status: "Starting…".into(),
            warn: None,
        });
    }

    fn poll_job(&mut self) {
        let mut done = None;
        let mut warn = None;
        if let Some(job) = self.job.as_mut() {
            while let Ok(m) = job.rx.try_recv() {
                match m {
                    Msg::Status(s) => job.status = s,
                    Msg::Warn(w) => job.warn = Some(w),
                    Msg::Done(r) => done = Some(r),
                }
            }
        }
        let Some(r) = done else { return };
        warn = warn.or_else(|| self.job.as_ref().and_then(|j| j.warn.clone()));
        self.job = None;
        match r {
            Ok(m) => {
                let msg = if m.screenshot.is_some()
                    || self.shot_mode == ShotMode::Off
                    || !self.cfg.screenshots_enabled()
                {
                    format!("Saved '{}'.", m.name)
                } else {
                    match warn {
                        Some(w) => format!("Saved '{}' without a screenshot. {w}; no recent Steam screenshot was found either.", m.name),
                        None => format!("Saved '{}' without a screenshot (no recent Steam screenshot found).", m.name),
                    }
                };
                self.say(msg, false);
                self.new_name.clear();
                self.new_note.clear();
                self.refresh();
            }
            Err(e) => self.say(e, true),
        }
    }

    fn do_pending(&mut self, ctx: &egui::Context) {
        let Some(p) = self.pending.take() else { return };
        match p {
            Pending::Load { name, into } => {
                if game_running() {
                    return self.say(
                        "The game is running. Exit it before loading a character.",
                        true,
                    );
                }
                let meta = match read_meta(&self.vault, &name) {
                    Ok(m) => m,
                    Err(e) => return self.say(e, true),
                };
                let live = match resolve_load_target(&None, &self.cfg, &into, &meta.source_profile)
                {
                    Ok(p) => p,
                    Err(e) => return self.say(e, true),
                };
                let created = !live.exists();
                match load_snapshot(&self.vault, &name, &live, &self.cfg) {
                    Ok(auto) => {
                        let multi = self.envs.len() > 1;
                        let mut msg = if multi {
                            format!("Loaded '{name}' into {}.", env_label(&into))
                        } else {
                            format!("Loaded '{name}'.")
                        };
                        match auto {
                            Some(a) => msg += &format!(" Previous save kept as '{a}'."),
                            None if created => msg += &format!(" Created {}.", live.display()),
                            None => {}
                        }
                        let switched = into != self.env;
                        if switched {
                            msg += &format!(" Switched to {}.", env_label(&into));
                        }
                        msg += " Disable Steam Cloud for Dune or it may sync the wrong slot back.";
                        self.say(msg, false);
                        if switched {
                            self.set_env(&into, true);
                        } else {
                            self.refresh();
                        }
                        self.live_glow = Some(Instant::now());
                    }
                    Err(e) => self.say(e, true),
                }
            }
            Pending::DeleteAutos => match delete_autosaves_in(&self.vault, &self.env) {
                Ok(n) => {
                    self.say(format!("Deleted {n} automatic backup(s)."), false);
                    self.refresh();
                    ctx.request_repaint();
                }
                Err(e) => self.say(e, true),
            },
            Pending::Delete(name) => match delete_snapshot(&self.vault, &name) {
                Ok(()) => {
                    self.say(format!("Deleted '{name}'."), false);
                    self.refresh();
                    ctx.request_repaint();
                }
                Err(e) => self.say(e, true),
            },
        }
    }

    /// Keep egui's visuals and the title bar in line with the theme preference. Runs every frame; only does work
    /// when the preference or the resolved dark/light state changed (e.g. Windows switched theme while we run).
    fn apply_theme(&mut self, ctx: &egui::Context, system: Option<eframe::Theme>) {
        let dark = wants_dark(self.theme, system);
        let key = (self.theme, dark);
        if self.theme_applied == Some(key) && ctx.style().visuals.dark_mode == dark {
            return;
        }
        ctx.set_visuals(visuals_for(dark));
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(match self.theme {
            ThemePref::Auto => egui::SystemTheme::SystemDefault,
            ThemePref::Dark => egui::SystemTheme::Dark,
            ThemePref::Light => egui::SystemTheme::Light,
        }));
        self.theme_applied = Some(key);
    }

    fn apply_settings(&mut self) {
        let t = |s: &str| Some(s.trim().to_string()).filter(|x| !x.is_empty());
        let new_saves = t(&self.saves_edit).map(PathBuf::from);
        if new_saves != self.cfg.saves_root {
            self.cfg.profile = None;
        }
        self.cfg.saves_root = new_saves;
        self.cfg.vault = t(&self.vault_edit).map(PathBuf::from);
        self.cfg.log_path = t(&self.log_edit).map(PathBuf::from);
        self.cfg.name_sql = t(&self.name_sql);
        self.cfg.level_sql = t(&self.level_sql);
        if let Some(s) = t(&self.shots_edit) {
            let p = PathBuf::from(s);
            if !self.cfg.screenshot_dirs.contains(&p) {
                self.cfg.screenshot_dirs.push(p);
            }
            self.shots_edit.clear();
        }
        match save_settings(&self.cfg) {
            Ok(()) => self.say("Settings saved.", false),
            Err(e) => self.say(e, true),
        }
        self.refresh();
    }

    fn profile_choices(&self) -> Vec<String> {
        let root = self
            .cfg
            .saves_root
            .clone()
            .or_else(|| fls_candidates().into_iter().next());
        match root {
            Some(r) if !r.join("game.db").exists() => subdirs(&r)
                .into_iter()
                .filter(|p| p.join("game.db").exists())
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect(),
            _ => vec![],
        }
    }
}

fn img_uri(p: &Path) -> String {
    format!("file://{}", p.display().to_string().replace('\\', "/"))
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(w) = &self.win {
            if w.w >= 800.0 && w.h >= 500.0 {
                save_window_state(w);
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.apply_theme(ctx, frame.info().system_theme);
        let pal = Palette::for_visuals(&ctx.style().visuals);
        let running = self.running.load(Ordering::Relaxed);
        let shots_on = self.cfg.screenshots_enabled();
        self.poll_job();
        self.track_window(ctx);

        // ── top bar
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(
                    RichText::new("Dune: Awakening  |  Solo Save Manager").color(pal.accent),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.settings_open = true;
                        self.refresh_settings_cache();
                    }
                    if ui.button("Refresh").clicked() {
                        self.refresh();
                    }
                    let (c, t) = if running {
                        (
                            pal.running,
                            "Game running - saving is timed to its DB save; loading is disabled",
                        )
                    } else {
                        (pal.ok, "Game closed")
                    };
                    ui.colored_label(c, format!("● {t}"));
                });
            });
        });

        // ── status bar
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            let (msg, err) = &self.status;
            if msg.is_empty() {
                ui.weak(format!("Vault: {}", self.vault.display()));
            } else if *err {
                ui.colored_label(pal.err, msg);
            } else {
                ui.colored_label(pal.ok, msg);
            }
        });

        // ── left: live save + save form
        let mut want_save = false;
        let mut enter_save = false;
        egui::SidePanel::left("left").resizable(false).exact_width(330.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(6.0);
            let glow = fade(ctx, &mut self.env_glow);
            let live_glow = fade(ctx, &mut self.live_glow);
            if self.envs.len() > 1 {
                let mut chosen: Option<String> = None;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("LIVE SAVE").strong().color(pal.accent));
                    ui.scope(|ui| {
                        if glow > 0.0 {
                            let w = &mut ui.visuals_mut().widgets;
                            for v in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
                                v.bg_stroke = egui::Stroke::new(1.0 + glow, mix(v.bg_stroke.color, ENV_GLOW, glow));
                                v.weak_bg_fill = mix(v.weak_bg_fill, ENV_GLOW, 0.45 * glow);
                            }
                        }
                        let r = egui::ComboBox::from_id_source("env_combo").selected_text(env_label(&self.env)).width(90.0).show_ui(ui, |ui| {
                            for e in &self.envs {
                                if ui.selectable_label(*e == self.env, env_label(e)).clicked() {
                                    chosen = Some(e.clone());
                                }
                            }
                        });
                        if glow > 0.0 {
                            ui.painter().rect_stroke(r.response.rect.expand(2.0), 5.0, egui::Stroke::new(2.0 * glow + 1.0, mix(ui.visuals().panel_fill, ENV_GLOW, 0.6 * glow)));
                        }
                        r.response.on_hover_text("Environment (FLS_ folder) you are working in");
                    });
                });
                if let Some(e) = chosen.filter(|e| *e != self.env) {
                    self.set_env(&e, false);
                }
            } else {
                ui.label(RichText::new("LIVE SAVE").strong().color(pal.accent));
            }
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                match (&self.live, &self.info, &self.info_err) {
                    (Err(e), _, _) => {
                        ui.colored_label(pal.err, e);
                        ui.label("Open Settings to point at your save folder.");
                    }
                    (Ok(p), info, err) => {
                        if let Some(i) = info {
                            let (n, l) = (i.name.clone().unwrap_or("Unknown".into()), i.level.map(|x| x.to_string()).unwrap_or("?".into()));
                            let bg_slot = ui.painter().add(egui::Shape::Noop);
                            let block = ui.scope(|ui| {
                                ui.label(RichText::new(n).size(22.0).strong());
                                ui.label(RichText::new(format!("Level {l}")).size(16.0).color(pal.accent));
                            });
                            if live_glow > 0.0 {
                                let r = egui::Rect::from_min_max(block.response.rect.min, egui::pos2(ui.max_rect().right(), block.response.rect.max.y)).expand2(Vec2::new(3.0, 3.0));
                                let bg = ui.visuals().panel_fill;
                                ui.painter().set(bg_slot, egui::Shape::rect_filled(r, 5.0, mix(bg, ENV_GLOW, 0.25 * live_glow)));
                                glow_ring(ui.painter(), r, live_glow, bg, 5.0, 2);
                            }
                            if i.name.is_none() || i.level.is_none() {
                                ui.weak("Name/level not found automatically - Settings > Probe.");
                            } else {
                                ui.weak(format!(
                                    "from {} / {}",
                                    i.name_src.as_deref().unwrap_or("?"),
                                    i.level_src.as_deref().unwrap_or("?")
                                ));
                            }
                        }
                        if let Some(e) = err {
                            ui.colored_label(pal.err, format!("Can't read game.db: {e}"));
                        }
                        ui.add_space(4.0);
                        if self.envs.len() > 1 {
                            ui.label(path_job(ui, &p.display().to_string(), mix(ui.visuals().strong_text_color(), ENV_GLOW, glow)));
                        } else {
                            ui.weak(p.display().to_string());
                        }
                        if ui.small_button("Open folder").clicked() {
                            open_path(p);
                        }
                    }
                }
            });

            ui.add_space(10.0);
            ui.label(RichText::new("SAVE SNAPSHOT").strong().color(pal.accent));
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.label("Snapshot name (optional)");
                let hint = format!("empty = {}", self.auto_name());
                let name_resp = ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text(hint).desired_width(f32::INFINITY));
                if name_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    enter_save = true;
                }
                ui.add_space(4.0);
                ui.label("Note (optional)");
                egui::ScrollArea::vertical().id_source("note_scroll").max_height(130.0).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.new_note)
                            .hint_text("Anything worth remembering about this save…")
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                });
                if shots_on {
                    ui.add_space(4.0);
                    ui.label("Screenshot");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.shot_mode, ShotMode::Auto, "Auto");
                        ui.selectable_value(&mut self.shot_mode, ShotMode::File, "Pick file");
                        ui.selectable_value(&mut self.shot_mode, ShotMode::Off, "None");
                    });
                    match self.shot_mode {
                        ShotMode::Auto => {
                            ui.horizontal(|ui| {
                                ui.label("newer than");
                                ui.add(egui::DragValue::new(&mut self.max_age).clamp_range(1..=720).suffix(" h"));
                            });
                            ui.weak("Captures the game window now; otherwise uses your newest Steam (F12) screenshot.");
                        }
                        ShotMode::File => {
                            ui.add(egui::TextEdit::singleline(&mut self.shot_file).hint_text("path to image").desired_width(f32::INFINITY));
                        }
                        ShotMode::Off => {}
                    }
                }
                ui.add_space(8.0);
                let ok = self.live.is_ok() && self.job.is_none();
                let btn = egui::Button::new(RichText::new("Save snapshot").size(17.0).strong().color(Color32::WHITE))
                    .fill(pal.save_fill)
                    .rounding(6.0)
                    .min_size(Vec2::new(ui.available_width(), 38.0));
                let clicked = ui.add_enabled(ok, btn).clicked();
                if clicked || (enter_save && ok) {
                    want_save = true;
                }
                if self.job.is_none() && !ok {
                    ui.weak("Live save not found - open Settings.");
                }
                if let Some(job) = &self.job {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&job.status);
                    });
                } else if running {
                    ui.weak("Game is running: the copy waits for a safe moment after the game's own database save (up to ~30 s).");
                }
            });
            });
        });
        if want_save {
            self.do_save(ctx);
        }

        // ── central: snapshot cards
        let mut load: Option<(String, bool)> = None;
        let mut del: Option<String> = None;
        let mut del_autos = false;
        let mut attach: Option<String> = None;
        let mut rename: Option<String> = None;
        let (multi_env, env_now) = (self.envs.len() > 1, self.env.clone());
        let grid_glow = fade(ctx, &mut self.grid_glow);
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("SNAPSHOTS").strong().color(pal.accent));
                ui.checkbox(&mut self.show_auto, "show automatic backups");
                if ui.small_button("Open vault folder").clicked() {
                    open_path(&self.vault);
                }
                let n_auto = self.metas.iter().filter(|m| m.name.starts_with("_auto-") && m.env() == self.env).count();
                let del_btn = egui::Button::new(RichText::new(format!("Delete autosaves ({n_auto})")).color(Color32::WHITE).size(12.0))
                    .fill(pal.delete_fill)
                    .small();
                if ui.add_enabled(n_auto > 0, del_btn).on_disabled_hover_text("There are no automatic backups").clicked() {
                    del_autos = true;
                }
            });
            ui.separator();
            let visible: Vec<&Meta> = self.metas.iter().filter(|m| m.env() == self.env).filter(|m| self.show_auto || !m.name.starts_with("_auto-")).collect();
            // Character tabs, only when the vault holds more than one character (most recently saved first).
            let mut names: Vec<String> = vec![];
            for m in &visible {
                let n = char_label(m);
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            if names.len() > 1 {
                if self.char_tab.as_ref().map_or(false, |t| !names.contains(t)) {
                    self.char_tab = None;
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.selectable_label(self.char_tab.is_none(), format!("All ({})", visible.len())).clicked() {
                        self.char_tab = None;
                    }
                    for n in &names {
                        let count = visible.iter().filter(|m| &char_label(m) == n).count();
                        let sel = self.char_tab.as_ref() == Some(n);
                        if ui.selectable_label(sel, format!("{n} ({count})")).clicked() {
                            self.char_tab = Some(n.clone());
                        }
                    }
                });
                ui.add_space(2.0);
            } else {
                self.char_tab = None;
            }
            let metas: Vec<&Meta> = visible.into_iter().filter(|m| self.char_tab.as_ref().map_or(true, |t| &char_label(m) == t)).collect();
            if metas.is_empty() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| ui.weak("No snapshots yet. Name your current character on the left and press Save."));
            }
            let cards_area = ui.available_rect_before_wrap();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // Cards have a fixed width; work out how many fit per row and lay them out row by row
                // (egui's wrapped layout does not wrap nested frames, so everything ended up in one row).
                let frame = egui::Frame::group(ui.style());
                let card_w = THUMB.x + frame.total_margin().sum().x;
                let gap = 10.0;
                ui.spacing_mut().item_spacing = Vec2::new(gap, gap);
                let cols = (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
                for row in metas.chunks(cols) {
                    ui.horizontal_top(|ui| {
                        for m in row {
                            frame.show(ui, |ui| {
                              ui.vertical(|ui| {
                                ui.set_width(THUMB.x);
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                match &m.screenshot {
                                    _ if !shots_on => {}
                                    Some(s) => {
                                        let shown = self.thumbs.get(&m.name).cloned().unwrap_or_else(|| self.vault.join(&m.name).join(s));
                                        ui.add(egui::Image::new(img_uri(&shown)).fit_to_exact_size(THUMB).rounding(4.0));
                                    }
                                    None => {
                                        let (rect, _) = ui.allocate_exact_size(THUMB, Sense::hover());
                                        ui.painter().rect_filled(rect, 4.0, pal.no_shot_bg);
                                        ui.painter().text(rect.center(), Align2::CENTER_CENTER, "no screenshot", FontId::proportional(13.0), pal.muted);
                                    }
                                }
                                // line 1: snapshot name
                                ui.add(egui::Label::new(RichText::new(&m.name).strong().size(16.0)).truncate(true)).on_hover_text(&m.name);
                                // line 2: character, level, date
                                let n = m.character.name.clone().unwrap_or("Unknown".into());
                                let l = m.character.level.map(|x| x.to_string()).unwrap_or("?".into());
                                let mut job = egui::text::LayoutJob::default();
                                job.append(&format!("{n}  ·  Lv {l}"), 0.0, egui::text::TextFormat { font_id: FontId::proportional(14.0), color: pal.accent, ..Default::default() });
                                job.append(&format!("  ·  {}", m.created), 0.0, egui::text::TextFormat { font_id: FontId::proportional(13.0), color: pal.muted, ..Default::default() });
                                ui.add(egui::Label::new(job).truncate(true)).on_hover_text(format!("{n}, level {l}\nSaved {}  ({})", m.created, mb(m.bytes)));
                                // line 3: buttons + note icon
                                ui.horizontal(|ui| {
                                    let load_btn = egui::Button::new(RichText::new("Load").strong().color(Color32::WHITE)).fill(pal.load_fill).min_size(Vec2::new(54.0, 0.0));
                                    let mut load_resp = ui.add_enabled(!running, load_btn).on_disabled_hover_text("Close the game first");
                                    if multi_env {
                                        load_resp = load_resp.on_hover_text(format!("Load into {}\nAlt+click: load into another environment", env_label(&env_now)));
                                    }
                                    if load_resp.clicked() {
                                        load = Some((m.name.clone(), ui.input(|i| i.modifiers.alt)));
                                    }
                                    if shots_on && ui.button("Screenshot").clicked() {
                                        attach = Some(m.name.clone());
                                    }
                                    if pen_button(ui).on_hover_text("Rename").clicked() {
                                        rename = Some(m.name.clone());
                                    }
                                    if ui.button("Delete").clicked() {
                                        del = Some(m.name.clone());
                                    }
                                    if let Some(note) = m.note.as_ref().filter(|t| !t.trim().is_empty()) {
                                        // Hovering the glyph shows the note itself (long notes are wrapped and capped).
                                        let text: String = if note.chars().count() > 1500 { note.chars().take(1500).collect::<String>() + "…" } else { note.clone() };
                                        note_icon(ui).on_hover_ui(|ui| {
                                            ui.set_max_width(360.0);
                                            ui.label(text);
                                        });
                                    }
                                });
                              });
                            });
                        }
                    });
                }
            });
            if grid_glow > 0.0 {
                glow_ring(ui.painter(), cards_area, grid_glow, ui.visuals().panel_fill, 6.0, 3);
            }
        });
        if let Some((n, alt)) = load {
            let others: Vec<String> = self
                .envs
                .iter()
                .filter(|e| **e != self.env)
                .cloned()
                .collect();
            if !alt || others.is_empty() {
                self.pending = Some(Pending::Load {
                    name: n,
                    into: self.env.clone(),
                });
            } else if others.len() == 1 {
                // Only two environments: the other one is the only sensible target.
                self.pending = Some(Pending::Load {
                    name: n,
                    into: others[0].clone(),
                });
            } else {
                self.pick_env_for = Some(n);
            }
        }
        if del_autos {
            self.pending = Some(Pending::DeleteAutos);
        }
        if let Some(n) = del {
            self.pending = Some(Pending::Delete(n));
        }
        if let Some(n) = attach {
            self.attach_for = Some((n, String::new()));
        }
        if !shots_on {
            self.attach_for = None;
        }
        if let Some(n) = rename {
            self.rename_for = Some(RenameDlg {
                old: n.clone(),
                new: n,
                err: None,
                focus: true,
            });
        }

        // ── alt+click with three or more environments: which one?
        let mut picked: Option<(String, String)> = None;
        let mut cancel_pick = false;
        if let Some(name) = &self.pick_env_for {
            egui::Window::new("Load into which environment?")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!("Load '{name}' into:"));
                    ui.horizontal(|ui| {
                        for e in self.envs.iter().filter(|e| **e != self.env) {
                            if ui.button(env_label(e)).clicked() {
                                picked = Some((name.clone(), e.clone()));
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_pick = true;
                        }
                    });
                });
        }
        if let Some((name, into)) = picked {
            self.pick_env_for = None;
            self.pending = Some(Pending::Load { name, into });
        } else if cancel_pick {
            self.pick_env_for = None;
        }

        // ── confirm dialog
        let mut decision: Option<bool> = None;
        if let Some(p) = &self.pending {
            // Permanent deletions get a red "Yes" so they can't be confirmed on autopilot.
            let destructive = matches!(p, Pending::Delete(_) | Pending::DeleteAutos);
            let text = match p {
                Pending::Load { name, into } => {
                    let from = self.metas.iter().find(|m| m.name == *name).map(|m| m.env()).unwrap_or_else(|| self.env.clone());
                    if *into != from {
                        format!(
                            "Load {} snapshot '{name}' into {}?\nYour current {} save is backed up automatically first.\nThe environments may not have the same content - loading a save from one into the other can break it.",
                            env_label(&from), env_label(into), env_label(into)
                        )
                    } else if self.envs.len() > 1 {
                        format!("Replace your live {} save with '{name}'?\nYour current save is backed up automatically first.", env_label(into))
                    } else {
                        format!("Replace your live save with '{name}'?\nYour current save is backed up automatically first.")
                    }
                }
                Pending::Delete(n) => format!("Permanently delete snapshot '{n}'?"),
                Pending::DeleteAutos => format!(
                    "Permanently delete all {} automatic backups?\n(These are the copies made automatically before each load.)",
                    self.metas.iter().filter(|m| m.name.starts_with("_auto-") && m.env() == self.env).count()
                ),
            };
            egui::Window::new("Confirm")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(text);
                    ui.horizontal(|ui| {
                        let fill = if destructive {
                            pal.delete_fill
                        } else {
                            pal.accent
                        };
                        let yes =
                            egui::Button::new(RichText::new("Yes").strong().color(Color32::WHITE))
                                .fill(fill);
                        if ui.add(yes).clicked() {
                            decision = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            decision = Some(false);
                        }
                    });
                });
        }
        match decision {
            Some(true) => self.do_pending(ctx),
            Some(false) => self.pending = None,
            None => {}
        }

        // ── rename dialog
        let mut close_rename = false;
        let mut apply_rename: Option<(String, String)> = None;
        if let Some(dlg) = &mut self.rename_for {
            egui::Window::new(format!("Rename '{}'", dlg.old))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("New name:");
                    let resp =
                        ui.add(egui::TextEdit::singleline(&mut dlg.new).desired_width(320.0));
                    if dlg.focus {
                        resp.request_focus();
                        dlg.focus = false;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if let Some(e) = &dlg.err {
                        ui.colored_label(pal.err, e);
                    }
                    ui.horizontal(|ui| {
                        let changed = dlg.new.trim() != dlg.old && !dlg.new.trim().is_empty();
                        if ui
                            .add_enabled(changed, egui::Button::new("Rename"))
                            .clicked()
                            || (enter && changed)
                        {
                            apply_rename = Some((dlg.old.clone(), dlg.new.trim().to_string()));
                        }
                        if ui.button("Cancel").clicked() {
                            close_rename = true;
                        }
                    });
                });
        }
        if let Some((old, new)) = apply_rename {
            match rename_snapshot(&self.vault, &old, &new) {
                Ok(()) => {
                    // The folder (and so every image URI inside it) changed; drop the cached textures of the old one.
                    if let Some(s) = self
                        .metas
                        .iter()
                        .find(|m| m.name == old)
                        .and_then(|m| m.screenshot.clone())
                    {
                        ctx.forget_image(&img_uri(&self.vault.join(&old).join(s)));
                    }
                    ctx.forget_image(&img_uri(&self.vault.join(&old).join("thumb.jpg")));
                    self.say(format!("Renamed '{old}' to '{new}'."), false);
                    self.refresh();
                    close_rename = true;
                }
                Err(e) => {
                    if let Some(d) = &mut self.rename_for {
                        d.err = Some(e.to_string());
                    }
                }
            }
        }
        if close_rename {
            self.rename_for = None;
        }

        // ── attach screenshot dialog
        let mut close_attach = false;
        let mut apply_attach: Option<(String, PathBuf)> = None;
        let mut newest: Option<String> = None;
        if let Some((name, path)) = &mut self.attach_for {
            egui::Window::new(format!("Screenshot for '{name}'"))
                .collapsible(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("Path to an image (png/jpg/bmp/webp):");
                    ui.add(egui::TextEdit::singleline(path).desired_width(420.0));
                    ui.horizontal(|ui| {
                        if ui.button("Use newest Steam screenshot (7 days)").clicked() {
                            newest = Some(name.clone());
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Attach").clicked() {
                            apply_attach = Some((name.clone(), PathBuf::from(path.trim())));
                        }
                        if ui.button("Close").clicked() {
                            close_attach = true;
                        }
                    });
                });
        }
        if let Some(name) = newest {
            let found = self
                .live_path()
                .and_then(|l| newest_screenshot(&l, &self.cfg, 24 * 7));
            match found {
                Some(f) => apply_attach = Some((name, f)),
                None => self.say("No screenshot from the last 7 days found.", true),
            }
        }
        if let Some((name, file)) = apply_attach {
            match set_screenshot(&self.vault, &name, &file) {
                Ok(()) => {
                    if let Ok(m) = read_meta(&self.vault, &name) {
                        if let Some(s) = m.screenshot {
                            ctx.forget_image(&img_uri(&self.vault.join(&name).join(s)));
                            ctx.forget_image(&img_uri(&self.vault.join(&name).join("thumb.jpg")));
                        }
                    }
                    self.say(format!("Screenshot attached to '{name}'."), false);
                    self.refresh();
                    close_attach = true;
                }
                Err(e) => self.say(e, true),
            }
        }
        if close_attach {
            self.attach_for = None;
        }

        // ── settings window
        if self.settings_open {
            let mut open = true;
            let mut apply = false;
            let mut probe_now = false;
            let mut pick_profile: Option<String> = None;
            let profiles = self.profiles.clone();
            let cands = self.cands.clone();
            let log_found = self.log_found.clone();
            let mut new_theme = self.theme;
            let mut new_shots = shots_on;
            egui::Window::new("Settings").open(&mut open).default_width(560.0).vscroll(true).show(ctx, |ui| {
                ui.label(RichText::new("Theme").strong());
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut new_theme, ThemePref::Auto, "Auto (follow Windows)");
                    ui.selectable_value(&mut new_theme, ThemePref::Dark, "Dark");
                    ui.selectable_value(&mut new_theme, ThemePref::Light, "Light");
                });
                ui.add_space(8.0);
                ui.checkbox(&mut new_shots, RichText::new("Enable screenshots").strong());
                ui.weak("When off, snapshots are saved without a screenshot and everything screenshot-related is hidden.");
                ui.add_space(8.0);
                ui.label(RichText::new("Save location (default: Steam)").strong());
                ui.label("The <steamid> folder containing game.db, or its FLS_retail parent. Leave blank to auto-detect.");
                ui.add(egui::TextEdit::singleline(&mut self.saves_edit).desired_width(f32::INFINITY));
                if cands.is_empty() {
                    ui.weak("Auto-detect found nothing (Steam on Windows, Steam/Proton on Linux). Paste the path above.");
                } else {
                    ui.label("Detected:");
                    for c in &cands {
                        if ui.small_button(c.display().to_string()).clicked() {
                            self.saves_edit = c.display().to_string();
                        }
                    }
                }
                if !profiles.is_empty() {
                    ui.add_space(4.0);
                    ui.label("Several Steam accounts found, pick one:");
                    ui.horizontal_wrapped(|ui| {
                        for p in &profiles {
                            let sel = self.cfg.profile.as_deref() == Some(p.as_str());
                            if ui.selectable_label(sel, p).clicked() {
                                pick_profile = Some(p.clone());
                            }
                        }
                    });
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Vault (where snapshots are stored)").strong());
                ui.add(egui::TextEdit::singleline(&mut self.vault_edit).hint_text("blank = default").desired_width(f32::INFINITY));
                ui.add_space(8.0);
                ui.label(RichText::new("Game log (used to time saves while the game runs)").strong());
                ui.add(egui::TextEdit::singleline(&mut self.log_edit).hint_text("blank = auto-detect Saved/Logs/DuneSandbox.log").desired_width(f32::INFINITY));
                match &log_found {
                    Some(p) => ui.weak(format!("Using: {}", p.display())),
                    None => ui.weak("No log found yet (the game must have been started once)."),
                };
                if shots_on {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Extra screenshot folders").strong());
                    for d in self.cfg.screenshot_dirs.clone() {
                        ui.horizontal(|ui| {
                            ui.label(d.display().to_string());
                            if ui.small_button("remove").clicked() {
                                self.cfg.screenshot_dirs.retain(|x| x != &d);
                            }
                        });
                    }
                    ui.add(egui::TextEdit::singleline(&mut self.shots_edit).hint_text("add a folder, then Apply").desired_width(f32::INFINITY));
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Character name / level overrides (advanced)").strong());
                ui.weak("Only needed if the automatic lookup is wrong. Use Probe to see candidate columns.");
                ui.add(egui::TextEdit::singleline(&mut self.name_sql).hint_text("SELECT col FROM tbl WHERE ... LIMIT 1").desired_width(f32::INFINITY));
                ui.add(egui::TextEdit::singleline(&mut self.level_sql).hint_text("SELECT col FROM tbl WHERE ... LIMIT 1").desired_width(f32::INFINITY));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        apply = true;
                    }
                    if ui.button("Probe database").clicked() {
                        probe_now = true;
                    }
                });
                if let Some(out) = &self.probe_out {
                    ui.add_space(6.0);
                    let lines: Vec<&str> = out.lines().collect();
                    let h = ui.text_style_height(&egui::TextStyle::Monospace);
                    egui::ScrollArea::vertical().max_height(240.0).auto_shrink([false, true]).show_rows(ui, h, lines.len(), |ui, range| {
                        for i in range {
                            ui.add(egui::Label::new(RichText::new(lines[i]).monospace()).wrap(false));
                        }
                    });
                    if ui.small_button("Save probe to file").clicked() {
                        if let Some(d) = dirs::data_local_dir() {
                            let f = d.join("DuneSaveManager").join("probe.txt");
                            let _ = std::fs::create_dir_all(f.parent().unwrap());
                            if std::fs::write(&f, out).is_ok() {
                                open_path(&f);
                            }
                        }
                    }
                }
            });
            if new_theme != self.theme {
                self.theme = new_theme;
                save_theme_pref(new_theme);
            }
            if new_shots != shots_on {
                // Like the theme, applies immediately (no Apply needed). refresh() builds or drops the thumbnails.
                self.cfg.screenshots = Some(new_shots);
                match update_config(|c| c.screenshots = Some(new_shots)) {
                    Ok(()) => self.say(
                        if new_shots {
                            "Screenshots enabled."
                        } else {
                            "Screenshots disabled."
                        },
                        false,
                    ),
                    Err(e) => self.say(e, true),
                }
                self.refresh();
            }
            if let Some(p) = pick_profile {
                self.cfg.profile = Some(p);
                let _ = save_settings(&self.cfg);
                self.refresh();
            }
            if apply {
                self.apply_settings();
            }
            if probe_now {
                self.probe_out = Some(match self.live_path() {
                    Some(p) => probe_text(&p).unwrap_or_else(|e| format!("error: {e}")),
                    None => "No live save resolved yet.".into(),
                });
            }
            self.settings_open = open;
        }
    }
}

/// Single-instance guard: the first instance owns a loopback TCP port. A second launch connects to it, asks the
/// running instance to come to the front, and exits. If the port is taken by something that doesn't answer our
/// handshake, we just start normally.
const INSTANCE_ADDR: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 47653);
const SHOW_MSG: &[u8] = b"DuneSaveManager:show\n";
const SHOW_ACK: &[u8] = b"ok\n";

enum Instance {
    /// We are the first instance (or the guard is unavailable); keep the listener, if any.
    Primary(Option<TcpListener>),
    /// An existing instance was told to show itself.
    Existing,
}

fn claim_instance() -> Instance {
    match TcpListener::bind(INSTANCE_ADDR) {
        Ok(l) => Instance::Primary(Some(l)),
        Err(_) => {
            let timeout = Duration::from_millis(1500);
            if let Ok(mut s) = TcpStream::connect_timeout(&INSTANCE_ADDR, timeout) {
                let _ = s.set_read_timeout(Some(timeout));
                let _ = s.set_write_timeout(Some(timeout));
                let mut buf = [0u8; 8];
                if s.write_all(SHOW_MSG).is_ok()
                    && s.read(&mut buf).map_or(false, |n| &buf[..n] == SHOW_ACK)
                {
                    return Instance::Existing;
                }
            }
            Instance::Primary(None)
        }
    }
}

fn bring_to_front(ctx: &egui::Context) {
    use egui::{ViewportCommand, WindowLevel};
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    // Toggling "always on top" helps get past focus-stealing prevention on some platforms.
    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
}

fn start_instance_listener(listener: TcpListener, ctx: egui::Context) {
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 64];
            if s.read(&mut buf).map_or(false, |n| &buf[..n] == SHOW_MSG) {
                let _ = s.write_all(SHOW_ACK);
                bring_to_front(&ctx);
            }
        }
    });
}

/// App/window icon (a sand-gold "S" in the style of the Dune film title lettering); the same artwork is
/// embedded into the .exe by build.rs from assets/icon.ico.
fn load_window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../../assets/icon.png"))
        .ok()?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// Window title and eframe app name. eframe keys its storage on the app name, so keep it stable.
const APP_TITLE: &str = "Dune Solo Save Manager";

fn main() -> eframe::Result<()> {
    let listener = match claim_instance() {
        Instance::Existing => return Ok(()),
        Instance::Primary(l) => l,
    };
    // Show the version in the title bar. Set it on the viewport instead of changing the app name
    // passed to run_native: eframe also keys its storage location on that name.
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("{APP_TITLE} v{}", env!("CARGO_PKG_VERSION")))
        .with_min_inner_size([800.0, 500.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    match load_window_state() {
        Some(w) => {
            viewport = viewport.with_inner_size([w.w, w.h]);
            if let (Some(x), Some(y)) = (w.x, w.y) {
                viewport = viewport.with_position([x, y]);
            }
            if w.maximized {
                viewport = viewport.with_maximized(true);
            }
        }
        None => viewport = viewport.with_inner_size([DEFAULT_WIDTH, default_height()]),
    }
    let opts = eframe::NativeOptions {
        viewport,
        // Follow the Windows light/dark setting live (title bar and app); dark if it can't be detected.
        follow_system_theme: true,
        default_theme: eframe::Theme::Dark,
        ..Default::default()
    };
    eframe::run_native(
        APP_TITLE,
        opts,
        Box::new(|cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            let app = App::new();
            // Start in the right theme on the very first frame (avoids a dark flash when Light is chosen).
            cc.egui_ctx.set_visuals(visuals_for(wants_dark(
                app.theme,
                cc.integration_info.system_theme,
            )));
            app.start_watcher(cc.egui_ctx.clone());
            if let Some(l) = listener {
                start_instance_listener(l, cc.egui_ctx.clone());
            }
            Box::new(app)
        }),
    )
}
