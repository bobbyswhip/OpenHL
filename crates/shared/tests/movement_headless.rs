//! Runs the movement sim the way the server will: no window, no renderer,
//! manual 60 Hz ticks. Checks gait speeds, jump apex and stair climbing.

use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::movement::*;

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        TransformPlugin,
        PhysicsPlugins::default(),
        MovementPlugin,
    ))
    .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    // avian's collider cache (feature `collider-from-mesh`, on by default) listens for mesh asset events.
    app.init_asset::<Mesh>();
    // `App::run` would do this; avian registers some resources in `Plugin::finish`.
    app.finish();
    app.cleanup();
    app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y)));
    app
}

fn spawn_player(app: &mut App, at: Vec3) -> Entity {
    app.world_mut().spawn((Character, Transform::from_translation(at))).id()
}

fn run(app: &mut App, player: Entity, input: PlayerInput, secs: f32) -> Vec<(Vec3, Locomotion)> {
    *app.world_mut().get_mut::<PlayerInput>(player).unwrap() = input;
    let mut out = vec![];
    for _ in 0..(secs * TICK_HZ as f32).round() as usize {
        app.update();
        let p = app.world().get::<Position>(player).unwrap().0;
        out.push((p, *app.world().get::<Locomotion>(player).unwrap()));
    }
    out
}

fn fwd(walk: bool, sprint: bool) -> PlayerInput {
    PlayerInput { move_dir: Vec2::Y, walk, sprint, ..default() }
}

#[test]
fn gait_speeds_and_jump() {
    let mut app = app();
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    let settle = run(&mut app, p, PlayerInput::default(), 1.0);
    let rest = settle.last().unwrap();
    println!("rest: y={:.3} grounded={}", rest.0.y, rest.1.grounded);
    assert!(rest.1.grounded, "not grounded at rest");
    assert!((rest.0.y - FLOAT_HEIGHT).abs() < 0.05, "rest height {}", rest.0.y);

    for (name, input, want) in [
        ("walk", fwd(true, false), WALK_SPEED),
        ("jog", fwd(false, false), JOG_SPEED),
        ("sprint", fwd(false, true), SPRINT_SPEED),
    ] {
        let s = run(&mut app, p, input, 2.0);
        let tail = &s[s.len() - 30..];
        let avg = tail.iter().map(|(_, l)| l.ground_speed).sum::<f32>() / tail.len() as f32;
        // Distance over the last 0.5 s, as a cross-check that isn't the velocity field.
        let dist = (tail.last().unwrap().0 - tail[0].0).with_y(0.0).length() / ((tail.len() - 1) as f32 / TICK_HZ as f32);
        println!("{name}: speed {avg:.3} m/s (from positions {dist:.3}), want {want}");
        assert!((avg - want).abs() < 0.05, "{name} speed {avg}");
        assert!((dist - want).abs() < 0.08, "{name} positional speed {dist}");
        assert!(tail.iter().all(|(_, l)| l.grounded));
    }

    run(&mut app, p, PlayerInput::default(), 1.0);
    let base = app.world().get::<Position>(p).unwrap().0.y;
    let jump = PlayerInput { jump: true, ..default() };
    let mut s = run(&mut app, p, jump, 0.6);
    s.extend(run(&mut app, p, PlayerInput::default(), 1.4));
    let apex = s.iter().map(|(q, _)| q.y).fold(f32::MIN, f32::max) - base;
    let airborne = s.iter().filter(|(_, l)| !l.grounded).count() as f32 / TICK_HZ as f32;
    println!("jump: apex {apex:.3} m (capsule bottom {:.3} m), airborne {airborne:.2} s, landed grounded={}", apex + FLOAT_GAP, s.last().unwrap().1.grounded);
    assert!((JUMP_HEIGHT - 0.1..=JUMP_HEIGHT + 0.1).contains(&apex), "jump apex {apex}");
    // HL's jump never clears a waist-high parapet: the capsule's bottom stays under ~1.2 m.
    assert!(apex + FLOAT_GAP < 1.2, "capsule bottom apex {}", apex + FLOAT_GAP);
    assert!(s.last().unwrap().1.grounded);
}

