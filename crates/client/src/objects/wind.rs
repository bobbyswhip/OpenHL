//! Wind sway: HL's wind-animated materials (MM_ClothMasked "Use Wind Feature",
//! MM_Foliage_Master grass / simple wind, MM_TreeLeaves) get a vertex-shader
//! extension of the `StandardMaterial` hlmaterial built for them. The per-material
//! parameters are HL's (`Wind Intensity`, `Wind Speed`, `Wind Weight`,
//! `Max Wind Speed`); the displacement itself re-implements what HL's
//! `MF_WindEffect_VS` does (graph code, not data): a gust-modulated sway along the
//! wind direction, weighted by height above the mesh pivot (grass, plants) or by
//! distance from the hanging edge (cloth), plus a small per-vertex flutter.
//! The same offset runs in the prepass (depth, motion vectors, shadows).
//!
//! Texture streaming keeps working: `texstream` ranks textures by the
//! `StandardMaterial`s on screen, so each swapped material keeps one hidden proxy
//! entity at the nearest instance.

use std::collections::HashMap;

use bevy::{
    asset::uuid_handle,
    gltf::GltfMaterialName,
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
};

use super::{ObjectOwned, ObjectSettings, data::WindJson};

pub type WindMaterial = ExtendedMaterial<StandardMaterial, WindExt>;

const LIB: Handle<Shader> = uuid_handle!("a4f0c9d2-6e1b-4c38-9f7a-2b5d8e3c1a90");
const VS: Handle<Shader> = uuid_handle!("c2e81b57-3d9a-4f06-8a4c-7e1f0b9d2c65");
const PREPASS_VS: Handle<Shader> = uuid_handle!("e9b3a716-5c28-4d4f-b1e0-83f6c2a9d417");

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct WindParams {
    /// x = kind (0 grass, 1 simple/ivy, 2 leaves, 3 cloth, 4 tree), y = intensity, z = speed, w = weight.
    /// Tree: y = leaf flutter amplitude (m), z = sway rate (rad/s), w = sway exponent.
    pub a: Vec4,
    /// xy = wind direction (world x, z), z = sway amplitude (m), w = height reference (m).
    pub b: Vec4,
}

// ---------------------------------------------------------------------------
// Tree wind (HL's MM_Foliage_Master sway parameters)
// ---------------------------------------------------------------------------

/// HL's tree / shrub wind (world-motion pass, 2026-10-16). `MM_Foliage_Master` leaves and the bark
/// masters of the same trees (`MM_2LayersBlend`, `MM_3LayersBlend`, `MM_BasicSRO`, ...) carry one
/// wind parameter set (`Object Height`, `Sway Speed`, `Sway_Exponent`, `Max Wind Speed`, and on
/// leaves `Flutter Max`); before this the leaves got the tiny "simple" flutter and the bark nothing,
/// so canopies stood still. The values both halves share (height, rate, exponent, wind speed) give
/// one whole-tree bend about the mesh pivot, identical for leaves and bark (no tearing at branch
/// joints); leaves add their own flutter. HL's branch / shake layers need its per-vertex masks (vertex
/// colours this port drops) and are not modelled. `OPENHL_TREE_WIND=0`: as before.
pub fn tree_wind_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_TREE_WIND").map_or(true, |v| v != "0"))
}

/// Tree wind parameters by material name, noted by hlmaterial when it builds a material (it is the
/// one that reads the material JSON); `swap_materials` prefers them over the objects-layer kinds.
static TREE_WIND: std::sync::LazyLock<std::sync::Mutex<HashMap<String, WindParams>>> = std::sync::LazyLock::new(Default::default);

/// The HL parameters [`tree_params`] reads (for hlmaterial's "mapped" log).
pub const TREE_WIND_PARAMS: &[&str] = &["Object Height", "Sway Speed", "Sway Max", "Sway_Exponent", "Max Wind Speed", "Flutter Max"];

