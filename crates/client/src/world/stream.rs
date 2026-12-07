//! Streaming manager (M2.5): world.json regions â†’ tiers around a focus point.
//!
//! - [`LoadWorld`] `{ dir }` (the folder holding world.json) replaces whatever the
//!   tier loader holds and starts streaming. [`resolve_world`] finds the default
//!   export (`<cache>\world`).
//! - **Focus** ([`StreamFocus`]): until the initial set is ready, the start point
//!   (`StreamFocus::initial`, else world.json `player_start`); then the local
//!   player ([`crate::camera::LocalPlayer`]) if one exists, else the first 3D camera.
//! - **Tier choice** per region, every frame (cheap): distance from the focus to
//!   `bounds` (0 inside) â‰¤ `stream_radius_m` â†’ detail, else proxy if present,
//!   else none; `always_loaded` regions keep their tier. Hysteresis: a detail tier
//!   stays until `radius + max(10 m, 5 %)`. The region's previous tier is kept
//!   until the new one is ready (no pop to empty). Loads are served nearest first.
//! - **Colliders** only for detail tiers within [`StreamSettings::collider_radius_m`]
//!   (+ hysteresis) of the focus.
//! - **Budget**: until the initial set is ready the loader gets
//!   [`StreamSettings::initial_budget_ms`] per frame (a loading screen), then
//!   [`StreamSettings::steady_budget_ms`].
//! - [`LevelState`] mirrors the world: `Loading` until the tiers around the start
//!   point (plus colliders near it) are ready, then `Ready` with world.json's
//!   `player_start` â€” so `openhl play` / `openhl level` work unchanged.
//! - **Debug overlay** (F5): regions, wanted tier, tier phases, entity / body
//!   counts, focus, frame time, worst frames, hitch count, budget use.
//! - [`AutoPath`]: scripted camera flight for tests (timed screenshots, tier
//!   switch / spawn timing logs, frame-time summary, then exit).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, bail};
use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on},
};
use serde::Deserialize;

use super::{
    LevelPhase, LevelState, LevelStats,
    tier::{TierEvent, TierKey, TierKind, TierLook, TierOptions, TierPhase, TierSettings, TierSystems, Tiers, player_start},
};
use crate::{camera::LocalPlayer, hlmaterial};

