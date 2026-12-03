//! Water bodies (M2.5): `water.json` layers written by `hlconv water`
//! (docs/design/M2.5-water-format.md) → lake surfaces with an HL-style water
//! material, and swim volumes as avian sensors.
//!
//! - **Loading** ([`Waters::load`], or automatically as the `water.json` layer of a
//!   streamed tier, see `world::tier`): the file, each body's data texture and the
//!   detail normal maps are read on a background task, which also picks the
//!   64 m surface chunks that hold water (from the data texture's coast channel).
//! - **Surface**: one entity per chunk, all sharing one flat quad mesh (HL's lake
//!   tiles are flat too; its Gerstner waves are a few cm, so they only shape the
//!   normal). Per body three materials mirror HL's LOD0/1/2 material instances
//!   (LOD0: waves + detail + macro normals + foam; LOD1: no waves; LOD2: macro
//!   normals only), switched by camera distance ([`WaterSettings::lod_distances`]).
//! - **Material**: [`material::WaterMaterial`] (`water.wgsl`): depth-prepass water
//!   column (baked depth when there is no prepass), absorption/scattering from
//!   HL's preset, Fresnel sky reflection + sun glint through Bevy's PBR, soft
//!   shoreline, and its own height fog (Bevy's aerial perspective skips
//!   transparents).
//! - **Swim volumes**: static `Sensor` cuboids tagged [`WaterVolume`], present while
//!   the tier's collision is on (standalone: always).
//! - **Underwater** ([`apply_underwater`], docs/design/water.md): the active camera's own
//!   `DistanceFog`, set to HL's absorption/scattering colour the instant it dips under a
//!   loaded body's surface rect and removed the instant it surfaces ([`UnderwaterFog`] marks it;
//!   the area height fog, `render::ppv::heightfog`, owns the camera's `DistanceFog` outdoors in
//!   some areas and yields while this one is on; water.wgsl opts out of both with
//!   `fog_enabled: false`); costs one query over the active camera per frame.
//! - **Ripples** ([`ripples`]): cheap, decal-less stand-in — any [`shared::Locomotion`] entity
//!   (player, remote players, NPCs) wading or swimming near a surface spawns a small fading
//!   quad at its feet every [`RIPPLE_EVERY_M`], distance-stepped exactly like
//!   `sfx::footsteps::footsteps`.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

pub mod data;
pub mod material;
pub mod probe;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Instant,
};

use avian3d::prelude::*;
use bevy::{
    light::NotShadowCaster,
    pbr::{DistanceFog, FogFalloff},
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use shared::Locomotion;

use crate::world::{
    LevelCollider, LevelEntity,
    tier::{LayerCollision, LayerReady, LoadLayer, TierId, TierLayerAppExt, TierMember, UnloadLayer},
};
use data::{BodyJson, CHUNK_M, VolumeJson};
use material::{Fog, WaterExt, WaterMaterial};

/// Layer file name registered with the tier loader.
pub const LAYER_FILE: &str = "water.json";

/// The world origin's UE z when water.json has none (docs/design/M2.5-world-format.md).
const DEFAULT_ORIGIN_Z_CM: f32 = -83000.0;

pub struct WaterPlugin;

impl Plugin for WaterPlugin {
    fn build(&self, app: &mut App) {
        material::build(app);
        probe::build(app);
        app.init_resource::<Waters>()
            // `level`/standalone modes have no FlightPlugin (shared) to create it; poll_loads fills it.
            .init_resource::<shared::flight::WaterVolumes>()
            .init_resource::<WaterSettings>()
            .add_message::<LayerReady>()
            .add_systems(Update, (poll_loads, update_fog, update_lod, apply_underwater, ripples, animate_ripples).chain())
            .add_systems(Update, log_river_vertex_colors)
            .register_tier_layer(LAYER_FILE)
            .add_observer(on_load_layer)
            .add_observer(on_unload_layer)
            .add_observer(on_layer_collision);
    }
}

/// `river vc:` once per river mesh (an `MI_River*` material) after its material applies: whether
/// it kept HL's vertex colours (`layers::ATTRIBUTE_HL_VC`; MM_RiverDefault's foam edge mask is
/// 1 − VC.B, so without them the river shows no bank foam) and the B / A ranges. Diagnostic.
fn log_river_vertex_colors(
    meshes: Res<Assets<Mesh>>,
    new: Query<(&bevy::gltf::GltfMaterialName, &Mesh3d), Added<crate::hlmaterial::HlApplied>>,
    mut seen: Local<bevy::platform::collections::HashSet<AssetId<Mesh>>>,
    mut logged: Local<u32>,
) {
    for (name, mesh) in &new {
        if *logged >= 24 || !name.0.starts_with("MI_River") || !seen.insert(mesh.id()) {
            continue;
        }
        *logged += 1;
        // (A mesh already released to the render world, `meshmem`, has no vertices to report on.)
        let Some(m) = meshes.get(&mesh.0).filter(|m| crate::meshmem::readable(m)) else { continue };
        let ranges = match m.attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC) {
            Some(bevy::mesh::VertexAttributeValues::Unorm8x4(v)) if !v.is_empty() => {
                let (mut b, mut a) = ((u8::MAX, 0u8), (u8::MAX, 0u8));
                for c in v {
                    b = (b.0.min(c[2]), b.1.max(c[2]));
                    a = (a.0.min(c[3]), a.1.max(c[3]));
                }
                format!("kept, {} verts, B {}..{}, A {}..{}", v.len(), b.0, b.1, a.0, a.1)
            }
            Some(_) => "kept (unexpected format)".to_owned(),
            None => format!("MISSING (colour attribute {})", m.contains_attribute(Mesh::ATTRIBUTE_COLOR)),
        };
        info!("river vc: {} mesh {:?}: {ranges}", name.0, mesh.id());
    }
}