#[test]
fn climbs_stairs() {
    let mut app = app();
    // 12 steps: 0.18 m rise, 0.30 m tread, going -Z from z = -2; then a landing.
    let (rise, tread, n) = (0.18f32, 0.30f32, 12);
    for i in 0..n {
        let h = rise * (i + 1) as f32;
        let z = -2.0 - tread * (i as f32 + 0.5);
        app.world_mut().spawn((
            RigidBody::Static,
            Collider::cuboid(3.0, h, tread),
            Transform::from_xyz(0.0, h * 0.5, z),
        ));
    }
    let top = rise * n as f32;
    app.world_mut().spawn((
        RigidBody::Static,
        Collider::cuboid(3.0, top, 4.0),
        Transform::from_xyz(0.0, top * 0.5, -2.0 - tread * n as f32 - 2.0),
    ));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, p, PlayerInput::default(), 0.5);
    let s = run(&mut app, p, fwd(false, false), 1.9);
    let (moving, _) = *s.last().unwrap();
    // Horizontal speed while on the flight (not the approach or the landing).
    let on_flight: Vec<f32> = s
        .iter()
        .filter(|(q, _)| q.z < -2.3 && q.z > -2.0 - tread * n as f32 + 0.3)
        .map(|(_, l)| l.ground_speed)
        .collect();
    let slowest = on_flight.iter().copied().fold(f32::MAX, f32::min);
    let mean = on_flight.iter().sum::<f32>() / on_flight.len() as f32;
    println!("stairs: jog speed on the flight: min {slowest:.2}, mean {mean:.2} m/s");
    assert!(slowest > JOG_SPEED * 0.75, "stairs slow the jog to {slowest}");
    let min_ground = s.iter().filter(|(_, l)| l.grounded).count() as f32 / s.len() as f32;
    let s = run(&mut app, p, PlayerInput::default(), 0.5);
    let (end, loco) = *s.last().unwrap();
    let feet = end.y - FLOAT_HEIGHT;
    println!(
        "stairs: feet at y={feet:.3} after settling (top {top:.2}; {:.3} while jogging), z={:.2}, \
         grounded {:.0}% of the climb, grounded at end={}",
        moving.y - FLOAT_HEIGHT,
        end.z,
        min_ground * 100.0,
        loco.grounded
    );
    assert!((feet - top).abs() < 0.08, "did not reach the top: feet {feet}");
    assert!(end.z < -2.0 - tread * n as f32, "stopped on the stairs at z={}", end.z);
}

/// A flight of `n` risers of `rise` m (tread `tread`) going -Z from z = -2, then a landing.
fn stair_flight(app: &mut App, rise: f32, tread: f32, n: usize) -> (f32, f32) {
    for i in 0..n {
        let h = rise * (i + 1) as f32;
        let z = -2.0 - tread * (i as f32 + 0.5);
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(3.0, h, tread), Transform::from_xyz(0.0, h * 0.5, z)));
    }
    let top = rise * n as f32;
    let end = -2.0 - tread * n as f32;
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(3.0, top, 4.0), Transform::from_xyz(0.0, top * 0.5, end - 2.0)));
    (top, end)
}

