//! Tier loader (M2.5): any number of *tiers* — an M2 level dir (`level.json` +
//! optional layer files, docs/design/M2.5-world-format.md) — loaded and unloaded
//! independently, each tagged by its [`TierKey`] `(region, tier)`.
//!
//! ## Using it
//! [`Tiers`] (a resource) is the whole API:
//! - [`Tiers::load`]`(key, dir, opts)` starts (or keeps) a tier; returns its [`TierId`].
//! - [`Tiers::unload`]`(key)` despawns exactly the entities carrying its
//!   [`TierMember`] (time-sliced) and keeps its parsed data + asset handles warm
//!   in an LRU ([`TierSettings::warm_tiers`]), so re-entering is spawn-only.
//! - [`Tiers::set_collision`] builds / drops the tier's static colliders.
//! - [`Tiers::get`] / [`Tiers::iter`] expose phase, stats and timings; a
//!   [`TierEvent`] message is written on ready / collision ready / unload / failure.
//!
//! Every entity a tier owns carries [`TierMember`]`(id)` (and [`super::LevelEntity`]);
//! colliders also carry [`super::LevelCollider`].
//!
//! ## Pipeline (all budgeted; nothing blocks a frame for long)
//! 1. **Parse** (`AsyncComputeTaskPool`): level.json, every sidecar (bounds, `lods`,
//!    collision), the layer files present. `asset_root` (contract) decides where
//!    mesh / sidecar paths and `materials/` resolve.
//! 2. **Begin** (main thread, once): material dir registered with `hlmaterial`,
//!    lights spawned through [`super::spawn_tier_lights`] (the lighting code stays in
//!    `world/mod.rs`), registered layer loaders triggered, every glb (all LODs)
//!    requested from the asset server (async; shared glbs load once).
//! 3. **Prepare** (time-sliced): glb node walk → per-LOD parts, AABBs.
//! 4. **Spawn** (time-sliced, [`TierSettings::frame_budget_ms`] and
//!    [`TierSettings::max_entities_per_frame`] shared by all tiers in priority
//!    order): one entity per (instance, LOD, primitive). Meshes with sidecar `lods`
//!    get a [`VisibilityRange`] per LOD derived from UE's screen size (see
//!    [`lod_ranges`]) with Bevy's built-in dithered crossfade; instances with `cull`
//!    fade out between `start_m` and `end_m` the same way. Draw-cost rules
//!    (docs/design/performance.md): `MM_Invisible` parts are not spawned; static
//!    translucent parts are merged per (tier, [`MERGE_CELL_M`] cell, material), other
//!    translucent parts fade out below [`TRANSLUCENT_MIN_SCREEN_SIZE`]; small foliage
//!    and far-only LODs cast no sun shadow.
//! 5. **Collision** (optional, time-sliced): simple sidecar shapes baked per
//!    (mesh, scale) as before; trimeshes are built on background tasks.
//!
//! ## Layer plugins (terrain.json, water.json, ...)
//! A tier dir may hold other layer files next to level.json. A layer plugin:
//! ```ignore
//! app.register_tier_layer("terrain.json")          // TierLayerAppExt
//!    .add_observer(|ev: On<LoadLayer>, mut commands: Commands, mut ready: MessageWriter<LayerReady>| {
//!        if ev.name != "terrain.json" { return; }
//!        // read ev.file (async if big); spawn entities WITH `TierMember(ev.tier)`
//!        // (they are then despawned with the tier); when done:
//!        ready.write(LayerReady { tier: ev.tier, name: ev.name.clone() });
//!    })
//!    .add_observer(|ev: On<UnloadLayer>| { /* free non-entity state; entities go automatically */ })
//!    .add_observer(|ev: On<LayerCollision>| { /* add/remove colliders (tag them TierMember + LevelCollider) */ });
//! ```
//! - [`LoadLayer`] is triggered once per load (also when re-entering from the warm
//!   LRU) with the file path, tier dir, resolved `asset_root` dir and its asset
//!   source prefix (`hlworldN://...`, for `AssetServer::load`), and whether
//!   collision is wanted.
//! - The tier counts as ready only when every registered layer present has written
//!   [`LayerReady`] (or after [`TierSettings::layer_timeout_s`], with a warning).
//! - [`UnloadLayer`] fires when the tier unloads; [`LayerCollision`] when the
//!   streaming manager turns the tier's collision on/off.
//! - Unregistered layer files are ignored (logged once per tier).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Component as PathComponent, Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Context;
use avian3d::prelude::*;
use bevy::{
    camera::{
        primitives::MeshAabb,
        visibility::{NoCpuCulling, VisibilityRange},
    },
    gltf::{GltfMaterialName, GltfMesh, GltfNode},
    light::NotShadowCaster,
    math::Affine3A,
    mesh::{Indices, VertexAttributeValues},
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on},
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    LevelCollider, LevelEntity, LevelPhase, LevelState, LevelStats, LoadLevel, Roots, WorldSettings,
    colliders::{self, Shape, ShapeCounts},
    parse_tf,
};
use crate::hlmaterial;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Unique per load (a tier re-entered from the warm LRU gets a new id).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TierId(pub u32);

/// On every entity a tier (or one of its layers) spawned.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TierMember(pub TierId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TierKind {
    Detail,
    Proxy,
}

impl TierKind {
    pub fn name(self) -> &'static str {
        match self {
            TierKind::Detail => "detail",
            TierKind::Proxy => "proxy",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TierKey {
    pub region: String,
    pub tier: TierKind,
}

impl std::fmt::Display for TierKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.region, self.tier.name())
    }
}

/// How a tier's lights are treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TierLook {
    /// Only the tier's own lights (no default sun / ambient, no HL look).
    #[default]
    LightsOnly,
    /// The scene's look owner: HL look + atmosphere + default sun/ambient if missing
    /// (a single level, or the world's global region).
    Owner,
    /// No lights at all.
    None,
}

#[derive(Clone, Debug)]
pub struct TierOptions {
    /// Build colliders once the visuals are spawned (see [`Tiers::set_collision`]).
    pub collision: bool,
    pub look: TierLook,
    /// Lower = served first by the shared per-frame budget (e.g. distance in m).
    pub priority: f32,
    /// Ignore the frame budget (single-level loads: everything as fast as possible).
    pub unbudgeted: bool,
    /// Keep parsed data + asset handles in the warm LRU after unloading.
    pub keep_warm: bool,
    /// The server never simulates this tier's colliders (`colliders::server_collides`: HL's
    /// HLOD shells never collide, and the server streams only regions with world.json bounds): they go on
    /// `shared::net::CLIENT_ONLY_LAYER`, so the predicted player and flight sweeps ignore them
    /// (collision-2: the wooden bridge's 58 m `SM_HW_WoodenBridge_EXT_Proxy_Alpha` hull under the
    /// deck rolled the local player back ~100 times per 5 s). Camera / offline collision keep them.
    pub client_only_collision: bool,
    /// rc176 fade: spawn held and dither in once complete and shown (`world::fade`); the streamer
    /// sets it for tiers that arrive while the world is on screen.
    pub fade_in: bool,
}

impl Default for TierOptions {
    fn default() -> Self {
        TierOptions { collision: true, look: TierLook::LightsOnly, priority: 0.0, unbudgeted: false, keep_warm: true, client_only_collision: false, fade_in: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierPhase {
    /// Waiting for a loading slot ([`TierSettings::max_loading`]).
    Queued,
    Parsing,
    /// glbs loading on the asset server.
    Loading,
    Preparing,
    Spawning,
    /// Waiting for layer loaders.
    Layers,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollisionPhase {
    Off,
    Building,
    On,
}

/// Wall-clock milestones of one load, ms since [`Tiers::load`].
#[derive(Clone, Debug, Default)]
pub struct TierTiming {
    /// rc175: when its parse started (waiting for a loading slot before that).
    pub queued_ms: f32,
    pub parse_ms: f32,
    pub assets_ms: f32,
    pub prepared_ms: f32,
    pub spawned_ms: f32,
    pub ready_ms: f32,
    pub collision_ms: f32,
    /// Main-thread time this tier spent inside the budgeted work.
    pub work_ms: f32,
    /// Frames that did work for it.
    pub frames: u32,
    /// Came from the warm LRU.
    pub warm: bool,
}

/// Written by the loader; fields are for consumers (the streamer logs failures).
#[derive(Message, Clone, Debug)]
#[allow(dead_code)]
pub enum TierEvent {
    Ready { id: TierId, key: TierKey, timing: TierTiming, entities: usize },
    CollisionReady { id: TierId, key: TierKey, bodies: usize, ms: f32 },
    Unloaded { id: TierId, key: TierKey, entities: usize, warm: bool },
    Failed { id: TierId, key: TierKey, error: String },
}

#[derive(Resource, Clone, Debug)]
pub struct TierSettings {
    /// Main-thread time per frame for prepare/spawn/collider work, all tiers together.
    pub frame_budget_ms: f32,
    pub max_entities_per_frame: usize,
    /// Level colliders spawned per frame at most, all tiers together (perf hitch pass, 2026-10-30:
    /// avian digests new colliders in the next fixed ticks; ~100 a frame while flying or arriving by
    /// Floo made every tick 9-13 ms instead of ~1, and a long frame then ran 5-12 ticks). The
    /// streamer sets it: `usize::MAX` behind curtains and on the initial load, a steady cap otherwise.
    pub colliders_per_frame: usize,
    pub despawn_per_frame: usize,
    /// rc89 perf: main-thread ms one frame's despawn batch may take (`OPENHL_DESPAWN_BUDGET_MS`,
    /// default 3; 0 = only the per-frame count, rc88). The rest goes back to the queue's front.
    pub despawn_budget_ms: f32,
    /// Tiers kept warm (parsed + assets resident, no entities) after unloading.
    pub warm_tiers: usize,
    /// Tiers parsing/loading/preparing at once (bounds the RAM spike).
    pub max_loading: usize,
    /// Multiplies every LOD switch / cull distance (UE's `r.StaticMeshLODDistanceScale` inverse).
    pub lod_distance_scale: f32,
    pub layer_timeout_s: f32,
    /// Render entities skip Bevy's per-frame CPU visibility (`NoCpuCulling`): the GPU
    /// preprocess pass frustum- and LOD-range-culls them per view instead
    /// (docs/design/performance.md). Off by default: measured slower (every bin is then
    /// encoded in every shadow view); `OPENHL_GPU_CULLING=1` turns it on.
    pub gpu_culling: bool,
    /// Merge static translucent parts per (tier, cell, material) (see [`MERGE_CELL_M`]).
    /// `OPENHL_MERGE_TRANSLUCENT=0` turns it off.
    pub merge_translucent: bool,
    /// Skip `MM_Invisible` parts and fade translucent parts below
    /// [`TRANSLUCENT_MIN_SCREEN_SIZE`]. `OPENHL_DRAW_RULES=0` turns it off (A/B).
    pub draw_rules: bool,
    /// Shadow-caster rules: [`NO_SHADOW_BEYOND_M`] LODs and small foliage
    /// ([`SMALL_FOLIAGE_RADIUS_M`]) cast no sun shadow. `OPENHL_SHADOW_RULES=0` turns it off.
    pub shadow_rules: bool,
    /// Distance-stream parts HL culls (see `StreamCell`). `OPENHL_CELL_STREAM=0` turns it off.
    pub cell_stream: bool,
    /// Stream-cell entities spawned per frame at most (nearest cells first).
    pub cell_spawn_per_frame: usize,
    /// Draw the cache's static merge (`hlassets::export::merge`, rt format v8): merged meshes
    /// instead of their `"render": false` instances. `OPENHL_MERGED=0` draws the instances (A/B).
    pub merged_statics: bool,
    /// Honour HL's per-component shadow flag (`"shadow": false`, rt format v8).
    /// `OPENHL_HL_SHADOW_FLAGS=0` ignores it (A/B).
    pub hl_shadow_flags: bool,
    /// Tiers parsed from now on order their spawns nearest to this point first (instances by
    /// their nearest transform, each instance's transforms by distance). Set every frame by the
    /// streamer; None = file order.
    pub spawn_focus: Option<Vec3>,
    /// rc175 near pop-in: a tier whose load priority is under this (m; the room the player is in,
    /// the rooms behind the door ahead, regions this close) is *near*. Near tiers may parse beyond
    /// [`Self::max_loading`] (up to [`Self::near_lane_extra`] more) and spawn with
    /// [`Self::near_spawn_bonus`] extra entities a frame. `OPENHL_NEAR_LANE_M=0` = off.
    pub near_lane_m: Option<f32>,
    pub near_lane_extra: usize,
    /// HL's `s.PriorityLevelStreamingActorsUpdateExtraTime` for the near tiers: entities a frame
    /// on top of [`Self::max_entities_per_frame`] that only near tiers may spend
    /// (`OPENHL_NEAR_SPAWN_PER_FRAME`, default 400; 0 = off).
    pub near_spawn_bonus: usize,
    /// rc175: prepare (glb walk, no entities) is bounded by the frame's time budget only. Before,
    /// it also needed entity budget, so a big room spawning first starved every tier in Prepare,
    /// and those held their loading slots (owner 11-28: rooms queued 10-15 s to parse).
    /// `OPENHL_PREPARE_TIME_ONLY=0` = old rule.
    pub prepare_time_only: bool,
}

/// Load priority under which a tier is near (see [`TierSettings::near_lane_m`]): the stream's
/// priority is the distance (m) to the player or the lead point; rooms the player is in or heads
/// for rank far below 0.
pub const NEAR_LANE_M: f32 = 60.0;

impl TierSettings {
    fn is_near(&self, priority: f32) -> bool {
        self.near_lane_m.is_some_and(|m| priority < m)
    }
}

impl Default for TierSettings {
    fn default() -> Self {
        TierSettings {
            frame_budget_ms: 2.0,
            max_entities_per_frame: 1200,
            colliders_per_frame: usize::MAX,
            // Bevy applies each spawn/despawn in the render world too (extraction,
            // specialization, queueing): bursts of thousands cost 20-80 ms frames.
            despawn_per_frame: std::env::var("OPENHL_DESPAWN_PER_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(1000),
            despawn_budget_ms: std::env::var("OPENHL_DESPAWN_BUDGET_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(3.0),
            warm_tiers: 6,
            max_loading: 3,
            lod_distance_scale: 1.0,
            layer_timeout_s: 30.0,
            gpu_culling: std::env::var("OPENHL_GPU_CULLING").is_ok_and(|v| v == "1"),
            merge_translucent: std::env::var("OPENHL_MERGE_TRANSLUCENT").map_or(true, |v| v != "0"),
            draw_rules: std::env::var("OPENHL_DRAW_RULES").map_or(true, |v| v != "0"),
            shadow_rules: std::env::var("OPENHL_SHADOW_RULES").map_or(true, |v| v != "0"),
            cell_stream: std::env::var("OPENHL_CELL_STREAM").map_or(true, |v| v != "0"),
            cell_spawn_per_frame: 600,
            merged_statics: std::env::var("OPENHL_MERGED").map_or(true, |v| v != "0"),
            hl_shadow_flags: std::env::var("OPENHL_HL_SHADOW_FLAGS").map_or(true, |v| v != "0"),
            spawn_focus: None,
            near_lane_m: match std::env::var("OPENHL_NEAR_LANE_M").ok().and_then(|v| v.trim().parse::<f32>().ok()) {
                Some(m) if m <= 0.0 => None,
                Some(m) => Some(m),
                None => Some(NEAR_LANE_M),
            },
            near_lane_extra: 2,
            near_spawn_bonus: std::env::var("OPENHL_NEAR_SPAWN_PER_FRAME").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(400),
            prepare_time_only: std::env::var("OPENHL_PREPARE_TIME_ONLY").map_or(true, |v| v.trim() != "0"),
        }
    }
}

// --- layer plugin API -------------------------------------------------------

/// Triggered (observer event) when a tier holding a registered layer file loads.
#[derive(Event, Clone, Debug)]
#[allow(dead_code)] // layer-plugin API: not every field is read by every layer
pub struct LoadLayer {
    pub tier: TierId,
    pub key: TierKey,
    /// File name as registered, e.g. `terrain.json`.
    pub name: String,
    /// Absolute path of the layer file.
    pub file: PathBuf,
    pub tier_dir: PathBuf,
    /// Resolved `asset_root` (shared pools: meshes/, materials/).
    pub asset_dir: PathBuf,
    /// Asset-server prefix of `asset_dir` (`hlworldN://sub/dir/`), if under a registered root.
    pub asset_prefix: Option<String>,
    pub collision: bool,
}

/// Triggered when a tier with this layer unloads (its `TierMember` entities are despawned for you).
#[derive(Event, Clone, Debug)]
#[allow(dead_code)] // layer-plugin API
pub struct UnloadLayer {
    pub tier: TierId,
    pub key: TierKey,
    pub name: String,
}

/// Triggered when the tier's collision is switched.
#[derive(Event, Clone, Debug)]
#[allow(dead_code)] // layer-plugin API
pub struct LayerCollision {
    pub tier: TierId,
    pub key: TierKey,
    pub name: String,
    pub on: bool,
}

/// Written by a layer plugin once its layer of `tier` is spawned.
#[derive(Message, Clone, Debug)]
pub struct LayerReady {
    pub tier: TierId,
    pub name: String,
}

/// Layer file names with a loader.
#[derive(Resource, Default, Clone, Debug)]
pub struct LayerRegistry(pub Vec<String>);

pub trait TierLayerAppExt {
    /// Declares a layer file name (`terrain.json`) that some plugin loads via [`LoadLayer`].
    fn register_tier_layer(&mut self, file_name: &str) -> &mut Self;
}

impl TierLayerAppExt for App {
    fn register_tier_layer(&mut self, file_name: &str) -> &mut Self {
        self.init_resource::<LayerRegistry>();
        let mut r = self.world_mut().resource_mut::<LayerRegistry>();
        if !r.0.iter().any(|n| n.eq_ignore_ascii_case(file_name)) {
            r.0.push(file_name.to_owned());
        }
        self
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub(crate) fn build(app: &mut App) {
    app.add_message::<TierEvent>()
        .add_message::<LayerReady>()
        .init_resource::<Tiers>()
        .init_resource::<TierIndex>()
        .add_observer(on_member_added)
        .add_observer(on_member_removed)
        .init_resource::<TierSettings>()
        .init_resource::<LayerRegistry>()
        .init_resource::<SingleLevel>()
        .init_resource::<super::lodpark::LodParkStats>()
        .init_resource::<super::lodpark::ParkFocus>()
        .add_systems(Update, (super::lodpark::unpark_shown, super::lodpark::park_lods).chain().after(TierSystems))
        // rc176 fade: the clock before the streamer, the parts' fades once everything has asked.
        .add_systems(PreUpdate, super::fade::tick)
        .add_systems(PostUpdate, super::fade::apply_marks)
        .add_systems(
            Update,
            (start_single_level, process_unloads, drop_far_warm, progress, strip_glb_scenes, stream_cells, lod0_residency, rebuild_merged, despawn_queue, sync_single_level)
                .chain()
                .in_set(TierSystems),
        );
}

/// The tier systems (Update); the streaming manager runs before them.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TierSystems;

// ---------------------------------------------------------------------------
// level.json / sidecars
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug, Default)]
pub(crate) struct LevelJson {
    #[serde(default)]
    pub format: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub meshes: HashMap<String, MeshRef>,
    #[serde(default)]
    pub instances: Vec<InstanceJson>,
    #[serde(default)]
    pub lights: Vec<Value>,
    #[serde(default)]
    pub player_start: Option<Vec<f32>>,
    /// UE point (cm) at glTF (0,0,0).
    #[serde(default)]
    pub origin_ue_cm: Option<Vec<f32>>,
    /// Relative dir (from the level.json dir) that mesh/sidecar/material paths resolve against.
    #[serde(default)]
    pub asset_root: Option<String>,
    /// HL's invisible player blockers (`colliders::blocker`; GATHER_VERSION 3 exports): collision only.
    #[serde(default)]
    pub blockers: Vec<Value>,
}

#[derive(Deserialize, Debug)]
pub(crate) struct MeshRef {
    pub glb: String,
    #[serde(default)]
    pub sidecar: Option<String>,
    /// HL mesh package path (`/Engine/BasicShapes/Plane`): `gates::record_is_lighting_card`.
    #[serde(default)]
    pub path: String,
}

fn yes() -> bool {
    true
}

// The exporter's permanent-boundary / run-time-gate / light-card rules (`hlassets::decode::gates`,
// std only; also compiled into `shared::worldcol` for the server), here for every target.
#[path = "../../../hlassets/src/decode/gates.rs"]
pub(crate) mod gates;

/// Drops run-time gate blockers and turns off the collision of what [`gates::record_never_collides`]
/// names (light-blocker cards, portrait passages, VT path ribbons; the exporter's rules, no-ops on
/// caches exported with them). The server applies the same rule (`shared::worldcol::drop_gated`).
pub(crate) fn drop_gated(json: &mut LevelJson) -> usize {
    let before = json.blockers.len();
    json.blockers.retain(|b| {
        let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("");
        gates::blocker_record_gate(s("source"), s("class")).is_none()
    });
    let mut n = before - json.blockers.len();
    for inst in json.instances.iter_mut().filter(|i| i.collision) {
        if gates::record_never_collides(&inst.source, json.meshes.get(&inst.mesh).map_or("", |m| m.path.as_str())) {
            inst.collision = false;
            n += inst.transforms.len();
        }
    }
    n
}

#[derive(Deserialize, Debug, Clone, Copy)]
pub(crate) struct Cull {
    pub start_m: f32,
    pub end_m: f32,
}

#[derive(Deserialize, Debug)]
pub(crate) struct InstanceJson {
    pub mesh: String,
    #[serde(default)]
    pub materials: Vec<Option<String>>,
    pub transforms: Vec<Vec<f32>>,
    #[serde(default = "yes")]
    pub collision: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub cull: Option<Cull>,
    /// HL's `CastShadow && bCastDynamicShadow` (rt format v8; absent = casts).
    #[serde(default = "yes")]
    pub shadow: bool,
    /// false: drawn by a merged mesh of the cache's static merge (rt format v8); the record is
    /// still read for collision.
    #[serde(default = "yes")]
    pub render: bool,
    /// HL's invisible collision meshes (`SM_HM_Streets_*_COL`, the real Hogsmeade floors): the
    /// exporter keeps them for the server / colliders only. Never drawn, merged or not.
    #[serde(default)]
    pub collision_only: bool,
    /// HL `SeasonSelectorComponent` (rt format v8): the seasons this part exists in (absent = all).
    #[serde(default)]
    pub seasons_only: Option<Vec<String>>,
    /// HL `SeasonSelectorComponent`: per season, slot materials replacing `materials` (null = keep).
    #[serde(default)]
    pub season_materials: Option<HashMap<String, Vec<Option<String>>>>,
}

/// `OPENHL_SEASON_SELECTORS=0`: ignore HL's per-component season selectors (A/B; every
/// seasonal variant then draws, as before rt format v8).
fn season_selectors() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SEASON_SELECTORS").map_or(true, |v| v != "0"))
}

/// `OPENHL_DEBUG_HIDE_MESH`: comma-separated substrings of mesh keys or material names never spawned.
fn debug_hidden(inst: &InstanceJson) -> bool {
    static V: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let v = V.get_or_init(|| std::env::var("OPENHL_DEBUG_HIDE_MESH").map(|s| s.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect()).unwrap_or_default());
    !v.is_empty()
        && v.iter().any(|x| inst.mesh.to_lowercase().contains(x) || inst.materials.iter().flatten().any(|m| m.to_lowercase().contains(x)))
}

impl InstanceJson {
    /// Does this part exist in `season` (docs/design/M4d-seasons.md)?
    pub fn in_season(&self, season: &str) -> bool {
        !season_selectors()
            || self.seasons_only.as_ref().is_none_or(|s| s.iter().any(|x| x == season))
    }

    /// The material of `slot` in `season` (seasonal swap, else the placed override).
    pub fn slot_material(&self, slot: usize, season: &str) -> Option<String> {
        self.season_materials
            .as_ref()
            .filter(|_| season_selectors())
            .and_then(|m| m.get(season))
            .and_then(|v| v.get(slot).cloned().flatten())
            .or_else(|| self.materials.get(slot).cloned().flatten())
    }
}

#[derive(Debug, Clone)]
struct LodRef {
    index: u32,
    screen_size: f32,
    /// asset-root-relative glb path.
    glb: String,
}

/// Parsed sidecar (only what the loader uses).
#[derive(Debug, Default)]
struct Sidecar {
    material_slots: Vec<String>,
    shapes: Vec<Shape>,
    use_trimesh: bool,
    has_collision: bool,
    /// A decorative trimesh fallback ([`colliders::decorative_trimesh`]) or one HL gives no pawn collision
    /// ([`colliders::no_simple_collision`]): no pawn collider.
    decorative: bool,
    bounds: Option<(Vec3, Vec3)>,
    /// Contract `lods` objects (legacy string lists are ignored: no screen sizes).
    lods: Vec<LodRef>,
}

fn read_sidecar(path: &Path, warnings: &mut Vec<String>) -> anyhow::Result<Sidecar> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let v3 = |x: Option<&Value>| -> Option<Vec3> {
        let a = x?.as_array()?;
        let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
        Some(Vec3::new(f(0)?, f(1)?, f(2)?))
    };
    let mut s = Sidecar {
        material_slots: v
            .get("material_slots")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_owned()).collect())
            .unwrap_or_default(),
        bounds: v.get("bounds").and_then(|b| Some((v3(b.get("min"))?, v3(b.get("max"))?))),
        ..default()
    };
    if let Some(c) = v.get("collision").filter(|c| c.is_object()) {
        s.has_collision = true;
        s.use_trimesh = c.get("use_trimesh").and_then(Value::as_bool).unwrap_or(false);
        for sh in c.get("shapes").and_then(Value::as_array).into_iter().flatten() {
            match Shape::parse(sh) {
                Ok(x) => s.shapes.push(x),
                Err(e) => warnings.push(format!("{}: {e}", path.display())),
            }
        }
        // Same rule as the server (`shared::worldcol`), or prediction collides with a world the
        // server doesn't simulate.
        if colliders::never_collides(v.get("path").and_then(Value::as_str).unwrap_or("")) {
            s.has_collision = false;
        }
        if s.use_trimesh && s.shapes.is_empty() && (colliders::decorative_trimesh(v.get("path").and_then(Value::as_str).unwrap_or("")) || colliders::no_simple_collision(c)) {
            s.has_collision = false;
            s.decorative = true;
        }
    }
    for l in v.get("lods").and_then(Value::as_array).into_iter().flatten() {
        let (Some(glb), Some(ss)) = (l.get("glb").and_then(Value::as_str), l.get("screen_size").and_then(Value::as_f64)) else {
            continue;
        };
        let index = l.get("index").and_then(Value::as_u64).unwrap_or(s.lods.len() as u64) as u32;
        s.lods.push(LodRef { index, screen_size: ss as f32, glb: glb.replace('\\', "/") });
    }
    s.lods.sort_by_key(|l| l.index);
    Ok(s)
}

/// Lexically resolves `.` / `..` (no filesystem access).
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            PathComponent::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            PathComponent::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Files in a tier dir that are never layers.
const NOT_LAYERS: &[&str] = &[
    "level.json",
    "export_report.json",
    "tier_report.json",
    "terrain_report.json",
    "atmosphere.json",
];

struct Parsed {
    json: LevelJson,
    asset_dir: PathBuf,
    sidecars: HashMap<String, Sidecar>,
    layer_files: Vec<PathBuf>,
    /// Lowercase material name → class.
    mat_class: HashMap<String, MatClass>,
    /// RC34: lowercase names of the materials under `MM_LampInterior` / `MM_Candles` (a fixture's
    /// own glow) and the actors (`<Level>:<Actor>`) whose point / spot light HL exported switched
    /// off (`visible: false`: on at night only). See [`LampActor`].
    lamp_mats: HashSet<String>,
    night_actors: HashSet<String>,
    warnings: Vec<String>,
    ms: f32,
}

/// Orders a tier's spawn list nearest to `focus` first (WP-FL2, docs/research/flight-rendering.md):
/// each instance's transforms by distance, then the instances by their nearest transform, so a
/// tile entered on a broom fills in under the camera first instead of in file order. Runs on the
/// parse task. Order carries no meaning elsewhere (colliders and stream cells key by part).
fn sort_nearest(json: &mut LevelJson, focus: Vec3) {
    let d2 = |t: &[f32]| if t.len() >= 3 && t[..3].iter().all(|x| x.is_finite()) { Vec3::new(t[0], t[1], t[2]).distance_squared(focus) } else { f32::MAX };
    let mut keyed: Vec<(f32, InstanceJson)> = std::mem::take(&mut json.instances)
        .into_iter()
        .map(|mut inst| {
            let mut ts: Vec<(f32, Vec<f32>)> = std::mem::take(&mut inst.transforms).into_iter().map(|t| (d2(&t), t)).collect();
            ts.sort_by(|a, b| a.0.total_cmp(&b.0));
            let near = ts.first().map_or(f32::MAX, |t| t.0);
            inst.transforms = ts.into_iter().map(|t| t.1).collect();
            (near, inst)
        })
        .collect();
    // Stable: equal keys (e.g. no transforms) keep file order.
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
    json.instances = keyed.into_iter().map(|k| k.1).collect();
}

/// Background part of a load: every file read + JSON parse of the tier.
fn parse_tier(dir: PathBuf) -> anyhow::Result<Parsed> {
    let t0 = Instant::now();
    // `--direct`: materialise the tier from the game install on first use (no-op otherwise).
    super::direct::ensure(&dir)?;
    let file = dir.join("level.json");
    let mut warnings = vec![];
    let layer_files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && p.file_name().is_some_and(|n| !NOT_LAYERS.iter().any(|x| n.eq_ignore_ascii_case(x)))
        })
        .collect();
    let mut json: LevelJson = if file.is_file() {
        serde_json::from_str(&std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?)
            .with_context(|| format!("parsing {}", file.display()))?
    } else if !layer_files.is_empty() {
        LevelJson::default() // layer-only tier
    } else {
        anyhow::bail!("no level.json (or layer files) in {}", dir.display());
    };
    if json.format != 1 && file.is_file() {
        warnings.push(format!("level.json format {} (loader expects 1)", json.format));
    }
    let asset_dir = normalize(&match &json.asset_root {
        Some(r) => dir.join(r),
        None => dir.clone(),
    });
    let mut sidecars = HashMap::new();
    for (key, m) in &json.meshes {
        if let Some(s) = &m.sidecar {
            match read_sidecar(&asset_dir.join(s), &mut warnings) {
                Ok(x) => {
                    sidecars.insert(key.clone(), x);
                }
                Err(e) => warnings.push(format!("sidecar {s}: {e:#}")),
            }
        }
    }
    // Far lake/river proxy planes (SingleLayerWater) where the water layer draws the water.
    let dropped = super::water_proxy::filter(&mut json, &asset_dir, |k| sidecars.get(k).map(|s: &Sidecar| (s.bounds, s.material_slots.clone())));
    if dropped > 0 {
        info!("{}: {dropped} water proxy plane(s) under a water body skipped", dir.display());
    }
    // Run-time gate blockers and light-blocker cards never collide (docs/design/asset-gaps.md,
    // "Invisible walls"); the server drops the same ones (`shared::worldcol::drop_gated`).
    let gated = drop_gated(&mut json);
    if gated > 0 {
        info!("{}: {gated} gate blocker(s) / light card(s) not collided", dir.display());
    }
    // Material classes of every slot / override (for the draw-cost rules in `spawn_step`).
    let mut mat_class = HashMap::new();
    let mut lamp_mats = HashSet::new();
    let mat_dir = asset_dir.join("materials");
    let seasonal = json.instances.iter().flat_map(|i| i.season_materials.iter().flat_map(|m| m.values().flatten().flatten()));
    let names = sidecars.values().flat_map(|s| s.material_slots.iter()).chain(json.instances.iter().flat_map(|i| i.materials.iter().flatten())).chain(seasonal);
    for n in names {
        let key = n.to_lowercase();
        if !mat_class.contains_key(&key) {
            let (class, lamp) = classify_material(&mat_dir.join(format!("{n}.json")));
            if lamp {
                lamp_mats.insert(key.clone());
            }
            mat_class.insert(key, class);
        }
    }
    let night_actors = night_switched_actors(&json.lights);
    // UE-style async load: everything the main thread will need from disk for this tier is
    // read here (the materials pool listing and every material / texture sidecar JSON), so
    // `begin` and material building on the main thread do no file IO.
    for d in [mat_dir.clone(), dir.join("materials")] {
        if d.is_dir() {
            hlmaterial::scan_dir_background(&d);
        }
    }
    hlmaterial::prefetch_json(&mat_dir, mat_class.keys().map(String::as_str));
    Ok(Parsed { json, asset_dir, sidecars, layer_files, mat_class, lamp_mats, night_actors, warnings, ms: t0.elapsed().as_secs_f32() * 1000.0 })
}

