//! Crash discipline (server hardening, 2026-10-30; docs/release/server-hosting.md "Crashes").
//!
//! - **Crash reports.** A panic hook writes `server-crash-<UTC stamp>.txt` into the crash folder
//!   (`<db dir>\crashes`, `OPENHL_SERVER_CRASH_DIR` overrides; the newest 10 are kept): the
//!   message and location, a backtrace, version and protocol, uptime, players online and the last
//!   40 log lines (a ring kept by [`log_layer`]). The path goes to stderr too.
//! - **Guarded schedules.** A panicking system used to unwind through `app.run()` and take every
//!   player down (Bevy's executors catch a system's panic, finish the others, then re-raise it).
//!   Each of the frame's schedules (First .. Last, and FixedFirst .. FixedLast every tick) now
//!   runs under `catch_unwind` *inside* its own `World::schedule_scope`, so the schedule is put
//!   back and the frame carries on with the next one; the panicked schedule's executor is
//!   replaced (a fresh one: the old one's bookkeeping stops mid-run on a panic). The cost is that
//!   frame's remaining systems of that one schedule. Each caught panic queues the console's
//!   `/save` (the normal commit path: one complete transaction per character, never a half-applied
//!   write). The same panic site caught more than `server.panic_resume_max` times in 60 s (a
//!   system that will keep failing) starts the graceful shutdown instead: players are told
//!   "server error", everyone is saved, the store is flushed, exit code 101.
//!   A schedule nested deeper than these (avian's physics step) is lost to its panic: the server
//!   goes straight to the same shutdown (saved, exit 101) instead of running on without physics.
//! - **One report per panic.** A panic in a task-pool thread is raised again on the thread that
//!   waits for it, so the hook sees it twice, on two threads at once. Reports are written one at a
//!   time, and the same site and message again within [`RERAISE_S`] points at the first report
//!   instead of writing (RC57: interleaving into) a second one.
//! - **Fatal shutdown deadline.** Once a shutdown for a lost schedule or the cap is under way,
//!   further panics are logged as follow-ons (no new verdict), and if the process is still up
//!   [`FATAL_EXIT_S`] later (a schedule that panics every frame can starve the shutdown system),
//!   it exits with 101 at once (`OPENHL_SERVER_FATAL_EXIT=0`: no deadline).
//!
//! `OPENHL_SERVER_PANIC_RESUME=0`: no guards (a panic ends the process as before; the report is
//! still written).

use std::{
    collections::VecDeque,
    io::Write,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Instant, SystemTime},
};

use bevy::{
    app::{FixedMain, FixedMainScheduleOrder, Main, MainScheduleOrder, RunFixedMainLoop},
    ecs::schedule::{InternedScheduleLabel, MultiThreadedExecutor, ScheduleLabel, SingleThreadedExecutor},
    log::BoxedLayer,
    prelude::*,
};

/// Crash reports kept in the folder.
const KEEP_REPORTS: usize = 10;
/// Log lines kept for the report.
const RING_LINES: usize = 40;
/// The window the panic cap counts in.
const PANIC_WINDOW_S: f32 = 60.0;
/// Exit code of a shutdown forced by repeated panics (Rust's own panic exit code).
pub const PANIC_EXIT: u8 = 101;
/// The same site and message within this many seconds is one panic raised again on another thread.
pub const RERAISE_S: f32 = 2.0;
/// Real seconds a fatal shutdown may take before the process exits with [`PANIC_EXIT`] regardless.
pub const FATAL_EXIT_S: f32 = 10.0;

static START: OnceLock<Instant> = OnceLock::new();
static DIR: OnceLock<PathBuf> = OnceLock::new();
/// Players online (kept by [`count_players`]).
static PLAYERS: AtomicUsize = AtomicUsize::new(0);
static RING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The last panic's (site, report path), for the guard's log line and cap.
static LAST: Mutex<Option<(String, Option<PathBuf>)>> = Mutex::new(None);
/// The last report the hook wrote: (site, message, when, path). Held while writing, so two threads
/// never write at once.
type Written = (String, String, Instant, Option<PathBuf>);
static WRITTEN: Mutex<Option<Written>> = Mutex::new(None);

/// `OPENHL_SERVER_PANIC_RESUME=0`: no guarded schedules.
pub fn resume_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SERVER_PANIC_RESUME").is_ok_and(|v| v.trim() == "0"))
}

/// The crash folder: `OPENHL_SERVER_CRASH_DIR`, else `crashes` beside the store.
pub fn crash_dir(db: &Path) -> PathBuf {
    std::env::var_os("OPENHL_SERVER_CRASH_DIR").map(PathBuf::from).unwrap_or_else(|| db.parent().map_or_else(|| PathBuf::from("crashes"), |d| d.join("crashes")))
}

