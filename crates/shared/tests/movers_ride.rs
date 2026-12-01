//! Headless ride check for moving dungeon parts (`shared::movers`, dungeon-interact pass): a
//! kinematic platform driven exactly as the server and the client drive a mover's colliders
//! (`Position = placed + Mover::offset(tick)`, `LinearVelocity = Mover::velocity(tick)`, every
//! fixed tick) carries a character standing on it — sideways (a goblin-mine pull platform) and up
//! (a Cairn pillar / a Sanctum raised floor) — without the body sliding off, falling or bouncing.
#![cfg(feature = "net")]

use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::{
    movement::*,
    movers::{Mover, MoverKind},
    worldfx::WorldReact,
};

#[derive(Resource)]
struct Ride {
    def: Mover,
    state: WorldReact,
    placed: Vec3,
    tick: u32,
}

#[derive(Component)]
struct Platform;

fn drive(mut r: ResMut<Ride>, mut q: Query<(&mut Position, &mut LinearVelocity), With<Platform>>) {
    r.tick += 1;
    let t = r.tick as f32;
    let (off, vel) = (r.def.offset(&r.state, t), r.def.velocity(&r.state, t));
    for (mut p, mut v) in &mut q {
        p.0 = r.placed + off;
        v.0 = vel;
    }
}

fn mover(b: Vec3, secs: f32, curve: Vec<(f32, f32, f32, f32, bool)>) -> Mover {
    Mover {
        id: "Test:BP_GM_PullPlatform2".into(),
        kind: MoverKind::Pull,
        root: Vec3::ZERO,
        a: Vec3::ZERO,
        b,
        secs,
        start_s: 0.0,
        curve,
        switches: 1,
        objects: vec![],
        triggers: vec![],
        docks: vec![],
        colliders: vec![],
        level_parts: vec![],
    }
}

fn app(def: Mover) -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    // The floor of the pit, far below: a body that slides off lands here.
    app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y), Transform::from_xyz(0.0, -30.0, 0.0)));
    let placed = Vec3::new(0.0, -0.25, 0.0);
    app.world_mut().spawn((Platform, RigidBody::Kinematic, Collider::cuboid(4.0, 0.5, 4.0), Position(placed), LinearVelocity::ZERO, Transform::from_translation(placed)));
    app.insert_resource(Ride { def, state: WorldReact::default(), placed, tick: 1000 });
    app.add_systems(FixedUpdate, drive);
    let player = app.world_mut().spawn((Character, Transform::from_translation(Vec3::new(0.0, FLOAT_HEIGHT, 0.0)))).id();
    (app, player)
}

/// (feet, grounded) per tick for `secs` with no input.
fn idle(app: &mut App, player: Entity, secs: f32) -> Vec<(Vec3, bool)> {
    (0..(secs * TICK_HZ as f32).round() as usize)
        .map(|_| {
            app.update();
            (app.world().get::<Position>(player).unwrap().0, app.world().get::<Locomotion>(player).unwrap().grounded)
        })
        .collect()
}

fn start(app: &mut App) {
    let mut r = app.world_mut().resource_mut::<Ride>();
    let (tick, b) = (r.tick, r.def.b);
    r.state = r.def.start(&r.state, tick, b);
}

#[test]
fn a_pull_platform_carries_its_rider() {
    // HL's `BP_GM_PullPlatform` timeline is linear: 6 m in 3 s (`PlatformSpeed` 0.33).
    let (mut app, p) = app(mover(Vec3::new(6.0, 0.0, 0.0), 3.0, vec![]));
    let settle = idle(&mut app, p, 1.0);
    assert!(settle.last().unwrap().1, "standing on the platform");
    let x0 = settle.last().unwrap().0.x;
    start(&mut app);
    let ride = idle(&mut app, p, 4.0);
    let (end, grounded) = *ride.last().unwrap();
    let ungrounded = ride.iter().filter(|r| !r.1).count();
    let low = ride.iter().map(|r| r.0.y).fold(f32::MAX, f32::min);
    println!("pull: x {x0:.3} -> {:.3}, y {:.3} (lowest {low:.3}), ungrounded ticks {ungrounded}", end.x, end.y);
    assert!(grounded && ungrounded <= 3, "the rider stays on ({ungrounded} ungrounded ticks)");
    assert!((end.x - x0 - 6.0).abs() < 0.15, "carried the full 6 m: {}", end.x - x0);
    assert!(low > FLOAT_HEIGHT - 0.2, "no sag through the floor: {low}");
}

#[test]
fn a_rising_pillar_lifts_its_rider() {
    // `BP_ControlledObjects`' cubic curve (flat tangents), 3.7 m up in 1 s (`MoveSpeed` 1).
    let (mut app, p) = app(mover(Vec3::new(0.0, 3.7, 0.0), 1.0, vec![(0.0, 0.0, 0.0, 0.0, true), (1.0, 1.0, 0.0, 0.0, true)]));
    idle(&mut app, p, 1.0);
    start(&mut app);
    let ride = idle(&mut app, p, 2.0);
    let (end, grounded) = *ride.last().unwrap();
    let ungrounded = ride.iter().filter(|r| !r.1).count();
    println!("rise: y {:.3}, x {:.3}, ungrounded ticks {ungrounded}", end.y, end.x);
    assert!(grounded, "standing on top at the end");
    assert!((end.y - (3.7 + FLOAT_HEIGHT)).abs() < 0.1, "lifted with it: {}", end.y);
    assert!(end.x.abs() < 0.1, "not pushed sideways: {}", end.x);
}
