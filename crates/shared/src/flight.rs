//! M3b broom flight (docs/design/M3b-movement-modes.md, research
//! docs/research/movement-and-npcs.md §A.1): a deterministic per-axis
//! impulse/damping integrator driven by HL's `DA_FlyingBroomPhysics_FreeRoamAlt`
//! numbers, run in the same fixed tick on the server and the predicting client.
//!
//! The character keeps its avian body and collider (walls still stop it); while
//! flying, tnua is switched to sense-only, gravity is off, and this module writes
//! the body's velocity and yaw every tick. [`Flight`] is the whole flight state
//! (replicated + predicted), so a rollback replays flight exactly like walking.
//!
//! Controls (all in [`PlayerInput`]): `broom` toggles mount/dismount (edge),
//! stick forward flies along the camera (`yaw` + `pitch`), `sprint` = boost,
//! `turbo` = turbo, `jump` / `descend` = straight up / down, stick sideways
//! strafes. Descending into the ground lands (back to walking).
//!
//! HL units: impulses are UE force-per-second on a 100 kg pawn, so
//! `accel (m/s²) = impulse / 100 kg * 0.01 m/uu`; speeds are uu/s * 0.01.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use avian3d::prelude::*;
use bevy::prelude::*;
use bevy_tnua::{TnuaToggle, TnuaUserControlsSystems};
use serde::{Deserialize, Serialize};

use crate::movement::{Character, PlayerInput, TICK_HZ};

const DT: f32 = 1.0 / TICK_HZ as f32;
const MASS_KG: f32 = 100.0;
const UU: f32 = 0.01;

/// Which controller moves the character.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
pub enum MoveMode {
    /// tnua walk/jump/fall (M1–M3).
    #[default]
    Ground,
    /// Broom flight (this module).
    Broom,
    /// M3b: riding a hippogriff on the ground (tnua with HL's mount gait speeds).
    MountGround,
    /// M3b: riding a hippogriff in the air (this integrator, the mount's gait table).
    MountFly,
    /// M3b: swimming in a water volume (research Part A.7): entered/left by the
    /// server (`server::swim`) rather than a button, same kinematic shape as
    /// `Broom`/`MountFly` (see [`Flight::flying`] and the `swim` system below).
    Swim,
    /// rc95: a traversal (step-up / climb / vault, `crate::traversal`): the body follows the clip's
    /// curve; gravity off, tnua's motor zeroed, as every `Flight::flying` mode.
    Mantle,
}

/// HL's broom gaits (`EBroomGait`-shaped): hover when not pushing forward.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
pub enum BroomGait {
    #[default]
    Hover,
    Passive,
    Boost,
    Turbo,
}

/// One axis of `FlyingBroomPhysics_FreeRoam`: impulse (uu·kg/s²), max speed
/// (uu/s), damping while pushing (min at rest → max at top speed) and when idle.
#[derive(Clone, Copy, Debug)]
pub struct Axis {
    pub impulse: f32,
    pub max_speed_uu: f32,
    pub min_damping: f32,
    pub max_damping: f32,
    pub idle_damping: f32,
}

impl Axis {
    pub fn accel(&self) -> f32 {
        self.impulse / MASS_KG * UU
    }
    pub fn max_speed(&self) -> f32 {
        self.max_speed_uu * UU
    }
    /// One tick: push by `input` (-1..1), damp, cap.
    ///
    /// The cap is this gait's max speed, except right after a gait downshift (boost meter
    /// empties, sprint/turbo released, stick let go): HL does not snap the speed to the new
    /// gait's max, it eases its current max speed toward the new one with `FInterpTo` at
    /// `InterpToMaxSpeedSpeed` ([`INTERP_TO_MAX_SPEED`]). Stateless form: the cap for this tick
    /// is last tick's overspeed decayed by that rate, so `|v|` sheds at most
    /// `(|v| - max) * INTERP_TO_MAX_SPEED * DT` per tick beyond what the axis damping already
    /// takes. Pure f32 on the input alone, so server and predicting client stay bit-identical.
    pub fn step(&self, v0: f32, input: f32) -> f32 {
        let max = self.max_speed();
        let pushing = input.abs() > 0.05;
        let mut v = v0 + input * self.accel() * DT;
        let damping = if pushing {
            self.min_damping + (self.max_damping - self.min_damping) * (v.abs() / max).min(1.0)
        } else {
            self.idle_damping
        };
        v -= v * (damping * DT).min(1.0);
        let cap = max + (v0.abs() - max).max(0.0) * (1.0 - INTERP_TO_MAX_SPEED * DT);
        v.clamp(-cap, cap)
    }
}

/// `DA_FlyingBroomPhysics_FreeRoamAlt.InterpToMaxSpeedSpeed` 0.75 (research §A.1): the
/// `FInterpTo` rate (1/s) at which the broom's current max speed follows a gait change, so a
/// downshift (Boost 19.2 → Passive 15 m/s, Turbo → Passive, Passive → Hover) eases off over a
/// couple of seconds instead of lurching the locked-on camera in one tick.
pub const INTERP_TO_MAX_SPEED: f32 = 0.75;

/// `DA_FlyingBroomPhysics_FreeRoamAlt`, per gait (research §A.1 table).
pub struct GaitSpec {
    pub forward: Axis,
    pub vertical: Axis,
    /// Yaw spring half-life (s): `YawSpringHalflife` 0.45 / the gait's `*YawInterpSpeed` (mean of
    /// min/max): hover 0.30, passive 0.52, boost 0.60, turbo 0.65 s (turning slower at speed, as in
    /// HL). rc94 evidence (scratch notes, `racesim.py`): flown over HL's own race courses
    /// (`DEV_RaceGates`, ~3.8 m rings) this reading passes every gate at turbo, which HL's NPC racer
    /// times (`BroomRaceTimesDynamic`) require; rc93's 1.5× longer reading missed half of them.
    /// Scaled by [`tuning::YAW_HALFLIFE_SCALE`].
    pub yaw_halflife: f32,
    /// `*MaxAnimTurn`, used as the bank limit (deg).
    pub max_bank_deg: f32,
}

const fn axis(impulse: f32, max_speed_uu: f32, min_damping: f32, max_damping: f32, idle_damping: f32) -> Axis {
    Axis { impulse, max_speed_uu, min_damping, max_damping, idle_damping }
}

