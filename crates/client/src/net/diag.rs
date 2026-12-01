//! Netcode diagnostics (`OPENHL_NET_DIAG=1`): why does the local player roll back?
//!
//! - **Rollback causes**: right after lightyear's rollback check, the predicted value of every
//!   predicted component at the rollback tick vs the server's confirmed one (which component
//!   mismatched, by how much). Summarised every stats window, the first few logged in full.
//! - **Ground / overlap probes** (1 Hz): what is under the predicted body and under the
//!   server's confirmed position, and what the capsule overlaps (tier / object / world-collider
//!   descriptors), so a world that differs between client and server shows by name.
//! - **Sync**: the local tick, the newest confirmed tick (prediction depth), sync state and input
//!   delay.
//!
//! Read-only: it never changes the simulation.

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    flight::Flight,
    movement::{CAPSULE_RADIUS, COLLIDER_HEIGHT, FLOAT_HEIGHT},
};

use crate::camera::LocalPlayer;

pub fn enabled() -> bool {
    std::env::var("OPENHL_NET_DIAG").is_ok_and(|v| v != "0")
}

pub struct NetDiagPlugin;

impl Plugin for NetDiagPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DiagState>()
            .add_systems(PreUpdate, rollback_causes.after(RollbackSystems::Check).before(RollbackSystems::Prepare))
            .add_systems(PreUpdate, (replay_start.after(RollbackSystems::Check).before(RollbackSystems::Prepare), replay_end.after(RollbackSystems::Rollback)))
            .add_systems(Update, (probe, report));
    }
}

#[derive(Default)]
struct CompStat {
    n: u32,
    max: f32,
    sum: f32,
}

impl CompStat {
    fn add(&mut self, d: f32, threshold: f32) {
        if d > threshold {
            self.n += 1;
        }
        self.max = self.max.max(d);
        self.sum += d;
    }
}

#[derive(Resource, Default)]
struct DiagState {
    window_start: f32,
    rollbacks: u32,
    depth_sum: i64,
    depth_max: i32,
    no_history: u32,
    pos: CompStat,
    rot: CompStat,
    vel: CompStat,
    ang: CompStat,
    flight: u32,
    logged: u32,
    /// Replay cost: wall time of the rollback's resimulation (ms), and ticks replayed.
    replay_started: Option<std::time::Instant>,
    replay_ms: f32,
    replay_ms_max: f32,
    replay_ticks: u32,
}

fn replay_start(manager: Res<PredictionManager>, mut st: ResMut<DiagState>) {
    if manager.get_rollback_start_tick().is_some() {
        st.replay_started = Some(std::time::Instant::now());
    }
}

fn replay_end(metrics: Option<Res<PredictionMetrics>>, mut st: ResMut<DiagState>, mut last: Local<u32>) {
    let Some(t0) = st.replay_started.take() else { return };
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    st.replay_ms += ms;
    st.replay_ms_max = st.replay_ms_max.max(ms);
    if let Some(m) = metrics {
        st.replay_ticks += m.rollback_ticks.wrapping_sub(*last);
        *last = m.rollback_ticks;
    }
}

type HistQ<'w, 's> = Query<
    'w,
    's,
    (
        Option<&'static PredictionHistory<Position>>,
        Option<&'static ConfirmedHistory<Position>>,
        Option<&'static PredictionHistory<Rotation>>,
        Option<&'static ConfirmedHistory<Rotation>>,
        Option<&'static PredictionHistory<LinearVelocity>>,
        Option<&'static ConfirmedHistory<LinearVelocity>>,
        Option<&'static PredictionHistory<AngularVelocity>>,
        Option<&'static ConfirmedHistory<AngularVelocity>>,
        Option<&'static PredictionHistory<Flight>>,
        Option<&'static ConfirmedHistory<Flight>>,
    ),
    With<LocalPlayer>,
>;

