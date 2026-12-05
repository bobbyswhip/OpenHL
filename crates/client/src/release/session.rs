//! How the player launcher's last sessions ended (`<home>/session.json`), so a version that keeps
//! crashing can be replaced by a newer one without anyone reinstalling it by hand.
//!
//! A session (one `openhl.exe` launcher process) writes its record when it starts, moves its
//! [`Stage`] forward (the menu is up, Play was pressed) and writes how it ended: a clean exit, a
//! launcher error, a panic, or a safety-watchdog exit with its code. A record with no end means
//! the process died: a native crash (its `reports/pending/<pid>-native.txt` marker is there) or
//! killed (power, Task Manager, the driver). The next start moves it into the history and reads
//! a [`Verdict`] from it: `launcher::update` then checks for a newer version at once, offers it
//! first on the main menu, and asks before the menu even loads when the last start died before it.
//!
//! Only the player launcher keeps a record; unattended runs (tests, bots, capture) never do.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

const FILE: &str = "session.json";
/// Past sessions kept.
const KEEP: usize = 4;

/// How far a session got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The process started; no launcher frame yet.
    #[default]
    Start,
    /// The launcher's menus ran (the world loads behind them).
    Menu,
    /// Play was pressed: loading or in game.
    Play,
}

/// How a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Clean,
    /// The launcher stopped with an error.
    Error,
    Panic,
    /// The safety watchdog closed it (exit 4: memory, 5: frame rate, 6: no frames).
    Watchdog(i32),
    /// A native crash (the crash filter's marker).
    Crash,
    /// Started and never ended: killed, or a crash that left no marker.
    Died,
}

