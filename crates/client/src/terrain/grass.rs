//! Landscape grass (docs/research/render-gap-analysis.md WP-B): HL's `LandscapeGrassType`
//! scatter, generated at runtime from the cooked grass maps (`grass.json`, written next to a
//! tier's `terrain.json` by `hlassets::export::grass`).
//!
//! - **Placement** follows UE's `LandscapeGrass.cpp`: per (component, grass type, variety),
//!   `GrassDensity` instances per 10 m × 10 m (× `OPENHL_GRASS_DENSITY`, HL's
//!   `grass.DensityScale`), on a jittered grid in component space (`PlacementJitter`), kept
//!   where `weight > rand`; height and normal from the terrain's own vertex grid; random yaw,
//!   `AlignToSurface`, Uniform / Free / LockXY scaling in `[Min, Max]`. Deterministic (hashed per
//!   grid point), so rebuilding a cell never reshuffles it.
//! - **Few entities** (the main thread is the frame's bottleneck): each component is split
//!   into [`CELLS`]² cells; a cell is **one merged mesh per material** (all its instances of all
//!   its varieties), built on a worker. A loaded tile adds tens of entities, not 10⁵.
//! - **Per-instance LOD** (UE screen sizes from the mesh sidecar) is chosen when a cell is
//!   built; cells near the camera are rebuilt as it moves. **Per-instance cull/fade** (the
//!   variety's `StartCullDistance..EndCullDistance` × `OPENHL_GRASS_CULL_SCALE`) runs in
//!   `grass.wgsl` from the per-vertex instance pivot ([`ATTRIBUTE_HL_PIVOT`]), which also keys
//!   HL's grass wind (`objects::wind` library, kind 0) and the upward-normal blend.
//! - **Shading**: the varieties' own HL materials through `hlmaterial` (a hidden template
//!   entity per material gets the `StandardMaterial`; its [`GrassMaterial`] twin follows every
//!   change, like `objects::wind`), `NotShadowCaster` unless the variety casts
//!   (`bCastDynamicShadow`; HL's grass types don't).
//! - **Streaming**: cells are built nearest-first (at most [`GrassSettings::max_tasks`] at a
//!   time) only while within the farthest variety's cull distance, and dropped beyond it; the
//!   layer goes with its tier (`TierMember`).
//!
//! - **Moving fast** (RC24 owner: "grass coming in/out" while flying): cells are wanted from
//!   UE's guard band (`grass.GuardBandMultiplier` 1.3 × the cull end to start a build,
//!   `grass.GuardBandDiscardMultiplier` 1.4 × to drop one, both UE 4.27 defaults) and from a
//!   lead point along the camera's velocity ([`GRASS_LEAD_S`]), so a cell is built before it
//!   can be seen; first builds of cells already in view go before prefetches, and both before
//!   LOD re-bakes; more builds run at once while moving, and finished cells join the scene
//!   under a per-frame vertex budget (no upload burst).
//! - **LOD crossfade** (UE's dithered LOD transition): an instance within reach of a LOD switch
//!   distance is built in both LODs, and `grass.wgsl` dithers them against each other by the
//!   live camera distance (Bevy's complementary `visibility_range_dither`), so neither a re-bake
//!   nor the camera crossing a switch pops it.
//!
//! Toggles: `OPENHL_GRASS=0` (off), `OPENHL_GRASS_DENSITY` (1.0), `OPENHL_GRASS_CULL_SCALE`
//! (1.0), `OPENHL_GRASS_LOD_SCALE` (1.0), `OPENHL_GRASS_FLIGHT=0` (no guard band / lead /
//! priority / budget: the old streaming), `OPENHL_GRASS_LOD_FADE=0` (LOD pops, old),
//! `OPENHL_GRASS_POOL=0` (a new mesh asset per cell rebuild instead of pooled meshes rewritten in
//! place; see "Mesh pool" below).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    camera::primitives::Aabb,
    gltf::{Gltf, GltfMaterialName, GltfMesh},
    light::NotShadowCaster,
    mesh::{Indices, MeshVertexAttribute, MeshVertexBufferLayoutRef, PrimitiveTopology, VertexAttributeValues},
    pbr::{ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline},
    prelude::*,
    render::render_resource::{AsBindGroup, RenderPipelineDescriptor, SpecializedMeshPipelineError, VertexFormat},
    shader::ShaderRef,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use serde::Deserialize;

use super::{TerrainPhase, Terrains, data::CompGeom};
use crate::objects::{data::WindJson, wind::WindParams};
use crate::world::{
    LevelEntity,
    tier::{LoadLayer, TierId, TierMember, UnloadLayer},
};

/// Per-vertex instance pivot of merged grass (IEEE half-float bits as `Uint16x4`, 8 B; the shader
/// decodes them with `unpack2x16float`): xyz = pivot (mesh space; cell
/// meshes are centred on their cell, so |xyz| < ~40 m → ≤ 3 cm precision), w = cull end (m) +
/// start/end in the fraction. Shader location [`PIVOT_LOCATION`] (agreed with WP-A, whose
/// `ATTRIBUTE_HL_VC` binds at the colour location 5; wgpu needs locations < 16).
pub const ATTRIBUTE_HL_PIVOT: MeshVertexAttribute = MeshVertexAttribute::new("HlPivot", 3_640_027_201, VertexFormat::Uint16x4);
pub const PIVOT_LOCATION: u32 = 13;
/// Per-vertex LOD crossfade (half-float bits): x = the instance's LOD switch distance D (m),
/// positive on the nearer LOD's copy (drawn below D), negative on the farther one (drawn
/// beyond); y = the dither ramp width W (m) centred on D. (0, 0) = no crossfade.
pub const ATTRIBUTE_HL_LODFADE: MeshVertexAttribute = MeshVertexAttribute::new("HlLodFade", 3_640_027_202, VertexFormat::Uint16x2);
pub const LODFADE_LOCATION: u32 = 14;

/// UE `grass.GuardBandMultiplier` (4.27 default): cells start building within this × the cull end.
const GUARD_ADD: f32 = 1.3;
/// UE `grass.GuardBandDiscardMultiplier` (4.27 default): built cells are dropped beyond this × the cull end.
const GUARD_KEEP: f32 = 1.4;
/// Seconds of camera velocity ahead that also count as "near" for wanting a cell (flight prefetch).
const GRASS_LEAD_S: f32 = 1.5;
/// The lead point's reach cap (m).
const GRASS_LEAD_MAX_M: f32 = 90.0;
/// Camera speed (m/s) from which the moving rules (more builds, upload budget, slower re-bakes) apply.
const MOVING_MPS: f32 = 6.0;
/// Seconds of camera travel between near-LOD re-bakes at speed (at least `rebuild_move_m`, at
/// most [`REBAKE_MAX_M`]). The crossfade bands cover the travel, so fewer re-bakes cost only some
/// duplicated band instances (flightlod B2: at 0.3 s the re-bakes doubled the builds and the
/// render world's mesh uploads).
const REBAKE_S: f32 = 0.75;
const REBAKE_MAX_M: f32 = 15.0;

/// Cells per component side (126 m components → 31.5 m cells).
pub const CELLS: usize = 4;
/// A cell's diagonal (m), for "may reach into the fade ring" tests.
const CELL_DIAG_M: f32 = 45.0;
/// Camera movement between fade-ring rebuilds ([`GrassSettings::thin_rebuild_m`]).
const THIN_MARGIN_M: f32 = 16.0;
/// `grass.wgsl` fade below which an instance is invisible (its smoothstep shrink is < 1 %).
const INVISIBLE_FADE: f32 = 0.06;

/// Whether a cell build keeps an instance at distance `d` from the build camera. Owner play-test
/// (2026-10-04): "grass appears and disappears randomly". The old build thinned the fade ring at
/// random with a probability from the build camera's distance, while the shader fades by
/// shrinking every instance: each rebuild (every 2.5–16 m of movement) dropped a different set of
/// still-visible instances. Now an instance is dropped only when the shader would show it at < 1 %
/// size from any camera position before the next rebuild, so rebuilds never change what is seen.
fn keep_instance(d: f32, start: f32, end: f32) -> bool {
    let nearest = (d - THIN_MARGIN_M).max(0.0);
    let fade = 1.0 - ((nearest - start) / (end - start).max(0.5)).clamp(0.0, 1.0);
    fade > INVISIBLE_FADE
}

const SHADER: Handle<Shader> = uuid_handle!("6b1f3c2e-8d4a-4e57-a0c9-3f2b7d915e84");
/// The main-pass fragment (`grass_frag.wgsl`): HL's upward grass normal after the two-sided flip.
const FRAG_SHADER: Handle<Shader> = uuid_handle!("0d6a2f4b-93c1-4e7a-b5d8-71e2c94a3f06");

/// `OPENHL_GRASS_BACKFACE_UP=0`: the RC47 grass normals (upward blend in the vertex stage, which
/// Bevy's two-sided flip turned downward on back faces) and Bevy's standard fragment.
pub fn backface_up() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GRASS_BACKFACE_UP").map_or(true, |v| v.trim() != "0"))
}

pub type GrassMaterial = ExtendedMaterial<StandardMaterial, GrassExt>;

/// The wind library's layout (`objects::wind::WindExt`) widened under `OPENHL_GRASS_VT`
/// (`objects/wind_lib.wgsl`): rc90 light adds the terrain blend's parameters and the terrain-blend
/// stand-in textures (`terrain::vt`), so `grass.wgsl` keeps using the wind library as is.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[data(50, GrassParams, binding_array(101))]
#[bindless(index_table(range(50..55), binding(100)))]
pub struct GrassExt {
    pub params: WindParams,
    /// rc90 light: `MF_Virtual_Texturing_Terrain_Blend` of the instance (`hlmaterial::terrain_blend_params`), if on.
    pub blend: Option<[f32; 7]>,
    #[texture(51)]
    #[sampler(52)]
    pub vt_height: Handle<Image>,
    #[texture(53)]
    #[sampler(54)]
    pub vt_albedo: Handle<Image>,
}

impl GrassExt {
    pub fn new(params: WindParams, blend: Option<[f32; 7]>) -> Self {
        Self { params, blend, vt_height: crate::terrain::vt::HEIGHT, vt_albedo: crate::terrain::vt::ALBEDO }
    }
}

/// `GrassExt`'s uniform: the wind (`a`, `b`) and, rc90 light, the terrain blend (`c` = Distance_Near,
/// Distance_Far (m), Z_Offset_Near, Z_Offset_Far; `d` = Z_Contrast, Value_Blend_Offset, Value_Blend_Range (m),
/// on = 1). `grass_frag.wgsl` `grass_terrain_blend`.
#[derive(Clone, Copy, Debug, Default, bevy::render::render_resource::ShaderType)]
pub struct GrassParams {
    pub a: Vec4,
    pub b: Vec4,
    pub c: Vec4,
    pub d: Vec4,
}

impl From<&GrassExt> for GrassParams {
    fn from(g: &GrassExt) -> Self {
        let (c, d) = match g.blend.filter(|_| grass_terrain_blend_enabled()) {
            Some(p) => (Vec4::new(p[0], p[1], p[2], p[3]), Vec4::new(p[4], p[5], p[6], 1.0)),
            None => (Vec4::ZERO, Vec4::ZERO),
        };
        GrassParams { a: g.params.a, b: g.params.b, c, d }
    }
}

/// rc90 light: `OPENHL_GRASS_TERRAIN_BLEND=0` (or `OPENHL_TERRAIN_BLEND=0`): grass-placed meshes ignore
/// their instance's terrain blend (rc89: the forest moss mounds drawn in full moss green).
pub fn grass_terrain_blend_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let off = |k: &str| std::env::var(k).is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off"));
        !off("OPENHL_GRASS_TERRAIN_BLEND") && !off("OPENHL_TERRAIN_BLEND")
    })
}

impl MaterialExtension for GrassExt {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn prepass_vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        if backface_up() { ShaderRef::Handle(FRAG_SHADER) } else { ShaderRef::Default }
    }
    fn specialize(_: &MaterialExtensionPipeline, descriptor: &mut RenderPipelineDescriptor, layout: &MeshVertexBufferLayoutRef, _: MaterialExtensionKey<Self>) -> Result<(), SpecializedMeshPipelineError> {
        // The pivot lives in the same interleaved buffer: add it to whatever the base pipeline
        // (main, prepass) already reads.
        let piv = layout.0.get_layout(&[ATTRIBUTE_HL_PIVOT.at_shader_location(PIVOT_LOCATION), ATTRIBUTE_HL_LODFADE.at_shader_location(LODFADE_LOCATION)])?;
        if let Some(b) = descriptor.vertex.buffers.first_mut() {
            b.attributes.extend(piv.attributes);
        }
        if !backface_up() {
            descriptor.vertex.shader_defs.push("OPENHL_GRASS_LEGACY_NORMALS".into());
        }
        // rc90 light: the wind library's widened layout (terrain blend), every grass pipeline.
        descriptor.vertex.shader_defs.push("OPENHL_GRASS_VT".into());
        if let Some(f) = descriptor.fragment.as_mut() {
            f.shader_defs.push("OPENHL_GRASS_VT".into());
        }
        Ok(())
    }
}

