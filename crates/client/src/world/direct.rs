//! `--direct` (docs/design/runtime-assets.md): stream the world straight from the
//! player's Hogwarts Legacy install, converting on demand in-process — no
//! pre-exported cache.
//!
//! - [`enable`] (from `main`, before the app is built) opens the install's
//!   containers ([`hlassets::provider`]), loads or builds the world index from HL's
//!   streaming sets ([`hlassets::worldindex`], cached) and writes `world.json` into
//!   the runtime world dir `%LOCALAPPDATA%\OpenHL\cache\<build>\rt\world`.
//! - [`world_dir`] makes `stream::resolve_world` pick that dir.
//! - [`ensure`] is called by the tier loader's background parse: the first time a
//!   tier is requested it is materialised by [`hlassets::export::world::RtWorld`]
//!   (level.json + the meshes, materials and textures it needs), in the formats the
//!   loader already reads. Later loads find the files and cost nothing extra.
//! - The `hl://` asset source is rooted at the runtime world; the tier loader's glb /
//!   texture paths resolve through it (registered first in [`super::Roots`]). A glb
//!   that is missing (e.g. deleted from the cache) is regenerated on read.
//! - **Separate worlds** (dungeons & caves, backlog item 4, docs/design/dungeons.md):
//!   [`enter_dungeon`] builds (or reuses) one world_key's own small `RtWorld`
//!   (`<rt>/worlds/<key>`, [`hlassets::export::world::RtWorld::open_separate_world`]) and makes
//!   it the active world, so the exact same tier loader / `stream::LoadWorld` / texture pipeline
//!   that stream the Overland also stream a dungeon, no new client code. [`leave_dungeon`]
//!   switches back. [`ensure`] and mesh regeneration serve the world that holds the tier or file
//!   (`world_of`), and `hl://` is always the Overland's, so a tier of the world being released
//!   never reads the other world's pool.
//!
//! The existing pre-exported cache stays the default; `--direct` opts in.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::Result;
use bevy::asset::io::{AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, Reader, VecReader};
use bevy::prelude::*;
use bevy::tasks::futures_lite::Stream;
use hlassets::export::world::RtWorld;

static DIRECT: OnceLock<Arc<RtWorld>> = OnceLock::new();

/// Overrides [`effective`] while a separate world (a dungeon) is the one being streamed instead
/// of the Overland. `None` (the default): `ensure` / the `hl://` reader serve the Overland's
/// [`DIRECT`] world, exactly as before this existed.
static ACTIVE_OVERRIDE: Mutex<Option<Arc<RtWorld>>> = Mutex::new(None);

/// Separate worlds built so far, kept for the process (re-entering one is then instant).
static DUNGEONS: Mutex<Vec<(String, Arc<RtWorld>)>> = Mutex::new(Vec::new());

/// World keys with a [`prefetch_dungeon`] running.
static PREFETCHING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// World keys whose entry the server refused while their prefetch was running: it stops before
/// materialising the tier ([`forget_dungeon`]).
static CANCELLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The server refused entry to `world_key` (render-104 follow-up): a running prefetch skips the
/// tier materialisation, and the opened world is dropped unless it is the one being streamed
/// (its packages / index / tier caches are held for the process otherwise). Blocks while a
/// prefetch is opening that world: call off the main thread.
pub fn forget_dungeon(world_key: &str) {
    if PREFETCHING.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|k| k == world_key) {
        CANCELLED.lock().unwrap_or_else(|e| e.into_inner()).push(world_key.to_owned());
    }
    let active = ACTIVE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut dungeons = DUNGEONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = dungeons.len();
    dungeons.retain(|(k, rt)| k != world_key || active.as_ref().is_some_and(|a| Arc::ptr_eq(a, rt)));
    if dungeons.len() < before {
        info!("direct: refused entry to {world_key}; released its prefetched world");
    }
}

/// A separate world (a dungeon) is being streamed instead of the Overland.
pub fn in_separate_world() -> bool {
    ACTIVE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Whether a refusal cancelled `world_key`'s running prefetch (consumes the mark).
fn take_cancelled(world_key: &str) -> bool {
    let mut c = CANCELLED.lock().unwrap_or_else(|e| e.into_inner());
    let n = c.len();
    c.retain(|k| k != world_key);
    c.len() < n
}

/// The active direct world: the dungeon [`ACTIVE_OVERRIDE`] names, else the Overland's
/// [`DIRECT`] world. Files resolve by [`world_of`] / [`source_world`] instead.
fn effective() -> Option<Arc<RtWorld>> {
    ACTIVE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| DIRECT.get().cloned())
}