/// `YYYYMMDD-HHMMSS` (UTC).
fn stamp(t: SystemTime) -> String {
    let s = t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    crate::persist::backup_name(s).trim_start_matches("openhl-").trim_end_matches(".db").to_owned()
}

/// Keeps the newest `keep` `server-crash-*.txt` in `dir`.
fn prune(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("server-crash-") && n.ends_with(".txt"))).collect();
    v.sort();
    let extra = v.len().saturating_sub(keep);
    for p in v.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
}

/// Writes one report; returns its path.
pub fn write_report(dir: &Path, site: &str, message: &str, backtrace: &str) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    prune(dir, KEEP_REPORTS - 1);
    let mut path = dir.join(format!("server-crash-{}.txt", stamp(SystemTime::now())));
    let mut k = 2;
    while path.exists() {
        path = dir.join(format!("server-crash-{}-{k}.txt", stamp(SystemTime::now())));
        k += 1;
    }
    let mut f = std::fs::File::create(&path).ok()?;
    let up = START.get().map_or(0.0, |s| s.elapsed().as_secs_f32());
    let ring: Vec<String> = RING.lock().map(|r| r.iter().cloned().collect()).unwrap_or_default();
    let _ = writeln!(
        f,
        "{}\nthread: {}\nargs: {:?}\nuptime: {:.0} s\nplayers online: {}\n\npanic at {site}:\n{message}\n\nbacktrace:\n{backtrace}\n\nlast {} log lines:\n{}",
        shared::version::describe(shared::net::PROTOCOL_ID),
        std::thread::current().name().unwrap_or("?"),
        std::env::args().collect::<Vec<_>>(),
        up,
        PLAYERS.load(Ordering::Relaxed),
        ring.len(),
        ring.join("")
    );
    Some(path)
}

/// Writes the report for one panic unless it is the same panic raised again on another thread
/// (same site and message within [`RERAISE_S`]); returns (path, whether this call wrote it).
/// Serialised: a second thread waits until the first report is complete.
pub fn report_once(dir: Option<&Path>, site: &str, message: &str, backtrace: &str) -> (Option<PathBuf>, bool) {
    let mut w = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, m, at, p)) = w.as_ref()
        && s == site
        && m == message
        && at.elapsed().as_secs_f32() < RERAISE_S
    {
        return (p.clone(), false);
    }
    let path = dir.and_then(|d| write_report(d, site, message, backtrace));
    *w = Some((site.to_owned(), message.to_owned(), Instant::now(), path.clone()));
    (path, true)
}

/// Installs the hook (once, before the app is built). The previous hook (stderr) still runs.
pub fn install_panic_hook(db: &Path) {
    let _ = START.set(Instant::now());
    let _ = DIR.set(crash_dir(db));
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let site = info.location().map_or_else(|| "?".to_owned(), |l| format!("{}:{}", l.file(), l.line()));
        let message = info.payload().downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "(non-text panic)".into());
        let bt = std::backtrace::Backtrace::capture().to_string();
        let (path, wrote) = report_once(DIR.get().map(PathBuf::as_path), &site, &message, &bt);
        match (&path, wrote) {
            (Some(p), true) => eprintln!("server crash report: {}", p.display()),
            (Some(p), false) => eprintln!("server crash report (the same panic raised again on thread {}): {}", std::thread::current().name().unwrap_or("?"), p.display()),
            (None, _) => {}
        }
        if let Ok(mut last) = LAST.lock() {
            *last = Some((site, path));
        }
        prev(info);
    }));
}

/// A writer that keeps the last [`RING_LINES`] log lines for the crash report.
struct RingWriter;