#[derive(Resource, Clone, Debug)]
pub struct GrassSettings {
    pub enabled: bool,
    /// HL `grass.DensityScale` (1.0 at High).
    pub density: f32,
    /// HL `grass.CullDistanceScale` (1.0 at High).
    pub cull_scale: f32,
    /// HL `grass.LODDistanceScale`.
    pub lod_scale: f32,
    /// Cell builds in flight.
    pub max_tasks: usize,
    /// Near cells are rebuilt (per-instance LOD) when the camera moved this far (m).
    pub rebuild_move_m: f32,
    /// Vertex cap per cell (all materials).
    pub max_cell_verts: usize,
    /// Cells in a variety's fade ring are rebuilt (thinning) when the camera moved this far (m).
    pub thin_rebuild_m: f32,
    /// Guard band, velocity lead, build priority and the integration budget (`OPENHL_GRASS_FLIGHT=0` off).
    pub flight: bool,
    /// Cell builds in flight while the camera moves faster than [`MOVING_MPS`].
    pub max_tasks_moving: usize,
    /// Vertices of finished cells joining the scene per frame while moving (at least one cell).
    pub integrate_verts: usize,
    /// LOD crossfade (`OPENHL_GRASS_LOD_FADE=0` off).
    pub crossfade: bool,
    /// Pooled cell meshes rewritten in place ([`PoolMesh`]; `OPENHL_GRASS_POOL=0`: a new mesh per
    /// rebuild, the old path).
    pub pool: bool,
}

fn env_f(k: &str, d: f32) -> f32 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

impl Default for GrassSettings {
    fn default() -> Self {
        GrassSettings {
            enabled: std::env::var("OPENHL_GRASS").map_or(true, |v| v != "0"),
            density: env_f("OPENHL_GRASS_DENSITY", 1.0).clamp(0.0, 4.0),
            cull_scale: env_f("OPENHL_GRASS_CULL_SCALE", 1.0).clamp(0.1, 4.0),
            lod_scale: env_f("OPENHL_GRASS_LOD_SCALE", 1.0).clamp(0.1, 8.0),
            max_tasks: 3,
            rebuild_move_m: 2.5,
            max_cell_verts: 3_000_000,
            thin_rebuild_m: 16.0,
            flight: std::env::var("OPENHL_GRASS_FLIGHT").map_or(true, |v| v != "0"),
            max_tasks_moving: 5,
            // Flight lag (2026-10-13, `OPENHL_PREPARE_SPLIT` D4): at 400k a frame the render world's
            // mesh allocation + upload ran 11-13 ms a frame (~12 MiB of grass meshes, ~1 ms/MiB)
            // over grassland at sprint / turbo, the whole of the 25-33 ms frames. 120k ≈ 3-4 MiB.
            // Cells within GRASS_NEVER_HOLD_M always join. `OPENHL_GRASS_INTEGRATE_VERTS=<n>`
            // sets it; `OPENHL_GRASS_UPLOAD_THROTTLE=0` = the old 400k.
            integrate_verts: if std::env::var("OPENHL_GRASS_UPLOAD_THROTTLE").is_ok_and(|v| v == "0") {
                400_000
            } else {
                std::env::var("OPENHL_GRASS_INTEGRATE_VERTS").ok().and_then(|v| v.parse().ok()).unwrap_or(120_000)
            },
            crossfade: std::env::var("OPENHL_GRASS_LOD_FADE").map_or(true, |v| v != "0"),
            pool: std::env::var("OPENHL_GRASS_POOL").map_or(true, |v| v != "0"),
        }
    }
}

pub(super) fn build(app: &mut App) {
    let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
    if let Err(e) = shaders.insert(&SHADER, Shader::from_wgsl(include_str!("grass.wgsl"), "openhl/terrain/grass.wgsl")) {
        error!("grass: could not register grass.wgsl: {e}");
    }
    if let Err(e) = shaders.insert(&FRAG_SHADER, Shader::from_wgsl(include_str!("grass_frag.wgsl"), "openhl/terrain/grass_frag.wgsl")) {
        error!("grass: could not register grass_frag.wgsl: {e}");
    }
    // rc90 light: the terrain-blend stand-in the grass material binds (`terrain::vt`; hlmaterial's
    // layers plugin inserts the same placeholders when it runs first).
    {
        let mut images = app.world_mut().resource_mut::<Assets<Image>>();
        if !images.contains(&crate::terrain::vt::HEIGHT) {
            let (h, a) = crate::terrain::vt::placeholders();
            let _ = images.insert(&crate::terrain::vt::HEIGHT, h);
            let _ = images.insert(&crate::terrain::vt::ALBEDO, a);
        }
    }
    app.add_plugins(MaterialPlugin::<GrassMaterial>::default())
        .init_resource::<GrassSettings>()
        .init_resource::<GrassState>()
        // Ordered, but without the command flushes `.chain()` inserts after each system with
        // Commands (poll_meshes, update_cells, poll_cells): each was an exclusive sync point that
        // stalled the whole Update schedule. No grass system reads the previous one's commands:
        // they spawn / despawn entities of other cells, templates the next frame finds, and
        // mesh inserts the renderer picks up.
        .add_systems(Update, (stamp_start, poll_tiles, poll_meshes, sync_materials, update_cells, poll_cells, update_templates, stamp_end, log_stats).chain_ignore_deferred())
        .add_observer(on_load_layer)
        .add_observer(on_unload_layer)
        .add_observer(on_template_material);
    if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app
            .init_resource::<GrassWrites>()
            .add_systems(bevy::render::ExtractSchedule, extract_grass_writes)
            .add_systems(bevy::render::Render, write_grass_meshes.in_set(bevy::render::RenderSystems::PrepareResources));
    }
}

// ---------------------------------------------------------------------------
// grass.json
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug, Clone)]
struct GrassJson {
    format: u32,
    #[serde(default)]
    verts: usize,
    #[serde(default)]
    weights_file: String,
    #[serde(default)]
    types: Vec<TypeJson>,
    #[serde(default)]
    components: Vec<CompJson>,
    #[serde(default)]
    wind: HashMap<String, WindJson>,
}

#[derive(Deserialize, Debug, Clone)]
struct TypeJson {
    #[serde(default)]
    #[allow(dead_code)] // diagnostics (`{:?}`)
    name: String,
    #[serde(default)]
    varieties: Vec<VarietyJson>,
}

#[derive(Deserialize, Debug, Clone)]
struct VarietyJson {
    mesh: String,
    #[serde(default)]
    seasons: HashMap<String, String>,
    #[serde(default)]
    material_map: HashMap<String, String>,
    density: f32,
    #[serde(default)]
    grid: bool,
    #[serde(default = "one")]
    jitter: f32,
    cull_start_m: f32,
    cull_end_m: f32,
    #[serde(default)]
    min_lod: i32,
    #[serde(default)]
    scaling: String,
    scale_x: [f32; 2],
    scale_y: [f32; 2],
    scale_z: [f32; 2],
    #[serde(default = "yes")]
    random_rotation: bool,
    #[serde(default = "yes")]
    align: bool,
    #[serde(default)]
    shadow: bool,
}

fn one() -> f32 {
    1.0
}
fn yes() -> bool {
    true
}

#[derive(Deserialize, Debug, Clone)]
struct CompJson {
    name: String,
    offset: usize,
    types: Vec<usize>,
}

#[derive(Deserialize)]
struct SidecarJson {
    #[serde(default)]
    lods: Vec<SidecarLod>,
    #[serde(default)]
    ue_bounds: Option<UeBounds>,
}
#[derive(Deserialize)]
struct SidecarLod {
    glb: String,
    #[serde(default = "one")]
    screen_size: f32,
}
#[derive(Deserialize)]
struct UeBounds {
    sphere_radius: f32,
}

/// A mesh's sidecar: LOD glbs (asset-dir relative) with UE screen sizes, sphere radius (m).
#[derive(Clone, Debug)]
struct MeshInfo {
    lods: Vec<(String, f32)>,
    radius: f32,
}

struct TileData {
    json: GrassJson,
    bin: Vec<u8>,
    meshes: HashMap<String, MeshInfo>,
}

fn load_tile(dir: &Path, asset_dir: &Path) -> anyhow::Result<TileData> {
    use anyhow::Context;
    let json: GrassJson = serde_json::from_slice(&std::fs::read(dir.join("grass.json"))?).context("grass.json")?;
    anyhow::ensure!(json.format == 1, "grass.json format {}", json.format);
    let bin = if json.components.is_empty() { vec![] } else { std::fs::read(dir.join(&json.weights_file)).with_context(|| json.weights_file.clone())? };
    let v2 = json.verts * json.verts;
    for c in &json.components {
        anyhow::ensure!(c.offset + c.types.len() * v2 <= bin.len(), "component {}: weights beyond the file", c.name);
    }
    let mut meshes = HashMap::new();
    for t in &json.types {
        for v in &t.varieties {
            for key in std::iter::once(&v.mesh).chain(v.seasons.values()) {
                // UE's null mesh (a variety with no StaticMesh) exports as "None": nothing to draw.
                if meshes.contains_key(key) || key.is_empty() || key == "None" {
                    continue;
                }
                let side = asset_dir.join("meshes").join(format!("{key}.json"));
                match std::fs::read(&side).ok().and_then(|b| serde_json::from_slice::<SidecarJson>(&b).ok()) {
                    Some(s) if !s.lods.is_empty() => {
                        meshes.insert(key.clone(), MeshInfo { lods: s.lods.iter().map(|l| (l.glb.clone(), l.screen_size)).collect(), radius: s.ue_bounds.map_or(0.5, |b| b.sphere_radius * 0.01) });
                    }
                    _ => warn!("grass: no sidecar for mesh {key} ({})", side.display()),
                }
            }
        }
    }
    Ok(TileData { json, bin, meshes })
}

