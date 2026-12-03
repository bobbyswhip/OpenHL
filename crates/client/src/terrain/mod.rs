//! Landscape terrain (M2.5): `terrain.json` layers written by `hlconv landscape`
//! (docs/design/M2.5-terrain-format.md) → Bevy meshes, a splat material and
//! avian heightfield colliders.
//!
//! - **Loading** ([`Terrains::load`], or automatically as the `terrain.json` layer
//!   of a streamed tier, see `world::tier`): the file, its two binaries and the
//!   layer KTX2s are read and turned into meshes/images on a background task; the
//!   main thread only adds assets and spawns one entity per landscape component.
//! - **Geometry**: one entity per component (126×126 quads, 1 m). All LODs are
//!   built up front (strides 1, 2, 3, 6, 9, 18 → 126 … 7 quads per side) and the
//!   entity's mesh is swapped by camera distance ([`TerrainSettings::lod_distances`],
//!   with hysteresis). Each LOD has a double-sided skirt so neighbours at different
//!   LODs never show cracks. Holes (UE visibility layer) are cut out of the mesh.
//! - **Material**: [`material::TerrainMaterial`] = `StandardMaterial` + a splat
//!   extension blending up to 24 of HL's paint layers per component (weights
//!   texture per component; diffuse/normal texture arrays per terrain, tiled in
//!   world space). The PBR lighting is Bevy's.
//! - **Collision**: a static avian heightfield (trimesh when the component has
//!   holes) for every component within [`TerrainSettings::collider_radius_m`] of
//!   the focus (an entity with [`TerrainFocus`], else the first 3D camera), built
//!   and dropped as it moves. Tier-owned terrains only get colliders while the
//!   tier's collision is on.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

pub mod data;
// Landscape grass (docs/research/render-gap-analysis.md WP-B).
pub mod grass;
pub mod heightshadow;
pub mod material;
pub mod paths;
// Render-world half of the terrain census.
pub mod probe;
pub mod viewer;
// Terrain-blend stand-in (WP-C: ground height + colour around the camera for rock bases).
pub mod vt;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use avian3d::prelude::*;
use bevy::{
    camera::primitives::Aabb,
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};

use crate::world::{
    LevelCollider, LevelEntity,
    tier::{LayerCollision, LayerReady, LoadLayer, TierId, TierLayerAppExt, TierMember, UnloadLayer},
};
use data::CompGeom;
use material::{TerrainExt, TerrainMaterial};

/// Layer file name registered with the tier loader.
pub const LAYER_FILE: &str = "terrain.json";

pub struct TerrainPlugin;

impl Plugin for TerrainPlugin {
    fn build(&self, app: &mut App) {
        material::build(app);
        grass::build(app);
        heightshadow::build(app);
        probe::build(app);
        vt::build(app);
        paths::build(app);
        app.init_resource::<Terrains>()
            .init_resource::<TerrainSettings>()
            .add_message::<LayerReady>()
            .add_systems(Update, (poll_loads, update_lod, update_colliders).chain())
            .add_systems(PostUpdate, census.after(bevy::camera::visibility::VisibilitySystems::CheckVisibility))
            .register_tier_layer(LAYER_FILE)
            .add_observer(on_load_layer)
            .add_observer(on_unload_layer)
            .add_observer(on_layer_collision);
    }
}

/// Marks the entity whose position decides which components get colliders
/// (the player). Without one, the first active 3D camera is used.
#[derive(Component, Default)]
pub struct TerrainFocus;

#[derive(Resource, Clone, Debug)]
pub struct TerrainSettings {
    /// Camera distance (m, to the component's box) at which each coarser LOD
    /// starts; index i = the i-th stride of [`data::STRIDES`] that divides the size.
    pub lod_distances: Vec<f32>,
    /// Fraction of a threshold to cross before switching back (hysteresis).
    pub lod_hysteresis: f32,
    /// Multiplies every LOD distance.
    pub lod_scale: f32,
    /// Components within this distance (m, horizontal, to the box) of the focus get colliders.
    pub collider_radius_m: f32,
    /// ... and lose them beyond this.
    pub collider_drop_m: f32,
    /// 0 shaded, 1 dominant layer, 2 shading normal, 3 LOD.
    pub debug: u32,
    /// rc93 perf: colliders built on a background task (`OPENHL_TERRAIN_COLLIDER_ASYNC`).
    pub collider_async: bool,
}

