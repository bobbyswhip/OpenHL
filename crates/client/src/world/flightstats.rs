//! Flight smoothness meter (RC24 owner report: "flicker, grass coming in/out, frame lag when
//! going faster or turning"): frame-time percentiles and pop counters while flying.
//!
//! Every 10 s while the local player flies (`AreaContext::Flight`), one `flightstats:` line:
//! frame p50 / p95 / p99 / max over the window's flight frames, then the session totals of the
//! flight frames and of each pop counter. Counters are plain atomics bumped by the systems that
//! cause the change (cheap, always on):
//! - `grass_popin`: a grass cell drawn for the first time while the camera was already inside
//!   its visible range (grass appears in view);
//! - `grass_drop`: a drawn cell despawned while the camera was inside its visible range;
//! - `grass_lod_rebake`: a near cell rebuilt for per-instance LOD (each one switched some
//!   instances' LOD; a pop unless the LOD crossfade is on, then counted as `crossfaded`);
//! - `terrain_lod`: a terrain component switched LOD mesh (a pop unless geomorphing is on);
//! - `tier_vis`: a tier's level visibility changed (areas swap/hide; each is a pop);
//! - `stream_switch`: a region's wanted tier changed (detail/proxy/none);
//! - `shed`: the VRAM far-tier shed toggled.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use bevy::prelude::*;

pub static GRASS_POPIN: AtomicU64 = AtomicU64::new(0);
pub static GRASS_DROP: AtomicU64 = AtomicU64::new(0);
pub static GRASS_LOD_REBAKE: AtomicU64 = AtomicU64::new(0);
pub static GRASS_LOD_CROSSFADED: AtomicU64 = AtomicU64::new(0);
pub static TERRAIN_LOD: AtomicU64 = AtomicU64::new(0);
pub static TERRAIN_LOD_MORPHED: AtomicU64 = AtomicU64::new(0);
pub static TIER_VIS: AtomicU64 = AtomicU64::new(0);
pub static STREAM_SWITCH: AtomicU64 = AtomicU64::new(0);
pub static SHED: AtomicU64 = AtomicU64::new(0);

/// Bumps a counter, only while flying (the meter's subject); `FLYING` is set by [`meter`].
pub fn bump(c: &AtomicU64, n: u64) {
    if FLYING.load(Relaxed) != 0 {
        c.fetch_add(n, Relaxed);
    }
}

static FLYING: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct Meter {
    window: Vec<f32>,
    session: Vec<f32>,
    next_log: f32,
}

fn pct(v: &mut [f32], p: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[((v.len() - 1) as f32 * p).round() as usize]
}

pub(crate) fn meter(time: Res<Time<Real>>, areas: Option<Res<super::areas::AreaState>>, mut m: Local<Meter>) {
    let flying = areas.as_ref().is_some_and(|a| a.context == super::areas::AreaContext::Flight);
    let was = FLYING.swap(flying as u64, Relaxed) != 0;
    let now = time.elapsed_secs();
    if flying && was {
        let dt = time.delta_secs() * 1000.0;
        m.window.push(dt);
        m.session.push(dt);
    }
    if now < m.next_log || m.window.is_empty() {
        if !flying && m.next_log < now {
            m.next_log = now + 10.0;
        }
        return;
    }
    m.next_log = now + 10.0;
    let mut w = std::mem::take(&mut m.window);
    let mut s = m.session.clone();
    let c = |a: &AtomicU64| a.load(Relaxed);
    info!(
        "flightstats: window {} frames p50 {:.1} p95 {:.1} p99 {:.1} max {:.1} ms | session {} frames p50 {:.1} p95 {:.1} p99 {:.1} ms | pops: grass_popin {} grass_drop {} grass_lod_rebake {} (crossfaded {}) terrain_lod {} (morphed {}) tier_vis {} stream_switch {} shed {}",
        w.len(),
        pct(&mut w, 0.5),
        pct(&mut w, 0.95),
        pct(&mut w, 0.99),
        w.last().copied().unwrap_or(0.0),
        s.len(),
        pct(&mut s, 0.5),
        pct(&mut s, 0.95),
        pct(&mut s, 0.99),
        c(&GRASS_POPIN),
        c(&GRASS_DROP),
        c(&GRASS_LOD_REBAKE),
        c(&GRASS_LOD_CROSSFADED),
        c(&TERRAIN_LOD),
        c(&TERRAIN_LOD_MORPHED),
        c(&TIER_VIS),
        c(&STREAM_SWITCH),
        c(&SHED),
    );
}

pub(crate) fn build(app: &mut App) {
    app.add_systems(Last, meter);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let mut v: Vec<f32> = (1..=100).map(|x| x as f32).collect();
        assert_eq!(pct(&mut v, 0.5), 51.0);
        assert_eq!(pct(&mut v, 0.99), 99.0);
        assert_eq!(pct(&mut [], 0.5), 0.0);
    }

    /// The meter initialises in a World with and without the area state.
    #[test]
    fn meter_initialises_in_world() {
        let mut world = World::new();
        world.init_resource::<Time<Real>>();
        let mut schedule = Schedule::default();
        schedule.add_systems(meter);
        schedule.initialize(&mut world).expect("meter initialises");
        schedule.run(&mut world);
        world.init_resource::<super::super::areas::AreaState>();
        schedule.run(&mut world);
    }
}
