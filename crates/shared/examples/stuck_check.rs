//! Headless character-collision check against the server's world collision: does a walking
//! body get wedged, bounce or stall at a given spot?
//!
//! ```text
//! cargo run --release -p shared --features worldcol --example stuck_check -- <world dir> [cases file]
//! ```
//!
//! Each case line (Bevy metres; `#` comments):
//! - `spot <name> x y z`: feet at (x, y, z) (snapped to the floor below); the body jogs 2 s in
//!   each of 8 directions from there.
//! - `at <name> x y z`: like `spot` but exactly at (x, y, z), no floor snap (a wedged body).
//! - `rock <name> x y z`: an obstacle centre; the body starts 3.5 m out in 8 directions (dropped
//!   onto the ground) and jogs straight at it for 2 s.
//!
//! The colliders of every region within 40 m are built exactly as the server builds them
//! (`build_tier_colliders`: meshes + terrain) and the movement is `shared::MovementPlugin` at
//! 60 Hz with the server's speed caps. Per run it prints the distance moved, the worst vertical
//! speed while grounded (a bounce), the longest run of stuck ticks and how often a body was
//! freed. A spot where every direction moves < 0.5 m is WEDGED (exit code 1).
//! A/B: `OPENHL_CHAR_SWEEP=0 OPENHL_DECORATIVE_COLLIDERS=1` gives the old behaviour.

use std::{collections::HashMap, path::{Path, PathBuf}, time::Duration};

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::{
    movement::*,
    worldcol::{MeshCache, WorldIndex, aabb_dist, build_tier_colliders, is_season_variant},
};

const REGION_RADIUS: f32 = 40.0;
const DIRS: usize = 8;

const DEFAULT_CASES: &str = "
# The owner's play-test (2026-10-04, build1): wedged at the bridgehouse, then on the wooden bridge.
spot bridgehouse -41.08 1.05 82.93
spot woodenbridge_stop -42.30 1.71 78.85
spot woodenbridge_snaps_a -24.33 0.81 43.55
spot woodenbridge_snaps_b -29.61 1.96 53.91
# Where the server held the body (feet) while it was stuck, and the client's wedged feet.
at server_stuck_bridgehouse -40.9 1.0 82.6
at server_stuck_bridge -41.7 1.0 79.2
at client_wedged_bridge -42.27 0.70 78.86
# The clock tower courtyard's ivy wall (M3: a bot wedged in it was launched to y = 144).
spot courtyard_ivy 7.5 0.05 -2.5
# Trimesh / convex rocks on the Overland terrain.
rock rocks_tri_bg 145.9 -61.2 449.1
rock rocks_tri_bb 41.2 -6.2 -153.2
rock rocks_convex_ba -155.7 9.5 23.7
";