// ---------------------------------------------------------------------------
// world.json
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug, Clone)]
pub struct WorldJson {
    #[serde(default)]
    pub format: u32,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub origin_ue_cm: Option<Vec<f32>>,
    #[serde(default)]
    pub player_start: Option<Vec<f32>>,
    pub regions: Vec<RegionJson>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct BoundsJson {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

fn default_radius() -> f32 {
    800.0
}

#[derive(Deserialize, Debug, Clone)]
pub struct RegionJson {
    pub key: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub always_loaded: bool,
    #[serde(default)]
    pub bounds: Option<BoundsJson>,
    #[serde(default = "default_radius")]
    pub stream_radius_m: f32,
    #[serde(default)]
    pub tiers: HashMap<String, Option<String>>,
    /// HL's own streaming data (M2.5-world-format.md "additive extensions").
    #[serde(default)]
    pub hl: Option<serde_json::Value>,
}

impl RegionJson {
    /// Overland tile: its World Composition grid cell (`hl.level_bounds_ue_cm`) in Bevy
    /// space. Geometry bounds can be kilometres too big (stray far actors), which would
    /// keep a tile in detail from anywhere.
    fn grid_bounds(&self, origin: [f32; 3]) -> Option<(Vec3, Vec3)> {
        let b = self.hl.as_ref()?.get("level_bounds_ue_cm")?;
        let v = |k: &str| -> Option<Vec3> {
            let a = b.get(k)?.as_array()?;
            let f = |i: usize| a.get(i).and_then(serde_json::Value::as_f64).map(|x| x as f32);
            // glTF = (ue.x, ue.z, ue.y) * 0.01, relative to the origin.
            Some(Vec3::new(f(0)? - origin[0], f(2)? - origin[2], f(1)? - origin[1]) * 0.01)
        };
        let (a, c) = (v("min")?, v("max")?);
        Some((a.min(c), a.max(c)))
    }
}

/// `arg` (a dir holding world.json, or the file) or the default export
/// `<cache>\<build>\world`; `Ok(None)` when no world.json exists there.
pub fn resolve_world(arg: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    // `--direct`: the runtime world converted on demand from the game install.
    if arg.is_none()
        && let Some(d) = super::direct::world_dir()
    {
        return Ok(Some(d));
    }
    let dir = match arg {
        Some(p) if p.is_file() => p.parent().map(PathBuf::from).unwrap_or_default(),
        Some(p) => p.to_path_buf(),
        None => {
            let install = hlassets::locate::find_install().context("finding the game install (for the cache build id)")?;
            hlassets::locate::cache_dir(&install.build_id)?.join("world")
        }
    };
    let dir = std::path::absolute(&dir)?;
    Ok(dir.join("world.json").is_file().then_some(dir))
}

// ---------------------------------------------------------------------------
// Survey: per-tier texture cost (background, once per world)
// ---------------------------------------------------------------------------

/// Texture footprint of every tier, estimated from the KTX2 files its materials
/// reference (BCn pass-through: file size â‰ˆ GPU size). Textures are shared between
/// tiers, so costs are sets of texture ids, summed as a union.
#[derive(Default)]
pub struct Survey {
    /// Per tier dir: texture ids.
    pub tiers: HashMap<PathBuf, Vec<u32>>,
    /// Bytes per texture id.
    pub sizes: Vec<u64>,
    pub ms: f32,
}

/// Bump when [`Survey`]'s on-disk form or its inputs change.
const SURVEY_CACHE_VERSION: u32 = 1;

/// Survey cache file (next to world.json) and its key: world.json's size and modification time,
/// plus how many tiers have a level.json and their total size. `--direct` materialises tiers on
/// first use (1198 of 2859 tier dirs had none yet in the tester's cache), so each newly
/// materialised tier changes the key and the next session re-surveys (in the background).
fn survey_cache(world_dir: &Path, dirs: &[PathBuf]) -> (PathBuf, String) {
    let meta = std::fs::metadata(world_dir.join("world.json")).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let (mut present, mut bytes) = (0u64, 0u64);
    for d in dirs {
        if let Ok(m) = std::fs::metadata(d.join("level.json")) {
            present += 1;
            bytes += m.len();
        }
    }
    let key = format!("v{SURVEY_CACHE_VERSION}:{}:{}:{mtime}:{present}:{bytes}", world_dir.display(), meta.map_or(0, |m| m.len()));
    (world_dir.join("texture_survey.json"), key)
}

#[derive(serde::Serialize, Deserialize)]
struct SurveyFile {
    key: String,
    tiers: Vec<(PathBuf, Vec<u32>)>,
    sizes: Vec<u64>,
}

/// One tier's textures: (materials dir, lowercase ktx2 stem, bytes).
type TierTextures = Vec<(PathBuf, String, u64)>;

/// The survey, from the cache when its key matches (`OPENHL_SURVEY_CACHE=0` always re-scans).
fn survey_world(world_dir: PathBuf, dirs: Vec<PathBuf>) -> Survey {
    let t0 = Instant::now();
    let use_cache = std::env::var("OPENHL_SURVEY_CACHE").map_or(true, |v| v != "0");
    let (cache_path, key) = survey_cache(&world_dir, &dirs);
    if use_cache
        && let Some(f) = std::fs::read(&cache_path).ok().and_then(|b| serde_json::from_slice::<SurveyFile>(&b).ok())
        && f.key == key
    {
        return Survey { tiers: f.tiers.into_iter().collect(), sizes: f.sizes, ms: t0.elapsed().as_secs_f32() * 1000.0 };
    }
    let s = scan_survey(dirs, t0);
    if use_cache {
        let file = SurveyFile { key, tiers: s.tiers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(), sizes: s.sizes.clone() };
        // Write-then-rename so a half-written cache is never read; a unique temp name per writer
        // (v29w, robustness finding: the fixed `.json.tmp` let two sessions clobber each other).
        if let Ok(bytes) = serde_json::to_vec(&file)
            && let Err(e) = hlassets::cache::write_file_atomic(&cache_path, &bytes)
        {
            warn!("world survey: caching to {} failed: {e}", cache_path.display());
        }
    }
    s
}

/// Reads every tier's level.json, sidecars and material JSONs (4 threads; each keeps its own
/// directory listings and material caches), then numbers the textures in tier order.
fn scan_survey(dirs: Vec<PathBuf>, t0: Instant) -> Survey {
    let threads = 4usize;
    let chunk = dirs.len().div_ceil(threads).max(1);
    let per_tier: Vec<(PathBuf, TierTextures)> = std::thread::scope(|scope| {
        let handles: Vec<_> = dirs.chunks(chunk).map(|c| scope.spawn(move || survey_chunk(c))).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut s = Survey::default();
    let mut tex_ids: HashMap<(PathBuf, String), u32> = HashMap::new();
    for (dir, texs) in per_tier {
        let mut ids: Vec<u32> = texs
            .into_iter()
            .map(|(mat_dir, leaf, size)| {
                let next = s.sizes.len() as u32;
                *tex_ids.entry((mat_dir, leaf)).or_insert_with(|| {
                    s.sizes.push(size);
                    next
                })
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        s.tiers.insert(dir, ids);
    }
    s.ms = t0.elapsed().as_secs_f32() * 1000.0;
    s
}

fn survey_chunk(dirs: &[PathBuf]) -> Vec<(PathBuf, TierTextures)> {
    // Per materials dir: lowercase ktx2 stem -> size.
    let mut ktx_dirs: HashMap<PathBuf, HashMap<String, u64>> = HashMap::new();
    // (materials dir, lowercase material name) -> (stem, size) of its textures.
    let mut mats: HashMap<(PathBuf, String), Vec<(String, u64)>> = HashMap::new();
    let mut out = vec![];
    for dir in dirs {
        let Ok(text) = std::fs::read_to_string(dir.join("level.json")) else { continue };
        let Ok(json) = serde_json::from_str::<super::tier::LevelJson>(&text) else { continue };
        let asset_dir = super::tier::normalize(&json.asset_root.as_ref().map_or(dir.clone(), |r| dir.join(r)));
        let mat_dir = asset_dir.join("materials");
        let ktx = ktx_dirs.entry(mat_dir.clone()).or_insert_with(|| {
            std::fs::read_dir(&mat_dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let is_ktx = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ktx2"));
                    let stem = p.file_stem()?.to_string_lossy().to_lowercase();
                    is_ktx.then(|| (stem, e.metadata().map(|m| m.len()).unwrap_or(0)))
                })
                .collect()
        });
        // Material names: sidecar slots + instance overrides.
        let mut names: std::collections::HashSet<String> = std::collections::HashSet::new();
        for m in json.meshes.values() {
            let Some(sc) = &m.sidecar else { continue };
            let Ok(v) = std::fs::read_to_string(asset_dir.join(sc)).map(|t| serde_json::from_str::<serde_json::Value>(&t)) else { continue };
            for n in v.ok().as_ref().and_then(|v| v.get("material_slots")).and_then(|a| a.as_array()).into_iter().flatten() {
                if let Some(n) = n.as_str() {
                    names.insert(n.to_lowercase());
                }
            }
        }
        for i in &json.instances {
            names.extend(i.materials.iter().flatten().map(|n| n.to_lowercase()));
        }
        let mut texs: TierTextures = vec![];
        for n in names {
            let list = mats.entry((mat_dir.clone(), n.clone())).or_insert_with(|| {
                let v: Option<serde_json::Value> = std::fs::read_to_string(mat_dir.join(format!("{n}.json"))).ok().and_then(|t| serde_json::from_str(&t).ok());
                v.as_ref()
                    .and_then(|v| v.get("textures"))
                    .and_then(|t| t.as_object())
                    .into_iter()
                    .flat_map(|o| o.values())
                    .filter_map(|t| {
                        let path = t.get("texture").and_then(|x| x.as_str()).or_else(|| t.as_str())?;
                        let leaf = path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or("").to_lowercase();
                        ktx.get(&leaf).map(|size| (leaf, *size))
                    })
                    .collect()
            });
            texs.extend(list.iter().map(|(leaf, size)| (mat_dir.clone(), leaf.clone(), *size)));
        }
        out.push((dir.clone(), texs));
    }
    out
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Start streaming the world in `dir` (folder holding world.json).
#[derive(Message, Clone, Debug)]
pub struct LoadWorld {
    pub dir: PathBuf,
}

#[derive(Resource, Clone, Debug)]
pub struct StreamSettings {
    /// Multiplies every region's `stream_radius_m`.
    pub radius_scale: f32,
    /// Replaces every region's `stream_radius_m` (tests).
    pub radius_override: Option<f32>,
    /// Detail tiers stay until `radius + max(hysteresis_min_m, hysteresis_frac Â· radius)`.
    pub hysteresis_frac: f32,
    pub hysteresis_min_m: f32,
    pub collider_radius_m: f32,
    pub collider_hysteresis_m: f32,
    pub steady_budget_ms: f32,
    /// Added to the steady budget while a door holds the player on its room (HL's
    /// `s.PriorityLevelStreamingActorsUpdateExtraTime`, 5 ms).
    pub priority_extra_ms: f32,
    pub initial_budget_ms: f32,
    pub steady_max_entities: usize,
    pub initial_max_entities: usize,
    /// Concurrent tier loads (parse + glb loads + prepare) until the initial set is in; then the
    /// steady [`TierSettings::max_loading`] (3) returns. Behind the loading screen the slots, not
    /// the IO or the CPU, were the limit: 692 tiers took 56 s at ~12 a second with 3 slots
    /// (render-4). Set from the tier's `hw::TierKnobs::load_max_loading`, backed off by memory
    /// stage ([`load_slots`]); `OPENHL_INITIAL_MAX_LOADING` overrides the knob.
    pub initial_max_loading: usize,
    /// Tier time / entities per frame while a transition covers the screen ([`StreamOverride`]).
    pub covered_budget_ms: f32,
    pub covered_max_entities: usize,
    /// The same while the world camera is also off ([`StreamOverride::dark`]); 0 = use the covered
    /// ones. `OPENHL_TRANSIT_DARK_BUDGET_MS` / `OPENHL_TRANSIT_DARK_SPAWN_PER_FRAME`.
    pub dark_budget_ms: f32,
    pub dark_max_entities: usize,
    /// Give up waiting for the initial set after this long (then Ready anyway).
    pub initial_timeout_s: f32,
    pub overlay: bool,
    /// CPUâ†’GPU upload cap per frame in world mode (Bevy `RenderAssetBytesPerFrame`,
    /// soft: whole assets), so texture/mesh streaming doesn't stall frames.
    pub upload_mib_per_frame: Option<f32>,
    /// Safety valve only: estimated *full-resolution* texture MiB the detail tiers
    /// may reference together (union of their textures, from the [`Survey`]);
    /// regions inside their stream radius get detail nearest first while it fits,
    /// the rest keep their proxy. VRAM itself is bounded by texture streaming
    /// ([`crate::texstream`]: resident mips by on-screen need, inside a fixed pool),
    /// so the default (40 GiB) never binds for the castle (~15 GB referenced) and only
    /// guards against a pathological detail set. `None` = unlimited.
    pub texture_budget_mib: Option<f32>,
    /// Overland tiles: detail within this distance of their grid cell. None (default) = HL's
    /// World Composition layer distance from world.json (`hl.wc_distance_m`, BaseTiles 290 m),
    /// else 500 m. `OPENHL_TILE_RADIUS_M` overrides.
    pub tile_radius_m: Option<f32>,
    /// Measure tiles against their HL grid cell (`OPENHL_TILE_GRID=0`: geometry bounds).
    pub tile_grid_bounds: bool,
    /// Frame times (ms) the initial load's pacing (`pace_initial`, and the launcher's loading
    /// screen) aims between: the spawn budgets grow while frames stay under `pace_ok_ms` and back
    /// off above `pace_slow_ms`. Set per quality tier by `crate::hw` (hardware-scaling.md §1);
    /// `OPENHL_LOAD_PACE_MS=<ok>,<slow>` overrides.
    pub pace_ok_ms: f32,
    pub pace_slow_ms: f32,
    /// The share of the big budgets the pacing starts at (shipped 0.25; the hardware-scaling knobs
    /// set 0.05: hardware-scaling.md §5.3 — the first frames' spawn burst was the 2 s stall).
    pub pace_start: f32,
}

/// `OPENHL_LOAD_PACE_MS=<ok>,<slow>`.
fn load_pace_env() -> Option<(f32, f32)> {
    let v = std::env::var("OPENHL_LOAD_PACE_MS").ok()?;
    let (a, b) = v.split_once(',')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

impl Default for StreamSettings {
    fn default() -> Self {
        StreamSettings {
            radius_scale: 1.0,
            radius_override: None,
            hysteresis_frac: 0.05,
            hysteresis_min_m: 10.0,
            collider_radius_m: 150.0,
            collider_hysteresis_m: 50.0,
            steady_budget_ms: 2.0,
            priority_extra_ms: 5.0,
            initial_budget_ms: 25.0,
            initial_max_loading: std::env::var("OPENHL_INITIAL_MAX_LOADING").ok().and_then(|v| v.parse().ok()).filter(|v| *v > 0).unwrap_or(12),
            // Each new entity costs the render world extraction + specialization in every view
            // (~+13 ms a frame at 500, release), but an A/B at 300 was worse overall: slower
            // loads smear the cost over more frames (OPENHL_SPAWN_PER_FRAME for A/B).
            steady_max_entities: std::env::var("OPENHL_SPAWN_PER_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(500),
            initial_max_entities: 20000,
            // HL's `s.PriorityAsyncLoadingExtraTime` (15 ms) behind its curtain; frames stay
            // ~25-35 ms so the loading screen still animates and the net link keeps ticking.
            covered_budget_ms: std::env::var("OPENHL_TRANSIT_BUDGET_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(14.0),
            // 2500: frames behind the curtain stay ~50-80 ms (each new entity costs the render world
            // ~25 us; 4000 made 0.2-1.4 s frames and a 5 fps spinner in a tester run).
            covered_max_entities: std::env::var("OPENHL_TRANSIT_SPAWN_PER_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(2500),
            // Dark (world camera off, the curtain the only thing drawn): a spawned entity costs the
            // main thread only (~40 us; no view extracts it), so the budget can be the loading
            // screen's ~10 fps. render-81/84 T: with 14 ms / 2500 the post-glb spawn phase of a
            // 200k-entity destination took ~10 s at 50-90 ms frames.
            dark_budget_ms: std::env::var("OPENHL_TRANSIT_DARK_BUDGET_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(35.0),
            dark_max_entities: std::env::var("OPENHL_TRANSIT_DARK_SPAWN_PER_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(6000),
            initial_timeout_s: 180.0,
            overlay: true,
            // `OPENHL_UPLOAD_MIB` overrides (a stress knob: a tiny cap defers whole-asset uploads, v25).
            upload_mib_per_frame: Some(std::env::var("OPENHL_UPLOAD_MIB").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| *v > 0.0).unwrap_or(32.0)),
            // OPENHL_TEXTURE_BUDGET_MIB overrides (0 = unlimited).
            texture_budget_mib: match std::env::var("OPENHL_TEXTURE_BUDGET_MIB").ok().and_then(|v| v.parse::<f32>().ok()) {
                Some(v) if v <= 0.0 => None,
                Some(v) => Some(v),
                None => Some(40960.0),
            },
            tile_radius_m: std::env::var("OPENHL_TILE_RADIUS_M").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| *v > 0.0),
            tile_grid_bounds: std::env::var("OPENHL_TILE_GRID").map_or(true, |v| v != "0"),
            // The shipped pacing (back off past 70 ms frames, grow under 45); the hardware-scaling
            // knobs (`OPENHL_HW_KNOBS=1`) set the tier's 60 fps targets (hardware-scaling.md §1).
            pace_ok_ms: load_pace_env().map_or(45.0, |p| p.0),
            pace_slow_ms: load_pace_env().map_or(70.0, |p| p.1),
            pace_start: std::env::var("OPENHL_LOAD_PACE_START").ok().and_then(|v| v.parse().ok()).filter(|v: &f32| *v > 0.0 && *v <= 1.0).unwrap_or(0.25),
        }
    }
}

/// Tier budgets (ms, entities per frame) at full pace behind a transition's curtain: the dark ones
/// while the world camera is off too (unless set to 0).
fn covered_budgets(settings: &StreamSettings, dark: bool) -> (f32, usize) {
    if dark && settings.dark_budget_ms > 0.0 && settings.dark_max_entities > 0 {
        (settings.dark_budget_ms.max(settings.covered_budget_ms), settings.dark_max_entities.max(settings.covered_max_entities))
    } else {
        (settings.covered_budget_ms, settings.covered_max_entities)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FocusSource {
    #[default]
    Start,
    Player,
    Camera,
}

#[derive(Resource, Default, Debug)]
pub struct StreamFocus {
    /// Focus until the initial set is ready (default: world.json player_start).
    pub initial: Option<Vec3>,
    pub pos: Vec3,
    pub source: FocusSource,
}

/// Set by a long jump (`crate::transit`, docs/design/transitions.md): the destination becomes
/// the streaming focus (and the areas' player point) from the moment the screen is covered, and
/// while `covered` the loader gets HL's "Loading" behaviour (bigger budgets: there is no gameplay
/// on screen to protect).
#[derive(Resource, Default, Debug, Clone, Copy)]
pub struct StreamOverride {
    pub focus: Option<Vec3>,
    pub covered: bool,
    /// A travel request's destination, before the jump starts (`crate::transit` prefetch).
    pub prefetch: Option<Vec3>,
    /// 0..1: share of the covered budgets in use (`crate::transit` lowers it whenever a frame
    /// behind the curtain runs long, so no frame there goes far past ~100 ms).
    pub pace: f32,
    /// The world camera is off behind the curtain (`crate::transit`): new entities cost the render
    /// world nothing until it comes back on, so the dark budgets apply ([`StreamSettings::dark_budget_ms`]).
    pub dark: bool,
}

/// While `true` the streamer requests no tiers at all: a world swap is releasing its source world
/// before the destination's `LoadWorld` (`crate::dungeons::travel::run_swap`), and the old world's
/// regions must not be re-requested around the (destination) focus meanwhile.
#[derive(Resource, Default, Debug, Clone, Copy)]
pub struct StreamHold(pub bool);

/// Runtime state of one region.
#[derive(Debug)]
pub struct RegionState {
    pub key: String,
    pub kind: String,
    pub always: bool,
    pub bounds: Option<(Vec3, Vec3)>,
    /// What the tier choice measures the focus against (tiles: their HL grid cell).
    pub stream_bounds: Option<(Vec3, Vec3)>,
    pub radius: f32,
    pub detail: Option<PathBuf>,
    pub proxy: Option<PathBuf>,
    pub want: Option<TierKind>,
    pub dist: f32,
    pub collide: bool,
    pub switches: u32,
    /// When `want` last changed (transition timing) â€” cleared once the transition completed.
    pub want_since: Option<Instant>,
    pub from: Option<TierKind>,
    /// Detail allowed by the texture budget.
    pub budget_ok: bool,
    /// Estimated texture MiB its detail tier adds on top of nearer regions (overlay).
    pub budget_mib: f32,
    /// Overland tile LOD2 tier (world.json `tiers.lod2`; far-field, docs/research/far-field-rendering.md).
    pub lod2: Option<PathBuf>,
    /// HL's World Composition LOD reach (m): `[layer + LODList[0], layer + LODList[1]]`.
    pub wc_lod_m: Vec<f32>,
    /// The proxy currently chosen is LOD2 (5 % band each way).
    pub use_lod2: bool,
    /// rc175-lod: since when (s, real time) a downgrade has been wanted without a break ([`hold_downgrade`]).
    pub down_since: Option<f32>,
    /// rc175-lod: (time, want before) of the last switch, for the churn line (a flap = back within 10 s).
    pub last_switch: Option<(f32, Option<TierKind>)>,
}

impl RegionState {
    fn dir(&self, k: TierKind) -> Option<&PathBuf> {
        match k {
            TierKind::Detail => self.detail.as_ref(),
            TierKind::Proxy => self.proxy.as_ref(),
        }
    }
}

#[derive(Resource)]
#[allow(dead_code)] // `dir` / `world` are for consumers (e.g. layer plugins reading world-level data)
pub struct WorldStream {
    pub dir: PathBuf,
    pub world: WorldJson,
    pub regions: Vec<RegionState>,
    pub look_owner: Option<usize>,
    pub started: Instant,
    pub initial_ready: bool,
    pub initial_ready_s: Option<f32>,
    /// Completed transitions: (region, from, to, ms).
    pub transitions: Vec<(String, Option<TierKind>, Option<TierKind>, f32)>,
    survey_task: Option<Task<Survey>>,
    pub survey: Option<Survey>,
    /// Estimated texture MiB of the detail set chosen last (always-loaded tiers included).
    pub budget_used_mib: f32,
    budget_at: Option<(Instant, Vec3)>,
    /// `TierSettings::max_loading` to restore when the initial set is in (and the menus gone).
    steady_max_loading: usize,
    /// The load's slots ([`StreamSettings::initial_max_loading`]) are still in `TierSettings`.
    load_boost: bool,
    /// What [`hold_load_slots`] last wrote into `TierSettings::max_loading` (another value there
    /// means the knobs or a memory stage wrote theirs).
    boost_slots: usize,
    /// Until the initial set is in: the most tiers loading at once and the fewest slots in force
    /// (the summary line: whether the load ran at its slots).
    peak_loading: usize,
    min_slots: usize,
    /// Frames until the initial set was in (its summary line).
    load_frames: u32,
    /// Eased mount distance scale (1 on foot, [`mount_dist_scale`] flying).
    mount_scale: f32,
    scale_at: Option<Instant>,
    /// Flight spawn cap (entities a frame) under [`flight_pace`]; 0 = not flying.
    flight_cap: f32,
    /// Far proxies whose tier was not converted yet when the initial set first asked (by region key;
    /// see [`WorldStream::initial_wait`]).
    cold_far: std::sync::Mutex<std::collections::HashMap<String, bool>>,
}

/// Frame-time history (real time), for the overlay and test summaries.
#[derive(Resource, Default)]
pub struct FrameStats {
    /// (real time s, frame ms), last ~10 s.
    pub recent: VecDeque<(f32, f32)>,
    /// Every frame since the last [`FrameStats::reset`].
    pub all: Vec<f32>,
    pub hitches_50: u32,
    pub worst: f32,
}

impl FrameStats {
    pub fn reset(&mut self) {
        self.all.clear();
        self.hitches_50 = 0;
        self.worst = 0.0;
    }

    pub fn worst_since(&self, now: f32, secs: f32) -> f32 {
        self.recent.iter().filter(|(t, _)| now - t <= secs).map(|x| x.1).fold(0.0, f32::max)
    }

    pub fn summary(&self) -> String {
        let mut s = self.all.clone();
        s.sort_by(f32::total_cmp);
        let n = s.len().max(1);
        let pct = |p: f32| s.get(((s.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0);
        let mean = s.iter().sum::<f32>() / n as f32;
        format!(
            "frames {} | mean {:.2} ms ({:.0} fps), p50 {:.2}, p95 {:.2}, p99 {:.2}, max {:.2} ms | >33 ms: {}, >50 ms: {}",
            s.len(),
            mean,
            1000.0 / mean.max(1e-3),
            pct(0.5),
            pct(0.95),
            pct(0.99),
            s.last().copied().unwrap_or(0.0),
            s.iter().filter(|x| **x > 33.4).count(),
            self.hitches_50
        )
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub(crate) fn build(app: &mut App) {
    app.add_message::<LoadWorld>()
        .init_resource::<StreamSettings>()
        .init_resource::<StreamFocus>()
        .init_resource::<StreamOverride>()
        .init_resource::<FrameStats>()
        .init_resource::<FixedLoopTime>()
        .add_systems(RunFixedMainLoop, fixed_loop_begin.in_set(bevy::app::RunFixedMainLoopSystems::BeforeFixedMainLoop))
        .add_systems(RunFixedMainLoop, fixed_loop_end.in_set(bevy::app::RunFixedMainLoopSystems::AfterFixedMainLoop))
        .add_systems(FixedFirst, |mut t: ResMut<FixedLoopTime>| t.ticks += 1)
        .add_systems(Update, (start_world, update_focus, super::areas::update, choose_tiers, pace_initial).chain().before(TierSystems))
        .add_systems(Update, (track_transitions, update_level_state, frame_stats, overlay).chain().after(TierSystems))
        .add_systems(Last, steady_upload_cap);
}

/// rc90 perf: `OPENHL_STEADY_UPLOAD_MIB=<MiB>` (default `0` = off, opt-in): in steady play (no
/// loading screen, no transit curtain) every frame uploads at most this many MiB: Bevy's
/// `RenderAssetBytesPerFrame` and texture streaming are capped to it (the hardware tier's budgets
/// stay for loading screens and curtains). Off by default: at 8 MiB (rc90 a3) arrivals queued up
/// (75-107 images, 300+ meshes waiting) and waiting assets cost more than they save (entities whose
/// mesh / material is not prepared are retried every frame: batching and encode rose, p50 22 -> 28 ms).
pub fn steady_upload_mib() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STEADY_UPLOAD_MIB").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(0.0, |v| v.max(0.0)))
}

/// rc90: whether the world is in steady play: past the loading screen and not behind a transit curtain.
pub fn steady_play(ready: Option<&crate::loadscreen::Readiness>, transit: Option<&crate::transit::TransitView>) -> bool {
    ready.is_some_and(|r| r.playable()) && !transit.is_some_and(|t| matches!(t.phase, crate::transit::Phase::Covering | crate::transit::Phase::Held))
}

/// rc90: the byte budget for a frame: `orig` (what others set) capped to `cap` in steady play.
fn steady_target(orig: Option<usize>, cap: usize, steady: bool) -> Option<usize> {
    match orig {
        Some(o) if steady && cap > 0 => Some(o.min(cap)),
        o => o,
    }
}

/// rc90: applies [`steady_upload_mib`]. Whatever others last set (world start, the hardware tier,
/// a transit) is kept as the value to go back to, so leaving steady play restores it.
fn steady_upload_cap(
    bpf: Option<ResMut<bevy::render::render_asset::RenderAssetBytesPerFrame>>,
    ready: Option<Res<crate::loadscreen::Readiness>>,
    transit: Option<Res<crate::transit::TransitView>>,
    mut state: Local<(Option<usize>, Option<usize>)>,
) {
    let cap = (steady_upload_mib() as f64 * 1048576.0) as usize;
    let steady = cap > 0 && steady_play(ready.as_deref(), transit.as_deref());
    crate::texstream::STEADY_UPLOAD_CAP.store(if steady { cap as u64 } else { 0 }, std::sync::atomic::Ordering::Relaxed);
    let Some(mut bpf) = bpf else { return };
    let (orig, applied) = &mut *state;
    // Someone else wrote it since (or first run): that is the value to restore.
    if bpf.max_bytes != *applied {
        *orig = bpf.max_bytes;
    }
    let target = steady_target(*orig, cap, steady);
    if bpf.max_bytes != target {
        bpf.max_bytes = target;
    }
    *applied = target;
}

fn start_world(
    mut msgs: MessageReader<LoadWorld>,
    mut commands: Commands,
    mut tiers: ResMut<Tiers>,
    mut state: ResMut<LevelState>,
    mut tier_settings: ResMut<TierSettings>,
    settings: Res<StreamSettings>,
    adapter: Option<Res<crate::render::adapter::AdapterCheck>>,
    prev: Option<Res<WorldStream>>,
) {
    // Wait for the GPU adapter check; refuse to load the world on an integrated/CPU adapter
    // when the discrete GPU is missing (render/adapter.rs).
    if adapter.as_ref().is_some_and(|a| !a.checked) {
        return;
    }
    let Some(msg) = msgs.read().last().cloned() else { return };
    if let Some(m) = adapter.as_ref().and_then(|a| a.blocked.clone()) {
        error!("world: not loading — {m}");
        *state = LevelState { phase: LevelPhase::Failed, error: Some(m), ..default() };
        return;
    }
    tiers.unload_all();
    let file = msg.dir.join("world.json");
    let world: WorldJson = match std::fs::read_to_string(&file)
        .with_context(|| format!("reading {}", file.display()))
        .and_then(|s| serde_json::from_str(&s).with_context(|| format!("parsing {}", file.display())))
    {
        Ok(w) => w,
        Err(e) => {
            error!("world: {e:#}");
            *state = LevelState { phase: LevelPhase::Failed, error: Some(format!("{e:#}")), ..default() };
            return;
        }
    };
    if world.format != 1 {
        warn!("world.json format {} (streamer expects 1)", world.format);
    }
    let mut regions = vec![];
    let origin: [f32; 3] = world.origin_ue_cm.as_deref().and_then(|o| o.try_into().ok()).unwrap_or([354430.0, -443246.0, -83000.0]);
    crate::hlmaterial::layers::set_world_origin(origin);
    // Collision dungeon-1: hallways whose vault room this world builds are never sealed (as the
    // server's `shared::worldcol::WorldIndex::load` records them).
    crate::world::colliders::register_vault_hosts(crate::world::colliders::vault_hosts(world.regions.iter().map(|r| r.hl.as_ref())));
    for r in &world.regions {
        let tier = |k: &str| r.tiers.get(k).cloned().flatten().map(|rel| msg.dir.join(rel));
        let bounds = r.bounds.as_ref().map(|b| (Vec3::from(b.min), Vec3::from(b.max)));
        let tile = r.kind == "overland_tile";
        let grid = if tile && settings.tile_grid_bounds { r.grid_bounds(origin) } else { None };
        regions.push(RegionState {
            key: r.key.clone(),
            kind: r.kind.clone(),
            always: r.always_loaded,
            bounds,
            // Grid cell in x/z; the geometry's height range in y.
            stream_bounds: match (grid, bounds) {
                (Some(g), Some(b)) => Some((Vec3::new(g.0.x, b.0.y, g.0.z), Vec3::new(g.1.x, b.1.y, g.1.z))),
                (Some(g), None) => Some(g),
                (None, b) => b,
            },
            // Tiles: `OPENHL_TILE_RADIUS_M`, else HL's World Composition layer distance
            // (`hl.wc_distance_m`: BaseTiles 290 m, from the staged tile infos), else 500 m.
            radius: if tile {
                settings.tile_radius_m.or_else(|| r.hl.as_ref().and_then(|h| h.get("wc_distance_m")).and_then(serde_json::Value::as_f64).map(|d| d as f32)).unwrap_or(500.0)
            } else {
                r.stream_radius_m
            },
            detail: tier("detail"),
            proxy: tier("proxy"),
            want: None,
            dist: f32::INFINITY,
            collide: false,
            switches: 0,
            want_since: None,
            from: None,
            budget_ok: false,
            budget_mib: 0.0,
            lod2: if tile { tier("lod2") } else { None },
            wc_lod_m: r.hl.as_ref().and_then(|h| h.get("wc_lod_m")).and_then(serde_json::Value::as_array).map(|a| a.iter().filter_map(serde_json::Value::as_f64).map(|v| v as f32).collect()).unwrap_or_default(),
            use_lod2: false,
            down_since: None,
            last_switch: None,
        });
    }
    let survey_task = settings.texture_budget_mib.map(|_| {
        let dirs: Vec<PathBuf> = regions.iter().flat_map(|r| [r.detail.clone(), r.proxy.clone()]).flatten().collect();
        let world_dir = msg.dir.clone();
        AsyncComputeTaskPool::get().spawn(async move { survey_world(world_dir, dirs) })
    });
    // The look owner: the global region (sky, sun, fog), else the first always-loaded one.
    let look_owner = regions
        .iter()
        .position(|r| r.always && r.kind == "global")
        .or_else(|| regions.iter().position(|r| r.always))
        .or((!regions.is_empty()).then_some(0));
    let bounds = regions.iter().filter(|r| !r.always).filter_map(|r| r.bounds).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));
    info!(
        "world {} (build {}, origin {:?}): {} regions ({} always loaded), look owner {:?}",
        msg.dir.display(),
        world.build,
        world.origin_ue_cm,
        regions.len(),
        regions.iter().filter(|r| r.always).count(),
        look_owner.map(|i| &regions[i].key)
    );
    *state = LevelState {
        phase: LevelPhase::Loading,
        dir: Some(msg.dir.clone()),
        name: format!("world ({} regions)", regions.len()),
        player_start: world.player_start.as_deref().and_then(player_start),
        bounds,
        ..default()
    };
    tier_settings.frame_budget_ms = settings.initial_budget_ms;
    // (A world replaced before its own reveal still holds the load's slots: its steady count stands.)
    let steady_max_loading = prev.filter(|p| p.load_boost).map_or(tier_settings.max_loading, |p| p.steady_max_loading);
    let boost_slots = load_slots(steady_max_loading, settings.initial_max_loading, crate::hw::memory::stage());
    tier_settings.max_loading = boost_slots;
    tier_settings.max_entities_per_frame = settings.initial_max_entities;
    if let Some(mib) = settings.upload_mib_per_frame {
        commands.insert_resource(bevy::render::render_asset::RenderAssetBytesPerFrame::new((mib * 1024.0 * 1024.0) as usize));
    }
    commands.insert_resource(WorldStream {
        dir: msg.dir.clone(),
        world,
        regions,
        look_owner,
        started: Instant::now(),
        initial_ready: false,
        initial_ready_s: None,
        transitions: vec![],
        survey_task,
        survey: None,
        budget_used_mib: 0.0,
        budget_at: None,
        steady_max_loading,
        load_boost: true,
        boost_slots,
        peak_loading: 0,
        min_slots: boost_slots,
        load_frames: 0,
        mount_scale: 1.0,
        flight_cap: 0.0,
        scale_at: None,
        cold_far: Default::default(),
    });
}

impl WorldStream {
    /// The texture survey (which decides the detail set's budget) is still running: until it
    /// finishes, only always-loaded and area-driven regions are wanted.
    pub fn survey_pending(&self) -> bool {
        self.survey_task.is_some() && survey_gates()
    }

    /// Whether `r` holds the initial set (`None`: it streams in after it) and, if so, whether its
    /// wanted tier is in. HL lifts the curtain when the near set is in (`IsStreamingCompleteAtLocation`,
    /// high-priority levels); the rest streams in behind it. Detail tiers beyond [`initial_near_m`] with
    /// a proxy don't hold it; proxies, shells and always-loaded levels do, so there is never a hole —
    /// except a far proxy not converted from the install yet (a first run: see [`cold_far_waits`]),
    /// and what stands past the horizon distance ([`beyond_horizon`]: it loads right behind the set).
    pub fn initial_wait(&self, r: &RegionState, tiers: &Tiers) -> Option<bool> {
        let near_m = initial_near_m();
        let w = r.want?;
        let key = TierKey { region: r.key.clone(), tier: w };
        let tier = tiers.get(&key);
        let far = near_m > 0.0 && !r.always && r.dist > near_m;
        // Decided once per region (one file check), so the set the bar counts stays the same.
        let cold = || {
            let dir = tier.map(|t| t.dir.clone()).or_else(|| r.proxy.clone());
            let mut memo = self.cold_far.lock().unwrap_or_else(|e| e.into_inner());
            *memo.entry(r.key.clone()).or_insert_with(|| dir.is_some_and(|d| !d.join("tier_report.json").is_file()))
        };
        if !holds_initial(far, w, r.proxy.is_some(), cold_far_waits(), cold) || beyond_horizon(r.dist, r.always, initial_horizon_m()) {
            return None;
        }
        Some(tier.is_some_and(|t| t.phase == TierPhase::Failed || (t.is_ready() && (!r.collide || t.is_settled()))))
    }

    /// The tiers that held the initial set, for its summary line.
    fn initial_tiers<'a>(&'a self, tiers: &'a Tiers) -> impl Iterator<Item = &'a super::tier::Tier> + 'a {
        self.regions.iter().filter(|r| self.initial_wait(r, tiers).is_some()).filter_map(|r| tiers.get(&TierKey { region: r.key.clone(), tier: r.want? }))
    }

    /// The initial set's tiers: (in, waited on) — the loading screens' bar while the world loads.
    pub fn initial_progress(&self, tiers: &Tiers) -> (usize, usize) {
        self.regions.iter().filter_map(|r| self.initial_wait(r, tiers)).fold((0, 0), |(done, all), ready| (done + ready as usize, all + 1))
    }

    /// Far proxies left to convert after the reveal (a first run), for the log.
    fn cold_far_count(&self) -> usize {
        self.cold_far.lock().map_or(0, |m| m.values().filter(|c| **c).count())
    }
}

/// Whether a wanted tier holds the initial set ([`WorldStream::initial_wait`]): near ones and the
/// always-loaded do; a far detail tier with a proxy doesn't; a far proxy does unless it was not
/// converted yet (`cold`, asked only for far proxies) and [`cold_far_waits`] is off.
fn holds_initial(far: bool, want: TierKind, has_proxy: bool, cold_far_wait: bool, cold: impl FnOnce() -> bool) -> bool {
    match want {
        TierKind::Detail => !(far && has_proxy),
        TierKind::Proxy => !far || cold_far_wait || !cold(),
    }
}

/// A tier past the horizon distance does not hold the initial set, unless it is always loaded: it
/// loads behind the nearer tiers (the loader serves by distance), at the menus' load budgets until
/// Play ([`crate::loadscreen::menus_up`]). 1.0.8 held Play for every proxy and far-foliage tile out
/// to HL's 4 km reach: 400 of the castle start's 650 tiers, a quarter of its entities.
fn beyond_horizon(dist: f32, always: bool, horizon_m: f32) -> bool {
    !always && horizon_m > 0.0 && dist > horizon_m
}

/// Tiers within this distance (m) of the start hold the initial load (`OPENHL_INITIAL_HORIZON_M`,
/// 0 = every wanted proxy and far-foliage tile, the 1.0.8 rule).
fn initial_horizon_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INITIAL_HORIZON_M").ok().and_then(|v| v.trim().parse().ok()).filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(INITIAL_HORIZON_M))
}

const INITIAL_HORIZON_M: f32 = 1000.0;

/// `OPENHL_INITIAL_COLD_FAR=1`: far proxies not converted yet hold the initial set too (the 1.0.3
/// rule). By default a fresh install converts them after the reveal: the initial set of the castle
/// start is ~520 far proxies and ~130 near tiers, and converting all of them from the install held a
/// 6-core laptop on the loading screen for minutes (the 12-thread profile here: 145 s).
fn cold_far_waits() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INITIAL_COLD_FAR").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the texture survey holds the world's wants (and so the initial load) until it is done.
/// Off by default: the survey only feeds the region texture budget (default 40 GiB, rarely binding;
/// GPU residency is `texstream`'s pool), and it held "world ready" for 149 s in render-4 (it reads
/// every tier's level.json and sidecars on one thread while the tiers load). While it runs every
/// region counts as within budget; once it lands `apply_budget` re-evaluates.
/// `OPENHL_SURVEY_GATE=1` restores the old hold.
fn survey_gates() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SURVEY_GATE").is_ok_and(|v| v == "1"))
}

/// Around a travel request's destination, regions within this load in detail before the jump.
const PREFETCH_M: f32 = 40.0;

/// Behind a transition's curtain, detail-bound regions farther than this load their proxy first
/// (`crate::transit::DETAIL_HOLD_M`: nearer detail holds the reveal; beyond it the proxy does,
/// as for the first load's `initial_near_m`).
const COVERED_PLACEHOLDER_M: f32 = 290.0;

/// Budget priority bonus (m) for regions already in detail.
const BUDGET_STICKY_M: f32 = 30.0;

/// Grants detail to the regions inside their radius, nearest first, while the union of
/// their textures fits [`StreamSettings::texture_budget_mib`] (always-loaded tiers first).
fn apply_budget(ws: &mut WorldStream, settings: &StreamSettings, focus: Vec3) {
    let (Some(budget), Some(survey)) = (settings.texture_budget_mib, ws.survey.as_ref()) else {
        for r in &mut ws.regions {
            r.budget_ok = true;
        }
        return;
    };
    let budget = (budget as f64 * 1024.0 * 1024.0) as u64;
    let mut used = vec![false; survey.sizes.len()];
    let mut bytes = 0u64;
    let add = |ids: &[u32], commit: bool, used: &mut Vec<bool>, bytes: &mut u64| -> u64 {
        let new: u64 = ids.iter().filter(|i| !used[**i as usize]).map(|i| survey.sizes[*i as usize]).sum();
        if commit {
            for i in ids {
                used[*i as usize] = true;
            }
            *bytes += new;
        }
        new
    };
    for r in ws.regions.iter_mut().filter(|r| r.always) {
        for d in [&r.detail, &r.proxy].into_iter().flatten() {
            if let Some(ids) = survey.tiers.get(d) {
                add(ids, true, &mut used, &mut bytes);
            }
        }
        r.budget_ok = true;
    }
    let mut order: Vec<usize> = (0..ws.regions.len()).filter(|&i| !ws.regions[i].always).collect();
    // Nearest first; regions already in detail get a head start (no flip-flop between
    // regions at similar distances).
    let key = |i: usize| {
        let r = &ws.regions[i];
        aabb_dist(focus, r.stream_bounds) - if r.want == Some(TierKind::Detail) { BUDGET_STICKY_M } else { 0.0 }
    };
    order.sort_by(|&a, &b| key(a).total_cmp(&key(b)));
    for i in order {
        let r = &mut ws.regions[i];
        let Some(ids) = r.detail.as_ref().and_then(|d| survey.tiers.get(d)) else {
            r.budget_ok = true;
            continue;
        };
        let new = add(ids, false, &mut used, &mut bytes);
        // Regions containing the focus always get their detail (the player stands in them).
        r.budget_ok = aabb_dist(focus, r.stream_bounds) <= 0.5 || bytes + new <= budget;
        r.budget_mib = new as f32 / (1024.0 * 1024.0);
        if r.budget_ok {
            add(ids, true, &mut used, &mut bytes);
        }
    }
    ws.budget_used_mib = bytes as f32 / (1024.0 * 1024.0);
}

fn update_focus(
    stream: Option<Res<WorldStream>>,
    state: Res<LevelState>,
    mut focus: ResMut<StreamFocus>,
    over: Res<StreamOverride>,
    players: Query<&GlobalTransform, With<LocalPlayer>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
) {
    let Some(stream) = stream else { return };
    if let Some(p) = over.focus {
        // A transition's destination (also for a world swap's initial set).
        focus.pos = p;
        focus.source = FocusSource::Player;
    } else if !stream.initial_ready {
        focus.pos = focus.initial.or(state.player_start.map(|p| p.0)).unwrap_or(Vec3::ZERO);
        focus.source = FocusSource::Start;
    } else if let Some(p) = players.iter().next() {
        focus.pos = p.translation();
        focus.source = FocusSource::Player;
    } else if let Some(c) = cams.iter().next() {
        focus.pos = c.translation();
        focus.source = FocusSource::Camera;
    }
}

/// Detail tiers within this distance (m) of the start hold the initial load; farther ones (with a
/// LOD proxy) stream in after it (`OPENHL_INITIAL_NEAR_M`, 0 = every wanted tier, the old rule).
/// 290 m = HL's base/render tile layer distance.
fn initial_near_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INITIAL_NEAR_M").ok().and_then(|v| v.parse().ok()).unwrap_or(290.0))
}

/// The initial world load is a curtain too (HL budgets every load per frame, behind its loading
/// screen or not): its big budgets (`initial_budget_ms`, `initial_max_entities`) back off whenever a
/// frame runs long — each spawned entity also costs the render world — and creep back up while
/// frames are short. A client stuck for minutes in 1-3 s frames (testqueue worldfeat-2) neither
/// animates its loading screen nor services the network. The launcher paces its own load
/// (`launcher::frontend::menu_budget`), so this stands aside there.
#[cfg(not(target_arch = "wasm32"))]
fn pace_initial(
    stream: Option<Res<WorldStream>>,
    time: Res<Time<Real>>,
    settings: Res<StreamSettings>,
    mut tier_settings: ResMut<TierSettings>,
    launcher: Option<Res<State<crate::launcher::GameState>>>,
    mut pace: Local<f32>,
) {
    let Some(ws) = stream else { return };
    if ws.initial_ready || launcher.is_some() {
        *pace = 0.25;
        return;
    }
    let dt = time.delta_secs() * 1000.0;
    *pace = pace_step(*pace, dt, settings.pace_ok_ms, settings.pace_slow_ms, settings.pace_start);
    tier_settings.frame_budget_ms = settings.steady_budget_ms + (settings.initial_budget_ms - settings.steady_budget_ms).max(0.0) * *pace;
    tier_settings.max_entities_per_frame = ((settings.initial_max_entities as f32 * *pace) as usize).max(200);
    tier_settings.colliders_per_frame = usize::MAX;
}

/// Level colliders spawned per frame on foot and in flight (`OPENHL_COLLIDERS_PER_FRAME`, default
/// [`COLLIDERS_PER_FRAME`]; `0` = no cap, as before the perf hitch pass). See
/// [`super::tier::TierSettings::colliders_per_frame`].
fn colliders_per_frame() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_COLLIDERS_PER_FRAME").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => COLLIDERS_PER_FRAME,
    })
}

/// See [`colliders_per_frame`]. BASE2 (perf hitch pass): ~100 colliders a frame while flying made
/// avian's fixed ticks 9-13 ms; a quarter of that keeps each tick's insertion work under ~3 ms.
const COLLIDERS_PER_FRAME: usize = 24;

#[cfg(target_arch = "wasm32")]
fn pace_initial() {}

/// One frame of load pacing: the share (0.02..=1) of the big budgets in use, grown 10 % while
/// frames stay under `ok_ms`, cut 20 % above `slow_ms` and halved past 120 ms (or 1.7× `slow_ms`
/// when that is more). With the shipped 45 / 70 ms this is exactly the old rule. Starts at a quarter.
#[cfg(test)]
mod steady_upload_tests {
    use super::*;

    /// rc90: in steady play the upload budget drops to the steady cap; before the reveal (and once
    /// someone else writes a new value) the other value stands.
    #[test]
    fn steady_cap_clamps_in_play_and_restores() {
        let (tier, cap) = (32usize << 20, 8usize << 20);
        assert_eq!(steady_target(Some(tier), cap, false), Some(tier), "loading screen: the tier budget");
        assert_eq!(steady_target(Some(tier), cap, true), Some(cap));
        assert_eq!(steady_target(Some(4 << 20), cap, true), Some(4 << 20), "never raised");
        assert_eq!(steady_target(Some(tier), 0, true), Some(tier), "0 = off");
        assert_eq!(steady_target(None, cap, true), None);
        // The system initialises in a World and, with the cap off (default), leaves the budget alone.
        let mut app = App::new();
        app.insert_resource(bevy::render::render_asset::RenderAssetBytesPerFrame::new(tier));
        let mut ready = crate::loadscreen::Readiness::new(false);
        ready.playable_at = Some(1.0);
        app.insert_resource(ready);
        app.add_systems(Last, steady_upload_cap);
        app.update();
        let want = if steady_upload_mib() > 0.0 { tier.min((steady_upload_mib() as f64 * 1048576.0) as usize) } else { tier };
        assert_eq!(app.world().resource::<bevy::render::render_asset::RenderAssetBytesPerFrame>().max_bytes, Some(want));
        crate::texstream::STEADY_UPLOAD_CAP.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod pace_tests {
    use super::pace_step;

    /// The shipped thresholds reproduce the old rule exactly (grow < 45, cut > 70, halve > 120).
    #[test]
    fn shipped_thresholds_are_the_old_rule() {
        assert_eq!(pace_step(0.0, 10.0, 45.0, 70.0, 0.25), 0.25);
        assert!((pace_step(0.5, 40.0, 45.0, 70.0, 0.25) - 0.55).abs() < 1e-6);
        assert!((pace_step(0.5, 60.0, 45.0, 70.0, 0.25) - 0.5).abs() < 1e-6);
        assert!((pace_step(0.5, 80.0, 45.0, 70.0, 0.25) - 0.4).abs() < 1e-6);
        assert!((pace_step(0.5, 125.0, 45.0, 70.0, 0.25) - 0.25).abs() < 1e-6);
        assert_eq!(pace_step(0.02, 500.0, 45.0, 70.0, 0.25), 0.02);
        assert_eq!(pace_step(1.0, 10.0, 45.0, 70.0, 0.25), 1.0);
        // The 60 fps targets still halve only past 120 ms; a knobs start of 0.05 is honoured.
        assert!((pace_step(0.5, 100.0, 14.0, 18.0, 0.05) - 0.4).abs() < 1e-6);
        assert!((pace_step(0.5, 130.0, 14.0, 18.0, 0.05) - 0.25).abs() < 1e-6);
        assert!((pace_step(0.0, 10.0, 14.0, 18.0, 0.05) - 0.05).abs() < 1e-6);
    }
}

pub fn pace_step(pace: f32, dt_ms: f32, ok_ms: f32, slow_ms: f32, start: f32) -> f32 {
    let slow = slow_ms.max(ok_ms + 1.0);
    if pace <= 0.0 {
        start.clamp(0.02, 1.0)
    } else if dt_ms > (slow * 1.7).max(120.0) {
        (pace * 0.5).max(0.02)
    } else if dt_ms > slow {
        (pace * 0.8).max(0.02)
    } else if dt_ms < ok_ms {
        (pace * 1.1).min(1.0)
    } else {
        pace
    }
}

/// [`aabb_dist`] with the vertical offset scaled by `zs` (HL's `ZStreamingDistanceScalar`).
fn aabb_dist_z(p: Vec3, b: Option<(Vec3, Vec3)>, zs: f32) -> f32 {
    match b {
        Some((lo, hi)) => {
            let v = p - p.clamp(lo, hi);
            Vec3::new(v.x, v.y * zs, v.z).length()
        }
        None => 0.0,
    }
}

/// HL's `TileStreaming.ZStreamingDistanceScalar` by view-distance quality (retail
/// `DefaultScalability.ini`: 4.0 Low, 3.0 Medium, 2.0 High, 1.0 Epic); `OPENHL_Z_STREAM_SCALE`
/// overrides it (1 = off).
fn z_stream_scale(q: crate::render::Quality) -> f32 {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let over = *V.get_or_init(|| std::env::var("OPENHL_Z_STREAM_SCALE").ok().and_then(|v| v.parse().ok()).filter(|v: &f32| *v > 0.0));
    over.unwrap_or(match q {
        crate::render::Quality::VeryLow | crate::render::Quality::Low => 4.0,
        crate::render::Quality::Medium => 3.0,
        crate::render::Quality::High => 2.0,
        crate::render::Quality::Ultra => 1.0,
    })
}

/// `OPENHL_MOUNT_DIST_SCALE` (HL: `LevelStreaming.DistScaleWhenUsingMount` 0.6; 1 = off).
fn mount_dist_scale() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MOUNT_DIST_SCALE").ok().and_then(|v| v.parse().ok()).filter(|v: &f32| *v > 0.0).unwrap_or(0.6))
}

/// `OPENHL_TILE_LOD2=0`: Overland tiles keep their LOD1 proxy at every distance (far-field).
fn tile_lod2() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TILE_LOD2").map_or(true, |v| v != "0"))
}

/// `OPENHL_MOUNT_TILES=1`: the mount distance scale also shrinks tiles and far foliage (old rule).
fn mount_tiles() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MOUNT_TILES").is_ok_and(|v| v == "1"))
}

/// `OPENHL_FLIGHT_SPAWN_PER_FRAME`: a flat cap on entities spawned per frame while flying
/// (0 = no cap). Unset (default): the adaptive pace of [`flight_pace`].
fn flight_spawn_cap() -> Option<usize> {
    static V: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_SPAWN_PER_FRAME").ok().and_then(|v| v.parse().ok()))
}

/// Flight spawn pacing (WP-FL2, the curtain's rule applied to steady flight): the per-frame
/// entity cap grows 10 % a frame while frames are under 20 ms, is cut 20 % above 25 ms and
/// halved above 40 ms, between [`FLIGHT_PACE_FLOOR`] and `ceiling` (the steady cap). HL's
/// equivalent is a fixed 2.5 ms of component registration a frame; ours bounds entities, whose
/// render-world cost (~25 µs each) the main-thread budget does not see, so it follows what the
/// frame actually costs this second instead of a constant.
fn flight_pace(cap: f32, frame_ms: f32, ceiling: usize) -> f32 {
    let ceiling = (ceiling as f32).max(FLIGHT_PACE_FLOOR);
    let next = if cap <= 0.0 {
        FLIGHT_PACE_FLOOR
    } else if frame_ms > 40.0 {
        cap * 0.5
    } else if frame_ms > 25.0 {
        cap * 0.8
    } else if frame_ms < 20.0 {
        cap * 1.1
    } else {
        cap
    };
    next.clamp(FLIGHT_PACE_FLOOR, ceiling)
}

const FLIGHT_PACE_FLOOR: f32 = 100.0;

/// `OPENHL_STEADY_SPAWN_PACE=0`: on foot the steady spawn cap is the flat tier value (500 at High)
/// whatever the frame costs, as before the perf hitch pass; see [`flight_pace`].
fn steady_spawn_pace() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_STEADY_SPAWN_PACE").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_TILE_LEAD=0`: Overland tiles want detail by distance to the focus only (old rule).
fn tile_lead() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TILE_LEAD").map_or(true, |v| v != "0"))
}

/// `OPENHL_SPAWN_NEAREST=0`: tiers spawn in file order (old rule) instead of nearest to the
/// focus first.
/// RC5 interior far-tier drop: distance (m) beyond which, indoors, a region's detail tier is
/// released (`OPENHL_INTERIOR_FAR_M`, default 150; `OPENHL_INTERIOR_FAR_DROP=0` = off).
fn interior_far_drop() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        if std::env::var("OPENHL_INTERIOR_FAR_DROP").is_ok_and(|v| v == "0") {
            return None;
        }
        Some(std::env::var("OPENHL_INTERIOR_FAR_M").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(150.0).max(50.0))
    })
}

/// Indoors this long before far tiers are released (doorways, brief cover don't thrash).
const INTERIOR_ENTER_S: f32 = 4.0;
/// Outdoors this long before the drop ends. The dropped exterior regions show their proxies meanwhile, so
/// the way out has no holes, only far detail refining. rc175-lod: 0.5 s until rc174; the camera's shelter
/// flips at every doorway and airlock, so the drop went OFF / ON every 4-6 s while the player walked the
/// Central Tower - greenhouse airlock (rc175-stream B1: 5-96 regions back to detail on each OFF, released
/// again 4 s later; the clock tower courtyard and bell towers showed their proxies for 10-42 s a run).
/// `OPENHL_INTERIOR_DROP_EXIT_S=<s>` (default 3; `0.5` = the old hold).
fn interior_exit_s() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INTERIOR_DROP_EXIT_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(3.0).max(0.0))
}

