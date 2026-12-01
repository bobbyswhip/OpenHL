//! Open-world dungeons, client side (docs/design/dungeons-open-world.md): applying the server's
//! shared puzzle state onto this client's own copies of a dungeon's objects, and the bot hooks.
//!
//! - **Gates** ([`apply_locks`]): a puzzle-locked door / gate replicates `NetLocked(true)` until
//!   its puzzle is solved. `net::doors` applies lock *changes* only, and a dungeon's objects
//!   stream in after the room's entities arrive, so this re-applies the current lock to any
//!   object that appears later (a locked door / gate never opens on approach).
//! - **Bots** ([`PendingUseId`]): `useid <object id>` sends the `ObjectUseRequest` an E press on
//!   that object would (headless bots have no objects to press E on).
//! - **Logs** ([`log_state`]): every replicated dungeon piece's change (spell doors, braziers,
//!   gates, chests) and the creatures in view, so headless runs can be compared side by side.

use std::collections::{HashMap, HashSet};

use bevy::{camera::primitives::MeshAabb, prelude::*};
use lightyear::prelude::{Connected, MessageReceiver, MessageSender, client::Remote};
use shared::{
    enemy::Creature,
    net::{ChestLooted, InteractState as NetState, NetLocked, ObjectUseRequest, PlayerWorld, ReliableChannel, WorldObjectId},
};

use crate::camera::LocalPlayer;

/// `useid <object id>` bot steps (no OS input: the same posture as `collect::PendingUse`).
#[derive(Resource, Default)]
pub struct PendingUseId(pub Vec<String>);

pub fn send_use_ids(mut pending: ResMut<PendingUseId>, mut client: Query<&mut MessageSender<ObjectUseRequest>, (With<crate::net::NetClient>, With<Connected>)>) {
    if pending.0.is_empty() {
        return;
    }
    let Ok(mut tx) = client.single_mut() else { return };
    for id in pending.0.drain(..) {
        info!("dungeon-net: use {id}");
        tx.send::<ReliableChannel>(ObjectUseRequest(id));
    }
}

/// Re-applies the replicated locks of a dungeon's gates onto objects that stream in later.
pub fn apply_locks(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    server: Query<(&WorldObjectId, &NetLocked), With<Remote>>,
    mut local: Query<(&crate::objects::WorldObject, &mut crate::objects::InteractState)>,
    me: Query<&PlayerWorld, With<LocalPlayer>>,
) {
    let now = time.elapsed_secs();
    if now < *next || !me.iter().any(|w| matches!(w, PlayerWorld::Dungeon(_))) {
        return;
    }
    *next = now + 0.5;
    let want: HashMap<&str, bool> = server.iter().map(|(id, l)| (id.0.as_str(), l.0)).collect();
    if want.is_empty() {
        return;
    }
    for (obj, mut st) in &mut local {
        if let Some(&locked) = want.get(obj.id.as_str())
            && st.locked != locked
        {
            st.locked = locked;
            if locked {
                st.open = false;
            }
            st.revision += 1;
            info!("dungeon-net: {} {} (server)", obj.id, if locked { "locked" } else { "unlocked" });
        }
    }
}