/// How a material affects draw cost (read from the material JSON the same way
/// `hlmaterial` resolves it: the first `BlendMode` along the instance chain).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MatClass {
    #[default]
    Opaque,
    /// Translucent / additive / modulate: a sorted, unbatched draw per instance.
    Translucent,
    /// HL's `MM_Invisible` (NPC station markers, blockers): never drawn in HL. Also HL's
    /// raymarched volume-fog boxes (`MM_VolFog_3D`, additive): we have no volume-fog shader, and
    /// drawn as plain additive meshes they were the white boxes over Hogsmeade's streets.
    Invisible,
    /// HL's runtime-virtual-texture path ribbons (v29w, [`VT_PATH_MASTER`]): never spawned; their
    /// LOD0 triangles go to the terrain's path overlay (`terrain/paths.rs`) instead.
    VtPath,
}

/// The material's class and whether it is a fixture's own glow ([`is_lamp_material_json`]).
fn classify_material(path: &Path) -> (MatClass, bool) {
    let Ok(v) = std::fs::read_to_string(path).map_err(|_| ()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|_| ())) else {
        return (MatClass::Opaque, false);
    };
    (classify_material_json(&v), is_lamp_material_json(&v))
}

/// RC34: the masters whose emissive HL's fixture blueprints switch per instance (`MM_LampInterior`
/// lamp glass, `MM_Candles` candles; the layers shader's MODE_LAMP / MODE_CANDLE).
fn is_lamp_material_json(v: &Value) -> bool {
    v.get("chain").and_then(Value::as_array).is_some_and(|chain| {
        chain
            .iter()
            .filter(|c| c.get("class").and_then(Value::as_str) == Some("Material"))
            .filter_map(|c| c.get("name").and_then(Value::as_str))
            .any(|n| n.eq_ignore_ascii_case("MM_LampInterior") || n.eq_ignore_ascii_case("MM_Candles"))
    })
}

/// `<Level>:<Actor>` of a `source` (`<Level>:<Actor>.<Component>`).
pub(crate) fn actor_key(source: &str) -> &str {
    let colon = source.find(':').map_or(0, |i| i + 1);
    source[colon..].find('.').map_or(source, |i| &source[..colon + i])
}

/// The actors whose point / spot light HL exported hidden: the day/night controller shows them
/// after dusk (`world::NightOnlyLight`); in the cache this is exactly `On During Day` false.
fn night_switched_actors(lights: &[Value]) -> HashSet<String> {
    lights
        .iter()
        .filter(|l| l.get("visible").and_then(Value::as_bool) == Some(false))
        .filter(|l| matches!(l.get("type").and_then(Value::as_str), Some("point" | "spot")))
        .filter_map(|l| l.get("source").and_then(Value::as_str))
        .map(|s| actor_key(s).to_owned())
        .collect()
}

/// RC34: on a level-drawn lamp-glass / candle part (a fixture's own glow): its actor, for
/// `objects::light::drive_emissive` (the fixture object's switch, else the night window when
/// `night_switched`). `OPENHL_LAMP_SWITCH=0` spawns none (RC33).
#[derive(Component, Clone, Debug)]
pub struct LampActor {
    pub key: std::sync::Arc<str>,
    pub night_switched: bool,
}

/// v29 (trailer QA #5/#10, the "brown quad"; render-44's "VT path ribbons" suspicion): HL's
/// Overland path ribbons — translucent spline/merged meshes under the
/// `MM_OL_[Coast_]VirtualTexturingPaths*` masters (`bHasRuntimeVirtualTextureOutput`), placed by
/// `BP_OL_[Coast_]VirtualTexturePaths` — are rendered into the landscape's runtime virtual texture
/// only: the components list the tile's RVTs and keep UE's default `VirtualTextureRenderPassType`
/// (Exclusive = main pass only where no RVT covers them, which never happens in HL). Drawn as plain
/// translucent meshes they hover over our heightfield and read, from a broom, as straight-edged
/// dark / red wedges over the hillsides. They class as [`MatClass::VtPath`]: never spawned, their
/// triangles painted into the terrain's path overlay (`terrain/paths.rs`) the way HL's RVT pass
/// paints the ground; `OPENHL_VT_PATHS=1` draws them as meshes as before (A/B), `=0` neither.
const VT_PATH_MASTER: &str = "VirtualTexturingPath";

fn classify_material_json(v: &Value) -> MatClass {
    let Some(chain) = v.get("chain").and_then(Value::as_array) else { return MatClass::Opaque };
    const NEVER_DRAWN: [&str; 2] = ["MM_Invisible", "MM_VolFog_3D"];
    let name_of = |c: &Value| c.get("name").and_then(Value::as_str).map(str::to_owned);
    if chain.iter().filter_map(name_of).any(|n| NEVER_DRAWN.iter().any(|x| n.eq_ignore_ascii_case(x))) {
        return MatClass::Invisible;
    }
    // render-129 (1d / 1a): any volume-domain master (`MaterialDomain` MD_Volume, e.g.
    // `MM_3D_VolumetricFog`, the Herbology_Forgotten_Dungeon fog spheres' MIDs) is only voxelized
    // into UE's volumetric fog, never rasterized. Drawn as plain lit additive surfaces (white base,
    // no opacity) they washed the whole screen white / pale blue whenever the camera looked
    // through them (scene metered at EV100 ~17 in a dungeon) and stacked past f16 into the
    // black / inverted NaN blocks. `OPENHL_DRAW_VOLUME_DOMAIN=1` draws them as before (A/B).
    let volume_domain = chain.iter().any(|c| c.get("MaterialDomain").and_then(Value::as_str) == Some("MD_Volume"));
    if volume_domain && !std::env::var("OPENHL_DRAW_VOLUME_DOMAIN").is_ok_and(|v| v == "1") {
        return MatClass::Invisible;
    }
    // The masters only (a path MI inherits the name; an unrelated MI never carries it).
    let master_vt_path = chain
        .iter()
        .filter(|c| c.get("class").and_then(Value::as_str) == Some("Material"))
        .filter_map(name_of)
        .any(|n| n.to_ascii_lowercase().contains(&VT_PATH_MASTER.to_ascii_lowercase()));
    if master_vt_path && crate::terrain::paths::mode() != crate::terrain::paths::Mode::Meshes {
        return MatClass::VtPath;
    }
    let blend = chain.iter().find_map(|c| {
        c.get("overrides").and_then(|o| o.get("BlendMode")).or_else(|| c.get("BlendMode")).and_then(Value::as_str)
    });
    match blend {
        Some("BLEND_Translucent" | "BLEND_Additive" | "BLEND_Modulate") => MatClass::Translucent,
        _ => MatClass::Opaque,
    }
}

/// Translucent parts fade out below this screen size (fraction of the viewport
/// height), UE's decal `FadeScreenSize` default: each one is a sorted, unbatched
/// draw, so hundreds of distant few-pixel decals cost more CPU than the whole
/// opaque scene (docs/design/performance.md).
const TRANSLUCENT_MIN_SCREEN_SIZE: f32 = 0.01;

/// LODs that only appear beyond this distance cast no shadow: the sun's cascades end
/// at 150 m (render presets, High) and a caster this far out can't reach into
/// them (a ~100 m tower's shadow at HL's sun elevation is ~120 m long). Saves the
/// per-cascade CPU visibility test on every far LOD (docs/design/performance.md).
const NO_SHADOW_BEYOND_M: f32 = 300.0;

/// `source` prefix of the cache's merged meshes (`hlassets::export::merge::SOURCE_PREFIX`).
const MERGED_SOURCE_PREFIX: &str = "Merged:";

/// Instanced-foliage records smaller than this (bounding radius, m: grass, flowers,
/// ferns, pebbles) cast no sun shadow, as HL's foliage types (`bCastDynamicShadow`
/// off); trees keep theirs.
const SMALL_FOLIAGE_RADIUS_M: f32 = 2.0;

/// level.json `player_start` → (feet, Bevy yaw).
pub(crate) fn player_start(p: &[f32]) -> Option<(Vec3, f32)> {
    if p.len() < 3 {
        return None;
    }
    // yaw_deg is a glb-space rotation about +Y (the exporter already negated
    // UE's yaw); the unrotated facing is +X (UE forward), so the facing is
    // R_y(yaw)·X = (cos, 0, −sin). As a Bevy yaw (0 = looking down −Z):
    let yaw = p.get(3).copied().unwrap_or(0.0).to_radians();
    let fwd = Vec3::new(yaw.cos(), 0.0, -yaw.sin());
    Some((Vec3::new(p[0], p[1], p[2]), f32::atan2(-fwd.x, -fwd.z)))
}

// ---------------------------------------------------------------------------
// glb preparation
// ---------------------------------------------------------------------------

/// One renderable piece of a mesh glb, in mesh-local space.
#[derive(Clone)]
struct Part {
    node_tf: Affine3A,
    mesh: Handle<Mesh>,
    /// Default material name (glTF material name = UE slot material).
    material: Option<String>,
    /// Primitive index within its glTF mesh (slot fallback).
    prim: usize,
    /// Material slot index (by name in the sidecar, else primitive order).
    slot: usize,
    /// Local AABB (center, half extents).
    aabb: Option<(Vec3, Vec3)>,
}

/// Everything derived from one glb file.
struct GlbPrep {
    by_lod: BTreeMap<u32, Vec<Part>>,
    /// Nodes used for the trimesh (lowest-detail LOD present).
    collision_parts: Vec<(Affine3A, Handle<Mesh>)>,
}

/// One vertex layout for every world mesh (docs/design/render-performance.md): meshes without a
/// second UV set get a copy of the first, so they share pipelines and vertex slabs (multi-draw
/// batch sets) with the ones that have it. `OPENHL_UNIFY_UV1=0` turns it off (A/B).
fn unify_uv1() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_UNIFY_UV1").map_or(true, |v| v != "0"))
}

/// 16-bit indices for meshes under 65,536 vertices (`OPENHL_U16_INDICES=0` keeps 32-bit): the
/// exporter writes every glb with u32 indices, which were ~30 % of the 1.7 GB of mesh slabs in the
/// render-1 soak (docs/design/render-fidelity-plan.md §2.11). UE cooks 16-bit index buffers
/// wherever they fit, as here.
fn u16_indices() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_U16_INDICES").map_or(true, |v| v != "0"))
}

/// What [`prepare_pool_mesh`] would change: (UV1 copied from UV0, indices narrowed).
fn pool_mesh_needs(m: &Mesh) -> (bool, bool) {
    let uv1 = unify_uv1() && m.attribute(Mesh::ATTRIBUTE_UV_1).is_none() && m.attribute(Mesh::ATTRIBUTE_UV_0).is_some();
    let narrow = u16_indices() && matches!(m.indices(), Some(Indices::U32(_))) && m.count_vertices() <= u16::MAX as usize;
    (uv1, narrow)
}

/// One pass over a freshly loaded pool mesh: the shared UV1 layout and 16-bit indices.
fn prepare_mesh(meshes: &mut Assets<Mesh>, h: &Handle<Mesh>) {
    // (A mesh another tier shares and `meshmem` released was prepared long ago.)
    let Some(m) = meshes.get(h).filter(|m| crate::meshmem::readable(m)) else { return };
    if pool_mesh_needs(m) == (false, false) {
        return;
    }
    let Some(mut m) = meshes.get_mut(h) else { return };
    prepare_pool_mesh(&mut m);
}

/// [`prepare_mesh`] on the mesh itself (also applied to a pool mesh `meshmem` reads from its glb again).
pub(crate) fn prepare_pool_mesh(m: &mut Mesh) {
    let (uv1, narrow) = pool_mesh_needs(m);
    // (UV0 may be packed exact halves, `vpack`: the copy keeps its encoding.)
    if uv1 && let Some(uv @ (VertexAttributeValues::Float32x2(_) | VertexAttributeValues::Float16x2(_))) = m.attribute(Mesh::ATTRIBUTE_UV_0).cloned() {
        crate::vpack::insert_as(m, Mesh::ATTRIBUTE_UV_1, uv);
    }
    if narrow && let Some(Indices::U32(ix)) = m.indices() {
        let small: Vec<u16> = ix.iter().map(|&i| i as u16).collect();
        m.insert_indices(Indices::U16(small));
    }
}

/// `_LOD<n>` suffix of a node or mesh name.
fn lod_of(name: &str) -> Option<u32> {
    let i = name.to_ascii_uppercase().rfind("_LOD")?;
    name[i + 4..].parse().ok()
}

fn prepare_glb(gltf: &Gltf, nodes: &Assets<GltfNode>, gmeshes: &Assets<GltfMesh>, meshes: &Assets<Mesh>) -> GlbPrep {
    let mat_names: HashMap<AssetId<bevy::gltf::GltfMaterial>, String> =
        gltf.named_materials.iter().map(|(n, h)| (h.id(), n.to_string())).collect();
    // Walk from root nodes, accumulating transforms.
    let all: Vec<&GltfNode> = gltf.nodes.iter().filter_map(|h| nodes.get(h)).collect();
    let child: HashSet<usize> = all.iter().flat_map(|n| n.children.iter().filter_map(|h| nodes.get(h).map(|c| c.index))).collect();
    let mut stack: Vec<(&GltfNode, Affine3A, Option<u32>)> =
        all.iter().filter(|n| !child.contains(&n.index)).map(|n| (*n, Affine3A::IDENTITY, None)).collect();
    let mut found: Vec<(u32, Affine3A, &GltfMesh)> = vec![];
    while let Some((n, parent, lod)) = stack.pop() {
        let tf = parent * n.transform.compute_affine();
        let lod = lod.or_else(|| lod_of(&n.name));
        if let Some(m) = n.mesh.as_ref().and_then(|h| gmeshes.get(h)) {
            found.push((lod.or_else(|| lod_of(&m.name)).unwrap_or(0), tf, m));
        }
        for c in n.children.iter().filter_map(|h| nodes.get(h)) {
            stack.push((c, tf, lod));
        }
    }
    let max_lod = found.iter().map(|f| f.0).max().unwrap_or(0);
    let mut by_lod: BTreeMap<u32, Vec<Part>> = BTreeMap::new();
    let mut collision_parts = vec![];
    for (lod, tf, m) in &found {
        for (pi, p) in m.primitives.iter().enumerate() {
            let material = p.material.as_ref().and_then(|h| mat_names.get(&h.id())).cloned();
            let aabb = meshes.get(&p.mesh).and_then(|m| m.compute_aabb()).map(|a| (a.center.into(), a.half_extents.into()));
            by_lod.entry(*lod).or_default().push(Part { node_tf: *tf, mesh: p.mesh.clone(), material, prim: pi, slot: pi, aabb });
            if *lod == max_lod {
                collision_parts.push((*tf, p.mesh.clone()));
            }
        }
    }
    GlbPrep { by_lod, collision_parts }
}

enum Trimesh {
    None,
    Building(Task<Option<Collider>>),
    Done(Option<Collider>),
}

/// Per mesh key: LOD parts (slots resolved), bounds, collider caches.
struct MeshPrep {
    /// (parts, UE screen size) per LOD; [0] is LOD0 (screen size 1).
    lods: Vec<(Vec<Part>, f32)>,
    collision_parts: Vec<(Affine3A, Handle<Mesh>)>,
    /// Local bounding-sphere radius (sidecar bounds half diagonal, else LOD0 AABB).
    radius: f32,
    /// Mirrored-winding copies, by original mesh id.
    flipped: HashMap<AssetId<Mesh>, Handle<Mesh>>,
    trimesh: Trimesh,
    /// The trimesh with an instance scale baked into its vertices, by quantised scale (built
    /// off-thread; see [`collider_step`]).
    scaled: HashMap<[i32; 3], Trimesh>,
    /// Baked simple colliders by quantised scale.
    simple: HashMap<[i32; 3], (Option<Collider>, ShapeCounts)>,
    /// LOD0 lives in its own glb (the other LODs in theirs): it can be made non-resident while
    /// every instance is beyond LOD0 range (`lod0_residency`).
    lod0_glb: Option<String>,
    /// LOD1 lives in its own glb and a LOD2 exists (only with `lod0_glb`): evictable under VRAM
    /// pressure once LOD0 is gone (RC26 §10b, `lod0_residency`).
    lod1_glb: Option<String>,
}

/// Mesh copy with reversed triangle winding (for mirrored instances).
pub(crate) fn flipped_mesh(mesh: &Mesh) -> Mesh {
    let mut m = mesh.clone();
    let flip = |v: &mut Vec<u32>| v.as_chunks_mut::<3>().0.iter_mut().for_each(|t| t.swap(1, 2));
    match m.indices_mut() {
        Some(Indices::U32(v)) => flip(v),
        Some(Indices::U16(v)) => v.as_chunks_mut::<3>().0.iter_mut().for_each(|t| t.swap(1, 2)),
        None => {
            let n = m.count_vertices() as u32;
            let mut v: Vec<u32> = (0..n).collect();
            flip(&mut v);
            m.insert_indices(Indices::U32(v));
        }
    }
    m
}

/// What a trimesh collider is built from: the collision parts' vertices + triangles, and for
/// parts whose mesh `meshmem` released to the render world, where the task reads them again.
#[derive(Default)]
struct TrimeshSrc {
    verts: Vec<Vec3>,
    tris: Vec<[u32; 3]>,
    thaw: Vec<(Affine3A, crate::meshmem::ThawRef)>,
}

impl TrimeshSrc {
    /// No part is loaded right now.
    fn is_empty(&self) -> bool {
        self.verts.is_empty() && self.thaw.is_empty()
    }

    fn push(&mut self, tf: &Affine3A, pos: &[[f32; 3]], idx: impl Iterator<Item = u32>) {
        let base = self.verts.len() as u32;
        self.verts.extend(pos.iter().map(|p| tf.transform_point3(Vec3::from(*p))));
        let idx: Vec<u32> = idx.collect();
        self.tris.extend(idx.as_chunks::<3>().0.iter().map(|t| [base + t[0], base + t[1], base + t[2]]));
    }

    /// On a task: reads the released parts from their glbs, then builds the BVH.
    fn build(mut self) -> Option<Collider> {
        for (tf, r) in std::mem::take(&mut self.thaw) {
            match r.geometry() {
                Some((pos, idx)) => self.push(&tf, &pos, idx.into_iter()),
                None => error!("trimesh collider: a released mesh could not be read from its glb again; that part does not collide"),
            }
        }
        colliders::trimesh(self.verts, self.tris)
    }
}

/// The collision parts' data (main thread; glb reads and the BVH build run on a task).
fn trimesh_data(parts: &[(Affine3A, Handle<Mesh>)], meshes: &Assets<Mesh>, server: &AssetServer) -> TrimeshSrc {
    let mut src = TrimeshSrc::default();
    for (tf, h) in parts {
        let Some(m) = meshes.get(h) else { continue };
        if !crate::meshmem::readable(m) {
            match crate::meshmem::thaw_ref(server, h.id()) {
                Some(r) => src.thaw.push((*tf, r)),
                None => error!("trimesh collider: mesh {:?} has no data in the main world and no glb to read", server.get_path(h.id().untyped())),
            }
            continue;
        }
        let Some(VertexAttributeValues::Float32x3(pos)) = m.attribute(Mesh::ATTRIBUTE_POSITION) else { continue };
        match m.indices() {
            Some(i) => src.push(tf, pos, i.iter().map(|x| x as u32)),
            None => src.push(tf, pos, 0..pos.len() as u32),
        }
    }
    src
}

/// What a tier's mesh readers need beside `Assets<Mesh>`: the table of meshes released to the
/// render world (`meshmem`) and the asset server (a released mesh is read from its glb again).
struct MeshCtx<'a> {
    mem: Option<&'a mut crate::meshmem::MeshMem>,
    server: &'a AssetServer,
}

/// The mirrored copy of `src` ([`flipped_mesh`]): one per mesh, shared by every tier that
/// mirrors it.
fn flip_of(meshes: &mut Assets<Mesh>, cx: &mut MeshCtx, src: &Handle<Mesh>) -> Option<Handle<Mesh>> {
    if let Some(h) = cx.mem.as_mut().and_then(|m| m.flip(meshes, src.id())) {
        return Some(h);
    }
    let m = crate::meshmem::read(meshes, cx.mem.as_deref(), cx.server, src.id()).map(|m| flipped_mesh(&m))?;
    let h = meshes.add(m);
    if let Some(mem) = cx.mem.as_mut() {
        mem.note_flip(src.id(), h.id());
    }
    Some(h)
}

/// A spawned tier is done reading its pool meshes (colliders built, if it has any): their
/// main-world copies may go once nothing can change them (`meshmem`). Mirrored copies too.
fn offer_meshes(tier: &Tier, mem: &mut crate::meshmem::MeshMem) {
    for prep in tier.meshes.values() {
        for part in prep.lods.iter().flat_map(|(parts, _)| parts) {
            mem.release_when_idle(part.mesh.id());
        }
        for h in prep.flipped.values() {
            mem.release_unread(h.id());
        }
    }
}

fn quant(s: Vec3) -> [i32; 3] {
    (s * 10000.0).round().as_ivec3().to_array()
}

// ---------------------------------------------------------------------------
// LOD ranges
// ---------------------------------------------------------------------------

/// What to spawn for one LOD of one instance.
#[derive(Clone, PartialEq)]
pub enum LodSpawn {
    /// Not visible at any distance (beyond the cull distance).
    Skip,
    /// Always visible (no LODs, no cull).
    Always,
    Range(VisibilityRange),
}

impl std::fmt::Debug for LodSpawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LodSpawn::Skip => write!(f, "Skip"),
            LodSpawn::Always => write!(f, "Always"),
            LodSpawn::Range(r) => write!(f, "Range({:?} / {:?})", r.start_margin, r.end_margin),
        }
    }
}

/// Rounds a switch distance (fewer unique [`VisibilityRange`]s; they're deduplicated
/// in a GPU table).
fn quantize_m(d: f32) -> f32 {
    if d < 20.0 {
        (d * 2.0).round() / 2.0
    } else {
        let step = 10f32.powf(d.log10().floor() - 1.0);
        (d / step).round() * step
    }
}

/// Far end of "always visible" ranges.
const FAR: f32 = 1.0e7;

/// UE screen sizes → Bevy distance ranges for one instance.
///
/// UE picks LOD n while the bounding sphere's projected size
/// `max(P[0][0], P[1][1]) · r / d` ≥ `screen_size[n]` (ComputeBoundsScreenSize; the
/// size is a fraction of the viewport). With `k = 1 / tan(vfov/2)` of our camera
/// (`P[1][1]`, the larger term for landscape viewports) the switch to LOD n
/// happens at `d_n = k · r / screen_size[n]`. Each switch crossfades (Bevy dither)
/// over ±5 % of `d_n`; `cull` fades the last visible LOD out over `start..end`.
pub fn lod_ranges(screen_sizes: &[f32], radius: f32, k: f32, cull: Option<(f32, f32)>) -> Vec<LodSpawn> {
    let n = screen_sizes.len().max(1);
    if n == 1 && cull.is_none() {
        return vec![LodSpawn::Always];
    }
    let mut d = vec![0.0f32; n + 1];
    for i in 1..n {
        let s = screen_sizes[i].max(1e-4);
        d[i] = quantize_m(k * radius.max(0.01) / s).max(d[i - 1] + 0.5);
    }
    d[n] = FAR;
    let margin = |x: f32| {
        let m = (x * 0.05).max(0.25);
        (x - m)..(x + m)
    };
    let mut out = vec![];
    let mut done = false;
    for i in 0..n {
        if done {
            out.push(LodSpawn::Skip);
            continue;
        }
        let start = if i == 0 { 0.0..0.0 } else { margin(d[i]) };
        let mut end = if i + 1 == n { FAR..FAR } else { margin(d[i + 1]) };
        if let Some((cs, ce)) = cull {
            let (cs, ce) = (quantize_m(cs), quantize_m(ce.max(cs)));
            if start.end >= cs {
                out.push(LodSpawn::Skip);
                done = true;
                continue;
            }
            if end.start >= cs || i + 1 == n {
                end = cs..ce;
                done = true;
            }
        }
        // Bevy needs start_margin.end <= end_margin.start: fall back to abrupt switches.
        let (start, end) = if start.end > end.start {
            let s = (start.start + start.end) * 0.5;
            let e = (end.start + end.end) * 0.5;
            (s..s, e.max(s)..e.max(s))
        } else {
            (start, end)
        };
        out.push(LodSpawn::Range(VisibilityRange { start_margin: start, end_margin: end, use_aabb: false }));
    }
    out
}

