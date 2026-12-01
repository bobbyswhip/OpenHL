//! Levels (`.umap`) → placed static-mesh instances, lights and player starts
//! in UE world space, the way hlconv's `LevelExport` gathers them:
//!
//! - every non-template export is considered; `StaticMeshComponent`-family
//!   components become instances (ISM/HISM/foliage: `PerInstanceSMData` ×
//!   component transform), light components become lights;
//! - properties follow the archetype/template chain (Blueprint components only
//!   serialise deltas); transforms follow `AttachParent` with `bAbsolute*`;
//! - **placement chains**: HL places castle sublevels at runtime through
//!   `AvaLevelStreamingVolumeSet.LevelPlacementActor`; the set that streams a
//!   level is found in `*_STREAM` / `*_Levels` umaps of its folder (or two
//!   parents, or a streamer hint) and composed upwards;
//! - world mode extras: per-component cull distances, `MaterialInstanceDynamic`
//!   overrides replaced by their parent, instances below the Overland KillZ
//!   dropped, unhandled component classes counted.
//!
//! Class tests mirror CUE4Parse's type registry: a Blueprint class is walked
//! up to its first native class, and only natively known classes count.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::Result;

pub use super::gates::{blocker_gate, is_lighting_card, name_tokens};
use super::math::{D3, DQ, Xf, transform_from_matrix, world_aabb};
use super::staticmesh::{self, StaticMesh};
use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::{ObjRef, Object, PackageHeader};

/// Overland `WorldSettings.KillZ` (UE cm).
pub const KILL_Z: f64 = -124500.0;

#[derive(Clone, Debug)]
pub struct Options {
    /// `hlconv world` behaviour (cull distances, MID overrides, KillZ, unhandled-class counts).
    pub world_mode: bool,
    /// Keep instances whose world AABB comes within this radius (cm) of `origin` (M2 `--radius`).
    pub radius_cm: Option<f64>,
    pub origin: D3,
    pub no_placement: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MeshInfo {
    pub path: String,
    pub origin: D3,
    pub extent: D3,
    pub radius: f64,
    /// Material object names per slot ("" = none).
    pub slot_names: Vec<String>,
    pub slot_refs: Vec<ObjRef>,
    pub body_setup: Option<ObjRef>,
    pub error: Option<String>,
    pub used: bool,
    pub summary: Option<Arc<StaticMesh>>,
}

#[derive(Clone, Debug)]
pub struct Instance {
    /// Mesh package path (key into [`Gathered::meshes`], lowercased).
    pub mesh: String,
    pub source: String,
    pub level: String,
    /// smc | ism | hism | foliage
    pub kind: &'static str,
    pub overrides: Vec<Option<ObjRef>>,
    /// Per-slot override material names (`None` = mesh default), filled by [`Gatherer::finish`].
    pub materials: Vec<Option<String>>,
    pub world: Vec<Xf>,
    pub collision: bool,
    pub comp: ObjRef,
    pub culled: usize,
    pub cull_start: f64,
    pub cull_end: f64,
    /// HL draws this component into dynamic shadow maps: `CastShadow && bCastDynamicShadow`
    /// (docs/design/render-performance.md; most foliage and many small props have it off).
    pub cast_shadow: bool,
    /// HL `SeasonSelectorComponent`s attached to this component (docs/design/M4d-seasons.md):
    /// per season (`fall|winter|spring|summer`), slot materials replacing the placed ones
    /// (`None` = keep), from `<Season>Materials`.
    pub season_overrides: Vec<(String, Vec<Option<ObjRef>>)>,
    /// Per-season material names (filled like `materials`: by [`Gatherer::finish`], re-keyed by the
    /// world exporter).
    pub season_materials: Vec<(String, Vec<Option<String>>)>,
    /// `SeasonMeshes` (season -> mesh package path): when non-empty the component shows only in
    /// the seasons listed (HL swaps the mesh in for those seasons and leaves it empty otherwise).
    pub season_meshes: Vec<(String, String)>,
    /// HL's invisible collision geometry (`bHiddenInGame` / `!bVisible` components whose mesh is a
    /// `…/Collision/…` or `*_COL` asset and that block pawns): kept for collision only, never drawn
    /// (stab-1: Hogsmeade's streets and plaza floors are `SM_HM_Streets_*_COL` while the drawn cobbles
    /// are `NoCollision`; dropping them left holes players fell through).
    pub collision_only: bool,
    /// The owning actor is hidden in game (`AActor::bHidden`: HL's editor locators and blockout
    /// cubes — `LOCATOR_*_Connection` in every vault hallway, `Cube*` in vault rooms): never drawn,
    /// transform kept (the hallway locators are read by the vault seals), collision as UE (`bHidden`
    /// does not turn collision off). `OPENHL_DRAW_HIDDEN_ACTORS=1` (gather time): drawn as before.
    pub actor_hidden: bool,
}

/// `OPENHL_DRAW_HIDDEN_ACTORS=1`: meshes of `bHidden` actors are drawn again (pre-2026-10-15 gather).
pub fn draw_hidden_actors() -> bool {
    std::env::var("OPENHL_DRAW_HIDDEN_ACTORS").is_ok_and(|v| v == "1")
}

/// rc89 (owner: "the bridge makes you fall through to the river below"): HL's level designers build
/// walkable collision out of hidden engine shapes. The HN_AU moon bridge's deck is 19 invisible
/// `/Engine/BasicShapes/Cube` HISM instances (`bVisible = false`, `BlockAll`) under purely visual
/// pieces (`NoCollision`); UE collides with hidden components, so such shapes are kept
/// collision-only like HL's `_COL` meshes ([`Gatherer::hidden_shape_blocker`]).
/// `OPENHL_HIDDEN_SHAPE_COLLISION=0` (gather time): dropped as before.
pub fn hidden_shape_collision() -> bool {
    std::env::var("OPENHL_HIDDEN_SHAPE_COLLISION").map_or(true, |v| v.trim() != "0")
}

/// An `/Engine/BasicShapes/` mesh (cube, plane, cylinder, sphere, cone).
pub fn is_engine_shape(path: &str) -> bool {
    path.to_ascii_lowercase().starts_with("/engine/basicshapes/")
}

/// An invisible mesh asset HL authors as collision (`/Collision/` folder, `_COL` / `Collision` /
/// `Blocker` name token).
pub fn is_collision_mesh_path(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    if l.contains("/collision/") {
        return true;
    }
    let name = l.rsplit('/').next().unwrap_or(&l);
    let name = name.split('.').next().unwrap_or(name);
    name.split(|c: char| c == '_' || c == '-' || c == ' ').any(|t| matches!(t, "col" | "collision" | "collider" | "blocker" | "blockingmesh"))
}

/// HL `ESeasonEnum::Season_Winter` / `Winter` -> `winter`.
pub fn season_name(s: &str) -> Option<&'static str> {
    let s = s.rsplit("::").next().unwrap_or(s).trim_start_matches("Season_").to_ascii_lowercase();
    Some(match s.as_str() {
        "fall" | "autumn" => "fall",
        "winter" => "winter",
        "spring" => "spring",
        "summer" => "summer",
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub struct Light {
    pub ty: &'static str,
    pub source: String,
    pub world: Xf,
    pub color: [f64; 3],
    pub intensity: f64,
    pub radius: f64,
    pub inner: f64,
    pub outer: f64,
    pub shadows: bool,
    pub visible: bool,
    pub units: Option<String>,
    pub temperature: Option<f64>,
    /// HL's light function texture (WB engine property `wLightFunctionTexture`, a `/Game/...`
    /// texture package): the forest spotlights' foliage gobo `T_foliage_gobo_MSK`, lantern grills
    /// on castle point lights. Not a UE light-function material, not an IES profile.
    pub light_function: Option<String>,
    /// UE `bUseInverseSquaredFalloff` (point / spot; default true). False: the light ignores its
    /// units and lights `Intensity x pow(1 - d^2/R^2, LightFalloffExponent)` (RC41 photometric audit
    /// item 6: Cairn_Dungeon_8's fills, Cav_Dungeon_03's VFX spots, exponent 5).
    pub inverse_squared: bool,
    /// UE `LightFalloffExponent` (default 8), used when `inverse_squared` is false.
    pub falloff_exponent: f64,
}

/// A deferred decal (`UDecalComponent`): HL's projected stains, soot, moss, wet sand, plates
/// (docs/design/asset-gaps.md). `world` includes the component scale; the projector box is
/// `size` (UE `DecalSize`, half extents, cm) in that space, projecting along local X.
#[derive(Clone, Debug)]
pub struct Decal {
    pub material: ObjRef,
    pub world: Xf,
    pub size: D3,
    /// UE `FadeScreenSize`: the decal fades out below this screen size (0 = never).
    pub fade_screen: f64,
    pub sort: i32,
    pub source: String,
}

/// A level-placed VFX component (`vfx.json`, research missing-content #1): a `NiagaraComponent`,
/// a Cascade `ParticleSystemComponent`, or a WorldFX preset (`WorldFXPresetComponent` /
/// `WorldFXComponent`: a `DT_WorldFXPreset_*` row naming a Niagara or Cascade system — the
/// forest fireflies, bees, pollen, dust, waterfall mist, bird swarms of the `_VFX` sublevels).
#[derive(Clone, Debug)]
pub struct LevelVfx {
    /// `niagara` | `cascade`.
    pub kind: &'static str,
    /// System package path (`/Game/VFX/...`, no object suffix).
    pub system: String,
    /// Component world transform (UE cm; includes the component scale).
    pub world: Xf,
    /// WorldFX preset `<table name>:<row>` this came from.
    pub preset: Option<String>,
    /// The preset's play rule (`OnlyNight`, `OnlyDay,NoWinter`, `SpringOrSummer`, ...).
    pub rule: Option<String>,
    /// HL's culling distance (m): the preset's `*CullingDistanceMeters`, else the component's
    /// `CachedMaxDrawDistance` / `LDMaxDrawDistance`; 0 = none set.
    pub cull_m: f32,
    /// The preset's Niagara initializers (`User.X` → floats; ints and bools as their bits), or the
    /// Cascade instance parameters ([`cascade_params`]: the preset row's, else the component's).
    pub user: Vec<(String, Vec<f32>)>,
    pub source: String,
    /// The owner actor's class (`NiagaraActor`, `Emitter`, `WorldFXPresetActor`, a Blueprint).
    pub actor_class: String,
    /// Set for one system of an ambient trigger volume ([`VfxVolume`]); `world` is then the
    /// volume's `Box` component transform.
    pub volume: Option<VfxVolume>,
}

/// HL's ambient particle volume (`BP_VFX_Trigger_Volume_C`, read from its cooked graph): while the
/// player (`Biped_Player`) is inside the `Box` (on begin-overlap, or at BeginPlay when already
/// inside), a `BP_VFX_Container` is attached to the player (snapped to the actor location) and
/// adds one NiagaraComponent per `Niagara System` entry (`SetAsset`, `User.SpriteSizeMultiplier`,
/// `User.controlByWeather` = `Use weather system`, `User.Spawnrate` when `Use Spawnrate`,
/// `User.ParticleColor` when `Use ParticleColor`) and one Cascade component per `Particle
/// Systems` entry; every 0.3 s it moves to the player location + velocity x `Offset Amount`
/// (spawned ahead of the player). On end-overlap it detaches, deactivates every system (they
/// finish their particles; HL's fade-outs are ~5 s) and destroys itself once all have finished.
#[derive(Clone, Debug, PartialEq)]
pub struct VfxVolume {
    /// The `Box` component's unscaled half extent (UE cm; the construction script copies `Box Size`).
    pub extent: D3,
    /// `Offset Amount` (s): spawn this far ahead along the player's velocity.
    pub offset_s: f32,
    /// `AudioEvents` (Wwise play events posted at the container while inside).
    pub audio: Vec<String>,
    /// Index of this system in the volume's list.
    pub index: usize,
}

/// The ambient trigger volume Blueprint ([`VfxVolume`]).
pub const VFX_VOLUME_CLASS: &str = "BP_VFX_Trigger_Volume_C";
/// Its CDO's `Box Size` (half extent, cm) and `Offset Amount` (s).
const VFX_VOLUME_DEFAULT_EXTENT: [f64; 3] = [300.0, 300.0, 200.0];
const VFX_VOLUME_DEFAULT_OFFSET: f32 = 1.0;

/// `UWorldFXPresetComponent`'s default preset table (its native CDO's `Preset.DataTable`, left out
/// of every placed component that keeps it).
pub const WORLDFX_DEFAULT_TABLE: &str = "/WorldFX/DT_WorldFXPreset_Defaults";

/// `OPENHL_AMB_VOLUMES=0` leaves HL's ambient trigger volumes ([`VfxVolume`]) out of the
/// export (and the client, `world::levelfx`).
pub fn vfx_volumes_enabled() -> bool {
    !std::env::var("OPENHL_AMB_VOLUMES").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Component classes [`Gatherer::gather_vfx`] captures.
pub const VFX_CLASSES: &[&str] = &["NiagaraComponent", "ParticleSystemComponent", "WorldFXPresetComponent", "WorldFXComponent"];

#[derive(Default, Debug)]
pub struct Gathered {
    /// Lowercased mesh path → info.
    pub meshes: BTreeMap<String, MeshInfo>,
    pub instances: Vec<Instance>,
    pub lights: Vec<Light>,
    pub player_starts: Vec<(String, Xf)>,
    pub skipped: BTreeMap<String, usize>,
    /// Level path → placement chain description.
    pub placement: BTreeMap<String, Vec<String>>,
    /// Level paths gathered (`/Game/...`, no extension).
    pub sources: Vec<String>,
    pub missing: Vec<String>,
    /// Audit mode only ([`Gatherer::audit`], `openhl assets audit`, docs/design/asset-gaps.md):
    /// skip reason → the names behind it (mesh, decal material, skeletal mesh, class) → count.
    pub skipped_names: BTreeMap<String, BTreeMap<String, usize>>,
    /// Deferred decals (world mode).
    pub decals: Vec<Decal>,
    /// HL's invisible player blockers (world mode): [`Blocker`].
    pub blockers: Vec<Blocker>,
    /// Audit mode only: blockers left out as run-time gates ([`blocker_gate`]), with the reason.
    pub gated_blockers: Vec<(Blocker, &'static str)>,
    /// Level-placed VFX ([`Gatherer::gather_vfx`] only; the full gather leaves it empty).
    pub vfx: Vec<LevelVfx>,
}

/// One of HL's invisible player blockers (docs/design/asset-gaps.md, "Viaduct Courtyard lower
/// terrace"): a `BlockingVolume` brush (any subclass), or a `BoxComponent` whose collision blocks
/// pawns (invisible-wall actors). Nothing draws them; UE still sweeps the player capsule against
/// them, and terraces, ledges and parapets with low kerbs rely on them.
#[derive(Clone, Debug)]
pub struct Blocker {
    pub source: String,
    /// The owner actor's class (`BlockingVolume`, a Blueprint class, …).
    pub class: String,
    pub level: String,
    /// The owner actor's name (`Collision_Box_Player_12`, `BlockingVolume_ProfessorWeasley`, …).
    pub actor: String,
    /// The owner actor's `Tags` and the component's `ComponentTags`.
    pub tags: Vec<String>,
    /// Convex pieces, points in UE world space (cm).
    pub hulls: Vec<Vec<D3>>,
}

impl Blocker {
    /// World AABB (UE cm) of every hull point.
    pub fn world_aabb(&self) -> (D3, D3) {
        let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
        for p in self.hulls.iter().flatten() {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        (lo, hi)
    }
}

/// Collision profile → does it block the Pawn channel? `None` = not a profile we know (HL's own).
fn profile_blocks_pawn(profile: &str) -> Option<bool> {
    match profile {
        // HL: `BlockOnlyPawns` (its `Collision_*_Player` invisible walls), `BlockAllOverlapCamera`.
        "BlockAll" | "BlockAllDynamic" | "InvisibleWall" | "InvisibleWallDynamic" | "Pawn" | "PhysicsActor" | "Destructible" | "Vehicle" | "Custom" | "BlockOnlyPawns" | "BlockAllOverlapCamera" => Some(true),
        "NoCollision" | "OverlapAll" | "OverlapAllDynamic" | "IgnoreOnlyPawn" | "OverlapOnlyPawn" | "Trigger" | "UI" | "Spectator" | "CharacterMesh" | "Ragdoll" | "OverlapOnlyPlayer" | "Spell" => Some(false),
        _ => None,
    }
}

/// The 8 corners of a box of half extents `e` centred on the origin.
fn box_corners(e: D3) -> Vec<D3> {
    let mut v = Vec::with_capacity(8);
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            for sz in [-1.0, 1.0] {
                v.push(D3::new(e.x * sx, e.y * sy, e.z * sz));
            }
        }
    }
    v
}

/// A Z-up capsule (`half_height` includes the caps, UE `CapsuleHalfHeight`) as hull points: two
/// rings per hemisphere plus the poles (a sphere when `half_height == radius`).
fn capsule_points(radius: f64, half_height: f64) -> Vec<D3> {
    let cyl = (half_height - radius).max(0.0);
    let mut v = vec![D3::new(0.0, 0.0, cyl + radius), D3::new(0.0, 0.0, -cyl - radius)];
    for (lat, sign) in [(0.0f64, 1.0f64), (45.0, 1.0), (0.0, -1.0), (45.0, -1.0)] {
        let (s, c) = lat.to_radians().sin_cos();
        for k in 0..12 {
            let a = (k as f64 * 30.0).to_radians();
            v.push(D3::new(radius * c * a.cos(), radius * c * a.sin(), sign * (cyl + radius * s)));
        }
    }
    v
}

/// Convex pieces of a body setup's `AggGeom` (box and convex elements), component space (cm).
pub fn agg_hulls(agg: &Properties) -> Vec<Vec<D3>> {
    let mut out = vec![];
    for cv in agg.array("ConvexElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let mut t = cv.strukt("Transform").map_or(Xf::IDENTITY, |t| {
            let q = match t.get("Rotation") {
                Some(Value::Quat(q)) => *q,
                _ => [0.0, 0.0, 0.0, 1.0],
            };
            Xf::from_quat_parts(t.vector("Translation").unwrap_or([0.0; 3]), q, t.vector("Scale3D").unwrap_or([1.0; 3]))
        });
        if t.s.len() < 1e-6 {
            t.s = D3::ONE;
        }
        if t.r.x == 0.0 && t.r.y == 0.0 && t.r.z == 0.0 && t.r.w == 0.0 {
            t.r = DQ::IDENTITY;
        }
        let pts: Vec<D3> = cv.array("VertexData").unwrap_or(&[]).iter().filter_map(Value::as_vector).map(|p| t.apply(D3::from_f32(p))).collect();
        if pts.len() >= 4 {
            out.push(pts);
        }
    }
    for b in agg.array("BoxElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        let f = |k: &str| b.f32(k).unwrap_or(0.0) as f64 * 0.5;
        let c = D3::from_f32(b.vector("Center").unwrap_or([0.0; 3]));
        let r = b.rotator("Rotation").unwrap_or([0.0; 3]);
        let q = DQ::from_rotator(r[0] as f64, r[1] as f64, r[2] as f64);
        out.push(box_corners(D3::new(f("X"), f("Y"), f("Z"))).into_iter().map(|p| q.rotate(p).add(c)).collect());
    }
    out
}

/// A brush component's convex points, component space (cm), every piece flattened (probes).
pub fn brush_points(g: &mut Gatherer, r: ObjRef) -> Vec<D3> {
    g.brush_hulls(r).into_iter().flatten().collect()
}

impl Gathered {
    pub fn skip(&mut self, why: impl Into<String>) {
        *self.skipped.entry(why.into()).or_default() += 1;
    }
    /// Audit bookkeeping: `n` more of `name` behind skip reason `why` (counts are not added to
    /// [`Gathered::skipped`]; callers record the reason separately).
    pub fn note_skip_name(&mut self, why: &str, name: &str, n: usize) {
        *self.skipped_names.entry(why.to_owned()).or_default().entry(name.to_owned()).or_default() += n;
    }
}

// ------------------------------------------------------------------ class registry

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Known {
    Mesh { ism: bool },
    Light(Option<&'static str>),
}

/// Natively known component classes (CUE4Parse's registered C# types) and what they are.
fn known_class(name: &str) -> Option<Known> {
    const ISM: &[&str] = &[
        "InstancedStaticMeshComponent",
        "HierarchicalInstancedStaticMeshComponent",
        "FoliageInstancedStaticMeshComponent",
        "GrassInstancedStaticMeshComponent",
        "HLODInstancedStaticMeshComponent",
        "ChaosVDInstancedStaticMeshComponent",
    ];
    const SMC: &[&str] = &[
        "StaticMeshComponent",
        "SplineMeshComponent",
        "BaseBuildingStaticMeshComponent",
        "ChaosVDStaticMeshComponent",
        "ControlPointMeshComponent",
        "GizmoHandleMeshComponent",
        "InteractiveFoliageComponent",
        "LandscapeMeshProxyComponent",
        "LandscapeNaniteComponent",
        "MaterialEditorMeshComponent",
        "FracturedStaticMeshComponent",
        "FracturedSkinnedMeshComponent",
        "StaticMeshReplicatedComponent",
    ];
    if ISM.contains(&name) {
        return Some(Known::Mesh { ism: true });
    }
    if SMC.contains(&name) {
        return Some(Known::Mesh { ism: false });
    }
    Some(Known::Light(match name {
        "SpotLightComponent" => Some("spot"),
        "PointLightComponent" | "DominantSpotLightComponent" | "DominantDirectionalLightComponent" | "DominantPointLightComponent" | "ParticleLightEnvironmentComponent" => {
            Some("point")
        }
        "DirectionalLightComponent" => Some("directional"),
        "SkyLightComponent" => Some("sky"),
        "LightComponentBase" | "LightComponent" | "LocalLightComponent" | "RectLightComponent" => None,
        _ => return None,
    }))
}

fn is_material_class(native: &str) -> bool {
    native == "Material" || native.starts_with("MaterialInstance") || native == "LandscapeMaterialInstanceConstant"
}

/// HL's map from a conjurable object (`TransfigurationObjects.Item*`, a placeholder's `ObjectID`) to
/// the Blueprint it spawns (`m_actorClass`).
pub const TRANSFIG_ASSET_MAP: &str = "/Game/DbAssetMaps/DT_DbAssetMap_TransfigurationObjectDefinition";

/// The Room of Requirement's levels, where HL builds the Room from `TransfigurationPlaceholder`s.
pub fn is_ror_level(level_path: &str) -> bool {
    level_path.to_ascii_lowercase().starts_with("/game/environment/sanctuary/")
}

/// One HL `TransfigurationPlaceholder` (ror-shell): where HL conjures a piece of the Room at run time
/// (`ObjectID`, HL's default style), in UE world space.
#[derive(Clone, Debug, PartialEq)]
pub struct TransfigPlaceholder {
    /// Level leaf name.
    pub level: String,
    pub actor: String,
    /// `ObjectCategory` (`Sanc_FloorHub`).
    pub category: String,
    /// `ObjectID` (`Sanc_FloorHub_Potnr`); empty = nothing until an unlock.
    pub object_id: String,
    /// `ExpansionID`: the unlock that turns it into `ExpandedObjectCategory`; empty = none.
    pub expansion: String,
    pub world: Xf,
}

fn selected_data(s: Option<Properties>) -> String {
    s.and_then(|s| s.get("SelectedData").and_then(|v| v.as_str().or_else(|| v.as_name())).map(str::to_owned)).filter(|s| s != "None").unwrap_or_default()
}

/// Every `TransfigurationPlaceholder` of `levels` (package paths), placed like the levels.
pub fn transfig_placeholders(p: &Provider, levels: &[String]) -> Vec<TransfigPlaceholder> {
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    let mut out = vec![];
    for l in levels {
        let Ok(h) = p.header_by_path(l.trim_end_matches(".umap")) else { continue };
        let placement = g.resolve_placement(&h.path, 0);
        let leaf = h.path.rsplit('/').next().unwrap_or(&h.path).to_owned();
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX || p.class_name(&h, i) != "TransfigurationPlaceholder" {
                continue;
            }
            if let Some(mut ph) = g.placeholder(ObjRef::Export { pkg: h.id, index: i as u32 }, placement) {
                ph.level = leaf.clone();
                out.push(ph);
            }
        }
    }
    out
}

// ------------------------------------------------------------------ gatherer

pub struct Gatherer<'p> {
    pub p: &'p Provider,
    pub opts: Options,
    pub out: Gathered,
    objs: HashMap<ObjRef, Option<Arc<Object>>>,
    comp_xf: HashMap<ObjRef, Xf>,
    placement_cache: HashMap<String, Xf>,
    maps_by_folder: Option<HashMap<String, Vec<String>>>,
    /// Level path (lowercased) → the umap whose volume set streams it.
    pub streamer_hints: HashMap<String, String>,
    default_body_by_mesh: HashMap<String, Option<Properties>>,
    /// Mesh path (lowercased) → local render-bounds extent (UE space), for spline-mesh
    /// forward-axis stretch; memoised like `default_body_by_mesh` (`decode_summary` is cheap
    /// but still a header + bounds read best not repeated per instance).
    mesh_extent_by_path: HashMap<String, Option<D3>>,
    /// Component -> the `SeasonSelectorComponent`s attached to it.
    selectors: HashMap<ObjRef, Vec<ObjRef>>,
    /// Asset-gap audit (`openhl assets audit`): record the names behind skip reasons in
    /// [`Gathered::skipped_names`] (costs extra property reads; off for exports).
    pub audit: bool,
    /// WorldFX preset tables read so far (package path → rows), for [`Gatherer::gather_vfx`].
    vfx_tables: HashMap<String, Vec<(String, Properties)>>,
}

impl<'p> Gatherer<'p> {
    pub fn new(p: &'p Provider, opts: Options) -> Self {
        Gatherer {
            p,
            opts,
            out: Gathered::default(),
            objs: HashMap::new(),
            comp_xf: HashMap::new(),
            placement_cache: HashMap::new(),
            maps_by_folder: None,
            streamer_hints: HashMap::new(),
            default_body_by_mesh: HashMap::new(),
            mesh_extent_by_path: HashMap::new(),
            selectors: HashMap::new(),
            audit: false,
            vfx_tables: HashMap::new(),
        }
    }