/// rc175-lod: the indoor drop decides per region from one box and a return band (`shed_far_now`), as the
/// VRAM shed does outdoors, instead of a memo that kept a dropped region dropped for the whole indoor stay:
/// a region whose geometry the player walks to within 120 m comes back, and one within 150 m never drops.
/// `OPENHL_DROP_RETURN=0` = the memo (old).
fn drop_return() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DROP_RETURN").map_or(true, |v| v != "0"))
}

/// Enter / exit hysteresis of the interior far-tier drop.
#[derive(Default)]
pub struct InteriorFarState {
    on: bool,
    since: Option<f32>,
    /// Regions released during this indoor stay.
    dropped: std::collections::HashSet<String>,
    /// render-132: per region, the union of every geometry bound seen for it (detail or proxy
    /// tier). The VRAM shed judges distance from this one box whichever tier is loaded: run1 of
    /// the fix flipped hw_greenhouses / hw_astronomytower / hw_boathouse detail <-> proxy
    /// thousands of times a minute because the two tiers' bounds disagree about 150 m.
    known_bounds: std::collections::HashMap<String, (Vec3, Vec3)>,
}

/// A region the VRAM shed dropped comes back only inside this fraction of the far distance
/// (120 m of 150): the 30 m band and one box per region are the anti-flap.
const SHED_RETURN_FRACTION: f32 = 0.8;