#[derive(Resource, Clone, Debug)]
pub struct WaterSettings {
    /// Camera distance (m, to the chunk) where LOD 1 and LOD 2 start.
    pub lod_distances: [f32; 2],
    /// Fraction of a threshold to cross before switching back.
    pub lod_hysteresis: f32,
}

impl Default for WaterSettings {
    fn default() -> Self {
        WaterSettings { lod_distances: [300.0, 1200.0], lod_hysteresis: 0.1 }
    }
}

impl WaterSettings {
    /// Distances (m) by which the shader has faded out what the next LOD drops (LOD 0's Gerstner
    /// normals and shore foam; LOD 1's detail normals): each chunk's switch-back distance, so the
    /// per-chunk switch at [`Self::lod_distances`] cuts nothing still visible. Before 2026-10-30
    /// the switch was a hard cut, and the RC55b 23:30 vista (`level --world`, camera (260, 60,
    /// -420)) showed lighter 64 m squares on the Black Lake at the castle cliff base, where LOD 0
    /// chunks (shore foam, waves) met LOD 1 ones at ~300 m. `OPENHL_WATER_LOD_FADE=0`: no fade.
    pub fn lod_fade(&self) -> [f32; 2] {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| !std::env::var("OPENHL_WATER_LOD_FADE").is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off"))) {
            return [1.0e9; 2];
        }
        let f = 1.0 - self.lod_hysteresis;
        [self.lod_distances[0] * f, self.lod_distances[1] * f]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaterPhase {
    Loading,
    Ready,
    Failed,
}

/// A swim volume (HL `BP_WaterVolume` / `BP_RiverVolume` `WaterBox`): a static sensor.
#[derive(Component, Clone, Debug)]
#[allow(dead_code)] // read by gameplay later
pub struct WaterVolume {
    pub name: String,
    /// `lake`, `river` or `pool`.
    pub kind: String,
    /// World y of the water surface above it (the box top for rivers/pools).
    pub surface_y: f32,
}

/// One surface chunk on screen.
#[derive(Component)]
pub struct WaterChunk {
    pub water: u32,
    pub body: usize,
    pub lod: usize,
    pub center: Vec3,
}

struct BodyState {
    json: BodyJson,
    materials: [Handle<WaterMaterial>; 3],
}

/// One loaded (or loading) water.json.
pub struct WaterInstance {
    pub id: u32,
    pub file: PathBuf,
    /// The tier that owns it (entities tagged, unloaded with it); `None` = standalone.
    pub owner: Option<TierId>,
    pub phase: WaterPhase,
    /// The world this layer belongs to (`None` = the Overland), set when it loads (RC41).
    world: Option<String>,
    collision: bool,
    origin_z_cm: f32,
    bodies: Vec<BodyState>,
    volumes: Vec<VolumeJson>,
    chunks: Vec<Entity>,
    colliders: Vec<Entity>,
    started: Instant,
    task: Option<Task<anyhow::Result<data::Loaded>>>,
}

/// All water layers; [`Waters::load`] is the API.
#[derive(Resource, Default)]
pub struct Waters {
    next: u32,
    pub items: Vec<WaterInstance>,
    /// Detail normal maps by file name (shared between bodies and layers).
    normals: HashMap<String, Handle<Image>>,
    quad: Option<Handle<Mesh>>,
    flat_normal: Option<Handle<Image>>,
    /// The world rendered now (see [`Waters::set_world`]).
    current_world: Option<String>,
}

impl Waters {
    /// Starts loading `water.json` (a file, or a dir holding one). Returns its id.
    pub fn load(&mut self, file: &Path, owner: Option<TierId>, collision: bool) -> u32 {
        let file = if file.is_dir() { file.join(LAYER_FILE) } else { file.to_path_buf() };
        let id = self.next;
        self.next += 1;
        let resident: Vec<String> = self.normals.keys().cloned().collect();
        let f = file.clone();
        let task = AsyncComputeTaskPool::get().spawn(async move { data::load(&f, &resident) });
        self.items.push(WaterInstance {
            id,
            file,
            owner,
            phase: WaterPhase::Loading,
            world: None,
            collision,
            origin_z_cm: DEFAULT_ORIGIN_Z_CM,
            bodies: vec![],
            volumes: vec![],
            chunks: vec![],
            colliders: vec![],
            started: Instant::now(),
            task: Some(task),
        });
        id
    }