// ---------------------------------------------------------------------------
// Tier records
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Colliders {
    /// (instance, transform) cursor.
    cursor: (usize, usize),
    /// Trimesh instances waiting for their mesh's task.
    waiting: HashMap<String, Vec<Transform>>,
    /// Scaled trimesh instances waiting for their scaled copy (mesh, quantised scale).
    waiting_scaled: HashMap<(String, [i32; 3]), Vec<Transform>>,
    ready: Vec<(Collider, Transform)>,
    /// HL's invisible player blockers waiting to spawn (on [`colliders::blocker_layers`]).
    ready_blockers: Vec<(Collider, Transform)>,
    started: Option<Instant>,
    bodies: usize,
    /// Where the build's time goes (transit-8: a dungeon's 7,646 colliders took 37 s): frames with
    /// a step, main-thread ms in the step, trimesh builds / scale bakes started, and frames that
    /// spawned nothing because everything left was waiting on those tasks.
    frames: u32,
    step_ms: f32,
    trimesh_tasks: u32,
    bake_tasks: u32,
    waiting_frames: u32,
    /// The level's invisible blockers went into `ready_blockers` (once per build), and how many.
    blockers_queued: bool,
    blockers: usize,
    /// Trimesh instances farther than [`collider_reach_m`] from the camera / player when the build
    /// passed them: built later, once one comes near ([`deferred_step`]).
    deferred: Vec<(String, Transform)>,
    /// Frames until the next [`deferred_step`] distance pass.
    deferred_wait: u32,
}

/// Parts of one merge bucket: (mesh, world affine).
type MergeParts = Vec<(Handle<Mesh>, Affine3A)>;

/// One loaded (or loading) tier.
pub struct Tier {
    pub id: TierId,
    pub key: TierKey,
    pub dir: PathBuf,
    pub opts: TierOptions,
    pub phase: TierPhase,
    pub collision: CollisionPhase,
    want_collision: bool,
    pub stats: LevelStats,
    pub timing: TierTiming,
    pub bounds: Option<(Vec3, Vec3)>,
    pub player_start: Option<(Vec3, f32)>,
    pub name: String,
    pub error: Option<String>,
    /// Render entities spawned.
    pub entities: usize,
    pub bodies: usize,
    requested: Instant,
    task: Option<Task<anyhow::Result<Parsed>>>,
    parsed: Option<Parsed>,
    prefix: Option<String>,
    /// glb (asset-root-relative path) → handle.
    glbs: HashMap<String, Handle<Gltf>>,
    glb_prep: HashMap<String, GlbPrep>,
    prep_queue: Vec<String>,
    /// Mesh keys whose LOD table is still to build (prepare is resumable).
    prep_keys: Option<Vec<String>>,
    meshes: HashMap<String, MeshPrep>,
    cursor: (usize, usize),
    lo: Vec3,
    hi: Vec3,
    materials_seen: HashSet<String>,
    /// Translucent parts waiting to be merged: (cell, material) → (mesh, world affine).
    merge: HashMap<(IVec3, String), MergeParts>,
    /// Distance-streamed parts by (cell, reach class).
    cells: HashMap<(IVec3, u8), StreamCell>,
    /// Parts of cells within the camera's reach not spawned yet (`stream_cells`; MAX until
    /// its first pass over this tier): a tier replacing another is complete only at 0.
    cells_near_pending: usize,
    colliders: Colliders,
    layers: Vec<(String, PathBuf)>,
    layers_pending: HashSet<String>,
    layers_since: Option<Instant>,
    /// Held while warm so textures stay resident.
    held_materials: Vec<Handle<StandardMaterial>>,
    /// When it went into the warm LRU ([`drop_far_warm`]).
    warm_since: Option<Instant>,
    begun: bool,
    /// Failed glbs were retried once (`progress`).
    glb_retried: bool,
    /// LOD0 residency per multi-LOD mesh key (`lod0_residency`).
    lod0: HashMap<String, Lod0Track>,
    /// HL's path ribbons this tier holds ([`MatClass::VtPath`]), for the terrain's path overlay.
    pub ribbons: Vec<std::sync::Arc<crate::terrain::paths::Ribbon>>,
    /// rc176: its level dither (`world::fade`).
    pub fade: super::fade::FadeState,
    /// Its meshes were offered to `meshmem` ([`offer_meshes`]) since it last spawned.
    meshes_offered: bool,
}

/// Every mesh asset a tier's prepared data holds.
fn tier_mesh_ids(t: &Tier) -> HashSet<AssetId<Mesh>> {
    t.meshes
        .values()
        .flat_map(|m| m.lods.iter().flat_map(|(parts, _)| parts.iter().map(|p| p.mesh.id())).chain(m.flipped.values().map(Handle::id)))
        .collect()
}

impl Tier {
    fn new(id: TierId, key: TierKey, dir: PathBuf, opts: TierOptions) -> Self {
        Tier {
            id,
            key,
            dir,
            want_collision: opts.collision,
            opts,
            phase: TierPhase::Queued,
            collision: CollisionPhase::Off,
            stats: LevelStats::default(),
            timing: TierTiming::default(),
            bounds: None,
            player_start: None,
            name: String::new(),
            error: None,
            entities: 0,
            bodies: 0,
            requested: Instant::now(),
            task: None,
            parsed: None,
            prefix: None,
            glbs: HashMap::new(),
            glb_prep: HashMap::new(),
            prep_queue: vec![],
            prep_keys: None,
            meshes: HashMap::new(),
            cursor: (0, 0),
            lo: Vec3::MAX,
            hi: Vec3::MIN,
            materials_seen: HashSet::new(),
            merge: HashMap::new(),
            cells: HashMap::new(),
            cells_near_pending: usize::MAX,
            colliders: Colliders::default(),
            layers: vec![],
            layers_pending: HashSet::new(),
            layers_since: None,
            held_materials: vec![],
            warm_since: None,
            begun: false,
            glb_retried: false,
            lod0: HashMap::new(),
            ribbons: vec![],
            fade: super::fade::FadeState::Off,
            meshes_offered: false,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.phase == TierPhase::Ready
    }

    /// rc176: spawning held (its parts dithered away until its fade-in starts).
    pub fn fade_held(&self) -> bool {
        matches!(self.fade, super::fade::FadeState::Held { .. })
    }

    /// rc176: on screen as far as the fade goes: not held, and past the point where HL lets the
    /// previous level start fading out (`DitherOutBias`).
    pub fn fade_shown(&self, now: f64) -> bool {
        match self.fade {
            super::fade::FadeState::Off => true,
            super::fade::FadeState::Held { .. } => false,
            super::fade::FadeState::In { at, .. } => now - at >= f64::from(super::fade::bias_s()),
        }
    }

    /// rc176: seconds since it became ready (None: not ready).
    pub fn ready_for_s(&self) -> Option<f32> {
        self.is_ready().then(|| (self.ms() - self.timing.ready_ms).max(0.0) / 1000.0)
    }

    /// The fade component its parts spawn with now.
    fn spawn_fade(&self) -> Option<bevy::pbr::OpenhlMeshFade> {
        super::fade::spawn_fade(self.fade)
    }

    /// Ready and everything within the camera's reach spawned (its distance-streamed cells
    /// too): only then may it replace another tier of its region without a hole.
    pub fn is_complete(&self) -> bool {
        self.is_ready() && self.cells_near_pending == 0
    }

    /// Ready and, if collision is wanted, colliders built.
    pub fn is_settled(&self) -> bool {
        self.is_ready() && (!self.want_collision || self.collision == CollisionPhase::On)
    }

    pub fn wants_collision(&self) -> bool {
        self.want_collision
    }

    /// Material names the tier's spawned parts use (for "is it drawn complete" checks).
    pub fn material_names(&self) -> &HashSet<String> {
        &self.materials_seen
    }

    fn ms(&self) -> f32 {
        self.requested.elapsed().as_secs_f32() * 1000.0
    }

    /// Back to "spawn from prepared data" (re-entering from the warm LRU).
    fn rewarm(&mut self, id: TierId, opts: TierOptions) {
        self.id = id;
        self.want_collision = opts.collision;
        self.opts = opts;
        self.requested = Instant::now();
        self.timing = TierTiming { warm: true, ..default() };
        self.phase = TierPhase::Queued;
        self.collision = CollisionPhase::Off;
        self.entities = 0;
        self.bodies = 0;
        self.cursor = (0, 0);
        self.lo = Vec3::MAX;
        self.hi = Vec3::MIN;
        self.colliders = Colliders::default();
        let st = std::mem::take(&mut self.stats);
        self.stats = LevelStats { meshes: st.meshes, meshes_failed: st.meshes_failed, parse_ms: st.parse_ms, ..default() };
        self.materials_seen.clear();
        self.merge.clear();
        self.cells.clear();
        self.cells_near_pending = usize::MAX;
        self.begun = false;
        self.layers_pending.clear();
        self.layers_since = None;
        self.meshes_offered = false;
    }
}

/// Every live entity of every tier, by tier id (kept by observers on [`TierMember`]), so
/// unloading or hiding a tier touches only its own entities — never a scan over the
/// whole world's hundreds of thousands (UE: a level's own component list).
#[derive(Resource, Default)]
pub struct TierIndex {
    pub members: HashMap<TierId, HashSet<Entity>>,
}

fn on_member_added(add: On<Add, TierMember>, q: Query<&TierMember>, mut ix: ResMut<TierIndex>) {
    if let Ok(m) = q.get(add.entity) {
        ix.members.entry(m.0).or_default().insert(add.entity);
    }
}

fn on_member_removed(rm: On<Remove, TierMember>, q: Query<&TierMember>, mut ix: ResMut<TierIndex>) {
    if let Ok(m) = q.get(rm.entity)
        && let Some(set) = ix.members.get_mut(&m.0)
    {
        set.remove(&rm.entity);
        if set.is_empty() {
            ix.members.remove(&m.0);
        }
    }
}

/// All tiers: the loader's state and API (see module docs).
#[derive(Resource, Default)]
pub struct Tiers {
    active: Vec<Tier>,
    /// Key → index into `active` (rebuilt when `active` changes).
    by_key: HashMap<TierKey, usize>,
    warm: VecDeque<Tier>,
    unloading: Vec<(Tier, bool)>,
    collider_drops: Vec<TierId>,
    despawn: VecDeque<Entity>,
    next_id: u32,
    /// Material/texture release is due (a warm tier was dropped).
    release_due: bool,
    /// Stream-cell parts within reach but not spawned yet.
    cells_pending: usize,
    world_merge: WorldMerge,
    /// Budget used last frame (ms) and entities spawned — for the debug overlay.
    pub last_frame_work_ms: f32,
    pub last_frame_entities: usize,
    /// Last despawn batch: entities and the main-thread ms its `despawn` calls took (the batch
    /// is one command, timed where it is applied), and the session's running totals
    /// (docs/design/transitions.md §6f: what the curtain's unload costs).
    pub last_despawn: (usize, f32),
    pub despawn_totals: (u64, f64, u64, f64),
    /// This frame's entity budget left after the tiers (stream cells use it).
    entities_left: usize,
    /// Tiers replaced by a reload of the same key from another dir (an Overland tile's LOD1 →
    /// LOD2, a seasonal proxy): they stay drawn until the replacement is complete (UE's level
    /// LOD swap: the old package goes once the new one is visible), then unload. Far-field;
    /// Opt-in `OPENHL_TIER_HOLD_OLD=1` (default: unload at once).
    retiring: Vec<(Tier, Instant)>,
    /// Tier ids `areas::apply_visibility` still keeps hidden or is still showing (written there
    /// every frame): a held (retiring) tier stays until its replacement is complete AND drawn.
    pub swap_held: std::collections::HashSet<u32>,
    /// rc176 fade: tiers fading out (no longer active), unloaded at the time given (`fade_now` s).
    fading: Vec<(Tier, f64)>,
    /// rc176 fade: fades to write onto every part of a tier (`fade::apply_marks`).
    pub(crate) fade_marks: Vec<(TierId, bevy::pbr::OpenhlMeshFade)>,
    /// rc176 fade: `Time` elapsed (s) and wrapped (the shader's `globals.time`) this frame (`fade::tick`).
    pub fade_now: f64,
    pub fade_wrapped: f32,
}

/// Far-field flicker (RC53 owner flight): an Overland tile's proxy switching LOD1 <-> LOD2 (~3.3 km)
/// unloaded the old level at once, so the far landscape tile was a hole for 0.4-11 s while the new
/// one queued and spawned (ol_hs_bs / ol_fo_bh in the owner's log). Now the old level stays drawn,
/// the new one spawns hidden (`areas::apply_visibility`), and they swap in one step once it is
/// complete: never a hole, never both half-drawn (the 2026-10-04 z-fight of `OPENHL_TIER_HOLD_OLD`).
/// `OPENHL_TIER_SWAP_ATOMIC=0` = the RC53 rule (unload at once).
pub fn atomic_reload() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TIER_SWAP_ATOMIC").map_or(true, |v| v != "0"))
}

/// `OPENHL_TIER_HOLD_OLD=1` (opt-in): a same-key reload from a new dir keeps the old tier drawn
/// until the new one is complete. Off by default: both versions drawn together (LOD1 + LOD2
/// landscape proxies, near-coplanar) can z-fight (2026-10-04 flicker report).
fn hold_old_on_reload() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TIER_HOLD_OLD").is_ok_and(|v| v == "1"))
}

/// Longest a replaced tier is held while its replacement loads.
const RETIRE_MAX_S: f32 = 15.0;

impl Tiers {
    /// Loads the tier in `dir` under `key` (no-op if already active from the same dir;
    /// options are updated). Re-uses the warm LRU when possible.
    pub fn load(&mut self, key: TierKey, dir: PathBuf, opts: TierOptions) -> TierId {
        if let Some(&i) = self.by_key.get(&key) {
            let t = &mut self.active[i];
            if t.dir == dir {
                t.opts.priority = opts.priority;
                return t.id;
            }
            let k = key.clone();
            if (hold_old_on_reload() || atomic_reload()) && t.is_ready() {
                // Keep it drawn until the replacement is complete (`release_retiring`).
                self.retire_any(&k);
                if let Some(i) = self.by_key.remove(&k) {
                    let old = self.active.swap_remove(i);
                    if let Some(moved) = self.active.get(i) {
                        self.by_key.insert(moved.key.clone(), i);
                    }
                    self.retiring.push((old, Instant::now()));
                }
            } else {
                self.unload(&k);
            }
        }
        // rc176: wanted back while fading out: it stays (drawn in full again at once).
        if let Some(i) = self.fading.iter().position(|(t, _)| t.key == key && t.dir == dir) {
            let (mut t, _) = self.fading.swap_remove(i);
            t.opts = opts;
            t.fade = super::fade::FadeState::Off;
            self.fade_marks.push((t.id, bevy::pbr::OpenhlMeshFade::NONE));
            let id = t.id;
            self.active.push(t);
            self.by_key.insert(key, self.active.len() - 1);
            return id;
        }
        self.next_id += 1;
        let id = TierId(self.next_id);
        let fade = if opts.fade_in && super::fade::enabled() { super::fade::FadeState::Held { since: self.fade_now } } else { super::fade::FadeState::Off };
        if let Some(i) = self.warm.iter().position(|t| t.key == key && t.dir == dir) {
            let mut t = self.warm.remove(i).expect("index");
            t.rewarm(id, opts);
            t.fade = fade;
            self.active.push(t);
        } else {
            let mut t = Tier::new(id, key.clone(), dir, opts);
            t.fade = fade;
            self.active.push(t);
        }
        self.by_key.insert(key, self.active.len() - 1);
        id
    }

    /// rc176: starts the fade-in of a held tier (complete and shown). Returns its start unit
    /// when it started now (the region's previous tier then fades out `fade::bias_units` later).
    pub fn start_fade_in(&mut self, key: &TierKey) -> Option<u16> {
        let (now, wrapped) = (self.fade_now, self.fade_wrapped);
        let &i = self.by_key.get(key)?;
        let t = &mut self.active[i];
        if !t.fade_held() {
            return None;
        }
        let start = bevy::pbr::OpenhlMeshFade::start_unit(wrapped);
        t.fade = super::fade::FadeState::In { start, at: now };
        let id = t.id;
        self.fade_marks.push((id, bevy::pbr::OpenhlMeshFade::fade_in(start)));
        Some(start)
    }

    /// rc176: unloads `key` after fading it out from `start` (a shader start unit, at most a
    /// few seconds ahead); `delay_s` is how far ahead that is. A tier not drawn yet (held or not
    /// ready) unloads at once.
    pub fn fade_out(&mut self, key: &TierKey, start: u16, delay_s: f32) {
        let drawn = self.get(key).is_some_and(|t| t.is_ready() && !t.fade_held());
        if !drawn || !super::fade::enabled() {
            self.unload(key);
            return;
        }
        self.retire_any(key);
        if let Some(i) = self.by_key.remove(key) {
            let t = self.active.swap_remove(i);
            if let Some(moved) = self.active.get(i) {
                self.by_key.insert(moved.key.clone(), i);
            }
            self.fade_marks.push((t.id, bevy::pbr::OpenhlMeshFade::fade_out(start)));
            let due = self.fade_now + f64::from(delay_s + super::fade::fade_s()) + 0.05;
            self.fading.push((t, due));
        }
    }

    /// rc176: [`Self::fade_out`] from now.
    pub fn fade_out_now(&mut self, key: &TierKey) {
        let start = bevy::pbr::OpenhlMeshFade::start_unit(self.fade_wrapped);
        self.fade_out(key, start, 0.0);
    }

    /// rc176: the previous tier of a swap fades out HL's `DitherOutBias` after its successor's
    /// fade-in began (`started`: the successor's start unit if it began now), else from now.
    pub fn fade_out_after(&mut self, key: &TierKey, started: Option<u16>) {
        match started {
            Some(s) => self.fade_out(key, bevy::pbr::OpenhlMeshFade::later(s, super::fade::bias_units()), super::fade::bias_s()),
            None => self.fade_out_now(key),
        }
    }

    pub(crate) fn active_mut(&mut self) -> impl Iterator<Item = &mut Tier> {
        self.active.iter_mut()
    }

    /// rc176: tiers fading out whose fade is over go to the unload queue.
    fn release_fading(&mut self) {
        let now = self.fade_now;
        let mut i = 0;
        while i < self.fading.len() {
            if self.fading[i].1 <= now {
                let (t, _) = self.fading.swap_remove(i);
                let warm = t.opts.keep_warm && t.parsed.is_some() && t.phase != TierPhase::Failed;
                self.unloading.push((t, warm));
            } else {
                i += 1;
            }
        }
    }

    /// Sends any held (replaced) tier of `key` to the unload queue.
    fn retire_any(&mut self, key: &TierKey) {
        let mut i = 0;
        while i < self.retiring.len() {
            if self.retiring[i].0.key == *key {
                let (t, _) = self.retiring.swap_remove(i);
                let warm = t.opts.keep_warm && t.parsed.is_some() && t.phase != TierPhase::Failed;
                self.unloading.push((t, warm));
            } else {
                i += 1;
            }
        }
    }

    /// Unloads held tiers whose replacement is complete (or failed, gone, or too slow).
    fn release_retiring(&mut self) {
        if self.retiring.is_empty() {
            return;
        }
        let done: Vec<TierKey> = self
            .retiring
            .iter()
            .filter(|(old, since)| {
                let new = self.by_key.get(&old.key).map(|&i| &self.active[i]);
                // Atomic swap: the replacement must also be on screen (areas no longer hides it).
                let drawn = |n: &Tier| !atomic_reload() || !self.swap_held.contains(&n.id.0);
                // rc176: a held replacement must have begun its fade-in.
                new.is_none_or(|n| (n.is_complete() && drawn(n) && !n.fade_held()) || n.phase == TierPhase::Failed) || since.elapsed().as_secs_f32() > RETIRE_MAX_S
            })
            .map(|(old, _)| old.key.clone())
            .collect();
        for k in done {
            // rc176: the held one fades out HL's `DitherOutBias` after the replacement's fade-in began.
            let start = self.by_key.get(&k).map(|&i| &self.active[i]).and_then(|n| match n.fade {
                super::fade::FadeState::In { start, at } => Some((start, (f64::from(super::fade::bias_s()) - (self.fade_now - at)).max(0.0) as f32)),
                _ => None,
            });
            match start {
                Some((s, left)) if super::fade::enabled() => {
                    let mut i = 0;
                    while i < self.retiring.len() {
                        if self.retiring[i].0.key == k {
                            let (t, _) = self.retiring.swap_remove(i);
                            if t.is_ready() {
                                self.fade_marks.push((t.id, bevy::pbr::OpenhlMeshFade::fade_out(bevy::pbr::OpenhlMeshFade::later(s, super::fade::bias_units()))));
                                let due = self.fade_now + f64::from(left + super::fade::fade_s()) + 0.05;
                                self.fading.push((t, due));
                            } else {
                                let warm = t.opts.keep_warm && t.parsed.is_some() && t.phase != TierPhase::Failed;
                                self.unloading.push((t, warm));
                            }
                        } else {
                            i += 1;
                        }
                    }
                }
                _ => self.retire_any(&k),
            }
        }
    }

    /// A replaced tier of `key` is still held drawn (an atomic same-key reload is in progress).
    pub fn replacing(&self, key: &TierKey) -> bool {
        self.retiring.iter().any(|(t, _)| t.key == *key)
    }

    /// Unloads (time-sliced despawn of its entities; kept warm if its options say so).
    pub fn unload(&mut self, key: &TierKey) {
        self.retire_any(key);
        if let Some(i) = self.by_key.remove(key) {
            let t = self.active.swap_remove(i);
            if let Some(moved) = self.active.get(i) {
                self.by_key.insert(moved.key.clone(), i);
            }
            let warm = t.opts.keep_warm && t.parsed.is_some() && t.phase != TierPhase::Failed;
            self.unloading.push((t, warm));
        }
    }

    pub fn unload_all(&mut self) {
        let keys: Vec<TierKey> = self.active.iter().map(|t| t.key.clone()).chain(self.retiring.iter().map(|(t, _)| t.key.clone())).collect();
        for k in keys {
            self.unload(&k);
        }
        // rc176: fading tiers go at once.
        for (t, _) in std::mem::take(&mut self.fading) {
            let warm = t.opts.keep_warm && t.parsed.is_some() && t.phase != TierPhase::Failed;
            self.unloading.push((t, warm));
        }
    }

    pub fn set_collision(&mut self, key: &TierKey, on: bool) {
        if let Some(&i) = self.by_key.get(key) {
            self.active[i].want_collision = on;
        }
    }

    /// Arrival readiness for the transit gate (docs/design/transitions.md): multi-LOD meshes
    /// whose LOD0 range reaches within `r` m of `p`, as (resident, total). LOD0 residency never
    /// evicts behind a curtain and reloads near the arrival point (`lod0_residency`).
    #[allow(dead_code)] // for the transit reveal gate (docs/design/transitions.md)
    pub fn lod0_readiness(&self, p: Vec3, r: f32) -> (usize, usize) {
        let (mut ok, mut n) = (0, 0);
        for t in &self.active {
            for tr in t.lod0.values() {
                if tr.pinned {
                    continue;
                }
                let d = tr.centers.iter().map(|c| c.distance(p)).fold(f32::MAX, f32::min);
                if d <= tr.reach + r {
                    n += 1;
                    ok += usize::from(tr.resident);
                }
            }
        }
        (ok, n)
    }

    pub fn get(&self, key: &TierKey) -> Option<&Tier> {
        self.by_key.get(key).map(|&i| &self.active[i])
    }

