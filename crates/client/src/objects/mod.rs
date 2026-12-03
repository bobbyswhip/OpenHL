//! Living world objects (M2.6 §2b): the `objects.json` tier layer written by
//! `hlconv objects` (docs/design/objects-format.md) → doors, gates, clocks, the Grand
//! Staircase's flying stairs, chests, flickering light fixtures, fire/candle
//! particles, wind-swayed foliage and cloth, and painted portraits.
//!
//! - **Layer** ([`LAYER_FILE`], see `world::tier`): read on a background task, then
//!   spawned a few objects per frame. Every entity carries the tier's `TierMember`
//!   (despawned with it) and [`ObjectOwned`].
//! - **Take-over of static copies**: a part that moves (door leaf, clock hand, …) and
//!   that the tier's level.json already draws is listed with its exact level.json
//!   transform (`level_t`). Those static render entities and colliders are despawned
//!   as the tier spawns them ([`Claims`]) and the object draws the part itself.
//! - **Behaviour** ([`behave`]): ours, keyed by HL class/family and driven by HL's
//!   data (timeline curves, lock difficulty, rotation rates, flicker waves, loot
//!   tables). Interactable state lives in [`InteractState`] (the M3 replication unit);
//!   [`InteractRequest`] / [`InteractChanged`] are its messages.
//!   TODO(server): requests go to the server, which answers with InteractChanged.
//! - **VFX** ([`vfx`]): a small CPU-simulated, GPU-cheap particle system (one
//!   dynamic mesh per material near the camera) for the fire / candle / sparkle
//!   families, drawn with HL's flipbook textures and colour-remap parameters.
//! - **Wind** ([`wind`]): materials the layer lists as wind-swayed get a vertex-shader
//!   extension of their `StandardMaterial` (main pass + prepass/shadows).
//! - **Portraits**: the poster still of HL's painting atlas ([`VideoSurface`] keeps the
//!   Bink atlas cell for the video helper that comes later).
//!
//! Env switches (A/B): `OPENHL_OBJECTS=0` (layer off), `OPENHL_WIND=0`, `OPENHL_VFX=0`,
//! `OPENHL_OBJECT_LIGHTS=0` (fixture point/spot lights off, emissive still shows),
//! `OPENHL_CLAIM=0` (perf A/B only, docs/design/performance.md "Objects layer, courtyard
//! cost": the static-copy take-over stays off — tier statics keep drawing moving parts in
//! their batched/instanced form *and* the object still spawns its own copy on top, so
//! geometry doubles up; only meant to isolate the take-over's draw-call cost, never to ship on),
//! `OPENHL_OBJECT_BUDGET=0` (perf A/B only, `behave`'s distance budget off: doors/chests/
//! swings/floats/rotators update every frame at any distance again),
//! `OPENHL_VIDEO=0` (portrait flipbooks off, posters stay static), `OPENHL_SKELETAL=0`
//! (skeletal animation off: staircase sections / animated props freeze at bind pose),
//! `OPENHL_OBJECT_COLLIDERS=0` (perf A/B only: door kinematic colliders stop following their
//! leaf — a real physics bug if shipped off),
//! `OPENHL_OBJECTS_TIMESCALE=<x>` (object clocks), `OPENHL_CLOCK=HH:MM` (world time),
//! `OPENHL_DOORS=open|closed` (force door state, screenshots), `OPENHL_STAIRS=built|apart|cycle`.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

// Ambient HL Niagara effects on world objects (docs/design/ambient-life.md).
pub mod ambient_fx;
pub mod behave;
pub mod data;
pub mod light;
pub mod torch;
pub mod loot;
pub mod magic;
pub mod meals;
// rc181: HL's painted characters seated in their portrait frames.
pub mod portrait;
pub mod vfx;
pub mod video;
pub mod wind;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use avian3d::prelude::*;
use bevy::{
    camera::visibility::VisibilityRange,
    gltf::{GltfMaterialName, GltfMesh, GltfNode},
    light::NotShadowCaster,
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
    world_serialization::WorldInstanceReady,
};
use serde_json::Value;

use crate::world::{
    LevelCollider, LevelEntity,
    tier::{LayerCollision, LayerReady, LoadLayer, TierId, TierLayerAppExt, TierMember, UnloadLayer},
};
use data::{Loaded, ObjectJson, PartJson};

/// Layer file name registered with the tier loader.
pub const LAYER_FILE: &str = "objects.json";

pub struct ObjectsPlugin;

impl Plugin for ObjectsPlugin {
    fn build(&self, app: &mut App) {
        let settings = ObjectSettings::from_env();
        wind::build(app);
        vfx::build(app);
        portrait::build(app);
        app.add_plugins(crate::alohomora::AlohomoraPlugin);
        // HL's scheduled food (docs/design/ambient-life.md "Meals").
        app.add_plugins(meals::MealsPlugin);
        app.insert_resource(settings)
            .init_resource::<ObjectLayers>()
            .init_resource::<Claims>()
            .init_resource::<light::TwinRegistry>()
            .init_resource::<behave::WorldClock>()
            .init_resource::<behave::AmbientClock>()
            .init_resource::<behave::PropAnimStats>()
            .init_resource::<behave::Focus>()
            .init_resource::<video::Flipbooks>()
            .add_message::<LayerReady>()
            .add_message::<InteractRequest>()
            .add_message::<InteractChanged>()
            .add_message::<behave::DoorPush>()
            .add_systems(Update, crate::traverse::door_push.after(ObjectSystems::Behave))
            .add_systems(
                Update,
                (poll_loads, spawn_step, claim_new, attach_meshes, attach_lights)
                    .chain()
                    .in_set(ObjectSystems::Spawn)
                    .after(crate::world::tier::TierSystems),
            )
            .add_systems(Update, behave::systems().in_set(ObjectSystems::Behave).after(ObjectSystems::Spawn))
            .add_systems(Update, (magic::drive_books, magic::armour_idle, magic::houseglass, magic::banners, magic::ceiling_switch, magic::ghost_vapor).after(ObjectSystems::Behave))
            .add_systems(Last, behave::prop_anim_census)
            .add_systems(Update, ((torch::drive, light::switch, light::drive_emissive, light::cull, light::flicker, light::drive_level_twins).chain(), light::pair_level_copies, video::play, report, ambient_fx::drive).after(ObjectSystems::Behave))
            .add_systems(PostUpdate, fix_mirrored_parts.after(bevy::transform::TransformSystems::Propagate))
            .add_systems(Last, prune_glbs)
            .add_systems(Update, torch::ignition_sound.after(torch::drive).run_if(resource_exists::<Messages<crate::sfx::SfxEvent>>))
            .register_tier_layer(LAYER_FILE)
            .add_observer(on_load_layer)
            .add_observer(on_unload_layer)
            .add_observer(on_layer_collision);
    }
}

#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ObjectSystems {
    Spawn,
    Behave,
}

/// Runtime knobs (env-driven so perf A/B and screenshots need no code change).
#[derive(Resource, Clone, Debug)]
pub struct ObjectSettings {
    pub enabled: bool,
    pub wind: bool,
    pub vfx: bool,
    /// Real-time point/spot lights on fixture objects (perf A/B: `OPENHL_OBJECT_LIGHTS=0`,
    /// docs/design/performance.md "polish-round regression"). Emissive materials still show.
    pub lights: bool,
    /// Static-copy take-over on (perf A/B only: `OPENHL_CLAIM=0`, docs/design/performance.md
    /// "Objects layer, courtyard cost"). Off leaves tier statics in place *and* still spawns
    /// the object's own copy (double geometry) — isolates the take-over's draw-call cost,
    /// never meant to ship off.
    pub claim: bool,
    /// Portrait video playback on (perf A/B only: `OPENHL_VIDEO=0`, docs/design/performance.md
    /// "Objects layer, per-subsystem cost"). Off: posters stay static, `video::play` doesn't
    /// scan/sort every `VideoSurface` each frame.
    pub video: bool,
    /// Skeletal animation (bind + per-frame `AnimationPlayer` seek) on (perf A/B only:
    /// `OPENHL_SKELETAL=0`). Off: staircase sections / animated props / skinned armour freeze
    /// at bind pose — `bind_skeletal` never attaches a player, `drive_anims` has nothing to do.
    pub skeletal: bool,
    /// Door kinematic colliders following their leaf's transform (perf A/B only:
    /// `OPENHL_OBJECT_COLLIDERS=0`). Off: the collider stays at its rest transform while the
    /// leaf swings open — a real gameplay bug if shipped off, perf-isolation only.
    pub colliders: bool,
    /// Objects spawned per frame at most.
    pub spawn_per_frame: usize,
    /// Scales every object clock (staircase, doors, clocks).
    pub time_scale: f32,
    /// Door / interact distances (m).
    pub door_auto_radius: f32,
    pub interact_radius: f32,
    /// Forced door state for screenshots (`OPENHL_DOORS=open|closed`).
    pub force_doors: Option<bool>,
    /// `OPENHL_STAIRS`: built | apart | cycle (default: player-driven, cycle without a player).
    pub stairs: Option<String>,
    /// Spawn fixture lights HL authored hidden (its day/night switch shows them at night;
    /// `light::switch` does the same with the day/night cycle).
    pub always_lit: bool,
    /// The player's Alohomora level (1..3); `NeedsKey` locks never open. TODO(server): from the player's progression.
    pub alohomora_level: u32,
    /// Particle draw distance (m).
    pub vfx_radius: f32,
    /// Particle brightness multiplier on top of HL's emissive values.
    pub vfx_gain: f32,
}