impl Write for RingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut r) = RING.lock() {
            r.push_back(String::from_utf8_lossy(buf).into_owned());
            while r.len() > RING_LINES {
                r.pop_front();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `LogPlugin::custom_layer`: the ring of recent log lines.
pub fn log_layer(_app: &mut App) -> Option<BoxedLayer> {
    use bevy::log::tracing_subscriber::fmt;
    Some(Box::new(fmt::layer().with_ansi(false).with_target(false).with_writer(|| RingWriter)))
}

/// Caught panics: (real seconds, site).
#[derive(Resource, Default)]
pub struct PanicLog {
    recent: VecDeque<(f32, String)>,
    pub caught: u32,
    /// A fatal shutdown is under way: (real seconds it started, why).
    pub fatal: Option<(f32, String)>,
}

impl PanicLog {
    /// Records one at `now`; true when `site` has now been caught more than `max` times in the window.
    pub fn record(&mut self, now: f32, site: &str, max: u32) -> bool {
        while self.recent.front().is_some_and(|(t, _)| now - t > PANIC_WINDOW_S) {
            self.recent.pop_front();
        }
        self.recent.push_back((now, site.to_owned()));
        self.caught += 1;
        self.recent.iter().filter(|(_, s)| s == site).count() as u32 > max
    }
}

/// The frame's schedules, run guarded by [`guarded_main`] / [`guarded_fixed_main`] instead of
/// Bevy's own runners (whose label lists are emptied).
#[derive(Resource, Default)]
struct Guarded {
    main: Vec<InternedScheduleLabel>,
    fixed: Vec<InternedScheduleLabel>,
}

pub struct CrashPlugin;

impl Plugin for CrashPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PanicLog>().add_systems(Last, count_players);
        if resume_enabled() {
            app.init_resource::<Guarded>()
                .add_systems(Main, guarded_main.after(Main::run_main))
                .add_systems(FixedMain, guarded_fixed_main.after(FixedMain::run_fixed_main));
        }
    }

    /// After every plugin is built: take the schedule lists over (startup schedules stay Bevy's).
    fn cleanup(&self, app: &mut App) {
        if !resume_enabled() {
            return;
        }
        let main = std::mem::take(&mut app.world_mut().resource_mut::<MainScheduleOrder>().labels);
        let fixed = std::mem::take(&mut app.world_mut().resource_mut::<FixedMainScheduleOrder>().labels);
        info!("crash: {} frame and {} fixed-tick schedules run guarded (a panicking system is reported, the server carries on)", main.len(), fixed.len());
        app.insert_resource(Guarded { main, fixed });
    }
}

fn count_players(q: Query<(), With<crate::ServerPlayer>>) {
    PLAYERS.store(q.iter().count(), Ordering::Relaxed);
}

/// `OPENHL_SERVER_FATAL_EXIT=0`: no deadline on a fatal shutdown.
fn fatal_exit_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_SERVER_FATAL_EXIT"))
}

/// True when a fatal shutdown has run longer than [`FATAL_EXIT_S`] at `now`.
pub fn fatal_overdue(log: &PanicLog, now: f32) -> bool {
    log.fatal.as_ref().is_some_and(|(t, _)| now - t > FATAL_EXIT_S)
}

fn guarded_main(world: &mut World) {
    let now = world.get_resource::<Time<Real>>().map_or(0.0, |t| t.elapsed_secs());
    if fatal_exit_enabled()
        && let Some(log) = world.get_resource::<PanicLog>()
        && fatal_overdue(log, now)
    {
        let why = log.fatal.as_ref().map(|f| f.1.clone()).unwrap_or_default();
        error!("server error: the shutdown after {why} did not finish in {FATAL_EXIT_S:.0} s; exiting with {PANIC_EXIT} now (each caught panic queued /save)");
        eprintln!("server error: shutdown overdue after {why}; exit {PANIC_EXIT}");
        std::process::exit(PANIC_EXIT.into());
    }
    let labels = world.resource::<Guarded>().main.clone();
    for l in labels {
        run_guarded(world, l);
    }
}

fn guarded_fixed_main(world: &mut World) {
    let labels = world.resource::<Guarded>().fixed.clone();
    for l in labels {
        run_guarded(world, l);
    }
}

/// Runs one schedule; a panic in it is caught inside its scope (so the schedule is put back).
pub fn run_guarded(world: &mut World, label: InternedScheduleLabel) {
    let caught = world.try_schedule_scope(label, |w, s| {
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| s.run(w)));
        if r.is_err() {
            // A fresh executor: the old one stopped mid-run with its bookkeeping set.
            if label == RunFixedMainLoop.intern() {
                s.set_executor(SingleThreadedExecutor::new());
            } else {
                s.set_executor(MultiThreadedExecutor::new());
            }
        }
        r.is_err()
    });
    if matches!(caught, Ok(true)) {
        after_panic(world, label);
    }
}