    /// The world the camera / player is in now (`None` = the Overland); bodies of another world are
    /// skipped (RC41 render-152 root cause: a dungeon's frame overlaps the Overland's around its
    /// origin, and the Overland's lake bodies, kept by warm tiers / standalone layers, put the dungeon
    /// camera "under water": a display-referred underwater DistanceFog veil, which HL's dungeon
    /// exposure (+11 stops) blew to white and a free exposure adapted to over a black cave).
    /// `OPENHL_WATER_ALL_WORLDS=1`: every world's bodies, as before.
    pub fn set_world(&mut self, w: Option<String>) {
        self.current_world = w;
    }

    /// Water surface height (world y) at a world XZ point inside a loaded body's surface rect.
    #[allow(dead_code)] // gameplay API
    pub fn surface_at(&self, p: Vec3) -> Option<f32> {
        self.body_at(p).map(|b| b.json.surface_y)
    }

    /// The loaded body (if any) whose surface rect contains `p`'s XZ, regardless of `p.y`.
    fn body_at(&self, p: Vec3) -> Option<&BodyState> {
        let all = shared::flight::water_all_worlds();
        self.items.iter().filter(|w| all || w.world == self.current_world).flat_map(|w| &w.bodies).find(|b| {
            let c = Vec2::from(b.json.center_xz);
            let h = Vec2::from(b.json.half_extents_xz);
            let d = (Vec2::new(p.x, p.z) - c).abs();
            d.x <= h.x && d.y <= h.y
        })
    }