/// A locked dungeon *gate* (portcullis-style `gate` family) blocks the predicted local player the
/// way the server's blocker does: one static box over its pieces while the replicated lock is on.
/// (Locked `door`-family gates already do, through `net::doors::locked_door_layers`.)
pub fn gate_blockers(
    mut commands: Commands,
    gates: Query<(Entity, &crate::objects::WorldObject, &crate::objects::InteractState)>,
    children: Query<&Children>,
    meshes_q: Query<(&Mesh3d, &GlobalTransform)>,
    meshes: Res<Assets<Mesh>>,
    mut blockers: Local<HashMap<Entity, Entity>>,
) {
    blockers.retain(|obj, b| {
        let keep = gates.get(*obj).is_ok_and(|(_, o, st)| o.family == "gate" && st.locked && !st.open);
        if !keep {
            commands.entity(*b).try_despawn();
        }
        keep
    });
    for (e, obj, st) in &gates {
        if obj.family != "gate" || !st.locked || st.open || blockers.contains_key(&e) {
            continue;
        }
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for d in children.iter_descendants(e) {
            let Ok((m, gt)) = meshes_q.get(d) else { continue };
            let Some(aabb) = meshes.get(&m.0).and_then(|m| m.compute_aabb()) else { continue };
            let (c, h) = (Vec3::from(aabb.center), Vec3::from(aabb.half_extents));
            for i in 0..8 {
                let corner = c + h * Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 });
                let w = gt.transform_point(corner);
                lo = lo.min(w);
                hi = hi.max(w);
            }
        }
        if lo.x > hi.x {
            continue; // its meshes haven't loaded yet: try again next frame
        }
        let size = (hi - lo).max(Vec3::splat(0.1));
        let b = commands
            .spawn((Name::new(format!("Dungeon gate blocker {}", obj.id)), avian3d::prelude::RigidBody::Static, avian3d::prelude::Collider::cuboid(size.x, size.y, size.z), Transform::from_translation((lo + hi) * 0.5)))
            .id();
        info!("dungeon-net: {} blocks (locked gate)", obj.id);
        blockers.insert(e, b);
    }
}

/// G39: a dungeon spell door with no level colliders (HL's skeletal `BP_MagicJailDoor`,
/// `BP_TrickWall`) blocks the predicted local player while the server says it is shut — the
/// mirror of `server::dungeon_world`'s sealed-door blockers (its pieces' bind-pose bounds, thin
/// sides padded to 0.3 m), so prediction and the authoritative body agree.
pub fn sealed_door_blockers(
    mut commands: Commands,
    doors: Query<(Entity, &crate::objects::WorldObject, &crate::spelldoors::SpellDoor)>,
    server: Query<(&WorldObjectId, &NetState), With<Remote>>,
    me: Query<&PlayerWorld, With<LocalPlayer>>,
    children: Query<&Children>,
    meshes_q: Query<(&Mesh3d, &GlobalTransform)>,
    meshes: Res<Assets<Mesh>>,
    mut blockers: Local<HashMap<Entity, Entity>>,
) {
    let in_dungeon = me.iter().any(|w| matches!(w, PlayerWorld::Dungeon(_)));
    let open: HashMap<&str, bool> = if in_dungeon { server.iter().map(|(id, st)| (id.0.as_str(), st.open)).collect() } else { HashMap::new() };
    let shut = |e: Entity| doors.get(e).is_ok_and(|(_, o, d)| d.colliders.is_empty() && open.get(o.id.as_str()) == Some(&false));
    blockers.retain(|door, b| {
        let keep = shut(*door);
        if !keep {
            commands.entity(*b).try_despawn();
        }
        keep
    });
    for (e, obj, _) in &doors {
        if blockers.contains_key(&e) || !shut(e) {
            continue;
        }
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for d in children.iter_descendants(e) {
            let Ok((m, gt)) = meshes_q.get(d) else { continue };
            let Some(aabb) = meshes.get(&m.0).and_then(|m| m.compute_aabb()) else { continue };
            let (c, h) = (Vec3::from(aabb.center), Vec3::from(aabb.half_extents));
            for i in 0..8 {
                let corner = c + h * Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 });
                let w = gt.transform_point(corner);
                lo = lo.min(w);
                hi = hi.max(w);
            }
        }
        if lo.x > hi.x {
            continue; // its meshes haven't loaded yet: try again next frame
        }
        let size = (hi - lo).max(Vec3::splat(0.3));
        let b = commands
            .spawn((Name::new(format!("Dungeon sealed-door blocker {}", obj.id)), avian3d::prelude::RigidBody::Static, avian3d::prelude::Collider::cuboid(size.x, size.y, size.z), Transform::from_translation((lo + hi) * 0.5)))
            .id();
        info!("dungeon-net: {} blocks (sealed door)", obj.id);
        blockers.insert(e, b);
    }
}