/// A caught panic: logged, everyone saved through `/save`, or the shutdown past the cap.
fn after_panic(world: &mut World, label: InternedScheduleLabel) {
    let now = world.get_resource::<Time<Real>>().map_or(0.0, |t| t.elapsed_secs());
    let (site, report) = LAST.lock().ok().and_then(|l| l.clone()).unwrap_or_else(|| ("?".into(), None));
    let max = crate::server_tuning::PANIC_RESUME_MAX.get();
    let over = world.get_resource_mut::<PanicLog>().is_some_and(|mut p| p.record(now, &site, max));
    // A schedule nested inside the one that panicked (avian's physics step) is gone for good: its
    // runner skips it silently from now on, so the server would run on without it. Stop instead.
    let lost = lost_schedules(world);
    let report = report.map_or_else(|| "no report written".to_owned(), |p| format!("report {}", p.display()));
    if let Some(mut c) = world.get_resource_mut::<crate::persist::PersistCommands>() {
        c.0.push("/save".into());
    }
    let fatal = world.get_resource::<PanicLog>().and_then(|p| p.fatal.clone());
    if let Some((_, why)) = fatal {
        // Already going down: a follow-on panic (e.g. a despawn touching the half-stepped physics
        // world), not a new verdict.
        error!("server error: another panic in {label:?} at {site} while shutting down after {why} ({report})");
    } else if over || !lost.is_empty() {
        let why = if lost.is_empty() {
            error!("server error: a system in {label:?} panicked at {site} more than {max} times in {PANIC_WINDOW_S:.0} s; saving and shutting down, exit {PANIC_EXIT} ({report})");
            format!("repeated panics at {site}")
        } else {
            error!("server error: a panic at {site} in {label:?} lost the nested schedule(s) {}; saving and shutting down, exit {PANIC_EXIT} ({report})", lost.join(", "));
            format!("losing {}", lost.join(", "))
        };
        if let Some(mut p) = world.get_resource_mut::<PanicLog>() {
            p.fatal = Some((now, why));
        }
        if let Some(mut s) = world.get_resource_mut::<crate::shutdown::Shutdown>() {
            s.request(shared::net::ServerShutdown { restarting: false, message: "server error".into() }, AppExit::from_code(PANIC_EXIT));
        }
    } else {
        error!("server error: recovered from a panic in {label:?} at {site}; everyone is being saved ({report})");
    }
}