    /// The active tier with this id (layer plugins: look up their owner).
    #[allow(dead_code)]
    pub fn get_id(&self, id: TierId) -> Option<&Tier> {
        self.active.iter().find(|t| t.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Tier> {
        self.active.iter()
    }

    pub fn warm_keys(&self) -> impl Iterator<Item = &TierKey> {
        self.warm.iter().map(|t| &t.key)
    }

    /// Bytes of instance records the loaded and warm tiers keep from their parsed level files (the
    /// `mem:` line; an estimate: each record with its strings, one small block per transform; the
    /// sidecars and material tables beside them are not counted).
    pub fn level_data_bytes(&self) -> usize {
        let of = |t: &Tier| {
            t.parsed.as_ref().map_or(0, |p| {
                let instances: usize =
                    p.json.instances.iter().map(|i| size_of::<InstanceJson>() + i.mesh.len() + i.source.len() + i.materials.len() * 40 + i.transforms.iter().map(|t| 32 + t.len() * 4).sum::<usize>()).sum();
                instances + p.json.meshes.iter().map(|(k, m)| k.len() + m.glb.len() + m.path.len() + 120).sum::<usize>() + (p.json.lights.len() + p.json.blockers.len()) * 600
            })
        };
        self.active.iter().chain(self.warm.iter()).map(of).sum()
    }

    pub fn pending_despawns(&self) -> usize {
        self.despawn.len()
    }

    /// Drops the warm tiers `keep` doesn't want (a transition keeps those near its destination:
    /// they are what the player is about to need; the rest only holds VRAM). Returns how many.
    pub fn drop_warm_except(&mut self, keep: impl Fn(&TierKey) -> bool) -> usize {
        let before = self.warm.len();
        self.warm.retain(|t| keep(&t.key));
        let n = before - self.warm.len();
        if n > 0 {
            self.release_due = true;
        }
        n
    }

    /// Multi-LOD meshes of settled tiers whose LOD0 is evicted (`lod0_residency`) although `at` is
    /// within its LOD0 reach: what would draw at a lower LOD than it should there.
    pub fn lod0_missing_near(&self, at: Vec3) -> usize {
        self.lod0_missing_list(at, usize::MAX).len()
    }

    /// [`Self::lod0_missing_near`]'s meshes, as `tier: glb (settled?, reloading?)` (logs).
    pub fn lod0_missing_list(&self, at: Vec3, max: usize) -> Vec<String> {
        self.active
            .iter()
            .flat_map(|t| t.lod0.values().map(move |tr| (t, tr)))
            .filter(|(_, tr)| !tr.resident && !tr.pinned && !tr.spawns.is_empty() && tr.centers.iter().any(|c| c.distance(at) <= tr.reach))
            .take(max)
            .map(|(t, tr)| format!("{}: {} (tier settled {}, reload {})", t.key, tr.glb, t.is_settled(), if tr.reload.is_some() { "in flight" } else { "not started" }))
            .collect()
    }

    /// Mesh assets held by each warm tier (LOD parts + mirrored copies), LRU order (newest first).
    pub fn warm_mesh_sets(&self) -> Vec<(TierKey, HashSet<AssetId<Mesh>>)> {
        self.warm.iter().map(|t| (t.key.clone(), tier_mesh_ids(t))).collect()
    }

    /// Mesh assets the active tiers use (a warm tier's copy of these frees nothing).
    pub fn active_mesh_ids(&self) -> HashSet<AssetId<Mesh>> {
        self.active.iter().flat_map(tier_mesh_ids).collect()
    }

    /// RAM census (`OPENHL_RAM_CENSUS`): the glb assets the (active, warm) tiers hold, and the
    /// materials warm tiers hold.
    pub fn census_holders(&self) -> (Vec<AssetId<Gltf>>, Vec<AssetId<Gltf>>, Vec<AssetId<StandardMaterial>>) {
        let glbs = |t: &Tier| t.glbs.values().map(Handle::id).collect::<Vec<_>>();
        (
            self.active.iter().chain(self.unloading.iter().map(|x| &x.0)).chain(self.retiring.iter().map(|x| &x.0)).chain(self.fading.iter().map(|x| &x.0)).flat_map(glbs).collect(),
            self.warm.iter().flat_map(glbs).collect(),
            self.warm.iter().flat_map(|t| t.held_materials.iter().map(Handle::id)).collect(),
        )
    }

    /// Drops one warm tier (render lead v22: the VRAM guard drops them one at a time).
    pub fn drop_warm_key(&mut self, key: &TierKey) -> bool {
        let Some(i) = self.warm.iter().position(|t| &t.key == key) else { return false };
        self.warm.remove(i);
        self.release_due = true;
        true
    }

    /// Empties the warm LRU (its meshes / materials / textures are released once nothing else
    /// uses them). A long jump's curtain does this: the source's warm tiers would only hold VRAM
    /// while the destination loads (HL's `FastTravel.FreeStreamingPool`). Returns how many.
    pub fn drop_warm(&mut self) -> usize {
        let n = self.warm.len();
        if n > 0 {
            self.warm.clear();
            self.release_due = true;
        }
        n
    }

    /// Tiers still doing work (loading, spawning, building colliders, despawning).
    pub fn busy(&self) -> bool {
        !self.despawn.is_empty()
            || self.cells_pending > 0
            || !self.world_merge.dirty.is_empty()
            || !self.unloading.is_empty()
            || !self.retiring.is_empty()
            || !self.fading.is_empty()
            || self.active.iter().any(|t| {
                !matches!(t.phase, TierPhase::Ready | TierPhase::Failed) || (t.want_collision && t.collision != CollisionPhase::On)
            })
    }
}

// ---------------------------------------------------------------------------
// Single level (LoadLevel) on top of tiers
// ---------------------------------------------------------------------------

/// The tier backing `LoadLevel` (None in world mode).
#[derive(Resource, Default)]
struct SingleLevel {
    key: Option<TierKey>,
    reported: bool,
}

fn start_single_level(
    mut msgs: MessageReader<LoadLevel>,
    mut tiers: ResMut<Tiers>,
    mut single: ResMut<SingleLevel>,
    mut state: ResMut<LevelState>,
) {
    let Some(msg) = msgs.read().last().cloned() else { return };
    // Replaces any loaded level (and anything else the tier loader holds).
    tiers.unload_all();
    let dir = std::path::absolute(&msg.dir).unwrap_or(msg.dir.clone());
    let key = TierKey { region: "level".into(), tier: TierKind::Detail };
    tiers.load(
        key.clone(),
        dir.clone(),
        TierOptions { collision: true, look: TierLook::Owner, priority: -1.0, unbudgeted: true, keep_warm: false, client_only_collision: false, fade_in: false },
    );
    *single = SingleLevel { key: Some(key), reported: false };
    *state = LevelState { phase: LevelPhase::Loading, dir: Some(dir), ..default() };
}

fn sync_single_level(mut single: ResMut<SingleLevel>, tiers: Res<Tiers>, mut state: ResMut<LevelState>) {
    let Some(key) = single.key.clone() else { return };
    if single.reported {
        return;
    }
    let Some(t) = tiers.get(&key) else { return };
    match t.phase {
        TierPhase::Failed => {
            error!("level {}: {}", t.dir.display(), t.error.as_deref().unwrap_or("?"));
            state.phase = LevelPhase::Failed;
            state.error = t.error.clone();
            single.reported = true;
        }
        TierPhase::Ready if t.is_settled() => {
            let mut st = t.stats.clone();
            st.spawn_ms = t.timing.ready_ms.max(t.timing.collision_ms);
            for w in &st.warnings {
                warn!("level: {w}");
            }
            info!(
                "level {} spawned in {:.0} ms (parse {:.0}, glbs {:.0}, prepare {:.0}, visuals {:.0} ms; {:.0} ms main-thread work over {} frames)\n{st}",
                t.name, st.spawn_ms, t.timing.parse_ms, t.timing.assets_ms, t.timing.prepared_ms, t.timing.spawned_ms, t.timing.work_ms, t.timing.frames
            );
            state.name = t.name.clone();
            state.player_start = t.player_start;
            state.bounds = t.bounds;
            state.stats = st;
            state.phase = LevelPhase::Ready;
            single.reported = true;
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Systems
// ---------------------------------------------------------------------------

type MemberData = (Option<&'static MeshMaterial3d<StandardMaterial>>, Has<LevelCollider>);

/// Collects the entities of unloaded tiers (and colliders being dropped) into the
/// despawn queue; moves unloaded tiers into the warm LRU.
fn process_unloads(
    mut commands: Commands,
    mut tiers: ResMut<Tiers>,
    settings: Res<TierSettings>,
    index: Res<TierIndex>,
    members: Query<MemberData>,
    mut events: MessageWriter<TierEvent>,
) {
    let t = &mut *tiers;
    t.release_retiring();
    t.release_fading();
    // Collision switched off: drop the colliders.
    let mut drops: Vec<TierId> = vec![];
    for tier in &mut t.active {
        if !tier.want_collision && tier.collision != CollisionPhase::Off {
            drops.push(tier.id);
            tier.collision = CollisionPhase::Off;
            tier.colliders = Colliders::default();
            tier.bodies = 0;
            for (name, _) in &tier.layers {
                commands.trigger(LayerCollision { tier: tier.id, key: tier.key.clone(), name: name.clone(), on: false });
            }
        }
    }
    t.collider_drops.extend(drops);
    if t.unloading.is_empty() && t.collider_drops.is_empty() {
        return;
    }
    let unloading: Vec<(Tier, bool)> = std::mem::take(&mut t.unloading);
    let ids: HashMap<TierId, usize> = unloading.iter().enumerate().map(|(i, (x, _))| (x.id, i)).collect();
    let coll: HashSet<TierId> = t.collider_drops.drain(..).collect();
    let mut held: Vec<Vec<Handle<StandardMaterial>>> = vec![vec![]; unloading.len()];
    let mut seen: Vec<HashSet<AssetId<StandardMaterial>>> = vec![HashSet::new(); unloading.len()];
    let mut counts = vec![0usize; unloading.len()];
    // Only the tiers' own entities (TierIndex), never a scan over every tier member.
    for (&id, &i) in &ids {
        for &e in index.members.get(&id).into_iter().flatten() {
            t.despawn.push_back(e);
            counts[i] += 1;
            if let Ok((Some(mat), _)) = members.get(e)
                && unloading[i].1
                && seen[i].insert(mat.id())
            {
                held[i].push(mat.0.clone());
            }
        }
    }
    for id in &coll {
        for &e in index.members.get(id).into_iter().flatten() {
            if members.get(e).is_ok_and(|(_, is_coll)| is_coll) {
                t.despawn.push_back(e);
            }
        }
    }
    for (i, (mut tier, warm)) in unloading.into_iter().enumerate() {
        t.world_merge.remove(tier.id);
        for (name, _) in &tier.layers {
            commands.trigger(UnloadLayer { tier: tier.id, key: tier.key.clone(), name: name.clone() });
        }
        crate::world::floors::clear(&tier.key.to_string());
        info!("tier {} unloaded ({} entities{})", tier.key, counts[i], if warm { ", kept warm" } else { "" });
        events.write(TierEvent::Unloaded { id: tier.id, key: tier.key.clone(), entities: counts[i], warm });
        if warm {
            tier.held_materials = std::mem::take(&mut held[i]);
            tier.task = None;
            tier.warm_since = Some(Instant::now());
            t.warm.push_front(tier);
        } else {
            t.release_due = true;
        }
    }
    while t.warm.len() > settings.warm_tiers {
        if let Some(old) = t.warm.pop_back() {
            info!("tier {} dropped from the warm cache", old.key);
        }
        t.release_due = true;
    }
}

/// Perf-2 (asset retention): `OPENHL_WARM_TIER_FAR_M=<m>` (default 250; `0` = off, the count-only
/// LRU) and `OPENHL_WARM_TIER_AGE_S=<s>` (default 60). A warm tier that has been warm that long and
/// whose bounds are that far from the streaming focus is dropped: the LRU is for stepping back
/// into a place, and a tier kept for a place left far behind held its meshes, materials and
/// textures (and the GPU trackers sized by them) for the rest of the session.
fn warm_far_rule() -> Option<(f32, f32)> {
    static V: std::sync::OnceLock<Option<(f32, f32)>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let f = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(d);
        let m = f("OPENHL_WARM_TIER_FAR_M", 250.0);
        (m > 0.0).then(|| (m, f("OPENHL_WARM_TIER_AGE_S", 60.0).max(0.0)))
    })
}

/// Distance from `p` to an AABB (0 inside).
fn aabb_dist(p: Vec3, (lo, hi): (Vec3, Vec3)) -> f32 {
    (p - p.clamp(lo, hi)).length()
}

/// Drops warm tiers left far behind ([`warm_far_rule`]); checked twice a second.
fn drop_far_warm(mut tiers: ResMut<Tiers>, focus: Option<Res<super::stream::StreamFocus>>, mut next: Local<Option<Instant>>) {
    let Some((far_m, age_s)) = warm_far_rule() else { return };
    let now = Instant::now();
    if next.is_some_and(|n| now < n) || tiers.warm.is_empty() {
        return;
    }
    *next = Some(now + std::time::Duration::from_millis(500));
    let Some(f) = focus.map(|f| f.pos) else { return };
    let due = |t: &Tier| t.warm_since.is_some_and(|s| s.elapsed().as_secs_f32() >= age_s) && t.bounds.is_some_and(|b| aabb_dist(f, b) > far_m);
    if !tiers.warm.iter().any(due) {
        return;
    }
    let t = &mut *tiers;
    let before = t.warm.len();
    t.warm.retain(|x| {
        let d = due(x);
        if d {
            info!("tier {} dropped from the warm cache (far behind)", x.key);
        }
        !d
    });
    if t.warm.len() != before {
        t.release_due = true;
    }
}

/// Perf-2 (asset retention): tier glbs whose glTF scenes are still to be dropped ([`strip_glb_scenes`]).
static STRIP_SCENES: std::sync::Mutex<Vec<AssetId<Gltf>>> = std::sync::Mutex::new(Vec::new());

/// `OPENHL_TIER_GLB_SCENES=1`: tier glbs keep their glTF scenes (the old way).
fn strip_scenes_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TIER_GLB_SCENES").is_ok_and(|v| v.trim() == "1"))
}

/// Queues a tier glb for [`strip_glb_scenes`].
fn strip_later(h: Handle<Gltf>) -> Handle<Gltf> {
    if strip_scenes_enabled() {
        STRIP_SCENES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(h.id());
    }
    h
}

/// Perf-2: tiers build their entities from a glb's nodes and meshes, never from its scenes. A
/// scene is a little world of its own holding a mesh and a `StandardMaterial` per primitive (Bevy's
/// glTF loader converts every glTF material, `.../std`), which nothing then uses: hlmaterial builds
/// the real ones by name. Those held ~12.7k of ~16k standard materials at the forest edge (each
/// prepared in the render world with its bind group). Once a tier glb is loaded its scenes are
/// dropped, and with them those materials. `OPENHL_TIER_GLB_SCENES=1` keeps them.
fn strip_glb_scenes(mut gltfs: ResMut<Assets<Gltf>>, time: Res<Time<Real>>, mut pending: Local<Vec<(AssetId<Gltf>, f32)>>) {
    let now = time.elapsed_secs();
    {
        let mut q = STRIP_SCENES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !q.is_empty() {
            pending.extend(q.drain(..).map(|id| (id, now)));
        }
    }
    if pending.is_empty() {
        return;
    }
    // Loads that never finish are forgotten after 5 minutes.
    pending.retain(|&(id, since)| {
        let Some(g) = gltfs.get(id) else { return now - since < 300.0 };
        let has = !g.scenes.is_empty() || g.default_scene.is_some();
        if has && let Some(mut g) = gltfs.get_mut(id) {
            g.scenes.clear();
            g.named_scenes.clear();
            g.default_scene = None;
        }
        false
    });
}

/// Microseconds background tasks spent freeing unloaded collider shapes (session total).
static SHAPE_FREE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Frees unloaded collider shapes on one dedicated thread, not the async-compute pool: those frees
/// (~11 s per session in transit-7) queued tier parses and trimesh builds behind them on that pool.
fn shape_dropper(shapes: Vec<Collider>) {
    static TX: std::sync::OnceLock<Option<std::sync::Mutex<std::sync::mpsc::Sender<Vec<Collider>>>>> = std::sync::OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<Collider>>();
        std::thread::Builder::new()
            .name("collider-free".into())
            .spawn(move || {
                for batch in rx {
                    let t = Instant::now();
                    drop(batch);
                    SHAPE_FREE_US.fetch_add(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                }
            })
            .ok()
            .map(|_| std::sync::Mutex::new(tx))
    });
    match tx {
        Some(tx) => {
            let tx = tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(std::sync::mpsc::SendError(batch)) = tx.send(shapes) {
                drop(batch);
            }
        }
        // No thread (wasm / spawn failure): free here.
        None => drop(shapes),
    }
}

fn despawn_queue(mut commands: Commands, mut tiers: ResMut<Tiers>, settings: Res<TierSettings>, mut release_timer: Local<u32>, mut logged_at: Local<u64>) {
    let n = tiers.despawn.len().min(settings.despawn_per_frame);
    if n > 0 {
        // One command for the batch (as `try_despawn` each), timed where it is applied.
        let batch: Vec<Entity> = tiers.despawn.drain(..n).collect();
        // Log a drain only after a big unload (a jump's source), not every streaming step.
        let drained = tiers.despawn.is_empty() && tiers.despawn_totals.0 >= *logged_at + 5000;
        if drained {
            *logged_at = tiers.despawn_totals.0;
        }
        let budget = settings.despawn_budget_ms;
        commands.queue(move |w: &mut World| {
            let t0 = Instant::now();
            // Colliders timed apart (avian's removal observers / BVH proxies).
            let (mut n_coll, mut coll_s) = (0u64, 0.0f64);
            // A level collider's shape (a trimesh with its own BVH, often MBs) is freed when the
            // last entity using it goes: keep a reference so that free happens on a background
            // task, not in this frame (transit-5 run A: 18.9k colliders took 2.5 s of the
            // 2.7 s the unload cost the main thread; the rest of 184k entities, 0.25 s).
            let mut shapes: Vec<Collider> = Vec::new();
            // rc89 perf: a time budget on top of the count (owner flight: 488 despawns took
            // 22.8 ms, 25,000 took 37 ms); what is left goes back to the front of the queue.
            let mut done = batch.len();
            for (i, e) in batch.iter().enumerate() {
                if budget > 0.0 && i > 0 && i % 16 == 0 && t0.elapsed().as_secs_f32() * 1000.0 > budget {
                    done = i;
                    break;
                }
                if let Ok(em) = w.get_entity_mut(*e) {
                    if em.contains::<LevelCollider>() {
                        let tc = Instant::now();
                        if let Some(c) = em.get::<Collider>() {
                            shapes.push(c.clone());
                        }
                        em.despawn();
                        n_coll += 1;
                        coll_s += tc.elapsed().as_secs_f64();
                    } else {
                        em.despawn();
                    }
                }
            }
            if !shapes.is_empty() {
                shape_dropper(shapes);
            }
            if done < batch.len()
                && let Some(mut t) = w.get_resource_mut::<Tiers>()
            {
                for e in batch[done..].iter().rev() {
                    t.despawn.push_front(*e);
                }
            }
            let drained = drained && done == batch.len();
            let batch = &batch[..done];
            if drained {
                info!(
                    "unload drained: session totals {} entities despawned in {:.0} ms on the main thread ({} colliders in {:.0} ms), collider shapes freed off-thread in {:.0} ms",
                    w.get_resource::<Tiers>().map_or(0, |t| t.despawn_totals.0) + batch.len() as u64,
                    w.get_resource::<Tiers>().map_or(0.0, |t| t.despawn_totals.1) + t0.elapsed().as_secs_f64() * 1000.0,
                    w.get_resource::<Tiers>().map_or(0, |t| t.despawn_totals.2) + n_coll,
                    w.get_resource::<Tiers>().map_or(0.0, |t| t.despawn_totals.3) + coll_s * 1000.0,
                    SHAPE_FREE_US.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0,
                );
            }
            let ms = t0.elapsed().as_secs_f32() * 1000.0;
            if let Some(mut t) = w.get_resource_mut::<Tiers>() {
                t.last_despawn = (batch.len(), ms);
                t.despawn_totals.0 += batch.len() as u64;
                t.despawn_totals.1 += ms as f64;
                t.despawn_totals.2 += n_coll;
                t.despawn_totals.3 += coll_s * 1000.0;
            }
        });
    } else if tiers.last_despawn.0 != 0 {
        tiers.last_despawn = (0, 0.0);
    }
    // Materials/textures nothing uses any more are released a few frames after their
    // entities are gone (asset drops are processed asynchronously).
    if tiers.release_due && tiers.despawn.is_empty() {
        *release_timer += 1;
        if *release_timer == 3 || *release_timer == 30 {
            commands.queue(|world: &mut World| {
                let (m, t) = hlmaterial::release_unused(world);
                if m + t > 0 {
                    info!("released {m} materials, {t} textures no loaded tier uses");
                }
            });
        }
        if *release_timer >= 30 {
            *release_timer = 0;
            tiers.release_due = false;
        }
    }
}

/// Shared per-frame budget.
struct Budget {
    until: Instant,
    entities: usize,
    /// Level colliders this frame at most ([`TierSettings::colliders_per_frame`]); counted against
    /// `entities` as well.
    colliders: usize,
}

impl Budget {
    fn left(&self, unbudgeted: bool) -> bool {
        unbudgeted || (self.entities > 0 && Instant::now() < self.until)
    }
    fn collider_left(&self, unbudgeted: bool) -> bool {
        unbudgeted || self.colliders > 0
    }
    fn spent_collider(&mut self) {
        self.entities = self.entities.saturating_sub(1);
        self.colliders = self.colliders.saturating_sub(1);
    }
    /// Frame time left (prepare spends time, not entities; see [`TierSettings::prepare_time_only`]).
    fn time_left(&self, unbudgeted: bool) -> bool {
        unbudgeted || Instant::now() < self.until
    }
}

/// rc175: near tier loads over the last [`NEAR_LOG_S`] (the `stream near:` line).
#[derive(Default)]
struct NearLog {
    since: Option<Instant>,
    /// (ready ms since request, queued ms, tier).
    ready: Vec<(f32, f32, String)>,
}

const NEAR_LOG_S: f32 = 30.0;

fn progress(
    mut commands: Commands,
    mut tiers: ResMut<Tiers>,
    settings: Res<TierSettings>,
    world_settings: Res<WorldSettings>,
    roots: Res<Roots>,
    registry: Res<LayerRegistry>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    gmeshes: Res<Assets<GltfMesh>>,
    (mut meshes, mut mesh_mem): (ResMut<Assets<Mesh>>, Option<ResMut<crate::meshmem::MeshMem>>),
    cams: Query<&Projection, With<Camera3d>>,
    mut ready_msgs: MessageReader<LayerReady>,
    mut events: MessageWriter<TierEvent>,
    mut progress: ResMut<hlmaterial::Progress>,
    (time, season, render, park, feed, mut near_log): (Res<Time>, Option<Res<super::seasons::SeasonState>>, Option<Res<crate::render::RenderSettings>>, (Res<super::lodpark::ParkFocus>, ResMut<super::lodpark::LodParkStats>), Option<Res<crate::render::warmup::TierPartFeed>>, Local<NearLog>),
) {
    let (park, mut park_stats) = park;
    let season = season.map_or(super::seasons::Season::default(), |s| s.season).name();
    // WP-FL5: far-foliage parts fade out over the last 10 % of HL's `FarFoliage.MaxDrawRadius` for
    // the quality, per instance, instead of a whole tile popping at the region's edge.
    let ff_fade = far_foliage_fade().then(|| {
        let r = super::areas::far_foliage_radius_m(render.as_ref().map_or(crate::render::Quality::High, |r| r.quality));
        (r * 0.9, r)
    });
    let frame_start = Instant::now();
    let t = &mut *tiers;
    // UE's projection term for LOD distances, from the live camera's vertical FOV.
    let k = cams
        .iter()
        .find_map(|p| match p {
            Projection::Perspective(pp) => Some(1.0 / (crate::camera::streaming_fov(pp.fov) * 0.5).tan()),
            _ => None,
        })
        .unwrap_or(1.0 / (std::f32::consts::FRAC_PI_4 * 0.5).tan())
        * settings.lod_distance_scale;

    for r in ready_msgs.read() {
        if let Some(tier) = t.active.iter_mut().find(|x| x.id == r.tier) {
            tier.layers_pending.remove(&r.name);
        }
    }

    // Start parses / promote queued tiers (bounded concurrency, by priority).
    let loading = t
        .active
        .iter()
        .filter(|x| matches!(x.phase, TierPhase::Parsing | TierPhase::Loading | TierPhase::Preparing))
        .count();
    let mut queued: Vec<usize> = (0..t.active.len()).filter(|&i| t.active[i].phase == TierPhase::Queued).collect();
    queued.sort_by(|&a, &b| t.active[a].opts.priority.total_cmp(&t.active[b].opts.priority));
    let mut slots = settings.max_loading.saturating_sub(loading);
    // rc175: near tiers (the room you are in, the one ahead, regions close by) may start beyond
    // `max_loading`: far tiers already holding every slot no longer make them wait.
    let mut near_slots = settings.near_lane_extra.saturating_sub(loading.saturating_sub(settings.max_loading));
    for i in queued {
        let tier = &mut t.active[i];
        if tier.parsed.is_some() {
            // Warm: straight to begin/spawn (no loading slot needed: assets resident).
            tier.phase = TierPhase::Loading;
            continue;
        }
        if slots == 0 && !tier.opts.unbudgeted {
            if near_slots == 0 || !settings.is_near(tier.opts.priority) {
                continue;
            }
            near_slots -= 1;
        }
        slots = slots.saturating_sub(1);
        tier.timing.queued_ms = tier.ms();
        let dir = tier.dir.clone();
        let focus = settings.spawn_focus;
        // Its own pool: pipeline compiles keep the async compute pool (`direct::spawn_tier_task`).
        tier.task = Some(super::direct::spawn_tier_task(async move {
            let mut p = parse_tier(dir)?;
            if let Some(f) = focus {
                sort_nearest(&mut p.json, f);
            }
            Ok(p)
        }));
        tier.phase = TierPhase::Parsing;
    }

    // Poll parses; begin.
    for tier in &mut t.active {
        if tier.phase == TierPhase::Parsing && tier.task.as_ref().is_some_and(Task::is_finished) {
            match block_on(tier.task.take().expect("task")) {
                Ok(p) => {
                    tier.timing.parse_ms = tier.ms();
                    tier.stats.parse_ms = p.ms;
                    tier.parsed = Some(p);
                    tier.phase = TierPhase::Loading;
                }
                Err(e) => fail(tier, format!("{e:#}"), &mut events),
            }
        }
        if tier.phase == TierPhase::Loading
            && !tier.begun
            && let Err(e) = begin(&mut commands, tier, &roots, &server, &registry, &world_settings)
        {
            fail(tier, format!("{e:#}"), &mut events);
        }
        if tier.phase == TierPhase::Loading {
            let mut failed = 0;
            let mut waiting = false;
            for h in tier.glbs.values() {
                if server.load_state(h).is_failed() {
                    failed += 1;
                } else if !server.is_loaded_with_dependencies(h) {
                    waiting = true;
                    break;
                }
            }
            // A glb that failed (e.g. read while another process was regenerating it) stays failed
            // for the session under Bevy's handle cache: retry each once before giving up, else
            // the mesh — visual and collider — is missing until restart (docs/design/asset-gaps.md).
            if !waiting && failed > 0 && !tier.glb_retried {
                tier.glb_retried = true;
                for h in tier.glbs.values().filter(|h| server.load_state(*h).is_failed()) {
                    if let Some(p) = h.path() {
                        warn!("tier {}: retrying failed {}", tier.key, p);
                        server.reload(p.clone());
                    }
                }
                waiting = true;
            }
            if !waiting {
                tier.stats.meshes_failed = failed;
                tier.timing.assets_ms = tier.ms();
                tier.phase = TierPhase::Preparing;
            }
        }
    }

    // Budgeted work in priority order.
    let mut order: Vec<usize> = (0..t.active.len()).collect();
    order.sort_by(|&a, &b| t.active[a].opts.priority.total_cmp(&t.active[b].opts.priority));
    // rc175: near tiers come first in `order` and may spend `near_spawn_bonus` more entities;
    // the first tier that is not near gets at most the plain cap of what is left.
    let cap = settings.max_entities_per_frame;
    let mut budget = Budget {
        until: frame_start + Duration::from_secs_f32(settings.frame_budget_ms.max(0.1) / 1000.0),
        entities: cap.saturating_add(settings.near_spawn_bonus),
        colliders: settings.colliders_per_frame,
    };
    let entities_at_start = budget.entities;
    let mut near_phase = true;
    // Unspent near bonus taken back at the first non-near tier (not spawned: kept out of the count).
    let mut bonus_dropped = 0usize;
    let now = time.elapsed_secs();
    for i in order {
        let tier = &mut t.active[i];
        let ub = tier.opts.unbudgeted;
        if near_phase && !settings.is_near(tier.opts.priority) {
            near_phase = false;
            bonus_dropped = budget.entities.saturating_sub(cap);
            budget.entities = budget.entities.min(cap);
        }
        if if settings.prepare_time_only { !budget.time_left(ub) } else { !budget.left(ub) } {
            continue;
        }
        let t0 = Instant::now();
        let mut worked = false;
        if tier.phase == TierPhase::Preparing {
            worked = true;
            prepare_step(tier, &gltfs, &nodes, &gmeshes, &mut meshes, &mut budget, settings.prepare_time_only);
        }
        if tier.phase == TierPhase::Spawning && budget.left(ub) {
            worked = true;
            let mut cx = MeshCtx { mem: mesh_mem.as_deref_mut(), server: &server };
            if spawn_step(&mut commands, tier, (&mut meshes, &mut cx), k, &settings, &mut budget, season, ff_fade, (&park, &mut park_stats, feed.as_deref())) {
                tier.timing.spawned_ms = tier.ms();
                t.world_merge.add(tier.id, std::mem::take(&mut tier.merge));
                tier.bounds = (tier.lo.x <= tier.hi.x).then_some((tier.lo, tier.hi));
                tier.stats.materials = tier.materials_seen.len();
                tier.phase = if tier.layers_pending.is_empty() { TierPhase::Ready } else { TierPhase::Layers };
                tier.layers_since = Some(Instant::now());
                progress.last_change = now;
            }
        }
        if tier.phase == TierPhase::Layers {
            let timeout = tier.layers_since.is_some_and(|s| s.elapsed().as_secs_f32() > settings.layer_timeout_s);
            if tier.layers_pending.is_empty() || timeout {
                if timeout {
                    warn!("tier {}: layers {:?} never reported ready; continuing", tier.key, tier.layers_pending);
                }
                tier.phase = TierPhase::Ready;
            }
        }
        if tier.phase == TierPhase::Ready && tier.timing.ready_ms == 0.0 {
            tier.timing.ready_ms = tier.ms();
            let near = settings.is_near(tier.opts.priority);
            if near {
                near_log.ready.push((tier.timing.ready_ms, tier.timing.queued_ms, tier.key.to_string()));
            }
            info!(
                "tier {} ready in {:.0} ms{}{}: queued {:.0}, parse {:.0}, glbs {:.0}, prepare {:.0}, spawn {:.0} ms | {} entities ({} translucent parts merged), {:.1} ms main-thread work over {} frames",
                tier.key,
                tier.timing.ready_ms,
                if tier.timing.warm { " (warm)" } else { "" },
                if near { " (near)" } else { "" },
                tier.timing.queued_ms,
                tier.timing.parse_ms,
                tier.timing.assets_ms,
                tier.timing.prepared_ms,
                tier.timing.spawned_ms,
                tier.entities,
                tier.stats.merged_parts,
                tier.timing.work_ms + t0.elapsed().as_secs_f32() * 1000.0,
                tier.timing.frames + 1
            );
            // Meshes / LODs that didn't load are drawn by nothing (and collide with nothing): say so.
            let lost: Vec<&String> = tier.stats.warnings.iter().filter(|w| w.contains("did not load") || w.contains("failed to load") || w.contains("missing in")).collect();
            if !lost.is_empty() || tier.stats.meshes_failed > 0 {
                warn!("tier {}: {} glb(s) failed, {} mesh warning(s): {:?}", tier.key, tier.stats.meshes_failed, lost.len(), lost.iter().take(6).collect::<Vec<_>>());
            }
            events.write(TierEvent::Ready { id: tier.id, key: tier.key.clone(), timing: tier.timing.clone(), entities: tier.entities });
        }
        // Collision.
        if tier.phase == TierPhase::Ready && tier.want_collision && budget.left(ub) {
            if tier.collision == CollisionPhase::Off {
                tier.collision = CollisionPhase::Building;
                tier.colliders = Colliders { started: Some(Instant::now()), ..default() };
                for (name, _) in &tier.layers {
                    commands.trigger(LayerCollision { tier: tier.id, key: tier.key.clone(), name: name.clone(), on: true });
                }
            }
            if tier.collision == CollisionPhase::Building {
                worked = true;
                if collider_step(&mut commands, tier, (&meshes, &server), &mut budget, season, &park) {
                    tier.collision = CollisionPhase::On;
                    let ms = tier.colliders.started.map_or(0.0, |s| s.elapsed().as_secs_f32() * 1000.0);
                    tier.timing.collision_ms = tier.ms();
                    tier.bodies = tier.colliders.bodies;
                    tier.stats.bodies = tier.colliders.bodies;
                    let c = &tier.colliders;
                    info!(
                        "tier {} colliders ready: {} bodies in {:.0} ms | {} frames, {:.0} ms main thread, {} trimesh builds, {} scale bakes, {} frames waiting on them, {} invisible blockers, {} far trimesh instances deferred",
                        tier.key, tier.bodies, ms, c.frames, c.step_ms, c.trimesh_tasks, c.bake_tasks, c.waiting_frames, c.blockers, c.deferred.len()
                    );
                    events.write(TierEvent::CollisionReady { id: tier.id, key: tier.key.clone(), bodies: tier.bodies, ms });
                }
            } else if tier.collision == CollisionPhase::On && (!tier.colliders.deferred.is_empty() || !tier.colliders.ready.is_empty() || !tier.colliders.waiting.is_empty() || !tier.colliders.waiting_scaled.is_empty()) {
                deferred_step(&mut commands, tier, (&meshes, &server), &mut budget, &park);
                tier.bodies = tier.colliders.bodies;
                tier.stats.bodies = tier.colliders.bodies;
            }
        }
        // Spawned, and its colliders built if it has any: the load-time readers of its meshes are done.
        if tier.phase == TierPhase::Ready
            && !tier.meshes_offered
            && (!tier.want_collision || tier.collision == CollisionPhase::On)
            && let Some(mem) = mesh_mem.as_deref_mut()
        {
            tier.meshes_offered = true;
            offer_meshes(tier, mem);
        }
        if worked {
            let step_ms = t0.elapsed().as_secs_f32() * 1000.0;
            tier.timing.work_ms += step_ms;
            tier.timing.frames += 1;
            // rc89 perf: one tier's step that overran the frame budget badly (diagnostic; the
            // owner's flight had 30-290 ms "tier work" frames with 100 entities spawned).
            if step_ms > 12.0 && crate::perf::hitch_threshold().is_some() {
                info!("perf hitch: tier {} step {step_ms:.1} ms (phase {:?}, collision {:?}, {} entities left)", tier.key, tier.phase, tier.collision, budget.entities);
            }
        }
    }
    t.last_frame_work_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
    t.last_frame_entities = entities_at_start - budget.entities - bonus_dropped;
    // Stream cells spawn from what is left of this frame's entity budget.
    t.entities_left = budget.entities.min(cap);
    // rc175: the `stream near:` line (cheap; one line per 30 s while near tiers load).
    let nl = &mut *near_log;
    let since = *nl.since.get_or_insert_with(Instant::now);
    if since.elapsed().as_secs_f32() >= NEAR_LOG_S {
        nl.since = Some(Instant::now());
        let waiting: Vec<(f32, String)> = t
            .active
            .iter()
            .filter(|x| !x.is_ready() && x.phase != TierPhase::Failed && settings.is_near(x.opts.priority))
            .map(|x| (x.ms(), x.key.to_string()))
            .collect();
        if !nl.ready.is_empty() || !waiting.is_empty() {
            let mut ms: Vec<f32> = nl.ready.iter().map(|r| r.0).collect();
            ms.sort_by(f32::total_cmp);
            let worst = nl.ready.iter().max_by(|a, b| a.0.total_cmp(&b.0));
            let oldest = waiting.iter().max_by(|a, b| a.0.total_cmp(&b.0));
            info!(
                "stream near: {} near tier(s) ready in {:.0} s: median {:.0} ms, over 2 s {}, worst {} | waiting now {}{}",
                ms.len(),
                NEAR_LOG_S,
                ms.get(ms.len() / 2).copied().unwrap_or(0.0),
                ms.iter().filter(|m| **m > 2000.0).count(),
                worst.map_or("-".to_string(), |w| format!("{:.0} ms ({}, queued {:.0} ms)", w.0, w.2, w.1)),
                waiting.len(),
                oldest.map_or(String::new(), |o| format!(", oldest {:.0} ms ({})", o.0, o.1))
            );
        }
        nl.ready.clear();
    }
}

fn fail(tier: &mut Tier, e: String, events: &mut MessageWriter<TierEvent>) {
    error!("tier {} ({}): {e}", tier.key, tier.dir.display());
    tier.phase = TierPhase::Failed;
    tier.error = Some(e.clone());
    events.write(TierEvent::Failed { id: tier.id, key: tier.key.clone(), error: e });
}

/// Main-thread start of a tier: materials dir, lights/look, layer loaders, glb loads.
fn begin(
    commands: &mut Commands,
    tier: &mut Tier,
    roots: &Roots,
    server: &AssetServer,
    registry: &LayerRegistry,
    world_settings: &WorldSettings,
) -> anyhow::Result<()> {
    tier.begun = true;
    let tag = TierMember(tier.id);
    let p = tier.parsed.as_ref().context("not parsed")?;
    tier.name = if p.json.name.is_empty() { tier.key.to_string() } else { p.json.name.clone() };
    tier.player_start = p.json.player_start.as_deref().and_then(player_start);
    let first = tier.prefix.is_none();
    let prefix = roots.prefix(&p.asset_dir);
    if prefix.is_none() && !p.json.meshes.is_empty() {
        anyhow::bail!(
            "{} is not under a registered level root ({:?})",
            p.asset_dir.display(),
            roots.0.iter().map(|r| &r.1).collect::<Vec<_>>()
        );
    }
    if first {
        for w in &p.warnings {
            tier.stats.warnings.push(w.clone());
        }
    }
    // Materials: the shared pool under asset_root, and a tier-local dir if any.
    let cap = world_settings.max_texture;
    for mat_dir in [p.asset_dir.join("materials"), tier.dir.join("materials")] {
        if !mat_dir.is_dir() {
            continue;
        }
        if let Some(mp) = roots.prefix(&mat_dir) {
            commands.queue(move |world: &mut World| {
                hlmaterial::add_dir(world, mp, &mat_dir, cap);
            });
        }
        if p.asset_dir == tier.dir {
            break;
        }
    }
    if first && !p.json.meshes.is_empty() && !p.asset_dir.join("materials").is_dir() {
        tier.stats.warnings.push(format!("no materials dir at {}", p.asset_dir.join("materials").display()));
    }
    // Lights + look (lighting code lives in world/mod.rs).
    if (tier.opts.look != TierLook::None && !p.json.lights.is_empty()) || tier.opts.look == TierLook::Owner {
        let look_dir = if tier.dir.join("atmosphere.json").is_file() { tier.dir.clone() } else { p.asset_dir.clone() };
        let origin_z = p.json.origin_ue_cm.as_ref().and_then(|o| o.get(2).copied());
        super::spawn_tier_lights(commands, &p.json.lights, &mut tier.stats, &look_dir, origin_z, tag, tier.opts.look == TierLook::Owner);
    }
    // Layer loaders.
    tier.layers.clear();
    for f in &p.layer_files {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(reg) = registry.0.iter().find(|r| r.eq_ignore_ascii_case(&name)) {
            tier.layers.push((reg.clone(), f.clone()));
        } else if first {
            info!("tier {}: no loader registered for layer {name}; skipped", tier.key);
        }
    }
    tier.layers_pending = tier.layers.iter().map(|l| l.0.clone()).collect();
    for (name, file) in &tier.layers {
        commands.trigger(LoadLayer {
            tier: tier.id,
            key: tier.key.clone(),
            name: name.clone(),
            file: file.clone(),
            tier_dir: tier.dir.clone(),
            asset_dir: p.asset_dir.clone(),
            asset_prefix: prefix.clone(),
            collision: tier.want_collision,
        });
    }
    // glbs: every LOD of every mesh (warm tiers still hold theirs).
    if first {
        let prefix = prefix.unwrap_or_default();
        for (key, m) in &p.json.meshes {
            let mut files = vec![m.glb.replace('\\', "/")];
            if let Some(sc) = p.sidecars.get(key) {
                files.extend(sc.lods.iter().map(|l| l.glb.clone()));
            }
            for f in files {
                tier.glbs.entry(f.clone()).or_insert_with(|| strip_later(server.load::<Gltf>(format!("{prefix}{f}"))));
            }
        }
        tier.stats.meshes = p.json.meshes.len();
        tier.prefix = Some(prefix);
    }
    Ok(())
}

/// glb node walks (budgeted), then per-mesh LOD tables.
fn prepare_step(
    tier: &mut Tier,
    gltfs: &Assets<Gltf>,
    nodes: &Assets<GltfNode>,
    gmeshes: &Assets<GltfMesh>,
    meshes: &mut Assets<Mesh>,
    budget: &mut Budget,
    time_only: bool,
) {
    let ub = tier.opts.unbudgeted;
    let left = |b: &Budget| if time_only { b.time_left(ub) } else { b.left(ub) };
    // Warm tier: already prepared. Not a tier whose per-mesh pass ran out of frame budget last
    // frame (`prep_keys` still holds the rest): taking that for "prepared" dropped every mesh not
    // reached yet — visual and collider — at random, worst while many tiers stream in (the missing
    // Hufflepuff floor; docs/design/asset-gaps.md).
    if !tier.meshes.is_empty() && tier.prep_keys.is_none() {
        tier.timing.prepared_ms = tier.ms();
        tier.phase = TierPhase::Spawning;
        return;
    }
    if tier.prep_queue.is_empty() && tier.glb_prep.is_empty() {
        tier.prep_queue = tier.glbs.keys().cloned().collect();
    }
    while let Some(f) = tier.prep_queue.pop() {
        if let Some(g) = tier.glbs.get(&f).and_then(|h| gltfs.get(h)) {
            let prep = prepare_glb(g, nodes, gmeshes, meshes);
            for part in prep.by_lod.values().flatten() {
                prepare_mesh(meshes, &part.mesh);
            }
            tier.glb_prep.insert(f, prep);
        } else {
            tier.glb_prep.insert(f, GlbPrep { by_lod: BTreeMap::new(), collision_parts: vec![] });
        }
        if !left(budget) {
            return;
        }
    }
    let Some(p) = tier.parsed.as_ref() else { return };
    // Per-mesh LOD tables, resumable across frames (big tiers have thousands of meshes).
    if tier.prep_keys.is_none() {
        tier.prep_keys = Some(p.json.meshes.keys().cloned().collect());
    }
    while let Some(key) = tier.prep_keys.as_mut().and_then(Vec::pop) {
        if !left(budget) {
            tier.prep_keys.as_mut().expect("keys").push(key);
            return;
        }
        let key = &key;
        let Some(m) = p.json.meshes.get(key) else { continue };
        let sc = p.sidecars.get(key);
        let slots = sc.map(|s| s.material_slots.as_slice()).unwrap_or(&[]);
        let resolve = |parts: &[Part]| -> Vec<Part> {
            parts
                .iter()
                .map(|pt| {
                    let slot = pt.material.as_ref().and_then(|n| slots.iter().position(|s| s == n)).unwrap_or(pt.prim);
                    Part { slot, ..pt.clone() }
                })
                .collect()
        };
        let base = m.glb.replace('\\', "/");
        let Some(bp) = tier.glb_prep.get(&base).filter(|g| !g.by_lod.is_empty()) else {
            tier.stats.warnings.push(format!("mesh {key}: glb failed to load or has no mesh primitives"));
            continue;
        };
        let lod0 = resolve(bp.by_lod.values().next().map(Vec::as_slice).unwrap_or(&[]));
        let mut lods = vec![(lod0, 1.0f32)];
        // RC26 §10b: LOD1 in its own single-LOD glb (`{key}_LOD1.glb`) can be evicted under VRAM
        // pressure like LOD0 (when a LOD2 covers it).
        let mut lod1_own_glb: Option<String> = None;
        if let Some(sc) = sc.filter(|s| s.lods.len() > 1) {
            for l in sc.lods.iter().filter(|l| l.index > 0) {
                let Some(g) = tier.glb_prep.get(&l.glb) else { continue };
                // A glb holding several `_LOD<n>` nodes provides LOD n from inside; a
                // single-LOD glb *is* that LOD.
                let parts = if g.by_lod.len() > 1 { g.by_lod.get(&l.index) } else { g.by_lod.values().next() };
                if l.index == 1 && lods.len() == 1 && g.by_lod.len() <= 1 && parts.is_some_and(|p| !p.is_empty()) && l.glb != base {
                    lod1_own_glb = Some(l.glb.clone());
                }
                match parts {
                    Some(p) if !p.is_empty() => lods.push((resolve(p), l.screen_size)),
                    _ => tier.stats.warnings.push(format!("mesh {key}: LOD{} missing in {}", l.index, l.glb)),
                }
            }
        }
        let radius = sc.and_then(|s| s.bounds).map(|(a, b)| (b - a).length() * 0.5).unwrap_or_else(|| {
            lods[0].0.iter().filter_map(|p| p.aabb).map(|(c, h)| c.length() + h.length()).fold(0.0, f32::max)
        });
        let lod0_glb = (lods.len() > 1 && bp.by_lod.len() <= 1).then(|| base.clone());
        let lod1_glb = lod1_own_glb.filter(|_| lod0_glb.is_some() && lods.len() > 2);
        tier.meshes.insert(
            key.clone(),
            MeshPrep {
                lods,
                collision_parts: bp.collision_parts.clone(),
                radius,
                flipped: HashMap::new(),
                trimesh: Trimesh::None,
                scaled: HashMap::new(),
                simple: HashMap::new(),
                lod0_glb,
                lod1_glb,
            },
        );
    }
    // Keep only what the meshes use (the per-glb tables were intermediate).
    tier.prep_keys = None;
    tier.glb_prep.clear();
    tier.timing.prepared_ms = tier.ms();
    tier.phase = TierPhase::Spawning;
}

/// `OPENHL_FAR_FOLIAGE_FADE=0`: far-foliage instances draw to their region's edge (old pop).
fn far_foliage_fade() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FAR_FOLIAGE_FADE").map_or(true, |v| v != "0"))
}

/// Spawns visuals from the cursor until the budget runs out. Returns true when done.
fn spawn_step(
    commands: &mut Commands,
    tier: &mut Tier,
    (meshes, cx): (&mut Assets<Mesh>, &mut MeshCtx),
    k: f32,
    settings: &TierSettings,
    budget: &mut Budget,
    season: &str,
    ff_fade: Option<(f32, f32)>,
    (park, park_stats, feed): (&super::lodpark::ParkFocus, &mut super::lodpark::LodParkStats, Option<&crate::render::warmup::TierPartFeed>),
) -> bool {
    let (gpu_cull, merge_translucent, rules) = (settings.gpu_culling, settings.merge_translucent, settings.draw_rules);
    let shadow_rules = settings.shadow_rules;
    let cell_stream = settings.cell_stream;
    let ub = tier.opts.unbudgeted;
    let tag = TierMember(tier.id);
    let spawn_fade = tier.spawn_fade();
    let Some(p) = tier.parsed.as_ref() else { return true };
    let st = &mut tier.stats;
    let mut spawned = 0usize;
    while tier.cursor.0 < p.json.instances.len() {
        if !budget.left(ub) {
            tier.entities += spawned;
            return false;
        }
        let inst = &p.json.instances[tier.cursor.0];
        if tier.cursor.1 == 0 {
            st.instance_records += 1;
        }
        // HL's SeasonSelector: parts of other seasons (e.g. winter snow caps) don't exist now.
        // `OPENHL_DEBUG_HIDE_MESH=<substring>`: skip matching meshes / materials (finding which part is which).
        if !inst.in_season(season) || debug_hidden(inst) {
            tier.cursor = (tier.cursor.0 + 1, 0);
            continue;
        }
        // Collision-only records (HL's invisible floor meshes) are never drawn.
        if inst.collision_only {
            tier.cursor = (tier.cursor.0 + 1, 0);
            continue;
        }
        // The cache's static merge: merged meshes or the instances they hold, never both.
        let merged_mesh = inst.source.starts_with(MERGED_SOURCE_PREFIX);
        if (merged_mesh && !settings.merged_statics) || (!inst.render && settings.merged_statics) {
            if !inst.render {
                st.merged_instances += inst.transforms.len();
            }
            tier.cursor = (tier.cursor.0 + 1, 0);
            continue;
        }
        let Some(prep) = tier.meshes.get_mut(inst.mesh.as_str()) else {
            st.warnings.push(format!("{} transforms reference mesh {} that did not load", inst.transforms.len(), inst.mesh));
            tier.cursor = (tier.cursor.0 + 1, 0);
            continue;
        };
        let screen: Vec<f32> = prep.lods.iter().map(|l| l.1).collect();
        let cull = inst.cull.map(|c| (c.start_m, c.end_m));
        // HL's FarFoliageManager instances (hlassets `add_far_foliage`): dithered out toward
        // `FarFoliage.MaxDrawRadius` (WP-FL5), never beyond their own cull.
        let cull = match ff_fade {
            Some(f) if inst.source.starts_with("FarFoliage:") => Some(cull.map_or(f, |c| if c.1 < f.1 { c } else { f })),
            _ => cull,
        };
        // UE InstancedFoliageActor components (FoliageInstancedStaticMeshComponent).
        let foliage = inst.source.contains("Foliage");
        while tier.cursor.1 < inst.transforms.len() {
            if tier.cursor.1 > 0 && !budget.left(ub) {
                tier.entities += spawned;
                return false;
            }
            let t = &inst.transforms[tier.cursor.1];
            tier.cursor.1 += 1;
            let Some(tf) = parse_tf(t) else {
                st.warnings.push(format!("{}: bad transform {t:?}", inst.source));
                continue;
            };
            st.instances += 1;
            let inst_aff = tf.compute_affine();
            if tf.scale.x * tf.scale.y * tf.scale.z < 0.0 {
                st.mirrored += 1;
            }
            let radius = prep.radius * tf.scale.abs().max_element();
            let small_foliage = foliage && radius < SMALL_FOLIAGE_RADIUS_M;
            let ranges = lod_ranges(&screen, radius, k, cull);
            // Translucent parts: also faded out below TRANSLUCENT_MIN_SCREEN_SIZE.
            let t_end = k * radius / TRANSLUCENT_MIN_SCREEN_SIZE;
            let t_ranges = match cull {
                Some((_, ce)) if ce <= t_end => None,
                _ => Some(lod_ranges(&screen, radius, k, Some((t_end * 0.8, t_end)))),
            };
            for (li, spawn) in ranges.iter().enumerate() {
                let MeshPrep { lods, flipped, lod0_glb, lod1_glb, .. } = &mut *prep;
                let track_key = lod0_glb.as_ref().filter(|_| lod0_stream() && li <= 1).map(|g| (inst.mesh.clone(), g.clone()));
                // RC26 §10b: LOD1/LOD2 bookkeeping for the pressure eviction of LOD1.
                let lod12_key = lod1_glb.as_ref().filter(|_| lod0_stream() && (li == 1 || li == 2)).map(|g| (inst.mesh.clone(), g.clone()));
                let inst_id = (tier.cursor.0, tier.cursor.1);
                for (pi, part) in lods[li].0.iter().enumerate() {
                    let over = inst.slot_material(part.slot, season);
                    let name = over.clone().or_else(|| part.material.clone()).unwrap_or_else(|| "(unnamed)".into());
                    let class = p.mat_class.get(&name.to_lowercase()).copied().unwrap_or_default();
                    let class = if !rules && matches!(class, MatClass::Invisible | MatClass::VtPath) { MatClass::Translucent } else { class };
                    let t_ranges = if rules { &t_ranges } else { &None };
                    // HL's path ribbons: LOD0's triangles go to the terrain's path overlay, no entity.
                    if class == MatClass::VtPath {
                        if li == 0
                            && crate::terrain::paths::mode() == crate::terrain::paths::Mode::Overlay
                            && let Some(m) = crate::meshmem::read(meshes, cx.mem.as_deref(), cx.server, part.mesh.id())
                            && let Some(r) = crate::terrain::paths::Ribbon::from_mesh(&name, p.asset_dir.join("materials"), &m, &(inst_aff * part.node_tf))
                        {
                            tier.ribbons.push(std::sync::Arc::new(r));
                        }
                        continue;
                    }
                    // Static translucent parts (one LOD, no HL cull) are merged per cell.
                    let merge = merge_translucent && class == MatClass::Translucent && *spawn == LodSpawn::Always && !crate::render::fogcards::is_card_material(&name);
                    // HL's raymarched volume-fog boxes (`MI_VolFog_3D_*` < `MM_VolFog_3D`) become Bevy
                    // fog volumes (render/volfog.rs; cameras carry `VolumetricFog` on TAA presets).
                    if class == MatClass::Invisible
                        && li == 0
                        && crate::render::volfog::fog_boxes()
                        && name.to_ascii_lowercase().contains("volfog")
                        && let Some((c, h)) = part.aabb
                    {
                        let aff = inst_aff * part.node_tf;
                        let (scale, rot, _) = aff.to_scale_rotation_translation();
                        let fog_tf = Transform { translation: aff.transform_point3(c), rotation: rot, scale: (scale * h * 2.0).abs().max(Vec3::splat(0.01)) };
                        if crate::render::groundfog::enabled() {
                            // HL's ground fog (render/groundfog.rs) adds the FogVolume itself, for the
                            // nearest boxes this tier shows (agreed with the atmosphere agent).
                            commands.spawn((
                                LevelEntity,
                                tag,
                                Name::new("hl volume fog"),
                                crate::render::groundfog::HlFogBox { material: name.clone(), mesh_to_world: aff, local_center: c, local_half: h },
                                fog_tf,
                                Visibility::default(),
                            ));
                        } else {
                            commands.spawn((LevelEntity, tag, Name::new("hl volume fog"), crate::render::volfog::hl_fog_volume(), fog_tf));
                        }
                        st.render_entities += 1;
                    }
                    let spawn = match (class, t_ranges) {
                        (MatClass::Invisible, _) => continue,
                        (MatClass::Translucent, Some(t)) if !merge => &t[li],
                        _ => spawn,
                    };
                    if *spawn == LodSpawn::Skip {
                        // A part of LOD1/LOD2 that does not draw: LOD2 cannot stand in for LOD1.
                        if let Some(t) = lod12_key.as_ref().and_then(|(k, _)| tier.lod0.get_mut(k)) {
                            t.lod1_fixed = true;
                        }
                        continue;
                    }
                    let aff = inst_aff * part.node_tf;
                    // RC34: a fixture's own glow is switched per instance, so never merged.
                    let lamp = (crate::objects::light::lamp_switch_enabled() && p.lamp_mats.contains(&name.to_lowercase()))
                        .then(|| actor_key(&inst.source))
                        .filter(|k| !k.is_empty() && !k.starts_with(MERGED_SOURCE_PREFIX))
                        .map(|k| LampActor { key: k.into(), night_switched: p.night_actors.contains(k) });
                    if merge && lamp.is_none() && crate::meshmem::layout(meshes, cx.mem.as_deref(), part.mesh.id()).is_some_and(mergeable) {
                        // A merge source is read again whenever its cell is rebuilt: it keeps its data.
                        if let Some(mem) = cx.mem.as_mut() {
                            mem.keep(part.mesh.id());
                        }
                        if let Some(t) = lod12_key.as_ref().and_then(|(k, _)| tier.lod0.get_mut(k)) {
                            t.lod1_fixed = true;
                        }
                        if over.is_some() {
                            st.material_overrides += 1;
                        }
                        tier.materials_seen.insert(name.clone());
                        if let Some((c, h)) = part.aabb {
                            let (lo, hi) = aabb_of(aff, c, h);
                            tier.lo = tier.lo.min(lo);
                            tier.hi = tier.hi.max(hi);
                        }
                        let cell = (aff.translation / merge_cell_m()).floor().as_ivec3();
                        tier.merge.entry((cell, name)).or_default().push((part.mesh.clone(), aff));
                        continue;
                    }
                    let mesh = if aff.matrix3.determinant() < 0.0 {
                        match flipped.get(&part.mesh.id()) {
                            Some(h) => h.clone(),
                            None => match flip_of(meshes, cx, &part.mesh) {
                                Some(h) => {
                                    flipped.insert(part.mesh.id(), h.clone());
                                    h
                                }
                                None => part.mesh.clone(),
                            },
                        }
                    } else {
                        part.mesh.clone()
                    };
                    if over.is_some() {
                        st.material_overrides += 1;
                    }
                    if !tier.materials_seen.contains(&name) {
                        tier.materials_seen.insert(name.clone());
                    }
                    let (lo, hi) = part.aabb.map_or((aff.translation.into(), aff.translation.into()), |(c, h)| aabb_of(aff, c, h));
                    if li == 0 {
                        tier.lo = tier.lo.min(lo);
                        tier.hi = tier.hi.max(hi);
                    }
                    let range = match spawn {
                        LodSpawn::Range(r) => Some(r.clone()),
                        _ => None,
                    };
                    let no_shadow = shadow_rules
                        && ((!inst.shadow && settings.hl_shadow_flags) || small_foliage || range.as_ref().is_some_and(|r| r.start_margin.start >= NO_SHADOW_BEYOND_M));
                    let spec = PartSpawn { mesh, material: name, tf: Transform::from_matrix(Mat4::from(aff)), range, no_shadow, lamp };
                    // RC35 tier pre-warm: its pipeline compiles now, not when it unparks / its
                    // cell spawns ~1 s before it is needed (render/warmup.rs).
                    if let Some(feed) = feed {
                        // rc176: the range it will draw with (the dither variant when fades are on).
                        let warm_range = spawn_fade.map(|_| super::fade::part_range(spec.range.as_ref()));
                        feed.note_part(&spec.mesh, &spec.material, warm_range.as_ref().or(spec.range.as_ref()), !spec.no_shadow, spec.tf);
                    }
                    st.render_entities += 1;
                    // Parts HL culls by distance stream in by cell (see `stream_cells`).
                    if let Some(reach) = spec.range.as_ref().map(|r| r.end_margin.end).filter(|e| cell_stream && inst.cull.is_some() && *e <= CELL_STREAM_MAX_M) {
                        // Cells are keyed by reach class too: a grass clump's LOD0 part (visible to
                        // a few metres) must not spawn with the cell's 500 m rock.
                        let key = ((spec.tf.translation / CELL_STREAM_M).floor().as_ivec3(), reach_class(reach));
                        let cell = tier.cells.entry(key).or_insert_with(|| StreamCell { lo, hi, ..default() });
                        cell.lo = cell.lo.min(lo);
                        cell.hi = cell.hi.max(hi);
                        cell.reach = cell.reach.max(reach);
                        cell.parts.push(spec);
                        st.streamed_parts += 1;
                        // Cell-streamed parts hold their own handles: LOD0 stays resident.
                        if let Some((k, _)) = &track_key {
                            tier.lod0.entry(k.clone()).or_default().pinned = true;
                        }
                        // A cell-streamed LOD2 part is not ours to re-range: LOD1 stays.
                        if let Some(t) = lod12_key.as_ref().and_then(|(k, _)| tier.lod0.get_mut(k)) {
                            t.lod1_fixed = true;
                        }
                        continue;
                    }
                    let parked = super::lodpark::spawn_parked(park, spec.range.as_ref(), spec.tf.translation, gpu_cull);
                    park_stats.spawned_parked += parked as u64;
                    let e = spec.spawn(commands, tag, gpu_cull, parked, spawn_fade);
                    if let Some((k, g)) = &track_key {
                        let t = tier.lod0.entry(k.clone()).or_insert_with(|| Lod0Track { glb: g.clone(), resident: true, ..default() });
                        match (li, &spec.range) {
                            (0, Some(r)) => {
                                t.reach = t.reach.max(r.end_margin.end);
                                t.centers.push(spec.tf.translation);
                                t.radius = t.radius.max(radius);
                                t.lod0.push(e);
                                t.spawns.push((spec.clone(), pi, aff.matrix3.determinant() < 0.0));
                                t.insts.count(0, inst_id);
                            }
                            (1, Some(r)) => {
                                t.lod1.push((e, r.clone()));
                                if lod12_key.is_some() {
                                    t.lod1_spawns.push((spec.clone(), pi, aff.matrix3.determinant() < 0.0));
                                    t.insts.count(1, inst_id);
                                }
                            }
                            // LOD0 always drawn (no range): never evicted.
                            (0, None) => t.pinned = true,
                            (1, None) => t.lod1_fixed = true,
                            _ => {}
                        }
                    }
                    if li == 2
                        && let Some((k, g)) = &lod12_key
                        && let Some(t) = tier.lod0.get_mut(k)
                    {
                        match &spec.range {
                            Some(r) => {
                                t.lod2.push((e, r.clone()));
                                t.lod1_glb.get_or_insert_with(|| g.clone());
                                t.insts.count(2, inst_id);
                            }
                            None => t.lod1_fixed = true,
                        }
                    }
                    spawned += 1;
                    budget.entities = budget.entities.saturating_sub(1);
                }
            }
        }
        tier.cursor = (tier.cursor.0 + 1, 0);
    }
    // Merge buckets go to the world-wide table (`WorldMerge`) once the tier is spawned.
    st.merged_parts = tier.merge.values().map(Vec::len).sum();
    tier.entities += spawned;
    true
}

/// Merged static translucent parts of all tiers, per (world cell, material): one
/// sorted draw per cell and material across region boundaries (the castle's wings
/// and the tiles overlap, each with its own decals; docs/design/performance.md).
/// Tiers add their buckets when spawned and remove them when unloaded; a changed
/// cell is rebuilt (`rebuild_merged`, budgeted).
#[derive(Default)]
struct WorldMerge {
    cells: HashMap<(IVec3, String), MergeCell>,
    dirty: HashSet<(IVec3, String)>,
}

#[derive(Default)]
struct MergeCell {
    by_tier: Vec<(TierId, MergeParts)>,
    entities: Vec<Entity>,
}

impl WorldMerge {
    fn add(&mut self, id: TierId, buckets: HashMap<(IVec3, String), MergeParts>) {
        for (k, parts) in buckets {
            let c = self.cells.entry(k.clone()).or_default();
            c.by_tier.retain(|(t, _)| *t != id);
            c.by_tier.push((id, parts));
            self.dirty.insert(k);
        }
    }

