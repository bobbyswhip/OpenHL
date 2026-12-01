//! M09 capacity: where a server frame's busy time goes, logged every `--stats` seconds as
//! `perf: ...` next to the per-client lines. Three buckets per frame (wall clock, not CPU):
//! - **net-in**: `First` .. the fixed loop (lightyear's receive, message handlers in PreUpdate);
//! - **sim**: the fixed loop (physics, movement, combat, AI: everything on the 60 Hz tick);
//! - **post**: after the fixed loop .. `Last` (Update's game systems, replication send in
//!   PostUpdate).
//!
//! Plus frames/s, fixed ticks/s (60 when the server keeps up) and the frame's p99. Always on: a
//! few `Instant::now()` per frame.

use std::time::Instant;

use bevy::prelude::*;

/// The last `perf:` window's numbers (server hardening: `/status` reads them).
#[derive(Resource, Default, Clone, Copy, Debug)]
pub struct PerfSnapshot {
    pub frames_s: f32,
    pub ticks_s: f32,
    pub busy_mean_ms: f32,
    pub busy_p99_ms: f32,
    pub load_pct: f32,
}

#[derive(Resource, Default)]
struct Perf {
    frame: Option<Instant>,
    fixed_start: Option<Instant>,
    fixed_end: Option<Instant>,
    ticks: u32,
    frames: u32,
    net_in: f64,
    sim: f64,
    post: f64,
    busy: Vec<f32>,
    since: Option<Instant>,
}

pub struct PerfPlugin {
    pub every_s: f32,
}

#[derive(Resource)]
struct Every(f32);

impl Plugin for PerfPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Perf>()
            .init_resource::<PerfSnapshot>()
            .insert_resource(Every(self.every_s))
            .add_systems(First, frame_start)
            .add_systems(RunFixedMainLoop, fixed_start.in_set(bevy::app::RunFixedMainLoopSystems::BeforeFixedMainLoop))
            .add_systems(RunFixedMainLoop, fixed_end.in_set(bevy::app::RunFixedMainLoopSystems::AfterFixedMainLoop))
            .add_systems(FixedFirst, count_tick)
            .add_systems(Last, frame_end);
    }
}

fn frame_start(mut p: ResMut<Perf>) {
    let now = Instant::now();
    p.frame = Some(now);
    p.since.get_or_insert(now);
}

fn fixed_start(mut p: ResMut<Perf>) {
    p.fixed_start = Some(Instant::now());
}

fn fixed_end(mut p: ResMut<Perf>) {
    p.fixed_end = Some(Instant::now());
}

fn count_tick(mut p: ResMut<Perf>) {
    p.ticks += 1;
}

fn frame_end(mut p: ResMut<Perf>, mut snap: ResMut<PerfSnapshot>, every: Res<Every>, players: Query<(), With<crate::ServerPlayer>>) {
    let now = Instant::now();
    let (Some(f), Some(a), Some(b)) = (p.frame.take(), p.fixed_start.take(), p.fixed_end.take()) else { return };
    p.frames += 1;
    p.net_in += a.duration_since(f).as_secs_f64();
    p.sim += b.duration_since(a).as_secs_f64();
    p.post += now.duration_since(b).as_secs_f64();
    let busy = now.duration_since(f).as_secs_f32() * 1000.0;
    p.busy.push(busy);
    let Some(since) = p.since else { return };
    let span = now.duration_since(since).as_secs_f32();
    if span < every.0 {
        return;
    }
    let n = p.frames.max(1) as f64;
    p.busy.sort_by(f32::total_cmp);
    let p99 = p.busy[((p.busy.len() as f32 * 0.99) as usize).min(p.busy.len() - 1)];
    let mean = p.busy.iter().sum::<f32>() / p.busy.len() as f32;
    info!(
        "perf: {} players | {:.0} frames/s, {:.1} ticks/s | busy/frame mean {mean:.2} ms p99 {p99:.2} ms | net-in {:.2} sim {:.2} post {:.2} ms/frame | load {:.0} %",
        players.iter().count(),
        p.frames as f32 / span,
        p.ticks as f32 / span,
        p.net_in * 1000.0 / n,
        p.sim * 1000.0 / n,
        p.post * 1000.0 / n,
        100.0 * mean * p.frames as f32 / (span * 1000.0),
    );
    *snap = PerfSnapshot { frames_s: p.frames as f32 / span, ticks_s: p.ticks as f32 / span, busy_mean_ms: mean, busy_p99_ms: p99, load_pct: 100.0 * mean * p.frames as f32 / (span * 1000.0) };
    *p = Perf::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The perf systems initialise in a World (no access conflicts) and run a frame.
    #[test]
    fn perf_initialises() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, PerfPlugin { every_s: 0.0 }));
        app.update();
        app.update();
        assert!(app.world().resource::<Perf>().frames <= 2);
    }
}