    /// HL's absorption/scattering turned into a cheap global fog, the moment `p` (a camera, say)
    /// is under a loaded body's surface (docs/design/water.md "Underwater").
    pub fn underwater_at(&self, p: Vec3) -> Option<Underwater> {
        let b = self.body_at(p)?;
        if p.y > b.json.surface_y - 0.05 {
            return None;
        }
        let s = &b.json.shading;
        let sig_a = Vec3::from(s.absorption_per_m);
        let sig_s = Vec3::from(s.scattering_per_m);
        let sig_t = sig_a + sig_s;
        // `absorption_per_m`/`scattering_per_m` are HL's deep-water coefficients (data::hl_coefficients;
        // meant for a sightline *through* the water); applied directly as DistanceFog they
        // can wall the view off within a couple of metres. Cheap stand-in, not the real shader, so
        // clamp to a range that still reads as "this body's water" without blacking out the whole view.
        let density = ((sig_t.x + sig_t.y + sig_t.z) / 3.0).clamp(0.03, 0.5);
        let albedo = sig_s / sig_t.max(Vec3::splat(1e-3));
        let color = (albedo * 0.8 + Vec3::splat(0.04)).min(Vec3::ONE);
        Some(Underwater { color, density_per_m: density })
    }
}

/// What [`Waters::underwater_at`] found at a point.
pub struct Underwater {
    pub color: Vec3,
    /// Exponential fog extinction, 1/m.
    pub density_per_m: f32,
}

// ---------------------------------------------------------------------------
// Loading → spawning
// ---------------------------------------------------------------------------

fn poll_loads(
    mut commands: Commands,
    mut waters: ResMut<Waters>,
    look: Option<Res<crate::render::HlLook>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<WaterMaterial>>,
    mut ready: MessageWriter<LayerReady>,
    mut swim_vols: ResMut<shared::flight::WaterVolumes>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    settings: Res<WaterSettings>,
) {
    let waters = &mut *waters;
    let lod_fade = settings.lod_fade();
    for w in waters.items.iter_mut() {
        let Some(task) = w.task.as_mut() else { continue };
        let Some(result) = block_on(future::poll_once(task)) else { continue };
        w.task = None;
        // Tagged by its file (`<rt>/worlds/<key>/...` = that dungeon; else the Overland), not by the
        // world current at load time (a dungeon's tiers prefetch before the swap).
        w.world = world_of_file(&w.file);
        let loaded = match result {
            Ok(l) => l,
            Err(e) => {
                error!("water {}: {e:#}", w.file.display());
                w.phase = WaterPhase::Failed;
                if let Some(owner) = w.owner {
                    ready.write(LayerReady { tier: owner, name: LAYER_FILE.to_owned() });
                }
                continue;
            }
        };
        let t_spawn = Instant::now();
        for msg in &loaded.warnings {
            warn!("water {}: {msg}", w.file.display());
        }
        w.origin_z_cm = loaded.json.origin_ue_cm.map_or(DEFAULT_ORIGIN_Z_CM, |o| o[2] as f32);
        let fog = look.as_deref().map(|l| Fog::from_look(l, w.origin_z_cm)).unwrap_or_default();
        for (k, img) in loaded.normals {
            waters.normals.entry(k).or_insert_with(|| images.add(img));
        }
        let quad = waters
            .quad
            .get_or_insert_with(|| meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(CHUNK_M * 0.5)).mesh().build()))
            .clone();
        let flat = waters.flat_normal.get_or_insert_with(|| images.add(data::flat_normal())).clone();
        let mut n_chunks = 0;
        let surfaces: HashMap<String, f32> = loaded.bodies.iter().map(|b| (b.json.name.clone(), b.json.surface_y)).collect();
        for (bi, b) in loaded.bodies.into_iter().enumerate() {
            let data_img = images.add(b.data);
            let normal = b.normal.as_ref().and_then(|n| waters.normals.get(n).cloned()).unwrap_or_else(|| flat.clone());
            let mats: [Handle<WaterMaterial>; 3] = std::array::from_fn(|lod| {
                materials.add(WaterMaterial {
                    base: material::base(b.json.shading.roughness),
                    extension: WaterExt { params: material::params(&b.json, &b.coefficients, lod as u32, fog, lod_fade), data: data_img.clone(), normal: normal.clone() },
                })
            });
            for c in &b.chunks {
                let center = Vec3::new(c.x, b.json.surface_y, c.y);
                let mut e = commands.spawn((
                    Name::new(format!("water {} chunk", b.json.name)),
                    Mesh3d(quad.clone()),
                    MeshMaterial3d(mats[2].clone()),
                    Transform::from_translation(center),
                    NotShadowCaster,
                    WaterChunk { water: w.id, body: bi, lod: 2, center },
                ));
                if let Some(owner) = w.owner {
                    e.insert((TierMember(owner), LevelEntity));
                }
                w.chunks.push(e.id());
                n_chunks += 1;
            }
            info!(
                "water body    : {} ({}, preset {}): surface y {:.2} m, {} chunks of {} m, max depth {:.1} m, {} waves; {}: absorption {:?}..{:?} /m, scattering {:?}..{:?} /m",
                b.json.name,
                b.json.kind,
                b.json.preset.as_deref().unwrap_or("-"),
                b.json.surface_y,
                b.chunks.len(),
                CHUNK_M,
                b.json.data.max_depth_m,
                b.json.waves.as_ref().map_or(0, |w| w.gerstner.len()),
                b.coefficients.source,
                b.coefficients.absorption[0],
                b.coefficients.absorption[data::CURVE_SAMPLES - 1],
                b.coefficients.scattering[0],
                b.coefficients.scattering[data::CURVE_SAMPLES - 1],
            );
            w.bodies.push(BodyState { json: b.json, materials: mats });
        }
        // Swim volumes -> the shared resource `shared::flight::sense_water` reads (the server fills the same
        // one from the same file), with each body's texture-derived surface where the names match.
        for v in &loaded.json.swim_volumes {
            let surface_y = surfaces.get(&v.name).copied().unwrap_or(v.center[1] + v.half_extents[1]);
            swim_vols.add(shared::flight::SwimVolume { center: Vec3::from(v.center), half_extents: Vec3::from(v.half_extents).max(Vec3::splat(0.01)), rot: { let q = Quat::from_array(v.rotation); if q.is_finite() && q.length_squared() > 1e-6 { q.normalize() } else { Quat::IDENTITY } }, surface_y, world: swim_world(world.as_deref()) });
        }
        w.volumes = loaded.json.swim_volumes;
        w.phase = WaterPhase::Ready;
        info!(
            "water         : {}: {} bodies, {} chunks, {} swim volumes, {:.1} MB read in {:.0} ms (background), spawn {:.1} ms, total {:.0} ms",
            w.file.display(),
            w.bodies.len(),
            n_chunks,
            w.volumes.len(),
            loaded.bytes_read as f64 / 1e6,
            loaded.ms,
            t_spawn.elapsed().as_secs_f32() * 1000.0,
            w.started.elapsed().as_secs_f32() * 1000.0
        );
        if w.collision {
            spawn_volumes(&mut commands, w);
        }
        if let Some(owner) = w.owner {
            ready.write(LayerReady { tier: owner, name: LAYER_FILE.to_owned() });
        }
    }
    waters.items.retain(|w| w.phase != WaterPhase::Failed || w.owner.is_none());
}