impl Default for TerrainSettings {
    fn default() -> Self {
        TerrainSettings {
            lod_distances: vec![0.0, 90.0, 180.0, 360.0, 700.0, 1400.0],
            lod_hysteresis: 0.1,
            // `OPENHL_TERRAIN_LOD_SCALE`: multiplies the LOD distances (diagnostic: 0.01 = coarse LODs at the camera).
            lod_scale: std::env::var("OPENHL_TERRAIN_LOD_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0),
            collider_radius_m: 150.0,
            collider_drop_m: 220.0,
            // `OPENHL_TERRAIN_DEBUG=1|2|3`: start in a debug view (finding which surface is terrain).
            debug: std::env::var("OPENHL_TERRAIN_DEBUG").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            collider_async: collider_async(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerrainPhase {
    Loading,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Default)]
pub struct TerrainStats {
    /// The tile umap the terrain came from.
    pub source: String,
    pub components: usize,
    pub layers: usize,
    pub diffuse_layers: usize,
    pub normal_layers: usize,
    pub lod0_triangles: usize,
    pub bytes_read: u64,
    pub ms_parse: f32,
    pub ms_meshes: f32,
    pub ms_textures: f32,
    /// Background task start → entities spawned (wall clock).
    pub ms_total: f32,
    pub ms_spawn: f32,
    pub warnings: Vec<String>,
}

impl std::fmt::Display for TerrainStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "terrain       : {}: {} components, {} layers ({} diffuse / {} normal textures), LOD0 {} tris, {:.1} MB read\n\
             terrain load  : parse {:.0} ms, meshes {:.0} ms, textures {:.0} ms (background), spawn {:.1} ms, total {:.0} ms",
            self.source,
            self.components,
            self.layers,
            self.diffuse_layers,
            self.normal_layers,
            self.lod0_triangles,
            self.bytes_read as f64 / 1e6,
            self.ms_parse,
            self.ms_meshes,
            self.ms_textures,
            self.ms_spawn,
            self.ms_total
        )?;
        for w in &self.warnings {
            write!(f, "\nterrain warn  : {w}")?;
        }
        Ok(())
    }
}

/// One loaded (or loading) terrain.json.
pub struct TerrainInstance {
    pub id: u32,
    pub file: PathBuf,
    /// The tier that owns it (entities tagged, unloaded with it); `None` = standalone.
    pub owner: Option<TierId>,
    pub phase: TerrainPhase,
    pub error: Option<String>,
    pub collision: bool,
    pub stats: TerrainStats,
    pub geoms: Vec<Arc<CompGeom>>,
    pub chunks: Vec<Entity>,
    /// Its layer arrays' key in [`Terrains`] (released when no terrain uses them any more).
    layers_key: Option<String>,
    started: Instant,
    task: Option<Task<anyhow::Result<data::Loaded>>>,
}

/// A terrain's layer texture arrays: (diffuse, normals, masks, diffuse layers, normal layers).
type LayerArrays = (Handle<Image>, Handle<Image>, Handle<Image>, usize, usize);

/// All terrains; [`Terrains::load`] is the API.
#[derive(Resource, Default)]
pub struct Terrains {
    next: u32,
    pub items: Vec<TerrainInstance>,
    /// Layer texture arrays shared between terrains with the same layer files.
    arrays: HashMap<String, LayerArrays>,
}

impl Terrains {
    /// Starts loading `terrain.json` (a file, or a dir holding one). Returns its id.
    pub fn load(&mut self, file: &Path, owner: Option<TierId>, collision: bool) -> u32 {
        let file = if file.is_dir() { file.join(LAYER_FILE) } else { file.to_path_buf() };
        let id = self.next;
        self.next += 1;
        // Layer arrays already resident for another terrain are not re-read (the task checks the key).
        let known: Vec<String> = self.arrays.keys().cloned().collect();
        let f = file.clone();
        let task = AsyncComputeTaskPool::get().spawn(async move { data::load(&f, &known) });
        self.items.push(TerrainInstance {
            id,
            file,
            owner,
            phase: TerrainPhase::Loading,
            error: None,
            collision,
            stats: TerrainStats::default(),
            geoms: vec![],
            chunks: vec![],
            layers_key: None,
            started: Instant::now(),
            task: Some(task),
        });
        id
    }

