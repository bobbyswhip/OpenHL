//! `OPENHL_TICKPROF=1`: per-frame / per-fixed-tick timing, logged every 5 s (server, headless bot
//! and windowed client alike: [`crate::movement::MovementPlugin`] adds it). Built for the
//! "wedged broom = 3 fps" investigation (docs/design/M3b-movement-modes.md): it separates the
//! game logic of a tick (tnua, flight, casts) from avian's step (broad / narrow phase, solver),
//! counts fixed ticks per frame (rollback resimulation included: lightyear replays `FixedMain`)
//! and reports the worst frame of each window.

use std::time::{Duration, Instant};

use avian3d::{
    collision::CollisionDiagnostics,
    dynamics::solver::SolverDiagnostics,
    prelude::*,
    schedule::PhysicsSystems,
};
use bevy::{app::RunFixedMainLoopSystems, prelude::*};

pub fn enabled() -> bool {
    std::env::var("OPENHL_TICKPROF").is_ok_and(|v| v != "0")
}

pub struct TickProfPlugin;

impl Plugin for TickProfPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Prof>()
            .add_systems(First, frame_start)
            .add_systems(Last, frame_end)
            .add_systems(RunFixedMainLoop, loop_start.in_set(RunFixedMainLoopSystems::BeforeFixedMainLoop))
            .add_systems(RunFixedMainLoop, loop_end.in_set(RunFixedMainLoopSystems::AfterFixedMainLoop))
            .add_systems(FixedFirst, tick_start)
            .add_systems(FixedPostUpdate, phys_start.before(PhysicsSystems::First))
            .add_systems(FixedPostUpdate, phys_end.after(PhysicsSystems::Last));
    }
}

#[derive(Resource)]
struct Prof {
    frame_t0: Instant,
    loop_t0: Instant,
    tick_t0: Instant,
    phys_t0: Instant,
    window_t0: Instant,
    // This frame.
    ticks: u32,
    loop_time: Duration,
    // This window.
    frames: u32,
    frame_ms: Vec<f32>,
    loop_ms_max: f32,
    ticks_max: u32,
    ticks_total: u32,
    logic_ms_sum: f32,
    logic_ms_max: f32,
    phys_ms_sum: f32,
    phys_ms_max: f32,
    narrow_ms_max: f32,
    narrow_ms_sum: f32,
    solver_ms_sum: f32,
    broad_ms_max: f32,
    solver_ms_max: f32,
    contacts_max: u32,
    /// The worst frame's breakdown.
    worst: (f32, u32, f32),
}

impl Default for Prof {
    fn default() -> Self {
        let now = Instant::now();
        Prof {
            frame_t0: now,
            loop_t0: now,
            tick_t0: now,
            phys_t0: now,
            window_t0: now,
            ticks: 0,
            loop_time: Duration::ZERO,
            frames: 0,
            frame_ms: vec![],
            loop_ms_max: 0.0,
            ticks_max: 0,
            ticks_total: 0,
            logic_ms_sum: 0.0,
            logic_ms_max: 0.0,
            phys_ms_sum: 0.0,
            phys_ms_max: 0.0,
            narrow_ms_max: 0.0,
            narrow_ms_sum: 0.0,
            solver_ms_sum: 0.0,
            broad_ms_max: 0.0,
            solver_ms_max: 0.0,
            contacts_max: 0,
            worst: (0.0, 0, 0.0),
        }
    }
}

fn ms(d: Duration) -> f32 {
    d.as_secs_f32() * 1000.0
}

fn frame_start(mut p: ResMut<Prof>) {
    p.frame_t0 = Instant::now();
    p.ticks = 0;
    p.loop_time = Duration::ZERO;
}

fn loop_start(mut p: ResMut<Prof>) {
    p.loop_t0 = Instant::now();
}

fn loop_end(mut p: ResMut<Prof>) {
    let d = p.loop_t0.elapsed();
    p.loop_time += d;
}

fn tick_start(mut p: ResMut<Prof>) {
    p.tick_t0 = Instant::now();
    p.ticks += 1;
}

fn phys_start(mut p: ResMut<Prof>) {
    let now = Instant::now();
    let logic = ms(now - p.tick_t0);
    p.phys_t0 = now;
    p.logic_ms_sum += logic;
    p.logic_ms_max = p.logic_ms_max.max(logic);
}

