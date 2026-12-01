//! rc90: how far, which way and how fast a door leaf swings, per door (owner, rc89: "when doors
//! open sometimes they go through walls ... yours seem to be hotfixed to a single motion").
//!
//! HL (`ADoor`, Blueprint `BP_Door_Template`): the leaf (`DoorMesh`) turns about its own pivot,
//! away from whoever opens it (`EOpenDoorDirection::AwayFromPlayer`), between the door's
//! `MinDoorAngle` and `MaxDoorAngle`, along `OpenCurve` / `CloseCurve` over `TimeToOpenDoor` /
//! `TimeToCloseDoor`. The placed doors' own data (243 doors in the local cache): one sets ±75°,
//! five set slow 2-3 s swings (`TimeToOpenDoor` = `TimeToCloseDoor`), every one uses
//! `C_Door_Open` / `C_Door_Close`. The class defaults of the angles and of `TimeToOpenDoor` are
//! compiled into `ADoor` (no asset holds them): [`HL_DEFAULT_LIMIT_DEG`] and
//! [`DEFAULT_OPEN_S`] are inferred, not read [I].
//!
//! The level designers placed HL's doors so their swing clears the room; ours swung 92° whatever
//! the room. Here each side's swing stops where the leaf would first meet the world's static
//! collision ([`free_deg`], a box of the leaf shrunk by [`SKIN_M`]), and a side that is mostly
//! blocked gives way to the other ([`choose`]). The same functions drive the client
//! (`objects::behave::doors`, avian's spatial query) and the audit (`examples/door_audit.rs`).

use bevy::prelude::*;
use serde_json::Value;

/// `ADoor`'s swing limit (degrees, each side) when a door sets none. Inferred [I].
pub const HL_DEFAULT_LIMIT_DEG: f32 = 90.0;
/// The swing before rc90 (every door, both sides).
pub const OLD_SWING_DEG: f32 = 92.0;
/// Seconds a swing takes when the door sets no `TimeToOpenDoor` (the client's value since M2).
pub const DEFAULT_OPEN_S: f32 = 1.0;
/// `BP_Door_Template`'s `TimeToCloseDoor` default (0.25 s): the delay HL's research note reads it
/// as, not a swing time. A door that sets more (with `TimeToOpenDoor`) closes that slowly.
const CDO_TIME_TO_CLOSE_S: f32 = 0.25;
/// Clearance test resolution (degrees).
pub const STEP_DEG: f32 = 5.0;
/// The leaf box is shrunk by this on every face (hinge rub, the frame's rebate, rugs).
pub const SKIN_M: f32 = 0.04;
/// And raised off the floor by this much more (thresholds, rugs, floor trims).
pub const FLOOR_LIFT_M: f32 = 0.08;
/// A side clear for at least this share of its limit is taken (away from the opener); a side
/// blocked earlier gives way to the other side if that one is clearer.
pub const AWAY_MIN_SHARE: f32 = 0.6;
/// Never less than this (degrees): a door whose both sides read blocked from the first steps
/// (clutter at the hinge, a test miss) still opens enough to pass.
pub const MIN_SWING_DEG: f32 = 60.0;

/// One door's HL swing data.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwingSpec {
    /// Limit toward positive angles (degrees, >= 0): `MaxDoorAngle`.
    pub pos_deg: f32,
    /// Limit toward negative angles (degrees, >= 0): `-MinDoorAngle`.
    pub neg_deg: f32,
    pub open_s: f32,
    pub close_s: f32,
}

impl Default for SwingSpec {
    fn default() -> Self {
        Self { pos_deg: HL_DEFAULT_LIMIT_DEG, neg_deg: HL_DEFAULT_LIMIT_DEG, open_s: DEFAULT_OPEN_S, close_s: DEFAULT_OPEN_S }
    }
}

impl SwingSpec {
    /// The limit on the `sign` side.
    pub fn limit(&self, sign: f32) -> f32 {
        if sign >= 0.0 { self.pos_deg } else { self.neg_deg }
    }
}

/// `OPENHL_DOOR_SWING=0`: every door swings [`OLD_SWING_DEG`] away from the opener over 1 s, both
/// ways along the open curve, whatever the room (rc89).
pub fn per_door() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DOOR_SWING").map_or(true, |v| v != "0"))
}