    /// Drops the layer arrays no terrain uses any more (each tile has its own layer set, ~36 MiB of
    /// GPU textures on average; they used to stay resident for the session, so a tour of the
    /// Overland grew VRAM by up to ~1.8 GB, docs/design/transitions.md). Not while a load is in
    /// flight: it may have skipped reading an array it expects to find here.
    fn prune_arrays(&mut self) {
        if self.items.iter().any(|t| t.task.is_some()) {
            return;
        }
        let used: std::collections::HashSet<&String> = self.items.iter().filter_map(|t| t.layers_key.as_ref()).collect();
        let before = self.arrays.len();
        self.arrays.retain(|k, _| used.contains(k));
        if self.arrays.len() < before {
            info!("terrain: released {} layer array set(s) no loaded terrain uses", before - self.arrays.len());
        }
    }

    pub fn get(&self, id: u32) -> Option<&TerrainInstance> {
        self.items.iter().find(|t| t.id == id)
    }

    /// The ground layer info path under `p` when `p` stands on the terrain (within 1.5 m of its
    /// surface: not on a castle floor or bridge above it): the footstep surface source.
    pub fn surface_layer_at(&self, p: Vec3) -> Option<&str> {
        for t in self.items.iter().filter(|t| t.phase == TerrainPhase::Ready) {
            for g in &t.geoms {
                let l = p - g.origin;
                let (sx, sy) = (g.step_x.length_squared(), g.step_y.length_squared());
                let (fx, fy) = (l.dot(g.step_x) / sx, l.dot(g.step_y) / sy);
                if fx >= 0.0 && fy >= 0.0 && fx <= g.q as f32 && fy <= g.q as f32 {
                    if (p.y - (g.origin.y + g.height_at(fx, fy))).abs() > 1.5 {
                        continue;
                    }
                    if let Some(s) = g.surface_layer_at(p) {
                        return Some(s);
                    }
                }
            }
        }
        None
    }