    fn remove(&mut self, id: TierId) {
        for (k, c) in &mut self.cells {
            let n = c.by_tier.len();
            c.by_tier.retain(|(t, _)| *t != id);
            if c.by_tier.len() != n {
                self.dirty.insert(k.clone());
            }
        }
    }
}

/// Merged cells rebuilt per frame at most.
const MERGE_REBUILDS_PER_FRAME: usize = 32;

/// Main-thread time (ms) for merged-cell rebuilds per frame (at least one cell per frame).
const MERGE_BUDGET_MS: f32 = 1.5;

fn rebuild_merged(mut commands: Commands, mut tiers: ResMut<Tiers>, mut meshes: ResMut<Assets<Mesh>>, server: Res<AssetServer>, mesh_mem: Option<Res<crate::meshmem::MeshMem>>) {
    let wm = &mut tiers.world_merge;
    if wm.dirty.is_empty() {
        return;
    }
    let t0 = Instant::now();
    let keys: Vec<(IVec3, String)> = wm.dirty.iter().take(MERGE_REBUILDS_PER_FRAME).cloned().collect();
    for (n, k) in keys.into_iter().enumerate() {
        if n > 0 && t0.elapsed().as_secs_f32() * 1000.0 > MERGE_BUDGET_MS {
            break;
        }
        wm.dirty.remove(&k);
        let Some(c) = wm.cells.get_mut(&k) else { continue };
        for e in c.entities.drain(..) {
            commands.entity(e).try_despawn();
        }
        if c.by_tier.is_empty() {
            wm.cells.remove(&k);
            continue;
        }
        let parts: MergeParts = c.by_tier.iter().flat_map(|(_, p)| p.iter().cloned()).collect();
        let origin = (k.0.as_vec3() + 0.5) * merge_cell_m();
        for mesh in merge_meshes(&parts, (&meshes, mesh_mem.as_deref()), &server, origin) {
            let h = meshes.add(mesh);
            c.entities.push(commands.spawn((LevelEntity, Mesh3d(h), GltfMaterialName(k.1.clone()), Transform::from_translation(origin))).id());
        }
    }
}

/// HL-style mesh LOD residency (UE `bStreamStaticMeshLODs`, Desktop `DefaultNumStreamedStaticMeshLODs=1`:
/// the lowest LODs stay, LOD0 streams). Per multi-LOD mesh of a tier whose LOD0 is its own glb:
/// while every instance is beyond LOD0 range (+ [`LOD0_EVICT_M`] for [`LOD0_EVICT_S`]), the LOD0
/// entities go, LOD1 draws from 0 m and the LOD0 glb's handles are dropped (its GPU mesh frees once
/// no other tier holds it). Coming back within LOD0 range + [`LOD0_LOAD_M`], the glb is loaded again
/// and LOD0 respawns with its original ranges (LOD1 covers the gap meanwhile: never a hole).
/// docs/design/render-fidelity-plan.md §2.12. `OPENHL_MESH_LOD_STREAM=0` = always resident.
#[derive(Default)]
struct Lod0Track {
    glb: String,
    /// Farthest LOD0 range end over the instances (m).
    reach: f32,
    centers: Vec<Vec3>,
    /// LOD0 spawns: the spec, its part index in the glb's parts, mirrored.
    spawns: Vec<(PartSpawn, usize, bool)>,
    lod0: Vec<Entity>,
    lod1: Vec<(Entity, VisibilityRange)>,
    resident: bool,
    /// Never evict (LOD0 always drawn, or cell-streamed parts holding its handles).
    pinned: bool,
    reload: Option<Handle<Gltf>>,
    far_since: Option<f32>,
    // RC26 §10b, far mesh eviction under VRAM pressure (`render::meshevict`):
    /// Largest instance bounding radius (m): distances for the pressure lines are to the surface.
    radius: f32,
    /// LOD0 is out because of pressure (not reach); its CPU-side bytes when it went.
    lod0_by_pressure: bool,
    lod0_bytes: u64,
    /// LOD1's own glb (set once a LOD2 entity is recorded; see `MeshPrep::lod1_glb`).
    lod1_glb: Option<String>,
    /// LOD1 spawns (spec, part index, mirrored), for its reload.
    lod1_spawns: Vec<(PartSpawn, usize, bool)>,
    /// LOD2 entities and their original ranges (they draw from 0 m while LOD1 is out).
    lod2: Vec<(Entity, VisibilityRange)>,
    /// LOD1 can never go (a LOD1/LOD2 part without a range, merged, skipped or cell-streamed).
    lod1_fixed: bool,
    /// Instances with entities per LOD 0/1/2: LOD1 may go only when every instance has a LOD2.
    insts: InstCounts,
    /// LOD1 is out (only ever by pressure, after LOD0); its bytes; its pending reload.
    lod1_out: bool,
    lod1_bytes: u64,
    lod1_reload: Option<Handle<Gltf>>,
    lod1_far_since: Option<f32>,
    // RC27 (owner: castle roofs blink out while flying round the castle): a LOD is never hidden
    // before its replacement can draw. See [`StandIn`].
    /// LOD1 was re-ranged to draw from 0 m for a LOD0 eviction that has not happened yet.
    lod1_prerange: bool,
    /// LOD2 likewise, for a LOD1 eviction.
    lod2_prerange: bool,
    /// LOD0 respawned: LOD1 keeps drawing from 0 m until LOD0 has its material ((asked, ready since)).
    lod1_restore: Option<(f32, Option<f32>)>,
    /// LOD1 respawned: LOD2 keeps drawing from 0 m until LOD1 has its material ((asked, ready since)).
    lod2_restore: Option<(f32, Option<f32>)>,
}

/// A LOD replaced by an eviction keeps drawing until its stand-in (the next LOD, re-ranged to draw
/// from 0 m) is unparked and has its material; a respawned LOD takes its range back from the
/// stand-in only once it has its material and [`RESTORE_SETTLE_S`] passed (its mesh upload and
/// first draw). RC27: both used to switch in the same pass, so for a frame or more (a spawned-parked
/// stand-in: until the next park pass plus a material frame) neither LOD drew: roofs blinked out
/// while the VRAM-pressure eviction churned far LODs around the castle.
const RESTORE_SETTLE_S: f32 = 0.2;
/// A handover back never waits longer than this (s): a respawned entity that is gone (or never gets
/// a material) must not leave its stand-in drawing over it for good.
const RESTORE_MAX_WAIT_S: f32 = 5.0;

type StandIn<'w, 's> = Query<'w, 's, (Has<bevy::ecs::entity_disabling::Disabled>, Has<hlmaterial::HlApplied>), bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>>;
type StandInVis<'w, 's> = Query<'w, 's, &'static mut ViewVisibility, (With<TierMember>, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>)>;

/// Can every stand-in entity draw now? Parked ones are unparked here (`lodpark` would only do it at
/// its next pass, and a spawned-parked part gets its material only then); not ready until they did
/// and have their material.
fn stand_in_ready(ents: impl Iterator<Item = Entity>, q: &StandIn, commands: &mut Commands, vis: &mut StandInVis) -> bool {
    let mut ready = true;
    for e in ents {
        let Ok((parked, applied)) = q.get(e) else { continue };
        if parked {
            commands.entity(e).remove::<bevy::ecs::entity_disabling::Disabled>();
            // Re-extract its render instance (see `lodpark::touch_render_instance`).
            if let Ok(mut v) = vis.get_mut(e) {
                v.set_changed();
            }
            ready = false;
        } else if !applied {
            ready = false;
        }
    }
    ready
}

/// Puts a LOD's entities back on their recorded ranges, or (`from_zero`) has them draw from 0 m.
fn set_ranges(list: &[(Entity, VisibilityRange)], ranges: &mut Query<&mut VisibilityRange, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>>, from_zero: bool) {
    for (e, r) in list {
        if let Ok(mut vr) = ranges.get_mut(*e) {
            // rc176: parts keep a crossfading range while fades are on (`fade::part_range`).
            *vr = if super::fade::enabled() { super::fade::part_range(Some(r)) } else { r.clone() };
            if from_zero {
                vr.start_margin = 0.0..0.0;
            }
        }
    }
}

/// Has every respawned entity had its material (parked ones are out of range: they count) for
/// [`RESTORE_SETTLE_S`]? `pending` = (when the handover was asked, since when they all had it);
/// after [`RESTORE_MAX_WAIT_S`] it goes through regardless.
fn respawn_settled(ents: impl Iterator<Item = Entity>, q: &StandIn, pending: &mut (f32, Option<f32>), now: f32) -> bool {
    if now - pending.0 >= RESTORE_MAX_WAIT_S {
        return true;
    }
    let mut ents = ents;
    let all = ents.all(|e| q.get(e).is_ok_and(|(parked, applied)| applied || parked));
    if !all {
        pending.1 = None;
        return false;
    }
    now - *pending.1.get_or_insert(now) >= RESTORE_SETTLE_S
}

/// Instances with at least one entity, per LOD 0/1/2 (`count` is called per entity, in spawn
/// order, with the instance's id).
#[derive(Default)]
struct InstCounts {
    n: [u32; 3],
    last: [Option<(usize, usize)>; 3],
}

impl InstCounts {
    fn count(&mut self, lod: usize, inst: (usize, usize)) {
        if self.last[lod] != Some(inst) {
            self.last[lod] = Some(inst);
            self.n[lod] += 1;
        }
    }