/// The separate world a water layer file belongs to (`.../worlds/<key>/...`), else `None` (the Overland).
pub fn world_of_file(file: &std::path::Path) -> Option<String> {
    let parts: Vec<String> = file.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    parts.windows(2).find(|w| w[0].eq_ignore_ascii_case("worlds") && !w[1].is_empty()).map(|w| w[1].clone())
}

/// The world a volume loaded now belongs to (`None` = the Overland): the one this client renders.
fn swim_world(w: Option<&crate::dungeons::travel::CurrentWorld>) -> Option<String> {
    match w {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) => Some(k.clone()),
        _ => None,
    }
}

fn spawn_volumes(commands: &mut Commands, w: &mut WaterInstance) {
    // Swimming is decided from `shared::flight::WaterVolumes` now; these avian sensors only added a
    // client-only collider the server doesn't have (it can perturb tnua's ground probe -> prediction
    // rollbacks while wading, and the camera cast). `OPENHL_WATER_SENSORS=1` restores them for debugging.
    if !std::env::var("OPENHL_WATER_SENSORS").is_ok_and(|v| v == "1") {
        return;
    }
    for v in &w.volumes {
        let he = Vec3::from(v.half_extents).max(Vec3::splat(0.01));
        let rot = Quat::from_array(v.rotation).normalize();
        let rot = if rot.is_finite() { rot } else { Quat::IDENTITY };
        let center = Vec3::from(v.center);
        let mut e = commands.spawn((
            Name::new(format!("water volume {}", v.name)),
            RigidBody::Static,
            Collider::cuboid(he.x * 2.0, he.y * 2.0, he.z * 2.0),
            Sensor,
            Transform::from_translation(center).with_rotation(rot),
            WaterVolume { name: v.name.clone(), kind: v.kind.clone(), surface_y: center.y + he.y },
        ));
        if let Some(owner) = w.owner {
            e.insert((TierMember(owner), LevelEntity, LevelCollider));
        }
        w.colliders.push(e.id());
    }
}

// ---------------------------------------------------------------------------
// Per frame
// ---------------------------------------------------------------------------

/// The water's own height fog (Bevy's aerial perspective skips transparents) follows the same
/// density as the atmosphere's fog term: the look × the day/night fog curve × the weather's fog
/// ratio × HL's per-area fog volumes (render::ppv::areafog), and the area's falloff. Refreshed when
/// the look changes, a new water body loads, or the product moves by 5 % (checked at most 2 Hz).
fn update_fog(
    look: Option<Res<crate::render::HlLook>>,
    sky: Option<Res<crate::render::SkyState>>,
    weather: Option<Res<crate::render::postfx::Weather>>,
    area: Option<Res<crate::render::ppv::areafog::AreaLighting>>,
    time: Res<Time<Real>>,
    waters: Res<Waters>,
    mut materials: ResMut<Assets<WaterMaterial>>,
    mut last: Local<Option<(f32, f32, usize, f32)>>,
) {
    let Some(look) = look else { return };
    let area = area.as_deref().copied().unwrap_or_default();
    let density = sky.as_ref().map_or(1.0, |s| s.fog) * weather.as_ref().map_or(1.0, |w| w.fog_ratio) * area.fog;
    let falloff = area.falloff;
    let bodies: usize = waters.items.iter().map(|w| w.bodies.len()).sum();
    let now = time.elapsed_secs();
    let same = |a: f32, b: f32| (a - b).abs() <= 0.05 * a.abs().max(b.abs()).max(1e-4);
    if !look.is_changed()
        && last.is_some_and(|l| l.2 == bodies && ((same(l.0, density) && same(l.1, falloff)) || now - l.3 < 0.5))
    {
        return;
    }
    *last = Some((density, falloff, bodies, now));
    for w in &waters.items {
        let fog = Fog::from_look(&look, w.origin_z_cm);
        let scale_height = fog.scale_height / falloff.max(1e-3);
        for b in &w.bodies {
            for m in &b.materials {
                if let Some(mut m) = materials.get_mut(m) {
                    m.extension.params.fog = Vec4::new(fog.sigma0 * density, fog.base_y, scale_height, fog.extra);
                }
            }
        }
    }
}

/// The camera the player sees the world through: active, and not the HUD minimap's map camera, the
/// tier warm-up camera (rc84) or another image-target camera (thumbnails), unless it is the capture
/// target.
pub(crate) fn is_world_camera(cam: &Camera, target: Option<&bevy::camera::RenderTarget>, map: bool, warm: bool) -> bool {
    cam.is_active && !map && !warm && (!matches!(target, Some(bevy::camera::RenderTarget::Image(_))) || crate::cine::is_capture_target(target))
}

