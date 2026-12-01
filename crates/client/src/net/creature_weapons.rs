//! Enemy weapons (docs/design/enemies.md §13): HL spawns each enemy's weapon actors from its
//! blueprint's `WeaponComponent` and keeps them *stored* on a prop socket (`prop_back_SKT`,
//! `RightForeArmSocket`, …) until the enemy becomes aware, then draws them into its active hand
//! socket (`prop_hand_r_SKT`). `assets/creature_weapons.ron` carries HL's numbers per kind; this
//! module parents the weapon mesh (decoded from the install with its own materials, like the wand)
//! to the matching bone of the creature's rig, moving it between the stowed mount and the hand as
//! the server's [`CreatureState`] enters / leaves a fight.

use std::{collections::HashMap, path::PathBuf};

use bevy::prelude::*;
use serde::Deserialize;
use shared::enemy::{Creature, CreatureState, Phase};

use super::creatures::CreatureVisual;

/// A vector in the RON file (UE units).
#[derive(Deserialize, Debug, Clone, Copy, Default)]
pub struct V3(pub f32, pub f32, pub f32);

/// Which hand socket a drawn weapon uses (`Biped_Skeleton` sockets, read with `socket_xf`).
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    /// `prop_hand_r_SKT` (on `SKT_RightHand`, identity).
    Right,
    /// `prop_hand_l_SKT` (on `SKT_LeftHand`, yaw 180).
    Left,
    /// `prop_hand_l_SKT_Inverse` (on `SKT_LeftHand`, roll 180): the assassin's second blade.
    LeftInverse,
    /// A weapon worn on the forearm (`RightForeArmSocket`): the katar; always "drawn".
    Worn,
}

/// A socket on a rig bone plus a weapon offset in that socket's space — HL's own numbers, UE units.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub bone: String,
    #[serde(default)]
    pub loc: V3,
    #[serde(default)]
    pub rot: V3,
    #[serde(default)]
    pub offset: V3,
    #[serde(default)]
    pub offset_rot: V3,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct WeaponDef {
    /// HL skeletal mesh package name (`SK_WPN_GOB_SmallSword`).
    pub mesh: String,
    pub hand: Hand,
    /// Where it hangs while its owner is unaware (`None`: always in hand).
    pub stow: Option<Mount>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct KindWeapons {
    pub kind: String,
    /// Substring of HL's EnemyID this entry is for (e.g. `Ranged`); `None` = any.
    #[serde(default)]
    pub def: Option<String>,
    /// Alternatives; the creature's replicated `variant` picks one.
    pub loadout: Vec<Vec<WeaponDef>>,
}

#[derive(Resource, Default, Clone)]
pub struct WeaponTable(pub Vec<KindWeapons>);

fn table_path() -> Option<PathBuf> {
    let mut v = vec![PathBuf::from("assets").join("creature_weapons.ron")];
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        v.push(d.join("assets").join("creature_weapons.ron"));
    }
    v.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("assets").join("creature_weapons.ron"));
    v.into_iter().find(|p| p.is_file())
}

pub fn load_table() -> WeaponTable {
    let Some(p) = table_path() else {
        warn!("creature weapons: assets/creature_weapons.ron not found; enemies are unarmed");
        return WeaponTable::default();
    };
    match std::fs::read_to_string(&p).map_err(anyhow::Error::from).and_then(|t| ron::from_str::<Vec<KindWeapons>>(&t).map_err(anyhow::Error::from)) {
        Ok(v) => WeaponTable(v),
        Err(e) => {
            warn!("creature weapons: {}: {e:#}", p.display());
            WeaponTable::default()
        }
    }
}

impl WeaponTable {
    /// The weapons a creature of `kind` / HL id `def` / replicated `variant` carries.
    pub fn plan(&self, kind: &str, def: &str, variant: u8) -> &[WeaponDef] {
        let Some(e) = self.0.iter().find(|e| e.kind == kind && e.def.as_ref().is_none_or(|d| def.contains(d.as_str()))) else { return &[] };
        if e.loadout.is_empty() {
            return &[];
        }
        &e.loadout[variant as usize % e.loadout.len()]
    }
}

