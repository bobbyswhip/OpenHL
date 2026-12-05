//! Render-pipeline warm-up (docs/design/render-performance.md §"Pipeline warm-up"), the way UE's
//! PSO cache precompiles pipelines while a level loads instead of on first sight.
//!
//! Bevy specialises and compiles a render pipeline the first time an entity needing it is
//! visible in a view, and skips that entity until the pipeline is ready. In play that showed up
//! as hitches and objects popping in whenever the camera turned towards a new kind of surface.
//!
//! Here every new *pipeline-relevant* combination drawn by a world part — material type, the
//! material's pipeline key (StandardMaterial key bits, alpha mode, cull mode, depth bias), the
//! mesh's vertex layout / topology / index format, and whether it has a `VisibilityRange` (the
//! dither shader variant) — gets one short-lived proxy: a 1 mm copy of the mesh with a texture-
//! less copy of the material, never frustum culled, so the main view, its prepass and the sun
//! cascades all specialise and compile it now. The proxy sits just *behind* the active camera and
//! is scaled so the whole mesh fits in [`PROXY_SIZE_M`], so it rasterises nothing: render-122's
//! white disc on a knocked-out player was a proxy of a ~20 m flat castle mesh (streamed by the
//! KO's hospital-wing prefetch) at the old fixed 1/1000 scale, 0.5 m *in front* of the camera,
//! textureless white over the screen centre. HL draws nothing there.
//! Proxies live [`PROXY_FRAMES`] frames; at most [`PER_FRAME`] are spawned per frame. Texture
//! streaming ignores them (their materials hold only Bevy's default image).
//!
//! `OPENHL_PIPELINE_WARMUP=0` turns it off (A/B).
//!
//! **Tier pre-warm (RC35, rc34-frames.md).** The proxies above only see a combination once an
//! entity *has* its material. Tier parts spawned parked (`lodpark::spawn_parked`) get theirs
//! when they unpark, ~1 s ahead of their range on a broom, and stream-cell parts when their
//! cell spawns. On a cold driver cache (any RC that touched a shader) a pipeline takes 0.8–2.7 s
//! to create, so the incoming LOD was still compiling when the outgoing one's range ended and
//! objects vanished. Now every part is announced when its tier loads ([`TierPartFeed::note_part`]); one hidden
//! *probe* per new (material name, vertex layout, ranged, shadow) gets the part's real material
//! through the normal path (`hlmaterial::apply_materials`, the wind / surfaces / layers swaps),
//! and once that settles its final pipeline key goes into the same proxy queue. Pipelines then
//! compile while the tier loads (behind the load screen on arrival), seconds before any part
//! needs them. `OPENHL_TIER_PREWARM=0` turns this half off (A/B).
//!
//! **Slow keys first (RC36, research/mainthread-freeze.md).** On a cold driver cache a blended
//! (alpha / premultiplied / multiply / add) layers or surfaces pipeline takes 15–22 s to create,
//! ten times an opaque one, and three of them overlapping in play froze the game for 16 s. Those
//! keys jump the proxy queue, and the render pipeline cache starts compiles in queue order under
//! its concurrency cap, so they are the first to compile behind the loading screen. The loading
//! screen's pipelines gate and a level autopath (`OPENHL_AUTOPATH_WAIT_PIPELINES=1`) also wait
//! for this module's own backlog ([`backlog`]: queued keys, live probes, announced parts), not
//! only for pipelines Bevy already knows about. `OPENHL_WARMUP_SLOW_FIRST=0` keeps FIFO order.
//!
//! **Avatar (skinned) pipelines (perf hitch pass, 2026-10-30, scratch/notes/perf-hitch-protocol.md).**
//! The proxies above skip skinned meshes, so an NPC's pipeline variants (`AvatarMaterial`, SKINNED,
//! alpha blend for hair, opaque + normal map for the body, each with and without
//! `HAS_PREVIOUS_SKIN`) compiled the first time such an NPC was in view: 8 s each on the owner's RC55b
//! session, two at a time, while playing. Now every new (avatar material key, vertex layout) seen on a
//! piece gets a proxy too: a one-triangle mesh with the piece's exact attribute set (joints included)
//! and a one-joint `SkinnedMesh`, under a texture-less copy of the material, so the variant is the
//! same one the piece will draw with. The keys are kept in `<home>/cache/gpu/warm_avatar_keys.txt`
//! and replayed at the next launch, when the loading screen's pipelines gate still covers the
//! compiles (the gate waits for [`backlog`]). `OPENHL_WARMUP_AVATAR=0` turns both halves off.
//!
//! **Ghosts and a key manifest for every family (warmup2, 2026-10-31, scratch/notes/warmup2-protocol.md).**
//! The courtyard storm's 43 fps outlier was content arriving mid-window: the fencing ghosts' looks
//! (`net::npcs::GhostMaterial`, skinned, alpha blend: never proxied) and layers / surfaces / standard
//! variants first seen there compiled in play, two at a time, 2-16 s each on a cold driver cache.
//! Now ghost pieces get synthetic skinned proxies like avatar pieces, the key carries the extension's
//! own pipeline key (layers: wind / foliage / imposter / main-pass depth write; surfaces: projected /
//! river), which deduplicated distinct variants before, and every key any family drew (standard, wind,
//! surface, layers, avatar, ghost) goes into `<home>/cache/gpu/warm_keys.txt` (most recent session
//! first, at most [`KEYS_MAX`]): the manifest replayed at the next launch behind the loading screen,
//! each key on a synthetic one-triangle mesh with its exact attribute set under a material rebuilt
//! from the key ([`material_from_key`] + the extension rebuilt from its bits). A key whose rebuilt
//! material would not reproduce it is skipped. `OPENHL_WARMUP2=0` = the perf-hitch-pass behaviour
//! (avatar keys only, no ghosts, no extension bits).

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use bevy::{
    asset::{RenderAssetUsages, prelude::AssetChanged},
    camera::{primitives::MeshAabb, visibility::{NoFrustumCulling, VisibilityRange}},
    light::NotShadowCaster,
    mesh::{
        Indices, MeshVertexAttribute, PrimitiveTopology, UvChannel, VertexAttributeValues,
        skinning::{SkinnedMesh, SkinnedMeshInverseBindposes},
    },
    pbr::{ExtendedMaterial, MaterialExtension, ParallaxMappingMethod, StandardMaterialKey},
    prelude::*,
    render::render_resource::Face,
};

use crate::appearance::material::{AvatarExt, AvatarMaterial};
use crate::hlmaterial::layers::{LayersExt, LayersMaterial, LayersParams};
use crate::hlmaterial::surfaces::{SurfaceExt, SurfaceMaterial, SurfaceParams};
use crate::net::npcs::{GhostExt, GhostMaterial, GhostParams};
use crate::objects::wind::{WindExt, WindMaterial, WindParams};

/// Proxies spawned per frame at most.
const PER_FRAME: usize = 96;
/// Frames a proxy lives (pipelines compile asynchronously over a few frames).
const PROXY_FRAMES: u32 = 90;
/// Largest world size of a proxy (m), whatever its mesh's size and pivot offset.
const PROXY_SIZE_M: f32 = 1.0e-3;
/// How far behind the camera the proxies sit (m): outside every view, never on screen.
const PROXY_BEHIND_M: f32 = 0.5;

/// The proxy scale for a mesh: its farthest vertex from its own origin ends up within
/// [`PROXY_SIZE_M`] (an origin far from the geometry would otherwise reach into view).
fn proxy_scale(mesh: &Mesh) -> f32 {
    let reach = mesh.compute_aabb().map_or(1.0, |b| Vec3::from(b.center).length() + Vec3::from(b.half_extents).length());
    (PROXY_SIZE_M / reach.max(1.0e-6)).min(PROXY_SIZE_M)
}

/// A proxy's transform: just behind the camera at `scale`.
fn proxy_transform(cam: &GlobalTransform, scale: f32) -> Transform {
    Transform::from_translation(cam.translation() - cam.forward() * PROXY_BEHIND_M).with_scale(Vec3::splat(scale))
}

pub struct PipelineWarmupPlugin;

impl Plugin for PipelineWarmupPlugin {
    fn build(&self, app: &mut App) {
        if bevy::render::render_resource::openhl_pipelines::log_enabled() {
            info!("render: pipeline log on (OPENHL_PIPELINE_LOG=1): every compile, view key change and pipeline source is logged");
            app.add_systems(Last, log_pipeline_sources);
        }
        if std::env::var("OPENHL_PIPELINE_WARMUP").is_ok_and(|v| v == "0") {
            info!("render: pipeline warm-up off (OPENHL_PIPELINE_WARMUP=0)");
            return;
        }
        let mut w = Warmup::default();
        if warmup2_enabled() {
            // The manifest of every family's keys, plus the perf hitch pass's avatar file (migration).
            if let (Some(path), Some(legacy)) = (manifest_path(), keys_path()) {
                let mut keys = load_keys(&path, KEYS_MAX);
                for k in load_keys(&legacy, AVATAR_KEYS_MAX) {
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
                if !keys.is_empty() {
                    info!("warmup: {} pipeline keys to replay from {} (OPENHL_WARMUP2): {}", keys.len(), path.display(), kind_counts(&keys));
                }
                keys.retain(|k| avatar_warm_enabled() || k.kind != Kind::Avatar);
                w.replay = keys;
                w.keys_file = Some(path);
            }
        } else if avatar_warm_enabled() {
            if let Some(path) = keys_path() {
                w.replay = load_keys(&path, AVATAR_KEYS_MAX);
                if !w.replay.is_empty() {
                    info!("warmup: {} avatar pipeline keys to replay from {} (OPENHL_WARMUP_AVATAR)", w.replay.len(), path.display());
                }
                w.keys_file = Some(path);
            }
        } else {
            info!("render: avatar pipeline warm-up off (OPENHL_WARMUP_AVATAR=0)");
        }
        app.insert_resource(w).add_systems(PostUpdate, (probe_tier_parts, collect, spawn_proxies).chain().before(bevy::transform::TransformSystems::Propagate));
        if menu_warm_enabled() {
            app.add_systems(PostUpdate, menu_warm_camera.after(spawn_proxies).before(bevy::transform::TransformSystems::Propagate));
        } else {
            info!("render: menu pipeline warm-up off (OPENHL_MENU_WARMUP=0): replayed keys compile after Play");
        }
        if tier_prewarm_enabled() {
            app.init_resource::<TierPartFeed>();
        } else {
            info!("render: tier pipeline pre-warm off (OPENHL_TIER_PREWARM=0)");
        }
    }
}

/// `OPENHL_TIER_PREWARM=0`: no probes from tier loads (pipelines compile when parts get their
/// material, as before RC35).
fn tier_prewarm_enabled() -> bool {
    !std::env::var("OPENHL_TIER_PREWARM").is_ok_and(|v| v == "0")
}

/// Warm-up work not yet handed to Bevy: queued proxy keys + live probes + announced parts
/// (waiting for their mesh, or not yet drained). Updated every frame by [`probe_tier_parts`].
static BACKLOG: AtomicUsize = AtomicUsize::new(0);

/// See [`BACKLOG`]; the loading screen's pipelines gate waits for it to reach 0.
pub fn backlog() -> usize {
    BACKLOG.load(Ordering::Relaxed)
}

/// `OPENHL_WARMUP_SLOW_FIRST=0`: keys keep FIFO order (RC35).
fn slow_first_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WARMUP_SLOW_FIRST").is_ok_and(|v| v == "0"))
}

/// The keys whose pipelines are the slow ones on a cold driver cache (15–22 s each): blended
/// layers / surfaces materials (alpha 2 Blend, 3 Premultiplied, 5 Add, 6 Multiply), and the skinned
/// avatar variants (8 s each on the owner's RC55b session).
fn slow_key(k: &WarmKey) -> bool {
    (matches!(k.kind, Kind::Layers | Kind::Surface) && matches!(k.alpha, 2 | 3 | 5 | 6)) || matches!(k.kind, Kind::Avatar | Kind::Ghost)
}

