//! Fixed-tick character movement, shared by client (prediction) and server (authority).
//!
//! A character is an avian3d dynamic capsule driven by bevy-tnua's floating
//! controller. The ONLY input is [`PlayerInput`] (the struct M3 sends over the
//! network); the only output other systems should read is [`Locomotion`].
//!
//! Spawn a character with `(Character, Transform::from_translation(p))`; the
//! body, collider and controller are attached by an observer. `p` is the body
//! origin, which floats [`FLOAT_HEIGHT`] above the ground (feet are at
//! `p.y - FLOAT_HEIGHT`).
//!
//! Conventions (Bevy space: +Y up, -Z forward, metres):
//! - A yaw of `0` faces -Z; positive yaw turns left (counter-clockwise seen from
//!   above), i.e. forward = `Quat::from_rotation_y(yaw) * -Z`.
//! - `PlayerInput::move_dir` is local to that yaw: `+y` forward, `+x` right.
//!
//! Needs `PhysicsPlugins` (any schedule; default `FixedPostUpdate`) and an
//! `AssetPlugin` (tnua keeps its config as an asset): `MinimalPlugins +
//! AssetPlugin + TransformPlugin + PhysicsPlugins + MovementPlugin` runs headless.

use avian3d::{prelude::*, schedule::PhysicsSystems};
use bevy::prelude::*;
use bevy_tnua::{
    builtins::{TnuaBuiltinDash, TnuaBuiltinDashConfig, TnuaBuiltinJumpConfig, TnuaBuiltinWalkConfig},
    prelude::*,
};
use bevy_tnua_avian3d::prelude::*;
use serde::{Deserialize, Serialize};

/// A body other characters' ground sensors ignore (the server tags pass-through bodies with it).
pub use bevy_tnua::TnuaNotPlatform;

/// Simulation rate of `FixedUpdate` (set by [`MovementPlugin`]).
pub const TICK_HZ: f64 = 60.0;

/// HL's own gait speeds (MOVEMENT-MAP: walk 156, jog 450, sprint 580 uu/s).
pub const WALK_SPEED: f32 = 1.56;
pub const JOG_SPEED: f32 = 4.5;
pub const SPRINT_SPEED: f32 = 5.8;
/// Apex of a jump, body origin above its take-off height (measured by tests/movement_headless.rs),
/// with the HL model on: [`tuning::JUMP_HEIGHT`]. HL's jump is root motion (`BP_Biped_Player`:
/// `JumpZVelocity = 0`, `bApplyGravityWhileJumping = false`): `Hu_BM_Jump_LF_anm` lifts the root
/// 0.39 m, `Hu_BM_Jump_Fwd_LU_anm` (jog) 0.24 m, `Hu_BM_Jump_Sprint_LU_anm` 0.34 m.
pub const JUMP_HEIGHT: f32 = 0.35;
/// The rc93 jump (`movement.hl_model = false`): 0.8 m, which kept the capsule bottom under the
/// Viaduct Courtyard's 1.37 m parapet.
pub const LEGACY_JUMP_HEIGHT: f32 = 0.8;
/// Tnua's `height` that yields [`LEGACY_JUMP_HEIGHT`]: its extra-gravity phases overshoot
/// the configured height by ~18% at 60 Hz, so the config is calibrated down.
const TNUA_JUMP_HEIGHT: f32 = LEGACY_JUMP_HEIGHT * 0.85;
/// Earth gravity, m/s² (avian's default, which every body here falls with).
pub const GRAVITY: f32 = 9.81;

/// HL's locomotion model as properties (rc94 locomotion pass, every default straight from the
/// install; source assets named per property). `predicted`: the server and the owner's prediction
/// both simulate with them.
pub mod tuning {
    crate::tunables! {
        prefix = "movement";
        /// HL's player locomotion model: speed ramps from HL's start / stop data, facing turned by
        /// HL's turn-assist curves with the move following the facing (root motion), the pivot on a
        /// reversal, HL's low root-motion jump, `AdditionalGravityScale` falls and UE's terminal
        /// velocity. Off: the rc93 tnua tuning (instant 40 m/s² starts and stops, 9 rad/s turns, a
        /// 0.8 m jump). Players only; NPCs, creatures and mounts are unchanged.
        #[prop(scope = Predicted, reload = Restart)]
        pub static HL_MODEL: bool = true;
        /// Jog / sprint start acceleration: `Hu_BM_LF_Jog_Start_Fwd_anm`'s root (`ABL_TurnMove_Start`,
        /// root motion) reaches 4.5 m/s 0.47 s in; `Hu_BM_Jog2Sprint_LU_anm` climbs ~8 m/s².
        #[prop(unit = "m/s²", min = 0.5, max = 200.0, scope = Predicted, reload = Restart)]
        pub static START_ACCEL: f32 = 9.6;
        /// Walk start acceleration: `Hu_BM_LF_Walk_Start_Fwd_anm` reaches 1.5 m/s 0.65 s in.
        #[prop(unit = "m/s²", min = 0.5, max = 200.0, scope = Predicted, reload = Restart)]
        pub static WALK_ACCEL: f32 = 2.3;
        /// Braking: `ABL_TurnMove_Stop`'s `InterpToStop` (`ToStopTotalTime` 0.32 s, EaseInOut) stops
        /// a 4.5 m/s jog in 0.32 s over 0.72 m; this constant deceleration does the same.
        #[prop(unit = "m/s²", min = 0.5, max = 200.0, scope = Predicted, reload = Restart)]
        pub static BRAKE_DECEL: f32 = 14.0;
        /// Turn rate (deg/s) by facing error (deg), as (error, rate) key pairs:
        /// `C_FreeRoamTurnAssistCurve` (`ABL_MoveFwd_Loop`, `ABL_TurnMove_Start`).
        #[prop(unit = "deg, deg/s", scope = Predicted, reload = Restart)]
        pub static TURN_CURVE: Vec<f32> = vec![0.0, 100.0, 150.0, 700.0];
        /// Sprint turn rate: `FC_SprintTurnAssistCurve` (`ABL_Sprint`).
        #[prop(unit = "deg, deg/s", scope = Predicted, reload = Restart)]
        pub static SPRINT_TURN_CURVE: Vec<f32> = vec![0.0, 85.0, 13.4, 107.2, 74.1, 289.6, 131.2, 360.4, 180.2, 370.4];
        /// Aiming / Protego (strafe) turn to the camera: `C_StrafeTurnAssistCurve`.
        #[prop(unit = "deg, deg/s", scope = Predicted, reload = Restart)]
        pub static STRAFE_TURN_CURVE: Vec<f32> = vec![0.0, 600.0, 150.0, 950.0];
        /// The turn rate's scale at top speed (`RootMotionModifierProperties_TurnAssist`
        /// `MinRotationScaleBasedOnSpeed` 0.55, `bScaleRotationBasedOnSpeed`): 1 at 0.95 m/s (HL's
        /// `MinimumMovementSpeed` 95), this at the gait's `SpeedRange` top (jog 4.5, sprint 7 m/s).
        #[prop(min = 0.05, max = 1.0, scope = Predicted, reload = Restart)]
        pub static TURN_MIN_SCALE: f32 = 0.55;
        /// A facing error wider than this is a reversal (`ABL_MoveFwd_Loop`'s
        /// `DesiredDirectionDelta` ±135° branch to the pivot): the body brakes while it turns, as
        /// `Hu_BM_Jog_Pivot_*_180` does, then starts again.
        #[prop(unit = "deg", min = 90.0, max = 180.0, scope = Predicted, reload = Restart)]
        pub static PIVOT_DEG: f32 = 135.0;
        /// Jump apex (m, body above take-off): HL's jump roots rise 0.24 (jog) .. 0.39 m (idle).
        #[prop(unit = "m", min = 0.05, max = 3.0, scope = Predicted, reload = Restart)]
        pub static JUMP_HEIGHT: f32 = 0.35;
        /// Gravity of a jump's rise (m/s²): `Hu_BM_Jump_LF_anm`'s root takes ~0.33 s to its 0.39 m apex.
        #[prop(unit = "m/s²", min = 0.5, max = 100.0, scope = Predicted, reload = Restart)]
        pub static JUMP_RISE_GRAVITY: f32 = 7.0;
        /// Gravity of a jump's descent (m/s²) until [`JUMP_FALL_SWITCH`]: the jump clips' roots come
        /// down over ~0.35-0.6 s (HL applies no gravity during the jump ability).
        #[prop(unit = "m/s²", min = 0.5, max = 100.0, scope = Predicted, reload = Restart)]
        pub static JUMP_FALL_GRAVITY: f32 = 4.5;
        /// A jump falling faster than this (m/s) is a fall (HL's jump clips descend at most 2.3 m/s;
        /// past their end `ABL_Falling` takes over with real gravity).
        #[prop(unit = "m/s", min = 0.0, max = 50.0, scope = Predicted, reload = Restart)]
        pub static JUMP_FALL_SWITCH: f32 = 2.3;
        /// Falling gravity multiplier: `BP_Biped_Player.CharMoveComp.AdditionalGravityScale` 1.5.
        #[prop(min = 0.1, max = 10.0, scope = Predicted, reload = Restart)]
        pub static FALL_GRAVITY_SCALE: f32 = 1.5;
        /// Terminal fall speed (m/s): UE's `PhysicsVolume.TerminalVelocity` default 4000 uu/s (HL sets none).
        #[prop(unit = "m/s", min = 1.0, max = 200.0, scope = Predicted, reload = Restart)]
        pub static TERMINAL_VELOCITY: f32 = 40.0;
    }
}