pub const HOVER: GaitSpec = GaitSpec {
    forward: axis(200_000.0, 700.0, 1.0, 1.5, 0.5),
    vertical: axis(125_000.0, 600.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.45 / 1.5,
    max_bank_deg: 30.0,
};
pub const PASSIVE: GaitSpec = GaitSpec {
    forward: axis(500_000.0, 1500.0, 2.0, 3.0, 2.5),
    vertical: axis(125_000.0, 600.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.45 / 0.86,
    max_bank_deg: 65.0,
};
pub const BOOST: GaitSpec = GaitSpec {
    forward: axis(500_000.0, 2000.0, 1.5, 2.49, 1.5),
    vertical: axis(140_000.0, 850.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.45 / 0.75,
    max_bank_deg: 65.0,
};
pub const TURBO: GaitSpec = GaitSpec {
    forward: axis(2_000_000.0, 2800.0, 1.0, 3.0, 0.1),
    vertical: axis(140_000.0, 850.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.45 / 0.69,
    max_bank_deg: 70.0,
};
/// Hippogriff flight (research A.2: mounted flight hover 300, slow 1200, fast
/// 1800 uu/s; vertical like the broom). Axis response reuses the broom's shape.
pub const MOUNT_HOVER: GaitSpec = GaitSpec {
    forward: axis(200_000.0, 300.0, 1.0, 1.5, 0.5),
    vertical: axis(125_000.0, 600.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.5,
    max_bank_deg: 25.0,
};
pub const MOUNT_SLOW: GaitSpec = GaitSpec {
    forward: axis(400_000.0, 1200.0, 2.0, 3.0, 2.5),
    vertical: axis(125_000.0, 600.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.8,
    max_bank_deg: 50.0,
};
pub const MOUNT_FAST: GaitSpec = GaitSpec {
    forward: axis(450_000.0, 1800.0, 1.5, 2.49, 1.5),
    vertical: axis(140_000.0, 850.0, 1.0, 3.0, 1.5),
    yaw_halflife: 0.95,
    max_bank_deg: 60.0,
};
/// Hippogriff ground gaits: `BP_Hippogriff_Creature` `WalkMovementSpeed` 150.14,
/// `JogMovementSpeed` 360, `SprintMovementSpeed` 1134.3 uu/s.
pub const MOUNT_WALK: f32 = 1.5;
pub const MOUNT_TROT: f32 = 3.6;
pub const MOUNT_GALLOP: f32 = 11.34;
/// Thestral ground gaits (rc94, from the install): `BP_Thestral_Creature` `WalkMovementSpeed`
/// 151.33, `JogMovementSpeed` 363, `SprintMovementSpeed` 1143.75 uu/s.
pub const MOUNT_THESTRAL_WALK: f32 = 1.5133;
pub const MOUNT_THESTRAL_TROT: f32 = 3.63;
pub const MOUNT_THESTRAL_GALLOP: f32 = 11.4375;
/// Graphorn ground gaits (rc94, from the install): `BP_Graphorn_Creature` `WalkMovementSpeed` 300
/// and `SprintMovementSpeed` 1542.8 uu/s; it sets no `JogMovementSpeed`, so its trot is the
/// Ambulatory default 450 uu/s (`AAmbulatory_Character` ctor; rc93 guessed 2.5 / 4.9 m/s).
pub const MOUNT_GRAPHORN_WALK: f32 = 3.0;
pub const MOUNT_GRAPHORN_TROT: f32 = 4.5;
pub const MOUNT_GRAPHORN_GALLOP: f32 = 15.428;
/// Take-off hop from the ground (m/s up).
pub const MOUNT_TAKEOFF_SPEED: f32 = 5.0;

/// Mounted flight (hippogriff / thestral), rc94: HL's `DA_HippogriffMountFlightDynamics` and
/// `BP_CreatureMountComponent.FlyingMovementProperties`, reduced to a deterministic per-tick step
/// (HL integrates lift / drag forces; the observable envelope is these limits).
pub mod mount_air {
    /// `FlyingMovementProperties.MaxAccelerations.Forward` 1000 uu/s².
    pub const MAX_ACCEL: f32 = 10.0;
    /// `SpeedToMaxThrustCurve` (uu/s → thrust share): full to 1200, 0.1 at 1800.
    pub const THRUST_CURVE: [f32; 4] = [12.0, 1.0, 18.0, 0.1];
    /// `BrakingStiffness` 2.5 (1/s) and `MaxBrakingMagnitude` 280 uu/s².
    pub const BRAKING_STIFFNESS: f32 = 2.5;
    pub const MAX_BRAKING: f32 = 2.8;
    /// `MaxTurnRate` 1.6 rad/s.
    pub const MAX_TURN_RATE: f32 = 1.6;
    /// `DesiredYawDeltaToRollCurve` (rad → roll 0..1) and `RollToYawRateFactorCurve` (roll → 0..1).
    pub const YAW_DELTA_TO_ROLL: [f32; 4] = [0.014, 0.0, 0.67, 1.0];
    pub const ROLL_TO_YAW_RATE: [f32; 4] = [0.02, 0.0, 0.2, 1.0];
    /// `SpeedToRollSensitivityCurve` (m/s → 0..1).
    pub const ROLL_SENSITIVITY: [f32; 12] = [0.0, 0.0, 1.5, 0.0, 5.5, 1.0, 12.0, 1.0, 18.0, 0.6, 20.0, 0.6];
    /// `SpeedToPitchSensitivityCurve` (m/s → 0..1).
    pub const PITCH_SENSITIVITY: [f32; 4] = [2.5, 0.0, 6.5, 1.0];
    /// `MaxPitchDegreesUp` 30, `MaxPitchDegreesDown` 35.
    pub const MAX_PITCH_UP: f32 = 30.0 * std::f32::consts::PI / 180.0;
    pub const MAX_PITCH_DOWN: f32 = 35.0 * std::f32::consts::PI / 180.0;
    /// Bank (visual) at full `DesiredYawDeltaToRoll` (deg; no HL number: the rider clips' lean).
    pub const MAX_BANK_DEG: f32 = 45.0;

    /// One tick: forward speed toward `target` (m/s), yaw toward `cam_yaw`, flight pitch from the
    /// camera's. `hover`: the hover gait turns on the spot (HL: `HoverGaitWingPhaseToYawStiffness`),
    /// so the roll sensitivity floor is 1 there. Returns (forward, yaw, yaw rate, pitch, roll 0..1 signed).
    pub fn step(forward: f32, yaw: f32, target: f32, cam_yaw: f32, cam_pitch: f32, hover: bool) -> (f32, f32, f32, f32, f32) {
        let dt = super::DT;
        let v = forward;
        let nv = if target > v {
            let a = MAX_ACCEL * crate::movement::curve_at(&THRUST_CURVE, v.abs()).max(0.0);
            (v + a * dt).min(target)
        } else {
            let b = (BRAKING_STIFFNESS * (v - target)).min(MAX_BRAKING);
            (v - b * dt).max(target)
        };
        let delta = super::wrap(cam_yaw - yaw);
        let roll = crate::movement::curve_at(&YAW_DELTA_TO_ROLL, delta.abs());
        let factor = crate::movement::curve_at(&ROLL_TO_YAW_RATE, roll);
        let sens = if hover { 1.0 } else { crate::movement::curve_at(&ROLL_SENSITIVITY, nv.abs()) };
        let rate = MAX_TURN_RATE * sens * factor;
        let dyaw = delta.signum() * (rate * dt).min(delta.abs());
        let pitch = cam_pitch.clamp(-MAX_PITCH_DOWN, MAX_PITCH_UP) * crate::movement::curve_at(&PITCH_SENSITIVITY, nv.abs());
        (nv, super::wrap(yaw + dyaw), dyaw / dt, pitch, roll * delta.signum())
    }
}

/// A short scripted stretch inside a mode (traversal polish, docs/design/M3b-movement-modes.md
/// "As built — traversal polish"): the animation it plays is HL's, and the rooted ones lock the
/// body for the clip's length on the server and in prediction alike.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
pub enum MovePhase {
    #[default]
    None,
    /// Jumping onto a just-summoned mount (`Hu_Ride_<KIND>_Mount_To_Standing`, rooted).
    Mount,
    /// Getting off a mount on the ground (`Hu_Ride_<KIND>_Dismount_From_Standing`, rooted);
    /// the mode is already `Ground`, `mount_kind` still names the creature walking away.
    Dismount,
    /// A broom touching down and the rider stepping off (`Hu_Broom_Mount_Hover_Land` then
    /// `Hu_Broom_NoStirrups_Dismount`; rooted for the touchdown only).
    BroomLand,
    /// A hard landing from a long fall (`Hu_BM_Land_Hard_v2`, rooted while the knees take it).
    HardLand,
    /// The graphorn's charging ram (`Hu_Ride_Grap_Charging_Attack` + `GRAP_CMBT_Ride_Charging_Attack`).
    Charge,
    /// rc95 traversals (`crate::traversal`): `Hu_Climb__5m_LF_Jog_anm`, `Hu_Climb_1m_LF_anm`,
    /// `Hu_Climb_3m_LF_anm`, `Hu_Vault_1m_LF_anm`.
    StepUp,
    Climb,
    ClimbHigh,
    Vault,
}

impl MovePhase {
    /// The body doesn't move by input during this phase.
    pub fn rooted(self) -> bool {
        matches!(self, MovePhase::Mount | MovePhase::Dismount | MovePhase::BroomLand | MovePhase::HardLand)
    }
}

/// Phase lengths (ticks at [`TICK_HZ`]), from the clips' own lengths (decoded with
/// `openhl assets skel`): `Hu_Ride_HIPP_Mount_To_Standing` 1.67 s, `…Dismount_From_Standing`
/// 1.00 s, `Hu_Broom_Mount_Hover_Land` 1.03 s (rooted for its first half: the touchdown),
/// `Hu_BM_Land_Hard_v2` 2.5 s (rooted for its first 1.0 s, until the knees straighten; HL lets you
/// run out of the rest), `GRAP_CMBT_Ride_Charging_Attack` (the ram) 0.8 s.
pub const MOUNT_TICKS: u16 = 100;
pub const DISMOUNT_TICKS: u16 = 60;
pub const BROOM_LAND_TICKS: u16 = 30;
pub const HARD_LAND_TICKS: u16 = 60;
pub const CHARGE_TICKS: u16 = 48;
/// Falls landing faster than this (m/s down) are hard landings. HL picks `Land_Soft` /
/// `Land_Med` / `Land_Hard` in its anim graph (thresholds compiled in, not in the data); these
/// match its feel: a jump (≈5 m/s) is soft, a one-storey drop medium, two storeys or more hard.
pub const MED_LAND_SPEED: f32 = 8.0;
pub const HARD_LAND_SPEED: f32 = 13.0;
/// HL has **no player fall damage**: `BP_Biped_Player` and its movement component carry no
/// fall-damage property, and the only fall-damage curve in the data, `C_FallDamage`
/// (`/Game/Data/ObjectStateData`, 0 below 4 m, 25 % at 4 m, 50 % at 4.75 m, lethal from 5.5 m), is
/// an object-state curve for things dropped by spells (levitated enemies, props), not players.
/// So a long fall only costs the hard-landing root above. [`object_fall_damage`] is that curve,
/// for whoever wires spell drops.
pub fn object_fall_damage(fall_height_m: f32) -> f32 {
    match fall_height_m * 100.0 {
        h if h < 400.0 => 0.0,
        h if h < 475.0 => 0.25,
        h if h < 550.0 => 0.5,
        _ => 5.0,
    }
}

/// Wading (HL's `Hu_BM_MoveLoopWithWadingFwd_Blendspace`: axis `Wading` 0..1 × `Speed` 0..2 =
/// slow walk / walk / jog; at full wading every gait plays `Hu_BM_Water_Walk_Loop_Fwd`, 3.8 m in
/// 4.0 s, at rate 1.0 / 1.15 / 1.3). So full-depth wading moves at 0.95 × that rate.
pub const WADE_WALK_SPEED: f32 = 0.95 * 1.15;
pub const WADE_JOG_SPEED: f32 = 0.95 * 1.3;
/// Depth (feet under the surface, m) where wading starts / is full (shin to thigh).
pub const WADE_START_DEPTH: f32 = 0.15;
pub const WADE_FULL_DEPTH: f32 = 0.7;

/// The wading amount 0..1 for feet `depth` m under a water surface.
pub fn wading_amount(depth: f32) -> f32 {
    ((depth - WADE_START_DEPTH) / (WADE_FULL_DEPTH - WADE_START_DEPTH)).clamp(0.0, 1.0)
}

/// HL's broom boost meter (`DA_FlyingBroomStats_Tier01.BoostStats`, research §A.1): bands of
/// height above the ground with a recharge and a decay rate (per second, of a 100 meter). Within
/// 30 m of the ground boosting is free and the meter refills at 20/s; higher up boosting drains it
/// at 15/s and it refills at 10/s. Turbo drains `TurboDecayRate` 27/s.
pub const BOOST_MAX: f32 = 100.0;
pub const BOOST_FREE_HEIGHT: f32 = 30.0;
pub const BOOST_RECHARGE_LOW: f32 = 20.0;
pub const BOOST_RECHARGE_HIGH: f32 = 10.0;
pub const BOOST_DECAY_HIGH: f32 = 15.0;
pub const TURBO_DECAY: f32 = 27.0;
/// An emptied meter must refill this far before boost works again (no flicker at 0).
pub const BOOST_REARM: f32 = 25.0;
/// How far down the ground is sensed while flying (covers the boost bands) where no terrain
/// heights are known.
const GROUND_SENSE_RANGE: f32 = 40.0;
/// Where terrain heights are known, colliders (roofs, rocks, bridges) only count this close
/// (m below the feet): enough for the ground buffer (1.2 m), landing and the near-ground dismount,
/// and so close that both sides have the collider.
pub const NEAR_SENSE_RANGE: f32 = 4.0;

/// Which creature is summoned by the mount button (M3b: hippogriff done, graphorn and
/// thestral this session — docs/design/M3b-movement-modes.md "next mounts").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflect)]
pub enum MountKind {
    #[default]
    Hippogriff,
    /// Ground-only (research A.3: no `Graphorn_Flying` in `EMountTypes`); `jump` on the
    /// ground never promotes it to `MountFly`.
    Graphorn,
    /// Ground + flight, same mount-component shape and clip catalog shape as the
    /// hippogriff (research A.4); flight numbers are the hippogriff's (unconfirmed
    /// thestral-specific speeds this session).
    Thestral,
}

impl MountKind {
    /// Whether `jump` on the ground may promote this mount into `MountFly`.
    pub fn can_fly(self) -> bool {
        !matches!(self, MountKind::Graphorn)
    }
    /// Ground gait speeds (m/s): walk, trot, gallop.
    pub fn ground_gaits(self) -> (f32, f32, f32) {
        match self {
            MountKind::Hippogriff => (MOUNT_WALK, MOUNT_TROT, MOUNT_GALLOP),
            MountKind::Thestral => (MOUNT_THESTRAL_WALK, MOUNT_THESTRAL_TROT, MOUNT_THESTRAL_GALLOP),
            MountKind::Graphorn => (MOUNT_GRAPHORN_WALK, MOUNT_GRAPHORN_TROT, MOUNT_GRAPHORN_GALLOP),
        }
    }
}

/// Strafe (`Lateral`); HL leaves its idle damping unset, we use the pushing minimum.
pub const LATERAL: Axis = axis(5_000_000.0, 500.0, 1.5, 2.49, 1.5);

impl BroomGait {
    /// The hippogriff's table (no turbo: fastest is `Boost`).
    pub fn mount_spec(self) -> &'static GaitSpec {
        match self {
            BroomGait::Hover => &MOUNT_HOVER,
            BroomGait::Passive => &MOUNT_SLOW,
            BroomGait::Boost | BroomGait::Turbo => &MOUNT_FAST,
        }
    }

    pub fn spec(self) -> &'static GaitSpec {
        match self {
            BroomGait::Hover => &HOVER,
            BroomGait::Passive => &PASSIVE,
            BroomGait::Boost => &BOOST,
            BroomGait::Turbo => &TURBO,
        }
    }
}

/// `GroundBuffer` 120 uu: the broom rides at least this high over the ground.
pub const GROUND_BUFFER: f32 = 1.2;
/// `BP_FlyingBroomCapsule.GroundDismountHeight` 200 uu: a broom press this close to the ground steps off
/// (touchdown + dismount clip); higher up the rider jumps off and falls (rc93 used 1.7 m).
pub const GROUND_DISMOUNT_HEIGHT: f32 = 2.0;
/// Correction strength of the ground buffer (`GroundBuffer` impulse → m/s per m).
const GROUND_BUFFER_K: f32 = 8.0;
/// Flight ceiling (m, our space): HL's `HogwartsCastleBounds` region height
/// (-65800 uu against the courtyard origin at -83000 uu). Anti-cheat by
/// construction: the integrator cannot climb through it.
pub const ALTITUDE_CEILING: f32 = 172.0;
/// `CeilingBuffer` 1000 uu: climbing fades out over this band below the ceiling.
pub const CEILING_BUFFER: f32 = 10.0;
/// `CeilingBufferImpulse` (`MinDamping` = `MaxDamping` 8, `MaxSpeed` 2000 uu/s): a flyer above its
/// region's ceiling is pushed back down at 8 m/s per metre over, at most 20 m/s.
const CEILING_PUSH_K: f32 = 8.0;
const CEILING_PUSH_MAX: f32 = 20.0;

/// One region's flight ceiling (rc94): HL `DA_BroomFlyHeights` (`MountRegionHeights.HeightMap`) on
/// the region's map outline (`hlassets::export::regions::flight_shapes`).
#[derive(Clone, Debug, PartialEq)]
pub struct CeilingRegion {
    pub key: String,
    /// Outlines in UE world cm (x, y), as HL's map splines.
    pub outlines: Vec<Vec<[f32; 2]>>,
    /// Largest outline area (cm²): the smallest containing region wins, as the server's region index.
    pub area: f32,
    /// Ceiling, Bevy world y (m).
    pub top_y: f32,
    /// `bAllowBuffer`: climbing fades through [`CEILING_BUFFER`] below it (else a hard stop).
    pub buffer: bool,
}

/// Every region ceiling the Overland has (filled at startup on the server and the client from the
/// same install data; empty = the single [`ALTITUDE_CEILING`]).
#[derive(Resource, Clone, Debug, Default)]
pub struct FlightCeilings {
    pub regions: Vec<CeilingRegion>,
    /// UE world cm of Bevy's origin (x, y = horizontal, z = height).
    pub origin: [f32; 3],
}

impl FlightCeilings {
    /// Builds the table from region outlines (UE cm) and `MountRegionHeights` rows (key, UE world Z cm,
    /// `bAllowBuffer`); regions without a height row are dropped.
    pub fn new(shapes: Vec<(String, Vec<Vec<[f32; 2]>>)>, heights: &[(String, f32, bool)], origin: [f32; 3]) -> Self {
        let regions = shapes
            .into_iter()
            .filter_map(|(key, outlines)| {
                let (_, z, buffer) = heights.iter().find(|(k, ..)| *k == key)?;
                let area = outlines.iter().map(|o| poly_area(o)).fold(0.0, f32::max);
                Some(CeilingRegion { top_y: (z - origin[2]) / 100.0, key, outlines, area, buffer: *buffer })
            })
            .collect();
        FlightCeilings { regions, origin }
    }

    /// The ceiling over Bevy point (`x`, `z`): (top y, buffered), the smallest containing region's,
    /// else [`ALTITUDE_CEILING`] (buffered).
    pub fn at(&self, x: f32, z: f32) -> (f32, bool) {
        let (ux, uy) = (x * 100.0 + self.origin[0], z * 100.0 + self.origin[1]);
        self.regions
            .iter()
            .filter(|r| r.outlines.iter().any(|o| point_in(o, ux, uy)))
            .min_by(|a, b| a.area.total_cmp(&b.area))
            .map_or((ALTITUDE_CEILING, true), |r| (r.top_y, r.buffer))
    }
}

fn poly_area(o: &[[f32; 2]]) -> f32 {
    (0..o.len()).map(|i| (o[i][0] as f64) * (o[(i + 1) % o.len()][1] as f64) - (o[(i + 1) % o.len()][0] as f64) * (o[i][1] as f64)).sum::<f64>().abs() as f32 * 0.5
}

fn point_in(poly: &[[f32; 2]], x: f32, y: f32) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let (mut c, mut j) = (false, n - 1);
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
        j = i;
    }
    c
}

/// The vertical velocity the ceiling allows (pure): climbing fades through the buffer band below a
/// buffered ceiling (a hard stop at an unbuffered one); above it, HL's `CeilingBufferImpulse` pushes down.
pub fn ceiling_vy(vy: f32, y: f32, top: f32, buffered: bool) -> f32 {
    let room = top - y;
    if room < 0.0 {
        return vy.min(-(-room * CEILING_PUSH_K).min(CEILING_PUSH_MAX));
    }
    if vy > 0.0 {
        let band = if buffered { CEILING_BUFFER } else { 0.05 };
        if room < band {
            return vy * (room / band).max(0.0);
        }
    }
    vy
}
/// Camera pitch that steers (clamped; HL pitches the broom up to about this).
pub const MAX_FLIGHT_PITCH: f32 = 1.05;
/// Take-off hop when mounting (m/s up).
pub const TAKEOFF_SPEED: f32 = 3.0;
/// Ticks after mounting during which the ground buffer can't land us again.
const TAKEOFF_TICKS: u32 = 30;
/// Bank per rad/s of turn, and the bank/visual smoothing half-life (`AnimSpeedHalflife`).
const BANK_PER_YAW_RATE: f32 = 0.45;
const BANK_HALFLIFE: f32 = 0.2;
/// Highest speed any flight gait can produce (turbo along a steep pitch + climb):
/// the network speed cap for flying characters.
pub const MAX_FLIGHT_SPEED: f32 = 2800.0 * UU * 1.15;

/// All flight state: replicated and predicted with rollback.
#[derive(Component, Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Reflect)]
pub struct Flight {
    pub mode: MoveMode,
    pub gait: BroomGait,
    /// M3b: which creature is mounted while `mode` is `MountGround` / `MountFly` (set from
    /// `PlayerInput::mount_kind` the moment `MountGround` is entered; meaningless on foot).
    pub mount_kind: MountKind,
    /// Axis speeds (m/s): along the flight direction, vertical, strafe.
    pub forward: f32,
    pub vertical: f32,
    pub lateral: f32,
    /// Body yaw (rad, `PlayerInput::yaw` convention) and its rate (rad/s).
    pub yaw: f32,
    pub yaw_rate: f32,
    /// Visual bank (rad, + = right wing down) and pitch (rad, + = nose up).
    pub bank: f32,
    pub pitch: f32,
    /// The last `PlayerInput::broom_presses` / `mount_presses` acted on: a press is any change of
    /// the counter, so it survives input ticks that reach the server late or get lost (an
    /// edge-triggered button held for a few ticks didn't — the low-fps "bot broom/mount steps never
    /// change the mode online" bug).
    pub broom_seen: u8,
    pub mount_seen: u8,
    /// The counters above have been adopted from the input once (a freshly spawned body takes the
    /// client's current counters without acting on them).
    pub synced: bool,
    /// Ticks spent in the current mode.
    pub ticks: u32,
    /// `PlayerInput::jump` last tick (mounted take-off, graphorn charge).
    pub jump_held: bool,
    /// The current scripted stretch and its ticks left.
    pub phase: MovePhase,
    pub phase_ticks: u16,
    /// On foot: airborne last tick, and the fastest fall speed (m/s, negative) of this airtime.
    pub airborne: bool,
    pub air_min_vy: f32,
    /// Wading amount 0..1 (on foot in shallow water; see [`wading_amount`]).
    pub wading: f32,
    /// Broom boost meter (0..[`BOOST_MAX`]) and whether it was emptied (re-arms at [`BOOST_REARM`]).
    pub boost: f32,
    pub boost_empty: bool,
    /// M3b swim buoyancy: the water surface's world y the moment `server::swim::sense_water`
    /// put this character into [`MoveMode::Swim`] (`None` off the water). Deliberately **not**
    /// refreshed every tick while swimming (only on the Ground→Swim transition, same as `mode`
    /// itself, which is also server-decided rather than predicted): a lake's surface doesn't
    /// move, so after the one correction at entry the predicting client and the server agree on
    /// this value for the rest of the swim — no rollback every tick, just the single expected
    /// correction any mode change already causes (see `fresh`/`toggle_mode`). A long swim across
    /// two volumes of different height (e.g. a sloped river) only updates at the next Ground
    /// hand-off, a known simplification (docs/design/water.md).
    pub water_surface_y: Option<f32>,
    /// rc94: the pitch the broom flies along (rad, + = nose up), easing toward the camera pitch at
    /// HL's `PitchInterpSpeed` ([`tuning::PITCH_INTERP_SPEED`]) instead of snapping to it.
    #[serde(default)]
    pub aim_pitch: f32,
    /// rc94: on foot with HL's model, the speed the walk is ramping (m/s, before collision): HL's
    /// root motion keeps running at it while a wall takes the part of the move that goes into it.
    #[serde(default)]
    pub walk_speed: f32,
}

/// Flight properties (rc94 locomotion pass): `predicted`, so the server and the owner's prediction agree.
pub mod tuning {
    crate::tunables! {
        prefix = "flight";
        /// How fast the broom's flight pitch follows the camera (1/s, an `FInterpTo` rate):
        /// `DA_FlyingBroomPhysics_FreeRoamAlt.PitchInterpSpeed` 0.73. 0 = the rc93 snap to the camera.
        #[prop(unit = "1/s", min = 0.0, max = 60.0, scope = Predicted, reload = Restart)]
        pub static PITCH_INTERP_SPEED: f32 = 0.73;
        /// Broom yaw spring half-life multiplier on `YawSpringHalflife / *YawInterpSpeed`
        /// (hover 0.30 / passive 0.52 / boost 0.60 / turbo 0.65 s). 1.5 = the rc93 reading.
        #[prop(min = 0.1, max = 10.0, scope = Predicted, reload = Restart)]
        pub static YAW_HALFLIFE_SCALE: f32 = 1.0;
        /// Per-region flight ceilings: HL `DA_BroomFlyHeights` on the region outlines
        /// (`FlightCeilings`, loaded from the install on both sides); off = the single 172 m castle
        /// ceiling everywhere (rc93). 15 of HL's 26 rows have a map outline (the 13 main regions,
        /// `HogwartsRegion` via `HogwartsInitialRegion`, the castle footprint as
        /// `HogwartsCastleBounds`); elsewhere the castle ceiling.
        #[prop(scope = Predicted, reload = Restart)]
        pub static REGION_CEILINGS: bool = true;
        /// Hippogriff / thestral flight on HL's envelope (`flight::mount_air`: 10 m/s² thrust fading
        /// 12→18 m/s, braking 2.5/s ≤ 2.8 m/s², 1.6 rad/s turns by speed sensitivity, pitch +30/-35°).
        /// Off: the rc93 broom-shaped mount integrator.
        #[prop(scope = Predicted, reload = Restart)]
        pub static MOUNT_AERO: bool = true;
        /// HL's surface swim: slow 1.56 / fast (sprint) 3.0 m/s, `C_SwimTurnAssistCurve` turns, the move
        /// along the facing, start / stop from the swim start / stop clips. Off: the rc93 2.5 m/s swim.
        #[prop(scope = Predicted, reload = Restart)]
        pub static HL_SWIM: bool = true;
        /// With HL's swim: `descend` dives under the surface (ours; HL swims on the surface only).
        #[prop(scope = Predicted, reload = Restart)]
        pub static SWIM_DIVE: bool = false;
    }
}

/// One tick of the broom's flight pitch toward the camera's (`FInterpTo` at `speed`; 0 = snap).
pub fn pitch_step(current: f32, target: f32, speed: f32) -> f32 {
    if speed <= 0.0 {
        return target;
    }
    current + (target - current) * (speed * DT).min(1.0)
}

/// Forward speed (m/s, along the flight direction) from which the visual pitch is the full
/// flight-path angle: HL's hover top speed. Below it the angle fades toward level.
const PITCH_FULL_FORWARD: f32 = 7.0;
/// Share of the flight-path angle kept when not moving forward at all (a sink or climb in place
/// tips the broom only slightly).
const PITCH_IN_PLACE: f32 = 0.1;

/// Visual pitch target (rad, + = nose up) for velocity `v` at axis speed `forward`: the
/// flight-path angle, weighted by how much the broom travels forward (smoothstep from
/// [`PITCH_IN_PLACE`] at rest to 1 at [`PITCH_FULL_FORWARD`]), so rising or sinking in place
/// stays near level. Animation only; nothing simulates with it. Pure.
pub fn visual_pitch(v: Vec3, forward: f32) -> f32 {
    if v.length() <= 1.0 {
        return 0.0;
    }
    let hs = Vec2::new(v.x, v.z).length();
    let path = f32::atan2(v.y, hs.max(0.1)).clamp(-MAX_FLIGHT_PITCH, MAX_FLIGHT_PITCH);
    let t = if forward.is_finite() { (forward.abs() / PITCH_FULL_FORWARD).min(1.0) } else { 0.0 };
    let w = t * t * (3.0 - 2.0 * t);
    path * (PITCH_IN_PLACE + (1.0 - PITCH_IN_PLACE) * w)
}

impl Flight {
    /// Moved by a kinematic integrator, not tnua (broom, mounted flight, or
    /// swimming): tnua goes sense-only, gravity off, and `drive_characters` skips
    /// its own walk-basis driving in favour of this module's own systems.
    pub fn flying(&self) -> bool {
        matches!(self.mode, MoveMode::Broom | MoveMode::MountFly | MoveMode::Swim | MoveMode::Mantle)
    }
    /// On the hippogriff (ground or air).
    pub fn mounted(&self) -> bool {
        matches!(self.mode, MoveMode::MountGround | MoveMode::MountFly)
    }
    /// Input doesn't move the body this tick (mounting, dismounting, a touchdown, a hard landing).
    pub fn rooted(&self) -> bool {
        self.phase_ticks > 0 && self.phase.rooted()
    }
    /// A new mode, keeping what outlives a mode change (press counters, held jump, the boost
    /// meter, the creature last ridden).
    fn fresh(&self, mode: MoveMode, yaw: f32) -> Self {
        Flight {
            mode,
            yaw,
            broom_seen: self.broom_seen,
            mount_seen: self.mount_seen,
            synced: self.synced,
            jump_held: self.jump_held,
            boost: self.boost,
            boost_empty: self.boost_empty,
            mount_kind: self.mount_kind,
            wading: self.wading,
            ..default()
        }
    }
    fn with_phase(mut self, phase: MovePhase, ticks: u16) -> Self {
        self.phase = phase;
        self.phase_ticks = ticks;
        self
    }
}

impl Default for Flight {
    fn default() -> Self {
        Flight {
            mode: MoveMode::default(),
            gait: BroomGait::default(),
            mount_kind: MountKind::default(),
            forward: 0.0,
            vertical: 0.0,
            lateral: 0.0,
            yaw: 0.0,
            yaw_rate: 0.0,
            bank: 0.0,
            pitch: 0.0,
            broom_seen: 0,
            mount_seen: 0,
            synced: false,
            ticks: 0,
            jump_held: false,
            phase: MovePhase::None,
            phase_ticks: 0,
            airborne: false,
            air_min_vy: 0.0,
            wading: 0.0,
            boost: BOOST_MAX,
            boost_empty: false,
            water_surface_y: None,
            aim_pitch: 0.0,
            walk_speed: 0.0,
        }
    }
}

/// Height of the ground below the body (m; `f32::INFINITY` when nothing within
/// range), sensed each tick before flying. Not replicated: recomputed.
#[derive(Component, Clone, Copy, Debug)]
pub struct FlightSense {
    /// Feet above whatever is below (terrain, or a collider within [`NEAR_SENSE_RANGE`]): the
    /// ground buffer, landing and the near-ground dismount read it.
    pub ground_below: f32,
    /// Feet above the **terrain** (the shared [`FlightGround`] heightmap) when known, else
    /// `ground_below`: the boost meter's 30 m band reads it (WP-FL7: identical on the server and
    /// the predicting client, whatever colliders each happens to have streamed).
    pub boost_height: f32,
}

impl Default for FlightSense {
    fn default() -> Self {
        Self { ground_below: f32::INFINITY, boost_height: f32::INFINITY }
    }
}

/// A deterministic terrain height lookup both sides share (WP-FL7, docs/research/flight-rendering.md
/// J3): the landscape heights of the converted world (`terrain.json`), not whatever colliders a
/// side has streamed. The client only has colliders for its *detail* tiers (and in flight most
/// tiles are proxies), the server for 60 m around players, so a collider cast gave the two sides
/// different heights over the same spot: different boost bands, a ground-buffer push on one side
/// only, a rollback every tick near the ground.
pub trait HeightSource: Send + Sync + 'static {
    /// World y of the terrain surface at (`x`, `z`) — the highest one at or below `below_y` — or
    /// `None` where no terrain is known (no tile, a landscape hole, not on disk yet).
    fn terrain_y(&self, x: f32, z: f32, below_y: f32) -> Option<f32>;
    /// A flyer is at `p` moving at `v`: make sure the terrain it is about to need is loadable
    /// (materialise the tiles). Never blocks. Default: nothing.
    fn prefetch(&self, _p: Vec3, _v: Vec3) {}
}

/// The [`HeightSource`] of the current world (absent: flat world / no world loaded; the flight
/// ground sense then falls back to the collider cast).
#[derive(Resource, Clone)]
pub struct FlightGround(pub std::sync::Arc<dyn HeightSource>);

/// Something external may forbid flying this tick (M6: knocked out / stunned).
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct FlightBlocked(pub bool);

/// A water body's swim volume (Bevy space) and its visible surface height. Shared (not server-only)
/// so the predicting client runs the same entry/exit test on the same data.
#[derive(Clone, Debug, PartialEq)]
pub struct SwimVolume {
    pub center: Vec3,
    pub half_extents: Vec3,
    pub rot: Quat,
    /// World y of the visible water surface (the body's texture-derived surface when known,
    /// else the box top — the Black Lake's box top sits ~1 m above its visible surface).
    pub surface_y: f32,
    /// The world it belongs to: `None` = the Overland, `Some(key)` = that separate world (a dungeon).
    /// Every world's local frame overlaps the Overland's near the castle, so a volume only ever
    /// counts for characters in its own world ([`PlayerWorld`](crate::net::PlayerWorld)).
    pub world: Option<String>,
}

/// `OPENHL_WATER_ALL_WORLDS=1`: every swim volume counts in every world (the pre-RC40 leak: the
/// Overland's lakes "existed" inside dungeons at the same coordinates).
pub fn water_all_worlds() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WATER_ALL_WORLDS").is_ok_and(|v| v == "1"))
}