impl End {
    pub fn bad(self) -> bool {
        self != End::Clean
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Past {
    pub stage: Stage,
    pub end: End,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub pid: u32,
    #[serde(default)]
    pub stage: Stage,
    #[serde(default)]
    pub end: Option<End>,
    /// Earlier sessions, newest first.
    #[serde(default)]
    pub past: Vec<Past>,
}

/// What the last sessions say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Sessions in a row, newest first, that ended badly.
    pub bad: usize,
    /// The last one died before its menu came up.
    pub before_menu: bool,
}

impl Verdict {
    pub fn of(past: &[Past]) -> Verdict {
        let bad = past.iter().take_while(|p| p.end.bad()).count();
        Verdict { bad, before_menu: past.first().is_some_and(|p| p.end.bad() && p.stage == Stage::Start) }
    }
}

/// The record a new session `pid` starts with, from what the last one left (`prev`).
/// `native(pid)`: that process left a native-crash marker; `running(pid)`: it is still running
/// (another OpenHL open: its session isn't over, so it isn't judged).
pub fn next(prev: Option<Record>, pid: u32, native: impl Fn(u32) -> bool, running: impl Fn(u32) -> bool) -> Record {
    let mut past = vec![];
    if let Some(p) = prev {
        past = p.past;
        let end = match p.end {
            Some(e) => Some(e),
            // (Its pid now ours: it ended long ago.)
            None if p.pid != pid && running(p.pid) => None,
            None if native(p.pid) => Some(End::Crash),
            None => Some(End::Died),
        };
        if let Some(end) = end {
            past.insert(0, Past { stage: p.stage, end });
        }
        past.truncate(KEEP);
    }
    Record { pid, stage: Stage::Start, end: None, past }
}

// ---- This process's session ---------------------------------------------------------------------

static ACTIVE: Mutex<Option<(PathBuf, Record)>> = Mutex::new(None);
static VERDICT: OnceLock<Verdict> = OnceLock::new();

fn load(path: &Path) -> Option<Record> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

fn save(path: &Path, r: &Record) {
    if let Ok(b) = serde_json::to_vec(r) {
        let _ = std::fs::write(path, b);
    }
}

/// The player launcher starts: judges the last sessions and writes this one's record.
pub fn begin(home: &Path) -> Verdict {
    let path = home.join(FILE);
    let pending = home.join("reports").join("pending");
    let rec = next(load(&path), std::process::id(), |pid| pending.join(format!("{pid}-native.txt")).is_file(), running);
    let v = Verdict::of(&rec.past);
    let _ = std::fs::create_dir_all(home);
    save(&path, &rec);
    if let Ok(mut a) = ACTIVE.lock() {
        *a = Some((path, rec));
    }
    let _ = VERDICT.set(v);
    v
}

/// What [`begin`] found (nothing when this process keeps no record).
pub fn verdict() -> Verdict {
    VERDICT.get().copied().unwrap_or_default()
}

/// The session got this far (only forward).
pub fn reached(stage: Stage) {
    update(|r| (r.end.is_none() && stage > r.stage).then(|| r.stage = stage).is_some());
}

/// The session ends (the first end counts).
pub fn end(how: End) {
    // The pipeline cache file gets what compiled since its last save (once, at most ~2 s; the
    // watchdog's exits come through here before `process::exit`), then where the compiles' time
    // went. `OPENHL_PIPELINE_SAVE_EXIT=0`: no save.
    use bevy::render::render_resource::openhl_pipelines as p;
    if p::COMPILED.load(std::sync::atomic::Ordering::Relaxed) > 0 {
        if p::save_now() != p::exit::Outcome::AlreadyRan {
            bevy::log::info!("{}", p::summary(&format!("at exit ({how:?})")));
        }
    }
    update(|r| r.end.is_none().then(|| r.end = Some(how)).is_some());
}

fn update(f: impl FnOnce(&mut Record) -> bool) {
    // A panic while the lock was held must not stop the end being written.
    let mut g = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((path, r)) = g.as_mut()
        && f(r)
    {
        save(path, r);
    }
}

/// An OpenHL process with this pid is running.
fn running(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut sys = System::new();
    let p = Pid::from_u32(pid);
    sys.refresh_processes(ProcessesToUpdate::Some(&[p]), true);
    sys.process(p).is_some_and(|p| p.name().to_string_lossy().to_lowercase().starts_with("openhl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(stage: Stage, end: End) -> Record {
        Record { pid: 7, stage, end: Some(end), past: vec![] }
    }

    fn start(prev: Option<Record>) -> Record {
        next(prev, 100, |_| false, |_| false)
    }

    #[test]
    fn a_clean_exit_is_no_verdict() {
        let r = start(Some(ended(Stage::Play, End::Clean)));
        assert_eq!(r.past, [Past { stage: Stage::Play, end: End::Clean }]);
        assert_eq!(Verdict::of(&r.past), Verdict::default());
        assert_eq!(Verdict::of(&start(None).past), Verdict::default(), "the first run");
    }

    /// Every way a session ends badly, as the next start reads it.
    #[test]
    fn each_bad_end_is_read() {
        for (prev, want) in [
            (ended(Stage::Play, End::Watchdog(4)), End::Watchdog(4)),
            (ended(Stage::Menu, End::Panic), End::Panic),
            (ended(Stage::Start, End::Error), End::Error),
            (Record { pid: 7, stage: Stage::Play, end: None, past: vec![] }, End::Died),
        ] {
            let r = start(Some(prev.clone()));
            assert_eq!(r.past[0], Past { stage: prev.stage, end: want });
            assert_eq!(Verdict::of(&r.past).bad, 1, "{want:?}");
        }
        let r = next(Some(Record { pid: 7, stage: Stage::Menu, end: None, past: vec![] }), 100, |p| p == 7, |_| false);
        assert_eq!(r.past[0].end, End::Crash, "the native crash marker names it");
    }

    /// Killed while loading, twice: two in a row; one clean start resets the count.
    #[test]
    fn bad_ends_in_a_row() {
        let died = |past| Record { pid: 7, stage: Stage::Play, end: None, past };
        let one = start(Some(died(vec![])));
        let two = start(Some(died(one.past.clone())));
        assert_eq!(Verdict::of(&two.past), Verdict { bad: 2, before_menu: false });
        let clean = start(Some(Record { end: Some(End::Clean), ..two.clone() }));
        assert_eq!(Verdict::of(&clean.past).bad, 0);
        assert_eq!(clean.past.len(), 3);
        let mut r = clean;
        for _ in 0..10 {
            r = start(Some(died(r.past)));
        }
        assert_eq!(r.past.len(), KEEP, "the history stays short");
    }

    /// A start that died before its menu: the next one asks before loading anything.
    #[test]
    fn died_before_the_menu() {
        let r = start(Some(Record { pid: 7, stage: Stage::Start, end: None, past: vec![] }));
        assert_eq!(Verdict::of(&r.past), Verdict { bad: 1, before_menu: true });
        let r = start(Some(ended(Stage::Start, End::Clean)));
        assert!(!Verdict::of(&r.past).before_menu, "a clean exit from the folder screen");
    }

    /// Another OpenHL still running: its session isn't judged (and isn't lost from the history).
    #[test]
    fn a_running_session_is_not_judged() {
        let prev = Record { pid: 7, stage: Stage::Menu, end: None, past: vec![Past { stage: Stage::Play, end: End::Clean }] };
        let r = next(Some(prev), 100, |_| false, |p| p == 7);
        assert_eq!(r.past, [Past { stage: Stage::Play, end: End::Clean }]);
        assert_eq!(Verdict::of(&r.past).bad, 0);
    }

    /// The file a session leaves, start to end, read by the next start.
    #[test]
    fn the_record_on_disk() {
        let home = std::env::temp_dir().join(format!("openhl-session-{}", std::process::id()));
        let path = home.join(FILE);
        std::fs::create_dir_all(&home).unwrap();
        let mut r = start(Some(ended(Stage::Play, End::Watchdog(4))));
        save(&path, &r);
        r.stage = Stage::Play;
        save(&path, &r);
        let after = next(load(&path), 101, |_| false, |_| false);
        assert_eq!(after.past[0], Past { stage: Stage::Play, end: End::Died });
        assert_eq!(Verdict::of(&after.past), Verdict { bad: 2, before_menu: false });
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(json.contains("\"watchdog\":4") && json.contains("\"stage\":\"play\""), "{json}");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load(&path), None, "a damaged file is a fresh start");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&home);
    }
}