/// The VRAM shed's verdict for one region (pure): `dropped` is whether it is a proxy now, `d`
/// the camera's distance to the region's box, `far` the drop distance. None = no box known yet.
pub fn shed_far_now(dropped: bool, d: Option<f32>, far: f32) -> bool {
    match d {
        Some(d) if dropped => d > far * SHED_RETURN_FRACTION,
        Some(d) => d > far,
        None => dropped,
    }
}

impl InteriorFarState {
    /// Whether the drop applies this pass, given whether the camera is indoors now (the tests'
    /// shorthand for [`Self::update_for`] with the indoor reason).
    #[cfg(test)]
    fn update(&mut self, indoors: bool, now: f32) -> bool {
        self.update_for(indoors, "indoors: far regions release their detail tiers", now)
    }

    /// [`Self::update`] with the reason the drop is wanted (`why`, for the log line). render-132:
    /// the VRAM guard's far-tier shed (`render::vram::far_tier_shed`) wants the same drop outdoors
    /// while the OS pages this process's graphics memory.
    fn update_for(&mut self, want: bool, why: &str, now: f32) -> bool {
        if want == self.on {
            self.since = None;
            return self.on;
        }
        let t0 = *self.since.get_or_insert(now);
        let need = if want { INTERIOR_ENTER_S } else { interior_exit_s() };
        if now - t0 >= need {
            self.on = want;
            self.since = None;
            super::flightstats::bump(&super::flightstats::SHED, 1);
            info!("stream: far-tier drop {} ({} regions were released)", if want { format!("ON ({why})") } else { "OFF (far detail tiers return)".to_string() }, self.dropped.len());
            if !want {
                self.dropped.clear();
            }
        }
        self.on
    }
}

/// rc175-lod (owner: "things in the distance coming in/out of high/low res/invis somewhat frequently"):
/// a region's downgrade (detail -> proxy -> none) applies only once it has been wanted for this long
/// without a break; upgrades apply at once. One threshold crossing back and forth (a flight lead point
/// swinging in a turn, the mount scale easing, a wing's volume edge) then costs no swap at all, and a
/// region changes at most once per real change in distance. UE4's `ULevelStreaming` rate-limits volume
/// unloads the same way (`MinTimeBetweenVolumeUnloadRequests`, 2 s engine default; HL's own manager is
/// not known to). Memory-driven drops (the interior far drop, the VRAM shed), transition curtains,
/// scheduled meals, seasonal variants, interior rooms (areas' own hysteresis) and shell swaps are never held.
/// `OPENHL_LOD_EXIT_HOLD_S=<s>` (default [`LOD_EXIT_HOLD_DEFAULT_S`]; `0` = off).
fn lod_exit_hold_s() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LOD_EXIT_HOLD_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(LOD_EXIT_HOLD_DEFAULT_S).max(0.0))
}

const LOD_EXIT_HOLD_DEFAULT_S: f32 = 3.0;

fn tier_rank(k: Option<TierKind>) -> u8 {
    match k {
        None => 0,
        Some(TierKind::Proxy) => 1,
        Some(TierKind::Detail) => 2,
    }
}

/// The exit hold (pure): `cur` the region's want, `want` this pass's choice, `since` when a downgrade
/// was first wanted, `now` real seconds. Returns the want to apply and the new `since`.
pub fn hold_downgrade(cur: Option<TierKind>, want: Option<TierKind>, forced: bool, since: Option<f32>, now: f32, hold: f32) -> (Option<TierKind>, Option<f32>) {
    if hold <= 0.0 || forced || tier_rank(want) >= tier_rank(cur) {
        return (want, None);
    }
    let t0 = since.unwrap_or(now);
    if now - t0 >= hold { (want, None) } else { (cur, Some(t0)) }
}

/// rc175-lod: a boolean that turns on after `enter` s of wanting it and off after `exit` s of not.
#[derive(Default)]
pub struct HeldFlag {
    on: bool,
    since: Option<f32>,
}

impl HeldFlag {
    fn update(&mut self, want: bool, now: f32, enter: f32, exit: f32) -> bool {
        if want == self.on {
            self.since = None;
        } else if now - *self.since.get_or_insert(now) >= if want { enter } else { exit } {
            self.on = want;
            self.since = None;
        }
        self.on
    }
}

/// rc175-lod churn counters (the permanent `stream: churn` line, every 60 s while anything switched).
static CHURN_FLAPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CHURN_HELD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn churn_log(now: f32, last: &mut (f32, u64, u64, u64)) {
    use std::sync::atomic::Ordering::Relaxed;
    if now - last.0 < 60.0 {
        return;
    }
    let (s, f, h) = (super::flightstats::STREAM_SWITCH.load(Relaxed), CHURN_FLAPS.load(Relaxed), CHURN_HELD.load(Relaxed));
    if s != last.1 {
        info!("stream: churn over {:.0} s: {} region switches, {} back within 10 s, {} downgrades cancelled by the exit hold (OPENHL_LOD_EXIT_HOLD_S {})", now - last.0, s - last.1, f - last.2, h - last.3, lod_exit_hold_s());
    }
    *last = (now, s, f, h);
}

fn spawn_nearest() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPAWN_NEAREST").map_or(true, |v| v != "0"))
}

/// `OPENHL_STREAM_PASS_LIMIT=0`: the region pass and texture budget re-run on every 0.5 m / 2 m
/// of movement (every frame on a broom) instead of at most 20 Hz / 4 Hz.
fn stream_pass_rate_limit() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STREAM_PASS_LIMIT").map_or(true, |v| v != "0"))
}

/// Seconds since the last call (0 on the first), for easing.
fn time_dt(at: &mut Option<Instant>) -> f32 {
    let now = Instant::now();
    let dt = at.map_or(0.0, |t| (now - t).as_secs_f32().min(0.5));
    *at = Some(now);
    dt
}

fn aabb_dist(p: Vec3, b: Option<(Vec3, Vec3)>) -> f32 {
    match b {
        Some((lo, hi)) => (p - p.clamp(lo, hi)).length(),
        None => 0.0,
    }
}

/// Load priority (lower = served first), HL's order: the room the player is in, the rooms
/// behind the door being approached, then by distance to the player or to where the
/// player is heading (the lead point), whichever is nearer.
fn load_priority(r: &RegionState, areas: &super::areas::AreaState) -> f32 {
    if r.always {
        return -1.0e6;
    }
    if areas.inside.iter().any(|k| k == &r.key) {
        return -3.0e5 + r.dist;
    }
    if areas.door_rooms.contains(&r.key) {
        return -2.0e5 + r.dist;
    }
    areas.lead.map_or(r.dist, |l| r.dist.min(aabb_dist(l, r.stream_bounds)))
}

/// The stream pass's own clock: 20 Hz, never on two frames in a row (`frames` since the last pass,
/// counting this one). On a 60 fps machine that is every third frame as before.
fn periodic_pass_due(since_s: f32, frames: u32) -> bool {
    since_s.is_infinite() || (since_s >= 0.05 && frames >= 2)
}

