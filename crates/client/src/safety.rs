//! Machine-safety watchdog: the client closes itself before it can drag the whole PC down.
//!
//! Owner 2026-10-03: a windowed flight test got so laggy it nearly crashed the PC — "have the game
//! self close when it gets to this state". A background thread (it keeps running when the main
//! loop is swamped) checks once a second:
//!
//! - **Memory (always on):** the *system* is about to run out: available physical RAM under the
//!   floor ([`mem_floor_for`]: a twelfth of total RAM, at least 1 GB, at most 4 GB, so 4 GB on the
//!   owner's 64 GB PC as before; `OPENHL_SAFETY_MIN_FREE_MB` overrides), or under
//!   [`COMMIT_FLOOR_MB`] of commit left (RAM plus page file, `GlobalMemoryStatusEx`). The first
//!   low second asks the game to shed memory ([`shed_requests`], `hw::memory`: allocator trim, warm
//!   tiers dropped) and the governor to step the quality down; the exit (4) comes only after
//!   [`MEM_STRIKES`] low seconds in a row while playing, [`MEM_STRIKES_LOADING`] while loading.
//!   1.0.2: a 15.3 GB laptop closed at 3030 MB available during a normal load (the fixed 4096 MB
//!   floor was chosen on a 64 GB PC); its floor is now 1305 MB.
//! - **Frame-rate collapse (automated runs: `--exit-after`, bots, autotest; or
//!   `OPENHL_SAFETY_FPS=1`):** once the game is ready, an average below `OPENHL_SAFETY_MIN_FPS`
//!   (default 8) over 30 s → exit 5; no frame at all for 20 s → exit 6. Paused behind a travel
//!   curtain (a load's hitches aren't a spiral: testqueue worldfeat-6 tripped on a /tp load at 15 s).
//!   render-132 TOUR (RC23): the 20 s exit closed a session whose render thread was blocked by the
//!   driver paging VRAM (7160 of a 6804 MiB budget), with 33 GB of RAM free and the frame about to
//!   finish (it moved on 0.8 s before the exit). A stall that is *progressing* (the threads moved
//!   to another schedule set within the last 20 s, or the driver reports us over / near its
//!   budget, i.e. a known paging stall) is now held to a hard cap of `OPENHL_SAFETY_STALL_HARD_S`
//!   (default 60 s, the netcode timeout, after which the session is lost anyway) with a WARN at
//!   20 s; a stall with no progress still exits at 20 s. The memory guard is untouched, and the
//!   frame guard applies to automated runs only.
//!
//! render-139 (RC28 NO-GO): a single 14.5 s main-thread stall at broom mount (driver busy:
//! nvidia-smi blocked too) put 14 zero-frame seconds into the 30 s window and the average fell
//! to 7.1 fps, exit 5, although the frames around it ran at ~14 fps. A *long stall* (at least
//! [`LONG_STALL_S`] s without a frame) is now judged by the stall guard alone, not counted as low
//! frame rate: when frames resume its seconds are dropped and the window starts afresh, so exit 5
//! needs a full [`FPS_WINDOW`] s of sub-threshold frame rate after it, a sustained collapse.
//! Forgiveness is budgeted ([`FORGIVE_MAX_S`] stalled seconds per [`FORGIVE_PERIOD_S`] s), so a
//! game that keeps stalling still exits. Pipeline compiles in flight (or finished within the last
//! [`STALL_S`] s) also count as a progressing stall for the no-frame guard.
//!
//! The exit is immediate (`process::exit`): a swamped main loop can't be trusted to reach
//! `AppExit`. The reason is printed to stderr and the log first, and a windowed player session
//! also gets a message box saying why (`release::exit_notice`, shown by a detached helper process
//! so the exit never waits for it; automated runs log only). `OPENHL_SAFETY=0` disables it.

use bevy::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

static FRAMES: AtomicU64 = AtomicU64::new(0);
static READY: AtomicBool = AtomicBool::new(false);
/// A travel curtain covers the view (a load in progress): the frame-rate guard pauses.
static LOADING: AtomicBool = AtomicBool::new(false);