    /// Every LOD0 instance also drew LOD1 and LOD2.
    fn lod2_covers(&self) -> bool {
        self.n[0] > 0 && self.n[1] == self.n[0] && self.n[2] == self.n[0]
    }
}

impl Lod0Track {
    /// LOD1 may be evicted under pressure (LOD2 stands in for it everywhere).
    fn lod1_evictable(&self) -> bool {
        !self.pinned && !self.lod1_fixed && self.lod1_glb.is_some() && !self.lod1_spawns.is_empty() && !self.lod2.is_empty() && self.insts.lod2_covers()
    }
}

/// RC26 §10b: seconds of travel the pressure reload line leads the [`crate::render::meshevict::NEAR_M`]
/// line by, at the camera's recent peak speed (never below broom cruise).
const FAR_EVICT_LEAD_S: f32 = 3.0;
/// Broom cruise (camera.rs: 20-28 m/s): the lead's floor, so a hover-then-boost still has 3 s.
const FAR_EVICT_MIN_SPEED: f32 = 28.0;
/// Speeds above this (teleports, cutscene cuts) do not stretch the lead further.
const FAR_EVICT_MAX_SPEED: f32 = 60.0;
/// Hysteresis band between the reload line and the evict line (m).
const FAR_EVICT_BAND_M: f32 = 60.0;
/// A track must stay beyond the evict line this long before it goes.
const FAR_EVICT_HOLD_S: f32 = 2.0;
/// Pressure-evicted LODs reloading at once after pressure ends (the burst is spread out).
const FAR_RELOADS_AT_ONCE: usize = 8;
/// The peak speed decays this fast (m/s per s).
const PEAK_SPEED_DECAY: f32 = 2.0;

/// (reload, evict) lines in m from the camera to a track's nearest instance surface, at the
/// camera's recent peak speed (m/s). The reload line is [`crate::render::meshevict::NEAR_M`] plus 3 s of
/// travel; the evict line is a [`FAR_EVICT_BAND_M`] band beyond it.
pub fn far_evict_lines(peak_speed: f32) -> (f32, f32) {
    let lead = FAR_EVICT_LEAD_S * peak_speed.clamp(FAR_EVICT_MIN_SPEED, FAR_EVICT_MAX_SPEED);
    let reload = crate::render::meshevict::NEAR_M + lead;
    (reload, reload + FAR_EVICT_BAND_M)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum FarStep {
    Keep,
    Evict,
    Reload,
}

/// One pressure decision for a LOD of a track (pure). `resident` = the LOD is in, `by_pressure`
/// = it is out because of pressure, `surface_m` = distance to the nearest instance surface,
/// `beyond_for_s` = how long it has been beyond the evict line (0 = not beyond).
fn far_step(resident: bool, by_pressure: bool, pressure: bool, surface_m: f32, beyond_for_s: f32, peak_speed: f32) -> FarStep {
    let (reload, evict) = far_evict_lines(peak_speed);
    if resident {
        if pressure && surface_m > evict && beyond_for_s >= FAR_EVICT_HOLD_S { FarStep::Evict } else { FarStep::Keep }
    } else if by_pressure && (!pressure || surface_m <= reload) {
        FarStep::Reload
    } else {
        FarStep::Keep
    }
}

/// CPU-side bytes of the meshes a LOD's parts hold (plus their mirrored copies).
fn parts_bytes(meshes: &Assets<Mesh>, mem: Option<&crate::meshmem::MeshMem>, parts: &[Part], flipped: &HashMap<AssetId<Mesh>, Handle<Mesh>>) -> u64 {
    let b = |h: &Handle<Mesh>| crate::meshmem::gpu_bytes(meshes, mem, h.id());
    parts.iter().map(|p| b(&p.mesh) + flipped.get(&p.mesh.id()).map_or(0, b)).sum()
}

const LOD0_EVICT_M: f32 = 80.0;
const LOD0_LOAD_M: f32 = 40.0;
const LOD0_EVICT_S: f32 = 5.0;

fn lod0_stream() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MESH_LOD_STREAM").map_or(true, |v| v != "0"))
}

/// See [`Lod0Track`]. Runs at 2 Hz over settled tiers (every frame while a reload is pending).
///
/// RC26 §10b: while `render::meshevict::pressure()` is on, LOD0 and then LOD1 of tracks whose
/// nearest instance surface is beyond the evict line ([`far_evict_lines`]: ≥ 150 m + 3 s of
/// travel + a band) also go, reach or not; they reload inside the reload line, or (spread out)
/// once pressure ends. Nothing within 150 m is ever evicted by pressure.
#[allow(clippy::too_many_arguments)]
fn lod0_residency(
    mut commands: Commands,
    mut tiers: ResMut<Tiers>,
    time: Res<Time<Real>>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    gmeshes: Res<Assets<GltfMesh>>,
    (mut meshes, mut mesh_mem): (ResMut<Assets<Mesh>>, Option<ResMut<crate::meshmem::MeshMem>>),
    // `Allow<Disabled>`: LOD1 parts may be parked (`lodpark`).
    mut ranges: Query<&mut VisibilityRange, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    over: Option<Res<super::stream::StreamOverride>>,
    mut last: Local<f32>,
    // RC26 §10b: the camera's last position, when, and its decaying peak speed (m/s).
    mut motion: Local<(Option<Vec3>, f32, f32)>,
    // RC27: stand-in readiness (see `StandIn`).
    (stand_in, mut stand_in_vis): (StandIn, StandInVis),
) {
    use crate::render::meshevict as me;
    use std::sync::atomic::Ordering::Relaxed;
    if !lod0_stream() {
        return;
    }
    // Behind a transition's curtain: measure from the arrival point and evict nothing.
    let covered = over.as_ref().is_some_and(|o| o.covered);
    let arrival = over.as_ref().filter(|o| o.covered).and_then(|o| o.focus);
    let now = time.elapsed_secs();
    // A pending stand-in handover runs every frame too (it must end as soon as it can).
    let reloading = tiers.active.iter().any(|t| {
        t.lod0.values().any(|l| l.reload.is_some() || l.lod1_reload.is_some() || l.lod1_restore.is_some() || l.lod2_restore.is_some() || l.lod1_prerange || l.lod2_prerange)
    });
    if now - *last < 0.5 && !reloading {
        return;
    }
    *last = now;
    let Some(cam) = arrival.or_else(|| cams.iter().next().map(GlobalTransform::translation)) else { return };
    let pressure = me::enabled() && me::pressure();
    {
        let (prev, prev_t, peak) = &mut *motion;
        let dt = now - *prev_t;
        if let Some(p) = *prev
            && dt > 0.0
        {
            // A jump (teleport, arrival point) is not a speed.
            let dist = p.distance(cam);
            let v = if dist > 300.0 { 0.0 } else { dist / dt };
            *peak = v.min(FAR_EVICT_MAX_SPEED).max(*peak - PEAK_SPEED_DECAY * dt).max(0.0);
        }
        *prev = Some(cam);
        *prev_t = now;
    }
    let peak = motion.2;
    let (reload_line, evict_line) = far_evict_lines(peak);
    let mut candidates = 0u32;
    let mut candidate_bytes = 0u64;
    let mut evicted_bytes = 0u64;
    let mut pressure_reloads = tiers.active.iter().flat_map(|t| t.lod0.values()).filter(|l| l.lod1_reload.is_some() || (l.reload.is_some() && l.lod0_by_pressure)).count();
    let t = &mut *tiers;
    for tier in t.active.iter_mut() {
        if !tier.is_settled() || tier.lod0.is_empty() {
            continue;
        }
        let tag = TierMember(tier.id);
        let spawn_fade = tier.spawn_fade();
        let prefix = tier.prefix.clone().unwrap_or_default();
        let keys: Vec<String> = tier.lod0.keys().cloned().collect();
        for key in keys {
            let Some(tr) = tier.lod0.get_mut(&key) else { continue };
            // RC27: a respawned LOD takes its range back from its stand-in only once it can draw.
            if let Some(since) = tr.lod1_restore.as_mut()
                && respawn_settled(tr.lod0.iter().copied(), &stand_in, since, now)
            {
                for (e, r) in &tr.lod1 {
                    if let Ok(mut vr) = ranges.get_mut(*e) {
                        *vr = r.clone();
                    }
                }
                tr.lod1_restore = None;
            }
            if let Some(since) = tr.lod2_restore.as_mut()
                && respawn_settled(tr.lod1.iter().map(|(e, _)| *e), &stand_in, since, now)
            {
                for (e, r) in &tr.lod2 {
                    if let Ok(mut vr) = ranges.get_mut(*e) {
                        *vr = r.clone();
                    }
                }
                tr.lod2_restore = None;
            }
            if tr.pinned || tr.spawns.is_empty() {
                // A pending stand-in never outlives the eviction it was for.
                if std::mem::take(&mut tr.lod1_prerange) {
                    set_ranges(&tr.lod1, &mut ranges, false);
                }
                if std::mem::take(&mut tr.lod2_prerange) {
                    set_ranges(&tr.lod2, &mut ranges, false);
                }
                continue;
            }
            let d = tr.centers.iter().map(|c| c.distance(cam)).fold(f32::MAX, f32::min);
            // To the nearest instance's surface: a big mesh's origin may be far while it is not.
            let surface = (d - tr.radius).max(0.0);
            let beyond = !covered && surface > evict_line;
            if beyond && (tr.resident || (tr.lod1_evictable() && !tr.lod1_out)) {
                candidates += 1;
                // What evicting it would free: LOD0 (a pressure eviction: not one the reach rule
                // makes anyway), else LOD1 (parity §7.4: the lever's real size).
                if let Some(prep) = tier.meshes.get(&key) {
                    let reach_far = d > tr.reach + LOD0_EVICT_M;
                    let lod = if tr.resident { (!reach_far).then_some(0) } else { Some(1) };
                    if let Some(parts) = lod.and_then(|l| prep.lods.get(l)) {
                        candidate_bytes += parts_bytes(&meshes, mesh_mem.as_deref(), &parts.0, &prep.flipped);
                    }
                }
            }
            // --- LOD1 (pressure only; LOD2 stands in, LOD0 must already be out) ---
            'lod1: {
                if !tr.lod1_out {
                    if !tr.lod1_evictable() || tr.resident || tr.reload.is_some() {
                        tr.lod1_far_since = None;
                        if std::mem::take(&mut tr.lod2_prerange) {
                            set_ranges(&tr.lod2, &mut ranges, false);
                        }
                        break 'lod1;
                    }
                    let since = if beyond {
                        now - *tr.lod1_far_since.get_or_insert(now)
                    } else {
                        tr.lod1_far_since = None;
                        0.0
                    };
                    if far_step(true, false, pressure, if beyond { surface } else { 0.0 }, since, peak) != FarStep::Evict {
                        if std::mem::take(&mut tr.lod2_prerange) {
                            set_ranges(&tr.lod2, &mut ranges, false);
                        }
                        break 'lod1;
                    }
                    let (Some(glb), Some(prep)) = (tr.lod1_glb.clone(), tier.meshes.get_mut(&key)) else { break 'lod1 };
                    let ids: HashSet<AssetId<Mesh>> = prep.lods[1].0.iter().map(|p| p.mesh.id()).collect();
                    if prep.collision_parts.iter().any(|(_, h)| ids.contains(&h.id())) {
                        if matches!(prep.trimesh, Trimesh::Done(_)) {
                            prep.collision_parts.retain(|(_, h)| !ids.contains(&h.id()));
                        } else {
                            tr.lod1_fixed = true;
                            break 'lod1;
                        }
                    }
                    // RC27: LOD2 draws from 0 m first, and LOD1 goes only once LOD2 can draw
                    // (unparked, material on); until then both stay.
                    if !tr.lod2_prerange {
                        set_ranges(&tr.lod2, &mut ranges, true);
                        tr.lod2_prerange = true;
                    }
                    if !stand_in_ready(tr.lod2.iter().map(|(e, _)| *e), &stand_in, &mut commands, &mut stand_in_vis) {
                        me::HANDOVER_WAITS.fetch_add(1, Relaxed);
                        break 'lod1;
                    }
                    tr.lod2_prerange = false;
                    tr.lod2_restore = None;
                    tr.lod1_bytes = parts_bytes(&meshes, mesh_mem.as_deref(), &prep.lods[1].0, &prep.flipped);
                    for (e, _) in tr.lod1.drain(..) {
                        t.despawn.push_back(e);
                    }
                    for p in prep.lods[1].0.iter_mut() {
                        prep.flipped.remove(&p.mesh.id());
                        p.mesh = Handle::default();
                    }
                    tier.glbs.remove(&glb);
                    tier.entities = tier.entities.saturating_sub(tr.lod1_spawns.len());
                    tr.lod1_out = true;
                    tr.lod1_far_since = None;
                    me::EVICTIONS.fetch_add(1, Relaxed);
                } else {
                    let lod0_wants = d <= tr.reach + LOD0_LOAD_M;
                    if !lod0_wants && far_step(false, true, pressure, surface, 0.0, peak) != FarStep::Reload {
                        break 'lod1;
                    }
                    // After pressure: a few at a time (they are far; nothing waits on them).
                    if tr.lod1_reload.is_none() && !lod0_wants && pressure_reloads >= FAR_RELOADS_AT_ONCE {
                        break 'lod1;
                    }
                    let Some(glb) = tr.lod1_glb.clone() else { break 'lod1 };
                    let h = match &tr.lod1_reload {
                        Some(h) => h.clone(),
                        None => {
                            pressure_reloads += 1;
                            tr.lod1_reload.insert(strip_later(server.load::<Gltf>(format!("{prefix}{glb}")))).clone()
                        }
                    };
                    if server.load_state(&h).is_failed() {
                        // LOD2 keeps drawing from 0 m; LOD0 stays out (it needs LOD1 under it).
                        warn!("tier {}: LOD1 {glb} failed to reload after a VRAM-pressure eviction; {key} keeps drawing LOD2", tier.key);
                        tr.lod1_reload = None;
                        tr.pinned = true;
                        break 'lod1;
                    }
                    let Some(g) = gltfs.get(&h) else { break 'lod1 };
                    let prep_glb = prepare_glb(g, &nodes, &gmeshes, &meshes);
                    let Some(parts) = prep_glb.by_lod.values().next().cloned() else {
                        tr.lod1_reload = None;
                        tr.pinned = true;
                        break 'lod1;
                    };
                    for part in &parts {
                        prepare_mesh(&mut meshes, &part.mesh);
                    }
                    let mut cx = MeshCtx { mem: mesh_mem.as_deref_mut(), server: &server };
                    let (spawned, flipped) = respawn_parts(&mut commands, (&mut meshes, &mut cx), &parts, &tr.lod1_spawns, tag, !tr.resident, spawn_fade);
                    // The reloaded LOD's readers are done with it again.
                    if let Some(mem) = cx.mem {
                        parts.iter().for_each(|p| mem.release_when_idle(p.mesh.id()));
                        flipped.values().for_each(|h| mem.release_unread(h.id()));
                    }
                    tr.lod1 = spawned;
                    // RC27: LOD2 keeps drawing from 0 m until the new LOD1 can draw (see the top of
                    // the loop), never a frame with neither.
                    tr.lod2_restore = Some((now, None));
                    if let Some(prep) = tier.meshes.get_mut(&key) {
                        for (i, p) in prep.lods[1].0.iter_mut().enumerate() {
                            if let Some(np) = parts.get(i) {
                                p.mesh = np.mesh.clone();
                            }
                        }
                        prep.flipped.extend(flipped);
                    }
                    tier.glbs.insert(glb, h);
                    tier.entities += tr.lod1_spawns.len();
                    tr.lod1_reload = None;
                    tr.lod1_out = false;
                    tr.lod1_bytes = 0;
                    me::RELOADS.fetch_add(1, Relaxed);
                }
            }
            if tr.lod1_out {
                evicted_bytes += tr.lod1_bytes;
            }
            if tr.pinned {
                continue;
            }
            // --- LOD0 (reach rule, plus pressure) ---
            if tr.resident {
                let reach_far = !covered && d > tr.reach + LOD0_EVICT_M;
                let pressure_far = pressure && beyond;
                if !reach_far && !pressure_far {
                    tr.far_since = None;
                    if std::mem::take(&mut tr.lod1_prerange) {
                        set_ranges(&tr.lod1, &mut ranges, false);
                    }
                    continue;
                }
                let since = *tr.far_since.get_or_insert(now);
                let hold = if reach_far { LOD0_EVICT_S } else { FAR_EVICT_HOLD_S };
                if now - since < hold {
                    continue;
                }
                let Some(prep) = tier.meshes.get_mut(&key) else { continue };
                // The collider cache must not need the LOD0 meshes any more.
                let ids: HashSet<AssetId<Mesh>> = prep.lods[0].0.iter().map(|p| p.mesh.id()).collect();
                if prep.collision_parts.iter().any(|(_, h)| ids.contains(&h.id())) {
                    if matches!(prep.trimesh, Trimesh::Done(_)) {
                        prep.collision_parts.retain(|(_, h)| !ids.contains(&h.id()));
                    } else {
                        tr.pinned = true;
                        if std::mem::take(&mut tr.lod1_prerange) {
                            set_ranges(&tr.lod1, &mut ranges, false);
                        }
                        continue;
                    }
                }
                // RC27: LOD1 draws from 0 m first; LOD0 goes only once LOD1 can draw.
                if !tr.lod1_prerange {
                    set_ranges(&tr.lod1, &mut ranges, true);
                    tr.lod1_prerange = true;
                }
                if !stand_in_ready(tr.lod1.iter().map(|(e, _)| *e), &stand_in, &mut commands, &mut stand_in_vis) {
                    me::HANDOVER_WAITS.fetch_add(1, Relaxed);
                    continue;
                }
                tr.lod0_by_pressure = !reach_far;
                tr.lod0_bytes = if reach_far { 0 } else { parts_bytes(&meshes, mesh_mem.as_deref(), &prep.lods[0].0, &prep.flipped) };
                tr.lod1_prerange = false;
                tr.lod1_restore = None;
                for e in tr.lod0.drain(..) {
                    t.despawn.push_back(e);
                }
                for p in prep.lods[0].0.iter_mut() {
                    prep.flipped.remove(&p.mesh.id());
                    p.mesh = Handle::default();
                }
                tier.glbs.remove(&tr.glb);
                tier.entities = tier.entities.saturating_sub(tr.spawns.len());
                tr.resident = false;
                tr.far_since = None;
                if tr.lod0_by_pressure {
                    me::EVICTIONS.fetch_add(1, Relaxed);
                    evicted_bytes += tr.lod0_bytes;
                }
            } else {
                let in_reach = d <= tr.reach + LOD0_LOAD_M;
                // Pressure over and out of reach anyway: an ordinary reach eviction now.
                if !pressure && !in_reach && tr.reload.is_none() {
                    tr.lod0_by_pressure = false;
                }
                if tr.lod0_by_pressure {
                    evicted_bytes += tr.lod0_bytes;
                }
                // Under pressure LOD0 comes back only inside the reload line; it needs LOD1 under it.
                let want = in_reach && !tr.lod1_out && (!pressure || surface <= reload_line);
                if !want || (!pressure && tr.lod0_by_pressure && tr.reload.is_none() && pressure_reloads >= FAR_RELOADS_AT_ONCE) {
                    continue;
                }
                if tr.lod0_by_pressure && tr.reload.is_none() {
                    pressure_reloads += 1;
                }
                let h = tr.reload.get_or_insert_with(|| strip_later(server.load::<Gltf>(format!("{prefix}{}", tr.glb)))).clone();
                if server.load_state(&h).is_failed() {
                    tr.reload = None;
                    tr.pinned = true;
                    continue;
                }
                let Some(g) = gltfs.get(&h) else { continue };
                let prep_glb = prepare_glb(g, &nodes, &gmeshes, &meshes);
                let Some(parts) = prep_glb.by_lod.values().next().cloned() else {
                    tr.pinned = true;
                    continue;
                };
                for part in &parts {
                    prepare_mesh(&mut meshes, &part.mesh);
                }
                let mut flipped: HashMap<AssetId<Mesh>, Handle<Mesh>> = HashMap::new();
                let mut cx = MeshCtx { mem: mesh_mem.as_deref_mut(), server: &server };
                for (spec, pi, mirror) in &tr.spawns {
                    let Some(part) = parts.get(*pi) else { continue };
                    let mesh = if *mirror {
                        match flipped.get(&part.mesh.id()) {
                            Some(m) => m.clone(),
                            None => match flip_of(&mut meshes, &mut cx, &part.mesh) {
                                Some(fh) => {
                                    flipped.insert(part.mesh.id(), fh.clone());
                                    fh
                                }
                                None => part.mesh.clone(),
                            },
                        }
                    } else {
                        part.mesh.clone()
                    };
                    let e = PartSpawn { mesh, ..spec.clone() }.spawn(&mut commands, tag, false, false, spawn_fade);
                    tr.lod0.push(e);
                }
                // The reloaded LOD0's readers are done with it again.
                if let Some(mem) = cx.mem {
                    parts.iter().for_each(|p| mem.release_when_idle(p.mesh.id()));
                    flipped.values().for_each(|h| mem.release_unread(h.id()));
                }
                // RC27: LOD1 keeps drawing from 0 m until the new LOD0 can draw.
                tr.lod1_restore = Some((now, None));
                if let Some(prep) = tier.meshes.get_mut(&key) {
                    for (i, p) in prep.lods[0].0.iter_mut().enumerate() {
                        if let Some(np) = parts.get(i) {
                            p.mesh = np.mesh.clone();
                        }
                    }
                    prep.flipped.extend(flipped);
                }
                tier.glbs.insert(tr.glb.clone(), h);
                tier.entities += tr.spawns.len();
                tr.reload = None;
                tr.resident = true;
                if tr.lod0_by_pressure {
                    evicted_bytes = evicted_bytes.saturating_sub(tr.lod0_bytes);
                    tr.lod0_by_pressure = false;
                    tr.lod0_bytes = 0;
                    me::RELOADS.fetch_add(1, Relaxed);
                }
            }
        }
    }
    me::CANDIDATES.store(candidates, Relaxed);
    me::CANDIDATE_BYTES.store(candidate_bytes, Relaxed);
    me::EVICTED_BYTES.store(evicted_bytes, Relaxed);
}

/// Respawns a LOD's entities from their recorded spawns (`parts` = the reloaded glb's parts),
/// mirrored copies included. `from_zero`: the LOD below is out, so these draw from 0 m.
/// Returns the entities with their original ranges, and the mirrored meshes made.
fn respawn_parts(
    commands: &mut Commands,
    (meshes, cx): (&mut Assets<Mesh>, &mut MeshCtx),
    parts: &[Part],
    spawns: &[(PartSpawn, usize, bool)],
    tag: TierMember,
    from_zero: bool,
    fade: Option<bevy::pbr::OpenhlMeshFade>,
) -> (Vec<(Entity, VisibilityRange)>, HashMap<AssetId<Mesh>, Handle<Mesh>>) {
    let mut flipped: HashMap<AssetId<Mesh>, Handle<Mesh>> = HashMap::new();
    let mut out = vec![];
    for (spec, pi, mirror) in spawns {
        let (Some(part), Some(range)) = (parts.get(*pi), spec.range.clone()) else { continue };
        let mesh = if *mirror {
            match flipped.get(&part.mesh.id()) {
                Some(m) => m.clone(),
                None => match flip_of(meshes, cx, &part.mesh) {
                    Some(fh) => {
                        flipped.insert(part.mesh.id(), fh.clone());
                        fh
                    }
                    None => part.mesh.clone(),
                },
            }
        } else {
            part.mesh.clone()
        };
        let mut s = PartSpawn { mesh, ..spec.clone() };
        if from_zero && let Some(r) = s.range.as_mut() {
            r.start_margin = 0.0..0.0;
        }
        out.push((s.spawn(commands, tag, false, false, fade), range));
    }
    (out, flipped)
}

/// Everything needed to spawn one render entity (now, or later by a stream cell).
#[derive(Clone)]
struct PartSpawn {
    mesh: Handle<Mesh>,
    material: String,
    tf: Transform,
    range: Option<VisibilityRange>,
    no_shadow: bool,
    lamp: Option<LampActor>,
}

impl PartSpawn {
    /// `parked`: spawned with [`Disabled`] (out of its range; see `lodpark::spawn_parked`).
    /// `fade`: the rc176 fade component (`Tier::spawn_fade`; None = fades off).
    fn spawn(&self, commands: &mut Commands, tag: TierMember, gpu_cull: bool, parked: bool, fade: Option<bevy::pbr::OpenhlMeshFade>) -> Entity {
        let mut e = commands.spawn((LevelEntity, tag, Mesh3d(self.mesh.clone()), GltfMaterialName(self.material.clone()), self.tf));
        if parked {
            e.insert(bevy::ecs::entity_disabling::Disabled);
            // RC35 (owner: "a lot of the trees are not rendering" in the Forbidden Forest after a broom
            // flight): Bevy's `sync_simple_transforms` only copies `Transform` into `GlobalTransform`
            // on `Changed<Transform>` / `Added<GlobalTransform>`, through a default query that skips
            // `Disabled` entities. A part spawned parked missed that change for good: once unparked it
            // kept `GlobalTransform::IDENTITY`, so it drew at the world origin, and `lodpark` measured
            // its distance there (it mostly never unparked at all). Everything a tile spawned parked
            // while the camera was far away (a flight in, a far start) was missing on arrival. Tier parts
            // are parentless, so their global transform is their transform: set it at spawn.
            // `OPENHL_PARKED_GLOBAL_TF=0` = old behaviour (A/B).
            if parked_global_tf() {
                e.insert(GlobalTransform::from(self.tf));
            }
        }
        if let Some(f) = fade {
            // rc176: fades draw only in the dither variant (`fade::part_range`).
            e.insert((f, super::fade::part_range(self.range.as_ref())));
        } else if let Some(r) = &self.range {
            e.insert(r.clone());
        }
        if self.no_shadow {
            e.insert(NotShadowCaster);
        }
        if gpu_cull {
            e.insert(NoCpuCulling);
        }
        if let Some(l) = &self.lamp {
            e.insert(l.clone());
        }
        e.id()
    }
}

/// `OPENHL_PARKED_GLOBAL_TF=0`: parts spawned parked get no `GlobalTransform` of their own (the
/// pre-RC35 bug: they keep the identity, see [`PartSpawn::spawn`]).
fn parked_global_tf() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PARKED_GLOBAL_TF").map_or(true, |v| v != "0"))
}

/// Cell size (m) for distance-streamed parts.
const CELL_STREAM_M: f32 = 64.0;
/// Parts whose last visible distance (HL cull end, after LOD ranges) is at most this
/// are streamed by cell instead of living as entities all the time.
const CELL_STREAM_MAX_M: f32 = 1000.0;
/// A cell spawns when the camera is within `reach + margin` of its bounds and despawns
/// beyond `reach + 2 · margin`, `margin` = half its reach within 15..60 m (short-reach
/// parts, e.g. foliage LOD0, only exist near the camera).
fn cell_margins(reach: f32) -> (f32, f32) {
    let m = if reach_classes() { (reach * 0.5).clamp(15.0, 60.0) } else { 60.0 };
    (m, 2.0 * m)
}

/// Reach classes (m) stream cells are split by (upper bounds).
const REACH_CLASSES: [f32; 7] = [15.0, 30.0, 60.0, 120.0, 250.0, 500.0, CELL_STREAM_MAX_M];

fn reach_class(reach: f32) -> u8 {
    if !reach_classes() {
        return 0;
    }
    REACH_CLASSES.iter().position(|c| reach <= *c).unwrap_or(REACH_CLASSES.len() - 1) as u8
}

/// `OPENHL_CELL_REACH=0`: one cell per position with a fixed 60 m margin (the old rule, A/B).
fn reach_classes() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CELL_REACH").map_or(true, |v| v != "0"))
}

/// A spatial cell of parts HL culls by distance (foliage, `CachedMaxDrawDistance`
/// props). Its entities exist only while the camera is within their reach: out of
/// reach they'd be invisible anyway but would still cost Bevy per-entity work every
/// frame (visibility, range checks, extraction; docs/design/performance.md).
#[derive(Default)]
struct StreamCell {
    lo: Vec3,
    hi: Vec3,
    /// Farthest distance (to an entity origin) at which any part is visible.
    reach: f32,
    parts: Vec<PartSpawn>,
    /// Spawned entities (empty when out of reach).
    live: Vec<Entity>,
    /// Parts spawned so far (spawning is budgeted across frames).
    cursor: usize,
}

/// Per frame: spawn the parts of stream cells coming within reach of the camera
/// (nearest first, budgeted), queue the entities of cells going out of reach for
/// despawn.
fn stream_cells(
    mut commands: Commands,
    mut tiers: ResMut<Tiers>,
    settings: Res<TierSettings>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    park: Res<super::lodpark::ParkFocus>,
    mut park_stats: ResMut<super::lodpark::LodParkStats>,
) {
    let Some(cam) = cams.iter().next().map(|c| c.translation()) else {
        // No camera: nothing is in reach, so nothing is pending.
        for tier in tiers.active.iter_mut() {
            tier.cells_near_pending = 0;
        }
        return;
    };
    let t = &mut *tiers;
    let mut want: Vec<(f32, usize, (IVec3, u8))> = vec![];
    let mut pending = 0usize;
    for (ti, tier) in t.active.iter_mut().enumerate() {
        if !matches!(tier.phase, TierPhase::Layers | TierPhase::Ready) {
            continue;
        }
        let mut near = 0usize;
        for (key, c) in tier.cells.iter_mut() {
            let d = (cam - cam.clamp(c.lo, c.hi)).length();
            let (spawn_m, despawn_m) = cell_margins(c.reach);
            if d <= c.reach + spawn_m {
                if c.cursor < c.parts.len() {
                    want.push((d, ti, *key));
                    pending += c.parts.len() - c.cursor;
                    // Visible now (not just within the spawn margin): the tier isn't complete.
                    if d <= c.reach {
                        near += c.parts.len() - c.cursor;
                    }
                }
            } else if d > c.reach + despawn_m && c.cursor > 0 {
                tier.entities = tier.entities.saturating_sub(c.live.len());
                t.despawn.extend(c.live.drain(..));
                c.cursor = 0;
            }
        }
        tier.cells_near_pending = near;
    }
    want.sort_by(|a, b| a.0.total_cmp(&b.0));
    // One entity budget per frame for everything the loader spawns (the render world pays
    // per new entity: extraction + specialization in every view).
    let mut budget = settings.cell_spawn_per_frame.min(t.entities_left);
    t.last_frame_entities += budget;
    for (_, ti, key) in want {
        if budget == 0 {
            break;
        }
        let tier = &mut t.active[ti];
        let tag = TierMember(tier.id);
        let spawn_fade = tier.spawn_fade();
        let gpu_cull = settings.gpu_culling;
        let Some(c) = tier.cells.get_mut(&key) else { continue };
        let n = (c.parts.len() - c.cursor).min(budget);
        for p in &c.parts[c.cursor..c.cursor + n] {
            let parked = super::lodpark::spawn_parked(&park, p.range.as_ref(), p.tf.translation, gpu_cull);
            park_stats.spawned_parked += parked as u64;
            c.live.push(p.spawn(&mut commands, tag, gpu_cull, parked, spawn_fade));
        }
        c.cursor += n;
        budget -= n;
        tier.entities += n;
    }
    // Only what was actually spawned counts.
    t.last_frame_entities -= budget;
    t.cells_pending = pending;
}

/// World AABB of a local (center, half extents) box under `aff`.
fn aabb_of(aff: Affine3A, c: Vec3, h: Vec3) -> (Vec3, Vec3) {
    let (mut lo, mut hi) = (Vec3::MAX, Vec3::MIN);
    for i in 0..8 {
        let s = Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 });
        let p = aff.transform_point3(c + h * s);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

/// Cell size (m) for merging static translucent parts: one draw per (tier, cell,
/// material) instead of one sorted draw per decal (docs/design/performance.md).
/// Decals lie on opaque surfaces, so their order among themselves doesn't matter;
/// the cell keeps frustum culling local and the merged mesh sorts by its centre.
const MERGE_CELL_M: f32 = 250.0;

/// [`MERGE_CELL_M`], or `OPENHL_MERGE_CELL_M` (A/B).
fn merge_cell_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MERGE_CELL_M").ok().and_then(|v| v.parse().ok()).filter(|v: &f32| *v > 1.0).unwrap_or(MERGE_CELL_M))
}