/// Linear interpolation over `(x, y)` key pairs (`[x0, y0, x1, y1, ..]`, x ascending), clamped at the ends.
pub fn curve_at(keys: &[f32], x: f32) -> f32 {
    let n = keys.len() / 2;
    if n == 0 {
        return 0.0;
    }
    if x <= keys[0] {
        return keys[1];
    }
    for i in 1..n {
        let (x0, y0, x1, y1) = (keys[2 * i - 2], keys[2 * i - 1], keys[2 * i], keys[2 * i + 1]);
        if x <= x1 {
            return if x1 > x0 { y0 + (y1 - y0) * (x - x0) / (x1 - x0) } else { y1 };
        }
    }
    keys[2 * n - 1]
}

/// HL's on-foot model, read once per tick (the properties are boot-locked).
#[derive(Clone, Debug, PartialEq)]
pub struct HlGround {
    pub start_accel: f32,
    pub walk_accel: f32,
    pub brake: f32,
    pub turn: Vec<f32>,
    pub sprint_turn: Vec<f32>,
    pub strafe_turn: Vec<f32>,
    pub min_scale: f32,
    pub pivot: f32,
}

impl HlGround {
    pub fn now() -> Self {
        HlGround {
            start_accel: tuning::START_ACCEL.get(),
            walk_accel: tuning::WALK_ACCEL.get(),
            brake: tuning::BRAKE_DECEL.get(),
            turn: tuning::TURN_CURVE.get(),
            sprint_turn: tuning::SPRINT_TURN_CURVE.get(),
            strafe_turn: tuning::STRAFE_TURN_CURVE.get(),
            min_scale: tuning::TURN_MIN_SCALE.get(),
            pivot: tuning::PIVOT_DEG.get().to_radians(),
        }
    }

    /// One tick of HL's on-foot model (pure): from the body's facing `yaw` and horizontal velocity
    /// `h`, the wanted world direction `dir` (length 0..1) at gait `speed` (`walk` / `sprint` the
    /// gait buttons), or the camera yaw `aim` when strafing (aiming, Protego). `ramp` is the speed
    /// the walk is ramping ([`crate::flight::Flight::walk_speed`]: the intended speed, which a wall
    /// clipping the velocity doesn't lower). Returns the walk velocity to ask tnua for, the facing
    /// to turn to, and the new `ramp`.
    #[allow(clippy::too_many_arguments)]
    pub fn step(&self, yaw: f32, h: Vec3, ramp: f32, dir: Vec3, speed: f32, walk: bool, sprint: bool, aim: Option<f32>) -> (Vec3, Option<f32>, f32) {
        let dt = 1.0 / TICK_HZ as f32;
        let h = h.with_y(0.0);
        let cur = ramp.max(0.0);
        let input = dir.with_y(0.0).length().min(1.0);
        let want = speed * input;
        let accel = |want: f32| if want > cur + 1e-4 { if walk && !sprint { self.walk_accel } else { self.start_accel } } else { self.brake };
        let approach = |want: f32| {
            let a = accel(want) * dt;
            if want > cur { (cur + a).min(want) } else { (cur - a).max(want) }
        };
        let turn = |from: f32, to: f32, curve: &[f32], scale: f32| {
            let err = wrap_angle(to - from);
            let rate = curve_at(curve, err.abs().to_degrees()).to_radians() * scale;
            wrap_angle(from + err.signum() * (rate * dt).min(err.abs()))
        };
        if let Some(cam) = aim {
            // Strafe: the body turns to the camera, the move follows the stick (ramped).
            let face = turn(yaw, cam, &self.strafe_turn, 1.0);
            let want_v = if input > 1e-3 { dir.with_y(0.0) / input * want } else { Vec3::ZERO };
            let delta = want_v - h;
            let a = accel(want) * dt;
            let v = h + delta.clamp_length_max(a);
            return (v, Some(face), v.length());
        }
        let fwd = |y: f32| Quat::from_rotation_y(y) * Vec3::NEG_Z;
        if input <= 1e-3 {
            // Stopping: brake along the facing (the move follows it), facing kept.
            let s = approach(0.0);
            return (fwd(yaw) * s, None, s);
        }
        let target = f32::atan2(-dir.x, -dir.z);
        let err = wrap_angle(target - yaw).abs();
        // The turn rate drops with speed (1 at walking pace, `min_scale` at the gait's top).
        let top = if sprint { 7.0 } else { JOG_SPEED };
        let k = ((cur - 0.95) / (top - 0.95)).clamp(0.0, 1.0);
        let scale = 1.0 + (self.min_scale - 1.0) * k;
        // A reversal brakes into the pivot first (facing held: `Hu_BM_Jog_Pivot_*_180` slows to a
        // stop in ~0.37 s, then turns and starts again); otherwise turn and run at the gait's speed.
        if err > self.pivot && cur > 1.0 {
            let s = approach(0.0);
            return (fwd(yaw) * s, Some(yaw), s);
        }
        let face = turn(yaw, target, if sprint { &self.sprint_turn } else { &self.turn }, scale);
        let s = approach(if err > self.pivot { 0.0 } else { want });
        (fwd(face) * s, Some(face), s)
    }
}

/// `a` wrapped to -π..π.
pub fn wrap_angle(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// Character height (feet to top of head) and capsule radius.
pub const CHARACTER_HEIGHT: f32 = 1.8;
pub const CAPSULE_RADIUS: f32 = 0.35;
/// The collider floats this far above the ground; ledges/steps lower than
/// about this are climbed by the float spring instead of blocking the capsule.
pub const FLOAT_GAP: f32 = 0.3;
/// Height of the physical capsule (the float gap below it completes 1.8 m).
pub const COLLIDER_HEIGHT: f32 = CHARACTER_HEIGHT - FLOAT_GAP;
/// Body origin (capsule centre) above the feet when standing.
pub const FLOAT_HEIGHT: f32 = COLLIDER_HEIGHT * 0.5 + FLOAT_GAP;

/// One tick of player intent. This exact struct is what M3 sends over the network
/// (as lightyear's `ActionState<PlayerInput>`, see [`crate::net`]).
#[derive(Component, Clone, Debug, Default, PartialEq, Serialize, Deserialize, Reflect)]
pub struct PlayerInput {
    /// Local stick/WASD direction, each axis -1..1: `+y` forward, `+x` right
    /// (relative to `yaw`). Longer than 1 is clamped.
    pub move_dir: Vec2,
    /// Camera yaw in radians (0 = facing -Z, positive = turned left).
    pub yaw: f32,
    pub sprint: bool,
    /// Walk toggle state (ignored while sprinting).
    pub walk: bool,
    /// Held jump button (holding gives the full jump; tapping a shorter one).
    pub jump: bool,
    /// Input sequence number, for M3 prediction/reconciliation.
    pub seq: u32,
    /// M6: Protego held (the server decides whether it is up: mana, stun).
    #[serde(default)]
    pub protego: bool,
    /// M6: dodge button held; a dodge rolls [`DODGE_DIST`] along the move
    /// direction (backwards when standing), once per press.
    #[serde(default)]
    pub dodge: bool,
    /// M3b: broom button presses so far (wrapping). Each change mounts / dismounts once, so a
    /// press survives input ticks that reach the server late (see `Flight::broom_seen`). Only
    /// ever incremented: [`PlayerInput::neutral`] keeps it.
    #[serde(default)]
    pub broom_presses: u8,
    /// M3b: fly straight down (`jump` flies up); descending onto the ground lands.
    #[serde(default)]
    pub descend: bool,
    /// M3b: broom turbo held (`sprint` is boost).
    #[serde(default)]
    pub turbo: bool,
    /// M3b: flight pitch in radians (0 = level, + = nose up): where the camera
    /// looks, so forward flies at it. Ignored on foot.
    #[serde(default)]
    pub pitch: f32,
    /// M6: aiming (casting just now): the body turns to `yaw` even when
    /// standing, as it does while Protego is held.
    #[serde(default)]
    pub aim: bool,
    /// M3b: mount button presses so far (wrapping), like [`PlayerInput::broom_presses`].
    #[serde(default)]
    pub mount_presses: u8,
    /// M3b: which creature a mount press summons (hippogriff / graphorn / thestral).
    #[serde(default)]
    pub mount_kind: crate::flight::MountKind,
}

impl PlayerInput {
    /// No intent (standing still, no buttons), keeping the facing, the sequence, the walk toggle
    /// and the press counters: zeroing a counter would read as a press.
    pub fn neutral(&self) -> PlayerInput {
        PlayerInput {
            yaw: self.yaw,
            pitch: self.pitch,
            seq: self.seq,
            walk: self.walk,
            broom_presses: self.broom_presses,
            mount_presses: self.mount_presses,
            mount_kind: self.mount_kind,
            ..default()
        }
    }

    /// Desired movement direction in world space, length 0..1.
    pub fn world_move(&self) -> Vec3 {
        let m = if self.move_dir.is_finite() { self.move_dir.clamp_length_max(1.0) } else { Vec2::ZERO };
        let yaw = if self.yaw.is_finite() { self.yaw } else { 0.0 };
        Quat::from_rotation_y(yaw) * Vec3::new(m.x, 0.0, -m.y)
    }

    /// Top speed of the selected gait, m/s.
    pub fn gait_speed(&self) -> f32 {
        if self.sprint {
            SPRINT_SPEED
        } else if self.walk {
            WALK_SPEED
        } else {
            JOG_SPEED
        }
    }
}

/// Movement state after each tick; the animation state machine reads this.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct Locomotion {
    /// Horizontal speed, m/s.
    pub ground_speed: f32,
    /// Full linear velocity, m/s.
    pub velocity: Vec3,
    /// Standing on walkable ground (false while jumping/falling/sliding off a too-steep slope).
    pub grounded: bool,
    /// Vertical velocity, m/s (+ up).
    pub vertical_speed: f32,
    /// Body facing, same convention as `PlayerInput::yaw`.
    pub facing_yaw: f32,
    /// M3b: which controller moves the character, and the broom's visual
    /// attitude (bank + = right wing down, pitch + = nose up; radians).
    pub mode: crate::flight::MoveMode,
    pub gait: crate::flight::BroomGait,
    pub bank: f32,
    pub pitch: f32,
    /// M3b: which creature is mounted while `mode` is `MountGround` / `MountFly`
    /// (`net/mount.rs` picks the mesh + animset by this).
    pub mount_kind: crate::flight::MountKind,
    /// M4a: sitting in a real seat (`Seated`, set by NPC AI). While set, the client anim
    /// state machine only considers `Seated`/`Standing`-gated transitions, the same way
    /// `mode` gates broom/mount transitions.
    pub seated: bool,
    /// Traversal polish: the scripted stretch playing (mount, dismount, touchdown, hard
    /// landing, charge) and the wading amount 0..1, for the animation.
    pub phase: crate::flight::MovePhase,
    pub wading: f32,
}