/// `OPENHL_DIRECT_FOLLOW_ACTIVE=1`: files resolve against the [`effective`] world, as rc146.
fn follow_active() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DIRECT_FOLLOW_ACTIVE").is_ok_and(|v| v == "1"))
}

/// The world a file or tier dir belongs to: the opened world whose root holds `path`. A tier
/// still loading when [`enter_dungeon`] / [`leave_dungeon`] switch worlds keeps materialising
/// from, and reading files of, its own world (rc147: an Overland proxy tier finishing during a
/// dungeon swap read `meshes/` from the dungeon's pool, 48 "Path not found" lines).
fn world_of(path: &Path) -> Option<Arc<RtWorld>> {
    if follow_active() {
        return effective();
    }
    let mut worlds: Vec<Arc<RtWorld>> = DIRECT.get().cloned().into_iter().collect();
    worlds.extend(DUNGEONS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(_, w)| w.clone()));
    let roots: Vec<&Path> = worlds.iter().map(|w| w.root.as_path()).collect();
    owner(path, &roots).map(|i| worlds[i].clone())
}

/// Index of the root that holds `path` (the deepest, should roots nest).
fn owner(path: &Path, roots: &[&Path]) -> Option<usize> {
    roots.iter().enumerate().filter(|(_, r)| path.starts_with(r)).max_by_key(|(_, r)| r.components().count()).map(|(i, _)| i)
}

/// The pool key of a mesh file stem (`<key>` or `<key>_LOD<n>`).
fn mesh_key(stem: &str) -> &str {
    match stem.rfind("_LOD") {
        Some(i) if i + 4 < stem.len() && stem[i + 4..].chars().all(|c| c.is_ascii_digit()) => &stem[..i],
        _ => stem,
    }
}

/// Builds (or reuses) `world_key`'s own runtime world and makes it [`effective`] (backlog item 4,
/// docs/design/dungeons.md): the dir to pass to `stream::LoadWorld` next. Opens packages / writes
/// `world.json` (a few ms; the detail tier's meshes/materials/textures are materialised lazily by
/// the tier loader exactly like any Overland region) — call off the main thread.
pub fn enter_dungeon(world_key: &str) -> Result<PathBuf> {
    let mut dungeons = DUNGEONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, rt)) = dungeons.iter().find(|(k, _)| k == world_key) {
        let dir = rt.root.clone();
        *ACTIVE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some(rt.clone());
        return Ok(dir);
    }
    let provider = shared_provider()?;
    let install = hlassets::locate::find_install()?;
    let cache = hlassets::locate::cache_dir(&install.build_id)?;
    let rt = Arc::new(RtWorld::open_separate_world(provider, &install.build_id, &cache, world_key)?);
    let dir = rt.root.clone();
    dungeons.push((world_key.to_owned(), rt.clone()));
    *ACTIVE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some(rt);
    Ok(dir)
}

/// Prefetch a separate world before the server's transition starts (docs/design/transitions.md,
/// "prefetch at the request"): opens (or reuses) `world_key`'s runtime world and materialises its
/// one detail tier on disk, *without* switching [`effective`] — the streamer keeps serving the
/// current world until [`enter_dungeon`] swaps. Call off the main thread. A later
/// [`enter_dungeon`] then finds the world already built and its tier already on disk.
pub fn prefetch_dungeon(world_key: &str) -> Result<()> {
    // One prefetch per world at a time: a repeated entrance request (a retried `dungeon` command,
    // a double press) would otherwise queue another task that only waits on the same tier lock,
    // tying up the async pool while a cold world materialises.
    struct InFlight(String);
    impl Drop for InFlight {
        fn drop(&mut self) {
            PREFETCHING.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
        }
    }
    {
        let mut busy = PREFETCHING.lock().unwrap_or_else(|e| e.into_inner());
        if busy.iter().any(|k| k == world_key) {
            return Ok(());
        }
        busy.push(world_key.to_owned());
    }
    let _in_flight = InFlight(world_key.to_owned());
    let rt = {
        let mut dungeons = DUNGEONS.lock().unwrap_or_else(|e| e.into_inner());
        match dungeons.iter().find(|(k, _)| k == world_key) {
            Some((_, rt)) => rt.clone(),
            None => {
                let provider = shared_provider()?;
                let install = hlassets::locate::find_install()?;
                let cache = hlassets::locate::cache_dir(&install.build_id)?;
                let rt = Arc::new(RtWorld::open_separate_world(provider, &install.build_id, &cache, world_key)?);
                dungeons.push((world_key.to_owned(), rt.clone()));
                rt
            }
        }
    };
    if take_cancelled(world_key) {
        drop(rt);
        forget_dungeon(world_key);
        info!("direct: dungeon {world_key} prefetch cancelled (entry refused)");
        return Ok(());
    }
    let t0 = Instant::now();
    rt.ensure_tier("dungeon", "detail")?;
    info!("direct: prefetched dungeon {world_key} in {:.0} ms", t0.elapsed().as_secs_f32() * 1000.0);
    Ok(())
}

