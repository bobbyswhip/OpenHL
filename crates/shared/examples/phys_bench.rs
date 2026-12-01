//! Dev-only physics cost bench (the hall profile's client FixedMain, gameplay agent v2): one walking
//! character among N transform-free static colliders, timing each 60 Hz tick.
//!
//! ```text
//! cargo run --release -p shared --example phys_bench -- [statics=40000] [ticks=600]
//! ```
//! `OPENHL_SUBSTEPS=n` overrides the movement plugin's substep count; `OPENHL_BONES=n` adds n
//! animated transform-only entities (skeleton chains of 60, every bone moved each tick, like the
//! windowed client's NPC skeletons); `OPENHL_LEAN=1` adds the client's `phys_sync::LeanPhysicsTransformPlugin`.

use std::time::{Duration, Instant};

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::movement::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(40_000);
    let ticks: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(600);
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    if let Some(n) = std::env::var("OPENHL_SUBSTEPS").ok().and_then(|v| v.parse().ok()) {
        app.insert_resource(SubstepCount(n));
    }
    if std::env::var("OPENHL_LEAN").is_ok_and(|v| v == "1") {
        app.add_plugins(shared::phys_sync::LeanPhysicsTransformPlugin);
    }
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y), Position(Vec3::ZERO), Rotation::default()));
    // Statics on a grid around the walk (a hall's benches / pillars, then the rest of the castle).
    let side = (n as f32).sqrt().ceil() as usize;
    for i in 0..n {
        let (x, z) = ((i % side) as f32 * 3.0 - side as f32 * 1.5, (i / side) as f32 * 3.0 - side as f32 * 1.5);
        let at = Vec3::new(x + 1.5, 0.5, z + 1.5);
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(0.8, 1.0, 0.8), Position(at), Rotation::default()))
            .remove::<(Transform, GlobalTransform, bevy::transform::components::TransformTreeChanged)>();
    }
    let bones: usize = std::env::var("OPENHL_BONES").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut animated = vec![];
    for c in 0..bones.div_ceil(60) {
        let mut parent = app.world_mut().spawn(Transform::from_xyz(c as f32, 0.0, -50.0)).id();
        for _ in 0..60 {
            parent = app.world_mut().spawn((Transform::from_xyz(0.0, 0.05, 0.0), ChildOf(parent))).id();
            animated.push(parent);
        }
    }
    let p = app.world_mut().spawn((Character, Transform::from_translation(Vec3::Y * (FLOAT_HEIGHT + 0.05)))).id();
    for _ in 0..60 {
        app.update();
    }
    let mut ms = Vec::with_capacity(ticks);
    for t in 0..ticks {
        let yaw = (t / 120) as f32 * std::f32::consts::FRAC_PI_2;
        *app.world_mut().get_mut::<PlayerInput>(p).unwrap() = PlayerInput { move_dir: Vec2::Y, yaw, ..default() };
        for (k, &e) in animated.iter().enumerate() {
            app.world_mut().get_mut::<Transform>(e).unwrap().rotation = Quat::from_rotation_y((t + k) as f32 * 0.01);
        }
        let t0 = Instant::now();
        app.update();
        ms.push(t0.elapsed().as_secs_f32() * 1000.0);
    }
    ms.sort_by(f32::total_cmp);
    let mean = ms.iter().sum::<f32>() / ms.len() as f32;
    let substeps = app.world().resource::<SubstepCount>().0;
    println!(
        "phys_bench: {n} statics, {bones} bones, substeps {substeps}: tick mean {mean:.3} ms, p50 {:.3}, p99 {:.3}, max {:.3} | end {:?}",
        ms[ms.len() / 2],
        ms[ms.len() * 99 / 100],
        ms[ms.len() - 1],
        app.world().get::<Position>(p).unwrap().0
    );
}