    /// Terrain height (world y) under a world XZ point, if a loaded component covers it.
    pub fn height_at(&self, p: Vec3) -> Option<f32> {
        for t in &self.items {
            for g in &t.geoms {
                let l = p - g.origin;
                let (sx, sy) = (g.step_x.length_squared(), g.step_y.length_squared());
                let (fx, fy) = (l.dot(g.step_x) / sx, l.dot(g.step_y) / sy);
                if fx >= 0.0 && fy >= 0.0 && fx <= g.q as f32 && fy <= g.q as f32 {
                    return Some(g.origin.y + g.height_at(fx, fy));
                }
            }
        }
        None
    }
}

/// One landscape component on screen.
#[derive(Component)]
pub struct TerrainChunk {
    pub terrain: u32,
    pub index: usize,
    /// (stride, mesh, triangles), finest first.
    pub lods: Vec<(usize, Handle<Mesh>, usize)>,
    pub current: usize,
    pub material: Handle<TerrainMaterial>,
    pub world_min: Vec3,
    pub world_max: Vec3,
    pub collider: Option<Entity>,
}

/// On a terrain collider entity.
#[derive(Component)]
pub struct TerrainCollider {
    pub chunk: Entity,
}

// ---------------------------------------------------------------------------
// Loading → spawning
// ---------------------------------------------------------------------------

fn poll_loads(
    mut commands: Commands,
    mut terrains: ResMut<Terrains>,
    settings: Res<TerrainSettings>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<TerrainMaterial>>,
    mut ready: MessageWriter<LayerReady>,
) {
    let terrains = &mut *terrains;
    for t in terrains.items.iter_mut() {
        let Some(task) = t.task.as_mut() else { continue };
        let Some(result) = block_on(future::poll_once(task)) else { continue };
        t.task = None;
        let loaded = match result {
            Ok(l) => l,
            Err(e) => {
                error!("terrain {}: {e:#}", t.file.display());
                t.phase = TerrainPhase::Failed;
                t.error = Some(format!("{e:#}"));
                if let Some(owner) = t.owner {
                    ready.write(LayerReady { tier: owner, name: LAYER_FILE.to_owned() });
                }
                continue;
            }
        };
        let t_spawn = Instant::now();
        t.layers_key = Some(loaded.layers_key.clone());
        let (diffuse, normals, masks, dn, nn) = match terrains.arrays.get(&loaded.layers_key) {
            Some(a) => a.clone(),
            None => {
                let a = (images.add(loaded.diffuse), images.add(loaded.normals), images.add(loaded.masks), loaded.diffuse_layers, loaded.normal_layers);
                terrains.arrays.insert(loaded.layers_key.clone(), a.clone());
                a
            }
        };
        let mut stats = TerrainStats {
            source: loaded.json.source.clone(),
            components: loaded.comps.len(),
            layers: loaded.json.layers.len(),
            diffuse_layers: dn,
            normal_layers: nn,
            bytes_read: loaded.bytes_read,
            ms_parse: loaded.ms_parse,
            ms_meshes: loaded.ms_meshes,
            ms_textures: loaded.ms_textures,
            warnings: loaded.warnings,
            ..default()
        };
        for w in &stats.warnings {
            warn!("terrain {}: {w}", t.file.display());
        }
        for (index, c) in loaded.comps.into_iter().enumerate() {
            stats.lod0_triangles += c.lods.first().map_or(0, |l| l.2);
            let mut params = c.params;
            params.debug = settings.debug;
            let material = materials.add(TerrainMaterial {
                base: material::base(),
                extension: TerrainExt { params, weights: images.add(c.weights), diffuse: diffuse.clone(), normals: normals.clone(), masks: masks.clone(), heights: heightshadow::HEIGHT_TEXTURE, paths: paths::PATHS },
            });
            let lods: Vec<(usize, Handle<Mesh>, usize)> = c.lods.into_iter().map(|(s, m, n)| (s, meshes.add(m), n)).collect();
            let g = c.geom;
            // Box: the heights plus the deepest skirt.
            let deepest = lods.last().map_or(0.0, |l| data::skirt_depth(l.0));
            let lo = g.aabb_min - Vec3::Y * deepest;
            let hi = g.aabb_max;
            let (world_min, world_max) = (g.origin + lo, g.origin + hi);
            let mesh = lods.last().map(|l| l.1.clone()).unwrap_or_default();
            let current = lods.len().saturating_sub(1);
            let mut e = commands.spawn((
                Name::new(format!("terrain {}", g.name)),
                Mesh3d(mesh),
                MeshMaterial3d(material.clone()),
                Transform::from_translation(g.origin),
                Aabb::from_min_max(lo, hi),
                TerrainChunk { terrain: t.id, index, lods, current, material, world_min, world_max, collider: None },
            ));
            if let Some(owner) = t.owner {
                e.insert((TierMember(owner), LevelEntity));
            }
            if no_cull() {
                e.insert(bevy::camera::visibility::NoFrustumCulling);
            }
            t.chunks.push(e.id());
            t.geoms.push(Arc::new(g));
        }
        stats.ms_spawn = t_spawn.elapsed().as_secs_f32() * 1000.0;
        stats.ms_total = t.started.elapsed().as_secs_f32() * 1000.0;
        info!("{stats}");
        t.stats = stats;
        t.phase = TerrainPhase::Ready;
        if let Some(owner) = t.owner {
            ready.write(LayerReady { tier: owner, name: LAYER_FILE.to_owned() });
        }
    }
    // A failed tier-owned terrain has already reported (LayerReady); keep only standalone failures for inspection.
    terrains.items.retain(|t| t.phase != TerrainPhase::Failed || t.owner.is_none());
    terrains.prune_arrays();
}

// ---------------------------------------------------------------------------
// LOD
// ---------------------------------------------------------------------------

fn box_distance(p: Vec3, lo: Vec3, hi: Vec3) -> f32 {
    (lo - p).max(p - hi).max(Vec3::ZERO).length()
}

fn update_lod(
    settings: Res<TerrainSettings>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut chunks: Query<(&mut TerrainChunk, &mut Mesh3d)>,
    mut materials: ResMut<Assets<TerrainMaterial>>,
    mut last_debug: Local<u32>,
) {
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    let debug_changed = *last_debug != settings.debug;
    *last_debug = settings.debug;
    for (mut chunk, mut mesh) in &mut chunks {
        let d = box_distance(cam, chunk.world_min, chunk.world_max);
        let n = chunk.lods.len();
        let at = |i: usize| settings.lod_distances.get(i).copied().unwrap_or(f32::MAX) * settings.lod_scale;
        let mut want = chunk.current.min(n - 1);
        // Coarser while past the next threshold (+ hysteresis), finer while inside the current one (- hysteresis).
        while want + 1 < n && d > at(want + 1) * (1.0 + settings.lod_hysteresis) {
            want += 1;
        }
        while want > 0 && d < at(want) * (1.0 - settings.lod_hysteresis) {
            want -= 1;
        }
        if want != chunk.current || mesh.0 != chunk.lods[want].1 {
            #[cfg(not(target_arch = "wasm32"))]
            if want != chunk.current {
                use crate::world::flightstats as fs;
                fs::bump(if material::morph_enabled() { &fs::TERRAIN_LOD_MORPHED } else { &fs::TERRAIN_LOD }, 1);
            }
            chunk.current = want;
            mesh.0 = chunk.lods[want].1.clone();
            if settings.debug == 3
                && let Some(mut m) = materials.get_mut(&chunk.material)
            {
                m.extension.params.lod = chunk.lods[want].0 as u32;
            }
        }
        if debug_changed && let Some(mut m) = materials.get_mut(&chunk.material) {
            m.extension.params.debug = settings.debug;
            m.extension.params.lod = chunk.lods[want].0 as u32;
        }
    }
}

/// `OPENHL_TERRAIN_NOCULL=1`: terrain chunks skip frustum culling (tests the culling-bounds suspect).
fn no_cull() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TERRAIN_NOCULL").is_ok_and(|v| v == "1"))
}