impl ObjectSettings {
    fn from_env() -> Self {
        let on = |k: &str| std::env::var(k).map_or(true, |v| v != "0");
        let f = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(d);
        ObjectSettings {
            enabled: on("OPENHL_OBJECTS"),
            wind: on("OPENHL_WIND"),
            vfx: on("OPENHL_VFX"),
            lights: on("OPENHL_OBJECT_LIGHTS"),
            claim: on("OPENHL_CLAIM"),
            video: on("OPENHL_VIDEO"),
            skeletal: on("OPENHL_SKELETAL"),
            colliders: on("OPENHL_OBJECT_COLLIDERS"),
            spawn_per_frame: 64,
            time_scale: f("OPENHL_OBJECTS_TIMESCALE", 1.0),
            door_auto_radius: 2.2,
            interact_radius: 3.0,
            force_doors: std::env::var("OPENHL_DOORS").ok().and_then(|v| match v.as_str() {
                "open" => Some(true),
                "closed" => Some(false),
                _ => None,
            }),
            stairs: std::env::var("OPENHL_STAIRS").ok(),
            always_lit: true,
            alohomora_level: 3,
            vfx_radius: f("OPENHL_VFX_RADIUS", 70.0),
            vfx_gain: f("OPENHL_VFX_GAIN", 1.0),
        }
    }
}

// ---------------------------------------------------------------------------
// Public components / messages
// ---------------------------------------------------------------------------

/// On every entity this module spawned (so the take-over never claims our own).
#[derive(Component)]
pub struct ObjectOwned;

/// A placed living object (the root entity; parts are its children).
#[derive(Component, Debug, Clone)]
#[allow(dead_code)] // read by gameplay / debugging
pub struct WorldObject {
    /// `Level:Actor` — stable across runs, the replication key.
    pub id: String,
    pub class: String,
    pub family: String,
    pub layer: u32,
}

/// One named component of an object; `rest` is its authored local transform.
#[derive(Component, Debug, Clone)]
#[allow(dead_code)] // `name`: gameplay / debugging
pub struct ObjectPart {
    pub name: String,
    pub rest: Transform,
}

/// What kind of interaction an object offers. World interactivity (backlog item 6,
/// docs/design/collectibles.md) added `Collectible`/`Brazier`/`Trial`: a one-shot pickup (Field
/// Guide page, moth painting, astronomy table, Demiguise statue — the specific kind is on the
/// sibling [`Collectible`] component, same pattern as [`Chest`]'s `loot_category`), a lightable
/// prop and a Merlin Trial piece. Balloons have no `InteractKind` at all: they're popped by a
/// spell hit the server already sees directly, never an E press (see `behave::attach`'s `"balloon"`
/// arm, which deliberately gives them no `InteractState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractKind {
    Door,
    Gate,
    Chest,
    Collectible,
    Brazier,
    Trial,
}

/// `InteractKind::Collectible`'s specific kind + a display name for the toast / collection log
/// (offline default; the server's `CollectibleFound` carries the DB-matched kind for online play
/// — see `collect::mod`'s module doc). Reuses `collect::data::CollectibleKind` rather than a
/// second enum, so the exporter family, the object component, the network message and the
/// collection log all agree on one vocabulary.
#[derive(Component, Clone)]
pub struct Collectible {
    pub kind: crate::collect::data::CollectibleKind,
}

/// `InteractKind::Brazier`: a marker only — the whole state is `InteractState.open` (lit/unlit).
#[derive(Component)]
pub struct Brazier;

/// `InteractKind::Trial`: which of the two simple Merlin Trial types this piece is (Lumos /
/// Pulley, docs/design/collectibles.md); the whole state is `InteractState.open` (solved/unsolved).
#[derive(Component, Clone, Copy)]
pub struct Trial {
    pub kind: crate::collect::data::TrialKind,
}

/// HL's `ELockDifficulty` (PadlockComponent), mapped to the Alohomora tiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockDifficulty {
    Default,
    Level1,
    Level2,
    Level3,
    NeedsKey,
}

impl LockDifficulty {
    pub fn parse(s: &str) -> Self {
        match s {
            "Level_1" => LockDifficulty::Level1,
            "Level_2" => LockDifficulty::Level2,
            "Level_3" => LockDifficulty::Level3,
            "NeedsKey" => LockDifficulty::NeedsKey,
            _ => LockDifficulty::Default,
        }
    }
    /// Alohomora level needed (0 = none).
    pub fn level(self) -> u32 {
        match self {
            LockDifficulty::Default => 0,
            LockDifficulty::Level1 => 1,
            LockDifficulty::Level2 => 2,
            LockDifficulty::Level3 => 3,
            LockDifficulty::NeedsKey => u32::MAX,
        }
    }
}

/// The whole mutable, shareable state of an interactable — the shape of HL's
/// `LockableComponentsDynamic` / `DoorsDynamic` / `LootItemsDynamic` rows.
/// M3: server-authoritative and replicated; clients only animate towards it.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct InteractState {
    pub kind: InteractKind,
    /// Wanted state (door/gate open, chest open).
    pub open: bool,
    /// Held open by an explicit interaction (doors otherwise close behind you).
    pub latched: bool,
    pub locked: bool,
    pub lock: LockDifficulty,
    /// Chest emptied (`LootItemsDynamic.Looted`).
    pub looted: bool,
    /// Bumped on every change (replication ordering).
    pub revision: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// `Unlock`: the Alohomora minigame solved offline (`crate::alohomora`).
pub enum InteractAction {
    /// E on a door / chest.
    Use,
    /// Approach-driven door open / close (never unlocks).
    Approach(bool),
    Unlock,
}

/// A request to change an interactable. TODO(server): sent to the server instead of applied locally.
#[derive(Message, Clone, Debug)]
pub struct InteractRequest {
    pub object: Entity,
    pub action: InteractAction,
}

/// Written whenever an [`InteractState`] changes (the replication hook).
#[derive(Message, Clone, Debug)]
#[allow(dead_code)] // consumed by M3 replication
pub struct InteractChanged {
    pub object: Entity,
    pub id: String,
    pub state: InteractState,
}

/// A surface HL plays Bink video on (moving portraits): the painting's cell of a
/// `Movies/Atlas` movie. [`video`] plays the converted flipbook near the camera;
/// otherwise (or when the atlas isn't converted) HL's poster still shows.
#[derive(Component, Clone, Debug)]
#[allow(dead_code)] // `row`: debugging / portrait identity
pub struct VideoSurface {
    /// Movie atlas (`Movies/Atlas/<atlas>.bk2`), e.g. `ATL_Portrait_16_A`.
    pub atlas: String,
    /// Row in the atlas data table (the painting).
    pub row: Option<String>,
    /// UV scale (xy) and offset (zw) of this painting's cell in the atlas.
    pub cell: Vec4,
    pub material: Handle<StandardMaterial>,
    /// The atlas poster still (fallback).
    pub poster: Handle<Image>,
    /// Converted movies (`<cache>/movies/Atlas`).
    pub movies_dir: PathBuf,
    /// Playback phase (0..1) so paintings sharing an atlas don't all loop in step.
    pub phase: f32,
}

// ---------------------------------------------------------------------------
// Layers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Loading,
    Spawning,
    Ready,
    Failed,
}

pub(crate) struct Layer {
    pub id: u32,
    pub tier: TierId,
    file: PathBuf,
    asset_dir: PathBuf,
    asset_prefix: Option<String>,
    collision: bool,
    phase: Phase,
    task: Option<Task<anyhow::Result<Loaded>>>,
    pub data: Option<Arc<Loaded>>,
    cursor: usize,
    started: Instant,
    /// Static colliders of parts the tier does not have (spawned while collision is on).
    colliders: Vec<Entity>,
    stats: HashMap<&'static str, usize>,
}

#[derive(Resource, Default)]
pub struct ObjectLayers {
    next: u32,
    pub(crate) items: Vec<Layer>,
    /// Loaded mesh / skeletal / anim glbs, by asset path.
    gltfs: HashMap<String, Handle<Gltf>>,
}

fn on_load_layer(ev: On<LoadLayer>, mut layers: ResMut<ObjectLayers>, settings: Res<ObjectSettings>, mut ready: MessageWriter<LayerReady>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    if !settings.enabled {
        ready.write(LayerReady { tier: ev.tier, name: ev.name.clone() });
        return;
    }
    let id = layers.next;
    layers.next += 1;
    let (file, dir) = (ev.file.clone(), ev.asset_dir.clone());
    let task = AsyncComputeTaskPool::get().spawn(async move { data::load(&file, &dir) });
    layers.items.push(Layer {
        id,
        tier: ev.tier,
        file: ev.file.clone(),
        asset_dir: ev.asset_dir.clone(),
        asset_prefix: ev.asset_prefix.clone(),
        collision: ev.collision,
        phase: Phase::Loading,
        task: Some(task),
        data: None,
        cursor: 0,
        started: Instant::now(),
        colliders: vec![],
        stats: HashMap::new(),
    });
    info!("objects: loading {} for tier {} (layer {id})", ev.file.display(), ev.key);
}

fn on_unload_layer(ev: On<UnloadLayer>, mut commands: Commands, mut layers: ResMut<ObjectLayers>, mut claims: ResMut<Claims>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    layers.items.retain(|l| {
        if l.tier != ev.tier {
            return true;
        }
        for e in &l.colliders {
            commands.entity(*e).try_despawn();
        }
        claims.remove(l.id);
        false
    });
}