fn choose_tiers(
    stream: Option<ResMut<WorldStream>>,
    mut tiers: ResMut<Tiers>,
    mut tier_settings: ResMut<TierSettings>,
    focus: Res<StreamFocus>,
    settings: Res<StreamSettings>,
    areas: Res<super::areas::AreaState>,
    seasons: Res<super::seasons::SeasonState>,
    season_ix: Res<super::seasons::SeasonIndex>,
    meals: Option<Res<crate::objects::meals::ActiveMealLevels>>,
    over: Res<StreamOverride>,
    mut last: Local<(Option<Instant>, Vec3, u64, usize)>,
    hold: Option<Res<StreamHold>>,
    real: Res<Time<Real>>,
    render: Option<Res<crate::render::RenderSettings>>,
    (shelter, mut indoor_state, mut churn, mut indoor_held): (Option<Res<crate::render::rainocc::CameraShelter>>, Local<InteriorFarState>, Local<(f32, u64, u64, u64)>, Local<HeldFlag>),
    mut frames_since: Local<u32>,
) {
    let Some(mut stream) = stream else { return };
    if hold.is_some_and(|h| h.0) {
        return;
    }
    let ws = &mut *stream;
    churn_log(real.elapsed_secs(), &mut churn);
    if ws.initial_ready {
        if over.covered {
            // A transition's curtain is down (HL's `EStreamingBehaviorMode::Loading`).
            let k = over.pace.clamp(0.05, 1.0);
            let (budget, entities) = covered_budgets(&settings, over.dark);
            tier_settings.frame_budget_ms = settings.steady_budget_ms + (budget - settings.steady_budget_ms).max(0.0) * k;
            tier_settings.max_entities_per_frame = ((entities as f32 * k) as usize).max(settings.steady_max_entities.min(150));
            tier_settings.colliders_per_frame = usize::MAX;
        } else if !crate::loadscreen::menus_up() {
            // (Under the launcher's menus its own budgets stay: `launcher::frontend::menu_budget`.)
            if ws.load_boost {
                ws.load_boost = false;
                tier_settings.max_loading = ws.steady_max_loading;
            }
            // HL: `s.PriorityLevelStreamingActorsUpdateExtraTime` while a door waits on its room.
            let boost = if areas.gate_active { settings.priority_extra_ms } else { 0.0 };
            tier_settings.frame_budget_ms = settings.steady_budget_ms + boost;
            tier_settings.max_entities_per_frame = settings.steady_max_entities;
            // Perf hitch pass (2026-10-30): level colliders trickle into avian (see
            // `TierSettings::colliders_per_frame`); a door waiting on its room gets them all.
            tier_settings.colliders_per_frame = if areas.gate_active { usize::MAX } else { colliders_per_frame() };
            // Flight: HL registers a streamed level's components a few at a time
            // (`s.LevelStreamingComponentsRegistrationGranularity` 10, 2.5 ms per frame on PC), and
            // that budget includes the render proxies. Ours bounds only the main thread; each new
            // entity also costs the render world ~25 µs, so 500 a frame is up to ~12 ms there.
            // On a broom tiles stream in continuously, so the per-frame entity count is capped.
            if areas.context == super::areas::AreaContext::Flight {
                match flight_spawn_cap() {
                    Some(0) => {}
                    Some(n) => tier_settings.max_entities_per_frame = tier_settings.max_entities_per_frame.min(n),
                    None => {
                        ws.flight_cap = flight_pace(ws.flight_cap, real.delta_secs() * 1000.0, settings.steady_max_entities);
                        tier_settings.max_entities_per_frame = tier_settings.max_entities_per_frame.min(ws.flight_cap as usize);
                    }
                }
            } else if steady_spawn_pace() && !areas.gate_active {
                // Perf hitch pass (2026-10-30, scratch/notes/perf-hitch-protocol.md): the flight
                // rule on foot too. The owner's RC55b session ran 28-35 ms frames at High, and the
                // frames that spawned 300-500 tier entities (jogging off the spawn) were 50-94 ms:
                // the flat 500 cap only ever fitted a frame with headroom. A door waiting on its
                // room (`gate_active`) keeps the flat cap: the room should arrive, not trickle.
                ws.flight_cap = flight_pace(ws.flight_cap, real.delta_secs() * 1000.0, settings.steady_max_entities);
                tier_settings.max_entities_per_frame = tier_settings.max_entities_per_frame.min(ws.flight_cap as usize);
            } else {
                ws.flight_cap = 0.0;
            }
        }
    }
    // WP-FL2: tiers parse their spawn list nearest to the focus first.
    tier_settings.spawn_focus = spawn_nearest().then_some(focus.pos);
    // HL's `LevelStreaming.DistScaleWhenUsingMount` (0.6), eased like `DistScale.RateOfChange`
    // (0.005 per update, ~1.3 s from 1.0 to 0.6) so tiles don't flip when mounting.
    // Behind a transition's curtain none of the flight economies apply: full distances at once.
    // Far-field flicker: on a broom the mount scale holds even over a room volume (the context
    // flipping to Interior eased it back to 1.0 and features 1-1.5 km away swapped detail <-> proxy).
    let flying = areas.context == super::areas::AreaContext::Flight || (areas.flying && super::areas::flight_scale_sticky());
    let mount_target = if flying && !over.covered { mount_dist_scale() } else { 1.0 };
    let step = if over.covered { 1.0 } else { 0.3 * time_dt(&mut ws.scale_at) };
    ws.mount_scale = if ws.mount_scale < mount_target { (ws.mount_scale + step).min(mount_target) } else { (ws.mount_scale - step).max(mount_target) };
    let rate_limit = stream_pass_rate_limit() && !over.covered;
    // The full pass over every region runs at 20 Hz, or at once when the focus moved,
    // the area state changed or a tier finished (cheap frames in between).
    let ready_now = tiers.iter().filter(|t| t.is_ready()).count();
    // Moving (a broom covers ~0.5 m a frame) re-runs the pass at most at 20 Hz, unless the
    // focus jumped (teleport, fast travel).
    let since = last.0.map_or(f32::INFINITY, |t| t.elapsed().as_secs_f32());
    let moved = last.1.distance(focus.pos);
    // The 20 Hz pass skips the frame right after one (a 22 fps laptop ran it on most frames, ~1 ms
    // of main thread each); what changed still runs it at once.
    *frames_since = frames_since.saturating_add(1);
    let due = periodic_pass_due(since, *frames_since)
        || moved > 30.0
        || (moved > 0.5 && !rate_limit)
        || last.2 != areas.generation
        || last.3 != ready_now
        || ws.survey_task.as_ref().is_some_and(|t| t.is_finished())
        || meals.as_ref().is_some_and(|m| m.is_changed());
    if !due {
        return;
    }
    *last = (Some(Instant::now()), focus.pos, areas.generation, ready_now);
    *frames_since = 0;
    // M2.6 / M4d: regions currently wanted in detail (far foliage yields to their tiles;
    // seasonal / holiday regions follow their parent).
    let tile_detail: std::collections::HashSet<String> = ws.regions.iter().filter(|r| r.want == Some(TierKind::Detail)).map(|r| r.key.clone()).collect();
    // RC27 (forest bare as you pass by): far foliage yields to its tile only once the tile's detail
    // is on screen (complete), not as soon as it is wanted. A forest tile's detail took 5-19 s to
    // arrive in flight, and its far-foliage trees were gone the whole time.
    let tile_shown: std::collections::HashSet<String> = ws
        .regions
        .iter()
        .filter(|r| r.want == Some(TierKind::Detail) && tiers.get(&TierKey { region: r.key.clone(), tier: TierKind::Detail }).is_some_and(|t| t.is_complete()))
        .map(|r| r.key.clone())
        .collect();
    let now = Instant::now();
    // Texture budget: needs the survey (background) first; re-evaluated every 0.25 s
    // or after 2 m of focus movement.
    if let Some(task) = ws.survey_task.as_mut()
        && task.is_finished()
    {
        let s = block_on(task);
        let total: u64 = s.sizes.iter().sum();
        info!(
            "world survey: {} tiers, {} textures ({:.0} MiB if all resident) in {:.0} ms",
            s.tiers.len(),
            s.sizes.len(),
            total as f64 / 1048576.0,
            s.ms
        );
        ws.survey = Some(s);
        ws.survey_task = None;
        ws.budget_at = None;
    }
    let budget_pending = ws.survey_pending();
    if ws.survey_task.is_some() && !budget_pending {
        for r in &mut ws.regions {
            r.budget_ok = true;
        }
    } else if !budget_pending && ws.budget_at.is_none_or(|(t, p)| t.elapsed().as_secs_f32() > 0.25 || p.distance(focus.pos) > if rate_limit { 50.0 } else { 2.0 }) {
        apply_budget(ws, &settings, focus.pos);
        ws.budget_at = Some((now, focus.pos));
    }
    let quality = render.as_ref().map_or(crate::render::Quality::High, |r| r.quality);
    // RC5 interior far-tier drop (see `interior_far_drop`): indoors (inside an interior volume and
    // under cover) for INTERIOR_ENTER_S, no transition running.
    let indoors_now = !areas.inside.is_empty() && shelter.as_ref().is_some_and(|s| s.covered) && !over.covered;
    // rc175-lod: the same indoor test with the drop's enter / exit holds (`HeldFlag`), for far foliage below.
    let indoors_held = if drop_return() { indoor_held.update(indoors_now, real.elapsed_secs(), INTERIOR_ENTER_S, interior_exit_s()) } else { indoors_now };
    // render-132: the VRAM guard's far-tier shed asks for the same drop outdoors while the OS pages
    // this process's graphics memory (render Prepare then blocks for seconds; the Viaduct exit 6).
    // It stays on through a transition (the far regions of the destination are what it saves; a
    // transition's gates count wanted tiers, and far ones then want their proxies).
    let vram_shed = crate::render::vram::far_tier_shed();
    let why = if indoors_now {
        "indoors: far regions release their detail tiers"
    } else if crate::hw::memory::stage() > crate::hw::memory::Stage::Normal {
        "system memory is short: far detail tiers release to proxies"
    } else {
        "graphics memory over the OS budget: far detail tiers release to proxies"
    };
    let far_drop = interior_far_drop().map(|m| m * crate::hw::memory::stage().far_tier_factor()).filter(|_| indoor_state.update_for(indoors_now || vram_shed, why, real.elapsed_secs()));
    // rc176: tier swaps dither (`world::fade`) once the world is on screen: not on the initial
    // load, behind a transition curtain or under the VRAM shed.
    let fades = super::fade::enabled() && ws.initial_ready && !over.covered && !vram_shed;
    for (i, r) in ws.regions.iter_mut().enumerate() {
        // World Composition tiles: HL's `TileStreaming.ZStreamingDistanceScalar` (4/3/2/1 by
        // view-distance quality) weighs height above a tile, so flying high streams fewer detail tiles.
        let zs = if r.always || over.covered || super::areas::is_interior_kind(&r.kind) { 1.0 } else { z_stream_scale(quality) };
        let d = aabb_dist_z(focus.pos, r.stream_bounds, zs);
        // WP-FL1: Overland tiles also count from where the player is heading (the lead point,
        // clamped to 150 m ahead in flight), so the tile ahead of a broom starts in time.
        let d = match areas.lead {
            Some(l) if r.kind == "overland_tile" && !over.covered && tile_lead() => d.min(aabb_dist_z(l, r.stream_bounds, zs)),
            _ => d,
        };
        r.dist = d;
        // HL's `DistScaleWhenUsingMount` scales volume-set paddings only (wings, towns, features,
        // interiors); World Composition tiles and far foliage keep their layer distance (290 m)
        // and only get the Z scalar (docs/research/flight-rendering.md C1, WP-FL1).
        // `OPENHL_MOUNT_TILES=1` = the old rule (tiles and far foliage scaled too).
        let padded = !matches!(r.kind.as_str(), "overland_tile" | "farfoliage") || mount_tiles();
        let mount = if r.always || !padded { 1.0 } else { ws.mount_scale };
        // Far foliage: HL's `FarFoliage.MaxDrawRadius` by view-distance quality (the index holds Epic's).
        let base = if r.kind == "farfoliage" { super::areas::far_foliage_radius_m(quality) } else { r.radius };
        let radius = settings.radius_override.unwrap_or(base) * settings.radius_scale * mount;
        let hyst = settings.hysteresis_min_m.max(settings.hysteresis_frac * radius);
        let area_want = if r.always {
            None
        } else {
            super::areas::want_for(&areas, &r.key, &r.kind, d, radius, r.want, &tile_shown).or_else(|| super::seasons::want_for(&seasons, &season_ix, &r.key, &tile_detail))
        };
        let want = if r.always {
            if r.detail.is_some() { Some(TierKind::Detail) } else { r.proxy.as_ref().map(|_| TierKind::Proxy) }
        } else if let Some(w) = area_want {
            // Area streaming (volumes, paused tiles, far foliage): its decision stands.
            w.filter(|k| r.dir(*k).is_some())
        } else if budget_pending {
            None
        } else {
            let near = r.budget_ok && if r.want == Some(TierKind::Detail) { d <= radius + hyst } else { d <= radius };
            if near && r.detail.is_some() {
                Some(TierKind::Detail)
            } else if r.proxy.is_some() {
                Some(TierKind::Proxy)
            } else {
                None
            }
        };
        // HL's scheduled food (`SUB_Meal_*` levels): only the current meal's set streams
        // (`objects::meals`, docs/design/ambient-life.md "Meals").
        let meal_off = meals.as_ref().and_then(|m| m.allows(&r.key)) == Some(false);
        let want = if meal_off { None } else { want };
        // Far-field: World Composition draws no tile beyond its LOD2 reach (layer + LODList[1]).
        let want = match r.wc_lod_m.get(1) {
            Some(&reach) if want == Some(TierKind::Proxy) && r.kind == "overland_tile" && r.lod2.is_some() && !over.covered && tile_lod2() && d > reach * if r.want.is_none() { 0.95 } else { 1.05 } => None,
            _ => want,
        };
        // A travel request's destination is prefetched before the jump starts (HL's hard-load
        // location): its immediate surroundings load in detail alongside the current ones,
        // served after them (priority = distance from here).
        let want = match over.prefetch {
            Some(p) if !r.always && want != Some(TierKind::Detail) && r.detail.is_some() && meals.as_ref().and_then(|m| m.allows(&r.key)) != Some(false) && aabb_dist(p, r.stream_bounds) <= PREFETCH_M => Some(TierKind::Detail),
            _ => want,
        };
        // Indoors, far regions give their detail tier back (render-102/103: the central hall's 8 GB card
        // paged with ~800 MiB of tier meshes over 150 m away resident). Region distance `d` is useless
        // here (interior volumes and tile stream bounds are huge, most read 0 m from the hall), so the
        // test is the loaded detail tier's own geometry bounds. An exterior region keeps its proxy
        // (window views still show the far world); a far interior room (not the one we are in, not
        // behind an open door) is dropped. A dropped region stays dropped for the whole indoor stay
        // (no flapping; its bounds are unknown while unloaded), and returns when the drop ends.
        // RC27 (owner: "most of the Forbidden Forest isn't rendering as you pass by"): outdoors the
        // VRAM shed sends far Overland tiles to their proxies, which hold no foliage at all; far
        // foliage is what HL draws for those tiles' trees, so the outdoor shed must not drop it
        // too (it did: every `ff_*` region loaded, got its bounds and was released 20 ms later,
        // leaving bare terrain past 150 m for the whole flight). Indoors it still goes (unseen).
        // rc175-lod: by the held indoor flag: with the drop held on through a doorway, the instantaneous one
        // flipped every far-foliage region none <-> detail at each shelter flip (~77 times each in 3 min).
        let shed_keeps = r.kind == "farfoliage" && !indoors_held;
        let pre_drop = want;
        let want = match far_drop {
            Some(far) if want == Some(TierKind::Detail) && !shed_keeps && !r.always && over.prefetch.is_none() && !areas.inside.contains(&r.key) && !areas.door_rooms.contains(&r.key) => {
                let bounds_of = |tier: TierKind| tiers.get(&TierKey { region: r.key.clone(), tier }).and_then(|t| t.bounds);
                let dist = |(lo, hi): (Vec3, Vec3)| (focus.pos - focus.pos.clamp(lo, hi)).length();
                let far_now = if (vram_shed && !indoors_now) || drop_return() {
                    // render-132: outdoors under the VRAM shed the player moves about with the drop
                    // on, so a dropped region must come back when they near it. One box per region
                    // (the union of the bounds seen for either tier) and a return band decide, not
                    // the indoor memo (see `shed_far_now`).
                    let seen = bounds_of(TierKind::Detail).into_iter().chain(bounds_of(TierKind::Proxy));
                    let known = indoor_state.known_bounds.entry(r.key.clone());
                    let box_ = match known {
                        std::collections::hash_map::Entry::Occupied(mut e) => {
                            for (lo, hi) in seen {
                                let b = e.get_mut();
                                *b = (b.0.min(lo), b.1.max(hi));
                            }
                            Some(*e.get())
                        }
                        std::collections::hash_map::Entry::Vacant(v) => seen.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).map(|b| *v.insert(b)),
                    };
                    let dropped = indoor_state.dropped.contains(&r.key);
                    let now_far = shed_far_now(dropped, box_.map(dist), far);
                    if dropped && !now_far {
                        indoor_state.dropped.remove(&r.key);
                    }
                    now_far
                } else {
                    indoor_state.dropped.contains(&r.key) || bounds_of(TierKind::Detail).is_some_and(|b| dist(b) > far)
                };
                if !far_now {
                    want
                } else if r.proxy.is_some() {
                    indoor_state.dropped.insert(r.key.clone());
                    Some(TierKind::Proxy)
                } else if super::areas::is_interior_kind(&r.kind) || r.kind == "farfoliage" {
                    // Far interior rooms and far foliage (no proxy; render-103: ~80 `ff_*` regions at
                    // 364-2486 m stayed resident) are not seen from inside.
                    indoor_state.dropped.insert(r.key.clone());
                    None
                } else {
                    want
                }
            }
            _ => want,
        };
        // rc175-lod: the downgrade exit hold (see `lod_exit_hold_s`).
        let t_now = real.elapsed_secs();
        // Seasonal / holiday variants (`key@winter`) follow the season, not distance: never held.
        let forced = over.covered || r.always || meal_off || r.key.contains('@') || want != pre_drop || super::areas::is_interior_kind(&r.kind) || super::areas::shell_stands_in(&areas, &r.key);
        let (want, down_since) = hold_downgrade(r.want, want, forced, r.down_since, t_now, lod_exit_hold_s());
        if r.down_since.is_some() && down_since.is_none() && want == r.want {
            // A held downgrade that was no longer wanted before the hold ran out: one swap pair saved.
            CHURN_HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        r.down_since = down_since;
        if want != r.want {
            if r.last_switch.is_some_and(|(t, before)| before == want && t_now - t < 10.0) {
                CHURN_FLAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            r.last_switch = Some((t_now, r.want));
            if r.want_since.is_none() {
                r.from = r.want;
            }
            info!(
                "stream: {} {} -> {} (distance {:.0} m, radius {:.0} m)",
                r.key,
                r.want.map_or("none", TierKind::name),
                want.map_or("none", TierKind::name),
                d,
                radius
            );
            r.switches += 1;
            super::flightstats::bump(&super::flightstats::STREAM_SWITCH, 1);
            r.want = want;
            r.want_since = Some(now);
        }
        let other = |k: TierKind| TierKey { region: r.key.clone(), tier: if k == TierKind::Detail { TierKind::Proxy } else { TierKind::Detail } };
        match want {
            Some(w) => {
                let key = TierKey { region: r.key.clone(), tier: w };
                // Scheduled food never collides (the server's world collision skips it too), nor do
                // HL's HLOD shells (`Hogwarts_LOD_Unified` ...): their proxy hulls (the wooden bridge's
                // is 32 x 40 x 58 m) would hold the camera off the real bridge and wedge offline play
                // (`colliders::server_collides`; collision-3).
                let collide = w == TierKind::Detail
                    && r.kind != "shell"
                    && !r.key.to_ascii_lowercase().starts_with("sub_meal_")
                    && if r.collide { d <= settings.collider_radius_m + settings.collider_hysteresis_m } else { d <= settings.collider_radius_m };
                r.collide = collide;
                let look = if ws.look_owner == Some(i) { TierLook::Owner } else { TierLook::LightsOnly };
                // M4d: the active season's proxy replaces the region's default one.
                let seasonal = if w == TierKind::Proxy { super::seasons::proxy_dir(&seasons, &season_ix, &r.key).cloned() } else { None };
                // Far-field (WP-FL5 step 2): an Overland tile's proxy beyond HL's LOD1 reach
                // (layer + LODList[0], ~3.3 km) is its LOD2 level, as World Composition does.
                // Never behind a transition curtain (the reveal gate waits on far proxies).
                // `Tiers::load` with the new dir keeps the old LOD drawn until the new one is
                // complete (tier.rs `retiring`, opt-in `OPENHL_TIER_HOLD_OLD=1`; default unloads at once).
                let lod2 = match (w, &r.lod2, r.wc_lod_m.first()) {
                    (TierKind::Proxy, Some(l2), Some(&reach)) if r.kind == "overland_tile" && !over.covered && tile_lod2() => {
                        let on = if r.use_lod2 { d > reach * 0.95 } else { d > reach * 1.05 };
                        if on != r.use_lod2 {
                            debug!("stream: {} proxy -> {} at {:.0} m (LOD1 reach {:.0} m)", r.key, if on { "LOD2" } else { "LOD1" }, d, reach);
                            r.use_lod2 = on;
                        }
                        on.then(|| l2.clone())
                    }
                    _ => None,
                };
                let dir = lod2.or(seasonal).or_else(|| r.dir(w).cloned()).expect("wanted tier has a dir");
                // A first run: a far proxy not converted yet does not hold the initial set
                // (`WorldStream::initial_wait`), and is not even started before it is in, nor while a
                // loading screen is still up: converting it beside the near set (594 of 681 tiers
                // converted before the reveal on the 12-thread profile) took the CPU, disk and memory
                // the near set waited on, and its pipelines joined the shader wait (258 compiling at
                // the 180 s cap). Behind the launcher's menus it loads once the near set is in.
                if (!ws.initial_ready || crate::loadscreen::screen_up()) && w == TierKind::Proxy && tiers.get(&key).is_none() {
                    let near_m = initial_near_m();
                    let far = near_m > 0.0 && !r.always && r.dist > near_m;
                    let cold = || {
                        let mut memo = ws.cold_far.lock().unwrap_or_else(|e| e.into_inner());
                        *memo.entry(r.key.clone()).or_insert_with(|| !dir.join("tier_report.json").is_file())
                    };
                    if !holds_initial(far, w, true, cold_far_waits(), cold) {
                        continue;
                    }
                }
                // rc176: a tier arriving while the world is on screen dithers in (`world::fade`);
                // never behind a curtain, under the VRAM shed, or for rooms (their doors gate them).
                let fade_in = fades && !r.always && !super::areas::is_interior_kind(&r.kind);
                tiers.load(
                    key.clone(),
                    dir,
                    TierOptions {
                        collision: collide,
                        // What the server never simulates (`shared::worldcol::server_collides`):
                        // HL's HLOD shells, and Overland regions without world.json bounds.
                        client_only_collision: !super::colliders::server_collides(&r.kind, r.bounds.is_some()),
                        look,
                        // Behind a transition's curtain a proxy (HLOD) ranks as if 4x nearer: the
                        // view gate waits for every far region's proxy, and those tiers are tiny
                        // (0-250 entities), but by plain distance they queued behind the whole
                        // destination — transit-4's "never arrive" tiers (hw_grounds, ol_tu_ba,
                        // ol_hn_* ...) were source regions going detail -> proxy at 900-1350 m
                        // whose 0-entity proxies waited 41-44 s for a loading slot. Far-foliage
                        // regions too (6-57 entities each): transit-8's slowest jump spent its last
                        // ~6 s on 28 of them, queued last by distance.
                        priority: if over.covered && (w == TierKind::Proxy || r.kind == "farfoliage") && !r.always {
                            load_priority(r, &areas) * 0.25
                        } else {
                            load_priority(r, &areas)
                        },
                        unbudgeted: false,
                        keep_warm: true,
                        fade_in,
                    },
                );
                tiers.set_collision(&key, collide);
                // Behind a transition's curtain, a destination region bound for detail beyond the
                // reveal radius shows its proxy first (HL's LOD swap order: the cheap level, then
                // the full one), so the reveal never waits on the far details and never shows a
                // hole where they will be; the proxy goes once the detail is complete (below).
                if over.covered
                    && w == TierKind::Detail
                    && d > COVERED_PLACEHOLDER_M
                    && r.proxy.is_some()
                    && !tiers.get(&key).is_some_and(|t| t.is_ready())
                    && tiers.get(&other(w)).is_none()
                {
                    let seasonal = super::seasons::proxy_dir(&seasons, &season_ix, &r.key).cloned();
                    if let Some(pdir) = seasonal.or_else(|| r.proxy.clone()) {
                        let opts = TierOptions { collision: false, look, priority: load_priority(r, &areas) * 0.25 - 1.0, unbudgeted: false, keep_warm: true, client_only_collision: false, fade_in: false };
                        tiers.load(other(w), pdir, opts);
                    }
                }
                // Keep the old tier until the new one is on screen, its distance-streamed
                // parts in reach included (no hole while they spawn). Behind a transition's
                // curtain a region going *down* to its proxy drops its detail at once (HL's
                // unload-first fast travel, `FastTravel.TeleportOnly`): the source's meshes and
                // textures leave before the destination's arrive, so the two never sit in VRAM
                // together; nothing is on screen to show the gap.
                let unload_first = over.covered && w == TierKind::Proxy;
                let shown = tiers.get(&key).is_some_and(|t| t.is_complete() && !areas.swap_hidden.contains(&t.id.0) && !areas.vis_pending.contains(&t.id.0));
                // rc176: a held tier begins its fade-in once complete and shown; the previous one
                // fades out from HL's `DitherOutBias` of it, then unloads.
                let started = if shown { tiers.start_fade_in(&key) } else { None };
                if unload_first || shown {
                    let o = other(w);
                    if tiers.get(&o).is_some() {
                        if fades { tiers.fade_out_after(&o, started) } else { tiers.unload(&o) }
                    }
                }
            }
            None => {
                for k in [TierKind::Detail, TierKind::Proxy] {
                    let key = TierKey { region: r.key.clone(), tier: k };
                    if tiers.get(&key).is_some() {
                        // rc176: fades out first (`Tiers::fade_out`; unloads at once if not drawn).
                        if fades { tiers.fade_out_now(&key) } else { tiers.unload(&key) }
                    }
                }
                r.collide = false;
            }
        }
    }
}

/// Logs completed region transitions (wanted tier ready and the old one gone).
fn track_transitions(stream: Option<ResMut<WorldStream>>, tiers: Res<Tiers>, mut events: MessageReader<TierEvent>) {
    for e in events.read() {
        if let TierEvent::Failed { key, error, .. } = e {
            warn!("stream: tier {key} failed: {error}");
        }
    }
    let Some(mut stream) = stream else { return };
    let ws = &mut *stream;
    for r in &mut ws.regions {
        let Some(since) = r.want_since else { continue };
        let done = match r.want {
            Some(w) => {
                let other = if w == TierKind::Detail { TierKind::Proxy } else { TierKind::Detail };
                tiers.get(&TierKey { region: r.key.clone(), tier: w }).is_some_and(|t| t.is_ready())
                    && tiers.get(&TierKey { region: r.key.clone(), tier: other }).is_none()
            }
            None => [TierKind::Detail, TierKind::Proxy].iter().all(|k| tiers.get(&TierKey { region: r.key.clone(), tier: *k }).is_none()),
        };
        if done {
            let ms = since.elapsed().as_secs_f32() * 1000.0;
            info!("stream: {} now {} (transition from {} took {:.0} ms)", r.key, r.want.map_or("none", TierKind::name), r.from.map_or("none", TierKind::name), ms);
            ws.transitions.push((r.key.clone(), r.from, r.want, ms));
            r.want_since = None;
        }
    }
}

/// Where the initial set's time went, from the tiers that held it: each phase's mean wall time per
/// tier (waiting for a loading slot, parse, glb loads, prepare, spawn, then layers and colliders).
#[derive(Default, Debug, Clone, PartialEq)]
pub struct LoadSplit {
    pub detail: usize,
    pub proxies: usize,
    pub entities: usize,
    /// Mean seconds per tier: queued, parse, glbs, prepare, spawn, settle.
    pub mean_s: [f32; 6],
    /// The tier that took longest from its request to settled (s).
    pub slowest: Option<(String, f32)>,
}

impl LoadSplit {
    pub fn of<'a>(tiers: impl Iterator<Item = (String, TierKind, &'a super::tier::TierTiming, usize)>) -> Self {
        let mut out = LoadSplit::default();
        let mut sum = [0.0f32; 6];
        for (key, kind, t, entities) in tiers {
            match kind {
                TierKind::Detail => out.detail += 1,
                TierKind::Proxy => out.proxies += 1,
            }
            out.entities += entities;
            // Milestones are ms since the request; one a tier never passed (failed, warm) repeats the last.
            let mut at = 0.0f32;
            let end = t.collision_ms.max(t.ready_ms);
            for (i, m) in [t.queued_ms, t.parse_ms, t.assets_ms, t.prepared_ms, t.spawned_ms, end].into_iter().enumerate() {
                let m = m.max(at);
                sum[i] += (m - at) / 1000.0;
                at = m;
            }
            if out.slowest.as_ref().is_none_or(|s| at / 1000.0 > s.1) {
                out.slowest = Some((key, at / 1000.0));
            }
        }
        let n = (out.detail + out.proxies).max(1) as f32;
        out.mean_s = sum.map(|s| s / n);
        out
    }

    /// The summary after `world: initial set ready in N s: `.
    pub fn line(&self, wanted: usize, work_ms: f32, frames: u32, secs: f32, pipelines: PipelineLoad, jobs: usize) -> String {
        let held = self.detail + self.proxies;
        let [queued, parse, glbs, prepare, spawn, settle] = self.mean_s;
        format!(
            "{held} tiers held it ({} detail, {} proxies, {} entities), {} more stream in behind | mean per tier: queued {queued:.2} s, parse {parse:.2}, glbs {glbs:.2}, prepare {prepare:.2}, spawn {spawn:.2}, layers + colliders {settle:.2}{} | main thread: {work_ms:.0} ms of tier work over {frames} frames (mean frame {:.1} ms) | pipelines: {} compiled ({} slow, {:.1} s summed, longest {:.1} s), {} waiting | {jobs} texture / material jobs pending",
            self.detail,
            self.proxies,
            self.entities,
            wanted.saturating_sub(held),
            self.slowest.as_ref().map_or(String::new(), |(k, s)| format!(" | slowest {k} {s:.1} s")),
            secs * 1000.0 / frames.max(1) as f32,
            pipelines.compiled,
            pipelines.slow,
            pipelines.total_s,
            pipelines.longest_s,
            pipelines.waiting,
        )
    }
}