fn wind_params(w: Option<&WindJson>) -> WindParams {
    let dir = Vec2::new(0.8, 0.6);
    let Some(w) = w.filter(|w| w.distant_only != Some(true)) else {
        // No wind (rocks, shrubs without grass wind): kind 1 at zero amplitude, which also keeps
        // grass.wgsl's upward-normal blend off.
        return WindParams { a: Vec4::new(1.0, 0.0, 0.5, 1.0), b: Vec4::new(dir.x, dir.y, 0.0, 1.0) };
    };
    // As objects::wind::WindRegistry::add: grass sways from the pivot, "simple" barely moves.
    let intensity = w.intensity.unwrap_or(1.0);
    let speed = w.speed.unwrap_or(0.5);
    let weight = w.weight.unwrap_or(1.0);
    let (kind, amp, href) = match w.kind.as_str() {
        "grass" => (0.0, 0.06 * (w.max_wind_speed.unwrap_or(15.0) / 15.0).clamp(0.3, 2.0), 0.6),
        "simple" => (1.0, 0.012, 1.0),
        "leaves" => (2.0, 0.025 * intensity, 1.0),
        _ => (1.0, 0.0, 1.0),
    };
    WindParams { a: Vec4::new(kind, intensity, speed, weight), b: Vec4::new(dir.x, dir.y, amp, href) }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// CPU copy of one grass mesh (all LODs), shared with the cell builders.
struct MeshCpu {
    radius: f32,
    /// A primitive's mesh (material templates only need some mesh to sit on).
    template_mesh: Handle<Mesh>,
    /// (UE screen size, primitives).
    lods: Vec<(f32, Vec<PrimCpu>)>,
}

struct PrimCpu {
    material: String,
    pos: Vec<Vec3>,
    nrm: Vec<Vec3>,
    uv: Vec<Vec2>,
    tan: Vec<Vec4>,
    idx: Vec<u32>,
}

enum MeshEntry {
    Loading(Vec<Handle<Gltf>>, MeshInfo),
    Ready(Arc<MeshCpu>),
    Failed,
}

struct MatEntry {
    template: Entity,
    source: Option<Handle<StandardMaterial>>,
    grass: Option<Handle<GrassMaterial>>,
    wind: WindParams,
}

struct Cell {
    comp: usize,
    geom: Arc<CompGeom>,
    /// Quad range [x0, x1) × [y0, y1).
    rect: [usize; 4],
    lo: Vec3,
    hi: Vec3,
    origin: Vec3,
    /// Built: (variety set, camera at build, built with near LODs, lead point at build: the
    /// instances kept are those visible from anywhere along camera → lead).
    built: Option<(Vec<(u16, u16)>, Vec3, bool, Vec3)>,
    task: Option<Task<CellOut>>,
    entities: Vec<Entity>,
    /// Pool mode: the mesh each of `entities` draws (same order), rewritten in place by the next
    /// build that fits it. Empty on the old path.
    slots: Vec<Option<Slot>>,
    verts: usize,
    /// Farthest cull end of the set the running / last build used (m): the visible range for
    /// the pop counters.
    vis_end: f32,
    /// The running build re-bakes near LODs of a drawn cell.
    rebake: bool,
}

struct Tile {
    tier: TierId,
    dir: PathBuf,
    prefix: String,
    task: Option<Task<anyhow::Result<TileData>>>,
    data: Option<Arc<TileData>>,
    cells: Vec<Cell>,
    cells_ready: bool,
}

#[derive(Resource, Default)]
struct GrassState {
    tiles: Vec<Tile>,
    meshes: HashMap<String, MeshEntry>,
    materials: HashMap<String, MatEntry>,
    season: String,
    in_flight: usize,
    /// Cells to (re)build, most urgent last.
    queue: Vec<Cand>,
    /// Camera speed (m/s, smoothed) and the re-bake distance it implies.
    speed: f32,
    rebake_m: f32,
    built_ms: f32,
    builds: usize,
    /// Main-thread cost of the grass systems since the last stats line, per phase.
    prof: Prof,
    /// Something the cell scan reads changed besides the camera (a build finished, a mesh or
    /// material twin became ready, a tile came or went, the season, the settings): the next
    /// scan is due without camera movement ([`scan_due`]).
    scan_dirty: bool,
    /// A material template was added whose twin is not made yet ([`sync_materials`] has work).
    twins_pending: bool,
    /// Pool mode: meshes no cell draws, kept for the next build that fits one.
    free: Vec<PoolMesh>,
    /// In-place writes for the render world ([`extract_grass_writes`] takes them each frame).
    writes: Vec<GrassWrite>,
    /// Pool stats since the last stats line: builds' meshes rewritten in their own cell's mesh,
    /// taken from the free list, created; bytes written in place.
    pool_stats: (usize, usize, usize, usize),
}

// ---------------------------------------------------------------------------
// Mesh pool (`OPENHL_GRASS_POOL`, default on)
// ---------------------------------------------------------------------------
//
// Flight / combat lag (perf41 r3on, 2026-10-16): every cell rebuild (near cells re-bake their
// per-instance LODs every 2.5-4.5 m of travel) made new `Mesh` assets, 17-48 meshes and 3-18 MiB a
// frame through the render world's mesh allocator: free + allocate + Bevy's per-attribute strided
// interleave straight into write-combined staging memory, 8-13 ms of PrepareAssets ("mesh
// alloc+upload"), plus the despawn / spawn and re-batching of every cell entity. Now a cell's
// meshes are sized in capacity classes (a quarter octave, zero tail: unused indices are 0, so the
// tail is degenerate triangles) and a rebuild that fits writes the worker's pre-interleaved bytes
// over the same mesh's slab range in the render world (one sequential copy per mesh), on the same
// entity. Meshes a cell no longer needs go to a free list for other cells (traversal: cells
// dropped behind feed the ones built ahead). The vertices are exactly the old path's (same
// placement, LOD, crossfade tags, packing): only where they are stored changed.

/// Bytes of free-list meshes kept at most (beyond it the oldest are dropped).
const POOL_FREE_MAX_BYTES: usize = 64 << 20;

/// A pooled cell mesh: its layout, capacity (vertices, indices) and the indices its last
/// content used (a smaller next content zeroes the rest).
struct PoolMesh {
    mesh: Handle<Mesh>,
    key: u64,
    stride: usize,
    vcap: usize,
    icap: usize,
    used_idx: usize,
}

impl PoolMesh {
    fn bytes(&self) -> usize {
        self.vcap * self.stride + self.icap * 4
    }
    /// Whether content of `nv` vertices / `ni` indices with layout `key` fits without wasting
    /// more than one capacity class's doubling.
    fn fits(&self, key: u64, nv: usize, ni: usize) -> bool {
        self.key == key && self.vcap >= nv && self.icap >= ni && self.vcap <= cap_class(nv) * 2 && self.icap <= cap_class(ni) * 2
    }
}

/// A cell entity's material and its pooled mesh.
struct Slot {
    mat: String,
    shadow: bool,
    pm: PoolMesh,
}

/// Capacity class of `n` elements: rounded up to a quarter octave (≤ 25 % slack), at least 64.
fn cap_class(n: usize) -> usize {
    let n = n.max(64);
    let b = 1usize << (usize::BITS - 1 - n.leading_zeros());
    let step = (b / 4).max(16);
    n.div_ceil(step) * step
}

/// Layout identity of a mesh's vertex buffer (attribute ids and formats, in buffer order).
fn layout_key(m: &Mesh) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (a, v) in m.attributes() {
        a.id.hash(&mut h);
        VertexFormat::from(v).hash(&mut h);
    }
    h.finish()
}

/// One in-place rewrite of a pooled mesh: its vertex bytes (interleaved as Bevy uploads them)
/// and its indices (plus zeros over the previous content's longer tail).
struct GrassWrite {
    mesh: AssetId<Mesh>,
    stride: usize,
    vbytes: Vec<u8>,
    /// Index bytes (u32, little-endian).
    ibytes: Vec<u8>,
    /// Frames this write already waited for its mesh to be in a slab.
    tries: u8,
}

/// A build's mesh in pool mode: the bytes to write in place when it reuses a pooled mesh.
struct PoolOut {
    key: u64,
    stride: usize,
    vcap: usize,
    icap: usize,
    vbytes: Vec<u8>,
    /// The used indices' bytes (u32).
    ibytes: Vec<u8>,
}

impl GrassState {
    fn put_free(&mut self, pm: PoolMesh) {
        self.free.push(pm);
        let mut total: usize = self.free.iter().map(PoolMesh::bytes).sum();
        while total > POOL_FREE_MAX_BYTES && !self.free.is_empty() {
            total -= self.free.remove(0).bytes();
        }
    }
    /// The smallest free mesh `fits` this content.
    fn take_free(&mut self, key: u64, nv: usize, ni: usize) -> Option<PoolMesh> {
        let i = self.free.iter().enumerate().filter(|(_, p)| p.fits(key, nv, ni)).min_by_key(|(_, p)| p.bytes()).map(|(i, _)| i)?;
        Some(self.free.swap_remove(i))
    }
}

/// Despawns a cell's entities; in pool mode their meshes go to the free list.
fn release_cell(c: &mut Cell, commands: &mut Commands, free: &mut GrassState) {
    for e in c.entities.drain(..) {
        commands.entity(e).try_despawn();
    }
    for s in c.slots.drain(..).flatten() {
        free.put_free(s.pm);
    }
}

/// Render world: this frame's in-place writes (and any still waiting for their mesh).
#[derive(Resource, Default)]
struct GrassWrites(Vec<GrassWrite>);

fn extract_grass_writes(mut main: ResMut<bevy::render::MainWorld>, mut out: ResMut<GrassWrites>) {
    if let Some(mut st) = main.get_resource_mut::<GrassState>()
        && !st.writes.is_empty()
    {
        out.0.append(&mut st.writes);
    }
}

/// Render-world cost of [`write_grass_meshes`]: (ms, frames, bytes) since the stats line took it.
static WRITE_STATS: std::sync::Mutex<(f32, u32, usize)> = std::sync::Mutex::new((0.0, 0, 0));

/// Writes pooled meshes' new content over their slab ranges (after PrepareAssets placed them,
/// before the draws). A mesh not in a slab yet (just added) waits a few frames.
fn write_grass_meshes(mut w: ResMut<GrassWrites>, alloc: Res<bevy::render::mesh::allocator::MeshAllocator>, queue: Res<bevy::render::renderer::RenderQueue>) {
    let t = Instant::now();
    let mut bytes = 0;
    let mut keep = vec![];
    for mut u in w.0.drain(..) {
        let (Some(vs), Some(is)) = (alloc.mesh_vertex_slice(&u.mesh), alloc.mesh_index_slice(&u.mesh)) else {
            u.tries += 1;
            if u.tries < 8 {
                keep.push(u);
            }
            continue;
        };
        let nv = u.vbytes.len() / u.stride.max(1);
        if (vs.range.end - vs.range.start) as usize >= nv && (is.range.end - is.range.start) as usize * 4 >= u.ibytes.len() {
            if !u.vbytes.is_empty() {
                queue.write_buffer(vs.buffer, vs.range.start as u64 * u.stride as u64, &u.vbytes);
            }
            if !u.ibytes.is_empty() {
                queue.write_buffer(is.buffer, is.range.start as u64 * 4, &u.ibytes);
            }
            bytes += u.vbytes.len() + u.ibytes.len();
        }
    }
    w.0 = keep;
    let mut d = WRITE_STATS.lock().unwrap_or_else(|e| e.into_inner());
    d.0 += t.elapsed().as_secs_f32() * 1000.0;
    d.1 += 1;
    d.2 += bytes;
}

/// Main-thread phases of the grass systems, in schedule order ([`Prof`]).
const PH_TILES: usize = 0;
const PH_MESHES: usize = 1;
const PH_MATS: usize = 2;
const PH_SCAN: usize = 3;
const PH_START: usize = 4;
const PH_JOIN: usize = 5;
const PH_TEMPL: usize = 6;
const PHASES: usize = 7;
const PHASE_NAMES: [&str; PHASES] = ["tiles", "meshes", "material sync", "cell scans", "build starts", "cell joins", "templates"];

/// Main-thread cost of the grass systems since the last stats line. Each phase times its own
/// work. The old single figure was the wall time from the first grass system to the last, which
/// also counted every other Update system the executor ran in between and the three command
/// flushes the chain forced (laptop: 5.8 ms standing, 21-40 ms moving, while the grass work
/// itself was a fraction of a millisecond); it stays as `span` for comparison.
#[derive(Default)]
struct Prof {
    t0: Option<Instant>,
    frame: [f32; PHASES],
    frames: u32,
    total: f32,
    worst: f32,
    phases: [f32; PHASES],
    span: f32,
    scans: u32,
    /// Finished cells held for a later frame by the join budgets.
    held: u32,
}

impl Prof {
    fn add(&mut self, phase: usize, t0: Instant) {
        self.frame[phase] += t0.elapsed().as_secs_f32() * 1000.0;
    }
    fn start_frame(&mut self) {
        self.t0 = Some(Instant::now());
        self.frame = [0.0; PHASES];
    }
    fn end_frame(&mut self) {
        let Some(t0) = self.t0.take() else { return };
        self.span += t0.elapsed().as_secs_f32() * 1000.0;
        let ms: f32 = self.frame.iter().sum();
        for (a, f) in self.phases.iter_mut().zip(self.frame) {
            *a += f;
        }
        self.frames += 1;
        self.total += ms;
        self.worst = self.worst.max(ms);
    }
}

fn stamp_start(mut st: ResMut<GrassState>) {
    st.prof.start_frame();
}

fn stamp_end(mut st: ResMut<GrassState>) {
    st.prof.end_frame();
}

#[derive(Component)]
struct GrassTemplate(String);

/// A merged grass cell mesh.
#[derive(Component)]
pub struct GrassChunk;

// ---------------------------------------------------------------------------
// Layer hooks (rides on the tier's terrain.json layer)
// ---------------------------------------------------------------------------

fn on_load_layer(ev: On<LoadLayer>, settings: Res<GrassSettings>, mut st: ResMut<GrassState>) {
    if !settings.enabled || !ev.name.eq_ignore_ascii_case(super::LAYER_FILE) {
        return;
    }
    let dir = ev.tier_dir.clone();
    if !dir.join("grass.json").is_file() {
        return;
    }
    let Some(prefix) = ev.asset_prefix.clone() else { return };
    let asset_dir = ev.asset_dir.clone();
    let d = dir.clone();
    let task = AsyncComputeTaskPool::get().spawn(async move { load_tile(&d, &asset_dir) });
    st.tiles.push(Tile { tier: ev.tier, dir, prefix, task: Some(task), data: None, cells: vec![], cells_ready: false });
}

