//! HL traversal: the auto step-up, the jump climb (low / high) and the vault (rc95 locomotion; data
//! tabulated in the scratch note `rc95/traversal/README.md`). Players only, deterministic, run in the
//! same fixed tick on the server and the predicting client, so a climb never rubber-bands.
//!
//! HL's thresholds are `DA_BipedPlayer_TraversalSettings` (`MinLedgeHeight` 35, `BlockingWallStoppingDistance`
//! 50, `MaxBlockingWallAngle` 20°, `MaxAutoTraverseHeightOnGround` 75, `MaxJumpUpOrVaultHeight` 170,
//! `MaxLandingLedgeWaistHeight` 110, `CapsuleSizeCheckRadius` 30 / `HalfHeight` 60 cm) and
//! `BP_Biped_Player.MAX_HEIGHT_FOR_CLIMB` 125 cm; the body follows the root motion of HL's clips
//! (`Hu_Climb__5m_LF_Jog_anm`, `Hu_Climb_1m_LF_anm`, `Hu_Climb_3m_LF_anm`, `Hu_Vault_1m_LF_anm`), scaled to the
//! ledge height. While one runs the character is in [`MoveMode::Mantle`]: gravity off, tnua's motor
//! zeroed (as for every `Flight::flying` mode), this module writes the velocity and the facing.
//!
//! A traversal starts only when the body's capsule is free along its whole curve (no passing
//! through doors, partitions or ceilings, no ending inside anything); the step-up starts at the last
//! tick it still fits, as HL's clip carries the run into the obstacle, and a blocked one falls back
//! to the climb ([`candidates`]). A ledge must rise from the floor right in front of it (a flight of
//! stairs is the float spring's).
//!
//! The vault is HL's `ABL_JumpVault`: the jump (or a jump / fall already in the air,
//! `JumpFallTraversalSettings`) with a thin waist-high obstacle within the 2 m sweep starts it at once,
//! and the clip's root is warped onto the obstacle over its first 0.433 s (`ablMotionAdjustTask_0`,
//! at most `JumpVaultSnappingSettings` 75 cm), so the press need not land on one exact tick. Heights
//! are measured from the floor under the body, also in the air (a 1 m wall stays a 1 m wall at the
//! top of a jump). Nothing new is replicated: the warp is the existing `Flight::forward`.
//!
//! Off by default: `movement.traversal`.

#![allow(clippy::type_complexity)]

use avian3d::prelude::*;
use bevy::prelude::*;
use bevy_tnua::{TnuaUserControlsSystems, prelude::TnuaController};

use crate::flight::{Flight, FlightSystems, MoveMode, MovePhase};
use crate::movement::{CAPSULE_RADIUS, COLLIDER_HEIGHT, Character, CharacterScheme, FLOAT_HEIGHT, GaitSpeeds, MAX_STEP_HEIGHT, PlayerInput, TICK_HZ, WALKABLE_NORMAL_Y};

const DT: f32 = 1.0 / TICK_HZ as f32;

pub mod tuning {
    crate::tunables! {
        prefix = "movement";
        /// HL's traversal: the auto step-up onto 0.45–0.75 m ledges, the jump climb up to 1.70 m and the
        /// vault over thin obstacles up to 1.10 m (`DA_BipedPlayer_TraversalSettings`, HL's climb / vault
        /// clips). Off: ledges above the 0.45 m step stay walls (rc94).
        #[prop(scope = Predicted, reload = Restart)]
        pub static TRAVERSAL: bool = false;
    }
}