/// Render pipeline compiles so far this session (the vendored cache's counters).
#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct PipelineLoad {
    pub compiled: u64,
    pub slow: u64,
    pub total_s: f32,
    pub longest_s: f32,
    pub waiting: usize,
}

impl PipelineLoad {
    fn now() -> Self {
        use bevy::render::render_resource::openhl_pipelines as p;
        use std::sync::atomic::Ordering::Relaxed;
        PipelineLoad { compiled: p::COMPILED.load(Relaxed), slow: p::SLOW.load(Relaxed), total_s: p::TOTAL_US.load(Relaxed) as f32 / 1e6, longest_s: p::MAX_US.load(Relaxed) as f32 / 1e6, waiting: p::WAITING.load(Relaxed) }
    }
}

/// Tiers loading at once while the world loads (pure, tested): `initial` (the tier's
/// `load_max_loading`, [`StreamSettings::initial_max_loading`]) while memory is normal, half of it
/// once the memory budget eases, the play value `steady` from tight on (critical's is 1). Never
/// under `steady`: the load is never slower than play.
pub fn load_slots(steady: usize, initial: usize, stage: crate::hw::memory::Stage) -> usize {
    use crate::hw::memory::Stage;
    match stage {
        Stage::Normal => steady.max(initial),
        Stage::Ease => steady.max(initial / 2),
        Stage::Tight | Stage::Critical => steady,
    }
}

/// Keeps the load's slots in `TierSettings::max_loading` while [`WorldStream::load_boost`] holds.
/// The tier knobs (`hw::apply_knobs`, on a quality change) and the memory stages
/// (`hw::memory::apply_stage`, on a stage change) write their play value there; before, that
/// ended the load's slots for good (a 16 GB laptop that touched a shed stage loaded the rest of
/// its initial set 3 at a time). Their value becomes the play value to return to, and the slots
/// follow the stage in force. A value above the load's own (a travel curtain's) is left alone.
/// `slots` = (`boost_slots`, `steady_max_loading`), updated; returns the value to write, if any.
fn hold_load_slots(slots: &mut (usize, usize), current: usize, initial: usize, stage: crate::hw::memory::Stage) -> Option<usize> {
    let (boost, steady) = slots;
    if current != *boost {
        if current > initial.max(*steady) {
            return None;
        }
        *steady = current;
    }
    let want = load_slots(*steady, initial, stage);
    *boost = want;
    (current != want).then_some(want)
}

fn update_level_state(
    stream: Option<ResMut<WorldStream>>,
    tiers: Res<Tiers>,
    settings: Res<StreamSettings>,
    mut tier_settings: ResMut<TierSettings>,
    mut state: ResMut<LevelState>,
    mut progress: ResMut<hlmaterial::Progress>,
    time: Res<Time>,
    mut last: Local<f32>,
) {
    let Some(mut stream) = stream else { return };
    let now = time.elapsed_secs();
    if stream.load_boost {
        let mut slots = (stream.boost_slots, stream.steady_max_loading);
        let write = hold_load_slots(&mut slots, tier_settings.max_loading, settings.initial_max_loading, crate::hw::memory::stage());
        (stream.boost_slots, stream.steady_max_loading) = slots;
        if let Some(n) = write {
            tier_settings.max_loading = n;
        }
    }
    if !stream.initial_ready {
        stream.load_frames += 1;
        let loading = tiers.iter().filter(|t| matches!(t.phase, super::tier::TierPhase::Parsing | super::tier::TierPhase::Loading | super::tier::TierPhase::Preparing)).count();
        stream.peak_loading = stream.peak_loading.max(loading);
        stream.min_slots = stream.min_slots.min(tier_settings.max_loading);
        // What holds it: `WorldStream::initial_wait`.
        let all = !stream.survey_pending() && stream.regions.iter().all(|r| stream.initial_wait(r, &tiers) != Some(false));
        let timeout = stream.started.elapsed().as_secs_f32() > settings.initial_timeout_s;
        if all || timeout {
            if timeout && !all {
                warn!("world: initial set not ready after {:.0} s; starting anyway", settings.initial_timeout_s);
            }
            let s = stream.started.elapsed().as_secs_f32();
            stream.initial_ready = true;
            stream.initial_ready_s = Some(s);
            // Under the launcher's menus the load budgets stay for the tiers that stream in behind
            // the initial set, until Play (`choose_tiers`).
            if !crate::loadscreen::menus_up() {
                tier_settings.frame_budget_ms = settings.steady_budget_ms;
                tier_settings.max_entities_per_frame = settings.steady_max_entities;
                tier_settings.max_loading = stream.steady_max_loading;
                stream.load_boost = false;
            }
            state.phase = LevelPhase::Ready;
            progress.last_change = now;
            let wanted: Vec<String> = stream
                .regions
                .iter()
                .filter_map(|r| r.want.map(|w| format!("{}/{}", r.key, w.name())))
                .collect();
            let cold = stream.cold_far_count();
            if cold > 0 {
                info!("world: {cold} far proxies not converted yet stream in after the initial set (first run; OPENHL_INITIAL_COLD_FAR=1 = they hold it)");
            }
            let split = LoadSplit::of(stream.initial_tiers(&tiers).map(|t| (t.key.to_string(), t.key.tier, &t.timing, t.entities)));
            let work_ms: f32 = stream.initial_tiers(&tiers).map(|t| t.timing.work_ms).sum();
            info!(
                "world: initial set ready in {s:.2} s: {} | loading slots {} (fewest {}, {} once playable; OPENHL_INITIAL_MAX_LOADING), {} tiers loading at most, tier parses on {} threads",
                split.line(wanted.len(), work_ms, stream.load_frames, s, PipelineLoad::now(), progress.pending),
                settings.initial_max_loading,
                stream.min_slots,
                stream.steady_max_loading,
                stream.peak_loading,
                if super::direct::tier_pool_separate() { super::direct::tier_pool_threads(crate::hw::threads::logical_cpus()).to_string() } else { "the async compute pool's".to_owned() }
            );
            debug!("world: wanted at the initial set ({}): {}", wanted.len(), wanted.join(", "));
            *last = f32::MIN;
        }
    }
    if now - *last > 0.5 {
        *last = now;
        let mut st = LevelStats::default();
        for t in tiers.iter() {
            st.meshes += t.stats.meshes;
            st.instances += t.stats.instances;
            st.instance_records += t.stats.instance_records;
            st.render_entities += t.entities;
            st.bodies += t.bodies;
            st.materials += t.stats.materials;
            st.mirrored += t.stats.mirrored;
            st.shapes.add(&t.stats.shapes);
            st.trimesh_instances += t.stats.trimesh_instances;
            st.trimesh_meshes += t.stats.trimesh_meshes;
            st.no_collision_flag += t.stats.no_collision_flag;
            st.no_collision_data += t.stats.no_collision_data;
            for (k, v) in &t.stats.lights {
                *st.lights.entry(k.clone()).or_default() += v;
            }
            st.default_sun |= t.stats.default_sun;
            st.default_ambient |= t.stats.default_ambient;
        }
        st.spawn_ms = stream.initial_ready_s.unwrap_or(0.0) * 1000.0;
        state.stats = st;
    }
}

