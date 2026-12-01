//! World loading: converted levels (docs/design/M2-level-format.md) and the
//! streamed world (docs/design/M2.5-world-format.md) → Bevy entities + avian
//! static colliders.
//!
//! - **Tiers** ([`tier`]): the loader. Any number of level dirs ("tiers", tagged by
//!   `(region, detail|proxy)`) load/unload independently: async parse, budgeted
//!   spawning, per-mesh LOD by UE screen size, foliage cull, optional colliders,
//!   layer-loader plugins (terrain.json, water.json, ...). See its module docs for
//!   the API.
//! - **Single level** ([`LoadLevel`]): one tier, unbudgeted, replacing everything;
//!   progress and results in [`LevelState`] (the M2 behaviour).
//! - **World** ([`stream`]): [`stream::LoadWorld`] reads world.json and streams
//!   regions around a focus point; it also drives [`LevelState`] so the level
//!   inspector and play mode work unchanged.
//! - **Assets.** Level directories are reached through asset sources registered
//!   before `DefaultPlugins` ([`register_sources`]); by default one source covers
//!   `%LOCALAPPDATA%\OpenHL`, so every cached level / world (and the scratch test
//!   dirs) can be loaded at runtime. Each unique mesh glb is loaded once. The glb's
//!   own meshes are spawned directly (no per-instance scene hierarchy): one entity
//!   per (instance, LOD, primitive) sharing the `Mesh` handle, so Bevy's automatic
//!   batching / GPU preprocessing draws repeated meshes as instanced multi-draws.
//! - **Materials.** Entities carry `GltfMaterialName` (the slot's MI name, or the
//!   instance override) and [`crate::hlmaterial`] builds and shares one
//!   `StandardMaterial` per name — the M1 path, including the glTF-load mesh
//!   cleanup. The tier's `materials/` dir (under `asset_root`) is added to the
//!   material library; unused materials/textures are released after unloads.
//! - **Mirrored instances** (negative scale determinant) use a copy of the mesh
//!   with reversed triangle winding, since the GPU cull mode ignores the sign.
//! - **Collision.** One `RigidBody::Static` entity per instance transform, built
//!   from the sidecar's simple shapes (see [`colliders`]) or a trimesh of the glb
//!   (cached per mesh, built on a background task; the instance scale is applied by
//!   avian, exactly). Skipped when the instance has `collision: false`.
//! - **Lights.** See [`light_units`] for the UE → Bevy mapping. A default sun and
//!   ambient are added when the look-owning tier has no directional/sky light. HL's
//!   shadow-casting point/spot lights are [`LocalShadowCaster`]s: only the nearest few
//!   render shadow maps ([`LocalShadowSettings`], docs/design/performance.md).
//!
//! `WorldPlugin` never adds `PhysicsPlugins`; the app does.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

// The tier/stream/inspect/colliders loader reads level dirs straight off the game
// install's cache through `std::fs` (and, for `level`/`play`, hlassets); none of that
// exists in a browser. The web build (docs/design/web-client.md) keeps only the
// tier-independent bits below (`LevelState`/`light_units`) that `render::gi`/`render::sky`
// read to decide sky and exposure — they default to `LevelPhase::Idle` in the viewer.
// colliders is plain avian3d geometry math (no fs); render::gi/sky need its
// `ShapeCounts` via `LevelStats`, so it stays universal unlike the loader below.
pub mod colliders;
// M2.6 area streaming: HL's volume sets drive interiors, visibility and the door gate.
#[cfg(not(target_arch = "wasm32"))]
pub mod areas;
// `--direct`: tiers straight from the game install (docs/design/runtime-assets.md).
#[cfg(not(target_arch = "wasm32"))]
pub mod direct;
// rc163-mem2: directory asset sources read each file whole (no 8 MiB pipe per open file).
#[cfg(not(target_arch = "wasm32"))]
pub mod filesrc;
pub mod floors;
#[cfg(not(target_arch = "wasm32"))]
pub mod inspect;
#[cfg(not(target_arch = "wasm32"))]
pub mod stream;
#[cfg(not(target_arch = "wasm32"))]
pub mod tier;
// Out-of-range LOD entities leave the per-frame ECS work (default on; `OPENHL_LOD_PARK=0` off).
#[cfg(not(target_arch = "wasm32"))]
pub mod lodpark;
// rc176: HL's level dither for region tier swaps (vendored bevy_pbr `OpenhlMeshFade`).
#[cfg(not(target_arch = "wasm32"))]
pub mod fade;
// Flight smoothness meter: frame percentiles and pop counters while flying (`flightstats:`).
#[cfg(not(target_arch = "wasm32"))]
pub mod flightstats;
// Far lake-LOD planes hidden where the water layer draws the lake.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod water_proxy;
// M4d seasons & holidays: season state, environment parameters, seasonal streaming.
#[cfg(not(target_arch = "wasm32"))]
pub mod seasons;
// Level-placed VFX (fireflies, mist, dust, swarms) from each tier's `vfx.json`, played by HL's Niagara runtime.
#[cfg(not(target_arch = "wasm32"))]
pub mod levelfx;
// RC35 missing-trees census (`OPENHL_TREE_CENSUS=x,z,r[,substr|..]`, off by default).
#[cfg(not(target_arch = "wasm32"))]
pub mod treecensus;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use bevy::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use bevy::light::CascadeShadowConfigBuilder;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use crate::hlmaterial;
use colliders::ShapeCounts;
#[cfg(not(target_arch = "wasm32"))]
use tier::TierMember;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Registers one asset source per level root directory (default: `%LOCALAPPDATA%\OpenHL`
/// plus anything in `extra`). Must run before `DefaultPlugins`; add the returned
/// plugin after them (and after `hlmaterial`'s plugin).
#[cfg(not(target_arch = "wasm32"))]
pub fn register_sources(app: &mut App, extra: &[PathBuf]) -> WorldPlugin {
    register_sources_with(app, extra, false)
}

/// [`register_sources`] for the player launcher, whose window opens before direct mode is
/// on (`direct::register_source_deferred`).
#[cfg(not(target_arch = "wasm32"))]
pub fn register_sources_deferred(app: &mut App) -> WorldPlugin {
    register_sources_with(app, &[], true)
}

#[cfg(not(target_arch = "wasm32"))]
fn register_sources_with(app: &mut App, extra: &[PathBuf], deferred: bool) -> WorldPlugin {
    let mut roots: Vec<PathBuf> = default_root().into_iter().collect();
    for d in extra {
        if let Ok(a) = std::path::absolute(d)
            && !roots.iter().any(|r| a.starts_with(r))
        {
            roots.push(a);
        }
    }
    let mut out = vec![];
    // Direct mode: the runtime world resolves through `hl://` (listed first so it wins).
    let direct_root = if deferred { direct::register_source_deferred(app) } else { direct::register_source(app) };
    if let Some(root) = direct_root {
        out.push((direct::SOURCE.to_owned(), root));
    }
    for (i, d) in roots.into_iter().enumerate() {
        let name = format!("hlworld{i}");
        // (rc163-mem2: whole-file reads; a dungeon's tier loads through these roots.)
        app.register_asset_source(name.clone(), filesrc::source(&d));
        out.push((name, d));
    }
    WorldPlugin { roots: out }
}

/// `%LOCALAPPDATA%\OpenHL` (cache + scratch live under it).
#[cfg(not(target_arch = "wasm32"))]
pub fn default_root() -> Option<PathBuf> {
    shared::paths::openhl_home()
}

#[cfg(not(target_arch = "wasm32"))]
pub struct WorldPlugin {
    /// (asset source name, root dir).
    roots: Vec<(String, PathBuf)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Plugin for WorldPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<LoadLevel>()
            .insert_resource(Roots(self.roots.clone()))
            .init_resource::<LevelState>()
            .init_resource::<WorldSettings>()
            .init_resource::<LocalShadowSettings>()
            .init_resource::<AtmosphereMediaKeepAlive>()
            .add_systems(Update, (choose_shadow_budget, assign_local_shadows).chain())
            .init_resource::<bevy::pbr::PointShadowInvalidations>()
            .add_systems(PostUpdate, shadow_cache_invalidations.after(bevy::transform::TransformSystems::Propagate));
        if !app.is_plugin_added::<crate::perf::PerfPlugin>() {
            app.add_plugins(crate::perf::PerfPlugin);
        }
        tier::build(app);
        stream::build(app);
        areas::build(app);
        seasons::build(app);
        flightstats::build(app);
        levelfx::build(app);
        treecensus::build(app);
    }

    fn finish(&self, app: &mut App) {
        assert!(
            app.is_plugin_added::<hlmaterial::HlMaterialPlugin>(),
            "WorldPlugin needs hlmaterial::HlMaterialPlugin (hlmaterial::register_sources)"
        );
    }
}

/// Loader settings (insert before the `LoadLevel` to change them).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Clone, Debug, Default)]
pub struct WorldSettings {
    /// Level texture size cap (pixels per side; see [`hlmaterial::add_dir`]).
    /// `None` (default): GPU-ready KTX2 caches load at full size (BCn is 4-8x
    /// smaller than RGBA8), legacy PNG caches keep a 1024 px cap (as RGBA8 the
    /// courtyard's ~1000 textures would need ~24 GiB). `Some(0)`: no cap at all;
    /// `Some(n)`: at most `n` px for both.
    pub max_texture: Option<u32>,
}