fn on_unload_layer(ev: On<UnloadLayer>, mut commands: Commands, mut st: ResMut<GrassState>) {
    if !ev.name.eq_ignore_ascii_case(super::LAYER_FILE) {
        return;
    }
    let st = &mut *st;
    st.queue.clear(); // indices into `tiles`
    st.scan_dirty = true;
    let mut tiles = std::mem::take(&mut st.tiles);
    tiles.retain_mut(|t| {
        if t.tier != ev.tier {
            return true;
        }
        for c in &mut t.cells {
            if c.task.take().is_some() {
                st.in_flight = st.in_flight.saturating_sub(1);
            }
            release_cell(c, &mut commands, st);
        }
        false
    });
    st.tiles = tiles;
}

/// hlmaterial built a template's StandardMaterial: keep the handle, and take the template out
/// of the GltfMaterialName pipeline so `objects::wind` doesn't swap it for a wind twin.
fn on_template_material(ev: On<Insert, MeshMaterial3d<StandardMaterial>>, q: Query<(&GrassTemplate, &MeshMaterial3d<StandardMaterial>)>, mut commands: Commands, mut st: ResMut<GrassState>) {
    let Ok((t, m)) = q.get(ev.entity) else { return };
    if let Some(e) = st.materials.get_mut(&t.0) {
        e.source = Some(m.0.clone());
    }
    commands.entity(ev.entity).remove::<GltfMaterialName>();
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

fn poll_tiles(mut st: ResMut<GrassState>, terrains: Res<Terrains>, server: Res<AssetServer>, season: Option<Res<crate::world::seasons::SeasonState>>) {
    let t0 = Instant::now();
    let st = &mut *st;
    let season_now = season.map_or("spring", |s| s.season.name());
    let season_changed = st.season != season_now;
    if season_changed {
        st.season = season_now.to_owned();
        st.scan_dirty = true;
        // Season meshes differ: rebuild everything that is built.
        for t in &mut st.tiles {
            for c in &mut t.cells {
                c.built = None;
            }
        }
    }
    let mut wanted: Vec<(String, MeshInfo, String)> = vec![];
    for t in &mut st.tiles {
        if let Some(task) = t.task.as_mut()
            && let Some(r) = block_on(future::poll_once(task))
        {
            t.task = None;
            match r {
                Ok(d) => t.data = Some(Arc::new(d)),
                Err(e) => warn!("grass {}: {e:#}", t.dir.display()),
            }
        }
        let Some(data) = t.data.clone() else { continue };
        if t.cells_ready {
            continue;
        }
        let Some(ti) = terrains.items.iter().find(|x| x.owner == Some(t.tier)) else { continue };
        if ti.phase != TerrainPhase::Ready {
            continue;
        }
        // Cells per component, matched to the terrain's components by name (in order for repeats).
        let mut used = HashSet::new();
        for (ci, c) in data.json.components.iter().enumerate() {
            let Some((gi, g)) = ti.geoms.iter().enumerate().find(|(i, g)| g.name == c.name && !used.contains(i)) else { continue };
            used.insert(gi);
            if g.v != data.json.verts {
                warn!("grass {}: component {} has {} verts, grass maps {}", t.dir.display(), c.name, g.v, data.json.verts);
                continue;
            }
            let q = g.q;
            for cy in 0..CELLS {
                for cx in 0..CELLS {
                    let rect = [cx * q / CELLS, (cx + 1) * q / CELLS, cy * q / CELLS, (cy + 1) * q / CELLS];
                    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
                    for y in rect[2]..=rect[3] {
                        for x in rect[0]..=rect[1] {
                            let p = g.pos[y * g.v + x];
                            lo = lo.min(p);
                            hi = hi.max(p);
                        }
                    }
                    // Centred: keeps the half-float pivots small.
                    let origin = g.origin + g.pos[((rect[2] + rect[3]) / 2) * g.v + (rect[0] + rect[1]) / 2];
                    t.cells.push(Cell { comp: ci, geom: g.clone(), rect, lo: g.origin + lo, hi: g.origin + hi, origin, built: None, task: None, entities: vec![], slots: vec![], verts: 0, vis_end: 0.0, rebake: false });
                }
            }
        }
        t.cells_ready = true;
        st.scan_dirty = true;
        info!("grass {}: {} components, {} cells, {} grass types", t.dir.display(), data.json.components.len(), t.cells.len(), data.json.types.len());
        for ty in &data.json.types {
            for v in &ty.varieties {
                let key = v.seasons.get(&st.season).unwrap_or(&v.mesh);
                if let Some(info) = data.meshes.get(key) {
                    wanted.push((key.clone(), info.clone(), t.prefix.clone()));
                }
            }
        }
    }
    // Season switches can need new meshes for already-ready tiles (newly ready tiles asked above).
    for t in st.tiles.iter().filter(|t| season_changed && t.cells_ready) {
        let Some(data) = &t.data else { continue };
        for ty in &data.json.types {
            for v in &ty.varieties {
                let key = v.seasons.get(&st.season).unwrap_or(&v.mesh);
                if !st.meshes.contains_key(key)
                    && let Some(info) = data.meshes.get(key)
                {
                    wanted.push((key.clone(), info.clone(), t.prefix.clone()));
                }
            }
        }
    }
    for (key, info, prefix) in wanted {
        st.meshes.entry(key).or_insert_with(|| MeshEntry::Loading(info.lods.iter().map(|(glb, _)| server.load::<Gltf>(format!("{prefix}{glb}"))).collect(), info.clone()));
    }
    st.prof.add(PH_TILES, t0);
}

fn values3(m: &Mesh, a: MeshVertexAttribute) -> Option<Vec<Vec3>> {
    match m.attribute(a)? {
        VertexAttributeValues::Float32x3(v) => Some(v.iter().map(|x| Vec3::from(*x)).collect()),
        _ => None,
    }
}

fn poll_meshes(
    mut commands: Commands,
    mut st: ResMut<GrassState>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    gmeshes: Res<Assets<GltfMesh>>,
    meshes: Res<Assets<Mesh>>,
) {
    let t0 = Instant::now();
    let st = &mut *st;
    let mut new_mats: Vec<(String, Handle<Mesh>)> = vec![];
    for (key, entry) in st.meshes.iter_mut() {
        let MeshEntry::Loading(handles, info) = entry else { continue };
        if handles.iter().any(|h| server.load_state(h).is_failed()) {
            warn!("grass: mesh {key} failed to load");
            *entry = MeshEntry::Failed;
            st.scan_dirty = true;
            continue;
        }
        if !handles.iter().all(|h| gltfs.get(h).is_some()) {
            continue;
        }
        let mut lods = vec![];
        let mut ok = true;
        let mut template_mesh = None;
        for (h, (_, screen)) in handles.iter().zip(&info.lods) {
            let g = gltfs.get(h).unwrap();
            let names: HashMap<_, String> = g.named_materials.iter().map(|(n, h)| (h.id(), n.to_string())).collect();
            let mut prims = vec![];
            for gm in g.meshes.iter().filter_map(|h| gmeshes.get(h)) {
                for p in &gm.primitives {
                    if meshes.get(&p.mesh).is_none() {
                        ok = false;
                        continue;
                    }
                    // (`meshmem::read`: a pool mesh a tier shares may have been released to the render world.)
                    let Some(m) = crate::meshmem::read(&meshes, None, &server, p.mesh.id()) else { continue };
                    let m = &*m;
                    let material = p.material.as_ref().and_then(|h| names.get(&h.id())).cloned().unwrap_or_default();
                    let (Some(pos), Some(Indices::U32(_) | Indices::U16(_))) = (values3(m, Mesh::ATTRIBUTE_POSITION), m.indices()) else { continue };
                    let n = pos.len();
                    // (Normals / tangents / UVs may be packed, `vpack`: read back as f32.)
                    let nrm = crate::vpack::read_f3(m, Mesh::ATTRIBUTE_NORMAL).map_or_else(|| vec![Vec3::Y; n], |v| v.into_iter().map(Vec3::from).collect());
                    let uv = crate::vpack::read_f2(m, Mesh::ATTRIBUTE_UV_0).map_or_else(|| vec![Vec2::ZERO; n], |v| v.into_iter().map(Vec2::from).collect());
                    let tan = crate::vpack::read_f4(m, Mesh::ATTRIBUTE_TANGENT).map_or_else(|| vec![Vec4::new(1.0, 0.0, 0.0, 1.0); n], |v| v.into_iter().map(Vec4::from).collect());
                    let idx: Vec<u32> = m.indices().unwrap().iter().map(|i| i as u32).collect();
                    if !material.is_empty() {
                        new_mats.push((material.clone(), p.mesh.clone()));
                    }
                    template_mesh.get_or_insert_with(|| p.mesh.clone());
                    prims.push(PrimCpu { material, pos, nrm, uv, tan, idx });
                }
            }
            lods.push((*screen, prims));
        }
        if !ok {
            continue;
        }
        *entry = MeshEntry::Ready(Arc::new(MeshCpu { radius: info.radius, template_mesh: template_mesh.unwrap_or_default(), lods }));
        st.scan_dirty = true;
    }
    // Material templates for the meshes' own materials (overrides are requested by update_cells).
    for (name, mesh) in new_mats {
        ensure_template(&mut commands, st, &name, mesh);
    }
    st.prof.add(PH_MESHES, t0);
}

fn ensure_template(commands: &mut Commands, st: &mut GrassState, name: &str, mesh: Handle<Mesh>) {
    if st.materials.contains_key(name) {
        return;
    }
    let wind = st.tiles.iter().filter_map(|t| t.data.as_ref()).find_map(|d| d.json.wind.get(name)).map_or_else(|| wind_params(None), |w| wind_params(Some(w)));
    let e = commands.spawn((Name::new(format!("grass material {name}")), Mesh3d(mesh), GltfMaterialName(name.to_owned()), Transform::default(), Visibility::Hidden, NotShadowCaster, GrassTemplate(name.to_owned()))).id();
    st.materials.insert(name.to_owned(), MatEntry { template: e, source: None, grass: None, wind });
    st.twins_pending = true;
}

/// Twins: created once the source exists, and kept in sync (hlmaterial / texstream fill it later).
fn sync_materials(mut st: ResMut<GrassState>, mut events: MessageReader<AssetEvent<StandardMaterial>>, std_mats: Res<Assets<StandardMaterial>>, mut grass_mats: ResMut<Assets<GrassMaterial>>) {
    let t0 = Instant::now();
    let modified: HashSet<AssetId<StandardMaterial>> = events.read().filter_map(|e| if let AssetEvent::Modified { id } = e { Some(*id) } else { None }).collect();
    // Nothing changed and every twin exists: no work (this ran over every material each frame).
    if modified.is_empty() && !st.twins_pending {
        return;
    }
    let st = &mut *st;
    let mut pending = false;
    for (name, m) in st.materials.iter_mut() {
        if m.grass.is_none() {
            pending = true;
        }
        let Some(src) = &m.source else { continue };
        let Some(base) = std_mats.get(src) else { continue };
        // rc90 light: the instance's terrain blend (registered by hlmaterial when it mapped it).
        let blend = crate::hlmaterial::terrain_blend_params(name);
        match &m.grass {
            None => {
                m.grass = Some(grass_mats.add(GrassMaterial { base: base.clone(), extension: GrassExt::new(m.wind, blend) }));
                // Varieties on this material may be drawable now.
                st.scan_dirty = true;
            }
            Some(h) if modified.contains(&src.id()) => {
                if let Some(mut g) = grass_mats.get_mut(h) {
                    g.base = base.clone();
                    g.extension.blend = blend;
                }
            }
            _ => {}
        }
    }
    // Stays pending while a template's source material is not there yet.
    st.twins_pending = pending && st.materials.values().any(|m| m.grass.is_none());
    st.prof.add(PH_MATS, t0);
}

// ---------------------------------------------------------------------------
// Cells
// ---------------------------------------------------------------------------

fn box_distance(p: Vec3, lo: Vec3, hi: Vec3) -> f32 {
    (lo - p).max(p - hi).max(Vec3::ZERO).length()
}

/// Distance (m) at which an instance of `mesh` at scale `s` switches to its last LOD.
fn last_lod_distance(mesh: &MeshCpu, s: f32, lod_scale: f32) -> f32 {
    mesh.lods.last().map_or(0.0, |l| 2.0 * mesh.radius * s / l.0.max(0.001) * lod_scale)
}

struct Item {
    ty: usize,
    var: usize,
    map: usize,
    v: VarietyJson,
    mesh: Arc<MeshCpu>,
}

struct CellJob {
    geom: Arc<CompGeom>,
    data: Arc<TileData>,
    comp: usize,
    rect: [usize; 4],
    origin: Vec3,
    cam: Vec3,
    items: Vec<Item>,
    density: f32,
    cull_scale: f32,
    lod_scale: f32,
    max_verts: usize,
    /// Near cells only: normal maps need tangents; farther cells save 16 B a vertex.
    tangents: bool,
    /// Where the camera is heading (= `cam` when still): instances visible from anywhere on
    /// cam → lead are kept.
    lead: Vec3,
    /// LOD crossfade, and how far (m) the camera may move before the next re-bake.
    crossfade: bool,
    band_extra: f32,
    /// Pool mode: meshes padded to capacity classes, with their interleaved bytes.
    pool: bool,
}

/// A cell to (re)build.
struct Cand {
    /// 0: not drawn and in view now (a visible gap), 1: not drawn (prefetch: guard band / lead),
    /// 2: drawn (re-bake, set change, thinning). Served by (class, distance).
    class: u8,
    d: f32,
    tile: usize,
    cell: usize,
    set: Vec<(u16, u16)>,
    near: bool,
    vis_end: f32,
    rebake: bool,
}

/// The LOD switch an instance at distance `d` straddles, if any: (farther LOD index, switch
/// distance D, dither ramp width W). Within W/2 + `band_extra` of D (the ramp plus the camera's
/// travel until the next re-bake) both LODs are built. W = 10 % of D, at least 2 m.
fn lod_band(d: f32, switches: &[(usize, f32)], band_extra: f32) -> Option<(usize, f32, f32)> {
    switches.iter().find_map(|&(i, sw)| {
        let w = (sw * 0.1).max(2.0);
        ((d - sw).abs() < w * 0.5 + band_extra).then_some((i, sw, w))
    })
}

/// Distance from `p` to the segment a → b.
fn seg_distance(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() < 1e-6 { 0.0 } else { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) };
    p.distance(a + ab * t)
}