/// A material's tree wind, from HL's own parameters (`scalar` / `switch` read its JSON). `None`
/// unless it has the tree set (`Object Height` + `Sway Speed`) and is not grass, an imposter card
/// or a far-LOD "distant wind only" material.
pub fn tree_params(master: &str, scalar: impl Fn(&str) -> Option<f32>, switch: impl Fn(&str) -> Option<bool>) -> Option<WindParams> {
    let (height_cm, sway_speed) = (scalar("Object Height")?, scalar("Sway Speed")?);
    if master == "MM_CombinedCrosshatch_Fixed_Normals" || switch("Use_Grass_Wind") == Some(true) || switch("Disable Wind") == Some(true) || switch("Distant Wind Only") == Some(true) {
        return None;
    }
    let h = (height_cm * 0.01).clamp(0.3, 40.0);
    let wind = (scalar("Max Wind Speed").unwrap_or(12.0) / 12.0).clamp(0.3, 2.0);
    // Whole-plant sway: ~1.2 % of its height at the top in HL's default wind (a 5 m ash 6 cm, a
    // 25 m oak 30 cm), capped.
    // `Sway Max` 0 (giant rhubarb, a fungus tree): HL's sway is off, only flutter remains.
    let amp = if scalar("Sway Max") == Some(0.0) { 0.0 } else { (0.012 * h * wind).min(0.35) };
    // HL's `Sway Speed` (10 small trees, 40 tall ones, 12 shrubs) as a rate: periods of ~5-9 s.
    let rate = 0.5 + sway_speed.clamp(0.0, 80.0) * 0.02;
    let exponent = scalar("Sway_Exponent").unwrap_or(1.0).clamp(0.0, 3.0);
    // Leaf flutter (MM_Foliage_Master leaves only: bark masters' Flutter is masked to leaf cards in HL).
    let flutter = if master == "MM_Foliage_Master" { (scalar("Flutter Max").unwrap_or(0.0) * 0.0003).clamp(0.0, 0.015) } else { 0.0 };
    let dir = Vec2::new(0.8, 0.6);
    Some(WindParams { a: Vec4::new(4.0, flutter, rate, exponent), b: Vec4::new(dir.x, dir.y, amp, h) })
}

/// Called by hlmaterial for every material it builds: remembers its tree wind, if any. Returns
/// whether it has one.
pub fn note_hl_material(name: &str, master: &str, scalar: impl Fn(&str) -> Option<f32>, switch: impl Fn(&str) -> Option<bool>) -> bool {
    if !tree_wind_enabled() {
        return false;
    }
    let Some(p) = tree_params(master, scalar, switch) else { return false };
    if let Ok(mut m) = TREE_WIND.lock() {
        m.insert(name.to_owned(), p);
    }
    true
}

/// Bindless (docs/design/render-performance.md): with a non-bindless extension every wind
/// material was its own bind group and batch set (~80 extra multi-draw sets per pass at
/// the courtyard, each a separate draw in every shadow cascade).
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[data(50, WindParams, binding_array(101))]
#[bindless(index_table(range(50..51), binding(100)))]
pub struct WindExt {
    pub params: WindParams,
}

impl From<&WindExt> for WindParams {
    fn from(w: &WindExt) -> Self {
        w.params
    }
}

impl MaterialExtension for WindExt {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(VS)
    }
    fn prepass_vertex_shader() -> ShaderRef {
        ShaderRef::Handle(PREPASS_VS)
    }
}

pub(super) fn build(app: &mut App) {
    let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
    for (h, src, path) in [
        (&LIB, include_str!("wind_lib.wgsl"), "openhl/objects/wind_lib.wgsl"),
        (&VS, include_str!("wind.wgsl"), "openhl/objects/wind.wgsl"),
        (&PREPASS_VS, include_str!("wind_prepass.wgsl"), "openhl/objects/wind_prepass.wgsl"),
    ] {
        if let Err(e) = shaders.insert(h, Shader::from_wgsl(src, path)) {
            error!("objects: could not register {path}: {e}");
        }
    }
    app.add_plugins(MaterialPlugin::<WindMaterial>::default())
        .init_resource::<WindRegistry>()
        .add_systems(Update, (swap_materials, sync_materials, update_proxies).chain().after(super::ObjectSystems::Spawn));
}

/// Wind materials by name (merged from every loaded objects.json).
#[derive(Resource, Default)]
pub struct WindRegistry {
    by_name: HashMap<String, WindParams>,
    /// Source StandardMaterial → its wind twin.
    twins: HashMap<AssetId<StandardMaterial>, Twin>,
    pub swapped: usize,
}

struct Twin {
    source: Handle<StandardMaterial>,
    wind: Handle<WindMaterial>,
    /// The pristine (HL-derived) params this twin was created with, kept so a weather gust
    /// (`WindRegistry::rescale`) can be applied and later changed without compounding.
    base: WindParams,
    /// Hidden entity keeping the source material "on screen" for texture streaming.
    proxy: Option<Entity>,
    nearest: Option<(Entity, f32)>,
}