/// Load (replacing any loaded level or world tiers) the level in `dir` (the folder holding level.json).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Message, Clone, Debug)]
pub struct LoadLevel {
    pub dir: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LevelPhase {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

/// Progress and results of the current level (or, in world mode, of the initial
/// streamed set around the start point).
#[derive(Resource, Default, Debug)]
pub struct LevelState {
    pub phase: LevelPhase,
    pub dir: Option<PathBuf>,
    pub name: String,
    /// Player start position (glb/Bevy space, feet) and facing (Bevy yaw about +Y, radians,
    /// 0 = looking down −Z).
    pub player_start: Option<(Vec3, f32)>,
    /// World bounds of everything rendered.
    pub bounds: Option<(Vec3, Vec3)>,
    pub stats: LevelStats,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LevelStats {
    pub meshes: usize,
    pub meshes_failed: usize,
    /// Placed transforms (sum over instance records).
    pub instances: usize,
    pub instance_records: usize,
    pub mirrored: usize,
    /// Rendered entities (instances × LODs × primitives).
    pub render_entities: usize,
    /// Static translucent parts baked into merged cell meshes (tier::MERGE_CELL_M).
    pub merged_parts: usize,
    /// Instances drawn by the cache's static merge meshes (rt format v8, `hlassets::export::merge`).
    pub merged_instances: usize,
    /// Parts in distance-streamed cells (spawned only within their reach).
    pub streamed_parts: usize,
    pub materials: usize,
    pub material_overrides: usize,
    /// Static bodies spawned.
    pub bodies: usize,
    pub shapes: ShapeCounts,
    /// Instances using a trimesh collider / unique trimeshes built.
    pub trimesh_instances: usize,
    pub trimesh_meshes: usize,
    pub trimesh_failed: usize,
    pub no_collision_flag: usize,
    pub no_collision_data: usize,
    /// Instances of decorative trimesh fallbacks left without a collider (`colliders::decorative_trimesh`).
    pub decorative_trimesh: usize,
    pub lights: HashMap<String, usize>,
    pub default_sun: bool,
    pub default_ambient: bool,
    pub parse_ms: f32,
    /// LoadLevel → everything spawned (textures may still be baking).
    pub spawn_ms: f32,
    pub collider_ms: f32,
    pub warnings: Vec<String>,
}

impl std::fmt::Display for LevelStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = &self.shapes;
        writeln!(f, "meshes        : {} unique ({} failed)", self.meshes, self.meshes_failed)?;
        writeln!(
            f,
            "instances     : {} transforms in {} records ({} mirrored), {} render entities, {} materials ({} overridden slots)",
            self.instances, self.instance_records, self.mirrored, self.render_entities, self.materials, self.material_overrides
        )?;
        writeln!(
            f,
            "colliders     : {} static bodies | box {} sphere {} capsule {} convex {} (of which {} approximated from scaled primitives) failed {}",
            self.bodies, s.boxes, s.spheres, s.capsules, s.convex, s.approximated, s.failed
        )?;
        writeln!(
            f,
            "trimesh       : {} instances, {} unique meshes built ({} failed); no collision: {} flagged off, {} without data ({} decorative)",
            self.trimesh_instances, self.trimesh_meshes, self.trimesh_failed, self.no_collision_flag, self.no_collision_data, self.decorative_trimesh
        )?;
        let mut l: Vec<_> = self.lights.iter().filter(|(_, v)| **v > 0).map(|(k, v)| format!("{k} {v}")).collect();
        l.sort();
        writeln!(
            f,
            "lights        : {}{}{}",
            if l.is_empty() { "none".into() } else { l.join(", ") },
            if self.default_sun { " + default sun" } else { "" },
            if self.default_ambient { " + default ambient" } else { "" }
        )?;
        write!(
            f,
            "timing        : parse {:.0} ms, spawn {:.0} ms (colliders {:.0} ms)",
            self.parse_ms, self.spawn_ms, self.collider_ms
        )
    }
}

/// Marks every entity a level/tier spawned.
#[derive(Component)]
pub struct LevelEntity;

/// Collider bodies of the level (debug toggling, queries).
#[derive(Component)]
pub struct LevelCollider;

/// A level collider's pose (translation, rotation). Tier colliders are transform-free (avian
/// `Position` / `Rotation` only, `tier::spawn_level_collider`); object, stair, terrain and water
/// colliders keep their `Transform`, which is preferred when present.
pub fn collider_pose(tf: Option<&Transform>, pos: Option<&avian3d::prelude::Position>, rot: Option<&avian3d::prelude::Rotation>) -> Option<(Vec3, Quat)> {
    match (tf, pos, rot) {
        (Some(t), _, _) => Some((t.translation, t.rotation)),
        (None, Some(p), Some(r)) => Some((p.0, r.0)),
        _ => None,
    }
}

/// Query data for [`collider_pose`].
pub type ColliderPoseData = (Option<&'static Transform>, Option<&'static avian3d::prelude::Position>, Option<&'static avian3d::prelude::Rotation>);

/// The look-owning level's sun (authored or default): the day/night cycle drives it.
#[derive(Component)]
pub struct LevelSun;

/// A level light that fakes daylight (HL's untinted 10k–100k-lumen spots shining sun
/// into interiors, e.g. the Clock Tower's): the day/night cycle scales it with the sun.
/// `base` = its intensity (Bevy lm).
#[derive(Component, Clone, Copy)]
pub struct DaylightFill {
    pub base: f32,
}

/// Lumens from which an untinted local light is treated as a [`DaylightFill`].
#[cfg(not(target_arch = "wasm32"))]
const DAYLIGHT_FILL_LM: f32 = 5000.0;

// ---------------------------------------------------------------------------
// Light units
// ---------------------------------------------------------------------------

/// UE → Bevy light units.
///
/// HL's lighting is physical: the courtyard's sun is 100 000 lux, local lights are
/// in candelas (the export's `ue_units`), sky light is an intensity scale. Legacy
/// UE4 "unitless" local lights convert as UE does
/// (ULocalLightComponent::GetUnitsConversionFactor): `1 unitless = 16/10000 cd`,
/// `lm = cd · 4π` for points, `lm = cd · 2π(1 − cos(outer half-angle))` for spots.
///
/// Bevy: point/spot `intensity` is luminous power (lm) of the equivalent isotropic
/// light (so Bevy lm = cd · 4π for both), directional `illuminance` is lux,
/// ambient `brightness` is cd/m². HL shows these through eye adaptation (daytime
/// ≈ EV100 13.5); Bevy's default camera is fixed at EV100 9.7. Rather than force
/// an exposure on whatever camera the game uses, every photometric value is
/// normalised by [`EXPOSURE_GAIN`] = 2^(9.7 − 13.5) ≈ 0.072, so the relative
/// balance stays physical: the 100 klux sun → ≈7.2 klux, an 8 cd lantern →
/// ≈7 lm (invisible by day, as in HL where those lights are also switched off).
pub mod light_units {
    use std::f32::consts::PI;

    /// 2^(9.7 − 13.5): Bevy's default camera EV100 minus HL's daytime exterior EV100.
    pub const EXPOSURE_GAIN: f32 = 0.071_794;
    pub const UNITLESS_TO_CANDELA: f32 = 16.0 / 10000.0;
    /// Directional illuminance clamp (Bevy lux, after the gain) so an odd sun stays usable.
    pub const SUN_LUX_RANGE: (f32, f32) = (1500.0, 40000.0);
    /// Sky light intensity 1 → this many cd/m² of ambient (no baked GI, so it
    /// stands in for bounce light too).
    pub const SKY_TO_AMBIENT: f32 = 250.0;
    /// With the sky atmosphere lighting the scene (its generated environment
    /// map is the sky light), the fraction of sunlit-ground luminance kept as a
    /// uniform ambient bounce fill (see `bounce_fill`).
    pub const BOUNCE_FILL: f32 = 0.1;

    /// Candela of a local light from its UE value and unit name.
    pub fn candela(intensity: f32, units: &str, spot_outer_half_deg: Option<f32>) -> f32 {
        match units.to_ascii_lowercase().as_str() {
            "candelas" | "candela" | "cd" => intensity,
            "lumens" | "lumen" | "lm" => match spot_outer_half_deg {
                Some(a) => intensity / (2.0 * PI * (1.0 - a.to_radians().cos()).max(1e-4)),
                None => intensity / (4.0 * PI),
            },
            // "ue" / "unitless" / anything else: UE4's legacy unitless.
            _ => intensity * UNITLESS_TO_CANDELA,
        }
    }

    /// Bevy point/spot `intensity` (lumens) for a UE local light.
    pub fn local_lumens(intensity: f32, units: &str, spot_outer_half_deg: Option<f32>) -> f32 {
        candela(intensity, units, spot_outer_half_deg) * 4.0 * PI * EXPOSURE_GAIN
    }

    /// A UE light with `bUseInverseSquaredFalloff` false lights `B x pow(1 - d^2/R^2, exp)` (units
    /// ignored; `DeferredLightingCommon.ush`). Bevy only has the inverse-square model: the candela
    /// that matches it at a third of the radius, `B (R/3)^2 (8/9)^exp` (R in m). RC41 audit item 6.
    pub fn non_inverse_candela(intensity: f32, radius_m: f32, exponent: f32) -> f32 {
        let d = radius_m.max(0.01) / 3.0;
        intensity.max(0.0) * d * d * (8.0f32 / 9.0).powf(exponent.max(0.0))
    }

    /// [`non_inverse_candela`] as Bevy lumens.
    pub fn non_inverse_lumens(intensity: f32, radius_m: f32, exponent: f32) -> f32 {
        non_inverse_candela(intensity, radius_m, exponent) * 4.0 * PI * EXPOSURE_GAIN
    }

    /// `OPENHL_NON_INVERSE_LIGHTS=0`: such lights keep the inverse-square reading of their units (pre-RC41).
    pub fn non_inverse_enabled() -> bool {
        static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *V.get_or_init(|| !std::env::var("OPENHL_NON_INVERSE_LIGHTS").is_ok_and(|v| v.trim() == "0"))
    }

    /// Bevy directional `illuminance` (lux) for a UE directional light (lux).
    pub fn sun_lux(intensity: f32) -> f32 {
        (intensity * EXPOSURE_GAIN).clamp(SUN_LUX_RANGE.0, SUN_LUX_RANGE.1)
    }

    /// [`sun_lux`] for a separate world's level directional (RC41 audit R2-3): no floor, the sanity
    /// max only (Pensieve_Tomb_1's is 3.14 UE lux; the floor lifted it +12.7 stops).
    /// `OPENHL_DUNGEON_SUN_FLOOR=1`: the floor everywhere (pre-RC41).
    pub fn sun_lux_separate(intensity: f32) -> f32 {
        if std::env::var("OPENHL_DUNGEON_SUN_FLOOR").is_ok_and(|v| v.trim() == "1") {
            return sun_lux(intensity);
        }
        (intensity * EXPOSURE_GAIN).clamp(0.0, SUN_LUX_RANGE.1)
    }

    /// Linear-ish RGB tint of a black body at `k` kelvin (Tanner Helland's fit),
    /// normalised so the brightest channel is 1.
    pub fn kelvin_rgb(k: f32) -> [f32; 3] {
        let t = (k.clamp(1000.0, 40000.0)) / 100.0;
        let r = if t <= 66.0 { 255.0 } else { 329.699 * (t - 60.0).powf(-0.133_205) };
        let g = if t <= 66.0 { 99.470_8 * t.ln() - 161.119_57 } else { 288.122_17 * (t - 60.0).powf(-0.075_514_85) };
        let b = if t >= 66.0 {
            255.0
        } else if t <= 19.0 {
            0.0
        } else {
            138.517_73 * (t - 10.0).ln() - 305.044_8
        };
        let c = [r, g, b].map(|x: f32| x.clamp(0.0, 255.0) / 255.0);
        let m = c.iter().copied().fold(1e-6, f32::max);
        c.map(|x| x / m)
    }
}

/// `[tx,ty,tz, qx,qy,qz,qw, sx,sy,sz]` (scale optional) → Transform.
pub(crate) fn parse_tf(t: &[f32]) -> Option<Transform> {
    if t.len() < 7 || t.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let q = Quat::from_xyzw(t[3], t[4], t[5], t[6]);
    let rotation = if q.length_squared() > 1e-8 { q.normalize() } else { Quat::IDENTITY };
    let scale = if t.len() >= 10 { Vec3::new(t[7], t[8], t[9]) } else { Vec3::ONE };
    Some(Transform { translation: Vec3::new(t[0], t[1], t[2]), rotation, scale })
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Clone)]
pub(crate) struct Roots(pub(crate) Vec<(String, PathBuf)>);

/// A strong [`Handle`] to every `ScatteringMedium` this session has ever created
/// (`spawn_tier_lights`), kept alive forever rather than let one get dropped the instant its
/// owning tier's entity despawns. Found live (backlog item 4, 2026-10-01): a dungeon round trip
/// is the first thing that fully reloads the world at runtime (`stream::LoadWorld`'s
/// `tiers.unload_all()`, a fresh owner tier building its own new atmosphere) in a live session,
/// and the old asset vanishing right as the new one appears crashed `bevy_pbr::atmosphere`'s
/// `prepare_atmosphere_bind_groups` (a render-world resource still momentarily pointing at the
/// freed `AssetId`). Each `ScatteringMedium` is a small baked LUT, not a scene asset, so leaking
/// one per world visited this session is an accepted, bounded cost — the same "nothing ever
/// unloads" simplification docs/design/dungeons.md already takes for dungeon instances themselves.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Default)]
pub(crate) struct AtmosphereMediaKeepAlive(pub(crate) Vec<Handle<bevy::light::atmosphere::ScatteringMedium>>);

#[cfg(not(target_arch = "wasm32"))]
impl Roots {
    /// Asset path prefix (`hlworldN://sub/dir/`) for a directory under a root.
    pub(crate) fn prefix(&self, dir: &Path) -> Option<String> {
        self.0.iter().find_map(|(name, root)| {
            let rel = dir.strip_prefix(root).ok()?;
            let rel = rel.to_string_lossy().replace('\\', "/");
            Some(if rel.is_empty() { format!("{name}://") } else { format!("{name}://{rel}/") })
        })
    }
}

// ---------------------------------------------------------------------------
// Lights and look (per tier)
// ---------------------------------------------------------------------------

/// A tier's lights. `owner` = the tier that owns the scene look (a single level,
/// or the world's global region): HL's sky/fog/post look, the atmosphere, and a
/// default sun/ambient when missing. Other tiers only add their own lights.
/// Every entity is tagged with `tag` so it unloads with the tier.
/// (Moved verbatim from the M2 `begin()`; only the tag/owner gating is new.)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn spawn_tier_lights(
    commands: &mut Commands,
    lights: &[Value],
    stats: &mut LevelStats,
    dir: &Path,
    origin_z: Option<f32>,
    tag: TierMember,
    owner: bool,
) {
    if !owner {
        spawn_lights(commands, lights, stats, None, tag, None);
        return;
    }
    // HL's sky/fog/post look (atmosphere.json from `hlconv atmosphere`, else built in).
    let look = crate::render::HlLook::load(dir);
    let has_sky = lights.iter().any(|l| l.get("type").and_then(Value::as_str) == Some("sky"));
    // A separate world (a dungeon, `rt/worlds/<key>`) has no sun unless its own levels place one:
    // HL's dungeons are lit by their own lights (Cairn_Dungeon_8: no DirectionalLight, no SkyLight).
    let defaults = if is_separate_world_dir(dir) && !dungeon_default_sun() { Defaults::Dungeon } else { Defaults::Overland };
    // RC41 audit R2-2: a dungeon's own SkyLight (SLS_SpecifiedCubemap / intensity 0: local and dark)
    // never brings the Overland atmosphere, its sky env map and the daylight bounce fill (+7.8 stops
    // in Cairn_2 / Pensieve_Tomb_1). `OPENHL_DUNGEON_SKYLIGHT_ATMOS=1`: as before.
    let atmosphere = has_sky && origin_z.is_some() && !crate::render::legacy() && (defaults == Defaults::Overland || dungeon_skylight_atmos());
    spawn_lights(commands, lights, stats, atmosphere.then_some(&look), tag, Some(defaults));
    if let (true, Some(z)) = (atmosphere, origin_z) {
        let look = look.clone();
        // Dungeon sky pass (2026-10-16): a separate world's own sky is tagged so cameras take it only
        // there (`render::sky::SeparateWorldSky`, `render::apply_cameras`).
        let separate_world = is_separate_world_dir(dir);
        commands.queue(move |world: &mut World| {
            let (sky, medium) = look.atmosphere_bundle(&mut world.resource_mut::<Assets<bevy::light::atmosphere::ScatteringMedium>>(), z);
            // Keep every `ScatteringMedium` this session ever created alive for good (see
            // `AtmosphereMediaKeepAlive`'s own doc): a dungeon round trip (docs/design/dungeons.md)
            // is the first thing that fully reloads the world (tiers::unload_all, a new owner tier
            // recreating its own atmosphere) in a live session, and letting the *old* asset actually
            // get freed the moment its entity despawns crashed `bevy_pbr::atmosphere`'s
            // `prepare_atmosphere_bind_groups` live (backlog item 4 verification pass,
            // 2026-10-01: "ScatteringMedium missing ... make sure the asset was not removed").
            world.resource_mut::<AtmosphereMediaKeepAlive>().0.push(medium);
            let mut sky_entity = world.spawn((sky, LevelEntity, tag));
            if separate_world {
                sky_entity.insert(crate::render::sky::SeparateWorldSky);
            }
        });
    }
    commands.insert_resource(look);
}