/// Back to streaming the Overland (see [`enter_dungeon`]).
pub fn leave_dungeon() {
    *ACTIVE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The install's containers, opened once per process and shared: the launcher's UI theme
/// (`crate::ui_theme`) reads HL's widgets through it while [`enable`] (on the same provider)
/// is still building the world index.
static SHARED: std::sync::Mutex<Option<Arc<hlassets::provider::Provider>>> = std::sync::Mutex::new(None);

/// Name of the asset source rooted at the runtime world.
pub const SOURCE: &str = "hl";

/// The install's provider: the runtime world's when direct mode is on, else one opened on
/// first use (and kept for the process).
pub fn shared_provider() -> Result<Arc<hlassets::provider::Provider>> {
    if let Some(p) = provider() {
        return Ok(p);
    }
    let mut slot = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = slot.as_ref() {
        return Ok(p.clone());
    }
    let install = hlassets::locate::find_install()?;
    let p = Arc::new(hlassets::provider::Provider::for_install(&install)?);
    *slot = Some(p.clone());
    Ok(p)
}

/// Turns direct mode on: opens the install and the runtime world (index cached after the first launch).
pub fn enable() -> Result<()> {
    if DIRECT.get().is_some() {
        return Ok(());
    }
    let t0 = Instant::now();
    let install = hlassets::locate::find_install()?;
    let cache = hlassets::locate::cache_dir(&install.build_id)?;
    if hlassets::export::world::rt_dir(&cache).is_ok_and(|rt| !rt.join("index.json").is_file()) {
        FIRST_RUN.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let provider = shared_provider()?;
    let t1 = t0.elapsed().as_secs_f32() * 1000.0;
    let rt = RtWorld::open(provider, &install.build_id, &cache)?;
    eprintln!(
        "direct: {} ({}); containers opened in {t1:.0} ms, world index {} regions (build {:.0} ms), ready in {:.0} ms",
        rt.root.display(),
        install.build_id,
        rt.index.regions.len(),
        rt.index.build_ms,
        t0.elapsed().as_secs_f32() * 1000.0
    );
    // Phase 3: tiers materialised before native skeletal decoding hold hlconv copies in the
    // objects pool; re-export them natively (rig by rig, hlconv kept for failing rigs).
    let t2 = Instant::now();
    let (n, failures) = rt.upgrade_skeletal_pool();
    if n > 0 {
        eprintln!("direct: {n} pooled skeletal meshes / clips re-exported natively in {:.0} ms ({} failures{})", t2.elapsed().as_secs_f32() * 1000.0, failures.len(), failures.first().map(|f| format!(", first: {f}")).unwrap_or_default());
    }
    let _ = DIRECT.set(Arc::new(rt));
    Ok(())
}

/// The install's provider when direct mode is on (shared with other native consumers).
pub fn provider() -> Option<Arc<hlassets::provider::Provider>> {
    DIRECT.get().map(|w| w.provider.clone())
}

/// The runtime cache dir (`<cache>/<build>/rt_v<N>`) when direct mode is on.
pub fn rt_root() -> Option<PathBuf> {
    DIRECT.get().and_then(|w| w.root.parent().map(Path::to_path_buf))
}

/// The runtime world dir (holding world.json) when direct mode is on.
pub fn world_dir() -> Option<PathBuf> {
    DIRECT.get().map(|w| w.root.clone())
}

/// Tier materialisations running right now (each one occupies the task-pool thread it was
/// started on for its whole run; the stall watchdog reports this count, render-129).
pub static EXPORTS_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The pool tier parses run on (`world::tier`: level.json + sidecars, and on a cold cache the tier's
/// conversion from the install, [`ensure`]): its own threads, not Bevy's async compute pool, where
/// render pipelines compile (vendored `create_pipeline_task`). At 12 CPUs that pool has 3 threads; on
/// a cold driver cache two 14-44 s pipeline creates held two of them and every tier parse queued on
/// the third (a 6-core laptop's first launch sat on the loading screen ~5 min), and while a first run
/// converted tiers there the compiles waited instead. A quarter of the CPUs, 2..=6.
/// `OPENHL_TIER_POOL=0`: parses share the async compute pool again (1.0.3).
pub fn spawn_tier_task<T: Send + 'static>(task: impl std::future::Future<Output = T> + Send + 'static) -> bevy::tasks::Task<T> {
    static POOL: OnceLock<bevy::tasks::TaskPool> = OnceLock::new();
    if !tier_pool_separate() {
        return bevy::tasks::AsyncComputeTaskPool::get().spawn(task);
    }
    POOL.get_or_init(|| bevy::tasks::TaskPoolBuilder::new().num_threads(tier_pool_threads(crate::hw::threads::logical_cpus())).thread_name("tier parse".into()).build()).spawn(task)
}

/// [`tier_pool`]'s threads for `cpus` logical CPUs.
pub fn tier_pool_threads(cpus: usize) -> usize {
    (cpus / 4).clamp(2, 6)
}

/// Whether tier parses have their own pool (pipeline compiles keep the async compute pool).
pub fn tier_pool_separate() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TIER_POOL").is_ok_and(|v| v.trim() == "0"))
}

/// [`enable`] found no world index: this cache is being built for the first time.
static FIRST_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Tiers converted from the install this session (not found on disk).
static CONVERTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// This session is converting game files from the install (a first run, or an area never visited
/// before): the loading screens say so ("Preparing game files, first time only").
pub fn converting() -> bool {
    FIRST_RUN.load(std::sync::atomic::Ordering::Relaxed) || CONVERTED.load(std::sync::atomic::Ordering::Relaxed) > 0
}

/// Materialises the tier in `dir` if it belongs to the effective runtime world (no-op otherwise).
pub fn ensure(dir: &Path) -> Result<()> {
    let Some(w) = world_of(dir) else { return Ok(()) };
    let Some((region, tier)) = w.tier_of_dir(dir) else { return Ok(()) };
    // A malformed asset must never take the client down: panics become a failed tier.
    EXPORTS_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let rep = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.ensure_tier(&region, &tier)));
    EXPORTS_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    let rep = rep.map_err(|p| anyhow::anyhow!("materialising {region}/{tier} panicked: {}", p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()))??;
    if !rep.cached {
        CONVERTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        info!(
            "direct: {} materialised in {:.0} ms (gather {:.0}, meshes {:.0}, materials {:.0}): {} instances, {} meshes ({} new), {} materials ({} new), {} textures, {} bakes, {:.1} MiB written{}",
            rep.tier,
            rep.ms_total,
            rep.ms_gather,
            rep.ms_meshes,
            rep.ms_materials,
            rep.instances,
            rep.meshes,
            rep.meshes_written,
            rep.materials,
            rep.materials_written,
            rep.textures_written,
            rep.bakes_written,
            rep.bytes_written as f64 / 1048576.0,
            if rep.failures.is_empty() { String::new() } else { format!(", {} failures (first: {})", rep.failures.len(), rep.failures[0]) }
        );
    }
    Ok(())
}