impl Locomotion {
    /// Standing still on the ground.
    pub const IDLE: Self = Self {
        ground_speed: 0.0,
        velocity: Vec3::ZERO,
        grounded: true,
        vertical_speed: 0.0,
        facing_yaw: 0.0,
        mode: crate::flight::MoveMode::Ground,
        gait: crate::flight::BroomGait::Hover,
        bank: 0.0,
        pitch: 0.0,
        mount_kind: crate::flight::MountKind::Hippogriff,
        seated: false,
        phase: crate::flight::MovePhase::None,
        wading: 0.0,
    };
}

/// M4a: set by NPC AI (`server::population`) while a body occupies a real classroom seat;
/// [`update_locomotion`] copies it into [`Locomotion::seated`] for the anim state machine.
/// Always `false` on player characters (nothing sets it there yet).
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seated(pub bool);

/// M4b: a creature's own walk / jog / sprint speeds (m/s) in place of HL's human gaits
/// (a troll lumbers, a wolf gallops). Server-driven bodies only.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct GaitSpeeds {
    pub walk: f32,
    pub jog: f32,
    pub sprint: f32,
}

/// Marks an entity as a movable character; the observer adds body, collider and controller.
#[derive(Component, Clone, Copy, Debug, Default)]
#[require(PlayerInput, Locomotion, Seated, Stuck, StuckProbe)]
pub struct Character;

/// Tnua control scheme: walk basis + jump + (M6) dodge dash.
#[derive(TnuaScheme)]
#[scheme(basis = TnuaBuiltinWalk)]
pub enum CharacterScheme {
    Jump(TnuaBuiltinJump),
    Dash(TnuaBuiltinDash),
}

/// Dodge roll: distance and duration (speed = distance / duration), HL's own (combat feel,
/// docs/design/combat-feel.md): `ABL_DodgeRoll` plays `Hu_Cmbt_DdgeRll_Fwd_anm` at 1.03×, whose
/// root moves 4.615 m/s for 0.8 s then eases out (4.87 m in all), scaled by
/// `C_DodgeRollTranslationMultiplier` (1 → 1.5× over frames 2–11, back by 14). The full-speed
/// part is 4.6 m in 0.78 s; the dash's brake to jog speed stands in for the 1.2 m ease-out.
pub const DODGE_DIST: f32 = 4.6;
pub const DODGE_SECS: f32 = 0.78;

/// Shared controller configuration asset.
#[derive(Resource, Clone)]
pub struct MovementConfig(pub Handle<CharacterSchemeConfig>);

/// Controller parameters from the current properties: HL's model ([`tuning::HL_MODEL`]) or rc93's.
pub fn default_config() -> CharacterSchemeConfig {
    if !tuning::HL_MODEL.get() {
        return legacy_config();
    }
    let mut c = legacy_config();
    let up = tuning::JUMP_RISE_GRAVITY.get() - GRAVITY;
    // The walk velocity is already shaped by `HlGround::step` (ramps, turn): tnua only tracks it,
    // fast enough that a turning jog's velocity keeps up with the facing (12 rad/s × 4.5 m/s).
    c.basis.acceleration = 80.0;
    c.basis.turning_angvel = 20.0;
    c.basis.free_fall_extra_gravity = (tuning::FALL_GRAVITY_SCALE.get() - 1.0) * GRAVITY;
    // The dodge's own brake ends it (HL's roll eases out to ~4.9 m in all, `Hu_Cmbt_DdgeRll_Fwd_anm`);
    // braking to a jog first left the walk's 0.32 s stop to slide on after it.
    c.dash.brake_to_speed = 0.0;
    c.jump = TnuaBuiltinJumpConfig {
        // tnua lands ~9 % under the configured height at these gravities (measured, 60 Hz).
        height: tuning::JUMP_HEIGHT.get() * 1.1,
        // One gravity for the whole rise (HL's jump is a fixed root-motion arc: no short hop).
        takeoff_extra_gravity: up,
        peak_prevention_extra_gravity: up,
        shorten_extra_gravity: 0.0,
        fall_extra_gravity: tuning::JUMP_FALL_GRAVITY.get() - GRAVITY,
        ..default()
    };
    c
}

/// Rebuilds the shared controller config when a property changes (the client receives the server's
/// predicted values after startup, `plugin_ui::PropertySync`).
fn refresh_config(mut seen: Local<u64>, config: Res<MovementConfig>, mut assets: ResMut<Assets<CharacterSchemeConfig>>) {
    let rev = crate::props::revision();
    if *seen == rev {
        return;
    }
    *seen = rev;
    let want = default_config();
    if let Some(mut c) = assets.get_mut(&config.0) {
        *c = want;
    }
}

/// The rc93 controller tuning (speed is 1 so `desired_motion` carries m/s directly).
pub fn legacy_config() -> CharacterSchemeConfig {
    CharacterSchemeConfig {
        basis: TnuaBuiltinWalkConfig {
            speed: 1.0,
            float_height: FLOAT_HEIGHT,
            // Keeps the character glued when walking down stairs and ramps.
            cling_distance: 0.45,
            // Stiff enough to ride 0.18 m castle steps at jog/sprint without the
            // capsule catching step edges (400, tnua's default, drops a stair jog to ~1 m/s).
            spring_strength: 1800.0,
            spring_dampening: 1.2,
            // 0 -> sprint in ~0.15 s; HL starts are quick but not instant.
            acceleration: 40.0,
            air_acceleration: 10.0,
            coyote_time: 0.15,
            free_fall_extra_gravity: 20.0,
            tilt_offset_angvel: 5.0,
            tilt_offset_angacl: 500.0,
            // rad/s; ~0.35 s for a 180.
            turning_angvel: 9.0,
            max_slope: 50f32.to_radians(),
            ..default()
        },
        jump: TnuaBuiltinJumpConfig {
            height: TNUA_JUMP_HEIGHT,
            ..default()
        },
        dash: TnuaBuiltinDashConfig {
            speed: DODGE_DIST / DODGE_SECS,
            horizontal_distance: 1.0,
            vertical_distance: 0.0,
            brake_to_speed: JOG_SPEED,
            acceleration: 300.0,
            brake_acceleration: 120.0,
            input_buffer_time: 0.1,
        },
    }
}

/// Fixed-tick movement: tnua controller + avian backend in `FixedUpdate` at [`TICK_HZ`].
pub struct MovementPlugin;

impl Plugin for MovementPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(Time::<Fixed>::from_hz(TICK_HZ)).add_plugins((
            TnuaControllerPlugin::<CharacterScheme>::new(FixedUpdate),
            TnuaAvian3dPlugin::new(FixedUpdate),
            crate::flight::FlightPlugin,
            crate::traversal::TraversalPlugin,
        ));
        let handle = app
            .world_mut()
            .resource_mut::<Assets<CharacterSchemeConfig>>()
            .add(default_config());
        if crate::tickprof::enabled() {
            app.add_plugins(crate::tickprof::TickProfPlugin);
        }
        tuning::register();
        app.insert_resource(MovementConfig(handle))
            .add_observer(on_character_added)
            .add_systems(FixedUpdate, (refresh_config, drive_characters).chain().in_set(TnuaUserControlsSystems))
            .add_systems(FixedUpdate, limit_motors.after(TnuaPipelineSystems::Logic).before(TnuaPipelineSystems::Motors))
            .add_systems(FixedUpdate, edge_floor.after(TnuaPipelineSystems::Sensors).before(TnuaPipelineSystems::Logic))
            .add_systems(
                FixedPostUpdate,
                (character_sweep, apply_unstick).chain().after(PhysicsSystems::Prepare).before(PhysicsSystems::StepSimulation),
            )
            .add_systems(FixedPostUpdate, track_stuck.after(PhysicsSystems::StepSimulation).before(PhysicsSystems::Writeback))
            .add_systems(FixedPostUpdate, update_locomotion.after(PhysicsSystems::Last));
    }
}