/// HL's stairs at a WALK (the bot's `run walk`, a player with walk toggled) and a jog: castle
/// interior risers (0.18 m), the taller outdoor courtyard steps (0.25 m) and a lone riser just
/// under HL's `MaxStepHeight` all climb; a 1 m plinth is a wall (polish-25/26: the bot was
/// teleported onto a plinth, walked off it, and rightly couldn't walk back up).
#[test]
fn climbs_hl_risers_at_a_walk() {
    for (rise, tread, n) in [(0.18f32, 0.30f32, 8usize), (0.25, 0.35, 6), (MAX_STEP_HEIGHT - 0.05, 1.0, 1)] {
        for walk in [true, false] {
            let mut app = app();
            let (top, end) = stair_flight(&mut app, rise, tread, n);
            let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
            run(&mut app, p, PlayerInput::default(), 0.5);
            let secs = (2.0 - end + 1.0) / if walk { WALK_SPEED } else { JOG_SPEED };
            let s = run(&mut app, p, fwd(walk, false), secs);
            // Rise per tick (a pop off a nosing shows as a spike), and how far the feet trail the
            // stair line (the tread under the body centre) while on the flight.
            let bounce = s.windows(2).map(|w| (w[1].0.y - w[0].0.y) * TICK_HZ as f32).fold(f32::MIN, f32::max);
            let trail = s
                .iter()
                .filter(|(q, _)| q.z < -2.0 && q.z > end)
                .map(|(q, _)| rise * ((-2.0 - q.z) / tread).ceil() - (q.y - FLOAT_HEIGHT))
                .fold(0.0f32, f32::max);
            if std::env::var("STAIR_TRACE").is_ok() {
                for (q, l) in &s {
                    println!("  z {:.2} feet {:.3} vy {:.2} h {:.2} g {}", q.z, q.y - FLOAT_HEIGHT, l.vertical_speed, l.ground_speed, l.grounded);
                }
            }
            let s = run(&mut app, p, PlayerInput::default(), 0.5);
            let (q, loco) = *s.last().unwrap();
            let feet = q.y - FLOAT_HEIGHT;
            println!("risers {rise:.2} x{n} walk={walk}: feet {feet:.3} (top {top:.2}) z {:.2}, max rise speed {bounce:.2}, trails the stair line by {trail:.2}", q.z);
            assert!((feet - top).abs() < 0.08 && loco.grounded, "rise {rise} walk={walk}: did not reach the top: feet {feet}");
            assert!(q.z < end, "rise {rise} walk={walk}: stopped on the stairs at z={}", q.z);
            // Smooth (no pop off a nosing, feet on the stair line) at a walk and a jog on every
            // flight: the sweep's stair anticipation starts the rise `STEP_LOOK` ahead (before it,
            // jogging 0.25 m risers caught a nosing every other step, a 0.1 m hitch).
            if n > 1 {
                let h = if walk { WALK_SPEED } else { JOG_SPEED };
                assert!(bounce < step_rise_speed(h) + 0.5, "rise {rise} walk={walk}: popped up at {bounce} m/s");
                assert!(trail < rise + 0.06, "rise {rise} walk={walk}: feet trail the stairs by {trail} m");
            }
        }
    }
    // A 1 m plinth is a wall, not a step.
    let mut app = app();
    stair_flight(&mut app, 1.0, 1.0, 1);
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, p, PlayerInput::default(), 0.5);
    run(&mut app, p, fwd(true, false), 3.0);
    let (q, _) = *run(&mut app, p, PlayerInput::default(), 0.5).last().unwrap();
    assert!(q.y - FLOAT_HEIGHT < 0.1 && q.z > -2.0, "climbed a 1 m plinth: {q}");
}

fn jog_toward(yaw: f32) -> PlayerInput {
    PlayerInput { move_dir: Vec2::Y, yaw, ..default() }
}

/// Jogging into a wall at 45° slides along it at the wall-parallel speed (HL's sweep-and-slide)
/// without bouncing off it; jogging head-on stops at the wall without jitter or a stuck count.
#[test]
fn slides_along_walls() {
    let mut app = app();
    // A wall along X at z = -3 (its face at z = -2.5).
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(40.0, 3.0, 1.0), Transform::from_xyz(0.0, 1.5, -3.0)));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, p, PlayerInput::default(), 0.5);
    // 45° into the wall (forward -Z, turned right: yaw -45°).
    let s = run(&mut app, p, jog_toward(-std::f32::consts::FRAC_PI_4), 3.0);
    let tail = &s[s.len() - 60..];
    let along = (tail.last().unwrap().0.x - tail[0].0.x) / 1.0;
    let max_vy = s.iter().map(|(_, l)| l.vertical_speed.abs()).fold(0.0, f32::max);
    let z = tail.last().unwrap().0.z;
    println!("slide: {along:.2} m/s along the wall (want {:.2}), z {z:.3}, max |vy| {max_vy:.2}", JOG_SPEED * std::f32::consts::FRAC_1_SQRT_2);
    assert!(along > JOG_SPEED * 0.6, "slid at {along}");
    assert!(z > -2.5 + CAPSULE_RADIUS - 0.05, "pushed into the wall: z {z}");
    assert!(max_vy < 1.0, "bounced: |vy| {max_vy}");
    // Head-on: stops, no jitter, not counted as stuck.
    let s = run(&mut app, p, jog_toward(0.0), 2.0);
    let stuck = app.world().get::<Stuck>(p).unwrap().ticks;
    let tail = &s[s.len() - 30..];
    let drift = (tail.last().unwrap().0 - tail[0].0).length();
    println!("head-on: drift over 0.5 s {drift:.4} m, stuck ticks {stuck}");
    assert!(drift < 0.02, "jitter against the wall: {drift}");
    assert_eq!(stuck, 0, "a wall is not stuck");
}

