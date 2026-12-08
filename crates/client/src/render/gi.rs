//! Baked sky occlusion + one-bounce indirect light → Bevy `IrradianceVolume`s.
//!
//! HL lights its castle with baked/captured probe lighting on top of a real-time
//! sky capture. Without it, the atmosphere's environment light (our sky light)
//! reaches under arcades and into rooms unoccluded. Bevy has no baker, so we
//! bake at load time from the level's own physics colliders plus the exported
//! landscape heights (`gi_terrain.rs`; terrain colliders only exist near the
//! focus):
//!
//! - **Volumes** (≤ 7, non-overlapping: Bevy blends overlapping volumes and keeps
//!   at most 8 per view): a fine one (`FINE_STEP`) within `FINE_HALF_M` of the
//!   player start over the walkable band, extended down to the local terrain;
//!   around it, up to `MAX_HALF_EXTENT_M`, up to six coarse boxes
//!   (`COARSE_STEP`) whose vertical extent follows the terrain under each
//!   (lowest ground − `COARSE_BELOW_M` … highest + `COARSE_ABOVE_M`), so valleys
//!   far below the start are inside a volume;
//! - per voxel, `DIRS` rays over the sphere: avian ray casts + a height-grid
//!   march against the landscape. A miss sees the sky (a CPU sky model
//!   calibrated to the atmosphere + HL's SkyLight 2.1) or, below the horizon,
//!   distant sunlit ground. A hit sees the surface: albedo (castle stone or
//!   grassland) × (sun · N · sun visibility from a second ray/march + a sky
//!   share), i.e. HL's sun bounce;
//! - voxels under the landscape are skipped; they and voxels inside geometry
//!   are replaced by their neighbours (leak control);
//! - projected onto Bevy's ambient-cube basis (±X/±Y/±Z), packed as the
//!   (Rx, 2Ry, 3Rz) Rgba16Float atlas Bevy expects.
//!
//! Inside a volume Bevy uses it *instead of* the environment map's diffuse
//! (specular still comes from the sky map). The bake is time-sliced over frames
//! (parallel per slice) and cached as `gi_bake.bin` next to `level.json`.
//! Foliage has no colliders, so canopies do not occlude. `OPENHL_GI=0` disables it.
//!
//! Colliders only exist near the focus, so areas streamed in later (castle
//! interiors) were baked as open sky; [`refresh_step`] re-bakes the voxels around
//! the camera once their colliders are loaded (`OPENHL_GI_REFRESH=0` disables it).

use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use avian3d::prelude::*;
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    light::{IrradianceVolume, LightProbe},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, ComputeTaskPool, Task, block_on, futures_lite::future},
};

use super::{gi_terrain::HeightGrid, tonemap::f16_bits};
use crate::world::{LevelEntity, LevelPhase, LevelState};

/// Voxel spacing (m) of the fine volume around the start.
const FINE_STEP: Vec3 = Vec3::new(2.0, 2.0, 2.0);
/// Horizontal half extent of the fine volume (m); a multiple of `COARSE_STEP.x`
/// so the ring around it tiles the ±600 m area exactly.
const FINE_HALF_M: f32 = 152.0;
/// Height band above/below the player start that the fine volume covers (m).
const BAND: (f32, f32) = (-10.0, 34.0);
/// How far the fine volume may extend below the band to reach the terrain (m).
const FINE_MAX_DROP_M: f32 = 40.0;
/// Voxel spacing (m) of the coarse terrain-following volumes.
const COARSE_STEP: Vec3 = Vec3::new(8.0, 4.0, 8.0);
const COARSE_BELOW_M: f32 = 8.0;
/// Canopy / cliff headroom above the highest ground of a coarse volume (m).
const COARSE_ABOVE_M: f32 = 40.0;
const COARSE_MAX_LAYERS: f32 = 96.0;
/// Landscape read around the baked area (rays reach this far into it).
const GRID_MARGIN_M: f32 = 300.0;
/// Rays per voxel.
const DIRS: usize = 48;
const MAX_DIST: f32 = 400.0;
/// Zenith sky radiance per unit sun illuminance (calibrated against the
/// atmosphere's environment light with HL's SkyLight intensity 2.1).
pub(crate) const SKY_K: f32 = 0.035 * 2.1;
/// Bounce albedo of HL's castle stone (linear).
const STONE: Vec3 = Vec3::new(0.32, 0.30, 0.27);
/// Bounce albedo of the landscape (HL's grass/earth splat, linear average).
const TERRAIN: Vec3 = Vec3::new(0.15, 0.17, 0.10);
/// Scale on the bounced sun (HL: IndirectLightingIntensity 5 on its probe GI;
/// ours is one bounce without interreflection, so a gentler boost).
const BOUNCE_BOOST: f32 = 1.25;
/// Ambient left on top of the volume (fraction of the level's bounce fill). RC32 "too bright"
/// (research too-bright.md item 6): 0.3 -> 0.2, HL has no uniform ambient at all (its indirect is
/// the probes); `OPENHL_AMBIENT_KEEP=<0..1>` overrides (0.3 = RC31).
const AMBIENT_KEEP: f32 = 0.2;

/// [`AMBIENT_KEEP`] or `OPENHL_AMBIENT_KEEP` (read once).
fn ambient_keep() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_AMBIENT_KEEP").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(AMBIENT_KEEP, |v| v.clamp(0.0, 1.0)))
}

/// The GI bake's share of the uniform fill that is still applied: 1 until a bake or cache load
/// completes for the current level, [`ambient_keep`] from then on, 1 again when the level changes.
/// Castle pass (2026-10-16, research/castle-indoor-exposure.md Q4): the factor used to be a one-shot
/// `*=` on `GlobalAmbientLight` and `AmbientBase`, and `world::spawn_tier_lights` re-inserts both raw
/// whenever the look-owning tier respawns (every world swap back to the Overland), so after a dungeon
/// visit the castle's fill ran 5x (+2.3 stops) with no bake to reduce it again. `render::apply_sky_state`
/// multiplies by this instead. `OPENHL_AMBIENT_KEEP_STATEFUL=0` = the one-shot multiply.
#[derive(Resource, Clone, Copy, Debug)]
pub struct GiAmbientKeep(pub f32);

impl Default for GiAmbientKeep {
    fn default() -> Self {
        GiAmbientKeep(1.0)
    }
}

/// `OPENHL_AMBIENT_KEEP_STATEFUL=0`: the keep factor is a one-shot multiply again (pre castle pass).
pub fn ambient_keep_stateful() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_AMBIENT_KEEP_STATEFUL").is_ok_and(|v| v.trim() == "0"))
}
const FRAME_BUDGET_MS: f32 = 30.0;
/// Horizontal half extent of the baked area around the player start (m).
const MAX_HALF_EXTENT_M: f32 = 600.0;
/// 3: voxels inside HL's pseudo-sun rooms bake without the sun ([`PseudoSunBoxes`]).
const CACHE_VERSION: u32 = 3;

pub struct GiPlugin;

impl Plugin for GiPlugin {
    fn build(&self, app: &mut App) {
        // Only where there is a level and physics (not in the mesh viewer).
        app.init_resource::<GiState>().init_resource::<GiAmbientKeep>().add_systems(
            Update,
            (bake_step, refresh_step)
                .chain()
                .run_if(resource_exists::<LevelState>.and_then(resource_exists::<avian3d::collider_tree::ColliderTrees>)),
        );
        #[cfg(not(target_arch = "wasm32"))]
        app.add_systems(PostUpdate, hide_overland_volumes.before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate));
    }
}

/// An irradiance volume hidden by [`hide_overland_volumes`] (restored on the way back).
#[derive(Component)]
pub struct HiddenInSeparateWorld;

/// `OPENHL_DUNGEON_GI=1`: the Overland's irradiance volumes stay on in a separate world (pre-RC41).
pub fn dungeon_gi() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_GI").is_ok_and(|v| v == "1"))
}

/// Whether the Overland's irradiance volumes (our sky/sun GI bake and HL's Overland probe grids)
/// are drawn: not in a separate world, whose frame overlaps the Overland's near its origin.
pub fn overland_volumes_visible(world: Option<&crate::dungeons::travel::CurrentWorld>, keep: bool) -> bool {
    keep || !super::ppv::areafog::in_separate_world(world)
}

/// RC40 render-152 root cause: a dungeon's frame overlaps the Overland's around its origin, and the
/// Overland's GI volumes (baked for the daylight sky and sun, and refreshed against the dungeon's
/// colliders) lit Cairn_Dungeon_8 / Cav_Dungeon_03 at daylight level: the meter read EV100 ~12-13 in
/// a cave HL clamps to EV100 <= 1.5, i.e. the grey-blue wash. HL's dungeons have no sky light; their
/// indirect is their own lights. Hidden there, restored on return.
#[cfg(not(target_arch = "wasm32"))]
fn hide_overland_volumes(
    mut commands: Commands,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    shown: Query<(Entity, Option<&super::probes::DungeonProbeVolume>), (Or<(With<IrradianceVolume>, (With<LightProbe>, With<bevy::light::EnvironmentMapLight>))>, Without<HiddenInSeparateWorld>, Without<Camera>)>,
    mut hidden: Query<(Entity, &mut Visibility), (With<HiddenInSeparateWorld>, Without<Camera>)>,
    mut vis: Query<&mut Visibility, (Or<(With<IrradianceVolume>, (With<LightProbe>, With<bevy::light::EnvironmentMapLight>))>, Without<HiddenInSeparateWorld>, Without<Camera>)>,
) {
    if overland_volumes_visible(world.as_deref(), dungeon_gi()) {
        for (e, mut v) in &mut hidden {
            *v = Visibility::Inherited;
            commands.entity(e).try_remove::<HiddenInSeparateWorld>();
        }
        return;
    }
    // v3 (azkaban-dark): the current dungeon's own HL probe volumes are its baked indirect light,
    // as in HL; they stay shown (`OPENHL_DUNGEON_PROBES=0`: never spawned).
    let current = match world.as_deref() {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) => Some(k.as_str()),
        _ => None,
    };
    for (e, own) in &shown {
        if own.is_some_and(|d| current.is_some_and(|k| d.0.eq_ignore_ascii_case(k))) {
            continue;
        }
        if let Ok(mut v) = vis.get_mut(e) {
            *v = Visibility::Hidden;
        }
        commands.entity(e).try_insert(HiddenInSeparateWorld);
    }
    // Volumes spawned or rebuilt while hidden (probe blends re-insert theirs) stay hidden.
    for (_, mut v) in &mut hidden {
        if *v != Visibility::Hidden {
            *v = Visibility::Hidden;
        }
    }
}