/// Which world a character is in, for [`sense_water`]: the replicated `PlayerWorld` with the
/// `net` feature; without it (the renderer-free tools) nothing is ever tagged, so all are Overland.
#[cfg(feature = "net")]
type WorldOfCharacter = crate::net::PlayerWorld;
#[cfg(not(feature = "net"))]
#[derive(Component)]
struct WorldOfCharacter;

#[cfg(feature = "net")]
fn world_key(w: Option<&WorldOfCharacter>) -> Option<&str> {
    match w {
        Some(crate::net::PlayerWorld::Dungeon(k)) => Some(k.as_str()),
        _ => None,
    }
}
#[cfg(not(feature = "net"))]
fn world_key(_: Option<&WorldOfCharacter>) -> Option<&str> {
    None
}

/// The volumes that count for a character in `world` (`None` = the Overland).
pub fn volumes_for<'a>(vols: &'a [SwimVolume], world: Option<&str>) -> std::borrow::Cow<'a, [SwimVolume]> {
    if water_all_worlds() || vols.iter().all(|v| v.world.as_deref() == world) {
        return std::borrow::Cow::Borrowed(vols);
    }
    std::borrow::Cow::Owned(vols.iter().filter(|v| v.world.as_deref() == world).cloned().collect())
}

impl SwimVolume {
    pub fn contains(&self, p: Vec3) -> bool {
        let local = self.rot.inverse() * (p - self.center);
        local.x.abs() <= self.half_extents.x && local.y.abs() <= self.half_extents.y && local.z.abs() <= self.half_extents.z
    }
}