/// The regular fixed main loop's wall time this frame (movement + physics + every fixed tick,
/// lightyear rollbacks excluded) for the `hitch:` line (audit perf item 5: 55–80 % of hitches had
/// no phase high; the world-entry stalls were all inside avian's solver).
#[derive(Resource, Default)]
pub struct FixedLoopTime {
    start: Option<std::time::Instant>,
    pub ticks: u32,
    pub last_ms: f32,
    pub last_ticks: u32,
}

fn fixed_loop_begin(mut t: ResMut<FixedLoopTime>) {
    t.start = Some(std::time::Instant::now());
    t.ticks = 0;
}

fn fixed_loop_end(mut t: ResMut<FixedLoopTime>) {
    if let Some(s) = t.start.take() {
        t.last_ms = s.elapsed().as_secs_f32() * 1000.0;
        t.last_ticks = t.ticks;
    }
}

fn frame_stats(
    fixed: Res<FixedLoopTime>,
    time: Res<Time<Real>>,
    mut fs: ResMut<FrameStats>,
    tiers: Res<Tiers>,
    progress: Res<hlmaterial::Progress>,
    stream: Option<Res<WorldStream>>,
    texs: Option<Res<crate::texstream::TexStream>>,
    mut prev: Local<(f32, usize, usize, usize, (usize, f32))>,
    // Texture streamer activity of the last two frames (uploads are prepared by the
    // render world one frame later): (uploads, MiB, materials re-pointed, streamer ms).
    mut tex_prev: Local<[(usize, f32, usize, f32); 2]>,
    mut fixed_prev: Local<(f32, u32)>,
    mut usual: Local<f32>,
    // Page faults of the process when this last ran.
    mut faults_prev: Local<u64>,
) {
    let now = time.elapsed_secs();
    // Since this system ran a frame ago: the frame whose length `ms` is.
    let faults = crate::hw::memory::page_faults();
    let faults_last = faults.saturating_sub(std::mem::replace(&mut *faults_prev, faults));
    let trim_last = crate::hw::memory::take_trim_ms();
    // System sleep is not a frame (1.0.6: "hitch: 20560346.0 ms frame" after Modern Standby).
    let ms = if crate::perf::suspended(time.delta_secs()) { 0.0 } else { time.delta_secs() * 1000.0 };
    // A hitch is a frame that stands out from this machine's usual frame, not every frame of a slow one
    // (a 22 fps laptop wrote 20 `hitch:` lines a second, which pushed everything else out of its report).
    let stands_out = ms > *usual * 1.5;
    *usual = if *usual == 0.0 { ms } else { *usual + (ms.min(*usual * 3.0) - *usual) * 0.02 };
    // What the loader did last frame (this frame's delta is last frame's duration).
    let last = *prev;
    let fixed_last = *fixed_prev;
    *fixed_prev = (fixed.last_ms, fixed.last_ticks);
    *prev = (tiers.last_frame_work_ms, tiers.last_frame_entities, tiers.pending_despawns(), progress.pending, tiers.last_despawn);
    let tex_last = *tex_prev;
    if let Some(t) = &texs {
        let s = &t.stats;
        *tex_prev = [(s.frame_uploads, s.frame_upload_bytes as f32 / 1048576.0, s.frame_material_swaps, s.frame_ms), tex_last[0]];
    }
    if ms <= 0.0 {
        return;
    }
    if ms > 33.4 && stands_out && stream.is_some_and(|s| s.initial_ready) {
        let t = |x: (usize, f32, usize, f32)| format!("{} up {:.1} MiB, {} mat, {:.2} ms", x.0, x.1, x.2, x.3);
        warn!(
            "hitch: {ms:.1} ms frame (that frame: fixed loop {:.1} ms / {} ticks, tier work {:.2} ms, {} entities spawned, despawn queue {} ({} despawned in {:.1} ms), texture jobs {}; texstream [{}] [prev {}]; {faults_last} page faults, allocator trim {trim_last:.1} ms)",
            fixed_last.0,
            fixed_last.1,
            last.0,
            last.1,
            last.2,
            last.4.0,
            last.4.1,
            last.3,
            t(tex_last[0]),
            t(tex_last[1])
        );
    }
    fs.recent.push_back((now, ms));
    while fs.recent.front().is_some_and(|(t, _)| now - t > 10.0) {
        fs.recent.pop_front();
    }
    fs.all.push(ms);
    if ms > 50.0 {
        fs.hitches_50 += 1;
    }
    fs.worst = fs.worst.max(ms);
}

#[derive(Component)]
struct Overlay;

fn overlay(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mut settings: ResMut<StreamSettings>,
    stream: Option<Res<WorldStream>>,
    tiers: Res<Tiers>,
    tier_settings: Res<TierSettings>,
    focus: Res<StreamFocus>,
    fs: Res<FrameStats>,
    time: Res<Time<Real>>,
    mut text: Query<(&mut Text, &mut Visibility), With<Overlay>>,
    mut next: Local<f32>,
    texs: Option<Res<crate::texstream::TexStream>>,
) {
    if keys.just_pressed(KeyCode::F5) {
        settings.overlay = !settings.overlay;
        info!("stream overlay {}", if settings.overlay { "on" } else { "off" });
    }
    let Some(stream) = stream else { return };
    let Ok((mut t, mut vis)) = text.single_mut() else {
        commands.spawn((
            Overlay,
            Text::new(""),
            TextFont { font_size: 12.0.into(), ..default() },
            TextColor(Color::srgb(0.95, 0.95, 0.8)),
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.55)),
            // Below the inspector's 3-line HUD.
            Node { position_type: PositionType::Absolute, top: px(64), right: px(8), padding: UiRect::all(px(6)), ..default() },
        ));
        return;
    };
    let want_vis = if settings.overlay { Visibility::Inherited } else { Visibility::Hidden };
    if *vis != want_vis {
        *vis = want_vis;
    }
    let now = time.elapsed_secs();
    if !settings.overlay || now < *next {
        return;
    }
    *next = now + 0.25;
    let mut s = format!(
        "STREAM (F5)  focus {:?} ({:.0}, {:.0}, {:.0})  {}\nframe {:.1} ms  worst 1 s {:.1}  10 s {:.1}  hitches>50ms {}  textures (est) {:.0}/{} MiB\nbudget {:.2}/{:.1} ms  spawned {} last frame  despawn queue {}  warm [{}]\n",
        focus.source,
        focus.pos.x,
        focus.pos.y,
        focus.pos.z,
        match stream.initial_ready_s {
            Some(s) => format!("initial set ready in {s:.1} s"),
            None => format!("loading initial set ({:.0} s)", stream.started.elapsed().as_secs_f32()),
        },
        time.delta_secs() * 1000.0,
        fs.worst_since(now, 1.0),
        fs.worst_since(now, 10.0),
        fs.hitches_50,
        stream.budget_used_mib,
        settings.texture_budget_mib.map_or("unlimited".to_string(), |b| format!("{b:.0}")),
        tiers.last_frame_work_ms,
        tier_settings.frame_budget_ms,
        tiers.last_frame_entities,
        tiers.pending_despawns(),
        {
            let w: Vec<String> = tiers.warm_keys().map(|k| k.to_string()).collect();
            let mut s = w.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            if w.len() > 3 {
                s.push_str(&format!(" +{}", w.len() - 3));
            }
            s
        }
    );
    if let Some(ts) = &texs {
        let st = &ts.stats;
        let m = |b: u64| b as f64 / 1048576.0;
        s.push_str(&format!(
            "texture pool: resident {:.0} MiB, committed {:.0} (peak {:.0}), plan {:.0} of {:.0} wanted | {} textures, {} loading, {} outstanding\n",
            m(st.resident_bytes),
            m(st.committed_bytes),
            m(st.peak_committed_bytes),
            m(st.plan_bytes),
            m(st.want_bytes),
            st.textures,
            st.loads_in_flight,
            st.outstanding
        ));
    }
    // Nearest regions first; what fits on screen.
    const MAX_ROWS: usize = 22;
    let mut rows: Vec<&RegionState> = stream.regions.iter().collect();
    rows.sort_by(|a, b| (!a.always).cmp(&!b.always).then(a.dist.total_cmp(&b.dist)));
    let hidden = rows.len().saturating_sub(MAX_ROWS);
    for r in rows.into_iter().take(MAX_ROWS) {
        let mut tl = vec![];
        for k in [TierKind::Detail, TierKind::Proxy] {
            if let Some(t) = tiers.get(&TierKey { region: r.key.clone(), tier: k }) {
                tl.push(format!(
                    "{}:{:?} {}e{}",
                    k.name(),
                    t.phase,
                    t.entities,
                    if t.bodies > 0 || t.wants_collision() { format!(" {}b {:?}", t.bodies, t.collision) } else { String::new() }
                ));
            }
        }
        s.push_str(&format!(
            "{:<28} {:<11} {:>7} want {:<6}{} {}\n",
            r.key,
            r.kind,
            if r.dist.is_finite() { format!("{:.0} m", r.dist) } else { "-".into() },
            r.want.map_or("none", TierKind::name),
            if r.budget_ok { String::new() } else { format!(" (budget: +{:.0} MiB)", r.budget_mib) },
            tl.join(" | ")
        ));
    }
    if hidden > 0 {
        let loaded = tiers.iter().count();
        s.push_str(&format!("(+{hidden} farther regions; {loaded} tiers active)\n"));
    }
    if t.0 != s {
        t.0 = s;
    }
}

// ---------------------------------------------------------------------------
// AutoPath (test driver for `openhl level --world --autopath ...`)
// ---------------------------------------------------------------------------

/// Flies the first 3D camera along `points` at `speed` m/s once the world is
/// ready, screenshots every `shot_every` s (and at the end), logs, prints a
/// summary and exits.
#[derive(Resource, Clone, Debug)]
pub struct AutoPath {
    pub points: Vec<Vec3>,
    pub speed: f32,
    pub shot_every: Option<f32>,
    /// Screenshot base (`<stem>_NN.png` next to it).
    pub shots: Option<PathBuf>,
    /// Fixed look-at point; default: along the path, pitched 12Â° down.
    pub look: Option<Vec3>,
    /// Seconds to hover at the end (let pending transitions finish) before exiting.
    pub linger: f32,
}

impl AutoPath {
    /// `x,y,z;x,y,z;...`
    pub fn parse_points(s: &str) -> anyhow::Result<Vec<Vec3>> {
        let mut out = vec![];
        for p in s.split(';').filter(|p| !p.trim().is_empty()) {
            let v: Vec<f32> = p.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().context("autopath point")?;
            if v.len() != 3 {
                bail!("autopath point `{p}` is not x,y,z");
            }
            out.push(Vec3::new(v[0], v[1], v[2]));
        }
        if out.len() < 2 {
            bail!("autopath needs at least two points");
        }
        Ok(out)
    }
}

#[derive(Resource, Default)]
struct PathRun {
    started: Option<f32>,
    waited_from: Option<f32>,
    next_shot: f32,
    shot_n: usize,
    shots_pending: usize,
    next_log: f32,
    finished_at: Option<f32>,
    end_shot: bool,
    exit_sent: bool,
}

pub fn add_autopath(app: &mut App, path: AutoPath) {
    app.insert_resource(path).init_resource::<PathRun>().add_systems(PostUpdate, drive_autopath.before(bevy::transform::TransformSystems::Propagate));
}

fn shoot(commands: &mut Commands, run: &mut PathRun, base: &Path, label: &str) {
    let stem = base.file_stem().map_or_else(|| "path".into(), |s| s.to_string_lossy().into_owned());
    let path = base.with_file_name(format!("{stem}_{:02}_{label}.png", run.shot_n));
    run.shot_n += 1;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    info!("autopath screenshot -> {}", path.display());
    run.shots_pending += 1;
    crate::shot::request(commands, path, |w| {
        let mut run = w.resource_mut::<PathRun>();
        run.shots_pending = run.shots_pending.saturating_sub(1);
    });
}

