//! The Room's decor as HL's own meshes (ror-decor pass).
//!
//! - **Which meshes**: HL item (`Sanc_Chair_01_Potnr`) → `DT_DbAssetMap_TransfigurationObjectDefinition`'s
//!   `m_actorClass` (`BP_Sanc_Chair_Potnr`) → the Blueprint's `StaticMeshComponent`s (their `StaticMesh`
//!   and relative transform), following `ChildActorComponent`s one level (HL's painting frames). Each
//!   mesh is decoded from the install into the props cache with its material JSONs
//!   (`spellvfx::transform::static_prop`), on a background thread, once.
//! - **Colovaria**: HL's colour swatches (`DA_ColorSwatchConfiguration`'s `ColorSwatchMap`, one
//!   `T_SwatchColor_*` texture per colour) averaged into a tint the object's materials are multiplied
//!   by. HL tints only where its colour-swap material's mask allows; this tints the whole object.
//!
//! Escapes: `OPENHL_ROR_DECOR_MESHES=0` (decor isn't drawn), `OPENHL_ROR_TINT=0` (no tint).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use bevy::prelude::*;
use hlassets::provider::Provider;
use hlassets::zen::Object;
use shared::net::PlayerWorld;
use shared::ror::DecorItem;

use super::{RorCatalogView, RorView};
use crate::camera::LocalPlayer;

/// HL's asset map from conjurable item to its Blueprint.
pub const ASSET_MAP: &str = "/Game/DbAssetMaps/DT_DbAssetMap_TransfigurationObjectDefinition";
/// HL's Colovaria swatches.
pub const SWATCHES: &str = "/Game/Data/Spells/Transfiguration/DA_ColorSwatchConfiguration";

pub fn meshes_enabled() -> bool {
    shared::social::env_on("OPENHL_ROR_DECOR_MESHES")
}

pub fn tint_enabled() -> bool {
    shared::social::env_on("OPENHL_ROR_TINT")
}

/// One mesh of an object: its props asset (`props://<name>.glb`) and its place in the object.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub asset: String,
    pub local: Transform,
}

/// A UE relative transform (cm, rotator degrees, scale) → Bevy (the fixed axis map; `hlassets::decode::math::gl`).
pub fn ue_relative(loc: [f32; 3], rot: [f32; 3], scale: [f32; 3]) -> Transform {
    use hlassets::decode::math::{DQ, gl};
    let q = gl::rot(DQ::from_rotator(rot[0] as f64, rot[1] as f64, rot[2] as f64));
    Transform {
        translation: Vec3::new(loc[0] * 0.01, loc[2] * 0.01, loc[1] * 0.01),
        rotation: Quat::from_xyzw(q.x as f32, q.y as f32, q.z as f32, q.w as f32).normalize(),
        scale: Vec3::new(scale[0], scale[2], scale[1]),
    }
}

/// A package path from an object path (`/Game/a/BP_X.BP_X_C` → `/Game/a/BP_X`).
fn package_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(dir, leaf)| &path[..dir.len() + 1 + leaf.split('.').next().unwrap_or(leaf).len()])
}

/// Item → Blueprint package, from HL's asset map (read once).
fn blueprint_of(p: &Provider, item: &str) -> Option<String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    let m = MAP.get_or_init(|| match hlassets::decode::datatable::rows(p, ASSET_MAP) {
        Ok(rows) => rows.into_iter().filter_map(|(k, props)| props.soft("m_actorClass").map(|s| (k, package_of(s).to_owned()))).collect(),
        Err(e) => {
            warn!("ror: {ASSET_MAP}: {e:#}");
            HashMap::new()
        }
    });
    m.get(item).cloned()
}

/// One static mesh of a Blueprint: its package, its place in the actor and HL's per-slot material
/// overrides (package paths; `None` = the mesh's own).
#[derive(Clone, Debug, PartialEq)]
pub struct BpMesh {
    pub mesh: String,
    pub local: Transform,
    pub overrides: Vec<Option<String>>,
}

/// `OPENHL_ROR_BP_PARTS=0`: a Blueprint's meshes as the ror-decor pass read them (each component's own
/// relative transform, no material overrides, hidden components and decal cards drawn).
pub fn bp_parts_enabled() -> bool {
    shared::social::env_on("OPENHL_ROR_BP_PARTS")
}