type CensusChunk<'a> = (
    Entity,
    &'a TerrainChunk,
    &'a Mesh3d,
    &'a Visibility,
    &'a InheritedVisibility,
    &'a ViewVisibility,
    Option<&'a Aabb>,
    &'a GlobalTransform,
    Has<bevy::ecs::entity_disabling::Disabled>,
);

/// Near-camera terrain census (every 10 s, chunks within 60 m of the camera): why a loaded
/// component is or isn't drawn — LOD, visibility chain, culling box, mesh / material / layer
/// images resident. render-31 A: `ol_hn_bg` LandscapeComponent_60 loaded but never on screen.
fn census(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    terrains: Res<Terrains>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    chunks: Query<CensusChunk, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>>,
    meshes: Res<Assets<Mesh>>,
    materials: Res<Assets<TerrainMaterial>>,
    images: Res<Assets<Image>>,
    index: Option<Res<crate::world::tier::TierIndex>>,
    mut probe: ResMut<probe::TerrainProbe>,
    members: Query<(&TierMember, &Visibility), bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>>,
    frusta: Query<(&GlobalTransform, &Camera, &bevy::camera::primitives::Frustum, Option<&bevy::camera::visibility::RenderLayers>), With<Camera3d>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    // The world camera (layer 0; not the HUD minimap's map camera) for the culling check below.
    let world_cam = frusta.iter().find(|(_, c, _, l)| c.is_active && l.is_none_or(|l| l.intersects(&bevy::camera::visibility::RenderLayers::default())));
    probe.generation = probe.generation.wrapping_add(1);
    probe.chunks.clear();
    for (e, c, mesh, vis, inh, view, aabb, gt, disabled) in &chunks {
        let d = box_distance(cam, c.world_min, c.world_max);
        if d > 60.0 {
            continue;
        }
        let name = terrains
            .get(c.terrain)
            .and_then(|t| t.geoms.get(c.index).map(|g| format!("{} {}", t.stats.source.rsplit('/').next().unwrap_or(""), g.name)))
            .unwrap_or_else(|| format!("terrain {} #{}", c.terrain, c.index));
        probe.chunks.push((e, name.clone()));
        let m = meshes.get(&mesh.0);
        // (The LOD meshes are render-world-only, `data::lod_mesh_usage`: the vertex count shows only with the A/B copy.)
        let verts = |m: &Mesh| if crate::meshmem::readable(m) { format!("{} verts, ", m.count_vertices()) } else { String::new() };
        let mesh_s = m.map_or("MISSING".to_owned(), |m| format!("{}lod {}/{} stride {}", verts(m), c.current, c.lods.len(), c.lods[c.current].0));
        let mat = materials.get(&c.material);
        let imgs = mat.map_or("material MISSING".to_owned(), |m| {
            let x = &m.extension;
            let has = |h: &Handle<Image>| if images.contains(h) { "ok" } else { "MISSING" };
            format!("weights {} diffuse {} normals {} masks {} heights {}", has(&x.weights), has(&x.diffuse), has(&x.normals), has(&x.masks), has(&x.heights))
        });
        // The world box the culling sees (Aabb in the entity's frame → world).
        let wbox = aabb.map_or("no Aabb".to_owned(), |a| {
            let (lo, hi) = (gt.transform_point(Vec3::from(a.min())), gt.transform_point(Vec3::from(a.max())));
            format!("aabb y {:.1}..{:.1} (chunk y {:.1}..{:.1})", lo.y, hi.y, c.world_min.y, c.world_max.y)
        });
        // The owning tier's members: how many areas / lodpark have hidden (a hidden tier hides its
        // terrain with everything else).
        let tier = members.get(e).ok().map(|(m, _)| m.0);
        let tier_s = match (tier, index.as_deref()) {
            (Some(t), Some(ix)) => {
                let set = ix.members.get(&t);
                let n = set.map_or(0, |s| s.len());
                let hidden = set.map_or(0, |s| s.iter().filter(|m| members.get(**m).is_ok_and(|(_, v)| *v == Visibility::Hidden)).count());
                format!("tier {} members {n}, hidden {hidden}", t.0)
            }
            _ => "no tier".to_owned(),
        };
        info!(
            "terrain census: {name} ({e}) d {d:.0} m: vis {vis:?} inherited {} view {} disabled {disabled}; {tier_s}; {mesh_s}; {wbox}; {imgs}",
            inh.get(),
            view.get()
        );
        // RC35 (terrain-vanish.md): a nearby chunk the culling dropped: is it really outside the
        // world camera's frustum (behind / beside the view), or a culling bug?
        if !view.get()
            && !disabled
            && inh.get()
            && d <= 15.0
            && let (Some((ct, _, frustum, _)), Some(a)) = (world_cam, aabb)
        {
            let (verdict, along) = cull_verdict(frustum, ct, a, gt);
            let f = ct.forward();
            let p = ct.translation();
            info!(
                "terrain census: {name} view false at {d:.0} m: camera ({:.1}, {:.1}, {:.1}) forward ({:.2}, {:.2}, {:.2}), box centre {along:.0} m along the view; frustum test {verdict}",
                p.x, p.y, p.z, f.x, f.y, f.z
            );
        }
    }
}

