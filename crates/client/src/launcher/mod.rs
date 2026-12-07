//! The player launcher (docs/design/launcher.md): `openhl` with **no arguments** (or a
//! double-click) — the "point at your Hogwarts Legacy folder and play" front door. Every
//! other subcommand (`play`, `level`, `view`, `create`, `voice`, `music`, `assets`,
//! `doctor`, `terrain`, `--connect`, bots, `--headless`, `--exit-after`/`--screenshot`) is
//! untouched — this module is only entered when `main.rs` sees no subcommand (or the hidden
//! `--launcher-test` flag, for verification).
//!
//! **One Bevy app, one window** ([`frontend`]): the game itself (`play::build` in its
//! `FrontEnd` embedding: world streamer, player, avatar builder, music, creator) is built
//! first and starts loading the moment the window opens, *behind* the launcher's menus.
//! [`GameState`] drives it: `Launcher` (login / character / play / settings screens, a
//! progress bar of the real background work) ⇄ `Creator` (the character creator on a
//! preview, in the same app) → `Loading` (HL's loading screen, only for whatever is still
//! left) → `InGame`. Everything is themed with HL's own UI, read from the install at
//! runtime ([`crate::ui_theme`]).
//!
//! The one exception is the very first run on a machine where the install can't be found
//! automatically: the world and avatar asset sources must be registered before the app's
//! window exists, so the folder screen runs as a small app of its own and, once a folder
//! is validated and saved, relaunches `openhl` (one time only).

mod directory;
mod flags;
mod flow;
mod friends;
mod frontend;
mod hl_screens;
pub mod host;
mod lastspot;
pub mod link;
mod menu;
mod menu_button;
mod news;
mod played;
mod prep;
mod realms;
mod scheme;
mod servers;
mod settings;
mod shell;
mod ui;
pub(crate) mod update;
mod wallet;

use std::path::PathBuf;

use anyhow::Context;
use bevy::prelude::*;

pub use settings::{QualityChoice, RESOLUTIONS, Settings, WindowModeChoice, apply_live as settings_apply_live, path as settings_path};
/// The player files whose names and addresses the bug report scrubs (`crate::release::scrub`).
pub(crate) use {friends::path as friends_path, lastspot::path as last_spot_path, servers::{list_path as servers_path, meta_path as servers_meta_path}};

/// Settings changed from inside the game (HL's settings screen, `crate::hlui::settings`): the
/// launcher's app takes them as its own (saved, applied live); without a launcher the sender
/// saves and applies them itself.
#[derive(Message, Clone, Debug)]
pub struct InGameSettings(pub Settings);

/// "Exit to Main Menu" from inside the game (HL's Field Guide Save/Load and Exit page,
/// `UI_BP_Settings_SaveLoad`'s `button_exitToMain`): the launcher fades out, ends the session in
/// place (online: disconnects from the server; `crate::net::disarm`), parks a fresh offline
/// body at the world's start and returns to character select, without restarting the process.
/// Only the launcher's app handles it: show the button only when [`exit_to_menu_available`].
#[derive(Message, Clone, Copy, Debug, Default)]
pub struct ExitToMenu;

/// The running app is the player launcher's (so [`ExitToMenu`] has somewhere to go); a plain
/// `openhl play` has no main menu.
// (Read by HL's Field Guide, `crate::hlui`, to show `button_exitToMain`.)
#[allow(dead_code)]
pub fn exit_to_menu_available(state: Option<Res<State<GameState>>>) -> bool {
    state.is_some_and(|s| *s.get() == GameState::InGame)
}

/// Run condition: gameplay input is live. In the launcher's app that is [`GameState::InGame`]
/// only (the menus, the creator and the loading screen all hold input: `camera::InputBlocked`);
/// without a launcher (`openhl play`, previews) always.
///
/// The in-game screens' key toggles (map, gear, voice, ...) must run under this: one that ran
/// under the menus flipped `InputBlocked` with every press of its key while the player typed a
/// name, and the next click locked and hid the cursor (owner play-test 2026-10-12, RC21).
pub fn gameplay_active(state: Option<Res<State<GameState>>>) -> bool {
    state.is_none_or(|s| *s.get() == GameState::InGame)
}

/// The front end's top-level state (only exists in the launcher's app; `openhl play` has none).
#[derive(States, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum GameState {
    /// The launcher's screens, with the world loading behind them.
    #[default]
    Launcher,
    /// The character creator (same app, a preview avatar in a studio).
    Creator,
    /// HL's loading screen for whatever is still loading after Play.
    Loading,
    InGame,
}