/// HL's projected decal materials (`MM_P_Decal_*`, `VFX_MI_Decal_*`): on a mesh card they'd draw as an
/// opaque sheet.
fn is_decal_material(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|n| n.to_ascii_lowercase().contains("decal"))
}

/// A component's transform within its Blueprint: its relative one under its `AttachParent`'s.
fn component_local(p: &Provider, h: &std::sync::Arc<hlassets::zen::PackageHeader>, i: usize, memo: &mut HashMap<usize, Transform>, guard: u32) -> Transform {
    if let Some(t) = memo.get(&i) {
        return *t;
    }
    let Ok(o) = Object::load(p, h.clone(), i) else { return Transform::IDENTITY };
    let rel = ue_relative(o.props.vector("RelativeLocation").unwrap_or([0.0; 3]), o.props.rotator("RelativeRotation").unwrap_or([0.0; 3]), o.props.vector("RelativeScale3D").unwrap_or([1.0; 3]));
    let parent = o.props.object("AttachParent").map(|ix| o.resolve(p, ix)).and_then(|r| match r {
        hlassets::zen::ObjRef::Export { pkg, index } if pkg == h.id && index as usize != i => Some(index as usize),
        _ => None,
    });
    let t = match parent {
        Some(pi) if guard < 16 && bp_parts_enabled() => component_local(p, h, pi, memo, guard + 1) * rel,
        _ => rel,
    };
    memo.insert(i, t);
    t
}

/// Every static mesh of Blueprint `pkg` (and of its child actors, `depth` levels), in `at`'s frame.
pub fn blueprint_meshes(p: &Provider, pkg: &str, at: Transform, depth: u32) -> Vec<BpMesh> {
    let Ok(h) = p.header_by_path(pkg) else { return vec![] };
    let full = bp_parts_enabled();
    let mut memo = HashMap::new();
    let mut out = vec![];
    for i in 0..h.exports.len() {
        let class = p.class_name(&h, i);
        if class != "StaticMeshComponent" && class != "ChildActorComponent" {
            continue;
        }
        let Ok(o) = Object::load(p, h.clone(), i) else { continue };
        let tf = at * component_local(p, &h, i, &mut memo, 0);
        let target = |prop: &str| o.props.object(prop).map(|ix| o.resolve(p, ix)).and_then(|r| p.obj_package_path(r));
        if class == "StaticMeshComponent" {
            let Some(mesh) = target("StaticMesh") else { continue };
            if !full {
                out.push(BpMesh { mesh, local: tf, overrides: vec![] });
                continue;
            }
            if o.props.bool("bHiddenInGame") == Some(true) || o.props.bool("bVisible") == Some(false) {
                continue;
            }
            let overrides: Vec<Option<String>> = o
                .props
                .array("OverrideMaterials")
                .unwrap_or(&[])
                .iter()
                .map(|v| v.as_object().map(|ix| o.resolve(p, ix)).filter(|r| *r != hlassets::zen::ObjRef::Null).and_then(|r| p.obj_package_path(r)))
                .collect();
            if overrides.iter().flatten().any(|m| is_decal_material(m)) {
                continue;
            }
            out.push(BpMesh { mesh, local: tf, overrides });
        } else if depth > 0
            && let Some(child) = target("ChildActorClass")
        {
            out.extend(blueprint_meshes(p, &child, tf, depth - 1));
        }
    }
    out
}