fn on_layer_collision(ev: On<LayerCollision>, mut commands: Commands, mut layers: ResMut<ObjectLayers>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    for l in layers.items.iter_mut().filter(|l| l.tier == ev.tier) {
        l.collision = ev.on;
        if !ev.on {
            for e in l.colliders.drain(..) {
                commands.entity(e).try_despawn();
            }
        } else if l.phase == Phase::Ready && l.colliders.is_empty() {
            // Re-spawn: rewind the cursor over the static colliders only.
            if let Some(d) = l.data.clone() {
                for o in &d.json.objects {
                    static_colliders(&mut commands, l, &d, o);
                }
            }
        }
    }
}

fn poll_loads(mut layers: ResMut<ObjectLayers>, mut claims: ResMut<Claims>, mut ready: MessageWriter<LayerReady>, mut wind_reg: ResMut<wind::WindRegistry>) {
    for l in layers.items.iter_mut() {
        let Some(task) = l.task.as_mut() else { continue };
        let Some(result) = block_on(future::poll_once(task)) else { continue };
        l.task = None;
        match result {
            Ok(d) => {
                let n_claims = claims.add(l.id, &d);
                for (k, w) in &d.json.wind {
                    wind_reg.add(k, w);
                }
                info!(
                    "objects: {}: {} objects, {} meshes, {} skeletal, {} anims, {} vfx systems, {} wind materials, {} static copies to take over; {:.1} MB parsed in {:.0} ms",
                    l.file.display(),
                    d.json.objects.len(),
                    d.json.meshes.len(),
                    d.json.skeletal.len(),
                    d.json.anims.len(),
                    d.json.vfx.len(),
                    d.json.wind.len(),
                    n_claims,
                    d.bytes as f64 / 1e6,
                    d.ms
                );
                if d.json.format != 1 {
                    warn!("objects: {} is format {} (expected 1)", l.file.display(), d.json.format);
                }
                l.data = Some(Arc::new(d));
                l.phase = Phase::Spawning;
            }
            Err(e) => {
                error!("objects {}: {e:#}", l.file.display());
                l.phase = Phase::Failed;
                ready.write(LayerReady { tier: l.tier, name: LAYER_FILE.to_owned() });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Take-over of the tier's static copies
// ---------------------------------------------------------------------------

/// level.json transforms of parts objects draw themselves (moving parts).
#[derive(Resource, Default)]
pub struct Claims {
    cells: HashMap<IVec3, Vec<Claim>>,
    pub taken: usize,
}

/// One claimed level.json copy of a moving part.
#[derive(Clone, Debug)]
struct Claim {
    pos: Vec3,
    rot: Quat,
    layer: u32,
    /// Keep the level collider (spell-world interactions).
    keep: bool,
    /// Lowercase material names the tier can give this part's render entities (placed overrides
    /// and the mesh's own slots). Empty: unknown, any render entity at the pose matches.
    mats: Vec<String>,
    /// The part's local bounds at its level scale (mesh space, metres), when the sidecar has them.
    bounds: Option<(Vec3, Vec3)>,
    /// rc90: the part's own glb (lowercase file stem, `meshes/<stem>.glb`). A render entity whose
    /// mesh came from another glb is another component's copy, whatever its pose and material.
    glb: Option<String>,
    /// rc90: the part's level copy collides (`level.json` `collision`). A claim without one takes
    /// no collider: whatever collides at its pose belongs to another component (the frame).
    collides: bool,
}

/// `OPENHL_CLAIM_BY_MESH=0`: the rc89 take-over (pose and a shared material for render entities,
/// pose and size for colliders). HL door Blueprints place the leaf (`DoorMesh`) and the frame
/// (`FrameMesh`) at the same pivot, often with the same material (`MI_HM_Door1a` on the faculty
/// tower's doors), so the frame's static copy was taken over as the leaf's and never drawn: an
/// open doorway with no casing (rc89 owner report, `BP_Door_Template56`).
fn claim_by_mesh() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CLAIM_BY_MESH").map_or(true, |v| v != "0"))
}

/// rc180: a level copy's material `<parent>__mid<hash>` (hlassets exports a placed MID that sets its own
/// parameters under that name, since render lead v29) is its parent for the take-over. The objects JSON
/// names the parent (`MI_AmbientPainting`), the level copy the MID (`MI_AmbientPainting__mid2241644a`),
/// so the claim missed it: every moving painting's canvas (1,054 of them) kept a static poster copy on
/// the wall under the object's playing canvas (z-fighting flicker, or a still that never moves), and the
/// swinging lamps kept a static glass. `OPENHL_CLAIM_MID_AS_PARENT=0`: the exact name only (before rc180).
fn claim_material(name: &str) -> &str {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_CLAIM_MID_AS_PARENT").map_or(true, |v| v != "0")) {
        return name;
    }
    mid_parent(name)
}

/// `<parent>__mid<8 hex>` → `<parent>`; any other name unchanged.
fn mid_parent(name: &str) -> &str {
    match name.rsplit_once("__mid") {
        Some((parent, hash)) if !parent.is_empty() && hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => parent,
        _ => name,
    }
}

/// Is a render entity's glb (`entity`, lowercase file stem) the claimed part's (`claim`)? Its own
/// file or one of its `_LOD<n>` files.
fn same_glb(claim: &str, entity: &str) -> bool {
    entity == claim || entity.strip_prefix(claim).is_some_and(|r| r.starts_with("_lod"))
}

/// Lowercase file stem of a glb path (`meshes/SM_X.glb` → `sm_x`).
fn glb_stem(path: &str) -> Option<String> {
    std::path::Path::new(path).file_stem().and_then(|s| s.to_str()).map(str::to_ascii_lowercase)
}

/// Same-mesh test for a level collider: its local AABB (scale is baked into tier colliders,
/// `world::tier::bake_scale`) against the claimed mesh's scaled bounds. Lenient (simple-shape
/// colliders only approximate the mesh); it only has to tell a thin jewel column from the gold
/// hourglass frame placed at (almost) the same pose.
fn bounds_agree(claim: (Vec3, Vec3), collider: (Vec3, Vec3)) -> bool {
    let (a, b) = (claim.1 - claim.0, collider.1 - collider.0);
    (a - b).abs().cmple(Vec3::splat(0.15).max(a.abs().max(b.abs()) * 0.35)).all()
}

impl Claims {
    fn cell(p: Vec3) -> IVec3 {
        p.floor().as_ivec3()
    }

    fn add(&mut self, layer: u32, d: &Loaded) -> usize {
        let mut n = 0;
        for p in d.json.objects.iter().flat_map(|o| &o.parts).filter(|p| p.in_level && p.moves) {
            let Some(t) = p.level_t.as_deref().and_then(crate::world::parse_tf) else { continue };
            let slots = p.mesh.as_ref().and_then(|m| d.slots.get(m)).map(Vec::as_slice).unwrap_or(&[]);
            let mut mats: Vec<String> = p.materials.iter().flatten().chain(slots).filter(|m| !m.is_empty()).map(|m| claim_material(&m.to_ascii_lowercase()).to_owned()).collect();
            mats.sort();
            mats.dedup();
            let bounds = p.mesh.as_ref().and_then(|m| d.bounds.get(m)).map(|(lo, hi)| {
                let (a, b) = (*lo * t.scale, *hi * t.scale);
                (a.min(b), a.max(b))
            });
            let by_mesh = claim_by_mesh();
            let glb = p.mesh.as_ref().and_then(|m| d.json.meshes.get(m)).and_then(|r| glb_stem(&r.glb)).filter(|_| by_mesh);
            let c = Claim { pos: t.translation, rot: t.rotation, layer, keep: p.keep_collider, mats, bounds, glb, collides: p.collision || !by_mesh };
            self.cells.entry(Self::cell(t.translation)).or_default().push(c);
            n += 1;
        }
        n
    }

    fn remove(&mut self, layer: u32) {
        for v in self.cells.values_mut() {
            v.retain(|c| c.layer != layer);
        }
        self.cells.retain(|_, v| !v.is_empty());
    }

    /// Is the tier entity at `tf` a claimed part's static copy? A render entity also needs one of
    /// the part's materials (`material`, lowercase), a collider (`collider`: its local AABB) the
    /// part's size (claims with `keep_collider` leave colliders alone). The pose alone is not
    /// enough: the Entrance Hall's House Cup hourglass places each house's moving jewel column
    /// within 0.3-1.7 cm of that house's static gold frame, same rotation and scale, so the frames
    /// of Hufflepuff, Ravenclaw and Slytherin (and their glass) were taken over as if they were
    /// columns and never drawn again; only Gryffindor's frame (15 cm off) survived.
    #[cfg(test)]
    fn matches(&self, tf: &Transform, material: Option<&str>, collider: Option<Option<(Vec3, Vec3)>>) -> bool {
        self.matches_glb(tf, material, collider, || None)
    }

    /// [`Self::matches`] with the render entity's glb (`glb`: lowercase file stem, asked only for
    /// a render entity at a claimed pose; `None` = unknown, e.g. a mirrored copy, and the material
    /// decides as before).
    fn matches_glb(&self, tf: &Transform, material: Option<&str>, collider: Option<Option<(Vec3, Vec3)>>, glb: impl FnOnce() -> Option<String>) -> bool {
        let mut glb = Some(glb);
        let mut entity_glb: Option<Option<String>> = None;
        let base = Self::cell(tf.translation);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(v) = self.cells.get(&(base + IVec3::new(dx, dy, dz))) else { continue };
                    let hit = v.iter().any(|c| {
                        if c.pos.distance_squared(tf.translation) >= 0.02 * 0.02 || c.rot.dot(tf.rotation).abs() <= 0.9995 {
                            return false;
                        }
                        match collider {
                            Some(_) if c.keep || !c.collides => false,
                            Some(aabb) => match (c.bounds, aabb) {
                                (Some(cb), Some(ab)) => bounds_agree(cb, ab),
                                _ => true,
                            },
                            None => {
                                if let Some(cg) = &c.glb {
                                    let eg = entity_glb.get_or_insert_with(|| glb.take().and_then(|f| f()));
                                    if eg.as_deref().is_some_and(|e| !same_glb(cg, e)) {
                                        return false;
                                    }
                                }
                                c.mats.is_empty() || material.is_none_or(|m| c.mats.iter().any(|x| x == m))
                            }
                        }
                    });
                    if hit {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Despawns tier render entities / colliders at a claimed transform as they appear
/// (the tier spawns budgeted, and stream cells re-spawn later).
fn claim_new(
    mut commands: Commands,
    settings: Res<ObjectSettings>,
    mut claims: ResMut<Claims>,
    server: Res<AssetServer>,
    // Tier colliders are transform-free (`world::collider_pose`).
    new: Query<
        (Entity, crate::world::ColliderPoseData, Option<&Collider>, Option<&GltfMaterialName>, Option<&Mesh3d>),
        (Added<TierMember>, Without<ObjectOwned>, Or<(With<Mesh3d>, With<LevelCollider>)>),
    >,
) {
    if claims.cells.is_empty() || !settings.claim {
        return;
    }
    let mut n = 0;
    for (e, (tf, pos, rot), collider, material, mesh) in &new {
        // Colliders carry an unscaled rigid pose; rotation + translation are enough.
        let Some((t, r)) = crate::world::collider_pose(tf, pos, rot) else { continue };
        let aabb = collider.map(|c| {
            let a = c.shape_scaled().compute_local_aabb();
            (Some((Vec3::new(a.mins.x, a.mins.y, a.mins.z), Vec3::new(a.maxs.x, a.maxs.y, a.maxs.z)))).filter(|_| c.scale() == Vec3::ONE)
        });
        let material = material.map(|m| claim_material(&m.0.to_ascii_lowercase()).to_owned());
        // The render entity's glb, from its mesh's asset path (`None` for meshes made at run time:
        // mirrored copies, merged cells).
        let glb = || mesh.and_then(|m| server.get_path(m.id())).and_then(|p| p.path().to_str().and_then(glb_stem));
        if claims.matches_glb(&Transform::from_translation(t).with_rotation(r), material.as_deref(), aabb, glb) {
            commands.entity(e).try_despawn();
            n += 1;
        }
    }
    if n > 0 {
        claims.taken += n;
        debug!("objects: took over {n} static entities ({} total)", claims.taken);
    }
}

// ---------------------------------------------------------------------------
// Spawning
// ---------------------------------------------------------------------------

/// Pending glb for a part: its primitives become children once the glb has loaded.
#[derive(Component)]
struct PendingMesh {
    glb: Handle<Gltf>,
    slots: Vec<String>,
    overrides: Vec<Option<String>>,
    /// Slot → painting poster material.
    canvas: Vec<(usize, Handle<StandardMaterial>)>,
    shadow: bool,
    /// A day/night-switched fixture's part (static or swinging): its primitives' glow follows the
    /// fixture root (`light::EmissiveSwitch`, RC34).
    switch: Option<Entity>,
}

/// A skeletal part: the glTF scene is a child; `clip` binds when it has spawned.
#[derive(Component)]
pub struct SkeletalPart {
    pub clip: Option<Handle<Gltf>>,
    /// More clips for the same part (suit-of-armour idle breaks, `crate::objects::magic`).
    pub extra: Vec<Handle<Gltf>>,
    /// The extra clips play in turn after the main one (shop-window toys) instead of as rare breaks.
    pub cycle: bool,
    /// The scene instance has spawned.
    pub ready: bool,
    /// Bone ids + player attached.
    pub bound: bool,
}

/// Light spec waiting to be spawned (needs no assets, but keeps spawn_step small).
#[derive(Component)]
struct PendingLights(Vec<Value>, Option<Value>);

fn spawn_step(
    mut commands: Commands,
    mut layers: ResMut<ObjectLayers>,
    settings: Res<ObjectSettings>,
    server: Res<AssetServer>,
    mut std_mats: ResMut<Assets<StandardMaterial>>,
    mut ready: MessageWriter<LayerReady>,
) {
    let ObjectLayers { items, gltfs, .. } = &mut *layers;
    let mut budget = settings.spawn_per_frame;
    for l in items.iter_mut().filter(|l| l.phase == Phase::Spawning) {
        let Some(d) = l.data.clone() else { continue };
        let Some(prefix) = l.asset_prefix.clone() else {
            error!("objects {}: tier dir is not under a registered asset root", l.file.display());
            l.phase = Phase::Failed;
            ready.write(LayerReady { tier: l.tier, name: LAYER_FILE.to_owned() });
            continue;
        };
        while l.cursor < d.json.objects.len() && budget > 0 {
            let o = &d.json.objects[l.cursor];
            l.cursor += 1;
            budget -= 1;
            spawn_object(&mut commands, l, &d, o, &prefix, gltfs, &server, &mut std_mats, &settings);
            if l.collision {
                static_colliders(&mut commands, l, &d, o);
            }
        }
        if l.cursor >= d.json.objects.len() {
            l.phase = Phase::Ready;
            let mut s: Vec<_> = l.stats.iter().map(|(k, v)| format!("{k} {v}")).collect();
            s.sort();
            info!("objects: {} ready in {:.0} ms: {}", l.file.display(), l.started.elapsed().as_secs_f32() * 1000.0, s.join(", "));
            ready.write(LayerReady { tier: l.tier, name: LAYER_FILE.to_owned() });
        }
        if budget == 0 {
            break;
        }
    }
}

fn load_glb(gltfs: &mut HashMap<String, Handle<Gltf>>, server: &AssetServer, path: String) -> Handle<Gltf> {
    gltfs.entry(path.clone()).or_insert_with(|| server.load(path)).clone()
}

/// `OPENHL_OBJECT_GLB_PRUNE=0`: [`ObjectLayers`] keeps a handle to every object glb it ever loaded.
fn glb_prune_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_OBJECT_GLB_PRUNE").map_or(true, |v| v.trim() != "0"))
}

/// Seconds between [`prune_glbs`] passes. An entry must be unheld on two passes in a row, so a
/// glb survives a layer that unloads and comes straight back.
const GLB_PRUNE_S: f32 = 15.0;

/// Drops the cache entries nothing else holds (the cache's handle is the only strong one), if
/// they were already unheld on the previous pass (`idle`). Returns how many went.
fn prune_unheld<A: Asset>(cache: &mut HashMap<String, Handle<A>>, idle: &mut std::collections::HashSet<String>) -> usize {
    let unheld = |h: &Handle<A>| matches!(h, Handle::Strong(a) if Arc::strong_count(a) == 1);
    let before = cache.len();
    cache.retain(|path, h| !(unheld(h) && idle.contains(path)));
    *idle = cache.iter().filter(|(_, h)| unheld(h)).map(|(p, _)| p.clone()).collect();
    before - cache.len()
}

/// rc163-mem2: the glb cache held a strong handle to every mesh / skeletal / animation glb any
/// object layer had loaded, for the whole session: the glb, its meshes (vertex data in both
/// worlds) and clips stayed after the objects were gone, so memory grew with every area visited.
/// A glb no object or pending part holds any more is dropped; a layer that needs it again loads
/// it again, as tiers do. `OPENHL_OBJECT_GLB_PRUNE=0` = keep everything.
fn prune_glbs(mut layers: ResMut<ObjectLayers>, time: Res<Time<Real>>, mut next: Local<f32>, mut idle: Local<std::collections::HashSet<String>>, mut total: Local<usize>) {
    let now = time.elapsed_secs();
    if now < *next || !glb_prune_enabled() {
        return;
    }
    *next = now + GLB_PRUNE_S;
    let layers = layers.bypass_change_detection();
    let n = prune_unheld(&mut layers.gltfs, &mut idle);
    if n > 0 {
        *total += n;
        debug!("objects: {n} glbs no object holds dropped ({} so far, {} cached)", *total, layers.gltfs.len());
    }
}

/// Families whose parts are drawn at every distance (seen from afar: the clock tower).
fn view_range(family: &str) -> Option<VisibilityRange> {
    // Interiors (the GS stairs, paintings, props) are only seen from inside or through
    // windows; no portal culling yet, so distance does the job.
    let far = match family {
        // Doors too (RC24): a door leaf is the wall of its doorway. Past a draw distance it
        // vanished — its level copy is claimed — and left an open hole onto an undrawn room ("doors
        // open everywhere" seen across a courtyard). HL draws the leaf as long as its level is.
        "clock" | "gate" | "door" => return None,
        "staircase" => 120.0,
        "painting" => 60.0,
        _ => 80.0,
    };
    Some(VisibilityRange { start_margin: 0.0..0.0, end_margin: far * 0.9..far, use_aabb: false })
}

fn spawn_object(
    commands: &mut Commands,
    l: &mut Layer,
    d: &Loaded,
    o: &ObjectJson,
    prefix: &str,
    gltfs: &mut HashMap<String, Handle<Gltf>>,
    server: &AssetServer,
    std_mats: &mut Assets<StandardMaterial>,
    settings: &ObjectSettings,
) {
    let tag = TierMember(l.tier);
    let root_tf = data::tf(&o.t);
    let root_inv = root_tf.compute_affine().inverse();
    let root = commands
        .spawn((
            Name::new(format!("object {}", o.id)),
            WorldObject { id: o.id.clone(), class: o.class.clone(), family: o.family.clone(), layer: l.id },
            root_tf,
            Visibility::default(),
            tag,
            LevelEntity,
            ObjectOwned,
        ))
        .id();
    *l.stats.entry("objects").or_default() += 1;
    // HL torches placed unlit stay dark (gate 0) until the server says Incendio lit them (`torch`).
    let unlit_torch = o.family == "light" && torch::is_unlit_torch(&o.class, &o.params);
    // RC34: other fixture blueprints with HL's day/night switch (the 571 `swing` lamps,
    // BP_HM/HW_SwingingLight_*, braziers) are switched too; `OPENHL_LAMP_SWITCH=0` = lights only (RC33).
    let night_switched = o.family == "light"
        || (light::lamp_switch_enabled() && o.params.get("hl").and_then(|h| h.get("On During Day")).is_some());
    if night_switched {
        let mut nf = light::NightFixture::from_hl(o.params.get("hl"));
        if unlit_torch {
            nf.gate = 0.0;
            commands.entity(root).insert(torch::UnlitTorch { lit: false, since: None, ignite_sfx: false, seen_unlit: false });
        }
        commands.entity(root).insert(nf);
    }
    // Spell ↔ world interactions (docs/design/spell-world-interactions.md): HL's rules + the
    // tier colliders this object keeps, for `crate::worldfx`.
    if shared::worldfx::is_react_family(&o.family) {
        let colliders = o.parts.iter().filter(|p| p.keep_collider).filter_map(|p| p.level_t.as_deref().and_then(crate::world::parse_tf)).collect();
        // Puddles: the water plane's world transform (the client lays its ice over it).
        let surface = (o.family == "puddle").then(|| o.parts.iter().find(|p| p.mesh.is_some()).map(|p| data::tf(&p.t))).flatten();
        commands.entity(root).insert(crate::worldfx::ReactObject { def: shared::worldfx::ReactDef::from_json(&o.family, o.params.get("react")), colliders, surface });
    }
    // Moving dungeon parts (`shared::movers`, dungeon-interact pass): the mover's root and its
    // member objects follow the server's motion (`crate::dungeons::movers`).
    if let Some(m) = o.params.get("mover").and_then(|v| serde_json::from_value::<shared::movers::Mover>(v.clone()).ok()) {
        commands.entity(root).insert(crate::dungeons::movers::MoverRoot { def: m, placed: root_tf });
    } else if let Some(mid) = o.params.get("mover_of").and_then(serde_json::Value::as_str) {
        commands.entity(root).insert(crate::dungeons::movers::MoverMember { mover: mid.to_owned(), placed: root_tf });
    }
    let range = view_range(&o.family);
    let mut part_entities: HashMap<String, Entity> = HashMap::new();
    let mut lights = vec![];
    // Frameless doors (`UseDoorFrame = false`): HL's construction script turns the leaf a quarter
    // turn the export doesn't carry; without it the leaf rests wide open (RC27: padlocked doors
    // drawn open while shut). `shared::worldcol::door_leaf_closed_fix`; the server's blocker matches.
    let leaf_fix = (o.family == "door").then(|| door_leaf_closed_fix(&o.params)).flatten();
    let leaf_name = o.params.pointer("/door/leaf").and_then(serde_json::Value::as_str).unwrap_or("DoorMesh");
    for p in &o.parts {
        let world = data::tf(&p.t);
        let mut local = Transform::from_matrix(Mat4::from(root_inv * world.compute_affine()));
        if let Some(fix) = leaf_fix
            && p.name == leaf_name
        {
            local.rotation = (fix * local.rotation).normalize();
        }
        // HL's `_COL` collision proxies are never drawn, even where the export calls the component
        // visible (the Potions classroom's 14 `BP_HW_K_PR_Cauldron_A_Filled` cauldrons: their
        // `SM_HW_Cauldron_A_COL` box, WorldGridMaterial, was drawn over each cauldron, so the
        // brewing stations read as grey checker boxes, not cauldrons). Their colliders stay.
        let draw_mesh = p.mesh.is_some() && p.visible && (!p.in_level || p.moves) && !p.mesh.as_deref().is_some_and(is_collision_proxy_mesh);
        let is_skel = p.skeletal.is_some() && p.visible;
        let is_light = matches!(p.kind.as_str(), "PointLightComponent" | "SpotLightComponent");
        let is_vfx = matches!(p.kind.as_str(), "NiagaraComponent" | "ParticleSystemComponent" | "MaterialBillboardComponent");
        // Keep an entity for every named part a behaviour may drive (hidden trigger/COL parts included).
        let keep = draw_mesh || is_skel || p.moves || is_vfx || is_light || p.kind == "SceneComponent";
        if !keep {
            continue;
        }
        let pe = commands
            .spawn((
                Name::new(p.name.clone()),
                ObjectPart { name: p.name.clone(), rest: local },
                local,
                Visibility::default(),
                ChildOf(root),
                tag,
                LevelEntity,
                ObjectOwned,
            ))
            .id();
        part_entities.insert(p.name.clone(), pe);
        if draw_mesh && let Some(key) = &p.mesh {
            let Some(r) = d.json.meshes.get(key) else { continue };
            let glb = load_glb(gltfs, server, format!("{prefix}{}", r.glb.replace('\\', "/")));
            let movies = video::movies_dir(&l.asset_dir);
            let canvas = painting_canvas(commands, pe, o, p, prefix, &movies, server, std_mats);
            commands.entity(pe).insert(PendingMesh {
                glb,
                slots: d.slots.get(key).cloned().unwrap_or_default(),
                overrides: p.materials.clone(),
                canvas,
                shadow: o.family != "light" || p.moves,
                switch: night_switched.then_some(root),
            });
            if let Some(r) = range.clone() {
                commands.entity(pe).insert(r);
            }
            *l.stats.entry("mesh parts").or_default() += 1;
        }
        if is_skel && let Some(sk) = p.skeletal.as_ref().and_then(|k| d.json.skeletal.get(k)) {
            if let Some(r) = range.clone() {
                commands.entity(pe).insert(r);
            }
            let scene_path = format!("{prefix}{}", sk.glb.replace('\\', "/"));
            let clip = p.anim.as_ref().and_then(|a| d.json.anims.get(a)).map(|a| load_glb(gltfs, server, format!("{prefix}{}", a.glb.replace('\\', "/"))));
            // Armour idle breaks: the pose's fidget / brush clips ride along (docs/design/castle-magic.md).
            let extra: Vec<Handle<Gltf>> = if clip.is_some() { magic::idle_clips(o) } else { vec![] }
                .iter()
                .filter_map(|n| d.json.anims.get(n))
                .map(|a| load_glb(gltfs, server, format!("{prefix}{}", a.glb.replace('\\', "/"))))
                .collect();
            commands
                .spawn((
                    Name::new(format!("{} scene", p.name)),
                    WorldAssetRoot(server.load(GltfAssetLabel::Scene(0).from_asset(scene_path))),
                    SkeletalPart { clip, extra, cycle: o.params.pointer("/cycle/clips").is_some(), ready: false, bound: false },
                    Transform::default(),
                    ChildOf(pe),
                    tag,
                    LevelEntity,
                    ObjectOwned,
                ))
                .observe(|ev: On<WorldInstanceReady>, mut q: Query<&mut SkeletalPart>| {
                    if let Ok(mut s) = q.get_mut(ev.entity) {
                        s.ready = true;
                        s.bound = false; // (re)bind next frame
                    }
                });
            *l.stats.entry("skeletal parts").or_default() += 1;
        }
        if is_light {
            lights.push((pe, p.name.clone()));
        }
    }
    // A portrait hole (`data::portrait_doors`): the painting hangs on the frame, so it swings with it.
    if o.params.pointer("/door/portrait").and_then(Value::as_bool) == Some(true)
        && let (Some(&frame), Some(&plane)) = (part_entities.get(data::PORTRAIT_LEAF), part_entities.get(data::PORTRAIT_PLANE))
        && let (Some(fp), Some(pp)) = (o.parts.iter().find(|p| p.name == data::PORTRAIT_LEAF), o.parts.iter().find(|p| p.name == data::PORTRAIT_PLANE))
    {
        let local = Transform::from_matrix(Mat4::from(data::tf(&fp.t).compute_affine().inverse() * data::tf(&pp.t).compute_affine()));
        commands.entity(plane).insert((ChildOf(frame), local, ObjectPart { name: pp.name.clone(), rest: local }));
    }
    // Spell doors (Depulso doors, Revelio hidden ways): `crate::spelldoors`.
    if let Some(door) = o.params.get("spell_door").and_then(|sp| crate::spelldoors::from_params(sp, &o.parts, root_inv)) {
        commands.entity(root).insert(door);
    }
    // Lumos pieces (moths, moth frames, Merlin glowbugs and crystals): `crate::utility`.
    if let Some(role) = o.params.get("lumos").and_then(|l| l.get("role")).and_then(Value::as_str) {
        commands.entity(root).insert(crate::utility::LumosRole(role.to_owned()));
    }
    // HL's `PhysicalResponseComponent` wobble (crate::worldfx::wobble): pivot + pieces per group.
    if let Some(ws) = o.params.get("wobble").and_then(Value::as_array) {
        let mut groups = vec![];
        for (gi, w) in ws.iter().enumerate() {
            let (Some(pivot), Some(resp)) = (w.get("pivot").and_then(Value::as_str), w.get("response").and_then(Value::as_str).and_then(|k| d.json.phys_responses.get(k))) else { continue };
            let Some(pp) = o.parts.iter().find(|p| p.name == pivot) else { continue };
            let pivot_tf = Transform::from_matrix(Mat4::from(root_inv * data::tf(&pp.t).compute_affine()));
            let pieces: Vec<(Entity, Transform)> = w
                .get("pieces")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|n| {
                    let e = *part_entities.get(n)?;
                    let p = o.parts.iter().find(|p| p.name == n)?;
                    Some((e, Transform::from_matrix(Mat4::from(root_inv * data::tf(&p.t).compute_affine()))))
                })
                .collect();
            if pieces.is_empty() {
                continue;
            }
            let seed = o.id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)) ^ (gi as u64) << 48;
            groups.push(crate::worldfx::wobble::WobbleGroup::new(pivot_tf, std::sync::Arc::new(crate::worldfx::wobble::Response::from_json(resp)), pieces, seed));
        }
        if !groups.is_empty() {
            *l.stats.entry("wobble groups").or_default() += groups.len();
            commands.entity(root).insert(crate::worldfx::wobble::Wobble(groups));
        }
    }
    // Lights: params.lights[] (by component name) + params.flicker.
    if let Some(ls) = o.params.get("lights").and_then(Value::as_array) {
        let flick = o.params.get("flicker").cloned();
        for (pe, name) in lights {
            if let Some(spec) = ls.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(name.as_str())) {
                // An unlit torch carries intensity 0: it gets HL's lit setup for its environment (gated off until lit).
                let (spec, flick) = if unlit_torch {
                    (torch::lit_spec(spec, &o.params), torch::lit_flicker(flick.as_ref()))
                } else {
                    (spec.clone(), flick.clone())
                };
                // `<Level>:<Actor>.<Component>`, the same key as the level copy's `source`
                // (`light::pair_level_copies`).
                let mut spec = spec;
                spec["source"] = Value::String(format!("{}.{name}", o.id));
                commands.entity(pe).insert(PendingLights(vec![spec], flick));
                *l.stats.entry("lights").or_default() += 1;
            }
        }
    }
    // VFX emitters.
    if settings.vfx
        && let Some(vs) = o.params.get("vfx").and_then(Value::as_array)
    {
        for v in vs {
            // The banners' leader-change burst (`bAutoActivate` off) is not a constant flame.
            if o.family == "banner" && v.get("auto").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(pe) = v.get("name").and_then(Value::as_str).and_then(|n| part_entities.get(n)) else { continue };
            if vfx::attach_emitter(commands, *pe, v, d, prefix, &l.asset_dir, settings) {
                *l.stats.entry("emitters").or_default() += 1;
            }
        }
    }
    behave::attach(commands, root, o, &part_entities, d, settings, l);
}

