//! Locomotion manoeuvres measured headlessly, tick by tick, the way the server simulates them
//! (rc94 locomotion pass, scratch notes `rc94-locomotion-protocol.md`): accelerate, stop, turn,
//! jump, fall, dodge, broom gaits / turn / climb / pitch / brake, each mount's gaits and swim.
//! `measure_all` prints one table (`cargo test -p shared --test locomotion_measure -- --nocapture`)
//! and, with `OPENHL_LOCO_OUT=<dir>`, writes the per-tick traces there as CSV. The `hl_*` tests are
//! the regression bar: each manoeuvre stays within tolerance of HL's own data.

use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::{flight::*, movement::*};

const DT: f32 = 1.0 / TICK_HZ as f32;

fn app() -> App {
    app_floor(0.0)
}

/// [`app`] with its infinite floor at `y`.
fn app_floor(y: f32) -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y), Transform::from_xyz(0.0, y, 0.0)));
    app
}

#[derive(Clone, Copy, Debug)]
struct Tick {
    t: f32,
    p: Vec3,
    l: Locomotion,
}

struct Rig {
    app: App,
    e: Entity,
    t: f32,
    trace: Vec<Tick>,
}

impl Rig {
    fn new(at: Vec3) -> Rig {
        let mut app = app();
        let e = app.world_mut().spawn((Character, Transform::from_translation(at))).id();
        let mut r = Rig { app, e, t: 0.0, trace: vec![] };
        r.run(PlayerInput::default(), 1.0);
        r.trace.clear();
        r
    }
    fn input(&self) -> PlayerInput {
        self.app.world().get::<PlayerInput>(self.e).unwrap().clone()
    }
    /// Runs `secs` with `input` (press counters and facing carried over unless set).
    fn run(&mut self, input: PlayerInput, secs: f32) -> std::ops::Range<usize> {
        let start = self.trace.len();
        *self.app.world_mut().get_mut::<PlayerInput>(self.e).unwrap() = input;
        for _ in 0..(secs * TICK_HZ as f32).round() as usize {
            self.app.update();
            self.t += DT;
            let p = self.app.world().get::<Position>(self.e).unwrap().0;
            let l = *self.app.world().get::<Locomotion>(self.e).unwrap();
            self.trace.push(Tick { t: self.t, p, l });
        }
        start..self.trace.len()
    }
    fn s(&self, r: &std::ops::Range<usize>) -> &[Tick] {
        &self.trace[r.clone()]
    }
    fn press_broom(&mut self) {
        let mut i = self.input();
        i.broom_presses = i.broom_presses.wrapping_add(1);
        self.run(i, 0.1);
    }
    fn press_mount(&mut self, kind: MountKind) {
        let mut i = self.input();
        i.mount_kind = kind;
        i.mount_presses = i.mount_presses.wrapping_add(1);
        self.run(i, 2.0);
    }
    fn dump(&self, name: &str) {
        let Ok(dir) = std::env::var("OPENHL_LOCO_OUT") else { return };
        let mut s = String::from("t,x,y,z,vx,vy,vz,speed,grounded,yaw,mode,gait,phase\n");
        for k in &self.trace {
            let v = k.l.velocity;
            s += &format!(
                "{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{},{:.4},{:?},{:?},{:?}\n",
                k.t, k.p.x, k.p.y, k.p.z, v.x, v.y, v.z, k.l.ground_speed, k.l.grounded as u8, k.l.facing_yaw, k.l.mode, k.l.gait, k.l.phase
            );
        }
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.csv")), s);
    }
}

fn fwd(walk: bool, sprint: bool) -> PlayerInput {
    PlayerInput { move_dir: Vec2::Y, walk, sprint, ..default() }
}

/// First time (s from the slice start) at which `f` holds.
fn first(s: &[Tick], f: impl Fn(&Tick) -> bool) -> Option<f32> {
    s.iter().position(f).map(|i| (i + 1) as f32 * DT)
}

fn horiz(a: Vec3, b: Vec3) -> f32 {
    (b - a).with_y(0.0).length()
}