pub fn enabled() -> bool {
    !std::env::var("OPENHL_GI").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

#[derive(Resource, Default)]
pub struct GiState {
    /// Level dir the current bake/volumes belong to.
    level: Option<PathBuf>,
    ready_frames: u32,
    pending: Option<Pending>,
    /// RC83: the cache being read off the main thread.
    reading: Option<CacheRead>,
    bake: Option<Bake>,
    done: bool,
    /// The spawned volumes (for local refreshes) and the sun they were baked for.
    vols: Vec<(VolSpec, Handle<Image>, Entity)>,
    sun: Option<(Vec3, Vec3)>,
    refresh: Refresh,
    /// Castle pass: a finished level's volumes, sun and refresh state, kept while the player is in
    /// another world (a dungeon) and restored on the way back (see `bake_step`).
    stash: std::collections::HashMap<PathBuf, StashedGi>,
}

/// A level's finished GI, parked while another world is current ([`GiState::stash`]).
struct StashedGi {
    vols: Vec<(VolSpec, Handle<Image>, Entity)>,
    sun: Option<(Vec3, Vec3)>,
    refresh: Refresh,
}

/// Local re-bake around the camera once the streamed geometry there (castle
/// interiors, wings beyond the collider range at load time) has colliders: the
/// load-time bake only saw the colliders that existed then, so rooms streamed in
/// later were baked as open sky and rendered flat and bright.
#[derive(Default)]
struct Refresh {
    /// Centre and collider count of the last refresh.
    last: Option<(Vec3, usize)>,
    /// Collider count changed at (seconds) — wait for streaming to calm down.
    changed_at: Option<(f32, usize)>,
    /// When the last refresh finished (s); refreshes are at least `REFRESH_GAP_S` apart.
    done_at: f32,
    job: Option<RefreshJob>,
}

struct RefreshJob {
    lo: Vec3,
    hi: Vec3,
    /// Per volume: voxel range [a, b) inside the box and the rebaked cubes/validity.
    parts: Vec<RefreshPart>,
    cur: usize,
    next_z: u32,
    /// RC83: the next row of the current slice (see `Bake::next_y`).
    next_y: u32,
    started: Instant,
    /// Diagnostics for the log line: colliders when the job started, rays cast, rays that hit
    /// nothing (the sky, or the voxel sat inside geometry).
    colliders: usize,
    rays: u64,
    nohit: u64,
    /// HL's pseudo-sun regions when the job started ([`PseudoSunBoxes`]).
    pseudo: Arc<PseudoSunBoxes>,
}

/// HL's `IndoorsOnly` global-lighting volumes whose `Dir.Basic.bPseudoLight` makes the sun a
/// direction-only light (`ppv::areafog`: the renderer draws no sun while the camera is inside one).
/// RC42 castle-cast root cause, second part (dcurve run 1): the GI bake and refresh still cast
/// their sun rays from voxels inside those rooms, found the sun through the windows and doorways,
/// and baked sunlit-stone bounce (`ground_radiance`, albedo x 100 klux / pi) into the corridor at
/// the Room of Requirement door: walls at ~300 nits, yellow, fresh `/tp` and after the Room's exit
/// alike (mean RGB 92/74/24 and 75/63/19; meter EV100 10.8), where HL's probes hold L0 0.55 (walls
/// EV100 -2). A voxel inside one of these boxes and under cover (a collider within [`COVER_M`]
/// straight up) bakes with no sun, as HL lights it. `OPENHL_GI_PSEUDO_SUN=0`: as before.
#[derive(Default, Debug)]
pub struct PseudoSunBoxes {
    boxes: Vec<super::ppv::Obb>,
    /// The level's UE origin (cm): Bevy metres -> UE cm for the box test.
    origin: [f32; 3],
}

/// A voxel counts as covered when something is this close (m) straight above it.
const COVER_M: f32 = 60.0;

impl PseudoSunBoxes {
    pub fn from_volumes(d: Option<&super::ppv::areafog::GlData>, origin: [f32; 3]) -> Self {
        if !gi_pseudo_sun() {
            return Self::default();
        }
        let boxes = d
            .map(|d| {
                d.volumes
                    .iter()
                    .filter(|v| v.vol.indoors_outdoors.as_deref() == Some("IndoorsOnly"))
                    .filter(|v| v.ops.iter().any(|o| o.key == "Dir.Basic.bPseudoLight" && matches!(o.value, super::ppv::PpVal::F(x) if x >= 0.5)))
                    .filter_map(|v| v.vol.bounds.clone())
                    .collect()
            })
            .unwrap_or_default();
        Self { boxes, origin }
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    /// Whether Bevy point `p` lies inside one of the boxes.
    pub fn contains(&self, p: Vec3) -> bool {
        if self.boxes.is_empty() {
            return false;
        }
        let o = self.origin;
        let ue = [(p.x * 100.0 + o[0]) as f64, (p.z * 100.0 + o[1]) as f64, (p.y * 100.0 + o[2]) as f64];
        self.boxes.iter().any(|b| super::ppv::obb_distance(b, ue) == 0.0)
    }

    /// Something stable for the bake cache key.
    fn cache_hash(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.boxes.len().hash(&mut h);
        for b in &self.boxes {
            b.center.map(|c| c.round() as i64).hash(&mut h);
            b.half.map(|c| c.round() as i64).hash(&mut h);
        }
        h.finish()
    }
}

/// `OPENHL_GI_PSEUDO_SUN=0`: GI voxels bake the sun inside HL's pseudo-sun rooms too (pre-RC42 castle pass).
fn gi_pseudo_sun() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_GI_PSEUDO_SUN").is_ok_and(|v| v.trim() == "0"))
}

/// The level's UE origin (cm) for [`PseudoSunBoxes`].
fn level_origin(ws: Option<&crate::world::stream::WorldStream>) -> [f32; 3] {
    ws.and_then(|w| w.world.origin_ue_cm.as_deref()).and_then(|o| <[f32; 3]>::try_from(o).ok()).unwrap_or([354430.0, -443246.0, -83000.0])
}

struct RefreshPart {
    vol: usize,
    a: UVec3,
    b: UVec3,
    cubes: Vec<[Vec3; 6]>,
    valid: Vec<bool>,
}

impl RefreshPart {
    fn dims(&self) -> UVec3 {
        self.b - self.a
    }
    fn idx(&self, x: u32, y: u32, z: u32) -> usize {
        let d = self.dims();
        ((z * d.y + y) * d.x + x) as usize
    }
}

/// One irradiance volume: world min corner, voxel spacing, voxel counts.
#[derive(Clone, Copy, Debug, PartialEq)]
struct VolSpec {
    min: Vec3,
    step: Vec3,
    dims: UVec3,
}

impl VolSpec {
    fn new(min: Vec3, max: Vec3, step: Vec3) -> Self {
        Self::anchored(min, max, step, BVec2::FALSE)
    }
    /// Whole voxels covering `[min, max]`; the rounding overhang goes past `max`,
    /// or past `min` on the axes (x, z) flagged in `at_max` (the side facing a
    /// neighbouring volume stays exact).
    fn anchored(mut min: Vec3, max: Vec3, step: Vec3, at_max: BVec2) -> Self {
        let dims = ((max - min) / step - 1e-3).ceil().as_uvec3().max(UVec3::splat(2));
        let size = dims.as_vec3() * step;
        if at_max.x {
            min.x = max.x - size.x;
        }
        if at_max.y {
            min.z = max.z - size.z;
        }
        Self { min, step, dims }
    }
    fn voxels(&self) -> usize {
        (self.dims.x * self.dims.y * self.dims.z) as usize
    }
    fn bytes(&self) -> usize {
        self.voxels() * 6 * 8
    }
}

/// Inputs fixed before the landscape grid is read.
struct Setup {
    dir: PathBuf,
    key: u64,
    sun_to: Vec3,
    sun_e: Vec3,
    lo: Vec2,
    hi: Vec2,
    c: Vec2,
    base: f32,
    top_cap: f32,
    /// HL's pseudo-sun regions ([`PseudoSunBoxes`]) at bake time.
    pseudo: Arc<PseudoSunBoxes>,
}

struct Pending {
    setup: Setup,
    started: Instant,
    task: Task<Option<HeightGrid>>,
}

struct Vol {
    spec: VolSpec,
    cubes: Vec<[Vec3; 6]>,
    valid: Vec<bool>,
}

impl Vol {
    fn idx(&self, x: u32, y: u32, z: u32) -> usize {
        let d = self.spec.dims;
        ((z * d.y + y) * d.x + x) as usize
    }
}

struct Bake {
    setup: Setup,
    terrain: Option<Arc<HeightGrid>>,
    dirs: Vec<Vec3>,
    vols: Vec<Vol>,
    cur: usize,
    next_z: u32,
    /// RC83: the next row of the current slice (a slice is baked in waves of rows, so one step
    /// never overruns the frame's budget by a whole slice: 60-110 ms frames under the menus).
    next_y: u32,
    started: Instant,
    rays: u64,
    skipped: u64,
}

/// RC83: the launcher's per-frame cap on the bake while the menus are up (`launcher::frontend::menu_budget`
/// inserts it; the loading screen and the game use the tier's `gi_bake_ms`).
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct GiMenuBudget(pub f32);

/// RC83: `OPENHL_GI_ROW_WAVES=0`: a whole slice per step (RC69).
fn row_waves() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_GI_ROW_WAVES"))
}