/// A cheap stable hash (an override set names its props asset).
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// [`crate::spellvfx::transform::static_prop`] with HL's per-slot material overrides: its own props
/// asset (`<mesh>__ov<hash>`) whose slots name the override materials; `MI_Invisible` (HL's hidden slot)
/// drops that slot's sections. Blocking (call off the main thread).
pub fn prop_asset(mesh: &str, overrides: &[Option<String>]) -> Option<String> {
    if overrides.iter().all(Option::is_none) {
        return crate::spellvfx::transform::static_prop(mesh);
    }
    let dir = crate::skel_native::props_dir()?;
    let leaf = mesh.rsplit('/').next()?;
    let name = format!("{leaf}__ov{:016x}", fnv(&format!("{overrides:?}")));
    let glb = dir.join(format!("{name}.glb"));
    let p = crate::world::direct::shared_provider().ok()?;
    if !glb.is_file() {
        let mut m = match hlassets::decode::staticmesh::decode(&p, mesh) {
            Ok(m) => m,
            Err(e) => {
                warn!("ror: {mesh}: {e:#}");
                return None;
            }
        };
        for (slot, o) in overrides.iter().enumerate() {
            let Some(path) = o else { continue };
            let mat = path.rsplit('/').next().unwrap_or(path);
            if mat.eq_ignore_ascii_case("MI_Invisible") {
                for lod in &mut m.lods {
                    lod.sections.retain(|s| s.material_index != slot as i32);
                }
            } else if let Some(sm) = m.materials.get_mut(slot) {
                sm.material_name = mat.to_owned();
                sm.material_path = Some(path.clone());
            }
        }
        let lod = m.lods.iter().find(|l| !l.positions.is_empty() && !l.indices.is_empty() && !l.sections.is_empty())?;
        let bytes = hlassets::export::glb::write_lod(&m, lod, &name);
        let mats: Vec<serde_json::Value> = m
            .materials
            .iter()
            .filter(|x| !x.material_name.is_empty())
            .filter_map(|x| x.material_path.as_ref().map(|path| serde_json::json!({"name": x.material_name, "material": path})))
            .collect();
        let side = serde_json::json!({"path": m.path, "static": true, "materials": mats});
        // Sidecar first (the material writer reads it), the glb last (its presence = done).
        std::fs::write(glb.with_extension("json"), serde_json::to_vec_pretty(&side).ok()?).ok()?;
        std::fs::write(&glb, bytes).ok()?;
    }
    match hlassets::export::skelcache::write_materials(&p, &glb, &dir) {
        Ok((written, failed)) => {
            crate::hlmaterial::note_files(&dir, &written);
            for f in failed {
                warn!("ror: material {f}");
            }
        }
        Err(e) => warn!("ror: materials of {name}: {e:#}"),
    }
    Some(format!("{}://{name}.glb", crate::skel_native::PROPS))
}

/// An item's parts, resolved and decoded once in the background: `Some` when ready (empty: HL has
/// no mesh for it).
pub fn item_parts(item: &str) -> Option<Vec<Part>> {
    static READY: OnceLock<Mutex<HashMap<String, Option<Vec<Part>>>>> = OnceLock::new();
    let m = READY.get_or_init(Default::default);
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = g.get(item) {
        return r.clone();
    }
    g.insert(item.to_owned(), None);
    drop(g);
    let item = item.to_owned();
    std::thread::Builder::new()
        .name("ror decor mesh".into())
        .spawn(move || {
            let parts = crate::world::direct::shared_provider()
                .ok()
                .and_then(|p| blueprint_of(&p, &item).map(|bp| blueprint_meshes(&p, &bp, Transform::IDENTITY, 1)))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|b| prop_asset(&b.mesh, &b.overrides).map(|asset| Part { asset, local: b.local }))
                .collect::<Vec<_>>();
            info!("ror: HL decor {item}: {} mesh part(s)", parts.len());
            let m = READY.get_or_init(Default::default);
            m.lock().unwrap_or_else(|e| e.into_inner()).insert(item, Some(parts));
        })
        .ok();
    None
}

/// Spawns an object's parts under `parent`.
pub fn spawn_parts(commands: &mut Commands, assets: &AssetServer, parent: Entity, parts: Vec<Part>, name: &'static str) {
    for p in parts {
        commands.spawn((Name::new(name), WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(p.asset))), p.local, Visibility::default(), ChildOf(parent)));
    }
}

/// HL's Colovaria colours (by name) as tints, decoded once in the background from HL's swatches.
pub fn swatch(colour: &str) -> Option<Color> {
    static READY: OnceLock<Mutex<Option<HashMap<String, Color>>>> = OnceLock::new();
    static STARTED: OnceLock<()> = OnceLock::new();
    let m = READY.get_or_init(Default::default);
    if STARTED.set(()).is_ok() {
        std::thread::Builder::new()
            .name("ror swatches".into())
            .spawn(|| {
                let map = crate::world::direct::shared_provider().ok().map(|p| read_swatches(&p)).unwrap_or_default();
                info!("ror: {} HL Colovaria swatch(es)", map.len());
                *READY.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()) = Some(map);
            })
            .ok();
    }
    m.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.get(colour).copied())
}