/// `MaxStepHeight` (the float spring's own step): traversal starts above it.
pub const MIN_TRAVERSE: f32 = MAX_STEP_HEIGHT;
/// `MetricsSettings.MaxAutoTraverseHeightOnGround` 75 cm: the step-up needs no jump up to here.
pub const MAX_AUTO: f32 = 0.75;
/// `BP_Biped_Player.MAX_HEIGHT_FOR_CLIMB` 125 cm: the low climb up to here, the high one above.
pub const MAX_LOW_CLIMB: f32 = 1.25;
/// `MetricsSettings.MaxJumpUpOrVaultHeight` 170 cm.
pub const MAX_CLIMB: f32 = 1.70;
/// `MetricsSettings.MaxLandingLedgeWaistHeight` 110 cm: a vault clears waist-high obstacles at most.
pub const MAX_VAULT: f32 = 1.10;
/// `GroundTraversalSettings.BlockingWallStoppingDistance` 50 cm past the capsule.
pub const PROBE_REACH: f32 = 0.50;
/// `GroundTraversalSettings.MaxBlockingWallAngle` 20°: the wall faces the move within this.
pub const MAX_WALL_ANGLE_DEG: f32 = 20.0;
/// `CapsuleSizeCheckRadius` 30 / `CapsuleSizeCheckHalfHeight` 60 cm: what must fit on the top.
pub const FIT_RADIUS: f32 = 0.30;
pub const FIT_HALF_HEIGHT: f32 = 0.60;
/// A vault's obstacle is at most this deep (the top drops away behind it).
pub const VAULT_MAX_DEPTH: f32 = 1.0;
/// A guard wall over a drop is no traversal: past a thin top the floor must be at most this far
/// below the feet (`MetricsSettings.MaxLandingLedgeHangHeight` 200 cm). The castle's parapets
/// (the Viaduct terrace's 1.37 m `SM_HW_VC_OuterWallRoundedCorner_BumpOut`) stand over drops of
/// many metres.
pub const MAX_FAR_DROP: f32 = 2.0;
/// Tops that end within this far past the face (m, tenths) are guard walls for [`MAX_FAR_DROP`] too:
/// a thick battlement over a drop is no more a climb than a thin parapet (the rc95 safety sweep).
pub const PARAPET_STEPS: u32 = 20;
/// A vault needs a run-up (`ABL_JumpVault` is a jog / sprint ability).
pub const VAULT_MIN_SPEED: f32 = 2.0;
/// `ABL_JumpVault.ablMotionAdjustTask_0` ends at 0.433 s: the warp onto the obstacle is done by then.
pub const VAULT_ADJUST_SECS: f32 = 0.433;
/// The vault's body is clear of a waist-high top from ~0.30 to ~0.76 s; its middle crosses the
/// obstacle's middle (unwarped, 2.35 m x 0.53 = 1.25 m from the start).
pub const VAULT_CROSS_SECS: f32 = 0.53;
/// The warp's reach: `JumpVaultSnappingSettings.MaxHorizontalDistanceNoInput` 75 cm forward; back at
/// most 0.6 m (more would run the clip backwards: the clip's 2.35 m/s against the warp's peak rate).
pub const VAULT_WARP_FWD: f32 = 0.75;
pub const VAULT_WARP_BACK: f32 = 0.6;
/// Forward distances after the rise (the capsule clears the edge: radius + half a step).
pub const CLIMB_FORWARD: f32 = 0.75;
/// `Hu_Vault_1m_LF_anm`: 2.35 m forward over its active 1.0 s, apex 0.25 m over the obstacle's top.
pub const VAULT_FORWARD: f32 = 2.35;
pub const VAULT_APEX_OVER: f32 = 0.25;
/// The step-up keeps at least this forward speed (m/s) while it rises.
pub const STEP_MIN_SPEED: f32 = 1.5;
/// A climb starts with the face at most this far from the body's centre (HL's stopping distance
/// past the capsule); its first 0.3 s close the gap to [`CLIMB_SKIN`] off the wall.
pub const CLIMB_REACH: f32 = CAPSULE_RADIUS + PROBE_REACH;
pub const CLIMB_SKIN: f32 = 0.03;
/// The moving traversals (step-up, vault) carry the run into the obstacle, so they start further
/// out: the forward probe reaches [`CLIMB_REACH`] plus this many seconds of the current speed
/// (`JumpFallTraversalSettings.SweepDistance` 200 cm caps it).
pub const LOOKAHEAD_SECS: f32 = 0.25;
pub const MAX_REACH: f32 = 2.0;
/// In the air, heights count from the floor at most this far under the feet (else from the feet).
pub const AIR_FLOOR_REACH: f32 = 3.0;
/// Feet this far over the floor count as in the air (a stair tread under a body standing on the
/// nose above is 0.18 m).
pub const AIR_LIFT: f32 = 0.2;
/// The body's capsule is swept along the whole curve before a traversal starts, this much slimmer
/// than the body (so the floor it stands on and the wall it touches don't count).
pub const PATH_SKIN: f32 = 0.03;

/// Which traversal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    StepUp,
    Climb,
    ClimbHigh,
    Vault,
}

impl Kind {
    pub fn phase(self) -> MovePhase {
        match self {
            Kind::StepUp => MovePhase::StepUp,
            Kind::Climb => MovePhase::Climb,
            Kind::ClimbHigh => MovePhase::ClimbHigh,
            Kind::Vault => MovePhase::Vault,
        }
    }
    pub fn of(p: MovePhase) -> Option<Kind> {
        match p {
            MovePhase::StepUp => Some(Kind::StepUp),
            MovePhase::Climb => Some(Kind::Climb),
            MovePhase::ClimbHigh => Some(Kind::ClimbHigh),
            MovePhase::Vault => Some(Kind::Vault),
            _ => None,
        }
    }
    /// Active length (ticks) from the clips: the jog step-up's rise 0.4 s, `Climb_1m` 1.4 s,
    /// `Climb_3m` 1.5 s (its 1.2 s rise + the step forward), the vault 1.0 s.
    pub fn ticks(self) -> u16 {
        match self {
            Kind::StepUp => 24,
            Kind::Climb => 84,
            Kind::ClimbHigh => 90,
            Kind::Vault => 60,
        }
    }
}

/// What the probes saw ahead of a body (pure input to [`classify`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ledge {
    /// Top above the floor under the body (m; in the air too).
    pub h: f32,
    /// The top drops away within [`VAULT_MAX_DEPTH`] behind the front face.
    pub thin: bool,
    /// The fit capsule is free on the top.
    pub fits: bool,
    /// The far side of a top that ends within 2 m ([`PARAPET_STEPS`]): the floor beyond it below the
    /// feet (m; `f32::INFINITY` = none within [`MAX_FAR_DROP`]). 0 for a deeper top.
    pub drop: f32,
    /// A thin top's depth along the move (m, 0.1 m steps); 0 for a deep top.
    pub depth: f32,
}

