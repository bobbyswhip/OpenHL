//! Capsule radius: ours (0.35 m) vs HL's `BP_Biped_Player.CollisionCylinder.CapsuleRadius` 42 cm, measured
//! on the same geometry (rc94 locomotion stage 6; a recommendation, nothing switched): the narrowest gap
//! a jogging body gets through, HL's castle stair risers at a jog, a 90° corner in a 1 m corridor, and the
//! highest ledge the ground sensor steps onto. The radius rides on `enemy::HitBody` (the movement capsule
//! takes it), so both bodies run the same controller. Prints `RADIUS` rows.

use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::{enemy::HitBody, movement::*};

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y)));
    app
}

fn body(app: &mut App, r: f32, at: Vec3) -> Entity {
    app.world_mut().spawn((Character, HitBody { radius: r, height: CHARACTER_HEIGHT }, Transform::from_translation(at))).id()
}

fn wall(app: &mut App, center: Vec3, half: Vec3) {
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(half.x * 2.0, half.y * 2.0, half.z * 2.0), Transform::from_translation(center)));
}

fn run(app: &mut App, e: Entity, input: PlayerInput, secs: f32) -> Vec<Vec3> {
    *app.world_mut().get_mut::<PlayerInput>(e).unwrap() = input;
    (0..(secs * TICK_HZ as f32) as usize)
        .map(|_| {
            app.update();
            app.world().get::<Position>(e).unwrap().0
        })
        .collect()
}

fn jog(yaw: f32) -> PlayerInput {
    PlayerInput { move_dir: Vec2::Y, yaw, ..default() }
}

/// Does a body of radius `r` jogging -Z get through a `w` m gap in a wall at z = -3?
fn passes_gap(r: f32, w: f32) -> bool {
    let mut app = app();
    let h = Vec3::new(5.0, 1.5, 0.2);
    wall(&mut app, Vec3::new(-(w * 0.5 + h.x), 1.5, -3.0), h);
    wall(&mut app, Vec3::new(w * 0.5 + h.x, 1.5, -3.0), h);
    let e = body(&mut app, r, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, e, PlayerInput::default(), 0.5);
    let p = run(&mut app, e, jog(0.0), 3.0);
    p.last().unwrap().z < -4.0
}

/// HL castle stairs (0.18 m risers, 0.30 m treads, 12 steps) at a jog: slowest speed on the flight and
/// whether the top is reached.
fn stairs(r: f32) -> (f32, bool) {
    let mut app = app();
    let (rise, tread, n) = (0.18f32, 0.30f32, 12);
    for i in 0..n {
        let h = rise * (i + 1) as f32;
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(3.0, h, tread), Transform::from_xyz(0.0, h * 0.5, -2.0 - tread * (i as f32 + 0.5))));
    }
    let top = rise * n as f32;
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(3.0, top, 4.0), Transform::from_xyz(0.0, top * 0.5, -2.0 - tread * n as f32 - 2.0)));
    let e = body(&mut app, r, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, e, PlayerInput::default(), 0.5);
    let p = run(&mut app, e, jog(0.0), 2.5);
    let speeds: Vec<f32> = p.windows(2).filter(|w| w[0].z < -2.3 && w[0].z > -2.0 - tread * n as f32 + 0.3).map(|w| (w[1] - w[0]).with_y(0.0).length() * TICK_HZ as f32).collect();
    let slowest = speeds.iter().copied().fold(f32::MAX, f32::min);
    // Reached the top (the highest feet height along the run: the landing ends 4 m on and the body runs off it).
    let high = p.iter().map(|q| q.y).fold(f32::MIN, f32::max) - FLOAT_HEIGHT;
    (slowest, (high - top).abs() < 0.1)
}

/// A 90° corner in a `w` m corridor: jog -Z 4 m, then turn to -X; does the body get round in 3 s?
fn corner(r: f32, w: f32) -> bool {
    let mut app = app();
    let (t, h) = (0.2, 1.5);
    let half = w * 0.5;
    // Corridor A along -Z (x in ±w/2) from z 1 to the bend at z -6; corridor B along -X (z in -6 ± w/2).
    let span = |a: f32, b: f32| ((a + b) * 0.5, (a - b).abs() * 0.5);
    let (zc, zh) = span(1.0, -6.0 - half - 2.0 * t);
    wall(&mut app, Vec3::new(half + t, h, zc), Vec3::new(t, h, zh)); // A's outer (east) wall
    let (zc, zh) = span(1.0, -6.0 + half);
    wall(&mut app, Vec3::new(-half - t, h, zc), Vec3::new(t, h, zh)); // A's inner (west) wall, up to the bend
    let (xc, xh) = span(half + 2.0 * t, -8.0);
    wall(&mut app, Vec3::new(xc, h, -6.0 - half - t), Vec3::new(xh, h, t)); // B's far (south) wall
    let (xc, xh) = span(-half - 2.0 * t, -8.0);
    wall(&mut app, Vec3::new(xc, h, -6.0 + half + t), Vec3::new(xh, h, t)); // B's near (north) wall
    let e = body(&mut app, r, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, e, PlayerInput::default(), 0.5);
    run(&mut app, e, jog(0.0), 1.4);
    let p = run(&mut app, e, jog(std::f32::consts::FRAC_PI_2), 3.0);
    p.last().unwrap().x < -2.0
}

#[test]
fn capsule_radius_ours_vs_hl() {
    let mut rows = vec![];
    for r in [CAPSULE_RADIUS, 0.42] {
        let gap = (35..=60).map(|k| k as f32 * 0.02).find(|&w| passes_gap(r, w)).unwrap_or(f32::NAN);
        let (slow, top) = stairs(r);
        let c1 = corner(r, 1.0);
        let c09 = corner(r, 0.9);
        rows.push((r, gap, slow, top, c1, c09, sensor_radius(r)));
        println!("RADIUS r {r:.2} m: narrowest gap {gap:.2} m | HL stairs slowest {slow:.2} m/s, top {top} | 1.0 m corner {c1}, 0.9 m corner {c09} | ground-sensor disc {:.3} m", sensor_radius(r));
    }
    let (ours, hl) = (rows[0], rows[1]);
    assert!(ours.1 < hl.1, "a wider capsule needs a wider gap");
    assert!(ours.3 && hl.3, "both climb HL's stairs");
}