/// FPS window (s) and the no-frame stall limit (s).
const FPS_WINDOW: usize = 30;
const STALL_S: u32 = 20;
/// The no-frame limit (s) for a stall that is progressing (see [`stall_verdict`]); never below
/// [`STALL_S`]. `OPENHL_SAFETY_STALL_HARD_S=20` restores the single limit.
const STALL_HARD_S_DEFAULT: u32 = 60;
/// Seconds without a frame that make a *long stall* (judged by the stall guard, not the FPS window).
const LONG_STALL_S: u32 = 3;
/// At most this many long-stall seconds are forgiven per [`FORGIVE_PERIOD_S`] (then they count).
const FORGIVE_MAX_S: u32 = 45;
const FORGIVE_PERIOD_S: u64 = 120;
/// Consecutive low-memory seconds before exiting while playing, and before the game is ready or
/// behind a travel curtain (a load's peak passes, and the shed has time to work).
const MEM_STRIKES: u32 = 3;
const MEM_STRIKES_LOADING: u32 = 10;
/// The available-RAM floor's bounds (MB) and share of total RAM.
const MEM_FLOOR_MIN_MB: f64 = 1024.0;
const MEM_FLOOR_MAX_MB: f64 = 4096.0;
const MEM_FLOOR_SHARE: f64 = 1.0 / 12.0;
/// Commit left (RAM + page file) under this = allocations are about to fail.
pub const COMMIT_FLOOR_MB: f64 = 1024.0;
/// Bumped on each low-memory episode's first second: `hw::memory` sheds what it can.
static SHED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The watchdog is counting low-memory seconds now (the governor steps down at once).
static PRESSURE: AtomicBool = AtomicBool::new(false);

/// The available-RAM floor (MB) for a machine with `total_mb` of RAM: a twelfth, 1-4 GB.
pub fn mem_floor_for(total_mb: f64) -> f64 {
    (total_mb * MEM_FLOOR_SHARE).clamp(MEM_FLOOR_MIN_MB, MEM_FLOOR_MAX_MB)
}

/// [`mem_floor_for`] unless `OPENHL_SAFETY_MIN_FREE_MB` sets it.
pub fn mem_floor_mb(total_mb: f64) -> f64 {
    std::env::var("OPENHL_SAFETY_MIN_FREE_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(|| mem_floor_for(total_mb))
}

/// Low-memory episodes so far (each asks for one shed).
pub fn shed_requests() -> u32 {
    SHED.load(Ordering::Relaxed)
}

pub fn memory_pressure() -> bool {
    PRESSURE.load(Ordering::Relaxed)
}

/// One sample of the system's memory (MB).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemSample {
    pub total_mb: f64,
    pub avail_mb: f64,
    /// Commit limit minus commit charge (RAM + page file left); `None` where unknown.
    pub commit_free_mb: Option<f64>,
}

#[derive(Debug, PartialEq)]
pub enum MemVerdict {
    Fine,
    /// The first low second: shed memory.
    Shed(String),
    Low(String, u32),
    Exit(String),
}

/// Consecutive low-memory seconds (pure, unit tested).
#[derive(Default)]
pub struct MemGuard {
    strikes: u32,
}

impl MemGuard {
    pub fn push(&mut self, s: MemSample, floor_mb: f64, loading: bool) -> MemVerdict {
        let why = if s.avail_mb < floor_mb {
            format!("your PC was nearly out of free RAM ({:.0} MB available)", s.avail_mb)
        } else if let Some(c) = s.commit_free_mb.filter(|c| *c < COMMIT_FLOOR_MB) {
            format!("your PC was nearly out of memory ({c:.0} MB of RAM and page file left)")
        } else {
            self.strikes = 0;
            return MemVerdict::Fine;
        };
        self.strikes += 1;
        if self.strikes >= if loading { MEM_STRIKES_LOADING } else { MEM_STRIKES } {
            MemVerdict::Exit(why)
        } else if self.strikes == 1 {
            MemVerdict::Shed(why)
        } else {
            MemVerdict::Low(why, self.strikes)
        }
    }
}