/// Over a thin top the body may only go where it can come back the same way: the far floor at most
/// [`MAX_CLIMB`] (`MaxJumpUpOrVaultHeight`) under the top, `h` over the feet plus `drop` under them. The rc95
/// safety sweep's reachability found the rest lead onto cliff shelves and sunken yards with no way out
/// (boathouse stairway, central tower, astronomy tower: 1.8-3.2 m down past a balustrade).
pub fn reversible(h: f32, drop: f32) -> bool {
    h + drop <= MAX_CLIMB
}

/// HL's choice (pure): `jump` held (or a jump in progress), `grounded`, horizontal `speed` (m/s).
pub fn classify(l: Ledge, jump: bool, grounded: bool, speed: f32) -> Option<Kind> {
    if l.h <= MIN_TRAVERSE || l.h > MAX_CLIMB || l.drop > MAX_FAR_DROP || (l.thin && !reversible(l.h, l.drop)) {
        return None;
    }
    if jump && l.thin && l.h <= MAX_VAULT && speed >= VAULT_MIN_SPEED {
        // A vault lands beyond the obstacle: the top need not hold the capsule.
        return Some(Kind::Vault);
    }
    if !l.fits {
        return None;
    }
    if l.h <= MAX_AUTO && (grounded || jump) {
        return Some(Kind::StepUp);
    }
    if !jump {
        return None;
    }
    Some(climb_of(l.h))
}

fn climb_of(h: f32) -> Kind {
    if h <= MAX_LOW_CLIMB { Kind::Climb } else { Kind::ClimbHigh }
}

/// [`classify`], then what to fall back to when its curve doesn't fit the space (pure): a vault
/// whose path is blocked climbs instead (when the top holds the capsule), and a step-up that
/// can't rise in time (the body already against the face) is HL's auto traversal climb
/// (`MaxAutoTraverseHeightOnGround`: no jump needed up to 0.75 m).
pub fn candidates(l: Ledge, jump: bool, grounded: bool, speed: f32) -> [Option<Kind>; 2] {
    let first = classify(l, jump, grounded, speed);
    let then = match first {
        Some(Kind::Vault) if l.fits => Some(climb_of(l.h)),
        Some(Kind::StepUp) => Some(Kind::Climb),
        _ => None,
    };
    [first, then]
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// The body's offset (up, forward) `t` s into a traversal of `kind` over a ledge `h` high, moving `d`
/// forward (pure; the shapes are HL's clips' root curves, scaled to `h` / `d`). A climb's `d` is
/// its approach to the wall (everything past [`CLIMB_FORWARD`], before the rise, as the clips'
/// hands reach for the ledge) plus the [`CLIMB_FORWARD`] step onto the top after the rise.
pub fn offset(kind: Kind, h: f32, d: f32, t: f32) -> (f32, f32) {
    offset_to(kind, h, d, 0.0, t)
}

/// [`offset`] for a vault that ends `low` m from where it began (<= 0: one begun in the air comes
/// down to the floor it took off from, instead of dropping the rest onto the float spring).
pub fn offset_to(kind: Kind, h: f32, d: f32, low: f32, t: f32) -> (f32, f32) {
    let approach = (d - CLIMB_FORWARD).max(0.0);
    match kind {
        // `Hu_Climb__5m_LF_Jog_anm`: 0.30 of 0.50 m by 0.2 s, all by 0.4 s; forward throughout.
        Kind::StepUp => (h * smooth(t / 0.4), d * (t / 0.4).clamp(0.0, 1.0)),
        // `Hu_Climb_1m_LF_anm`: to the wall by 0.3 s, the rise 0.3 → 0.8 s, then the step forward to 1.4 s.
        Kind::Climb => (h * smooth((t - 0.3) / 0.5), approach * smooth(t / 0.3) + (d - approach) * smooth((t - 0.8) / 0.6)),
        // `Hu_Climb_3m_LF_anm`: to the wall by 0.35 s, the rise 0.35 → 1.2 s, then forward to 1.5 s.
        Kind::ClimbHigh => (h * smooth((t - 0.35) / 0.85), approach * smooth(t / 0.35) + (d - approach) * smooth((t - 1.2) / 0.3)),
        // `Hu_Vault_1m_LF_anm`: up to h + 0.25 by 0.55 s, back down to the start height by 1.0 s;
        // forward nearly linear (2.35 m in 1.0 s), plus the motion adjust's warp `d` - 2.35 m eased in
        // over the first 0.433 s (HL's HermiteCubic).
        Kind::Vault => {
            let apex = h.max(0.0) + VAULT_APEX_OVER;
            let up = if t < 0.55 { apex * smooth(t / 0.55) } else { low + (apex - low) * (1.0 - smooth((t - 0.55) / 0.45)) };
            (up, VAULT_FORWARD * t.clamp(0.0, 1.0) + (d - VAULT_FORWARD) * smooth(t / VAULT_ADJUST_SECS))
        }
    }
}

/// The velocity (up, forward) that moves along [`offset`] over the tick starting at `t`.
pub fn velocity(kind: Kind, h: f32, d: f32, t: f32) -> (f32, f32) {
    velocity_to(kind, h, d, 0.0, t)
}

/// [`velocity`] along [`offset_to`].
pub fn velocity_to(kind: Kind, h: f32, d: f32, low: f32, t: f32) -> (f32, f32) {
    let (a, b) = (offset_to(kind, h, d, low, t), offset_to(kind, h, d, low, t + DT));
    ((b.0 - a.0) / DT, (b.1 - a.1) / DT)
}

/// Server-AI characters ([`crate::net::Npc`] with the `net` feature; else nothing is tagged).
#[cfg(feature = "net")]
type NpcMarker = crate::net::Npc;
#[cfg(not(feature = "net"))]
#[derive(Component)]
struct NpcMarker;

pub struct TraversalPlugin;

impl Plugin for TraversalPlugin {
    fn build(&self, app: &mut App) {
        tuning::register();
        app.add_systems(FixedUpdate, (detect_traversal, drive_traversal).chain().after(FlightSystems).before(TnuaUserControlsSystems));
    }
}

/// Every collider a walker's probes may hit: not characters, not sensors, within its layers (HL's
/// invisible player blockers count only when their filter takes the walker, as the walk sweep's rule).
struct Probe<'w, 's, 'a> {
    spatial: &'a SpatialQuery<'w, 's>,
    world: &'a Solids<'w, 's>,
    filter: SpatialQueryFilter,
    me: LayerMask,
}