/// RC83: `OPENHL_GI_ASYNC_CACHE=0`: the cache is read and written on the main thread (RC69).
fn async_cache() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_GI_ASYNC_CACHE"))
}

/// Units (rows, or row chunks) of one slice baked together: one per compute thread.
fn wave_rows(units: u32) -> u32 {
    if !row_waves() {
        return units;
    }
    (ComputeTaskPool::get().thread_num() as u32).clamp(1, units.max(1))
}

/// RC83: voxels per bake task along x (a whole row took ~40 ms: 152 voxels x 48 rays).
const CHUNK_X: u32 = 16;

/// Chunk `c` of a slice `dims_x` wide in chunks `cw` wide: (row, x range).
fn chunk_of(c: u32, cw: u32, dims_x: u32) -> (u32, u32, u32) {
    let per_row = dims_x.div_ceil(cw);
    let (y, x0) = (c / per_row, (c % per_row) * cw);
    (y, x0, (x0 + cw).min(dims_x))
}

/// The bake's task width for a volume `dims_x` wide (the whole row without waves).
fn chunk_x(dims_x: u32) -> u32 {
    if row_waves() { CHUNK_X.min(dims_x.max(1)) } else { dims_x.max(1) }
}

/// RC83: the cache is read on a worker (106 MB took the main thread ~0.1-0.3 s) and written on one.
struct CacheRead {
    setup: Setup,
    task: Task<Option<CachedVols>>,
}

/// A cache file's volumes and their texels.
type CachedVols = Vec<(VolSpec, Vec<u8>)>;

fn fibonacci_dirs(n: usize) -> Vec<Vec3> {
    let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
    (0..n)
        .map(|i| {
            let y = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
            let r = (1.0 - y * y).max(0.0).sqrt();
            let a = golden * i as f32;
            Vec3::new(r * a.cos(), y, r * a.sin())
        })
        .collect()
}

/// Sky radiance seen along `d` (unoccluded), scene units.
fn sky_radiance(d: Vec3, sun_to: Vec3, sun_e: Vec3) -> Vec3 {
    let lz = SKY_K * sun_e.max_element();
    if d.y > 0.0 {
        let t = 1.0 - d.y;
        let zenith = Vec3::new(0.50, 0.66, 1.0);
        let horizon = Vec3::new(0.86, 0.90, 1.0);
        // Brighter, whiter towards the horizon and around the sun (Mie aureole).
        let aureole = 1.0 + 1.5 * d.dot(sun_to).max(0.0).powi(8);
        zenith.lerp(horizon, t * t) * lz * (1.0 + 2.0 * t.powi(4)) * aureole
    } else {
        // Distant sunlit ground below the horizon (valley, lake shore).
        ground_radiance(Vec3::Y, 1.0, STONE, sun_to, sun_e) * 0.8
    }
}

/// Radiance leaving a surface of `albedo` with normal `n`, sun visibility `vis`.
fn ground_radiance(n: Vec3, vis: f32, albedo: Vec3, sun_to: Vec3, sun_e: Vec3) -> Vec3 {
    let e_sun = sun_e * n.dot(sun_to).max(0.0) * vis * BOUNCE_BOOST;
    // Sky irradiance on the surface: ~π·L_z·1.5 when facing up, less when facing sideways.
    let lz = SKY_K * sun_e.max_element();
    let e_sky = Vec3::new(0.62, 0.74, 1.0) * lz * std::f32::consts::PI * 1.5 * (0.35 + 0.65 * (0.5 + 0.5 * n.y));
    albedo / std::f32::consts::PI * (e_sun + e_sky)
}

/// The volumes for a baked area `[lo, hi]` (world XZ) around `c`: a fine box
/// near the start plus up to six coarse boxes following the terrain.
fn plan(lo: Vec2, hi: Vec2, c: Vec2, base: f32, top_cap: f32, grid: Option<&HeightGrid>) -> Vec<VolSpec> {
    let range = |a: Vec2, b: Vec2| grid.and_then(|g| g.range(a, b));
    let (flo, fhi) = (lo.max(c - FINE_HALF_M), hi.min(c + FINE_HALF_M));
    let mut out = vec![];
    if flo.x < fhi.x && flo.y < fhi.y {
        let mut bottom = base + BAND.0;
        if let Some((tmin, _)) = range(flo, fhi) {
            bottom = bottom.min(tmin - 4.0).max(base + BAND.0 - FINE_MAX_DROP_M);
        }
        let top = (base + BAND.1).min(top_cap).max(bottom + 2.0 * FINE_STEP.y);
        out.push(VolSpec::new(Vec3::new(flo.x, bottom, flo.y), Vec3::new(fhi.x, top, fhi.y), FINE_STEP));
    }
    // Ring around the fine box: north/south strips (split at the start) and east/west.
    // Each box is anchored on the side facing its neighbours (see `VolSpec::anchored`).
    let mut boxes = vec![];
    for (z0, z1, south) in [(fhi.y, hi.y, false), (lo.y, flo.y, true)] {
        if c.x > lo.x && c.x < hi.x {
            boxes.push((Vec2::new(lo.x, z0), Vec2::new(c.x, z1), BVec2::new(true, south)));
            boxes.push((Vec2::new(c.x, z0), Vec2::new(hi.x, z1), BVec2::new(false, south)));
        } else {
            boxes.push((Vec2::new(lo.x, z0), Vec2::new(hi.x, z1), BVec2::new(false, south)));
        }
    }
    boxes.push((Vec2::new(lo.x, flo.y), Vec2::new(flo.x, fhi.y), BVec2::new(true, false)));
    boxes.push((Vec2::new(fhi.x, flo.y), Vec2::new(hi.x, fhi.y), BVec2::FALSE));
    for (a, b, at_max) in boxes {
        if b.x - a.x < COARSE_STEP.x || b.y - a.y < COARSE_STEP.z {
            continue;
        }
        let (bottom, top) = match range(a, b) {
            Some((tmin, tmax)) => (tmin - COARSE_BELOW_M, (tmax + COARSE_ABOVE_M).max(base + BAND.1)),
            None => (base + BAND.0, base + BAND.1),
        };
        let top = top.min(bottom + COARSE_MAX_LAYERS * COARSE_STEP.y);
        out.push(VolSpec::anchored(Vec3::new(a.x, bottom, a.y), Vec3::new(b.x, top, b.y), COARSE_STEP, at_max));
    }
    out
}