/// Every loaded swim volume. Filled by `server::swim` (from `water.json`) and by the client's
/// water loader (from its copy of the same file); read by [`sense_water`] in the fixed tick.
#[derive(Resource, Default, Debug)]
pub struct WaterVolumes(pub Vec<SwimVolume>);

impl WaterVolumes {
    /// Adds a volume unless an identical one is already there (both tier reloads and re-scans call this).
    pub fn add(&mut self, v: SwimVolume) {
        if !self.0.iter().any(|o| o.center.distance_squared(v.center) < 1e-4 && o.half_extents.distance_squared(v.half_extents) < 1e-4) {
            self.0.push(v);
        }
    }
}

/// Swimming starts when the feet are this far under the surface (HL's wade-to-swim depth, about
/// chest height on our capsule) and ends only once they are back within [`SWIM_EXIT_DEPTH`] of it
/// (standing in the shallows) — the 0.2 m gap is hysteresis so the edge doesn't flicker.
pub const SWIM_ENTER_DEPTH: f32 = 1.1;
pub const SWIM_EXIT_DEPTH: f32 = 0.4;

/// The Swim entry/exit rule, pure so it can be unit-tested: `mode`/`surface` are the character's
/// current [`Flight::mode`]/[`Flight::water_surface_y`], `feet` its feet position. Returns the new
/// `(mode, water_surface_y)` if it should change. Only `Ground` <-> `Swim` is ever touched (never a
/// broom or mount ride), and the previous history doesn't matter — spawning, being teleported,
/// falling or walking into deep enough water all engage swimming.
pub fn swim_decision(mode: MoveMode, surface: Option<f32>, feet: Vec3, vols: &[SwimVolume]) -> Option<(MoveMode, Option<f32>)> {
    let hit = vols.iter().find(|v| v.contains(feet));
    match (mode, hit) {
        (MoveMode::Ground, Some(v)) if feet.y <= v.surface_y - SWIM_ENTER_DEPTH => Some((MoveMode::Swim, Some(v.surface_y))),
        (MoveMode::Swim, Some(v)) if feet.y > v.surface_y - SWIM_EXIT_DEPTH => Some((MoveMode::Ground, None)),
        (MoveMode::Swim, None) => Some((MoveMode::Ground, None)),
        // Already swimming but the surface was never recorded (e.g. a mode restored without it): arm buoyancy.
        (MoveMode::Swim, Some(v)) if surface.is_none() => Some((MoveMode::Swim, Some(v.surface_y))),
        _ => None,
    }
}

/// Feet deep enough in a volume -> `Swim`; back in the shallows / out of it -> `Ground`. Runs first
/// in the flight tick on both server and predicting client, from the same [`WaterVolumes`] data.
fn sense_water(vols: Res<WaterVolumes>, mut wading: Local<std::collections::HashSet<Entity>>, mut q: Query<(Entity, &Position, &Rotation, &mut Flight, Option<&'static WorldOfCharacter>), With<Character>>) {
    if vols.0.is_empty() {
        return;
    }
    for (e, pos, rot, mut f, world) in &mut q {
        let key = world_key(world);
        let mine = volumes_for(&vols.0, key);
        let vols = &mine[..];
        let feet = pos.0 - Vec3::Y * crate::movement::FLOAT_HEIGHT;
        // Wading (feet in the water but not deep enough to swim): HL's
        // `Hu_BM_MoveLoopWithWadingFwd_Blendspace` — slows the gaits (`drive_characters`) and
        // animates the water walk; logged on entering/leaving.
        let depth_now = vols.iter().find(|v| v.contains(feet)).map(|v| v.surface_y - feet.y);
        let wade = if f.mode == MoveMode::Ground { depth_now.map_or(0.0, wading_amount) } else { 0.0 };
        if (wade - f.wading).abs() > 1e-3 {
            f.wading = wade;
        }
        let is_wading = f.mode == MoveMode::Ground && depth_now.is_some_and(|d| d > WADE_START_DEPTH);
        if is_wading != wading.contains(&e) {
            if is_wading {
                wading.insert(e);
            } else {
                wading.remove(&e);
            }
            info!("water: {e} {} wading at ({:.1}, {:.1}, {:.1}), feet {:.2} m under the surface", if is_wading { "starts" } else { "stops" }, feet.x, feet.y, feet.z, depth_now.unwrap_or(0.0));
        }
        let Some((mode, surface)) = swim_decision(f.mode, f.water_surface_y, feet, vols) else { continue };
        if mode == f.mode {
            f.water_surface_y = surface;
            continue;
        }
        let depth = surface.or(f.water_surface_y).map_or(0.0, |s| s - feet.y);
        info!("swim: {e} {:?} -> {mode:?} at ({:.1}, {:.1}, {:.1}), feet {depth:.2} m under the surface (surface {:?})", f.mode, feet.x, feet.y, feet.z, surface.or(f.water_surface_y));
        let fwd = rot.0 * Vec3::NEG_Z;
        let yaw = f32::atan2(-fwd.x, -fwd.z);
        *f = Flight { water_surface_y: surface, wading: 0.0, ..f.fresh(mode, yaw) };
    }
}

/// System set of the flight tick (runs before tnua's user controls).
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct FlightSystems;

pub struct FlightPlugin;

impl Plugin for FlightPlugin {
    fn build(&self, app: &mut App) {
        app.register_type::<Flight>()
            .init_resource::<WaterVolumes>()
            .add_observer(on_character_added)
            .add_systems(
                FixedUpdate,
                (sense_water, toggle_mode, track_landing, sense_ground, fly, flight_walls, swim).chain().in_set(FlightSystems).before(TnuaUserControlsSystems),
            );
    }
}

fn on_character_added(add: On<Add, Character>, mut commands: Commands) {
    commands.entity(add.entity).insert_if_new((Flight::default(), FlightSense::default()));
}

fn wrap(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// What a press of the broom / mount button (or a mounted jump) does in mode `mode`, given the
/// ground under a flyer (`ground_below`, m) and the horizontal speed: the new mode and the
/// phase it starts in. Pure, so the toggle rules are unit-tested below.
pub fn toggle_rule(mode: MoveMode, kind: MountKind, broom: bool, mount: bool, jump: bool, ground_below: f32, ground_speed: f32) -> Option<(MoveMode, MovePhase)> {
    use MoveMode::*;
    match mode {
        Ground if broom => Some((Broom, MovePhase::None)),
        Ground if mount => Some((MountGround, MovePhase::Mount)),
        // Near the ground the rider steps off (touchdown + dismount clip); higher up they jump
        // off and fall (`Hu_Broom_Dismount_JumpAir`).
        Broom if broom => Some((Ground, if ground_below < GROUND_DISMOUNT_HEIGHT { MovePhase::BroomLand } else { MovePhase::None })),
        MountGround if mount => Some((Ground, MovePhase::Dismount)),
        MountFly if mount => Some((Ground, MovePhase::None)),
        MountGround if jump && kind.can_fly() => Some((MountFly, MovePhase::None)),
        // The graphorn can't fly: jump while galloping is its charging ram.
        MountGround if jump && kind == MountKind::Graphorn && ground_speed > kind.ground_gaits().2 * 0.6 => Some((MountGround, MovePhase::Charge)),
        _ => None,
    }
}

fn phase_len(p: MovePhase) -> u16 {
    match p {
        MovePhase::None => 0,
        MovePhase::Mount => MOUNT_TICKS,
        MovePhase::Dismount => DISMOUNT_TICKS,
        MovePhase::BroomLand => BROOM_LAND_TICKS,
        MovePhase::HardLand => HARD_LAND_TICKS,
        MovePhase::Charge => CHARGE_TICKS,
        MovePhase::StepUp => crate::traversal::Kind::StepUp.ticks(),
        MovePhase::Climb => crate::traversal::Kind::Climb.ticks(),
        MovePhase::ClimbHigh => crate::traversal::Kind::ClimbHigh.ticks(),
        MovePhase::Vault => crate::traversal::Kind::Vault.ticks(),
    }
}

/// Broom on a `broom_presses` change, mount on a `mount_presses` change (take-off with a `jump`
/// press while mounted on the ground); knocked out or blocked → on foot. Phases count down here.
/// Also switches tnua and gravity to match the mode (derived every tick, so a rollback that
/// restores `Flight` restores them too).
fn toggle_mode(
    mut commands: Commands,
    mut q: Query<(Entity, &PlayerInput, &mut Flight, &FlightSense, &mut LinearVelocity, &Rotation, Option<&FlightBlocked>, Option<&TnuaToggle>, Option<&GravityScale>)>,
) {
    for (e, input, mut f, sense, mut vel, rot, blocked, toggle, gscale) in &mut q {
        let blocked = blocked.is_some_and(|b| b.0);
        if !f.synced {
            // A new body adopts the client's counters without acting on them.
            f.synced = true;
            f.broom_seen = input.broom_presses;
            f.mount_seen = input.mount_presses;
        }
        let pressed = input.broom_presses != f.broom_seen;
        let mount_pressed = input.mount_presses != f.mount_seen;
        let jump_pressed = input.jump && !f.jump_held;
        if f.jump_held != input.jump {
            f.jump_held = input.jump;
        }
        if f.phase_ticks > 0 {
            f.phase_ticks -= 1;
            if f.phase_ticks == 0 {
                f.phase = MovePhase::None;
            }
        }
        use MoveMode::*;
        // No toggling in the middle of a rooted phase: a press then waits (unconsumed) and
        // fires the tick the phase ends, as HL buffers it.
        let busy = f.rooted() && !blocked;
        if !busy {
            if pressed {
                f.broom_seen = input.broom_presses;
            }
            if mount_pressed {
                f.mount_seen = input.mount_presses;
            }
        }
        let ground_speed = Vec2::new(vel.x, vel.z).length();
        let rule = if blocked {
            (f.mode != Ground).then_some((Ground, MovePhase::None))
        } else if busy {
            None
        } else {
            let kind = if f.mode == Ground { input.mount_kind } else { f.mount_kind };
            toggle_rule(f.mode, kind, pressed, mount_pressed, jump_pressed, sense.ground_below, ground_speed)
        };
        if let Some((want, phase)) = rule {
            if want == f.mode {
                // Same mode, new phase (the graphorn's charge).
                *f = f.with_phase(phase, phase_len(phase));
            } else {
                let fwd = rot.0 * Vec3::NEG_Z;
                let yaw = f32::atan2(-fwd.x, -fwd.z);
                // The kind is chosen the moment the mount is summoned (Ground -> MountGround);
                // it carries through MountGround <-> MountFly and the dismount after the ride.
                let kind = if f.mode == Ground && want == MountGround { input.mount_kind } else { f.mount_kind };
                *f = f.fresh(want, yaw).with_phase(phase, phase_len(phase));
                f.mount_kind = kind;
                if want == MountFly {
                    f.forward = ground_speed.min(MOUNT_SLOW.forward.max_speed());
                    f.vertical = MOUNT_TAKEOFF_SPEED;
                    vel.y = vel.y.max(MOUNT_TAKEOFF_SPEED);
                }
                if want == Broom {
                    // Keep the horizontal momentum as forward speed, hop up.
                    f.forward = ground_speed.min(HOVER.forward.max_speed());
                    f.vertical = TAKEOFF_SPEED;
                    vel.y = vel.y.max(TAKEOFF_SPEED);
                }
                if f.rooted() {
                    vel.x = 0.0;
                    vel.z = 0.0;
                }
            }
        } else {
            f.ticks = f.ticks.saturating_add(1);
        }
        // The boost meter refills off the broom too (at the near-ground rate).
        if f.mode != Broom && f.boost < BOOST_MAX {
            f.boost = (f.boost + BOOST_RECHARGE_LOW * DT).min(BOOST_MAX);
        }
        // tnua stays `Enabled` while flying: its motor is zeroed by `movement::limit_motors`
        // instead of `SenseOnly`, whose avian backend skipped every other body's motor that tick.
        let (want_toggle, gravity) = if f.flying() { (TnuaToggle::Enabled, 0.0) } else { (TnuaToggle::Enabled, 1.0) };
        // (rc94: compare the gravity too. Both modes keep tnua `Enabled`, so keying the insert on the
        // toggle alone left every flyer under full gravity: the integrator rewrote the velocity each
        // tick, but each step still fell ½·g·dt² — a hover sank ~0.08 m/s for ever.)
        if toggle != Some(&want_toggle) || gscale.map_or(1.0, |g| g.0) != gravity {
            commands.entity(e).insert((want_toggle, GravityScale(gravity)));
        }
    }
}

/// Ground under each flyer: the shared terrain heights ([`FlightGround`]) plus a short collider
/// cast for what stands on the terrain; without terrain data (castle interiors, dungeons, flat
/// world) the old 40 m collider cast. The ground buffer, the near-ground dismount and the boost
/// meter's height bands read it.
fn sense_ground(
    spatial: SpatialQuery,
    ground: Option<Res<FlightGround>>,
    mut q: Query<(Entity, &Position, &Flight, &mut FlightSense, Option<&LinearVelocity>, Option<&CollisionLayers>)>,
) {
    for (e, pos, f, mut sense, vel, layers) in &mut q {
        if !f.flying() {
            continue;
        }
        let feet = pos.0.y - crate::movement::FLOAT_HEIGHT;
        // Dungeon instances live in their own local frame on their own collision layer (server
        // `dungeons.rs`): the Overland's terrain is not under them.
        let overland = layers.is_none_or(|l| l.memberships.0 & 1 != 0);
        let terrain = ground.as_ref().filter(|_| overland && !no_terrain_sense()).and_then(|g| {
            if let Some(v) = vel {
                g.0.prefetch(pos.0, v.0);
            }
            g.0.terrain_y(pos.0.x, pos.0.z, pos.0.y + 1.0)
        });
        let filter = SpatialQueryFilter::from_excluded_entities([e]);
        let range = if terrain.is_some() { NEAR_SENSE_RANGE } else { GROUND_SENSE_RANGE };
        let cast = spatial
            .cast_shape(&Collider::sphere(0.3), pos.0, Quat::IDENTITY, Dir3::NEG_Y, &ShapeCastConfig::from_max_distance(range), &filter)
            .map(|h| h.distance + 0.3 - crate::movement::FLOAT_HEIGHT);
        let (below, boost) = match terrain {
            Some(t) => {
                let th = (feet - t).max(-1.0);
                (cast.map_or(th, |c| c.min(th)), th)
            }
            None => {
                let c = cast.unwrap_or(f32::INFINITY);
                (c, c)
            }
        };
        if sense.ground_below != below || sense.boost_height != boost {
            sense.ground_below = below;
            sense.boost_height = boost;
        }
    }
}

/// `OPENHL_FLIGHT_NO_TERRAIN_SENSE=1`: A/B only, the old collider-only ground sense (set on both
/// server and client, or flyers mispredict near the ground).
fn no_terrain_sense() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_NO_TERRAIN_SENSE").is_ok_and(|v| v != "0"))
}

/// On foot: the fastest fall of each airtime, and a hard landing (rooted) when it was fast enough.
/// tnua's own airborne flag (last tick's) decides air vs ground, as `update_locomotion` does.
fn track_landing(mut q: Query<(&mut Flight, &LinearVelocity, &bevy_tnua::prelude::TnuaController<crate::movement::CharacterScheme>)>) {
    for (mut f, vel, ctl) in &mut q {
        if f.mode != MoveMode::Ground {
            if f.airborne || f.air_min_vy != 0.0 {
                f.airborne = false;
                f.air_min_vy = 0.0;
            }
            continue;
        }
        let air = ctl.is_airborne().unwrap_or(false);
        if air {
            if !f.airborne || vel.y < f.air_min_vy {
                f.airborne = true;
                f.air_min_vy = f.air_min_vy.min(vel.y);
            }
        } else if f.airborne {
            let impact = -f.air_min_vy;
            f.airborne = false;
            f.air_min_vy = 0.0;
            if impact > HARD_LAND_SPEED && !f.rooted() {
                *f = f.with_phase(MovePhase::HardLand, HARD_LAND_TICKS);
            }
        }
    }
}

/// HL's broom upgrade tiers (`DA_FlyingBroomStats_Tier01..04`, `FlyingBroomStats`, read from the
/// install): `BP_FlyingBroomCapsule.ApplyBroomStats` walks its `STR_BroomStats` list ("ordered from
/// highest to lowest") and takes the first whose `LockID` the player has unlocked: `Broom_Upgrade3` ->
/// Tier01, `Broom_Upgrade2` -> Tier02, `Broom_Upgrade1` -> Tier03, none -> Tier04 ("fallback to lowest
/// tier if no stats unlocked"). The speed multipliers scale the gait's top speed; the boost meter's
/// first `BoostStats` band (free boosting, 20/s recharge) reaches `HeightFromGround`, the higher bands
/// drain boost at their `DecayRate` and recharge at 10/s. `TurboDecayRate` 27 and `TurboGateBoostGain`
/// 40 are the same in every tier; `BarrelRollCooldown` is 0 in all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BroomStats {
    /// `PassiveSpeedMultiplier`, `BoostSpeedMultiplier`, `TurboSpeedMultiplier` (Tier01: unset = 1).
    pub passive: f32,
    pub boost: f32,
    pub turbo: f32,
    /// `BoostStats[0].HeightFromGround` (m): boosting is free below it.
    pub free_height: f32,
    /// `BoostStats[1..].DecayRate`: boost drain per second above `free_height`.
    pub decay_high: f32,
}