/// What a look owner adds when its own lights have no sun / sky light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Defaults {
    /// The Overland / a test level: an afternoon sun and a sky-blue ambient.
    Overland,
    /// A separate world (a dungeon): no sun, a dim neutral ambient ([`DUNGEON_AMBIENT_SCALE`]).
    Dungeon,
}

/// A dungeon's fallback ambient against the Overland's sky ambient: HL lights its dungeons with
/// their own lights; this only keeps an unlit corner from being pure black. RC40 render-152: 0.15
/// (37.5 cd/m2) sat ~5 stops above HL's dungeon exposure range (`PostProcessVolume_Occlusion`
/// EV100 -6..1.5; HL's dungeon probe bounce is < 2 raw against ~1,500 for sunlit ground, i.e.
/// ~0.1 %): 0.001 (0.25 cd/m2) still sat +2.3..+3 stops over every cave clamp (RC41 audit R2-1): 1e-4
/// (0.025 cd/m2), no longer scaled by the Overland's sky ambient (render::apply_sky_state). The real
/// fix is HL's WLightProbesVolumeComponent captures as the dungeon GI. (The RC41
/// GPU check at 0.01 still metered Cairn_Dungeon_8 at UE EV100 ~6 with the Overland GI hidden,
/// ~4 stops over its clamp: the fill alone.) `OPENHL_DUNGEON_AMBIENT=<scale>` overrides (0.15 = RC40).
const DUNGEON_AMBIENT_SCALE: f32 = 0.0001;

fn dungeon_ambient_scale() -> f32 {
    parse_ambient_scale(std::env::var("OPENHL_DUNGEON_AMBIENT").ok().as_deref())
}

fn parse_ambient_scale(v: Option<&str>) -> f32 {
    v.and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).map_or(DUNGEON_AMBIENT_SCALE, |v| v.min(1.0))
}

/// `OPENHL_DUNGEON_SKYLIGHT_ATMOS=1`: a dungeon's SkyLight brings the Overland atmosphere (pre-RC41).
fn dungeon_skylight_atmos() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_SKYLIGHT_ATMOS").is_ok_and(|v| v.trim() == "1"))
}

/// `OPENHL_DUNGEON_NIGHT_LIGHTS=1`: a dungeon's hidden lights switch on at night (pre-RC41).
fn dungeon_night_lights() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_NIGHT_LIGHTS").is_ok_and(|v| v.trim() == "1"))
}

/// Whether a tier dir belongs to a separate world (`<rt>/worlds/<key>/...`).
pub(crate) fn is_separate_world_dir(dir: &Path) -> bool {
    let parts: Vec<String> = dir.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    parts.windows(2).any(|w| w[0] == "worlds" && !w[1].is_empty())
}