impl Probe<'_, '_, '_> {
    fn counts(&self, e: Entity) -> bool {
        self.world.get(e).is_ok_and(|l| l.is_none_or(|l| l.memberships.0 & crate::movement::BLOCKER_LAYER == 0 || l.filters & self.me != LayerMask::NONE))
    }
    fn ray(&self, from: Vec3, dir: Dir3, len: f32) -> Option<RayHitData> {
        self.spatial.cast_ray_predicate(from, dir, len, true, &self.filter, &|e| self.counts(e))
    }
    fn free(&self, shape: &Collider, at: Vec3) -> bool {
        let mut free = true;
        self.spatial.shape_intersections_callback(shape, at, Quat::IDENTITY, &self.filter, |e| {
            if self.counts(e) {
                free = false;
            }
            free
        });
        free
    }

    /// The ledge ahead of feet `feet` (on the floor: in the air, the floor under the body) along
    /// horizontal unit `fwd` within `reach` (centre to face), if a wall faces the move: the ledge
    /// and the face's distance.
    fn ledge(&self, feet: Vec3, fwd: Vec3, reach: f32) -> Option<(Ledge, f32)> {
        let dir = Dir3::new(fwd).ok()?;
        // The face: a ray just above the step height, out to `reach`.
        let wall = self.ray(feet + Vec3::Y * (MIN_TRAVERSE + 0.05), dir, reach)?;
        let n = wall.normal;
        if wall.distance < 0.01 || n.y.abs() > 0.3 || -n.dot(fwd) < MAX_WALL_ANGLE_DEG.to_radians().cos() {
            return None;
        }
        let face = feet + fwd * wall.distance;
        // The top: down from above the highest reach, 0.30 m past the face (a start inside a wall
        // taller than the reach comes back at 0: no ledge).
        let top_x = face + fwd * 0.30;
        let start = Vec3::new(top_x.x, feet.y + MAX_CLIMB + 0.10, top_x.z);
        let top = self.ray(start, Dir3::NEG_Y, MAX_CLIMB + 0.10 - MIN_TRAVERSE)?;
        if top.distance < 0.01 || top.normal.y < WALKABLE_NORMAL_Y {
            return None;
        }
        let top_y = start.y - top.distance;
        let h = top_y - feet.y;
        // A ledge rises from the floor right in front of it, not off a stair or a slope that has
        // already climbed most of the way (a flight's third riser is 0.54 m over the feet but only
        // 0.18 m over the tread before it): the float spring's job, not a traversal.
        let before = face - fwd * 0.05;
        let floor = self.ray(Vec3::new(before.x, top_y - 0.02, before.z), Dir3::NEG_Y, h + 0.5).map_or(feet.y, |r| top_y - 0.02 - r.distance);
        if top_y - floor <= MIN_TRAVERSE {
            return None;
        }
        // The top's far edge: the first gap along the move within 2 m ([`PARAPET_STEPS`]), scanned
        // without skipping (a single probe past a crenel lands on the next merlon). Thin: the edge is
        // within `VAULT_MAX_DEPTH`. A top that ends within 2 m is a guard wall for the far drop.
        let level = |p: Vec3| self.ray(Vec3::new(p.x, top_y + 0.3, p.z), Dir3::NEG_Y, 0.6).is_some();
        let edge = (1..=PARAPET_STEPS).find(|k| !level(face + fwd * (*k as f32 * 0.1))).map(|k| k as f32 * 0.1);
        let thin = edge.is_some_and(|e| e <= VAULT_MAX_DEPTH + 0.05);
        let depth = if thin { edge.unwrap_or(VAULT_MAX_DEPTH) - 0.05 } else { 0.0 };
        // (The deepest of three samples past the edge: an outer moulding a metre down catches one ray,
        // not a body stepping off.)
        let drop = edge.map_or(0.0, |e| [0.3, 0.6, 1.0].iter().map(|k| self.drop_at(face + fwd * (e + k), top_y + 0.3, feet.y)).fold(0.0, f32::max));
        let fit = Collider::capsule(FIT_RADIUS, FIT_HALF_HEIGHT * 2.0 - FIT_RADIUS * 2.0);
        let fits = self.free(&fit, Vec3::new(top_x.x, top_y + 0.05 + FIT_HALF_HEIGHT, top_x.z));
        Some((Ledge { h, thin, fits, drop, depth }, wall.distance))
    }

    /// How far the floor under `at` (cast from height `from`) is below `feet_y` (0 if above it;
    /// `f32::INFINITY` when none is within [`MAX_FAR_DROP`]).
    fn drop_at(&self, at: Vec3, from: f32, feet_y: f32) -> f32 {
        self.ray(Vec3::new(at.x, from, at.z), Dir3::NEG_Y, from - feet_y + MAX_FAR_DROP + 0.01).map_or(f32::INFINITY, |r| (feet_y - (from - r.distance)).max(0.0))
    }

    /// The body's capsule (slimmed by [`PATH_SKIN`]) is free at every 3rd tick of the curve and at
    /// its end, from body origin `from` along `fwd`: the traversal never passes through a wall, a
    /// door, a thin partition or a ceiling, and never ends inside anything. `h` is the rise from
    /// where the body is now (the top over the floor less any height in the air).
    fn path_free(&self, kind: Kind, h: f32, d: f32, low: f32, from: Vec3, fwd: Vec3) -> bool {
        let r = CAPSULE_RADIUS - PATH_SKIN;
        let body = Collider::capsule(r, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS);
        let n = kind.ticks();
        (0..=n).filter(|i| i % 3 == 0 || *i == n).all(|i| {
            let (up, ahead) = offset_to(kind, h, d, low, i as f32 * DT);
            self.free(&body, from + Vec3::Y * up + fwd * ahead)
        })
    }
}