/// A capsule wedged in a thin trimesh (a leaf pile / ivy sheet it fell into) gets out: walking
/// that produces no motion for `STUCK_TICKS` frees it to the nearest free spot.
#[test]
fn frees_a_wedged_body() {
    let mut app = app();
    // A closed crumpled "pile" of triangles around the spawn: two crossed vertical sheets plus a lid.
    let v = vec![
        Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 2.0, 0.0), Vec3::new(-1.0, 2.0, 0.0),
        Vec3::new(0.0, 0.0, -1.0), Vec3::new(0.0, 0.0, 1.0), Vec3::new(0.0, 2.0, 1.0), Vec3::new(0.0, 2.0, -1.0),
    ];
    let i = vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];
    app.world_mut().spawn((RigidBody::Static, Collider::trimesh(v, i), Transform::from_xyz(0.1, 0.0, 0.1)));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    let s = run(&mut app, p, jog_toward(0.3), 3.0);
    let end = s.last().unwrap().0;
    let moved = (end - Vec3::new(0.0, FLOAT_HEIGHT, 0.0)).with_y(0.0).length();
    println!("wedged: moved {moved:.2} m in 3 s, end ({:.2}, {:.2}, {:.2})", end.x, end.y, end.z);
    assert!(moved > 1.0, "still wedged: moved {moved}");
    let max_up = s.iter().map(|(q, _)| q.y).fold(f32::MIN, f32::max);
    assert!(max_up < FLOAT_HEIGHT + 1.5, "launched to {max_up}");
}

/// Walking up a 30° ramp keeps most of the jog speed (the sweep follows walkable slopes).
#[test]
fn walks_up_a_ramp() {
    let mut app = app();
    let a = 30f32.to_radians();
    // A slab tilted 30° rising towards -Z, its low edge at z = -2.
    let len = 10.0;
    let c = Vec3::new(0.0, len * 0.5 * a.sin() - 0.25 * a.cos(), -2.0 - len * 0.5 * a.cos() - 0.25 * a.sin());
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(4.0, 0.5, len), Transform::from_translation(c).with_rotation(Quat::from_rotation_x(a))));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, p, PlayerInput::default(), 0.5);
    let s = run(&mut app, p, jog_toward(0.0), 2.0);
    let on: Vec<f32> = s.iter().filter(|(q, _)| q.z < -3.0 && q.z > -9.0).map(|(_, l)| l.ground_speed).collect();
    let mean = on.iter().sum::<f32>() / on.len().max(1) as f32;
    let end = s.last().unwrap().0;
    println!("ramp: mean horizontal speed {mean:.2} m/s over {} ticks, end y {:.2} z {:.2}", on.len(), end.y, end.z);
    assert!(!on.is_empty() && mean > JOG_SPEED * 0.6, "ramp jog {mean}");
}

/// A flying body never stops another body's walk (tnua-avian3d's motor system used to return on
/// the first `SenseOnly` body it met, skipping every body after it that tick).
#[test]
fn flyer_does_not_freeze_walkers() {
    let mut app = app();
    let flyer = spawn_player(&mut app, Vec3::new(5.0, FLOAT_HEIGHT, 0.0));
    let walker = spawn_player(&mut app, Vec3::new(-5.0, FLOAT_HEIGHT, 0.0));
    run(&mut app, walker, PlayerInput::default(), 0.3);
    // Mount the broom (a press = a counter change).
    *app.world_mut().get_mut::<PlayerInput>(flyer).unwrap() = PlayerInput { broom_presses: 1, ..default() };
    let s = run(&mut app, walker, fwd(false, false), 2.0);
    let mode = app.world().get::<Locomotion>(flyer).unwrap().mode;
    let tail = &s[s.len() - 30..];
    let avg = tail.iter().map(|(_, l)| l.ground_speed).sum::<f32>() / tail.len() as f32;
    println!("flyer {mode:?}: walker jogs at {avg:.2} m/s");
    assert_eq!(mode, shared::flight::MoveMode::Broom);
    assert!((avg - JOG_SPEED).abs() < 0.1, "walker frozen: {avg}");
}