/// [`BroomStats`] by `Appearance::broom_tier` (0 = no upgrade = HL's Tier04 .. 3 = `Broom_Upgrade3` = Tier01).
pub const BROOM_STATS: [BroomStats; 4] = [
    BroomStats { passive: 0.9, boost: 0.85, turbo: 0.85, free_height: 7.5, decay_high: 30.0 },
    BroomStats { passive: 0.933, boost: 0.9, turbo: 0.91, free_height: 15.0, decay_high: 25.0 },
    BroomStats { passive: 0.966, boost: 0.95, turbo: 0.95, free_height: 22.5, decay_high: 20.0 },
    BroomStats { passive: 1.0, boost: 1.0, turbo: 1.0, free_height: BOOST_FREE_HEIGHT, decay_high: BOOST_DECAY_HIGH },
];

/// `OPENHL_BROOM_TIERS=0` (server and client alike, or every flyer mispredicts): every broom flies on
/// HL's top tier (Tier01), as before 2026-10-21 (the upgrade recipes are cosmetic again).
/// Broom speed from the rider's Flying points (`crate::bloodline`; replicated with the look, so the server and
/// the predicting client agree).
pub fn flying_mul(look: Option<&crate::appearance::Appearance>) -> f32 {
    let pts = look.map_or(0, |a| a.flying.min(crate::bloodline::ATTR_CAP));
    1.0 + pts as f32 * crate::bloodline::PCT_PER_POINT / 100.0
}

pub fn broom_tiers_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| crate::social::env_on("OPENHL_BROOM_TIERS"))
}

/// The stats a broom with upgrade tier `tier` (0..=3) flies on.
pub fn broom_stats(tier: u8) -> &'static BroomStats {
    broom_stats_for(tier, broom_tiers_on())
}

pub fn broom_stats_for(tier: u8, tiers_on: bool) -> &'static BroomStats {
    if tiers_on { &BROOM_STATS[(tier as usize).min(3)] } else { &BROOM_STATS[3] }
}

impl BroomStats {
    /// The gait's top-speed multiplier (hover is not scaled).
    pub fn speed_mul(&self, gait: BroomGait) -> f32 {
        match gait {
            BroomGait::Hover => 1.0,
            BroomGait::Passive => self.passive,
            BroomGait::Boost => self.boost,
            BroomGait::Turbo => self.turbo,
        }
    }
}

/// The boost meter for this tick on HL's top tier ([`boost_step_with`]).
pub fn boost_step(meter: f32, empty: bool, want: BroomGait, height: f32) -> (BroomGait, f32, bool) {
    boost_step_with(&BROOM_STATS[3], meter, empty, want, height)
}

/// The boost meter for this tick: `want` is the gait the input asks for (Boost / Turbo drain,
/// anything else recharges) at `height` m above the ground, on broom tier `stats`. Returns the gait
/// actually allowed (boost and turbo fall back to Passive on an empty meter) and the new meter state. Pure.
pub fn boost_step_with(stats: &BroomStats, meter: f32, empty: bool, want: BroomGait, height: f32) -> (BroomGait, f32, bool) {
    let low = height <= stats.free_height;
    let mut empty = empty && meter < BOOST_REARM;
    let boosting = matches!(want, BroomGait::Boost | BroomGait::Turbo) && !empty;
    let rate = match (boosting, want) {
        (true, BroomGait::Turbo) => -TURBO_DECAY,
        (true, _) if low => 0.0,
        (true, _) => -stats.decay_high,
        (false, _) if low => BOOST_RECHARGE_LOW,
        (false, _) => BOOST_RECHARGE_HIGH,
    };
    let meter = (meter + rate * DT).clamp(0.0, BOOST_MAX);
    if meter <= 0.0 {
        empty = true;
    }
    let gait = if matches!(want, BroomGait::Boost | BroomGait::Turbo) && !boosting { BroomGait::Passive } else { want };
    (gait, meter, empty)
}

/// The flight integrator: input → gait → per-axis speeds → body velocity + yaw.
fn fly(
    ceilings: Option<Res<FlightCeilings>>,
    mut q: Query<(&PlayerInput, &mut Flight, &FlightSense, &Position, &mut LinearVelocity, &mut AngularVelocity, &mut Rotation, Option<&crate::appearance::Appearance>, Option<&CollisionLayers>)>,
) {
    let pitch_speed = tuning::PITCH_INTERP_SPEED.get();
    let yaw_scale = tuning::YAW_HALFLIFE_SCALE.get();
    let region_ceilings = tuning::REGION_CEILINGS.get();
    let mount_aero = tuning::MOUNT_AERO.get();
    for (input, mut f, sense, pos, mut vel, mut angvel, mut rot, look, layers) in &mut q {
        // Dungeon instances fly in their own frame (a collision layer other than the Overland's).
        let overland = layers.is_none_or(|l| l.memberships.0 & 1 != 0);
        if !f.flying() || f.mode == MoveMode::Mantle {
            continue;
        }
        let stick = if input.move_dir.is_finite() { input.move_dir.clamp_length_max(1.0) } else { Vec2::ZERO };
        let gait = if stick.y > 0.1 {
            if input.turbo {
                BroomGait::Turbo
            } else if input.sprint {
                BroomGait::Boost
            } else {
                BroomGait::Passive
            }
        } else {
            BroomGait::Hover
        };
        let mut s = *f;
        // HL's broom upgrade tier (`Appearance::broom_tier`, replicated with the look onto the same
        // body, so the server and the predicting client read the same one).
        let stats = broom_stats(look.map_or(0, |a| a.broom_tier));
        // HL's boost meter (brooms only; the mounts have no turbo and no meter).
        let gait = if f.mode == MoveMode::Broom {
            let (g, meter, empty) = boost_step_with(stats, s.boost, s.boost_empty, gait, sense.boost_height);
            s.boost = meter;
            s.boost_empty = empty;
            g
        } else {
            gait
        };
        let spec = if f.mode == MoveMode::MountFly { gait.mount_spec() } else { gait.spec() };
        let up = (input.jump as i8 - input.descend as i8) as f32;
        s.gait = gait;
        let target = if input.yaw.is_finite() { input.yaw } else { s.yaw };
        let cam_pitch = if input.pitch.is_finite() { input.pitch.clamp(-MAX_FLIGHT_PITCH, MAX_FLIGHT_PITCH) } else { 0.0 };
        let aero = f.mode == MoveMode::MountFly && mount_aero;
        let mut aero_pitch = None;
        if aero {
            // rc94: HL's mounted flight envelope (`mount_air`): thrust-limited speed-up, braking,
            // a turn-rate-limited yaw, pitch limits and speed sensitivities.
            let want = spec.forward.max_speed() * stick.y.max(0.0);
            let (fwd, yaw, rate, pitch, _roll) = mount_air::step(s.forward, s.yaw, want, target, cam_pitch, gait == BroomGait::Hover);
            s.forward = fwd;
            s.yaw = yaw;
            s.yaw_rate = rate;
            aero_pitch = Some(pitch);
        } else {
            s.forward = if f.mode == MoveMode::Broom {
                Axis { max_speed_uu: spec.forward.max_speed_uu * stats.speed_mul(gait) * flying_mul(look), ..spec.forward }.step(s.forward, stick.y)
            } else {
                spec.forward.step(s.forward, stick.y)
            };
            // Yaw: a spring towards the camera, slower at speed.
            let hl = if f.mode == MoveMode::Broom { spec.yaw_halflife * yaw_scale } else { spec.yaw_halflife };
            let k = 1.0 - 0.5f32.powf(DT / hl);
            let dyaw = wrap(target - s.yaw) * k;
            s.yaw = wrap(s.yaw + dyaw);
            s.yaw_rate = dyaw / DT;
        }
        s.vertical = spec.vertical.step(s.vertical, up);
        s.lateral = LATERAL.step(s.lateral, stick.x);

        // Velocity: forward along camera yaw + pitch, plus straight up/down and strafe.
        // Brooms ease their pitch toward the camera's (HL `PitchInterpSpeed`); mounts per `mount_air`.
        let pitch = match aero_pitch {
            Some(p) => p,
            None if f.mode == MoveMode::Broom => pitch_step(s.aim_pitch, cam_pitch, pitch_speed),
            None => cam_pitch,
        };
        s.aim_pitch = pitch;
        let heading = Quat::from_euler(EulerRot::YXZ, s.yaw, pitch, 0.0);
        let right = Quat::from_rotation_y(s.yaw) * Vec3::X;
        let mut v = heading * Vec3::NEG_Z * s.forward + Vec3::Y * s.vertical + right * s.lateral;

        // Ground buffer: ride at least GROUND_BUFFER above the ground, unless
        // descending onto it on purpose, which lands.
        let h = sense.ground_below;
        if input.descend && flight_debug() && s.ticks % 30 == 0 {
            info!("flight debug: pos ({:.2}, {:.2}, {:.2}) h {:.2} boost_h {:.2} fwd {:.2} vert {:.2} vel_in ({:.2}, {:.2}, {:.2})", pos.x, pos.y, pos.z, h, sense.boost_height, s.forward, s.vertical, vel.x, vel.y, vel.z);
        }
        if h < GROUND_BUFFER && s.ticks > TAKEOFF_TICKS {
            if input.descend && s.forward.abs() < HOVER.forward.max_speed() && h < 0.35 {
                // A hippogriff lands on its feet (still mounted); a broom touches down and the
                // rider steps off (rooted for the touchdown).
                s = if s.mode == MoveMode::MountFly {
                    s.fresh(MoveMode::MountGround, s.yaw)
                } else {
                    s.fresh(MoveMode::Ground, s.yaw).with_phase(MovePhase::BroomLand, BROOM_LAND_TICKS)
                };
                *f = s;
                vel.0 = Vec3::ZERO;
                continue;
            }
            if !input.descend {
                v.y = v.y.max((GROUND_BUFFER - h) * GROUND_BUFFER_K);
            }
        }
        // Ceiling: the region's (HL `DA_BroomFlyHeights`) or the single castle ceiling; climbing
        // fades through the buffer band, a flyer above it is pushed back down.
        let (top, buffered) = match ceilings.as_ref() {
            Some(c) if region_ceilings && overland => c.at(pos.x, pos.z),
            _ => (ALTITUDE_CEILING, true),
        };
        let vy = ceiling_vy(v.y, pos.y, top, buffered);
        if vy != v.y {
            v.y = vy;
            s.vertical = s.vertical.min(v.y.max(0.0));
        }

        // Visual attitude for animation: bank into turns and strafes, pitch with the climb.
        let kb = 1.0 - 0.5f32.powf(DT / BANK_HALFLIFE);
        let max_bank = spec.max_bank_deg.to_radians();
        let want_bank = (-s.yaw_rate * BANK_PER_YAW_RATE + s.lateral / LATERAL.max_speed() * 0.35).clamp(-max_bank, max_bank);
        s.bank += (want_bank - s.bank) * kb;
        let want_pitch = visual_pitch(v, s.forward);
        s.pitch += (want_pitch - s.pitch) * kb;

        if *f != s {
            *f = s;
        }
        vel.0 = v;
        angvel.0 = Vec3::ZERO;
        let r = Quat::from_rotation_y(s.yaw);
        if rot.0.angle_between(r) > 1e-5 {
            rot.0 = r;
        }
    }
}

