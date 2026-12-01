//! Moving-portrait conversion sidecar (docs/design/polish-ledger.md "Painting video").
//!
//! HL's painting movies are Bink 2 (`Phoenix/Content/Movies/Atlas/ATL_Portrait_*.bk2`); the install
//! ships no decoder, so OpenHL ships `binkhelper`, a small Unreal-built tool that carries Bink as a
//! UE product (tools/binkhelper). This module runs it, never on the play path:
//!
//! * **When**: the first time a painting canvas exists (`VideoSurface` appears), one background
//!   thread converts every `ATL_Portrait_*` atlas (not the `_LQ` variants) that has no flipbook in
//!   the cache yet, one at a time, then ends. Atlases already converted are skipped, so later runs
//!   do nothing. Until an atlas is done its paintings show their poster stills; when it finishes
//!   the playing code is told (`VideoConvertDone`) and starts the movie.
//! * **How**: the helper is a child process at below-normal priority (no console window), driven by
//!   `hlassets::export::video::convert_with`; its output is packed (YCrCb -> BC1 KTX2 pages) on this
//!   thread, whose priority is also below normal, inside a 2-thread pool. It is killed when the
//!   client quits.
//! * **Reads / writes**: the only input is the player's own `.bk2` files, read by the helper
//!   (read-only); the only output is `<cache>/<build>/movies/Atlas/<atlas>/` (`_tmp` while working,
//!   `flipbook.json` last). Nothing is written to, or next to, the install.
//! * **Failure**: a failed atlas gets `_failed.txt` (unix time + reason) and is skipped for
//!   [`RETRY_AFTER_S`]; the helper missing (or a non-Windows OS without a built helper) just logs once
//!   and the stills stay. Nothing here ever blocks or panics the game.
//! * **Progress**: `video: converting N portrait movie(s) in the background` / per-atlas lines with
//!   the time, and `VideoConvertStatus` counters.
//!
//! Where the helper lives and how it is found: [`find_helper`]. `OPENHL_VIDEO_CONVERT=0` disables the
//! sidecar (and `OPENHL_VIDEO=0` the video altogether).

use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

use bevy::prelude::*;

/// A failed atlas is not retried for this long (a bad file would otherwise cost a helper run each launch).
const RETRY_AFTER_S: u64 = 6 * 3600;
/// HL's Bink atlas of moving portraits: tile box and frame step (docs/design/objects-format.md).
const MAX_DIM: u32 = 512;
const FRAME_STEP: u32 = 2;

/// Atlases finished since the last drain (the playing code resets its cached "no flipbook" answer).
#[derive(Resource, Default, Clone)]
pub struct VideoConvertDone(pub Arc<Mutex<Vec<String>>>);

/// Progress for the log / a future UI.
#[derive(Resource, Default, Clone)]
pub struct VideoConvertStatus {
    pub total: Arc<AtomicU32>,
    pub done: Arc<AtomicU32>,
    pub failed: Arc<AtomicU32>,
    started: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
}

pub struct VideoConvertPlugin;

impl Plugin for VideoConvertPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("OPENHL_VIDEO_CONVERT").is_ok_and(|v| v == "0") || std::env::var("OPENHL_VIDEO").is_ok_and(|v| v == "0") {
            return;
        }
        app.init_resource::<VideoConvertDone>().init_resource::<VideoConvertStatus>().add_systems(Update, (start_on_first_painting, stop_on_exit));
    }
}

fn start_on_first_painting(paintings: Query<(), Added<crate::objects::VideoSurface>>, status: Res<VideoConvertStatus>, done: Res<VideoConvertDone>) {
    if paintings.is_empty() || status.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let (status, done) = (status.clone(), done.clone());
    let spawned = std::thread::Builder::new().name("video-convert".into()).spawn(move || {
        lower_priority();
        if let Err(e) = run(&status, &done) {
            warn!("video: portrait conversion stopped: {e:#}");
        }
    });
    if let Err(e) = spawned {
        warn!("video: cannot start the conversion thread: {e}");
    }
}

fn stop_on_exit(mut exit: MessageReader<AppExit>, status: Res<VideoConvertStatus>) {
    if exit.read().next().is_some() {
        status.quit.store(true, Ordering::SeqCst);
    }
}

/// The helper: `OPENHL_BINKHELPER`, else `tools/binkhelper/` next to the executable (the release
/// layout), else `<OpenHL home>/tools/binkhelper/` (dev machines). `.exe` on Windows only.
pub fn find_helper() -> Option<PathBuf> {
    let name = if cfg!(windows) { "binkhelper.exe" } else { "binkhelper" };
    let mut cands: Vec<PathBuf> = vec![];
    if let Some(p) = std::env::var_os("OPENHL_BINKHELPER") {
        cands.push(PathBuf::from(p));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        cands.push(dir.join("tools").join("binkhelper").join(name));
    }
    if let Some(h) = shared::paths::openhl_path("tools") {
        cands.push(h.join("binkhelper").join(name));
    }
    cands.into_iter().find(|p| p.is_file())
}