/// A painting's canvas slot (a MaterialInstanceDynamic with a poster texture): its
/// still, cropped to the painting's atlas cell. Returns (slot, material) pairs.
fn painting_canvas(
    commands: &mut Commands,
    part: Entity,
    o: &ObjectJson,
    p: &PartJson,
    prefix: &str,
    movies_dir: &std::path::Path,
    server: &AssetServer,
    std_mats: &mut Assets<StandardMaterial>,
) -> Vec<(usize, Handle<StandardMaterial>)> {
    let mut out = vec![];
    for (slot, mid) in p.mids.iter().enumerate() {
        let Some(mid) = mid else { continue };
        let Some(tex) = mid.textures.get("PosterTexture") else { continue };
        let cell = mid.vectors.get("FrameScaleOffset").copied().unwrap_or([1.0, 1.0, 0.0, 0.0]);
        let image: Handle<Image> = server.load(format!("{prefix}materials/{tex}.ktx2"));
        let mat = std_mats.add(StandardMaterial {
            base_color_texture: Some(image.clone()),
            perceptual_roughness: 0.75,
            reflectance: 0.3,
            uv_transform: bevy::math::Affine2::from_scale_angle_translation(Vec2::new(cell[0], cell[1]), 0.0, Vec2::new(cell[2], cell[3])),
            ..default()
        });
        // VFX_M_AmbientPainting's shading (hlmaterial layers mode PAINTING): brush strokes, fuzz,
        // contrast over whatever the video plays into this material's base slot.
        commands.entity(part).insert(crate::hlmaterial::layers::PaintingCanvas {
            material: mat.clone(),
            parent: mid.parent.clone().unwrap_or_else(|| "MI_AmbientPainting".to_owned()),
            scalars: mid.scalars.clone(),
            cell,
            twin: None,
        });
        commands.entity(part).insert(VideoSurface {
            atlas: o.params.pointer("/painting/atlas").and_then(Value::as_str).unwrap_or("").to_owned(),
            row: o.params.pointer("/painting/row").and_then(Value::as_str).map(str::to_owned),
            cell: Vec4::from(cell),
            material: mat.clone(),
            poster: image,
            movies_dir: movies_dir.to_path_buf(),
            phase: behave::phase_of(&o.id),
        });
        out.push((slot, mat));
    }
    out
}