fn on_character_added(add: On<Add, Character>, mut commands: Commands, config: Res<MovementConfig>, hit_bodies: Query<&crate::enemy::HitBody>) {
    // M4b enemies carry their own `HitBody` (radius/height) in the same spawn bundle as
    // `Character`; use it for the movement capsule too instead of the fixed human one, so a
    // troll is actually troll-sized to walk/collide and a wolf/spider isn't. Found live,
    // backlog item 8: every creature kind used the human capsule for movement, only its
    // (combat-only) `HitBody` varied. Squat kinds (radius > half height, e.g. most spiders and
    // wolves) clamp to a zero-length capsule (a plain sphere of that radius) rather than go
    // negative. Ordinary players/NPCs have no `HitBody` and keep the human capsule exactly as
    // before.
    let (radius, segment) = match hit_bodies.get(add.entity) {
        Ok(hb) => (hb.radius, (hb.height - FLOAT_GAP - 2.0 * hb.radius).max(0.0)),
        Err(_) => (CAPSULE_RADIUS, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS),
    };
    commands.entity(add.entity).insert((
        RigidBody::Dynamic,
        Collider::capsule(radius, segment),
        // Tnua turns the body about Y itself; tilting is locked.
        LockedAxes::new().lock_rotation_x().lock_rotation_z(),
        // The controller sets velocity; friction would only make walls sticky.
        Friction::ZERO.with_combine_rule(CoefficientCombine::Min),
        TnuaController::<CharacterScheme>::default(),
        TnuaConfig::<CharacterScheme>(config.0.clone()),
        // A flat disc slightly narrower than the capsule: finds ledges under the
        // body's edge, and doesn't catch walls we press against.
        // Its radius also sets the highest ledge the float spring climbs: a disc of radius `s`
        // under the capsule's rounded bottom finds a ledge up to `FLOAT_GAP + r - sqrt(r² - s²)`
        // above the feet; at most [`MAX_STEP_HEIGHT`] (HL's step height), so a taller ledge is a
        // wall instead of a spring launch (the bridgehouse / rock "bounces").
        TnuaAvian3dSensorShape(Collider::cylinder(if sweep_off() { (radius - 0.03).max(0.01) } else { sensor_radius(radius) }, 0.0)),
    ));
}

/// HL's `MaxStepHeight` (UE's default 45 cm): the highest ledge a walk steps onto.
pub const MAX_STEP_HEIGHT: f32 = 0.45;

/// How far ahead of the capsule's front a walk looks for the next stair tread (see
/// `character_sweep`'s stair anticipation).
pub const STEP_LOOK: f32 = 0.35;

/// Radius of the ground-sensor disc for a capsule of `radius` (see `on_character_added`).
pub fn sensor_radius(radius: f32) -> f32 {
    let drop = FLOAT_GAP + radius - MAX_STEP_HEIGHT;
    let step = if drop <= 0.0 { radius } else { (radius * radius - drop * drop).max(0.0).sqrt() };
    step.min(radius - 0.03).max(0.01)
}

/// Feeds each character's `PlayerInput` to its controller, every tick.
type DriveQuery<'a> = (
    &'a PlayerInput,
    &'a mut TnuaController<CharacterScheme>,
    Option<&'a mut crate::flight::Flight>,
    Option<&'a GaitSpeeds>,
    &'a LinearVelocity,
    &'a mut Rotation,
    Has<NpcMarker>,
    Has<crate::enemy::HitBody>,
);

/// Server-AI characters ([`crate::net::Npc`] with the `net` feature; without it nothing is tagged).
#[cfg(feature = "net")]
type NpcMarker = crate::net::Npc;
#[cfg(not(feature = "net"))]
#[derive(Component)]
struct NpcMarker;

fn drive_characters(mut q: Query<DriveQuery>) {
    // HL's player model (players only: NPC AI and creatures keep the controller they were tuned with).
    let hl = tuning::HL_MODEL.get().then(HlGround::now);
    for (input, mut ctl, mut flight_m, gaits, vel, mut rot, npc, enemy) in &mut q {
        let flight = flight_m.as_deref().copied();
        // M3b: flying characters are moved by `crate::flight` (tnua is sense-only then).
        if flight.is_some_and(|f| f.flying()) {
            continue;
        }
        ctl.initiate_action_feeding();
        // Traversal polish: mounting, dismounting, a broom touchdown and a hard landing root the
        // body for the clip (no motion, jump or dodge; facing kept).
        if flight.is_some_and(|f| f.rooted()) {
            ctl.basis = TnuaBuiltinWalk { desired_motion: Vec3::ZERO, desired_forward: None };
            if let Some(f) = flight_m.as_mut().filter(|f| f.walk_speed != 0.0) {
                f.walk_speed = 0.0;
            }
            continue;
        }
        let dir = input.world_move();
        // M3b: mounted, its gaits (walk / trot / gallop, per mount kind) and no jump or
        // dodge (jump takes off — hippogriff/thestral only — handled by the flight module).
        let mounted = flight.is_some_and(|f| f.mode == crate::flight::MoveMode::MountGround);
        let charging = flight.is_some_and(|f| f.phase == crate::flight::MovePhase::Charge && f.phase_ticks > 0);
        let speed = if mounted {
            let (walk, trot, gallop) = flight.map_or((crate::flight::MOUNT_WALK, crate::flight::MOUNT_TROT, crate::flight::MOUNT_GALLOP), |f| f.mount_kind.ground_gaits());
            // The graphorn's charge rams on at its gallop whatever the gait button says.
            if input.sprint || charging {
                gallop
            } else if input.walk {
                walk
            } else {
                trot
            }
        } else if let Some(g) = gaits {
            if input.sprint {
                g.sprint
            } else if input.walk {
                g.walk
            } else {
                g.jog
            }
        } else {
            input.gait_speed()
        };
        // Wading slows each gait towards HL's water walk (full at thigh depth).
        let speed = match flight.map(|f| f.wading).filter(|w| *w > 0.0 && !mounted) {
            Some(w) => {
                let wade = if input.walk && !input.sprint { crate::flight::WADE_WALK_SPEED } else { crate::flight::WADE_JOG_SPEED };
                speed + (wade.min(speed) - speed) * w
            }
            None => speed,
        };
        // M6: casting / Protego face the camera (strafing if moving); otherwise
        // turn toward where we're going and keep facing when idle.
        let aim_fwd = Quat::from_rotation_y(if input.yaw.is_finite() { input.yaw } else { 0.0 }) * Vec3::NEG_Z;
        if let Some(hl) = hl.as_ref().filter(|_| !mounted && !npc && !enemy && gaits.is_none()) {
            let fwd = rot.0 * Vec3::NEG_Z;
            let yaw = f32::atan2(-fwd.x, -fwd.z);
            let aim = (input.aim || input.protego).then_some(if input.yaw.is_finite() { input.yaw } else { yaw });
            let ramp = flight.map_or(vel.0.with_y(0.0).length(), |f| f.walk_speed);
            let (motion, face, ramp) = hl.step(yaw, vel.0, ramp, dir, speed, input.walk, input.sprint, aim);
            if let Some(f) = flight_m.as_mut().filter(|f| f.walk_speed != ramp) {
                f.walk_speed = ramp;
            }
            // The turn is applied to the body here, exactly (tnua's turning boost lands about half a
            // per-tick step through avian's integration); tnua then just holds that facing.
            if let Some(f) = face {
                let want = Quat::from_rotation_y(f);
                if rot.0.angle_between(want) > 1e-6 {
                    rot.0 = want;
                }
            }
            ctl.basis = TnuaBuiltinWalk { desired_motion: motion, desired_forward: face.and_then(|f| Dir3::new(Quat::from_rotation_y(f) * Vec3::NEG_Z).ok()) };
        } else {
            ctl.basis = TnuaBuiltinWalk {
                desired_motion: dir * speed,
                desired_forward: if input.aim || input.protego {
                    Dir3::new(aim_fwd).ok()
                } else if dir.length_squared() > 1e-4 {
                    Dir3::new(dir).ok()
                } else {
                    None
                },
            };
        }
        if input.jump && !mounted {
            ctl.action(CharacterScheme::Jump(Default::default()));
        }
        if input.dodge && !mounted {
            // Along the stick, or straight back when standing still.
            let back = Quat::from_rotation_y(if input.yaw.is_finite() { input.yaw } else { 0.0 }) * Vec3::Z;
            let d = if dir.length_squared() > 1e-4 { dir.normalize() } else { back };
            ctl.action(CharacterScheme::Dash(TnuaBuiltinDash {
                displacement: d * DODGE_DIST,
                desired_forward: None,
                allow_in_air: false,
            }));
        }
    }
}

type LocoQuery<'a> = (&'a LinearVelocity, &'a Rotation, &'a TnuaController<CharacterScheme>, &'a mut Locomotion, Option<&'a crate::flight::Flight>, &'a Seated);