/// Makes sure a mesh file of the runtime world (`meshes/<key>[_LOD<n>].glb` or its sidecar)
/// exists, regenerating it from the game (headless collision loading; no-op outside direct mode).
pub fn ensure_mesh_file(path: &Path) -> Result<()> {
    let Some(w) = world_of(path) else { return Ok(()) };
    let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { return Ok(()) };
    w.ensure_mesh(mesh_key(&stem))
}

/// Registers the `hl://` source (before `DefaultPlugins`). Returns its root (the Overland's;
/// [`enter_dungeon`] may later make the reader serve a different world's files instead).
pub fn register_source(app: &mut App) -> Option<PathBuf> {
    let root = DIRECT.get()?.root.clone();
    app.register_asset_source(SOURCE, AssetSourceBuilder::new(|| Box::new(HlReader)));
    Some(root)
}

/// Where [`enable`] will put the runtime world (the same `rt_dir` it uses), without opening
/// anything: the install lookup and a stamp check only.
pub fn predicted_root() -> Option<PathBuf> {
    if let Some(d) = world_dir() {
        return Some(d);
    }
    let install = hlassets::locate::find_install().ok()?;
    let cache = hlassets::locate::cache_dir(&install.build_id).ok()?;
    hlassets::export::world::rt_dir(&cache).ok().map(|rt| rt.join("world"))
}