/// One (material, shadow) mesh of a built cell.
struct OutMesh {
    mat: String,
    shadow: bool,
    mesh: Mesh,
    /// Local bounds.
    lo: Vec3,
    hi: Vec3,
    /// Vertices used.
    nv: usize,
    /// Pool mode: the content's bytes, for an in-place rewrite.
    pool: Option<PoolOut>,
}

struct CellOut {
    meshes: Vec<OutMesh>,
    instances: usize,
    capped: bool,
    ms: f32,
}

/// Seconds between cell scans while anything changed (the old fixed rate).
const SCAN_MIN_S: f32 = 0.2;
/// Seconds between cell scans when nothing changed (a safety net: a still scene needs none).
const SCAN_MAX_S: f32 = 2.0;
/// Camera / lead-point travel (m) since the last scan that counts as a change.
const SCAN_STILL_M: f32 = 0.1;

/// Whether the cell scan runs this frame. It was every 0.2 s whatever happened; its result
/// only depends on the camera, the lead point (velocity, which also sets the re-bake distance)
/// and what `scan_dirty` tracks, so a still scene with nothing finishing skips it. With any
/// change it runs exactly as before: every `SCAN_MIN_S`, or at once after `move_m` of travel.
fn scan_due(since_s: f32, cam_moved_m: f32, lead_moved_m: f32, dirty: bool, move_m: f32) -> bool {
    let moved = cam_moved_m.max(lead_moved_m);
    moved > move_m || since_s >= SCAN_MAX_S || (since_s >= SCAN_MIN_S && (dirty || moved > SCAN_STILL_M))
}

/// The cell scan (every cell's wanted variety set) runs when the camera moved or an input changed
/// ([`scan_due`]), so its cost stays off most frames; builds are started from its queue every frame.
#[allow(clippy::too_many_arguments)]
fn update_cells(
    settings: Res<GrassSettings>,
    time: Res<Time>,
    mut last: Local<(f32, Vec3, Vec3)>,
    mut motion: Local<Option<(Vec3, f32)>>,
    mut vel: Local<Vec3>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut commands: Commands,
    mut st: ResMut<GrassState>,
) {
    if !settings.enabled {
        return;
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    let st = &mut *st;
    let now = time.elapsed_secs();
    // Camera velocity (smoothed over ~0.25 s; a teleport is not a heading).
    if let Some((p, t)) = *motion {
        let dt = now - t;
        if dt > 1e-4 {
            let v = (cam - p) / dt;
            *vel = if v.length() > 200.0 { Vec3::ZERO } else { vel.lerp(v, (dt * 4.0).min(1.0)) };
        }
    }
    *motion = Some((cam, now));
    let v = if settings.flight { *vel } else { Vec3::ZERO };
    st.speed = v.length();
    st.rebake_m = if settings.flight { settings.rebuild_move_m.max((st.speed * REBAKE_S).min(REBAKE_MAX_M)) } else { settings.rebuild_move_m };
    if settings.is_changed() {
        st.scan_dirty = true;
    }
    let lead = lead_point(cam, v);
    // (A teleport is far from the last scan's camera: due at once.)
    if scan_due(now - last.0,last.1.distance(cam), last.2.distance(lead), st.scan_dirty, settings.rebuild_move_m * 0.5) {
        *last = (now, cam, lead);
        st.scan_dirty = false;
        let t0 = Instant::now();
        scan_cells(&settings, cam, v, &mut commands, st);
        st.prof.add(PH_SCAN, t0);
        st.prof.scans += 1;
    }
    let t0 = Instant::now();
    start_builds(&settings, cam, v, st);
    st.prof.add(PH_START, t0);
}

/// The camera's lead point for grass prefetch.
fn lead_point(cam: Vec3, vel: Vec3) -> Vec3 {
    cam + (vel * GRASS_LEAD_S).clamp_length_max(GRASS_LEAD_MAX_M)
}

fn scan_cells(settings: &GrassSettings, cam: Vec3, vel: Vec3, commands: &mut Commands, st: &mut GrassState) {
    let season = st.season.clone();
    let flight = settings.flight;
    let lead = lead_point(cam, vel);
    let (add, keep) = if flight { (GUARD_ADD, GUARD_KEEP) } else { (1.0, 1.0) };
    let rebake_m = st.rebake_m;
    let mut cands: Vec<Cand> = vec![];
    let mut need_templates: Vec<(String, Handle<Mesh>)> = vec![];
    let mut released: Vec<PoolMesh> = vec![];
    for (ti, t) in st.tiles.iter_mut().enumerate() {
        let Some(data) = t.data.clone() else { continue };
        // Per (type, variety), once per scan: drawable (mesh + every material twin ready) →
        // (end cull, start cull, last-LOD distance).
        let ready: Vec<Vec<Option<(f32, f32, f32)>>> = data
            .json
            .types
            .iter()
            .map(|tj| {
                tj.varieties
                    .iter()
                    .map(|v| {
                        if v.density <= 0.0 {
                            return None;
                        }
                        let Some(MeshEntry::Ready(m)) = st.meshes.get(v.seasons.get(&season).unwrap_or(&v.mesh)) else { return None };
                        let mut ok = true;
                        for p in m.lods.iter().flat_map(|l| l.1.iter()) {
                            let name = v.material_map.get(&p.material).unwrap_or(&p.material);
                            match st.materials.get(name) {
                                Some(e) if e.grass.is_some() => {}
                                Some(_) => ok = false,
                                None => {
                                    ok = false;
                                    need_templates.push((name.clone(), m.template_mesh.clone()));
                                }
                            }
                        }
                        let smax = v.scale_x[1].max(v.scale_y[1]).max(v.scale_z[1]);
                        ok.then(|| (v.cull_end_m * settings.cull_scale, v.cull_start_m * settings.cull_scale, last_lod_distance(m, smax, settings.lod_scale)))
                    })
                    .collect()
            })
            .collect();
        // Farthest cull end of any drawable variety here: an empty cell beyond it has nothing to
        // do (render-10 B: the scan was most of grass's ~1.2 ms/frame main-thread cost).
        let max_end = ready.iter().flatten().flatten().map(|r| r.0).fold(0.0f32, f32::max);
        for (ci, c) in t.cells.iter_mut().enumerate() {
            if c.task.is_some() {
                continue;
            }
            let d = box_distance(cam, c.lo, c.hi);
            // Wanted by distance to the camera or to where it is heading (flight prefetch).
            let dw = if flight { d.min(box_distance(lead, c.lo, c.hi)) } else { d };
            if dw >= max_end * keep && c.entities.is_empty() && c.built.is_none() {
                continue;
            }
            let comp = &data.json.components[c.comp];
            let mut set = vec![];
            let mut near = false;
            let mut ring = false;
            let mut vis_end = 0.0f32;
            let mut in_view = false;
            for &ty in &comp.types {
                let Some(vs) = ready.get(ty) else { continue };
                for (vi, r) in vs.iter().enumerate() {
                    let Some((end, start, lod_far)) = *r else { continue };
                    // UE's guard band: start within `add` × the end, drop beyond `keep` ×.
                    let had = c.built.as_ref().is_some_and(|b| b.0.contains(&(ty as u16, vi as u16)));
                    if !(dw < end * add || (had && dw < end * keep)) {
                        continue;
                    }
                    near |= d < lod_far + rebake_m;
                    ring |= d + CELL_DIAG_M > start;
                    vis_end = vis_end.max(end);
                    in_view |= d < end;
                    set.push((ty as u16, vi as u16));
                }
            }
            if set.is_empty() {
                if !c.entities.is_empty() {
                    if d < c.vis_end * 0.9 {
                        crate::world::flightstats::bump(&crate::world::flightstats::GRASS_DROP, 1);
                    }
                    for e in c.entities.drain(..) {
                        commands.entity(e).try_despawn();
                    }
                    released.extend(c.slots.drain(..).flatten().map(|s| s.pm));
                }
                c.built = None;
                c.verts = 0;
                continue;
            }
            let (rebuild, rebake) = match &c.built {
                None => (true, false),
                Some((bset, bcam, bnear, blead)) => {
                    let lod = near && bcam.distance(cam) > rebake_m;
                    let thin = ring && seg_distance(cam, *bcam, *blead) > settings.thin_rebuild_m;
                    (*bset != set || lod || (*bnear && !near) || thin, lod && *bset == set && !thin)
                }
            };
            if rebuild {
                let drawn = !c.entities.is_empty();
                let class = if !flight {
                    0
                } else if !drawn && in_view {
                    0
                } else if !drawn {
                    1
                } else {
                    2
                };
                cands.push(Cand { class, d, tile: ti, cell: ci, set, near, vis_end, rebake: rebake && drawn });
            }
        }
    }
    for pm in released {
        st.put_free(pm);
    }
    // Override materials (the variety's `OverrideMaterials`): a template on one of its meshes.
    for (name, mesh) in need_templates {
        ensure_template(commands, st, &name, mesh);
    }
    // Most urgent last (popped first): gaps in view, then prefetch, then rebuilds; nearest first.
    cands.sort_by(|a, b| b.class.cmp(&a.class).then(b.d.total_cmp(&a.d)));
    st.queue = cands;
}

fn start_builds(settings: &GrassSettings, cam: Vec3, vel: Vec3, st: &mut GrassState) {
    let season = st.season.clone();
    let moving = settings.flight && st.speed > MOVING_MPS;
    let max_tasks = if moving { settings.max_tasks_moving.max(settings.max_tasks) } else { settings.max_tasks };
    let lead = lead_point(cam, vel);
    let band_extra = st.rebake_m + 2.0;
    while st.in_flight < max_tasks {
        let Some(cand) = st.queue.pop() else { break };
        let (ti, ci) = (cand.tile, cand.cell);
        let Some(t) = st.tiles.get(ti) else { continue };
        if t.cells.get(ci).is_none_or(|c| c.task.is_some()) {
            continue;
        }
        let t = &st.tiles[ti];
        let Some(data) = t.data.clone() else { continue };
        let c = &t.cells[ci];
        let comp = &data.json.components[c.comp];
        let mut items = vec![];
        for &(ty, vi) in &cand.set {
            let v = data.json.types[ty as usize].varieties[vi as usize].clone();
            let key = v.seasons.get(&season).unwrap_or(&v.mesh).clone();
            let Some(MeshEntry::Ready(m)) = st.meshes.get(&key) else { continue };
            let Some(map) = comp.types.iter().position(|x| *x == ty as usize) else { continue };
            items.push(Item { ty: ty as usize, var: vi as usize, map, v, mesh: m.clone() });
        }
        let job = CellJob {
            geom: c.geom.clone(),
            data,
            comp: c.comp,
            rect: c.rect,
            origin: c.origin,
            cam,
            items,
            density: settings.density,
            cull_scale: settings.cull_scale,
            lod_scale: settings.lod_scale,
            max_verts: settings.max_cell_verts,
            tangents: cand.near,
            lead,
            crossfade: settings.crossfade,
            band_extra,
            pool: settings.pool,
        };
        let task = AsyncComputeTaskPool::get().spawn(async move { build_cell(job) });
        let c = &mut st.tiles[ti].cells[ci];
        c.task = Some(task);
        c.built = Some((cand.set, cam, cand.near, lead));
        c.vis_end = cand.vis_end;
        c.rebake = cand.rebake;
        st.in_flight += 1;
    }
}

/// rc90 perf: `OPENHL_GRASS_MESH_MAX_VERTS` (default 131072, ~5 MiB; `0` = one mesh per material
/// and shadow class, as before): a cell's grass of one material is split into meshes of at most
/// this many vertices. A dense cell's single mesh reached 786k vertices padded (32 MiB, uploaded
/// in one frame whatever the byte budget: 78 ms render-world frames in broom flight, rc90 a1).
fn mesh_max_verts() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GRASS_MESH_MAX_VERTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(131_072))
}