/// Publishes the post-step state for animation, HUD and (later) replication.
fn update_locomotion(
    mut q: Query<LocoQuery>,
) {
    for (vel, rot, ctl, mut loco, flight, seated) in &mut q {
        let f = flight.copied().unwrap_or_default();
        let v = vel.0;
        let fwd = rot.0 * Vec3::NEG_Z;
        *loco = Locomotion {
            ground_speed: Vec2::new(v.x, v.z).length(),
            velocity: v,
            // (HL's low jump never leaves tnua's cling range, so a running jump action counts as air.)
            grounded: !f.flying() && ctl.is_airborne().is_ok_and(|air| !air) && !matches!(ctl.action_discriminant(), Some(CharacterSchemeActionDiscriminant::Jump)),
            vertical_speed: v.y,
            facing_yaw: f32::atan2(-fwd.x, -fwd.z),
            mode: f.mode,
            gait: f.gait,
            bank: f.bank,
            pitch: f.pitch,
            mount_kind: f.mount_kind,
            seated: seated.0,
            phase: if f.phase_ticks > 0 { f.phase } else { crate::flight::MovePhase::None },
            wading: f.wading,
        };
    }
}

// ---------------------------------------------------------------------------
// Character collision: sweep-and-slide, depenetration, stuck recovery
// ---------------------------------------------------------------------------
//
// HL's CharacterMovementComponent never lets the solver fight a wall: it sweeps the capsule along
// the move, slides along what it hits (walls: the horizontal part of the normal; walkable slopes
// and step edges: along the surface, i.e. up), and resolves penetrations by moving the capsule
// out. Here tnua's float spring stays the floor/step logic (perching over a 0.3 m float gap) and
// avian stays the integrator, but before each physics step the walk velocity is clipped against
// what the capsule would hit this tick, the way `flight::wall_slide` does for brooms. So the
// solver rarely has a contact to push a character out of. Its contact / warm-start state is
// not in the prediction history, which is why a capsule pressed into rocks, rails and trimesh
// seams bounced and mispredicted (the bridge's 1.5-4.75 m snaps, rocks on terrain).
// Everything here is a pure function of the predicted state (position, velocity, input,
// [`Stuck`]), so server and client agree.

/// Gap kept between a walking capsule and a wall (m).
pub const WALK_SKIN: f32 = 0.02;
/// HL's walkable floor: `max_slope` of the walk config (50°) as a normal's up component.
pub const WALKABLE_NORMAL_Y: f32 = 0.6428;
/// A penetration deeper than this is resolved directly at once (m); shallower ones are the
/// solver's ordinary contact slop.
pub const DEEP_PENETRATION: f32 = 0.1;
/// A contact deeper than this (m) is not one a walking body can be pushed out of: a degenerate or
/// enclosing collider reports a depth of kilometres (gameplay v8, G42: Cairn_Dungeon_13's
/// arrival spot "depenetrated" the player 10 km along +X, into the void, every time). It is
/// ignored by the unstick pass (the solver and the stuck search still apply).
pub const MAX_DEPENETRATION: f32 = 1.5;
/// Ticks of "walking but not moving" before the capsule is freed (0.75 s at 60 Hz).
pub const STUCK_TICKS: u16 = 45;
/// Lift and search radii (m) for a free capsule position when depenetration can't free a body.
const UNSTICK_RADII: [f32; 5] = [0.25, 0.5, 0.75, 1.0, 1.5];
const UNSTICK_LIFTS: [f32; 3] = [0.0, 0.3, 0.6];
const UNSTICK_DIRS: usize = 16;
/// The windowed client's own colliders (door leaves, stair steps) never count: same mask as
/// `net::predicted_player_layers` / `flight::wall_slide`.
const WORLD_MASK: LayerMask = LayerMask(!(1 << 31));

/// Collision layer bit of HL's invisible player blockers: `worldcol::colliders::BLOCKER_LAYER`
/// (that file builds only with `worldcol`; `worldcol` asserts the two agree).
pub const BLOCKER_LAYER: u32 = 1 << 29;

/// Stuck detection state, predicted (with rollback) like the body so a free-up happens on the
/// same tick on the server and in the owner's prediction.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, Reflect)]
pub struct Stuck {
    /// Consecutive ticks the walk asked for motion the step didn't deliver.
    pub ticks: u16,
}

/// This tick's sweep results (local scratch, rewritten every tick before it is read; never
/// replicated, so [`Stuck`] only changes when the counter does).
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct StuckProbe {
    /// Horizontal speed the walk asked for this tick, after the wall clip (m/s).
    pub want: f32,
    /// Position before this tick's step.
    pub from: Vec3,
    /// Position change [`character_sweep`] decided this tick (applied by [`apply_unstick`]).
    pub shift: Vec3,
}

/// `OPENHL_CHAR_SWEEP=0`: A/B only, the old solver-only character collision (server and client
/// must agree, or every wall contact mispredicts).
pub fn sweep_off() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CHAR_SWEEP").is_ok_and(|v| v == "0"))
}

/// `OPENHL_CHAR_DEBUG=1`: per-tick sweep trace on stderr (headless diagnosis only).
fn debug_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CHAR_DEBUG").is_ok_and(|v| v == "1"))
}

/// Walking on the ground (tnua drives the body): the modes this module's collision handles.
fn walking(flight: Option<&crate::flight::Flight>) -> bool {
    flight.is_none_or(|f| !f.flying())
}

/// `OPENHL_EDGE_FLOOR=0`: A/B only, leave the ground sensor's edge normals as tnua reports them
/// (the pre-dungeon-1 behaviour: a walk stalls in front of a low box-edged step).
pub fn edge_floor_off() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_EDGE_FLOOR").is_ok_and(|v| v == "0"))
}

/// The floor under the ground sensor's disc when its cast met an edge (pure part of
/// [`edge_floor`]): `hits` are the (distance down from the sensor origin, normal) of vertical
/// rays at the disc's centre and rim; the sensor itself reported `proximity` with a normal too
/// steep to stand on. A walkable surface the rays find level with that hit (within
/// [`EDGE_FLOOR_TOLERANCE`]) is the floor the disc rests on: its normal replaces the edge's.
pub fn edge_floor_normal(proximity: f32, hits: &[(f32, Vec3)]) -> Option<Vec3> {
    hits.iter()
        .filter(|(d, n)| n.y >= WALKABLE_NORMAL_Y && (d - proximity).abs() <= EDGE_FLOOR_TOLERANCE)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, n)| *n)
}

/// [`edge_floor`]: how far (m) a rim ray's floor may sit from the sensor's own hit.
pub const EDGE_FLOOR_TOLERANCE: f32 = 0.06;

/// Collision dungeon-1 (the Cairn vault doorway, HN_AU): HL's floor check is a capsule sweep,
/// and UE's CMC re-traces the floor with a line when that sweep lands on an edge
/// (`ComputeFloorDist` / `IsWithinEdgeTolerance`), so a step's corner counts as the step's top.
/// tnua's ground sensor is a flat disc shape cast whose hit on a box's top edge reports the
/// *side* face's normal: the 21 cm step from the hallway floor (-42.17) onto the vault room's
/// hidden floor box (`Cube_2`, top -41.96) read as a wall-steep "ground", tnua refused to stand
/// on it and pushed the body back off it every tick (walking in stalled 0.86 m short; walking
/// out, the disc meets no edge). Here, between tnua's sensors and its logic, an edge hit (normal
/// steeper than [`WALKABLE_NORMAL_Y`]) is re-traced with vertical rays at the disc's centre and
/// rim; a walkable surface level with the hit replaces the edge's normal (as UE's line trace).
/// A real slope or wall (no walkable surface there) keeps its normal.
type SensorQuery<'a> = (&'a mut bevy_tnua::TnuaProximitySensor, &'a bevy_tnua::TnuaSensorOf);
type SensorOwners<'a> = (&'a Position, &'a Rotation, Option<&'a TnuaAvian3dSensorShape>, Option<&'a CollisionLayers>);

fn edge_floor(mut sensors: Query<SensorQuery>, owners: Query<SensorOwners, With<Character>>, spatial: SpatialQuery, world: WorldCols, flags: Query<(), With<Sensor>>) {
    if edge_floor_off() {
        return;
    }
    for (mut sensor, of) in &mut sensors {
        let Some(out) = sensor.output.as_ref() else { continue };
        if out.normal.y >= WALKABLE_NORMAL_Y {
            continue;
        }
        let Ok((pos, rot, shape, layers)) = owners.get(of.0) else { continue };
        let r = shape.and_then(|s| s.0.shape().as_cylinder().map(|c| c.radius)).unwrap_or(0.0);
        let origin = pos.0 + rot.0 * sensor.cast_origin;
        let down = sensor.cast_direction;
        let b = blockers(&spatial, &world, &flags, of.0, layers);
        let pred = |e| b.counts(e);
        let range = out.proximity + EDGE_FLOOR_TOLERANCE + 0.02;
        let mut hits: Vec<(f32, Vec3)> = Vec::with_capacity(17);
        // The centre, then 8 directions at mid-disc and 2 cm past the rim (the disc rests on the
        // edge somewhere under it; a corner in the rim's last centimetres is only seen from out there).
        for k in 0..17 {
            let off = if k == 0 {
                Vec3::ZERO
            } else {
                let a = ((k - 1) % 8) as f32 / 8.0 * std::f32::consts::TAU;
                Vec3::new(a.cos(), 0.0, a.sin()) * if k <= 8 { r * 0.5 } else { r + 0.02 }
            };
            if let Some(h) = spatial.cast_ray_predicate(origin + off, down, range, true, &b.filter, &pred)
                && h.distance > 1e-4
            {
                hits.push((h.distance, h.normal));
            }
        }
        if let Some(n) = edge_floor_normal(out.proximity, &hits)
            && let Ok(n) = Dir3::new(n)
        {
            if debug_on() {
                eprintln!("edge floor {:?}: sensor normal {:?} at {:.3} -> {:?}", of.0, sensor.output.as_ref().map(|o| o.normal), out.proximity, n);
            }
            if let Some(o) = sensor.output.as_mut() {
                o.normal = n;
            }
        }
    }
}