/// The world camera's own frustum test of a chunk's culling box (what Bevy's `check_visibility`
/// does) and the box centre's distance along the view direction: `"outside (culled correctly)"`
/// or `"INSIDE (culling bug: visible yet view false)"`.
fn cull_verdict(frustum: &bevy::camera::primitives::Frustum, cam: &GlobalTransform, aabb: &Aabb, gt: &GlobalTransform) -> (&'static str, f32) {
    let inside = frustum.intersects_obb(aabb, &gt.affine(), true, false);
    let centre = gt.transform_point(Vec3::from(aabb.center));
    let along = (centre - cam.translation()).dot(*cam.forward());
    (if inside { "INSIDE (culling bug: visible yet view false)" } else { "outside (culled correctly)" }, along)
}

/// Triangles currently drawn (all terrains, before frustum culling).
pub fn triangles_drawn(chunks: &Query<&TerrainChunk>) -> usize {
    chunks.iter().map(|c| c.lods[c.current].2).sum()
}

// ---------------------------------------------------------------------------
// Colliders near the focus
// ---------------------------------------------------------------------------

/// rc93 perf: `OPENHL_TERRAIN_COLLIDER_ASYNC=0`: a component's heightfield / trimesh collider is
/// built on the main thread in the frame it comes within [`TerrainSettings::collider_radius_m`]
/// (rc92: 8-14 ms main-thread frames in flight as rows of components came in range). On (default),
/// it is built on a background task and spawned a frame or two later (the radius is 150 m).
fn collider_async() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::rc93_switch("OPENHL_TERRAIN_COLLIDER_ASYNC", true))
}

/// rc93: colliders being built off-thread, by chunk entity.
#[derive(Default)]
struct ColliderJobs(HashMap<Entity, Task<(Collider, Vec3)>>);