/// `OPENHL_FLIGHT_DEBUG=1`: a line per half second while a flyer descends (height above the ground,
/// axis speeds, velocity) — headless landing diagnosis only.
fn flight_debug() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_DEBUG").is_ok_and(|v| v == "1"))
}

/// `OPENHL_FLIGHT_NO_SLIDE=1`: A/B only, the old ram-the-wall behaviour (both server and client
/// must agree, or every flyer near a wall mispredicts).
fn slide_off() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_NO_SLIDE").is_ok_and(|v| v != "0"))
}

/// Flight collision after the integrator: flyers never drive into a wall (see [`wall_slide`]).
fn flight_walls(spatial: SpatialQuery, sensors: Query<(), With<Sensor>>, mut q: Query<(Entity, &Flight, &Position, &mut LinearVelocity)>) {
    if slide_off() {
        return;
    }
    for (e, f, pos, mut vel) in &mut q {
        if !matches!(f.mode, MoveMode::Broom | MoveMode::MountFly) {
            continue;
        }
        let v = wall_slide(&spatial, &sensors, e, pos.0, vel.0);
        if v != vel.0 {
            vel.0 = v;
        }
    }
}

/// Gap kept between a flyer and what it would hit (m).
const WALL_SKIN: f32 = 0.05;
/// `predicted_player_layers`' filter (`net::CLIENT_ONLY_LAYER` is bit 31): sweep the world the
/// server simulates, never the windowed client's own door leaves / stair steps.
const WORLD_MASK: LayerMask = LayerMask(!(1 << 31));

/// HL's brooms trace ahead (`WallTraceLengthMax`) and steer off walls instead of ramming them.
/// Here: sweep the body's capsule along this tick's motion and clip the part of `v` that would
/// go into whatever it hits (two passes, for corners), keeping a [`WALL_SKIN`] gap. Without this
/// a flyer pinned against castle trimesh at 20–28 m/s re-entered a deep, fast contact every tick
/// (the integrator rewrites the velocity each tick): avian's speculative contact margin grew with
/// that speed over dense wall triangles, and on a client every rollback re-solved it — the
/// "wedged broom = 3 fps" spiral (rendering's render-7). Sensors (water volumes, triggers) don't
/// count. Deterministic, so the server and the predicting client slide alike.
fn wall_slide(spatial: &SpatialQuery, sensors: &Query<(), With<Sensor>>, me: Entity, from: Vec3, mut v: Vec3) -> Vec3 {
    let shape = Collider::capsule(crate::movement::CAPSULE_RADIUS, crate::movement::COLLIDER_HEIGHT - 2.0 * crate::movement::CAPSULE_RADIUS);
    let filter = SpatialQueryFilter::from_mask(WORLD_MASK).with_excluded_entities([me]);
    let cast = |v: Vec3| {
        let speed = v.length();
        let dir = Dir3::new(v).ok()?;
        spatial
            .cast_shape_predicate(&shape, from, Quat::IDENTITY, dir, &ShapeCastConfig::from_max_distance(speed * DT + WALL_SKIN), &filter, &|h| !sensors.contains(h))
            .map(|h| (h, speed))
    };
    // Up to three planes (a wall, a floor/roof, a corner): clip what goes into each; once two
    // planes are known, slide along their crease instead (clipping one plane after the other can
    // push back into the first).
    let mut planes: Vec<Vec3> = Vec::with_capacity(3);
    for _ in 0..3 {
        let Some((hit, speed)) = cast(v) else { return v };
        let n = hit.normal1.normalize_or_zero();
        let into = -v.dot(n);
        if n == Vec3::ZERO || into <= 0.0 {
            break;
        }
        // The approach allowed this tick: up to the skin.
        let free = ((hit.distance - WALL_SKIN).max(0.0) / DT) * (into / speed);
        v += n * (into - free.min(into));
        planes.push(n);
        if planes.len() == 2 {
            let crease = planes[0].cross(planes[1]);
            if crease.length_squared() > 1e-4 {
                let c = crease.normalize();
                v = c * v.dot(c);
            }
        }
    }
    // Final clamp (WP-FL7): whatever still meets geometry this tick stops at the skin, so the
    // solver never has a contact to push the flyer out of. Its contact / warm-start state is not
    // in the prediction history, and a flyer boosting into a wall rolled back ~7 times a second
    // on replays that re-solved the pinned contact differently (headless `slow_new`).
    // (Grazing hits don't count: sliding along a wall at the skin must not stick.)
    if let Some((hit, speed)) = cast(v)
        && -v.dot(hit.normal1.normalize_or_zero()) > 0.1 * speed
    {
        let allowed = (hit.distance - WALL_SKIN).max(0.0) / (speed * DT);
        if allowed < 1.0 {
            v *= allowed;
        }
    }
    v
}

/// Swim speed cap (m/s; research Part A.7 quotes HL's raw `MaxSwimSpeed` as 1000 uu/s
/// = 10 m/s "player override", with no override number found — a brisk human swim
/// pace is used for gameplay instead of that raw engine ceiling).
pub const SWIM_SPEED: f32 = 2.5;
/// Rise/dive speed while swimming (m/s; `jump` surfaces, `descend` dives).
pub const SWIM_VERTICAL_SPEED: f32 = 1.5;
/// Facing turn half-life while swimming (s), a bit lazier than tnua's own ground turn.
const SWIM_TURN_HALFLIFE: f32 = 0.15;
/// Surface buoyancy (research Part A.7, water.md "surface buoyancy"): absent a `jump`/`descend`
/// press, a swimmer settles this far under [`Flight::water_surface_y`] — head/shoulders above
/// the surface, matching `swim_idle`'s treading silhouette — instead of drifting wherever the
/// last tick's velocity left them (free-floating in 3 D read as "flying underwater", not
/// swimming). `jump` surfaces and swims on top; `descend` dives, both overriding buoyancy.
const SWIM_REST_DEPTH: f32 = 0.3;
/// Half-life (s) of the spring that settles a swimmer onto [`SWIM_REST_DEPTH`].
const SWIM_BUOYANCY_HALFLIFE: f32 = 0.2;

/// HL's swim (rc94): `Hu_Swim_Slow_Fwd_anm`'s root averages 1.56 m/s (the swim), `Hu_Swim_Fwd_anm`
/// 3.0 m/s (fast swim, `UAblBranchConditionSwimFast` — the sprint button).
pub const HL_SWIM_SLOW: f32 = 1.56;
pub const HL_SWIM_FAST: f32 = 3.0;
/// `Hu_Swim_Slow_Start_Fwd_anm` reaches 1.74 m/s ~0.23 s in.
pub const HL_SWIM_START_ACCEL: f32 = 7.5;
/// `Hu_Swim_Slow_Stop_Fwd_anm` eases 1.12 m/s → 0 over ~1.2 s.
pub const HL_SWIM_STOP_DECEL: f32 = 0.93;
/// `C_SwimTurnAssistCurve` (error deg → deg/s).
pub const HL_SWIM_TURN_CURVE: [f32; 6] = [0.0, 0.0, 56.1, 100.0, 150.0, 180.0];

/// One tick of HL's surface swim (pure): from the facing `yaw` and the ramped speed `ramp`, the wanted
/// world direction `dir` (0..1) and the fast-swim button. Returns (horizontal velocity, facing, ramp).
pub fn swim_step(yaw: f32, ramp: f32, dir: Vec3, fast: bool) -> (Vec3, f32, f32) {
    let input = dir.with_y(0.0).length().min(1.0);
    let want = if input > 1e-3 { (if fast { HL_SWIM_FAST } else { HL_SWIM_SLOW }) * input } else { 0.0 };
    let s = if want > ramp { (ramp + HL_SWIM_START_ACCEL * DT).min(want) } else { (ramp - HL_SWIM_STOP_DECEL * DT).max(want) };
    let face = if input > 1e-3 {
        let target = f32::atan2(-dir.x, -dir.z);
        let err = wrap(target - yaw);
        let rate = crate::movement::curve_at(&HL_SWIM_TURN_CURVE, err.abs().to_degrees()).to_radians();
        wrap(yaw + err.signum() * (rate * DT).min(err.abs()))
    } else {
        yaw
    };
    (Quat::from_rotation_y(face) * Vec3::NEG_Z * s, face, s)
}

/// The vertical speed buoyancy wants this tick, given the current depth under `surface_y` (pure
/// function, unit-tested below; `swim` clamps the result to ±[`SWIM_VERTICAL_SPEED`]).
fn buoyancy_vy(current_y: f32, surface_y: f32) -> f32 {
    let target = surface_y - SWIM_REST_DEPTH;
    let k = 1.0 - 0.5f32.powf(DT / SWIM_BUOYANCY_HALFLIFE);
    (target - current_y) * k / DT
}