fn read_swatches(p: &Provider) -> HashMap<String, Color> {
    let mut out = HashMap::new();
    let Ok(h) = p.header_by_path(SWATCHES) else { return out };
    for i in 0..h.exports.len() {
        let Ok(o) = Object::load(p, h.clone(), i) else { continue };
        let Some(hlassets::props::Value::Map(entries)) = o.props.get("ColorSwatchMap") else { continue };
        for (k, v) in entries {
            let Some(name) = k.as_str() else { continue };
            let path = match v {
                hlassets::props::Value::Object(ix) => p.obj_package_path(o.resolve(p, *ix)),
                hlassets::props::Value::SoftObject { path, .. } => Some(package_of(path).to_owned()),
                _ => None,
            };
            if let Some(c) = path.and_then(|t| average(p, &t)) {
                out.insert(name.to_owned(), c);
            }
        }
    }
    out
}

/// A texture's average colour (its smallest decodable mip).
fn average(p: &Provider, path: &str) -> Option<Color> {
    let t = hlassets::decode::texture::decode(p, path).ok()?;
    let img = t.mips.iter().rev().filter(|m| !m.data.is_empty()).find_map(|m| hlassets::decode::bcn::decode_level(&t.pixel_format, m.width, m.height, &m.data))?;
    let n = (img.d.len() / 4).max(1) as f32;
    let mut s = [0f32; 3];
    for px in img.d.as_chunks::<4>().0 {
        for k in 0..3 {
            s[k] += f32::from(px[k]);
        }
    }
    Some(Color::srgb(s[0] / n / 255.0, s[1] / n / 255.0, s[2] / n / 255.0))
}

/// One drawn object.
#[derive(Component, Clone, Debug)]
pub struct DecorObj {
    pub uid: u32,
    pub item: String,
    pub colour: u8,
    /// Its parts are spawned.
    pub built: bool,
}

/// The tint an object's materials take (HL Colovaria), and the materials already tinted.
#[derive(Component, Clone, Debug)]
pub struct DecorTint {
    pub tint: Color,
    pub done: HashMap<AssetId<StandardMaterial>, Handle<StandardMaterial>>,
}

pub(super) fn register(app: &mut App) {
    app.add_systems(Update, (sync_decor, build_parts, tint).chain().in_set(crate::net::NetSet));
}

/// The decor this client should draw: the Room's objects while I'm inside it.
pub fn wanted<'a>(view: &'a RorView, world: Option<&PlayerWorld>) -> &'a [DecorItem] {
    match &view.sync {
        Some(s) if s.inside && super::in_room(world) && meshes_enabled() => &s.items,
        _ => &[],
    }
}

fn sync_decor(mut commands: Commands, view: Res<RorView>, cat: Res<RorCatalogView>, me: Query<&PlayerWorld, With<LocalPlayer>>, mut objs: Query<(Entity, &mut DecorObj, &mut Transform)>) {
    let items = wanted(&view, me.iter().next());
    let mut seen = std::collections::HashSet::new();
    for (e, mut o, mut tf) in &mut objs {
        let Some(d) = items.iter().find(|d| d.uid == o.uid) else {
            commands.entity(e).despawn();
            continue;
        };
        seen.insert(d.uid);
        let item = cat.0.as_ref().and_then(|c| c.kind(&d.kind).map(|k| k.item(d.variant).to_owned())).unwrap_or_default();
        let want = Transform::from_translation(d.pos).with_rotation(Quat::from_rotation_y(d.yaw));
        if tf.translation != want.translation || tf.rotation != want.rotation {
            *tf = want;
        }
        if item != o.item || d.colour != o.colour {
            // Restyled or recoloured: rebuild its parts.
            commands.entity(e).despawn_children().remove::<DecorTint>();
            o.item = item;
            o.colour = d.colour;
            o.built = false;
        }
    }
    let Some(cat) = cat.0.as_ref() else { return };
    for d in items.iter().filter(|d| !seen.contains(&d.uid)) {
        let Some(k) = cat.kind(&d.kind) else { continue };
        commands.spawn((
            Name::new(format!("HL decor {} #{}", d.kind, d.uid)),
            DecorObj { uid: d.uid, item: k.item(d.variant).to_owned(), colour: d.colour, built: false },
            Transform::from_translation(d.pos).with_rotation(Quat::from_rotation_y(d.yaw)),
            Visibility::default(),
        ));
    }
}