fn rollback_causes(manager: Res<PredictionManager>, timeline: Res<LocalTimeline>, time: Res<Time<Real>>, mut st: ResMut<DiagState>, q: HistQ) {
    let Some(t) = manager.get_rollback_start_tick() else { return };
    let Ok((pp, cp, pr, cr, pv, cv, pa, ca, pf, cf)) = q.single() else { return };
    let now = timeline.tick();
    st.rollbacks += 1;
    let depth = now - t;
    st.depth_sum += depth as i64;
    st.depth_max = st.depth_max.max(depth);
    let conf = |h: Option<&ConfirmedHistory<Position>>| h.and_then(|h| h.get_state_at_or_before(t)).and_then(|s| s.value()).map(|p| p.0);
    let (Some(p_pred), Some(p_conf)) = (pp.and_then(|h| h.get(t)).map(|p| p.0), conf(cp)) else {
        st.no_history += 1;
        return;
    };
    let dp = p_pred.distance(p_conf);
    st.pos.add(dp, 0.02);
    let dr = match (pr.and_then(|h| h.get(t)), cr.and_then(|h| h.get_state_at_or_before(t)).and_then(|s| s.value())) {
        (Some(a), Some(b)) => a.angle_between(*b),
        _ => 0.0,
    };
    st.rot.add(dr, 0.05);
    let dv = match (pv.and_then(|h| h.get(t)), cv.and_then(|h| h.get_state_at_or_before(t)).and_then(|s| s.value())) {
        (Some(a), Some(b)) => a.0.distance(b.0),
        _ => 0.0,
    };
    st.vel.add(dv, 0.3);
    let da = match (pa.and_then(|h| h.get(t)), ca.and_then(|h| h.get_state_at_or_before(t)).and_then(|s| s.value())) {
        (Some(a), Some(b)) => a.0.distance(b.0),
        _ => 0.0,
    };
    st.ang.add(da, 1.0);
    let (fp, fc) = (pf.and_then(|h| h.get(t)).copied(), cf.and_then(|h| h.get_state_at_or_before(t)).and_then(|s| s.value()).copied());
    let fl = matches!((fp, fc), (Some(a), Some(b)) if a.mode != b.mode);
    let fdesc = match (fp, fc) {
        (Some(a), Some(b)) => format!(
            " | flight pred {:?}/{:?} fwd {:.2} vert {:.2} lat {:.2} yaw {:.3} boost {:.1} conf {:?}/{:?} fwd {:.2} vert {:.2} lat {:.2} yaw {:.3} boost {:.1}",
            a.mode, a.gait, a.forward, a.vertical, a.lateral, a.yaw, a.boost, b.mode, b.gait, b.forward, b.vertical, b.lateral, b.yaw, b.boost
        ),
        _ => String::new(),
    };
    st.flight += fl as u32;
    if st.logged < 40 {
        st.logged += 1;
        info!(
            "netdiag: rollback #{} at {:.1} s: to tick {} from {} ({depth} ticks) | pos pred ({:.2}, {:.2}, {:.2}) conf ({:.2}, {:.2}, {:.2}) d {dp:.3} m | rot d {dr:.3} rad | vel d {dv:.3} m/s | angvel d {da:.3} | flight mode differs {fl}{fdesc}",
            st.rollbacks,
            time.elapsed_secs(),
            t.0,
            now.0,
            p_pred.x,
            p_pred.y - FLOAT_HEIGHT,
            p_pred.z,
            p_conf.x,
            p_conf.y - FLOAT_HEIGHT,
            p_conf.z,
        );
    }
}

fn report(time: Res<Time<Real>>, settings: Option<Res<super::NetSettings>>, mut st: ResMut<DiagState>) {
    // (The launcher's client has no NetSettings before Play or after an Exit to Main Menu.)
    let Some(settings) = settings else { return };
    let now = time.elapsed_secs();
    if now - st.window_start < settings.args.stats_secs {
        return;
    }
    if st.rollbacks > 0 {
        let s = &*st;
        info!(
            "netdiag: replay cost {:.1} ms total over {:.1} s ({:.2} ms/tick over {} ticks, worst rollback {:.1} ms)",
            s.replay_ms,
            now - s.window_start,
            s.replay_ms / s.replay_ticks.max(1) as f32,
            s.replay_ticks,
            s.replay_ms_max
        );
        let mean = |c: &CompStat| if s.rollbacks > 0 { c.sum / s.rollbacks as f32 } else { 0.0 };
        info!(
            "netdiag: {} rollbacks (mean depth {:.1}, max {} ticks; {} without history) | over tolerance: pos {} (mean {:.3} max {:.3} m), rot {} (max {:.3} rad), vel {} (mean {:.3} max {:.3} m/s), angvel {} (max {:.3}), flight mode {}",
            s.rollbacks,
            s.depth_sum as f32 / s.rollbacks as f32,
            s.depth_max,
            s.no_history,
            s.pos.n,
            mean(&s.pos),
            s.pos.max,
            s.rot.n,
            s.rot.max,
            s.vel.n,
            mean(&s.vel),
            s.vel.max,
            s.ang.n,
            s.ang.max,
            s.flight,
        );
    }
    let logged = st.logged;
    *st = DiagState { window_start: now, logged, ..default() };
}