/// Upward speed the float spring may add while walking (m/s), at horizontal speed `h`: enough
/// for stairs and ramps at a sprint, but a step is climbed over a few ticks instead of the spring
/// firing the body up at the 10 m/s cap and dropping it back (the "bounce").
pub fn step_rise_speed(h: f32) -> f32 {
    1.5 + 0.7 * h
}

/// tnua's motor, adjusted before the backend applies it:
/// - flyers: zeroed. tnua's avian backend returns from its motor system on the first `SenseOnly`
///   body, skipping every body after it that tick (`bevy-tnua-avian3d` 0.12.1
///   `apply_motors_system`: `return` where `continue` was meant), so a swimming hare or a flying
///   player froze other characters' walking on the server only. Flyers keep tnua `Enabled` and
///   their motor is zeroed here instead: the same effect as `SenseOnly`, without the early return.
/// - walkers (no jump / dodge running): the spring's mean upward speed over the step is capped at
///   [`step_rise_speed`]. Velocity set by anything else (spell knock-ups) is left alone.
type MotorQuery<'a> = (
    Entity,
    &'a mut bevy_tnua::TnuaMotor,
    &'a LinearVelocity,
    &'a TnuaController<CharacterScheme>,
    Option<&'a crate::flight::Flight>,
    &'a Position,
    &'a Collider,
    Option<&'a CollisionLayers>,
);

fn limit_motors(mut q: Query<MotorQuery, With<Character>>, spatial: SpatialQuery, world: WorldCols, sensors: Query<(), With<Sensor>>) {
    let hl = tuning::HL_MODEL.get();
    let (switch, fall_extra, terminal) = (tuning::JUMP_FALL_SWITCH.get(), (tuning::FALL_GRAVITY_SCALE.get() - 1.0) * GRAVITY, tuning::TERMINAL_VELOCITY.get());
    for (e, mut m, v, ctl, f, pos, shape, layers) in &mut q {
        if f.is_some_and(|f| f.flying()) {
            m.lin = bevy_tnua::TnuaVelChange::ZERO;
            m.ang = bevy_tnua::TnuaVelChange::ZERO;
            continue;
        }
        if hl {
            // A jump coming down faster than HL's jump clips ever do is a fall (`ABL_Falling`,
            // `AdditionalGravityScale`), not the jump's slow root-motion descent.
            if matches!(ctl.action_discriminant(), Some(CharacterSchemeActionDiscriminant::Jump)) && v.y < -switch {
                m.lin.acceleration.y = -fall_extra;
            }
            // UE's terminal velocity: no further speed-up once falling this fast.
            if v.y <= -terminal && m.lin.acceleration.y < GRAVITY {
                m.lin.acceleration.y = GRAVITY;
            }
        }
        if sweep_off() || ctl.action_discriminant().is_some() {
            continue;
        }
        // The vertical speed this motor would leave after the step: its boost, its acceleration
        // (the spring and the walk's slope projection use both) and avian's gravity.
        let dt = 1.0 / TICK_HZ as f32;
        // tnua's spring cancels the vertical speed with a boost every tick and climbs again with its
        // acceleration, so the body rises at the mean of the speeds at the start and the end of the
        // step. Capping only the end speed held stair jogs to half the cap: the feet fell ~0.2 m
        // behind the stair line until the capsule caught a nosing and popped up (7.8 m/s).
        let start = v.y + m.lin.boost.y;
        let after = start + dt * (m.lin.acceleration.y - 9.81);
        let h = Vec2::new(v.x + m.lin.boost.x, v.z + m.lin.boost.z).length();
        let cap = step_rise_speed(h);
        // The end speed (what `Locomotion` reports and the next tick starts from, were the ground
        // lost) is held to twice the cap.
        let mean = 0.5 * (start + after);
        let need = (2.0 * (mean - cap)).max(after - 2.0 * cap);
        if need > 0.0 {
            // Take it off the acceleration first, then the boost; never below zero. (Lowering the
            // acceleration's speed gain by `a` lowers the end speed by `a` and the mean by `a/2`;
            // the boost lowers both 1:1.)
            let acc = (m.lin.acceleration.y * dt).max(0.0).min(need);
            m.lin.acceleration.y -= acc / dt;
            let rest = (mean - 0.5 * acc - cap).max(after - acc - 2.0 * cap);
            if rest > 0.0 && m.lin.boost.y > 0.0 {
                m.lin.boost.y -= rest.min(m.lin.boost.y);
            }
        }
        // Stair anticipation: HL's CMC steps up before the capsule meets a riser. The ground disc
        // only finds a step about a tick before the capsule's rounded bottom reaches its nosing,
        // too late for the float spring to rise a 0.25 m riser at a jog, so the capsule caught the
        // nosing and popped (a ~0.1 m hitch every other step). Look [`STEP_LOOK`] ahead of the
        // capsule's front: a walkable tread up to [`MAX_STEP_HEIGHT`] above the feet makes the
        // step's mean rise at least the speed that reaches it as the front gets there (the stair
        // line), never above the cap. (Done on the motor: tnua's dampening impulse is applied in
        // the physics step, after `character_sweep`, and cancelled any velocity set there.)
        if h > 0.5 && v.y > -1.5 && !sweep_off() {
            let b = blockers(&spatial, &world, &sensors, e, layers);
            let radius = shape.shape().as_capsule().map_or(CAPSULE_RADIUS, |c| c.radius);
            let hdir = Vec3::new(v.x + m.lin.boost.x, 0.0, v.z + m.lin.boost.z) / h;
            if let Some(dh) = b.tread_ahead(pos.0, hdir, radius + STEP_LOOK) {
                let want = (dh * h / STEP_LOOK).min(cap);
                let start = v.y + m.lin.boost.y;
                let mean = start + 0.5 * dt * (m.lin.acceleration.y - 9.81);
                if mean < want {
                    m.lin.boost.y += want - mean;
                }
            }
        }
    }
}

type SweepQuery<'a> = (
    Entity,
    &'a Collider,
    &'a Position,
    &'a Rotation,
    &'a mut LinearVelocity,
    &'a PlayerInput,
    Option<&'a crate::flight::Flight>,
    Option<&'a CollisionLayers>,
    &'a mut Stuck,
    &'a mut StuckProbe,
    &'a Seated,
);

/// Every collider that isn't a character (world, door blockers, other bodies), with its layers
/// (HL's invisible player blockers count only for their own world's characters).
type WorldCols<'w, 's> = Query<'w, 's, (&'static Position, &'static Rotation, &'static Collider, Option<&'static CollisionLayers>), Without<Character>>;

/// What a walking character's capsule collides with: the world (not other characters, not
/// sensors, not the windowed client's own colliders), within its collision layers.
struct Blockers<'w, 's, 'a> {
    spatial: &'a SpatialQuery<'w, 's>,
    world: &'a WorldCols<'w, 's>,
    sensors: &'a Query<'w, 's, (), With<Sensor>>,
    filter: SpatialQueryFilter,
    /// The walker's own memberships: an invisible blocker (`colliders::BLOCKER_LAYER`) counts
    /// only when its filter takes them (avian's pair rule; a query mask tests memberships only).
    me: LayerMask,
}

fn blockers<'w, 's, 'a>(
    spatial: &'a SpatialQuery<'w, 's>,
    world: &'a WorldCols<'w, 's>,
    sensors: &'a Query<'w, 's, (), With<Sensor>>,
    me: Entity,
    layers: Option<&CollisionLayers>,
) -> Blockers<'w, 's, 'a> {
    let mask = layers.map_or(LayerMask::ALL, |l| l.filters) & WORLD_MASK;
    let members = layers.copied().unwrap_or_default().memberships;
    Blockers { spatial, world, sensors, filter: SpatialQueryFilter::from_mask(mask).with_excluded_entities([me]), me: members }
}

