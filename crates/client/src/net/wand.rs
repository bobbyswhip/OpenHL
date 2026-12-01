//! M6: HL's wand in every character's right hand, parented to the rig's `SKT_RightHand` socket.
//! Re-attached when the rig is rebuilt (M4's avatar builder replaces the visual's subtree).
//!
//! Stream G (2026-10-21): each character holds **their own** wand, `Appearance::wand`
//! (`shared::wands`, replicated with the look): HL's `DT_CustomWandStyle` row picks the mesh
//! (`SK_Txxx` / `SK_Txxx_Hyyy`, decoded from the install with its materials on first use: `props://`,
//! `skel_native`) and the textures `BP_CustomizableWand` sets at runtime on `MI_Wand_Master` (slot 0,
//! the shaft: `Tip_D/N/MRO`) and `MI_Wand_Master_2` (slot 1, the handle: `Handle_D/N/MRO`). HL's
//! instances carry no textures of their own, so each style's pair is written as a material JSON of
//! the same `MM_Wand` shape as HL's `MI_Wands_Wand01_Var*` (`Diffuse` / `Normal` / `MRO`) next to the
//! mesh, and the wand's mesh entities are pointed at it; hlmaterial builds them like any other
//! (textures exported from the install on demand). The default (`DefaultWand`) is `SK_Wands_Wand01`
//! with its own materials, as before. A changed wand is swapped in place.
//!
//! `OPENHL_PLAYER_WANDS=0`: everyone holds `SK_Wands_Wand01` again (before stream G).

use std::collections::HashMap;
use std::path::Path;

use bevy::gltf::GltfMaterialName;
use bevy::prelude::*;
use shared::{appearance::Appearance, wands::WandLook};

use crate::play::CharacterVisual;

const SOCKET: &str = "SKT_RightHand";
const DEFAULT_WAND: &str = "/Game/RiggedObjects/Props/Wands/Wand01/SK_Wands_Wand01";
/// HL's material slot names on the customizable meshes (shaft, handle).
const TIP_SLOT: &str = "MI_Wand_Master";
const HANDLE_SLOT: &str = "MI_Wand_Master_2";

pub struct WandPlugin;

impl Plugin for WandPlugin {
    fn build(&self, app: &mut App) {
        if crate::skel_native::prop(DEFAULT_WAND).is_none() {
            error!("wand: no game install to decode {DEFAULT_WAND} from; characters stay wandless");
            return;
        }
        app.init_resource::<WandAssets>().add_systems(Update, (attach_wands, style_wand_materials, probe_wands).chain().in_set(super::NetSet));
    }
}

/// `OPENHL_PLAYER_WANDS=0`: the one shared wand (A/B and rollback).
fn player_wands() -> bool {
    shared::social::env_on("OPENHL_PLAYER_WANDS")
}

/// `props://` paths by mesh package, and the style materials already written this run.
#[derive(Resource, Default)]
struct WandAssets {
    meshes: HashMap<String, Option<String>>,
    materials: HashMap<String, bool>,
}

impl WandAssets {
    fn mesh(&mut self, package: &str) -> Option<String> {
        self.meshes.entry(package.to_owned()).or_insert_with(|| crate::skel_native::prop(package)).clone()
    }
}

/// On a character visual: the socket its wand hangs from, the wand and its look.
#[derive(Component)]
struct HasWand {
    socket: Entity,
    wand: Entity,
    look: WandLook,
}

#[derive(Component)]
struct Wand;

/// On a custom wand: the material names its shaft / handle meshes take (`None` = HL's own).
#[derive(Component, Clone)]
struct WandStyle {
    tip: Option<String>,
    handle: Option<String>,
}

/// The material JSON name for one style part (`MI_OpenHL_WandTip_T003_M02`).
fn style_material(part: &str, code: &str) -> String {
    format!("MI_OpenHL_Wand{part}_{code}")
}

/// HL's `MI_Wands_Wand01_Var*` shape (`MM_Wand` with `Diffuse` / `Normal` / `MRO`) for one style part.
fn style_material_json(name: &str, tex: &[String; 3]) -> serde_json::Value {
    let t = |p: &str| serde_json::json!({ "defined_in": name, "texture": p });
    serde_json::json!({
        "chain": [
            { "class": "MaterialInstanceConstant", "name": name, "overrides": {}, "parent": "/Game/RiggedObjects/MasterMaterials/MM_Wand", "path": format!("/Game/RiggedObjects/Props/Wands/{name}") },
            { "class": "Material", "name": "MM_Wand", "path": "/Game/RiggedObjects/MasterMaterials/MM_Wand" }
        ],
        "class": "MaterialInstanceConstant",
        "path": format!("/Game/RiggedObjects/Props/Wands/{name}"),
        "scalars": {},
        "static_switches": {},
        "textures": { "Diffuse": t(&tex[0]), "Normal": t(&tex[1]), "MRO": t(&tex[2]) },
        "vectors": {}
    })
}