/// The swing HL's placed data gives a door (`params`: the object's `params`, `hl` = its placed
/// properties). UE's `MaxDoorAngle` maps to the positive side; every placed limit is symmetric.
pub fn spec(params: Option<&Value>) -> SwingSpec {
    let hl = params.and_then(|p| p.get("hl"));
    let f = |k: &str| hl.and_then(|h| h.get(k)).and_then(Value::as_f64).map(|x| x as f32).filter(|x| x.is_finite());
    let pos_deg = f("MaxDoorAngle").map_or(HL_DEFAULT_LIMIT_DEG, |a| a.clamp(0.0, 180.0));
    let neg_deg = f("MinDoorAngle").map_or(HL_DEFAULT_LIMIT_DEG, |a| (-a).clamp(0.0, 180.0));
    let open_s = f("TimeToOpenDoor").filter(|t| *t > 0.05).unwrap_or(DEFAULT_OPEN_S);
    let close_s = f("TimeToCloseDoor").filter(|t| *t > CDO_TIME_TO_CLOSE_S + 1e-3).unwrap_or(open_s);
    SwingSpec { pos_deg, neg_deg, open_s, close_s }
}

/// The leaf's test box: centre in mesh space (unscaled) and world-size half extents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeafProbe {
    pub center: Vec3,
    pub half: Vec3,
}

/// The probe of a leaf whose mesh bounds are `lo..hi` (mesh space, metres), placed at `scale`.
pub fn leaf_probe(lo: Vec3, hi: Vec3, scale: Vec3) -> LeafProbe {
    let s = scale.abs();
    let mut half = ((hi - lo) * 0.5 * s - Vec3::splat(SKIN_M)).max(Vec3::splat(0.005));
    let mut center = (lo + hi) * 0.5;
    // Lift the bottom (mesh +Y is up for every door leaf).
    let lift = FLOOR_LIFT_M.min(half.y * 0.5);
    half.y -= lift * 0.5;
    if s.y > 1e-6 {
        center.y += lift * 0.5 / s.y;
    }
    LeafProbe { center, half }
}

/// The leaf's world matrix turned `deg` about its own up axis: `root` (world) × `rest` (the leaf
/// relative to the root, closed) × the turn — what the client draws.
pub fn leaf_at(root: &Mat4, rest: &Transform, deg: f32) -> Mat4 {
    let mut local = *rest;
    local.rotation = rest.rotation * Quat::from_rotation_y(deg.to_radians());
    *root * local.to_matrix()
}

/// The probe box's world centre and rotation for the leaf at `leaf` (world matrix).
pub fn probe_pose(p: &LeafProbe, leaf: &Mat4) -> (Vec3, Quat) {
    let (_, rot, _) = leaf.to_scale_rotation_translation();
    (leaf.transform_point3(p.center), rot)
}

/// The first turns (degrees) at which a body met on both sides counts as the doorway itself.
pub const DOORWAY_DEG: f32 = 30.0;

/// The turns `pos`/`neg` of [`doorway`] are gathered at: [`STEP_DEG`] .. [`DOORWAY_DEG`].
pub fn doorway_steps() -> impl Iterator<Item = f32> {
    (1..=(DOORWAY_DEG / STEP_DEG) as i32).map(|i| i as f32 * STEP_DEG)
}

/// What the clearance test skips as the doorway itself: whatever touches the shut leaf
/// (`closed`), and whatever the leaf meets within [`DOORWAY_DEG`] on BOTH sides (`pos`, `neg`:
/// a wall the leaf swings into is on one side; a body on both sides is the doorway's own wall or
/// coarse collision, e.g. the convex hulls of an arched door hole, which fill part of the
/// opening, or a doorway mesh's hull placed apart from the door).
pub fn doorway<T: PartialEq + Copy>(mut closed: Vec<T>, pos: &[T], neg: &[T]) -> Vec<T> {
    for x in pos.iter().filter(|x| neg.contains(x)) {
        if !closed.contains(x) {
            closed.push(*x);
        }
    }
    closed
}

/// How far (degrees, >= 0) the leaf turns toward `sign` before `blocked(signed degrees)` says it
/// meets something: the last clear multiple of [`STEP_DEG`] up to `limit` (`limit` if all clear).
pub fn free_deg(limit: f32, sign: f32, mut blocked: impl FnMut(f32) -> bool) -> f32 {
    let mut ok = 0.0;
    let mut a = 0.0f32;
    while a < limit - 1e-3 {
        a = (a + STEP_DEG).min(limit);
        if blocked(sign * a) {
            return ok;
        }
        ok = a;
    }
    limit
}