fn update_colliders(
    mut commands: Commands,
    terrains: Res<Terrains>,
    settings: Res<TerrainSettings>,
    focus: Query<&GlobalTransform, With<TerrainFocus>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut chunks: Query<(Entity, &mut TerrainChunk)>,
    mut jobs: Local<ColliderJobs>,
) {
    let p = match focus.iter().next() {
        Some(t) => t.translation(),
        None => match cams.iter().find(|(_, c)| c.is_active) {
            Some((t, _)) => t.translation(),
            None => return,
        },
    };
    // Jobs whose chunk is gone are dropped (the task is cancelled).
    jobs.0.retain(|e, _| chunks.contains(*e));
    let asynchronous = settings.collider_async;
    for (entity, mut chunk) in &mut chunks {
        let Some(t) = terrains.items.iter().find(|t| t.id == chunk.terrain) else { continue };
        // Horizontal distance: a player high above the ground still needs it below.
        let flat = |v: Vec3| Vec3::new(v.x, 0.0, v.z);
        let d = box_distance(flat(p), flat(chunk.world_min), flat(chunk.world_max));
        let want = t.collision && d <= settings.collider_radius_m;
        let drop = !t.collision || d > settings.collider_drop_m;
        if drop {
            jobs.0.remove(&entity);
        }
        if want && chunk.collider.is_none() {
            let Some(g) = t.geoms.get(chunk.index) else { continue };
            let (collider, offset) = if asynchronous {
                let Some(task) = jobs.0.get_mut(&entity) else {
                    let g = g.clone();
                    jobs.0.insert(entity, AsyncComputeTaskPool::get().spawn(async move { component_collider(&g) }));
                    continue;
                };
                let Some(built) = block_on(future::poll_once(task)) else { continue };
                jobs.0.remove(&entity);
                built
            } else {
                component_collider(g)
            };
            let mut c = commands.spawn((
                Name::new(format!("terrain collider {}", g.name)),
                RigidBody::Static,
                collider,
                Transform::from_translation(g.origin + offset),
                TerrainCollider { chunk: entity },
            ));
            if let Some(owner) = t.owner {
                c.insert((TierMember(owner), LevelEntity, LevelCollider));
            }
            chunk.collider = Some(c.id());
        } else if drop && let Some(c) = chunk.collider.take() {
            commands.entity(c).try_despawn();
        }
    }
}

/// Heightfield (axis-aligned, no holes) or trimesh collider for one component,
/// and its offset from the component origin.
pub fn component_collider(g: &CompGeom) -> (Collider, Vec3) {
    if g.hole.is_none() && g.axis_aligned() {
        // avian/parry heightfield: centred on the entity, `heights[i][j]` with i along X, j along Z.
        let heights: Vec<Vec<f32>> = (0..g.v).map(|x| (0..g.v).map(|y| g.pos[y * g.v + x].y).collect()).collect();
        let size_x = g.step_x.length() * g.q as f32;
        let size_z = g.step_y.length() * g.q as f32;
        (Collider::heightfield(heights, Vec3::new(size_x, 1.0, size_z)), Vec3::new(size_x * 0.5, 0.0, size_z * 0.5))
    } else {
        let (v, i) = data::collision_trimesh(g);
        (Collider::trimesh(v, i), Vec3::ZERO)
    }
}

// ---------------------------------------------------------------------------
// Tier layer integration (world::tier)
// ---------------------------------------------------------------------------

fn on_load_layer(ev: On<LoadLayer>, mut terrains: ResMut<Terrains>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    let id = terrains.load(&ev.file, Some(ev.tier), ev.collision);
    info!("terrain: loading {} for tier {} (terrain {id})", ev.file.display(), ev.key);
}

fn on_unload_layer(ev: On<UnloadLayer>, mut commands: Commands, mut terrains: ResMut<Terrains>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    // Entities carry TierMember and go with the tier; drop our records (and anything the tier missed).
    terrains.items.retain(|t| {
        if t.owner != Some(ev.tier) {
            return true;
        }
        for e in &t.chunks {
            commands.entity(*e).try_despawn();
        }
        false
    });
    terrains.prune_arrays();
}