/// Forward distance of a `kind` started with the face `face` m ahead at horizontal `speed` (a vault
/// over an obstacle `depth` deep: warped so its middle crosses the obstacle's middle, within HL's snap).
fn forward_of(kind: Kind, face: f32, speed: f32, depth: f32) -> f32 {
    match kind {
        Kind::StepUp => (speed.max(STEP_MIN_SPEED) * 0.4).max(CAPSULE_RADIUS + 0.3),
        Kind::Climb | Kind::ClimbHigh => (face - CAPSULE_RADIUS - CLIMB_SKIN).max(0.0) + CLIMB_FORWARD,
        Kind::Vault => VAULT_FORWARD + vault_warp(face + depth * 0.5 - VAULT_FORWARD * VAULT_CROSS_SECS),
    }
}

fn vault_warp(w: f32) -> f32 {
    w.clamp(-VAULT_WARP_BACK, VAULT_WARP_FWD)
}

/// The vault's tries, in order (pure): the warp that centres it on the obstacle, then 10 / 20 cm
/// either side (the arc's clear window is only a little longer than a wall is thick plus the body).
fn vault_tries(d: f32) -> Vec<f32> {
    let w = d - VAULT_FORWARD;
    let mut out: Vec<f32> = Vec::with_capacity(5);
    for o in [0.0, 0.1, -0.1, 0.2, -0.2] {
        let v = VAULT_FORWARD + vault_warp(w + o);
        if !out.iter().any(|s| (s - v).abs() < 1e-4) {
            out.push(v);
        }
    }
    out
}

/// What a traversal will do: its kind, the rise from where the body is (m), the forward distance
/// (m, a vault's includes its warp) along `fwd`, and the ledge it takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    pub kind: Kind,
    pub rise: f32,
    pub forward: f32,
    pub fwd: Vec3,
    /// A vault's end height from its start (<= 0; [`offset_to`]); 0 for the rest.
    pub low: f32,
    pub ledge: Ledge,
    /// The face's distance from the body's centre when it starts (m).
    pub face: f32,
}

impl Plan {
    /// The body's origin when the curve ends, from origin `pos` (before the float spring / a fall).
    pub fn end(&self, pos: Vec3) -> Vec3 {
        let (up, ahead) = offset_to(self.kind, self.rise, self.forward, self.low, self.kind.ticks() as f32 * DT);
        pos + Vec3::Y * up + self.fwd * ahead
    }
}

/// Every collider a walker's probes may test (not characters, not sensors).
pub type Solids<'w, 's> = Query<'w, 's, Option<&'static CollisionLayers>, (Without<Character>, Without<Sensor>)>;

