//! Spell doors, client side (`server::spelldoors`; docs/design/spell-world-interactions.md
//! "Spell doors"): our copies of HL's Depulso doors and Revelio hidden ways follow the server's
//! `InteractState` — leaves swing on their hinges (to the side in `progress`), statues / walls
//! sink, panels part, trick walls fade (HL's frame-vanish sparkle) — and their level colliders
//! stop blocking while open. A change seen live animates over [`OPEN_SECS`]; on first sight (late
//! join, streamed in) an open door opens over the same time.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::client::Remote;
use serde_json::Value;
use shared::net::{InteractState as NetState, WorldObjectId};

use crate::{objects::WorldObject, world::LevelCollider};

/// How long a door takes to open / close (s).
const OPEN_SECS: f32 = 1.2;
const VANISH: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_Lumos_FrameVanish";
const SFX_REVEAL: &str = "/Game/WWise/Events/Spells/Revelio/revelio_hidden_object_highlighted_motion";

#[derive(Clone, Debug)]
pub enum PieceMove {
    /// Swing `yaw_deg` (× the side) about a vertical axis through `hinge` (root-local).
    Swing { hinge: Vec3, yaw_deg: f32 },
    /// Move by `by` (root-local).
    Offset { by: Vec3 },
    /// Fade out.
    Hide,
}

#[derive(Clone, Debug)]
pub struct Piece {
    pub part: String,
    pub rest: Transform,
    pub mv: PieceMove,
}

/// On a `spell_door` object root (built at spawn by `objects`).
#[derive(Component, Clone, Debug)]
pub struct SpellDoor {
    pub revelio: bool,
    pub pieces: Vec<Piece>,
    /// The pieces' level-collider transforms (world).
    pub colliders: Vec<Transform>,
}

#[derive(Component, Default)]
struct DoorView {
    open: bool,
    side: f32,
    /// 0 shut … 1 open.
    t: f32,
    colliders_off: bool,
    seen: bool,
}

/// `params.spell_door` → a [`SpellDoor`] (pieces in root-local space).
pub fn from_params(sp: &Value, parts: &[crate::objects::data::PartJson], root_inv: bevy::math::Affine3A) -> Option<SpellDoor> {
    let local = |p: &crate::objects::data::PartJson| Transform::from_matrix(Mat4::from(root_inv * crate::objects::data::tf(&p.t).compute_affine()));
    let find = |n: &str| parts.iter().find(|p| p.name == n);
    let mut pieces = vec![];
    let mut colliders = vec![];
    for pc in sp.get("pieces").and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = pc.get("part").and_then(Value::as_str) else { continue };
        let Some(p) = find(name) else { continue };
        let rest = local(p);
        let v3 = |k: &str| pc.get(k).and_then(Value::as_array).map(|a| Vec3::new(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32));
        let mv = if let Some(h) = pc.get("hinge").and_then(Value::as_str).and_then(find) {
            PieceMove::Swing { hinge: local(h).translation, yaw_deg: pc.get("yaw_deg").and_then(Value::as_f64).unwrap_or(90.0) as f32 }
        } else if let Some(by) = v3("offset") {
            // World metres → root-local (the root may be turned / scaled).
            PieceMove::Offset { by: root_inv.transform_vector3(by) }
        } else if let Some(lo) = v3("local_offset") {
            PieceMove::Offset { by: rest.rotation * lo }
        } else {
            PieceMove::Hide
        };
        if let Some(lt) = p.level_t.as_deref().and_then(crate::world::parse_tf) {
            colliders.push(lt);
        }
        pieces.push(Piece { part: name.to_owned(), rest, mv });
    }
    (!pieces.is_empty()).then(|| SpellDoor { revelio: sp.get("trigger").and_then(Value::as_str) == Some("revelio"), pieces, colliders })
}

pub struct SpellDoorsPlugin;

impl Plugin for SpellDoorsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (apply_state, animate, sync_colliders).chain().in_set(crate::net::NetSet));
    }
}

/// The server's latest state per door id. A dungeon's door entities replicate the moment we
/// enter its room (at once, shut) — usually seconds before the swapped-in world has streamed
/// its objects — and a door can even change before its object exists (testqueue dungeon-3: the
/// jail door opened 3 s before `Castle_Dungeon_10` finished loading and never moved on the
/// client). So the state is remembered and bound when the object spawns; a change after that is
/// a live change.
fn apply_state(
    mut commands: Commands,
    server: Query<(&WorldObjectId, &NetState), (With<Remote>, Changed<NetState>)>,
    mut doors: Query<(&WorldObject, &mut DoorView), With<SpellDoor>>,
    fresh: Query<(Entity, &WorldObject), (With<SpellDoor>, Without<DoorView>)>,
    mut known: Local<std::collections::HashMap<String, (bool, f32)>>,
) {
    for (id, st) in &server {
        known.insert(id.0.clone(), (st.open, st.progress));
        let Some((_, mut v)) = doors.iter_mut().find(|(o, _)| o.id == id.0) else { continue };
        if v.open != st.open {
            v.open = st.open;
            if st.progress != 0.0 {
                v.side = st.progress.signum();
            }
            info!("spelldoors: {} {}", id.0, if st.open { "opens" } else { "closes" });
        }
    }
    for (e, o) in &fresh {
        let Some(&(open, progress)) = known.get(&o.id) else { continue };
        // Shut: bound silently. Open: the late joiner / streamed-in case, a 1.2 s opening.
        commands.entity(e).try_insert(DoorView { open, side: if progress != 0.0 { progress.signum() } else { 1.0 }, t: 0.0, colliders_off: false, seen: false });
        info!("spelldoors: {} {} (first sight)", o.id, if open { "open" } else { "shut" });
    }
}