impl Blockers<'_, '_, '_> {
    fn counts(&self, e: Entity) -> bool {
        !self.sensors.contains(e)
            && self.world.get(e).is_ok_and(|(.., l)| l.is_none_or(|l| l.memberships.0 & BLOCKER_LAYER == 0 || l.filters & self.me != LayerMask::NONE))
    }

    /// First hit of `probe` (the capsule shrunk by [`WALK_SKIN`], see [`skin_probe`]) moved from
    /// `from` along `v` for one tick (+ two skins). The shrunk probe doesn't overlap what the
    /// body merely touches, so the cast sees every face around it (a full-size cast that starts
    /// in contact skipped the whole touched trimesh, incl. the column right ahead); a real
    /// overlap comes back at distance 0 with its normal.
    fn cast(&self, probe: &Collider, from: Vec3, rot: Quat, v: Vec3) -> Option<ShapeHitData> {
        let speed = v.length();
        let dir = Dir3::new(v).ok()?;
        let cfg = ShapeCastConfig { max_distance: speed / TICK_HZ as f32 + 2.0 * WALK_SKIN, ignore_origin_penetration: false, ..default() };
        self.spatial.cast_shape_predicate(probe, from, rot, dir, &cfg, &self.filter, &|e| self.counts(e))
    }

    /// Height above the feet of a walkable tread `ahead` m in front of a grounded body at `at`
    /// along `dir` (horizontal, unit), if it is a step up of 3 cm .. [`MAX_STEP_HEIGHT`].
    fn tread_ahead(&self, at: Vec3, dir: Vec3, ahead: f32) -> Option<f32> {
        let pred = |e| self.counts(e);
        // Grounded: some floor within a step below the feet (an anticipated rise lifts the feet
        // off the lower tread before the sensor reaches the next one).
        self.spatial.cast_ray_predicate(at, Dir3::NEG_Y, FLOAT_HEIGHT + MAX_STEP_HEIGHT, true, &self.filter, &pred)?;
        let top = MAX_STEP_HEIGHT + 0.05;
        let p = at + dir * ahead;
        let start = Vec3::new(p.x, at.y - FLOAT_HEIGHT + top, p.z);
        let hit = self.spatial.cast_ray_predicate(start, Dir3::NEG_Y, top - 0.03, true, &self.filter, &pred)?;
        let dh = top - hit.distance;
        (hit.distance > 0.0 && dh <= MAX_STEP_HEIGHT && hit.normal.y >= WALKABLE_NORMAL_Y).then_some(dh)
    }

    /// The deepest penetration of `shape` at `at`: (push direction out of it, depth).
    fn deepest(&self, shape: &Collider, at: Vec3, rot: Quat) -> Option<(Vec3, f32)> {
        let mut best: Option<(Vec3, f32)> = None;
        self.spatial.shape_intersections_callback(shape, at, rot, &self.filter, |e| {
            if !self.counts(e) {
                return true;
            }
            let Ok((p, r, c, _)) = self.world.get(e) else { return true };
            if let Ok(Some(ct)) = avian3d::collision::collider::contact_query::contact(shape, at, rot, c, p.0, r.0, 0.0) {
                // normal1 is ours (local), pointing at the other shape: push the opposite way.
                let push = -(rot * ct.local_normal1);
                if ct.penetration > MAX_DEPENETRATION {
                    static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                        warn!("movement: ignoring a {:.1} m deep contact with {e} at ({:.1}, {:.1}, {:.1}) (> {MAX_DEPENETRATION} m: not a real overlap)", ct.penetration, at.x, at.y, at.z);
                    }
                    return true;
                }
                if ct.penetration > 0.0 && push.is_finite() && best.is_none_or(|b| ct.penetration > b.1) {
                    best = Some((push, ct.penetration));
                }
            }
            true
        });
        best
    }

    /// Moves `shape` out of everything it overlaps (deepest first, a few passes). The shift.
    fn depenetrate(&self, shape: &Collider, at: Vec3, rot: Quat) -> Vec3 {
        let mut p = at;
        for _ in 0..4 {
            let Some((n, d)) = self.deepest(shape, p, rot) else { break };
            if d < 0.005 {
                break;
            }
            p += n * (d + WALK_SKIN);
        }
        p - at
    }

    fn free(&self, shape: &Collider, at: Vec3, rot: Quat) -> bool {
        let mut free = true;
        self.spatial.shape_intersections_callback(shape, at, rot, &self.filter, |e| {
            if self.counts(e) {
                free = false;
            }
            free
        });
        free
    }

    /// The nearest free capsule position around `at` that stands on something and is reachable
    /// by a straight sweep (never through a wall). Candidates in a fixed order: deterministic.
    fn nearest_free(&self, shape: &Collider, at: Vec3, rot: Quat) -> Option<Vec3> {
        for r in UNSTICK_RADII {
            for lift in UNSTICK_LIFTS {
                for k in 0..UNSTICK_DIRS {
                    let a = k as f32 * std::f32::consts::TAU / UNSTICK_DIRS as f32;
                    let c = at + Vec3::new(a.cos() * r, lift, a.sin() * r);
                    if !self.free(shape, c, rot) {
                        continue;
                    }
                    let ground = self.spatial.cast_ray_predicate(c, Dir3::NEG_Y, FLOAT_HEIGHT + 0.6, true, &self.filter, &|e| self.counts(e));
                    if ground.is_none() {
                        continue;
                    }
                    let d = c - at;
                    let reach = Dir3::new(d).ok().map(|dir| {
                        let cfg = ShapeCastConfig { max_distance: d.length(), ignore_origin_penetration: true, ..default() };
                        self.spatial.cast_shape_predicate(shape, at, rot, dir, &cfg, &self.filter, &|e| self.counts(e))
                    });
                    if reach.flatten().is_none() {
                        return Some(c);
                    }
                }
            }
        }
        None
    }
}

/// The body's capsule shrunk by [`WALK_SKIN`] (other shapes as they are), for the sweep casts.
fn skin_probe(shape: &Collider) -> Collider {
    match shape.shape().as_capsule() {
        Some(c) => Collider::capsule_endpoints((c.radius - WALK_SKIN).max(0.01), c.segment.a, c.segment.b),
        None => shape.clone(),
    }
}

/// Clips a walking character's horizontal velocity against what its capsule would hit this tick
/// (HL's sweep-and-slide), lifts it along walkable slopes / step edges it runs into, resolves deep
/// penetrations, and frees a body stuck for [`STUCK_TICKS`].
fn character_sweep(
    spatial: SpatialQuery,
    world: WorldCols,
    sensors: Query<(), With<Sensor>>,
    mut q: Query<SweepQuery, With<Character>>,
) {
    if sweep_off() {
        return;
    }
    for (e, shape, pos, rot, mut vel, input, flight, layers, mut stuck, mut probe, seated) in &mut q {
        if !walking(flight) {
            if stuck.ticks != 0 {
                stuck.ticks = 0;
            }
            *probe = StuckProbe { want: 0.0, from: pos.0, shift: Vec3::ZERO };
            continue;
        }
        let b = blockers(&spatial, &world, &sensors, e, layers);
        let (p0, r) = (pos.0, rot.0);
        let mut v = vel.0;
        // Penetration: a deep one now, or whatever holds a body that has been stuck.
        let mut shift = Vec3::ZERO;
        let stuck_now = stuck.ticks >= STUCK_TICKS;
        // (A seated NPC's body is placed into its seat by the AI: leave it there.)
        if !seated.0 && (stuck_now || b.deepest(shape, p0, r).is_some_and(|(_, d)| d > DEEP_PENETRATION)) {
            shift = b.depenetrate(shape, p0, r);
            if stuck_now && shift.length() < 0.05
                && let Some(c) = b.nearest_free(shape, p0, r)
            {
                shift = c - p0;
            }
            if shift != Vec3::ZERO {
                // Lose the velocity that drove it in.
                if let Ok(n) = Dir3::new(shift) {
                    let into = v.dot(*n);
                    if into < 0.0 {
                        v -= *n * into;
                    }
                }
                if stuck_now {
                    info!("movement: freed stuck body {e} at ({:.2}, {:.2}, {:.2}) by ({:.2}, {:.2}, {:.2})", p0.x, p0.y, p0.z, shift.x, shift.y, shift.z);
                }
            }
            if stuck_now {
                stuck.ticks = 0;
            }
        }
        let from = p0 + shift;
        let skin = skin_probe(shape);
        // Sweep-and-slide of the horizontal walk velocity. A plane the capsule only grazes (it
        // slides along a wall it touches) or a walkable slope doesn't stop the scan: the cast
        // origin steps off it by the skin and looks again, or the first hit would hide the
        // obstacle right behind it (a column met while sliding along a wall).
        let mut h = Vec3::new(v.x, 0.0, v.z);
        let mut walls: Vec<Vec3> = Vec::with_capacity(2);
        let mut o = from;
        for _ in 0..5 {
            let speed = h.length();
            if speed < 1e-3 {
                break;
            }
            let Some(hit) = b.cast(&skin, o, r, h) else { break };
            let n = hit.normal1.normalize_or_zero();
            if n == Vec3::ZERO {
                break;
            }
            // Where on the body it touches: HL steps onto what touches at most `MaxStepHeight`
            // above the feet and treats anything higher as a wall, whatever its normal (an edge
            // met by the capsule's rounded bottom has an up-facing normal; left to the solver,
            // that contact fired the body up at the 10 m/s cap: the bridgehouse / rock bounces).
            let low = hit.point1.y - (from.y - FLOAT_HEIGHT) <= MAX_STEP_HEIGHT + 0.02;
            if low && n.y >= WALKABLE_NORMAL_Y {
                // A walkable slope: follow its surface (up), as HL's floor move does.
                let along = h - n * h.dot(n);
                if along.y > v.y {
                    v.y = along.y.min(speed);
                }
                o += n * WALK_SKIN;
                continue;
            }
            if low && n.y > 0.05 {
                // A step edge: rise at the step speed while the walk waits at the edge (the
                // ground sensor is over the step by now, so the float spring lands it on top).
                v.y = v.y.max(step_rise_speed(speed));
            }
            let nh = Vec3::new(n.x, 0.0, n.z).normalize_or_zero();
            if nh == Vec3::ZERO {
                o += n * WALK_SKIN;
                continue;
            }
            let into = -h.dot(nh);
            if into <= 1e-3 * speed {
                o += nh * WALK_SKIN;
                continue;
            }
            // Approach up to the skin this tick, no further.
            // (The probe is a skin smaller: the body touches at `distance - skin`.)
            let free = ((hit.distance - 2.0 * WALK_SKIN).max(0.0) * TICK_HZ as f32) * (into / speed);
            h += nh * (into - free.min(into));
            walls.push(nh);
            // Two walls (a corner or a wedge): stop if the slide along the second goes into the first.
            if walls.len() >= 2 && h.dot(walls[walls.len() - 2]) < -1e-4 {
                h = Vec3::ZERO;
                break;
            }
        }
        v.x = h.x;
        v.z = h.z;
        if debug_on() {
            let pen = b.deepest(shape, from, r);
            let hit = b.cast(&skin, from, r, Vec3::new(vel.x, 0.0, vel.z));
            eprintln!(
                "sweep {e}: p ({:.2},{:.2},{:.2}) v_in ({:.2},{:.2},{:.2}) v_out ({:.2},{:.2},{:.2}) pen {:?} hit {:?}",
                from.x, from.y, from.z, vel.x, vel.y, vel.z, v.x, v.y, v.z,
                pen.map(|(n, d)| (n, d)),
                hit.map(|h| (h.distance, h.normal1, h.point1.y - (from.y - FLOAT_HEIGHT)))
            );
        }
        if v != vel.0 {
            vel.0 = v;
        }
        // Wanted horizontal speed: input motion only (an idle body pushed around isn't stuck).
        *probe = StuckProbe { want: if input.world_move().length_squared() > 0.01 { h.length() } else { 0.0 }, from, shift };
    }
}

