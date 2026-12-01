//! Face bones and eye aim: the switches and HL's numbers [`super::saccade`] (the one writer of a
//! head's face bones) and [`super::clips`] use.
//!
//! Research (2026-10-27, `hlassets/examples/facial_probe` `FACIAL_BONES` / `FACIAL_POSE_DUMP`,
//! `aimeyes_probe` `AIMEYES_DUMP`; notes in `scratch/notes/character-motion-protocol.md`):
//! - HL's facial clips move the eyes, the upper lids and the jaw pair (`teeth_lwr` + `tongue_jaw`) by
//!   BONES, not morphs. `Hu_Facial_Idle_anm` (the base face of every character) turns both eyes up to
//!   22.6 deg in held, saccade-like steps (1-4 deg holds, glances of 10-22 deg) and the lids with them;
//!   `Hu_Facial_Pain_Low` glances 15 deg. The face layers used to read only the morph curves, so every
//!   eye stared straight ahead through the whole idle.
//! - HL's pose table turns `eye_lid_left` 11.25 deg for a 45 deg `eye_left` pitch (and 7.8 / 31.4
//!   down): the upper lid follows the eye's pitch at 1/4 ([`LID_FOLLOW`], read again at runtime
//!   from `FacePoses::lid_follow`).
//! - `DA_IdleAimEyes`: a micro-look every 1-2 s, `CentralFocusWeight` 0.85, and the remaining 0.15
//!   split over named glances: `InternalMemoryWeight` 0.08, the other seven 0.01 each ([`GLANCES`]).
//!
//! `OPENHL_FACE_BONES=0`: the clips' bone tracks and the pose-table jaw are off (eyes, lids and jaw
//! hold the bind pose apart from the eye aim and saccades, as before 2026-10-27).
//! `OPENHL_EYE_AIM=0`: no eye aim / vergence on a look target, no lid-follows-gaze, HL-weighted
//! glances replaced by the old uniform box, and `lookat` jitters the head again (the pre-2026-10-27
//! eyes).

use std::sync::OnceLock;

use bevy::prelude::*;

fn env_on(name: &str) -> bool {
    std::env::var(name).map_or(true, |v| v.trim() != "0")
}

/// HL's clip bone tracks and pose-table jaw (`OPENHL_FACE_BONES`, default on).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_FACE_BONES"))
}

/// Eyes that land on a look target (`OPENHL_EYE_AIM`, default on).
pub fn eye_aim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_EYE_AIM"))
}

/// HL's upper-lid share of the eye pitch (pose table: 11.25 / 45 and 7.8 / 31.4).
pub const LID_FOLLOW: f32 = 0.25;
/// Farthest an eye turns from where the head and the clip leave it (rad).
pub const MAX_EYE_TURN: f32 = 30.0 * std::f32::consts::PI / 180.0;
/// Half the distance between the eye bones (Biped_Skeleton rest: x = +-0.029 m).
pub const HALF_IPD_M: f32 = 0.029;

/// HL's idle glance kinds (`DA_IdleAimEyes` weights, `hlassets::export::aimeyes::GLANCES` order) with
/// the direction each one looks, as (left, up) in the character's frame. The directions are the
/// NLP eye-accessing cues the property names come from (from the character's own view: internal
/// dialogue down-left, remembered sound left, feeling / body sensation down-right, constructed image
/// up-right, constructed sound right); smell and taste look down. [I]: HL's native controller isn't
/// readable, so the directions are inferred from the names.
pub const GLANCES: [(f32, f32, f32); 8] = [
    (0.08, 1.0, -0.7),  // InternalMemory: down-left
    (0.01, 1.0, 0.0),   // AuditoryMemory: left
    (0.01, -1.0, -0.7), // EmotionalMemory: down-right
    (0.01, -1.0, 0.8),  // VisualConstruction: up-right
    (0.01, -1.0, 0.0),  // AuditoryConstruction: right
    (0.01, -1.0, -0.7), // BodySensationRecall: down-right
    (0.01, 0.0, -1.0),  // Smell: down
    (0.01, 0.0, -1.0),  // Taste: down
];
/// How far a glance goes (rad, yaw / pitch at full direction): within HL's idle-clip glances.
pub const GLANCE_RAD: Vec2 = Vec2::new(9.0 * std::f32::consts::PI / 180.0, 6.0 * std::f32::consts::PI / 180.0);

/// A glance direction for uniform `u` in 0..1, picked by HL's weights (`weights` = the eight glance
/// weights read from the install, or [`GLANCES`]' own when absent): (left, up) in rad.
pub fn glance(u: f32, weights: Option<&[f32; 8]>) -> Vec2 {
    let w = |i: usize| weights.map_or(GLANCES[i].0, |w| w[i]).max(0.0);
    let total: f32 = (0..8).map(w).sum();
    if total <= 0.0 {
        return Vec2::ZERO;
    }
    let mut x = u * total;
    for (i, g) in GLANCES.iter().enumerate() {
        x -= w(i);
        if x <= 0.0 {
            return Vec2::new(g.1, g.2) * GLANCE_RAD;
        }
    }
    let g = GLANCES[7];
    Vec2::new(g.1, g.2) * GLANCE_RAD
}

/// The (left, up) turn (rad) of an eye-local rotation `q`: the rig's eye bones gaze along local +Y,
/// with local +X the character's left and local +Z down (Biped_Skeleton rest pose).
pub fn yaw_pitch(q: Quat) -> Vec2 {
    let v = q * Vec3::Y;
    Vec2::new(v.x.atan2(v.y), -v.z.atan2(v.y))
}

/// The eye-local pitch (rad, about local X; positive = down) of `q`.
pub fn local_pitch(q: Quat) -> f32 {
    let v = q * Vec3::Y;
    v.z.atan2(v.y)
}

/// Inward turn (rad) of each eye fixating a point `d` m away.
pub fn vergence(d: f32) -> f32 {
    (HALF_IPD_M / d.max(0.2)).atan()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glances_follow_hl_weights() {
        let mut down_left = 0;
        for i in 0..1000 {
            let g = glance(i as f32 / 1000.0, None);
            if g.x > 0.0 && g.y < 0.0 {
                down_left += 1;
            }
        }
        // InternalMemory is 0.08 of the 0.15 off-centre share.
        assert!((500..560).contains(&down_left), "{down_left}");
        assert_eq!(glance(0.5, Some(&[0.0; 8])), Vec2::ZERO);
    }

    #[test]
    fn eye_local_axes() {
        // Local +X is the character's left: a turn about local -Z (= world up) moves the gaze left.
        let left = Quat::from_rotation_z(-0.2);
        let yp = yaw_pitch(left);
        assert!((yp.x - 0.2).abs() < 1e-4 && yp.y.abs() < 1e-5, "{yp}");
        let down = Quat::from_rotation_x(0.1);
        assert!((local_pitch(down) - 0.1).abs() < 1e-5);
        assert!((yaw_pitch(down).y + 0.1).abs() < 1e-5, "local +X turn looks down");
        assert!((vergence(1.0) - 0.029).abs() < 1e-3);
    }
}