fn bake_step(
    mut commands: Commands,
    mut gi: ResMut<GiState>,
    state: Res<LevelState>,
    spatial: SpatialQuery,
    suns: Query<(&DirectionalLight, &GlobalTransform)>,
    reference: Option<Res<super::SunReference>>,
    mut images: ResMut<Assets<Image>>,
    mut ambient: ResMut<GlobalAmbientLight>,
    mut ambient_base: Option<ResMut<super::AmbientBase>>,
    mut keep: ResMut<GiAmbientKeep>,
    // Hardware scaling (crate::hw): the tier's main-thread budget for the bake (High = FRAME_BUDGET_MS).
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    gl: Option<Res<super::ppv::areafog::GlVolumes>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    menu: Option<Res<GiMenuBudget>>,
) {
    if !enabled() {
        return;
    }
    let tier_ms = knobs.as_deref().map_or(FRAME_BUDGET_MS, |k| k.0.gi_bake_ms);
    let frame_budget_ms = menu.as_deref().map_or(tier_ms, |m| m.0.min(tier_ms));
    // New / unloaded level → reset.
    if state.phase != LevelPhase::Ready || state.dir != gi.level {
        if state.dir != gi.level {
            // Castle pass: a finished level's volumes (they carry no `TierMember`, so a world swap
            // leaves them; `hide_overland_volumes` hides them in a separate world) stay owned: its
            // state is parked under its dir and restored when the player comes back, with the keep
            // factor, since no bake or cache load runs after a return (transitdraw run 7: no
            // `render::gi` line after the Room of Requirement's exit; the keep stayed 1 and the
            // castle's fill ran 5x). `OPENHL_AMBIENT_KEEP_STATEFUL=0`: the reset alone, as before.
            if ambient_keep_stateful() {
                let want_keep = switch_level(&mut gi, state.dir.clone());
                if keep.0 != want_keep {
                    keep.0 = want_keep;
                }
            } else {
                *gi = GiState { level: state.dir.clone(), ..default() };
            }
        }
        return;
    }
    if gi.done {
        return;
    }
    // Let colliders reach the spatial query trees.
    gi.ready_frames += 1;
    if gi.ready_frames < 3 {
        return;
    }
    let Some(dir) = state.dir.clone() else { return };
    // RC83: a cache read in flight: its volumes, or (no cache / another key) the bake.
    if let Some(r) = gi.reading.as_mut() {
        let Some(got) = block_on(future::poll_once(&mut r.task)) else { return };
        let r = gi.reading.take().expect("reading");
        match got {
            Some(vols) => {
                let mb = vols.iter().map(|(s, _)| s.bytes()).sum::<usize>() as f32 / 1048576.0;
                info!("render: GI volumes from cache ({} volumes, {mb:.0} MB)", vols.len());
                for (spec, data) in vols {
                    let (h, e) = spawn_volume(&mut commands, &mut images, data, spec);
                    gi.vols.push((spec, h, e));
                }
                gi.sun = Some((r.setup.sun_to, r.setup.sun_e));
                apply_ambient_keep(&mut keep, &mut ambient, ambient_base.as_deref_mut());
                gi.done = true;
            }
            None => {
                // Read the landscape off the main thread, then plan and bake.
                let (glo, ghi) = (r.setup.lo - GRID_MARGIN_M, r.setup.hi + GRID_MARGIN_M);
                let paths: Vec<PathBuf> = super::gi_terrain::layer_files(&r.setup.dir).into_iter().map(|f| f.0).collect();
                let task = AsyncComputeTaskPool::get().spawn(async move { HeightGrid::build(&paths, glo, ghi) });
                gi.pending = Some(Pending { setup: r.setup, started: Instant::now(), task });
            }
        }
        return;
    }
    if gi.bake.is_none() && gi.pending.is_none() {
        // With the day/night cycle driving the sun, bake for the level's authored sun
        // (SunReference) so the bake and its cache don't depend on the time of day; the
        // cycle scales the volumes' intensity instead (render::SkyState::ambient).
        let (sun_to, sun_e) = match reference.as_deref() {
            Some(r) => (r.to_sun, r.e),
            None => {
                let Some((sun, sun_tf)) = suns.iter().filter(|(l, _)| l.illuminance > 0.0).max_by(|a, b| a.0.illuminance.total_cmp(&b.0.illuminance))
                else {
                    gi.done = true;
                    return;
                };
                (-*sun_tf.forward(), Vec3::from_slice(&sun.color.to_linear().to_f32_array()[..3]) * sun.illuminance)
            }
        };
        let Some((lo, hi)) = state.bounds else {
            gi.done = true;
            return;
        };
        let base = state.player_start.map_or(lo.y.max(-5.0), |(p, _)| p.y);
        // The baked area stays around the start (the castle): the streamed world's bounds
        // span kilometres of Overland, and the atlases cost VRAM per voxel
        // (docs/design/performance.md).
        let c = state.player_start.map_or((lo + hi) * 0.5, |(p, _)| p);
        let (lo, hi) = (lo.max(c - Vec3::splat(MAX_HALF_EXTENT_M)), hi.min(c + Vec3::splat(MAX_HALF_EXTENT_M)));
        let files = super::gi_terrain::layer_files(&dir);
        let pseudo = Arc::new(PseudoSunBoxes::from_volumes(gl.as_deref().and_then(|g| g.0.as_deref()), level_origin(ws.as_deref())));
        let setup = Setup {
            key: cache_key(&dir, &files, lo, hi, c, sun_to, sun_e, &pseudo),
            dir: dir.clone(),
            sun_to,
            sun_e,
            lo: lo.xz(),
            hi: hi.xz(),
            c: c.xz(),
            base,
            top_cap: hi.y + 1.0,
            pseudo,
        };
        if async_cache() {
            let (d, key) = (dir.clone(), setup.key);
            let task = AsyncComputeTaskPool::get().spawn(async move { load_cache(&d, key) });
            gi.reading = Some(CacheRead { setup, task });
            return;
        }
        if let Some(vols) = load_cache(&dir, setup.key) {
            let mb = vols.iter().map(|(s, _)| s.bytes()).sum::<usize>() as f32 / 1048576.0;
            info!("render: GI volumes from cache ({} volumes, {mb:.0} MB)", vols.len());
            for (spec, data) in vols {
                let (h, e) = spawn_volume(&mut commands, &mut images, data, spec);
                gi.vols.push((spec, h, e));
            }
            gi.sun = Some((sun_to, sun_e));
            apply_ambient_keep(&mut keep, &mut ambient, ambient_base.as_deref_mut());
            gi.done = true;
            return;
        }
        // Read the landscape off the main thread, then plan and bake.
        let (glo, ghi) = (setup.lo - GRID_MARGIN_M, setup.hi + GRID_MARGIN_M);
        let paths: Vec<PathBuf> = files.into_iter().map(|f| f.0).collect();
        let task = AsyncComputeTaskPool::get().spawn(async move { HeightGrid::build(&paths, glo, ghi) });
        gi.pending = Some(Pending { setup, started: Instant::now(), task });
        return;
    }
    if let Some(p) = gi.pending.as_mut() {
        let Some(grid) = block_on(future::poll_once(&mut p.task)) else { return };
        let p = gi.pending.take().expect("pending");
        let s = &p.setup;
        let specs = plan(s.lo, s.hi, s.c, s.base, s.top_cap, grid.as_ref());
        let voxels: usize = specs.iter().map(VolSpec::voxels).sum();
        let mb = specs.iter().map(VolSpec::bytes).sum::<usize>() as f32 / 1048576.0;
        info!(
            "render: GI terrain grid: {} landscape components in {:.1} s",
            grid.as_ref().map_or(0, |g| g.components),
            p.started.elapsed().as_secs_f32()
        );
        for v in &specs {
            info!("render: GI volume {}x{}x{} at {:?} step {:?} ({:.0} m tall)", v.dims.x, v.dims.y, v.dims.z, v.min, v.step, v.dims.y as f32 * v.step.y);
        }
        info!("render: baking GI: {} volumes, {voxels} voxels, {mb:.0} MB, {DIRS} rays each", specs.len());
        gi.bake = Some(Bake {
            setup: p.setup,
            terrain: grid.map(Arc::new),
            dirs: fibonacci_dirs(DIRS),
            vols: specs.into_iter().map(|spec| Vol { spec, cubes: vec![[Vec3::ZERO; 6]; spec.voxels()], valid: vec![false; spec.voxels()] }).collect(),
            cur: 0,
            next_z: 0,
            next_y: 0,
            started: Instant::now(),
            rays: 0,
            skipped: 0,
        });
    }
    let Some(bake) = gi.bake.as_mut() else { return };

    let frame = Instant::now();
    let filter = SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
    while bake.cur < bake.vols.len() && frame.elapsed().as_secs_f32() * 1000.0 < frame_budget_ms {
        let vol = &bake.vols[bake.cur];
        let z = bake.next_z;
        let VolSpec { min, step, dims } = vol.spec;
        let (sun_to, sun_e) = (bake.setup.sun_to, bake.setup.sun_e);
        let dirs = &bake.dirs;
        let terrain = bake.terrain.as_deref();
        let pseudo = &*bake.setup.pseudo;
        let spatial = &spatial;
        let filter = &filter;
        // One task per chunk of a row (RC83: rows split in `chunk_x` voxels), one wave of chunks
        // per step (one per compute thread), so a step takes about one chunk's time.
        let cw = chunk_x(dims.x);
        let per_row = dims.x.div_ceil(cw);
        let total = dims.y * per_row;
        let (c0, c1) = (bake.next_y, (bake.next_y + wave_rows(total)).min(total));
        let rows = ComputeTaskPool::get().scope(|s| {
            for c in c0..c1 {
                let (y, x0, x1) = chunk_of(c, cw, dims.x);
                s.spawn(async move {
                    let mut out = Vec::with_capacity((x1 - x0) as usize);
                    let (mut rays, mut skipped) = (0u64, 0u64);
                    for x in x0..x1 {
                        let p = min + (UVec3::new(x, y, z).as_vec3() + 0.5) * step;
                        let (cube, ok, r) = voxel(spatial, filter, terrain, p, dirs, sun_to, sun_e, pseudo);
                        rays += r;
                        skipped += (r == 0) as u64;
                        out.push((cube, ok));
                    }
                    (y, x0, out, rays, skipped)
                });
            }
        });
        let vol = &mut bake.vols[bake.cur];
        for (y, x0, row, rays, skipped) in rows {
            bake.rays += rays;
            bake.skipped += skipped;
            for (dx, (cube, ok)) in row.into_iter().enumerate() {
                let i = vol.idx(x0 + dx as u32, y, z);
                vol.cubes[i] = cube;
                vol.valid[i] = ok;
            }
        }
        bake.next_y = c1;
        if bake.next_y >= total {
            bake.next_y = 0;
            bake.next_z += 1;
        }
        if bake.next_z >= dims.z {
            bake.cur += 1;
            bake.next_z = 0;
        }
    }
    if bake.cur < bake.vols.len() {
        return;
    }
    let bake = gi.bake.take().expect("bake");
    let secs = bake.started.elapsed().as_secs_f32();
    info!("render: GI bake done in {secs:.1} s ({} rays, {} voxels under the landscape skipped)", bake.rays, bake.skipped);
    let vols: Vec<(VolSpec, Vec<u8>)> = bake.vols.into_iter().map(|v| (v.spec, finish(v))).collect();
    if async_cache() {
        // RC83: written on a worker (106 MB held the main thread ~0.25 s).
        let (d, key, copy) = (bake.setup.dir.clone(), bake.setup.key, vols.clone());
        std::thread::spawn(move || match save_cache(&d, key, &copy) {
            Ok(bytes) => info!("render: GI cache {:.0} MB", bytes as f32 / 1048576.0),
            Err(e) => warn!("render: could not cache the GI bake: {e:#}"),
        });
    } else {
        match save_cache(&bake.setup.dir, bake.setup.key, &vols) {
            Ok(bytes) => info!("render: GI cache {:.0} MB", bytes as f32 / 1048576.0),
            Err(e) => warn!("render: could not cache the GI bake: {e:#}"),
        }
    }
    gi.sun = Some((bake.setup.sun_to, bake.setup.sun_e));
    for (spec, data) in vols {
        let (h, e) = spawn_volume(&mut commands, &mut images, data, spec);
        gi.vols.push((spec, h, e));
    }
    apply_ambient_keep(&mut keep, &mut ambient, ambient_base.as_deref_mut());
    gi.done = true;
}