/// What a collider is (for the probes).
fn describe(
    e: Entity,
    names: &Query<(Option<&Name>, Option<&RigidBody>, Has<Sensor>, Option<&crate::world::tier::TierMember>, Option<&shared::worldcol::WorldCollider>, Has<crate::objects::ObjectOwned>)>,
    tiers: Option<&crate::world::tier::Tiers>,
    wc: Option<&shared::worldcol::WorldCollision>,
) -> String {
    let Ok((name, rb, sensor, tier, wcol, obj)) = names.get(e) else { return format!("{e:?}") };
    let mut s = format!("{e:?}");
    if let Some(n) = name {
        s.push_str(&format!(" \"{n}\""));
    }
    if let Some(rb) = rb {
        s.push_str(&format!(" {rb:?}"));
    }
    if sensor {
        s.push_str(" sensor");
    }
    if obj {
        s.push_str(" object");
    }
    if let Some(t) = tier {
        let key = tiers.and_then(|ts| ts.get_id(t.0)).map_or_else(|| format!("tier#{}", t.0.0), |t| t.key.to_string());
        s.push_str(&format!(" [{key}]"));
    }
    if let Some(w) = wcol {
        let key = wc.and_then(|wc| wc.index.regions.get(w.0)).map_or("?", |r| r.key.as_str());
        s.push_str(&format!(" [worldcol {key}]"));
    }
    s
}

fn probe(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    spatial: SpatialQuery,
    timeline: Res<LocalTimeline>,
    sync: Option<Res<LocalTimelineSync>>,
    status: Res<super::NetStatus>,
    player: Query<(Entity, &Position, Option<&ConfirmedHistory<Position>>, Option<&LinearVelocity>, Has<shared::Character>), With<LocalPlayer>>,
    names: Query<(Option<&Name>, Option<&RigidBody>, Has<Sensor>, Option<&crate::world::tier::TierMember>, Option<&shared::worldcol::WorldCollider>, Has<crate::objects::ObjectOwned>)>,
    tiers: Option<Res<crate::world::tier::Tiers>>,
    wc: Option<Res<shared::worldcol::WorldCollision>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Ok((me, pos, conf, vel, placed)) = player.single() else { return };
    let tiers = tiers.as_deref();
    let wc = wc.as_deref();
    let newest = conf.and_then(|c| c.newest_present());
    let (ctick, cpos) = newest.map_or((None, None), |(t, p)| (Some(t), Some(p.0)));
    let tick = timeline.tick();
    info!(
        "netdiag: t {:.1} s | tick {} confirmed {:?} (depth {:?}) | synced {:?} input delay {:?} speed {:?} | placed {placed} (at {:?}) | pred ({:.2}, {:.2}, {:.2}) v {:.2} | conf {:?}",
        now,
        tick.0,
        ctick.map(|t| t.0),
        ctick.map(|t| tick - t),
        sync.as_ref().map(|s| s.is_synced()),
        sync.as_ref().map(|s| s.input_delay()),
        sync.as_ref().map(|s| s.relative_speed()),
        status.placed_at,
        pos.x,
        pos.y - FLOAT_HEIGHT,
        pos.z,
        vel.map_or(0.0, |v| v.length()),
        cpos.map(|p| format!("({:.2}, {:.2}, {:.2})", p.x, p.y - FLOAT_HEIGHT, p.z)),
    );
    let filter = SpatialQueryFilter::from_excluded_entities([me]);
    let ground = |label: &str, at: Vec3| {
        let mut hits = vec![];
        spatial.ray_hits_callback(at + Vec3::Y * 3.0, Dir3::NEG_Y, 12.0, true, &filter, |h| {
            hits.push(h);
            hits.len() < 6
        });
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        let list: Vec<String> = hits.iter().map(|h| format!("y {:.2}: {}", at.y + 3.0 - h.distance, describe(h.entity, &names, tiers, wc))).collect();
        info!("netdiag:   ground under {label} ({:.2}, {:.2}): {}", at.x, at.z, if list.is_empty() { "nothing".into() } else { list.join(" | ") });
    };
    ground("pred", pos.0);
    if let Some(c) = cpos
        && c.distance(pos.0) > 0.05
    {
        ground("conf", c);
    }
    let capsule = Collider::capsule(CAPSULE_RADIUS, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS);
    for (label, at) in [("pred", Some(pos.0)), ("conf", cpos.filter(|c| c.distance(pos.0) > 0.05))] {
        let Some(at) = at else { continue };
        let over = spatial.shape_intersections(&capsule, at, Quat::IDENTITY, &filter);
        if !over.is_empty() {
            let list: Vec<String> = over.iter().take(6).map(|e| describe(*e, &names, tiers, wc)).collect();
            info!("netdiag:   capsule at {label} overlaps {}: {}", over.len(), list.join(" | "));
        }
    }
}