fn phys_end(mut p: ResMut<Prof>, col: Option<Res<CollisionDiagnostics>>, sol: Option<Res<SolverDiagnostics>>) {
    let phys = ms(p.phys_t0.elapsed());
    p.phys_ms_sum += phys;
    p.phys_ms_max = p.phys_ms_max.max(phys);
    if let Some(c) = col {
        p.narrow_ms_max = p.narrow_ms_max.max(ms(c.narrow_phase));
        p.narrow_ms_sum += ms(c.narrow_phase);
        p.broad_ms_max = p.broad_ms_max.max(ms(c.broad_phase));
        p.contacts_max = p.contacts_max.max(c.contact_count);
    }
    if let Some(s) = sol {
        let total = s.prepare_constraints + s.warm_start + s.solve_constraints + s.relax_velocities + s.integrate_velocities + s.integrate_positions + s.swept_ccd;
        p.solver_ms_max = p.solver_ms_max.max(ms(total));
        p.solver_ms_sum += ms(total);
    }
}

/// Active contact pairs by the two bodies' kinds (`D` dynamic, `K` kinematic, `S` static, `-` no
/// body), touching / all, largest first: which pairs the narrow phase pays for each tick.
fn pair_census(graph: &avian3d::collision::contact_types::ContactGraph, kinds: &Query<&RigidBody>) -> String {
    let kind = |b: Option<Entity>| match b.and_then(|b| kinds.get(b).ok()) {
        Some(RigidBody::Dynamic) => 'D',
        Some(RigidBody::Kinematic) => 'K',
        Some(RigidBody::Static) => 'S',
        None => '-',
    };
    let mut n: std::collections::BTreeMap<String, (u32, u32)> = Default::default();
    for p in graph.iter_active() {
        let mut k = [kind(p.body1), kind(p.body2)];
        k.sort_unstable();
        let e = n.entry(k.iter().collect()).or_default();
        e.0 += p.is_touching() as u32;
        e.1 += 1;
    }
    let mut v: Vec<_> = n.into_iter().collect();
    v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    v.iter().map(|(k, (t, a))| format!("{k} {t}/{a}")).collect::<Vec<_>>().join(", ")
}

fn frame_end(mut p: ResMut<Prof>, bodies: Query<(), With<RigidBody>>, colliders: Query<(), With<Collider>>, graph: Option<Res<avian3d::collision::contact_types::ContactGraph>>, kinds: Query<&RigidBody>) {
    let frame = ms(p.frame_t0.elapsed());
    let (ticks, loop_ms) = (p.ticks, ms(p.loop_time));
    p.frames += 1;
    p.frame_ms.push(frame);
    p.loop_ms_max = p.loop_ms_max.max(loop_ms);
    p.ticks_max = p.ticks_max.max(ticks);
    p.ticks_total += ticks;
    if frame > p.worst.0 {
        p.worst = (frame, ticks, loop_ms);
    }
    if p.window_t0.elapsed() < Duration::from_secs(5) {
        return;
    }
    let mut v = std::mem::take(&mut p.frame_ms);
    v.sort_by(f32::total_cmp);
    let pct = |q: f32| v.get(((v.len() as f32 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
    let n = p.ticks_total.max(1) as f32;
    info!(
        "tickprof: {} frames, frame ms p50 {:.1} p99 {:.1} max {:.1} (worst: {} ticks, fixed loop {:.1} ms) | ticks/frame max {} total {} | per tick: logic mean {:.2} max {:.2} ms, physics mean {:.2} max {:.2} ms (narrow mean {:.2} max {:.2}, broad max {:.2}, solver mean {:.2} max {:.2}), contacts max {} | {} bodies, {} colliders | pairs touching/active by body kinds: {}",
        p.frames,
        pct(0.5),
        pct(0.99),
        pct(1.0),
        p.worst.1,
        p.worst.2,
        p.ticks_max,
        p.ticks_total,
        p.logic_ms_sum / n,
        p.logic_ms_max,
        p.phys_ms_sum / n,
        p.phys_ms_max,
        p.narrow_ms_sum / n,
        p.narrow_ms_max,
        p.broad_ms_max,
        p.solver_ms_sum / n,
        p.solver_ms_max,
        p.contacts_max,
        bodies.iter().count(),
        colliders.iter().count(),
        graph.map_or_else(String::new, |g| pair_census(&g, &kinds)),
    );
    *p = Prof { frame_ms: v.split_off(v.len()), ..Prof::default() };
}