/// Castle pass: the current level's finished GI is parked under its dir and `dir`'s own is
/// restored if it was parked (a return from a dungeon). Returns the keep factor `dir` starts with:
/// [`ambient_keep`] when its GI came back, 1 until a bake or cache load completes otherwise.
fn switch_level(gi: &mut GiState, dir: Option<PathBuf>) -> f32 {
    let old = std::mem::take(gi);
    let mut stash = old.stash;
    if let Some(d) = old.level
        && old.done
        && !old.vols.is_empty()
    {
        stash.insert(d, StashedGi { vols: old.vols, sun: old.sun, refresh: old.refresh });
    }
    let restored = dir.as_ref().and_then(|d| stash.remove(d));
    *gi = GiState { level: dir.clone(), stash, ..default() };
    match restored {
        Some(s) => {
            info!("render: GI volumes restored for {} ({} volumes)", dir.as_deref().map_or("?".into(), |d| d.display().to_string()), s.vols.len());
            gi.vols = s.vols;
            gi.sun = s.sun;
            gi.refresh = s.refresh;
            gi.done = true;
            ambient_keep()
        }
        None => 1.0,
    }
}

/// The bake's reduction of the uniform fill: stateful ([`GiAmbientKeep`], applied by
/// `render::apply_sky_state` every time the base or the keep changes) or, with
/// `OPENHL_AMBIENT_KEEP_STATEFUL=0`, the pre castle-pass one-shot multiply of both values.
fn apply_ambient_keep(keep: &mut GiAmbientKeep, ambient: &mut GlobalAmbientLight, ambient_base: Option<&mut super::AmbientBase>) {
    if ambient_keep_stateful() {
        if keep.0 != ambient_keep() {
            keep.0 = ambient_keep();
        }
        return;
    }
    ambient.brightness *= ambient_keep();
    if let Some(b) = ambient_base {
        b.0 *= ambient_keep();
    }
}

/// Horizontal / vertical half extents of a local refresh box (m), how far the
/// camera may move before the next one, and the per-frame budget.
const REFRESH_HALF: Vec3 = Vec3::new(40.0, 20.0, 40.0);
const REFRESH_MOVE_M: f32 = 24.0;
const REFRESH_BUDGET_MS: f32 = 6.0;
/// Collider count change (fraction) that triggers a refresh in place, and how
/// long the count must have been stable first (s).
const REFRESH_CHANGE: f32 = 0.03;
const REFRESH_SETTLE_S: f32 = 1.5;
const REFRESH_GAP_S: f32 = 3.0;
/// The gap on a machine that is struggling (see [`refresh_gap_s`]).
const REFRESH_GAP_SLOW_S: f32 = 30.0;

/// Seconds between the end of one refresh and the start of the next. Under 20 fps (smoothed
/// frame over 50 ms) or with memory short (`tight` and beyond) a refresh takes 13-43 s and the
/// next one was due as soon as it ended, so the bake ran all the time on the machines least able
/// to pay for it (1.0.11 laptop report: six refreshes in five minutes at 4-31 fps).
pub fn refresh_gap_s(smoothed_frame_ms: f32, stage: crate::hw::memory::Stage) -> f32 {
    if smoothed_frame_ms > 50.0 || stage >= crate::hw::memory::Stage::Tight { REFRESH_GAP_SLOW_S } else { REFRESH_GAP_S }
}

impl GiState {
    /// Whether a bake or local refresh is running (screenshot scripts wait for it).
    pub fn busy(&self) -> bool {
        self.refresh.job.is_some() || self.bake.is_some() || self.pending.is_some()
    }
}

/// Re-bakes the voxels around the camera when it moved into an area baked
/// without its colliders (see [`Refresh`]).
fn refresh_step(
    mut commands: Commands,
    mut gi: ResMut<GiState>,
    spatial: SpatialQuery,
    colliders: Query<(), With<Collider>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    time: Res<Time<Real>>,
    mut images: ResMut<Assets<Image>>,
    mut retired: Option<ResMut<super::probes::RetiredProbeImages>>,
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    transit: Option<Res<crate::transit::TransitView>>,
    gl: Option<Res<super::ppv::areafog::GlVolumes>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    mut frame_ms: Local<f32>,
) {
    let dt = time.delta_secs().min(1.0);
    *frame_ms += (dt * 1000.0 - *frame_ms) * dt.min(1.0);
    // No Overland GI refresh against a separate world's colliders (its volumes are hidden there).
    if !overland_volumes_visible(world.as_deref(), dungeon_gi()) {
        return;
    }
    if !gi.done || gi.vols.is_empty() || !enabled() || std::env::var("OPENHL_GI_REFRESH").is_ok_and(|v| v == "0") {
        return;
    }
    // RC42 castle cast root cause (render-154 `castle_*`, transitdraw run 9, dprobes run 1): the
    // return from a separate world restores the Overland's GI state 0.1 s after the swap, when the
    // castle's tiers are not back (`world: initial set ready ... 0 tiers`), and the collider count
    // (near 0 against the stashed one) made a refresh due at once: the corridor's voxels were
    // re-baked with no floor or walls, so their down-facing rays took the sky model's "distant
    // sunlit ground" (`sky_radiance`, d.y < 0) and the walls, door and player lit yellow from below
    // at ~300 nits (meter EV100 10.7 against the fresh spot's shadowed stone). Later refreshes
    // leave voxels they find inside geometry on "the old bake" (`fill_invalid`), so the poison
    // stayed. Nothing is re-baked while a transit is in progress: the drawable gate reveals only
    // with the destination's tiers in, and the count change after it schedules the real refresh.
    if refresh_blocked_by_transit(transit.as_deref().map(|t| t.phase), refresh_in_transit()) {
        return;
    }
    let refresh_budget_ms = refresh_budget_for(knobs.as_deref().map_or(REFRESH_BUDGET_MS, |k| k.0.gi_refresh_ms), time.delta_secs() * 1000.0);
    let Some((sun_to, sun_e)) = gi.sun else { return };
    let now = time.elapsed_secs();
    let gi = &mut *gi;
    if gi.refresh.job.is_none() {
        let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
        let n = colliders.iter().count();
        let due = match gi.refresh.last {
            None => true,
            Some((c, n0)) => {
                let changed = (n as f32 - n0 as f32).abs() > (n0 as f32 * REFRESH_CHANGE).max(8.0);
                if changed && gi.refresh.changed_at.is_none_or(|(_, m)| m != n) {
                    gi.refresh.changed_at = Some((now, n));
                }
                let settled = gi.refresh.changed_at.is_some_and(|(t, m)| m == n && now - t > REFRESH_SETTLE_S);
                c.distance(cam) > REFRESH_MOVE_M || (changed && settled)
            }
        };
        if !due || (gi.refresh.last.is_some() && now - gi.refresh.done_at < refresh_gap_s(*frame_ms, crate::hw::memory::stage())) {
            return;
        }
        gi.refresh.last = Some((cam, n));
        gi.refresh.changed_at = None;
        let (lo, hi) = (cam - REFRESH_HALF, cam + REFRESH_HALF);
        let parts: Vec<RefreshPart> = gi
            .vols
            .iter()
            .enumerate()
            .filter_map(|(i, (s, _, _))| {
                let a = ((lo - s.min) / s.step).floor().max(Vec3::ZERO).as_uvec3().min(s.dims);
                let b = ((hi - s.min) / s.step).ceil().max(Vec3::ZERO).as_uvec3().min(s.dims);
                (a.x < b.x && a.y < b.y && a.z < b.z).then(|| {
                    let n = ((b - a).x * (b - a).y * (b - a).z) as usize;
                    RefreshPart { vol: i, a, b, cubes: vec![[Vec3::ZERO; 6]; n], valid: vec![false; n] }
                })
            })
            .collect();
        if parts.is_empty() {
            return;
        }
        let pseudo = Arc::new(PseudoSunBoxes::from_volumes(gl.as_deref().and_then(|g| g.0.as_deref()), level_origin(ws.as_deref())));
        gi.refresh.job = Some(RefreshJob { lo, hi, parts, cur: 0, next_z: 0, next_y: 0, started: Instant::now(), colliders: n, rays: 0, nohit: 0, pseudo });
        return;
    }
    let job = gi.refresh.job.as_mut().expect("job");
    let frame = Instant::now();
    let filter = SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
    let dirs = fibonacci_dirs(DIRS);
    let pseudo = job.pseudo.clone();
    while job.cur < job.parts.len() && frame.elapsed().as_secs_f32() * 1000.0 < refresh_budget_ms {
        let part = &job.parts[job.cur];
        let spec = gi.vols[part.vol].0;
        let (a, d) = (part.a, part.dims());
        let z = job.next_z;
        let (spatial, filter, dirs, pseudo) = (&spatial, &filter, &dirs, &*pseudo);
        let (y0, y1) = (job.next_y, (job.next_y + wave_rows(d.y)).min(d.y));
        let rows = ComputeTaskPool::get().scope(|s| {
            for y in y0..y1 {
                s.spawn(async move {
                    let out: Vec<([Vec3; 6], bool, u64)> = (0..d.x)
                        .map(|x| {
                            let p = spec.min + ((a + UVec3::new(x, y, z)).as_vec3() + 0.5) * spec.step;
                            voxel(spatial, filter, None, p, dirs, sun_to, sun_e, pseudo)
                        })
                        .collect();
                    (y, out)
                });
            }
        });
        let part = &mut job.parts[job.cur];
        for (y, row) in rows {
            for (x, (cube, ok, rays)) in row.into_iter().enumerate() {
                let i = part.idx(x as u32, y, z);
                part.cubes[i] = cube;
                part.valid[i] = ok;
                // `voxel` counts one ray per direction plus one per surface hit (its sun cast).
                let cast = dirs.len() as u64;
                job.rays += cast;
                job.nohit += (2 * cast).saturating_sub(rays);
            }
        }
        job.next_y = y1;
        if job.next_y >= d.y {
            job.next_y = 0;
            job.next_z += 1;
        }
        if job.next_z >= d.z {
            job.cur += 1;
            job.next_z = 0;
        }
    }
    if job.cur < job.parts.len() {
        return;
    }
    let job = gi.refresh.job.take().expect("job");
    gi.refresh.done_at = now;
    let mut voxels = 0;
    for mut part in job.parts {
        let (spec, handle, entity) = &mut gi.vols[part.vol];
        // A new image, swapped in: mutating the bound one in place makes Bevy 0.19
        // bind a cube fallback for the D3 slot while it re-uploads (validation error).
        let Some(mut img) = images.get(&*handle).cloned() else { continue };
        let Some(data) = img.data.as_mut() else { continue };
        fill_invalid(&mut part);
        let d = part.dims();
        for z in 0..d.z {
            for y in 0..d.y {
                for x in 0..d.x {
                    let i = part.idx(x, y, z);
                    if !part.valid[i] {
                        continue;
                    }
                    write_cube(data, spec.dims, part.a + UVec3::new(x, y, z), &part.cubes[i]);
                    voxels += 1;
                }
            }
        }
        let old = std::mem::replace(handle, images.add(img));
        // Keep the old texture alive until the new one is uploaded (render-43 B1 crash; probes.rs).
        if let Some(r) = retired.as_deref_mut() {
            r.retire(entity.to_bits() | (1 << 63), old, handle.id());
        }
        commands.entity(*entity).try_insert(IrradianceVolume { voxels: handle.clone(), intensity: 1.0, ..default() });
    }
    info!(
        "render: GI refresh ({:.0},{:.0},{:.0})..({:.0},{:.0},{:.0}): {voxels} voxels in {:.2} s ({} colliders at start, {:.0} % of {} rays hit nothing)",
        job.lo.x,
        job.lo.y,
        job.lo.z,
        job.hi.x,
        job.hi.y,
        job.hi.z,
        job.started.elapsed().as_secs_f32(),
        job.colliders,
        100.0 * job.nohit as f64 / job.rays.max(1) as f64,
        job.rays
    );
}