    /// Audit: the name behind a skipped component (`prop` = an object property naming the
    /// asset, e.g. `DecalMaterial`, `SkeletalMesh`, `ChildActorClass`), else its owner's class.
    fn audit_name(&mut self, r: ObjRef, prop: Option<&str>) -> String {
        if let Some(prop) = prop
            && let Some(o) = self.prop_obj(r, prop).filter(|o| *o != ObjRef::Null)
            && let Some(n) = self.p.obj_name(o)
        {
            return n;
        }
        match self.p.outer_of(r) {
            ObjRef::Export { pkg, index } => self.p.header(pkg).map(|h| self.p.class_name(&h, index as usize)).unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// Adds instances that come from data rather than a level (e.g. HL's far-foliage
    /// placements): `mesh_path` placed at each world transform, no collision. Decoded and
    /// culled like gathered instances by [`Gatherer::finish`].
    pub fn add_instances(&mut self, mesh_path: &str, source: &str, world: Vec<Xf>) {
        let key = mesh_path.to_ascii_lowercase();
        self.out.meshes.entry(key.clone()).or_insert_with(|| MeshInfo { path: mesh_path.to_owned(), ..Default::default() });
        self.out.instances.push(Instance {
            mesh: key,
            source: source.to_owned(),
            level: source.to_owned(),
            kind: "foliage",
            overrides: vec![],
            materials: vec![],
            world,
            collision: false,
            comp: ObjRef::Null,
            culled: 0,
            cull_start: 0.0,
            cull_end: 0.0,
            // Data placements (HL's far foliage) keep the client's own shadow rules.
            cast_shadow: true,
            season_overrides: vec![],
            season_materials: vec![],
            season_meshes: vec![],
            collision_only: false,
            actor_hidden: false,
        });
    }

    /// Fixes the world transform of a level (e.g. one placement of an instanced level such as
    /// Hogsmeade's generic houses, streamed several times by different sets).
    pub fn set_placement(&mut self, level_path: &str, x: Xf) {
        self.placement_cache.insert(level_path.to_ascii_lowercase(), x);
    }

    pub fn obj(&mut self, r: ObjRef) -> Option<Arc<Object>> {
        if !matches!(r, ObjRef::Export { .. }) {
            return None;
        }
        if let Some(o) = self.objs.get(&r) {
            return o.clone();
        }
        let o = Object::load_ref(self.p, r).ok().map(Arc::new);
        self.objs.insert(r, o.clone());
        o
    }

    /// The object and its archetypes (at most 6).
    pub fn chain(&mut self, r: ObjRef) -> Vec<Arc<Object>> {
        let mut out = vec![];
        let mut cur = r;
        for _ in 0..6 {
            let Some(o) = self.obj(cur) else { break };
            let t = o.template(self.p);
            out.push(o);
            if t == ObjRef::Null || t == cur {
                break;
            }
            cur = t;
        }
        out
    }

    /// First value along the template chain that `f` accepts (per-object: first property by name).
    pub fn prop<T>(&mut self, r: ObjRef, name: &str, f: impl Fn(&Object, &Value) -> Option<T>) -> Option<T> {
        for o in self.chain(r) {
            if let Some(v) = o.props.get(name)
                && let Some(x) = f(&o, v)
            {
                return Some(x);
            }
        }
        None
    }
    pub fn prop_bool(&mut self, r: ObjRef, name: &str) -> Option<bool> {
        self.prop(r, name, |_, v| v.as_bool())
    }
    pub fn prop_f32(&mut self, r: ObjRef, name: &str) -> Option<f32> {
        self.prop(r, name, |_, v| v.as_f32())
    }
    pub fn prop_i32(&mut self, r: ObjRef, name: &str) -> Option<i32> {
        self.prop(r, name, |_, v| v.as_i32())
    }
    pub fn prop_obj(&mut self, r: ObjRef, name: &str) -> Option<ObjRef> {
        let p = self.p;
        self.prop(r, name, |o, v| v.as_object().map(|i| o.resolve(p, i)))
    }
    pub fn prop_soft(&mut self, r: ObjRef, name: &str) -> Option<String> {
        self.prop(r, name, |_, v| v.as_soft().map(str::to_owned))
    }
    pub fn prop_soft_array(&mut self, r: ObjRef, name: &str) -> Option<Vec<String>> {
        self.prop(r, name, |_, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_soft().map(str::to_owned)).collect()))
    }
    pub fn prop_struct(&mut self, r: ObjRef, name: &str) -> Option<Properties> {
        self.prop(r, name, |_, v| v.as_struct().cloned())
    }
    /// A `TArray<FName>` property (`Tags`, `ComponentTags`); empty when unset.
    pub fn name_list(&mut self, r: ObjRef, name: &str) -> Vec<String> {
        self.prop(r, name, |_, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_name().map(str::to_owned)).collect::<Vec<_>>())).unwrap_or_default()
    }

    pub fn class_chain(&self, r: ObjRef) -> Vec<String> {
        match r {
            ObjRef::Export { pkg, index } => match self.p.header(pkg) {
                Ok(h) => self.p.class_chain(&h, index as usize),
                Err(_) => vec![],
            },
            _ => vec![],
        }
    }
    pub fn export_type(&self, r: ObjRef) -> String {
        self.class_chain(r).first().cloned().unwrap_or_default()
    }

    // ------------------------------------------------------------------ transforms

    /// A native constructor's relative rotation for a component that serialises none
    /// (`gates::door_native_rotator`: ADoor's leaf and frame).
    pub fn native_rotation(&mut self, comp: ObjRef) -> Option<[f32; 3]> {
        let ObjRef::Export { pkg, index } = comp else { return None };
        let name = self.p.header(pkg).ok()?.exports.get(index as usize)?.name.clone();
        if !matches!(name.as_str(), "DoorMesh" | "FrameMesh") {
            return None;
        }
        let chain = self.class_chain(self.p.outer_of(comp));
        super::gates::door_native_rotator(&chain, &name)
    }

    fn relative_xf(&mut self, comp: ObjRef) -> Xf {
        let loc = self.prop(comp, "RelativeLocation", |_, v| v.as_vector());
        let rot = self.prop(comp, "RelativeRotation", |_, v| v.as_rotator()).or_else(|| self.native_rotation(comp));
        let scl = self.prop(comp, "RelativeScale3D", |_, v| v.as_vector());
        Xf::from_parts(loc, rot, scl)
    }

    /// Component transform in its level's space, following `AttachParent`.
    pub fn component_level_xf(&mut self, comp: ObjRef, depth: u32) -> Xf {
        if let Some(x) = self.comp_xf.get(&comp) {
            return *x;
        }
        let rel = self.relative_xf(comp);
        let mut result = rel;
        if depth < 32
            && let Some(parent) = self.prop_obj(comp, "AttachParent")
            && matches!(parent, ObjRef::Export { .. })
            && parent != comp
            && self.obj(parent).is_some()
        {
            let pw = self.component_level_xf(parent, depth + 1);
            let abs_loc = self.prop_bool(comp, "bAbsoluteLocation").unwrap_or(false);
            let abs_rot = self.prop_bool(comp, "bAbsoluteRotation").unwrap_or(false);
            let abs_scale = self.prop_bool(comp, "bAbsoluteScale").unwrap_or(false);
            result = Xf::compose(rel, pw);
            if abs_loc || abs_rot || abs_scale {
                result = Xf {
                    t: if abs_loc { rel.t } else { result.t },
                    r: if abs_rot { rel.r } else { result.r },
                    s: if abs_scale { rel.s } else { result.s },
                };
            }
        }
        self.comp_xf.insert(comp, result);
        result
    }

    // ------------------------------------------------------------------ placement

    fn maps_in(&mut self, folder: &str) -> Vec<String> {
        let idx = self.maps_by_folder.get_or_insert_with(|| {
            let mut m: HashMap<String, Vec<String>> = HashMap::new();
            for (_, path, is_map) in self.p.packages() {
                if is_map && let Some(i) = path.rfind('/') {
                    m.entry(path[..i].to_ascii_lowercase()).or_default().push(path.to_owned());
                }
            }
            for v in m.values_mut() {
                v.sort_by_key(|a| a.to_ascii_lowercase());
            }
            m
        });
        idx.get(&folder.to_ascii_lowercase()).cloned().unwrap_or_default()
    }

    fn candidate_streamers(&mut self, level_path: &str) -> Vec<String> {
        let mut out = vec![];
        if let Some(h) = self.streamer_hints.get(&level_path.to_ascii_lowercase()) {
            out.push(h.clone());
        }
        let Some(i) = level_path.rfind('/') else { return out };
        let mut dir = level_path[..i].to_owned();
        let self_name = &level_path[i + 1..];
        for _ in 0..3 {
            if dir.matches('/').count() < 2 {
                break;
            }
            for m in self.maps_in(&dir) {
                let n = m.rsplit('/').next().unwrap_or("");
                if !n.eq_ignore_ascii_case(self_name) && (n.to_ascii_lowercase().contains("stream") || n.to_ascii_lowercase().ends_with("_levels")) {
                    out.push(m);
                }
            }
            match dir.rfind('/') {
                Some(j) => dir.truncate(j),
                None => break,
            }
        }
        out
    }

    /// World transform HL applies to a streamed level (identity when none is found).
    pub fn resolve_placement(&mut self, level_path: &str, depth: u32) -> Xf {
        let key = level_path.to_ascii_lowercase();
        if let Some(x) = self.placement_cache.get(&key) {
            return *x;
        }
        self.placement_cache.insert(key.clone(), Xf::IDENTITY); // cycle guard
        let mut chain = vec![];
        let mut result = Xf::IDENTITY;
        if depth < 8 {
            for streamer in self.candidate_streamers(level_path) {
                let Some((local, how)) = self.find_placement(&streamer, level_path) else { continue };
                let parent = self.resolve_placement(&streamer, depth + 1);
                result = Xf::compose(local, parent);
                chain.push(format!(
                    "{how} in {streamer}: t=({:.1},{:.1},{:.1}) yaw={:.4}",
                    local.t.x,
                    local.t.y,
                    local.t.z,
                    local.r.yaw_deg()
                ));
                if let Some(up) = self.out.placement.get(&streamer.to_ascii_lowercase()) {
                    chain.extend(up.iter().cloned());
                }
                break;
            }
        }
        self.placement_cache.insert(key.clone(), result);
        self.out.placement.insert(key, chain);
        result
    }

    fn find_placement(&mut self, streamer: &str, level_path: &str) -> Option<(Xf, String)> {
        let h = self.p.header_by_path(streamer).ok()?;
        let matches = |p: &str| p.split('.').next().unwrap_or("").eq_ignore_ascii_case(level_path);
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let ty = self.p.class_name(&h, i);
            if ty.ends_with("VolumeSet") {
                if self.obj(r).is_none() {
                    continue;
                }
                let mut hit = self.prop_soft(r, "LevelToStream").is_some_and(|p| matches(&p));
                for list in ["DependentLevelsToStream", "DependentFallLevelsToStream", "DependentWinterLevelsToStream", "DependentSpringLevelsToStream", "DependentSummerLevelsToStream"] {
                    if !hit && let Some(a) = self.prop_soft_array(r, list) {
                        hit = a.iter().any(|p| matches(p));
                    }
                }
                for lod in ["LevelLodToStream0", "LevelLodToStream1"] {
                    if !hit && let Some(p) = self.prop_soft(r, lod) {
                        hit = matches(&p);
                    }
                }
                if !hit {
                    continue;
                }
                let mut how = format!("{ty} {}", e.name);
                let actor = self.prop_obj(r, "LevelPlacementActor").filter(|a| matches!(a, ObjRef::Export { .. }));
                let actor_obj = actor.and_then(|a| self.obj(a));
                let root = actor.and_then(|a| self.prop_obj(a, "RootComponent")).filter(|r| matches!(r, ObjRef::Export { .. }));
                let local = match root {
                    Some(rc) if self.obj(rc).is_some() => self.component_level_xf(rc, 0),
                    _ => Xf::IDENTITY,
                };
                match actor_obj {
                    Some(a) => how += &format!(" placed by {}", a.name()),
                    None => how += " (no placement actor)",
                }
                return Some((local, how));
            }
            if ty.starts_with("LevelStreaming") {
                if self.obj(r).is_none() {
                    continue;
                }
                if self.prop_soft(r, "WorldAsset").is_some_and(|p| matches(&p)) {
                    let how = format!("{ty} {}", e.name);
                    let local = self.prop_struct(r, "LevelTransform").map_or(Xf::IDENTITY, |t| {
                        let q = t.get("Rotation").and_then(|v| if let Value::Quat(q) = v { Some(*q) } else { None }).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                        Xf::from_quat_parts(t.vector("Translation").unwrap_or([0.0; 3]), q, t.vector("Scale3D").unwrap_or([1.0; 3]))
                    });
                    return Some((local, how));
                }
            }
        }
        None
    }

    // ------------------------------------------------------------------ gather

    /// Reads one umap. Returns its level path, or `None` (recorded in `missing`) when unreadable.
    pub fn gather(&mut self, umap: &str) -> Option<String> {
        let h = match self.p.header_by_path(umap) {
            Ok(h) => h,
            Err(e) => {
                self.out.missing.push(format!("{umap}: {e:#}"));
                return None;
            }
        };
        let level_path = h.path.clone();
        let placement = if self.opts.no_placement { Xf::IDENTITY } else { self.resolve_placement(&level_path, 0) };
        self.gather_level(&h, &level_path, placement);
        self.out.sources.push(level_path.clone());
        Some(level_path)
    }

    fn gather_level(&mut self, h: &Arc<PackageHeader>, level_path: &str, placement: Xf) {
        let level_name = level_path.rsplit('/').next().unwrap_or(level_path).to_owned();
        // Season selectors first: a mesh component reads the ones attached to it.
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX || self.p.class_name(h, i) != "SeasonSelectorComponent" {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            if let Some(parent) = self.prop_obj(r, "AttachParent").filter(|x| matches!(x, ObjRef::Export { .. })) {
                self.selectors.entry(parent).or_default().push(r);
            }
        }
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let actor = self.p.resolve(h, e.outer);
            let actor_name = self.p.obj_name(actor).unwrap_or_else(|| "?".into());
            if matches!(actor, ObjRef::Export { .. }) && self.export_type(actor) == "LODActor" {
                self.out.skip("hlod_lodactor");
                continue;
            }
            let chain = self.p.class_chain(h, i);
            let export_type = chain.first().cloned().unwrap_or_default();
            let known = chain.iter().find_map(|c| known_class(c));
            let source = format!("{level_name}:{actor_name}.{}", e.name);
            match known {
                Some(Known::Mesh { ism }) => {
                    if self.obj(r).is_none() {
                        continue; // unreadable export
                    }
                    self.gather_mesh_component(r, &export_type, ism, source, &level_name, placement);
                }
                Some(Known::Light(ty)) => {
                    if self.obj(r).is_none() {
                        continue;
                    }
                    let Some(ty) = ty else {
                        self.out.skip(format!("light_{export_type}"));
                        continue;
                    };
                    let world = Xf::compose(self.component_level_xf(r, 0), placement);
                    self.gather_light(r, ty, world, source);
                }
                None => {
                    if export_type == "PlayerStart" {
                        if self.obj(r).is_none() {
                            continue;
                        }
                        if let Some(root) = self.prop_obj(r, "RootComponent").filter(|x| matches!(x, ObjRef::Export { .. }))
                            && self.obj(root).is_some()
                        {
                            let w = Xf::compose(self.component_level_xf(root, 0), placement);
                            self.out.player_starts.push((format!("{level_name}:{}", e.name), w));
                        }
                    } else if export_type == "DecalComponent" {
                        if self.opts.world_mode && self.obj(r).is_some() {
                            self.gather_decal(r, source, placement);
                        } else {
                            self.out.skip("decal_component");
                        }
                    } else if self.opts.world_mode && export_type == "CableComponent" {
                        if self.obj(r).is_some() {
                            self.gather_cable(r, actor, source, &level_name, placement);
                        }
                    } else if self.opts.world_mode && export_type == "TransfigurationPlaceholder" && is_ror_level(level_path) && crate::worldindex::ror_shell_enabled() {
                        self.gather_placeholder(r, &source, &level_name, placement);
                    } else if self.opts.world_mode && chain.iter().any(|c| c == "ChildActorComponent") {
                        // A child actor saved in the level is gathered like any other actor; one
                        // spawned only at run time (no `ChildActor` export here) is instantiated from
                        // its Blueprint's construction script (docs/design/asset-gaps.md).
                        if self.obj(r).is_some() && self.prop_obj(r, "ChildActor").is_none_or(|c| !matches!(c, ObjRef::Export { .. })) {
                            let world = Xf::compose(self.component_level_xf(r, 0), placement);
                            let before = self.out.instances.len();
                            if let Some(class) = self.prop_obj(r, "ChildActorClass").filter(|c| matches!(c, ObjRef::Export { .. })) {
                                self.instantiate_class(class, world, &source, &level_name, 0);
                            }
                            let why = if self.out.instances.len() > before { "child_actor_instantiated" } else { "child_actor_nothing_visual" };
                            self.out.skip(why);
                            if self.audit {
                                let n = self.audit_name(r, Some("ChildActorClass"));
                                self.out.note_skip_name(why, &n, 1);
                            }
                        }
                    } else if self.opts.world_mode && chain.iter().any(|c| matches!(c.as_str(), "BrushComponent" | "BoxComponent" | "CapsuleComponent" | "SphereComponent")) {
                        // HL's invisible player blockers (BlockingVolumes, invisible-wall boxes).
                        self.gather_blocker(r, actor, &chain, source, &level_name, placement);
                    } else if self.opts.world_mode && export_type.ends_with("Component") {
                        const IGNORED: &[&str] = &[
                            "SceneComponent",
                            "BoxComponent",
                            "SphereComponent",
                            "CapsuleComponent",
                            "BillboardComponent",
                            "ArrowComponent",
                            "BrushComponent",
                            "DrawFrustumComponent",
                            "TextRenderComponent",
                            "SplineComponent",
                            "ChildActorComponent",
                        ];
                        if !IGNORED.contains(&export_type.as_str()) {
                            self.out.skip(format!("component:{export_type}"));
                            if self.audit && self.obj(r).is_some() {
                                let prop = (export_type.contains("SkeletalMesh") || export_type == "PoseableMeshComponent").then_some("SkeletalMesh");
                                let n = self.audit_name(r, prop);
                                self.out.note_skip_name(&format!("component:{export_type}"), &n, 1);
                            }
                        } else if self.audit && export_type == "TextRenderComponent" {
                            self.out.skip("text_render_component");
                            let n = self.audit_name(r, None);
                            self.out.note_skip_name("text_render_component", &n, 1);
                        }
                    }
                }
            }
        }
        if self.opts.world_mode {
            let n = self.out.instances.iter().filter(|i| i.level == level_name && i.kind == "foliage" && i.cull_end <= 0.0).count();
            if n > 0 {
                // hlconv falls back to FoliageType.CullDistance via InstancedFoliageActor.FoliageInfos (native).
                *self.out.skipped.entry("foliage_cull_fallback_not_implemented".into()).or_default() += n;
            }
        }
    }

    /// A `TransfigurationPlaceholder` actor: its object and world transform (its root component's).
    pub fn placeholder(&mut self, actor: ObjRef, placement: Xf) -> Option<TransfigPlaceholder> {
        self.obj(actor)?;
        let root = self.prop_obj(actor, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }))?;
        self.obj(root)?;
        let world = Xf::compose(self.component_level_xf(root, 0), placement);
        Some(TransfigPlaceholder {
            level: String::new(),
            actor: self.p.obj_name(actor).unwrap_or_default(),
            category: selected_data(self.prop_struct(actor, "ObjectCategory")),
            object_id: selected_data(self.prop_struct(actor, "ObjectID")),
            expansion: selected_data(self.prop_struct(actor, "ExpansionID")),
            world,
        })
    }

    /// The Blueprint class HL spawns for conjurable object `item` ([`TRANSFIG_ASSET_MAP`]).
    pub fn transfig_class(&self, item: &str) -> Option<ObjRef> {
        static MAP: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
        let m = MAP.get_or_init(|| {
            super::datatable::rows(self.p, TRANSFIG_ASSET_MAP)
                .map(|rows| rows.into_iter().filter_map(|(k, pr)| pr.soft("m_actorClass").map(|s| (k.to_ascii_lowercase(), s.to_owned()))).collect())
                .unwrap_or_default()
        });
        let soft = m.get(&item.to_ascii_lowercase())?;
        let (pkg, class) = soft.split_once('.')?;
        let h = self.p.header_by_path(pkg).ok()?;
        (0..h.exports.len()).find(|&i| h.exports[i].name.eq_ignore_ascii_case(class)).map(|i| ObjRef::Export { pkg: h.id, index: i as u32 })
    }

    /// ror-shell: HL builds the revealed Room from its placeholders at run time. Each one's Blueprint
    /// construction script (default style) is gathered for collision only: each Room draws its own
    /// style (client `ror::shell`), and the styles share their architecture.
    fn gather_placeholder(&mut self, actor: ObjRef, source: &str, level: &str, placement: Xf) {
        let Some(ph) = self.placeholder(actor, placement) else { return };
        if ph.object_id.is_empty() {
            self.out.skip("transfig_placeholder_empty");
            return;
        }
        let Some(class) = self.transfig_class(&ph.object_id) else {
            self.out.skip("transfig_placeholder_no_blueprint");
            return;
        };
        let before = self.out.instances.len();
        self.instantiate_class(class, ph.world, source, level, 0);
        for i in &mut self.out.instances[before..] {
            i.collision_only = true;
        }
        self.out.skip("transfig_placeholder_collision");
    }

    /// A Blueprint class's construction-script components placed at `world` (a run-time child
    /// actor): every `SimpleConstructionScript` along the class chain (parents first), node by
    /// node with the templates' relative transforms; mesh templates are gathered like level
    /// components, nested child actors recurse (depth ≤ 3).
    fn instantiate_class(&mut self, class: ObjRef, world: Xf, source: &str, level: &str, depth: u32) {
        if depth > 3 {
            return;
        }
        // Class chain, most derived first (BlueprintGeneratedClass exports).
        let mut classes = vec![];
        let mut cur = class;
        for _ in 0..8 {
            let ObjRef::Export { pkg, index } = cur else { break };
            let Ok(h) = self.p.header(pkg) else { break };
            let Some(e) = h.exports.get(index as usize) else { break };
            classes.push(cur);
            cur = self.p.resolve(&h, e.super_);
        }
        for c in classes.into_iter().rev() {
            let ObjRef::Export { pkg, index } = c else { continue };
            let Ok(h) = self.p.header(pkg) else { continue };
            let scs = (0..h.exports.len()).find(|&i| h.exports[i].outer == index as u64 && self.p.class_name(&h, i) == "SimpleConstructionScript");
            let Some(scs) = scs else { continue };
            let scs = ObjRef::Export { pkg, index: scs as u32 };
            let roots = self.prop(scs, "RootNodes", |o, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_object().map(|i| o.resolve(self.p, i))).collect::<Vec<_>>())).unwrap_or_default();
            for n in roots {
                self.instantiate_node(n, world, source, level, depth, 0);
            }
        }
    }

    fn instantiate_node(&mut self, node: ObjRef, parent: Xf, source: &str, level: &str, depth: u32, node_depth: u32) {
        if node_depth > 16 || self.obj(node).is_none() {
            return;
        }
        let Some(t) = self.prop_obj(node, "ComponentTemplate").filter(|t| matches!(t, ObjRef::Export { .. })) else { return };
        if self.obj(t).is_none() {
            return;
        }
        // UE spawns the actor's root component at the spawn transform (its template's relative
        // transform is overwritten); every other node is relative to its parent node.
        let local = if node_depth == 0 { Xf::IDENTITY } else { self.relative_xf(t) };
        let here = Xf::compose(local, parent);
        let chain = self.class_chain(t);
        let export_type = chain.first().cloned().unwrap_or_default();
        let name = self.p.obj_name(t).unwrap_or_default();
        match chain.iter().find_map(|c| known_class(c)) {
            Some(Known::Mesh { ism }) => {
                // Templates are shared by every instance of the class: their transform within the
                // actor is `local` (no AttachParent among templates), `parent` places it.
                self.comp_xf.insert(t, local);
                self.gather_mesh_component(t, &export_type, ism, format!("{source}>{name}"), level, parent);
            }
            _ if chain.iter().any(|c| c == "ChildActorComponent") => {
                if let Some(class) = self.prop_obj(t, "ChildActorClass").filter(|c| matches!(c, ObjRef::Export { .. })) {
                    self.instantiate_class(class, here, source, level, depth + 1);
                }
            }
            _ => {}
        }
        let kids = self.prop(node, "ChildNodes", |o, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_object().map(|i| o.resolve(self.p, i))).collect::<Vec<_>>())).unwrap_or_default();
        for k in kids {
            self.instantiate_node(k, here, source, level, depth, node_depth + 1);
        }
    }

    /// One `UCableComponent` at rest ([`super::cablemesh`]): start = the component, end =
    /// `EndLocation` in the `AttachEndTo` component's space (this one's when unset).
    fn gather_cable(&mut self, r: ObjRef, actor: ObjRef, source: String, level: &str, placement: Xf) {
        if self.prop_bool(r, "bHiddenInGame").unwrap_or(false) || !self.prop_bool(r, "bVisible").unwrap_or(true) {
            self.out.skip("hidden_in_game");
            return;
        }
        let start = Xf::compose(self.component_level_xf(r, 0), placement);
        let end_local = self.prop(r, "EndLocation", |_, v| v.as_vector()).map_or(D3::new(100.0, 0.0, 0.0), D3::from_f32);
        // AttachEndTo: { OtherActor, ComponentProperty }; a named component of that actor (this
        // actor when unset), else its root; no target = this component.
        let mut end_frame = start;
        if self.prop_bool(r, "bAttachEnd").unwrap_or(true)
            && let Some(att) = self.prop_struct(r, "AttachEndTo")
        {
            let other = att.object("OtherActor").map(|i| self.obj(r).map_or(ObjRef::Null, |o| o.resolve(self.p, i))).filter(|o| matches!(o, ObjRef::Export { .. }));
            let owner = other.unwrap_or(actor);
            let comp_name = att.name("ComponentProperty").filter(|n| !n.is_empty() && *n != "None").map(str::to_owned);
            let target = match (&comp_name, owner) {
                (Some(n), ObjRef::Export { pkg, index }) => self.p.header(pkg).ok().and_then(|h| {
                    (0..h.exports.len()).find(|&i| h.exports[i].outer == index as u64 && h.exports[i].name.eq_ignore_ascii_case(n)).map(|i| ObjRef::Export { pkg, index: i as u32 })
                }),
                (None, o @ ObjRef::Export { .. }) if other.is_some() => self.prop_obj(o, "RootComponent"),
                _ => None,
            };
            if let Some(t) = target.filter(|t| matches!(t, ObjRef::Export { .. }) && self.obj(*t).is_some()) {
                end_frame = Xf::compose(self.component_level_xf(t, 0), placement);
            }
        }
        let end = end_frame.apply(end_local);
        let mat = self
            .prop(r, "OverrideMaterials", |o, v| v.as_array().and_then(|a| a.first().and_then(|x| x.as_object()).map(|i| o.resolve(self.p, i))))
            .filter(|m| matches!(m, ObjRef::Export { .. }));
        let Some(mat_path) = mat.and_then(|m| Some(format!("{}.{}", self.p.obj_package_path(m)?, self.p.obj_name(m)?))) else {
            self.out.skip("cable_no_material");
            return;
        };
        let d = end.sub(start.t);
        let c = super::cablemesh::CableParams {
            end: [d.x, d.y, d.z],
            length: self.prop_f32(r, "CableLength").unwrap_or(100.0) as f64,
            width: self.prop_f32(r, "CableWidth").unwrap_or(10.0) as f64,
            sides: self.prop_i32(r, "NumSides").unwrap_or(4).max(3) as u32,
            segments: self.prop_i32(r, "NumSegments").unwrap_or(10).max(2) as u32,
            tile: self.prop_f32(r, "TileMaterial").unwrap_or(1.0) as f64,
            material: mat_path,
        };
        let path = c.path();
        let key = path.to_ascii_lowercase();
        self.out.meshes.entry(key.clone()).or_insert_with(|| MeshInfo { path: path.clone(), ..Default::default() });
        self.out.skip("cable_exported");
        self.out.instances.push(Instance {
            mesh: key,
            source,
            level: level.to_owned(),
            kind: "smc",
            overrides: vec![],
            materials: vec![],
            world: vec![Xf { t: start.t, r: crate::decode::math::DQ::IDENTITY, s: D3::ONE }],
            collision: false,
            comp: r,
            culled: 0,
            cull_start: 0.0,
            cull_end: 0.0,
            cast_shadow: true,
            season_overrides: vec![],
            season_materials: vec![],
            season_meshes: vec![],
            collision_only: false,
            actor_hidden: false,
        });
    }

    /// One `UDecalComponent` (world mode): hidden ones and ones without a material are skipped.
    fn gather_decal(&mut self, r: ObjRef, source: String, placement: Xf) {
        if self.prop_bool(r, "bHiddenInGame").unwrap_or(false) || !self.prop_bool(r, "bVisible").unwrap_or(true) {
            self.out.skip("decal_hidden");
            return;
        }
        let material = self.prop_obj(r, "DecalMaterial").filter(|m| matches!(m, ObjRef::Export { .. }) && self.class_chain(*m).last().is_some_and(|n| is_material_class(n)));
        let Some(material) = material else {
            self.out.skip("decal_no_material");
            return;
        };
        let size = self.prop(r, "DecalSize", |_, v| v.as_vector()).map_or(D3::new(128.0, 256.0, 256.0), D3::from_f32);
        let world = Xf::compose(self.component_level_xf(r, 0), placement);
        let fade_screen = self.prop_f32(r, "FadeScreenSize").unwrap_or(0.01) as f64;
        let sort = self.prop_i32(r, "SortOrder").unwrap_or(0);
        if self.audit {
            let n = self.p.obj_name(material).unwrap_or_default();
            self.out.note_skip_name("decal_projected", &n, 1);
        }
        self.out.skip("decal_projected");
        self.out.decals.push(Decal { material, world, size, fade_screen, sort, source });
    }

    // ------------------------------------------------------------------ level VFX

    /// Level-placed VFX only (the `vfx.json` side layer, research missing-content #1): the
    /// umap's Niagara / Cascade / WorldFX components ([`VFX_CLASSES`]) into [`Gathered::vfx`],
    /// placed as [`Gatherer::gather`] places the level. Reads nothing else, so a tier's VFX
    /// layer is (re)made without regathering its meshes. Returns how many were captured.
    pub fn gather_vfx(&mut self, umap: &str) -> usize {
        let h = match self.p.header_by_path(umap) {
            Ok(h) => h,
            Err(e) => {
                self.out.missing.push(format!("{umap}: {e:#}"));
                return 0;
            }
        };
        let level_path = h.path.clone();
        let placement = if self.opts.no_placement { Xf::IDENTITY } else { self.resolve_placement(&level_path, 0) };
        let level_name = level_path.rsplit('/').next().unwrap_or(&level_path).to_owned();
        let before = self.out.vfx.len();
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX {
                continue;
            }
            // Most derived first: a preset component is not mistaken for its base class.
            let chain = self.p.class_chain(&h, i);
            if chain.iter().any(|c| c == VFX_VOLUME_CLASS) {
                if vfx_volumes_enabled() {
                    let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                    let source = format!("{level_name}:{}", e.name);
                    self.gather_vfx_volume(r, source, placement);
                }
                continue;
            }
            if chain.iter().any(|c| c == "BP_OL_VFX_TriggerWFX_Volume_C") {
                // Enter-once WorldFX volumes (7, all in one Herbology dungeon level): not played.
                self.out.skip("vfx_wfx_volume");
                continue;
            }
            let Some(class) = chain.iter().find_map(|c| VFX_CLASSES.iter().copied().find(|v| *v == c.as_str())) else { continue };
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let actor = self.p.resolve(&h, e.outer);
            if matches!(actor, ObjRef::Export { .. }) && self.export_type(actor) == "LODActor" {
                continue;
            }
            if self.obj(r).is_none() {
                continue;
            }
            let actor_name = self.p.obj_name(actor).unwrap_or_else(|| "?".into());
            let source = format!("{level_name}:{actor_name}.{}", e.name);
            self.gather_vfx_component(r, class, source, placement);
        }
        self.out.vfx.len() - before
    }

    /// One VFX component (see [`Gatherer::gather_vfx`]); what is left out is counted in
    /// [`Gathered::skipped`] (`vfx_*`).
    fn gather_vfx_component(&mut self, r: ObjRef, class: &str, source: String, placement: Xf) {
        if self.prop_bool(r, "bHiddenInGame").unwrap_or(false) || !self.prop_bool(r, "bVisible").unwrap_or(true) {
            self.out.skip("vfx_hidden");
            return;
        }
        // FX components auto-activate unless the level says otherwise; the ones HL's Blueprints
        // switch on themselves (fixtures at night, puzzle rewards) are not a level's to play.
        if !self.prop_bool(r, "bAutoActivate").unwrap_or(true) {
            self.out.skip("vfx_not_auto_activate");
            return;
        }
        let world = Xf::compose(self.component_level_xf(r, 0), placement);
        let comp_cull = self
            .prop_f32(r, "CachedMaxDrawDistance")
            .filter(|d| *d > 0.0)
            .or_else(|| self.prop_f32(r, "LDMaxDrawDistance").filter(|d| *d > 0.0))
            .map_or(0.0, |cm| cm / 100.0);
        let p = self.p;
        let v = match class {
            "NiagaraComponent" | "ParticleSystemComponent" => {
                let (prop, kind) = if class == "NiagaraComponent" { ("Asset", "niagara") } else { ("Template", "cascade") };
                let Some(system) = self.prop_obj(r, prop).filter(|o| *o != ObjRef::Null).and_then(|o| p.obj_package_path(o)) else {
                    self.out.skip("vfx_no_system");
                    return;
                };
                // A Cascade component's own `InstanceParameters` (SpawnScale, SplashWidth, ...).
                let user = if kind == "cascade" { self.prop(r, "InstanceParameters", |_, v| v.as_array().map(cascade_params)).unwrap_or_default() } else { vec![] };
                LevelVfx { kind, system, world, preset: None, rule: None, cull_m: comp_cull, user, source, actor_class: String::new(), volume: None }
            }
            _ => {
                // WorldFX: a `DT_WorldFXPreset_*` row (`Preset`, a DataTableRowHandle) or an inline
                // row (`WorldFXComponent.WorldFX`).
                let row = if class == "WorldFXPresetComponent" { self.vfx_preset_row(r) } else { self.prop_struct(r, "WorldFX").map(|s| (None, s)) };
                let Some((preset, row)) = row else {
                    self.out.skip("vfx_preset_unresolved");
                    return;
                };
                // Audio-only presets (`*_AudioOnly` tables) have no system: the ambience is not ours.
                let Some(mut v) = vfx_from_row(&row) else {
                    self.out.skip("vfx_preset_no_system");
                    return;
                };
                v.world = world;
                v.preset = preset;
                v.source = source;
                // This placement's own initializers (`NiagaraLocalInitializer`) over the row's.
                if v.kind == "niagara"
                    && let Some(local) = self.prop_obj(r, "NiagaraLocalInitializer").filter(|o| matches!(o, ObjRef::Export { .. }))
                    && let Some(o) = self.obj(local)
                    && let Some(params) = o.props.strukt("Parameters")
                {
                    for (n, x) in vfx_initializers(params) {
                        match v.user.iter_mut().find(|(k, _)| *k == n) {
                            Some(slot) => slot.1 = x,
                            None => v.user.push((n, x)),
                        }
                    }
                }
                if v.cull_m <= 0.0 {
                    v.cull_m = comp_cull;
                }
                v
            }
        };
        let mut v = v;
        v.actor_class = match self.p.outer_of(r) {
            ObjRef::Export { pkg, index } => self.p.header(pkg).map(|h| self.p.class_name(&h, index as usize)).unwrap_or_default(),
            _ => String::new(),
        };
        self.out.skip(format!("vfx_{}", v.kind));
        self.out.vfx.push(v);
    }

    /// One ambient trigger volume ([`VfxVolume`]): a record per `Niagara System` / `Particle
    /// Systems` entry, all with the volume's `Box` transform. Counted in [`Gathered::skipped`]
    /// (`vfx_volume*`).
    fn gather_vfx_volume(&mut self, actor: ObjRef, source: String, placement: Xf) {
        if self.obj(actor).is_none() {
            return;
        }
        let p = self.p;
        let Some(boxc) = self.prop_obj(actor, "Box").filter(|b| matches!(b, ObjRef::Export { .. })) else {
            self.out.skip("vfx_volume_no_box");
            return;
        };
        if self.obj(boxc).is_none() {
            self.out.skip("vfx_volume_no_box");
            return;
        }
        // The level's `BoxExtent` (written by the construction script from `Box Size`), else
        // `Box Size`, else the CDO's.
        let extent = self
            .prop(boxc, "BoxExtent", |_, v| v.as_vector())
            .or_else(|| self.prop(actor, "Box Size", |_, v| v.as_vector()))
            .map_or(D3::new(VFX_VOLUME_DEFAULT_EXTENT[0], VFX_VOLUME_DEFAULT_EXTENT[1], VFX_VOLUME_DEFAULT_EXTENT[2]), D3::from_f32);
        let offset_s = self.prop_f32(actor, "Offset Amount").unwrap_or(VFX_VOLUME_DEFAULT_OFFSET);
        let audio: Vec<String> = self
            .prop(actor, "AudioEvents", |o, v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_object().map(|i| o.resolve(p, i))).filter_map(|r| p.obj_package_path(r)).collect::<Vec<_>>()))
            .unwrap_or_default();
        let world = Xf::compose(self.component_level_xf(boxc, 0), placement);
        // (kind, system, user) per entry; the user-struct fields carry GUID suffixes.
        fn field(s: &Properties, prefix: &str) -> Option<Value> {
            s.0.iter().find(|q| q.name.starts_with(prefix)).map(|q| q.value.clone())
        }
        let mut entries: Vec<(&'static str, Option<String>, Vec<(String, Vec<f32>)>)> = vec![];
        for (list, kind) in [("Niagara System", "niagara"), ("Particle Systems", "cascade")] {
            let got = self.prop(actor, list, |o, v| {
                Some(
                    v.as_array()?
                        .iter()
                        .filter_map(Value::as_struct)
                        .map(|s| {
                            let sys = field(s, "ParticleSystem_").and_then(|x| x.as_object()).map(|i| o.resolve(p, i)).filter(|r| *r != ObjRef::Null).and_then(|r| p.obj_package_path(r));
                            (sys, s.clone())
                        })
                        .collect::<Vec<_>>(),
                )
            });
            for (sys, s) in got.unwrap_or_default() {
                let b = |prefix: &str| field(&s, prefix).and_then(|x| x.as_bool()).unwrap_or(false);
                let f = |prefix: &str, d: f32| field(&s, prefix).and_then(|x| x.as_f32()).unwrap_or(d);
                let color = |prefix: &str| field(&s, prefix).and_then(|x| x.as_linear_color()).unwrap_or([1.0; 4]);
                let mut user: Vec<(String, Vec<f32>)> = vec![];
                if kind == "niagara" {
                    // `BP_VFX_Container.On`, in its order.
                    user.push(("User.SpriteSizeMultiplier".into(), vec![f("SpriteSizeMultiplier_", 1.0)]));
                    let weather = b("Useweathersystem_");
                    user.push(("User.controlByWeather".into(), vec![f32::from_bits(if weather { u32::MAX } else { 0 })]));
                    if b("UseSpawnrate_") {
                        user.push(("User.Spawnrate".into(), vec![f("OverrideSpawnrate_", 10.0)]));
                    }
                    if b("UseParticleColor_") {
                        user.push(("User.ParticleColor".into(), color("OverrideParticleColor_").to_vec()));
                    }
                } else {
                    // Cascade instance parameters (`cascade_params` layout: scalar 1, colour 4).
                    if b("UseSpawnrate_") {
                        user.push(("Spawnrate".into(), vec![f("Spawnrate_", 0.0)]));
                    }
                    if b("UseParticleColor_") {
                        user.push(("ParticleColor".into(), color("ParticleColor_").to_vec()));
                    }
                    if b("VelocityBasedOnPlayerMovement_") {
                        // HL sets it from the player's speed every 0.3 s (0 standing still).
                        user.push(("SpawnAmountBasedOnVel".into(), vec![0.0]));
                    }
                }
                entries.push((kind, sys, user));
            }
        }
        if entries.is_empty() {
            self.out.skip("vfx_volume_empty");
            return;
        }
        let class = self.export_type(actor);
        for (index, (kind, sys, user)) in entries.into_iter().enumerate() {
            let Some(system) = sys else {
                self.out.skip("vfx_volume_no_system");
                continue;
            };
            self.out.skip(format!("vfx_volume_{kind}"));
            self.out.vfx.push(LevelVfx {
                kind,
                system,
                world,
                preset: None,
                rule: None,
                cull_m: 0.0,
                user,
                source: format!("{source}.{index}"),
                actor_class: class.clone(),
                volume: Some(VfxVolume { extent, offset_s, audio: audio.clone(), index }),
            });
        }
    }

    /// A `WorldFXPresetComponent`'s preset row: (`<table>:<row>`, the row's properties).
    fn vfx_preset_row(&mut self, r: ObjRef) -> Option<(Option<String>, Properties)> {
        let p = self.p;
        // The handle is delta-serialized: a `DataTable` equal to the component class default
        // (`DT_WorldFXPreset_Defaults`, native CDO) is left out, only `RowName` is saved.
        let Some((dt, row_name)) = self.prop(r, "Preset", |o, v| {
            let s = v.as_struct()?;
            Some((s.object("DataTable").map(|i| o.resolve(p, i)), s.name("RowName")?.to_owned()))
        }) else {
            self.out.skip("vfx_preset_no_handle");
            return None;
        };
        let table = match dt {
            Some(dt) => p.obj_package_path(dt),
            None => Some(WORLDFX_DEFAULT_TABLE.to_owned()),
        };
        let Some(table) = table else {
            self.out.skip("vfx_preset_no_table");
            return None;
        };
        let rows = self.vfx_tables.entry(table.clone()).or_insert_with(|| super::datatable::rows(p, &table).unwrap_or_default());
        let Some(row) = rows.iter().find(|(n, _)| n.eq_ignore_ascii_case(&row_name)).map(|(_, pr)| pr.clone()) else {
            self.out.skip(format!("vfx_preset_no_row:{}:{row_name}", table.rsplit('/').next().unwrap_or(&table)));
            return None;
        };
        Some((Some(format!("{}:{row_name}", table.rsplit('/').next().unwrap_or(&table))), row))
    }

    /// A mesh component skipped for `why` (audit mode also records its mesh name, else its owner's class).
    fn skip_mesh(&mut self, r: ObjRef, why: &str) {
        self.out.skip(why);
        if self.audit {
            let n = self.audit_name(r, Some("StaticMesh"));
            self.out.note_skip_name(why, &n, 1);
        }
    }

    fn gather_mesh_component(&mut self, r: ObjRef, export_type: &str, ism: bool, source: String, level: &str, placement: Xf) {
        let hidden = self.prop_bool(r, "bHiddenInGame").unwrap_or(false);
        let invisible = !self.prop_bool(r, "bVisible").unwrap_or(true);
        // UE still collides with hidden components: HL's invisible collision meshes are kept,
        // collision only (decided again with the pawn response in `finish`).
        let hidden_mesh = if hidden || invisible { self.prop_obj(r, "StaticMesh").filter(|m| *m != ObjRef::Null).and_then(|m| self.p.obj_package_path(m)) } else { None };
        let shape_blocker = hidden_mesh.as_deref().is_some_and(|p| self.hidden_shape_blocker(r, p, &source, level));
        let collision_only = hidden_mesh.as_deref().is_some_and(|p| is_collision_mesh_path(p) || shape_blocker) && self.component_blocks_pawn(r);
        if shape_blocker && collision_only {
            self.out.skip("hidden_shape_collision_kept");
        }
        if hidden && !collision_only {
            self.skip_mesh(r, "hidden_in_game");
            return;
        }
        if invisible && !collision_only {
            self.skip_mesh(r, "not_visible");
            return;
        }
        if collision_only {
            self.out.skip("collision_only_kept");
        }
        // A hidden actor's mesh (editor locator / blockout cube): kept undrawn, see `Instance::actor_hidden`.
        let owner = self.p.outer_of(r);
        let actor_hidden = !draw_hidden_actors() && matches!(owner, ObjRef::Export { .. }) && self.prop_bool(owner, "bHidden") == Some(true);
        if actor_hidden {
            self.out.skip("actor_hidden_kept_undrawn");
        }
        // Shadow-only / lightmap-bake proxies: never drawn in HL's main pass (light
        // cards, volumetric/god-ray cards, fake light-shaft planes in `_LIGHTING`
        // sublevels), only used to cast shadows or contribute to baked GI. Without
        // this they show up as stray translucent/opaque panes over the geometry
        // they're meant to shadow.
        if !collision_only && !self.prop_bool(r, "bRenderInMainPass").unwrap_or(true) {
            self.skip_mesh(r, "render_in_main_pass_false");
            return;
        }
        let Some(mesh) = self.prop_obj(r, "StaticMesh").filter(|m| *m != ObjRef::Null) else {
            self.skip_mesh(r, "no_static_mesh");
            return;
        };
        let Some(mesh_path) = self.p.obj_package_path(mesh).filter(|_| matches!(mesh, ObjRef::Export { .. })) else {
            self.skip_mesh(r, "unresolvable_mesh");
            return;
        };
        let key = mesh_path.to_ascii_lowercase();
        self.out.meshes.entry(key.clone()).or_insert_with(|| MeshInfo { path: mesh_path.clone(), ..Default::default() });
        let comp_world = Xf::compose(self.component_level_xf(r, 0), placement);
        let kind = match export_type {
            "FoliageInstancedStaticMeshComponent" => "foliage",
            "HierarchicalInstancedStaticMeshComponent" => "hism",
            "InstancedStaticMeshComponent" => "ism",
            _ if ism => "ism",
            _ => "smc",
        };
        let overrides: Vec<Option<ObjRef>> = {
            let p = self.p;
            let refs = self.prop(r, "OverrideMaterials", |o, v| v.as_array().map(|a| a.iter().map(|x| x.as_object().map(|i| o.resolve(p, i))).collect::<Vec<_>>()));
            refs.unwrap_or_default()
                .into_iter()
                .map(|x| x.filter(|m| matches!(m, ObjRef::Export { .. }) && self.class_chain(*m).last().is_some_and(|n| is_material_class(n))))
                .collect()
        };
        let mut inst = Instance {
            mesh: key,
            source,
            level: level.to_owned(),
            kind,
            overrides,
            materials: vec![],
            world: vec![],
            collision: false,
            comp: r,
            culled: 0,
            cull_start: 0.0,
            cull_end: 0.0,
            cast_shadow: true,
            season_overrides: vec![],
            season_materials: vec![],
            season_meshes: vec![],
            collision_only,
            actor_hidden,
        };
        self.capture_seasons(&mut inst);
        inst.cast_shadow = self.prop_bool(r, "CastShadow").unwrap_or(true) && self.prop_bool(r, "bCastDynamicShadow").unwrap_or(true);
        self.capture_cull(&mut inst);
        if export_type == "SplineMeshComponent" {
            // Nearly straight, unscaled segments (handrails, banisters — the common case) share the
            // pooled mesh as a straight chord; the rest (cliffs, dirt banks, walls, gutters) get their
            // own pool mesh bent like UE bends it (`decode::splinemesh`, docs/design/asset-gaps.md).
            let sp = self.spline_params(r);
            match self.spline_mesh_xf(&sp, &mesh_path) {
                Some(local) => inst.world.push(Xf::compose(local, comp_world)),
                None => {
                    let path = format!("{mesh_path}{}", sp.tag());
                    let key = path.to_ascii_lowercase();
                    self.out.meshes.entry(key.clone()).or_insert_with(|| MeshInfo { path: path.clone(), ..Default::default() });
                    inst.mesh = key;
                    inst.world.push(comp_world);
                    self.out.skip("spline_mesh_deformed");
                    if self.audit {
                        let n = mesh_path.rsplit('/').next().unwrap_or(&mesh_path).to_owned();
                        self.out.note_skip_name("spline_mesh_deformed", &n, 1);
                    }
                }
            }
        } else if ism {
            let data = self.obj(r).map(|o| per_instance_data(&o)).unwrap_or_else(|| Ok(vec![]));
            let data = match data {
                Ok(d) => d,
                Err(e) => {
                    self.out.skip(format!("ism_instance_data_error: {e:#}"));
                    vec![]
                }
            };
            if data.is_empty() {
                self.out.skip("ism_without_instances");
                if self.audit {
                    let n = format!("{} [{}]", mesh_path.rsplit('/').next().unwrap_or(&mesh_path), self.audit_name(r, None));
                    self.out.note_skip_name("ism_without_instances", &n, 1);
                }
                return;
            }
            inst.world = data.iter().map(|m| Xf::compose(transform_from_matrix(m), comp_world)).collect();
        } else {
            inst.world.push(comp_world);
        }
        self.out.instances.push(inst);
    }

    /// `USplineMeshComponent::SplineParams` + `ForwardAxis` as a straight local-space
    /// transform: origin at `StartPos`, the mesh's forward axis aligned to the
    /// `StartPos → EndPos` chord, twisted by the average of `StartRoll`/`EndRoll`, and
    /// stretched along that axis so a straight mesh spans the chord length (matches
    /// hlconv's coordinate/rotator conventions; not a true cubic bend of the mesh).
    ///
    /// Returns `None` (the caller bends the segment for real, `decode::splinemesh`) for a
    /// scaled / offset / twisting segment, or one whose true Hermite curve (`StartTangent`/`EndTangent`) departs from
    /// that chord by more than a small fraction of its length. A long sweeping
    /// landscape road/fence spline is built from segments like this; rendering each
    /// as a straight chord makes neighbouring segments' orientations disagree at
    /// their shared points (the `StartTangent`/`EndTangent` direction, not the
    /// chord, is what actually lines up) and the result reads as dark zigzag
    /// "squiggles" floating above the terrain the true curve would hug. Nearly
    /// straight segments (handrails, banisters — the common case) are unaffected.
    fn spline_mesh_xf(&mut self, sp: &super::splinemesh::SplineParams, mesh_path: &str) -> Option<Xf> {
        let d3 = |v: [f64; 3]| D3::new(v[0], v[1], v[2]);
        let (start, end) = (d3(sp.start_pos), d3(sp.end_pos));
        let (start_roll, end_roll) = (sp.start_roll, sp.end_roll);
        // Scaled / offset / twisting segments need the real deformation.
        let unit = |v: [f64; 2], e: f64| (v[0] - e).abs() < 1e-3 && (v[1] - e).abs() < 1e-3;
        if !unit(sp.start_scale, 1.0) || !unit(sp.end_scale, 1.0) || !unit(sp.start_offset, 0.0) || !unit(sp.end_offset, 0.0) || (start_roll - end_roll).abs() > 0.05 {
            return None;
        }
        let fwd = match sp.axis {
            1 => D3::new(0.0, 1.0, 0.0),
            2 => D3::new(0.0, 0.0, 1.0),
            _ => D3::new(1.0, 0.0, 0.0),
        };
        let chord = end.sub(start);
        let len = chord.len();
        if len > 1e-3 {
            let (t0, t1) = (d3(sp.start_tangent), d3(sp.end_tangent));
            // Cubic Hermite basis at t=0.5 (h00=0.5, h10=0.125, h01=0.5, h11=-0.125):
            // how far the real curve's midpoint departs from the chord's midpoint.
            let mid = start.scale(0.5).add(t0.scale(0.125)).add(end.scale(0.5)).sub(t1.scale(0.125));
            let chord_mid = start.add(end).scale(0.5);
            let bow = mid.sub(chord_mid).len();
            if bow > (len * 0.08).max(15.0) {
                return None;
            }
        }
        let dir = if len > 1e-3 { chord.scale(1.0 / len) } else { fwd };
        let rot = DQ::align(fwd, dir).mul(DQ::from_axis_angle(fwd, (start_roll + end_roll) * 0.5)).normalized();
        let mut scale = D3::ONE;
        if len > 1e-3
            && let Some(extent) = self.mesh_local_extent(mesh_path)
        {
            let native = 2.0 * (fwd.x * extent.x + fwd.y * extent.y + fwd.z * extent.z).abs();
            if native > 1e-2 {
                let stretch = len / native;
                scale = D3::new(1.0 + (stretch - 1.0) * fwd.x.abs(), 1.0 + (stretch - 1.0) * fwd.y.abs(), 1.0 + (stretch - 1.0) * fwd.z.abs());
            }
        }
        Some(Xf { t: start, r: rot, s: scale })
    }

    /// A `USplineMeshComponent`'s deformation parameters: `SplineParams` fields along the template
    /// chain (cooked data omits values equal to the archetype's), UE's constructor defaults for the rest.
    fn spline_params(&mut self, r: ObjRef) -> super::splinemesh::SplineParams {
        let structs: Vec<Properties> = self.chain(r).iter().filter_map(|o| o.props.strukt("SplineParams").cloned()).collect();
        let v3 = |k: &str| structs.iter().find_map(|s| s.vector(k)).map(|v| [v[0] as f64, v[1] as f64, v[2] as f64]);
        let v2 = |k: &str| {
            structs.iter().find_map(|s| match s.get(k) {
                Some(Value::Vector2D(v)) => Some([v[0] as f64, v[1] as f64]),
                _ => None,
            })
        };
        let f = |k: &str| structs.iter().find_map(|s| s.f32(k)).map(|x| x as f64);
        let d = super::splinemesh::SplineParams::default();
        let axis = self.prop(r, "ForwardAxis", |_, v| v.as_name().map(str::to_owned)).unwrap_or_default();
        let up = self.prop(r, "SplineUpDir", |_, v| v.as_vector()).map(|v| [v[0] as f64, v[1] as f64, v[2] as f64]);
        super::splinemesh::SplineParams {
            start_pos: v3("StartPos").unwrap_or(d.start_pos),
            start_tangent: v3("StartTangent").unwrap_or(d.start_tangent),
            start_scale: v2("StartScale").unwrap_or(d.start_scale),
            start_roll: f("StartRoll").unwrap_or(d.start_roll),
            start_offset: v2("StartOffset").unwrap_or(d.start_offset),
            end_pos: v3("EndPos").unwrap_or(d.end_pos),
            end_tangent: v3("EndTangent").unwrap_or(d.end_tangent),
            end_scale: v2("EndScale").unwrap_or(d.end_scale),
            end_roll: f("EndRoll").unwrap_or(d.end_roll),
            end_offset: v2("EndOffset").unwrap_or(d.end_offset),
            up: up.unwrap_or(d.up),
            axis: match axis.rsplit("::").next().unwrap_or("") {
                "Y" => 1,
                "Z" => 2,
                _ => 0,
            },
            smooth: self.prop_bool(r, "bSmoothInterpRollScale").unwrap_or(false),
            boundary: [self.prop_f32(r, "SplineBoundaryMin").unwrap_or(0.0) as f64, self.prop_f32(r, "SplineBoundaryMax").unwrap_or(0.0) as f64],
        }
    }

    /// Local render-bounds extent (UE cm) of a static mesh, memoised (bounds-only decode).
    fn mesh_local_extent(&mut self, mesh_path: &str) -> Option<D3> {
        let key = mesh_path.to_ascii_lowercase();
        if let Some(e) = self.mesh_extent_by_path.get(&key) {
            return *e;
        }
        let e = staticmesh::decode_summary(self.p, mesh_path).ok().map(|sm| D3::from_f32(sm.extent));
        self.mesh_extent_by_path.insert(key, e);
        e
    }

    /// A soft object path (`/Game/A/B.B`) as an export reference.
    fn soft_obj(&mut self, path: &str) -> Option<ObjRef> {
        let (pkg, obj) = path.split_once('.').unwrap_or((path, path.rsplit('/').next().unwrap_or(path)));
        let h = self.p.header_by_path(pkg).ok()?;
        let i = h.exports.iter().position(|e| e.name.eq_ignore_ascii_case(obj) && !e.is_template()).or_else(|| h.main_export())?;
        Some(ObjRef::Export { pkg: h.id, index: i as u32 })
    }

    /// HL's `SeasonSelectorComponent`s on this component: per-season materials and meshes.
    fn capture_seasons(&mut self, inst: &mut Instance) {
        let Some(sels) = self.selectors.get(&inst.comp).cloned() else { return };
        for sel in sels {
            for (prop, season) in [("SpringMaterials", "spring"), ("SummerMaterials", "summer"), ("FallMaterials", "fall"), ("WinterMaterials", "winter")] {
                let Some(list) = self.prop(sel, prop, |_, v| v.as_array().map(|a| a.iter().map(|x| x.as_soft().map(str::to_owned)).collect::<Vec<_>>())) else {
                    continue;
                };
                let set = |x: &Option<String>| x.as_deref().is_some_and(|p| !p.is_empty() && p != "None");
                if !list.iter().any(set) {
                    continue;
                }
                let mut refs: Vec<Option<ObjRef>> = vec![];
                for x in &list {
                    let r = if set(x) { x.as_deref().and_then(|p| self.soft_obj(p)) } else { None };
                    refs.push(r.filter(|m| self.class_chain(*m).last().is_some_and(|n| is_material_class(n))));
                }
                inst.season_overrides.retain(|(s, _)| s != season);
                inst.season_overrides.push((season.to_owned(), refs));
            }
            let meshes = self.prop(sel, "SeasonMeshes", |_, v| match v {
                Value::Map(m) => Some(m.iter().filter_map(|(k, v)| Some((season_name(k.as_name()?)?.to_owned(), v.as_soft().unwrap_or("").to_owned()))).collect::<Vec<_>>()),
                _ => None,
            });
            if let Some(m) = meshes.filter(|m| !m.is_empty()) {
                for (season, path) in m {
                    let pkg = path.split_once('.').map_or(path.as_str(), |x| x.0).to_owned();
                    // A seasonal mesh other than the placed one is exported too (see `level_json`).
                    if !pkg.is_empty() {
                        self.out.meshes.entry(pkg.to_ascii_lowercase()).or_insert_with(|| MeshInfo { path: pkg.clone(), ..Default::default() });
                    }
                    inst.season_meshes.retain(|(s, _)| *s != season);
                    inst.season_meshes.push((season, pkg));
                }
            }
        }
        if !inst.season_overrides.is_empty() || !inst.season_meshes.is_empty() {
            self.out.skip("season_selector");
        }
    }

    fn capture_cull(&mut self, inst: &mut Instance) {
        let r = inst.comp;
        let s = self.prop_i32(r, "InstanceStartCullDistance").unwrap_or(0) as f64;
        let e = self.prop_i32(r, "InstanceEndCullDistance").unwrap_or(0) as f64;
        if e > 0.0 {
            inst.cull_start = if s > 0.0 && s <= e { s } else { e };
            inst.cull_end = e;
            return;
        }
        let md = self.prop_f32(r, "CachedMaxDrawDistance").unwrap_or(0.0) as f64;
        let ld = self.prop_f32(r, "LDMaxDrawDistance").unwrap_or(0.0) as f64;
        let d = if md > 0.0 && ld > 0.0 { md.min(ld) } else { md.max(ld) };
        if d > 0.0 {
            inst.cull_start = d;
            inst.cull_end = d;
        }
    }

    fn gather_light(&mut self, r: ObjRef, ty: &'static str, world: Xf, source: String) {
        let default_intensity = match ty {
            "directional" => 10.0,
            "sky" => 1.0,
            _ => 5000.0,
        };
        let mut l = Light {
            ty,
            source,
            world,
            color: [1.0; 3],
            intensity: self.prop_f32(r, "Intensity").unwrap_or(default_intensity) as f64,
            radius: 0.0,
            inner: 0.0,
            outer: 0.0,
            shadows: self.prop_bool(r, "CastShadows").unwrap_or(true),
            visible: self.prop_bool(r, "bVisible").unwrap_or(true),
            units: None,
            temperature: None,
            light_function: None,
            inverse_squared: true,
            falloff_exponent: 8.0,
        };
        if ty == "point" || ty == "spot" {
            l.inverse_squared = self.prop_bool(r, "bUseInverseSquaredFalloff").unwrap_or(true);
            l.falloff_exponent = self.prop_f32(r, "LightFalloffExponent").unwrap_or(8.0) as f64;
        }
        if let Some(c) = self.prop(r, "LightColor", |_, v| v.as_color()) {
            let f = |x: u8| super::math::gl::r(x as f64 / 255.0, 4);
            l.color = [f(c[0]), f(c[1]), f(c[2])];
        }
        if self.prop_bool(r, "bUseTemperature").unwrap_or(false) {
            l.temperature = Some(self.prop_f32(r, "Temperature").unwrap_or(6500.0) as f64);
        }
        if ty == "point" || ty == "spot" {
            l.radius = self.prop_f32(r, "AttenuationRadius").unwrap_or(1000.0) as f64 * 0.01;
            l.units = Some(
                self.prop(r, "IntensityUnits", |_, v| v.as_name().map(|n| n.rsplit("::").next().unwrap_or(n).to_owned()))
                    .unwrap_or_else(|| "Unitless".into()),
            );
        }
        if ty == "point" || ty == "spot" {
            l.light_function = self.prop_obj(r, "wLightFunctionTexture").filter(|t| *t != ObjRef::Null).and_then(|t| self.p.obj_package_path(t));
        }
        if ty == "spot" {
            l.inner = self.prop_f32(r, "InnerConeAngle").unwrap_or(0.0) as f64;
            l.outer = self.prop_f32(r, "OuterConeAngle").unwrap_or(44.0) as f64;
        }
        self.out.lights.push(l);
    }

    // ------------------------------------------------------------------ invisible blockers

    /// A `BrushComponent`'s convex pieces (`BrushBodySetup.AggGeom`), component space (cm).
    pub fn brush_hulls(&mut self, r: ObjRef) -> Vec<Vec<D3>> {
        let Some(bs) = self.prop_obj(r, "BrushBodySetup").and_then(|b| self.obj(b)) else { return vec![] };
        bs.props.strukt("AggGeom").map(agg_hulls).unwrap_or_default()
    }

    /// Does a blocker candidate's collision block pawns? Explicit `Pawn` responses decide, then the
    /// profile; `class_default` is the component's constructor profile (a `BlockingVolume`'s brush:
    /// `InvisibleWall`; a `BoxComponent`: `OverlapAllDynamic`). Unknown (HL) profiles are counted
    /// as `blocker_profile:<name>` and left out.
    fn blocker_blocks_pawn(&mut self, r: ObjRef, class_default: bool) -> bool {
        let Some(body) = self.prop_struct(r, "BodyInstance") else { return class_default };
        let enabled = body.name("CollisionEnabled").unwrap_or("");
        if enabled.ends_with("NoCollision") || enabled.ends_with("PhysicsOnly") {
            return false;
        }
        if let Some(arr) = body.strukt("CollisionResponses").and_then(|c| c.array("ResponseArray")) {
            for e in arr.iter().filter_map(Value::as_struct) {
                if e.name("Channel").unwrap_or("") == "Pawn" {
                    return e.name("Response").unwrap_or("").ends_with("ECR_Block");
                }
            }
        }
        let profile = body.name("CollisionProfileName").unwrap_or("").to_owned();
        if profile.is_empty() || profile == "None" {
            return class_default;
        }
        match profile_blocks_pawn(&profile) {
            Some(b) => b,
            None => {
                self.out.skip(format!("blocker_profile:{profile}"));
                false
            }
        }
    }

    /// A brush / box / capsule / sphere component that may be one of HL's invisible player blockers
    /// ([`Blocker`]). The census of the castle's maps (docs/design/asset-gaps.md, "Viaduct Courtyard
    /// lower terrace") drives the rules:
    /// - brushes only when their actor is a `BlockingVolume` (any subclass; the class default profile
    ///   is `InvisibleWall`); every other brush is a trigger / audio / render-settings / streaming
    ///   volume;
    /// - shapes when their collision blocks pawns AND either their actor is a placed trigger shape
    ///   (`TriggerBase`: HL's `Collision_Box_Player_*` / `Collision_Capsule_Player_*` invisible walls,
    ///   `BlockOnlyPawns` or `Custom`) or their profile is an invisible-wall one (`InvisibleWall`,
    ///   `InvisibleWallDynamic`, `BlockOnlyPawns`). Story gates (`*ProgressBlocker*`, `*BlockDoor*`),
    ///   which HL switches at run time, are left out, as are props' own blocking shapes (they have
    ///   their meshes).
    fn gather_blocker(&mut self, r: ObjRef, actor: ObjRef, chain: &[String], source: String, level: &str, placement: Xf) {
        let is_brush = chain.iter().any(|c| c == "BrushComponent");
        let owner_chain = self.class_chain(actor);
        let class = owner_chain.first().cloned().unwrap_or_default();
        let blocking_volume = owner_chain.iter().any(|c| c == "BlockingVolume");
        if is_brush && !blocking_volume {
            return;
        }
        if self.obj(r).is_none() {
            return;
        }
        if !is_brush {
            let trigger = owner_chain.iter().any(|c| matches!(c.as_str(), "TriggerBase" | "TriggerBox" | "TriggerCapsule" | "TriggerSphere"));
            let profile = self.prop_struct(r, "BodyInstance").and_then(|b| b.name("CollisionProfileName").map(str::to_owned)).unwrap_or_default();
            let wall_profile = matches!(profile.as_str(), "InvisibleWall" | "InvisibleWallDynamic" | "BlockOnlyPawns");
            if !trigger && !wall_profile {
                return;
            }
        }
        if !self.blocker_blocks_pawn(r, blocking_volume) {
            if blocking_volume {
                self.out.skip("blocker_not_blocking_pawn");
            }
            return;
        }
        let local = if is_brush {
            self.brush_hulls(r)
        } else if chain.iter().any(|c| c == "BoxComponent") {
            let e = self.prop(r, "BoxExtent", |_, v| v.as_vector()).map_or(D3::new(32.0, 32.0, 32.0), D3::from_f32);
            vec![box_corners(e)]
        } else if chain.iter().any(|c| c == "CapsuleComponent") {
            let rad = self.prop_f32(r, "CapsuleRadius").unwrap_or(22.0) as f64;
            let hh = self.prop_f32(r, "CapsuleHalfHeight").unwrap_or(44.0) as f64;
            vec![capsule_points(rad, hh)]
        } else {
            let rad = self.prop_f32(r, "SphereRadius").unwrap_or(32.0) as f64;
            vec![capsule_points(rad, rad)]
        };
        if local.is_empty() {
            self.out.skip("blocker_without_geometry");
            return;
        }
        let world = Xf::compose(self.component_level_xf(r, 0), placement);
        let hulls = local.into_iter().map(|h| h.into_iter().map(|p| world.apply(p)).collect()).collect();
        let actor_name = self.p.obj_name(actor).unwrap_or_default();
        let mut tags = self.name_list(actor, "Tags");
        tags.extend(self.name_list(r, "ComponentTags"));
        let b = Blocker { source, class, level: level.to_owned(), actor: actor_name, tags, hulls };
        // Run-time gates (quest / progress / time / camera-only walls): HL switches them off or
        // never streams them where players walk; the world export keeps only permanent boundaries.
        if let Some(why) = blocker_gate(&b.level, &b.actor, &b.class, &b.tags) {
            self.out.skip(format!("blocker_gated:{why}"));
            if self.audit {
                self.out.gated_blockers.push((b, why));
            }
            return;
        }
        self.out.skip("blocker_kept");
        self.out.blockers.push(b);
    }

    // ------------------------------------------------------------------ collision decision

    /// A hidden (`bHiddenInGame` / `!bVisible`) engine-shape component kept as collision
    /// ([`hidden_shape_collision`]): not a light-blocker card ([`is_lighting_card`]) and not a
    /// run-time gate ([`blocker_gate`] on its level, actor, class and tags, as HL's invisible walls).
    /// Pawn blocking is decided by the caller.
    fn hidden_shape_blocker(&mut self, comp: ObjRef, mesh_path: &str, source: &str, level: &str) -> bool {
        if !hidden_shape_collision() || !is_engine_shape(mesh_path) {
            return false;
        }
        let actor_name = super::gates::split_source(source).1.to_owned();
        if is_lighting_card(level, &actor_name, mesh_path) {
            self.out.skip("hidden_shape_lighting_card");
            return false;
        }
        let actor = self.p.outer_of(comp);
        let (class, mut tags) = if matches!(actor, ObjRef::Export { .. }) {
            (self.class_chain(actor).first().cloned().unwrap_or_default(), self.name_list(actor, "Tags"))
        } else {
            (String::new(), vec![])
        };
        tags.extend(self.name_list(comp, "ComponentTags"));
        if let Some(why) = blocker_gate(level, &actor_name, &class, &tags) {
            self.out.skip(format!("hidden_shape_gated:{why}"));
            return false;
        }
        true
    }

    /// A runtime-virtual-texture writer that never draws in the main pass
    /// (`VirtualTextureRenderPassType = ERuntimeVirtualTextureMainPassType::Never`).
    pub fn rvt_only(&mut self, comp: ObjRef) -> bool {
        self.prop(comp, "VirtualTextureRenderPassType", |_, v| v.as_name().map(|n| n.ends_with("::Never"))).unwrap_or(false)
    }

    /// Does this component block the Pawn channel? (hlconv `ComponentBlocksPawn`)
    pub fn component_blocks_pawn(&mut self, comp: ObjRef) -> bool {
        let mut body: Option<Properties> = None;
        if self.prop_bool(comp, "bUseDefaultCollision").unwrap_or(false) {
            let mesh = self.prop_obj(comp, "StaticMesh");
            let mesh_key = mesh.and_then(|m| self.p.obj_package_path(m)).map(|s| s.to_ascii_lowercase());
            if let Some(k) = &mesh_key
                && let Some(memo) = self.default_body_by_mesh.get(k)
            {
                body = memo.clone();
            } else {
                let bs = mesh_key.as_ref().and_then(|k| self.out.meshes.get(k)).and_then(|m| m.body_setup);
                let b = bs.and_then(|b| self.obj(b)).and_then(|o| o.props.strukt("DefaultInstance").cloned());
                if let Some(k) = mesh_key {
                    self.default_body_by_mesh.insert(k, b.clone());
                }
                body = b;
            }
        }
        if body.is_none() {
            body = self.prop_struct(comp, "BodyInstance");
        }
        let Some(body) = body else { return true };
        let enabled = body.name("CollisionEnabled").unwrap_or("");
        if enabled.ends_with("NoCollision") || enabled.ends_with("PhysicsOnly") {
            return false;
        }
        let profile = body.name("CollisionProfileName").unwrap_or("");
        if matches!(profile, "NoCollision" | "OverlapAll" | "OverlapAllDynamic" | "IgnoreOnlyPawn" | "OverlapOnlyPawn" | "Trigger" | "UI") {
            return false;
        }
        if let Some(resp) = body.strukt("CollisionResponses")
            && let Some(arr) = resp.array("ResponseArray")
        {
            for e in arr {
                let Some(e) = e.as_struct() else { continue };
                if e.name("Channel").unwrap_or("") != "Pawn" {
                    continue;
                }
                return e.name("Response").unwrap_or("").ends_with("ECR_Block");
            }
        }
        true
    }

    // ------------------------------------------------------------------ finish

    /// Resolves meshes (bounds, slots), culls, decides collision and material
    /// slots; world mode also swaps MID overrides and applies KillZ.
    pub fn finish(&mut self) {
        // Pre-cull on pivots (radius mode) so far meshes are never decoded.
        if let Some(rad) = self.opts.radius_cm {
            let slack = rad + 25000.0;
            let o = self.opts.origin;
            for inst in &mut self.out.instances {
                let before = inst.world.len();
                inst.world.retain(|w| w.t.sub(o).len() <= slack);
                inst.culled += before - inst.world.len();
            }
        }
        let needed: std::collections::BTreeSet<String> = self
            .out
            .instances
            .iter()
            .filter(|i| !i.world.is_empty())
            .flat_map(|i| std::iter::once(i.mesh.clone()).chain(i.season_meshes.iter().filter(|(_, p)| !p.is_empty()).map(|(_, p)| p.to_ascii_lowercase())))
            .collect();
        let p = self.p;
        let resolved: Vec<(String, Result<StaticMesh>)> = {
            use rayon::prelude::*;
            let paths: Vec<(String, String)> = needed.iter().filter_map(|k| self.out.meshes.get(k).map(|m| (k.clone(), m.path.clone()))).collect();
            paths
                .into_par_iter()
                .map(|(k, path)| {
                    // Bent spline segments: their own deformed geometry (bounds follow the bend).
                    let m = if path.contains(super::splinemesh::TAG) || path.contains(super::cablemesh::TAG) { super::splinemesh::decode(p, &path) } else { staticmesh::decode_summary(p, &path) };
                    (k, m)
                })
                .collect()
        };
        for (k, res) in resolved {
            let m = self.out.meshes.get_mut(&k).unwrap();
            match res {
                Ok(sm) => {
                    m.origin = D3::from_f32(sm.origin);
                    m.extent = D3::from_f32(sm.extent);
                    m.radius = sm.radius as f64;
                    m.slot_names = sm.materials.iter().map(|x| x.material_name.clone()).collect();
                    m.slot_refs = sm.materials.iter().map(|x| x.material).collect();
                    m.body_setup = Some(sm.body_setup).filter(|b| matches!(b, ObjRef::Export { .. }));
                    m.summary = Some(Arc::new(sm));
                }
                Err(e) => m.error = Some(format!("{e:#}")),
            }
        }
        if self.opts.world_mode {
            self.resolve_dynamic_overrides();
        }
        // Cull.
        let o = self.opts.origin;
        let insts = std::mem::take(&mut self.out.instances);
        let mut kept = Vec::with_capacity(insts.len());
        for mut inst in insts {
            let Some(mesh) = self.out.meshes.get(&inst.mesh).cloned() else { continue };
            if mesh.error.is_some() || mesh.summary.is_none() {
                if self.audit && !inst.world.is_empty() {
                    let n = format!("{}: {}", mesh.path.rsplit('/').next().unwrap_or(&mesh.path), mesh.error.as_deref().unwrap_or("no summary"));
                    self.out.skip("mesh_decode_error");
                    self.out.note_skip_name("mesh_decode_error", &n, inst.world.len());
                }
                inst.culled += inst.world.len();
                inst.world.clear();
                kept.push(inst);
                continue;
            }
            if inst.world.is_empty() {
                kept.push(inst);
                continue;
            }
            if let Some(rad) = self.opts.radius_cm {
                let before = inst.world.len();
                inst.world.retain(|w| {
                    let (lo, hi) = world_aabb(mesh.origin, mesh.extent, w);
                    let closest = lo.max(hi.min(o));
                    closest.sub(o).len() <= rad
                });
                inst.culled += before - inst.world.len();
            }
            if inst.world.is_empty() {
                kept.push(inst);
                continue;
            }
            if inst.collision_only && (inst.kind == "foliage" || !self.component_blocks_pawn(inst.comp)) {
                // Invisible and not blocking pawns: nothing of it exists for the game.
                inst.world.clear();
                kept.push(inst);
                continue;
            }
            self.out.meshes.get_mut(&inst.mesh).unwrap().used = true;
            inst.collision = inst.kind != "foliage" && self.component_blocks_pawn(inst.comp);
            if mesh.path.to_ascii_lowercase().contains("decal") {
                inst.collision = false;
            }
            if inst.collision {
                let actor = inst.source.split_once(':').map_or("", |(_, a)| a.split('.').next().unwrap_or(""));
                if is_lighting_card(&inst.level, actor, &mesh.path) {
                    inst.collision = false;
                    *self.out.skipped.entry("lighting_card_no_collision".into()).or_default() += inst.world.len();
                }
            }
            // HL's runtime-virtual-texture writers (`VirtualTextureRenderPassType = Never`, the VT
            // path ribbons): drawn only into the landscape's virtual texture and never touched by
            // the pawn ([`super::gates::is_vt_path`]; rc89's walkable sheet in the sky).
            if inst.collision && (self.rvt_only(inst.comp) || super::gates::record_is_vt_path(&inst.source, &mesh.path)) {
                inst.collision = false;
                *self.out.skipped.entry("vt_path_no_collision".into()).or_default() += inst.world.len();
            }
            let slots = mesh.slot_names.len();
            inst.materials = (0..slots)
                .map(|s| inst.overrides.get(s).copied().flatten().and_then(|r| self.p.obj_name(r)))
                .collect();
            inst.season_materials = inst
                .season_overrides
                .iter()
                .map(|(season, refs)| (season.clone(), (0..slots).map(|s| refs.get(s).copied().flatten().and_then(|r| self.p.obj_name(r))).collect()))
                .collect();
            // Seasonal meshes other than the placed one: exported with the tier (`level_json`
            // writes one record per mesh); one that failed to decode is dropped from the list.
            let swaps: Vec<String> = inst.season_meshes.iter().filter(|(_, p)| !p.is_empty() && !p.eq_ignore_ascii_case(&mesh.path)).map(|(_, p)| p.to_ascii_lowercase()).collect();
            for k in swaps {
                match self.out.meshes.get_mut(&k) {
                    Some(m) if m.error.is_none() && m.summary.is_some() => {
                        m.used = true;
                        *self.out.skipped.entry("season_mesh_swap".into()).or_default() += 1;
                    }
                    _ => {
                        inst.season_meshes.retain(|(_, p)| !p.eq_ignore_ascii_case(&k));
                        *self.out.skipped.entry("season_mesh_swap_failed".into()).or_default() += 1;
                    }
                }
            }
            kept.push(inst);
        }
        self.out.instances = kept;
        if let Some(rad) = self.opts.radius_cm {
            self.out.lights.retain(|l| !(l.ty == "point" || l.ty == "spot") || l.world.t.sub(o).len() <= rad);
        }
        if self.opts.world_mode {
            self.drop_below_kill_z();
        }
    }

    fn resolve_dynamic_overrides(&mut self) {
        let mut insts = std::mem::take(&mut self.out.instances);
        for inst in &mut insts {
            for s in 0..inst.overrides.len() {
                let Some(mut o) = inst.overrides[s] else { continue };
                if self.export_type(o) != "MaterialInstanceDynamic" {
                    continue;
                }
                // A MID that sets its own parameters stays (exported as `<parent>__mid<hash>`,
                // export::world): its values are what HL draws (the castle window sets' night glow).
                if super::material::mid_signature(self.p, o).is_some() {
                    self.out.skip("mid_override_kept");
                    continue;
                }
                let mut parent = None;
                for _ in 0..4 {
                    if self.export_type(o) != "MaterialInstanceDynamic" {
                        break;
                    }
                    let next = self
                        .prop_obj(o, "Parent")
                        .filter(|x| matches!(x, ObjRef::Export { .. }) && self.class_chain(*x).last().is_some_and(|n| is_material_class(n)));
                    parent = next;
                    match next {
                        Some(n) => o = n,
                        None => break,
                    }
                }
                inst.overrides[s] = parent;
                self.out.skip(if parent.is_none() { "mid_override_dropped" } else { "mid_override_to_parent" });
            }
        }
        self.out.instances = insts;
    }

    fn drop_below_kill_z(&mut self) {
        for inst in &mut self.out.instances {
            let Some(m) = self.out.meshes.get(&inst.mesh) else { continue };
            if inst.world.is_empty() || m.summary.is_none() {
                continue;
            }
            let before = inst.world.len();
            inst.world.retain(|w| world_aabb(m.origin, m.extent, w).1.z >= KILL_Z);
            let d = before - inst.world.len();
            if d > 0 {
                *self.out.skipped.entry("below_killz".into()).or_default() += d;
                inst.culled += d;
            }
        }
        for m in self.out.meshes.values_mut() {
            m.used = false;
        }
        for inst in &self.out.instances {
            if inst.world.is_empty() {
                continue;
            }
            for k in std::iter::once(inst.mesh.clone()).chain(inst.season_meshes.iter().filter(|(_, p)| !p.is_empty()).map(|(_, p)| p.to_ascii_lowercase())) {
                if let Some(m) = self.out.meshes.get_mut(&k)
                    && m.summary.is_some()
                {
                    m.used = true;
                }
            }
        }
    }

    /// Highest collision triangle straight below `at` (UE cm), searched from
    /// `at.z + above` down to `at.z − below` (hlconv `GroundBelow`, LOD0 of colliding instances).
    pub fn ground_below(&self, at: D3, above: f64, below: f64) -> Option<f64> {
        let top = at.z + above;
        let mut best: Option<f64> = None;
        let mut full: HashMap<String, Option<StaticMesh>> = HashMap::new();
        for inst in self.out.instances.iter().filter(|i| i.collision && !i.world.is_empty()) {
            let Some(m) = self.out.meshes.get(&inst.mesh) else { continue };
            for w in &inst.world {
                let (lo, hi) = world_aabb(m.origin, m.extent, w);
                if at.x < lo.x || at.x > hi.x || at.y < lo.y || at.y > hi.y || lo.z > top || hi.z < at.z - below {
                    continue;
                }
                let mesh = full.entry(inst.mesh.clone()).or_insert_with(|| super::splinemesh::decode(self.p, &m.path).ok());
                let Some(mesh) = mesh.as_ref() else { continue };
                let Some(lod) = mesh.lods.iter().find(|l| !l.positions.is_empty() && !l.indices.is_empty()) else { continue };
                let wv: Vec<D3> = lod.positions.iter().map(|v| w.apply(D3::from_f32(*v))).collect();
                for t in lod.indices.as_chunks::<3>().0 {
                    if let Some(z) = ray_down_hit(wv[t[0] as usize], wv[t[1] as usize], wv[t[2] as usize], at.x, at.y)
                        && z <= top
                        && z >= at.z - below
                        && best.is_none_or(|b| z > b)
                    {
                        best = Some(z);
                    }
                }
            }
        }
        best
    }
}