fn wrap(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// One measured quantity.
struct Row(&'static str, f32, &'static str);

fn on_foot() -> Vec<Row> {
    let mut rows = vec![];
    let mut r = Rig::new(Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    // Start to jog / sprint / walk: time to 90 % of the gait speed, distance in the first 0.5 s.
    for (name, input, speed) in [("jog", fwd(false, false), JOG_SPEED), ("sprint", fwd(false, true), SPRINT_SPEED), ("walk", fwd(true, false), WALK_SPEED)] {
        let s = r.run(input.clone(), 2.0);
        let s = r.s(&s).to_vec();
        let t90 = first(&s, |k| k.l.ground_speed >= 0.9 * speed).unwrap_or(f32::NAN);
        let d05 = horiz(s[0].p, s[29].p);
        let top = s[s.len() - 20..].iter().map(|k| k.l.ground_speed).sum::<f32>() / 20.0;
        rows.push(Row(Box::leak(format!("start {name}: t to 90 % speed").into_boxed_str()), t90, "s"));
        rows.push(Row(Box::leak(format!("start {name}: distance in 0.5 s").into_boxed_str()), d05, "m"));
        rows.push(Row(Box::leak(format!("{name}: top speed").into_boxed_str()), top, "m/s"));
        // Stop from that gait.
        let from = s.last().unwrap().p;
        let st = r.run(PlayerInput::default(), 1.5);
        let st = r.s(&st).to_vec();
        let tstop = first(&st, |k| k.l.ground_speed < 0.05).unwrap_or(f32::NAN);
        let dstop = horiz(from, st.last().unwrap().p);
        rows.push(Row(Box::leak(format!("stop from {name}: time").into_boxed_str()), tstop, "s"));
        rows.push(Row(Box::leak(format!("stop from {name}: distance").into_boxed_str()), dstop, "m"));
    }
    // Jog -> sprint and sprint -> jog transitions.
    r.run(fwd(false, false), 2.0);
    let s = r.run(fwd(false, true), 1.5);
    let s = r.s(&s).to_vec();
    rows.push(Row("jog→sprint: t to 90 % of the step", first(&s, |k| k.l.ground_speed >= JOG_SPEED + 0.9 * (SPRINT_SPEED - JOG_SPEED)).unwrap_or(f32::NAN), "s"));
    // Turns while jogging: facing reaches within 5° of 90 / 180 degrees.
    for deg in [90.0f32, 180.0] {
        r.run(PlayerInput::default(), 1.5);
        r.run(fwd(false, false), 2.0);
        let y0 = r.trace.last().unwrap().l.facing_yaw;
        let target = wrap(y0 + deg.to_radians() * 0.999);
        let s = r.run(PlayerInput { move_dir: Vec2::Y, yaw: target, ..default() }, 2.5);
        let s = r.s(&s).to_vec();
        let t = first(&s, |k| wrap(k.l.facing_yaw - target).abs() < 5f32.to_radians()).unwrap_or(f32::NAN);
        let min_speed = s.iter().take((t / DT) as usize + 1).map(|k| k.l.ground_speed).fold(f32::MAX, f32::min);
        let back = first(&s, |k| k.l.ground_speed >= 0.9 * JOG_SPEED && wrap(k.l.facing_yaw - target).abs() < 5f32.to_radians()).unwrap_or(f32::NAN);
        rows.push(Row(Box::leak(format!("jog turn {deg}°: facing time").into_boxed_str()), t, "s"));
        rows.push(Row(Box::leak(format!("jog turn {deg}°: min speed").into_boxed_str()), min_speed, "m/s"));
        rows.push(Row(Box::leak(format!("jog turn {deg}°: back at jog").into_boxed_str()), back, "s"));
    }
    // Jumps from standing and from a jog.
    for (name, moving) in [("idle", false), ("jog", true)] {
        r.run(PlayerInput::default(), 1.5);
        if moving {
            r.run(fwd(false, false), 2.0);
        }
        let base = r.trace.last().unwrap().p;
        let s = r.run(PlayerInput { jump: true, move_dir: if moving { Vec2::Y } else { Vec2::ZERO }, ..default() }, 0.5);
        let s2 = r.run(PlayerInput { move_dir: if moving { Vec2::Y } else { Vec2::ZERO }, ..default() }, 1.5);
        let all: Vec<Tick> = r.s(&(s.start..s2.end)).to_vec();
        let apex = all.iter().map(|k| k.p.y).fold(f32::MIN, f32::max) - base.y;
        let air = all.iter().filter(|k| !k.l.grounded).count() as f32 * DT;
        let hs = all.iter().filter(|k| !k.l.grounded).map(|k| k.l.ground_speed).fold(0.0, f32::max);
        rows.push(Row(Box::leak(format!("jump {name}: apex").into_boxed_str()), apex, "m"));
        rows.push(Row(Box::leak(format!("jump {name}: airtime").into_boxed_str()), air, "s"));
        rows.push(Row(Box::leak(format!("jump {name}: air speed max").into_boxed_str()), hs, "m/s"));
    }
    r.dump("on_foot");
    // Fall from 10 m.
    let mut f = Rig::new(Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    f.app.world_mut().get_mut::<Position>(f.e).unwrap().0.y = 10.0 + FLOAT_HEIGHT;
    let s = f.run(PlayerInput::default(), 3.0);
    let s = f.s(&s).to_vec();
    let air = s.iter().position(|k| !k.l.grounded).unwrap_or(0);
    let land = first(&s[air..], |k| k.l.grounded).map_or(f32::NAN, |t| t + air as f32 * DT);
    let vmin = s.iter().map(|k| k.l.vertical_speed).fold(0.0, f32::min);
    rows.push(Row("fall 10 m: time", land, "s"));
    rows.push(Row("fall 10 m: impact speed", -vmin, "m/s"));
    rows.push(Row("fall 10 m: hard-land root", s.iter().filter(|k| k.l.phase == MovePhase::HardLand).count() as f32 * DT, "s"));
    f.dump("fall");
    // Dodge from standing (backwards) and from a jog.
    let mut d = Rig::new(Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    let from = d.trace.last().map_or(Vec3::new(0.0, FLOAT_HEIGHT, 0.0), |k| k.p);
    let s = d.run(PlayerInput { dodge: true, ..default() }, 0.1);
    let s2 = d.run(PlayerInput::default(), 1.5);
    let all = d.s(&(s.start..s2.end)).to_vec();
    let done = first(&all, |k| k.l.ground_speed < 0.1).unwrap_or(f32::NAN);
    rows.push(Row("dodge (standing): distance", horiz(from, all.last().unwrap().p), "m"));
    rows.push(Row("dodge (standing): duration", done, "s"));
    rows.push(Row("dodge (standing): peak speed", all.iter().map(|k| k.l.ground_speed).fold(0.0, f32::max), "m/s"));
    d.dump("dodge");
    rows
}

fn broom() -> Vec<Row> {
    let mut rows = vec![];
    let mut r = Rig::new(Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
    r.press_broom();
    r.run(PlayerInput { jump: true, broom_presses: r.input().broom_presses, ..default() }, 3.0);
    let bp = r.input().broom_presses;
    let fly = |stick: f32, sprint: bool, turbo: bool, yaw: f32, pitch: f32| PlayerInput { move_dir: Vec2::new(0.0, stick), sprint, turbo, yaw, pitch, broom_presses: bp, ..default() };
    for (name, sprint, turbo, top) in [("passive", false, false, 15.0f32), ("boost", true, false, 20.0), ("turbo", false, true, 28.0)] {
        r.run(fly(0.0, false, false, 0.0, 0.0), 4.0);
        let s = r.run(fly(1.0, sprint, turbo, 0.0, 0.0), 8.0);
        let s = r.s(&s).to_vec();
        let sp = |k: &Tick| k.l.velocity.length();
        rows.push(Row(Box::leak(format!("broom {name}: t to 90 % of {top}").into_boxed_str()), first(&s, |k| sp(k) >= 0.9 * top).unwrap_or(f32::NAN), "s"));
        rows.push(Row(Box::leak(format!("broom {name}: top speed").into_boxed_str()), sp(s.last().unwrap()), "m/s"));
    }
    // Brake: stick released at passive top speed -> hover.
    r.run(fly(1.0, false, false, 0.0, 0.0), 6.0);
    let s = r.run(fly(0.0, false, false, 0.0, 0.0), 6.0);
    let s = r.s(&s).to_vec();
    rows.push(Row("broom brake 15→1 m/s: time", first(&s, |k| k.l.velocity.length() < 1.0).unwrap_or(f32::NAN), "s"));
    // 90° yaw at passive speed.
    r.run(fly(1.0, false, false, 0.0, 0.0), 6.0);
    let s = r.run(fly(1.0, false, false, std::f32::consts::FRAC_PI_2, 0.0), 4.0);
    let s = r.s(&s).to_vec();
    rows.push(Row("broom passive 90° yaw: t to 85°", first(&s, |k| k.l.facing_yaw > 85f32.to_radians()).unwrap_or(f32::NAN), "s"));
    let bank = s.iter().map(|k| k.l.bank.abs()).fold(0.0, f32::max).to_degrees();
    rows.push(Row("broom passive 90° yaw: max bank", bank, "deg"));
    // Pitch: camera pitched up 30° at passive speed: climb angle of the velocity.
    r.run(fly(1.0, false, false, std::f32::consts::FRAC_PI_2, 0.0), 3.0);
    let s = r.run(fly(1.0, false, false, std::f32::consts::FRAC_PI_2, 30f32.to_radians()), 4.0);
    let s = r.s(&s).to_vec();
    let ang = |k: &Tick| f32::atan2(k.l.velocity.y, k.l.velocity.with_y(0.0).length()).to_degrees();
    rows.push(Row("broom pitch-up 30°: t to 27° climb", first(&s, |k| ang(k) >= 27.0).unwrap_or(f32::NAN), "s"));
    // Straight up / down (hover).
    r.run(fly(0.0, false, false, 0.0, 0.0), 3.0);
    let s = r.run(PlayerInput { jump: true, broom_presses: bp, ..default() }, 3.0);
    rows.push(Row("broom climb (hover): vertical speed", r.s(&s).last().unwrap().l.velocity.y, "m/s"));
    // Hover with no input: HL holds altitude (no gravity on the broom pawn's flight).
    r.run(fly(0.0, false, false, 0.0, 0.0), 3.0);
    let y0 = r.trace.last().unwrap().p.y;
    let s = r.run(fly(0.0, false, false, 0.0, 0.0), 5.0);
    rows.push(Row("broom hover 5 s: altitude change", r.s(&s).last().unwrap().p.y - y0, "m"));
    r.dump("broom");
    rows
}

fn mounts() -> Vec<Row> {
    let mut rows = vec![];
    for kind in [MountKind::Hippogriff, MountKind::Graphorn, MountKind::Thestral] {
        let mut r = Rig::new(Vec3::new(0.0, FLOAT_HEIGHT, 0.0));
        r.press_mount(kind);
        let mp = r.input().mount_presses;
        let base = PlayerInput { mount_kind: kind, mount_presses: mp, ..default() };
        for (g, walk, sprint) in [("walk", true, false), ("trot", false, false), ("gallop", false, true)] {
            let s = r.run(PlayerInput { move_dir: Vec2::Y, walk, sprint, ..base.clone() }, 4.0);
            let s = r.s(&s).to_vec();
            let top = s.last().unwrap().l.ground_speed;
            rows.push(Row(Box::leak(format!("{kind:?} {g}: speed").into_boxed_str()), top, "m/s"));
            rows.push(Row(Box::leak(format!("{kind:?} {g}: t to 90 %").into_boxed_str()), first(&s, |k| k.l.ground_speed >= 0.9 * top).unwrap_or(f32::NAN), "s"));
        }
        if kind.can_fly() {
            r.run(base.clone(), 1.0);
            r.run(PlayerInput { jump: true, ..base.clone() }, 0.2);
            r.run(PlayerInput { jump: true, ..base.clone() }, 2.0);
            for (g, sprint) in [("slow", false), ("fast", true)] {
                let s = r.run(PlayerInput { move_dir: Vec2::Y, sprint, ..base.clone() }, 8.0);
                let s = r.s(&s).to_vec();
                rows.push(Row(Box::leak(format!("{kind:?} fly {g}: speed").into_boxed_str()), s.last().unwrap().l.velocity.length(), "m/s"));
            }
            // 90° turn in slow flight: facing within 5° of the new camera yaw.
            r.run(PlayerInput { move_dir: Vec2::Y, ..base.clone() }, 4.0);
            let s = r.run(PlayerInput { move_dir: Vec2::Y, yaw: std::f32::consts::FRAC_PI_2, ..base.clone() }, 4.0);
            let s = r.s(&s).to_vec();
            rows.push(Row(Box::leak(format!("{kind:?} fly slow 90° turn").into_boxed_str()), first(&s, |k| k.l.facing_yaw > 85f32.to_radians()).unwrap_or(f32::NAN), "s"));
        }
        r.dump(&format!("mount_{kind:?}"));
    }
    rows
}

fn swim() -> Vec<Row> {
    let mut rows = vec![];
    let mut app = app_floor(-20.0);
    // A lake: surface at y 0, 10 m deep; the floor's half-space is far below it.
    app.world_mut().resource_mut::<WaterVolumes>().add(SwimVolume { center: Vec3::new(0.0, -5.0, 0.0), half_extents: Vec3::new(200.0, 5.0, 200.0), rot: Quat::IDENTITY, surface_y: 0.0, world: None });
    let e = app.world_mut().spawn((Character, Transform::from_translation(Vec3::new(0.0, -1.5, 0.0)))).id();
    let mut r = Rig { app, e, t: 0.0, trace: vec![] };
    r.run(PlayerInput::default(), 2.0);
    let mode = r.trace.last().unwrap().l.mode;
    rows.push(Row("swim: entered", (mode == MoveMode::Swim) as u8 as f32, "bool"));
    for (name, sprint) in [("slow", false), ("fast", true)] {
        let s = r.run(PlayerInput { move_dir: Vec2::Y, sprint, ..default() }, 3.0);
        let s = r.s(&s).to_vec();
        rows.push(Row(Box::leak(format!("swim {name}: speed").into_boxed_str()), s.last().unwrap().l.ground_speed, "m/s"));
    }
    let s = r.run(PlayerInput::default(), 4.0);
    let s = r.s(&s).to_vec();
    rows.push(Row("swim stop from fast: time", first(&s, |k| k.l.ground_speed < 0.05).unwrap_or(f32::NAN), "s"));
    r.run(PlayerInput { move_dir: Vec2::Y, ..default() }, 2.0);
    let s = r.run(PlayerInput { move_dir: Vec2::Y, yaw: std::f32::consts::FRAC_PI_2, ..default() }, 4.0);
    let s = r.s(&s).to_vec();
    rows.push(Row("swim 90° turn: t to 85°", first(&s, |k| k.l.facing_yaw > 85f32.to_radians()).unwrap_or(f32::NAN), "s"));
    // `descend` keeps you at the surface (HL swims on the surface; `flight.swim_dive` off).
    let s = r.run(PlayerInput { descend: true, ..default() }, 2.0);
    rows.push(Row("swim descend 2 s: body y", r.s(&s).last().unwrap().p.y, "m"));
    r.dump("swim");
    rows
}

/// HL's surface swim (rc94 `flight.hl_swim`): 1.56 / 3.0 m/s, `C_SwimTurnAssistCurve`, no free dive.
#[test]
fn hl_swim() {
    if !shared::flight::tuning::HL_SWIM.get() {
        return;
    }
    let r = swim();
    let within = |name: &str, lo: f32, hi: f32| {
        let v = row(&r, name);
        assert!((lo..=hi).contains(&v), "{name}: {v} not in {lo}..{hi}");
    };
    within("swim: entered", 1.0, 1.0);
    within("swim slow: speed", 1.5, 1.6);
    within("swim fast: speed", 2.95, 3.05);
    within("swim 90° turn: t to 85°", 1.0, 2.4);
    within("swim descend 2 s: body y", -0.6, 0.0);
}

/// The value of the measured row `name`.
fn row(rows: &[Row], name: &str) -> f32 {
    rows.iter().find(|r| r.0 == name).map(|r| r.1).unwrap_or_else(|| panic!("no row {name}"))
}

/// Regression per on-foot manoeuvre against HL's data (rc94; sources in `movement::tuning`):
/// jog start `Hu_BM_LF_Jog_Start_Fwd_anm` (4.5 m/s ~0.47 s in), stop `InterpToStop` 0.32 s /
/// 0.72 m, walk start ~0.65 s, the pivot `Hu_BM_Jog_Pivot_*_180` (~0.7 s back to 4.4 m/s), the
/// jump roots (0.24-0.39 m, ~0.7-0.9 s in the air), the 1.5 g fall (10 m: 17.2 m/s), the roll
/// (`Hu_Cmbt_DdgeRll_Fwd_anm` ~4.9 m in ~0.8 s).
#[test]
fn hl_on_foot_manoeuvres() {
    if !shared::movement::tuning::HL_MODEL.get() {
        return;
    }
    let r = on_foot();
    let within = |name: &str, lo: f32, hi: f32| {
        let v = row(&r, name);
        assert!((lo..=hi).contains(&v), "{name}: {v} not in {lo}..{hi}");
    };
    within("start jog: t to 90 % speed", 0.38, 0.52);
    within("stop from jog: time", 0.28, 0.4);
    within("stop from jog: distance", 0.55, 0.9);
    within("start walk: t to 90 % speed", 0.5, 0.75);
    within("jog: top speed", 4.45, 4.55);
    within("sprint: top speed", 5.75, 5.85);
    within("walk: top speed", 1.52, 1.6);
    within("jog turn 90°: facing time", 0.3, 0.8);
    within("jog turn 180°: min speed", 0.0, 1.5);
    within("jog turn 180°: back at jog", 0.55, 1.2);
    within("jump idle: apex", 0.24, 0.42);
    within("jump jog: airtime", 0.55, 0.95);
    within("fall 10 m: impact speed", 16.0, 18.5);
    within("dodge (standing): distance", 4.3, 5.1);
}

/// Broom regressions (rc94): a hover holds its altitude (rc93 sank ~0.08 m/s under a stale gravity
/// scale), the yaw spring is `YawSpringHalflife / *YawInterpSpeed` (passive 0.52 s: 90° to within 5°
/// in ~2.2 s; rc93's reading took 3.3 s), the pitch eases at `PitchInterpSpeed`.
#[test]
fn hl_broom() {
    let r = broom();
    let within = |name: &str, lo: f32, hi: f32| {
        let v = row(&r, name);
        assert!((lo..=hi).contains(&v), "{name}: {v} not in {lo}..{hi}");
    };
    within("broom hover 5 s: altitude change", -0.05, 0.05);
    within("broom passive 90° yaw: t to 85°", 1.8, 2.6);
    within("broom pitch-up 30°: t to 27° climb", 2.5, 4.0);
    within("broom passive: top speed", 13.4, 13.6);
}

/// Mounted flight on HL's envelope (rc94 `flight.mount_aero`): fast 1800 / slow 1200 uu/s
/// (`BP_CreatureMountComponent`), 90° at `MaxTurnRate` 1.6 rad/s in slow flight.
#[test]
fn hl_mount_flight() {
    if !shared::flight::tuning::MOUNT_AERO.get() {
        return;
    }
    let r = mounts();
    let within = |name: &str, lo: f32, hi: f32| {
        let v = row(&r, name);
        assert!((lo..=hi).contains(&v), "{name}: {v} not in {lo}..{hi}");
    };
    for k in ["Hippogriff", "Thestral"] {
        within(&format!("{k} fly slow: speed"), 11.8, 12.2);
        within(&format!("{k} fly fast: speed"), 17.6, 18.1);
        within(&format!("{k} fly slow 90° turn"), 0.9, 1.6);
    }
}

/// Mount ground gaits are HL's creature speeds (`BP_*_Creature` Walk / Jog / Sprint MovementSpeed).
#[test]
fn hl_mount_gaits() {
    let r = mounts();
    for (name, want) in [
        ("Hippogriff walk: speed", 1.5014),
        ("Hippogriff trot: speed", 3.6),
        ("Hippogriff gallop: speed", 11.343),
        ("Graphorn walk: speed", 3.0),
        ("Graphorn trot: speed", 4.5),
        ("Graphorn gallop: speed", 15.428),
        ("Thestral walk: speed", 1.5133),
        ("Thestral trot: speed", 3.63),
        ("Thestral gallop: speed", 11.4375),
    ] {
        let v = row(&r, name);
        assert!((v - want).abs() < 0.05, "{name}: {v} (HL {want})");
    }
}

#[test]
fn measure_all() {
    let mut rows = on_foot();
    rows.extend(broom());
    rows.extend(mounts());
    rows.extend(swim());
    let mut out = String::new();
    for Row(name, v, unit) in &rows {
        out += &format!("| {name} | {v:.3} {unit} |\n");
    }
    println!("{out}");
    if let Ok(dir) = std::env::var("OPENHL_LOCO_OUT") {
        let _ = std::fs::write(std::path::Path::new(&dir).join("table.md"), out);
    }
}