/// `OPENHL_GI_REFRESH_IN_TRANSIT=1`: local GI refreshes may run while a transit (a teleport, Floo,
/// or the return from a separate world) is in progress, as before RC42's castle pass (read once).
/// The refresh's main-thread budget for a frame that took `frame_ms`: a quarter (1 ms at least)
/// once frames are over 33 ms. A machine already under 30 fps (the 1.0.10 laptop on battery, 11 fps
/// while a 15 s refresh ran) gets its frames first; the refresh just takes longer.
pub fn refresh_budget_for(budget_ms: f32, frame_ms: f32) -> f32 {
    if frame_ms > 33.4 { (budget_ms * 0.25).max(1.0).min(budget_ms) } else { budget_ms }
}

fn refresh_in_transit() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GI_REFRESH_IN_TRANSIT").is_ok_and(|v| v.trim() == "1"))
}

/// Whether a refresh waits: a transit is in progress (`phase` not idle) and the escape is off.
pub fn refresh_blocked_by_transit(phase: Option<crate::transit::Phase>, allowed_in_transit: bool) -> bool {
    !allowed_in_transit && phase.is_some_and(|p| p != crate::transit::Phase::Idle)
}

/// Leak control within a refresh box (as [`finish`]): voxels inside geometry take
/// their valid neighbours' average; still-invalid ones keep the old bake.
fn fill_invalid(p: &mut RefreshPart) {
    let d = p.dims();
    for _ in 0..3 {
        let snapshot = p.valid.clone();
        let mut changed = false;
        for z in 0..d.z {
            for y in 0..d.y {
                for x in 0..d.x {
                    let i = p.idx(x, y, z);
                    if snapshot[i] {
                        continue;
                    }
                    let (mut acc, mut n) = ([Vec3::ZERO; 6], 0);
                    for (dx, dy, dz) in [(1i32, 0i32, 0i32), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)] {
                        let (nx, ny, nz) = (x as i32 + dx, y as i32 + dy, z as i32 + dz);
                        if nx < 0 || ny < 0 || nz < 0 || nx >= d.x as i32 || ny >= d.y as i32 || nz >= d.z as i32 {
                            continue;
                        }
                        let j = p.idx(nx as u32, ny as u32, nz as u32);
                        if snapshot[j] {
                            for (a, c) in acc.iter_mut().zip(p.cubes[j].iter()) {
                                *a += *c;
                            }
                            n += 1;
                        }
                    }
                    if n > 0 {
                        p.cubes[i] = acc.map(|c| c / n as f32);
                        p.valid[i] = true;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// Writes one voxel's ambient cube into a packed atlas (layout of [`pack`]).
fn write_cube(data: &mut [u8], dims: UVec3, v: UVec3, c: &[Vec3; 6]) {
    let (w, h) = (dims.x as usize, 2 * dims.y as usize);
    for axis in 0..3u32 {
        for neg in 0..2u32 {
            let val = c[(axis * 2 + neg) as usize];
            let t = (v.y + neg * dims.y) as usize;
            let p = (v.z + axis * dims.z) as usize;
            let o = ((p * h + t) * w + v.x as usize) * 8;
            for (k, ch) in [val.x, val.y, val.z, 1.0].into_iter().enumerate() {
                data[o + k * 2..o + k * 2 + 2].copy_from_slice(&f16_bits(super::probes::atlas_texel(ch).0).to_le_bytes());
            }
        }
    }
}

/// Whether the sun reaches a surface point `q` with normal `n`: rays against the
/// colliders and a march against the landscape.
fn sun_visible(spatial: &SpatialQuery, filter: &SpatialQueryFilter, terrain: Option<&HeightGrid>, q: Vec3, n: Vec3, sun_to: Vec3) -> bool {
    let sun_dir = Dir3::new(sun_to).unwrap_or(Dir3::Y);
    n.dot(sun_to) > 0.0
        && spatial.cast_ray(q, sun_dir, MAX_DIST, true, filter).is_none()
        && terrain.is_none_or(|g| g.march(q, sun_to, MAX_DIST).is_none())
}

/// Ambient cube of one voxel: ([+X,-X,+Y,-Y,+Z,-Z] radiance, valid, rays cast;
/// 0 rays = under the landscape, skipped).
fn voxel(
    spatial: &SpatialQuery,
    filter: &SpatialQueryFilter,
    terrain: Option<&HeightGrid>,
    p: Vec3,
    dirs: &[Vec3],
    sun_to: Vec3,
    sun_e: Vec3,
    pseudo: &PseudoSunBoxes,
) -> ([Vec3; 6], bool, u64) {
    const AXES: [Vec3; 6] = [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z];
    let mut cube = [Vec3::ZERO; 6];
    if terrain.and_then(|g| g.height(p)).is_some_and(|h| p.y < h - 0.5) {
        return (cube, false, 0);
    }
    // Inside one of HL's pseudo-sun rooms and under cover: no sun on anything this voxel sees.
    let sun_e = if pseudo.contains(p) && spatial.cast_ray(p, Dir3::Y, COVER_M, true, filter).is_some() { Vec3::ZERO } else { sun_e };
    let mut inside = 0;
    let mut rays = 0u64;
    for d in dirs {
        let Ok(dir) = Dir3::new(*d) else { continue };
        rays += 1;
        let hit = spatial.cast_ray(p, dir, MAX_DIST, true, filter);
        let ground = terrain.and_then(|g| g.march(p, *d, hit.map_or(MAX_DIST, |h| h.distance)).map(|t| (g, t)));
        let l = match (hit, ground) {
            (Some(h), _) if h.distance < 0.05 => {
                inside += 1;
                Vec3::ZERO
            }
            // The landscape, nearer than any collider.
            (_, Some((g, t))) => {
                let n = g.normal(p + *d * t);
                let q = p + *d * t + n * 0.3;
                rays += 1;
                let vis = if sun_visible(spatial, filter, terrain, q, n, sun_to) { 1.0 } else { 0.0 };
                ground_radiance(n, vis, TERRAIN, sun_to, sun_e)
            }
            (Some(h), None) => {
                let mut n = h.normal.normalize_or(-*d);
                if n.dot(*d) > 0.0 {
                    n = -n;
                }
                let q = p + *d * h.distance + n * 0.05;
                rays += 1;
                let vis = if sun_visible(spatial, filter, terrain, q, n, sun_to) { 1.0 } else { 0.0 };
                ground_radiance(n, vis, STONE, sun_to, sun_e)
            }
            (None, None) => sky_radiance(*d, sun_to, sun_e),
        };
        for (k, a) in AXES.iter().enumerate() {
            cube[k] += l * d.dot(*a).max(0.0);
        }
    }
    let norm = 4.0 / dirs.len() as f32;
    for c in &mut cube {
        *c *= norm;
    }
    (cube, inside * 3 < dirs.len(), rays.max(1))
}

/// Leak control (voxels inside walls / under ground take their valid
/// neighbours' average, a few passes) + packing.
fn finish(mut v: Vol) -> Vec<u8> {
    let d = v.spec.dims;
    for _ in 0..6 {
        let mut changed = false;
        let snapshot = v.valid.clone();
        for z in 0..d.z {
            for y in 0..d.y {
                for x in 0..d.x {
                    let i = v.idx(x, y, z);
                    if snapshot[i] {
                        continue;
                    }
                    let mut acc = [Vec3::ZERO; 6];
                    let mut n = 0;
                    for (dx, dy, dz) in [(1i32, 0i32, 0i32), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)] {
                        let (nx, ny, nz) = (x as i32 + dx, y as i32 + dy, z as i32 + dz);
                        if nx < 0 || ny < 0 || nz < 0 || nx >= d.x as i32 || ny >= d.y as i32 || nz >= d.z as i32 {
                            continue;
                        }
                        let j = v.idx(nx as u32, ny as u32, nz as u32);
                        if snapshot[j] {
                            for (a, c) in acc.iter_mut().zip(v.cubes[j].iter()) {
                                *a += *c;
                            }
                            n += 1;
                        }
                    }
                    if n > 0 {
                        v.cubes[i] = acc.map(|c| c / n as f32);
                        v.valid[i] = true;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    pack(&v)
}

/// Bevy's ambient-cube atlas: (Rx, 2Ry, 3Rz); t = y (+Ry for the negative side),
/// p = z + Rz·axis (X, Y, Z).
fn pack(v: &Vol) -> Vec<u8> {
    let d = v.spec.dims;
    let (w, h, depth) = (d.x as usize, 2 * d.y as usize, 3 * d.z as usize);
    let mut data = vec![0u8; w * h * depth * 8];
    for z in 0..d.z {
        for y in 0..d.y {
            for x in 0..d.x {
                let c = &v.cubes[v.idx(x, y, z)];
                for axis in 0..3u32 {
                    for neg in 0..2u32 {
                        let val = c[(axis * 2 + neg) as usize];
                        let t = (y + neg * d.y) as usize;
                        let p = (z + axis * d.z) as usize;
                        let o = ((p * h + t) * w + x as usize) * 8;
                        for (k, ch) in [val.x, val.y, val.z, 1.0].into_iter().enumerate() {
                            data[o + k * 2..o + k * 2 + 2].copy_from_slice(&f16_bits(super::probes::atlas_texel(ch).0).to_le_bytes());
                        }
                    }
                }
            }
        }
    }
    data
}

fn spawn_volume(commands: &mut Commands, images: &mut Assets<Image>, data: Vec<u8>, spec: VolSpec) -> (Handle<Image>, Entity) {
    let VolSpec { min, step, dims } = spec;
    let mut img = Image::new(
        Extent3d { width: dims.x, height: 2 * dims.y, depth_or_array_layers: 3 * dims.z },
        TextureDimension::D3,
        data,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    let size = dims.as_vec3() * step;
    // Fade over ~one voxel at the sides (neighbouring volumes butt up against each
    // other); the fine volume keeps its softer vertical fade into the sky light.
    let falloff = if step == FINE_STEP { Vec3::new(0.02, 0.08, 0.02) } else { (step * 1.5 / size).min(Vec3::splat(0.08)) };
    let handle = images.add(img);
    let e = commands
        .spawn((
            Name::new("GI irradiance volume"),
            LevelEntity,
            LightProbe { falloff },
            IrradianceVolume { voxels: handle.clone(), intensity: 1.0, ..default() },
            Transform::from_translation(min + size * 0.5).with_scale(size),
        ))
        .id();
    (handle, e)
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

fn cache_key(dir: &Path, terrain: &[(PathBuf, u64)], lo: Vec3, hi: Vec3, c: Vec3, sun_to: Vec3, sun_e: Vec3, pseudo: &PseudoSunBoxes) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    CACHE_VERSION.hash(&mut h);
    pseudo.cache_hash().hash(&mut h);
    // Content, not path metadata: the runtime cache (`--direct` mode, or a format
    // bump) rewrites these files on every launch even when the bytes are
    // identical, so a length+mtime key never hit `gi_bake.bin` and every launch
    // paid the ~30 s bake again.
    for f in ["level.json", "world.json", "atmosphere.json"] {
        if let Ok(bytes) = std::fs::read(dir.join(f)) {
            let mut fh = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut fh);
            fh.finish().hash(&mut h);
        }
    }
    for (p, hash) in terrain {
        p.hash(&mut h);
        hash.hash(&mut h);
    }
    let q = |v: Vec3, s: f32| (v * s).round().as_ivec3().to_array();
    for v in [lo, hi, c] {
        q(v, 100.0).hash(&mut h);
    }
    q(sun_to, 1000.0).hash(&mut h);
    q(sun_e, 1.0).hash(&mut h);
    [FINE_STEP, COARSE_STEP, STONE, TERRAIN].map(|v| v.to_array().map(f32::to_bits)).hash(&mut h);
    [
        FINE_HALF_M,
        BAND.0,
        BAND.1,
        FINE_MAX_DROP_M,
        COARSE_BELOW_M,
        COARSE_ABOVE_M,
        COARSE_MAX_LAYERS,
        GRID_MARGIN_M,
        SKY_K,
        BOUNCE_BOOST,
        DIRS as f32,
        MAX_DIST,
        super::gi_terrain::CELL,
    ]
    .map(f32::to_bits)
    .hash(&mut h);
    h.finish()
}

const CACHE_FILE: &str = "gi_bake.bin";
const CACHE_MAGIC: &[u8; 4] = b"OHG2";

/// `OHG2`, key, count, then per volume: min, step (f32 x3), dims (u32 x3), atlas.
fn save_cache(dir: &Path, key: u64, vols: &[(VolSpec, Vec<u8>)]) -> std::io::Result<usize> {
    let mut out = Vec::with_capacity(vols.iter().map(|v| v.1.len() + 36).sum::<usize>() + 16);
    out.extend_from_slice(CACHE_MAGIC);
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&(vols.len() as u32).to_le_bytes());
    for (s, data) in vols {
        for f in s.min.to_array().into_iter().chain(s.step.to_array()) {
            out.extend_from_slice(&f.to_le_bytes());
        }
        for v in s.dims.to_array() {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(data);
    }
    std::fs::write(dir.join(CACHE_FILE), &out)?;
    Ok(out.len())
}

fn load_cache(dir: &Path, key: u64) -> Option<Vec<(VolSpec, Vec<u8>)>> {
    let b = std::fs::read(dir.join(CACHE_FILE)).ok()?;
    parse_cache(&b, key)
}

fn parse_cache(b: &[u8], key: u64) -> Option<Vec<(VolSpec, Vec<u8>)>> {
    if b.len() < 16 || &b[0..4] != CACHE_MAGIC || u64::from_le_bytes(b[4..12].try_into().ok()?) != key {
        return None;
    }
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap_or_default()));
    let n = u32_at(12)? as usize;
    let mut o = 16;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let f = |k: usize| u32_at(o + k * 4).map(f32::from_bits);
        let min = Vec3::new(f(0)?, f(1)?, f(2)?);
        let step = Vec3::new(f(3)?, f(4)?, f(5)?);
        let dims = UVec3::new(u32_at(o + 24)?, u32_at(o + 28)?, u32_at(o + 32)?);
        o += 36;
        let spec = VolSpec { min, step, dims };
        let len = spec.bytes();
        out.push((spec, b.get(o..o + len)?.to_vec()));
        o += len;
    }
    (o == b.len()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC83: a slice's chunks cover every voxel of every row exactly once (152 wide, 16 per chunk).
    #[test]
    fn bake_chunks_cover_a_slice_once() {
        for (w, h, cw) in [(152u32, 42u32, 16u32), (75, 96, 16), (7, 3, 16), (16, 2, 16)] {
            let total = h * w.div_ceil(cw);
            let mut seen = vec![0u8; (w * h) as usize];
            for c in 0..total {
                let (y, x0, x1) = chunk_of(c, cw, w);
                assert!(x1 > x0 && x1 - x0 <= cw);
                for x in x0..x1 {
                    seen[(y * w + x) as usize] += 1;
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{w}x{h}");
        }
    }

    /// Interiors pass (research castle-indoor-exposure.md Q4): castle -> dungeon -> castle brings
    /// the castle's GI and its keep factor back, so the fill does not run 5x after a return.
    #[test]
    fn gi_and_keep_survive_a_dungeon_round_trip() {
        let castle = PathBuf::from("world");
        let dungeon = PathBuf::from("worlds/Cav_Dungeon_05");
        let spec = VolSpec { min: Vec3::ZERO, step: Vec3::ONE, dims: UVec3::ONE };
        let mut gi = GiState { level: Some(castle.clone()), done: true, vols: vec![(spec, Handle::default(), Entity::PLACEHOLDER)], ..default() };
        assert_eq!(switch_level(&mut gi, Some(dungeon.clone())), 1.0, "a new world starts unreduced");
        assert!(gi.vols.is_empty() && !gi.done);
        // The dungeon bakes nothing (no volumes) before the player leaves.
        gi.done = true;
        assert_eq!(switch_level(&mut gi, Some(castle.clone())), ambient_keep(), "the castle's keep factor comes back");
        assert!(gi.done && gi.vols.len() == 1 && gi.level.as_deref() == Some(castle.as_path()));
        assert!(gi.stash.is_empty(), "a volume-less dungeon is not parked");
    }

    /// The fill stays reduced when `world::spawn_tier_lights` re-inserts the raw level ambient (the
    /// look-owning tier respawns on every return to the Overland). Initialises `apply_sky_state`
    /// in a World (overlapping queries).
    #[test]
    fn reinserted_ambient_keeps_the_gi_reduction() {
        use bevy::ecs::system::RunSystemOnce;
        let mut w = World::new();
        w.insert_resource(Time::<bevy::time::Real>::default());
        w.insert_resource(GlobalAmbientLight { brightness: 100.0, ..default() });
        w.insert_resource(super::super::AmbientBase(100.0));
        w.insert_resource(GiAmbientKeep(0.2));
        w.run_system_once(super::super::apply_sky_state).expect("apply_sky_state initialises");
        let want = if ambient_keep_stateful() { 20.0 } else { 100.0 };
        assert!((w.resource::<GlobalAmbientLight>().brightness - want).abs() < 1e-3);
        // A return to the Overland: both re-inserted raw.
        w.insert_resource(GlobalAmbientLight { brightness: 100.0, ..default() });
        w.insert_resource(super::super::AmbientBase(100.0));
        w.run_system_once(super::super::apply_sky_state).expect("apply_sky_state runs");
        assert!((w.resource::<GlobalAmbientLight>().brightness - want).abs() < 1e-3, "{}", w.resource::<GlobalAmbientLight>().brightness);
    }

    #[test]
    fn slow_frames_get_a_quarter_of_the_refresh_budget() {
        use crate::hw::memory::Stage;
        assert_eq!(refresh_gap_s(16.0, Stage::Normal), REFRESH_GAP_S);
        assert_eq!(refresh_gap_s(16.0, Stage::Ease), REFRESH_GAP_S);
        assert_eq!(refresh_gap_s(60.0, Stage::Normal), REFRESH_GAP_SLOW_S);
        assert_eq!(refresh_gap_s(16.0, Stage::Tight), REFRESH_GAP_SLOW_S);
        assert_eq!(refresh_budget_for(4.0, 16.0), 4.0);
        assert_eq!(refresh_budget_for(4.0, 50.0), 1.0);
        assert_eq!(refresh_budget_for(6.0, 50.0), 1.5);
        // Never more than the budget itself.
        assert_eq!(refresh_budget_for(0.5, 50.0), 0.5);
    }

    /// RC42 castle cast root cause: no local refresh while a transit is in progress (the return
    /// from a separate world restores the GI state before the castle's colliders are back).
    #[test]
    fn refresh_waits_for_the_transit() {
        use crate::transit::Phase;
        for p in [Phase::Departing, Phase::Covering, Phase::Held, Phase::Revealing] {
            assert!(refresh_blocked_by_transit(Some(p), false), "{p:?}");
            assert!(!refresh_blocked_by_transit(Some(p), true), "{p:?} with the escape");
        }
        assert!(!refresh_blocked_by_transit(Some(Phase::Idle), false));
        assert!(!refresh_blocked_by_transit(None, false), "no transit resource (headless): as before");
    }

    /// RC42 castle cast, second part: the pseudo-sun boxes are HL's IndoorsOnly volumes that set
    /// `Dir.Basic.bPseudoLight`, tested in UE cm from the level's origin.
    #[test]
    fn pseudo_sun_boxes_come_from_indoors_only_pseudo_light_volumes() {
        use super::super::ppv::{Obb, PpVal, PpVolume, areafog::{GlData, GlOp, GlVolume, Mode}};
        let origin = [354430.0f32, -443246.0, -83000.0];
        // 20 x 20 x 10 m around Bevy (-56.6, 30.9, -147.3) = UE (348770, -457976, -79910).
        let bx = Obb { center: [348770.0, -457976.0, -79910.0], rotation: [0.0, 0.0, 0.0, 1.0], half: [1000.0, 1000.0, 500.0] };
        let mk = |indoors: Option<&str>, pseudo: f32, bounds: Option<Obb>| GlVolume {
            vol: PpVolume {
                name: "v".into(),
                level: "SUB_AstronomyTower_LIGHTING".into(),
                class: "BlendableGlobalLightingVolume".into(),
                priority: 100.0,
                blend_radius_cm: 1500.0,
                blend_weight: 1.0,
                bounds,
                indoors_outdoors: indoors.map(str::to_owned),
                day_night: None,
                overcast: None,
                domains: vec![],
                settings: std::collections::BTreeMap::new(),
                sets_domains: vec![],
                hl_blend_radius_cm: None,
            },
            ops: vec![GlOp { key: "Dir.Basic.bPseudoLight".into(), mode: Mode::Set, value: PpVal::F(pseudo) }],
            fog_z_mode: None,
        };
        let d = GlData {
            volumes: vec![
                mk(Some("IndoorsOnly"), 1.0, Some(bx.clone())),
                mk(Some("IndoorsOnly"), 0.0, Some(bx.clone())),
                mk(None, 1.0, Some(bx.clone())),
                mk(Some("IndoorsOnly"), 1.0, None),
            ],
            ..Default::default()
        };
        let p = PseudoSunBoxes::from_volumes(Some(&d), origin);
        assert_eq!(p.boxes.len(), 1);
        assert!(p.contains(Vec3::new(-56.6, 30.9, -147.3)));
        assert!(p.contains(Vec3::new(-50.0, 34.0, -140.0)));
        assert!(!p.contains(Vec3::new(-56.6, 40.0, -147.3)), "above the box");
        assert!(!p.contains(Vec3::new(-80.0, 30.9, -147.3)), "beside the box");
        assert!(PseudoSunBoxes::from_volumes(None, origin).is_empty());
        assert!(!PseudoSunBoxes::default().contains(Vec3::ZERO));
        assert_ne!(p.cache_hash(), PseudoSunBoxes::default().cache_hash());
    }

    #[test]
    fn overland_volumes_hidden_in_separate_worlds() {
        use crate::dungeons::travel::CurrentWorld;
        assert!(overland_volumes_visible(None, false));
        assert!(overland_volumes_visible(Some(&CurrentWorld::Overland), false));
        assert!(!overland_volumes_visible(Some(&CurrentWorld::Dungeon("Cav_Dungeon_03".into())), false));
        assert!(overland_volumes_visible(Some(&CurrentWorld::Dungeon("Cav_Dungeon_03".into())), true));
    }

    #[test]
    fn hidden_volumes_come_back_on_return() {
        use crate::dungeons::travel::CurrentWorld;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(CurrentWorld::Dungeon("Cairn_Dungeon_8".into())).add_systems(Update, hide_overland_volumes);
        let v = app.world_mut().spawn((IrradianceVolume::default(), Visibility::Inherited)).id();
        app.update();
        assert_eq!(app.world().get::<Visibility>(v), Some(&Visibility::Hidden));
        app.insert_resource(CurrentWorld::Overland);
        app.update();
        assert_eq!(app.world().get::<Visibility>(v), Some(&Visibility::Inherited));
        assert!(app.world().get::<HiddenInSeparateWorld>(v).is_none());
    }

    #[test]
    fn current_dungeons_hl_probe_volumes_stay_shown() {
        use crate::dungeons::travel::CurrentWorld;
        use crate::render::probes::DungeonProbeVolume;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(CurrentWorld::Dungeon("Azkaban_Dungeon".into())).add_systems(Update, hide_overland_volumes);
        let own = app.world_mut().spawn((IrradianceVolume::default(), Visibility::Inherited, DungeonProbeVolume("Azkaban_Dungeon".into()))).id();
        let other = app.world_mut().spawn((IrradianceVolume::default(), Visibility::Inherited, DungeonProbeVolume("Cairn_Dungeon_8".into()))).id();
        let overland = app.world_mut().spawn((IrradianceVolume::default(), Visibility::Inherited)).id();
        app.update();
        assert_eq!(app.world().get::<Visibility>(own), Some(&Visibility::Inherited));
        assert_eq!(app.world().get::<Visibility>(other), Some(&Visibility::Hidden));
        assert_eq!(app.world().get::<Visibility>(overland), Some(&Visibility::Hidden));
    }

    #[test]
    fn dirs_are_uniform() {
        let d = fibonacci_dirs(DIRS);
        let mean: Vec3 = d.iter().copied().sum::<Vec3>() / d.len() as f32;
        assert!(mean.length() < 0.05);
        assert!(d.iter().all(|v| (v.length() - 1.0).abs() < 1e-4));
    }

    #[test]
    fn sky_model_is_sane() {
        // Brighter towards the horizon than at the zenith, positive everywhere, and
        // the below-horizon (distant sunlit ground) radiance is finite.
        let sun_to = Vec3::new(0.3, 0.5, 0.2).normalize();
        let e = Vec3::splat(7000.0);
        let zenith = sky_radiance(Vec3::Y, sun_to, e);
        let horizon = sky_radiance(Vec3::new(-0.7, 0.05, -0.7).normalize(), sun_to, e);
        assert!(horizon.y > zenith.y && zenith.min_element() > 0.0);
        assert!(sky_radiance(Vec3::NEG_Y, sun_to, e).is_finite());
    }

    #[test]
    fn plan_tiles_without_overlap() {
        let (lo, hi) = (Vec2::splat(-600.0), Vec2::splat(600.0));
        let specs = plan(lo, hi, Vec2::ZERO, 0.0, 1000.0, None);
        // Fine + N/S halves + E/W: 7 volumes, within Bevy's 8 per view.
        assert_eq!(specs.len(), 7);
        let area: f32 = specs.iter().map(|s| (s.dims.x as f32 * s.step.x) * (s.dims.z as f32 * s.step.z)).sum();
        assert!((area - 1200.0 * 1200.0).abs() < 1200.0 * 1200.0 * 0.01, "{area}");
        for (i, a) in specs.iter().enumerate() {
            for b in &specs[i + 1..] {
                let (amax, bmax) = (a.min + a.dims.as_vec3() * a.step, b.min + b.dims.as_vec3() * b.step);
                let overlap = (amax.x.min(bmax.x) - a.min.x.max(b.min.x)).max(0.0) * (amax.z.min(bmax.z) - a.min.z.max(b.min.z)).max(0.0);
                assert!(overlap < 64.0 * 16.0, "{a:?} vs {b:?}");
            }
        }
        // A small level: only the fine volume.
        assert_eq!(plan(Vec2::splat(-50.0), Vec2::splat(50.0), Vec2::ZERO, 0.0, 40.0, None).len(), 1);
    }

    #[test]
    fn cache_round_trips() {
        let s = VolSpec { min: Vec3::new(1.0, -2.0, 3.0), step: COARSE_STEP, dims: UVec3::new(2, 3, 2) };
        let data = vec![7u8; s.bytes()];
        let dir = std::env::temp_dir().join(format!("openhl_gi_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        save_cache(&dir, 42, &[(s, data.clone()), (s, data.clone())]).unwrap();
        let got = load_cache(&dir, 42).expect("cache");
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], (s, data));
        assert!(load_cache(&dir, 43).is_none());
        let _ = std::fs::remove_file(dir.join(CACHE_FILE));
        let _ = std::fs::remove_dir(&dir);
    }
}