/// Gameplay v8 (G42): a body deep inside an enclosing collider (Cairn_Dungeon_13's arrival spot)
/// is never "depenetrated" kilometres in one tick (it was flung 10 km along +X into the void).
#[test]
fn deep_enclosure_never_teleports() {
    let mut app = app();
    // A 100 m box whose +X face is 5 m from the body: a 5 m deep "overlap".
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(100.0, 100.0, 100.0), Transform::from_xyz(-45.0, 0.0, 0.0)));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    let s = run(&mut app, p, PlayerInput::default(), 0.5);
    let mut last = Vec3::new(0.0, FLOAT_HEIGHT, 0.0);
    for (q, _) in &s {
        assert!(q.distance(last) < 0.5, "jumped {:.2} m in one tick to {q}", q.distance(last));
        last = *q;
    }
}

/// One jump at a parapet `h` high (a wall 0.4 m thick, its face at z = 0, open ground behind it):
/// approach from `from` m in front with `approach`, press jump `at` m from the face (0: pressed
/// against it), keep pushing for 2 s. (Highest grounded feet, farthest body z past the face.)
fn parapet_jump(h: f32, from: f32, at: f32, approach: PlayerInput) -> (f32, f32) {
    let mut app = app();
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(8.0, h, 0.4), Transform::from_xyz(0.0, h * 0.5, -0.2)));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, from));
    run(&mut app, p, PlayerInput::default(), 0.3);
    let mut s = vec![];
    for _ in 0..240 {
        if app.world().get::<Position>(p).unwrap().0.z - CAPSULE_RADIUS <= at.max(0.02) {
            break;
        }
        s.extend(run(&mut app, p, approach.clone(), 1.0 / TICK_HZ as f32));
    }
    s.extend(run(&mut app, p, PlayerInput { jump: true, ..approach.clone() }, 0.5));
    s.extend(run(&mut app, p, approach, 2.0));
    let feet = s.iter().filter(|(_, l)| l.grounded).map(|(q, _)| q.y - FLOAT_HEIGHT).fold(f32::MIN, f32::max);
    let past = s.iter().map(|(q, _)| -q.z).fold(f32::MIN, f32::max);
    (feet, past)
}

/// The Viaduct Courtyard terrace (asset-gaps.md): a standing or running jump can't mount HL's
/// 1.37 m parapet (nor a 1.3 m one), from any take-off distance; a 0.45 m step still walks up.
#[test]
fn jump_cannot_mount_waist_high_parapets() {
    for h in [1.3f32, 1.37] {
        for (gait, approach) in [("walk", fwd(true, false)), ("jog", fwd(false, false)), ("sprint", fwd(false, true))] {
            for k in 0..=12 {
                let at = k as f32 * 0.25;
                let (feet, past) = parapet_jump(h, 5.0, at, approach.clone());
                assert!(feet < h - 0.3, "{gait} jump {at:.2} m from a {h} m parapet stood at feet {feet:.2}");
                assert!(past < 0.0, "{gait} jump {at:.2} m from a {h} m parapet got {past:.2} m past its face");
            }
        }
    }
    // The step height is unchanged: a 0.45 m ledge is walked up without a jump.
    let mut app = app();
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(8.0, 0.44, 12.0), Transform::from_xyz(0.0, 0.22, -6.0)));
    let p = spawn_player(&mut app, Vec3::new(0.0, FLOAT_HEIGHT, 2.0));
    run(&mut app, p, PlayerInput::default(), 0.3);
    let s = run(&mut app, p, fwd(false, false), 1.5);
    let (q, l) = *s.last().unwrap();
    println!("0.44 m ledge: feet {:.3}, z {:.2}, grounded {}", q.y - FLOAT_HEIGHT, q.z, l.grounded);
    assert!(q.z < -1.0 && (q.y - FLOAT_HEIGHT - 0.44).abs() < 0.05 && l.grounded, "didn't step up: {q}");
}
