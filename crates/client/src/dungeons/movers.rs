//! Moving dungeon parts, client side (`shared::movers`; the server's `dungeon_world` decides and
//! replicates every motion as a `WorldReact` with server-tick timestamps). This only draws and
//! collides what the server says:
//!
//! - **Visuals**: the objects layer draws every moving piece itself (`shared::movers::augment`
//!   rewrote the tier's `objects.json`: the level's static copies are taken over); each mover root
//!   ([`MoverRoot`]) and member object ([`MoverMember`]) is placed at `placed + offset` for the
//!   predicted tick, so a platform the local player rides is drawn where its collider is.
//! - **Collision**: the moving pieces keep their tier colliders (`keep_collider`); those are made
//!   kinematic and follow the same offset at the predicted tick with the motion's velocity, so the
//!   local player's prediction stands on (and is carried by) the platform exactly as the server's
//!   body is.
//!
//! `OPENHL_DUNGEON_MOVERS=0` (both processes): nothing moves.

#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, client::Remote};
use shared::{net::WorldObjectId, worldfx::WorldReact};

use crate::world::LevelCollider;

/// On a mover's objects-layer root: its motion and where the level placed it.
#[derive(Component, Clone)]
pub struct MoverRoot {
    pub def: shared::movers::Mover,
    pub placed: Transform,
}

/// On an object that rides a mover (a child actor, an attached Blueprint, an Accio ring).
#[derive(Component, Clone)]
pub struct MoverMember {
    pub mover: String,
    pub placed: Transform,
}

/// A tier collider this client moves with a mover: (mover id, placed position).
#[derive(Component)]
pub struct MoverDriven {
    mover: String,
    placed: Vec3,
}

pub struct MoversPlugin;

impl Plugin for MoversPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (claim_colliders, drive_visuals).chain().in_set(crate::net::NetSet)).add_systems(FixedUpdate, drive_colliders);
    }
}

/// The replicated motion of every mover we hold a root for.
fn states_of<'a>(roots: impl Iterator<Item = &'a MoverRoot>, states: &'a Query<(&WorldObjectId, &WorldReact), With<Remote>>) -> HashMap<&'a str, (&'a shared::movers::Mover, Option<&'a WorldReact>)> {
    let mut out: HashMap<&str, (&shared::movers::Mover, Option<&WorldReact>)> = roots.map(|r| (r.def.id.as_str(), (&r.def, None))).collect();
    for (id, s) in states {
        if let Some(e) = out.get_mut(id.0.as_str()) {
            e.1 = Some(s);
        }
    }
    out
}

/// The offset of a mover at `t` (rest at `a` until the server says otherwise).
fn offset_at(def: &shared::movers::Mover, s: Option<&WorldReact>, t: f32) -> Vec3 {
    s.map_or(def.a, |s| def.offset(s, t))
}

/// Tier colliders that belong to a mover (streamed in with its tier, maybe after the objects
/// layer) become kinematic [`MoverDriven`] bodies.
fn claim_colliders(
    mut commands: Commands,
    roots: Query<&MoverRoot>,
    new_roots: Query<(), Added<MoverRoot>>,
    added: Query<(), Added<LevelCollider>>,
    colliders: Query<(Entity, crate::world::ColliderPoseData), (With<LevelCollider>, Without<MoverDriven>)>,
) {
    if roots.is_empty() || (new_roots.is_empty() && added.is_empty()) {
        return;
    }
    // Mover collider poses on a 1 m grid.
    let cell = |p: Vec3| p.floor().as_ivec3();
    let mut grid: HashMap<IVec3, Vec<(Vec3, Quat, &str)>> = HashMap::new();
    for r in &roots {
        for (p, q) in &r.def.colliders {
            grid.entry(cell(*p)).or_default().push((*p, *q, r.def.id.as_str()));
        }
    }
    let mut n = 0;
    let mut movers: HashSet<&str> = HashSet::new();
    for (e, (tf, pos, rot)) in &colliders {
        let Some((translation, rotation)) = crate::world::collider_pose(tf, pos, rot) else { continue };
        let c = cell(translation);
        let hit = (-1..=1)
            .flat_map(|x| (-1..=1).flat_map(move |y| (-1..=1).map(move |z| IVec3::new(x, y, z))))
            .filter_map(|d| grid.get(&(c + d)))
            .flatten()
            .find(|(p, q, _)| p.distance_squared(translation) < 0.02 * 0.02 && q.dot(rotation).abs() > 0.9995);
        if let Some((_, _, id)) = hit {
            commands.entity(e).try_insert((MoverDriven { mover: (*id).to_owned(), placed: translation }, RigidBody::Kinematic, LinearVelocity::ZERO, Position(translation), Rotation(rotation)));
            movers.insert(id);
            n += 1;
        }
    }
    if n > 0 {
        info!("dungeon movers: {n} collider(s) driven by {} mover(s)", movers.len());
    }
}

/// Mover roots and their member objects at the predicted tick (+ the fixed-step overstep), so the
/// drawn platform matches the collider the local player stands on.
fn drive_visuals(
    timeline: Option<Res<LocalTimeline>>,
    fixed: Res<Time<Fixed>>,
    states: Query<(&WorldObjectId, &WorldReact), With<Remote>>,
    mut roots: Query<(&MoverRoot, &mut Transform), Without<MoverMember>>,
    mut members: Query<(&MoverMember, &mut Transform), Without<MoverRoot>>,
) {
    let Some(timeline) = timeline else { return };
    if roots.is_empty() {
        return;
    }
    let t = timeline.tick().0 as f32 + fixed.overstep_fraction();
    let mut offsets: HashMap<String, Vec3> = HashMap::new();
    {
        let by = states_of(roots.iter().map(|(r, _)| r), &states);
        for (id, (def, s)) in by {
            offsets.insert(id.to_owned(), offset_at(def, s, t));
        }
    }
    for (r, mut tf) in &mut roots {
        let want = r.placed.translation + offsets.get(&r.def.id).copied().unwrap_or(r.def.a);
        if tf.translation != want {
            tf.translation = want;
        }
    }
    for (m, mut tf) in &mut members {
        let Some(off) = offsets.get(&m.mover) else { continue };
        let want = m.placed.translation + *off;
        if tf.translation != want {
            tf.translation = want;
        }
    }
}

/// The kinematic colliders follow the motion every physics tick at the predicted tick, with its
/// velocity (tnua carries a body standing on a moving kinematic floor).
fn drive_colliders(
    timeline: Option<Res<LocalTimeline>>,
    states: Query<(&WorldObjectId, &WorldReact), With<Remote>>,
    roots: Query<&MoverRoot>,
    mut driven: Query<(&MoverDriven, &mut Position, Option<&mut LinearVelocity>)>,
) {
    let Some(timeline) = timeline else { return };
    if roots.is_empty() || driven.is_empty() {
        return;
    }
    let t = timeline.tick().0 as f32;
    let by = states_of(roots.iter(), &states);
    for (d, mut pos, lv) in &mut driven {
        let Some((def, s)) = by.get(d.mover.as_str()) else { continue };
        let want = d.placed + offset_at(def, *s, t);
        let vel = s.map_or(Vec3::ZERO, |s| def.velocity(s, t));
        if pos.0.distance_squared(want) > 1e-10 {
            pos.0 = want;
        }
        if let Some(mut lv) = lv
            && lv.0 != vel
        {
            lv.0 = vel;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three systems' queries (collider poses vs driven positions, roots vs members) don't
    /// conflict.
    #[test]
    fn mover_systems_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(claim_colliders);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(drive_visuals);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(drive_colliders);
        s.initialize(&mut w);
    }
}