/// `OPENHL_DUNGEON_DEFAULT_SUN=1`: dungeons get the Overland's default sun and sky ambient again (pre-RC40).
pub(crate) fn dungeon_default_sun() -> bool {
    std::env::var("OPENHL_DUNGEON_DEFAULT_SUN").is_ok_and(|v| v == "1")
}

/// `defaults`: add a default sun / ambient when the lights have none (look owner only).
#[cfg(not(target_arch = "wasm32"))]
fn spawn_lights(
    commands: &mut Commands,
    lights: &[Value],
    stats: &mut LevelStats,
    sky_look: Option<&crate::render::HlLook>,
    tag: TierMember,
    defaults: Option<Defaults>,
) {
    use light_units::*;
    let mut has_sun = false;
    let mut sky: Option<(Color, f32)> = None;
    // Shadow-casting local lights are expensive in Bevy; keep the brightest few.
    const MAX_LOCAL_SHADOWS: usize = 4;
    let mut locals: Vec<(f32, Entity)> = vec![];
    for l in lights {
        let kind = l.get("type").and_then(Value::as_str).unwrap_or("?").to_owned();
        *stats.lights.entry(kind.clone()).or_default() += 1;
        let f = |k: &str| l.get(k).and_then(Value::as_f64).map(|x| x as f32);
        let t: Vec<f32> = l
            .get("t")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).map(|x| x as f32).collect())
            .unwrap_or_default();
        let tf = match parse_tf(&t) {
            Some(mut tf) => {
                // UE lights shine along their +X (glb +X after conversion); Bevy lights
                // along local −Z, and R_y(−90°) maps −Z onto +X.
                tf.rotation *= Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2);
                tf.scale = Vec3::ONE;
                tf
            }
            None if kind == "sky" => Transform::default(),
            None => {
                stats.warnings.push(format!("{kind} light without a usable transform"));
                continue;
            }
        };
        let c = l.get("color").and_then(Value::as_array).map_or([1.0; 3], |a| {
            let g = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32;
            [g(0), g(1), g(2)]
        });
        // Accept 0-1 floats or 0-255 bytes; UE light colours are sRGB.
        let k = if c.iter().any(|x| *x > 1.0) { 1.0 / 255.0 } else { 1.0 };
        // Colour temperature multiplies the colour (UE bUseTemperature; the export
        // gives temperature_k when set).
        let temp = f("temperature_k").map_or([1.0; 3], kelvin_rgb);
        let color = Color::srgb(c[0] * k * temp[0], c[1] * k * temp[1], c[2] * k * temp[2]);
        let intensity = f("intensity").unwrap_or(0.0).max(0.0);
        // `ue_units` (Candelas/Lumens/Unitless) is the real unit; `intensity_units` is just "ue".
        let units = l
            .get("ue_units")
            .and_then(Value::as_str)
            .or_else(|| l.get("intensity_units").and_then(Value::as_str))
            .unwrap_or("unitless")
            .to_owned();
        // Hidden point/spot lights are HL's night-switched ones (its day/night controller shows
        // them after dusk); with the day/night cycle they spawn as `NightOnlyLight`s.
        let hidden = l.get("visible").and_then(Value::as_bool) == Some(false);
        // RC41 audit R2-4: only the Overland's hidden lights are dusk fixtures; a dungeon's are disabled
        // variants (Cairn_8 32, GobMine_07 25). `OPENHL_DUNGEON_NIGHT_LIGHTS=1`: as before.
        let night_only = hidden && matches!(kind.as_str(), "point" | "spot") && intensity > 0.0 && night_lights_enabled() && (defaults != Some(Defaults::Dungeon) || dungeon_night_lights());
        // ror-lighting: a separate world's visible zero-intensity local light is kept, hidden, for
        // HL's per-identity overrides (`render::sanctuary`: the Room of Requirement's roof spots are
        // 0 lm by default and 2 000 000 lm for the Magizoologist). `OPENHL_ROR_LIGHTING=0`: skipped.
        let dormant = !hidden
            && intensity <= 0.0
            && matches!(kind.as_str(), "point" | "spot")
            && defaults == Some(Defaults::Dungeon)
            && crate::render::sanctuary::enabled()
            && l.get("source").and_then(Value::as_str).is_some();
        if !dormant && ((hidden && !night_only) || (intensity <= 0.0 && kind != "sky")) {
            *stats.lights.entry(format!("{kind} (off/zero, skipped)")).or_default() += 1;
            *stats.lights.entry(kind.clone()).or_default() -= 1;
            continue;
        }
        let shadows = l.get("shadows").and_then(Value::as_bool).unwrap_or(false);
        let range = f("radius").filter(|r| *r > 0.0).unwrap_or(20.0);
        // RC41 audit item 6: UE's non-inverse-square falloff (absent = inverse square).
        let non_inverse = non_inverse_enabled() && l.get("inverse_squared").and_then(Value::as_bool) == Some(false);
        let falloff_exp = f("falloff_exponent").unwrap_or(8.0);
        match kind.as_str() {
            "directional" => {
                let lux = if defaults == Some(Defaults::Dungeon) { sun_lux_separate(intensity) } else { sun_lux(intensity) };
                info!("level sun: UE {intensity} lux -> {lux:.0} lux, shining along {:.3}", tf.forward());
                let e = commands
                    .spawn((
                        LevelEntity,
                        tag,
                        Name::new("level sun"),
                        DirectionalLight { illuminance: lux, color, shadow_maps_enabled: shadows || !has_sun, ..default() },
                        sun_cascades(),
                        tf,
                    ))
                    .id();
                if defaults.is_some() && !has_sun {
                    commands.entity(e).insert(LevelSun);
                }
                has_sun = true;
            }
            "point" => {
                let lm = if non_inverse { non_inverse_lumens(intensity, range, falloff_exp) } else { local_lumens(intensity, &units, None) };
                let e = commands.spawn((LevelEntity, tag, PointLight { intensity: lm, color, range, ..default() }, tf)).id();
                if dormant {
                    commands.entity(e).insert((Visibility::Hidden, crate::render::sanctuary::DormantLevelLight));
                }
                commands.entity(e).insert(crate::render::volfog::LightScatter(f("volumetric_scattering").unwrap_or(1.0)));
                if let Some(src) = l.get("source").and_then(Value::as_str) {
                    // HL's day/night-driven lights find their controller by this (render::ppv::dnlights).
                    commands.entity(e).insert(crate::render::ppv::dnlights::LevelLightSource(src.to_owned()));
                }
                tag_switched(commands, e, lm, night_only, &units, intensity, f("temperature_k"));
                if shadows {
                    locals.push((intensity, e));
                }
            }
            "spot" => {
                let outer = f("outer_deg").unwrap_or(44.0).clamp(1.0, 89.0);
                let inner = f("inner_deg").unwrap_or(0.0).clamp(0.0, outer);
                let e = commands
                    .spawn((
                        LevelEntity,
                        tag,
                        SpotLight {
                            intensity: if non_inverse { non_inverse_lumens(intensity, range, falloff_exp) } else { local_lumens(intensity, &units, Some(outer)) },
                            color,
                            range,
                            inner_angle: inner.to_radians(),
                            outer_angle: outer.to_radians(),
                            ..default()
                        },
                        tf,
                    ))
                    .id();
                tag_switched(commands, e, if non_inverse { non_inverse_lumens(intensity, range, falloff_exp) } else { local_lumens(intensity, &units, Some(outer)) }, night_only, &units, intensity, f("temperature_k"));
                if dormant {
                    commands.entity(e).insert((Visibility::Hidden, crate::render::sanctuary::DormantLevelLight));
                }
                commands.entity(e).insert(crate::render::volfog::LightScatter(f("volumetric_scattering").unwrap_or(1.0)));
                // HL `wLightFunctionTexture` (the forest gobo, render::gobo).
                if let Some(lf) = l.get("light_function").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    commands.entity(e).insert(crate::render::gobo::LightFunction(lf.to_owned()));
                }
                if let Some(src) = l.get("source").and_then(Value::as_str) {
                    commands.entity(e).insert(crate::render::ppv::dnlights::LevelLightSource(src.to_owned()));
                }
                if shadows {
                    locals.push((intensity, e));
                }
            }
            // A dungeon's sky light keeps its own intensity (0 = 0; RC41 audit R2-2).
            "sky" => sky = Some((color, if defaults == Some(Defaults::Dungeon) && !dungeon_skylight_atmos() { intensity } else { intensity.max(0.05) })),
            other => stats.warnings.push(format!("unknown light type `{other}`")),
        }
    }
    // Shadow maps are switched on by `assign_local_shadows` for the nearest few only.
    locals.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, e) in locals.iter().take(MAX_LOCAL_SHADOWS) {
        commands.entity(*e).insert(LocalShadowCaster);
    }
    let Some(defaults) = defaults else {
        // Not the look owner: its sky light (if any) and the defaults belong to the owner.
        return;
    };
    if !has_sun && defaults == Defaults::Overland {
        stats.default_sun = true;
        commands.spawn((
            LevelEntity,
            tag,
            LevelSun,
            Name::new("default sun"),
            DirectionalLight { illuminance: 12000.0, color: Color::srgb(1.0, 0.96, 0.88), shadow_maps_enabled: true, ..default() },
            sun_cascades(),
            // Afternoon sun: ~40° up, from the south-west-ish.
            Transform::from_rotation(Quat::from_euler(EulerRot::YXZ, 0.7, -0.7, 0.0)),
        ));
    }
    let (color, brightness) = match (sky, sky_look) {
        // The sky atmosphere's generated environment light is the sky light
        // (render::sky); ambient only stands in for HL's probe GI bounce.
        (Some((c, _)), Some(look)) => (c, bounce_fill(look)),
        // A dungeon's SkyLight (cubemap, local): a small local ambient at its own intensity, on the
        // dungeon fill's scale (RC41 audit R2-2).
        (Some((c, i)), None) if defaults == Defaults::Dungeon && !dungeon_skylight_atmos() => {
            stats.default_ambient = true;
            (c, (i * SKY_TO_AMBIENT * dungeon_ambient_scale()).max(SKY_TO_AMBIENT * dungeon_ambient_scale()))
        }
        (Some((c, i)), None) => (c, i * SKY_TO_AMBIENT),
        (None, _) if defaults == Defaults::Dungeon => {
            stats.default_ambient = true;
            (Color::srgb(0.85, 0.85, 0.85), SKY_TO_AMBIENT * dungeon_ambient_scale())
        }
        (None, _) => {
            stats.default_ambient = true;
            (Color::srgb(0.8, 0.86, 1.0), SKY_TO_AMBIENT)
        }
    };
    commands.insert_resource(GlobalAmbientLight { color, brightness, ..default() });
    commands.insert_resource(crate::render::AmbientBase(brightness));
}