/// UE `FRotator` (degrees; pitch about Y, yaw about Z, roll about X) → quaternion (UE axes).
fn ue_rotator(r: V3) -> Quat {
    let h = std::f32::consts::PI / 360.0;
    let (sp, cp) = ((r.0 % 360.0) * h).sin_cos();
    let (sy, cy) = ((r.1 % 360.0) * h).sin_cos();
    let (sr, cr) = ((r.2 % 360.0) * h).sin_cos();
    Quat::from_xyzw(cr * sp * sy - sr * cp * cy, -cr * sp * cy - sr * cp * sy, cr * cp * sy - sr * sp * cy, cr * cp * cy + sr * sp * sy).normalize()
}

/// A weapon's local transform under its rig bone: the socket (`loc`, `rot`) then HL's offset,
/// composed in UE space and converted exactly as the glb exporter converts bones
/// (`hlassets::export::skeletal::gl_pos` / `gl_quat`: metres, glTF axes).
pub fn mount_transform(m: &Mount) -> Transform {
    let (sq, oq) = (ue_rotator(m.rot), ue_rotator(m.offset_rot));
    let pos = Vec3::new(m.loc.0, m.loc.1, m.loc.2) + sq * Vec3::new(m.offset.0, m.offset.1, m.offset.2);
    let rot = sq * oq;
    Transform { translation: Vec3::new(pos.x, pos.z, pos.y) * 0.01, rotation: Quat::from_xyzw(rot.x, rot.z, rot.y, -rot.w).normalize(), scale: Vec3::ONE }
}

/// The mount a drawn weapon uses.
pub fn hand_mount(h: Hand) -> Mount {
    let m = |bone: &str, rot: V3| Mount { bone: bone.into(), loc: V3::default(), rot, offset: V3::default(), offset_rot: V3::default() };
    match h {
        Hand::Right => m("SKT_RightHand", V3::default()),
        Hand::Left => m("SKT_LeftHand", V3(0.0, 180.0, 0.0)),
        Hand::LeftInverse => m("SKT_LeftHand", V3(180.0, 0.0, 0.0)),
        // HL's katar blueprint: `RightForeArmSocket` (RightForeArm, 11 cm up the arm) and the
        // blade's own relative transform.
        // The blade's own relative rotation from the blueprint; its relative *location* there
        // (-46 cm, i.e. past the elbow) belongs to a component hierarchy we don't reproduce, so only the
        // rotation is applied — to verify on screen (enemies-6).
        Hand::Worn => Mount { bone: "RightForeArm".into(), loc: V3(-11.0, 0.0, 0.0), rot: V3::default(), offset: V3::default(), offset_rot: V3(8.456484, 90.87993, -90.02936) },
    }
}

/// On a weapon entity: which creature visual it belongs to and which weapon of its plan.
#[derive(Component)]
pub struct CreatureWeapon {
    visual: Entity,
    def: WeaponDef,
    drawn: bool,
}

/// Marks a creature visual whose weapons have been spawned.
#[derive(Component)]
struct Armed;

/// `props://` asset per weapon mesh (None: not in the install).
#[derive(Resource, Default)]
struct WeaponMeshes(HashMap<String, Option<String>>);

pub struct CreatureWeaponsPlugin;

