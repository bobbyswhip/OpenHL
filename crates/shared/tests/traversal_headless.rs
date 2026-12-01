//! rc95 traversal, headless (the server's fixed tick, the same code the predicting client runs).
//! A player jogging into HL ledges steps up onto 0.6 m, climbs 1.0 / 1.5 m with the jump held,
//! vaults a thin 1.0 m wall at a run, and refuses 1.9 m, a ledge behind a door-high partition, a
//! ledge under a low ceiling and a flight of stairs; a rollback replayed mid-climb / mid-vault lands
//! where the straight run does (no rubber-band); with no ledge in reach the property changes
//! nothing, and off (the default) a 0.6 m ledge is a wall again. One test, scenarios in order: the
//! property is process-wide.

use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::{
    flight::{Flight, MoveMode, MovePhase},
    movement::*,
};

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app
}

/// A box `h` high, `depth` deep, front face at z = `-front`, bottom at `y0` (the body jogs -Z from z = 0).
fn block(app: &mut App, front: f32, y0: f32, h: f32, depth: f32) {
    app.world_mut().spawn((RigidBody::Static, Collider::cuboid(6.0, h, depth), Transform::from_xyz(0.0, y0 + h * 0.5, -front - depth * 0.5)));
}

/// What to put in front of the jogger.
#[derive(Clone, Copy)]
enum Scene {
    /// A ledge `h` high whose top runs on for 20 m.
    Ledge(f32),
    /// A wall `h` high and `depth` deep, floor beyond.
    Wall(f32, f32),
    /// A door-high (2.4 m) 0.1 m partition at z = -3 with a 1.0 m counter right behind it.
    Partition,
    /// A 1.0 m ledge whose top has a ceiling 1.2 m above it.
    LowCeiling,
    /// HL castle stairs (0.18 m risers, 0.30 m treads), 12 steps from z = -3.
    Stairs,
    /// A castle parapet: a terrace (floor at 0) ending at z = -3.4 in a 1.37 m guard wall 0.4 m
    /// thick, the ground 12 m below beyond it.
    Parapet,
    /// Nothing at all.
    Open,
}