/// A level light HL hides until night (see [`spawn_lights`]); the day/night cycle
/// scales it like HL's fixtures. `base` = its intensity (Bevy lm).
#[derive(Component, Clone, Copy)]
pub struct NightOnlyLight {
    pub base: f32,
}

/// Night-only lights need the day/night cycle (off: HL's hidden lights stay hidden).
#[cfg(not(target_arch = "wasm32"))]
fn night_lights_enabled() -> bool {
    crate::daynight::enabled()
}

#[cfg(not(target_arch = "wasm32"))]
fn tag_switched(commands: &mut Commands, e: Entity, lm: f32, night_only: bool, units: &str, intensity: f32, temperature_k: Option<f32>) {
    if night_only {
        commands.entity(e).insert(NightOnlyLight { base: lm });
    } else if units.eq_ignore_ascii_case("lumens") && intensity >= DAYLIGHT_FILL_LM && temperature_k.is_none() {
        commands.entity(e).insert(DaylightFill { base: lm });
    }
}

/// A level point/spot light HL has shadows on. Every shadow-casting local light
/// costs Bevy a full view per shadow map (six for a point light: its own
/// visibility pass, queue, and a Core3d run each frame), so only the nearest
/// [`LocalShadowSettings::max`] within [`LocalShadowSettings::range_m`] of the
/// camera actually cast (docs/design/performance.md). By day these are HL's
/// lanterns (a few cd; switched off in HL), so distant ones show no difference.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Component)]
pub struct LocalShadowCaster;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Clone, Debug)]
pub struct LocalShadowSettings {
    pub max: usize,
    /// Distance from the camera to the light's sphere of influence (m).
    pub range_m: f32,
    /// Only lights whose sphere of influence is in the view frustum (UE); `OPENHL_LOCAL_SHADOW_FRUSTUM=0` A/B.
    pub frustum_test: bool,
    /// Shadow views a frame for all local lights together: a point light costs 6 (its cube
    /// faces), a spot 1. `max` counts lights, and 4 point lights are 24 full views: stab-1
    /// (polish-7/8/9, the castle's central-hall stairs) went 50 -> 130 ms a frame the moment two
    /// point lights there got shadows (views 8 -> 17, encoders 35 -> 84, passes 34 -> 45: each
    /// cube face draws the whole dense castle core), and the watchdog closed the game.
    /// `OPENHL_LOCAL_SHADOW_VIEWS=<n>`.
    pub view_budget: usize,
    /// No `OPENHL_LOCAL_SHADOW_VIEWS`: `choose_shadow_budget` sets `view_budget` from the card
    /// once its size is known (see [`adaptive_view_budget`]).
    pub auto_budget: bool,
}

/// Cards up to this much device-local memory get the spot-only budget (8 GB cards report ~8017).
#[cfg(not(target_arch = "wasm32"))]
const SMALL_CARD_MIB: f32 = 8704.0;

/// RC5 adaptive local-shadow budget (coordinator): 4 views (spot lights only) on cards of
/// ≤ ~8 GB, 9 (one point light's cube faces + spots, HL's look) above.
#[cfg(not(target_arch = "wasm32"))]
pub fn adaptive_view_budget(total_mib: f32) -> usize {
    if total_mib <= SMALL_CARD_MIB { 4 } else { 9 }
}

/// Sets the adaptive budget once the VRAM guard knows the card's size; logs the choice.
#[cfg(not(target_arch = "wasm32"))]
fn choose_shadow_budget(mut settings: ResMut<LocalShadowSettings>, vram: Option<Res<crate::render::vram::VramState>>) {
    if !settings.auto_budget {
        return;
    }
    let Some(total) = vram.and_then(|v| v.total_mib) else { return };
    settings.auto_budget = false;
    settings.view_budget = adaptive_view_budget(total);
    info!(
        "shadows: local shadow view budget {} ({:.0} MiB of device-local memory: {}; OPENHL_LOCAL_SHADOW_VIEWS overrides)",
        settings.view_budget,
        total,
        if settings.view_budget < 6 { "8 GB or less, spot lights only, no point-light cube shadows" } else { "over 8 GB, point-light cube shadows allowed" }
    );
}

/// Views one shadowed local light adds a frame.
#[cfg(not(target_arch = "wasm32"))]
const POINT_SHADOW_VIEWS: usize = 6;

/// Picks the casters from `near` (nearest first, `is_point` per entry): at most `max` lights and
/// `view_budget` shadow views; a light that does not fit is skipped, a cheaper one further away
/// may still fit.
#[cfg(not(target_arch = "wasm32"))]
fn pick_shadow_casters(near: &[(f32, Entity, bool)], max: usize, view_budget: usize) -> Vec<Entity> {
    let (mut out, mut views) = (vec![], 0usize);
    for &(_, e, is_point) in near {
        if out.len() >= max {
            break;
        }
        let cost = if is_point { POINT_SHADOW_VIEWS } else { 1 };
        if views + cost <= view_budget {
            views += cost;
            out.push(e);
        }
    }
    out
}