fn run(status: &VideoConvertStatus, done: &VideoConvertDone) -> anyhow::Result<()> {
    let install = hlassets::locate::find_install()?;
    let cache = hlassets::locate::cache_dir(&install.build_id)?;
    let atlas_dir = install.root.join("Phoenix").join("Content").join("Movies").join("Atlas");
    let mut todo: Vec<(String, PathBuf, PathBuf)> = vec![];
    let mut names: Vec<String> = std::fs::read_dir(&atlas_dir)
        .map_err(|e| anyhow::anyhow!("{}: {e}", atlas_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("bk2")))
        .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned()))
        .filter(|n| n.starts_with("ATL_Portrait") && !n.ends_with("_LQ"))
        .collect();
    names.sort();
    for n in names {
        let out = cache.join("movies").join("Atlas").join(&n);
        if out.join("flipbook.json").is_file() {
            continue;
        }
        if recently_failed(&out) {
            continue;
        }
        todo.push((n.clone(), atlas_dir.join(format!("{n}.bk2")), out));
    }
    if todo.is_empty() {
        return Ok(());
    }
    let Some(helper) = find_helper() else {
        info!("video: {} portrait movie(s) are not converted and binkhelper was not found (tools/binkhelper next to the game, or OPENHL_BINKHELPER): paintings stay stills", todo.len());
        return Ok(());
    };
    status.total.store(todo.len() as u32, Ordering::SeqCst);
    info!("video: converting {} portrait movie(s) in the background with {} (paintings show stills until each is done)", todo.len(), helper.display());
    // Packing (BC1 encode) on two threads, never the whole machine.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).thread_name(|i| format!("video-pack-{i}")).start_handler(|_| lower_priority()).build()?;
    let cancel = || status.quit.load(Ordering::SeqCst);
    for (n, bk2, out) in todo {
        if cancel() {
            break;
        }
        let t = std::time::Instant::now();
        let r = std::fs::create_dir_all(&out).map_err(anyhow::Error::from).and_then(|()| pool.install(|| hlassets::export::video::convert_with(&helper, &bk2, &out, MAX_DIM, FRAME_STEP, false, &cancel)));
        match r {
            Ok(frames) => {
                status.done.fetch_add(1, Ordering::SeqCst);
                info!("video: {n}: {frames} frames in {:.0} s ({}/{})", t.elapsed().as_secs_f32(), status.done.load(Ordering::SeqCst), status.total.load(Ordering::SeqCst));
                let _ = std::fs::remove_file(out.join("_failed.txt"));
                if let Ok(mut d) = done.0.lock() {
                    d.push(n);
                }
            }
            Err(e) if cancel() => {
                info!("video: {n}: stopped ({e})");
                break;
            }
            Err(e) => {
                status.failed.fetch_add(1, Ordering::SeqCst);
                warn!("video: {n}: conversion failed, stills stay (retry in {} h): {e:#}", RETRY_AFTER_S / 3600);
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let _ = std::fs::write(out.join("_failed.txt"), format!("{now}\n{e:#}\n"));
            }
        }
    }
    Ok(())
}

fn recently_failed(out: &Path) -> bool {
    let Ok(s) = std::fs::read_to_string(out.join("_failed.txt")) else { return false };
    let at: u64 = s.lines().next().and_then(|l| l.trim().parse().ok()).unwrap_or(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    now.saturating_sub(at) < RETRY_AFTER_S
}

/// Below-normal priority for the calling thread (the sidecar must never compete with play).
fn lower_priority() {
    #[cfg(windows)]
    // SAFETY: SetThreadPriority on the calling thread's own pseudo-handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: nice() for the calling thread only (Linux niceness is per thread).
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise_and_failure_marker_expires() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        IntoSystem::into_system(start_on_first_painting).initialize(&mut world);
        IntoSystem::into_system(stop_on_exit).initialize(&mut world);
        let dir = std::env::temp_dir().join(format!("openhl_vc_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        std::fs::write(dir.join("_failed.txt"), format!("{now}\nx\n")).unwrap();
        assert!(recently_failed(&dir));
        std::fs::write(dir.join("_failed.txt"), format!("{}\nx\n", now - RETRY_AFTER_S - 5)).unwrap();
        assert!(!recently_failed(&dir));
        let _ = std::fs::remove_file(dir.join("_failed.txt"));
        let _ = std::fs::remove_dir(&dir);
    }
}