impl WindRegistry {
    pub(super) fn add(&mut self, name: &str, w: &WindJson) {
        let kind = match w.kind.as_str() {
            "grass" => 0.0,
            "simple" => 1.0,
            "leaves" => 2.0,
            "cloth" => 3.0,
            _ => return,
        };
        if w.distant_only == Some(true) {
            return; // HL's far-LOD grass: its wind is a distant-only fade (static here)
        }
        let intensity = w.intensity.unwrap_or(1.0);
        let speed = w.speed.unwrap_or(match kind as u32 {
            3 => 0.35,
            _ => 0.5,
        });
        let weight = w.weight.unwrap_or(1.0);
        // Amplitude (m) and height reference per family; Max Wind Speed (grass/ivy) scales grass.
        let (amp, href) = match kind as u32 {
            0 => (0.06 * (w.max_wind_speed.unwrap_or(15.0) / 15.0).clamp(0.3, 2.0), 0.6),
            1 => (0.012, 1.0),
            2 => (0.025 * intensity, 1.0),
            _ => (0.12 * intensity * weight.clamp(0.2, 2.5), 1.0),
        };
        let dir = Vec2::new(0.8, 0.6);
        self.by_name.insert(name.to_owned(), WindParams { a: Vec4::new(kind, intensity, speed, weight), b: Vec4::new(dir.x, dir.y, amp, href) });
    }

    /// Weather gust (docs/design/M4d-seasons.md-adjacent weather pass, 2026-10-02): scales every
    /// live wind material's intensity/speed/amplitude from its pristine [`Twin::base`] — called
    /// rarely (storm start/stop, not every frame) by `client::weather`, so this doesn't touch the
    /// per-frame render path or the shaders at all, just the baked [`WindParams`] a material
    /// already carries. `gust = 1.0` restores HL's own numbers exactly.
    pub fn rescale(&self, mats: &mut Assets<WindMaterial>, gust: f32) {
        let gust = gust.max(0.0);
        for twin in self.twins.values() {
            let Some(mut w) = mats.get_mut(&twin.wind) else { continue };
            let mut a = twin.base.a;
            let mut b = twin.base.b;
            a.y *= gust; // intensity
            a.z *= gust.sqrt().max(0.5); // speed: gustier, not just stronger
            b.z *= gust; // sway amplitude
            w.extension.params = WindParams { a, b };
        }
    }
}

/// Every entity (tier or object) whose material is a wind material gets its twin.
fn swap_materials(
    mut commands: Commands,
    settings: Res<ObjectSettings>,
    mut reg: ResMut<WindRegistry>,
    std_mats: Res<Assets<StandardMaterial>>,
    mut wind_mats: ResMut<Assets<WindMaterial>>,
    q: Query<(Entity, &GltfMaterialName, &MeshMaterial3d<StandardMaterial>), Added<MeshMaterial3d<StandardMaterial>>>,
) {
    if !settings.wind || q.is_empty() {
        return;
    }
    // One lock for the whole batch (hlmaterial notes materials from its own system).
    let trees: HashMap<String, WindParams> = if tree_wind_enabled() { TREE_WIND.lock().map(|m| q.iter().filter_map(|(_, n, _)| m.get(&n.0).map(|p| (n.0.clone(), *p))).collect()).unwrap_or_default() } else { HashMap::new() };
    for (e, name, mat) in &q {
        let Some(params) = trees.get(&name.0).copied().or_else(|| reg.by_name.get(&name.0).copied()) else { continue };
        let Some(src) = std_mats.get(&mat.0) else { continue };
        let id = mat.0.id();
        let twin = reg.twins.entry(id).or_insert_with(|| Twin {
            source: mat.0.clone(),
            wind: wind_mats.add(WindMaterial { base: src.clone(), extension: WindExt { params } }),
            base: params,
            proxy: None,
            nearest: None,
        });
        let h = twin.wind.clone();
        commands.entity(e).remove::<MeshMaterial3d<StandardMaterial>>().insert(MeshMaterial3d(h));
        reg.swapped += 1;
    }
}

/// hlmaterial / texstream fill the StandardMaterial in later (textures stream in);
/// copy every change into the twin.
fn sync_materials(mut events: MessageReader<AssetEvent<StandardMaterial>>, reg: Res<WindRegistry>, std_mats: Res<Assets<StandardMaterial>>, mut wind_mats: ResMut<Assets<WindMaterial>>) {
    for ev in events.read() {
        let AssetEvent::Modified { id } = ev else { continue };
        let Some(t) = reg.twins.get(id) else { continue };
        if let (Some(src), Some(mut w)) = (std_mats.get(*id), wind_mats.get_mut(&t.wind)) {
            w.base = src.clone();
        }
    }
}

/// A time-sliced pass over the wind-drawn entities (tens of thousands of grass instances).
#[derive(Default)]
struct ProxyPass {
    entities: Vec<Entity>,
    cursor: usize,
    cam: Vec3,
    best: HashMap<AssetId<StandardMaterial>, (f32, Entity, Handle<Mesh>, Transform)>,
    next: f32,
}

/// Entities examined per frame by the proxy pass.
const PROXY_PASS_PER_FRAME: usize = 6000;