fn build(app: &mut App, s: Scene) {
    if matches!(s, Scene::Parapet) {
        app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y), Transform::from_xyz(0.0, -12.0, 0.0)));
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 13.4), Transform::from_xyz(0.0, -0.5, 10.0 - 13.4 * 0.5)));
    } else {
        app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y)));
    }
    match s {
        Scene::Ledge(h) => block(app, 3.0, 0.0, h, 20.0),
        Scene::Wall(h, d) => block(app, 3.0, 0.0, h, d),
        Scene::Partition => {
            block(app, 3.0, 0.0, 2.4, 0.1);
            block(app, 3.1, 0.0, 1.0, 1.5);
        }
        Scene::LowCeiling => {
            block(app, 3.0, 0.0, 1.0, 20.0);
            block(app, 3.0, 2.2, 0.3, 20.0);
        }
        Scene::Stairs => {
            for i in 0..12 {
                let h = 0.18 * (i + 1) as f32;
                block(app, 3.0 + 0.3 * i as f32, 0.0, h, 0.3);
            }
            block(app, 3.0 + 0.3 * 12.0, 0.0, 0.18 * 12.0, 10.0);
        }
        Scene::Parapet => block(app, 3.0, 0.0, 1.37, 0.4),
        Scene::Open => {}
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Snap {
    pos: Position,
    rot: Rotation,
    vel: LinearVelocity,
    ang: AngularVelocity,
    flight: Flight,
    stuck: Stuck,
}

fn snap(app: &App, e: Entity) -> Snap {
    let w = app.world();
    Snap {
        pos: *w.get::<Position>(e).unwrap(),
        rot: *w.get::<Rotation>(e).unwrap(),
        vel: *w.get::<LinearVelocity>(e).unwrap(),
        ang: *w.get::<AngularVelocity>(e).unwrap(),
        flight: *w.get::<Flight>(e).unwrap(),
        stuck: *w.get::<Stuck>(e).unwrap(),
    }
}

/// What lightyear's rollback restores on the predicting client (the predicted components).
fn restore(app: &mut App, e: Entity, s: Snap) {
    let mut w = app.world_mut().entity_mut(e);
    *w.get_mut::<Position>().unwrap() = s.pos;
    *w.get_mut::<Rotation>().unwrap() = s.rot;
    *w.get_mut::<LinearVelocity>().unwrap() = s.vel;
    *w.get_mut::<AngularVelocity>().unwrap() = s.ang;
    *w.get_mut::<Flight>().unwrap() = s.flight;
    *w.get_mut::<Stuck>().unwrap() = s.stuck;
}

struct Run {
    feet: Vec<Vec3>,
    /// The traversal phases seen, in order (each once).
    phases: Vec<MovePhase>,
    /// The tick the first traversal began.
    start: Option<usize>,
}

impl Run {
    fn mantled(&self) -> bool {
        !self.phases.is_empty()
    }
    fn end(&self) -> Vec3 {
        *self.feet.last().unwrap()
    }
    fn top(&self) -> f32 {
        self.feet.iter().map(|p| p.y).fold(f32::MIN, f32::max)
    }
}

/// Jogs -Z from z = 0 into `scene` for `secs` (`sprint` / `jump` held throughout). With `replay`
/// = (k, m): at tick k + m the state of tick k is restored and the ticks replayed (a client
/// rollback of m ticks), so the trace is the replayed one.
fn jog(scene: Scene, jump: bool, sprint: bool, secs: f32, replay: Option<(usize, usize)>) -> Run {
    let mut app = app();
    build(&mut app, scene);
    let e = app.world_mut().spawn((Character, Transform::from_translation(Vec3::new(0.0, FLOAT_HEIGHT, 0.0)))).id();
    for _ in 0..30 {
        app.update();
    }
    *app.world_mut().get_mut::<PlayerInput>(e).unwrap() = PlayerInput { move_dir: Vec2::Y, jump, sprint, ..default() };
    let n = (secs * TICK_HZ as f32) as usize;
    let mut run = Run { feet: Vec::with_capacity(n), phases: vec![], start: None };
    let mut saved = None;
    let mut i = 0;
    while i < n {
        if let Some((k, m)) = replay {
            if i == k {
                saved = Some(snap(&app, e));
            }
            if i == k + m
                && let Some(s) = saved.take()
            {
                restore(&mut app, e, s);
                run.feet.truncate(k);
                i = k;
            }
        }
        app.update();
        let f = *app.world().get::<Flight>(e).unwrap();
        run.feet.push(app.world().get::<Position>(e).unwrap().0 - Vec3::Y * FLOAT_HEIGHT);
        if f.mode == MoveMode::Mantle && run.phases.last() != Some(&f.phase) {
            run.phases.push(f.phase);
            run.start.get_or_insert(i);
        }
        i += 1;
    }
    run
}

/// One press of the jump, `tap` s long (`None`: held to the end), `at` s into a jog / sprint from z = 0 at
/// `scene`: the phases, the end feet and the capsule's closest approach to a thin wall's box (front z = -3,
/// `depth` deep, `h` high).
fn press(scene: Scene, sprint: bool, at: f32, tap: Option<f32>, secs: f32) -> (Vec<MovePhase>, Vec3, f32) {
    let (p, e, c, _) = press_rise(scene, sprint, at, tap, secs);
    (p, e, c)
}

/// [`press`], plus the largest one-tick rise of the feet after their highest point (a landing pop).
fn press_rise(scene: Scene, sprint: bool, at: f32, tap: Option<f32>, secs: f32) -> (Vec<MovePhase>, Vec3, f32, f32) {
    let mut app = app();
    build(&mut app, scene);
    let e = app.world_mut().spawn((Character, Transform::from_translation(Vec3::new(0.0, FLOAT_HEIGHT, 0.0)))).id();
    for _ in 0..30 {
        app.update();
    }
    let (h, depth) = match scene {
        Scene::Wall(h, d) => (h, d),
        _ => (0.0, 0.0),
    };
    let (mut phases, mut closest, mut ys) = (vec![], f32::MAX, vec![]);
    let n = (secs * TICK_HZ as f32) as usize;
    for i in 0..n {
        let t = i as f32 / TICK_HZ as f32;
        let jump = t >= at - 1e-4 && tap.is_none_or(|d| t < at + d - 1e-4);
        *app.world_mut().get_mut::<PlayerInput>(e).unwrap() = PlayerInput { move_dir: Vec2::Y, jump, sprint, ..default() };
        app.update();
        let f = *app.world().get::<Flight>(e).unwrap();
        if f.mode == MoveMode::Mantle && phases.last() != Some(&f.phase) {
            phases.push(f.phase);
        }
        let p = app.world().get::<Position>(e).unwrap().0;
        ys.push(p.y);
        if depth > 0.0 {
            // The capsule's axis segment against the wall's box (in the y-z plane).
            let lo = p.y - COLLIDER_HEIGHT * 0.5 + CAPSULE_RADIUS;
            let dz = (-3.0 - depth - p.z).max(p.z + 3.0).max(0.0);
            let dy = (lo - h).max(0.0);
            closest = closest.min(Vec2::new(dz, dy).length());
        }
    }
    let apex = ys.iter().enumerate().fold((0, f32::MIN), |b, (i, y)| if *y > b.1 { (i, *y) } else { b }).0;
    let rise = ys[apex..].windows(2).map(|w| w[1] - w[0]).fold(0.0f32, f32::max);
    (phases, app.world().get::<Position>(e).unwrap().0 - Vec3::Y * FLOAT_HEIGHT, closest, rise)
}

/// The vault window: sweeps the press time of a jump (a 0.3 s tap, as a bot / a quick thumb) across a jog /
/// sprint at a 1.0 m x 0.3 m thin wall 3 m ahead, one tick apart. `V` vaults over (back on the floor beyond,
/// never inside the wall), `C` climbs onto the wall (and walks off it), `-` stops at it, `!` anything else. Returns the widest
/// run of `V` (s) and whether any press clipped the wall or ended somewhere odd.
fn vault_window(sprint: bool) -> (f32, bool) {
    let mut line = String::new();
    let (mut best, mut cur, mut bad) = (0usize, 0usize, false);
    let (mut first, mut last) = (None, None);
    let mut worst_rise = 0.0f32;
    for k in 0..=72 {
        let at = k as f32 / TICK_HZ as f32;
        let (phases, end, closest, rise) = press_rise(Scene::Wall(1.0, 0.3), sprint, at, Some(0.3), 3.0);
        worst_rise = worst_rise.max(if phases == [MovePhase::Vault] { rise } else { 0.0 });
        let clean = closest > CAPSULE_RADIUS - 0.03;
        let c = if phases == [MovePhase::Vault] && end.z < -3.6 && end.y.abs() < 0.1 && clean {
            'V'
        } else if phases == [MovePhase::Climb] && clean {
            // Already against the wall (no run left for the arc): HL's `Climb_1m` onto it, then off.
            'C'
        } else if phases.is_empty() && end.z > -3.0 && end.y.abs() < 0.1 {
            '-'
        } else {
            println!("  press at {at:.3}: phases {phases:?}, end ({:.2}, {:.2}, {:.2}), closest {closest:.3}", end.x, end.y, end.z);
            bad = true;
            '!'
        };
        if c == 'V' {
            cur += 1;
            best = best.max(cur);
            first.get_or_insert(at);
            last = Some(at);
        } else {
            cur = 0;
        }
        line.push(c);
    }
    let w = best as f32 / TICK_HZ as f32;
    let plain = (0..=24).map(|k| press_rise(Scene::Open, sprint, k as f32 / TICK_HZ as f32 * 3.0, Some(0.3), 3.0).3).fold(0.0f32, f32::max);
    println!("  largest rise after a tapped vault's apex {worst_rise:.4} m / tick (a plain tapped jump's landing: {plain:.4})");
    // (A vault begun in the air used to end at that height and drop onto tnua's float spring: 0.023 vs a plain
    // jump's 0.010 m / tick. It now comes down to the floor, `Flight::lateral`.)
    bad |= worst_rise > plain.max(0.01) + 0.0005;
    println!("vault window ({}): {line}  widest {w:.3} s (presses {first:?}..{last:?} s, one char per tick from 0)", if sprint { "sprint" } else { "jog" });
    (w, bad)
}

fn set_traversal(on: bool) {
    shared::traversal::tuning::register();
    let mut layers = shared::props::Layers::default();
    layers.set_console("movement.traversal", &shared::props::PropValue::Bool(on)).unwrap();
}

fn show(name: &str, r: &Run) {
    let e = r.end();
    println!("{name}: end feet ({:.2}, {:.2}, {:.2}), highest {:.2}, phases {:?}", e.x, e.y, e.z, r.top(), r.phases);
}

fn bits(v: &[Vec3]) -> Vec<[u32; 3]> {
    v.iter().map(|p| p.to_array().map(f32::to_bits)).collect()
}

#[test]
fn hl_traversal_scenarios() {
    // With nothing to climb, the property changes nothing (same bits on, off): jog, sprint, jumps.
    set_traversal(false);
    let (off_jog, off_jump) = (jog(Scene::Open, false, false, 2.0, None), jog(Scene::Open, true, true, 2.0, None));
    set_traversal(true);
    let (on_jog, on_jump) = (jog(Scene::Open, false, false, 2.0, None), jog(Scene::Open, true, true, 2.0, None));
    assert!(bits(&off_jog.feet) == bits(&on_jog.feet) && bits(&off_jump.feet) == bits(&on_jump.feet), "no ledge: the property must not change a bit");

    // Step-up: 0.6 m (above the 0.45 m float step, under MaxAutoTraverseHeightOnGround 0.75): no jump.
    let r = jog(Scene::Ledge(0.6), false, false, 2.0, None);
    show("step-up 0.6", &r);
    assert!(r.phases == [MovePhase::StepUp] && (r.end().y - 0.6).abs() < 0.08 && r.end().z < -3.5, "steps up onto 0.6 m");
    // ... at a sprint too.
    let r = jog(Scene::Ledge(0.7), false, true, 2.0, None);
    show("step-up 0.7 sprint", &r);
    assert!(r.phases == [MovePhase::StepUp] && (r.end().y - 0.7).abs() < 0.08 && r.end().z < -3.5, "sprint steps up onto 0.7 m");

    // Ledge mantle: climb 1.0 m and high climb 1.5 m with the jump held.
    for (h, want) in [(1.0f32, MovePhase::Climb), (1.5, MovePhase::ClimbHigh)] {
        let r = jog(Scene::Ledge(h), true, false, 3.0, None);
        show(&format!("climb {h}"), &r);
        assert!(r.phases == [want] && (r.end().y - h).abs() < 0.08 && r.end().z < -3.3, "climbs {h} m");
        // Never more than a hair over the top on the way (no pop).
        assert!(r.top() < h + 0.45, "climb {h}: overshoots to {}", r.top());
    }
    // A 1.0 m ledge without the jump: a wall.
    let r = jog(Scene::Ledge(1.0), false, false, 2.0, None);
    show("1.0 no jump", &r);
    assert!(!r.mantled() && r.end().y < 0.1 && r.end().z > -3.0, "no jump, no climb");

    // Vault a thin (0.3 m) 1.0 m wall at a jog and at a sprint: over it, back on the floor beyond.
    for sprint in [false, true] {
        let r = jog(Scene::Wall(1.0, 0.3), true, sprint, 2.5, None);
        show(&format!("vault 1.0 thin (sprint {sprint})"), &r);
        assert!(r.phases == [MovePhase::Vault] && r.end().z < -3.6 && r.end().y < 0.1 && r.top() > 1.0, "vaults the wall");
        // Never inside the wall: the capsule's lower sphere stays a radius (less a 3 cm skin) off it.
        let gap = r.feet.iter().map(|p| {
            let c = Vec2::new(p.z, p.y + FLOAT_GAP + CAPSULE_RADIUS);
            let d = Vec2::new((-3.3 - c.x).max(c.x + 3.0).max(0.0), (c.y - 1.0).max(0.0));
            d.length()
        });
        let closest = gap.fold(f32::MAX, f32::min);
        println!("  closest approach to the wall {closest:.3} m (radius {CAPSULE_RADIUS})");
        assert!(closest > CAPSULE_RADIUS - 0.03, "vault clips the wall: {closest}");
        // No pop on landing: from the apex to 10 ticks after the vault, the feet rise no more than tnua's own
        // settle after a plain jump's landing (0.0103 m / tick).
        let apex = r.feet.iter().enumerate().fold((0, f32::MIN), |b, (i, p)| if p.y > b.1 { (i, p.y) } else { b }).0;
        let pop = r.feet[apex..(r.start.unwrap() + 70).min(r.feet.len())].windows(2).map(|w| w[1].y - w[0].y).fold(0.0f32, f32::max);
        println!("  largest rise after the apex {pop:.4} m / tick");
        assert!(pop < 0.0105, "vault pops on landing: {pop} m in a tick");
    }
    // The vault window for a jump tap swept across the approach (the feel: HL's JumpFall sweep / motion adjust).
    for sprint in [false, true] {
        // (rc95 as shipped: 0.250 s jog / 0.267 s sprint, with a StepUp off the top of an early jump and
        // climbs inside the window; HL's buffer-like forgiveness is ~0.25-0.35 s.)
        let (w, bad) = vault_window(sprint);
        assert!(w >= 0.45 && !bad, "vault window {w} s (sprint {sprint}), odd outcomes {bad}");
    }
    // Deeper walls: 1.5 m is not thin, a climb onto it; 0.9 m is (its top drops away within 1 m) and the
    // warped arc, centred on it, clears it (the whole-curve sweep proves no clipping).
    let r = jog(Scene::Wall(1.0, 1.5), true, false, 3.0, None);
    show("1.0 x 1.5 deep", &r);
    assert!(r.phases == [MovePhase::Climb] && (r.top() - 1.0).abs() < 0.08, "deep wall: climb onto it");
    let (phases, end, closest) = press(Scene::Wall(1.0, 0.9), false, 0.0, None, 3.0);
    println!("1.0 x 0.9 deep: phases {phases:?}, end z {:.2}, closest {closest:.3}", end.z);
    assert!(phases == [MovePhase::Vault] && end.z < -4.2 && end.y.abs() < 0.1 && closest > CAPSULE_RADIUS - 0.03, "0.9 m deep: vaulted cleanly");

    // Too high: past MaxJumpUpOrVaultHeight (1.70 m) it is a wall even with the jump.
    let r = jog(Scene::Ledge(1.9), true, false, 3.0, None);
    show("1.9", &r);
    assert!(!r.mantled() && r.end().y < 0.5 && r.end().z > -3.0, "1.9 m refused");
    // A door-high partition with a counter behind it: the counter is not a ledge through the wall.
    let r = jog(Scene::Partition, true, false, 3.0, None);
    show("partition", &r);
    assert!(!r.mantled() && r.end().z > -3.0, "climbed through a partition");
    // A parapet over a drop (the Viaduct terrace's): neither climbed nor vaulted, at a jog or a sprint.
    for sprint in [false, true] {
        let r = jog(Scene::Parapet, true, sprint, 3.0, None);
        show(&format!("parapet (sprint {sprint})"), &r);
        assert!(!r.mantled() && r.end().y > -0.5 && r.end().z > -3.0, "went over the parapet");
    }
    // A ledge under a low ceiling: no room for the body on top.
    let r = jog(Scene::LowCeiling, true, false, 3.0, None);
    show("low ceiling", &r);
    assert!(!r.mantled() && r.end().y < 0.5, "climbed under a ceiling");
    // Stairs stay the float spring's: no traversal up a flight, at a jog or a sprint.
    for sprint in [false, true] {
        let r = jog(Scene::Stairs, false, sprint, 3.0, None);
        show(&format!("stairs (sprint {sprint})"), &r);
        assert!(!r.mantled() && r.end().y > 1.5, "stairs: traversal fired or the top was not reached");
    }

    // Prediction: identical runs are bit-identical, and a rollback restoring only the predicted
    // components mid-climb / mid-vault replays onto the same path (within the Position rollback
    // threshold, 0.02 m, so a replay never triggers another rollback).
    for (scene, jump) in [(Scene::Ledge(1.0), true), (Scene::Ledge(1.5), true), (Scene::Wall(1.0, 0.3), true), (Scene::Ledge(0.6), false)] {
        let a = jog(scene, jump, false, 3.0, None);
        let b = jog(scene, jump, false, 3.0, None);
        assert!(bits(&a.feet) == bits(&b.feet), "runs diverge");
        let start = a.start.expect("the scene traverses");
        // Rollbacks from just before the start, its first tick and mid-curve, 6 and 20 ticks long.
        for k in [start - 3, start, start + 10] {
            for m in [6usize, 20] {
                let c = jog(scene, jump, false, 3.0, Some((k, m)));
                let (at, worst) = a.feet.iter().zip(&c.feet).map(|(p, q)| p.distance(*q)).enumerate().fold((0, 0.0f32), |b, (i, d)| if d > b.1 { (i, d) } else { b });
                let open = jog(Scene::Open, jump, false, 3.0, Some((k, m)));
                let base = jog(Scene::Open, jump, false, 3.0, None).feet.iter().zip(&open.feet).map(|(p, q)| p.distance(*q)).fold(0.0f32, f32::max);
                println!("replay from tick {k} (start {start}, replay start {:?}) after {m}: worst {worst:.4} m at tick {at}; same replay with no ledge {base:.4} m", c.start);
                // (Restoring the predicted components leaves tnua's own hop state, as lightyear does; that
                // costs the same few cm with no ledge at all, and a traversal begun from that state
                // carries it. So: exact from the traversal's own ticks, never worse than that baseline.)
                let during = a.feet.iter().zip(&c.feet).skip(start).map(|(p, q)| p.distance(*q)).fold(0.0f32, f32::max);
                println!("  over the traversal and after: {during:.4} m");
                assert!(c.phases == a.phases && c.start == a.start, "the replay traverses differently");
                assert!(worst <= base + 0.005 && during <= base + 0.005 && (k < start || worst == 0.0), "rollback replay diverges by {worst} m ({during} m from the start)");
            }
        }
    }

    // Off (the default): the 0.6 m ledge is a wall again.
    set_traversal(false);
    let r = jog(Scene::Ledge(0.6), false, false, 2.0, None);
    assert!(!r.mantled() && r.end().y < 0.1 && r.end().z > -3.0, "off: 0.6 m stays a wall");
}