/// The system's memory now: `GlobalMemoryStatusEx` on Windows (the call sysinfo makes, plus the
/// commit numbers), sysinfo elsewhere.
pub fn system_mem(sys: &mut sysinfo::System) -> MemSample {
    const MB: f64 = 1024.0 * 1024.0;
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            length: u32,
            memory_load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page_file: u64,
            avail_page_file: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        }
        // SAFETY: a zeroed plain-data struct with its length set, as the API requires.
        let mut m: MemoryStatusEx = unsafe { std::mem::zeroed() };
        m.length = std::mem::size_of::<MemoryStatusEx>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            let _ = sys;
            return MemSample { total_mb: m.total_phys as f64 / MB, avail_mb: m.avail_phys as f64 / MB, commit_free_mb: Some(m.avail_page_file as f64 / MB) };
        }
    }
    sys.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
    MemSample { total_mb: sys.total_memory() as f64 / MB, avail_mb: sys.available_memory() as f64 / MB, commit_free_mb: None }
}

fn stall_hard_s() -> u32 {
    (env_num("OPENHL_SAFETY_STALL_HARD_S", STALL_HARD_S_DEFAULT as f64) as u32).max(STALL_S)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum StallVerdict {
    /// Under the limit.
    Keep,
    /// Over [`STALL_S`] but progressing: warn (once) and keep waiting for the hard cap.
    Hold,
    Exit,
}

/// The frame-stall verdict after `still_s` seconds without a frame: exit at [`STALL_S`] unless
/// the stall shows progress (`progressing`: a thread moved to another schedule set within the
/// last [`STALL_S`] s, or the driver has this process over / near its VRAM budget, i.e. the OS is
/// paging and allocating threads wait), then hold until `hard_s`. render-132 TOUR: 19 s in one
/// render `Prepare` under a driver at 7160 of 6804 MiB, the frame moving on 0.8 s before the exit.
pub fn stall_verdict(still_s: u32, hard_s: u32, progressing: bool) -> StallVerdict {
    let hard_s = hard_s.max(STALL_S);
    if still_s >= hard_s || (still_s >= STALL_S && !progressing) {
        StallVerdict::Exit
    } else if still_s >= STALL_S {
        StallVerdict::Hold
    } else {
        StallVerdict::Keep
    }
}

/// The frame-rate judge: a [`FPS_WINDOW`] s window of frames per second, with long stalls
/// forgiven (see the module docs). Pure, so it is unit tested.
#[derive(Default)]
pub struct FpsJudge {
    window: std::collections::VecDeque<u64>,
    /// Zero-frame seconds of the stall in progress (not in the window yet).
    pending_zeros: u32,
    /// (second, stalled seconds) of each forgiven stall.
    forgiven: std::collections::VecDeque<(u64, u32)>,
    t: u64,
}

#[derive(Debug, PartialEq)]
pub enum FpsEvent {
    None,
    /// A long stall ended and was dropped from the window (its length in s).
    Forgave(u32),
    /// Sustained collapse: the full window's average.
    Collapse(f64),
}

impl FpsJudge {
    /// One second's frame count.
    pub fn push(&mut self, delta: u64, min_fps: f64) -> FpsEvent {
        self.t += 1;
        if delta == 0 {
            self.pending_zeros += 1;
            return FpsEvent::None;
        }
        let mut ev = FpsEvent::None;
        let stalled = std::mem::take(&mut self.pending_zeros);
        while self.forgiven.front().is_some_and(|f| self.t.saturating_sub(f.0) > FORGIVE_PERIOD_S) {
            self.forgiven.pop_front();
        }
        let used: u32 = self.forgiven.iter().map(|f| f.1).sum();
        if stalled >= LONG_STALL_S && used + stalled <= FORGIVE_MAX_S {
            self.forgiven.push_back((self.t, stalled));
            self.window.clear();
            ev = FpsEvent::Forgave(stalled);
        } else {
            for _ in 0..stalled {
                self.push_second(0);
            }
        }
        self.push_second(delta);
        if self.window.len() == FPS_WINDOW {
            let avg = self.window.iter().sum::<u64>() as f64 / FPS_WINDOW as f64;
            if avg < min_fps {
                return FpsEvent::Collapse(avg);
            }
        }
        ev
    }

    fn push_second(&mut self, n: u64) {
        self.window.push_back(n);
        if self.window.len() > FPS_WINDOW {
            self.window.pop_front();
        }
    }

    /// Behind a loading curtain: start afresh.
    pub fn reset(&mut self) {
        self.window.clear();
        self.pending_zeros = 0;
    }
}

/// Evidence that a stalled frame is still going somewhere (see [`stall_verdict`]).
/// `compile_age_s`: seconds since a pipeline compile was last in flight or finished.
fn stall_progressing(compile_age_s: u32) -> (bool, String) {
    let moved = crate::transit::watchdog::progress_age_s();
    let paging = crate::render::vram::driver_paging();
    let compiling = compile_age_s < STALL_S;
    let why = format!(
        "threads last moved {} ago, driver {}, {}",
        if moved.is_finite() { format!("{moved:.1} s") } else { "never (stall watch off)".to_string() },
        crate::render::vram::driver_view_text(),
        bevy::render::render_resource::openhl_pipelines::status()
    );
    (moved < STALL_S as f32 || paging || compiling, why)
}

pub struct SafetyPlugin {
    /// Also guard the frame rate (automated runs).
    pub guard_fps: bool,
}

impl Plugin for SafetyPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("OPENHL_SAFETY").is_ok_and(|v| v == "0") {
            warn!("safety watchdog disabled (OPENHL_SAFETY=0)");
            return;
        }
        let guard_fps = self.guard_fps || std::env::var("OPENHL_SAFETY_FPS").is_ok_and(|v| v == "1");
        app.add_systems(Last, (count_frame, track_loading));
        spawn_watch(guard_fps);
    }
}