/// HL's choice for body `me` (origin `pos`, velocity `vel`, its `layers`) moving along horizontal
/// unit `fwd` with the jump held (`jump`) or in the air (`airborne`): the traversal to start this
/// tick, if any. What [`detect_traversal`] runs (and the `#[ignore]`d spot / safety sweeps).
#[allow(clippy::too_many_arguments)]
pub fn plan(spatial: &SpatialQuery, world: &Solids, me: Entity, layers: Option<&CollisionLayers>, pos: Vec3, fwd: Vec3, vel: Vec3, jump: bool, airborne: bool) -> Option<Plan> {
    let mask = layers.map_or(LayerMask::ALL, |l| l.filters) & LayerMask(!(1 << 31));
    let probe = Probe { spatial, world, filter: SpatialQueryFilter::from_mask(mask).with_excluded_entities([me]), me: layers.copied().unwrap_or_default().memberships };
    let feet = pos - Vec3::Y * FLOAT_HEIGHT;
    let speed = vel.with_y(0.0).length();
    // In the air (HL's jump / fall traversal) heights count from the floor under the body, and the
    // sweep reaches its full 2 m (`SweepDistance`; the 0.7 s trajectory look-ahead at a run is more).
    // (Also just before landing, when tnua already holds the body but the feet are still high.)
    let below = probe.ray(feet + Vec3::Y * 0.05, Dir3::NEG_Y, AIR_FLOOR_REACH + 0.05).map_or(feet.y, |r| feet.y + 0.05 - r.distance);
    let (floor, reach) = if airborne || feet.y - below > AIR_LIFT {
        (Vec3::new(feet.x, below, feet.z), MAX_REACH)
    } else {
        (feet, (CLIMB_REACH + speed * LOOKAHEAD_SECS).min(MAX_REACH))
    };
    let (ledge, face) = probe.ledge(floor, fwd, reach)?;
    // The rise from where the body is (in the air, less its height over the floor).
    let rise = ledge.h - (feet.y - floor.y) + 0.02;
    // A vault begun in the air comes down to the floor it took off from.
    let low = -(feet.y - floor.y);
    // The first candidate whose curve fits the space. The step-up waits while it would still fit
    // a tick later, so it starts as late as HL's clip allows (the run carries the body to the
    // step); the vault starts at once, warped onto the obstacle (HL's motion adjust); a climb
    // starts within HL's stopping distance only.
    let step = speed * DT;
    for kind in candidates(ledge, jump || airborne, !airborne, speed).into_iter().flatten() {
        let tries = match kind {
            Kind::Vault => vault_tries(forward_of(kind, face, speed, ledge.depth)),
            _ if kind != Kind::StepUp && face > CLIMB_REACH => continue,
            _ => vec![forward_of(kind, face, speed, ledge.depth)],
        };
        let low = if kind == Kind::Vault { low } else { 0.0 };
        let Some(d) = tries.into_iter().find(|d| probe.path_free(kind, rise, *d, low, pos, fwd)) else { continue };
        // A vault lands past where the far-side probe looked: its landing too must have floor within
        // `MAX_FAR_DROP` (a narrow ledge beyond a balustrade, then a drop), and one it can vault back from.
        if kind == Kind::Vault {
            let (_, ahead) = offset(kind, rise, d, kind.ticks() as f32 * DT);
            let drop = probe.drop_at(floor + fwd * ahead, floor.y + ledge.h + 0.3, floor.y);
            if drop > MAX_FAR_DROP || !reversible(ledge.h, drop) {
                continue;
            }
        }
        if kind == Kind::StepUp && step > 1e-3 && face - step > CAPSULE_RADIUS && probe.path_free(kind, rise, d, low, pos + fwd * step, fwd) {
            return None;
        }
        return Some(Plan { kind, rise, forward: d, fwd, low, ledge, face });
    }
    None
}

type DetectQuery<'a> = (
    Entity,
    &'a PlayerInput,
    &'a Position,
    &'a LinearVelocity,
    &'a mut Flight,
    &'a TnuaController<CharacterScheme>,
    Option<&'a CollisionLayers>,
);

/// Starts a traversal when a player on foot moves into a ledge HL would take.
fn detect_traversal(
    spatial: SpatialQuery,
    world: Solids,
    mut q: Query<DetectQuery, (With<Character>, Without<NpcMarker>, Without<crate::enemy::HitBody>, Without<GaitSpeeds>)>,
) {
    if !tuning::TRAVERSAL.get() {
        return;
    }
    for (e, input, pos, vel, mut f, ctl, layers) in &mut q {
        if f.mode != MoveMode::Ground || f.phase_ticks > 0 {
            continue;
        }
        let dir = input.world_move().with_y(0.0);
        if dir.length() < 0.5 {
            continue;
        }
        let fwd = dir.normalize();
        let airborne = ctl.is_airborne().unwrap_or(false);
        let Some(p) = plan(&spatial, &world, e, layers, pos.0, fwd, vel.0, input.jump, airborne) else { continue };
        // (The rise ends with the feet a hair over the top, so the float spring takes over cleanly.)
        f.mode = MoveMode::Mantle;
        f.phase = p.kind.phase();
        f.phase_ticks = p.kind.ticks();
        f.vertical = p.rise;
        f.forward = p.forward;
        // (`lateral` is free in `Mantle`: it carries a vault's end height, rollback-restored with the rest.)
        f.lateral = p.low;
        f.yaw = f32::atan2(-fwd.x, -fwd.z);
        f.yaw_rate = 0.0;
        // A step-up keeps its run, a vault leaves at its clip's pace (HL branches to `ABL_Falling`
        // with the root's motion), a climb ends standing.
        f.walk_speed = match p.kind {
            Kind::StepUp => vel.0.with_y(0.0).length(),
            Kind::Vault => VAULT_FORWARD,
            _ => 0.0,
        };
    }
}

