//! rc176 fade: HL's level dither for region tier swaps (`LevelStreaming.DitherTransitionTime`
//! 0.3 s, `LevelStreaming.DitherOutBias` 0.9, docs/research/flight-rendering.md §1.2).
//!
//! A tier that comes in while the world is on screen spawns *held* (every part carries
//! [`OpenhlMeshFade::hold`]: drawn, but dithered fully away and casting no shadow). Once it is
//! complete and shown (`stream::choose_tiers`, the same moment the old tier used to go), it fades
//! in over 0.3 s; the region's previous tier stays drawn and fades out from 0.9 of that, then
//! unloads (`Tiers::fade_out`). A region going to no tier fades its tier out the same way. The
//! dither runs in the shader from `globals.time` (vendored bevy_pbr `mesh_functions::
//! openhl_fade_level`): each part is re-extracted only when its fade is set and cleared.
//! Shadows are not dithered; they switch once, when the old tier starts fading.
//!
//! `OPENHL_LOD_FADE_S=0` turns it off (read once, in bevy_pbr): parts then spawn as before.

use bevy::{
    camera::visibility::VisibilityRange,
    ecs::{entity_disabling::Disabled, query::Allow},
    pbr::OpenhlMeshFade,
    prelude::*,
};

use super::tier::{TierIndex, Tiers};

/// Fades on (`OPENHL_LOD_FADE_S` > 0).
pub fn enabled() -> bool {
    fade_s() > 0.0
}

/// The fade length (s).
pub fn fade_s() -> f32 {
    bevy::pbr::openhl_lod_fade_s()
}

/// Start units from the incoming fade's start to the outgoing one's (HL's `DitherOutBias`).
pub fn bias_units() -> u16 {
    bevy::pbr::openhl_lod_fade_bias_units()
}

pub fn bias_s() -> f32 {
    f32::from(bias_units()) / OpenhlMeshFade::UNITS_PER_S
}

/// Far end of the range given to parts without one (they need the dither shader variant to fade).
const ALWAYS_END: f32 = 1.0e7;

/// The range a tier part spawns with while fades are on: Bevy draws the time fade only in its
/// visibility-range dither variant, so an unranged part gets a range that never ends, and an
/// abrupt one (no crossfade margin) a 1 cm margin.
pub fn part_range(r: Option<&VisibilityRange>) -> VisibilityRange {
    match r {
        None => VisibilityRange { start_margin: 0.0..0.0, end_margin: ALWAYS_END..ALWAYS_END + 1.0, use_aabb: false },
        Some(r) if r.is_abrupt() => {
            let e = r.end_margin.end;
            VisibilityRange { start_margin: r.start_margin.clone(), end_margin: e..e + 0.01, use_aabb: r.use_aabb }
        }
        Some(r) => r.clone(),
    }
}

/// A tier's fade (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FadeState {
    /// Not fading (spawned visible, or its fade is over).
    #[default]
    Off,
    /// Spawning held, waiting to be complete and shown (since: [`Tiers::fade_now`] s).
    Held { since: f64 },
    /// Fading in from `start` (shader units), begun at `at` s.
    In { start: u16, at: f64 },
}

/// How long a tier may stay held before it is shown anyway (a tier that never completes).
const HELD_MAX_S: f64 = 20.0;
/// ... and has been ready (spawned) this long without completing its distance-streamed cells.
const HELD_READY_MAX_S: f32 = 10.0;

/// Time for both clocks: `Time` (virtual, what the shader's `globals.time` is) as elapsed and
/// wrapped seconds. Runs first in `Update`.
pub fn tick(mut tiers: ResMut<Tiers>, time: Res<Time>) {
    tiers.fade_now = time.elapsed_secs_f64();
    tiers.fade_wrapped = time.elapsed_secs_wrapped();
}

#[derive(Default)]
pub struct FadeLog {
    at: f64,
    ins: u64,
    outs: u64,
    marked: u64,
}