/// rc87: the chunk LOD followed the first active `Camera3d`, which in play can be the HUD minimap's
/// map camera (active at 10 Hz) instead of the world camera. `OPENHL_WATER_LOD_ANY_CAM=1` = old.
fn lod_any_cam() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WATER_LOD_ANY_CAM").is_ok_and(|v| v.trim() == "1"))
}

type LodCams<'w, 's> = Query<
    'w,
    's,
    (&'static GlobalTransform, &'static Camera, Option<&'static bevy::camera::RenderTarget>, Has<crate::hlui::map3d::MapCam>, Has<crate::render::TierWarmCamera>),
    With<Camera3d>,
>;

fn update_lod(settings: Res<WaterSettings>, waters: Res<Waters>, cams: LodCams, mut chunks: Query<(&mut WaterChunk, &mut MeshMaterial3d<WaterMaterial>)>) {
    let any = lod_any_cam();
    let Some(cam) = cams.iter().find(|(_, c, t, map, warm)| if any { c.is_active } else { is_world_camera(c, *t, *map, *warm) }).map(|(t, ..)| t.translation()) else {
        return;
    };
    let h = CHUNK_M * 0.5;
    for (mut c, mut mat) in &mut chunks {
        let Some(b) = waters.items.iter().find(|w| w.id == c.water).and_then(|w| w.bodies.get(c.body)) else { continue };
        let lo = c.center - Vec3::new(h, 0.0, h);
        let hi = c.center + Vec3::new(h, 0.0, h);
        let d = (lo - cam).max(cam - hi).max(Vec3::ZERO).length();
        let at = |i: usize| if i == 0 { 0.0 } else { settings.lod_distances[i - 1] };
        let mut want = c.lod.min(2);
        while want < 2 && d > at(want + 1) * (1.0 + settings.lod_hysteresis) {
            want += 1;
        }
        while want > 0 && d < at(want) * (1.0 - settings.lod_hysteresis) {
            want -= 1;
        }
        if want != c.lod || mat.0 != b.materials[want] {
            c.lod = want;
            mat.0 = b.materials[want].clone();
        }
    }
}

/// Underwater (docs/design/water.md): [`Waters::underwater_at`] the active camera → its
/// `DistanceFog`, removed again the moment it isn't under a body.
/// Marks the underwater `DistanceFog` (the area height fog, `render::ppv::heightfog`, also puts a
/// `DistanceFog` on the camera outdoors in some areas; each side only removes its own).
#[derive(Component)]
pub struct UnderwaterFog;

/// RC35: the HUD minimap's map camera (`hlui::map3d::MapCam`) is an active `Camera3d` at 10 Hz and
/// could be found first, so the underwater fog landed on it (and flipped on / off with it) instead
/// of the world camera. `OPENHL_UNDERWATER_ANY_CAM=1` = old (first active `Camera3d`).
fn underwater_any_cam() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_UNDERWATER_ANY_CAM").is_ok_and(|v| v == "1"))
}

type UnderwaterCams<'w, 's> = Query<'w, 's, (Entity, &'static GlobalTransform, &'static Camera, Has<UnderwaterFog>, Has<crate::hlui::map3d::MapCam>), With<Camera3d>>;

fn apply_underwater(mut commands: Commands, mut waters: ResMut<Waters>, cams: UnderwaterCams, world: Option<Res<crate::dungeons::travel::CurrentWorld>>) {
    let w = swim_world(world.as_deref());
    if waters.current_world != w {
        waters.set_world(w);
    }
    let any = underwater_any_cam();
    let Some((e, tf, _, has_fog, _)) = cams.iter().find(|(_, _, c, _, map)| c.is_active && (any || !*map)) else { return };
    match waters.underwater_at(tf.translation()) {
        Some(u) => {
            commands.entity(e).try_insert((
                DistanceFog {
                    color: Color::srgb(u.color.x, u.color.y, u.color.z),
                    falloff: FogFalloff::Exponential { density: u.density_per_m },
                    ..default()
                },
                UnderwaterFog,
            ));
        }
        // RC35 (render::ppv::heightfog `stable_key`): hand the camera back a clear fog rather than
        // removing it, so `DISTANCE_FOG` stays in its pipeline key (no view-wide re-specialization
        // on surfacing); the area height fog adopts it the same frame or next.
        None if has_fog && crate::render::ppv::heightfog::stable_key() => {
            commands
                .entity(e)
                .try_insert((crate::render::ppv::heightfog::clear_fog(), crate::render::ppv::heightfog::AreaHeightFog))
                .try_remove::<UnderwaterFog>();
        }
        None if has_fog => {
            commands.entity(e).try_remove::<(DistanceFog, UnderwaterFog)>();
        }
        None => {}
    }
}