fn ray_down_hit(a: D3, b: D3, c: D3, x: f64, y: f64) -> Option<f64> {
    let d = (b.y - c.y) * (a.x - c.x) + (c.x - b.x) * (a.y - c.y);
    if d.abs() < 1e-9 {
        return None;
    }
    let l1 = ((b.y - c.y) * (x - c.x) + (c.x - b.x) * (y - c.y)) / d;
    let l2 = ((c.y - a.y) * (x - c.x) + (a.x - c.x) * (y - c.y)) / d;
    let l3 = 1.0 - l1 - l2;
    if l1 < 0.0 || l2 < 0.0 || l3 < 0.0 {
        return None;
    }
    Some(l1 * a.z + l2 * b.z + l3 * c.z)
}

/// `UInstancedStaticMeshComponent::PerInstanceSMData` (HL layout): skips the
/// `UStaticMeshComponent` native data (LODData) first. Returns the instance matrices.
pub fn per_instance_data(o: &Object) -> Result<Vec<[f32; 16]>> {
    let mut r = Reader::at(&o.bytes, o.native_pos);
    if r.remaining() == 0 {
        return Ok(vec![]);
    }
    // UStaticMeshComponent::LODData
    let n = r.count(2)?;
    for _ in 0..n {
        let (g, c) = (r.u8()?, r.u8()?);
        if g & 2 == 0 {
            r.skip(16)?; // MapBuildDataId
        }
        if c & 1 == 0 && r.u8()? == 1 {
            // FColorVertexBuffer override colours
            let (cg, _) = (r.u8()?, r.u8()?);
            let _stride = r.i32()?;
            let nv = r.i32()?;
            if cg & 2 == 0 && nv > 0 {
                r.bulk_array()?;
            }
        }
    }
    let _cooked = r.bool32()?;
    let _elem = r.i32()?;
    let count = r.i32()?;
    anyhow::ensure!((0..=10_000_000).contains(&count), "bad instance count {count}");
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut m = [0f32; 16];
        for x in &mut m {
            *x = r.f32()?;
        }
        // Affine FMatrix: last column (0, 0, 0, 1).
        anyhow::ensure!(m[3] == 0.0 && m[7] == 0.0 && m[11] == 0.0 && m[15] == 1.0, "instance {i}: not an affine matrix (misaligned element)");
        // HL: each element carries a TArray<int32> after the matrix (count + values).
        // (CUE4Parse skips 4 more bytes here, which misaligns every element after the first.)
        let extra = r.i32()?;
        anyhow::ensure!((0..=4096).contains(&extra), "bad per-instance extra count {extra}");
        r.skip(extra as usize * 4)?;
        out.push(m);
    }
    Ok(out)
}