/// The swim integrator (`MoveMode::Swim`, entered/left by `server::swim`, not a
/// button): a small deterministic kinematic controller in the same style as `fly`
/// above, since tnua's floating controller has nothing to float on mid-lake. No
/// gait/altitude tables needed — just camera-relative movement at [`SWIM_SPEED`],
/// `jump`/`descend` for vertical (else buoyancy settles to [`SWIM_REST_DEPTH`]), and a
/// lazy turn to face the way you're swimming.
fn swim(mut q: Query<(&PlayerInput, &Position, &mut Flight, &mut LinearVelocity, &mut AngularVelocity, &mut Rotation)>) {
    let hl = tuning::HL_SWIM.get();
    let dive = tuning::SWIM_DIVE.get();
    for (input, pos, mut f, mut vel, mut angvel, mut rot) in &mut q {
        if f.mode != MoveMode::Swim {
            continue;
        }
        if hl {
            // rc94: HL's surface swim (`swim_step`): two speeds, its turn-assist curve, the move along
            // the facing; `descend` dives only with `flight.swim_dive` (HL swims on the surface).
            let fwd = rot.0 * Vec3::NEG_Z;
            let yaw = f32::atan2(-fwd.x, -fwd.z);
            let (h, face, ramp) = swim_step(yaw, f.walk_speed, input.world_move(), input.sprint);
            if f.walk_speed != ramp {
                f.walk_speed = ramp;
            }
            let up = (input.jump as i8 - (input.descend && dive) as i8) as f32;
            let vy = match f.water_surface_y {
                _ if up < 0.0 => -SWIM_VERTICAL_SPEED,
                Some(surface_y) => buoyancy_vy(pos.0.y, surface_y).clamp(-SWIM_VERTICAL_SPEED, SWIM_VERTICAL_SPEED),
                None => up * SWIM_VERTICAL_SPEED,
            };
            let v = h + Vec3::Y * vy;
            if vel.0 != v {
                vel.0 = v;
            }
            angvel.0 = Vec3::ZERO;
            let want = Quat::from_rotation_y(face);
            if rot.0.angle_between(want) > 1e-6 {
                rot.0 = want;
            }
            continue;
        }
        let up = (input.jump as i8 - input.descend as i8) as f32;
        let horizontal = input.world_move() * SWIM_SPEED;
        let vy = if up != 0.0 {
            up * SWIM_VERTICAL_SPEED
        } else if let Some(surface_y) = f.water_surface_y {
            buoyancy_vy(pos.0.y, surface_y).clamp(-SWIM_VERTICAL_SPEED, SWIM_VERTICAL_SPEED)
        } else {
            0.0
        };
        let v = horizontal + Vec3::Y * vy;
        if vel.0 != v {
            vel.0 = v;
        }
        angvel.0 = Vec3::ZERO;
        if horizontal.length_squared() > 1e-4 {
            let yaw = f32::atan2(-horizontal.x, -horizontal.z);
            let k = 1.0 - 0.5f32.powf(DT / SWIM_TURN_HALFLIFE);
            let want = rot.0.slerp(Quat::from_rotation_y(yaw), k);
            if rot.0.angle_between(want) > 1e-5 {
                rot.0 = want;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seconds for an axis to go from 0 to 95 % of its top speed under full input.
    fn spin_up(a: &Axis) -> (f32, f32) {
        let mut v = 0.0;
        for i in 0..(TICK_HZ as usize * 20) {
            v = a.step(v, 1.0);
            if v >= a.max_speed() * 0.95 {
                return (i as f32 * DT, v);
            }
        }
        (f32::INFINITY, v)
    }

    #[test]
    fn gaits_reach_hl_top_speeds() {
        for (name, spec, top) in [("passive", &PASSIVE, 15.0), ("boost", &BOOST, 20.0), ("turbo", &TURBO, 28.0), ("hover", &HOVER, 7.0)] {
            let (t, _) = spin_up(&spec.forward);
            assert!(t < 5.0, "{name}: 95 % of {top} m/s takes {t} s");
            assert!((spec.forward.max_speed() - top).abs() < 1e-4);
        }
    }

    #[test]
    fn idle_drift_decays() {
        let mut v = PASSIVE.forward.max_speed();
        for _ in 0..(TICK_HZ as usize * 3) {
            v = PASSIVE.forward.step(v, 0.0);
        }
        assert!(v < 0.01 * PASSIVE.forward.max_speed(), "{v}");
    }

    #[test]
    fn turning_is_slower_at_speed() {
        const { assert!(HOVER.yaw_halflife < PASSIVE.yaw_halflife) };
        const { assert!(PASSIVE.yaw_halflife < BOOST.yaw_halflife) };
        const { assert!(BOOST.yaw_halflife < TURBO.yaw_halflife) };
    }

    #[test]
    fn caps_hold() {
        let mut v = 0.0;
        for _ in 0..(TICK_HZ as usize * 30) {
            v = TURBO.forward.step(v, 1.0);
        }
        assert!(v <= TURBO.forward.max_speed() + 1e-4);
        assert!(TURBO.forward.max_speed() < MAX_FLIGHT_SPEED);
    }

    /// Trailer bug: a gait downshift (boost meter empties above BOOST_FREE_HEIGHT, sprint or
    /// turbo released) snapped the speed to the new gait's max in one tick (Boost 19.2 →
    /// Passive 15: 4.2 m/s in 1/60 s). Now, still pushing at full stick, `|v|` never changes by
    /// more than HL's decel rate × DT per tick, reaches the new gait's top speed, and never
    /// undershoots it.
    #[test]
    fn downshift_eases_never_snaps() {
        for (name, from, to) in [("boost→passive", &BOOST, &PASSIVE), ("turbo→passive", &TURBO, &PASSIVE)] {
            let mut v = 0.0;
            for _ in 0..(TICK_HZ as usize * 20) {
                v = from.forward.step(v, 1.0);
            }
            let max = to.forward.max_speed();
            assert!(v > max + 1.0, "{name}: settled at {v}");
            for tick in 0..(TICK_HZ as usize * 10) {
                let next = to.forward.step(v, 1.0);
                // HL's decel rates for this gait: its own top-speed drag (MaxDamping × |v| net of the
                // thrust) or the eased cap (InterpToMaxSpeedSpeed × overspeed), whichever is larger.
                let a = &to.forward;
                let drag = ((v.abs() + a.accel() * DT) * a.max_damping - a.accel()).max(0.0);
                let decel = drag.max((v.abs() - max).max(0.0) * INTERP_TO_MAX_SPEED);
                assert!((next.abs() - v.abs()).abs() <= decel * DT + 1e-5, "{name} tick {tick}: {v} -> {next} (decel {decel})");
                assert!(next >= max - 1e-4, "{name} tick {tick}: undershot {next} < {max}");
                v = next;
            }
            assert!((v - max).abs() < 0.05, "{name}: still {v} after 10 s");
        }
        // Stick released (→ Hover): the axis's own idle damping takes over, never a cliff.
        let mut v = PASSIVE.forward.max_speed();
        for _ in 0..(TICK_HZ as usize * 5) {
            let next = HOVER.forward.step(v, 0.0);
            assert!(v - next <= v * HOVER.forward.idle_damping * DT + 1e-5, "{v} -> {next}");
            v = next;
        }
    }

    /// Surface buoyancy (M3b swim, water.md "surface buoyancy"): starting well under the surface
    /// with no up/down input, `buoyancy_vy` integrated tick by tick settles onto
    /// `surface_y - SWIM_REST_DEPTH` and stays there (no overshoot/oscillation) — the same
    /// integration `swim`'s vertical axis does every `FixedUpdate` tick.
    #[test]
    fn buoyancy_settles_just_under_the_surface() {
        let surface_y = 10.0;
        let target = surface_y - SWIM_REST_DEPTH;
        let mut y = surface_y - 4.0; // starts 4 m deep
        for _ in 0..(TICK_HZ as usize * 5) {
            let vy = buoyancy_vy(y, surface_y).clamp(-SWIM_VERTICAL_SPEED, SWIM_VERTICAL_SPEED);
            y += vy * DT;
        }
        assert!((y - target).abs() < 0.01, "settled at {y}, wanted {target}");
        // One more tick barely moves it: converged, not oscillating around the target.
        let vy = buoyancy_vy(y, surface_y).clamp(-SWIM_VERTICAL_SPEED, SWIM_VERTICAL_SPEED);
        assert!((vy * DT).abs() < 1e-3, "still moving by {} m/tick at the target", vy * DT);
    }

    /// The Overland's lake never counts inside a dungeon at the same coordinates, nor a dungeon
    /// pool in the Overland; each world sees only its own.
    #[test]
    fn swim_volumes_count_only_in_their_world() {
        let pool = SwimVolume { world: Some("Cav_Dungeon_03".into()), ..lake() };
        let vols = vec![lake(), pool.clone()];
        let over = volumes_for(&vols, None);
        assert_eq!(over.len(), 1);
        assert!(over[0].world.is_none());
        let dun = volumes_for(&vols, Some("Cav_Dungeon_03"));
        assert_eq!(&dun[..], std::slice::from_ref(&pool));
        assert!(volumes_for(&vols, Some("Cairn_Dungeon_8")).is_empty());
        let only_overland = vec![lake()];
        assert!(matches!(volumes_for(&only_overland, None), std::borrow::Cow::Borrowed(_)), "the common case does not copy");
    }

    fn lake() -> SwimVolume {
        // Black Lake numbers: box top (-66.9) ~1 m above the visible surface (-67.9).
        SwimVolume { center: Vec3::new(255.57, -81.69, -20.12), half_extents: Vec3::new(296.8, 14.79, 459.3), rot: Quat::IDENTITY, surface_y: -67.9, world: None }
    }

    /// Swimming engages from any prior history once the feet are deep enough: a spawn/teleport
    /// already below the entry depth, a fall, or a walk-in — and not while merely wading.
    #[test]
    fn swim_engages_when_submerged_regardless_of_history() {
        let v = [lake()];
        let (x, z) = (226.0, -105.0);
        // Teleported/spawned 2 m under: Ground -> Swim with the surface recorded.
        assert_eq!(swim_decision(MoveMode::Ground, None, Vec3::new(x, -69.9, z), &v), Some((MoveMode::Swim, Some(-67.9))));
        // Falling in, the moment the feet pass the entry depth.
        assert_eq!(swim_decision(MoveMode::Ground, None, Vec3::new(x, -67.9 - SWIM_ENTER_DEPTH - 0.01, z), &v), Some((MoveMode::Swim, Some(-67.9))));
        // Wading (shin/knee deep, above the entry depth): stays on foot.
        assert_eq!(swim_decision(MoveMode::Ground, None, Vec3::new(x, -68.5, z), &v), None);
        // Above the water, or outside the lake entirely: nothing.
        assert_eq!(swim_decision(MoveMode::Ground, None, Vec3::new(x, -60.0, z), &v), None);
        assert_eq!(swim_decision(MoveMode::Ground, None, Vec3::new(900.0, -75.0, z), &v), None);
    }

    /// Swim ends in the shallows (hysteresis against the entry depth) or out of the volume, never
    /// touches other modes, and re-arms a missing surface.
    #[test]
    fn swim_exit_hysteresis_and_other_modes() {
        let v = [lake()];
        let (x, z) = (226.0, -105.0);
        // Resting depth (centre 0.3 under the surface -> feet ~1.35 under): stays swimming.
        let rest_feet = Vec3::new(x, -67.9 - 0.3 - crate::movement::FLOAT_HEIGHT, z);
        assert_eq!(swim_decision(MoveMode::Swim, Some(-67.9), rest_feet, &v), None);
        // Feet back within SWIM_EXIT_DEPTH of the surface: Ground.
        assert_eq!(swim_decision(MoveMode::Swim, Some(-67.9), Vec3::new(x, -67.9 - SWIM_EXIT_DEPTH + 0.05, z), &v), Some((MoveMode::Ground, None)));
        // Between exit and entry depth, swimming continues (no flicker).
        assert_eq!(swim_decision(MoveMode::Swim, Some(-67.9), Vec3::new(x, -67.9 - 1.0, z), &v), None);
        assert_eq!(swim_decision(MoveMode::Swim, Some(-67.9), Vec3::new(900.0, -75.0, z), &v), Some((MoveMode::Ground, None)));
        assert_eq!(swim_decision(MoveMode::Swim, None, rest_feet, &v), Some((MoveMode::Swim, Some(-67.9))));
        for m in [MoveMode::Broom, MoveMode::MountFly, MoveMode::MountGround] {
            assert_eq!(swim_decision(m, None, Vec3::new(x, -72.0, z), &v), None, "{m:?}");
        }
    }

    /// The toggle rules: summon / dismiss, near-ground broom touchdown vs jumping off high up,
    /// mounted take-off only for fliers, the graphorn's charge only at a gallop.
    #[test]
    fn toggle_rules() {
        use MoveMode::*;
        let hip = MountKind::Hippogriff;
        assert_eq!(toggle_rule(Ground, hip, true, false, false, f32::INFINITY, 0.0), Some((Broom, MovePhase::None)));
        assert_eq!(toggle_rule(Ground, hip, false, true, false, f32::INFINITY, 0.0), Some((MountGround, MovePhase::Mount)));
        assert_eq!(toggle_rule(Broom, hip, true, false, false, 1.0, 0.0), Some((Ground, MovePhase::BroomLand)));
        assert_eq!(toggle_rule(Broom, hip, true, false, false, 20.0, 0.0), Some((Ground, MovePhase::None)));
        assert_eq!(toggle_rule(MountGround, hip, false, true, false, 0.0, 0.0), Some((Ground, MovePhase::Dismount)));
        assert_eq!(toggle_rule(MountGround, hip, false, false, true, 0.0, 0.0), Some((MountFly, MovePhase::None)));
        let g = MountKind::Graphorn;
        assert_eq!(toggle_rule(MountGround, g, false, false, true, 0.0, 3.0), None, "no charge at a trot");
        assert_eq!(toggle_rule(MountGround, g, false, false, true, 0.0, 15.0), Some((MountGround, MovePhase::Charge)));
        assert_eq!(toggle_rule(Swim, hip, true, true, true, 0.0, 0.0), None, "no broom or mount while swimming");
        assert!(MovePhase::Mount.rooted() && MovePhase::HardLand.rooted() && !MovePhase::Charge.rooted());
    }

    /// HL's boost meter: free near the ground, drains higher up, turbo drains faster, an empty
    /// meter drops boost to passive until it has re-armed.
    #[test]
    fn boost_meter_bands() {
        let (g, m, e) = boost_step(50.0, false, BroomGait::Boost, 10.0);
        assert_eq!((g, m, e), (BroomGait::Boost, 50.0, false), "boost is free within 30 m");
        let (g, m, _) = boost_step(50.0, false, BroomGait::Boost, 50.0);
        assert_eq!(g, BroomGait::Boost);
        assert!((m - (50.0 - BOOST_DECAY_HIGH * DT)).abs() < 1e-4);
        let (_, m, _) = boost_step(50.0, false, BroomGait::Turbo, 10.0);
        assert!((m - (50.0 - TURBO_DECAY * DT)).abs() < 1e-4, "turbo always drains");
        // Drain to empty at altitude, then boost refuses until re-armed.
        let (mut m, mut e) = (BOOST_MAX, false);
        let mut ticks = 0;
        while !e {
            (_, m, e) = boost_step(m, e, BroomGait::Boost, 50.0);
            ticks += 1;
        }
        assert!((ticks as f32 * DT - BOOST_MAX / BOOST_DECAY_HIGH).abs() < 0.1, "100 / 15 s of high boost");
        let (g, m2, e2) = boost_step(m, e, BroomGait::Boost, 50.0);
        assert_eq!(g, BroomGait::Passive);
        assert!(e2 && m2 > m, "recharging while refused");
        let (g, _, e3) = boost_step(BOOST_REARM + 0.1, true, BroomGait::Boost, 50.0);
        assert!(g == BroomGait::Boost && !e3, "re-armed");
    }

    /// HL's broom tiers: an unupgraded broom (Tier04) is slower and its free-boost band lower; the
    /// third upgrade is HL's Tier01 (the numbers every broom flew on before); the escape pins Tier01.
    #[test]
    fn broom_tiers_follow_hl() {
        let base = broom_stats_for(0, true);
        assert_eq!((base.passive, base.boost, base.turbo, base.free_height, base.decay_high), (0.9, 0.85, 0.85, 7.5, 30.0));
        assert_eq!(broom_stats_for(3, true), &BROOM_STATS[3]);
        assert_eq!(broom_stats_for(9, true), &BROOM_STATS[3]);
        assert_eq!(broom_stats_for(0, false), &BROOM_STATS[3]);
        for w in BROOM_STATS.windows(2) {
            assert!(w[0].passive < w[1].passive && w[0].boost < w[1].boost && w[0].turbo < w[1].turbo);
            assert!(w[0].free_height < w[1].free_height && w[0].decay_high > w[1].decay_high);
        }
        assert_eq!(BROOM_STATS[3].speed_mul(BroomGait::Turbo), 1.0);
        assert_eq!(base.speed_mul(BroomGait::Hover), 1.0);
        // Boost at 10 m: free on Tier01 (30 m band), draining on Tier04 (7.5 m band).
        assert_eq!(boost_step_with(&BROOM_STATS[3], 50.0, false, BroomGait::Boost, 10.0).1, 50.0);
        assert!((boost_step_with(base, 50.0, false, BroomGait::Boost, 10.0).1 - (50.0 - 30.0 * DT)).abs() < 1e-4);
        // Top speed scales with the tier.
        let top = |m: f32| {
            let a = Axis { max_speed_uu: PASSIVE.forward.max_speed_uu * m, ..PASSIVE.forward };
            (0..2000).fold(0.0, |v, _| a.step(v, 1.0))
        };
        assert!(top(base.passive) < top(1.0));
        assert!((top(base.passive) / top(1.0) - 0.9).abs() < 0.02);
    }

    /// rc94: HL's surface swim — two speeds, the start / stop ramps, `C_SwimTurnAssistCurve` turns.
    #[test]
    fn swim_step_follows_hl() {
        let run = |fast: bool, secs: f32| (0..(secs * TICK_HZ as f32) as usize).fold((0.0f32, 0.0f32), |(y, r), _| {
            let (_, f, r) = swim_step(y, r, Vec3::NEG_Z, fast);
            (f, r)
        });
        assert!((run(false, 2.0).1 - HL_SWIM_SLOW).abs() < 1e-4);
        assert!((run(true, 2.0).1 - HL_SWIM_FAST).abs() < 1e-4);
        // Start: 1.56 m/s in ~0.21 s; stop from slow: ~1.7 s at 0.93 m/s².
        let (_, _, r) = (0..13).fold((Vec3::ZERO, 0.0, 0.0), |(_, y, r), _| swim_step(y, r, Vec3::NEG_Z, false));
        assert!(r > 1.5, "{r}");
        let mut r = HL_SWIM_SLOW;
        let mut t = 0.0;
        while r > 0.0 {
            r = swim_step(0.0, r, Vec3::ZERO, false).2;
            t += DT;
        }
        assert!((1.5..1.9).contains(&t), "stop {t} s");
        // 90° turn: the curve's zero at no error makes it settle asymptotically: within 5° in ~1.4-2.2 s.
        let mut y = 0.0;
        let mut t = 0.0;
        while wrap(y + std::f32::consts::FRAC_PI_2).abs() > 5f32.to_radians() && t < 5.0 {
            y = swim_step(y, HL_SWIM_SLOW, Vec3::X, false).1;
            t += DT;
        }
        assert!((1.2..2.4).contains(&t), "90° in {t} s");
    }

    /// rc94: HL's mounted flight envelope (`DA_HippogriffMountFlightDynamics`,
    /// `FlyingMovementProperties`).
    #[test]
    fn mount_air_follows_hl_envelope() {
        // Speed-up: never faster than 10 m/s², reaches the fast gait's 18 m/s, thrust fades past 12.
        let (mut v, mut t, mut t12) = (0.0f32, 0.0f32, None);
        while v < 17.99 && t < 20.0 {
            let (nv, ..) = mount_air::step(v, 0.0, 18.0, 0.0, 0.0, false);
            assert!(nv - v <= mount_air::MAX_ACCEL * DT + 1e-4);
            v = nv;
            t += DT;
            if v >= 12.0 && t12.is_none() {
                t12 = Some(t);
            }
        }
        let t12 = t12.unwrap();
        assert!((1.15..1.3).contains(&t12), "0→12 m/s in {t12} s (10 m/s²)");
        assert!(t > 2.5 && t < 3.2, "12→18 m/s fades (thrust 1 → 0.1): total {t} s");
        // Braking: at most 2.8 m/s².
        let (nv, ..) = mount_air::step(18.0, 0.0, 0.0, 0.0, 0.0, false);
        assert!((18.0 - nv - mount_air::MAX_BRAKING * DT).abs() < 1e-4);
        // Turn rate: 1.6 rad/s at slow, 60 % of it at fast, full on the spot when hovering.
        let rate = |v: f32, hover: bool| mount_air::step(v, 0.0, v, 1.0, 0.0, hover).2;
        assert!((rate(12.0, false) - 1.6).abs() < 1e-3);
        assert!((rate(18.0, false) - 0.96).abs() < 1e-3);
        assert_eq!(rate(0.0, false), 0.0, "no airspeed, no roll, no turn");
        assert!((rate(0.0, true) - 1.6).abs() < 1e-3);
        // Pitch: +30 / -35° at speed, none at hover speed.
        assert!((mount_air::step(12.0, 0.0, 12.0, 0.0, 1.0, false).3 - mount_air::MAX_PITCH_UP).abs() < 1e-5);
        assert!((mount_air::step(12.0, 0.0, 12.0, 0.0, -1.0, false).3 + mount_air::MAX_PITCH_DOWN).abs() < 1e-5);
        assert_eq!(mount_air::step(1.0, 0.0, 1.0, 0.0, 1.0, true).3, 0.0);
    }

    /// rc94: HL's per-region ceilings (`DA_BroomFlyHeights`): the smallest containing outline's
    /// height (UE world Z against the origin), the castle ceiling elsewhere; heights without an
    /// outline (and outlines without a height) drop out.
    #[test]
    fn region_ceilings_follow_hl_heights() {
        let sq = |a: f32, b: f32| vec![vec![[a, a], [b, a], [b, b], [a, b]]];
        let origin = [0.0, 0.0, -83000.0];
        let heights = vec![("HogwartsRegion".to_string(), -73944.46, true), ("HogwartsCastleBounds".to_string(), -65800.0, false), ("CoastLakeRegion".to_string(), -85677.34, false), ("NoOutline".to_string(), 0.0, true)];
        let shapes = vec![("HogwartsRegion".to_string(), sq(-10000.0, 10000.0)), ("HogwartsCastleBounds".to_string(), sq(-2000.0, 2000.0)), ("CoastLakeRegion".to_string(), sq(20000.0, 30000.0)), ("Unknown".to_string(), sq(40000.0, 50000.0))];
        let c = FlightCeilings::new(shapes, &heights, origin);
        assert_eq!(c.regions.len(), 3);
        let (t, b) = c.at(0.0, 0.0);
        assert!((t - 172.0).abs() < 1e-3 && !b, "castle footprint: {t}");
        let (t, b) = c.at(50.0, 50.0);
        assert!((t - 90.555).abs() < 0.01 && b, "Hogwarts region: {t}");
        assert!((c.at(250.0, 250.0).0 + 26.77).abs() < 0.01, "coast lake: below the courtyard origin");
        assert_eq!(c.at(450.0, 450.0), (ALTITUDE_CEILING, true), "no height row: the default");
        assert_eq!(FlightCeilings::default().at(0.0, 0.0), (ALTITUDE_CEILING, true));
    }

    /// The ceiling's vertical rule: fade through the buffer, hard stop when unbuffered, pushed down
    /// (8 m/s per metre over, at most 20 m/s) when above.
    #[test]
    fn ceiling_vy_fades_stops_and_pushes_down() {
        assert_eq!(ceiling_vy(4.0, 50.0, 100.0, true), 4.0);
        assert!((ceiling_vy(4.0, 95.0, 100.0, true) - 2.0).abs() < 1e-5);
        assert_eq!(ceiling_vy(4.0, 99.0, 100.0, false), 4.0);
        assert_eq!(ceiling_vy(4.0, 100.0, 100.0, false), 0.0);
        assert!((ceiling_vy(0.0, 101.0, 100.0, true) + 8.0).abs() < 1e-5);
        assert_eq!(ceiling_vy(0.0, 110.0, 100.0, true), -20.0);
        assert_eq!(ceiling_vy(-30.0, 110.0, 100.0, true), -30.0, "already falling faster");
    }

    /// rc94: the broom's flight pitch eases toward the camera at HL's `PitchInterpSpeed` (0.73/s:
    /// ~3 s to 90 % of a pitch change); 0 keeps the rc93 snap.
    #[test]
    fn broom_pitch_eases_at_hl_rate() {
        let target = 0.5;
        let mut p = 0.0;
        let mut t = 0.0;
        while p < 0.9 * target {
            p = pitch_step(p, target, 0.73);
            t += DT;
        }
        assert!((2.9..=3.3).contains(&t), "90 % in {t} s");
        assert_eq!(pitch_step(0.0, target, 0.0), target);
    }

    /// rc108: rising or sinking in place keeps the broom near level; full forward flight keeps the
    /// flight-path pitch it always had; the blend between is continuous.
    #[test]
    fn visual_pitch_level_in_place_unchanged_in_flight() {
        let before = |v: Vec3| if v.length() > 1.0 { f32::atan2(v.y, Vec2::new(v.x, v.z).length().max(0.1)).clamp(-MAX_FLIGHT_PITCH, MAX_FLIGHT_PITCH) } else { 0.0 };
        let vmax = HOVER.vertical.max_speed();
        for vy in [-vmax, vmax] {
            let v = Vec3::new(0.0, vy, 0.0);
            assert!((before(v).abs() - MAX_FLIGHT_PITCH).abs() < 1e-6, "the old full dive / climb");
            let p = visual_pitch(v, 0.0);
            assert!(p.abs() <= 0.11 && p.signum() == vy.signum(), "in place {vy}: {p}");
        }
        // Full speed dives and climbs (camera pitched, descend / climb held): as before.
        let fwd = PASSIVE.forward.max_speed();
        for (cam, up) in [(-MAX_FLIGHT_PITCH, -vmax), (MAX_FLIGHT_PITCH, vmax), (-0.3, 0.0), (0.4, vmax), (-0.2, -vmax)] {
            let v = Quat::from_euler(EulerRot::YXZ, 0.7, cam, 0.0) * Vec3::NEG_Z * fwd + Vec3::Y * up;
            assert_eq!(visual_pitch(v, fwd), before(v), "cam {cam} up {up}");
            assert_eq!(visual_pitch(v, -fwd), before(v));
        }
        // Continuous as the forward speed ramps through the blend (no snap at 0 or at full).
        for up in [-vmax, vmax] {
            let mut last = visual_pitch(Vec3::new(0.0, up, 0.0), 0.0);
            let mut f = 0.0;
            while f < 16.0 {
                f += 0.01;
                let p = visual_pitch(Vec3::new(0.0, up, -f), f);
                assert!((p - last).abs() < 0.01, "jump at {f}: {last} -> {p}");
                last = p;
            }
        }
        assert_eq!(visual_pitch(Vec3::new(0.0, 0.5, 0.0), 0.0), 0.0);
        assert!(visual_pitch(Vec3::new(0.0, -6.0, 0.0), f32::NAN).is_finite());
    }

    #[test]
    fn wading_and_object_fall_curve() {
        assert_eq!(wading_amount(0.1), 0.0);
        assert_eq!(wading_amount(WADE_FULL_DEPTH + 0.1), 1.0);
        assert!((wading_amount((WADE_START_DEPTH + WADE_FULL_DEPTH) * 0.5) - 0.5).abs() < 1e-4);
        const { assert!(WADE_JOG_SPEED < crate::movement::WALK_SPEED) };
        assert_eq!(object_fall_damage(3.9), 0.0);
        assert_eq!(object_fall_damage(4.2), 0.25);
        assert_eq!(object_fall_damage(5.0), 0.5);
        assert_eq!(object_fall_damage(6.0), 5.0);
    }

    /// A deep dive clamps to [`SWIM_VERTICAL_SPEED`] rather than an unbounded spring response
    /// (the anti-cheat posture every other flight mode already has).
    #[test]
    fn buoyancy_clamped_far_from_surface() {
        let vy = buoyancy_vy(-500.0, 0.0).clamp(-SWIM_VERTICAL_SPEED, SWIM_VERTICAL_SPEED);
        assert!((vy - SWIM_VERTICAL_SPEED).abs() < 1e-4);
    }
}