fn on_layer_collision(ev: On<LayerCollision>, mut terrains: ResMut<Terrains>) {
    if !ev.name.eq_ignore_ascii_case(LAYER_FILE) {
        return;
    }
    for t in terrains.items.iter_mut().filter(|t| t.owner == Some(ev.tier)) {
        t.collision = ev.on;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The census initialises and runs on an empty world (no query access conflict).
    #[test]
    fn census_initialises() {
        let mut world = World::new();
        world.init_resource::<Time<Real>>();
        world.init_resource::<Terrains>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<TerrainMaterial>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<probe::TerrainProbe>();
        let mut schedule = Schedule::default();
        schedule.add_systems(census);
        schedule.initialize(&mut world).expect("census initialises");
        schedule.run(&mut world);
    }

    /// rc93 perf: a component coming in range gets its collider from a background task (not in
    /// the frame it came in range) and exactly one collider entity; the system initialises in a World.
    #[test]
    fn colliders_build_off_thread() {
        AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::default);
        let v = 5;
        let geom = CompGeom {
            name: "t".into(),
            origin: Vec3::ZERO,
            step_x: Vec3::X,
            step_y: Vec3::Z,
            q: v - 1,
            v,
            pos: (0..v * v).map(|i| Vec3::new((i % v) as f32, 0.0, (i / v) as f32)).collect(),
            nrm: vec![Vec3::Y; v * v],
            hole: None,
            flip: false,
            aabb_min: Vec3::ZERO,
            aabb_max: Vec3::new(4.0, 0.0, 4.0),
            vt: vec![],
            vt_w: 1,
            surf: vec![],
            surf_layers: Arc::new(vec![]),
        };
        let mut world = World::new();
        world.insert_resource(TerrainSettings { collider_async: true, ..default() });
        world.insert_resource(Terrains {
            items: vec![TerrainInstance {
                id: 1,
                file: PathBuf::new(),
                owner: None,
                phase: TerrainPhase::Ready,
                error: None,
                collision: true,
                stats: TerrainStats::default(),
                geoms: vec![Arc::new(geom)],
                chunks: vec![],
                layers_key: None,
                started: Instant::now(),
                task: None,
            }],
            ..default()
        });
        world.spawn((TerrainFocus, GlobalTransform::default()));
        let chunk = world.spawn(TerrainChunk { terrain: 1, index: 0, lods: vec![], current: 0, material: Handle::default(), world_min: Vec3::ZERO, world_max: Vec3::new(4.0, 0.0, 4.0), collider: None }).id();
        let mut schedule = Schedule::default();
        schedule.add_systems(update_colliders);
        schedule.run(&mut world);
        let colliders = |w: &mut World| w.query::<&TerrainCollider>().iter(w).count();
        assert_eq!(colliders(&mut world), 0, "built off-thread, not in the frame it came in range");
        for _ in 0..200 {
            if world.get::<TerrainChunk>(chunk).is_some_and(|c| c.collider.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            schedule.run(&mut world);
        }
        schedule.run(&mut world);
        assert_eq!(colliders(&mut world), 1);
    }

    /// RC35 census check: a box behind the camera tests outside its frustum, one ahead inside.
    #[test]
    fn cull_verdict_behind_and_ahead() {
        use bevy::camera::CameraProjection;
        let proj = PerspectiveProjection { aspect_ratio: 16.0 / 9.0, ..default() };
        // Camera at the origin looking down -Z (Bevy's forward).
        let cam = GlobalTransform::from(Transform::from_xyz(0.0, 2.0, 0.0));
        let frustum = proj.compute_frustum(&cam);
        // A 126 m component whose near edge is 9 m behind the camera (RC34 HN_AU _51 at 22:39:43).
        let aabb = Aabb::from_min_max(Vec3::new(0.0, -30.0, 0.0), Vec3::new(126.0, 5.0, 126.0));
        let behind = GlobalTransform::from_translation(Vec3::new(-63.0, 0.0, 9.0));
        let (v, along) = cull_verdict(&frustum, &cam, &aabb, &behind);
        assert!(v.starts_with("outside") && along < 0.0, "{v} {along}");
        // The same box 9 m ahead.
        let ahead = GlobalTransform::from_translation(Vec3::new(-63.0, 0.0, -135.0));
        let (v, along) = cull_verdict(&frustum, &cam, &aabb, &ahead);
        assert!(v.starts_with("INSIDE") && along > 0.0, "{v} {along}");
    }
}