/// rc90: whether a part of `add` vertices starts a new mesh piece after one holding `filled`
/// (None = no piece yet), at most `max` vertices a piece (0 = no limit; a part is never split).
fn new_piece(filled: Option<usize>, add: usize, max: usize) -> bool {
    max > 0 && filled.is_some_and(|n| n > 0 && n + add > max)
}

/// Finished grass cells this close (box distance, m) join the scene the frame they finish,
/// whatever the moving-upload budget.
const GRASS_NEVER_HOLD_M: f32 = 50.0;

/// Main-thread time (ms) finished cells may spend joining the scene a frame (moving or not);
/// the rest wait a frame, nearest first.
const JOIN_BUDGET_MS: f32 = 2.0;

/// Whether a finished cell at box distance `d` waits for a later frame (`spent` vertices already
/// joined this frame against `budget`, `ms` spent joining against [`JOIN_BUDGET_MS`]; cells come
/// nearest first).
fn hold_cell(spent: usize, budget: usize, ms: f32, d: f32) -> bool {
    (spent >= budget || ms >= JOIN_BUDGET_MS) && d > GRASS_NEVER_HOLD_M
}

fn poll_cells(
    mut commands: Commands,
    mut st: ResMut<GrassState>,
    meshes: Res<Assets<Mesh>>,
    settings: Res<GrassSettings>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
) {
    // Nothing building: nothing to join (the common standing frame).
    if st.in_flight == 0 {
        return;
    }
    let t0 = Instant::now();
    let st = &mut *st;
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation());
    // Finished builds join the scene nearest first; while moving, under a vertex budget a frame
    // (the rest wait a frame: no upload burst when several cells finish together).
    let mut done_cells: Vec<(f32, usize, usize)> = vec![];
    for (ti, t) in st.tiles.iter().enumerate() {
        for (ci, c) in t.cells.iter().enumerate() {
            if c.task.as_ref().is_some_and(|t| t.is_finished()) {
                done_cells.push((cam.map_or(0.0, |p| box_distance(p, c.lo, c.hi)), ti, ci));
            }
        }
    }
    done_cells.sort_by(|a, b| a.0.total_cmp(&b.0));
    let budget = if settings.flight && st.speed > MOVING_MPS { settings.integrate_verts } else { usize::MAX };
    let mut spent = 0usize;
    let mut done = 0;
    let n_done = done_cells.len();
    // Big buffers of meshes a pooled rewrite did not need: freed on a worker.
    let mut drop_later: Vec<Mesh> = vec![];
    for (k, (d, ti, ci)) in done_cells.into_iter().enumerate() {
        // Nearest first; cells within GRASS_NEVER_HOLD_M are never held back.
        if hold_cell(spent, budget, t0.elapsed().as_secs_f32() * 1000.0, d) {
            st.prof.held += (n_done - k) as u32;
            break;
        }
        let t = &mut st.tiles[ti];
        let tier = t.tier;
        let c = &mut t.cells[ci];
        let Some(task) = c.task.as_mut() else { continue };
        let Some(out) = block_on(future::poll_once(task)) else { continue };
        c.task = None;
        done += 1;
        st.built_ms += out.ms;
        st.builds += 1;
        if out.capped {
            warn!("grass: a cell hit the vertex cap ({} instances)", out.instances);
        }
        {
            use crate::world::flightstats as fs;
            let drawn = !c.entities.is_empty();
            if !drawn && d < c.vis_end * 0.9 && !out.meshes.is_empty() {
                fs::bump(&fs::GRASS_POPIN, 1);
            } else if drawn && c.rebake {
                fs::bump(if settings.crossfade { &fs::GRASS_LOD_CROSSFADED } else { &fs::GRASS_LOD_REBAKE }, 1);
            }
        }
        let origin = c.origin;
        let mut old: Vec<(Entity, Option<Slot>)> = c.entities.drain(..).zip(c.slots.drain(..).map(Some).chain(std::iter::repeat_with(|| None))).map(|(e, s)| (e, s.flatten())).collect();
        if !settings.pool {
            for (e, _) in old.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
        let (mut entities, mut slots, mut verts) = (vec![], vec![], 0);
        for o in out.meshes {
            let Some(h) = st.materials.get(&o.mat).and_then(|m| m.grass.clone()) else { continue };
            verts += o.nv;
            spent += o.nv;
            let aabb = Aabb::from_min_max(o.lo, o.hi);
            if let Some(p) = o.pool.filter(|_| settings.pool) {
                let ni = p.ibytes.len() / 4;
                // 1. This cell's own mesh for the material, rewritten in place on the same entity.
                let own = old.iter().position(|(_, s)| s.as_ref().is_some_and(|s| s.mat == o.mat && s.shadow == o.shadow && s.pm.fits(p.key, o.nv, ni)));
                if let Some(i) = own {
                    let (e, s) = old.swap_remove(i);
                    let mut s = s.expect("own slot");
                    st.pool_stats.3 += queue_write(&mut st.writes, &mut s.pm, p, ni);
                    st.pool_stats.0 += 1;
                    commands.entity(e).try_insert(aabb);
                    entities.push(e);
                    slots.push(Some(s));
                    drop_later.push(o.mesh);
                    continue;
                }
                // 2. A free mesh that fits, or 3. the padded mesh as a new asset.
                let (pm, mesh) = match st.take_free(p.key, o.nv, ni) {
                    Some(mut pm) => {
                        let m = pm.mesh.clone();
                        st.pool_stats.3 += queue_write(&mut st.writes, &mut pm, p, ni);
                        st.pool_stats.1 += 1;
                        drop_later.push(o.mesh);
                        (pm, m)
                    }
                    None => {
                        let m = add_mesh(&mut commands, &meshes, o.mesh);
                        st.pool_stats.2 += 1;
                        (PoolMesh { mesh: m.clone(), key: p.key, stride: p.stride, vcap: p.vcap, icap: p.icap, used_idx: ni }, m)
                    }
                };
                entities.push(spawn_chunk(&mut commands, mesh, h, origin, aabb, tier, o.shadow, settings.crossfade));
                slots.push(Some(Slot { mat: o.mat, shadow: o.shadow, pm }));
            } else {
                let m = add_mesh(&mut commands, &meshes, o.mesh);
                entities.push(spawn_chunk(&mut commands, m, h, origin, aabb, tier, o.shadow, settings.crossfade));
                slots.push(None);
            }
        }
        // Meshes this build did not reuse: their entities go, the meshes to the free list.
        for (e, s) in old {
            commands.entity(e).try_despawn();
            if let Some(s) = s {
                st.put_free(s.pm);
            }
        }
        let c = &mut st.tiles[ti].cells[ci];
        c.entities = entities;
        c.slots = if settings.pool { slots } else { vec![] };
        c.verts = verts;
    }
    st.in_flight = st.in_flight.saturating_sub(done);
    if done > 0 {
        // These cells were skipped by scans while building: look at them again.
        st.scan_dirty = true;
    }
    if !drop_later.is_empty() {
        AsyncComputeTaskPool::get().spawn(async move { drop(drop_later) }).detach();
    }
    st.prof.add(PH_JOIN, t0);
}

/// A new mesh asset: the handle now, the insert with this frame's commands (so the grass systems
/// only read `Assets<Mesh>` and don't wait on every system that touches it).
fn add_mesh(commands: &mut Commands, meshes: &Assets<Mesh>, mesh: Mesh) -> Handle<Mesh> {
    let h = meshes.reserve_handle();
    let id = h.id();
    commands.queue(move |w: &mut World| {
        if let Some(mut m) = w.get_resource_mut::<Assets<Mesh>>() {
            let _ = m.insert(id, mesh);
        }
    });
    h
}

/// Queues `p` over pooled mesh `pm` (indices beyond the new content up to the old content's
/// end are zeroed: degenerate).
fn queue_write(writes: &mut Vec<GrassWrite>, pm: &mut PoolMesh, p: PoolOut, ni: usize) -> usize {
    let mut ibytes = p.ibytes;
    if pm.used_idx > ni {
        ibytes.resize(pm.used_idx * 4, 0);
    }
    pm.used_idx = ni;
    let n = p.vbytes.len() + ibytes.len();
    writes.push(GrassWrite { mesh: pm.mesh.id(), stride: pm.stride, vbytes: p.vbytes, ibytes, tries: 0 });
    n
}

/// A grass cell entity.
#[allow(clippy::too_many_arguments)]
fn spawn_chunk(commands: &mut Commands, mesh: Handle<Mesh>, mat: Handle<GrassMaterial>, origin: Vec3, aabb: Aabb, tier: TierId, shadow: bool, crossfade: bool) -> Entity {
    let mut e = commands.spawn((Name::new("grass cell"), GrassChunk, Mesh3d(mesh), MeshMaterial3d(mat), Transform::from_translation(origin), aabb, TierMember(tier), LevelEntity));
    if !shadow {
        e.insert(NotShadowCaster);
    }
    if crossfade {
        // Only switches the pipeline's VISIBILITY_RANGE_DITHER on (never culls): grass.wgsl
        // computes each instance's dither level from its own LOD band.
        e.insert(crossfade_range());
    }
    e.id()
}

/// A crossfading [`VisibilityRange`] that never culls: it only turns on Bevy's dithered pipeline
/// variant for grass cells (`grass.wgsl` replaces the level with the instance's LOD band).
fn crossfade_range() -> bevy::camera::visibility::VisibilityRange {
    bevy::camera::visibility::VisibilityRange { start_margin: 0.0..0.0, end_margin: 1.0e6..1.0e6 + 1.0, use_aabb: false }
}

/// Templates sit at the nearest built cell (texture streaming ranks their materials there).
/// (Through commands, only when the spot moved: a `&mut Transform` query here made the grass
/// chain wait on every system that writes a Transform.)
fn update_templates(
    time: Res<Time>,
    mut next: Local<f32>,
    mut placed: Local<(Vec3, usize)>,
    mut st: ResMut<GrassState>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut commands: Commands,
) {
    if time.elapsed_secs() < *next {
        return;
    }
    let t0 = Instant::now();
    *next = time.elapsed_secs() + 1.0;
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    let nearest = st.tiles.iter().flat_map(|t| t.cells.iter()).filter(|c| !c.entities.is_empty()).map(|c| (box_distance(cam, c.lo, c.hi), c)).min_by(|a, b| a.0.total_cmp(&b.0));
    let Some((_, c)) = nearest else { return };
    let p = cam.clamp(c.lo, c.hi);
    // New templates (spawned at the origin) are placed too.
    if *placed != (p, st.materials.len()) {
        *placed = (p, st.materials.len());
        for m in st.materials.values() {
            commands.entity(m.template).try_insert(Transform::from_translation(p));
        }
    }
    st.prof.add(PH_TEMPL, t0);
}