/// `OPENHL_WARMUP2=0`: the perf hitch pass's warm-up (avatar key file only, no ghost proxies, no
/// extension key bits); see the module doc.
fn warmup2_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WARMUP2").is_ok_and(|v| v.trim() == "0"))
}

/// Keys kept in the manifest at most (this session's first, then earlier sessions').
const KEYS_MAX: usize = 1024;

/// The key manifest (warmup2), next to the driver pipeline cache.
fn manifest_path() -> Option<std::path::PathBuf> {
    shared::paths::openhl_path("cache").map(|d| d.join("gpu").join("warm_keys.txt"))
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Standard => "standard",
        Kind::Wind => "wind",
        Kind::Surface => "surface",
        Kind::Layers => "layers",
        Kind::Avatar => "avatar",
        Kind::Ghost => "ghost",
        Kind::SkinnedStandard => "skinned",
    }
}

fn kind_from_name(s: &str) -> Option<Kind> {
    Some(match s {
        "standard" => Kind::Standard,
        "wind" => Kind::Wind,
        "surface" => Kind::Surface,
        "layers" => Kind::Layers,
        "avatar" => Kind::Avatar,
        "ghost" => Kind::Ghost,
        "skinned" => Kind::SkinnedStandard,
        _ => return None,
    })
}

/// "standard 12, layers 30, ..." for the log.
fn kind_counts(keys: &[WarmKey]) -> String {
    let mut n: Vec<(Kind, usize)> = Vec::new();
    for k in keys {
        match n.iter_mut().find(|(kind, _)| *kind == k.kind) {
            Some(e) => e.1 += 1,
            None => n.push((k.kind, 1)),
        }
    }
    n.iter().map(|(k, c)| format!("{} {c}", kind_name(*k))).collect::<Vec<_>>().join(", ")
}

/// The layers extension's pipeline key as bits (`hlmaterial::layers::LayersKey`): 1 wind, 2 foliage,
/// 4 imposter, 8 main-pass depth write.
fn layers_ext_bits(p: &LayersParams) -> u32 {
    use crate::hlmaterial::layers::{F_IMPOSTER, F_WIND, MODE_FOLIAGE, main_cutout_differs};
    let foliage = p.mode == MODE_FOLIAGE;
    (p.flags & F_WIND != 0) as u32 | (foliage as u32) << 1 | ((foliage && p.flags & F_IMPOSTER != 0) as u32) << 2 | (main_cutout_differs(p) as u32) << 3
}

/// Parameters whose [`layers_ext_bits`] are `bits` (the rest of the uniform doesn't reach the pipeline).
fn layers_params_from_bits(bits: u32) -> LayersParams {
    use crate::hlmaterial::layers::{F_IMPOSTER, F_WIND, MODE_FOLIAGE, MODE_PROP};
    let mut p = LayersParams::default();
    if bits & 1 != 0 {
        p.flags |= F_WIND;
    }
    if bits & 2 != 0 {
        p.mode = MODE_FOLIAGE;
        if bits & 4 != 0 {
            p.flags |= F_IMPOSTER;
        }
    } else if bits & 8 != 0 {
        // MM_Prop with MaskOnDiffuse < 1: the main pass's cut-out differs from the prepass's.
        p.mode = MODE_PROP;
        p.v[0].z = 0.5;
    }
    p
}

/// The surfaces extension's pipeline key as bits (`hlmaterial::surfaces::SurfaceKey`): 1 projected, 2 river.
fn surface_ext_bits(p: &SurfaceParams) -> u32 {
    use crate::hlmaterial::surfaces::{F_PROJECTED, is_river};
    let projected = p.flags & F_PROJECTED != 0;
    projected as u32 | ((!projected && is_river(p)) as u32) << 1
}

fn surface_params_from_bits(bits: u32) -> SurfaceParams {
    use crate::hlmaterial::surfaces::{F_PROJECTED, F_RIVER, MODE_WATER};
    let mut p = SurfaceParams::default();
    if bits & 1 != 0 {
        p.flags |= F_PROJECTED;
    } else if bits & 2 != 0 {
        p.mode = MODE_WATER;
        p.flags |= F_RIVER;
    }
    p
}

/// `OPENHL_WARMUP_AVATAR=0`: no avatar (skinned) proxies and no key file (pipelines compile when an
/// NPC piece is first in view, as before the perf hitch pass).
fn avatar_warm_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WARMUP_AVATAR").is_ok_and(|v| v.trim() == "0"))
}

/// Avatar keys kept at most (the file is rewritten with this session's keys first).
const AVATAR_KEYS_MAX: usize = 64;
/// Seconds between rewrites of the key file while new avatar keys keep arriving.
const AVATAR_KEYS_SAVE_S: f32 = 10.0;

/// The avatar key file, next to the driver pipeline cache (`render/adapter.rs`).
fn keys_path() -> Option<std::path::PathBuf> {
    shared::paths::openhl_path("cache").map(|d| d.join("gpu").join("warm_avatar_keys.txt"))
}

fn load_keys(path: &std::path::Path, max: usize) -> Vec<WarmKey> {
    std::fs::read_to_string(path).map(|s| s.lines().filter_map(key_from_line).take(max).collect()).unwrap_or_default()
}

fn save_keys(path: &std::path::Path, keys: impl Iterator<Item = WarmKey>, max: usize) {
    let body: String = keys.take(max).map(|k| key_to_line(&k) + "\n").collect();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(path, body) {
        debug!("warmup: avatar key file {}: {e}", path.display());
    }
}

/// Vertex attributes a synthetic proxy can carry (everything an HL character piece or world part has).
const SYNTHETIC_ATTRIBUTES: [MeshVertexAttribute; 9] = [
    Mesh::ATTRIBUTE_POSITION,
    Mesh::ATTRIBUTE_NORMAL,
    Mesh::ATTRIBUTE_UV_0,
    Mesh::ATTRIBUTE_UV_1,
    Mesh::ATTRIBUTE_TANGENT,
    Mesh::ATTRIBUTE_COLOR,
    Mesh::ATTRIBUTE_JOINT_INDEX,
    Mesh::ATTRIBUTE_JOINT_WEIGHT,
    crate::hlmaterial::layers::ATTRIBUTE_HL_VC,
];

fn attribute_by_name(name: &str) -> Option<&'static str> {
    SYNTHETIC_ATTRIBUTES.iter().find(|a| a.name == name).map(|a| a.name)
}

/// One line per key: `kind<TAB>material bits<TAB>alpha<TAB>cull<TAB>depth bias<TAB>attributes,<TAB>topology<TAB>index<TAB>ranged<TAB>shadow<TAB>extension bits`
/// (the perf hitch pass's avatar lines have no extension field: 0).
fn key_to_line(k: &WarmKey) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        kind_name(k.kind),
        k.material,
        k.alpha,
        k.cull,
        k.depth_bias,
        k.attributes.join(","),
        k.topology,
        k.index,
        k.ranged as u8,
        k.shadow as u8,
        k.ext
    )
}

fn key_from_line(line: &str) -> Option<WarmKey> {
    let f: Vec<&str> = line.trim().split('\t').collect();
    if !(f.len() == 10 || f.len() == 11) {
        return None;
    }
    let kind = kind_from_name(f[0])?;
    if f.len() == 10 && kind != Kind::Avatar {
        return None;
    }
    let mut attributes: Vec<&'static str> = f[5].split(',').filter(|s| !s.is_empty()).map(attribute_by_name).collect::<Option<_>>()?;
    attributes.sort_unstable();
    if !attributes.contains(&Mesh::ATTRIBUTE_POSITION.name) {
        return None;
    }
    Some(WarmKey {
        kind,
        material: f[1].parse().ok()?,
        alpha: f[2].parse().ok().filter(|a| *a <= 6)?,
        cull: f[3].parse().ok().filter(|c| *c <= 2)?,
        depth_bias: f[4].parse().ok()?,
        attributes,
        topology: f[6].parse().ok().filter(|t| *t <= 4)?,
        index: f[7].parse().ok().filter(|i| *i <= 2)?,
        ranged: f[8] == "1",
        shadow: f[9] == "1",
        ext: f.get(10).map_or(Some(0), |e| e.parse().ok())?,
    })
}

/// A one-triangle mesh with exactly the key's attributes (and index format): the same vertex
/// layout as the piece, so the pipeline it specialises is the piece's.
fn synthetic_mesh(k: &WarmKey) -> Mesh {
    let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD | RenderAssetUsages::MAIN_WORLD);
    for a in &k.attributes {
        let a = *a;
        if a == Mesh::ATTRIBUTE_POSITION.name {
            m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        } else if a == Mesh::ATTRIBUTE_NORMAL.name {
            m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 0.0, 1.0]; 3]);
        } else if a == Mesh::ATTRIBUTE_UV_0.name {
            m.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0f32, 0.0]; 3]);
        } else if a == Mesh::ATTRIBUTE_UV_1.name {
            m.insert_attribute(Mesh::ATTRIBUTE_UV_1, vec![[0.0f32, 0.0]; 3]);
        } else if a == Mesh::ATTRIBUTE_TANGENT.name {
            m.insert_attribute(Mesh::ATTRIBUTE_TANGENT, vec![[1.0f32, 0.0, 0.0, 1.0]; 3]);
        } else if a == Mesh::ATTRIBUTE_COLOR.name {
            m.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0f32; 4]; 3]);
        } else if a == Mesh::ATTRIBUTE_JOINT_INDEX.name {
            m.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[0u16; 4]; 3]));
        } else if a == Mesh::ATTRIBUTE_JOINT_WEIGHT.name {
            m.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, vec![[1.0f32, 0.0, 0.0, 0.0]; 3]);
        } else if a == crate::hlmaterial::layers::ATTRIBUTE_HL_VC.name {
            m.insert_attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC, VertexAttributeValues::Unorm8x4(vec![[255u8; 4]; 3]));
        }
    }
    match k.index {
        1 => m.insert_indices(Indices::U16(vec![0, 1, 2])),
        2 => m.insert_indices(Indices::U32(vec![0, 1, 2])),
        _ => {}
    }
    m
}

fn is_skinned_key(k: &WarmKey) -> bool {
    k.attributes.contains(&Mesh::ATTRIBUTE_JOINT_INDEX.name) && k.attributes.contains(&Mesh::ATTRIBUTE_JOINT_WEIGHT.name)
}

/// A texture-less `StandardMaterial` whose pipeline key is the persisted one (the un-gated
/// `StandardMaterialKey` bits; the texture-feature UV bits Bevy builds without are left clear).
fn material_from_key(k: &WarmKey) -> StandardMaterial {
    use StandardMaterialKey as K;
    let bits = K::from_bits_retain(k.material);
    let d = || Some(Handle::<Image>::default());
    let mut m = StandardMaterial {
        alpha_mode: match k.alpha {
            0 => AlphaMode::Opaque,
            1 => AlphaMode::Mask(0.5),
            2 => AlphaMode::Blend,
            3 => AlphaMode::Premultiplied,
            4 => AlphaMode::AlphaToCoverage,
            5 => AlphaMode::Add,
            _ => AlphaMode::Multiply,
        },
        cull_mode: match k.cull {
            0 => None,
            1 => Some(Face::Front),
            _ => Some(Face::Back),
        },
        depth_bias: k.depth_bias as f32,
        ..default()
    };
    if bits.contains(K::NORMAL_MAP) {
        m.normal_map_texture = d();
    }
    if bits.contains(K::RELIEF_MAPPING) {
        m.depth_map = d();
        m.parallax_mapping_method = ParallaxMappingMethod::Relief { max_steps: 5 };
    }
    if bits.contains(K::DIFFUSE_TRANSMISSION) {
        m.diffuse_transmission = 1.0;
    }
    if bits.contains(K::SPECULAR_TRANSMISSION) {
        m.specular_transmission = 1.0;
    }
    if bits.contains(K::CLEARCOAT) {
        m.clearcoat = 1.0;
    }
    if bits.contains(K::ANISOTROPY) {
        m.anisotropy_strength = 1.0;
    }
    if bits.contains(K::BASE_COLOR_UV) {
        m.base_color_channel = UvChannel::Uv1;
    }
    if bits.contains(K::EMISSIVE_UV) {
        m.emissive_channel = UvChannel::Uv1;
    }
    if bits.contains(K::METALLIC_ROUGHNESS_UV) {
        m.metallic_roughness_channel = UvChannel::Uv1;
    }
    if bits.contains(K::OCCLUSION_UV) {
        m.occlusion_channel = UvChannel::Uv1;
    }
    if bits.contains(K::NORMAL_MAP_UV) {
        m.normal_map_channel = UvChannel::Uv1;
    }
    m
}