/// The player launcher (docs/design/launcher.md): registers `hl://` before direct mode is on,
/// so the window can open while [`enable`] runs on a background thread. The reader resolves
/// the runtime world when a file is read (nothing is requested from `hl://` before the
/// launcher's prep finishes and it sends `LoadWorld`); until then it reads plain files under
/// the predicted root.
pub fn register_source_deferred(app: &mut App) -> Option<PathBuf> {
    if DIRECT.get().is_some() {
        return register_source(app);
    }
    let root = predicted_root()?;
    let r = root.clone();
    app.register_asset_source(SOURCE, AssetSourceBuilder::new(move || Box::new(LazyHlReader { root: r.clone() })));
    Some(root)
}

/// `hl://` before [`enable`] has finished (see [`register_source_deferred`]).
struct LazyHlReader {
    root: PathBuf,
}

impl AssetReader for LazyHlReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let full = match DIRECT.get() {
            Some(w) => {
                let full = w.root.join(path);
                if !full.is_file()
                    && path.starts_with("meshes")
                    && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb"))
                    && let Err(e) = ensure_mesh_file(&full)
                {
                    warn!("direct: regenerating {}: {e:#}", path.display());
                }
                full
            }
            None => self.root.join(path),
        };
        match std::fs::read(&full) {
            Ok(b) => Ok(VecReader::new(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AssetReaderError::NotFound(path.to_path_buf())),
            Err(e) => Err(AssetReaderError::Io(Arc::new(e))),
        }
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        Err(AssetReaderError::NotFound(path.to_path_buf()))
    }

    async fn read_directory<'a>(&'a self, _path: &'a Path) -> Result<Box<PathStream>, AssetReaderError> {
        Ok(Box::new(EmptyPathStream))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        Ok(DIRECT.get().map_or_else(|| self.root.clone(), |w| w.root.clone()).join(path).is_dir())
    }
}

struct EmptyPathStream;
impl Stream for EmptyPathStream {
    type Item = PathBuf;
    fn poll_next(self: std::pin::Pin<&mut Self>, _cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(None)
    }
}

/// The world `hl://` paths are relative to: the Overland's, the root [`register_source`] gave
/// `super::Roots` (every `hl://` prefix is cut from it; a separate world's dir, `<rt>/worlds/<key>`,
/// is not under it and loads through a plain `hlworldN://` root). Not the [`effective`] world: a
/// tier of the world being released still reads its files after [`enter_dungeon`] switches.
fn source_world() -> Option<Arc<RtWorld>> {
    if follow_active() { effective() } else { DIRECT.get().cloned() }
}

/// Files of the Overland runtime world ([`source_world`]); missing mesh glbs are regenerated from
/// the game on read.
struct HlReader;