/// The game is playable: the frame-rate guard starts judging (loading screens don't count).
pub fn mark_ready() {
    READY.store(true, Ordering::Relaxed);
}

fn count_frame() {
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

fn track_loading(over: Option<Res<crate::world::stream::StreamOverride>>) {
    LOADING.store(over.is_some_and(|o| o.covered), Ordering::Relaxed);
}

fn env_num(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn bail(code: i32, why: &str, advice: &str) -> ! {
    error!("safety watchdog: {why}; closing the game to protect the machine (exit {code})");
    eprintln!("safety watchdog: {why}; closing the game to protect the machine (exit {code})");
    // The next start reads it (`release::session`): it looks for a newer version first.
    crate::release::session::end(crate::release::session::End::Watchdog(code));
    // A message box from a detached helper process: the exit below never waits for it.
    crate::release::exit_notice("OpenHL closed to protect your PC", &notice_text(why, advice, &crate::release::log_hint()));
    std::process::exit(code);
}

/// The player-facing text of a watchdog exit.
fn notice_text(why: &str, advice: &str, log: &str) -> String {
    format!("OpenHL closed itself to protect your PC: {why}.\n\n{advice}\n\nLog: {log}")
}

const MEM_ADVICE: &str = "Close other programs (web browsers, other games, video editors) to free some memory, then start OpenHL again.";
const FPS_ADVICE: &str = "Lower the graphics quality in Settings, close other programs, then start OpenHL again.";

pub(crate) fn spawn_watch(guard_fps: bool) {
    use sysinfo::{MemoryRefreshKind, RefreshKind, System};
    let mut sys = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()));
    let first = system_mem(&mut sys);
    let floor = mem_floor_mb(first.total_mb);
    let min_fps = env_num("OPENHL_SAFETY_MIN_FPS", 8.0);
    info!(
        "safety watchdog: exit below {floor:.0} MB free RAM ({:.1} GB total) or {COMMIT_FLOOR_MB:.0} MB of commit left{}",
        first.total_mb / 1024.0,
        if guard_fps { format!(", or below {min_fps} fps avg over {FPS_WINDOW} s once ready") } else { String::new() }
    );
    let _ = std::thread::Builder::new().name("safety-watch".into()).spawn(move || {
        let mut mem = MemGuard::default();
        let mut judge = FpsJudge::default();
        // Seconds since a pipeline compile was last in flight / finished (render-139).
        let mut compile_age = u32::MAX;
        let mut compiled = 0u64;
        let mut last = FRAMES.load(Ordering::Relaxed);
        let mut still = 0u32;
        let hard_s = stall_hard_s();
        let mut held = false;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let s = system_mem(&mut sys);
            let loading = !READY.load(Ordering::Relaxed) || LOADING.load(Ordering::Relaxed);
            let limit = if loading { MEM_STRIKES_LOADING } else { MEM_STRIKES };
            let free_line = || format!("{:.0} MB available, {} MB of commit left; floor {floor:.0} MB", s.avail_mb, s.commit_free_mb.map_or("?".to_owned(), |c| format!("{c:.0}")));
            match mem.push(s, floor, loading) {
                MemVerdict::Fine => PRESSURE.store(false, Ordering::Relaxed),
                MemVerdict::Shed(_) => {
                    PRESSURE.store(true, Ordering::Relaxed);
                    SHED.fetch_add(1, Ordering::Relaxed);
                    warn!("safety watchdog: low system memory ({}), shedding memory (1/{limit})", free_line());
                }
                MemVerdict::Low(_, n) => warn!("safety watchdog: low system memory ({}) ({n}/{limit})", free_line()),
                MemVerdict::Exit(why) => bail(4, &why, MEM_ADVICE),
            }

            let now = FRAMES.load(Ordering::Relaxed);
            let delta = now - last;
            last = now;
            {
                use bevy::render::render_resource::openhl_pipelines as p;
                let done = p::COMPILED.load(Ordering::Relaxed);
                compile_age = if done != compiled || p::IN_FLIGHT.load(Ordering::Relaxed) > 0 { 0 } else { compile_age.saturating_add(1) };
                compiled = done;
            }
            if !guard_fps || !READY.load(Ordering::Relaxed) {
                continue;
            }
            if LOADING.load(Ordering::Relaxed) {
                // Behind a curtain: start the window afresh once the view is revealed.
                judge.reset();
                still = 0;
                continue;
            }
            still = if delta == 0 { still + 1 } else { 0 };
            if still == 0 {
                if held {
                    warn!("safety watchdog: frames resumed after the held stall");
                }
                held = false;
            }
            if still >= STALL_S {
                let (progressing, evidence) = stall_progressing(compile_age);
                match stall_verdict(still, hard_s, progressing) {
                    StallVerdict::Exit => {
                        error!("safety watchdog: no frame for {still} s; {}; {evidence}", crate::transit::watchdog::where_threads());
                        bail(6, &format!("the game stopped drawing frames for {still} s"), FPS_ADVICE);
                    }
                    StallVerdict::Hold if !held => {
                        held = true;
                        warn!(
                            "safety watchdog: no frame for {still} s but the stall is progressing ({evidence}); {}; holding the exit until {hard_s} s (OPENHL_SAFETY_STALL_HARD_S)",
                            crate::transit::watchdog::where_threads()
                        );
                    }
                    _ => {}
                }
            }
            match judge.push(delta, min_fps) {
                FpsEvent::Collapse(avg) => {
                    bail(5, &format!("the frame rate collapsed to {avg:.1} fps averaged over {FPS_WINDOW} s"), FPS_ADVICE);
                }
                FpsEvent::Forgave(s) => warn!(
                    "safety watchdog: a {s} s stall ended; judged by the stall guard, not the frame-rate window (which starts afresh: exit 5 needs {FPS_WINDOW} s of sustained low fps); {}",
                    bevy::render::render_resource::openhl_pipelines::status()
                ),
                FpsEvent::None => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// render-132 TOUR: a 20 s stall that is progressing (threads moving, or the driver paging VRAM)
    /// is held to the hard cap; one that is not still exits at 20 s; the cap is never under 20 s.
    #[test]
    fn progressing_stalls_are_held_to_the_hard_cap() {
        use StallVerdict::*;
        assert_eq!(stall_verdict(19, 60, false), Keep);
        assert_eq!(stall_verdict(19, 60, true), Keep);
        // No evidence of progress: the old rule.
        assert_eq!(stall_verdict(20, 60, false), Exit);
        // Progressing: held from 20 s, exit at the cap.
        assert_eq!(stall_verdict(20, 60, true), Hold);
        assert_eq!(stall_verdict(59, 60, true), Hold);
        assert_eq!(stall_verdict(60, 60, true), Exit);
        // Progress that stops mid-hold exits at once.
        assert_eq!(stall_verdict(35, 60, false), Exit);
        // OPENHL_SAFETY_STALL_HARD_S=20 (or anything lower) = the single 20 s limit.
        assert_eq!(stall_verdict(20, 20, true), Exit);
        assert_eq!(stall_verdict(20, 5, true), Exit);
    }

    fn run(judge: &mut FpsJudge, secs: &[u64]) -> (u32, Option<f64>) {
        let (mut forgave, mut collapse) = (0, None);
        for &d in secs {
            match judge.push(d, 8.0) {
                FpsEvent::Forgave(s) => forgave += s,
                FpsEvent::Collapse(a) => {
                    collapse = Some(a);
                    break;
                }
                FpsEvent::None => {}
            }
        }
        (forgave, collapse)
    }

    /// render-138 SMOKE (RC28): ~14 fps, then a 14 s stall at broom mount, then ~14 fps again.
    /// The old window averaged under 8 fps and exited; the stall is now forgiven, nothing exits.
    #[test]
    fn one_long_stall_does_not_collapse_the_frame_rate() {
        let mut secs = vec![14; 20];
        secs.extend([0; 14]);
        secs.extend([3]); // the catch-up second
        secs.extend([14; 60]);
        assert_eq!(run(&mut FpsJudge::default(), &secs), (14, None));
        // The old rule on the same seconds: the 30 s window ending 16 s after the stall.
        let old: u64 = secs[21..51].iter().sum();
        assert!((old as f64 / 30.0) < 8.0, "{}", old as f64 / 30.0);
    }

    /// A sustained collapse after the stall still exits, once a full window of it has passed.
    #[test]
    fn sustained_low_fps_after_a_stall_still_exits() {
        let mut secs = vec![14; 10];
        secs.extend([0; 10]);
        secs.extend([5; 40]);
        assert_eq!(run(&mut FpsJudge::default(), &secs), (10, Some(5.0)));
        let mut short = vec![14; 10];
        short.extend([0; 10]);
        short.extend([5; FPS_WINDOW - 1]);
        assert_eq!(run(&mut FpsJudge::default(), &short), (10, None));
    }

    /// A game that keeps stalling exhausts the forgiveness budget and exits on the old rule;
    /// short hitches (under LONG_STALL_S) are never forgiven.
    #[test]
    fn repeated_stalls_exhaust_the_budget() {
        let secs: Vec<u64> = std::iter::repeat([0, 0, 0, 0, 5]).take(60).flatten().collect();
        let (forgave, collapse) = run(&mut FpsJudge::default(), &secs);
        assert!(forgave <= FORGIVE_MAX_S, "{forgave}");
        assert!(collapse.is_some_and(|a| a < 8.0), "{collapse:?}");
        let secs: Vec<u64> = std::iter::repeat([0, 0, 2]).take(30).flatten().collect();
        let (forgave, collapse) = run(&mut FpsJudge::default(), &secs);
        assert_eq!(forgave, 0);
        assert!(collapse.is_some());
    }

    fn sample(total_gb: f64, avail_mb: f64, commit_free_mb: Option<f64>) -> MemSample {
        MemSample { total_mb: total_gb * 1024.0, avail_mb, commit_free_mb }
    }

    /// The floor scales with the machine: 4 GB on the owner's 64 GB PC as before, 1305 MB on the
    /// 1.0.2 reporter's 15.3 GB laptop, never under 1 GB.
    #[test]
    fn memory_floor_scales_with_total_ram() {
        assert_eq!(mem_floor_for(63.7 * 1024.0), 4096.0);
        assert_eq!(mem_floor_for(128.0 * 1024.0), 4096.0);
        assert!((mem_floor_for(15.3 * 1024.0) - 1305.6).abs() < 0.1);
        assert!((mem_floor_for(31.8 * 1024.0) - 2713.6).abs() < 0.1);
        assert_eq!(mem_floor_for(7.8 * 1024.0), 1024.0);
    }

    /// 1.0.2 report: 15.3 GB laptop, available RAM 3884 -> 3575 -> 3030 MB during the load, page
    /// file 29.7 GB nearly unused. The old 4096 MB floor exited; nothing exits now.
    #[test]
    fn the_reporters_load_does_not_exit() {
        let floor = mem_floor_for(15.3 * 1024.0);
        let mut g = MemGuard::default();
        for avail in [3884.0, 3575.0, 3030.0, 3030.0, 3030.0, 3030.0] {
            assert_eq!(g.push(sample(15.3, avail, Some(30_000.0)), floor, true), MemVerdict::Fine);
            assert_eq!(g.push(sample(15.3, avail, Some(30_000.0)), floor, false), MemVerdict::Fine);
        }
        // The old rule on the same samples: three in a row under 4096 = exit.
        let mut old = MemGuard::default();
        let v: Vec<_> = [3884.0, 3575.0, 3030.0].iter().map(|a| old.push(sample(15.3, *a, None), 4096.0, false)).collect();
        assert!(matches!(v[2], MemVerdict::Exit(_)), "{v:?}");
    }

    /// A genuinely starved machine still exits: first a shed, then the exit, sooner while playing.
    #[test]
    fn a_starved_machine_sheds_then_exits() {
        let floor = mem_floor_for(15.3 * 1024.0);
        let mut g = MemGuard::default();
        assert!(matches!(g.push(sample(15.3, 700.0, Some(20_000.0)), floor, false), MemVerdict::Shed(_)));
        assert!(matches!(g.push(sample(15.3, 650.0, Some(20_000.0)), floor, false), MemVerdict::Low(_, 2)));
        assert!(matches!(g.push(sample(15.3, 600.0, Some(20_000.0)), floor, false), MemVerdict::Exit(w) if w.contains("600 MB available")));
        // While loading it takes MEM_STRIKES_LOADING seconds; a recovery resets the count.
        let mut g = MemGuard::default();
        for _ in 1..MEM_STRIKES_LOADING {
            assert!(!matches!(g.push(sample(15.3, 700.0, None), floor, true), MemVerdict::Exit(_)));
        }
        assert!(matches!(g.push(sample(15.3, 700.0, None), floor, true), MemVerdict::Exit(_)));
        let mut g = MemGuard::default();
        g.push(sample(15.3, 700.0, None), floor, false);
        g.push(sample(15.3, 700.0, None), floor, false);
        assert_eq!(g.push(sample(15.3, 3000.0, None), floor, false), MemVerdict::Fine);
        assert!(matches!(g.push(sample(15.3, 700.0, None), floor, false), MemVerdict::Shed(_)));
        // Plenty of RAM but the page file is full: commit is what fails allocations.
        let mut g = MemGuard::default();
        for _ in 0..2 {
            g.push(sample(15.3, 5000.0, Some(400.0)), floor, false);
        }
        assert!(matches!(g.push(sample(15.3, 5000.0, Some(400.0)), floor, false), MemVerdict::Exit(w) if w.contains("page file")));
        // The owner's 64 GB PC: the 4096 MB line as before.
        let floor = mem_floor_for(63.7 * 1024.0);
        let mut g = MemGuard::default();
        assert_eq!(g.push(sample(63.7, 4200.0, Some(50_000.0)), floor, false), MemVerdict::Fine);
        assert!(matches!(g.push(sample(63.7, 4000.0, Some(50_000.0)), floor, false), MemVerdict::Shed(_)));
    }

    #[test]
    fn system_memory_reads_this_machine() {
        let s = system_mem(&mut sysinfo::System::new());
        assert!(s.total_mb > 1024.0 && s.avail_mb > 0.0 && s.avail_mb <= s.total_mb, "{s:?}");
        if cfg!(windows) {
            assert!(s.commit_free_mb.is_some_and(|c| c > 0.0), "{s:?}");
        }
    }

    /// README-PLAYER.md promises "a message about free RAM": the low-memory notice says so plainly.
    #[test]
    fn memory_notice_mentions_free_ram_and_the_log() {
        let t = notice_text("your PC was nearly out of free RAM (900 MB available)", MEM_ADVICE, "C:/logs/openhl-1.log");
        assert!(t.contains("free RAM") && t.contains("Close other programs") && t.ends_with("Log: C:/logs/openhl-1.log"), "{t}");
    }
}