struct Case {
    kind: String,
    name: String,
    at: Vec3,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: stuck_check <world dir> [cases file]");
        std::process::exit(2);
    }
    let world = WorldIndex::load(Path::new(&args[1])).unwrap_or_else(|e| panic!("{e}"));
    let text = args.get(2).map(|f| std::fs::read_to_string(f).expect("cases file")).unwrap_or_else(|| DEFAULT_CASES.into());
    let cases: Vec<Case> = text
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let f = |i: usize| w[i].parse::<f32>().expect("number");
            Case { kind: w[0].into(), name: w[1].into(), at: Vec3::new(f(2), f(3), f(4)) }
        })
        .collect();
    println!(
        "stuck_check: sweep {}, decorative colliders {}",
        if sweep_off() { "OFF (old)" } else { "on" },
        if std::env::var("OPENHL_DECORATIVE_COLLIDERS").is_ok_and(|v| v == "1") { "KEPT (old)" } else { "dropped" }
    );
    let mut cache = MeshCache::default();
    let mut built: HashMap<PathBuf, Vec<(Collider, Transform)>> = HashMap::new();
    let mut wedged = 0;
    for c in &cases {
        let mut cols: Vec<(Collider, Transform)> = vec![];
        let mut decorative = 0;
        for r in world.regions.iter().filter(|r| !r.is_backdrop() && !is_season_variant(&r.kind) && !r.is_scheduled_food()) {
            let Some(dir) = &r.detail else { continue };
            // A separate dungeon world's one region has no bounds (`always_loaded`): always in range
            // (dungeon-interact pass; it was skipped, so dungeon worlds checked against 0 colliders).
            let near = match r.bounds {
                Some(b) => aabb_dist(c.at, b) <= REGION_RADIUS,
                None => r.always_loaded,
            };
            if !near || !dir.join("level.json").is_file() {
                continue;
            }
            if !built.contains_key(dir) {
                let (v, st) = build_tier_colliders(dir, &mut cache).unwrap_or_default();
                decorative += st.decorative;
                built.insert(dir.clone(), v);
            }
            cols.extend(built[dir].iter().cloned());
        }
        let ground = |o: Vec3, max: f32| -> Option<f32> {
            cols.iter().filter_map(|(col, t)| col.cast_ray(t.translation, t.rotation, o, Vec3::NEG_Y, max, true).map(|h| h.0)).reduce(f32::min).map(|d| o.y - d)
        };
        println!("\n== {} {} at ({:.2}, {:.2}, {:.2}): {} colliders ({decorative} decorative dropped)", c.kind, c.name, c.at.x, c.at.y, c.at.z, cols.len());
        if c.kind == "column" {
            // Floor map: the first surface under (x, y + 2) on a 1 m grid ±4 m (`-` = nothing
            // within 2 km: a hole a body falls through).
            for dz in -4..=4 {
                let row: Vec<String> = (-4..=4)
                    .map(|dx| {
                        let o = c.at + Vec3::new(dx as f32, 2.0, dz as f32);
                        ground(o, 2000.0).map_or("   -  ".into(), |y| format!("{y:6.1}"))
                    })
                    .collect();
                println!("  z {:+}: {}", dz, row.join(" "));
            }
            continue;
        }
        let mut blocked_dirs = 0;
        for k in 0..DIRS {
            let a = k as f32 * std::f32::consts::TAU / DIRS as f32;
            let out = Vec3::new(a.cos(), 0.0, a.sin());
            let (start, dir) = if c.kind == "rock" {
                let p = c.at + out * 3.5;
                let Some(y) = ground(Vec3::new(p.x, c.at.y + 30.0, p.z), 80.0) else {
                    println!("  dir {k}: no ground 3.5 m out");
                    continue;
                };
                (Vec3::new(p.x, y, p.z), -out)
            } else if c.kind == "at" {
                // Exactly there (a body found wedged), no floor snap.
                (c.at, out)
            } else {
                let y = ground(c.at + Vec3::Y * 0.5, 3.0).unwrap_or(c.at.y);
                (Vec3::new(c.at.x, y, c.at.z), out)
            };
            let trace = std::env::var("STUCK_TRACE").is_ok_and(|t| t == format!("{}:{k}", c.name));
            let r = run(&cols, start, dir, trace);
            if r.moved < 0.5 {
                blocked_dirs += 1;
            }
            println!(
                "  dir {k} ({:+.2}, {:+.2}): moved {:5.2} m, max speed {:5.2}, max |vy| grounded {:5.2}, bounce ticks {:3}, pops {:3}, max rise {:5.2}, resim err {:5.3} ({} bad), longest stuck {:3} ticks, freed {}, end ({:.2}, {:.2}, {:.2})",
                dir.x, dir.z, r.moved, r.max_speed, r.max_vy, r.bounces, r.pops, r.max_rise, r.resim_max, r.resim_bad, r.max_stuck, r.freed, r.end.x, r.end.y, r.end.z
            );
        }
        if c.kind != "rock" && blocked_dirs == DIRS {
            wedged += 1;
            println!("  WEDGED: no direction moves 0.5 m");
        } else {
            println!("  {blocked_dirs}/{DIRS} directions blocked (< 0.5 m)");
        }
    }
    std::process::exit(i32::from(wedged > 0));
}

struct RunResult {
    moved: f32,
    max_speed: f32,
    max_vy: f32,
    bounces: usize,
    /// Ticks whose vertical displacement changed by > 3 m/s from the previous tick (visible pops).
    pops: usize,
    max_rise: f32,
    /// Rollback check: restore the state of 3 ticks ago every 10 ticks (tnua / solver internals left
    /// as they are, as lightyear does) and replay; worst position error vs. the straight run, and how
    /// often it exceeded the 2 cm rollback tolerance.
    resim_max: f32,
    resim_bad: usize,
    max_stuck: u16,
    freed: usize,
    end: Vec3,
}

/// The server's caps (`shared::net::enforce_speed_caps`, which needs the `net` feature).
fn caps(mut q: Query<&mut LinearVelocity, With<Character>>) {
    for mut v in &mut q {
        let h = Vec2::new(v.x, v.z);
        let h = if h.length() > 12.0 { h * (12.0 / h.length()) } else { h };
        v.0 = Vec3::new(h.x, v.y.clamp(-20.0, 10.0), h.y);
    }
}