/// Static colliders for parts the tier doesn't have (INT levels) that block the
/// player; moving parts get kinematic colliders from their behaviour instead.
fn static_colliders(commands: &mut Commands, l: &mut Layer, d: &Loaded, o: &ObjectJson) {
    for p in o.parts.iter().filter(|p| p.collision && !p.in_level && !p.moves && p.visible) {
        let Some(shapes) = p.mesh.as_ref().and_then(|k| d.shapes.get(k)) else { continue };
        let t = data::tf(&p.t);
        let (col, _) = crate::world::colliders::build(shapes, t.scale);
        let Some(col) = col else { continue };
        let e = commands
            .spawn((
                Name::new(format!("{} collider", p.name)),
                RigidBody::Static,
                col,
                Transform { translation: t.translation, rotation: t.rotation, scale: Vec3::ONE },
                TierMember(l.tier),
                LevelEntity,
                LevelCollider,
                ObjectOwned,
            ))
            .id();
        l.colliders.push(e);
    }
}

/// Glb node walk → one child per primitive (material by slot, override or canvas).
fn attach_meshes(
    mut commands: Commands,
    pending: Query<(Entity, &PendingMesh)>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    gmeshes: Res<Assets<GltfMesh>>,
    tags: Query<&TierMember>,
    ranges: Query<&VisibilityRange>,
) {
    for (e, pm) in &pending {
        let Some(g) = gltfs.get(&pm.glb) else {
            if server.load_state(&pm.glb).is_failed() {
                warn!("objects: mesh glb failed to load for {e}");
                commands.entity(e).remove::<PendingMesh>();
            }
            continue;
        };
        let names: HashMap<AssetId<bevy::gltf::GltfMaterial>, String> = g.named_materials.iter().map(|(n, h)| (h.id(), n.to_string())).collect();
        let all: Vec<&GltfNode> = g.nodes.iter().filter_map(|h| nodes.get(h)).collect();
        let child_ix: std::collections::HashSet<usize> = all.iter().flat_map(|n| n.children.iter().filter_map(|h| nodes.get(h).map(|c| c.index))).collect();
        let mut stack: Vec<(&GltfNode, Transform)> = all.iter().filter(|n| !child_ix.contains(&n.index)).map(|n| (*n, Transform::IDENTITY)).collect();
        let tag = tags.get(e).ok().copied();
        // VisibilityRange is per entity (not inherited): the primitives carry the part's.
        let range = ranges.get(e).ok().cloned();
        while let Some((n, parent)) = stack.pop() {
            let tf = parent * n.transform;
            // Only LOD0 (a glb with several `_LOD<n>` nodes: skip the others).
            if n.name.to_ascii_uppercase().rfind("_LOD").is_some_and(|i| n.name[i + 4..].parse::<u32>().is_ok_and(|x| x > 0)) {
                continue;
            }
            if let Some(m) = n.mesh.as_ref().and_then(|h| gmeshes.get(h)) {
                for (pi, prim) in m.primitives.iter().enumerate() {
                    let mat_name = prim.material.as_ref().and_then(|h| names.get(&h.id())).cloned();
                    let slot = mat_name.as_ref().and_then(|n| pm.slots.iter().position(|s| s == n)).unwrap_or(pi);
                    let mut c = commands.spawn((Mesh3d(prim.mesh.clone()), tf, ChildOf(e), ObjectOwned, LevelEntity));
                    if let Some(t) = tag {
                        c.insert(t);
                    }
                    if let Some(r) = &range {
                        c.insert(r.clone());
                    }
                    if !pm.shadow {
                        c.insert(NotShadowCaster);
                    }
                    if let Some(root) = pm.switch {
                        c.insert(light::EmissiveSwitch(root));
                    }
                    if let Some((_, h)) = pm.canvas.iter().find(|(s, _)| *s == slot) {
                        c.insert(MeshMaterial3d(h.clone()));
                    } else {
                        let over = pm.overrides.get(slot).cloned().flatten();
                        let name = over.or(mat_name).unwrap_or_else(|| "(unnamed)".into());
                        c.insert(GltfMaterialName(name));
                    }
                }
            }
            for ch in n.children.iter().filter_map(|h| nodes.get(h)) {
                stack.push((ch, tf));
            }
        }
        commands.entity(e).remove::<PendingMesh>();
    }
}