/// Schedules taken out of `Schedules` and never put back, apart from the ones running right now
/// around the guard (`Main`, `RunFixedMainLoop`, `FixedMain`).
fn lost_schedules(world: &World) -> Vec<String> {
    let running = [Main.intern(), RunFixedMainLoop.intern(), FixedMain.intern()];
    let Some(s) = world.get_resource::<bevy::ecs::schedule::Schedules>() else { return vec![] };
    let mut v: Vec<String> = s.get_temporarily_removed().into_iter().filter(|l| !running.contains(l)).map(|l| format!("{l:?}")).collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Resource, Default)]
    struct Runs(u32);

    #[derive(Resource)]
    struct Boom(bool);

    fn maybe_panic(boom: Res<Boom>, mut runs: ResMut<Runs>) {
        runs.0 += 1;
        if boom.0 {
            panic!("test panic (crash::tests)");
        }
    }

    /// A panicking Update system is caught inside its schedule: the app keeps updating (the
    /// schedule is still there and runs again), a `/save` is queued, and the same site past the
    /// cap requests the shutdown.
    #[test]
    fn guarded_schedules_survive_a_panic() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Runs>()
            .insert_resource(Boom(true))
            .init_resource::<crate::persist::PersistCommands>()
            .init_resource::<crate::shutdown::Shutdown>()
            .add_plugins(CrashPlugin)
            .add_systems(Update, maybe_panic);
        app.finish();
        app.cleanup();
        let max = crate::server_tuning::PANIC_RESUME_MAX.get();
        for _ in 0..max {
            app.update();
        }
        assert_eq!(app.world().resource::<Runs>().0, max, "Update ran every frame");
        assert!(app.world().resource::<crate::persist::PersistCommands>().0.iter().all(|c| c == "/save"));
        assert!(!app.world().resource::<crate::shutdown::Shutdown>().in_progress(), "under the cap");
        app.update();
        assert!(app.world().resource::<crate::shutdown::Shutdown>().in_progress(), "past the cap");
        app.world_mut().resource_mut::<Boom>().0 = false;
        app.update();
        assert_eq!(app.world().resource::<Runs>().0, max + 2, "still running after the panics");
    }

    #[derive(bevy::ecs::schedule::ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
    struct Nested;

    fn run_nested(world: &mut World) {
        // As avian runs its physics step: a missing schedule is skipped silently.
        let _ = world.try_schedule_scope(Nested, |w, s| s.run(w));
    }

    /// A panic inside a schedule nested in a guarded one loses that schedule: the server shuts down
    /// at once instead of running on without it.
    #[test]
    fn a_lost_nested_schedule_shuts_down() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Runs>()
            .insert_resource(Boom(true))
            .init_resource::<crate::persist::PersistCommands>()
            .init_resource::<crate::shutdown::Shutdown>()
            .add_plugins(CrashPlugin)
            .init_schedule(Nested)
            .add_systems(Nested, maybe_panic)
            .add_systems(Update, run_nested);
        app.finish();
        app.cleanup();
        app.update();
        assert!(app.world().resource::<crate::shutdown::Shutdown>().in_progress(), "lost schedule: shutting down at the first panic");
    }

    /// RC57: avian's physics step panicked in FixedPostUpdate and the server had to stop. The whole
    /// path ends in `AppExit` 101 (what `main` turns into the process exit code), a follow-on panic
    /// while going down is logged without a new verdict, and the deadline fires only once overdue.
    #[test]
    fn a_lost_physics_step_exits_101() {
        #[derive(Resource)]
        struct FollowOn(bool);
        fn follow_on(mut f: ResMut<FollowOn>) {
            if f.0 {
                f.0 = false;
                panic!("test follow-on panic (crash::tests)");
            }
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Runs>()
            .insert_resource(Boom(true))
            .insert_resource(FollowOn(false))
            .init_resource::<crate::persist::PersistCommands>()
            .add_plugins((CrashPlugin, crate::shutdown::ShutdownPlugin))
            .init_schedule(Nested)
            .add_systems(Nested, maybe_panic)
            .add_systems(FixedPostUpdate, run_nested)
            .add_systems(Update, follow_on);
        app.finish();
        app.cleanup();
        let t0 = std::time::Instant::now();
        while app.world().resource::<PanicLog>().fatal.is_none() && t0.elapsed().as_secs_f32() < 5.0 {
            app.update();
        }
        let (since, why) = app.world().resource::<PanicLog>().fatal.clone().expect("the lost physics step is fatal");
        assert!(why.contains("Nested"), "{why}");
        app.world_mut().resource_mut::<FollowOn>().0 = true;
        let mut exit = None;
        while exit.is_none() && t0.elapsed().as_secs_f32() < 5.0 {
            app.update();
            exit = app.should_exit();
        }
        assert_eq!(exit, Some(AppExit::from_code(PANIC_EXIT)), "a lost physics step exits with 101");
        let log = app.world().resource::<PanicLog>();
        assert_eq!(log.fatal.as_ref().map(|f| f.0), Some(since), "the follow-on panic kept the first verdict");
        assert!(!fatal_overdue(log, since + FATAL_EXIT_S - 0.1) && fatal_overdue(log, since + FATAL_EXIT_S + 0.1));
    }

    /// One panic seen on two threads at once (a task-pool panic raised again on the waiting thread)
    /// gives one intact report; a different panic gets its own.
    #[test]
    fn one_report_per_panic_across_threads() {
        let dir = std::env::temp_dir().join(format!("openhl-crash-once-{}", std::process::id()));
        let site = format!("once.rs:{}", std::process::id());
        let hits: Vec<(Option<PathBuf>, bool)> = std::thread::scope(|sc| {
            let h: Vec<_> = (0..4).map(|_| sc.spawn(|| report_once(Some(&dir), &site, "index out of bounds", ""))).collect();
            h.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(hits.iter().filter(|h| h.1).count(), 1, "written once");
        let first = hits[0].0.clone().unwrap();
        assert!(hits.iter().all(|h| h.0.as_ref() == Some(&first)), "every thread points at the one report");
        let text = std::fs::read_to_string(&first).unwrap();
        assert_eq!(text.matches("panic at ").count(), 1, "not interleaved: {text}");
        let (other, wrote) = report_once(Some(&dir), &site, "another message", "");
        assert!(wrote && other.as_ref() != Some(&first), "a different panic gets its own report");
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            let _ = std::fs::remove_file(f.path());
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// The cap counts one site within the window only.
    #[test]
    fn panic_cap_counts_one_site_in_the_window() {
        let mut p = PanicLog::default();
        assert!(!p.record(0.0, "a", 2));
        assert!(!p.record(1.0, "b", 2));
        assert!(!p.record(2.0, "a", 2));
        assert!(p.record(3.0, "a", 2));
        assert!(!p.record(100.0, "a", 2), "old ones expire");
    }

    /// Reports are written with the log ring and pruned to the newest few.
    #[test]
    fn reports_are_written_and_pruned() {
        let dir = std::env::temp_dir().join(format!("openhl-crash-test-{}", std::process::id()));
        let _ = RingWriter.write(b"a log line\n");
        let p = write_report(&dir, "x.rs:1", "boom", "").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("panic at x.rs:1") && text.contains("a log line"), "{text}");
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            let _ = std::fs::remove_file(f.path());
        }
        let _ = std::fs::remove_dir(&dir);
    }
}