/// Writes (once per run) the style material `name` into `dir` and tells hlmaterial about it.
fn ensure_style_material(assets: &mut WandAssets, dir: &Path, name: &str, tex: &[String; 3]) -> bool {
    if let Some(ok) = assets.materials.get(name) {
        return *ok;
    }
    let file = format!("{name}.json");
    let path = dir.join(&file);
    let text = serde_json::to_string_pretty(&style_material_json(name, tex)).unwrap_or_default();
    let ok = std::fs::read_to_string(&path).is_ok_and(|t| t == text) || std::fs::write(&path, &text).is_ok();
    if ok {
        crate::hlmaterial::note_files(dir, &[file]);
        // The style's textures are exported from the install now, off the main thread (hlmaterial
        // would otherwise wait out its grace period before asking for them itself).
        let jobs: Vec<(String, String)> = tex.iter().map(|p| (p.rsplit('/').next().unwrap_or(p).to_owned(), p.clone())).collect();
        let d = dir.to_path_buf();
        let spawned = std::thread::Builder::new().name("wand-textures".into()).spawn(move || {
            crate::skel_native::hint_textures(&d, jobs.iter().map(|(s, p)| (s, p)));
            for (stem, _) in &jobs {
                crate::skel_native::ensure_texture(&d, stem);
            }
        });
        if let Err(e) = spawned {
            warn!("wand: texture export thread: {e}");
        }
    } else {
        warn!("wand: could not write {}", path.display());
    }
    assets.materials.insert(name.to_owned(), ok);
    ok
}

/// What a look's wand needs: its `props://` mesh and (custom styles) its materials.
fn resolve(assets: &mut WandAssets, look: WandLook) -> Option<(String, Option<WandStyle>)> {
    let look = if player_wands() { look.sanitized() } else { WandLook::default() };
    let Some(tip) = look.tip_code() else { return assets.mesh(DEFAULT_WAND).map(|m| (m, None)) };
    let mesh = assets.mesh(&look.mesh())?;
    let dir = crate::skel_native::props_dir()?;
    let mut style = WandStyle { tip: None, handle: None };
    if let Some(tex) = look.tip_textures() {
        let name = style_material("Tip", &tip);
        style.tip = ensure_style_material(assets, &dir, &name, &tex).then_some(name);
    }
    if let (Some(h), Some(tex)) = (look.handle_code(), look.handle_textures()) {
        let name = style_material("Handle", &h);
        style.handle = ensure_style_material(assets, &dir, &name, &tex).then_some(name);
    }
    Some((mesh, Some(style)))
}

fn attach_wands(
    mut commands: Commands,
    mut wands: ResMut<WandAssets>,
    assets: Res<AssetServer>,
    // M4b: creatures (a troll shares the biped's SKT_RightHand) carry no wand.
    visuals: Query<(Entity, Option<&HasWand>, Option<&Appearance>), (With<CharacterVisual>, Without<super::creatures::NoWand>)>,
    children: Query<&Children>,
    names: Query<&Name>,
) {
    for (vis, has, look) in &visuals {
        let want = look.map(|a| a.wand).unwrap_or_default();
        if let Some(h) = has {
            let alive = names.contains(h.socket) && names.contains(h.wand);
            if alive && h.look == want {
                continue;
            }
            // Rebuilt rig (socket gone) or a new wand: the old one goes.
            if let Ok(mut ec) = commands.get_entity(h.wand) {
                ec.try_despawn();
            }
            commands.entity(vis).try_remove::<HasWand>();
        }
        let Some(socket) = children.iter_descendants(vis).find(|&d| names.get(d).is_ok_and(|n| n.as_str() == SOCKET)) else {
            continue;
        };
        let Some((mesh, style)) = resolve(&mut wands, want) else { continue };
        let mut e = commands.spawn((
            Name::new("Wand"),
            Wand,
            crate::texstream::FullMipsRoot,
            WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(mesh))),
            Transform::IDENTITY,
            ChildOf(socket),
        ));
        if let Some(s) = style {
            e.insert(s);
        }
        let wand = e.id();
        commands.entity(vis).try_insert(HasWand { socket, wand, look: want });
    }
}