/// Diagnostics for dungeon-3 (VRAM across world swaps): every change in the set of directional
/// lights (shadow maps are allocated per shadow-casting directional light per view; the
/// dungeon-2 breakdown showed `directional_light_shadow_map_texture` ×1 → ×2 → ×4 over two swaps).
pub fn log_directional_lights(lights: Query<(Entity, &DirectionalLight, Option<&Name>)>, mut last: Local<String>) {
    let mut v: Vec<String> = lights.iter().map(|(e, l, n)| format!("{}{}@{:?}", n.map_or("unnamed", |n| n.as_str()), if l.shadow_maps_enabled { "(shadows)" } else { "" }, e)).collect();
    v.sort();
    let now = v.join(", ");
    if now != *last {
        info!("dungeon-net: directional lights: {} [{now}]", v.len());
        *last = now;
    }
}

/// Logs the replicated dungeon state this client receives (changes only) and, every 5 s while in
/// a dungeon, the creatures it can see.
pub fn log_state(
    time: Res<Time<Real>>,
    states: Query<(&WorldObjectId, &NetState, Option<&NetLocked>), (With<Remote>, Or<(Changed<NetState>, Changed<NetLocked>)>)>,
    creatures: Query<(&Creature, Option<&shared::combat::PlayerId>)>,
    me: Query<&PlayerWorld, With<LocalPlayer>>,
    mut last_world: Local<Option<PlayerWorld>>,
    mut next: Local<f32>,
    mut seen: Local<HashSet<String>>,
) {
    let world = me.iter().next().cloned();
    if world != *last_world {
        info!("dungeon-net: now in {:?}", world);
        last_world.clone_from(&world);
    }
    if !matches!(world, Some(PlayerWorld::Dungeon(_))) {
        return;
    }
    for (id, st, locked) in &states {
        info!("dungeon-net: {} open={} looted={} progress={:.1}{}", id.0, st.open, st.looted, st.progress, locked.map_or(String::new(), |l| format!(" locked={}", l.0)));
    }
    let now = time.elapsed_secs();
    if now >= *next {
        *next = now + 5.0;
        // Kind and server id (the low bits of its `PlayerId`): two clients listing the same ids
        // see the same bodies.
        let mut list: Vec<String> = creatures.iter().map(|(c, id)| format!("{}#{}", c.def, id.map_or(0, |i| i.0 & 0xffff))).collect();
        list.sort();
        let fresh = list.iter().filter(|d| seen.insert(d.split('#').next().unwrap_or(d).to_owned())).count();
        info!("dungeon-net: {} creature(s) in view{}: {}", list.len(), if fresh > 0 { format!(" ({fresh} new kinds)") } else { String::new() }, list.join(", "));
    }
}

/// Headless bots only (the windowed client's `collect` module owns this message there).
pub fn log_chests(mut rx: Query<&mut MessageReceiver<ChestLooted>, With<crate::net::NetClient>>) {
    for mut r in &mut rx {
        for c in r.receive() {
            info!("dungeon-net: looted {}: {:?}", c.id, c.items);
        }
    }
}

/// Headless bots: the `dungeon` / `dungeonexit` / `useid` steps and the state logs (the
/// windowed client gets the same from [`super::DungeonsPlugin`]).
pub struct DungeonNetPlugin;

impl Plugin for DungeonNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PendingUseId>()
            .init_resource::<super::travel::PendingDungeon>()
            .add_message::<super::markers::DungeonEnterInput>()
            .add_systems(Update, (super::travel::send_requests, send_use_ids, log_state, log_chests).in_set(crate::net::NetSet));
    }
}