/// Writes the fades the loader and streamer asked for onto every part of those tiers, clears
/// finished fade-ins, and shows tiers held too long. A part without the component (a layer's
/// mesh) is left alone.
pub fn apply_marks(
    mut tiers: ResMut<Tiers>,
    index: Res<TierIndex>,
    mut parts: Query<&mut OpenhlMeshFade, Allow<Disabled>>,
    mut log: Local<FadeLog>,
) {
    let now = tiers.fade_now;
    let done_s = f64::from(bias_s() + fade_s()) + 0.1;
    let wrapped = tiers.fade_wrapped;
    let mut marks = std::mem::take(&mut tiers.fade_marks);
    for t in tiers.active_mut() {
        match t.fade {
            FadeState::In { at, .. } if now - at > done_s => {
                t.fade = FadeState::Off;
                marks.push((t.id, OpenhlMeshFade::NONE));
            }
            FadeState::Held { since } if now - since > HELD_MAX_S && t.ready_for_s().is_some_and(|r| r > HELD_READY_MAX_S) => {
                warn!("fade: {} held {:.0} s ({:.0} s ready) without completing; shown", t.key, now - since, t.ready_for_s().unwrap_or(0.0));
                let start = OpenhlMeshFade::start_unit(wrapped);
                t.fade = FadeState::In { start, at: now };
                marks.push((t.id, OpenhlMeshFade::fade_in(start)));
            }
            _ => {}
        }
    }
    for (id, fade) in marks {
        let mut n = 0u64;
        for &e in index.members.get(&id).into_iter().flatten() {
            if let Ok(mut f) = parts.get_mut(e) {
                if *f != fade {
                    *f = fade;
                }
                n += 1;
            }
        }
        log.marked += n;
        if fade.is_active() && !fade.is_hold() {
            if fade.is_out() {
                log.outs += 1;
            } else {
                log.ins += 1;
            }
        }
        debug!("fade: tier {} {:?} on {n} parts", id.0, fade);
    }
    if now - log.at >= 60.0 {
        if log.ins + log.outs > 0 {
            info!("fade: over {:.0} s: {} fade-ins, {} fade-outs, {} part writes", now - log.at, log.ins, log.outs, log.marked);
        }
        *log = FadeLog { at: now, ..default() };
    }
}

/// The fade a part of a tier in `state` spawns with (None: fades off, no component).
pub fn spawn_fade(state: FadeState) -> Option<OpenhlMeshFade> {
    enabled().then(|| if matches!(state, FadeState::Held { .. }) { OpenhlMeshFade::hold() } else { OpenhlMeshFade::NONE })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unranged and abrupt parts get a crossfading range (the dither variant); others keep theirs.
    #[test]
    fn part_ranges_crossfade() {
        assert!(!part_range(None).is_abrupt());
        let abrupt = VisibilityRange { start_margin: 10.0..10.0, end_margin: 50.0..50.0, use_aabb: false };
        let r = part_range(Some(&abrupt));
        assert!(!r.is_abrupt());
        assert_eq!(r.start_margin, 10.0..10.0);
        assert!(r.end_margin.start == 50.0 && r.end_margin.end > 50.0);
        let soft = VisibilityRange { start_margin: 0.0..0.0, end_margin: 40.0..44.0, use_aabb: false };
        assert!(part_range(Some(&soft)) == soft);
    }

    /// Start units wrap with the period, and the outgoing start lies `bias` after the incoming.
    #[test]
    fn fade_units() {
        assert_eq!(OpenhlMeshFade::start_unit(0.0), 0);
        assert_eq!(OpenhlMeshFade::start_unit(0.01), 1);
        assert_eq!(OpenhlMeshFade::start_unit(16.0), 0);
        // The 3600 s wrap of `Time::elapsed_secs_wrapped` is a whole number of periods.
        assert_eq!(OpenhlMeshFade::start_unit(3599.99), 0);
        assert_eq!(OpenhlMeshFade::later(250, 10), 4);
        assert!(OpenhlMeshFade::hold().is_hold() && OpenhlMeshFade::hold().is_active());
        assert!(!OpenhlMeshFade::fade_in(3).is_hold() && OpenhlMeshFade::fade_in(3).is_active());
        assert!(!OpenhlMeshFade::NONE.is_active());
        assert_eq!(spawn_fade(FadeState::Held { since: 0.0 }), enabled().then(OpenhlMeshFade::hold));
    }
}
