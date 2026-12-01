//! Netcode diagnostics (`OPENHL_NET_DIAG=1`), the server half of `client::net::diag`:
//!
//! - **Tick health** per stats window: frame time (mean / max), fixed ticks per frame (catch-up
//!   bursts), the longest real-time gap between two fixed ticks.
//! - **Input arrival** per player: how often the input for the tick being simulated had not
//!   arrived (lightyear then repeats the last one), and how far ahead of the simulation the
//!   newest received input is (the client's lead, ticks).
//! - **Ground probe** per player (1 Hz): what is under the body and what its capsule overlaps,
//!   by world region, to compare with the client's probe.
//!
//! Read-only.

use std::time::Instant;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{input::native::NativeBuffer, server::input::InputSystems, *};
use shared::{
    PlayerInput,
    movement::{CAPSULE_RADIUS, COLLIDER_HEIGHT, FLOAT_HEIGHT},
    worldcol::{WorldCollider, WorldCollision},
};

pub fn enabled() -> bool {
    std::env::var("OPENHL_NET_DIAG").is_ok_and(|v| v != "0")
}

pub struct NetDiagPlugin;

impl Plugin for NetDiagPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Health>()
            .add_systems(First, frame_start)
            .add_systems(FixedFirst, fixed_tick)
            .add_systems(FixedPreUpdate, input_arrival.before(InputSystems::UpdateActionState))
            .add_systems(Update, (probe, report));
    }
}

#[derive(Resource)]
struct Health {
    window_start: Instant,
    last_frame: Option<Instant>,
    frames: u32,
    frame_sum: f32,
    frame_max: f32,
    ticks: u32,
    ticks_this_frame: u32,
    burst_max: u32,
    last_tick: Option<Instant>,
    tick_gap_max: f32,
    inputs: u32,
    missing: u32,
    lead_min: i32,
    lead_sum: i64,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            window_start: Instant::now(),
            last_frame: None,
            frames: 0,
            frame_sum: 0.0,
            frame_max: 0.0,
            ticks: 0,
            ticks_this_frame: 0,
            burst_max: 0,
            last_tick: None,
            tick_gap_max: 0.0,
            inputs: 0,
            missing: 0,
            lead_min: i32::MAX,
            lead_sum: 0,
        }
    }
}

fn frame_start(mut h: ResMut<Health>) {
    let now = Instant::now();
    if let Some(l) = h.last_frame {
        let dt = (now - l).as_secs_f32() * 1000.0;
        h.frames += 1;
        h.frame_sum += dt;
        h.frame_max = h.frame_max.max(dt);
    }
    h.last_frame = Some(now);
    h.burst_max = h.burst_max.max(h.ticks_this_frame);
    h.ticks_this_frame = 0;
}

fn fixed_tick(mut h: ResMut<Health>) {
    let now = Instant::now();
    if let Some(l) = h.last_tick {
        h.tick_gap_max = h.tick_gap_max.max((now - l).as_secs_f32() * 1000.0);
    }
    h.last_tick = Some(now);
    h.ticks += 1;
    h.ticks_this_frame += 1;
}

fn input_arrival(timeline: Res<LocalTimeline>, mut h: ResMut<Health>, q: Query<&NativeBuffer<PlayerInput>>) {
    let tick = timeline.tick();
    for buf in &q {
        h.inputs += 1;
        if buf.get(tick).is_none() {
            h.missing += 1;
        }
        if let Some(end) = buf.end_tick() {
            let lead = end - tick;
            h.lead_min = h.lead_min.min(lead);
            h.lead_sum += lead as i64;
        }
    }
}

fn report(mut h: ResMut<Health>) {
    let secs = h.window_start.elapsed().as_secs_f32();
    if secs < 5.0 {
        return;
    }
    info!(
        "netdiag: {:.0} fixed ticks/s, frame mean {:.1} ms max {:.1} ms, burst max {} ticks/frame, tick gap max {:.1} ms | inputs: {} of {} player-ticks missing ({:.1} %), client lead min {} mean {:.1} ticks",
        h.ticks as f32 / secs,
        h.frame_sum / h.frames.max(1) as f32,
        h.frame_max,
        h.burst_max,
        h.tick_gap_max,
        h.missing,
        h.inputs,
        100.0 * h.missing as f32 / h.inputs.max(1) as f32,
        if h.lead_min == i32::MAX { 0 } else { h.lead_min },
        h.lead_sum as f32 / h.inputs.max(1) as f32,
    );
    let last_frame = h.last_frame;
    let last_tick = h.last_tick;
    *h = Health { last_frame, last_tick, ..default() };
}

fn probe(
    time: Res<Time>,
    mut next: Local<f32>,
    spatial: SpatialQuery,
    wc: Option<Res<WorldCollision>>,
    players: Query<(Entity, &shared::net::PlayerName, &Position, &LinearVelocity, Has<shared::Character>)>,
    cols: Query<(Option<&WorldCollider>, Option<&RigidBody>, Option<&Name>)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let describe = |e: Entity| {
        let Ok((w, rb, name)) = cols.get(e) else { return format!("{e:?}") };
        let mut s = format!("{e:?}");
        if let Some(n) = name {
            s.push_str(&format!(" \"{n}\""));
        }
        if let Some(rb) = rb {
            s.push_str(&format!(" {rb:?}"));
        }
        if let Some(w) = w {
            let key = wc.as_ref().and_then(|wc| wc.index.regions.get(w.0)).map_or("?", |r| r.key.as_str());
            s.push_str(&format!(" [worldcol {key}]"));
        }
        s
    };
    for (me, name, pos, vel, placed) in &players {
        let filter = SpatialQueryFilter::from_excluded_entities([me]);
        let mut hits = vec![];
        spatial.ray_hits_callback(pos.0 + Vec3::Y * 3.0, Dir3::NEG_Y, 12.0, true, &filter, |h| {
            hits.push(h);
            hits.len() < 6
        });
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        let list: Vec<String> = hits.iter().map(|h| format!("y {:.2}: {}", pos.y + 3.0 - h.distance, describe(h.entity))).collect();
        info!(
            "netdiag: {} placed {placed} feet ({:.2}, {:.2}, {:.2}) v {:.2} | ground: {}",
            name.0,
            pos.x,
            pos.y - FLOAT_HEIGHT,
            pos.z,
            vel.length(),
            if list.is_empty() { "nothing".into() } else { list.join(" | ") }
        );
        let capsule = Collider::capsule(CAPSULE_RADIUS, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS);
        let over = spatial.shape_intersections(&capsule, pos.0, Quat::IDENTITY, &filter);
        if !over.is_empty() {
            let l: Vec<String> = over.iter().take(6).map(|e| describe(*e)).collect();
            info!("netdiag:   {} capsule overlaps {}: {}", name.0, over.len(), l.join(" | "));
        }
    }
}