/// Triangle-list meshes with only the attributes the merge carries. (Layout only: also asked of
/// what `meshmem` keeps of a released mesh.)
fn mergeable(m: &Mesh) -> bool {
    use bevy::mesh::PrimitiveTopology;
    m.primitive_topology() == PrimitiveTopology::TriangleList
        && m.attributes().all(|(a, _)| {
            [Mesh::ATTRIBUTE_POSITION.id, Mesh::ATTRIBUTE_NORMAL.id, Mesh::ATTRIBUTE_TANGENT.id, Mesh::ATTRIBUTE_UV_0.id, Mesh::ATTRIBUTE_UV_1.id]
                .contains(&a.id)
        })
        && matches!(m.attribute(Mesh::ATTRIBUTE_POSITION), Some(VertexAttributeValues::Float32x3(_)))
}

/// Bakes `parts` (mesh, world affine) into meshes relative to `origin`, one per
/// vertex layout. Mirrored parts get their winding reversed; normals use the
/// inverse transpose, tangents keep their handedness under mirroring.
fn merge_meshes(parts: &[(Handle<Mesh>, Affine3A)], (meshes, mem): (&Assets<Mesh>, Option<&crate::meshmem::MeshMem>), server: &AssetServer, origin: Vec3) -> Vec<Mesh> {
    use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology};
    #[derive(Default)]
    struct Acc {
        pos: Vec<[f32; 3]>,
        nrm: Vec<[f32; 3]>,
        tan: Vec<[f32; 4]>,
        uv0: Vec<[f32; 2]>,
        uv1: Vec<[f32; 2]>,
        idx: Vec<u32>,
    }
    // Pool meshes may carry packed formats (`vpack`): read them back as f32.
    let f3 = |m: &Mesh, a| crate::vpack::read_f3(m, a);
    let f2 = |m: &Mesh, a| crate::vpack::read_f2(m, a);
    let mut groups: BTreeMap<u8, Acc> = BTreeMap::new();
    for (h, aff) in parts {
        // (Merge sources keep their data, `MeshMem::keep`; one another tier released first is read
        // from its glb again.)
        let Some(m) = crate::meshmem::read(meshes, mem, server, h.id()) else {
            warn!("translucent merge: mesh {:?} has no data in the main world and no glb to read: left out", server.get_path(h.id().untyped()));
            continue;
        };
        let m = &*m;
        let Some(pos) = f3(m, Mesh::ATTRIBUTE_POSITION) else { continue };
        let nrm = f3(m, Mesh::ATTRIBUTE_NORMAL);
        let tan = crate::vpack::read_f4(m, Mesh::ATTRIBUTE_TANGENT);
        let uv0 = f2(m, Mesh::ATTRIBUTE_UV_0);
        let uv1 = f2(m, Mesh::ATTRIBUTE_UV_1);
        let sig = nrm.is_some() as u8 | (tan.is_some() as u8) << 1 | (uv0.is_some() as u8) << 2 | (uv1.is_some() as u8) << 3;
        let acc = groups.entry(sig).or_default();
        let base = acc.pos.len() as u32;
        let m3 = aff.matrix3;
        let det = m3.determinant();
        let nm = m3.inverse().transpose();
        acc.pos.extend(pos.iter().map(|p| (aff.transform_point3(Vec3::from(*p)) - origin).to_array()));
        if let Some(n) = nrm {
            acc.nrm.extend(n.iter().map(|n| (nm * Vec3::from(*n)).normalize_or(Vec3::Y).to_array()));
        }
        if let Some(t) = tan {
            acc.tan.extend(t.iter().map(|t| {
                let v = (m3 * Vec3::new(t[0], t[1], t[2])).normalize_or(Vec3::X);
                [v.x, v.y, v.z, if det < 0.0 { -t[3] } else { t[3] }]
            }));
        }
        if let Some(u) = uv0 {
            acc.uv0.extend(u);
        }
        if let Some(u) = uv1 {
            acc.uv1.extend(u);
        }
        let idx: Vec<u32> = match m.indices() {
            Some(i) => i.iter().map(|x| x as u32).collect(),
            None => (0..pos.len() as u32).collect(),
        };
        for t in idx.as_chunks::<3>().0 {
            if det < 0.0 {
                acc.idx.extend([base + t[0], base + t[2], base + t[1]]);
            } else {
                acc.idx.extend([base + t[0], base + t[1], base + t[2]]);
            }
        }
    }
    groups
        .into_values()
        .filter(|a| !a.idx.is_empty())
        .map(|a| {
            let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
            m.insert_attribute(Mesh::ATTRIBUTE_POSITION, a.pos);
            if !a.nrm.is_empty() {
                m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, a.nrm);
            }
            if !a.tan.is_empty() {
                m.insert_attribute(Mesh::ATTRIBUTE_TANGENT, a.tan);
            }
            if !a.uv0.is_empty() {
                m.insert_attribute(Mesh::ATTRIBUTE_UV_0, a.uv0);
            }
            if !a.uv1.is_empty() {
                m.insert_attribute(Mesh::ATTRIBUTE_UV_1, a.uv1);
            }
            m.insert_indices(Indices::U32(a.idx));
            // Same packed layout as the pool meshes it merges (`vpack`).
            crate::vpack::pack(&mut m);
            m
        })
        .collect()
}

/// Builds colliders from the cursor (budgeted); trimeshes on background tasks.
/// `OPENHL_COLLIDER_TRANSFORM=1`: level colliders keep their `Transform` (A/B only).
fn collider_transform_free() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_COLLIDER_TRANSFORM").is_ok_and(|v| v == "1"))
}

const UNIT_SCALE: [i32; 3] = [10000, 10000, 10000];

/// Spawns one static level collider (WP-FL8, transitions.md §6f). Unit scale: transform-free,
/// with explicit `Position` / `Rotation` and the transform components removed, so avian's
/// per-frame transform sync, propagation and collider-scale passes never visit it (render-9: 18.9k
/// tier colliders). avian makes `Transform` a required component of `Position` / `Rotation`, hence
/// the removal after the spawn. A scaled collider keeps its `Transform` (avian scales it at insert).
/// Readers of a collider's pose use [`super::collider_pose`].
fn spawn_level_collider(commands: &mut Commands, tag: TierMember, col: Collider, tf: Transform, client_only: bool, blocker: bool) {
    let mut e = if collider_transform_free() && quant(tf.scale) == UNIT_SCALE {
        let mut e = commands.spawn((LevelEntity, LevelCollider, tag, RigidBody::Static, col, Position(tf.translation), Rotation(tf.rotation)));
        e.remove::<(Transform, GlobalTransform, bevy::transform::components::TransformTreeChanged)>();
        e
    } else {
        commands.spawn((LevelEntity, LevelCollider, tag, RigidBody::Static, col, tf))
    };
    if client_only {
        e.insert(colliders::client_only_layers());
    } else if blocker {
        // `BlockOnlyPawns`: characters only (the Overland's bit, as the server's `shared::worldcol`).
        e.insert(colliders::blocker_layers(avian3d::prelude::LayerMask::DEFAULT.0));
    }
}

/// The base trimesh with `scale` baked into its vertices, as a unit-scale collider: what avian's
/// insert hook would otherwise build on the main thread for every scaled instance (a full vertex
/// copy + BVH clone each), here once per (mesh, scale) per tier on a task. The shared bake
/// ([`colliders::scale_trimesh`], signed: mirrored instances collide where they draw); the server
/// bakes the same way on its loader threads (`worldcol::build_tier_colliders_from`).
fn bake_scale(base: &Collider, scale: Vec3) -> Collider {
    colliders::scale_trimesh(base, scale)
}

/// Routes a trimesh instance whose base trimesh is built: unit scale straight to `ready`; scaled
/// ones to their baked copy (`ready` once built, else queued behind its task).
fn place_trimesh(c: &mut Colliders, prep: &mut MeshPrep, mesh: &str, base: &Collider, tf: Transform) {
    let key = quant(tf.scale);
    let rigid = Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE };
    if key == UNIT_SCALE {
        c.ready.push((base.clone(), rigid));
        return;
    }
    if !collider_transform_free() {
        // A/B: the old path (avian scales the shared trimesh at insert).
        c.ready.push((base.clone(), tf));
        return;
    }
    match prep.scaled.get(&key) {
        Some(Trimesh::Done(Some(col))) => c.ready.push((col.clone(), rigid)),
        Some(Trimesh::Done(None)) => {}
        Some(Trimesh::Building(_)) => c.waiting_scaled.entry((mesh.to_string(), key)).or_default().push(rigid),
        Some(Trimesh::None) | None => {
            let (base, scale) = (base.clone(), tf.scale);
            c.bake_tasks += 1;
            prep.scaled.insert(key, Trimesh::Building(AsyncComputeTaskPool::get().spawn(async move { Some(bake_scale(&base, scale)) })));
            c.waiting_scaled.entry((mesh.to_string(), key)).or_default().push(rigid);
        }
    }
}

/// Trimesh level colliders are built only for instances within this distance (m) of the camera,
/// the local player or a transition's arrival point (less the camera-speed lead,
/// `lodpark::ParkFocus::near_dist`); farther ones wait in [`Colliders::deferred`] until one comes
/// near. RC48 RAM work: the scaled trimesh copies were ~1.0-1.1 GB of the client's heap, over half
/// of it for instances 150-600 m away, while nothing client-side queries the world that far (combat
/// rays reach 60 m, foot IK 14 m, GI refreshes within ~40 m). `OPENHL_COLLIDER_REACH_M=<m>`;
/// `0` = every instance of a colliding tier, as RC48 and earlier.
pub fn collider_reach_m() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let v = std::env::var("OPENHL_COLLIDER_REACH_M").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(COLLIDER_REACH_M);
        (v > 0.0).then_some(v)
    })
}

/// Default of [`collider_reach_m`].
pub const COLLIDER_REACH_M: f32 = 120.0;

/// Frames between [`deferred_step`]'s distance passes.
const DEFERRED_EVERY: u32 = 15;

/// Builds and spawns a colliding tier's deferred trimesh instances once they come within
/// [`collider_reach_m`] (one distance pass every [`DEFERRED_EVERY`] frames; base trimeshes and
/// scale bakes on tasks, spawns within the frame's budget, as the build does). One-way: what was
/// built stays until the tier's collision is switched off or the tier unloads.
fn deferred_step(commands: &mut Commands, tier: &mut Tier, (meshes, server): (&Assets<Mesh>, &AssetServer), budget: &mut Budget, focus: &super::lodpark::ParkFocus) {
    let ub = tier.opts.unbudgeted;
    let client_only = tier.opts.client_only_collision;
    let tag = TierMember(tier.id);
    let c = &mut tier.colliders;
    if c.deferred_wait > 0 {
        c.deferred_wait -= 1;
    } else if !c.deferred.is_empty() {
        c.deferred_wait = DEFERRED_EVERY;
        let reach = collider_reach_m().unwrap_or(f32::MAX);
        let mut i = 0;
        while i < c.deferred.len() {
            if focus.near_dist(c.deferred[i].1.translation).is_some_and(|d| d > reach) {
                i += 1;
                continue;
            }
            let Some(prep) = tier.meshes.get_mut(c.deferred[i].0.as_str()) else {
                c.deferred.swap_remove(i);
                continue;
            };
            match &prep.trimesh {
                Trimesh::Done(Some(col)) => {
                    let col = col.clone();
                    let (mesh, tf) = c.deferred.swap_remove(i);
                    place_trimesh(c, prep, &mesh, &col, tf);
                }
                Trimesh::Done(None) => {
                    c.deferred.swap_remove(i);
                }
                Trimesh::Building(_) => {
                    let (mesh, tf) = c.deferred.swap_remove(i);
                    c.waiting.entry(mesh).or_default().push(tf);
                }
                Trimesh::None => {
                    let src = trimesh_data(&prep.collision_parts, meshes, server);
                    if src.is_empty() {
                        // Its meshes are not resident right now: try again on the next pass.
                        i += 1;
                        continue;
                    }
                    c.trimesh_tasks += 1;
                    prep.trimesh = Trimesh::Building(AsyncComputeTaskPool::get().spawn(async move { src.build() }));
                    let (mesh, tf) = c.deferred.swap_remove(i);
                    c.waiting.entry(mesh).or_default().push(tf);
                }
            }
        }
    }
    release_finished(&mut tier.meshes, c, &mut tier.stats);
    while budget.left(ub) {
        let Some((col, tf)) = c.ready.pop() else { break };
        spawn_level_collider(commands, tag, col, tf, client_only, false);
        tier.stats.trimesh_instances += 1;
        c.bodies += 1;
        budget.entities = budget.entities.saturating_sub(1);
    }
}