impl AssetReader for HlReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let Some(world) = source_world() else { return Err(AssetReaderError::NotFound(path.to_path_buf())) };
        let full = world.root.join(path);
        if !full.is_file()
            && path.starts_with("meshes")
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb"))
            && let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned())
        {
            if let Err(e) = world.ensure_mesh(mesh_key(&stem)) {
                warn!("direct: regenerating {}: {e:#}", path.display());
            }
        }
        match std::fs::read(&full) {
            Ok(b) => Ok(VecReader::new(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AssetReaderError::NotFound(path.to_path_buf())),
            Err(e) => Err(AssetReaderError::Io(Arc::new(e))),
        }
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        Err(AssetReaderError::NotFound(path.to_path_buf()))
    }

    async fn read_directory<'a>(&'a self, _path: &'a Path) -> Result<Box<PathStream>, AssetReaderError> {
        Ok(Box::new(EmptyPathStream))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        Ok(source_world().is_some_and(|w| w.root.join(path).is_dir()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc147: a file or tier dir belongs to the world whose root holds it; `rt/world` and
    /// `rt/worlds/<key>` never claim each other's files (component-wise, not by string prefix).
    /// Tier parses get their own threads (a quarter of the CPUs, 2..=6) and run there.
    #[test]
    fn tier_parses_have_their_own_pool() {
        assert_eq!((tier_pool_threads(4), tier_pool_threads(12), tier_pool_threads(28), tier_pool_threads(64)), (2, 3, 6, 6));
        let t = spawn_tier_task(async { std::thread::current().name().map(str::to_owned) });
        let name = bevy::tasks::block_on(t);
        if tier_pool_separate() {
            assert!(name.is_some_and(|n| n.contains("tier parse")));
        }
    }

    #[test]
    fn files_belong_to_the_world_that_holds_them() {
        let overland = Path::new("C:/cache/26175237/rt/world");
        let cave = Path::new("C:/cache/26175237/rt/worlds/Hogsmeade_Dungeon_02");
        let tomb = Path::new("C:/cache/26175237/rt/worlds/Pensieve_Tomb_2");
        let roots = [overland, cave, tomb];
        let f = |p: &str| owner(Path::new(p), &roots);
        assert_eq!(f("C:/cache/26175237/rt/world/meshes/SM_SUB_ViaductCourtyard_EXT_LOD1_Baked_4_LOD1.glb"), Some(0));
        assert_eq!(f("C:/cache/26175237/rt/world/regions/hw_viaductcourtyard/proxy"), Some(0));
        assert_eq!(f("C:/cache/26175237/rt/worlds/Hogsmeade_Dungeon_02/regions/dungeon/detail"), Some(1));
        assert_eq!(f("C:/cache/26175237/rt/worlds/Pensieve_Tomb_2/meshes/Cube.glb"), Some(2));
        assert_eq!(f("C:/cache/26175237/rt/worlds_old/x"), None);
        assert_eq!(f("C:/elsewhere/meshes/Cube.glb"), None);
        // Nested roots: the deepest wins.
        let nested = [Path::new("C:/a"), Path::new("C:/a/b")];
        assert_eq!(owner(Path::new("C:/a/b/meshes/x.glb"), &nested), Some(1));
        assert_eq!(owner(Path::new("C:/a/meshes/x.glb"), &nested), Some(0));
    }

    /// `hl://` prefixes are cut only from the Overland root, so the `hl://` reader must resolve
    /// against the Overland world even while a dungeon is active: a separate world's tier loads
    /// through a plain root.
    #[test]
    fn hl_source_is_only_the_overland() {
        let home = PathBuf::from("C:/home");
        let rt = home.join("cache/26175237/rt");
        let roots = super::super::Roots(vec![(SOURCE.to_owned(), rt.join("world")), ("hlworld0".to_owned(), home.clone())]);
        assert_eq!(roots.prefix(&rt.join("world")).as_deref(), Some("hl://"));
        assert_eq!(roots.prefix(&rt.join("world/regions/hw_viaductcourtyard/proxy")).as_deref(), Some("hl://regions/hw_viaductcourtyard/proxy/"));
        let cave = roots.prefix(&rt.join("worlds/Hogsmeade_Dungeon_02")).unwrap();
        assert!(cave.starts_with("hlworld0://"), "{cave}");
    }

    #[test]
    fn mesh_keys_of_lod_files() {
        assert_eq!(mesh_key("SM_SUB_ViaductCourtyard_EXT_LOD1_Baked_4"), "SM_SUB_ViaductCourtyard_EXT_LOD1_Baked_4");
        assert_eq!(mesh_key("SM_SUB_ViaductCourtyard_EXT_LOD1_Baked_4_LOD3"), "SM_SUB_ViaductCourtyard_EXT_LOD1_Baked_4");
        assert_eq!(mesh_key("SM_Rock_LOD"), "SM_Rock_LOD");
        assert_eq!(mesh_key("SM_Rock_LODx"), "SM_Rock_LODx");
    }
}
