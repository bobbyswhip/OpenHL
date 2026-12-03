//! Release support (docs/release/RELEASE.md): what a player's machine needs beyond the game.
//!
//! - **Log file**: windowed sessions (the launcher, `openhl play`) also write their log to
//!   `<OpenHL home>/logs/openhl-<UTC time>.log` ([`log_layer`]); the newest [`KEEP_LOGS`] stay.
//! - **Crash file**: a panic writes `<OpenHL home>/logs/crash-<UTC time>.txt` (message, place,
//!   backtrace, version, command line) before the usual panic output ([`install_panic_hook`]).
//! - **`openhl report`**: one text file a player can send us: version, OS, RAM, GPU, install and
//!   cache state, the settings file, the newest logs (tails) and crash files. Home paths are
//!   shortened to `~`; account names, character names and server addresses are replaced by
//!   tokens ([`scrub`]). Characters, sign-in tokens, keys and the server DB are never included.
//! - **`openhl report <file>`**: sends a bug report the player wrote ([`sendreport`]).
//! - **`openhl prepare`**: the launcher's first-run preparation without a window (install
//!   discovery, disk space, opening the containers, the world index, HL's music score), plus cache verify/repair
//!   (`hlassets::cachecheck`). Honours `OPENHL_HOME` and `--game-dir`, so it can be tried on a
//!   scratch cache without touching the player's own.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, bail};
use hlassets::cachecheck::utc_stamp;

pub mod autoreport;
pub mod scrub;
pub mod sendreport;
pub mod session;

/// Log files kept (oldest deleted first).
pub const KEEP_LOGS: usize = 10;
/// Crash files kept.
pub const KEEP_CRASHES: usize = 20;
/// Below this much free space on the cache drive, preparation refuses to start.
pub const MIN_FREE_GB: f64 = 5.0;
/// Below this, it warns (the cache grows as the world is explored; `OPENHL_RT_CACHE_GB` caps it).
pub const WARN_FREE_GB: f64 = 20.0;

fn logs_dir() -> Option<PathBuf> {
    shared::paths::openhl_path("logs")
}

/// Files in `dir` whose names start with `prefix`, newest first.
fn newest(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut v: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|(_, p)| p).collect()
}