/// Finished trimesh builds and scale bakes release the instances waiting on them into `ready`.
fn release_finished(meshes: &mut HashMap<String, MeshPrep>, c: &mut Colliders, st: &mut LevelStats) {
    for (key, prep) in meshes.iter_mut() {
        if let Trimesh::Building(task) = &mut prep.trimesh
            && task.is_finished()
        {
            let r = block_on(task);
            if r.is_some() {
                st.trimesh_meshes += 1;
            } else {
                st.trimesh_failed += 1;
                st.warnings.push(format!("mesh {key}: trimesh build failed"));
            }
            prep.trimesh = Trimesh::Done(r);
        }
        if let Trimesh::Done(col) = &prep.trimesh
            && let Some(list) = c.waiting.remove(key)
            && let Some(col) = col.clone()
        {
            for tf in list {
                place_trimesh(c, prep, key, &col, tf);
            }
        }
        // Finished scale bakes release theirs.
        for (sk, baked) in prep.scaled.iter_mut() {
            if let Trimesh::Building(task) = baked
                && task.is_finished()
            {
                *baked = Trimesh::Done(block_on(task));
            }
            if let Trimesh::Done(col) = baked
                && let Some(list) = c.waiting_scaled.remove(&(key.clone(), *sk))
                && let Some(col) = col
            {
                c.ready.extend(list.into_iter().map(|tf| (col.clone(), tf)));
            }
        }
    }
}

/// Returns true when every collider is spawned.
fn collider_step(commands: &mut Commands, tier: &mut Tier, meshes: (&Assets<Mesh>, &AssetServer), budget: &mut Budget, season: &str, focus: &super::lodpark::ParkFocus) -> bool {
    let t_step = Instant::now();
    let bodies_before = tier.colliders.bodies;
    let done = collider_step_inner(commands, tier, meshes, budget, season, focus);
    if done && tier.opts.client_only_collision && tier.colliders.bodies > 0 {
        info!("tier {}: {} collider(s) client-only (the server doesn't simulate this region; the predicted player ignores them)", tier.key, tier.colliders.bodies);
    }
    if done && tier.stats.decorative_trimesh > 0 {
        info!("tier {}: {} decorative trimesh collider(s) dropped (no pawn collision, as on the server)", tier.key, tier.stats.decorative_trimesh);
    }
    let c = &mut tier.colliders;
    c.frames += 1;
    c.step_ms += t_step.elapsed().as_secs_f32() * 1000.0;
    if c.bodies == bodies_before && !done && c.ready.is_empty() && (!c.waiting.is_empty() || !c.waiting_scaled.is_empty()) {
        c.waiting_frames += 1;
    }
    done
}

fn collider_step_inner(commands: &mut Commands, tier: &mut Tier, (meshes, server): (&Assets<Mesh>, &AssetServer), budget: &mut Budget, season: &str, focus: &super::lodpark::ParkFocus) -> bool {
    let ub = tier.opts.unbudgeted;
    let client_only = tier.opts.client_only_collision;
    let tag = TierMember(tier.id);
    let Some(p) = tier.parsed.as_ref() else { return true };
    let st = &mut tier.stats;
    let c = &mut tier.colliders;
    release_finished(&mut tier.meshes, c, st);
    // HL's invisible player blockers (BlockingVolumes, `Collision_*_Player` invisible walls;
    // docs/design/asset-gaps.md): queued once, spawned within the budget like baked trimeshes.
    // The server builds the same bodies (`shared::worldcol`).
    if !c.blockers_queued {
        c.blockers_queued = true;
        // Vault hallways end in an unbuilt vault: sealed, as on the server (`colliders::vault_seals`).
        let seals = colliders::vault_seals(p.json.instances.iter().flat_map(|i| i.transforms.iter().filter_map(|t| parse_tf(t)).map(|tf| (i.source.as_str(), tf.translation, tf.rotation))), colliders::vault_built(&tier.key.region));
        for b in p.json.blockers.iter().chain(seals.iter()) {
            match colliders::blocker(b) {
                Some(x) => {
                    c.ready_blockers.push(x);
                    c.blockers += 1;
                }
                None => st.warnings.push(format!("blocker without a usable hull: {}", b.get("source").and_then(Value::as_str).unwrap_or("?"))),
            }
        }
    }
    if c.cursor == (0, 0) {
        crate::world::floors::begin(&tier.key.to_string());
    }
    let mut floor_batch: Vec<crate::world::floors::Floor> = vec![];
    // The collider cap stops the whole step (the scan too): what is left waits for the next frame.
    while budget.left(ub) && budget.collider_left(ub) {
        if let Some((col, tf)) = c.ready_blockers.pop() {
            spawn_level_collider(commands, tag, col, tf, client_only, true);
            c.bodies += 1;
            budget.spent_collider();
            continue;
        }
        if let Some((col, tf)) = c.ready.pop() {
            spawn_level_collider(commands, tag, col, tf, client_only, false);
            st.trimesh_instances += 1;
            c.bodies += 1;
            budget.spent_collider();
            continue;
        }
        let Some(inst) = p.json.instances.get(c.cursor.0) else { break };
        let Some(t) = inst.transforms.get(c.cursor.1) else {
            c.cursor = (c.cursor.0 + 1, 0);
            continue;
        };
        c.cursor.1 += 1;
        if !inst.collision || !inst.in_season(season) {
            st.no_collision_flag += 1;
            continue;
        }
        let (Some(tf), Some(prep)) = (parse_tf(t), tier.meshes.get_mut(inst.mesh.as_str())) else { continue };
        let Some(sc) = p.sidecars.get(&inst.mesh).filter(|s| s.has_collision) else {
            if p.sidecars.get(&inst.mesh).is_some_and(|s| s.decorative) {
                st.decorative_trimesh += 1;
            }
            st.no_collision_data += 1;
            continue;
        };
        // Floor surfaces for footsteps (world/floors.rs): floor-like instances keep their first material.
        if let Some(b) = sc.bounds {
            let mat = inst.materials.first().and_then(|m| m.as_deref()).filter(|m| !m.is_empty()).or_else(|| sc.material_slots.first().map(String::as_str)).unwrap_or("");
            if let Some(f) = crate::world::floors::candidate(b, &tf, mat) {
                floor_batch.push(f);
            }
        }
        let tc = Instant::now();
        // RC48 RAM: a trimesh instance far from the camera / player waits until one comes near
        // (its scaled copy was most of the colliders' ~1 GB); simple shapes are cheap and stay.
        if sc.use_trimesh
            && let Some(reach) = collider_reach_m()
            && focus.near_dist(tf.translation).is_some_and(|d| d > reach)
        {
            c.deferred.push((inst.mesh.clone(), tf));
            continue;
        }
        if sc.use_trimesh {
            match &prep.trimesh {
                Trimesh::Done(Some(col)) => {
                    // Placed into `ready`; spawned by the loop above within the budget.
                    let col = col.clone();
                    place_trimesh(c, prep, &inst.mesh, &col, tf);
                }
                Trimesh::Done(None) => {}
                Trimesh::Building(_) => c.waiting.entry(inst.mesh.clone()).or_default().push(tf),
                Trimesh::None => {
                    let src = trimesh_data(&prep.collision_parts, meshes, server);
                    c.trimesh_tasks += 1;
                    prep.trimesh = Trimesh::Building(AsyncComputeTaskPool::get().spawn(async move { src.build() }));
                    c.waiting.entry(inst.mesh.clone()).or_default().push(tf);
                }
            }
        } else if sc.shapes.is_empty() {
            st.no_collision_data += 1;
        } else {
            let rigid = Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE };
            let (col, n) = prep.simple.entry(quant(tf.scale)).or_insert_with(|| colliders::build(&sc.shapes, tf.scale)).clone();
            st.shapes.add(&n);
            if let Some(col) = col {
                spawn_level_collider(commands, tag, col, rigid, client_only, false);
                c.bodies += 1;
                budget.spent_collider();
            }
        }
        st.collider_ms += tc.elapsed().as_secs_f32() * 1000.0;
    }
    if !floor_batch.is_empty() {
        crate::world::floors::register_batch(&tier.key.to_string(), floor_batch);
    }
    let cursor_done = c.cursor.0 >= p.json.instances.len();
    cursor_done && c.ready.is_empty() && c.ready_blockers.is_empty() && c.waiting.is_empty() && c.waiting_scaled.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc89 perf: a despawn batch stops at its time budget and puts the rest back at the front
    /// of the queue, in order; budget 0 keeps the count-only batch (rc88). Also the system's
    /// initialise-in-World check.
    #[test]
    fn despawn_batch_stops_at_its_time_budget() {
        for (budget, first_frame) in [(1.0e-6f32, 16usize), (0.0, 100)] {
            let mut w = World::new();
            w.insert_resource(Tiers::default());
            w.insert_resource(TierSettings { despawn_per_frame: 100, despawn_budget_ms: budget, ..TierSettings::default() });
            let ents: Vec<Entity> = (0..250).map(|_| w.spawn_empty().id()).collect();
            w.resource_mut::<Tiers>().despawn.extend(ents.iter().copied());
            let mut sched = Schedule::default();
            sched.add_systems(despawn_queue);
            sched.run(&mut w);
            let alive = ents.iter().filter(|e| w.get_entity(**e).is_ok()).count();
            assert_eq!(alive, 250 - first_frame, "budget {budget}");
            // The survivors are still queued, oldest first.
            let q: Vec<Entity> = w.resource::<Tiers>().despawn.iter().copied().collect();
            assert_eq!(q, ents[first_frame..].to_vec());
            for _ in 0..40 {
                sched.run(&mut w);
            }
            assert!(ents.iter().all(|e| w.get_entity(*e).is_err()), "budget {budget}: the queue drains");
        }
    }

    /// Perf hitch pass: the collider cap is spent alongside the entity budget, stops the step on
    /// its own, and `unbudgeted` tiers ignore it.
    #[test]
    fn collider_cap_is_a_separate_budget() {
        let mut b = Budget { until: Instant::now() + Duration::from_secs(10), entities: 100, colliders: 2 };
        assert!(b.left(false) && b.collider_left(false));
        b.spent_collider();
        b.spent_collider();
        assert_eq!((b.entities, b.colliders), (98, 0));
        assert!(b.left(false), "entities remain for mesh spawns");
        assert!(!b.collider_left(false), "no more colliders this frame");
        assert!(b.collider_left(true), "unbudgeted tiers ignore the cap");
        let open = Budget { until: Instant::now() + Duration::from_secs(10), entities: 1, colliders: usize::MAX };
        assert!(open.collider_left(false));
    }

    /// RC35 (missing forest trees): a part spawned parked carries its real global transform, so
    /// `lodpark` measures it where it is and unparks it there; it then draws in place, even though
    /// Bevy's transform sync never saw its `Transform` (added while `Disabled`).
    /// Perf-2: a queued tier glb loses its scenes once loaded (meshes / nodes stay), and the
    /// far-warm drop runs in a World.
    #[test]
    fn strip_glb_scenes_and_drop_far_warm_run_in_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<Assets<Gltf>>();
        world.init_resource::<Assets<bevy::world_serialization::WorldAsset>>();
        world.init_resource::<Time<Real>>();
        world.init_resource::<Tiers>();
        world.init_resource::<super::super::stream::StreamFocus>();
        let scene = world.resource_mut::<Assets<bevy::world_serialization::WorldAsset>>().reserve_handle();
        let g = Gltf {
            scenes: vec![scene.clone()],
            named_scenes: Default::default(),
            meshes: vec![],
            named_meshes: Default::default(),
            materials: vec![],
            named_materials: Default::default(),
            nodes: vec![],
            named_nodes: Default::default(),
            skins: vec![],
            named_skins: Default::default(),
            default_scene: Some(scene),
            animations: vec![],
            named_animations: Default::default(),
            source: None,
        };
        let h = world.resource_mut::<Assets<Gltf>>().add(g);
        let _ = strip_later(h.clone());
        world.run_system_once(strip_glb_scenes).unwrap();
        let g = world.resource::<Assets<Gltf>>().get(&h).unwrap();
        if strip_scenes_enabled() {
            assert!(g.scenes.is_empty() && g.default_scene.is_none());
        }
        world.run_system_once(drop_far_warm).unwrap();
    }

    #[test]
    fn parked_spawn_keeps_its_place() {
        use bevy::ecs::entity_disabling::Disabled;
        if !parked_global_tf() || !super::super::lodpark::enabled() {
            return;
        }
        let mut world = World::new();
        world.init_resource::<super::super::lodpark::LodParkStats>();
        world.init_resource::<super::super::lodpark::ParkFocus>();
        world.init_resource::<Time<Real>>();
        // As the render plugins register it (a mesh is drawable, so it has a `Visibility`).
        world.register_required_components::<Mesh3d, Visibility>();
        let cam = world.spawn((Camera3d::default(), GlobalTransform::from_xyz(0.0, 0.0, -1000.0))).id();
        let range = VisibilityRange { start_margin: 0.0..0.0, end_margin: 140.0..154.0, use_aabb: false };
        let spec = PartSpawn { mesh: Handle::default(), material: "MI_OL_FF_LargePine_B2".into(), tf: Transform::from_xyz(0.0, 0.0, -1240.0), range: Some(range), no_shadow: false, lamp: None };
        let e = {
            let mut q = bevy::ecs::world::CommandQueue::default();
            let mut c = Commands::new(&mut q, &world);
            let e = spec.spawn(&mut c, TierMember(TierId(1)), false, true, None);
            q.apply(&mut world);
            e
        };
        let mut sched = Schedule::default();
        sched.add_systems((super::super::lodpark::park_lods, bevy::transform::systems::sync_simple_transforms).chain());
        sched.run(&mut world);
        assert!(world.entity(e).contains::<Disabled>(), "240 m out: stays parked");
        assert_eq!(world.entity(e).get::<GlobalTransform>().unwrap().translation(), Vec3::new(0.0, 0.0, -1240.0));
        // The camera arrives (a jump of more than 20 m runs a pass at once).
        *world.entity_mut(cam).get_mut::<GlobalTransform>().unwrap() = GlobalTransform::from_xyz(0.0, 0.0, -1236.0);
        sched.run(&mut world);
        assert!(!world.entity(e).contains::<Disabled>(), "unparked where it stands");
        sched.run(&mut world);
        assert_eq!(world.entity(e).get::<GlobalTransform>().unwrap().translation(), Vec3::new(0.0, 0.0, -1240.0), "drawn in place, not at the origin");
    }

    /// RC27: an evicted LOD's stand-in is unparked at once and counts as ready only with its
    /// material; a respawned LOD takes its range back only after the settle time.
    #[test]
    fn stand_in_handover_waits_for_material() {
        use bevy::ecs::{entity_disabling::Disabled, system::SystemState};
        let mut world = World::new();
        let parked = world.spawn((TierMember(TierId(1)), ViewVisibility::default(), Disabled)).id();
        let bare = world.spawn((TierMember(TierId(1)), ViewVisibility::default())).id();
        let mut st: SystemState<(Commands, StandIn, StandInVis)> = SystemState::new(&mut world);
        {
            let (mut c, q, mut v) = st.get_mut(&mut world).unwrap();
            assert!(!stand_in_ready([parked, bare].into_iter(), &q, &mut c, &mut v));
        }
        st.apply(&mut world);
        assert!(!world.entity(parked).contains::<Disabled>(), "a parked stand-in is unparked at once");
        world.entity_mut(parked).insert(hlmaterial::HlApplied);
        {
            let (mut c, q, mut v) = st.get_mut(&mut world).unwrap();
            assert!(!stand_in_ready([parked, bare].into_iter(), &q, &mut c, &mut v), "one still has no material");
            let mut pending = (10.0, None);
            assert!(!respawn_settled([parked, bare].into_iter(), &q, &mut pending, 10.0));
            assert!(pending.1.is_none());
            assert!(respawn_settled([parked, bare].into_iter(), &q, &mut pending, 10.0 + RESTORE_MAX_WAIT_S), "never waits for good");
        }
        world.entity_mut(bare).insert(hlmaterial::HlApplied);
        {
            let (mut c, q, mut v) = st.get_mut(&mut world).unwrap();
            assert!(stand_in_ready([parked, bare].into_iter(), &q, &mut c, &mut v));
            let mut pending = (10.0, None);
            assert!(!respawn_settled([parked, bare].into_iter(), &q, &mut pending, 10.0), "settling");
            assert!(respawn_settled([parked, bare].into_iter(), &q, &mut pending, 10.0 + RESTORE_SETTLE_S + 0.01));
        }
    }

    /// A baked scaled trimesh is exactly what avian's insert hook would build for a positive
    /// scale; a mirror (rc89) is baked signed, where the renderer draws it (avian takes `abs()`).
    #[test]
    fn baked_scale_matches_avian() {
        let v = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 2.0, 0.0), Vec3::new(0.0, 0.0, 3.0)];
        let i = vec![[0, 1, 2], [0, 2, 3], [0, 3, 1], [1, 3, 2]];
        let base = colliders::trimesh(v, i).expect("trimesh");
        for s in [Vec3::new(2.0, 0.5, 1.5), Vec3::splat(0.25)] {
            let baked = bake_scale(&base, s);
            assert_eq!(baked.scale(), Vec3::ONE, "a baked collider is unit scale");
            let mut avian = base.clone();
            avian.set_scale(s, 10);
            let (a, b) = (baked.shape_scaled().compute_local_aabb(), avian.shape_scaled().compute_local_aabb());
            assert!(a.mins.abs_diff_eq(b.mins, 1e-6) && a.maxs.abs_diff_eq(b.maxs, 1e-6), "scale {s}: {a:?} vs {b:?}");
        }
        let a = bake_scale(&base, Vec3::new(-1.0, 1.0, 1.0)).shape_scaled().compute_local_aabb();
        assert!((a.mins.x + 1.0).abs() < 1e-6 && a.maxs.x.abs() < 1e-6, "mirrored x {}..{}", a.mins.x, a.maxs.x);
    }

    #[test]
    fn collider_pose_prefers_transform_then_position() {
        let tf = Transform::from_xyz(1.0, 2.0, 3.0);
        let (p, r) = (Position(Vec3::new(4.0, 5.0, 6.0)), Rotation(Quat::from_rotation_y(1.0)));
        assert_eq!(crate::world::collider_pose(Some(&tf), Some(&p), Some(&r)), Some((tf.translation, tf.rotation)));
        assert_eq!(crate::world::collider_pose(None, Some(&p), Some(&r)), Some((p.0, r.0)));
        assert_eq!(crate::world::collider_pose(None, Some(&p), None), None);
    }

    #[test]
    fn lod_distances_follow_screen_size() {
        // Courtyard floor: LOD1 at 0.23, LOD2 at 0.0726; r = 10 m, k = 2.414 (45° vfov).
        let r = lod_ranges(&[1.0, 0.23, 0.0726], 10.0, 2.414, None);
        assert_eq!(r.len(), 3);
        let LodSpawn::Range(a) = &r[0] else { panic!() };
        let LodSpawn::Range(b) = &r[1] else { panic!() };
        let LodSpawn::Range(c) = &r[2] else { panic!() };
        assert_eq!(a.start_margin, 0.0..0.0);
        assert_eq!(a.end_margin, b.start_margin);
        assert_eq!(b.end_margin, c.start_margin);
        let d1 = (a.end_margin.start + a.end_margin.end) * 0.5;
        assert!((d1 - 105.0).abs() < 6.0, "{d1}");
        assert!(c.end_margin.start >= FAR);
    }

    #[test]
    fn cull_clips_lods() {
        let r = lod_ranges(&[1.0], 1.0, 2.414, Some((120.0, 170.0)));
        assert_eq!(r, vec![LodSpawn::Range(VisibilityRange { start_margin: 0.0..0.0, end_margin: 120.0..170.0, use_aabb: false })]);
        // LOD1 switch at ~60 m, cull at 30: only LOD0, fading at 30..40.
        let r = lod_ranges(&[1.0, 0.1], 2.5, 2.414, Some((30.0, 40.0)));
        assert!(matches!(&r[0], LodSpawn::Range(v) if v.end_margin == (30.0..40.0)));
        assert_eq!(r[1], LodSpawn::Skip);
        assert_eq!(lod_ranges(&[1.0], 3.0, 2.0, None), vec![LodSpawn::Always]);
    }

    #[test]
    fn normalize_resolves_parents() {
        assert_eq!(normalize(Path::new("C:/a/b/c/../../d")), PathBuf::from("C:/a/d"));
    }

    /// v29: HL's runtime-virtual-texture path ribbons are never drawn as meshes (their masters
    /// are `MM_OL_*VirtualTexturingPaths*`); other translucent and invisible masters classify as before.
    #[test]
    fn vt_path_ribbons_are_never_drawn() {
        let chain = |mi: &str, master: &str, blend: &str| {
            serde_json::json!({"chain": [
                {"class": "MaterialInstanceConstant", "name": mi, "overrides": {}},
                {"class": "Material", "name": master, "BlendMode": blend},
            ]})
        };
        assert_eq!(classify_material_json(&chain("MI_OL_Coast_VirtualTexturingPaths_Mud_02", "MM_OL_Coast_VirtualTexturingPathsSingleLayer_01", "BLEND_Translucent")), MatClass::VtPath);
        assert_eq!(classify_material_json(&chain("MI_OL_VirtualTexturingPath_Narrow_02", "MM_OL_VirtualTexturingPaths_01", "BLEND_Translucent")), MatClass::VtPath);
        assert_eq!(classify_material_json(&chain("MI_OL_Coast_VirtualTexturingPathCartTracks_01", "MM_OL_Coast_VirtualTexturingPaths_01", "BLEND_Translucent")), MatClass::VtPath);
        // Only a master's name decides: an instance name alone never does.
        assert_eq!(classify_material_json(&chain("MI_VirtualTexturingPath_Lookalike", "MM_OL_Rock_01", "BLEND_Opaque")), MatClass::Opaque);
        assert_eq!(classify_material_json(&chain("MI_HW_Decal_A", "MM_Decal", "BLEND_Translucent")), MatClass::Translucent);
        assert_eq!(classify_material_json(&chain("MI_VolFog_3D_Sphere", "MM_VolFog_3D", "BLEND_Additive")), MatClass::Invisible);
        assert_eq!(classify_material_json(&serde_json::json!({})), MatClass::Opaque);
    }

    /// RC34: level lamp parts find their fixture by `<Level>:<Actor>`; the glow masters are
    /// MM_LampInterior / MM_Candles; HL's hidden point / spot lights mark night-only actors.
    #[test]
    fn lamp_parts_key_by_actor() {
        assert_eq!(actor_key("HS_AR_Render:BP_HM_LightPost_B3.Base"), "HS_AR_Render:BP_HM_LightPost_B3");
        assert_eq!(actor_key("HS_AR_Render:BP_HM_LightPost_B3.NODE_AddPointLightComponent-0"), "HS_AR_Render:BP_HM_LightPost_B3");
        assert_eq!(actor_key("Lvl.Sub:Actor.Comp"), "Lvl.Sub:Actor");
        assert_eq!(actor_key("NoDot"), "NoDot");
        let mat = |master: &str| serde_json::json!({"chain": [{"class": "MaterialInstanceConstant", "name": "MI_X"}, {"class": "Material", "name": master}]});
        assert!(is_lamp_material_json(&mat("MM_LampInterior")));
        assert!(is_lamp_material_json(&mat("MM_Candles")));
        assert!(!is_lamp_material_json(&mat("MM_BasicSRO")));
        assert!(!is_lamp_material_json(&serde_json::json!({})));
        let lights = vec![
            serde_json::json!({"type": "point", "visible": false, "source": "L:Post.NODE_AddPointLightComponent-0"}),
            serde_json::json!({"type": "spot", "visible": false, "source": "L:Wall.NODE_AddSpotLightComponent-0"}),
            serde_json::json!({"type": "point", "visible": true, "source": "L:Candle.PointLight"}),
            serde_json::json!({"type": "sky", "visible": false, "source": "L:Sky.Sky"}),
        ];
        let n = night_switched_actors(&lights);
        assert_eq!(n.len(), 2);
        assert!(n.contains("L:Post") && n.contains("L:Wall"));
    }

    /// render-129: volume-domain masters (Herbology_Forgotten_Dungeon's level MIDs of
    /// `MM_3D_VolumetricFog`, MD_Volume) are never drawn as surfaces; other additive masters are.
    #[test]
    fn volume_domain_materials_are_never_drawn() {
        let mid = serde_json::json!({"chain": [
            {"class": "MaterialInstanceDynamic", "name": "MaterialInstanceDynamic_0", "overrides": {}},
            {"class": "Material", "name": "MM_3D_VolumetricFog", "BlendMode": "BLEND_Additive", "MaterialDomain": "MD_Volume"},
        ]});
        assert_eq!(classify_material_json(&mid), MatClass::Invisible);
        let fog_sheet = serde_json::json!({"chain": [
            {"class": "MaterialInstanceDynamic", "name": "MaterialInstanceDynamic_0", "overrides": {}},
            {"class": "Material", "name": "VFX_MM_FogSheet", "BlendMode": "BLEND_Additive"},
        ]});
        assert_eq!(classify_material_json(&fog_sheet), MatClass::Translucent);
    }

    /// RC26 §10b: the pressure lines never reach inside 150 m, lead by ≥ 3 s of travel at broom
    /// speed, and keep a hysteresis band between reload and evict.
    #[test]
    fn far_evict_lines_keep_near_and_lead() {
        use crate::render::meshevict::NEAR_M;
        for speed in [0.0, 5.0, 20.0, 28.0, 40.0, 60.0, 200.0, f32::MAX] {
            let (reload, evict) = far_evict_lines(speed);
            assert!(reload >= NEAR_M + FAR_EVICT_LEAD_S * FAR_EVICT_MIN_SPEED, "speed {speed}: reload {reload}");
            assert!(reload >= NEAR_M + FAR_EVICT_LEAD_S * speed.min(FAR_EVICT_MAX_SPEED), "3 s lead at {speed} m/s");
            assert!((evict - reload - FAR_EVICT_BAND_M).abs() < 1e-3, "band at {speed}");
        }
    }

    /// No-near-eviction: whatever the pressure, hold time or speed, nothing whose surface is
    /// within 150 m (or inside the evict line) is evicted.
    #[test]
    fn far_step_never_evicts_near() {
        use crate::render::meshevict::NEAR_M;
        for speed in [0.0, 28.0, 60.0] {
            let (_, evict) = far_evict_lines(speed);
            for surface in [0.0, 50.0, NEAR_M, NEAR_M + 1.0, evict - 1.0, evict] {
                assert_eq!(far_step(true, false, true, surface, 1000.0, speed), FarStep::Keep, "surface {surface} at {speed} m/s");
            }
            // Beyond the evict line: only under pressure and after the hold.
            assert_eq!(far_step(true, false, true, evict + 1.0, FAR_EVICT_HOLD_S, speed), FarStep::Evict);
            assert_eq!(far_step(true, false, true, evict + 1.0, FAR_EVICT_HOLD_S - 0.5, speed), FarStep::Keep);
            assert_eq!(far_step(true, false, false, evict + 1.0, 1000.0, speed), FarStep::Keep, "no pressure, no eviction");
        }
    }

    /// Hysteresis: between the reload and evict lines an evicted LOD stays out and a resident one
    /// stays in; inside the reload line (or once pressure ends) it comes back. A LOD out for
    /// reach reasons is never reloaded by the pressure rule.
    #[test]
    fn far_step_hysteresis_band() {
        let (reload, evict) = far_evict_lines(28.0);
        let mid = (reload + evict) * 0.5;
        assert_eq!(far_step(true, false, true, mid, 1000.0, 28.0), FarStep::Keep);
        assert_eq!(far_step(false, true, true, mid, 0.0, 28.0), FarStep::Keep);
        assert_eq!(far_step(false, true, true, reload, 0.0, 28.0), FarStep::Reload);
        assert_eq!(far_step(false, true, false, evict + 500.0, 0.0, 28.0), FarStep::Reload, "pressure over");
        assert_eq!(far_step(false, false, true, 0.0, 0.0, 28.0), FarStep::Keep, "reach rule's business");
        // Speeding up moves the reload line out ahead of the camera: the same distance reloads.
        let (fast_reload, _) = far_evict_lines(60.0);
        assert!(fast_reload > mid);
        assert_eq!(far_step(false, true, true, mid, 0.0, 60.0), FarStep::Reload);
    }

    /// LOD1 may go only when every LOD0 instance also has LOD1 and LOD2 entities.
    #[test]
    fn lod1_needs_lod2_for_every_instance() {
        let mut c = InstCounts::default();
        for i in 0..3 {
            c.count(0, (i, 1));
            c.count(0, (i, 1));
            c.count(1, (i, 1));
        }
        c.count(2, (0, 1));
        c.count(2, (1, 1));
        assert!(!c.lod2_covers());
        c.count(2, (2, 1));
        c.count(2, (2, 1));
        assert!(c.lod2_covers());
        assert!(!InstCounts::default().lod2_covers());
    }
}