#[allow(clippy::too_many_arguments)]
fn animate(
    mut commands: Commands,
    time: Res<Time>,
    lib: Res<crate::spellvfx::Library>,
    mut cache: ResMut<crate::worldfx::EventCache>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    mut doors: Query<(&SpellDoor, &mut DoorView, &GlobalTransform, &Children)>,
    mut parts: Query<(&crate::objects::ObjectPart, &mut Transform, &mut Visibility)>,
) {
    for (door, mut v, gt, kids) in &mut doors {
        let want = if v.open { 1.0 } else { 0.0 };
        if v.t == want && v.seen {
            continue;
        }
        let was = v.t;
        v.t = if v.t < want { (v.t + time.delta_secs() / OPEN_SECS).min(want) } else { (v.t - time.delta_secs() / OPEN_SECS).max(want) };
        v.seen = true;
        if was == 0.0 && v.t > 0.0 {
            let at = gt.translation() + Vec3::Y;
            if door.revelio {
                crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_REVEAL, at);
                if door.pieces.iter().any(|p| matches!(p.mv, PieceMove::Hide)) {
                    crate::spellvfx::play_system(&mut commands, &lib, VANISH, at, Vec3::Y, None);
                }
            }
        }
        let k = shared::worldfx::ease_in_out(v.t);
        for &c in kids {
            let Ok((op, mut tf, mut vis)) = parts.get_mut(c) else { continue };
            let Some(pc) = door.pieces.iter().find(|p| p.part == op.name) else { continue };
            match pc.mv {
                PieceMove::Swing { hinge, yaw_deg } => {
                    let r = Quat::from_rotation_y((yaw_deg * v.side * k).to_radians());
                    *tf = Transform { translation: hinge + r * (pc.rest.translation - hinge), rotation: r * pc.rest.rotation, scale: pc.rest.scale };
                }
                PieceMove::Offset { by } => {
                    *tf = Transform { translation: pc.rest.translation + by * k, ..pc.rest };
                }
                PieceMove::Hide => {
                    let hide = v.t >= 0.5;
                    let want = if hide { Visibility::Hidden } else { Visibility::Inherited };
                    if *vis != want {
                        *vis = want;
                    }
                }
            }
        }
    }
}

fn sync_colliders(mut commands: Commands, mut doors: Query<(&SpellDoor, &mut DoorView)>, colliders: Query<(Entity, crate::world::ColliderPoseData, Has<ColliderDisabled>), With<LevelCollider>>, added: Query<(), Added<LevelCollider>>) {
    let any_new = !added.is_empty();
    for (door, mut v) in &mut doors {
        if door.colliders.is_empty() {
            continue;
        }
        let off = v.open;
        if off == v.colliders_off && !(off && any_new) {
            continue;
        }
        v.colliders_off = off;
        for (e, (tf, pos, rot), disabled) in &colliders {
            // Tier colliders are transform-free (`world::collider_pose`).
            let Some((translation, rotation)) = crate::world::collider_pose(tf, pos, rot) else { continue };
            if !door.colliders.iter().any(|p| p.translation.distance_squared(translation) < 0.02 * 0.02 && p.rotation.dot(rotation).abs() > 0.9995) {
                continue;
            }
            if off && !disabled {
                commands.entity(e).try_insert(ColliderDisabled);
            } else if !off && disabled {
                commands.entity(e).try_remove::<ColliderDisabled>();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Startup safety: the collider sync (now reading `world::ColliderPoseData`) has no access conflict.
    #[test]
    fn sync_colliders_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(sync_colliders);
        s.initialize(&mut w);
    }

    fn door(w: &mut World, id: &str) -> Entity {
        w.spawn((WorldObject { id: id.into(), class: "BP_MagicJailDoor".into(), family: "spell_door".into(), layer: 50 }, SpellDoor { revelio: false, pieces: vec![], colliders: vec![] })).id()
    }

    /// testqueue dungeon-3: the dungeon's door states replicate before its objects stream in
    /// (and one opened before then). The state is bound on spawn; a later change is live.
    #[test]
    fn state_that_arrives_before_the_object_is_kept() {
        let mut w = World::new();
        let mut s = Schedule::default();
        s.add_systems(apply_state);
        s.initialize(&mut w).expect("apply_state initialises (no B0001)");
        let net = w.spawn((Remote, WorldObjectId("D:Jail".into()), NetState { open: false, looted: false, progress: 1.0 })).id();
        s.run(&mut w); // no object yet
        let d = door(&mut w, "D:Jail");
        s.run(&mut w);
        assert!(!w.get::<DoorView>(d).expect("bound on spawn").open);
        w.get_mut::<NetState>(net).unwrap().open = true;
        s.run(&mut w);
        assert!(w.get::<DoorView>(d).unwrap().open, "a live change after spawn");
        // Opened before its object existed: open on spawn.
        let net2 = w.spawn((Remote, WorldObjectId("D:Moth".into()), NetState { open: false, looted: false, progress: 1.0 })).id();
        s.run(&mut w);
        w.get_mut::<NetState>(net2).unwrap().open = true;
        s.run(&mut w);
        let d2 = door(&mut w, "D:Moth");
        s.run(&mut w);
        assert!(w.get::<DoorView>(d2).unwrap().open);
    }

    #[test]
    fn plugin_systems_initialise() {
        let mut w = World::new();
        w.init_resource::<Time>();
        let mut s = Schedule::default();
        s.add_systems((apply_state, sync_colliders).chain());
        s.initialize(&mut w).expect("spelldoors systems initialise");
    }
}