impl Plugin for CreatureWeaponsPlugin {
    fn build(&self, app: &mut App) {
        let table = load_table();
        let mut meshes = WeaponMeshes::default();
        for k in &table.0 {
            for w in k.loadout.iter().flatten() {
                meshes.0.entry(w.mesh.clone()).or_insert_with(|| {
                    let p = crate::skel_native::prop_named(&w.mesh);
                    if p.is_none() {
                        warn!("creature weapons: {} ({}) not found in the game install; that weapon isn't drawn", w.mesh, k.kind);
                    }
                    p
                });
            }
        }
        info!("creature weapons: {} kinds ({})", table.0.len(), table.0.iter().map(|k| k.kind.as_str()).collect::<Vec<_>>().join(", "));
        app.insert_resource(table).insert_resource(meshes).add_systems(Update, (spawn_weapons, move_weapons).chain().in_set(super::NetSet));
    }
}

fn in_fight(st: &CreatureState) -> bool {
    matches!(st.phase, Phase::Alert | Phase::Engage | Phase::Flee) || st.phase == Phase::Defeated
}

fn bone_node(root: Entity, bone: &str, children: &Query<&Children>, names: &Query<&Name>) -> Option<Entity> {
    children.iter_descendants(root).find(|&d| names.get(d).is_ok_and(|n| n.as_str() == bone))
}

fn spawn_weapons(
    mut commands: Commands,
    table: Res<WeaponTable>,
    meshes: Res<WeaponMeshes>,
    assets: Res<AssetServer>,
    visuals: Query<(Entity, &CreatureVisual), Without<Armed>>,
    creatures: Query<(&Creature, &CreatureState)>,
    children: Query<&Children>,
    names: Query<&Name>,
) {
    for (v, cv) in &visuals {
        let Ok((c, st)) = creatures.get(cv.data) else { continue };
        let plan = table.plan(&c.kind, &c.def, c.variant);
        if plan.is_empty() {
            commands.entity(v).try_insert(Armed);
            continue;
        }
        // The rig's bones appear once its glTF scene has spawned.
        let drawn = in_fight(st);
        let mut spawned = vec![];
        let mut ready = true;
        for w in plan {
            let mount = if drawn || w.stow.is_none() { hand_mount(w.hand) } else { w.stow.clone().unwrap_or_else(|| hand_mount(w.hand)) };
            let Some(bone) = bone_node(v, &mount.bone, &children, &names) else {
                ready = false;
                break;
            };
            let Some(Some(path)) = meshes.0.get(&w.mesh) else { continue };
            spawned.push((w.clone(), bone, mount, path.clone()));
        }
        if !ready {
            continue;
        }
        for (def, bone, mount, path) in spawned {
            let held = drawn || def.stow.is_none();
            info!("creatures: weapon {} -> {} ({}) on {} [{} / {}]", def.mesh, mount.bone, if held { "drawn" } else { "stowed" }, c.kind, c.def, c.variant);
            commands.spawn((
                Name::new(format!("Weapon {}", def.mesh)),
                CreatureWeapon { visual: v, def, drawn: held },
                WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))),
                mount_transform(&mount),
                ChildOf(bone),
            ));
        }
        commands.entity(v).try_insert(Armed);
    }
}

/// Draw / stow as the owner enters / leaves a fight (HL's `ABL_Enemy_BecomeAwareEquip` / store).
fn move_weapons(
    mut commands: Commands,
    mut weapons: Query<(Entity, &mut CreatureWeapon)>,
    visuals: Query<&CreatureVisual>,
    creatures: Query<&CreatureState>,
    children: Query<&Children>,
    names: Query<&Name>,
) {
    for (e, mut w) in &mut weapons {
        let Ok(cv) = visuals.get(w.visual) else {
            commands.entity(e).try_despawn();
            continue;
        };
        let Ok(st) = creatures.get(cv.data) else { continue };
        let want = in_fight(st) || w.def.stow.is_none();
        if want == w.drawn {
            continue;
        }
        let mount = if want { hand_mount(w.def.hand) } else { w.def.stow.clone().unwrap_or_else(|| hand_mount(w.def.hand)) };
        let Some(bone) = bone_node(w.visual, &mount.bone, &children, &names) else { continue };
        commands.entity(e).try_insert((ChildOf(bone), mount_transform(&mount)));
        w.drawn = want;
    }
}