/// RC66 (docs/design/launcher.md "Launcher v3"): the main menu (Play, Servers, Character,
/// Settings, Quit) and the one-press PLAY. `OPENHL_LAUNCHER_V2=1`: the v2 shell (tabs, Home,
/// Friends, Profile) as before.
pub(crate) fn v3() -> bool {
    !std::env::var("OPENHL_LAUNCHER_V2").is_ok_and(|v| v.trim() == "1")
}

/// The launcher's screens (inside [`GameState::Launcher`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Screen {
    /// v3: the main menu (`menu::main_menu`).
    Main,
    /// Detect (or pick) the game install (first run without auto-detection only).
    Folder,
    /// Display name (+ dev/offline mode for now; a real `Auth` plugs in later).
    Login,
    /// Pick or create a saved character.
    Character,
    /// Offline/Online + server address (kept for `--launcher-test play`; the flow goes through `Servers`).
    PlayMenu,
    /// Pick the server to play on (name, ping, players, status), then Join: the shell's Play tab,
    /// a server browser (`shell::play`).
    Servers,
    Settings,
    /// The shell's landing tab (`shell::home`).
    Home,
    /// Friends and their presence (`shell::friends`).
    Friends,
    /// Account, avatar, character summary and balance (`shell::profile`).
    Profile,
}

/// `openhl --launcher-test <step> [--screenshot <png>] [--exit-after <secs>] [--menu-secs <s>]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestStep {
    /// Shoot one launcher screen (with the world loading behind it).
    Screen(Screen),
    /// Open the creator (on the first saved character) and shoot it once the preview settles.
    Creator,
    /// RC84: the creator's every tab, then Body type male -> female -> male (one character on the
    /// stage throughout), one screenshot each next to `--screenshot` (`<stem>-<nn>-<name>.png`).
    CreatorTour,
    /// Press Play after `--menu-secs`, shoot the loading screen mid-load.
    Loading,
    /// The whole front-end click-through (no OS input): character select -> server list -> back ->
    /// creator -> Save (returns to character select with the new character selected) -> server
    /// list -> Play offline -> loading; one screenshot per stage next to `--screenshot`.
    Flow,
    /// Press Play after `--menu-secs`, shoot once in game (`--exit-after` s after playable), log timings.
    InGame,
    /// The shell's tabs one after another (Home, Play, Friends, Profile, Settings pages,
    /// Characters), one screenshot each next to `--screenshot` (`<stem>-<n>-<tab>.png`).
    Tour,
    /// v3: every screen and PLAY state (first run, returning, waking, connecting, each error,
    /// Servers, Character, Settings), the states set directly (no network), one screenshot each
    /// next to `--screenshot` (`<stem>-<n>-<name>.png`).
    Sheet,
    /// v3, against the configured realms directory: the account screen's Sign in (finished in the
    /// browser), then PLAY, shots on the way and once in game.
    Live,
}

#[derive(Clone, Debug)]
pub(crate) struct TestMode {
    pub step: TestStep,
    pub name: String,
    pub screenshot: PathBuf,
    pub exit_after: f32,
    pub menu_secs: f32,
}

const USAGE: &str = "usage: openhl                          launch the player launcher (the world loads behind it)
       openhl --launcher-test <folder|main|account|login|home|character|servers|friends|profile|play|settings|creator|creator-tour|flow|tour|sheet|live|loading|ingame>
                              [--screenshot <out.png>] [--exit-after <secs>] [--menu-secs <secs>]";

fn parse_test(mut args: impl Iterator<Item = String>) -> anyhow::Result<Option<TestMode>> {
    let Some(first) = args.next() else { return Ok(None) };
    if first != "--launcher-test" {
        anyhow::bail!("unknown argument {first}\n{USAGE}");
    }
    let name = args.next().context(format!("--launcher-test needs a step\n{USAGE}"))?;
    let step = match name.as_str() {
        "folder" => TestStep::Screen(Screen::Folder),
        "main" => TestStep::Screen(Screen::Main),
        "login" | "account" => TestStep::Screen(Screen::Login),
        "character" => TestStep::Screen(Screen::Character),
        "play" => TestStep::Screen(Screen::PlayMenu),
        "servers" => TestStep::Screen(Screen::Servers),
        "settings" => TestStep::Screen(Screen::Settings),
        "home" => TestStep::Screen(Screen::Home),
        "friends" => TestStep::Screen(Screen::Friends),
        "profile" => TestStep::Screen(Screen::Profile),
        "creator" => TestStep::Creator,
        "creator-tour" => TestStep::CreatorTour,
        "loading" => TestStep::Loading,
        "ingame" => TestStep::InGame,
        "flow" => TestStep::Flow,
        "tour" => TestStep::Tour,
        "sheet" => TestStep::Sheet,
        "live" => TestStep::Live,
        s => anyhow::bail!("unknown --launcher-test step {s}\n{USAGE}"),
    };
    let mut t = TestMode {
        step,
        screenshot: shared::paths::openhl_home()
            .map(|d| d.join("scratch").join("launcher").join(format!("{name}.png")))
            .unwrap_or_else(|| PathBuf::from(format!("{name}.png"))),
        name,
        exit_after: 2.5,
        menu_secs: 3.0,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--screenshot" => t.screenshot = args.next().context("--screenshot needs a value")?.into(),
            "--exit-after" => t.exit_after = args.next().context("--exit-after needs a value")?.parse().context("--exit-after")?,
            "--menu-secs" => t.menu_secs = args.next().context("--menu-secs needs a value")?.parse().context("--menu-secs")?,
            s => anyhow::bail!("unknown argument {s}\n{USAGE}"),
        }
    }
    Ok(Some(t))
}