fn run(cols: &[(Collider, Transform)], start: Vec3, dir: Vec3, trace: bool) -> RunResult {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)))
        .add_systems(FixedPostUpdate, caps.after(avian3d::schedule::PhysicsSystems::StepSimulation).before(avian3d::schedule::PhysicsSystems::Writeback));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    for (c, tf) in cols {
        if tf.scale.abs_diff_eq(Vec3::ONE, 1e-4) {
            app.world_mut().spawn((RigidBody::Static, c.clone(), Position(tf.translation), Rotation(tf.rotation)));
        } else {
            app.world_mut().spawn((RigidBody::Static, c.clone(), *tf));
        }
    }
    let p = app.world_mut().spawn((Character, Transform::from_translation(start + Vec3::Y * (FLOAT_HEIGHT + 0.05)))).id();
    let tick = |app: &mut App, input: &PlayerInput| {
        *app.world_mut().get_mut::<PlayerInput>(p).unwrap() = input.clone();
        app.update();
        let w = app.world();
        (w.get::<Position>(p).unwrap().0, *w.get::<Locomotion>(p).unwrap(), w.get::<Stuck>(p).unwrap().ticks)
    };
    for _ in 0..30 {
        tick(&mut app, &PlayerInput::default());
    }
    let from = app.world().get::<Position>(p).unwrap().0;
    let input = PlayerInput { move_dir: Vec2::Y, yaw: f32::atan2(-dir.x, -dir.z), ..default() };
    let mut r = RunResult { moved: 0.0, max_speed: 0.0, max_vy: 0.0, bounces: 0, pops: 0, max_rise: 0.0, resim_max: 0.0, resim_bad: 0, max_stuck: 0, freed: 0, end: from };
    let mut last_stuck = 0;
    let (mut prev, mut prev_dy) = (from, 0.0f32);
    type Snap = (Position, Rotation, LinearVelocity, AngularVelocity, Stuck, Option<shared::flight::Flight>);
    let snap = |app: &App| -> Snap {
        let w = app.world();
        (*w.get::<Position>(p).unwrap(), *w.get::<Rotation>(p).unwrap(), *w.get::<LinearVelocity>(p).unwrap(), *w.get::<AngularVelocity>(p).unwrap(), *w.get::<Stuck>(p).unwrap(), w.get::<shared::flight::Flight>(p).copied())
    };
    let restore = |app: &mut App, s: &Snap| {
        let mut e = app.world_mut().entity_mut(p);
        e.insert((s.0, s.1, s.2, s.3, s.4));
        if let Some(f) = s.5 {
            e.insert(f);
        }
    };
    let mut hist: Vec<Snap> = vec![];
    let resim = std::env::var("STUCK_RESIM").is_ok_and(|v| v == "1");
    for i in 0..120 {
        let (pos, loco, stuck) = tick(&mut app, &input);
        hist.push(snap(&app));
        if resim && i >= 3 && i % 10 == 9 {
            let truth = snap(&app);
            restore(&mut app, &hist[i - 3]);
            for _ in 0..3 {
                tick(&mut app, &input);
            }
            let err = app.world().get::<Position>(p).unwrap().0.distance(truth.0.0);
            r.resim_max = r.resim_max.max(err);
            if err > 0.02 {
                r.resim_bad += 1;
            }
            restore(&mut app, &truth);
        }
        if trace {
            let w = app.world();
            let ctl = w.get::<bevy_tnua::prelude::TnuaController<CharacterScheme>>(p).unwrap();
            let sens = w.get::<bevy_tnua::TnuaSensorsEntities<CharacterScheme>>(p);
            let _ = sens;
            println!("    t pos ({:.2},{:.2},{:.2}) v ({:.2},{:.2},{:.2}) grounded {} air {:?}", pos.x, pos.y, pos.z, loco.velocity.x, loco.velocity.y, loco.velocity.z, loco.grounded, ctl.is_airborne().ok());
        }
        r.max_speed = r.max_speed.max(loco.velocity.length());
        if loco.grounded {
            r.max_vy = r.max_vy.max(loco.vertical_speed.abs());
            if loco.vertical_speed.abs() > 2.0 {
                r.bounces += 1;
            }
        }
        let dy = pos.y - prev.y;
        if ((dy - prev_dy) * TICK_HZ as f32).abs() > 3.0 {
            r.pops += 1;
        }
        r.max_rise = r.max_rise.max(dy * TICK_HZ as f32);
        prev = pos;
        prev_dy = dy;
        r.max_stuck = r.max_stuck.max(stuck);
        if last_stuck >= STUCK_TICKS && stuck == 0 {
            r.freed += 1;
        }
        last_stuck = stuck;
        r.end = pos - Vec3::Y * FLOAT_HEIGHT;
    }
    r.moved = (r.end - (from - Vec3::Y * FLOAT_HEIGHT)).with_y(0.0).length();
    r
}