/// Frame-time guard for local shadows (stab-1): when frames stay slow, shed shadow views a step
/// at a time (budget 9 -> 4 -> 1 -> 0) long before the safety watchdog's 30 s average would close
/// the game; give them back one step at a time once frames are fast again.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Debug)]
pub struct LocalShadowGovernor {
    /// Smoothed frame time (ms).
    pub ema_ms: f32,
    /// Steps shed (0 = the full budget).
    pub level: u8,
    slow_s: f32,
    fast_s: f32,
    /// Seconds since the last restore, and restores suppressed for this long (a restore that
    /// brought the frames back over `SLOW_MS` is not retried at once).
    since_restore_s: f32,
    hold_s: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for LocalShadowGovernor {
    fn default() -> Self {
        LocalShadowGovernor { ema_ms: 16.0, level: 0, slow_s: 0.0, fast_s: 0.0, since_restore_s: f32::MAX, hold_s: 0.0 }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl LocalShadowGovernor {
    /// Smoothed frames slower than this for `SHED_AFTER_S` shed a step.
    const SLOW_MS: f32 = 50.0;
    const SHED_AFTER_S: f32 = 2.0;
    /// Faster than this for `RESTORE_AFTER_S` give a step back. Render lead v11: was 28 ms, below
    /// the central hall's ~34 ms (polish-12), so its lamps never got shadows back; 40 keeps a 10 ms
    /// gap to `SLOW_MS`, and `HOLD_S` stops a restore / shed cycle.
    const FAST_MS: f32 = 40.0;
    const RESTORE_AFTER_S: f32 = 15.0;
    /// A shed this soon after a restore holds further restores for `HOLD_S`.
    const BOUNCE_S: f32 = 20.0;
    const HOLD_S: f32 = 120.0;
    const LEVELS: u8 = 3;

    /// One frame of `dt_s`; true when the level changed.
    pub fn step(&mut self, dt_s: f32) -> bool {
        if !(dt_s.is_finite() && dt_s > 0.0) {
            return false;
        }
        // A single huge frame (a load, an alt-tab) moves the average, not the verdict.
        let ms = (dt_s * 1000.0).min(500.0);
        self.ema_ms += (ms - self.ema_ms) * (dt_s / 0.5).min(1.0);
        let dt = dt_s.min(0.5);
        self.since_restore_s = (self.since_restore_s + dt).min(1e6);
        self.hold_s = (self.hold_s - dt).max(0.0);
        if self.ema_ms > Self::SLOW_MS {
            self.slow_s += dt;
            self.fast_s = 0.0;
        } else if self.ema_ms < Self::FAST_MS {
            self.fast_s += dt;
            self.slow_s = 0.0;
        } else {
            self.slow_s = 0.0;
            self.fast_s = 0.0;
        }
        if self.slow_s >= Self::SHED_AFTER_S && self.level < Self::LEVELS {
            self.level += 1;
            self.slow_s = 0.0;
            if self.since_restore_s < Self::BOUNCE_S {
                self.hold_s = Self::HOLD_S;
            }
            return true;
        }
        if self.fast_s >= Self::RESTORE_AFTER_S && self.level > 0 && self.hold_s <= 0.0 {
            self.level -= 1;
            self.fast_s = 0.0;
            self.since_restore_s = 0.0;
            return true;
        }
        false
    }

    /// The view budget after shedding.
    pub fn budget(&self, full: usize) -> usize {
        match self.level {
            0 => full,
            1 => full.min(4),
            2 => full.min(1),
            _ => 0,
        }
    }
}

/// `OPENHL_LOCAL_SHADOW_GOVERNOR=0` turns the frame-time guard off (A/B only).
#[cfg(not(target_arch = "wasm32"))]
fn shadow_governor_enabled() -> bool {
    std::env::var("OPENHL_LOCAL_SHADOW_GOVERNOR").map_or(true, |v| v != "0")
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for LocalShadowSettings {
    fn default() -> Self {
        // OPENHL_LOCAL_SHADOWS=<max>,<range m> (A/B: "99,100000" = the old behaviour).
        let env = std::env::var("OPENHL_LOCAL_SHADOWS").ok();
        let mut it = env.as_deref().unwrap_or("").split(',').map(|x| x.trim().parse::<f32>().ok());
        // The nearest 2. render-27 (Hogsmeade at dusk, trace): every shadow view runs a whole Core3d
        // schedule, ~2.2 ms of render thread each even when cached, so 2 lights (9 views) already
        // cost ~15 ms. The cache (on by default) skips their passes but not the views; more lights
        // only via `OPENHL_LOCAL_SHADOWS`.
        // render-35 (audit #5, dusk Hogsmeade, same view): budget 4 = 25.4 ms vs 25.5 at 2
        // (1 point + 3 spot shadowed; static-only lamps cached since r32), 6 = 28.3 ms
        // (3 points = 18 cube faces). Default 4.
        let max = it.next().flatten().map_or(4, |m| m as usize);
        let range_m = it.next().flatten().unwrap_or(30.0);
        let frustum_test = std::env::var("OPENHL_LOCAL_SHADOW_FRUSTUM").map_or(true, |v| v != "0");
        // 9 views = render-35's measured set (1 point + 3 spot); 3 points (18 faces) are out.
        // RC5 (render-104, central hall): 9 admits a point light (6 cube faces). The hall's
        // night-only lamps (1 point + 2 spot, hidden by day) were picked while hidden, cost
        // nothing, then switched on at dusk (t~690 s in every hall run): render passes 31 -> 38,
        // encoders 24 -> 59, graph encode+submit 14 -> 22 ms, p50 19 -> 26-30 ms, plus the new
        // shadow maps on a card at its driver budget (render-103's WDDM demotion). The governor
        // only sheds above 50 ms. 4 = spot lights only (1 view each); `OPENHL_LOCAL_SHADOW_VIEWS=9`
        // = the old budget. Now adaptive: 4 on cards of 8 GB or less, 9 above (`adaptive_view_budget`).
        // Coordinator: adaptive by card size (`choose_shadow_budget`); 4 until the size is known
        // (and on backends that never report it).
        let env_views: Option<usize> = std::env::var("OPENHL_LOCAL_SHADOW_VIEWS").ok().and_then(|v| v.trim().parse().ok());
        if let Some(v) = env_views {
            info!("shadows: local shadow view budget {v} (OPENHL_LOCAL_SHADOW_VIEWS)");
        }
        LocalShadowSettings { max, range_m, frustum_test, view_budget: env_views.unwrap_or(4), auto_budget: env_views.is_none() }
    }
}

#[cfg(not(target_arch = "wasm32"))]
type SpotCaster = (Entity, &'static GlobalTransform, &'static mut SpotLight);

/// Lights this close outside the view frustum keep their shadow (turning the camera doesn't
/// pop shadows in late).
#[cfg(not(target_arch = "wasm32"))]
const LOCAL_SHADOW_VIEW_MARGIN_M: f32 = 3.0;

/// Static point / spot shadow cache (WP-H, vendored `bevy_pbr` `PointShadowInvalidations`):
/// a shadowed fixture re-renders its map only when a caster near it changes, at most
/// `OPENHL_SHADOW_CACHE_UPDATES` (2) lights a frame. On by default since render-27 (UE's
/// `r.Shadow.CacheWholeSceneShadows=1`): `shared_shadow_pass` + `per_view_shadow_pass` were
/// ~12.7 ms of the render thread for 2 lamps at dusk. `OPENHL_SHADOW_CACHE=0` = off.
#[cfg(not(target_arch = "wasm32"))]
fn shadow_cache() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SHADOW_CACHE").map_or(true, |v| v != "0"))
}

/// Which shadowed point / spot lights must re-render: the light moved, or a shadow-casting
/// mesh within its range moved, appeared, changed visibility, is skinned (animated by its
/// bones) or was removed.
///
/// Removals are range-limited (render-28): a removed mesh's last position comes from `last_pos`,
/// which every shadow-casting mesh's add or move updates. Before, any `Mesh3d` removal anywhere
/// (streaming, VFX, despawn queues) dirtied every light every frame, so the cache never held in
/// town. A removed mesh that isn't in the map was never a shadow caster (every caster passes
/// through `Added<Mesh3d>` here; VFX / particle meshes are `NotShadowCaster`), so it's ignored.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::type_complexity)]
fn shadow_cache_invalidations(
    mut out: ResMut<bevy::pbr::PointShadowInvalidations>,
    lights: Query<(Entity, Ref<GlobalTransform>, Option<&PointLight>, Option<&SpotLight>, Has<bevy::light::StaticOnlyShadows>)>,
    changed: Query<
        (Entity, &GlobalTransform, Has<bevy::mesh::skinning::SkinnedMesh>),
        (
            With<Mesh3d>,
            Without<bevy::light::NotShadowCaster>,
            Or<(Changed<GlobalTransform>, Added<Mesh3d>, Changed<InheritedVisibility>, Changed<Mesh3d>)>,
        ),
    >,
    skinned: Query<(&GlobalTransform, &InheritedVisibility), (With<bevy::mesh::skinning::SkinnedMesh>, Without<bevy::light::NotShadowCaster>)>,
    mut removed: RemovedComponents<Mesh3d>,
    // (position, skinned): skinned casters never dirty a `StaticOnlyShadows` light.
    mut last_pos: Local<bevy::ecs::entity::EntityHashMap<(Vec3, bool)>>,
    // Render lead v22 (render-106: HL's swinging lanterns, e.g. `LCB_BP_HW_SwingingLight_E`, move
    // every frame and re-rendered 2 hall spot maps every frame at night): (last change time,
    // changes in a row each within CHURN_GAP_S of the previous) per changed caster; a caster with
    // CHURN_FRAMES+ such changes is "churning" (render-107: the lanterns' parts don't change on
    // strictly consecutive frames) and, like skinned casters, re-renders a light at most
    // CHURN_HZ times a second.
    mut streak: Local<bevy::ecs::entity::EntityHashMap<(f32, u32)>>,
    mut frame: Local<u64>,
    mut last_dirty: Local<bevy::ecs::entity::EntityHashMap<f32>>,
    time: Res<Time>,
) {
    *frame += 1;
    let now = time.elapsed_secs();
    out.enabled = shadow_cache();
    out.dirty.clear();
    out.updates_per_frame = std::env::var("OPENHL_SHADOW_CACHE_UPDATES").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    if !out.enabled {
        removed.clear();
        last_pos.clear();
        return;
    }
    // Positions are tracked whether or not any light is shadowed right now, so a removal can
    // always be placed.
    // (position, skinned, cause: 0 changed/added, 1 removed, 2 skinned (any frame), entity)
    // (.., churning: skinned or changing every frame -> rate-limited)
    let mut points: Vec<(Vec3, bool, u8, Entity, bool)> = Vec::new();
    for (e, t, skinned) in &changed {
        let p = (t.translation(), skinned);
        last_pos.insert(e, p);
        let s = streak.entry(e).or_insert((f32::NEG_INFINITY, 0));
        s.1 = if now - s.0 <= CHURN_GAP_S { s.1 + 1 } else { 1 };
        s.0 = now;
        points.push((p.0, p.1, 0, e, skinned || s.1 >= CHURN_FRAMES));
    }
    for e in removed.read() {
        streak.remove(&e);
        if let Some(p) = last_pos.remove(&e) {
            points.push((p.0, p.1, 1, e, false));
        }
    }
    if (*frame).is_multiple_of(600) {
        streak.retain(|_, s| now - s.0 <= 10.0);
        last_dirty.retain(|_, t| now - *t <= 10.0);
    }
    let shadowed: Vec<(Entity, Vec3, f32, bool, bool)> = lights
        .iter()
        .filter_map(|(e, t, p, s, static_only)| {
            let (on, range) = match (p, s) {
                (Some(p), _) => (p.shadow_maps_enabled, p.range),
                (_, Some(s)) => (s.shadow_maps_enabled, s.range),
                _ => (false, 0.0),
            };
            on.then(|| (e, t.translation(), range, t.is_changed(), static_only))
        })
        .collect();
    if shadowed.is_empty() {
        return;
    }
    points.extend(skinned.iter().filter(|(_, v)| v.get()).map(|(t, _)| (t.translation(), true, 2, Entity::PLACEHOLDER, true)));
    let churn_s = 1.0 / churn_hz();
    for (e, pos, range, moved, static_only) in shadowed {
        // Slack for the mesh's extent around its origin.
        let r2 = (range + 2.0) * (range + 2.0);
        // HL `Static Only Shadows` lights draw no animated casters (vendored bevy_light), so
        // characters and creatures in range never re-render them.
        let in_range = |(p, skinned, ..): &&(Vec3, bool, u8, Entity, bool)| !(static_only && *skinned) && p.distance_squared(pos) <= r2;
        // A static change dirties at once; churning casters only every `churn_s`.
        let hit = points.iter().filter(|h| !h.4).find(in_range).or_else(|| {
            let due = last_dirty.get(&e).is_none_or(|t| now - t >= churn_s);
            if due { points.iter().filter(|h| h.4).find(in_range) } else { None }
        });
        if moved || hit.is_some() {
            last_dirty.insert(e, now);
            out.dirty.push(e);
            // Render lead v22 diag (light census): why shadowed lights re-render every frame.
            let cause = if moved { 0 } else { 1 + hit.map_or(0, |h| h.2 as usize) };
            SHADOW_DIRTY[cause].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(&(_, false, 0, m, _)) = hit {
                SHADOW_DIRTY_SAMPLE.store(m.to_bits(), std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// Changes in a row (each within [`CHURN_GAP_S`] of the last) after which a (non-skinned) caster
/// counts as churning.
#[cfg(not(target_arch = "wasm32"))]
const CHURN_FRAMES: u32 = 20;
#[cfg(not(target_arch = "wasm32"))]
const CHURN_GAP_S: f32 = 0.25;

/// Re-renders a second a light gets from churning / skinned casters (`OPENHL_SHADOW_CHURN_HZ`,
/// default 10; a huge value = every frame, the old behaviour).
#[cfg(not(target_arch = "wasm32"))]
fn churn_hz() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SHADOW_CHURN_HZ").ok().and_then(|v| v.parse().ok()).filter(|v: &f32| *v > 0.0).unwrap_or(10.0))
}

/// Shadow-cache invalidations by cause since the last light census (perf.rs): [light moved,
/// caster changed/added in range, caster removed in range, skinned caster in range].
pub static SHADOW_DIRTY: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// The last non-skinned changed caster that dirtied a light (Entity bits; 0 = none).
pub static SHADOW_DIRTY_SAMPLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Enables shadow maps on the nearest [`LocalShadowCaster`]s in view (re-evaluated at 10 Hz).
#[cfg(not(target_arch = "wasm32"))]
fn assign_local_shadows(
    settings: Res<LocalShadowSettings>,
    time: Res<Time>,
    mut next: Local<f32>,
    cams: Query<(&GlobalTransform, Option<&bevy::camera::primitives::Frustum>), With<Camera3d>>,
    mut points: Query<(Entity, &GlobalTransform, &mut PointLight), With<LocalShadowCaster>>,
    // Night-only lamps are Visibility::Hidden by day (daynight `drive_local_lights`): a hidden
    // light is never a caster, so it can't hold budget while dark and then switch on unannounced.
    vis: Query<&Visibility, With<LocalShadowCaster>>,
    mut spots: Query<SpotCaster, (With<LocalShadowCaster>, Without<PointLight>)>,
    added: Query<(), Added<LocalShadowCaster>>,
    mut strays: ParamSet<(
        Query<(Entity, &mut PointLight, Option<&Name>), Without<LocalShadowCaster>>,
        Query<(Entity, &mut SpotLight, Option<&Name>), (Without<LocalShadowCaster>, Without<PointLight>)>,
    )>,
    mut warned: Local<bevy::platform::collections::HashSet<Entity>>,
    mut log_at: Local<f32>,
    mut governor: Local<LocalShadowGovernor>,
    mut spot_seen: Local<bool>,
) {
    let now = time.elapsed_secs();
    // Vendored bevy_pbr: keep the spot layers of the directional shadow array at the budget's
    // spot count (1 view each), so the governor or a dusk switch-on doesn't reallocate it.
    // The spot layers are directional-map sized (2048² Depth32 = 16 MiB each on High): they were
    // 4 of the 7 layers (112 MiB) the parity audit found (docs/design/hl-pipeline-parity.md §7.2).
    // Reserved lazily: none until the first spot shadow is wanted, then for good (one resize).
    let reserve = settings.view_budget.min(settings.max) as u32;
    let lazy = lazy_spot_reserve();
    bevy::pbr::OPENHL_SPOT_LAYER_RESERVE.store(if lazy && !*spot_seen { 0 } else { reserve }, std::sync::atomic::Ordering::Relaxed);
    let before = governor.budget(settings.view_budget);
    let shed = shadow_governor_enabled() && governor.step(time.delta_secs());
    if shed {
        info!(
            "shadows: governor: frames {:.0} ms smoothed -> local shadow views {before} -> {} (step {} of 3 shed)",
            governor.ema_ms,
            governor.budget(settings.view_budget),
            governor.level
        );
    }
    if now < *next && added.is_empty() && !shed {
        return;
    }
    // 10 Hz: a light turning into view gets its shadow within a few frames.
    *next = now + 0.1;
    let Some((cam, frustum)) = cams.iter().next().map(|(c, f)| (c.translation(), f)) else { return };
    // UE renders a local light's shadow only when the light is drawn at all: its sphere of
    // influence intersects the view frustum (docs/design/render-performance.md). A light
    // behind the camera lights nothing on screen, so its shadow views are wasted.
    let in_view = |p: Vec3, r: f32| {
        !settings.frustum_test
            || frustum.is_none_or(|f| f.intersects_sphere(&bevy::camera::primitives::Sphere { center: p.into(), radius: r + LOCAL_SHADOW_VIEW_MARGIN_M }, true))
    };
    let shown = |e: Entity| vis.get(e).map_or(true, |v| *v != Visibility::Hidden);
    let mut near: Vec<(f32, Entity, bool)> = points
        .iter()
        .filter(|(e, t, p)| shown(*e) && in_view(t.translation(), p.range))
        .map(|(e, t, p)| ((t.translation().distance(cam) - p.range).max(0.0), e, true))
        .chain(spots.iter().filter(|(e, t, s)| shown(*e) && in_view(t.translation(), s.range)).map(|(e, t, s)| ((t.translation().distance(cam) - s.range).max(0.0), e, false)))
        .filter(|(d, _, _)| *d <= settings.range_m)
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let budget = if shadow_governor_enabled() { governor.budget(settings.view_budget) } else { settings.view_budget };
    let chosen = pick_shadow_casters(&near, settings.max, budget);
    if lazy && !*spot_seen && near.iter().any(|(_, e, point)| !*point && chosen.contains(e)) {
        *spot_seen = true;
        bevy::pbr::OPENHL_SPOT_LAYER_RESERVE.store(reserve, std::sync::atomic::Ordering::Relaxed);
        info!("shadows: first spot shadow: {reserve} spot layers reserved in the sun's shadow array from now on");
    }
    let on = |e: Entity| chosen.contains(&e);
    for (e, _, mut p) in &mut points {
        if p.shadow_maps_enabled != on(e) {
            p.shadow_maps_enabled = on(e);
        }
    }
    for (e, _, mut s) in &mut spots {
        if s.shadow_maps_enabled != on(e) {
            s.shadow_maps_enabled = on(e);
        }
    }
    // Global cap (owner play-test 2026-10-04, Hogsmeade at dusk: render passes 40 -> 83 and
    // command encoders 27 -> 378 a frame, 4 fps, never recovering). Every shadowed point light
    // is 6 extra views a frame (visibility, culling, a full Core3d run each), so any point or spot
    // light that is not one of the chosen casters gets its shadow switched off here, whoever
    // enabled it; the first time, the culprit is named in the log.
    let mut stray = 0usize;
    for (e, mut p, name) in &mut strays.p0() {
        if p.shadow_maps_enabled {
            p.shadow_maps_enabled = false;
            stray += 1;
            if warned.insert(e) {
                warn!("shadows: point light {e} ({}) had shadow maps on outside the local-shadow budget; switched off", name.map_or("unnamed", |n| n.as_str()));
            }
        }
    }
    for (e, mut s, name) in &mut strays.p1() {
        if s.shadow_maps_enabled {
            s.shadow_maps_enabled = false;
            stray += 1;
            if warned.insert(e) {
                warn!("shadows: spot light {e} ({}) had shadow maps on outside the local-shadow budget; switched off", name.map_or("unnamed", |n| n.as_str()));
            }
        }
    }
    if now - *log_at > 30.0 || stray > 0 {
        *log_at = now;
        let (np, ns) = (points.iter().filter(|(_, _, p)| p.shadow_maps_enabled).count(), spots.iter().filter(|(_, _, s)| s.shadow_maps_enabled).count());
        info!(
            "shadows: {np} point + {ns} spot lights shadowed (budget {} lights / {budget} views, {} candidates in range, frames {:.0} ms smoothed), {stray} strays switched off this pass",
            settings.max,
            near.len(),
            governor.ema_ms
        );
    }
}

/// Ambient (cd/m², after the gain) standing in for HL's probe GI when the sky
/// atmosphere provides the sky light: a fraction of the luminance of sunlit
/// ground (albedo 0.25) — HL boosts this bounce with the sun's
/// IndirectLightingIntensity; we have no GI, so keep it a gentle fill.
#[cfg(not(target_arch = "wasm32"))]
fn bounce_fill(look: &crate::render::HlLook) -> f32 {
    let e = light_units::sun_lux(look.sun.intensity_lux);
    e * 0.25 / std::f32::consts::PI * light_units::BOUNCE_FILL
}

/// `OPENHL_LAZY_SPOT_RESERVE=1`: reserve the spot layers only from the first spot shadow on.
/// Default off for now (RC28 behaviour: reserved from the start) until validated.
#[cfg(not(target_arch = "wasm32"))]
fn lazy_spot_reserve() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LAZY_SPOT_RESERVE").is_ok_and(|v| v == "1"))
}

#[cfg(not(target_arch = "wasm32"))]
fn sun_cascades() -> bevy::light::CascadeShadowConfig {
    CascadeShadowConfigBuilder { num_cascades: 4, minimum_distance: 0.1, first_cascade_far_bound: 8.0, maximum_distance: 200.0, ..default() }
        .build()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod local_shadow_tests {
    use super::*;

    /// Startup-conflict rule, plus the global cap: a point light with shadows on but no
    /// `LocalShadowCaster` (a stray) is switched off.
    #[test]
    fn strays_are_switched_off_and_the_system_initialises() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(LocalShadowSettings { max: 2, range_m: 30.0, frustum_test: false, view_budget: 9, auto_budget: false });
        world.init_resource::<Time>();
        world.spawn((Camera3d::default(), GlobalTransform::default()));
        let stray = world.spawn((PointLight { shadow_maps_enabled: true, ..default() }, GlobalTransform::default())).id();
        world.run_system_once(assign_local_shadows).expect("assign_local_shadows params valid");
        assert!(!world.get::<PointLight>(stray).unwrap().shadow_maps_enabled);
    }

    /// stab-1: the budget counts views, so two near point lights (12 cube faces) never both cast;
    /// spots further away still fill the remaining views.
    #[test]
    fn shadow_budget_follows_the_card() {
        assert_eq!(adaptive_view_budget(8017.0), 4);
        assert_eq!(adaptive_view_budget(6144.0), 4);
        assert_eq!(adaptive_view_budget(12282.0), 9);
        assert_eq!(adaptive_view_budget(24564.0), 9);
    }

    #[test]
    fn shadow_casters_fit_the_view_budget() {
        let mut world = World::new();
        let ids: Vec<Entity> = (0..8).map(|_| world.spawn_empty().id()).collect();
        let e = |i: usize| ids[i];
        let near = [(0.0, e(1), true), (1.0, e(2), true), (2.0, e(3), false), (3.0, e(4), true), (4.0, e(5), false), (5.0, e(6), false), (6.0, e(7), false)];
        assert_eq!(pick_shadow_casters(&near, 4, 9), vec![e(1), e(3), e(5), e(6)]);
        assert_eq!(pick_shadow_casters(&near, 4, 4), vec![e(3), e(5), e(6), e(7)]);
        assert_eq!(pick_shadow_casters(&near, 4, 0), Vec::<Entity>::new());
        assert_eq!(pick_shadow_casters(&near, 99, 99).len(), 7);
    }

    /// stab-1: sustained slow frames shed shadow views within seconds; fast frames give them back
    /// slowly; one long frame alone sheds nothing.
    #[test]
    fn governor_sheds_on_slow_frames_and_restores() {
        let mut g = LocalShadowGovernor::default();
        assert!(!g.step(0.4), "one hitch");
        for _ in 0..30 {
            g.step(0.016);
        }
        assert_eq!(g.level, 0);
        let mut t = 0.0;
        while g.level == 0 && t < 10.0 {
            g.step(0.13);
            t += 0.13;
        }
        assert_eq!(g.level, 1);
        assert!(t < 4.0, "shed after {t} s");
        for _ in 0..200 {
            g.step(0.13);
        }
        assert_eq!(g.level, 3);
        assert_eq!(g.budget(9), 0);
        for _ in 0..(20.0 / 0.016) as usize {
            g.step(0.016);
        }
        assert_eq!(g.level, 2, "one step back after 15 s of fast frames");
        assert_eq!(g.budget(9), 1);
        // v11: a 34 ms hall (polish-12) still gets its steps back (was 28 ms: never).
        for _ in 0..(16.0 / 0.034) as usize {
            g.step(0.034);
        }
        assert_eq!(g.level, 1, "34 ms frames restore");
        // That restore made the frames slow: shed again, and no restore for the hold.
        let mut t = 0.0;
        while g.level == 1 && t < 10.0 {
            g.step(0.13);
            t += 0.13;
        }
        assert_eq!(g.level, 2);
        for _ in 0..(100.0 / 0.016) as usize {
            g.step(0.016);
        }
        assert_eq!(g.level, 2, "held after a bounced restore");
        for _ in 0..(25.0 / 0.016) as usize {
            g.step(0.016);
        }
        assert_eq!(g.level, 1, "restores again once the hold ends");
    }

    /// render-28: removing a mesh far from a shadowed light keeps its cached map; removing one
    /// within its range invalidates it.
    #[test]
    fn removals_only_invalidate_lights_in_range() {
        if !shadow_cache() {
            return; // OPENHL_SHADOW_CACHE=0 in this environment
        }
        let mut world = World::new();
        world.init_resource::<bevy::pbr::PointShadowInvalidations>();
        world.init_resource::<Time>();
        let sys = world.register_system(shadow_cache_invalidations);
        let light = world.spawn((PointLight { shadow_maps_enabled: true, range: 5.0, ..default() }, GlobalTransform::default())).id();
        let near = world.spawn((Mesh3d::default(), GlobalTransform::from_xyz(1.0, 0.0, 0.0), InheritedVisibility::VISIBLE)).id();
        let far = world.spawn((Mesh3d::default(), GlobalTransform::from_xyz(100.0, 0.0, 0.0), InheritedVisibility::VISIBLE)).id();
        world.run_system(sys).expect("runs");
        world.run_system(sys).expect("runs");
        assert!(world.resource::<bevy::pbr::PointShadowInvalidations>().dirty.is_empty(), "nothing changed");
        world.despawn(far);
        world.run_system(sys).expect("runs");
        assert!(world.resource::<bevy::pbr::PointShadowInvalidations>().dirty.is_empty(), "far removal");
        world.despawn(near);
        world.run_system(sys).expect("runs");
        assert_eq!(world.resource::<bevy::pbr::PointShadowInvalidations>().dirty, vec![light], "near removal");
    }

    /// A character in range re-renders an ordinary shadowed light every frame, never a `Static
    /// Only Shadows` one (HL lampposts: its shadow map takes no animated casters).
    #[test]
    fn skinned_casters_skip_static_only_lights() {
        if !shadow_cache() {
            return;
        }
        let mut world = World::new();
        world.init_resource::<bevy::pbr::PointShadowInvalidations>();
        world.init_resource::<Time>();
        let sys = world.register_system(shadow_cache_invalidations);
        let lamp = world.spawn((PointLight { shadow_maps_enabled: true, range: 5.0, ..default() }, GlobalTransform::default(), bevy::light::StaticOnlyShadows)).id();
        let torch = world.spawn((PointLight { shadow_maps_enabled: true, range: 5.0, ..default() }, GlobalTransform::from_xyz(2.0, 0.0, 0.0))).id();
        world.spawn((Mesh3d::default(), bevy::mesh::skinning::SkinnedMesh::default(), GlobalTransform::from_xyz(1.0, 0.0, 0.0), InheritedVisibility::VISIBLE));
        world.run_system(sys).expect("runs");
        world.resource_mut::<Time>().advance_by(std::time::Duration::from_millis(200));
        world.run_system(sys).expect("runs");
        let dirty = &world.resource::<bevy::pbr::PointShadowInvalidations>().dirty;
        assert!(dirty.contains(&torch) && !dirty.contains(&lamp), "only the dynamic-shadow light: {dirty:?}");
        // Render lead v22: churning / skinned casters re-render a light at most CHURN_HZ a second.
        if churn_hz() <= 20.0 {
            world.resource_mut::<Time>().advance_by(std::time::Duration::from_millis(10));
            world.run_system(sys).expect("runs");
            assert!(world.resource::<bevy::pbr::PointShadowInvalidations>().dirty.is_empty(), "rate-limited");
            world.resource_mut::<Time>().advance_by(std::time::Duration::from_millis(200));
            world.run_system(sys).expect("runs");
            assert_eq!(world.resource::<bevy::pbr::PointShadowInvalidations>().dirty, vec![torch], "due again");
        }
    }

    /// render-106: a non-skinned caster that moves every frame (HL's swinging lanterns) dirties
    /// a light at once at first, then only at the churn rate.
    #[test]
    fn churning_casters_are_rate_limited() {
        if !shadow_cache() || churn_hz() > 20.0 {
            return;
        }
        let mut world = World::new();
        world.init_resource::<bevy::pbr::PointShadowInvalidations>();
        world.init_resource::<Time>();
        let sys = world.register_system(shadow_cache_invalidations);
        let light = world.spawn((SpotLight { shadow_maps_enabled: true, range: 5.0, ..default() }, GlobalTransform::default())).id();
        let lamp = world.spawn((Mesh3d::default(), GlobalTransform::from_xyz(1.0, 0.0, 0.0), InheritedVisibility::VISIBLE)).id();
        let mut dirty_frames = 0;
        for i in 0..(CHURN_FRAMES * 2 + 18) {
            // render-107: the lanterns' parts change on most frames, not strictly every frame.
            if i % 3 != 2 {
                world.entity_mut(lamp).insert(GlobalTransform::from_xyz(1.0, (i as f32 * 0.1).sin() * 0.1, 0.0));
            }
            world.resource_mut::<Time>().advance_by(std::time::Duration::from_millis(16));
            world.run_system(sys).expect("runs");
            if i >= CHURN_FRAMES * 2 && world.resource::<bevy::pbr::PointShadowInvalidations>().dirty.contains(&light) {
                dirty_frames += 1;
            }
        }
        assert!(dirty_frames <= 3, "churning lantern re-rendered {dirty_frames} of 18 frames");
    }
}

#[cfg(test)]
mod dungeon_ambient_tests {
    use super::*;

    #[test]
    fn dungeon_ambient_scale_parses() {
        assert_eq!(parse_ambient_scale(None), DUNGEON_AMBIENT_SCALE);
        assert_eq!(parse_ambient_scale(Some("0.15")), 0.15);
        assert_eq!(parse_ambient_scale(Some("-1")), DUNGEON_AMBIENT_SCALE);
        assert_eq!(parse_ambient_scale(Some("junk")), DUNGEON_AMBIENT_SCALE);
        assert_eq!(parse_ambient_scale(Some("5")), 1.0);
        // Well under the RC40 value (37.5 cd/m2 lit HL's EV100 <= 1.5 caves ~5 stops over).
        assert!(crate::world::light_units::SKY_TO_AMBIENT * DUNGEON_AMBIENT_SCALE <= 0.03);
    }
}

#[cfg(test)]
mod non_inverse_tests {
    use super::light_units::*;

    #[test]
    fn matches_ue_at_a_third_of_the_radius() {
        // Cav_Dungeon_03 VFX spot: Intensity 2, R 9 m, exponent 5. UE at 3 m: 2 x (1 - 1/9)^5.
        let cd = non_inverse_candela(2.0, 9.0, 5.0);
        let ue_at_3m = 2.0 * (8.0f32 / 9.0).powf(5.0);
        assert!((cd / 9.0 - ue_at_3m).abs() < 1e-4, "{cd}");
        // Exponent 0: a flat fill ball.
        assert!((non_inverse_candela(1.0, 3.0, 0.0) - 1.0).abs() < 1e-5);
        assert!(non_inverse_lumens(1.0, 3.0, 0.0) > 0.0);
    }

    #[test]
    fn separate_world_sun_has_no_floor() {
        // Pensieve_Tomb_1's directional: 3.14 UE lux (3.15 here: clippy reads 3.142 as PI).
        assert!(sun_lux_separate(3.15) < 1.0);
        assert_eq!(sun_lux(3.15), SUN_LUX_RANGE.0);
        assert_eq!(sun_lux_separate(0.0), 0.0);
        assert_eq!(sun_lux_separate(1e9), SUN_LUX_RANGE.1);
    }
}