fn log_stats(time: Res<Time>, mut next: Local<f32>, mut st: ResMut<GrassState>) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 10.0;
    let cells = st.tiles.iter().flat_map(|t| t.cells.iter()).filter(|c| !c.entities.is_empty()).count();
    let ents: usize = st.tiles.iter().flat_map(|t| t.cells.iter()).map(|c| c.entities.len()).sum();
    let verts: usize = st.tiles.iter().flat_map(|t| t.cells.iter()).map(|c| c.verts).sum();
    if st.builds > 0 || ents > 0 {
        info!(
            "grass: {} tiles, {cells} cells drawn, {ents} entities, {:.2} M verts, {} builds ({:.1} ms avg on workers), {} materials",
            st.tiles.len(),
            verts as f64 / 1e6,
            st.builds,
            st.built_ms / st.builds.max(1) as f32,
            st.materials.len()
        );
        st.builds = 0;
        st.built_ms = 0.0;
        let (own, free, new, bytes) = std::mem::take(&mut st.pool_stats);
        if own + free + new > 0 {
            let (ms, frames, wbytes) = std::mem::take(&mut *WRITE_STATS.lock().unwrap_or_else(|e| e.into_inner()));
            info!(
                "grass pool: {own} meshes rewritten in place, {free} from the free list, {new} new; {:.1} MiB queued; render-world writes {:.3} ms / {:.2} MiB per frame over {frames} frames; free list {} meshes / {:.1} MiB",
                bytes as f64 / 1048576.0,
                ms / frames.max(1) as f32,
                wbytes as f64 / 1048576.0 / frames.max(1) as f64,
                st.free.len(),
                st.free.iter().map(PoolMesh::bytes).sum::<usize>() as f64 / 1048576.0
            );
        }
    }
    let p = std::mem::take(&mut st.prof);
    let n = p.frames;
    if n > 0 && (ents > 0 || p.total > 0.0) {
        info!("{}", main_line(&p));
    }
}

/// `grass: main thread ...`: the grass systems' own work per frame, split by phase, then the old
/// wall-clock span (which includes the other Update systems that ran in between).
fn main_line(p: &Prof) -> String {
    let n = p.frames.max(1) as f32;
    let phases: Vec<String> = PHASE_NAMES.iter().zip(p.phases).map(|(name, ms)| format!("{name} {:.3}", ms / n)).collect();
    format!(
        "grass: main thread {:.3} ms/frame mean, worst {:.2} ms ({} ms/frame; {} scans, {} cell joins held) over {} frames; schedule span {:.2} ms/frame incl. other systems",
        p.total / n,
        p.worst,
        phases.join(", "),
        p.scans,
        p.held,
        p.frames,
        p.span / n
    )
}

// ---------------------------------------------------------------------------
// Placement (worker)
// ---------------------------------------------------------------------------

/// f32 → IEEE half bits (round to nearest; grass values are small and finite).
fn f16_bits(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let m = b & 0x7f_ffff;
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (m | 0x80_0000) >> (1 - e);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    if e >= 31 {
        return sign | 0x7c00;
    }
    // Rounding may carry into the exponent, which is the correct result.
    sign | (((e as u32) << 10) + ((m + 0x1000) >> 13)) as u16
}

fn hash64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f32 {
        self.0 = hash64(self.0);
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, r: [f32; 2]) -> f32 {
        r[0] + (r[1] - r[0]) * self.f()
    }
}

fn bilerp<T: Copy + std::ops::Mul<f32, Output = T> + std::ops::Add<Output = T>>(a: &[T], v: usize, fx: f32, fy: f32) -> T {
    let q = v - 1;
    let (x0, y0) = ((fx as usize).min(q - 1), (fy as usize).min(q - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize| a[y * v + x];
    (at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx) * (1.0 - ty) + (at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx) * ty
}

#[derive(Default)]
struct Acc {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    uv: Vec<[f32; 2]>,
    tan: Vec<[f32; 4]>,
    piv: Vec<[u16; 4]>,
    fade: Vec<[u16; 2]>,
    idx: Vec<u32>,
    lo: Vec3,
    hi: Vec3,
}

fn build_cell(job: CellJob) -> CellOut {
    let t0 = Instant::now();
    let g = &*job.geom;
    let v = g.v;
    let comp = &job.data.json.components[job.comp];
    let v2 = v * v;
    let (lx, ly) = (g.step_x.length().max(1e-3), g.step_y.length().max(1e-3));
    let cell_local = job.origin - g.origin;
    let comp_seed = fnv(&comp.name);
    // rc90: (material, shadow, piece): a material's grass is split into meshes of at most
    // `mesh_max_verts()` vertices (`chunk` = the piece being filled per material and shadow).
    let mut acc: HashMap<(String, bool, u32), Acc> = HashMap::new();
    let mut chunk: HashMap<(String, bool), u32> = HashMap::new();
    let max_mesh = mesh_max_verts();
    let mut total_verts = 0usize;
    let mut instances = 0usize;
    let mut capped = false;
    'items: for it in &job.items {
        let w = &job.data.bin[comp.offset + it.map * v2..comp.offset + (it.map + 1) * v2];
        let var = &it.v;
        let per_m2 = var.density * job.density / 100.0;
        if per_m2 <= 0.0 {
            continue;
        }
        let spacing = 1.0 / per_m2.sqrt();
        let (sx_q, sy_q) = (spacing / lx, spacing / ly);
        // Grid points (component-global indices) whose jittered position may fall in the cell.
        let [x0, x1, y0, y1] = job.rect;
        let i0 = ((x0 as f32 / sx_q).floor() as i64 - 1).max(0);
        let i1 = (x1 as f32 / sx_q).ceil() as i64 + 1;
        let j0 = ((y0 as f32 / sy_q).floor() as i64 - 1).max(0);
        let j1 = (y1 as f32 / sy_q).ceil() as i64 + 1;
        let seed = hash64(comp_seed ^ ((it.ty as u64) << 48) ^ ((it.var as u64) << 40));
        let jitter = if var.grid { var.jitter.clamp(0.0, 1.0) } else { var.jitter.clamp(0.0, 1.0).max(0.5) };
        let lods = &it.mesh.lods;
        let smax = var.scale_x[1].max(var.scale_y[1]).max(var.scale_z[1]).max(0.01);
        let start = (var.cull_start_m * job.cull_scale).max(0.0);
        let end = (var.cull_end_m * job.cull_scale).round().clamp(1.0, 2000.0).max(start.ceil() + 1.0);
        let packed = f16_bits(end + (start / end).clamp(0.0, 0.95));
        let min_lod = var.min_lod.max(0) as usize;
        // LOD switch distances (UE screen sizes: screen = 2 r s / d) the crossfade may straddle.
        let switches: Vec<(usize, f32)> = (1..lods.len()).filter(|&i| i > min_lod).map(|i| (i, 2.0 * it.mesh.radius * smax / lods[i].0.max(0.001) * job.lod_scale)).collect();
        for j in j0..j1 {
            for i in i0..i1 {
                let mut r = Rng(hash64(seed ^ ((i as u64) << 20) ^ (j as u64)));
                let fx = (i as f32 + 0.5 + (r.f() - 0.5) * jitter) * sx_q;
                let fy = (j as f32 + 0.5 + (r.f() - 0.5) * jitter) * sy_q;
                if fx < x0 as f32 || fx >= x1 as f32 || fy < y0 as f32 || fy >= y1 as f32 {
                    continue;
                }
                // UE: keep where weight > rand.
                let wv = {
                    let q = v - 1;
                    let (xa, ya) = ((fx as usize).min(q - 1), (fy as usize).min(q - 1));
                    let (tx, ty) = (fx - xa as f32, fy - ya as f32);
                    let at = |x: usize, y: usize| w[y * v + x] as f32;
                    ((at(xa, ya) * (1.0 - tx) + at(xa + 1, ya) * tx) * (1.0 - ty) + (at(xa, ya + 1) * (1.0 - tx) + at(xa + 1, ya + 1) * tx) * ty) / 255.0
                };
                if wv <= r.f() {
                    continue;
                }
                let thin = r.f();
                if let Some(h) = &g.hole {
                    let (qx, qy) = ((fx as usize).min(g.q - 1), (fy as usize).min(g.q - 1));
                    if h[qy * g.q + qx] {
                        continue;
                    }
                }
                let local = bilerp(&g.pos, v, fx, fy);
                let n = bilerp(&g.nrm, v, fx, fy).normalize_or(Vec3::Y);
                let world = g.origin + local;
                // Scale (UE X/Y horizontal, Z up → glTF x, z horizontal, y up).
                let s = match var.scaling.as_str() {
                    "Free" => Vec3::new(r.range(var.scale_x), r.range(var.scale_z), r.range(var.scale_y)),
                    "LockXY" => {
                        let h = r.range(var.scale_x);
                        Vec3::new(h, r.range(var.scale_z), h)
                    }
                    _ => Vec3::splat(r.range(var.scale_x)),
                };
                let yaw = if var.random_rotation { r.f() * std::f32::consts::TAU } else { 0.0 };
                let rot = if var.align { Quat::from_rotation_arc(Vec3::Y, n) * Quat::from_rotation_y(yaw) } else { Quat::from_rotation_y(yaw) };
                // Per-instance LOD from UE screen sizes (screen = 2 r s / d).
                let d = world.distance(job.cam);
                // Kept if visible from anywhere on the camera's way to the lead point.
                if !keep_instance(seg_distance(world, job.cam, job.lead), start, end) {
                    continue;
                }
                let _ = thin; // still drawn, so every later random value stays the same per instance
                let mut lod = 0;
                for (li, (screen, _)) in lods.iter().enumerate().skip(1) {
                    if d > 2.0 * it.mesh.radius * smax / screen.max(0.001) * job.lod_scale {
                        lod = li;
                    }
                }
                let lod = lod.max(min_lod).min(lods.len() - 1);
                // Crossfade: within reach of a switch (its dither ramp plus the camera's travel
                // until the next re-bake) the instance is built in both LODs, tagged so the
                // shader dithers them against each other by the live distance.
                let band = if job.crossfade { lod_band(d, &switches, job.band_extra) } else { None };
                let copies: [(usize, [u16; 2]); 2] = match band {
                    Some((i, sw, w)) => [(i - 1, [f16_bits(sw), f16_bits(w)]), (i, [f16_bits(-sw), f16_bits(w)])],
                    None => [(lod, [0, 0]), (usize::MAX, [0, 0])],
                };
                let pivot = local - cell_local;
                instances += 1;
                for &(lod, fade) in copies.iter().filter(|c| c.0 != usize::MAX) {
                    for p in &lods[lod].1 {
                        if total_verts + p.pos.len() > job.max_verts {
                            capped = true;
                            break 'items;
                        }
                        let name = var.material_map.get(&p.material).unwrap_or(&p.material).clone();
                        let k = chunk.entry((name.clone(), var.shadow)).or_insert(0);
                        if new_piece(acc.get(&(name.clone(), var.shadow, *k)).map(|a| a.pos.len()), p.pos.len(), max_mesh) {
                            *k += 1;
                        }
                        let a = acc.entry((name, var.shadow, *k)).or_insert_with(|| Acc { lo: Vec3::splat(f32::MAX), hi: Vec3::splat(f32::MIN), ..default() });
                        let base = a.pos.len() as u32;
                        for k in 0..p.pos.len() {
                            let q = rot * (p.pos[k] * s) + pivot;
                            a.lo = a.lo.min(q);
                            a.hi = a.hi.max(q);
                            a.pos.push(q.into());
                            a.nrm.push((rot * (p.nrm[k] / s)).normalize_or(Vec3::Y).into());
                            a.uv.push(p.uv[k].into());
                            if job.tangents {
                                let t = p.tan[k];
                                let tt = (rot * (t.truncate() * s)).normalize_or(Vec3::X);
                                a.tan.push([tt.x, tt.y, tt.z, t.w]);
                            }
                            a.piv.push([f16_bits(pivot.x), f16_bits(pivot.y), f16_bits(pivot.z), packed]);
                            a.fade.push(fade);
                        }
                        a.idx.extend(p.idx.iter().map(|x| x + base));
                        total_verts += p.pos.len();
                    }
                }
            }
        }
    }
    let meshes = acc
        .into_iter()
        .filter(|(_, a)| !a.idx.is_empty())
        .map(|((mat, shadow, _), mut a)| {
            let n = a.pos.len();
            // Pool mode: capacity-class sizes, zero tail (unused indices 0: degenerate triangles).
            let (used_idx, vcap, icap) = (a.idx.len(), cap_class(n), cap_class(a.idx.len()));
            let ibytes: Vec<u8> = if job.pool { a.idx.iter().flat_map(|i| i.to_le_bytes()).collect() } else { vec![] };
            if job.pool {
                a.pos.resize(vcap, [0.0; 3]);
                a.nrm.resize(vcap, [0.0, 1.0, 0.0]);
                a.uv.resize(vcap, [0.0; 2]);
                if !a.tan.is_empty() {
                    a.tan.resize(vcap, [1.0, 0.0, 0.0, 1.0]);
                }
                a.piv.resize(vcap, [0; 4]);
                a.fade.resize(vcap, [0; 2]);
                a.idx.resize(icap, 0);
            }
            let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);
            m.insert_attribute(Mesh::ATTRIBUTE_POSITION, a.pos);
            m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, a.nrm);
            m.insert_attribute(Mesh::ATTRIBUTE_UV_0, a.uv);
            if !a.tan.is_empty() {
                m.insert_attribute(Mesh::ATTRIBUTE_TANGENT, a.tan);
            }
            m.insert_attribute(ATTRIBUTE_HL_PIVOT, VertexAttributeValues::Uint16x4(a.piv));
            m.insert_attribute(ATTRIBUTE_HL_LODFADE, VertexAttributeValues::Uint16x2(a.fade));
            m.insert_indices(Indices::U32(a.idx));
            // Packed formats like every glb mesh (`vpack`; grass.wgsl reads the same f32 vectors).
            crate::vpack::pack(&mut m);
            let pool = job.pool.then(|| {
                let mut vbytes = m.create_packed_vertex_buffer_data();
                let stride = vbytes.len() / vcap.max(1);
                vbytes.truncate(n * stride);
                PoolOut { key: layout_key(&m), stride, vcap, icap, vbytes, ibytes }
            });
            // Writes need 4-byte aligned offsets (every grass layout is; else the old path).
            let pool = pool.filter(|p| p.stride % 4 == 0 && p.stride > 0);
            debug_assert!(!job.pool || used_idx <= icap);
            // Wind sways tips up to ~0.3 m.
            OutMesh { mat, shadow, mesh: m, lo: a.lo - Vec3::splat(0.3), hi: a.hi + Vec3::splat(0.3), nv: n, pool }
        })
        .collect();
    CellOut { meshes, instances, capped, ms: t0.elapsed().as_secs_f32() * 1000.0 }
}