/// Every 5 s: what the objects layer is doing (for logs / perf notes).
fn report(
    time: Res<Time>,
    mut next: Local<f32>,
    layers: Res<ObjectLayers>,
    claims: Res<Claims>,
    batches: Res<vfx::Batches>,
    wind: Res<wind::WindRegistry>,
    books: Res<video::Flipbooks>,
    objects: Query<(), With<WorldObject>>,
    anims: Query<(), With<behave::ObjectAnim>>,
) {
    let now = time.elapsed_secs();
    if now < *next || layers.items.is_empty() {
        return;
    }
    *next = now + 5.0;
    info!(
        "objects: {} layers, {} objects, {} animated skeletal parts, {} static copies taken over | vfx {} emitters in range, {} quads | wind {} entities swapped | {} portraits playing video",
        layers.items.len(),
        objects.iter().count(),
        anims.iter().count(),
        claims.taken,
        batches.emitters,
        batches.quads,
        wind.swapped,
        books.playing
    );
}

fn attach_lights(mut commands: Commands, pending: Query<(Entity, &PendingLights)>, settings: Res<ObjectSettings>) {
    for (e, pl) in &pending {
        commands.entity(e).remove::<PendingLights>();
        for spec in &pl.0 {
            light::spawn(&mut commands, e, spec, pl.1.as_ref(), &settings);
        }
    }
}