/// `openhl` (no args), `openhl "openhl://join/<host>:<port>"` (`link`) or `openhl --launcher-test ...`.
///
/// A player's launcher keeps its session record (`release::session`): how it ended is read by
/// the next start. When the last start died before its menu, a newer version is offered before
/// anything heavy loads ([`update::before_menu`]).
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    use crate::release::session::{self, End};
    if let Some(home) = shared::paths::openhl_home().filter(|_| !crate::release::unattended()) {
        let v = session::begin(&home);
        if v.bad > 0 {
            early(true, format!("launcher: the last {} session(s) ended badly; checking for a newer OpenHL at once", v.bad));
        }
        // The update runs and this launcher exits. Its session stays open: if the update never
        // happened, the next start asks again.
        if v.before_menu && update::before_menu() {
            return Ok(());
        }
    }
    let r = start(args);
    session::end(if r.is_ok() { End::Clean } else { End::Error });
    r
}

fn start(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let launched = std::time::Instant::now();
    let args: Vec<String> = args.collect();
    let link = link::from_args(&args);
    let test = if link.is_some() { None } else { parse_test(args.into_iter())? };
    // Website links open this OpenHL (`scheme`); a `--launcher-test` run leaves the registry alone.
    if test.is_none()
        && let Some(line) = scheme::repair_at_start()
    {
        early(false, line);
    }
    let mut settings = Settings::load();
    // Hardware scaling (docs/design/hardware-scaling.md): at first launch and when the hardware
    // changed, the detected quality tier and texture pool go into the settings before they apply
    // (`OPENHL_HW_AUTO=0` opts out; `--launcher-test` and capture runs only detect and log).
    let before_hw_ms = launched.elapsed().as_secs_f32() * 1000.0;
    let hw_split = crate::hw::preflight(&mut settings, test.is_none()).map_or_else(|| "auto tier off".to_owned(), |p| p.split.clone());
    let preflight_ms = launched.elapsed().as_secs_f32() * 1000.0;
    if let Some(dir) = &settings.game_dir {
        // SAFETY: single-threaded here (no app, no worker threads yet).
        unsafe { std::env::set_var("OPENHL_GAME_DIR", dir) };
    }
    let mut located = hlassets::locate::find_install();
    // RC83: a saved folder that stopped being an install (the game moved or was uninstalled):
    // auto-detection gets a turn before the folder screen (an OPENHL_GAME_DIR the player set stays).
    let user_env = std::env::var_os("OPENHL_GAME_DIR").is_some_and(|v| settings.game_dir.as_ref().is_none_or(|d| d.as_os_str() != v));
    if located.is_err()
        && !user_env
        && let Some(saved) = settings.game_dir.clone()
    {
        early(true, format!("launcher: the saved game folder {} isn't an install now ({}); trying auto-detection", saved.display(), hlassets::locate::explain_bad_dir(&saved)));
        // SAFETY: single-threaded here (no app, no worker threads yet).
        unsafe { std::env::remove_var("OPENHL_GAME_DIR") };
        located = hlassets::locate::find_install();
        match &located {
            Ok(_) => {
                settings.game_dir = None;
                let _ = settings.save();
            }
            Err(_) => unsafe { std::env::set_var("OPENHL_GAME_DIR", &saved) },
        }
    }
    let found = match located {
        Ok(i) => {
            early(false, format!("launcher: Hogwarts Legacy ({}) build {} at {}", i.store, i.build_id, i.root.display()));
            true
        }
        Err(e) => {
            // RC83: what was checked goes to the log only; the screen shows one short line.
            early(true, format!("launcher: Hogwarts Legacy not found: {e:#} | checked {}", hlassets::locate::search_report()));
            false
        }
    };
    let folder_test = test.as_ref().is_some_and(|t| t.step == TestStep::Screen(Screen::Folder));
    if !found || folder_test {
        // A saved folder (or OPENHL_GAME_DIR) that stopped being an install: say why in one line.
        let reason = std::env::var_os("OPENHL_GAME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).filter(|d| hlassets::locate::resolve_root(d).is_none()).map(|d| hlassets::locate::short_bad_dir(&d).to_owned());
        // First run without auto-detection: the folder screen alone, then a relaunch.
        let relaunch = ui::run_folder_app(settings, test, reason)?;
        if relaunch {
            spawn_self(Vec::new(), &[])?;
        }
        return Ok(());
    }
    // rc183-load: the phases before the app's logger exists (the log's first line came 0.7-5 s in).
    early(
        false,
        format!(
            "startup: process to launcher {:.0} ms (GPU lock, allocator), settings + hardware {preflight_ms:.0} ms (links + settings {before_hw_ms:.0} ms, {hw_split}), install found at {:.0} ms",
            process_started().map_or(0.0, |t| launched.duration_since(t).as_secs_f32() * 1000.0),
            launched.elapsed().as_secs_f32() * 1000.0
        ),
    );
    frontend::run(settings, test, launched, link)
}

/// rc183-load: when `main` began (set first thing in `main.rs` `run`), for the startup line.
static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Marks the process start (first call wins).
pub fn mark_process_start() {
    let _ = PROCESS_START.set(std::time::Instant::now());
}

fn process_started() -> Option<std::time::Instant> {
    PROCESS_START.get().copied()
}

/// RC83: lines from before the app (and its logger) exist: printed to stderr at once and written to
/// the log by [`flush_early_logs`] on the app's first frame (warn: true = WARN).
static EARLY: std::sync::Mutex<Vec<(bool, String)>> = std::sync::Mutex::new(Vec::new());

fn early(warn: bool, msg: String) {
    eprintln!("{msg}");
    if let Ok(mut v) = EARLY.lock() {
        v.push((warn, msg));
    }
}

/// Startup system of the launcher's apps: the lines [`early`] kept.
pub(crate) fn flush_early_logs() {
    let lines = EARLY.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    for (w, m) in lines {
        if w {
            warn!("{m}");
        } else {
            info!("{m}");
        }
    }
}

/// Env var a launcher-spawned `openhl create` carries: when it exits it reopens the
/// launcher on this screen (see `main.rs`). The single-app launcher no longer spawns the
/// creator, but `openhl create` keeps honouring it.
pub const RETURN_ENV: &str = "OPENHL_RETURN_TO_LAUNCHER";

/// Starts `openhl <args>` as a new process and returns, so this process (and its GPU
/// lock) exits before the child needs the lock.
fn spawn_self(args: Vec<String>, env: &[(&str, &str)]) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("locating openhl.exe")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(&args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.spawn().with_context(|| format!("starting openhl {}", args.join(" ")))?;
    Ok(())
}

/// Relaunches the launcher (no args) on `screen`; used after a `RETURN_ENV` creator exits.
/// `select` (a character name) is the creator's "Save & return" result, if any.
pub fn relaunch_on(screen: &str, select: Option<&str>) {
    let mut env = vec![(START_SCREEN_ENV, screen.to_owned())];
    if let Some(name) = select {
        env.push((SELECT_CHAR_ENV, name.to_owned()));
    }
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let _ = spawn_self(Vec::new(), &env);
}

/// Env var the launcher reads to open on a given screen.
const START_SCREEN_ENV: &str = "OPENHL_LAUNCHER_SCREEN";
/// Env var the launcher reads to pre-select a character on the Character screen.
pub(crate) const SELECT_CHAR_ENV: &str = "OPENHL_LAUNCHER_SELECT_CHAR";

/// Validates `dir` the same way `locate::find_install` validates `OPENHL_GAME_DIR` (that's
/// the only entry point `hlassets::locate` exposes for a manual path), restoring the
/// previous override on failure so a bad guess doesn't wreck auto-detection.
fn validate_dir(dir: &std::path::Path) -> anyhow::Result<hlassets::locate::Install> {
    let prev = std::env::var_os("OPENHL_GAME_DIR");
    // SAFETY: called from the folder app's single Bevy app thread only.
    unsafe { std::env::set_var("OPENHL_GAME_DIR", dir) };
    let result = hlassets::locate::find_install();
    if result.is_err() {
        unsafe {
            match &prev {
                Some(p) => std::env::set_var("OPENHL_GAME_DIR", p),
                None => std::env::remove_var("OPENHL_GAME_DIR"),
            }
        }
    }
    result
}