// ---------------------------------------------------------------------------
// Ripples (docs/design/water.md "Ripples"): cheap, texture-less stand-in — any
// `Locomotion` entity wading/swimming near a surface spawns a small fading quad at its
// feet every RIPPLE_EVERY_M, distance-stepped exactly like `sfx::footsteps`.
// ---------------------------------------------------------------------------

const RIPPLE_EVERY_M: f32 = 0.9;
const RIPPLE_MIN_SPEED: f32 = 0.15;
/// How far above/below the surface an entity still counts as wading/swimming it (m).
const RIPPLE_BAND_M: f32 = 1.2;
const RIPPLE_LIFETIME_S: f32 = 0.8;

#[derive(Component, Default)]
struct RippleTracker {
    dist: f32,
}

#[derive(Component)]
struct Ripple {
    age: f32,
}

/// HL's small swimming splash (droplets, ripple ring, surface bubbles), played where a swimmer
/// or wader breaks the surface (`spellvfx::EXTRA_SYSTEMS`, registered by `worldfx`).
pub const SWIM_SPLASH: &str = "/Game/VFX/Mechanics/Swimming/Splashes/VFX_NS_Swimming_Splash_Small";

fn ripples(
    mut commands: Commands,
    time: Res<Time>,
    waters: Res<Waters>,
    mut walkers: Query<(Entity, &Locomotion, &GlobalTransform, Option<&mut RippleTracker>)>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut quad: Local<Option<Handle<Mesh>>>,
    lib: Option<Res<crate::spellvfx::Library>>,
) {
    let dt = time.delta_secs();
    // HL's own swimming splash (authenticity pass) once the spell library has it; the quad
    // below is only the stand-in until then.
    let hl = lib.as_deref().filter(|l| l.ready() && crate::spellvfx::extra_emitters(l, SWIM_SPLASH).is_some_and(|(r, _)| r > 0));
    for (e, loc, tf, tracker) in &mut walkers {
        let speed = loc.ground_speed.max(loc.velocity.xz().length());
        let pos = tf.translation();
        let in_band = waters.surface_at(pos).is_some_and(|y| (pos.y - y).abs() <= RIPPLE_BAND_M);
        if speed < RIPPLE_MIN_SPEED || !in_band {
            if let Some(mut t) = tracker {
                t.dist = 0.0;
            }
            continue;
        }
        let Some(mut t) = tracker else {
            commands.entity(e).try_insert(RippleTracker::default());
            continue;
        };
        t.dist += speed * dt;
        if t.dist < RIPPLE_EVERY_M {
            continue;
        }
        t.dist -= RIPPLE_EVERY_M;
        let Some(surface_y) = waters.surface_at(pos) else { continue };
        if let Some(lib) = hl {
            crate::spellvfx::play_system(&mut commands, lib, SWIM_SPLASH, Vec3::new(pos.x, surface_y, pos.z), Vec3::Y, None);
            continue;
        }
        let mesh = quad.get_or_insert_with(|| meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.4)).mesh().build())).clone();
        let mat = materials.add(StandardMaterial {
            base_color: Color::srgba(0.85, 0.92, 0.95, 0.35),
            alpha_mode: AlphaMode::Blend,
            unlit: true,
            cull_mode: None,
            ..default()
        });
        commands.spawn((
            Name::new("ripple"),
            Mesh3d(mesh),
            MeshMaterial3d(mat),
            Transform::from_translation(Vec3::new(pos.x, surface_y + 0.01, pos.z)),
            NotShadowCaster,
            Ripple { age: 0.0 },
        ));
    }
}

fn animate_ripples(mut commands: Commands, time: Res<Time>, mut q: Query<(Entity, &mut Ripple, &mut Transform, &MeshMaterial3d<StandardMaterial>)>, mut materials: ResMut<Assets<StandardMaterial>>) {
    let dt = time.delta_secs();
    for (e, mut r, mut tf, mat) in &mut q {
        r.age += dt;
        let t = (r.age / RIPPLE_LIFETIME_S).clamp(0.0, 1.0);
        if t >= 1.0 {
            commands.entity(e).try_despawn();
            materials.remove(&mat.0);
            continue;
        }
        tf.scale = Vec3::splat(1.0 + t * 3.0);
        if let Some(mut m) = materials.get_mut(&mat.0) {
            m.base_color.set_alpha(0.35 * (1.0 - t));
        }
    }
}

// ---------------------------------------------------------------------------
// Tier layer integration (world::tier)
// ---------------------------------------------------------------------------