/// HL's frameless doors (`UseDoorFrame = false`): the quarter turn their construction script gives
/// the leaf (mirrors `shared::worldcol::door_leaf_closed_fix`, which the server's blockers use;
/// kept here because the objects layer also builds for the web viewer, without `worldcol`).
pub(crate) fn door_leaf_closed_fix(params: &serde_json::Value) -> Option<Quat> {
    // rc90: the export already carries ADoor's quarter turn (`params.door.native_turn`).
    if params.pointer("/door/native_turn").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    (params.pointer("/hl/UseDoorFrame").and_then(serde_json::Value::as_bool) == Some(false)).then(|| Quat::from_rotation_y(std::f32::consts::FRAC_PI_2))
}

/// A mesh HL authors as collision only (`*_COL`, `*_Collision`, `*_Blocker`...: the same name
/// tokens as `hlassets::decode::level::is_collision_mesh_path`, on the objects layer's mesh key,
/// which may carry a hex dedupe suffix). Never drawn by the objects layer.
fn is_collision_proxy_mesh(key: &str) -> bool {
    let name = key.rsplit('/').next().unwrap_or(key).to_ascii_lowercase();
    name.split(['_', '-', ' ', '.']).any(|t| matches!(t, "col" | "collision" | "collider" | "blocker" | "blockingmesh"))
}

#[cfg(test)]
mod claim_tests {
    use super::*;

    /// RC27: frameless doors get the leaf's quarter turn; framed / unflagged ones don't.
    #[test]
    fn frameless_doors_rest_closed() {
        assert!(door_leaf_closed_fix(&serde_json::json!({"hl": {"UseDoorFrame": false}})).is_some_and(|q| (q * Vec3::X).distance(Vec3::NEG_Z) < 1e-5));
        assert!(door_leaf_closed_fix(&serde_json::json!({"hl": {"UseDoorFrame": true}})).is_none());
        assert!(door_leaf_closed_fix(&serde_json::json!({"hl": {}})).is_none());
        // rc90: an export that already turned the door (ADoor's native quarter turn) is left alone.
        assert!(door_leaf_closed_fix(&serde_json::json!({"hl": {"UseDoorFrame": false}, "door": {"native_turn": true}})).is_none());
    }

    /// Potions classroom cauldrons: the `_COL` proxy is not drawn; the cauldron and look-alike
    /// names (columns, colours) are.
    #[test]
    fn collision_proxies_are_not_drawn() {
        assert!(is_collision_proxy_mesh("SM_HW_Cauldron_A_COL"));
        assert!(is_collision_proxy_mesh("SM_Bridge_Col_5c2986e3"));
        assert!(is_collision_proxy_mesh("SM_Path_Blocker_A"));
        for no in ["SM_HW_Cauldron_A", "SM_HW_HouseHourglass_Jewel_Column", "SM_Colour_Swatch", "SM_FreeStanding_1s_5c2986e3", "Cube"] {
            assert!(!is_collision_proxy_mesh(no), "{no}");
        }
    }

    /// Startup safety: `claim_new` (now reading `world::ColliderPoseData`) has no access conflict.
    #[test]
    fn claim_new_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(claim_new);
        s.initialize(&mut w);
    }

    /// The House Cup hourglass (SUB_ReceptionHall_INT, rt_v14 level.json): Hufflepuff's moving
    /// jewel column sits 1.7 cm from its static gold frame with the same rotation and scale. The
    /// column's static copies are taken over; the frame's render parts and collider are not.
    #[test]
    fn claims_tell_hourglass_column_from_frame() {
        let rot = Quat::from_xyzw(0.0, -0.642781, 0.0, 0.76605).normalize();
        let col = Vec3::new(146.1213, 10.3938, -121.0569);
        let frame = Vec3::new(146.1064, 10.3938, -121.0657);
        let s = 0.8;
        let col_bounds = (Vec3::new(-0.29086, 0.63416, -0.29086) * s, Vec3::new(0.29086, 2.4301, 0.29086) * s);
        let frame_bounds = (Vec3::new(-0.78259, 0.00062, -0.85954) * s, Vec3::new(0.78259, 5.322, 0.84577) * s);
        let mut claims = Claims::default();
        let claim = Claim {
            pos: col,
            rot,
            layer: 1,
            keep: false,
            mats: vec!["mi_hw_hourglass_jewel_h".into(), "worldgridmaterial".into()],
            bounds: Some(col_bounds),
            glb: None,
            collides: true,
        };
        claims.cells.entry(Claims::cell(col)).or_default().push(claim.clone());
        let at = |p: Vec3| Transform::from_translation(p).with_rotation(rot);
        // Render entities: the column's copy goes, the frame's body and glass stay.
        assert!(claims.matches(&at(col), Some("mi_hw_hourglass_jewel_h"), None));
        assert!(!claims.matches(&at(frame), Some("mi_hw_househourglass_huff"), None));
        assert!(!claims.matches(&at(frame), Some("mi_hw_display_glass_a"), None));
        // Colliders: by size.
        assert!(claims.matches(&at(col), None, Some(Some(col_bounds))));
        assert!(!claims.matches(&at(frame), None, Some(Some(frame_bounds))));
        // Unknown collider size: pose decides (as before).
        assert!(claims.matches(&at(frame), None, Some(None)));
        // Far away or rotated: never.
        assert!(!claims.matches(&at(col + Vec3::X * 0.05), Some("mi_hw_hourglass_jewel_h"), None));
        // A claim without material knowledge matches any render entity at the pose (old rule).
        let mut open = Claims::default();
        open.cells.entry(Claims::cell(col)).or_default().push(Claim { mats: vec![], ..claim.clone() });
        assert!(open.matches(&at(frame), Some("mi_hw_househourglass_huff"), None));
        // keep_collider: render copies go, the collider stays.
        let mut keep = Claims::default();
        keep.cells.entry(Claims::cell(col)).or_default().push(Claim { keep: true, ..claim });
        assert!(keep.matches(&at(col), Some("mi_hw_hourglass_jewel_h"), None));
        assert!(!keep.matches(&at(col), None, Some(Some(col_bounds))));
    }

    /// rc180 (owner rc178: paintings flicker or never move): `SUB_FacultyTowerHalls_INT:VFX_BP_AmbientPainting_Frame161`
    /// (level.json of the 26175237 cache). The object draws `FrameT` with `MI_AmbientPainting` in the
    /// canvas slot; the level copy's canvas primitive is `MI_AmbientPainting__mid2241644a`. That copy is
    /// taken over (the frame, glass back and canvas all go), and a MID of another parent still is not.
    #[test]
    fn a_painting_canvas_mid_copy_is_taken_over() {
        let rot = Quat::from_xyzw(0.014602, 0.523348, -0.009117, 0.851945).normalize();
        let at = Transform::from_translation(Vec3::new(47.7648, 23.7181, -53.9344)).with_rotation(rot);
        // Claims::add's list: the part's materials and the mesh's slots, through `claim_material`.
        let mut mats: Vec<String> = ["mi_ambientpainting", "mi_hw_pictureframes_gold_a", "worldgridmaterial", "mi_hw_canvas_oldback"].iter().map(|m| claim_material(m).to_owned()).collect();
        mats.sort();
        let claim = Claim { pos: at.translation, rot, layer: 1, keep: true, mats, bounds: None, glb: glb_stem("meshes/SM_HW_PictureFrame_Gold_Sq_G.glb"), collides: true };
        let mut claims = Claims::default();
        claims.cells.entry(Claims::cell(at.translation)).or_default().push(claim);
        let glb = || glb_stem("rt/world/meshes/SM_HW_PictureFrame_Gold_Sq_G.glb");
        let canvas = claim_material("mi_ambientpainting__mid2241644a");
        assert_eq!(canvas, "mi_ambientpainting");
        assert!(claims.matches_glb(&at, Some(canvas), None, glb), "the canvas' poster copy stays under the playing canvas");
        assert!(claims.matches_glb(&at, Some("mi_hw_pictureframes_gold_a"), None, glb));
        assert!(!claims.matches_glb(&at, Some(claim_material("mi_hw_lightfixtureglass_h__mide59ec61a")), None, glb));
        // Only `__mid` + 8 hex digits is a MID name.
        for keep in ["mi_x__midnight", "mi_x__mid1234567", "__mid2241644a", "mi_ambientpainting"] {
            assert_eq!(mid_parent(keep), keep);
        }
        assert_eq!(mid_parent("VFX_MI_PaintingPlane_Base__midf2a82599"), "VFX_MI_PaintingPlane_Base");
    }

    /// rc90 (owner report at the faculty tower, `SUB_FacultyTowerHalls_INT:BP_Door_Template56`):
    /// the leaf `SM_HW_Door_FT_SM_A` and the frame `SM_HW_Doorway_FT_SM_A` share the Blueprint's
    /// pivot and the material `MI_HM_Door1a`. Only the leaf's copies (its own glb or its LODs) are
    /// taken over; the frame's render entity and its collider stay.
    #[test]
    fn a_door_leaf_never_takes_its_frame() {
        let rot = Quat::from_xyzw(0.0, -0.852632, 0.0, 0.522512).normalize();
        let at = Transform::from_translation(Vec3::new(49.0988, 22.0, -65.3322)).with_rotation(rot);
        let leaf_bounds = (Vec3::new(-0.00389, -0.00035, -0.13259), Vec3::new(1.18564, 2.94682, 0.13674));
        let leaf = Claim {
            pos: at.translation,
            rot,
            layer: 1,
            keep: false,
            mats: vec!["mi_hm_door1a".into()],
            bounds: Some(leaf_bounds),
            glb: glb_stem("meshes/SM_HW_Door_FT_SM_A.glb"),
            collides: false,
        };
        let mut claims = Claims::default();
        claims.cells.entry(Claims::cell(at.translation)).or_default().push(leaf.clone());
        let m = Some("mi_hm_door1a");
        assert!(claims.matches_glb(&at, m, None, || glb_stem("rt/world/meshes/SM_HW_Door_FT_SM_A.glb")));
        assert!(claims.matches_glb(&at, m, None, || glb_stem("rt/world/meshes/SM_HW_Door_FT_SM_A_LOD1.glb")));
        assert!(!claims.matches_glb(&at, m, None, || glb_stem("rt/world/meshes/SM_HW_Doorway_FT_SM_A.glb")));
        // A mesh made at run time (no asset path): the material decides, as before.
        assert!(claims.matches_glb(&at, m, None, || None));
        // The leaf has no level collider: the frame's (same pivot) is never taken, whatever its size.
        assert!(!claims.matches(&at, None, Some(Some(leaf_bounds))));
        assert!(!claims.matches(&at, None, Some(None)));
        // `OPENHL_CLAIM_BY_MESH=0` claims (no glb, collides): the rc89 take-over.
        let mut old = Claims::default();
        old.cells.entry(Claims::cell(at.translation)).or_default().push(Claim { glb: None, collides: true, ..leaf });
        assert!(old.matches_glb(&at, m, None, || glb_stem("rt/world/meshes/SM_HW_Doorway_FT_SM_A.glb")));
        assert!(old.matches(&at, None, Some(None)));
        assert!(same_glb("sm_x", "sm_x_lod2") && !same_glb("sm_x", "sm_x_frame") && !same_glb("sm_x_lod1", "sm_x"));
    }
}

