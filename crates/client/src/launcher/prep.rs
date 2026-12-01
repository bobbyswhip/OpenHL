//! Background prep, started the moment the launcher's window opens: opens the install's
//! containers (shared with the UI theme, `world::direct::shared_provider`), then builds or
//! loads the world index and warms the runtime world — the exact `world::direct::enable`
//! call `openhl play --world` makes before its window opens. `enable` is a one-shot
//! `OnceLock` and the index build (`hlassets::worldindex::load_or_build`) has its own
//! on-disk cache, so a second launch finds everything current and finishes in well under a
//! second.
//!
//! Runs on its own thread so the window keeps painting; polled from a Bevy system via
//! [`PrepJob::poll`].

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

#[derive(Clone, Debug)]
pub enum PrepEvent {
    /// A stage started: (label, fraction of prep done when it starts).
    Stage(&'static str, f32),
    /// This launch upgrades the cache from an older OpenHL format (once per upgrade): the
    /// world re-prepares from the install, so the menus say so instead of looking stuck.
    Upgrading { from: u32 },
    Done { ms: f32 },
    Failed(String),
}

/// `Receiver` is `Send` but not `Sync`; the `Mutex` is only ever locked from the app's
/// main thread (`poll`), but a Bevy `Resource` must be `Sync` regardless.
pub struct PrepJob {
    rx: Mutex<Receiver<PrepEvent>>,
}

impl PrepJob {
    /// Starts the prep on a background thread. `game_dir` is applied as `OPENHL_GAME_DIR`
    /// first, if set (a manual pick from the folder screen); auto-detected installs need nothing.
    pub fn start(game_dir: Option<std::path::PathBuf>) -> Self {
        let (tx, rx) = channel();
        std::thread::Builder::new().name("openhl-prep".into()).spawn(move || run(game_dir, &tx)).expect("spawn prep thread");
        PrepJob { rx: Mutex::new(rx) }
    }

    /// Drains whatever progress arrived since the last poll (empty most frames).
    pub fn poll(&self) -> Vec<PrepEvent> {
        self.rx.lock().map(|rx| rx.try_iter().collect()).unwrap_or_default()
    }
}

fn run(game_dir: Option<std::path::PathBuf>, tx: &Sender<PrepEvent>) {
    let t0 = Instant::now();
    // SAFETY: set before any other thread of this process reads it (the launcher sets the
    // same value on its main thread before the app is built; this only repeats it).
    // rc183-load: prep may now run while the app builds on other threads, so only when it differs.
    if let Some(dir) = &game_dir
        && std::env::var_os("OPENHL_GAME_DIR").as_deref() != Some(dir.as_os_str())
    {
        unsafe { std::env::set_var("OPENHL_GAME_DIR", dir) };
    }
    // A nearly full cache drive: say so now, not as a mysterious failure halfway through.
    if let Ok(install) = hlassets::locate::find_install()
        && let Ok(cache) = hlassets::locate::cache_dir(&install.build_id)
        && let Some(msg) = crate::release::low_disk_message(&cache)
    {
        let _ = tx.send(PrepEvent::Failed(msg));
        return;
    }
    let _ = tx.send(PrepEvent::Stage("Opening the game files", 0.0));
    if let Err(e) = crate::world::direct::shared_provider() {
        let _ = tx.send(PrepEvent::Failed(format!("{e:#}")));
        return;
    }
    // A new OpenHL cache format: say so once (the world re-prepares from the install; the old
    // cache folder is removed in the background after the new one is in use).
    let upgrade = hlassets::locate::find_install()
        .ok()
        .and_then(|i| hlassets::locate::cache_dir(&i.build_id).ok())
        .and_then(|c| hlassets::cache::pending_upgrade(&c));
    if let Some(from) = upgrade {
        eprintln!("launcher: cache format {from} -> {}: re-preparing the game files once for this OpenHL version", hlassets::cache::FORMAT_VERSION);
        let _ = tx.send(PrepEvent::Upgrading { from });
        let _ = tx.send(PrepEvent::Stage("Updating your game-file cache for this OpenHL version (one time)", 0.35));
    } else {
        let _ = tx.send(PrepEvent::Stage("Reading the world index", 0.35));
    }
    match crate::world::direct::enable() {
        Ok(()) => {
            let _ = tx.send(PrepEvent::Done { ms: t0.elapsed().as_secs_f32() * 1000.0 });
        }
        Err(e) => {
            let _ = tx.send(PrepEvent::Failed(format!("{e:#}")));
        }
    }
}