fn prune(dir: &Path, prefix: &str, keep: usize) {
    for old in newest(dir, prefix).into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

// ---- Exit notices (docs/release/readiness-audit.md H3) ------------------------------------------
//
// A double-clicked exe has nobody reading its console, so a self-close (the safety watchdog), a
// crash or a launcher start-up error must say so on screen. The dialog is shown by a SEPARATE,
// detached `openhl --exit-notice <title> <text>` process: the dying process never waits on it
// (the RAM watchdog must free the memory at once; a crash must not hold the GPU lock), and a
// crash inside the dialog code can't recurse. Automated runs (OPENHL_CAPTURE_DIR, bots, autotest,
// `--exit-after`, CI, OPENHL_NO_DIALOG=1) and console subcommands (prepare, report, ...) log only.

/// Hidden argument of the notice process.
pub const NOTICE_ARG: &str = "--exit-notice";
/// Hidden self-test: `openhl --exit-notice-test panic|ram` exercises the real crash / RAM-watchdog paths.
pub const NOTICE_TEST_ARG: &str = "--exit-notice-test";
/// Set in the notice process (and honoured by everyone): never show a dialog.
const NO_DIALOG_ENV: &str = "OPENHL_NO_DIALOG";

static LOG_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static LAST_CRASH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static WINDOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A windowed session (launcher, play, creator...): its self-closes get a dialog.
pub fn set_windowed() {
    WINDOWED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Unattended run (tests, bots, capture, CI): exits are logged, never shown as a dialog.
pub fn unattended() -> bool {
    unattended_in(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0"), &std::env::args().collect::<Vec<_>>())
}

fn unattended_in(env_set: impl Fn(&str) -> bool, args: &[String]) -> bool {
    const ENV: [&str; 6] = ["OPENHL_CAPTURE_DIR", NO_DIALOG_ENV, "OPENHL_FLOW_EXIT", "OPENHL_CINE_EXIT", "OPENHL_AUTOTEST", "CI"];
    const ARGS: [&str; 5] = ["--exit-after", "--autotest", "--bot", "--headless", "--launcher-test"];
    ENV.iter().any(|e| env_set(e)) || args.iter().any(|a| ARGS.iter().any(|f| a == f || a.starts_with(&format!("{f}="))))
}

/// Where this session's log went (the newest log file, else the logs folder).
pub fn log_hint() -> String {
    LOG_PATH
        .get()
        .cloned()
        .or_else(logs_dir)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(no log folder)".into())
}

/// The notice's last argument when it offers the update (Yes / No).
const OFFER_UPDATE: &str = "update";

/// Shows `text` in a native message box from a detached helper process, without waiting for it.
/// No-op for console subcommands and unattended runs (the caller has logged the reason already).
/// A newer OpenHL this PC already heard of (`launcher::update`'s cache; never the network) is
/// offered in the same box: Yes updates from the helper. Else an installed copy names its
/// Start-menu **Update OpenHL**, which works even when OpenHL can't start.
pub fn exit_notice(title: &str, text: &str) {
    if !WINDOWED.load(std::sync::atomic::Ordering::Relaxed) || unattended() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let newer = crate::launcher::update::known_newer().map(|r| r.version);
    let text = notice_with_update(text, newer.as_deref(), crate::launcher::update::installed());
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(NOTICE_ARG).arg(title).arg(text);
    if newer.is_some() {
        cmd.arg(OFFER_UPDATE);
    }
    cmd.env(NO_DIALOG_ENV, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console flashes up behind the message box.
        cmd.creation_flags(0x0800_0000);
    }
    if let Err(e) = cmd.spawn() {
        eprintln!("could not show the exit message ({e})");
    }
}

/// An exit notice's text with the way to a newer version: the offer (`newer`), else the
/// Start-menu shortcut (`installed`: the installer's layout, which has it).
fn notice_with_update(text: &str, newer: Option<&str>, installed: bool) -> String {
    match newer {
        Some(v) => format!("{text}\n\nUpdate to OpenHL {v} now?"),
        None if installed => format!("{text}\n\nTo update or repair OpenHL: Start menu > Update OpenHL."),
        None => text.to_owned(),
    }
}

/// The notice process: one message box, then exit (Yes on an update offer updates).
pub fn notice_main(mut args: impl Iterator<Item = String>) {
    let title = args.next().unwrap_or_else(|| "OpenHL".into());
    let text = args.next().unwrap_or_default();
    let offer = args.next().as_deref() == Some(OFFER_UPDATE);
    let answer = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(&title)
        .set_description(&text)
        .set_buttons(if offer { rfd::MessageButtons::YesNo } else { rfd::MessageButtons::Ok })
        .show();
    if offer && answer == rfd::MessageDialogResult::Yes {
        crate::launcher::update::update_known();
    }
}

/// The text of a crash notice.
fn crash_text(crash: Option<&Path>, log: &str) -> String {
    format!(
        "OpenHL ran into an internal error and had to close.\n\n{}To send us a bug report, run make-report.cmd in the OpenHL folder (or `openhl report`) and attach the file it writes.\n\nLog: {log}",
        crash.map(|c| format!("Crash details were saved to:\n{}\n\n", c.display())).unwrap_or_default()
    )
}

/// The process is about to exit after a panic: say so (see [`exit_notice`]) and offer the report.
pub fn crash_notice() {
    session::end(session::End::Panic);
    autoreport::session_end();
    let crash = LAST_CRASH.lock().ok().and_then(|c| c.clone());
    exit_notice("OpenHL crashed", &crash_text(crash.as_deref(), &log_hint()));
}

/// The launcher (or a game session it started) stopped with an error: say why.
pub fn launcher_error_notice(e: &anyhow::Error) {
    autoreport::error(bugreport::Kind::Launch, e);
    autoreport::session_end();
    exit_notice("OpenHL stopped", &format!("OpenHL stopped because of an error:\n\n{e:#}\n\nLog: {}", log_hint()));
}

/// `openhl --exit-notice-test panic|ram`: the real crash / low-memory paths, without a game window.
pub fn notice_test_main(mut args: impl Iterator<Item = String>) {
    set_windowed();
    match args.next().as_deref() {
        Some("panic") => panic!("exit-notice self-test: a deliberate panic"),
        Some("ram") => {
            // The real watchdog thread with a threshold no PC meets: it closes the process.
            // SAFETY: single-threaded here (the watchdog thread starts below).
            unsafe { std::env::set_var("OPENHL_SAFETY_MIN_FREE_MB", "100000000") };
            crate::safety::spawn_watch(false);
            std::thread::sleep(std::time::Duration::from_secs(30));
            eprintln!("exit-notice self-test: the watchdog did not fire");
            std::process::exit(1);
        }
        _ => eprintln!("usage: openhl {NOTICE_TEST_ARG} panic|ram"),
    }
}

/// `LogPlugin::custom_layer` for windowed sessions: the console log, also written to a file.
pub fn log_layer(_app: &mut bevy::app::App) -> Option<bevy::log::BoxedLayer> {
    use bevy::log::tracing_subscriber::fmt;
    let dir = logs_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    prune(&dir, "openhl-", KEEP_LOGS - 1);
    let path = dir.join(format!("openhl-{}.log", utc_stamp(SystemTime::now())));
    let mut file = std::fs::File::create(&path).ok()?;
    let _ = LOG_PATH.set(path.clone());
    let _ = writeln!(file, "{}\nargs: {:?}\n", shared::version::describe(shared::net::PROTOCOL_ID), std::env::args().collect::<Vec<_>>());
    // Error reports: this session's `error!` lines, and a native crash's marker for the next start.
    autoreport::install_crash_filter(Some(&path));
    let file_layer: bevy::log::BoxedLayer = Box::new(fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(file)));
    let errors: bevy::log::BoxedLayer = Box::new(autoreport::Collector);
    Some(Box::new(vec![file_layer, errors]))
}

/// Writes a crash file on panic, then runs the previous hook (the usual stderr output).
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = logs_dir()
            && std::fs::create_dir_all(&dir).is_ok()
        {
            prune(&dir, "crash-", KEEP_CRASHES - 1);
            let path = dir.join(format!("crash-{}.txt", utc_stamp(SystemTime::now())));
            if let Ok(mut f) = std::fs::File::create(&path) {
                let thread = std::thread::current();
                let _ = writeln!(
                    f,
                    "{}\nthread: {}\nargs: {:?}\n\n{info}\n\nbacktrace:\n{}",
                    shared::version::describe(shared::net::PROTOCOL_ID),
                    thread.name().unwrap_or("?"),
                    std::env::args().collect::<Vec<_>>(),
                    std::backtrace::Backtrace::force_capture()
                );
                eprintln!("crash details saved to {} (run `openhl report` to make a file you can send us)", path.display());
                // For the crash notice main() shows if this panic ends the process.
                if let Ok(mut last) = LAST_CRASH.lock() {
                    *last = Some(path.clone());
                }
                // The error report (offered at exit, or on the next start if the process dies first).
                let location = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_default();
                let message = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
                autoreport::panic(&location, &message, &std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
        prev(info);
    }));
}

/// Free bytes on the drive holding `path` (the longest matching mount point).
pub fn free_space(path: &Path) -> Option<u64> {
    let want = path.to_string_lossy().to_lowercase();
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| want.starts_with(&d.mount_point().to_string_lossy().to_lowercase()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The player-facing refusal when the cache drive is nearly full (None: enough room, or unknown).
pub fn low_disk_message(cache: &Path) -> Option<String> {
    let free = free_space(cache)? as f64 / GB;
    (free < MIN_FREE_GB).then(|| low_disk_message_text(free, cache))
}

pub(crate) fn low_disk_message_text(free_gb: f64, cache: &Path) -> String {
    format!(
        "not enough free disk space for OpenHL's cache: {free_gb:.1} GB free on the drive with {} (at least {MIN_FREE_GB:.0} GB needed; free some space, or set OPENHL_HOME to a folder on a bigger drive)",
        cache.display()
    )
}

/// The runtime cache dir a launch would use, without creating anything (None: none yet).
fn current_rt(cache: &Path) -> Option<PathBuf> {
    let fmt = hlassets::cache::FORMAT_VERSION.to_string();
    let stamp = |d: &Path| std::fs::read_to_string(d.join(hlassets::cache::STAMP)).ok().map(|s| s.trim().to_owned());
    if let Some(d) = std::env::var_os("OPENHL_RT_DIR").map(PathBuf::from) {
        return d.is_dir().then_some(d);
    }
    let plain = cache.join("rt");
    if stamp(&plain).as_deref() == Some(fmt.as_str()) {
        return Some(plain);
    }
    let v = cache.join(format!("rt_v{fmt}"));
    v.is_dir().then_some(v)
}

const PREPARE_USAGE: &str = "usage: openhl prepare [--game-dir <dir>] [--verify | --repair] [--deep] [--no-world] [--purge] [--clear-cache]
  Prepares the game the way the launcher's first run does, without a window:
  finds the Hogwarts Legacy install, checks disk space, opens the game files and builds
  the world index and HL's music (graph + Ogg files, ~2.6 GB) into the cache
  (resumable: an interrupted run starts the step again).
  --game-dir <dir>  use this install (any folder inside or above it works too)
  --verify          then check the cache for damaged or unfinished files (report only)
  --repair          then check, remove unfinished files and quarantine damaged ones
                    (they are regenerated on the next launch; close the game and server first)
  --deep            also parse every JSON file while checking (slower)
  --no-world        skip opening the game files / world index / music (only discovery + checks)
  --purge           now (not in the background): delete outdated cache versions and share
                    duplicate textures (every launch also does this by itself)
  --clear-cache     delete this game build's whole cache first (everything is rebuilt from
                    the install as you play; close the game and server first)
  env: OPENHL_HOME=<dir> puts the cache, settings and logs there instead of the default";

/// `openhl prepare ...`
pub fn prepare_main(mut args: impl Iterator<Item = String>) -> Result<()> {
    let (mut game_dir, mut verify, mut repair, mut deep, mut world) = (None::<PathBuf>, false, false, false, true);
    let (mut purge, mut clear) = (false, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--game-dir" => game_dir = Some(args.next().context("--game-dir needs a folder")?.into()),
            "--verify" => verify = true,
            "--repair" => repair = true,
            "--deep" => deep = true,
            "--no-world" => world = false,
            "--purge" => purge = true,
            "--clear-cache" => clear = true,
            "-h" | "--help" => {
                println!("{PREPARE_USAGE}");
                return Ok(());
            }
            s => bail!("unknown argument {s}\n{PREPARE_USAGE}"),
        }
    }
    println!("{}", shared::version::describe(shared::net::PROTOCOL_ID));
    let home = shared::paths::openhl_home().context("no per-user data folder (set OPENHL_HOME)")?;
    println!("OpenHL folder : {}", home.display());
    // Same precedence as the launcher: an explicit folder, else the one saved in settings.
    let dir = game_dir.or_else(|| crate::launcher::Settings::load().game_dir);
    if let Some(d) = &dir {
        // SAFETY: single-threaded here (no app or worker threads yet).
        unsafe { std::env::set_var("OPENHL_GAME_DIR", d) };
        println!("game folder   : {} (given)", d.display());
    }
    let install = match hlassets::locate::find_install() {
        Ok(i) => i,
        Err(e) => {
            println!("install       : NOT FOUND");
            println!("  {e:#}");
            if dir.is_none() {
                println!("  Looked in: the Steam libraries (registry + libraryfolders.vdf), the Epic Games launcher's manifests");
                println!("  (Heroic/legendary on Linux and macOS). Run `openhl` to pick the folder, or pass --game-dir <folder>.");
            }
            bail!("no Hogwarts Legacy install");
        }
    };
    println!("install       : {} ({}, build {})", install.root.display(), install.store, install.build_id);
    let mut cache = hlassets::locate::cache_dir(&install.build_id)?;
    println!("cache         : {}", cache.display());
    if clear {
        let trash = cache.with_file_name(format!("{}.cleared-{}", cache.file_name().unwrap_or_default().to_string_lossy(), utc_stamp(SystemTime::now())));
        std::fs::rename(&cache, &trash).with_context(|| format!("{} is in use: close the game and the server, then try again", cache.display()))?;
        let freed = hlassets::cache::stats(&trash).bytes;
        std::fs::remove_dir_all(&trash).with_context(|| format!("deleting {}", trash.display()))?;
        println!("cache cleared : {:.1} GB freed", freed as f64 / GB);
        cache = hlassets::locate::cache_dir(&install.build_id)?;
    }
    match free_space(&cache) {
        Some(b) => {
            let gb = b as f64 / GB;
            println!("free space    : {gb:.1} GB");
            if gb < WARN_FREE_GB {
                println!("  warning: under {WARN_FREE_GB:.0} GB free; the cache grows while you explore (cap it with OPENHL_RT_CACHE_GB=<GB>)");
            }
        }
        None => println!("free space    : unknown"),
    }
    if let Some(msg) = low_disk_message(&cache) {
        bail!(msg);
    }
    if let Some(from) = hlassets::cache::pending_upgrade(&cache) {
        println!("cache upgrade : format {from} -> {}: re-preparing from your install (one time; the old cache is removed afterwards)", hlassets::cache::FORMAT_VERSION);
    }
    if world {
        let t = Instant::now();
        let ticker = ticker("opening the game files and the world index");
        let r = crate::world::direct::shared_provider().and_then(|_| crate::world::direct::enable());
        ticker.store(true, std::sync::atomic::Ordering::Relaxed);
        match r {
            Ok(()) => println!("world         : ready in {:.1} s ({})", t.elapsed().as_secs_f32(), crate::world::direct::world_dir().map(|d| d.display().to_string()).unwrap_or_default()),
            Err(e) => {
                println!("world         : FAILED after {:.1} s", t.elapsed().as_secs_f32());
                bail!("preparing the world: {e:#}");
            }
        }
    }
    if world {
        // HL's interactive music (docs/design/M5b-music.md): music_graph.json + music/<id>.ogg,
        // built natively from the install (no hlconv). The client also builds it on first launch
        // if this step never ran; here it gets console progress.
        let t = Instant::now();
        let dir = hlassets::music::default_dir(&install)?;
        if hlassets::music::is_ready(&dir) {
            println!("music         : ready ({})", dir.display());
        } else {
            println!("music         : building HL's score from the install (under a minute on most PCs)...");
            let last = std::sync::Mutex::new(Instant::now());
            let progress = |what: &str, done: usize, total: usize| {
                let mut l = last.lock().unwrap();
                if l.elapsed().as_secs_f32() >= 5.0 || (total > 1 && done == total) {
                    *l = Instant::now();
                    println!("  {what} {done}/{total}");
                }
            };
            let log = |l: String| {
                // The summary is printed below; keep failures and the bank census.
                if l.contains("media ") || l.contains("error") || l.starts_with("music: bank") {
                    println!("  {l}");
                }
            };
            match hlassets::music::ensure(&install, 0, &progress, &log) {
                Ok(d) => println!("music         : ready in {:.1} s ({})", t.elapsed().as_secs_f32(), d.display()),
                Err(e) => {
                    println!("music         : FAILED after {:.1} s", t.elapsed().as_secs_f32());
                    bail!("preparing the music: {e:#}");
                }
            }
        }
    }
    if purge && let Some(rt) = current_rt(&cache) {
        let t = Instant::now();
        let (n, freed) = hlassets::cache::purge_stale(&cache, &rt);
        let (links, saved) = hlassets::cache::dedupe_textures(&rt);
        println!(
            "purge         : {n} outdated folder(s) removed ({:.1} GB), {links} duplicate textures shared ({:.1} GB) in {:.0} s",
            freed as f64 / GB,
            saved as f64 / GB,
            t.elapsed().as_secs_f32()
        );
    }
    if verify || repair {
        let Some(rt) = current_rt(&cache) else {
            println!("cache check   : no runtime cache yet (nothing to check)");
            return Ok(());
        };
        let t = Instant::now();
        let mut last = Instant::now();
        let r = hlassets::cachecheck::check(&cache, &rt, deep, repair, |i, n| {
            if last.elapsed().as_secs_f32() > 5.0 {
                last = Instant::now();
                println!("  checked {i}/{n} files...");
            }
        });
        print_check(&r, t.elapsed().as_secs_f32());
        if !repair && !r.findings.is_empty() {
            bail!("{} damaged or unfinished cache file(s); run `openhl prepare --repair` with the game and server closed", r.findings.len());
        }
    }
    Ok(())
}

fn print_check(r: &hlassets::cachecheck::Report, secs: f32) {
    println!(
        "cache check   : {} — {} files, {:.1} GB, format {} ({}), {:.0} s",
        r.rt.display(),
        r.files,
        r.bytes as f64 / GB,
        r.stamp.as_deref().unwrap_or("none"),
        if r.stamp_current() { "current" } else { "OLD: the next launch moves to a fresh folder" },
        secs
    );
    for (d, s) in &r.other_dirs {
        println!("  other cache folder: {} (format {}; safe to delete while the game is closed)", d.display(), s.as_deref().unwrap_or("?"));
    }
    if r.findings.is_empty() {
        println!("  no damaged or unfinished files");
    }
    for f in r.findings.iter().take(50) {
        println!("  {}: {}{}", f.path.display(), f.problem, f.action.as_ref().map(|a| format!(" -> {a}")).unwrap_or_default());
    }
    if r.findings.len() > 50 {
        println!("  ... and {} more", r.findings.len() - 50);
    }
    if let Some(q) = &r.quarantine {
        println!("  damaged files moved to {} (delete it whenever you like)", q.display());
    }
}

/// Prints "still working" every 10 s until the returned flag is set.
fn ticker(what: &'static str) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s = stop.clone();
    println!("world         : {what} (the first run builds the index and can take several minutes)...");
    let _ = std::thread::Builder::new().name("prepare-ticker".into()).spawn(move || {
        let t = Instant::now();
        loop {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if s.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
            }
            println!("  still working ({:.0} s)", t.elapsed().as_secs_f32());
        }
    });
    stop
}