/// The swing: (sign, degrees). `away`: the side away from the opener (±1); `free_pos` /
/// `free_neg`: each side's clear swing ([`free_deg`]). Away from the opener when that side is
/// clear enough, else the clearer side; never under [`MIN_SWING_DEG`] (or the side's limit).
pub fn choose(spec: &SwingSpec, away: f32, free_pos: f32, free_neg: f32) -> (f32, f32) {
    let away = if away >= 0.0 { 1.0 } else { -1.0 };
    let free = |s: f32| if s > 0.0 { free_pos } else { free_neg };
    let side = if free(away) >= spec.limit(away) * AWAY_MIN_SHARE || free(away) >= free(-away) { away } else { -away };
    (side, free(side).max(MIN_SWING_DEG.min(spec.limit(side))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_reads_the_doors_own_data() {
        let none = spec(Some(&serde_json::json!({"hl": {"TimeToCloseDoor": 0.25}})));
        assert_eq!(none, SwingSpec::default());
        let s = spec(Some(&serde_json::json!({"hl": {"MaxDoorAngle": 75.0, "MinDoorAngle": -75.0, "TimeToOpenDoor": 3.0, "TimeToCloseDoor": 3.0}})));
        assert_eq!(s, SwingSpec { pos_deg: 75.0, neg_deg: 75.0, open_s: 3.0, close_s: 3.0 });
        // A slow open with the default close delay closes as slowly as it opens.
        assert_eq!(spec(Some(&serde_json::json!({"hl": {"TimeToOpenDoor": 2.0, "TimeToCloseDoor": 0.25}}))).close_s, 2.0);
        assert_eq!(spec(None), SwingSpec::default());
    }

    #[test]
    fn a_side_stops_before_the_wall() {
        // A wall at 52°: the swing stops at the last clear step (50°).
        assert_eq!(free_deg(90.0, 1.0, |a| a >= 52.0), 50.0);
        assert_eq!(free_deg(90.0, -1.0, |a| a <= -52.0), 50.0);
        assert_eq!(free_deg(90.0, 1.0, |_| false), 90.0);
        assert_eq!(free_deg(75.0, 1.0, |_| false), 75.0);
        assert_eq!(free_deg(90.0, 1.0, |_| true), 0.0);
    }

    #[test]
    fn the_doorway_is_not_a_wall() {
        // 1 touches the shut leaf, 2 is met one step either way (the doorway's hull), 3 only on
        // the + side (a wall the leaf swings into).
        assert_eq!(doorway(vec![1], &[2, 3], &[2]), vec![1, 2]);
        assert_eq!(doorway(vec![1], &[1, 2, 2], &[2, 1]), vec![1, 2]);
        assert_eq!(doorway_steps().collect::<Vec<_>>(), vec![5.0, 10.0, 15.0, 20.0, 25.0, 30.0]);
        assert_eq!(doorway(Vec::<u8>::new(), &[3], &[]), Vec::<u8>::new());
    }

    #[test]
    fn the_door_swings_away_unless_that_side_is_walled() {
        let s = SwingSpec::default();
        // Both clear: away from the opener, full swing.
        assert_eq!(choose(&s, 1.0, 90.0, 90.0), (1.0, 90.0));
        assert_eq!(choose(&s, -1.0, 90.0, 90.0), (-1.0, 90.0));
        // The away side meets a wall at 80°: still away, stopping short of it.
        assert_eq!(choose(&s, 1.0, 80.0, 90.0), (1.0, 80.0));
        // The away side is walled at 25° (a corner): the other side.
        assert_eq!(choose(&s, 1.0, 25.0, 90.0), (-1.0, 90.0));
        // Both walled early: away, at least the floor swing.
        assert_eq!(choose(&s, 1.0, 10.0, 5.0), (1.0, MIN_SWING_DEG));
    }

    #[test]
    fn the_probe_turns_with_the_leaf_about_its_hinge() {
        // A 1.2 x 3 x 0.2 m leaf hinged at its mesh origin (x 0..1.2), root at the origin.
        let p = leaf_probe(Vec3::new(0.0, 0.0, -0.1), Vec3::new(1.2, 3.0, 0.1), Vec3::ONE);
        assert!((p.half - Vec3::new(0.56, 1.5 - SKIN_M - FLOOR_LIFT_M * 0.5, 0.06)).length() < 1e-4);
        let root = Transform::from_xyz(10.0, 0.0, 0.0).to_matrix();
        let (c0, _) = probe_pose(&p, &leaf_at(&root, &Transform::IDENTITY, 0.0));
        let (c90, r90) = probe_pose(&p, &leaf_at(&root, &Transform::IDENTITY, 90.0));
        assert!((c0.xz() - Vec2::new(10.6, 0.0)).length() < 1e-4);
        // +90° about +Y takes +X to -Z: the free edge swings round the hinge.
        assert!((c90.xz() - Vec2::new(10.0, -0.6)).length() < 1e-4, "{c90}");
        assert!((r90 * Vec3::X - Vec3::NEG_Z).length() < 1e-4);
    }
}