/// Convenience: gather the given umaps into one [`Gathered`] (hlconv `level` / world tier).
/// A WorldFX preset row (`FWorldFXPreset`: `NiagaraSystem` / `CascadeSystem` soft paths, their
/// `*CullingDistanceMeters`, `Rule.Name`, `NiagaraInitializers`) → a [`LevelVfx`] without
/// placement (`world` identity, `source` empty). `None` when the row plays no system (audio only).
pub fn vfx_from_row(row: &Properties) -> Option<LevelVfx> {
    let soft = |p: &Properties, k: &str| p.soft(k).map(|s| s.split('.').next().unwrap_or(s).to_owned()).filter(|s| s.starts_with('/'));
    // Preset rows hold the fields flat; an inline `WorldFXComponent.WorldFX` (`WorldFXFull`)
    // nests them per kind (`NiagaraFX`, `CascadeFX`).
    let niagara = row.strukt("NiagaraFX").unwrap_or(row);
    let cascade = row.strukt("CascadeFX").unwrap_or(row);
    let (kind, system, cull, src) = if let Some(s) = soft(niagara, "NiagaraSystem") {
        ("niagara", s, niagara.f32("NiagaraCullingDistanceMeters"), niagara)
    } else if let Some(s) = soft(cascade, "CascadeSystem") {
        ("cascade", s, cascade.f32("CascadeCullingDistanceMeters"), cascade)
    } else {
        return None;
    };
    let rule = row.strukt("Rule").and_then(|r| r.name("Name")).filter(|n| !n.is_empty() && *n != "None").map(str::to_owned);
    let user = if kind == "niagara" { src.strukt("NiagaraInitializers").map(vfx_initializers).unwrap_or_default() } else { src.array("CascadeInstanceParameters").map(cascade_params).unwrap_or_default() };
    Some(LevelVfx { kind, system, world: Xf::IDENTITY, preset: None, rule, cull_m: cull.filter(|c| *c > 0.0).unwrap_or(0.0), user, source: String::new(), actor_class: String::new(), volume: None })
}