// Last `max` bytes of a text file, whole lines (shared with the error reports).
use bugreport::tail;

const REPORT_USAGE: &str = "usage: openhl report <file> [--attach-log]
       openhl report - [--attach-log]
       openhl report [--out <file>]
  openhl report <file> sends a bug report you wrote to the OpenHL team: a UTF-8 text or
  Markdown file, at most 48 KB (- reads it from standard input). The first line is its title.
  Say what happened, the steps to get there, your PC, and any log lines.
  --attach-log  also send the end of the newest game log and hardware.ron (names and
                addresses taken out)
  Prints \"Report sent.\" (or \"Already received.\" / \"Already sent.\") and exits 0; otherwise
  prints why it was not sent and exits 1.
  openhl report [--out <file>] instead writes a diagnostics file to attach yourself: version,
  OS, RAM, GPU, install and cache state, settings, the newest logs and crash files. Never
  includes characters, account or character names, server addresses, passwords or keys.
  Default: <OpenHL folder>/reports/openhl-report-<time>.txt";

/// `openhl report [--out <file>]`, or `openhl report <file|-> [--attach-log]` ([`sendreport`]).
pub fn report_main(mut args: impl Iterator<Item = String>) -> Result<()> {
    let (mut out, mut send, mut attach) = (None::<PathBuf>, None::<String>, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--out" => out = Some(args.next().context("--out needs a file")?.into()),
            "--attach-log" => attach = true,
            "-h" | "--help" => {
                println!("{REPORT_USAGE}");
                return Ok(());
            }
            s if send.is_none() && (s == "-" || !s.starts_with('-')) => send = Some(a.clone()),
            s => bail!("unknown argument {s}\n{REPORT_USAGE}"),
        }
    }
    match (send, out) {
        (Some(file), None) => sendreport::main(&file, attach),
        (Some(_), Some(_)) => bail!("--out writes a file and a file name sends one: use one\n{REPORT_USAGE}"),
        (None, _) if attach => bail!("--attach-log goes with a file to send\n{REPORT_USAGE}"),
        (None, out) => write_report(out),
    }
}