/// Points a custom wand's shaft / handle meshes at their style materials as they spawn (and has
/// hlmaterial build them again if it got there first).
fn style_wand_materials(
    mut commands: Commands,
    styled: Query<(Entity, &WandStyle)>,
    new: Query<(Entity, &GltfMaterialName), Added<GltfMaterialName>>,
    parents: Query<&ChildOf>,
) {
    for (e, name) in &new {
        let Some(style) = parents.iter_ancestors(e).find_map(|a| styled.get(a).ok()).map(|s| s.1) else { continue };
        let target = match name.0.as_str() {
            TIP_SLOT => style.tip.clone(),
            HANDLE_SLOT => style.handle.clone(),
            _ => None,
        };
        if let Some(t) = target {
            commands.entity(e).try_insert(GltfMaterialName(t)).try_remove::<crate::hlmaterial::HlApplied>();
        }
    }
}

/// Evidence for "the wand is white": 4 s and 15 s after a wand appears, logs each of its meshes'
/// material name, whether hlmaterial applied it, and the final `StandardMaterial` (base colour
/// and whether the base-colour / normal / metal-rough textures are bound and loaded).
fn probe_wands(
    time: Res<Time>,
    wands: Query<Entity, With<Wand>>,
    children: Query<&Children>,
    meshes: Query<(&GltfMaterialName, Option<&crate::hlmaterial::HlApplied>, &MeshMaterial3d<StandardMaterial>)>,
    mats: Res<Assets<StandardMaterial>>,
    images: Res<Assets<Image>>,
    mut seen: Local<std::collections::HashMap<Entity, (f32, u8)>>,
    parents: Query<&ChildOf>,
    player: Query<(), With<crate::play::PlayerVisual>>,
) {
    let now = time.elapsed_secs();
    seen.retain(|w, _| wands.contains(*w));
    for w in &wands {
        let (t0, stage) = seen.entry(w).or_insert((now, 0));
        let due = [4.0, 15.0].get(*stage as usize).is_some_and(|d| now - *t0 >= *d);
        if !due {
            continue;
        }
        let owner = if std::iter::once(w).chain(parents.iter_ancestors(w)).any(|a| player.contains(a)) { "local" } else { "remote" };
        let mut n = 0;
        for d in children.iter_descendants(w) {
            let Ok((name, applied, m)) = meshes.get(d) else { continue };
            n += 1;
            let tex = |h: &Option<Handle<Image>>| match h {
                None => "none".to_owned(),
                Some(h) => images.get(h).map_or("unloaded".to_owned(), |i| format!("{}x{}", i.width(), i.height())),
            };
            match mats.get(&m.0) {
                Some(s) => info!(
                    "wand probe ({owner}) {w}: mesh {d} material {} hlmaterial-applied {} base_color {:?} base_tex {} normal {} metal_rough {}",
                    name.0,
                    applied.is_some(),
                    s.base_color.to_srgba(),
                    tex(&s.base_color_texture),
                    tex(&s.normal_map_texture),
                    tex(&s.metallic_roughness_texture)
                ),
                None => info!("wand probe ({owner}) {w}: mesh {d} material {} has no StandardMaterial asset", name.0),
            }
        }
        if n > 0 || now - *t0 > 30.0 {
            *stage += 1;
        }
        if n == 0 && now - *t0 > 30.0 {
            warn!("wand probe ({owner}) {w}: no mesh with a material name under the wand after {:.0}s", now - *t0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_material_is_hl_wand_shape() {
        let look = WandLook { tip: 12, handle: 17, ..Default::default() };
        let tex = look.tip_textures().unwrap();
        let j = style_material_json(&style_material("Tip", &look.tip_code().unwrap()), &tex);
        assert_eq!(j["chain"][1]["name"], "MM_Wand");
        assert_eq!(j["chain"][0]["name"], "MI_OpenHL_WandTip_T003_M02");
        assert!(j["textures"]["Diffuse"]["texture"].as_str().unwrap().ends_with("/T_T003_M02_D"));
        assert!(j["textures"]["MRO"]["texture"].as_str().unwrap().ends_with("/T_T003_M02_MRO"));
    }

    #[test]
    fn wand_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((attach_wands, style_wand_materials, probe_wands).chain());
        world.init_resource::<WandAssets>();
        world.init_resource::<Time>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<Image>>();
        schedule.initialize(&mut world).expect("wand systems initialise");
    }
}