/// Applies [`character_sweep`]'s position change (a separate system: the sweep reads every
/// collider's `Position` through `SpatialQuery`).
fn apply_unstick(mut q: Query<(&mut Position, &mut StuckProbe), With<Character>>) {
    for (mut pos, mut probe) in &mut q {
        if probe.shift != Vec3::ZERO {
            pos.0 += probe.shift;
            probe.shift = Vec3::ZERO;
        }
    }
}

/// After the step: walking that asked for motion but barely moved counts toward [`STUCK_TICKS`].
/// A head-on wall doesn't count (the sweep already took that motion away, `want` ≈ 0).
fn track_stuck(mut q: Query<(&Position, &mut Stuck, &StuckProbe, Option<&crate::flight::Flight>), With<Character>>) {
    for (pos, mut stuck, probe, flight) in &mut q {
        let moved = Vec2::new(pos.0.x - probe.from.x, pos.0.z - probe.from.z).length();
        let blocked = walking(flight) && probe.want > 0.5 && moved < 0.2 * probe.want / TICK_HZ as f32;
        let ticks = if blocked { stuck.ticks.saturating_add(1) } else { 0 };
        if stuck.ticks != ticks {
            stuck.ticks = ticks;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Startup-conflict rule: `edge_floor` initialises in a World with physics.
    #[test]
    fn edge_floor_initialises() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.update();
        app.world_mut().run_system_once(edge_floor).expect("edge_floor params valid");
    }

    /// Collision dungeon-1: an edge hit is re-read as the floor level with it; a real slope or
    /// wall (no walkable surface at that height) keeps its steep normal.
    #[test]
    fn edge_floor_takes_the_step_top() {
        let up = Vec3::Y;
        let side = Vec3::new(-1.0, 0.05, 0.0).normalize();
        // The disc's rim rests on the step's corner (0.84 m down): the rim rays hit the step top
        // there, the centre the lower floor 0.2 m further down.
        assert_eq!(edge_floor_normal(0.84, &[(1.05, up), (0.84, up), (0.845, up), (0.9, side)]), Some(up));
        // A 60° slope: everything at that height is steep.
        let slope = Vec3::new(-0.87, 0.5, 0.0);
        assert_eq!(edge_floor_normal(0.84, &[(0.84, slope), (0.80, slope)]), None);
        // A wall in front with the floor well below the hit: not the floor the disc rests on.
        assert_eq!(edge_floor_normal(0.6, &[(1.05, up), (1.05, up)]), None);
    }

    /// Startup-conflict rule: the rc94 systems (`refresh_config`, the widened `drive_characters`,
    /// `limit_motors`) initialise in a World with physics and the movement plugin.
    #[test]
    fn hl_model_systems_initialise() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default(), MovementPlugin));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.update();
        app.world_mut().run_system_once(refresh_config).expect("refresh_config params valid");
        app.world_mut().run_system_once(drive_characters).expect("drive_characters params valid");
        app.world_mut().run_system_once(limit_motors).expect("limit_motors params valid");
    }

    #[test]
    fn curve_at_interpolates_and_clamps() {
        let k = [0.0, 100.0, 150.0, 700.0];
        assert_eq!(curve_at(&k, -5.0), 100.0);
        assert_eq!(curve_at(&k, 75.0), 400.0);
        assert_eq!(curve_at(&k, 200.0), 700.0);
        assert_eq!(curve_at(&[], 1.0), 0.0);
    }

    fn hl() -> HlGround {
        HlGround {
            start_accel: 9.6,
            walk_accel: 2.3,
            brake: 14.0,
            turn: vec![0.0, 100.0, 150.0, 700.0],
            sprint_turn: vec![0.0, 85.0, 13.4, 107.2, 74.1, 289.6, 131.2, 360.4, 180.2, 370.4],
            strafe_turn: vec![0.0, 600.0, 150.0, 950.0],
            min_scale: 0.55,
            pivot: 135f32.to_radians(),
        }
    }

    /// Runs the pure model as if tnua followed it exactly: (seconds, final velocity, final yaw).
    fn integrate(m: &HlGround, mut yaw: f32, mut v: Vec3, dir: Vec3, speed: f32, secs: f32, mut until: impl FnMut(f32, Vec3) -> bool) -> (f32, Vec3, f32) {
        let dt = 1.0 / TICK_HZ as f32;
        let mut ramp = v.length();
        for i in 0..(secs * TICK_HZ as f32) as usize {
            let (nv, face, r) = m.step(yaw, v, ramp, dir, speed, false, false, None);
            v = nv;
            ramp = r;
            if let Some(f) = face {
                yaw = f;
            }
            if until(yaw, v) {
                return ((i + 1) as f32 * dt, v, yaw);
            }
        }
        (f32::INFINITY, v, yaw)
    }

    /// HL's start (`Hu_BM_LF_Jog_Start_Fwd_anm`: 4.5 m/s ~0.47 s in) and stop (`InterpToStop`
    /// 0.32 s) on the pure model.
    #[test]
    fn hl_start_and_stop_follow_the_clips() {
        let m = hl();
        let (t, v, _) = integrate(&m, 0.0, Vec3::ZERO, Vec3::NEG_Z, JOG_SPEED, 2.0, |_, v| v.length() >= JOG_SPEED - 1e-3);
        assert!((0.42..=0.52).contains(&t), "jog reached in {t} s");
        assert!(v.z < 0.0, "moves forward");
        let (t, _, _) = integrate(&m, 0.0, Vec3::NEG_Z * JOG_SPEED, Vec3::ZERO, JOG_SPEED, 2.0, |_, v| v.length() < 1e-3);
        assert!((0.3..=0.35).contains(&t), "stopped in {t} s");
    }

    /// The facing turns at HL's turn-assist rates (slower at speed), the move follows it, and a
    /// reversal brakes before running the other way.
    #[test]
    fn hl_turns_follow_the_turn_assist_curve() {
        let m = hl();
        let jog = Vec3::NEG_Z * JOG_SPEED;
        let right = Vec3::X;
        let (t, v, _) = integrate(&m, 0.0, jog, right, JOG_SPEED, 3.0, |y, _| wrap_angle(y + std::f32::consts::FRAC_PI_2).abs() < 5f32.to_radians());
        assert!((0.45..=0.8).contains(&t), "90° at a jog in {t} s");
        assert!(v.x > 3.0 && v.z.abs() < 1.5, "moving along the new facing: {v}");
        // Reversal: speed drops near zero before it builds the other way.
        let back = Vec3::Z;
        let mut min = f32::MAX;
        let (t, _, _) = integrate(&m, 0.0, jog, back, JOG_SPEED, 3.0, |_, v| {
            min = min.min(v.length());
            v.z > 0.9 * JOG_SPEED
        });
        assert!(min < 1.5, "a reversal pivots (slowest {min})");
        assert!((0.6..=1.6).contains(&t), "running back in {t} s");
    }

    /// Strafing (aiming / Protego): the body faces the camera, the move follows the stick.
    #[test]
    fn hl_strafe_faces_the_camera() {
        let m = hl();
        let (v, face, _) = m.step(0.0, Vec3::ZERO, 0.0, Vec3::X, JOG_SPEED, false, false, Some(0.5));
        assert!(face.unwrap() > 0.0 && face.unwrap() <= 0.5);
        assert!(v.x > 0.0 && v.z.abs() < 1e-4);
    }

    #[test]
    fn world_move_follows_yaw() {
        let fwd = PlayerInput { move_dir: Vec2::Y, ..default() };
        assert!(fwd.world_move().abs_diff_eq(Vec3::NEG_Z, 1e-5));
        let left = PlayerInput { move_dir: Vec2::Y, yaw: std::f32::consts::FRAC_PI_2, ..default() };
        assert!(left.world_move().abs_diff_eq(Vec3::NEG_X, 1e-5));
        let right = PlayerInput { move_dir: Vec2::X, ..default() };
        assert!(right.world_move().abs_diff_eq(Vec3::X, 1e-5));
        let bad = PlayerInput { move_dir: Vec2::new(f32::NAN, 3.0), yaw: f32::INFINITY, ..default() };
        assert_eq!(bad.world_move(), Vec3::ZERO);
    }
}
