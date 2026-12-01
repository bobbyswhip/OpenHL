//! Mount/broom wind (docs/design/sfx.md item 6): a looping bed on the local player only (what the
//! listener hears), gained by `Locomotion::ground_speed` (actually airspeed while flying — the
//! same field broom/mount visuals already read for bank/pitch, `net/broom.rs`/`net/mount.rs`).

use bevy::prelude::*;
use shared::{Locomotion, flight::MoveMode};

use super::{Sfx, SfxTarget, rules};
use crate::camera::LocalPlayer;

/// Wind loudness floor/ceiling (dB) across the broom's speed range.
const MIN_DB: f32 = -24.0;
const MAX_DB: f32 = -6.0;
/// Speed (m/s) at which wind is already at `MAX_DB`.
const FULL_SPEED: f32 = 25.0;

pub fn wind(sfx: Option<Res<Sfx>>, me: Query<(&Locomotion, &GlobalTransform), With<LocalPlayer>>) {
    let Some(sfx) = sfx else { return };
    let Ok((loc, tf)) = me.single() else {
        super::set_loop(&sfx, "wind", None);
        return;
    };
    let flying = matches!(loc.mode, MoveMode::Broom | MoveMode::MountFly);
    if !flying {
        super::set_loop(&sfx, "wind", None);
        return;
    }
    let speed = loc.velocity.length();
    let t = (speed / FULL_SPEED).clamp(0.0, 1.0);
    let gain_db = MIN_DB + (MAX_DB - MIN_DB) * t;
    // On a flying mount: the creature's own flight wind (HL's `Beast_Hippogriff_Flight_Wind_Play`,
    // `Beast_Thestral_Height_Wind_Play`) instead of the broom's.
    let (bank, target) = match mount_wind(loc) {
        Some((bank, name)) => (bank, SfxTarget::Id(rules::fnv(name))),
        None => (rules::BROOM_BANK, SfxTarget::FirstEvent),
    };
    super::set_loop(&sfx, "wind", Some(super::LoopWant { bank, target, gain_db, pos: tf.translation() }));
}

/// The flight-wind event of the mount under a rider in the air (`OPENHL_SFX_MOUNT_FOLEY=0`: the
/// broom's wind for mounts too, as before).
pub fn mount_wind(loc: &Locomotion) -> Option<(&'static str, &'static str)> {
    if loc.mode != MoveMode::MountFly || !super::foley::mount_foley_enabled() {
        return None;
    }
    Some(match loc.mount_kind {
        shared::flight::MountKind::Thestral => ("magicalcreatures_thestral_akb", "Beast_Thestral_Height_Wind_Play"),
        _ => ("magicalcreatures_hippogriff_akb", "Beast_Hippogriff_Flight_Wind_Play"),
    })
}