fn build_parts(mut commands: Commands, assets: Res<AssetServer>, mut objs: Query<(Entity, &mut DecorObj)>) {
    for (e, mut o) in &mut objs {
        if o.built || o.item.is_empty() {
            continue;
        }
        let Some(parts) = item_parts(&o.item) else { continue };
        o.built = true;
        spawn_parts(&mut commands, &assets, e, parts, "HL decor part");
        let colour = shared::ror::COLOURS.get(usize::from(o.colour)).copied().unwrap_or("Default");
        if o.colour != 0
            && tint_enabled()
            && let Some(tint) = swatch(colour)
        {
            commands.entity(e).insert(DecorTint { tint, done: HashMap::new() });
        }
    }
}

/// Multiplies each of a tinted object's materials by its tint (once per material handle; a material
/// HL's loader swaps in later is tinted again).
fn tint(mut materials: ResMut<Assets<StandardMaterial>>, mut objs: Query<(Entity, &mut DecorTint)>, children: Query<&Children>, mut meshes: Query<&mut MeshMaterial3d<StandardMaterial>>) {
    for (root, mut t) in &mut objs {
        for e in children.iter_descendants(root) {
            let Ok(mut m) = meshes.get_mut(e) else { continue };
            let id = m.0.id();
            if t.done.values().any(|h| h.id() == id) {
                continue;
            }
            let tinted = match t.done.get(&id) {
                Some(h) => h.clone(),
                None => {
                    let Some(base) = materials.get(id).cloned() else { continue };
                    let (b, k) = (base.base_color.to_linear(), t.tint.to_linear());
                    let h = materials.add(StandardMaterial { base_color: Color::LinearRgba(LinearRgba::new(b.red * k.red, b.green * k.green, b.blue * k.blue, b.alpha)), ..base });
                    t.done.insert(id, h.clone());
                    h
                }
            };
            m.0 = tinted;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::ror::RorSync;

    #[test]
    fn package_paths() {
        assert_eq!(package_of("/Game/A/BP_X.BP_X_C"), "/Game/A/BP_X");
        assert_eq!(package_of("/Game/A/SM_Y"), "/Game/A/SM_Y");
    }

    #[test]
    fn ue_relative_follows_the_axis_map() {
        let t = ue_relative([100.0, 200.0, 50.0], [0.0, 90.0, 0.0], [1.0, 2.0, 3.0]);
        assert_eq!(t.translation, Vec3::new(1.0, 0.5, 2.0));
        assert_eq!(t.scale, Vec3::new(1.0, 3.0, 2.0));
        // UE yaw 90° (X → Y) is Bevy X → Z.
        assert!((t.rotation * Vec3::X - Vec3::Z).length() < 1e-4, "{:?}", t.rotation * Vec3::X);
        assert!((super::super::data::ue_object_yaw(90.0) - (-std::f32::consts::FRAC_PI_2)).abs() < 1e-6);
    }

    #[test]
    fn decor_shows_only_inside_the_room() {
        let item = DecorItem { uid: 1, kind: "Sanc_Chair".into(), variant: 0, colour: 0, pos: Vec3::ZERO, yaw: 0.0, spot: None };
        let mut v = RorView { sync: Some(RorSync { inside: true, items: vec![item], ..default() }), ..default() };
        let room = PlayerWorld::Dungeon("Sanctuary".into());
        assert_eq!(wanted(&v, Some(&room)).len(), if meshes_enabled() { 1 } else { 0 });
        assert!(wanted(&v, Some(&PlayerWorld::Overland)).is_empty());
        v.sync.as_mut().unwrap().inside = false;
        assert!(wanted(&v, Some(&room)).is_empty());
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((sync_decor, build_parts, tint));
        s.initialize(&mut world).unwrap();
    }
}