/// Moves a traversing body along its clip's curve; back to walking when the phase ends.
fn drive_traversal(mut q: Query<(&mut Flight, &mut LinearVelocity, &mut AngularVelocity, &mut Rotation), With<Character>>) {
    for (mut f, mut vel, mut angvel, mut rot) in &mut q {
        if f.mode != MoveMode::Mantle {
            continue;
        }
        let fwd = Quat::from_rotation_y(f.yaw) * Vec3::NEG_Z;
        let Some(kind) = Kind::of(f.phase).filter(|_| f.phase_ticks > 0) else {
            // Done (or interrupted): walk on; a step-up keeps its run, the rest start from standing.
            let keep = f.walk_speed;
            f.mode = MoveMode::Ground;
            f.phase = MovePhase::None;
            f.phase_ticks = 0;
            f.forward = 0.0;
            f.vertical = 0.0;
            f.lateral = 0.0;
            vel.0 = fwd * keep;
            continue;
        };
        let elapsed = (kind.ticks() - f.phase_ticks) as f32 * DT;
        let (up, ahead) = velocity_to(kind, f.vertical, f.forward, f.lateral, elapsed);
        let v = Vec3::Y * up + fwd * ahead;
        if vel.0 != v {
            vel.0 = v;
        }
        angvel.0 = Vec3::ZERO;
        let want = Quat::from_rotation_y(f.yaw);
        if rot.0.angle_between(want) > 1e-6 {
            rot.0 = want;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(h: f32, thin: bool, fits: bool) -> Ledge {
        Ledge { h, thin, fits, drop: 0.0, depth: if thin { 0.3 } else { 0.0 } }
    }

    /// HL's thresholds: the step-up without a jump to 0.75 m, the climbs with one to 1.25 / 1.70 m, the
    /// vault over thin obstacles to 1.10 m with a run-up, nothing at the float step or past 1.70 m, nothing
    /// where the capsule doesn't fit (but a vault lands beyond).
    #[test]
    fn classify_follows_hl_thresholds() {
        assert_eq!(classify(l(0.40, false, true), false, true, 4.5), None, "the float spring's step");
        assert_eq!(classify(l(0.60, false, true), false, true, 4.5), Some(Kind::StepUp));
        assert_eq!(classify(l(0.90, false, true), false, true, 4.5), None, "a climb needs the jump");
        assert_eq!(classify(l(0.90, false, true), true, true, 4.5), Some(Kind::Climb));
        assert_eq!(classify(l(1.50, false, true), true, true, 4.5), Some(Kind::ClimbHigh));
        assert_eq!(classify(l(1.80, false, true), true, true, 4.5), None, "past MaxJumpUpOrVaultHeight");
        assert_eq!(classify(l(1.00, true, false), true, true, 4.5), Some(Kind::Vault));
        assert_eq!(classify(l(1.00, true, true), true, true, 1.0), Some(Kind::Climb), "no run-up: climb, not vault");
        assert_eq!(classify(l(1.20, true, true), true, true, 4.5), Some(Kind::Climb), "over waist height: climb");
        assert_eq!(classify(l(0.90, false, false), true, true, 4.5), None, "no room on the top");
        let guard = |h| Ledge { h, thin: true, fits: true, drop: f32::INFINITY, depth: 0.4 };
        assert_eq!(classify(guard(1.0), true, true, 4.5), None, "no vault over a parapet into a drop");
        assert_eq!(classify(guard(1.37), true, true, 4.5), None, "no climb onto a parapet over a drop");
        assert_eq!(classify(Ledge { drop: 0.6, ..guard(1.0) }, true, true, 4.5), Some(Kind::Vault), "a short drop beyond is fine");
        assert_eq!(classify(Ledge { drop: 1.5, ..guard(1.0) }, true, true, 4.5), None, "no vault where it can't vault back (2.5 m from below)");
        assert_eq!(classify(Ledge { drop: 1.5, thin: false, depth: 0.0, ..guard(1.0) }, true, true, 4.5), Some(Kind::Climb), "a deep top's far side is ordinary walking");
    }

    /// Every curve ends exactly at the ledge (up h, forward d) — a vault back at its start height — and
    /// never overshoots the top or runs backwards.
    #[test]
    fn curves_end_on_the_ledge() {
        let vaults = [VAULT_FORWARD, VAULT_FORWARD + VAULT_WARP_FWD, VAULT_FORWARD - VAULT_WARP_BACK];
        for (kind, d) in [(Kind::StepUp, 0.8), (Kind::Climb, 0.8), (Kind::ClimbHigh, 0.8)].into_iter().chain(vaults.map(|d| (Kind::Vault, d))) {
            let h = 1.0;
            let end = kind.ticks() as f32 * DT;
            let (u, f) = offset(kind, h, d, end);
            let want_u = if kind == Kind::Vault { 0.0 } else { h };
            assert!((u - want_u).abs() < 1e-3 && (f - d).abs() < 1e-3, "{kind:?}: ends at ({u}, {f})");
            let (mut last_f, mut max_u) = (0.0f32, 0.0f32);
            for i in 0..=kind.ticks() {
                let (u, f) = offset(kind, h, d, i as f32 * DT);
                assert!(f >= last_f - 1e-6, "{kind:?} runs backwards at tick {i}");
                last_f = f;
                max_u = max_u.max(u);
            }
            let cap = if kind == Kind::Vault { h + VAULT_APEX_OVER } else { h };
            assert!(max_u <= cap + 1e-4, "{kind:?} overshoots: {max_u}");
        }
        // The climbs rise first, then step forward (the capsule clears the edge).
        let (_, f) = offset(Kind::Climb, 1.0, 0.75, 0.8);
        assert!(f < 1e-3, "no forward before the rise ends: {f}");
        // A climb begun short of the wall closes the gap before it rises, then steps the same 0.75 m.
        let (u, f) = offset(Kind::Climb, 1.0, 1.15, 0.3);
        assert!(u < 1e-3 && (f - 0.40).abs() < 1e-3, "approach done before the rise: ({u}, {f})");
        let (u, f) = offset(Kind::Climb, 1.0, 1.15, 0.8);
        assert!((u - 1.0).abs() < 1e-3 && (f - 0.40).abs() < 1e-3, "risen at the wall: ({u}, {f})");
        assert!((forward_of(Kind::Climb, 0.78, 4.5, 0.0) - (0.78 - CAPSULE_RADIUS - CLIMB_SKIN + CLIMB_FORWARD)).abs() < 1e-6);
        // The vault's warp: done by 0.433 s, its middle over the obstacle's, within HL's 75 cm snap.
        let d = forward_of(Kind::Vault, 1.4, 4.5, 0.3);
        assert!((d - (VAULT_FORWARD + 1.55 - VAULT_FORWARD * VAULT_CROSS_SECS)).abs() < 1e-5, "{d}");
        let (_, f) = offset(Kind::Vault, 1.0, d, VAULT_CROSS_SECS);
        assert!((f - 1.55).abs() < 1e-4, "the middle crosses the middle: {f}");
        assert_eq!(forward_of(Kind::Vault, 2.0, 4.5, 1.0), VAULT_FORWARD + VAULT_WARP_FWD);
        assert_eq!(forward_of(Kind::Vault, 0.0, 4.5, 0.0), VAULT_FORWARD - VAULT_WARP_BACK);
        let (u, _) = offset_to(Kind::Vault, 0.6, VAULT_FORWARD, -0.4, Kind::Vault.ticks() as f32 * DT);
        assert!((u + 0.4).abs() < 1e-4, "a vault begun in the air ends on the floor: {u}");
        let tries = vault_tries(VAULT_FORWARD + VAULT_WARP_FWD);
        assert_eq!(tries.len(), 3, "clamped tries are not repeated: {tries:?}");
    }

    /// The fallbacks when a curve doesn't fit: a blocked vault climbs (if the top holds the capsule),
    /// a step-up that can't rise in time is the auto climb.
    #[test]
    fn candidates_fall_back_to_the_climb() {
        assert_eq!(candidates(l(1.0, true, true), true, true, 4.5), [Some(Kind::Vault), Some(Kind::Climb)]);
        assert_eq!(candidates(l(1.0, true, false), true, true, 4.5), [Some(Kind::Vault), None]);
        assert_eq!(candidates(l(0.6, false, true), false, true, 0.5), [Some(Kind::StepUp), Some(Kind::Climb)]);
        assert_eq!(candidates(l(1.5, false, true), true, true, 4.5), [Some(Kind::ClimbHigh), None]);
        assert_eq!(candidates(l(1.9, false, true), true, true, 4.5), [None, None]);
    }

    /// Integrating the per-tick velocity reproduces the curve (what the server and client both do).
    #[test]
    fn velocity_integrates_to_the_offset() {
        for kind in [Kind::StepUp, Kind::Climb, Kind::ClimbHigh, Kind::Vault] {
            let (mut u, mut f) = (0.0, 0.0);
            for i in 0..kind.ticks() {
                let (vu, vf) = velocity(kind, 1.2, 0.9, i as f32 * DT);
                u += vu * DT;
                f += vf * DT;
            }
            let (eu, ef) = offset(kind, 1.2, 0.9, kind.ticks() as f32 * DT);
            assert!((u - eu).abs() < 1e-3 && (f - ef).abs() < 1e-3, "{kind:?}: ({u}, {f}) vs ({eu}, {ef})");
        }
    }

    /// Startup-conflict rule: both systems initialise in a World with physics.
    #[test]
    fn traversal_systems_initialise() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default(), crate::movement::MovementPlugin));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.update();
        app.world_mut().run_system_once(detect_traversal).expect("detect_traversal params valid");
        app.world_mut().run_system_once(drive_traversal).expect("drive_traversal params valid");
    }
}