/// Keeps one hidden entity per swapped material at its nearest instance (a pass every
/// ~2 s, time-sliced), so `texstream` still streams those textures at the right mip.
fn update_proxies(
    mut commands: Commands,
    time: Res<Time>,
    mut pass: Local<ProxyPass>,
    mut reg: ResMut<WindRegistry>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    all: Query<Entity, (With<MeshMaterial3d<WindMaterial>>, Without<ObjectOwned>)>,
    drawn: Query<(&MeshMaterial3d<WindMaterial>, &Mesh3d, &GlobalTransform)>,
    mut proxies: Query<(&mut Transform, &mut Mesh3d), (With<ObjectOwned>, Without<MeshMaterial3d<WindMaterial>>)>,
) {
    if reg.twins.is_empty() {
        return;
    }
    if pass.cursor >= pass.entities.len() {
        if time.elapsed_secs() < pass.next {
            return;
        }
        let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
        pass.entities.clear();
        pass.entities.extend(all.iter());
        pass.cursor = 0;
        pass.cam = cam;
        pass.best.clear();
        pass.next = time.elapsed_secs() + 2.0;
    }
    let by_wind: HashMap<AssetId<WindMaterial>, AssetId<StandardMaterial>> = reg.twins.iter().map(|(k, t)| (t.wind.id(), *k)).collect();
    let end = (pass.cursor + PROXY_PASS_PER_FRAME).min(pass.entities.len());
    let cam = pass.cam;
    for i in pass.cursor..end {
        let Ok((m, mesh, gt)) = drawn.get(pass.entities[i]) else { continue };
        let Some(src) = by_wind.get(&m.0.id()) else { continue };
        let d = gt.translation().distance_squared(cam);
        if pass.best.get(src).is_none_or(|b| d < b.0) {
            let e = pass.entities[i];
            pass.best.insert(*src, (d, e, mesh.0.clone(), gt.compute_transform()));
        }
    }
    pass.cursor = end;
    if pass.cursor < pass.entities.len() {
        return;
    }
    for t in reg.twins.values_mut() {
        t.nearest = None;
    }
    for (src, (d, e, mesh, tf)) in std::mem::take(&mut pass.best) {
        let Some(t) = reg.twins.get_mut(&src) else { continue };
        t.nearest = Some((e, d));
        match t.proxy.and_then(|p| proxies.get_mut(p).ok()) {
            Some((mut ptf, mut pm)) => {
                *ptf = tf;
                if pm.0 != mesh {
                    pm.0 = mesh;
                }
            }
            None => {
                let p = commands.spawn((Name::new("wind texture proxy"), Mesh3d(mesh), MeshMaterial3d(t.source.clone()), tf, Visibility::Hidden, ObjectOwned)).id();
                t.proxy = Some(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(master: &str, s: &[(&str, f32)], sw: &[(&str, bool)]) -> Option<WindParams> {
        tree_params(master, |k| s.iter().find(|(n, _)| *n == k).map(|(_, v)| *v), |k| sw.iter().find(|(n, _)| *n == k).map(|(_, v)| *v))
    }

    #[test]
    fn tree_leaves_and_bark_bend_together() {
        // HL's ash: MI_AshTree_Leaves02_Wind and MI_Ash_Bark_Blend_Wind (their Sway Max differ: 500 / 1000).
        let leaves = params("MM_Foliage_Master", &[("Object Height", 500.0), ("Sway Speed", 10.0), ("Sway Max", 500.0), ("Sway_Exponent", 1.0), ("Max Wind Speed", 12.0), ("Flutter Max", 30.0)], &[]).unwrap();
        let bark = params("MM_2LayersBlend", &[("Object Height", 500.0), ("Sway Speed", 10.0), ("Sway Max", 1000.0), ("Sway_Exponent", 1.0), ("Max Wind Speed", 12.0)], &[]).unwrap();
        assert_eq!(leaves.a.x, 4.0);
        // Same bend: amplitude, height, rate, exponent; only the leaves flutter.
        assert_eq!((leaves.b.z, leaves.b.w, leaves.a.z, leaves.a.w), (bark.b.z, bark.b.w, bark.a.z, bark.a.w));
        assert!((leaves.b.z - 0.06).abs() < 1e-4 && leaves.b.w == 5.0);
        assert!(leaves.a.y > 0.0 && bark.a.y == 0.0);
        // Grass, imposters, disabled and incomplete sets keep their old path.
        assert!(params("MM_Foliage_Master", &[("Object Height", 85.0), ("Sway Speed", 12.0)], &[("Use_Grass_Wind", true)]).is_none());
        assert!(params("MM_CombinedCrosshatch_Fixed_Normals", &[("Object Height", 500.0), ("Sway Speed", 10.0)], &[]).is_none());
        assert!(params("MM_Foliage_Master", &[("Object Height", 200.0)], &[]).is_none());
        // Sway Max 0: no bend.
        assert_eq!(params("MM_Foliage_Master", &[("Object Height", 150.0), ("Sway Speed", 12.0), ("Sway Max", 0.0)], &[]).unwrap().b.z, 0.0);
    }
}
