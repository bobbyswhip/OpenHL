//! Lean physics transform sync (the hall profile, gameplay agent v2, 2026-10-06).
//!
//! Before every physics step, avian runs a full Bevy transform propagation:
//! `mark_dirty_trees`, `propagate_parent_transforms` and `sync_simple_transforms`. That covers
//! the whole world, including every animated skeleton bone. The windowed client runs ~1.8 fixed
//! ticks per frame, so it re-propagated the world about twice a frame on top of `PostUpdate`'s own
//! pass. perf-1 measured 8.3 ms/frame; render-65's hall trace still showed `mark_dirty_trees`
//! 0.47 ms plus propagation.
//!
//! Avian needs the propagation for one reason only: [`transform_to_position`] reads
//! `GlobalTransform` for every entity with `Position` / `Rotation`. A `Position` not written since
//! the last physics tick is reset to its `GlobalTransform`. A stale `GlobalTransform` (from the last
//! `PostUpdate`) would therefore pull a body back to last frame's pose on a frame's second tick.
//! So instead of propagating everything, [`sync_physics_globals`] refreshes `GlobalTransform` only
//! for entities that carry `Position` + `Rotation` and whose `Transform` changed. That is
//! avian's own `position_to_transform` writes, plus anything moved by `Transform` (door colliders).
//! Statics spawned transform-free (most level colliders) are not visited at all.
//!
//! [`transform_to_position`]: avian3d::physics_transform::transform_to_position
//! `OPENHL_PHYS_PROPAGATE=1` restores avian's stock propagation.

use avian3d::{
    physics_transform::{PhysicsTransformConfig, PhysicsTransformSystems},
    prelude::*,
};
use bevy::prelude::*;

pub struct LeanPhysicsTransformPlugin;

/// Stock avian propagation requested (`OPENHL_PHYS_PROPAGATE=1`).
pub fn stock() -> bool {
    std::env::var("OPENHL_PHYS_PROPAGATE").is_ok_and(|v| v == "1")
}

impl Plugin for LeanPhysicsTransformPlugin {
    fn build(&self, app: &mut App) {
        if stock() {
            return;
        }
        app.insert_resource(PhysicsTransformConfig { propagate_before_physics: false, ..default() })
            .add_systems(FixedPostUpdate, sync_physics_globals.in_set(PhysicsTransformSystems::Propagate));
    }
}

/// `GlobalTransform` = the `Transform` chain, for physics-posed entities whose `Transform` changed.
type MovedPoses<'w, 's> = Query<'w, 's, (&'static Transform, &'static mut GlobalTransform, Option<&'static ChildOf>), (With<Position>, With<Rotation>, Changed<Transform>)>;

pub fn sync_physics_globals(
    mut moved: MovedPoses,
    parents: Query<(&Transform, Option<&ChildOf>)>,
) {
    for (tf, mut global, parent) in &mut moved {
        let mut g = GlobalTransform::from(*tf);
        let mut next = parent.map(ChildOf::parent);
        // (Rare: a posed child; the same walk avian's insert hook does.)
        while let Some(p) = next {
            let Ok((ptf, pp)) = parents.get(p) else { break };
            g = GlobalTransform::from(*ptf) * g;
            next = pp.map(ChildOf::parent);
        }
        if *global != g {
            *global = g;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};

    use super::*;
    use crate::movement::*;

    /// A walking character plus a pose-only entity, three fixed ticks per frame (the hall's
    /// catch-up): returns the character's path and the pose-only entity's final position.
    fn run(mode: u8) -> (Vec<Vec3>, Vec3) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(3.0 / TICK_HZ)));
        match mode {
            1 => {
                app.add_plugins(LeanPhysicsTransformPlugin);
            }
            // Propagation off with no sync: the hazard this module exists for.
            2 => {
                app.insert_resource(PhysicsTransformConfig { propagate_before_physics: false, ..default() });
            }
            _ => {}
        }
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y), Position(Vec3::ZERO), Rotation::default()));
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(1.0, 2.0, 1.0), Transform::from_xyz(0.0, 1.0, -6.0)));
        let p = app.world_mut().spawn((Character, Transform::from_translation(Vec3::Y * (FLOAT_HEIGHT + 0.05)))).id();
        // A replicated-style pose with no body, written once: must behave as under stock avian.
        let q = app.world_mut().spawn((Position(Vec3::ZERO), Rotation::default(), Transform::default())).id();
        let mut path = vec![];
        for f in 0..60 {
            if f == 10 {
                app.world_mut().get_mut::<Position>(q).unwrap().0 = Vec3::new(3.0, 0.0, 4.0);
            }
            let yaw = if f < 30 { 0.0 } else { 1.2 };
            *app.world_mut().get_mut::<PlayerInput>(p).unwrap() = PlayerInput { move_dir: Vec2::Y, yaw, ..default() };
            app.update();
            path.push(app.world().get::<Position>(p).unwrap().0);
        }
        (path, app.world().get::<Position>(q).unwrap().0)
    }

    #[test]
    fn lean_sync_matches_stock_propagation() {
        let (stock, sq) = run(0);
        let (lean, lq) = run(1);
        let (bare, _) = run(2);
        assert!(stock.iter().zip(&bare).any(|(a, b)| a.distance(*b) > 0.05), "propagation off without the sync must diverge (else this test proves nothing)");
        assert!(stock.last().unwrap().distance(stock[5]) > 3.0, "the character walked: {:?}", stock.last());
        for (i, (a, b)) in stock.iter().zip(&lean).enumerate() {
            assert!(a.distance(*b) < 1e-4, "frame {i}: stock {a} lean {b}");
        }
        assert!(lq.distance(sq) < 1e-5, "a pose-only entity ends where stock leaves it: stock {sq} lean {lq}");
    }
}