fn drive_autopath(
    mut commands: Commands,
    path: Res<AutoPath>,
    mut run: ResMut<PathRun>,
    state: Res<LevelState>,
    stream: Option<Res<WorldStream>>,
    tiers: Res<Tiers>,
    progress: Res<hlmaterial::Progress>,
    mut fs: ResMut<FrameStats>,
    time: Res<Time<Real>>,
    mut cam: Query<&mut Transform, With<Camera3d>>,
    mut exit: MessageWriter<AppExit>,
    texs: Option<Res<crate::texstream::TexStream>>,
    tex_settings: Option<Res<crate::texstream::TexStreamSettings>>,
    mut perf: Option<ResMut<crate::perf::PerfStats>>,
) {
    let now = time.elapsed_secs();
    let Ok(mut tf) = cam.single_mut() else { return };
    let total: f32 = path.points.windows(2).map(|w| w[0].distance(w[1])).sum();
    let pose = |d: f32| -> (Vec3, Vec3) {
        let mut left = d.clamp(0.0, total);
        for w in path.points.windows(2) {
            let l = w[0].distance(w[1]);
            if left <= l || l == 0.0 {
                let dir = (w[1] - w[0]).normalize_or(Vec3::NEG_Z);
                return (w[0] + dir * left.min(l), dir);
            }
            left -= l;
        }
        let n = path.points.len();
        (path.points[n - 1], (path.points[n - 1] - path.points[n - 2]).normalize_or(Vec3::NEG_Z))
    };
    let aim = |tf: &mut Transform, pos: Vec3, dir: Vec3| {
        tf.translation = pos;
        let target = match path.look {
            Some(l) => l,
            None => {
                let flat = Vec3::new(dir.x, 0.0, dir.z).normalize_or(Vec3::NEG_Z);
                pos + flat + Vec3::NEG_Y * 0.21
            }
        };
        tf.look_at(target, Vec3::Y);
    };
    let Some(start) = run.started else {
        // Hold at the start of the path until the world and its textures settle.
        let (p0, d0) = pose(0.0);
        aim(&mut tf, p0, d0);
        if state.phase == LevelPhase::Failed {
            error!("autopath: world failed");
            exit.write(AppExit::error());
            run.started = Some(now);
            run.exit_sent = true;
            return;
        }
        if state.phase != LevelPhase::Ready {
            return;
        }
        let from = *run.waited_from.get_or_insert(now);
        let settled = progress.pending == 0 && !tiers.busy() && now - progress.last_change > 0.5;
        if !(settled || now - from > 60.0) {
            return;
        }
        // `OPENHL_AUTOPATH_WAIT_PIPELINES=1` (test runs, RC36): also wait like the play loading
        // screen does on a cold cache, for pipelines compiling and the warm-up's backlog (up to
        // 90 s, the loading screen's COLD_PIPELINES_TIMEOUT_S).
        if std::env::var("OPENHL_AUTOPATH_WAIT_PIPELINES").is_ok_and(|v| v == "1")
            && (bevy::render::render_resource::openhl_pipelines::WAITING.load(std::sync::atomic::Ordering::Relaxed) > 0 || crate::render::warmup::backlog() > 0)
            && now - from < 90.0
        {
            return;
        }
        info!(
            "autopath: start ({:.0} m at {:.1} m/s) after waiting {:.1} s for the start set to settle{}",
            total,
            path.speed,
            now - from,
            if settled { "" } else { " (not settled)" }
        );
        run.started = Some(now);
        run.next_shot = 0.0;
        run.next_log = now;
        fs.reset();
        if let Some(p) = perf.as_deref_mut() {
            p.reset();
        }
        if let Some(b) = &path.shots {
            shoot(&mut commands, &mut run, b, "start");
        }
        return;
    };
    if run.exit_sent {
        return;
    }
    let el = now - start;
    let d = el * path.speed;
    let (pos, dir) = pose(d);
    aim(&mut tf, pos, dir);
    if now >= run.next_log {
        run.next_log = now + 1.0;
        let tiers_s = stream.as_ref().map_or(String::new(), |s| {
            s.regions
                .iter()
                .filter(|r| !r.always)
                .map(|r| {
                    let shown: Vec<&str> = [TierKind::Detail, TierKind::Proxy]
                        .into_iter()
                        .filter(|k| tiers.get(&TierKey { region: r.key.clone(), tier: *k }).is_some_and(|t| t.is_ready()))
                        .map(|k| &k.name()[..1])
                        .collect();
                    format!("{}={}", r.key, if shown.is_empty() { "-".into() } else { shown.join("+") })
                })
                .collect::<Vec<_>>()
                .join(" ")
        });
        info!(
            "autopath t={el:5.1}s pos=({:.0},{:.0},{:.0}) worst1s={:.1}ms entities={} bodies={} | {tiers_s}",
            pos.x,
            pos.y,
            pos.z,
            fs.worst_since(now, 1.0),
            state.stats.render_entities,
            state.stats.bodies
        );
    }
    if let (Some(every), Some(b)) = (path.shot_every, &path.shots)
        && el >= run.next_shot + every
        && d < total
    {
        run.next_shot += every;
        shoot(&mut commands, &mut run, b, &format!("t{:03}", el.round() as i32));
    }
    if d < total {
        return;
    }
    let fin = *run.finished_at.get_or_insert_with(|| {
        info!("autopath: end of path at t={el:.1}s; lingering {:.1} s", path.linger);
        now
    });
    if now - fin < path.linger {
        return;
    }
    if let Some(b) = &path.shots
        && !run.end_shot
    {
        run.end_shot = true;
        shoot(&mut commands, &mut run, b, "end");
        return;
    }
    if run.shots_pending > 0 && now - fin < path.linger + 30.0 {
        return;
    }
    info!("AUTOPATH SUMMARY");
    info!("  path          : {:.0} m in {:.1} s", total, el);
    info!("  frame times   : {}", fs.summary());
    if let Some(p) = &perf {
        for l in p.summary() {
            info!("  perf          : {l}");
        }
    }
    if let (Some(t), Some(ts)) = (&texs, &tex_settings) {
        info!("  textures      : {}", crate::texstream::summary(&t.stats, ts));
    }
    if let Some(s) = &stream {
        // Where the live entities are at the end (by region kind + tier, then the largest tiers).
        let kind: HashMap<&str, &str> = s.regions.iter().map(|r| (r.key.as_str(), r.kind.as_str())).collect();
        let mut by_kind: HashMap<String, usize> = HashMap::new();
        let mut top: Vec<(String, usize)> = vec![];
        for t in tiers.iter() {
            let k = format!("{}/{}", kind.get(t.key.region.as_str()).copied().unwrap_or("?"), t.key.tier.name());
            *by_kind.entry(k).or_default() += t.entities;
            top.push((t.key.to_string(), t.entities));
        }
        let mut by_kind: Vec<(String, usize)> = by_kind.into_iter().collect();
        by_kind.sort_by_key(|x| std::cmp::Reverse(x.1));
        top.sort_by_key(|x| std::cmp::Reverse(x.1));
        let fmt = |v: &[(String, usize)]| v.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ");
        info!("  entities      : {} in tiers | {}", by_kind.iter().map(|x| x.1).sum::<usize>(), fmt(&by_kind));
        info!("  largest tiers : {}", fmt(&top[..top.len().min(12)]));
        info!("  initial set   : {:.2} s", s.initial_ready_s.unwrap_or(f32::NAN));
        for (k, from, to, ms) in &s.transitions {
            info!("  transition    : {k} {} -> {} in {ms:.0} ms", from.map_or("none", TierKind::name), to.map_or("none", TierKind::name));
        }
    }
    run.exit_sent = true;
    exit.write(AppExit::Success);
}

#[cfg(test)]
mod covered_budget_tests {
    use super::*;

    /// Behind a curtain with the world camera off the dark budgets apply; with it on (or the dark
    /// ones switched off with 0) the covered ones do.
    #[test]
    fn dark_curtain_uses_the_dark_budgets() {
        let mut s = StreamSettings { covered_budget_ms: 14.0, covered_max_entities: 2500, dark_budget_ms: 35.0, dark_max_entities: 6000, ..Default::default() };
        assert_eq!(covered_budgets(&s, false), (14.0, 2500));
        assert_eq!(covered_budgets(&s, true), (35.0, 6000));
        s.dark_budget_ms = 0.0;
        assert_eq!(covered_budgets(&s, true), (14.0, 2500));
        // Never below the covered ones.
        s.dark_budget_ms = 5.0;
        s.dark_max_entities = 100;
        assert_eq!(covered_budgets(&s, true), (14.0, 2500));
    }
}

#[cfg(test)]
mod initial_set_tests {
    use super::*;

    /// A fresh install's far proxies (not converted yet) stream in after the initial set; converted
    /// ones, near ones and near detail hold it as before; far detail with a proxy never did. The disk
    /// is asked only about far proxies.
    #[test]
    fn cold_far_proxies_do_not_hold_the_first_load() {
        let never = || -> bool { panic!("only a far proxy asks the disk") };
        assert!(holds_initial(false, TierKind::Detail, true, false, never));
        assert!(!holds_initial(true, TierKind::Detail, true, false, never));
        assert!(holds_initial(true, TierKind::Detail, false, false, never), "no proxy to stand in");
        assert!(holds_initial(false, TierKind::Proxy, true, false, never));
        assert!(!holds_initial(true, TierKind::Proxy, true, false, || true), "far and not converted");
        assert!(holds_initial(true, TierKind::Proxy, true, false, || false), "far and converted: no pop-in");
        assert!(holds_initial(true, TierKind::Proxy, true, true, never), "OPENHL_INITIAL_COLD_FAR=1");
    }

    /// Play waits for what stands within the horizon distance, not for every proxy and far-foliage
    /// tile HL would draw: those load behind it. The always-loaded levels hold it wherever they are.
    #[test]
    fn tiers_past_the_horizon_stream_in_behind_the_initial_set() {
        assert!(!beyond_horizon(999.0, false, 1000.0));
        assert!(beyond_horizon(1001.0, false, 1000.0));
        assert!(!beyond_horizon(3500.0, true, 1000.0), "always loaded");
        assert!(!beyond_horizon(3500.0, false, 0.0), "OPENHL_INITIAL_HORIZON_M=0: the 1.0.8 rule");
        assert_eq!(INITIAL_HORIZON_M, 1000.0);
    }

    /// The summary line's split: each tier's milestones become phase durations, averaged per tier;
    /// a milestone a tier never passed costs nothing, and the slowest tier is named.
    #[test]
    fn the_load_split_averages_each_phase_per_tier() {
        use crate::world::tier::TierTiming;
        let near = TierTiming { queued_ms: 2000.0, parse_ms: 3000.0, assets_ms: 7000.0, prepared_ms: 7500.0, spawned_ms: 9500.0, ready_ms: 9500.0, collision_ms: 10500.0, ..Default::default() };
        let proxy = TierTiming { queued_ms: 4000.0, parse_ms: 4200.0, assets_ms: 4200.0, prepared_ms: 4200.0, spawned_ms: 6200.0, ready_ms: 6200.0, ..Default::default() };
        let failed = TierTiming { queued_ms: 600.0, ..Default::default() };
        let split = LoadSplit::of([("a/detail".to_owned(), TierKind::Detail, &near, 900), ("b/proxy".to_owned(), TierKind::Proxy, &proxy, 2), ("c/proxy".to_owned(), TierKind::Proxy, &failed, 0)].into_iter());
        assert_eq!((split.detail, split.proxies, split.entities), (1, 2, 902));
        let want = [2.2, 0.4, 4.0 / 3.0, 0.5 / 3.0, 4.0 / 3.0, 1.0 / 3.0];
        for (got, want) in split.mean_s.iter().zip(want) {
            assert!((got - want).abs() < 1e-4, "{:?}", split.mean_s);
        }
        assert_eq!(split.slowest, Some(("a/detail".to_owned(), 10.5)));
        let line = split.line(10, 1234.0, 500, 20.0, PipelineLoad { compiled: 7, slow: 2, total_s: 3.5, longest_s: 2.0, waiting: 4 }, 9);
        assert!(line.starts_with("3 tiers held it (1 detail, 2 proxies, 902 entities), 7 more stream in behind | mean per tier: queued 2.20 s, parse 0.40, glbs 1.33, prepare 0.17, spawn 1.33, layers + colliders 0.33 | slowest a/detail 10.5 s"), "{line}");
        assert!(line.ends_with("main thread: 1234 ms of tier work over 500 frames (mean frame 40.0 ms) | pipelines: 7 compiled (2 slow, 3.5 s summed, longest 2.0 s), 4 waiting | 9 texture / material jobs pending"), "{line}");
        assert_eq!(LoadSplit::of(std::iter::empty()).mean_s, [0.0; 6]);
    }
}

#[cfg(test)]
mod interior_far_tests {
    use super::*;

    #[test]
    fn enters_after_the_hold_and_leaves_quickly() {
        let mut st = InteriorFarState::default();
        assert!(!st.update(true, 0.0));
        assert!(!st.update(true, 3.0));
        assert!(st.update(true, 4.1));
        // A brief outdoor blip (under the exit hold) keeps it on.
        assert!(st.update(false, 5.0));
        assert!(st.update(true, 5.2));
        assert!(st.update(false, 6.0));
        assert!(st.update(false, 6.0 + interior_exit_s() - 0.1));
        assert!(!st.update(false, 6.1 + interior_exit_s()));
    }

    /// render-132 run1: a region at ~150 m must not flip detail <-> proxy every pass; it drops past
    /// the far distance and returns only inside 80 % of it, and an unknown box keeps its state.
    #[test]
    fn shed_verdict_has_a_return_band() {
        assert!(!shed_far_now(false, Some(149.0), 150.0));
        assert!(shed_far_now(false, Some(151.0), 150.0));
        // Dropped: 125 m is still "far" (inside the band), 119 m brings it back.
        assert!(shed_far_now(true, Some(125.0), 150.0));
        assert!(shed_far_now(true, Some(149.0), 150.0));
        assert!(!shed_far_now(true, Some(119.0), 150.0));
        // No box known: keep whatever it is.
        assert!(shed_far_now(true, None, 150.0));
        assert!(!shed_far_now(false, None, 150.0));
    }

    /// render-132: the VRAM shed's request goes through the same hysteresis as indoors, and the
    /// two reasons hand over without a gap (indoors ends while the shed is still on = stays on).
    #[test]
    fn vram_shed_uses_the_same_hysteresis() {
        let mut st = InteriorFarState::default();
        assert!(!st.update_for(true, "graphics memory", 0.0));
        assert!(st.update_for(true, "graphics memory", 4.1));
        st.dropped.insert("ol_hn_aw".into());
        // Still wanted (now for the indoor reason): on, nothing released back.
        assert!(st.update(true, 10.0));
        assert_eq!(st.dropped.len(), 1);
        // Neither reason: off after the short exit hold, the dropped set cleared.
        assert!(st.update_for(false, "", 20.0));
        assert!(!st.update_for(false, "", 20.1 + interior_exit_s()));
        assert!(st.dropped.is_empty());
    }
}

#[cfg(test)]
mod pass_rate_tests {
    use super::*;

    /// Passes per second of the periodic clock at a steady frame time (the triggers aside).
    fn passes(dt: f32) -> u32 {
        let (mut since, mut frames, mut n) = (f32::INFINITY, 0u32, 0);
        for _ in 0..(10.0 / dt).round() as u32 {
            frames += 1;
            if periodic_pass_due(since, frames) {
                n += 1;
                since = 0.0;
                frames = 0;
            }
            since += dt;
        }
        n / 10
    }

    #[test]
    fn periodic_pass_never_on_consecutive_frames() {
        // 60 fps: every third frame (20 Hz) as before.
        assert_eq!(passes(1.0 / 60.0), 20);
        // 22 fps: every other frame (was most frames).
        assert_eq!(passes(1.0 / 22.0), 11);
        // A hitch frame does not make the next one pass too.
        assert!(periodic_pass_due(0.2, 2) && !periodic_pass_due(0.2, 1));
        // The first pass is never held.
        assert!(periodic_pass_due(f32::INFINITY, 1));
    }
}

#[cfg(test)]
mod lod_exit_hold_tests {
    use super::*;

    /// rc175-lod: downgrades wait for the hold without a break; upgrades, forced drops and a zero hold do not.
    #[test]
    fn downgrades_wait_and_upgrades_do_not() {
        let (d, p) = (Some(TierKind::Detail), Some(TierKind::Proxy));
        // An upgrade applies at once and clears a pending downgrade.
        assert_eq!(hold_downgrade(p, d, false, Some(1.0), 2.0, 3.0), (d, None));
        assert_eq!(hold_downgrade(None, p, false, None, 2.0, 3.0), (p, None));
        // A downgrade is held, then applies once wanted for the whole hold.
        assert_eq!(hold_downgrade(d, p, false, None, 10.0, 3.0), (d, Some(10.0)));
        assert_eq!(hold_downgrade(d, p, false, Some(10.0), 12.9, 3.0), (d, Some(10.0)));
        assert_eq!(hold_downgrade(d, None, false, Some(10.0), 13.0, 3.0), (None, None));
        // A blip back up in between restarts it (the caller stores the cleared `since`).
        assert_eq!(hold_downgrade(d, d, false, Some(10.0), 11.0, 3.0), (d, None));
        assert_eq!(hold_downgrade(d, p, false, None, 11.5, 3.0), (d, Some(11.5)));
        // Forced (memory, curtain, meals, rooms, shells) and hold 0: at once.
        assert_eq!(hold_downgrade(d, p, true, Some(10.0), 10.1, 3.0), (p, None));
        assert_eq!(hold_downgrade(d, p, false, None, 10.0, 0.0), (p, None));
    }

    /// rc175-lod: the held indoor flag ignores doorway blips shorter than its holds.
    #[test]
    fn held_flag_debounces() {
        let mut f = HeldFlag::default();
        assert!(!f.update(true, 0.0, 4.0, 3.0));
        assert!(!f.update(false, 2.0, 4.0, 3.0));
        assert!(!f.update(true, 3.0, 4.0, 3.0));
        assert!(f.update(true, 7.0, 4.0, 3.0));
        assert!(f.update(false, 8.0, 4.0, 3.0));
        assert!(f.update(true, 9.0, 4.0, 3.0));
        assert!(f.update(false, 10.0, 4.0, 3.0));
        assert!(!f.update(false, 13.0, 4.0, 3.0));
    }
}

#[cfg(test)]
mod load_slot_tests {
    use super::*;
    use crate::hw::memory::Stage;

    /// The load's slots: the tier's value while memory is normal, half once it eases, the play
    /// value from tight on; never under the play value.
    #[test]
    fn load_slots_follow_the_memory_stage() {
        assert_eq!(load_slots(3, 12, Stage::Normal), 12);
        assert_eq!(load_slots(3, 12, Stage::Ease), 6);
        assert_eq!(load_slots(3, 12, Stage::Tight), 3);
        assert_eq!(load_slots(1, 12, Stage::Critical), 1);
        assert_eq!(load_slots(4, 2, Stage::Normal), 4, "never under the play value");
        assert_eq!(load_slots(3, 4, Stage::Ease), 3);
    }

    /// 1.0.10 laptop: a shed stage wrote the play value (3) over the load's 12 and the rest of the
    /// initial set loaded 3 at a time. Now the stage's value is the play value to return to and the
    /// slots follow the stage, back to 12 when memory is normal again; a travel curtain's higher
    /// value is left alone.
    #[test]
    fn foreign_writes_become_the_play_value_and_the_slots_come_back() {
        // LoadWorld: play 3, load 12.
        let mut s = (12, 3);
        assert_eq!(hold_load_slots(&mut s, 12, 12, Stage::Normal), None);
        // Memory eases: `apply_stage` writes 3; the load keeps half its slots.
        assert_eq!(hold_load_slots(&mut s, 3, 12, Stage::Ease), Some(6));
        assert_eq!(s, (6, 3));
        // Tight: the stage's own value stands.
        assert_eq!(hold_load_slots(&mut s, 3, 12, Stage::Tight), None);
        assert_eq!(s, (3, 3));
        // Critical writes 1: the play value is now 1.
        assert_eq!(hold_load_slots(&mut s, 1, 12, Stage::Critical), None);
        assert_eq!(s, (1, 1));
        // Back to normal: `apply_stage` writes the tier's 3, the load gets its 12 again.
        assert_eq!(hold_load_slots(&mut s, 3, 12, Stage::Normal), Some(12));
        assert_eq!(s, (12, 3));
        // A quality change mid-load (`apply_knobs` writes Ultra's 4): kept as the play value.
        assert_eq!(hold_load_slots(&mut s, 4, 12, Stage::Normal), Some(12));
        assert_eq!(s, (12, 4));
        // A curtain's 48: left alone, nothing learned from it.
        assert_eq!(hold_load_slots(&mut s, 48, 12, Stage::Normal), None);
        assert_eq!(s, (12, 4));
    }
}