/// `openhl report [--out <file>]`: the diagnostics file.
fn write_report(out: Option<PathBuf>) -> Result<()> {
    let home = shared::paths::openhl_home().context("no per-user data folder (set OPENHL_HOME)")?;
    let mut r = String::new();
    let mut put = |s: String| {
        r.push_str(&s);
        r.push('\n');
    };
    put(format!("# OpenHL report {}", utc_stamp(SystemTime::now())));
    put(shared::version::describe(shared::net::PROTOCOL_ID));
    put(format!("os: {} {} ({})", std::env::consts::OS, std::env::consts::ARCH, sysinfo::System::long_os_version().unwrap_or_default()));
    {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        put(format!("ram: {:.1} GB total, {:.1} GB available", sys.total_memory() as f64 / GB, sys.available_memory() as f64 / GB));
        put(format!("cpus: {}", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0)));
    }
    if let Ok(g) = std::fs::read_to_string(shared::paths::platform_home().unwrap_or_default().join("gpu_seen.txt")) {
        put(format!("gpu: {}", g.trim()));
    }
    put(format!("OpenHL folder: {}", home.display()));
    put(String::new());
    put("## Install and cache".into());
    match hlassets::locate::find_install() {
        Ok(i) => {
            put(format!("install: {} ({}, build {})", i.root.display(), i.store, i.build_id));
            if let Ok(cache) = hlassets::locate::cache_dir(&i.build_id) {
                put(format!("cache: {}", cache.display()));
                if let Some(f) = free_space(&cache) {
                    put(format!("free space: {:.1} GB", f as f64 / GB));
                }
                for e in std::fs::read_dir(&cache).into_iter().flatten().flatten() {
                    let p = e.path();
                    let stamp = std::fs::read_to_string(p.join(hlassets::cache::STAMP)).ok().map(|s| s.trim().to_owned());
                    put(format!("  {}{}", e.file_name().to_string_lossy(), stamp.map(|s| format!(" (format {s})")).unwrap_or_default()));
                }
            }
        }
        Err(e) => put(format!("install: NOT FOUND ({e:#})")),
    }
    put(format!("binkhelper: {}", crate::video_convert::find_helper().map(|p| p.display().to_string()).unwrap_or_else(|| "not found (paintings stay stills)".into())));
    put(String::new());
    put("## settings.ron".into());
    let settings = crate::launcher::settings_path();
    put(std::fs::read_to_string(&settings).map_or_else(|_| "(none)".into(), |t| scrub::settings(&t)));
    // Account names, character names and server addresses never leave in the logs.
    let names = scrub::Scrub::from_files(&settings);
    if let Some(logs) = logs_dir() {
        let crashes = newest(&logs, "crash-");
        put(format!("## Crash files ({} kept, newest 5 shown)", crashes.len()));
        for c in crashes.iter().take(5) {
            put(format!("### {}", c.display()));
            put(names.apply(&tail(c, 64 * 1024)));
        }
        let all = newest(&logs, "openhl-");
        put(format!("## Logs ({} kept, newest 3 shown, last 512 KB each)", all.len()));
        for l in all.iter().take(3) {
            put(format!("### {}", l.display()));
            put(names.apply(&tail(l, 512 * 1024)));
        }
    }
    // Shorten home paths (user names) in everything above.
    let r = bugreport::shorten_home(&r);
    let out = out.unwrap_or_else(|| home.join("reports").join(format!("openhl-report-{}.txt", utc_stamp(SystemTime::now()))));
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&out, r).with_context(|| format!("writing {}", out.display()))?;
    println!("report written: {}", out.display());
    println!("Send this file with your bug report. It contains no characters, account or character names, server addresses, passwords or keys.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_whole_lines() {
        let p = std::env::temp_dir().join(format!("openhl-tail-{}.txt", std::process::id()));
        std::fs::write(&p, "first line\nsecond line\nthird\n").unwrap();
        assert_eq!(tail(&p, 1000), "first line\nsecond line\nthird\n");
        let t = tail(&p, 10);
        assert!(t.starts_with("[... ") && t.ends_with("third\n") && !t.contains("second"), "{t}");
        let _ = std::fs::remove_file(&p);
    }

    /// The cache's exported tangents (hlassets `export::glb::mikk_tangents`) must equal what Bevy's
    /// `Mesh::generate_tangents` computes on load, bit for bit: the client skips regenerating them.
    #[test]
    fn exported_tangents_match_bevy() {
        use bevy::asset::RenderAssetUsages;
        use bevy::mesh::{Indices, Mesh, PrimitiveTopology, VertexAttributeValues};
        // A bent strip with a mirrored UV shell on half of it (w = -1 there).
        let mut pos = vec![];
        let mut nrm = vec![];
        let mut uv = vec![];
        for i in 0..6u32 {
            for j in 0..2u32 {
                let (x, y) = (i as f32 * 0.5, j as f32);
                pos.push([x, y, (x * 1.3).sin() * 0.3]);
                let n = [-(x * 1.3).cos() * 0.39, 0.0, 1.0];
                let l = (n[0] * n[0] + n[2] * n[2]).sqrt();
                nrm.push([n[0] / l, 0.0, n[2] / l]);
                let u = if i < 3 { x } else { 3.0 - x };
                uv.push([u, y]);
            }
        }
        let mut idx = vec![];
        for i in 0..5u32 {
            let (a, b, c, d) = (i * 2, i * 2 + 1, i * 2 + 2, i * 2 + 3);
            idx.extend([a, c, b, b, c, d]);
        }
        let ours = hlassets::export::glb::mikk_tangents(&idx, &pos, &nrm, &uv).expect("mikk");
        let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, pos.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, nrm.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uv.clone());
        mesh.insert_indices(Indices::U32(idx));
        mesh.generate_tangents().expect("bevy tangents");
        let Some(VertexAttributeValues::Float32x4(bevy)) = mesh.attribute(Mesh::ATTRIBUTE_TANGENT) else { panic!("no tangents") };
        assert_eq!(&ours, bevy);
        assert!(ours.iter().any(|t| t[3] < 0.0) && ours.iter().any(|t| t[3] > 0.0), "both handedness signs exercised");
    }

    #[test]
    fn unattended_runs_never_get_a_dialog() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let none = |_: &str| false;
        // A double-clicked player run: dialogs on.
        assert!(!unattended_in(none, &args(&["openhl"])));
        assert!(!unattended_in(none, &args(&["openhl", "play", "--connect", "1.2.3.4:5000"])));
        // Capture / CI / opt-out env, and every automated flag: never.
        for e in ["OPENHL_CAPTURE_DIR", "OPENHL_NO_DIALOG", "CI", "OPENHL_FLOW_EXIT"] {
            assert!(unattended_in(|k| k == e, &args(&["openhl"])), "{e}");
        }
        for f in [&["openhl", "play", "--exit-after", "30"][..], &["openhl", "play", "--autotest"], &["openhl", "play", "--bot", "square"], &["openhl", "--launcher-test", "x"], &["openhl", "create", "--exit-after=5"]] {
            assert!(unattended_in(none, &args(f)), "{f:?}");
        }
    }

    /// A crash's box offers a newer version this PC already knows of, else names the Start-menu
    /// shortcut (installed copies only), else stays as it was.
    #[test]
    fn exit_notice_names_the_way_to_update() {
        let t = notice_with_update("OpenHL crashed.", Some("1.0.4"), true);
        assert!(t.ends_with("\n\nUpdate to OpenHL 1.0.4 now?"), "{t}");
        assert!(notice_with_update("OpenHL crashed.", None, true).ends_with("Start menu > Update OpenHL."));
        assert_eq!(notice_with_update("OpenHL crashed.", None, false), "OpenHL crashed.");
    }

    #[test]
    fn crash_text_names_the_files() {
        let t = crash_text(Some(Path::new("C:/x/logs/crash-1.txt")), "C:/x/logs/openhl-1.log");
        assert!(t.contains("crash-1.txt") && t.contains("openhl-1.log") && t.contains("make-report.cmd"), "{t}");
        assert!(!crash_text(None, "logs").contains("Crash details"));
    }

    #[test]
    fn free_space_finds_the_temp_drive() {
        assert!(free_space(&std::env::temp_dir()).is_some());
    }
}