#[cfg(test)]
mod keep_tests {
    use super::*;

    /// Rebuilds are invisible: anything the shader could still draw at > 1 % size before the
    /// next rebuild is kept; only instances past the end (plus the movement margin) go.
    /// Crossfade bands: both LODs near a switch (ramp + re-bake travel), one LOD elsewhere.
    #[test]
    fn lod_band_straddles_switches() {
        let sw = [(1, 30.0), (2, 80.0)];
        // W = max(3, 2) = 3 m at 30 m; band = 1.5 + 4.5 m.
        assert_eq!(lod_band(30.0, &sw, 4.5), Some((1, 30.0, 3.0)));
        assert_eq!(lod_band(24.5, &sw, 4.5), Some((1, 30.0, 3.0)));
        assert_eq!(lod_band(23.0, &sw, 4.5), None);
        assert_eq!(lod_band(50.0, &sw, 4.5), None);
        assert_eq!(lod_band(76.0, &sw, 4.5), Some((2, 80.0, 8.0)));
        assert_eq!(lod_band(30.0, &[], 4.5), None);
    }

    #[test]
    fn segment_distance() {
        let (a, b) = (Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0));
        assert!((seg_distance(Vec3::new(5.0, 3.0, 0.0), a, b) - 3.0).abs() < 1e-5);
        assert!((seg_distance(Vec3::new(-4.0, 3.0, 0.0), a, b) - 5.0).abs() < 1e-5);
        assert!((seg_distance(Vec3::new(13.0, 4.0, 0.0), a, b) - 5.0).abs() < 1e-5);
        // A still camera: the segment is a point.
        assert!((seg_distance(Vec3::new(3.0, 4.0, 0.0), a, a) - 5.0).abs() < 1e-5);
    }

    /// The crossfade copies' shader tags decode to complementary dither ramps (grass.wgsl's
    /// rule, mirrored here): at every distance exactly the levels of a matched pair.
    #[test]
    fn crossfade_levels_complement() {
        let level = |d: f32, tag: f32, w: f32| -> i32 {
            let l = (((d - (tag.abs() - 0.5 * w)) / w).clamp(0.0, 1.0) * 16.0).round() as i32;
            if tag > 0.0 { l } else { l - 16 }
        };
        for d in [26.0, 28.5, 30.0, 31.2, 34.0] {
            let (near, far) = (level(d, 30.0, 3.0), level(d, -30.0, 3.0));
            assert_eq!(near - far, 16, "at {d} m: near {near}, far {far}");
        }
        assert_eq!(level(20.0, 30.0, 3.0), 0, "near copy fully drawn before the ramp");
        assert_eq!(level(40.0, -30.0, 3.0), 0, "far copy fully drawn after it");
    }

    /// The grass systems (camera queries next to Commands / asset access) initialise in a World.
    #[test]
    fn grass_systems_initialise_in_world() {
        let mut world = World::new();
        world.init_resource::<GrassSettings>();
        world.init_resource::<GrassState>();
        world.init_resource::<Time>();
        world.init_resource::<Assets<Mesh>>();
        let mut schedule = Schedule::default();
        schedule.add_systems((stamp_start, update_cells, poll_cells, update_templates, stamp_end).chain_ignore_deferred());
        schedule.initialize(&mut world).expect("grass systems initialise");
        schedule.run(&mut world);
    }

    #[test]
    fn instances_are_kept_until_invisible() {
        let (start, end) = (20.0, 60.0);
        assert!(keep_instance(10.0, start, end));
        assert!(keep_instance(50.0, start, end));
        assert!(keep_instance(70.0, start, end), "within the movement margin of the fade ring");
        assert!(!keep_instance(80.0, start, end));
        assert!(!keep_instance(200.0, start, end));
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn capacity_classes_bound_the_slack() {
        assert_eq!(cap_class(0), 64);
        assert_eq!(cap_class(64), 64);
        assert_eq!(cap_class(65), 80);
        for n in [1usize, 100, 1000, 4097, 65_537, 1_234_567] {
            let c = cap_class(n);
            assert!(c >= n && (c as f64) <= (n.max(64) as f64) * 1.25 + 16.0, "{n} -> {c}");
            assert_eq!(cap_class(c), c, "classes are fixed points");
        }
    }

    #[test]
    fn pooled_meshes_fit_without_waste() {
        let pm = PoolMesh { mesh: Handle::default(), key: 7, stride: 36, vcap: cap_class(1000), icap: cap_class(1500), used_idx: 1500 };
        assert!(pm.fits(7, 1000, 1500));
        assert!(pm.fits(7, 600, 900));
        assert!(!pm.fits(8, 1000, 1500), "other layout");
        assert!(!pm.fits(7, 1100, 1500), "too many vertices");
        assert!(!pm.fits(7, 100, 150), "too wasteful");
    }

    /// A smaller rewrite zeroes the previous content's longer index tail (degenerate triangles).
    #[test]
    fn rewrite_zeroes_the_old_tail() {
        let mut pm = PoolMesh { mesh: Handle::default(), key: 1, stride: 8, vcap: 64, icap: 64, used_idx: 12 };
        let mut w = vec![];
        let p = PoolOut { key: 1, stride: 8, vcap: 64, icap: 64, vbytes: vec![1; 8 * 3], ibytes: [0u32, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect() };
        let n = queue_write(&mut w, &mut pm, p, 3);
        assert_eq!(w[0].ibytes.len(), 12 * 4);
        assert!(w[0].ibytes[12..].iter().all(|b| *b == 0));
        assert_eq!(pm.used_idx, 3);
        assert_eq!(n, 24 + 48);
    }
}

#[cfg(test)]
mod upload_budget_tests {
    use super::*;

    /// The moving-upload budget holds back only cells beyond 50 m once spent.
    #[test]
    fn grass_meshes_split_at_the_vertex_limit() {
        // rc90: a piece fills up to the limit, the next part starts a new one; parts stay whole.
        assert!(!new_piece(None, 500, 1000));
        assert!(!new_piece(Some(400), 600, 1000));
        assert!(new_piece(Some(401), 600, 1000));
        assert!(!new_piece(Some(0), 5000, 1000), "an empty piece takes any part");
        assert!(!new_piece(Some(10_000_000), 600, 0), "0 = no limit");
        // A 786k-vertex cell at the default limit: 6 pieces of ~5 MiB instead of one of 32 MiB.
        let (mut pieces, mut filled) = (1, 0usize);
        for _ in 0..(786_432 / 128) {
            if new_piece(Some(filled), 128, 131_072) {
                pieces += 1;
                filled = 0;
            }
            filled += 128;
        }
        assert_eq!(pieces, 6);
    }

    #[test]
    fn grass_upload_budget_never_holds_near_cells() {
        assert!(!hold_cell(0, 120_000, 0.0, 500.0));
        assert!(!hold_cell(500_000, 120_000, 0.0, 49.0));
        assert!(hold_cell(120_000, 120_000, 0.0, 51.0));
        assert!(!hold_cell(10, usize::MAX, 0.0, 1.0e6));
        // The join time budget (moving or not): far cells wait, near ones never do.
        assert!(!hold_cell(0, usize::MAX, JOIN_BUDGET_MS - 0.1, 500.0));
        assert!(hold_cell(0, usize::MAX, JOIN_BUDGET_MS, 51.0));
        assert!(!hold_cell(0, usize::MAX, 50.0, 49.0));
        if std::env::var_os("OPENHL_GRASS_UPLOAD_THROTTLE").is_none() && std::env::var_os("OPENHL_GRASS_INTEGRATE_VERTS").is_none() {
            assert_eq!(GrassSettings::default().integrate_verts, 120_000);
        }
    }

    /// A still scene with nothing changing skips scans (up to the safety net); any camera or
    /// lead travel, or a dirty input, keeps the old 0.2 s rate; a jump (teleport) scans at once.
    #[test]
    fn grass_scan_runs_only_on_change() {
        let m = 1.25;
        assert!(!scan_due(0.5, 0.0, 0.0, false, m), "still and clean");
        assert!(!scan_due(1.9, 0.05, 0.05, false, m), "sub-threshold drift");
        assert!(scan_due(SCAN_MAX_S, 0.0, 0.0, false, m), "safety net");
        assert!(scan_due(0.2, 0.0, 0.0, true, m), "a build finished / input changed");
        assert!(!scan_due(0.1, 0.0, 0.0, true, m), "dirty, but within the old rate");
        assert!(scan_due(0.2, 0.5, 0.0, false, m), "walking: the old 0.2 s rate");
        assert!(scan_due(0.2, 0.0, 0.5, false, m), "velocity changed (lead point moved)");
        assert!(scan_due(0.0, 1.3, 0.0, false, m), "moved past the scan distance");
        assert!(scan_due(0.0, 5000.0, 0.0, false, m), "teleport");
    }

    /// The stats line splits the main-thread time into every phase and keeps the old span.
    #[test]
    fn grass_main_line_splits_phases() {
        let mut p = Prof::default();
        for _ in 0..2 {
            p.start_frame();
            p.frame[PH_SCAN] = 0.5;
            p.frame[PH_JOIN] = 1.0;
            p.end_frame();
        }
        assert_eq!(p.frames, 2);
        let s = main_line(&p);
        assert!(s.starts_with("grass: main thread 1.500 ms/frame mean, worst 1.50 ms"), "{s}");
        for name in PHASE_NAMES {
            assert!(s.contains(name), "{s}");
        }
        assert!(s.contains("cell scans 0.500") && s.contains("cell joins 1.000") && s.contains("schedule span"), "{s}");
    }
}

#[cfg(test)]
mod terrain_blend_tests {
    use super::*;

    /// rc90 light: a grass material carries its instance's terrain blend into the shader's uniform
    /// (c, d; d.w = on) beside the unchanged wind; without one the blend is off.
    #[test]
    fn grass_params_carry_the_terrain_blend() {
        let w = wind_params(None);
        let p = GrassParams::from(&GrassExt::new(w, Some([0.06, 0.2, 2.0, 1.0, 1.0, -14.0, 25.0])));
        assert_eq!((p.a, p.b), (w.a, w.b));
        if grass_terrain_blend_enabled() {
            assert_eq!(p.c, Vec4::new(0.06, 0.2, 2.0, 1.0));
            assert_eq!(p.d, Vec4::new(1.0, -14.0, 25.0, 1.0));
        }
        let off = GrassParams::from(&GrassExt::new(w, None));
        assert_eq!(off.d.w, 0.0);
        assert_eq!(GrassExt::new(w, None).vt_height, crate::terrain::vt::HEIGHT);
    }
}