fn on_load_layer(ev: On<LoadLayer>, mut waters: ResMut<Waters>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    let id = waters.load(&ev.file, Some(ev.tier), ev.collision);
    info!("water: loading {} for tier {} (water {id})", ev.file.display(), ev.key);
}

fn on_unload_layer(ev: On<UnloadLayer>, mut commands: Commands, mut waters: ResMut<Waters>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    // Entities carry TierMember and go with the tier; drop our records (and anything the tier missed).
    waters.items.retain(|w| {
        if w.owner != Some(ev.tier) {
            return true;
        }
        for e in w.chunks.iter().chain(&w.colliders) {
            commands.entity(*e).try_despawn();
        }
        false
    });
}

fn on_layer_collision(ev: On<LayerCollision>, mut commands: Commands, mut waters: ResMut<Waters>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    for w in waters.items.iter_mut().filter(|w| w.owner == Some(ev.tier)) {
        w.collision = ev.on;
        if w.phase != WaterPhase::Ready {
            continue;
        }
        if ev.on && w.colliders.is_empty() {
            spawn_volumes(&mut commands, w);
        } else if !ev.on {
            for e in w.colliders.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn water_layers_know_their_world() {
        use std::path::Path;
        assert_eq!(super::world_of_file(Path::new("C:/c/rt/worlds/Cav_Dungeon_03/regions/dungeon/detail/water.json")).as_deref(), Some("Cav_Dungeon_03"));
        assert_eq!(super::world_of_file(Path::new("C:/c/rt/world/regions/hn_ak/detail/water.json")), None);
    }

    use super::*;

    /// RC35: the underwater pass addresses the world camera even when the HUD minimap's map
    /// camera is active and spawned first (it initialises without query conflicts, too).
    #[test]
    fn underwater_targets_world_camera_not_map_camera() {
        let mut app = App::new();
        app.init_resource::<Waters>().add_systems(Update, apply_underwater);
        let map = app
            .world_mut()
            .spawn((Camera3d::default(), Camera::default(), GlobalTransform::default(), crate::hlui::map3d::MapCam, DistanceFog::default(), UnderwaterFog))
            .id();
        let world = app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::default(), DistanceFog::default(), UnderwaterFog)).id();
        // No water anywhere: the camera surfaces; only the world camera is handled.
        app.update();
        assert!(app.world().get::<UnderwaterFog>(world).is_none());
        assert!(app.world().get::<UnderwaterFog>(map).is_some());
        // Stable fog key (default): the world camera keeps a (clear) fog handed to the height fog.
        assert!(app.world().get::<DistanceFog>(world).is_some_and(|f| f.color.alpha() == 0.0));
        assert!(app.world().get::<crate::render::ppv::heightfog::AreaHeightFog>(world).is_some());
    }

    /// rc87: the chunk LOD follows the world camera, not the HUD minimap's map camera spawned
    /// first (and `update_lod` initialises without query conflicts).
    #[test]
    fn lod_follows_world_camera_not_map_camera() {
        let mut app = App::new();
        app.init_resource::<Waters>().init_resource::<WaterSettings>().init_resource::<Assets<WaterMaterial>>().add_systems(Update, update_lod);
        let mats: [Handle<WaterMaterial>; 3] = [
            bevy::asset::uuid_handle!("7a7e0000-0000-4000-8000-000000000000"),
            bevy::asset::uuid_handle!("7a7e0000-0000-4000-8000-000000000001"),
            bevy::asset::uuid_handle!("7a7e0000-0000-4000-8000-000000000002"),
        ];
        let json = BodyJson::default();
        app.world_mut().resource_mut::<Waters>().items.push(WaterInstance {
            id: 0,
            file: PathBuf::new(),
            owner: None,
            phase: WaterPhase::Ready,
            world: None,
            collision: false,
            origin_z_cm: DEFAULT_ORIGIN_Z_CM,
            bodies: vec![BodyState { json, materials: mats.clone() }],
            volumes: vec![],
            chunks: vec![],
            colliders: vec![],
            started: Instant::now(),
            task: None,
        });
        // The map camera hovers far above; the world camera stands on the chunk.
        app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::from_translation(Vec3::new(0.0, 3000.0, 0.0)), crate::hlui::map3d::MapCam));
        app.world_mut().spawn((Camera3d::default(), Camera::default(), GlobalTransform::from_translation(Vec3::new(0.0, 2.0, 0.0))));
        let chunk = app.world_mut().spawn((WaterChunk { water: 0, body: 0, lod: 2, center: Vec3::ZERO }, MeshMaterial3d(mats[2].clone()))).id();
        app.update();
        assert_eq!(app.world().get::<WaterChunk>(chunk).unwrap().lod, 0, "LOD from the world camera beside the chunk");
    }
}