/// A replayed key's material: the base rebuilt from the key, the extension from its bits. `None`
/// when the rebuilt base would not reproduce the key's bits (a bit [`material_from_key`] can't set).
fn replay_material(k: &WarmKey) -> Option<StandardMaterial> {
    let m = material_from_key(k);
    (StandardMaterialKey::from(&m).bits() == k.material).then_some(m)
}

/// Queues a key's proxy: slow keys at the front (see the module doc), the rest at the back.
fn enqueue(w: &mut Warmup, p: Pending) {
    if slow_first_enabled() && slow_key(&p.key) {
        w.queue.push_front(p);
        w.slow_keys += 1;
    } else {
        w.queue.push_back(p);
    }
}

/// Probes spawned per frame at most.
const PROBES_PER_FRAME: usize = 64;
/// Probes alive at once at most (each is one hidden entity until its material settles).
const MAX_PROBES: usize = 512;
/// Announced parts examined per frame (most wait for their mesh or are duplicates).
const FEED_PER_FRAME: usize = 1024;
/// How long an announced part may wait for its mesh to load (s) before it is dropped.
const FEED_WAIT_S: f32 = 60.0;
/// Frames after `HlApplied` before a probe's material counts as final: the wind and surfaces
/// swaps (Update), then the layers swap / wind take-over (PostUpdate), each a command flush.
const PROBE_SETTLE_FRAMES: u32 = 4;
/// A probe whose material never applies is dropped after this many frames (hlmaterial waits up
/// to `READY_GRACE_S` = 5 s for a material's textures to be known).
const PROBE_MAX_FRAMES: u32 = 900;

/// One tier part announced at load (see [`TierPartFeed::note_part`]).
struct Feed {
    mesh: Handle<Mesh>,
    material: String,
    range: Option<VisibilityRange>,
    shadow: bool,
    tf: Transform,
}

#[derive(Default)]
struct FeedState {
    items: Vec<Feed>,
    /// (material, mesh, ranged, shadow) hashes already announced.
    seen: HashSet<u64>,
}

/// The tier parts announced for pre-warm, per World: inserted by the plugin when tier pre-warm is
/// on (absent headless, in the viewer, with warm-up off, so nothing grows unread). rc90: was a
/// process-wide list behind a global switch, so parallel tests' tiers fed (and drained) each
/// other's announcements (`announced_part_becomes_a_probe_then_a_key` flaked).
#[derive(Resource, Default)]
pub struct TierPartFeed(Mutex<FeedState>);

impl TierPartFeed {
    /// A tier part was set up (spawned now, spawned parked, or held by a stream cell): its
    /// pipeline combination is warmed while the tier loads, before the part can come into range.
    /// Cheap per call (one hash, one lock); duplicates of a (material, mesh, ranged, shadow) are
    /// dropped here.
    pub fn note_part(&self, mesh: &Handle<Mesh>, material: &str, range: Option<&VisibilityRange>, shadow: bool, tf: Transform) {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (material, mesh.id(), range.is_some(), shadow).hash(&mut h);
        let Ok(mut f) = self.0.lock() else { return };
        if f.seen.insert(h.finish()) {
            f.items.push(Feed { mesh: mesh.clone(), material: material.to_owned(), range: range.cloned(), shadow, tf });
        }
    }

    fn take(&self) -> Vec<Feed> {
        self.0.lock().map(|mut f| std::mem::take(&mut f.items)).unwrap_or_default()
    }

    fn waiting(&self) -> usize {
        self.0.lock().map_or(0, |f| f.items.len())
    }
}

/// A hidden entity that takes a tier part's material through the normal path; see the module doc.
#[derive(Component)]
pub struct WarmProbe {
    age: u32,
    applied: u32,
}

/// Skinned / morphed / main-world-less meshes can't be proxied (see [`collect`]).
fn proxyable(me: &Mesh) -> bool {
    // A RENDER_WORLD-only mesh has had its data extracted: reading its attributes panics
    // (UI agent, tester run ui-1). Such meshes can't be cloned into a proxy anyway.
    me.asset_usage.contains(bevy::asset::RenderAssetUsages::MAIN_WORLD)
        && !me.contains_attribute(Mesh::ATTRIBUTE_JOINT_INDEX)
        && !me.contains_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT)
        && !me.has_morph_targets()
}

/// The probe dedup key: what can change the pipeline before the material is known.
fn probe_key(material: &str, me: &Mesh, ranged: bool, shadow: bool) -> u64 {
    let mut attributes: Vec<&'static str> = me.attributes().map(|(a, _)| a.name).collect();
    attributes.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (material, attributes, me.primitive_topology(), me.indices().map(|i| matches!(i, Indices::U32(_))), ranged, shadow).hash(&mut h);
    h.finish()
}

type ProbeQuery<'a> = (
    Entity,
    &'a mut WarmProbe,
    Has<crate::hlmaterial::HlApplied>,
    Option<&'a Mesh3d>,
    Option<&'a MeshMaterial3d<StandardMaterial>>,
    Option<&'a MeshMaterial3d<WindMaterial>>,
    Option<&'a MeshMaterial3d<SurfaceMaterial>>,
    Option<&'a MeshMaterial3d<LayersMaterial>>,
    Has<VisibilityRange>,
    Has<NotShadowCaster>,
);

/// Turns announced tier parts into probes (budgeted), and settled probes into warm-up keys.
#[allow(clippy::too_many_arguments)]
fn probe_tier_parts(
    mut commands: Commands,
    mut w: ResMut<Warmup>,
    meshes: Res<Assets<Mesh>>,
    std_mats: Res<Assets<StandardMaterial>>,
    wind_mats: Option<Res<Assets<WindMaterial>>>,
    surf_mats: Option<Res<Assets<SurfaceMaterial>>>,
    layer_mats: Option<Res<Assets<LayersMaterial>>>,
    mut probes: Query<ProbeQuery>,
    (time, feed): (Res<Time<Real>>, Option<Res<TierPartFeed>>),
    mesh_mem: Option<Res<crate::meshmem::MeshMem>>,
) {
    // A world mesh released after its upload (`meshmem`) is keyed by the layout kept of it; the
    // proxy draws the mesh itself, scaled by its bounds (which a released mesh keeps).
    let layout = |h: &Handle<Mesh>| crate::meshmem::layout(&meshes, mesh_mem.as_deref(), h.id()).filter(|me| proxyable(me));
    let scale = |h: &Handle<Mesh>| meshes.get(h).map_or(PROXY_SIZE_M, proxy_scale);
    let w = &mut *w;
    let now = time.elapsed_secs();
    // Settled probes: their final material's key joins the proxy queue; then they go.
    let mut live = 0usize;
    for (e, mut p, applied, mesh, sm, wm, fm, lm, ranged, no_shadow) in &mut probes {
        p.age += 1;
        if applied {
            p.applied += 1;
        }
        if p.applied < PROBE_SETTLE_FRAMES {
            if p.age > PROBE_MAX_FRAMES {
                commands.entity(e).try_despawn();
            } else {
                live += 1;
            }
            continue;
        }
        commands.entity(e).try_despawn();
        let Some(mesh) = mesh else { continue };
        let Some(me) = layout(&mesh.0) else { continue };
        let shadow = !no_shadow;
        let found = if let Some(m) = lm.and_then(|m| layer_mats.as_ref()?.get(&m.0).map(|x| (ext_base(x), MaterialRef::Layers(m.0.clone())))) {
            Some((Kind::Layers, m))
        } else if let Some(m) = fm.and_then(|m| surf_mats.as_ref()?.get(&m.0).map(|x| (ext_base(x), MaterialRef::Surface(m.0.clone())))) {
            Some((Kind::Surface, m))
        } else if let Some(m) = wm.and_then(|m| wind_mats.as_ref()?.get(&m.0).map(|x| (ext_base(x), MaterialRef::Wind(m.0.clone())))) {
            Some((Kind::Wind, m))
        } else {
            sm.and_then(|m| std_mats.get(&m.0).map(|x| (Kind::Standard, (x, MaterialRef::Standard(m.0.clone())))))
        };
        let Some((kind, (base, material))) = found else { continue };
        let mut key = base_key(kind, base, me, ranged, shadow);
        if warmup2_enabled() {
            key.ext = match &material {
                MaterialRef::Layers(h) => layer_mats.as_ref().and_then(|a| a.get(h)).map_or(0, |m| layers_ext_bits(&m.extension.p)),
                MaterialRef::Surface(h) => surf_mats.as_ref().and_then(|a| a.get(h)).map_or(0, |m| surface_ext_bits(&m.extension.p)),
                _ => 0,
            };
        }
        if w.seen.insert(key.clone()) {
            w.record(&key);
            enqueue(w, Pending { key, mesh: mesh.0.clone(), material, scale: scale(&mesh.0) });
            w.from_probes += 1;
        }
    }
    // New announcements.
    if let Some(feed) = feed.as_deref() {
        w.feed.extend(feed.take().into_iter().map(|i| (i, now)));
    }
    let mut spawned = 0usize;
    for _ in 0..FEED_PER_FRAME.min(w.feed.len()) {
        if spawned >= PROBES_PER_FRAME || live >= MAX_PROBES {
            break;
        }
        let Some((f, since)) = w.feed.pop_front() else { break };
        if meshes.get(&f.mesh).is_none() {
            // Still loading: back of the line (dropped once it has waited too long).
            if now - since < FEED_WAIT_S {
                w.feed.push_back((f, since));
            }
            continue;
        }
        let Some(me) = layout(&f.mesh) else { continue };
        if !w.probed.insert(probe_key(&f.material, me, f.range.is_some(), f.shadow)) {
            continue;
        }
        let mut e = commands.spawn((
            WarmProbe { age: 0, applied: 0 },
            Mesh3d(f.mesh),
            bevy::gltf::GltfMaterialName(f.material),
            f.tf,
            Visibility::Hidden,
            Name::new("pipeline warm-up probe"),
        ));
        if let Some(r) = f.range {
            e.insert(r);
        }
        if !f.shadow {
            e.insert(NotShadowCaster);
        }
        spawned += 1;
        live += 1;
        w.probes += 1;
    }
    let announced = feed.as_deref().map_or(0, TierPartFeed::waiting);
    BACKLOG.store(w.queue.len() + live + w.feed.len() + announced, Ordering::Relaxed);
    if now - w.logged_at > 10.0 && w.logged != (w.spawned, w.probes) {
        w.logged_at = now;
        w.logged = (w.spawned, w.probes);
        info!(
            "warmup: {} proxies spawned ({} keys from {} tier pre-warm probes; {} slow blended keys queued first; {} probes live, {} announced parts waiting; {} replayed keys not rebuildable)",
            w.spawned,
            w.from_probes,
            w.probes,
            w.slow_keys,
            live,
            w.feed.len(),
            w.unreplayable
        );
    }
}