/// HL's Cascade instance parameters (`FParticleSysParam`: a `ParticleSystemComponent`'s
/// `InstanceParameters`, a WorldFX preset's `CascadeInstanceParameters`) → `(name, floats)` as
/// `cascade::dist::Params` reads them: scalar 1, random scalar 2 (high, low), vector 3, colour 4
/// (linear), random vector 6 (high xyz, low xyz). Actor / material parameters are not values.
pub fn cascade_params(list: &[Value]) -> Vec<(String, Vec<f32>)> {
    let mut out: Vec<(String, Vec<f32>)> = vec![];
    for p in list.iter().filter_map(Value::as_struct) {
        let Some(name) = p.name("Name").filter(|n| !n.is_empty() && *n != "None") else { continue };
        let ty = p.name("ParamType").map(|t| t.rsplit("::").next().unwrap_or(t)).unwrap_or("PSPT_None");
        let v3 = |k: &str| match p.get(k) {
            Some(Value::Vector(v)) => *v,
            _ => [0.0; 3],
        };
        let vals = match ty {
            "PSPT_Scalar" => vec![p.f32("Scalar").unwrap_or(0.0)],
            "PSPT_ScalarRand" => vec![p.f32("Scalar").unwrap_or(0.0), p.f32("Scalar_Low").unwrap_or(0.0)],
            "PSPT_Vector" => v3("Vector").to_vec(),
            "PSPT_VectorRand" => [v3("Vector"), v3("Vector_Low")].concat(),
            "PSPT_Color" => match p.get("Color") {
                // FColor (sRGB) → FLinearColor, as UE converts it.
                Some(Value::Color(c)) => {
                    let lin = |x: u8| {
                        let c = x as f32 / 255.0;
                        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
                    };
                    vec![lin(c[0]), lin(c[1]), lin(c[2]), c[3] as f32 / 255.0]
                }
                _ => continue,
            },
            _ => continue,
        };
        match out.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some(slot) => slot.1 = vals,
            None => out.push((name.to_owned(), vals)),
        }
    }
    out
}