/// Render lead v14: an object part already checked by [`fix_mirrored_parts`].
#[derive(Component)]
struct MirrorChecked;

/// Render lead v14: object parts under a mirrored transform (negative determinant) get a mesh copy
/// with reversed winding, as world tiers do (`world::tier::flipped_mesh`): the GPU's front face
/// ignores the transform's sign, so a mirrored single-sided part rendered inside out and a
/// double-sided one (the Great Hall banners, render-75) flipped its normal into the wall and read
/// black probe light. Checked once per part, after transform propagation. `OPENHL_OBJECT_MIRROR_FIX=0`
/// = off. (Painting texture proxies aren't `ObjectOwned`, so they're left alone.)
fn fix_mirrored_parts(
    mut commands: Commands,
    mut parts: Query<(Entity, &GlobalTransform, &mut Mesh3d), (With<ObjectOwned>, Without<MirrorChecked>)>,
    mut meshes: ResMut<Assets<Mesh>>,
    (server, mesh_mem): (Option<Res<AssetServer>>, Option<Res<crate::meshmem::MeshMem>>),
    mut cache: Local<HashMap<AssetId<Mesh>, Handle<Mesh>>>,
    mut frames: Local<u32>,
) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_OBJECT_MIRROR_FIX").map_or(true, |v| v != "0")) {
        return;
    }
    // rc162-mem: the cache held every reversed copy for the whole session (a strong handle each:
    // its vertex data in both worlds), long after the objects that used it were gone. Once its
    // source mesh is unloaded nothing new can ask for that copy, and parts still drawing it hold
    // their own handle, so the entry goes. `OPENHL_OBJECT_MIRROR_PRUNE=0` = keep every copy.
    *frames += 1;
    if *frames % 600 == 0 && mirror_prune_enabled() {
        cache.retain(|src, _| meshes.contains(*src));
    }
    for (e, gt, mut mesh) in &mut parts {
        if gt.affine().matrix3.determinant() < 0.0 {
            let flipped = match cache.get(&mesh.0.id()) {
                Some(h) => h.clone(),
                None => {
                    // (`meshmem::read`: a pool mesh a tier shares, or a tier's mirrored copy under a
                    // wind proxy, may have been released to the render world.)
                    let src = match server.as_deref() {
                        Some(s) => crate::meshmem::read(&meshes, mesh_mem.as_deref(), s, mesh.0.id()),
                        None => meshes.get(&mesh.0).filter(|m| crate::meshmem::readable(m)).map(std::borrow::Cow::Borrowed),
                    };
                    let Some(m) = src.map(|m| crate::world::tier::flipped_mesh(&m)) else {
                        // Not loaded yet: retry. A render-world-only mesh with nothing behind it
                        // cannot be mirrored: it keeps its winding, and is not asked again.
                        if meshes.get(&mesh.0).is_some() {
                            commands.entity(e).insert(MirrorChecked);
                        }
                        continue;
                    };
                    let h = meshes.add(m);
                    cache.insert(mesh.0.id(), h.clone());
                    h
                }
            };
            mesh.0 = flipped;
        }
        commands.entity(e).insert(MirrorChecked);
    }
}

/// `OPENHL_OBJECT_MIRROR_PRUNE=0`: [`fix_mirrored_parts`] keeps every reversed copy for the session.
fn mirror_prune_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_OBJECT_MIRROR_PRUNE").map_or(true, |v| v.trim() != "0"))
}

#[cfg(test)]
mod mirror_tests {
    use super::*;

    /// A cached glb goes only when nothing else holds it on two passes in a row.
    #[test]
    fn unheld_glbs_are_pruned_on_the_second_pass() {
        let mut meshes = Assets::<Mesh>::default();
        let mut mk = || meshes.add(Mesh::new(bevy::mesh::PrimitiveTopology::TriangleList, bevy::asset::RenderAssetUsages::default()));
        let mut cache: HashMap<String, Handle<Mesh>> = HashMap::new();
        cache.insert("held".into(), mk());
        cache.insert("free".into(), mk());
        cache.insert("back".into(), mk());
        let held = cache["held"].clone();
        let mut idle = std::collections::HashSet::new();
        assert_eq!(prune_unheld(&mut cache, &mut idle), 0, "first pass only notes them");
        assert!(idle.contains("free") && idle.contains("back") && !idle.contains("held"));
        let back = cache["back"].clone(); // a layer took it again in between
        assert_eq!(prune_unheld(&mut cache, &mut idle), 1);
        assert!(cache.contains_key("held") && cache.contains_key("back") && !cache.contains_key("free"));
        drop((held, back));
        assert_eq!(prune_unheld(&mut cache, &mut idle), 0);
        assert_eq!(prune_unheld(&mut cache, &mut idle), 2);
        assert!(cache.is_empty());
    }

    /// The prune system initialises and runs in a World.
    #[test]
    fn prune_glbs_runs_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<ObjectLayers>().add_systems(Last, prune_glbs);
        app.update();
        app.update();
    }

    /// The system's queries initialise in a World (no access conflicts) and a mirrored part gets
    /// a reversed-winding copy while an unmirrored one keeps its mesh.
    #[test]
    fn mirrored_parts_get_flipped_winding() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Mesh>>().add_systems(Update, fix_mirrored_parts);
        let mut m = Mesh::new(bevy::mesh::PrimitiveTopology::TriangleList, bevy::asset::RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        m.insert_indices(bevy::mesh::Indices::U32(vec![0, 1, 2]));
        let h = app.world_mut().resource_mut::<Assets<Mesh>>().add(m);
        let mirrored = app.world_mut().spawn((Mesh3d(h.clone()), GlobalTransform::from(Transform::from_scale(Vec3::new(-1.0, 1.0, 1.0))), ObjectOwned)).id();
        let plain = app.world_mut().spawn((Mesh3d(h.clone()), GlobalTransform::IDENTITY, ObjectOwned)).id();
        app.update();
        let w = app.world();
        assert_eq!(w.get::<Mesh3d>(plain).unwrap().0, h);
        let fh = w.get::<Mesh3d>(mirrored).unwrap().0.clone();
        assert_ne!(fh, h);
        let idx: Vec<usize> = w.resource::<Assets<Mesh>>().get(&fh).unwrap().indices().unwrap().iter().collect();
        assert_eq!(idx, vec![0, 2, 1]);
        assert!(w.get::<MirrorChecked>(mirrored).is_some() && w.get::<MirrorChecked>(plain).is_some());
    }
}