/// `OPENHL_PIPELINE_LOG=1` (warmup2): names the entity each new pipeline was first specialized for
/// (the vendored bevy_pbr `openhl_pipeline_sources`, noted on the render world): its material
/// component(s), HL material name, own name and owner, and whether it is a warm-up proxy / probe.
/// The line joins the vendored `pipeline: compiled #<id>` line by id (scratch/warmup2/tools).
fn log_pipeline_sources(world: &World) {
    let sources = bevy::pbr::openhl_pipeline_sources::drain();
    for s in sources {
        let Ok(e) = world.get_entity(s.entity) else {
            info!("pipeline source: #{} {} {} | entity {} gone | key {}", s.pipeline, s.pass, s.view, s.entity, s.mesh_key);
            continue;
        };
        let materials: Vec<String> = world
            .inspect_entity(s.entity)
            .map(|it| {
                it.filter(|c| c.name().to_string().contains("MeshMaterial3d"))
                    .map(|c| {
                        let n = c.name().to_string();
                        // `MeshMaterial3d<ExtendedMaterial<StandardMaterial, LayersExt>>` -> `LayersExt`.
                        n.rsplit(['<', ',', ' ']).find(|p| !p.is_empty()).unwrap_or(&n).trim_end_matches('>').rsplit("::").next().unwrap_or("").to_string()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let role = if e.contains::<WarmProxy>() {
            "warm-up proxy"
        } else if e.contains::<WarmProbe>() {
            "warm-up probe"
        } else {
            "entity"
        };
        let name = e.get::<Name>().map_or(String::new(), |n| n.as_str().to_string());
        let hl = e.get::<bevy::gltf::GltfMaterialName>().map_or(String::new(), |n| n.0.clone());
        let owner = e.get::<ChildOf>().and_then(|c| world.get::<Name>(c.parent())).map_or(String::new(), |n| n.as_str().to_string());
        let skinned = e.contains::<bevy::mesh::skinning::SkinnedMesh>();
        info!(
            "pipeline source: #{} {} {} | {role} {} material {} hl \"{hl}\" name \"{name}\" owner \"{owner}\"{} | key {}",
            s.pipeline,
            s.pass,
            s.view,
            s.entity,
            if materials.is_empty() { "-".to_string() } else { materials.join("+") },
            if skinned { " skinned" } else { "" },
            s.mesh_key
        );
    }
}

/// Marks a warm-up proxy: frames left and its scale.
#[derive(Component)]
pub struct WarmProxy(u32, f32);

impl WarmProxy {
    /// A proxy another plugin spawns for its own material type (spell VFX: one per spell
    /// material, `spellvfx::render::prewarm`): kept in front of the camera and retired after
    /// [`PROXY_FRAMES`] like the ones spawned here.
    pub fn external() -> Self {
        WarmProxy(PROXY_FRAMES, PROXY_SIZE_M)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Standard,
    Wind,
    Surface,
    /// WP-A's layered environment masters (`hlmaterial::layers`).
    Layers,
    /// Character pieces (`appearance::material::AvatarMaterial`, usually skinned): proxied by a
    /// synthetic one-triangle mesh with the piece's layout, and persisted across sessions.
    Avatar,
    /// Ghost pieces (`net::npcs::GhostMaterial`, skinned, alpha blend): like `Avatar` (warmup2).
    Ghost,
    /// Skinned meshes under a plain `StandardMaterial` (creatures, props with a skeleton: Hogsmeade's
    /// cats and owls, the field-guide parchment, glasses): like `Avatar` (warmup2).
    SkinnedStandard,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct WarmKey {
    kind: Kind,
    material: u64,
    alpha: u8,
    cull: u8,
    depth_bias: i32,
    attributes: Vec<&'static str>,
    topology: u8,
    index: u8,
    ranged: bool,
    shadow: bool,
    /// The extension's own pipeline key ([`layers_ext_bits`], [`surface_ext_bits`]; 0 otherwise).
    ext: u32,
}

struct Pending {
    key: WarmKey,
    mesh: Handle<Mesh>,
    material: MaterialRef,
    scale: f32,
}

#[derive(Clone)]
enum MaterialRef {
    Standard(Handle<StandardMaterial>),
    Wind(Handle<WindMaterial>),
    Surface(Handle<SurfaceMaterial>),
    Layers(Handle<LayersMaterial>),
    /// A live avatar material (its base is copied texture-less).
    Avatar(Handle<AvatarMaterial>),
    /// A replayed avatar key (no live material: the base is rebuilt from the key, [`material_from_key`]).
    AvatarKey,
    /// A live ghost material (warmup2; its base is copied texture-less).
    Ghost(Handle<GhostMaterial>),
    /// A replayed key of any kind (warmup2): material and extension rebuilt from the key.
    FromKey,
}

#[derive(Resource, Default)]
struct Warmup {
    seen: HashSet<WarmKey>,
    queue: VecDeque<Pending>,
    /// Texture-less copies of the materials, one per key.
    proxy_std: HashMap<WarmKey, Handle<StandardMaterial>>,
    spawned: usize,
    /// Avatar keys from the key file, queued on the first `collect` (see the module doc).
    replay: Vec<WarmKey>,
    replayed: bool,
    /// Synthetic one-triangle meshes by attribute set, and the one-joint inverse bind poses.
    synthetic: HashMap<Vec<&'static str>, Handle<Mesh>>,
    ibm: Option<Handle<SkinnedMeshInverseBindposes>>,
    /// The avatar key file (`None`: never written, e.g. tests and `OPENHL_WARMUP_AVATAR=0`).
    keys_file: Option<std::path::PathBuf>,
    /// New avatar keys since the last key-file write, and when that was.
    avatar_dirty: bool,
    avatar_saved_at: f32,
    /// Avatar keys in the order first seen this session (the file keeps this order). With warmup2,
    /// every kind's keys (the manifest).
    avatar_order: Vec<WarmKey>,
    /// Replayed keys whose rebuilt material would not reproduce them (skipped).
    unreplayable: usize,
    /// Tier pre-warm: announced parts (and when they were first drained), probe keys seen,
    /// probes spawned, keys they contributed, and the last log.
    feed: VecDeque<(Feed, f32)>,
    probed: HashSet<u64>,
    probes: usize,
    from_probes: usize,
    /// Keys queued at the front as slow ([`slow_key`]).
    slow_keys: usize,
    logged_at: f32,
    logged: (usize, usize),
}

impl Warmup {
    /// A key a real entity drew (warmup2): goes into the manifest. Avatar keys are recorded by
    /// `collect` itself (with or without warmup2).
    fn record(&mut self, key: &WarmKey) {
        if warmup2_enabled() && key.kind != Kind::Avatar {
            self.avatar_order.push(key.clone());
            self.avatar_dirty = true;
        }
    }
}

fn alpha_id(a: &AlphaMode) -> u8 {
    match a {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask(_) => 1,
        AlphaMode::Blend => 2,
        AlphaMode::Premultiplied => 3,
        AlphaMode::AlphaToCoverage => 4,
        AlphaMode::Add => 5,
        AlphaMode::Multiply => 6,
    }
}

fn base_key(kind: Kind, m: &StandardMaterial, mesh: &Mesh, ranged: bool, shadow: bool) -> WarmKey {
    let mut attributes: Vec<&'static str> = mesh.attributes().map(|(a, _)| a.name).collect();
    attributes.sort_unstable();
    WarmKey {
        kind,
        material: StandardMaterialKey::from(m).bits(),
        alpha: alpha_id(&m.alpha_mode),
        cull: match m.cull_mode {
            None => 0,
            Some(bevy::render::render_resource::Face::Front) => 1,
            Some(bevy::render::render_resource::Face::Back) => 2,
        },
        depth_bias: m.depth_bias as i32,
        attributes,
        topology: match mesh.primitive_topology() {
            PrimitiveTopology::TriangleList => 0,
            PrimitiveTopology::TriangleStrip => 1,
            PrimitiveTopology::LineList => 2,
            PrimitiveTopology::LineStrip => 3,
            PrimitiveTopology::PointList => 4,
        },
        index: match mesh.indices() {
            None => 0,
            Some(Indices::U16(_)) => 1,
            Some(Indices::U32(_)) => 2,
        },
        ranged,
        shadow,
        ext: 0,
    }
}

/// The material without its textures (each `Some` slot becomes Bevy's default image, which keeps the
/// pipeline key — e.g. `NORMAL_MAP` — identical).
fn textureless(m: &StandardMaterial) -> StandardMaterial {
    let mut p = m.clone();
    let d = || Some(Handle::<Image>::default());
    for t in [
        &mut p.base_color_texture,
        &mut p.emissive_texture,
        &mut p.metallic_roughness_texture,
        &mut p.normal_map_texture,
        &mut p.occlusion_texture,
        &mut p.depth_map,
    ] {
        if t.is_some() {
            *t = d();
        }
    }
    p
}

type StdQuery<'a> = (&'a Mesh3d, &'a MeshMaterial3d<StandardMaterial>, Has<VisibilityRange>, Has<NotShadowCaster>);
type WindQuery<'a> = (&'a Mesh3d, &'a MeshMaterial3d<WindMaterial>, Has<VisibilityRange>, Has<NotShadowCaster>);
type SurfQuery<'a> = (&'a Mesh3d, &'a MeshMaterial3d<SurfaceMaterial>, Has<VisibilityRange>, Has<NotShadowCaster>);
type LayersQuery<'a> = (&'a Mesh3d, &'a MeshMaterial3d<LayersMaterial>, Has<VisibilityRange>, Has<NotShadowCaster>);
/// Probes are read by [`probe_tier_parts`] once their material settled (here they would add the
/// intermediate StandardMaterial key a layers / surface / wind swap replaces a frame later).
type NewFilter<M> = (Or<(Added<MeshMaterial3d<M>>, Added<Mesh3d>)>, Without<WarmProxy>, Without<WarmProbe>);
type AvatarQuery<'a> = (&'a Mesh3d, &'a MeshMaterial3d<AvatarMaterial>, Has<VisibilityRange>, Has<NotShadowCaster>);
/// Avatar pieces: also whenever their material asset changes (`appearance::sync_base` mirrors the
/// textures in over a few frames, and the normal map's arrival changes the pipeline key).
type AvatarFilter = (Or<(Added<MeshMaterial3d<AvatarMaterial>>, AssetChanged<MeshMaterial3d<AvatarMaterial>>)>, Without<WarmProxy>, Without<WarmProbe>);
type GhostQuery<'a> = (&'a Mesh3d, &'a MeshMaterial3d<GhostMaterial>, Has<VisibilityRange>, Has<NotShadowCaster>);
/// Ghost pieces: when they take the ghost material (`net::npcs::ghost_materials` builds it whole;
/// the per-frame shimmer writes don't change its key).
type GhostFilter = (Added<MeshMaterial3d<GhostMaterial>>, Without<WarmProxy>, Without<WarmProbe>);

fn ext_base<E: MaterialExtension>(m: &ExtendedMaterial<StandardMaterial, E>) -> &StandardMaterial {
    &m.base
}

/// `OPENHL_MENU_WARMUP=0`: no warm camera under the launcher's menus (rc161: replayed keys and
/// tier probes compile only once the world camera is on, after Play).
fn menu_warm_enabled() -> bool {
    !std::env::var("OPENHL_MENU_WARMUP").is_ok_and(|v| v.trim() == "0")
}

/// rc162-mem (the second launch's ~119 s shader wait after Play, rc161-perf §1): under the
/// launcher's menus the world camera is off, so the proxies of the replayed key manifest and of the
/// tier probes had no camera to specialise in and every compile waited for the loading screen after
/// Play (two at a time: the cap is the vendored pipeline cache's `OPENHL_PIPELINE_CONCURRENCY`, read
/// once, so it cannot be raised for the menus alone). Now, while the launcher's menus are up and the
/// warm-up has work, a hidden 64x36 camera with the world camera's transform and the active tier's
/// whole preset (`super::TierWarmCamera`, the rc84 tier-switch camera: `apply_cameras` gives it the
/// same view key the world camera will have) is the active 3D camera the proxies follow, so the
/// pipelines compile in the background under the menus. It goes as soon as the launcher leaves its
/// menus (the world camera takes over) or the queue has been quiet for [`MENU_WARM_QUIET_S`].
#[derive(Component, Debug)]
struct MenuWarmCamera {
    started: f32,
    quiet_since: Option<f32>,
    compiled_at_start: u64,
}

/// The pipeline queue must stay empty this long before the menu warm camera goes.
const MENU_WARM_QUIET_S: f32 = 3.0;
/// The menu warm camera never runs longer than this (a stuck compile must not keep it for good).
const MENU_WARM_MAX_S: f32 = 600.0;
const MENU_WARM_PX: UVec2 = UVec2::new(64, 36);
/// Where the menu warm camera waits while the world's initial set loads (m above the world camera).
const MENU_WARM_SKY_M: f32 = 4000.0;

/// The menu warm camera's view. While the world's initial set loads it looks up from far above
/// the world camera: the proxies follow it and are never culled, so the replayed and probed keys
/// compile all the same, and no view walks, batches and shadows the tiers streaming in behind the
/// menus, nor grows grass around itself (the 1.0.8 laptop: 127 ms menu frames, 35 ms of them
/// batching, grass 52 ms; the load's budgets were per frame). Once the set is in it takes the
/// world camera's view, and what only the world's own entities specialise compiles from there.
fn menu_warm_view(world_cam: Transform, sky: bool) -> Transform {
    if sky { Transform::from_translation(world_cam.translation + Vec3::Y * MENU_WARM_SKY_M).looking_to(Vec3::Y, Vec3::Z) } else { world_cam }
}

/// `OPENHL_MENU_WARM_SKY=0`: the menu warm camera sits at the world camera throughout (1.0.8).
fn menu_warm_sky() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_MENU_WARM_SKY").is_ok_and(|v| v.trim() == "0"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuWarmStep {
    Idle,
    Spawn,
    Keep,
    Retire,
}

/// `in_menu`: the launcher shows its menus; `busy`: warm-up work or pipelines waiting; `cam`: the
/// warm camera's (age, quiet time) when it exists.
fn menu_warm_step(in_menu: bool, busy: bool, cam: Option<(f32, Option<f32>)>) -> MenuWarmStep {
    match cam {
        None if in_menu && busy => MenuWarmStep::Spawn,
        None => MenuWarmStep::Idle,
        Some(_) if !in_menu => MenuWarmStep::Retire,
        Some((age, _)) if age >= MENU_WARM_MAX_S => MenuWarmStep::Retire,
        Some((_, Some(q))) if q >= MENU_WARM_QUIET_S => MenuWarmStep::Retire,
        Some(_) => MenuWarmStep::Keep,
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn menu_warm_camera(
    mut commands: Commands,
    state: Option<Res<State<crate::launcher::GameState>>>,
    w: Res<Warmup>,
    settings: Option<Res<super::RenderSettings>>,
    time: Res<Time<Real>>,
    mut images: ResMut<Assets<Image>>,
    world_cams: Query<&GlobalTransform, (With<crate::camera::OrbitCam>, Without<MenuWarmCamera>)>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    mut cams: Query<(Entity, &mut MenuWarmCamera, &mut Transform)>,
    proxies: Query<(), With<WarmProxy>>,
    mut world_due: Local<bool>,
) {
    let Some(settings) = settings else { return };
    let in_menu = state.is_some_and(|s| *s.get() == crate::launcher::GameState::Launcher);
    let now = time.elapsed_secs();
    let waiting = bevy::render::render_resource::openhl_pipelines::WAITING.load(Ordering::Relaxed);
    let compiled = bevy::render::render_resource::openhl_pipelines::COMPILED.load(Ordering::Relaxed);
    let sky = stream.is_some_and(|s| !s.initial_ready) && menu_warm_sky();
    let at = world_cams.iter().next().map(GlobalTransform::compute_transform).map(|t| menu_warm_view(t, sky));
    let mut existing = cams.iter_mut().next();
    // The set that loaded under the sky view is owed one look from the world camera's place (the
    // camera comes back for it if its queue went quiet meanwhile).
    *world_due = sky || (*world_due && existing.is_none());
    let busy = *world_due && !sky || !w.queue.is_empty() || (!w.replayed && !w.replay.is_empty()) || !proxies.is_empty() || backlog() > 0 || waiting > 0;
    if let Some((_, c, tf)) = existing.as_mut() {
        if busy {
            c.quiet_since = None;
        } else if c.quiet_since.is_none() {
            c.quiet_since = Some(now);
        }
        if let Some(t) = at {
            **tf = t;
        }
    }
    let cam = existing.as_ref().map(|(_, c, _)| (now - c.started, c.quiet_since.map(|q| now - q)));
    match menu_warm_step(in_menu, busy, cam) {
        MenuWarmStep::Idle | MenuWarmStep::Keep => {}
        MenuWarmStep::Spawn => {
            let mut img = Image::new_target_texture(MENU_WARM_PX.x, MENU_WARM_PX.y, bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb, None);
            img.asset_usage = RenderAssetUsages::RENDER_WORLD;
            let handle = images.add(img);
            commands.spawn((
                Name::new("menu warm camera"),
                Camera3d::default(),
                Camera { order: -9, ..default() },
                bevy::camera::RenderTarget::Image(bevy::camera::ImageRenderTarget { handle, scale_factor: 1.0 }),
                at.unwrap_or_default(),
                super::TierWarmCamera(settings.quality),
                MenuWarmCamera { started: now, quiet_since: None, compiled_at_start: compiled },
            ));
            info!(
                "warmup: menu warm camera on ({} keys queued, {} pipelines waiting): pipelines compile under the menus (OPENHL_MENU_WARMUP=0 = after Play)",
                w.queue.len() + if w.replayed { 0 } else { w.replay.len() },
                waiting
            );
        }
        MenuWarmStep::Retire => {
            if let Some((e, c, _)) = existing {
                commands.entity(e).try_despawn();
                info!(
                    "warmup: menu warm camera off after {:.1} s ({}): {} pipelines compiled meanwhile, {} keys still queued",
                    now - c.started,
                    if in_menu { "queue quiet" } else { "the launcher left its menus" },
                    compiled.saturating_sub(c.compiled_at_start),
                    w.queue.len()
                );
            }
        }
    }
}

/// rc164-first: while the creator's loading cover is up, only character (`Kind::Avatar`) keys spawn proxies (they warm
/// the preview's own variants; the rest of the queue keeps its keys): on a fresh
/// install the tier pre-warm probes of the world loading behind the creator queued ~400 pipelines ahead of the preview
/// character's own (two compile at a time, 9-13 s each for a skinned variant on a cold driver cache), so the preview
/// stayed black and the cover held to its 90 s cap. The creator refreshes the hold every frame ([`hold_for_creator`]);
/// it lapses [`CREATOR_HOLD_MS`] after the last refresh. `OPENHL_CREATOR_FIRST=0`: no hold.
static CREATOR_HOLD_UNTIL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const CREATOR_HOLD_MS: u64 = 1000;

fn hold_clock_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// rc164-first: `OPENHL_CREATOR_FIRST=0`: the warm-up keeps spawning proxies under the creator's loading cover.
pub fn creator_first() -> bool {
    shared::social::env_on("OPENHL_CREATOR_FIRST")
}

/// rc164-first: hold new warm-up proxies for the next second (called every frame the creator's cover is up).
pub fn hold_for_creator() {
    if creator_first() {
        CREATOR_HOLD_UNTIL_MS.store(hold_clock_ms() + CREATOR_HOLD_MS, Ordering::Relaxed);
    }
}

fn creator_holds() -> bool {
    hold_clock_ms() < CREATOR_HOLD_UNTIL_MS.load(Ordering::Relaxed)
}

/// New pipeline keys among the entities that got a mesh or material this frame.
#[allow(clippy::too_many_arguments)]
fn collect(
    mut w: ResMut<Warmup>,
    meshes: Res<Assets<Mesh>>,
    std_mats: Res<Assets<StandardMaterial>>,
    wind_mats: Option<Res<Assets<WindMaterial>>>,
    surf_mats: Option<Res<Assets<SurfaceMaterial>>>,
    layer_mats: Option<Res<Assets<LayersMaterial>>>,
    avatar_mats: Option<Res<Assets<AvatarMaterial>>>,
    ghost_mats: Option<Res<Assets<GhostMaterial>>>,
    std_q: Query<StdQuery, NewFilter<StandardMaterial>>,
    wind_q: Query<WindQuery, NewFilter<WindMaterial>>,
    surf_q: Query<SurfQuery, NewFilter<SurfaceMaterial>>,
    layers_q: Query<LayersQuery, NewFilter<LayersMaterial>>,
    avatar_q: Query<AvatarQuery, AvatarFilter>,
    ghost_q: Query<GhostQuery, GhostFilter>,
    mesh_mem: Option<Res<crate::meshmem::MeshMem>>,
) {
    let w = &mut *w;
    // Keys from the last sessions: queued once, ahead of anything the world shows (the loading
    // screen's pipelines gate counts them through `backlog`).
    if !w.replayed {
        w.replayed = true;
        for key in std::mem::take(&mut w.replay) {
            if w.seen.insert(key.clone()) {
                w.avatar_order.push(key.clone());
                let material = if warmup2_enabled() { MaterialRef::FromKey } else { MaterialRef::AvatarKey };
                enqueue(w, Pending { key, mesh: Handle::default(), material, scale: PROXY_SIZE_M });
            }
        }
    }
    if warmup2_enabled()
        && let Some(gm) = ghost_mats
    {
        for (mesh, mat, ranged, no_shadow) in &ghost_q {
            let (Some(m), Some(me)) = (gm.get(&mat.0), meshes.get(&mesh.0).filter(|me| me.asset_usage.contains(RenderAssetUsages::MAIN_WORLD) && !me.has_morph_targets())) else { continue };
            let key = base_key(Kind::Ghost, ext_base(m), me, ranged, !no_shadow);
            if w.seen.insert(key.clone()) {
                w.record(&key);
                enqueue(w, Pending { key, mesh: Handle::default(), material: MaterialRef::Ghost(mat.0.clone()), scale: PROXY_SIZE_M });
            }
        }
    }
    if avatar_warm_enabled()
        && let Some(am) = avatar_mats
    {
        for (mesh, mat, ranged, no_shadow) in &avatar_q {
            // Skinned is fine here (the proxy is synthetic); morph targets and render-only meshes are not.
            let (Some(m), Some(me)) = (am.get(&mat.0), meshes.get(&mesh.0).filter(|me| me.asset_usage.contains(RenderAssetUsages::MAIN_WORLD) && !me.has_morph_targets())) else { continue };
            let key = base_key(Kind::Avatar, ext_base(m), me, ranged, !no_shadow);
            if w.seen.insert(key.clone()) {
                w.avatar_order.push(key.clone());
                w.avatar_dirty = true;
                enqueue(w, Pending { key, mesh: Handle::default(), material: MaterialRef::Avatar(mat.0.clone()), scale: PROXY_SIZE_M });
            }
        }
    }
    // Skinned / morphed meshes can't be proxied: Bevy picks the pipeline's skinned / morph layout
    // from the mesh's attributes but the bind group from the entity's `SkinnedMesh` / `MeshMorphWeights`,
    // so a bare proxy of such a mesh is a wgpu validation error (skinned_mesh_layout vs
    // model_only_mesh_bind_group), which quits the app.
    let all_meshes = &meshes;
    // (`meshmem::layout`: a world mesh released after its upload is keyed by the layout kept of it;
    // the proxy draws the mesh itself, scaled by its bounds, which a released mesh keeps.)
    let meshes = |h: &Handle<Mesh>| crate::meshmem::layout(all_meshes, mesh_mem.as_deref(), h.id()).filter(|me| proxyable(me));
    let push = |w: &mut Warmup, key: WarmKey, mesh: &Handle<Mesh>, _: &Mesh, material: MaterialRef| {
        if w.seen.insert(key.clone()) {
            w.record(&key);
            enqueue(w, Pending { key, mesh: mesh.clone(), material, scale: all_meshes.get(mesh).map_or(PROXY_SIZE_M, proxy_scale) });
        }
    };
    let ext = |bits: u32| if warmup2_enabled() { bits } else { 0 };
    for (mesh, mat, ranged, no_shadow) in &std_q {
        // warmup2: a skinned piece under a plain StandardMaterial gets a synthetic skinned proxy.
        if warmup2_enabled()
            && let (Some(m), Some(me)) = (std_mats.get(&mat.0), all_meshes.get(&mesh.0))
            && me.asset_usage.contains(RenderAssetUsages::MAIN_WORLD)
            && !me.has_morph_targets()
            && me.contains_attribute(Mesh::ATTRIBUTE_JOINT_INDEX)
            && me.contains_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT)
        {
            let key = base_key(Kind::SkinnedStandard, m, me, ranged, !no_shadow);
            if w.seen.insert(key.clone()) {
                w.record(&key);
                enqueue(w, Pending { key, mesh: Handle::default(), material: MaterialRef::Standard(mat.0.clone()), scale: PROXY_SIZE_M });
            }
            continue;
        }
        let (Some(m), Some(me)) = (std_mats.get(&mat.0), meshes(&mesh.0)) else { continue };
        push(w, base_key(Kind::Standard, m, me, ranged, !no_shadow), &mesh.0, me, MaterialRef::Standard(mat.0.clone()));
    }
    if let Some(wm) = wind_mats {
        for (mesh, mat, ranged, no_shadow) in &wind_q {
            let (Some(m), Some(me)) = (wm.get(&mat.0), meshes(&mesh.0)) else { continue };
            push(w, base_key(Kind::Wind, ext_base(m), me, ranged, !no_shadow), &mesh.0, me, MaterialRef::Wind(mat.0.clone()));
        }
    }
    if let Some(sm) = surf_mats {
        for (mesh, mat, ranged, no_shadow) in &surf_q {
            let (Some(m), Some(me)) = (sm.get(&mat.0), meshes(&mesh.0)) else { continue };
            let key = WarmKey { ext: ext(surface_ext_bits(&m.extension.p)), ..base_key(Kind::Surface, ext_base(m), me, ranged, !no_shadow) };
            push(w, key, &mesh.0, me, MaterialRef::Surface(mat.0.clone()));
        }
    }
    if let Some(lm) = layer_mats {
        for (mesh, mat, ranged, no_shadow) in &layers_q {
            let (Some(m), Some(me)) = (lm.get(&mat.0), meshes(&mesh.0)) else { continue };
            let key = WarmKey { ext: ext(layers_ext_bits(&m.extension.p)), ..base_key(Kind::Layers, ext_base(m), me, ranged, !no_shadow) };
            push(w, key, &mesh.0, me, MaterialRef::Layers(mat.0.clone()));
        }
    }
}

/// Spawns queued proxies behind the camera (budgeted) and retires old ones.
#[allow(clippy::too_many_arguments)]
fn spawn_proxies(
    mut commands: Commands,
    mut w: ResMut<Warmup>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut proxies: Query<(Entity, &mut WarmProxy, &mut Transform)>,
    mut std_mats: ResMut<Assets<StandardMaterial>>,
    wind_mats: Option<ResMut<Assets<WindMaterial>>>,
    surf_mats: Option<ResMut<Assets<SurfaceMaterial>>>,
    layer_mats: Option<ResMut<Assets<LayersMaterial>>>,
    avatar_mats: Option<ResMut<Assets<AvatarMaterial>>>,
    ghost_mats: Option<ResMut<Assets<GhostMaterial>>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut ibms: ResMut<Assets<SkinnedMeshInverseBindposes>>,
    time: Res<Time<Real>>,
) {
    // The avatar key file: small, at most every AVATAR_KEYS_SAVE_S while keys keep arriving.
    {
        let w = &mut *w;
        let now = time.elapsed_secs();
        if w.avatar_dirty
            && now - w.avatar_saved_at >= AVATAR_KEYS_SAVE_S
            && let Some(path) = w.keys_file.as_deref()
        {
            w.avatar_dirty = false;
            w.avatar_saved_at = now;
            // This session's keys first (newest first), then the rest of the file's.
            let max = if warmup2_enabled() { KEYS_MAX } else { AVATAR_KEYS_MAX };
            save_keys(path, w.avatar_order.iter().rev().cloned(), max);
        }
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| *t) else { return };
    // `NoFrustumCulling` puts the proxy in every view (main, prepass, sun cascades), so each
    // specialises its pipeline; behind the camera and at most 1 mm, it never reaches the screen.
    for (e, mut p, mut tf) in &mut proxies {
        p.0 = p.0.saturating_sub(1);
        if p.0 == 0 {
            commands.entity(e).despawn();
        } else {
            *tf = proxy_transform(&cam, p.1);
        }
    }
    // rc164-first: under the creator's cover only character keys (the preview's own variants) spawn proxies.
    let hold = creator_holds();
    let (mut wind_mats, mut surf_mats, mut layer_mats, mut avatar_mats, mut ghost_mats) = (wind_mats, surf_mats, layer_mats, avatar_mats, ghost_mats);
    let w = &mut *w;
    for _ in 0..PER_FRAME {
        let next = if hold { w.queue.iter().position(|p| matches!(p.key.kind, Kind::Avatar)).and_then(|i| w.queue.remove(i)) } else { w.queue.pop_front() };
        let Some(p) = next else { break };
        // A replayed key whose material can't be rebuilt exactly is skipped (it would compile a
        // pipeline nothing draws).
        let rebuilt = if matches!(p.material, MaterialRef::FromKey) {
            match replay_material(&p.key) {
                Some(m) => Some(m),
                None => {
                    w.unreplayable += 1;
                    continue;
                }
            }
        } else {
            None
        };
        // Avatar / ghost / replayed keys draw a synthetic one-triangle mesh in the piece's layout (a
        // real skinned mesh would need its joints); with joint attributes it gets a one-joint
        // `SkinnedMesh`, so Bevy builds the skinned bind group the layout asks for.
        let synthetic = matches!(p.key.kind, Kind::Avatar | Kind::Ghost | Kind::SkinnedStandard) || rebuilt.is_some();
        let mesh = if synthetic {
            match w.synthetic.get(&p.key.attributes) {
                Some(h) => h.clone(),
                None => {
                    let h = meshes.add(synthetic_mesh(&p.key));
                    w.synthetic.insert(p.key.attributes.clone(), h.clone());
                    h
                }
            }
        } else {
            p.mesh.clone()
        };
        let mut e = commands.spawn((WarmProxy(PROXY_FRAMES, p.scale), Mesh3d(mesh), proxy_transform(&cam, p.scale), NoFrustumCulling, Name::new("pipeline warm-up proxy")));
        if synthetic && is_skinned_key(&p.key) {
            let ibm = w.ibm.get_or_insert_with(|| ibms.add(SkinnedMeshInverseBindposes::from(vec![Mat4::IDENTITY]))).clone();
            let joint = e.commands().spawn((Transform::IDENTITY, Name::new("pipeline warm-up joint"))).id();
            e.add_child(joint).insert(SkinnedMesh { inverse_bindposes: ibm, joints: vec![joint] });
        }
        if p.key.ranged {
            // warmup2: a cross-fading range, as every tier part's (`world::tier`, `objects`, `lodpark`),
            // so the proxy specialises the parts' `VISIBILITY_RANGE_DITHER` variant; the old abrupt range
            // (`OPENHL_WARMUP2=0`) warmed a variant no ranged part draws with.
            let end_margin = if warmup2_enabled() { 1.0e7..2.0e7 } else { 1.0e7..1.0e7 };
            e.insert(VisibilityRange { start_margin: 0.0..0.0, end_margin, use_aabb: false });
        }
        if !p.key.shadow {
            e.insert(NotShadowCaster);
        }
        match p.material {
            MaterialRef::Standard(h) => {
                let proxy = match w.proxy_std.get(&p.key) {
                    Some(h) => h.clone(),
                    None => {
                        let Some(m) = std_mats.get(&h).map(textureless) else { continue };
                        let ph = std_mats.add(m);
                        w.proxy_std.insert(p.key.clone(), ph.clone());
                        ph
                    }
                };
                e.insert(MeshMaterial3d(proxy));
            }
            MaterialRef::Wind(h) => {
                let Some(mats) = wind_mats.as_mut() else { continue };
                let Some(m) = mats.get(&h).map(|m| WindMaterial { base: textureless(&m.base), extension: m.extension.clone() }) else { continue };
                e.insert(MeshMaterial3d(mats.add(m)));
            }
            MaterialRef::Surface(h) => {
                let Some(mats) = surf_mats.as_mut() else { continue };
                let Some(m) = mats.get(&h).map(|m| SurfaceMaterial { base: textureless(&m.base), extension: m.extension.clone() }) else { continue };
                e.insert(MeshMaterial3d(mats.add(m)));
            }
            MaterialRef::Layers(h) => {
                let Some(mats) = layer_mats.as_mut() else { continue };
                let Some(m) = mats.get(&h).map(|m| LayersMaterial { base: textureless(&m.base), extension: m.extension.clone() }) else { continue };
                e.insert(MeshMaterial3d(mats.add(m)));
            }
            MaterialRef::Avatar(h) => {
                let Some(mats) = avatar_mats.as_mut() else { continue };
                // The extension's textures don't change the pipeline (bindless slots, no key bits), so a
                // default extension under the texture-less base is the piece's variant.
                let Some(m) = mats.get(&h).map(|m| AvatarMaterial { base: textureless(&m.base), extension: AvatarExt::default() }) else { continue };
                e.insert(MeshMaterial3d(mats.add(m)));
            }
            MaterialRef::AvatarKey => {
                let Some(mats) = avatar_mats.as_mut() else { continue };
                e.insert(MeshMaterial3d(mats.add(AvatarMaterial { base: material_from_key(&p.key), extension: AvatarExt::default() })));
            }
            MaterialRef::Ghost(h) => {
                let Some(mats) = ghost_mats.as_mut() else { continue };
                // The shimmer uniform doesn't change the pipeline: a default one under the texture-less base.
                let Some(m) = mats.get(&h).map(|m| GhostMaterial { base: textureless(&m.base), extension: GhostExt { params: GhostParams::default() } }) else { continue };
                e.insert(MeshMaterial3d(mats.add(m)));
            }
            MaterialRef::FromKey => {
                let Some(base) = rebuilt else { continue };
                match p.key.kind {
                    Kind::Standard | Kind::SkinnedStandard => {
                        e.insert(MeshMaterial3d(std_mats.add(base)));
                    }
                    Kind::Wind => {
                        let Some(mats) = wind_mats.as_mut() else { continue };
                        e.insert(MeshMaterial3d(mats.add(WindMaterial { base, extension: WindExt { params: WindParams { a: Vec4::ZERO, b: Vec4::ZERO } } })));
                    }
                    Kind::Surface => {
                        let Some(mats) = surf_mats.as_mut() else { continue };
                        e.insert(MeshMaterial3d(mats.add(SurfaceMaterial { base, extension: SurfaceExt { p: surface_params_from_bits(p.key.ext) } })));
                    }
                    Kind::Layers => {
                        let Some(mats) = layer_mats.as_mut() else { continue };
                        e.insert(MeshMaterial3d(mats.add(LayersMaterial { base, extension: LayersExt::new(layers_params_from_bits(p.key.ext)) })));
                    }
                    Kind::Avatar => {
                        let Some(mats) = avatar_mats.as_mut() else { continue };
                        e.insert(MeshMaterial3d(mats.add(AvatarMaterial { base, extension: AvatarExt::default() })));
                    }
                    Kind::Ghost => {
                        let Some(mats) = ghost_mats.as_mut() else { continue };
                        e.insert(MeshMaterial3d(mats.add(GhostMaterial { base, extension: GhostExt { params: GhostParams::default() } })));
                    }
                }
            }
        }
        w.spawned += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// render-122: a ~20 m flat mesh at the old fixed 1/1000 scale was a 2 cm white disc 0.5 m in
    /// front of the camera. Any mesh (big, or far from its own origin) now fits in 1 mm, and the
    /// proxy sits behind the camera.
    #[test]
    fn proxies_are_tiny_and_behind_the_camera() {
        let disc = Mesh::from(bevy::math::primitives::Circle::new(11.0));
        let far = Mesh::from(Cuboid::new(2.0, 2.0, 2.0)).translated_by(Vec3::new(300.0, 0.0, 0.0));
        let small = Mesh::from(Cuboid::new(0.1, 0.1, 0.1));
        for m in [&disc, &far, &small] {
            let s = proxy_scale(m);
            let b = m.compute_aabb().unwrap();
            let reach = Vec3::from(b.center).length() + Vec3::from(b.half_extents).length();
            assert!(reach * s <= PROXY_SIZE_M * 1.0001, "reach {reach} x scale {s}");
            assert!(s <= PROXY_SIZE_M);
        }
        let cam = GlobalTransform::from(Transform::from_xyz(1.0, 2.0, 3.0).looking_at(Vec3::new(5.0, 0.0, -4.0), Vec3::Y));
        let t = proxy_transform(&cam, proxy_scale(&disc));
        assert!((t.translation - cam.translation()).dot(*cam.forward()) < -0.4, "behind the camera");
    }

    /// RC36: blended layers / surfaces keys (the 15–22 s cold compiles) jump the proxy queue;
    /// everything else keeps FIFO order.
    #[test]
    fn slow_blended_keys_are_queued_first() {
        let mesh = Mesh::from(Cuboid::new(1.0, 1.0, 1.0));
        let key = |kind, alpha_mode| base_key(kind, &StandardMaterial { alpha_mode, ..default() }, &mesh, true, false);
        let mut w = Warmup::default();
        for k in [key(Kind::Standard, AlphaMode::Blend), key(Kind::Layers, AlphaMode::Opaque), key(Kind::Layers, AlphaMode::Premultiplied), key(Kind::Surface, AlphaMode::Multiply), key(Kind::Wind, AlphaMode::Opaque)] {
            enqueue(&mut w, Pending { key: k, mesh: Handle::default(), material: MaterialRef::Standard(Handle::default()), scale: 1.0 });
        }
        let order: Vec<(Kind, u8)> = w.queue.iter().map(|p| (p.key.kind, p.key.alpha)).collect();
        assert_eq!(order, vec![(Kind::Surface, 6), (Kind::Layers, 3), (Kind::Standard, 2), (Kind::Layers, 0), (Kind::Wind, 0)]);
        assert_eq!(w.slow_keys, 2);
    }

    /// rc162-mem: the menu warm camera comes while the menus are up with work queued, and goes
    /// when the launcher leaves its menus, the queue is quiet, or it ran too long.
    #[test]
    fn menu_warm_camera_lifecycle() {
        assert_eq!(menu_warm_step(true, true, None), MenuWarmStep::Spawn);
        assert_eq!(menu_warm_step(true, false, None), MenuWarmStep::Idle);
        assert_eq!(menu_warm_step(false, true, None), MenuWarmStep::Idle, "in game the world camera warms");
        assert_eq!(menu_warm_step(true, true, Some((10.0, None))), MenuWarmStep::Keep);
        assert_eq!(menu_warm_step(true, false, Some((10.0, Some(1.0)))), MenuWarmStep::Keep);
        assert_eq!(menu_warm_step(true, false, Some((10.0, Some(MENU_WARM_QUIET_S)))), MenuWarmStep::Retire);
        assert_eq!(menu_warm_step(false, true, Some((10.0, None))), MenuWarmStep::Retire, "Play pressed");
        assert_eq!(menu_warm_step(true, true, Some((MENU_WARM_MAX_S, None))), MenuWarmStep::Retire);
    }

    /// While the initial set loads the menu warm camera looks straight up from far above the world
    /// camera (the world is behind it); afterwards it is the world camera's view.
    #[test]
    fn the_menu_warm_camera_looks_at_the_sky_while_the_world_loads() {
        let world_cam = Transform::from_xyz(10.0, 2.0, -30.0).looking_at(Vec3::new(40.0, 1.0, 0.0), Vec3::Y);
        assert_eq!(menu_warm_view(world_cam, false), world_cam);
        let sky = menu_warm_view(world_cam, true);
        assert_eq!(sky.translation, Vec3::new(10.0, 2.0 + MENU_WARM_SKY_M, -30.0));
        assert!(sky.forward().dot(Vec3::Y) > 0.999);
    }

    /// rc164-first: the creator's hold on new proxies lapses a second after its last refresh.
    #[test]
    fn the_creator_hold_lapses() {
        hold_for_creator();
        assert!(creator_holds());
        CREATOR_HOLD_UNTIL_MS.store(hold_clock_ms().saturating_sub(1), Ordering::Relaxed);
        assert!(!creator_holds(), "no refresh: it lapses");
    }

    /// The menu warm camera system initialises and runs in a World (no launcher state: never spawns).
    #[test]
    fn menu_warm_camera_runs_in_a_world() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default())).init_asset::<Image>().init_resource::<Warmup>().insert_resource(super::super::RenderSettings::default());
        app.add_systems(Update, menu_warm_camera);
        app.update();
        app.update();
        let mut q = app.world_mut().query::<&MenuWarmCamera>();
        assert_eq!(q.iter(app.world()).count(), 0);
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<Mesh>().init_asset::<Image>().init_asset::<StandardMaterial>().init_asset::<WindMaterial>().init_asset::<SurfaceMaterial>().init_asset::<LayersMaterial>();
        app.init_asset::<AvatarMaterial>().init_asset::<SkinnedMeshInverseBindposes>().init_asset::<GhostMaterial>();
        // `keys_file` stays None: tests never write the real home's key file.
        app.init_resource::<Warmup>().init_resource::<Time<Real>>();
        app.add_systems(PostUpdate, (probe_tier_parts, collect, spawn_proxies).chain());
        app
    }

    /// The warm-up systems (with the RC35 probe pass) initialise in a World without a query access
    /// conflict, and an announced part becomes one probe (duplicates dropped); once its material
    /// settled, its key joins the proxy queue and the probe goes. (One test: the feed is a
    /// process-wide static another world's probe pass would drain.)
    #[test]
    fn announced_part_becomes_a_probe_then_a_key() {
        let mut app = app();
        app.update();
        app.init_resource::<TierPartFeed>();
        let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(Mesh::from(Cuboid::new(1.0, 1.0, 1.0)));
        let mat = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial::default());
        let range = VisibilityRange { start_margin: 0.0..0.0, end_margin: 90.0..100.0, use_aabb: false };
        // Same material + mesh twice (two instances): one probe.
        let feed = app.world().resource::<TierPartFeed>();
        feed.note_part(&mesh, "MI_Test_Prewarm", Some(&range), true, Transform::from_xyz(500.0, 0.0, 0.0));
        feed.note_part(&mesh, "MI_Test_Prewarm", Some(&range), true, Transform::from_xyz(600.0, 0.0, 0.0));
        app.update();
        let mine = |app: &mut App| {
            let mut q = app.world_mut().query::<(Entity, &WarmProbe, &Mesh3d, &bevy::gltf::GltfMaterialName, Has<VisibilityRange>, &Visibility)>();
            q.iter(app.world()).filter(|(_, _, m, n, ..)| m.0.id() == mesh.id() && n.0 == "MI_Test_Prewarm").map(|(e, _, _, _, r, v)| (e, r, *v)).collect::<Vec<_>>()
        };
        let probes = mine(&mut app);
        assert_eq!(probes.len(), 1, "one probe per (material, layout, ranged, shadow)");
        let (probe, ranged, vis) = probes[0];
        assert!(ranged && vis == Visibility::Hidden, "probe keeps the part's range and is never drawn");
        // hlmaterial applies the material (here by hand); the probe settles and is read.
        app.world_mut().entity_mut(probe).insert((MeshMaterial3d(mat), crate::hlmaterial::HlApplied));
        for _ in 0..PROBE_SETTLE_FRAMES + 1 {
            app.update();
        }
        assert!(app.world().get_entity(probe).is_err(), "settled probe despawned");
        let w = app.world().resource::<Warmup>();
        assert!(w.from_probes >= 1);
        assert!(w.queue.iter().any(|p| p.mesh.id() == mesh.id() && p.key.kind == Kind::Standard && p.key.ranged && p.key.shadow), "its key is queued for a proxy (no camera here)");
    }

    /// An HL character piece's layout: position, normal, uv0, tangent, joints, weights, u16 indices.
    fn piece_mesh() -> Mesh {
        let mut m = Mesh::from(Cuboid::new(1.0, 1.0, 1.0));
        let n = m.count_vertices();
        m.insert_attribute(Mesh::ATTRIBUTE_TANGENT, vec![[1.0f32, 0.0, 0.0, 1.0]; n]);
        m.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[0u16; 4]; n]));
        m.insert_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT, vec![[1.0f32, 0.0, 0.0, 0.0]; n]);
        if let Some(Indices::U32(i)) = m.indices() {
            let i16: Vec<u16> = i.iter().map(|x| *x as u16).collect();
            m.insert_indices(Indices::U16(i16));
        }
        m
    }

    /// Perf hitch pass: an avatar key survives the key file, and the material rebuilt from a key has
    /// the key's pipeline bits (the un-gated ones), alpha mode and cull mode.
    #[test]
    fn avatar_keys_round_trip_through_lines_and_materials() {
        let mesh = piece_mesh();
        for (mat, alpha) in [
            (StandardMaterial { alpha_mode: AlphaMode::Mask(0.4), cull_mode: None, normal_map_texture: Some(Handle::default()), diffuse_transmission: 0.3, ..default() }, 1),
            (StandardMaterial { alpha_mode: AlphaMode::Blend, cull_mode: Some(Face::Back), depth_bias: -2.0, ..default() }, 2),
            (StandardMaterial { alpha_mode: AlphaMode::Opaque, clearcoat: 0.5, anisotropy_strength: 0.2, occlusion_channel: UvChannel::Uv1, normal_map_channel: UvChannel::Uv1, ..default() }, 0),
        ] {
            let key = base_key(Kind::Avatar, &mat, &mesh, false, true);
            assert_eq!(key.alpha, alpha);
            let back = key_from_line(&key_to_line(&key)).expect("parses");
            assert_eq!(back, key, "line round trip");
            let rebuilt = material_from_key(&key);
            assert_eq!(StandardMaterialKey::from(&rebuilt).bits(), key.material, "pipeline key bits");
            assert_eq!(alpha_id(&rebuilt.alpha_mode), key.alpha);
            assert_eq!(rebuilt.cull_mode, mat.cull_mode);
            assert_eq!(base_key(Kind::Avatar, &rebuilt, &synthetic_mesh(&key), false, true), key, "the synthetic proxy reproduces the key");
        }
        assert!(key_from_line("avatar\tx\t1\t0\t0\tVertex_Position\t0\t1\t0\t1").is_none(), "garbage is dropped");
        assert!(key_from_line("avatar\t4\t1\t0\t0\tVertex_Position,Vertex_Elbow\t0\t1\t0\t1").is_none(), "unknown attribute is dropped");
        assert!(slow_key(&base_key(Kind::Avatar, &StandardMaterial::default(), &mesh, false, true)), "avatar keys jump the queue");
    }

    /// Perf hitch pass: a skinned piece with an avatar material becomes one synthetic proxy with the
    /// piece's attribute set, a one-joint `SkinnedMesh` and a joint child; the piece's real mesh is
    /// never cloned. The systems initialise in a World with the avatar queries added.
    #[test]
    fn skinned_avatar_piece_becomes_a_synthetic_skinned_proxy() {
        let mut app = app();
        app.world_mut().spawn((Camera3d::default(), Camera::default(), Transform::default(), GlobalTransform::default()));
        app.update();
        let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(piece_mesh());
        let mat = app.world_mut().resource_mut::<Assets<AvatarMaterial>>().add(AvatarMaterial {
            base: StandardMaterial { alpha_mode: AlphaMode::Blend, cull_mode: None, normal_map_texture: Some(Handle::default()), ..default() },
            extension: AvatarExt::default(),
        });
        app.world_mut().spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone()), Transform::default()));
        app.world_mut().spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone()), Transform::default()));
        app.update();
        app.update();
        let proxies: Vec<(Entity, Handle<Mesh>, Vec<Entity>)> = {
            let mut q = app.world_mut().query::<(Entity, &WarmProxy, &Mesh3d, &SkinnedMesh, Option<&Children>)>();
            q.iter(app.world()).map(|(e, _, m, s, c)| (e, m.0.clone(), c.map(|c| c.iter().collect::<Vec<Entity>>()).unwrap_or_default().into_iter().chain(s.joints.iter().copied()).collect())).collect()
        };
        assert_eq!(proxies.len(), 1, "one proxy per key (two pieces, one key)");
        let (_, pmesh, joints) = &proxies[0];
        assert_ne!(pmesh.id(), mesh.id(), "synthetic mesh, not the piece's");
        let meshes = app.world().resource::<Assets<Mesh>>();
        let pm = meshes.get(pmesh).expect("synthetic mesh asset");
        assert_eq!(pm.count_vertices(), 3);
        let mut want: Vec<&str> = piece_mesh().attributes().map(|(a, _)| a.name).collect();
        let mut got: Vec<&str> = pm.attributes().map(|(a, _)| a.name).collect();
        want.sort_unstable();
        got.sort_unstable();
        assert_eq!(got, want, "the piece's attribute set");
        assert!(matches!(pm.indices(), Some(Indices::U16(_))));
        assert_eq!(joints.len(), 2, "the joint is both a child and the skin's only joint");
        assert_eq!(joints[0], joints[1]);
        let w = app.world().resource::<Warmup>();
        assert!(w.avatar_dirty && w.avatar_order.len() == 1 && w.keys_file.is_none(), "key recorded, nothing written in tests");
    }

    /// warmup2: a governor step (Medium -> Low) keeps Medium's view-key settings and takes Low's
    /// other knobs; without a key tier the preset is unchanged.
    #[test]
    fn governor_step_keeps_the_view_key_settings() {
        use crate::render::{Quality, view_key_preset};
        let (low, medium) = (Quality::Low.preset(), Quality::Medium.preset());
        let p = view_key_preset(low.clone(), Some(medium.clone()));
        assert_eq!(p.aa, medium.aa);
        assert_eq!(p.ssao, medium.ssao);
        assert_eq!(p.contact_shadow_steps, medium.contact_shadow_steps);
        assert_eq!(format!("{:?}", p.shadow_filter), format!("{:?}", medium.shadow_filter));
        assert_eq!(format!("{:?}", p.msaa), format!("{:?}", medium.msaa));
        assert_eq!((p.shadow_map, p.cascades, p.env_map_size), (low.shadow_map, low.cascades, low.env_map_size), "the tier's other knobs apply");
        let q = view_key_preset(low.clone(), None);
        assert_eq!((q.ssao, q.aa), (low.ssao, low.aa));
    }

    /// warmup2: the extension bits survive the manifest line and the parameters rebuilt from them,
    /// and the rebuilt base reproduces the key (so a replayed proxy specialises the same variant).
    #[test]
    fn world_keys_round_trip_with_extension_bits() {
        use crate::hlmaterial::layers::{F_IMPOSTER, F_WIND, MODE_FOLIAGE, MODE_PROP};
        use crate::hlmaterial::surfaces::F_PROJECTED;
        let mut mesh = Mesh::from(Cuboid::new(1.0, 1.0, 1.0));
        let n = mesh.count_vertices();
        mesh.insert_attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC, VertexAttributeValues::Unorm8x4(vec![[255u8; 4]; n]));
        let foliage = LayersParams { mode: MODE_FOLIAGE, flags: F_WIND | F_IMPOSTER, ..default() };
        let mut prop = LayersParams { mode: MODE_PROP, ..default() };
        prop.v[0].z = 0.3;
        assert_eq!(layers_ext_bits(&foliage), 1 | 2 | 4);
        assert_eq!(layers_ext_bits(&prop), 8);
        for p in [foliage, prop, LayersParams::default()] {
            let bits = layers_ext_bits(&p);
            assert_eq!(layers_ext_bits(&layers_params_from_bits(bits)), bits, "layers bits {bits}");
            let base = StandardMaterial { alpha_mode: AlphaMode::Mask(0.5), cull_mode: None, normal_map_texture: Some(Handle::default()), ..default() };
            let key = WarmKey { ext: bits, ..base_key(Kind::Layers, &base, &mesh, true, true) };
            let back = key_from_line(&key_to_line(&key)).expect("parses");
            assert_eq!(back, key);
            assert!(replay_material(&back).is_some(), "rebuildable");
            assert_eq!(base_key(Kind::Layers, &replay_material(&back).unwrap(), &synthetic_mesh(&back), true, true).attributes, key.attributes, "synthetic mesh carries HL vertex colours");
        }
        let decal = SurfaceParams { flags: F_PROJECTED, ..default() };
        assert_eq!(surface_ext_bits(&decal), 1);
        assert_eq!(surface_ext_bits(&surface_params_from_bits(1)), 1);
        // Legacy avatar lines (no extension field) still parse; other kinds need the field.
        assert!(key_from_line("avatar\t4\t1\t0\t0\tVertex_Position\t0\t1\t0\t1").is_some_and(|k| k.ext == 0 && k.kind == Kind::Avatar));
        assert!(key_from_line("layers\t4\t1\t0\t0\tVertex_Position\t0\t1\t0\t1").is_none());
        assert!(key_from_line("ghost\t4\t2\t0\t0\tVertex_Position\t0\t1\t0\t0\t0").is_some_and(|k| k.kind == Kind::Ghost));
        assert!(key_from_line("skinned\t4\t0\t2\t0\tVertex_Position\t0\t1\t0\t1\t0").is_some_and(|k| k.kind == Kind::SkinnedStandard));
    }

    /// warmup2: a skinned piece under a plain StandardMaterial (a cat, an owl) becomes one synthetic
    /// skinned proxy (its real mesh is never cloned) and its key goes into the manifest.
    #[test]
    fn skinned_standard_piece_becomes_a_synthetic_skinned_proxy() {
        let mut app = app();
        app.world_mut().spawn((Camera3d::default(), Camera::default(), Transform::default(), GlobalTransform::default()));
        app.update();
        let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(piece_mesh());
        let mat = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { normal_map_texture: Some(Handle::default()), ..default() });
        app.world_mut().spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone()), Transform::default()));
        app.update();
        app.update();
        let mut q = app.world_mut().query_filtered::<&Mesh3d, (With<WarmProxy>, With<SkinnedMesh>, With<MeshMaterial3d<StandardMaterial>>)>();
        let proxies: Vec<Handle<Mesh>> = q.iter(app.world()).map(|m| m.0.clone()).collect();
        assert_eq!(proxies.len(), 1);
        assert_ne!(proxies[0].id(), mesh.id());
        assert!(app.world().resource::<Warmup>().avatar_order.iter().any(|k| k.kind == Kind::SkinnedStandard));
    }

    /// warmup2: a ghost piece becomes one synthetic skinned proxy wearing a ghost material, and its
    /// key goes into the manifest. The systems initialise in a World with the ghost query added.
    #[test]
    fn ghost_piece_becomes_a_synthetic_skinned_proxy() {
        let mut app = app();
        app.world_mut().spawn((Camera3d::default(), Camera::default(), Transform::default(), GlobalTransform::default()));
        app.update();
        let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(piece_mesh());
        let mat = app.world_mut().resource_mut::<Assets<GhostMaterial>>().add(GhostMaterial {
            base: StandardMaterial { alpha_mode: AlphaMode::Blend, cull_mode: None, double_sided: true, ..default() },
            extension: GhostExt { params: GhostParams::default() },
        });
        for _ in 0..2 {
            app.world_mut().spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone()), NotShadowCaster, Transform::default()));
        }
        app.update();
        app.update();
        let mut q = app.world_mut().query_filtered::<(&Mesh3d, &SkinnedMesh), (With<WarmProxy>, With<MeshMaterial3d<GhostMaterial>>)>();
        let proxies: Vec<Handle<Mesh>> = q.iter(app.world()).map(|(m, _)| m.0.clone()).collect();
        assert_eq!(proxies.len(), 1, "one proxy per ghost key");
        assert_ne!(proxies[0].id(), mesh.id(), "synthetic mesh");
        let w = app.world().resource::<Warmup>();
        assert!(w.avatar_order.iter().any(|k| k.kind == Kind::Ghost && k.alpha == 2 && !k.shadow), "ghost key in the manifest");
    }

    /// warmup2: a replayed layers key (no live material) spawns a proxy on a synthetic mesh with the
    /// key's attributes under a layers material whose extension has the key's bits.
    #[test]
    fn replayed_layers_key_spawns_a_synthetic_proxy() {
        let mut app = app();
        app.world_mut().spawn((Camera3d::default(), Camera::default(), Transform::default(), GlobalTransform::default()));
        let mut mesh = Mesh::from(Cuboid::new(1.0, 1.0, 1.0));
        let n = mesh.count_vertices();
        mesh.insert_attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC, VertexAttributeValues::Unorm8x4(vec![[255u8; 4]; n]));
        let key = WarmKey { ext: 2, ..base_key(Kind::Layers, &StandardMaterial { alpha_mode: AlphaMode::Mask(0.5), ..default() }, &mesh, true, true) };
        app.world_mut().resource_mut::<Warmup>().replay = vec![key.clone()];
        app.update();
        let mut q = app.world_mut().query_filtered::<(&Mesh3d, &MeshMaterial3d<LayersMaterial>, Option<&VisibilityRange>), With<WarmProxy>>();
        // Cross-fading, like every tier part's range: the proxy specialises the dither variant they draw with.
        let found: Vec<(Handle<Mesh>, Handle<LayersMaterial>, bool)> = q.iter(app.world()).map(|(m, l, r)| (m.0.clone(), l.0.clone(), r.is_some_and(|r| !r.is_abrupt()))).collect();
        assert_eq!(found.len(), 1);
        let (pm, pl, ranged) = &found[0];
        assert!(*ranged);
        let meshes = app.world().resource::<Assets<Mesh>>();
        assert!(meshes.get(pm).is_some_and(|m| m.contains_attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC) && m.count_vertices() == 3));
        let mats = app.world().resource::<Assets<LayersMaterial>>();
        assert_eq!(mats.get(pl).map(|m| layers_ext_bits(&m.extension.p)), Some(2));
    }
}