/// HL's `NiagaraHelpersInitializers` (`Floats`, `Bools`, `Integers`, `LinearColors`, `Vectors`:
/// `{Variable, Value}`; a variable is a name or `{Name}`) → user parameters (`User.X` → floats;
/// ints and bools as their bits, Niagara bools as masks).
pub fn vfx_initializers(init: &Properties) -> Vec<(String, Vec<f32>)> {
    let mut user: Vec<(String, Vec<f32>)> = vec![];
    for list in ["Floats", "Bools", "Integers", "LinearColors", "Vectors"] {
        for el in init.array(list).unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let var = el.name("Variable").or_else(|| el.strukt("Variable").and_then(|v| v.name("Name")));
            let Some(var) = var.filter(|n| !n.is_empty() && *n != "None") else { continue };
            let vals: Vec<f32> = match el.get("Value") {
                Some(Value::Float(f)) => vec![*f],
                Some(Value::Double(d)) => vec![*d as f32],
                Some(Value::Bool(b)) => vec![f32::from_bits(if *b { u32::MAX } else { 0 })],
                Some(Value::Int(i)) => vec![f32::from_bits(*i as i32 as u32)],
                Some(Value::LinearColor(c)) | Some(Value::Vector4(c)) => c.to_vec(),
                Some(Value::Vector(v)) => v.to_vec(),
                _ => continue,
            };
            // Unprefixed names are user parameters (HL's DHL presets: `Radius`, `SpawnRate`).
            let name = if var.contains('.') { var.to_owned() } else { format!("User.{var}") };
            match user.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = vals,
                None => user.push((name, vals)),
            }
        }
    }
    user
}

pub fn gather_tier(p: &Provider, umaps: &[String], opts: Options, hints: HashMap<String, String>) -> Result<Gathered> {
    let mut g = Gatherer::new(p, opts);
    g.streamer_hints = hints;
    for u in umaps {
        g.gather(u);
    }
    g.finish();
    Ok(g.out)
}

/// The yaw (deg, UE) of a transform's rotation.
pub fn yaw_of(x: &Xf) -> f64 {
    DQ::yaw_deg(x.r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// stab-1: HL's invisible floors are recognised by their asset path; drawn meshes are not.
    #[test]
    fn collision_mesh_paths() {
        for yes in [
            "/Game/Environment/Hogsmeade/Common/Collision/Terrain/SM_HM_Streets_Plaza_BB_COL",
            "/Game/Environment/Hogsmeade/Common/Collision/GroundSurfaces/SM_HM_Plaza_Fountain_Steps_COL",
            "/Game/Env/SM_Bridge_COL.SM_Bridge_COL",
            "/Game/Env/SM_Path_Blocker_A",
        ] {
            assert!(is_collision_mesh_path(yes), "{yes}");
        }
        for no in ["/Game/Environment/Hogsmeade/SM_HM_PlazaMain_A", "/Game/Env/SM_Column_A", "/Game/Env/SM_Colour_Swatch", "/Game/Env/SM_Cola_Bottle"] {
            assert!(!is_collision_mesh_path(no), "{no}");
        }
    }

    #[test]
    fn ray_hits_triangle_interior() {
        let z = ray_down_hit(D3::new(0.0, 0.0, 1.0), D3::new(10.0, 0.0, 1.0), D3::new(0.0, 10.0, 3.0), 1.0, 1.0).unwrap();
        assert!((z - 1.2).abs() < 1e-9);
        assert!(ray_down_hit(D3::new(0.0, 0.0, 1.0), D3::new(10.0, 0.0, 1.0), D3::new(0.0, 10.0, 3.0), 9.0, 9.0).is_none());
    }

    /// Pawn blocking by collision profile: HL's own invisible-wall profile blocks, its overlap /
    /// spell profiles don't, unknown ones are left to the caller (counted, not kept).
    #[test]
    fn blocker_profiles() {
        for yes in ["BlockOnlyPawns", "InvisibleWall", "InvisibleWallDynamic", "BlockAll", "Custom", "BlockAllOverlapCamera"] {
            assert_eq!(profile_blocks_pawn(yes), Some(true), "{yes}");
        }
        for no in ["OverlapOnlyPlayer", "Spell", "Trigger", "NoCollision", "OverlapAllDynamic"] {
            assert_eq!(profile_blocks_pawn(no), Some(false), "{no}");
        }
        assert_eq!(profile_blocks_pawn("Audio_Reverb"), None);
    }

    /// Trigger capsules / spheres become hulls of the right size (UE `CapsuleHalfHeight` includes the caps).
    #[test]
    fn capsule_hull_extents() {
        let pts = capsule_points(50.0, 200.0);
        let (lo, hi) = pts.iter().fold((D3::new(1e9, 1e9, 1e9), D3::new(-1e9, -1e9, -1e9)), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
        assert!((hi.z - 200.0).abs() < 1e-6 && (lo.z + 200.0).abs() < 1e-6, "{lo:?} {hi:?}");
        assert!((hi.x - 50.0).abs() < 1e-6 && (lo.y + 50.0).abs() < 1.0, "{lo:?} {hi:?}");
        let sphere = capsule_points(30.0, 30.0);
        assert!(sphere.iter().all(|p| p.len() <= 30.0 + 1e-6));
        assert_eq!(box_corners(D3::new(1.0, 2.0, 3.0)).len(), 8);
    }

    /// Real install (skipped without one), rc89: the HN_AU moon bridge's walkable deck is HL's hidden
    /// `HISM_19Cube` (19 `/Engine/BasicShapes/Cube` instances, `bVisible = false`, `BlockAll`) under
    /// visual pieces that have `NoCollision`. It is kept as collision only (never drawn); the visual
    /// slates stay collision-free, as in HL. `OPENHL_HIDDEN_SHAPE_COLLISION=0` is the old drop.
    #[test]
    fn moon_bridge_deck_is_its_hidden_cubes() {
        let Ok(install) = crate::locate::find_install() else {
            eprintln!("no HL install: skipped");
            return;
        };
        let p = Provider::for_install(&install).expect("provider");
        let origin = D3::new(354430.0, -443246.0, -83000.0);
        let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin, no_placement: false });
        let m = "/Game/Levels/Overland/SubLevels/HN_AU_Feature_MoonBridge_01";
        assert!(g.gather(m).is_some(), "{m}: {:?}", g.out.missing);
        g.finish();
        let cubes = g.out.instances.iter().find(|i| i.source.ends_with(".HISM_19Cube")).expect("the bridge's hidden cubes");
        assert!(cubes.collision_only && cubes.collision, "cubes: collision_only {} collision {}", cubes.collision_only, cubes.collision);
        assert_eq!(cubes.world.len(), 19);
        let slates = g.out.instances.iter().find(|i| i.source.contains("TheSlate_B_c")).expect("deck slates");
        assert!(!slates.collision && !slates.collision_only, "the visual slates have NoCollision in HL");
        assert!(g.out.skipped.get("hidden_shape_collision_kept").copied().unwrap_or(0) >= 1);
    }

    /// Real install (skipped without one): the Viaduct Courtyard lower terrace where the owner walked
    /// off over the harbour (docs/design/asset-gaps.md). The edge rail `SM_HW_LowerRail_A_EXT` is a 17 cm
    /// kerb in HL itself (the base mesh's bounds), and the bend keeps that cross-section; the edge is
    /// guarded by the 1.37 m `SM_HW_VC_OuterWallRoundedCorner_BumpOut` parapet, not by a volume: the
    /// region has no `BlockingVolume`, and its five invisible walls (`Collision_Box/Capsule_Player_*`)
    /// stand elsewhere.
    #[test]
    fn viaduct_terrace_rail_and_blockers() {
        let Ok(install) = crate::locate::find_install() else {
            eprintln!("no HL install: skipped");
            return;
        };
        let p = Provider::for_install(&install).expect("provider");
        let origin = D3::new(354430.0, -443246.0, -83000.0);
        let mut g = Gatherer::new(&p, Options { world_mode: true, radius_cm: None, origin, no_placement: false });
        for m in ["/Game/Environment/Hogwarts/SUB_ViaductCourtyard/SUB_ViaductCourtyard_Ext", "/Game/Environment/Hogwarts/SUB_ViaductCourtyard/SUB_ViaductCourtyard_Tech"] {
            assert!(g.gather(m).is_some(), "{m}: {:?}", g.out.missing);
        }
        // The rail segment the owner stepped past: bent (its own pool mesh).
        let rail = g.out.instances.iter().find(|i| i.source.ends_with(":BP_OL_walkwayTrim_A36.NODE_AddSplineMeshComponent-0")).expect("rail segment");
        let path = g.out.meshes[&rail.mesh].path.clone();
        let (pkg, sp) = super::super::splinemesh::SplineParams::split(&path);
        assert!(pkg.ends_with("SM_HW_LowerRail_A_EXT") && sp.is_some(), "{path}");
        let bent = super::super::splinemesh::decode(&p, &path).expect("bent rail");
        let base = staticmesh::decode_summary(&p, pkg).expect("base rail");
        let (bent_h, base_h) = (2.0 * bent.extent[2] as f64, 2.0 * base.extent[2] as f64);
        assert!((bent_h - base_h).abs() < 1.0, "the bend changed the rail's height: {bent_h} vs {base_h} cm");
        assert!((15.0..20.0).contains(&bent_h), "HL's lower rail is a ~17 cm kerb, decoded {bent_h} cm");
        let span = (2.0 * bent.extent[0] as f64).hypot(2.0 * bent.extent[1] as f64);
        assert!(span > 400.0, "the segment spans its spline (~4.9 m), decoded {span} cm");
        // The parapet around the terrace corner: simple collision 1.3 m+ above the terrace floor.
        let wall = g.out.instances.iter().find(|i| i.mesh.ends_with("sm_hw_vc_outerwallroundedcorner_bumpout")).expect("bump-out parapet");
        let wall_mesh = staticmesh::decode_summary(&p, &g.out.meshes[&wall.mesh].path.clone()).expect("parapet mesh");
        let mut stats = crate::export::mesh::CollisionStats::default();
        let (shapes, trimesh, _) = crate::export::mesh::collision(&p, &wall_mesh, &mut stats);
        assert!(!trimesh && stats.boxes >= 8, "parapet collision: {stats:?}");
        let top = shapes
            .iter()
            .filter(|s| s["type"] == "box")
            .map(|s| {
                let f = |k: &str, i: usize| s[k][i].as_f64().unwrap_or(0.0);
                let q = DQ::new(f("rotation", 0), f("rotation", 1), f("rotation", 2), f("rotation", 3));
                let he = D3::new(f("half_extents", 0), f("half_extents", 1), f("half_extents", 2));
                box_corners(he).into_iter().map(|c| q.rotate(c).y + f("center", 1)).fold(f64::MIN, f64::max)
            })
            .fold(f64::MIN, f64::max);
        assert!(top > 1.3, "parapet collision top {top} m above its pivot (the terrace floor)");
        // Invisible blockers: no BlockingVolume in the region; HL's own invisible walls are kept.
        let count = |c: &str| g.out.blockers.iter().filter(|b| b.class == c).count();
        assert_eq!(count("BlockingVolume"), 0);
        assert_eq!((count("BP_TriggerBox_C"), count("BP_TriggerCapsule_C"), g.out.blockers.len()), (4, 1, 5), "{:?}", g.out.blockers.iter().map(|b| &b.source).collect::<Vec<_>>());
        // None of them stands at the rail (UE (364390, -463763) cm, 10 m).
        let rail_ue = D3::new(origin.x + 9650.0, origin.y - 20500.0, 0.0);
        for b in &g.out.blockers {
            let (lo, hi) = b.world_aabb();
            let d = (rail_ue.x - rail_ue.x.clamp(lo.x, hi.x)).hypot(rail_ue.y - rail_ue.y.clamp(lo.y, hi.y));
            assert!(d > 1000.0, "{} within {d} cm of the rail", b.source);
            assert!(b.hulls.iter().all(|h| h.len() >= 8), "{}", b.source);
        }
        eprintln!("viaduct: rail {bent_h:.1} cm (base {base_h:.1}), parapet top {top:.2} m, {} blockers", g.out.blockers.len());
    }

    #[test]
    fn known_classes() {
        assert_eq!(known_class("FoliageInstancedStaticMeshComponent"), Some(Known::Mesh { ism: true }));
        assert_eq!(known_class("StaticMeshComponent"), Some(Known::Mesh { ism: false }));
        assert_eq!(known_class("DominantSpotLightComponent"), Some(Known::Light(Some("point"))));
        assert_eq!(known_class("RectLightComponent"), Some(Known::Light(None)));
        assert_eq!(known_class("PhxStaticMeshComponent"), None);
    }

    fn props(v: Vec<(&str, Value)>) -> Properties {
        Properties(v.into_iter().map(|(n, value)| crate::props::Property { name: n.to_owned(), array_index: 0, value }).collect())
    }
    fn soft(s: &str) -> Value {
        Value::SoftObject { path: s.to_owned(), sub: String::new() }
    }
    fn init(var: &str, value: Value) -> Value {
        Value::Struct { ty: "x".into(), props: props(vec![("Variable", Value::Name(var.into())), ("Value", value)]) }
    }

    /// WorldFX preset rows as DT_WorldFXPreset_HogwartsNorth holds them (FireFlies, Waterfall_Mist,
    /// Chimney_Smoke_Radial) and an audio-only row.
    #[test]
    fn worldfx_preset_rows() {
        let fireflies = props(vec![
            ("Rule", Value::Struct { ty: "R".into(), props: props(vec![("Name", Value::Name("None".into()))]) }),
            ("CascadeSystem", soft("None")),
            ("NiagaraSystem", soft("/Game/VFX/Niagara/AmbientFX/VFX_NS_Fireflies.VFX_NS_Fireflies")),
            ("NiagaraCullingDistanceMeters", Value::Float(30.0)),
        ]);
        let v = vfx_from_row(&fireflies).unwrap();
        assert_eq!((v.kind, v.system.as_str(), v.cull_m, v.rule.as_deref()), ("niagara", "/Game/VFX/Niagara/AmbientFX/VFX_NS_Fireflies", 30.0, None));
        let mist = props(vec![("NiagaraSystem", soft("None")), ("CascadeSystem", soft("/Game/VFX/Particles/P_Waterfall_LargeMist.P_Waterfall_LargeMist")), ("CascadeCullingDistanceMeters", Value::Float(50.0))]);
        let v = vfx_from_row(&mist).unwrap();
        assert_eq!((v.kind, v.cull_m), ("cascade", 50.0));
        assert!(v.user.is_empty());
        // A Cascade preset's instance parameters (`DT_WorldFXPreset_*`: `SpawnRate` 5).
        let param = |name: &str, ty: &str, extra: Vec<(&str, Value)>| {
            let mut v = vec![("Name", Value::Name(name.into())), ("ParamType", Value::Name(ty.into()))];
            v.extend(extra);
            Value::Struct { ty: "ParticleSysParam".into(), props: props(v) }
        };
        let mist = props(vec![
            ("CascadeSystem", soft("/Game/VFX/Particles/P_Waterfall_LargeMist.P_Waterfall_LargeMist")),
            (
                "CascadeInstanceParameters",
                Value::Array(vec![
                    param("SpawnRate", "EParticleSysParamType::PSPT_Scalar", vec![("Scalar", Value::Float(5.0))]),
                    param("SprayDensity", "PSPT_ScalarRand", vec![("Scalar", Value::Float(2.0)), ("Scalar_Low", Value::Float(1.0))]),
                    param("Tint", "PSPT_Color", vec![("Color", Value::Color([255, 0, 0, 255]))]),
                    param("Owner", "PSPT_Actor", vec![]),
                ]),
            ),
        ]);
        let v = vfx_from_row(&mist).unwrap();
        assert_eq!(v.user, vec![("SpawnRate".to_owned(), vec![5.0]), ("SprayDensity".to_owned(), vec![2.0, 1.0]), ("Tint".to_owned(), vec![1.0, 0.0, 0.0, 1.0])]);
        let smoke = props(vec![
            ("Rule", Value::Struct { ty: "R".into(), props: props(vec![("Name", Value::Name("OnlyNight".into()))]) }),
            ("NiagaraSystem", soft("/Game/VFX/X/VFX_NS_ChimneySmoke.VFX_NS_ChimneySmoke")),
            (
                "NiagaraInitializers",
                Value::Struct {
                    ty: "I".into(),
                    props: props(vec![
                        ("Floats", Value::Array(vec![init("User.Initial Velocity", Value::Float(50.0)), init("SpawnRate", Value::Float(150.0))])),
                        ("Bools", Value::Array(vec![init("User.Emit Radially", Value::Bool(true))])),
                        ("Integers", Value::Array(vec![init("User.Count", Value::Int(3))])),
                    ]),
                },
            ),
        ]);
        let v = vfx_from_row(&smoke).unwrap();
        assert_eq!(v.rule.as_deref(), Some("OnlyNight"));
        assert_eq!(v.cull_m, 0.0);
        assert_eq!(v.user[0], ("User.Initial Velocity".to_owned(), vec![50.0]));
        assert_eq!(v.user[1].0, "User.SpawnRate");
        assert_eq!(v.user[2].1[0].to_bits(), u32::MAX);
        assert_eq!(v.user[3].1[0].to_bits(), 3);
        let audio = props(vec![("NiagaraSystem", soft("None")), ("CascadeSystem", soft("None"))]);
        assert!(vfx_from_row(&audio).is_none());
        // An inline `WorldFXComponent.WorldFX` (SUB_HM_FX's Zonko fireworks) nests per kind.
        let inline = props(vec![("NiagaraFX", Value::Struct { ty: "WorldFXNiagaraSystem".into(), props: props(vec![("NiagaraSystem", soft("/Game/VFX/Kits/Hogsmeade/VFX_NS_Zonko_ShopFireworks.VFX_NS_Zonko_ShopFireworks"))]) })]);
        assert_eq!(vfx_from_row(&inline).unwrap().system, "/Game/VFX/Kits/Hogsmeade/VFX_NS_Zonko_ShopFireworks");
        // Local initializers: colour variables are `{Name}` structs; a later value replaces.
        let named = Value::Struct { ty: "N".into(), props: props(vec![("Name", Value::Name("User.ParticleColor".into()))]) };
        let local = props(vec![
            ("Floats", Value::Array(vec![init("User.spawnRate", Value::Float(2.0)), init("User.spawnRate", Value::Float(4.0))])),
            ("LinearColors", Value::Array(vec![Value::Struct { ty: "C".into(), props: props(vec![("Variable", named), ("Value", Value::LinearColor([1.0, 0.5, 0.25, 1.0]))]) }])),
        ]);
        let u = vfx_initializers(&local);
        assert_eq!(u, vec![("User.spawnRate".to_owned(), vec![4.0]), ("User.ParticleColor".to_owned(), vec![1.0, 0.5, 0.25, 1.0])]);
    }
}
