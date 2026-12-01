//! The per-body solver: one HL `AnimDynamics` body as a rigid box swinging about its joint.
//!
//! UE's `FAnimNode_AnimDynamics` simulates each dangle bone as a unit-mass box (`BoxExtents`) hung
//! from a joint (`LocalJointOffset` from the box centre, which is the bone origin) on the animated
//! parent, in component space: gravity, the joint's own acceleration (the animation moving it) and a
//! fraction of the component's acceleration (`ComponentLinearAccScale`) act on the centre of mass;
//! optional angular springs pull back to the animated pose; per-axis angular limits (degrees, in the
//! animated bone's frame) bound it, soft-corrected by a joint bias as UE's velocity solver does.
//!
//! This is a reimplementation driven by HL's per-node values, not UE's sequential-impulse solver:
//! the joint is held exactly (HL's linear limits are within +-2 cm, mostly locked), so only the
//! rotation about the joint is integrated (semi-implicit Euler, fixed substeps), and limits are
//! projected after each substep. Everything is bounded: limits are hard-capped [`LIMIT_SLACK`] past
//! HL's range, velocities are clamped, and any non-finite state resets to the animated pose.
//!
//! Units: metres, seconds, glTF axes (component space, Y up). [`Params::from_hl`] converts HL's
//! UE-space centimetres / degrees.

use bevy::math::{Mat3, Quat, Vec3};
use hlassets::decode::animdyn::DynNode;

/// UE's gravity (cm/s^2 = 9.8 m/s^2).
pub const GRAVITY: f32 = 9.8;
/// Assumed UE default angular damping when a node doesn't override it (fraction of angular
/// velocity removed per second).
pub const DEFAULT_ANGULAR_DAMPING: f32 = 0.7;
/// Assumed UE joint bias (fraction of a limit violation corrected per 1/60 s).
pub const DEFAULT_BIAS: f32 = 0.2;
/// How far past HL's angular limit the soft correction may let a body lag (radians).
pub const LIMIT_SLACK: f32 = 0.35;
/// Degrees to radians.
const DEG: f32 = std::f32::consts::PI / 180.0;
/// Fixed substep (s).
pub const SUBSTEP: f32 = 1.0 / 60.0;
/// Most substeps per frame (frames longer than this many substeps run slower than real time).
pub const MAX_SUBSTEPS: u32 = 4;
/// Angular velocity cap (rad/s).
const MAX_SPIN: f32 = 40.0;
/// Cap on the joint / component acceleration a body feels (m/s^2): animation pops and snapped
/// root motion would otherwise kick bodies to their limits.
const MAX_ACC: f32 = 40.0;

/// One body's constants, in the bone's local frame (glTF axes, metres, radians).
#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    /// Joint position relative to the body centre (bone origin), bone-local.
    pub joint: Vec3,
    /// Diagonal inertia of the box about its centre (unit mass), bone-local.
    pub inertia: Vec3,
    pub gravity_scale: f32,
    /// Angular spring (torque per radian, metre units).
    pub spring: f32,
    /// Fraction of angular velocity removed per second.
    pub damping: f32,
    pub bias: f32,
    pub ang_min: Vec3,
    pub ang_max: Vec3,
    /// Cone limit half angle (radians), replacing the per-axis limits.
    pub cone: Option<f32>,
    /// Component acceleration scale per component axis.
    pub acc_scale: Vec3,
    /// Clamp of the applied component acceleration per axis (m/s^2).
    pub acc_clamp: Vec3,
    pub alpha: f32,
}

/// UE (left-handed, Z up) vector to glTF axes: (x, z, y).
pub fn ue_axes(v: [f32; 3]) -> Vec3 {
    Vec3::new(v[0], v[2], v[1])
}

impl Params {
    /// HL's node values (UE space, cm, degrees) as solver constants.
    ///
    /// The UE -> glTF basis change swaps Y and Z (a reflection): axis limits swap the same way and,
    /// as rotations flip handedness, `[min, max]` becomes `[-max, -min]`.
    pub fn from_hl(n: &DynNode) -> Params {
        let e = ue_axes(n.box_extents).abs() * 0.01;
        // A zero box (unset) would make the inertia singular: treat it as a 2 cm cube.
        let e = e.max(Vec3::splat(0.02));
        let inertia = Vec3::new(e.y * e.y + e.z * e.z, e.x * e.x + e.z * e.z, e.x * e.x + e.y * e.y) / 12.0;
        let (lo, hi) = (ue_axes(n.angular_min), ue_axes(n.angular_max));
        let (lo, hi) = (-hi, -lo);
        let (lo, hi) = (lo.min(hi), lo.max(hi));
        Params {
            joint: ue_axes(n.joint_offset) * 0.01,
            inertia,
            gravity_scale: n.gravity_scale,
            // Torque per radian in UE's cm^2 inertia units; the inertia here is in m^2.
            spring: n.angular_spring.unwrap_or(0.0).max(0.0) * 1e-4,
            damping: n.angular_damping.unwrap_or(DEFAULT_ANGULAR_DAMPING).clamp(0.0, 0.999),
            bias: n.angular_bias.filter(|b| *b > 0.0).unwrap_or(DEFAULT_BIAS).clamp(0.01, 1.0),
            ang_min: lo * DEG,
            ang_max: hi * DEG,
            cone: n.cone.map(|c| c.abs().to_radians()),
            acc_scale: ue_axes(n.acc_scale),
            acc_clamp: ue_axes(n.acc_clamp).abs() * 0.01,
            alpha: n.alpha.clamp(0.0, 1.0),
        }
    }
}

/// One body's simulated state (component space).
#[derive(Clone, Debug, Default)]
pub struct State {
    pub rot: Quat,
    pub spin: Vec3,
    /// Last frame's joint position and velocity (the joint's acceleration is their difference).
    pub joint_prev: Option<(Vec3, Option<Vec3>)>,
    /// Last frame's animated rotation (substeps interpolate towards the new one).
    pub target_prev: Option<Quat>,
    pub live: bool,
}

impl State {
    pub fn reset(&mut self, target: Quat) {
        *self = State { rot: target, spin: Vec3::ZERO, joint_prev: None, target_prev: Some(target), live: true };
    }
}

/// The pose the bone takes: rotation and origin, component space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub rot: Quat,
    pub origin: Vec3,
}

/// Rotation vector (axis * angle, shortest arc).
fn log(q: Quat) -> Vec3 {
    let q = if q.w < 0.0 { -q } else { q };
    q.to_scaled_axis()
}

/// Projects `rel` (body rotation in the animated bone's frame, as a rotation vector) into the
/// limits: soft by `k` (fraction of the violation removed), hard at [`LIMIT_SLACK`]. Returns the
/// projected vector and which axes were pushed (sign of the push, 0 none).
fn limit(p: &Params, rel: Vec3, k: f32) -> (Vec3, Vec3) {
    if let Some(cone) = p.cone {
        let len = rel.length();
        if len <= cone {
            return (rel, Vec3::ZERO);
        }
        let over = (len - cone) * (1.0 - k);
        let len2 = cone + over.min(LIMIT_SLACK);
        return (rel * (len2 / len), -rel.normalize_or_zero());
    }
    let mut out = rel;
    let mut push = Vec3::ZERO;
    for i in 0..3 {
        let (lo, hi, v) = (p.ang_min[i], p.ang_max[i], rel[i]);
        let excess = if v > hi {
            v - hi
        } else if v < lo {
            v - lo
        } else {
            continue;
        };
        let kept = (excess * (1.0 - k)).clamp(-LIMIT_SLACK, LIMIT_SLACK);
        out[i] = v - excess + kept;
        push[i] = -excess.signum();
    }
    (out, push)
}

/// Advances one body by `dt` towards the animated pose (`target_rot` at bone origin `target_pos`),
/// all in component space. `comp_acc`: the component's own linear acceleration (component axes);
/// `down`: gravity direction (component axes, unit). Returns the bone's pose (alpha applied).
pub fn step(p: &Params, s: &mut State, target_rot: Quat, target_pos: Vec3, comp_acc: Vec3, down: Vec3, dt: f32) -> Pose {
    if !s.live || !s.rot.is_finite() {
        s.reset(target_rot);
    }
    let joint = target_pos + target_rot * p.joint;
    // The joint's acceleration (the animation carrying it), from the last two frames.
    // (No acceleration until two velocities exist: a reset never kicks the body.)
    let mut joint_acc = Vec3::ZERO;
    if dt > 1e-5 {
        let v = s.joint_prev.map(|(x, _)| (joint - x) / dt);
        if let (Some(v), Some((_, Some(v0)))) = (v, s.joint_prev) {
            joint_acc = ((v - v0) / dt).clamp_length_max(MAX_ACC);
        }
        s.joint_prev = Some((joint, v));
    }
    let comp = (comp_acc * p.acc_scale).clamp(-p.acc_clamp, p.acc_clamp).clamp_length_max(MAX_ACC);
    // The field the centre of mass feels in the (accelerating) joint's frame.
    let field = down * (GRAVITY * p.gravity_scale) - joint_acc - comp;
    let from = s.target_prev.unwrap_or(target_rot);
    let n = ((dt / SUBSTEP).ceil() as u32).clamp(1, MAX_SUBSTEPS);
    let h = (dt / n as f32).min(SUBSTEP);
    let keep = (1.0 - p.damping).powf(h);
    let k = 1.0 - (1.0 - p.bias).powf(h * 60.0);
    for i in 1..=n {
        let tgt = from.slerp(target_rot, i as f32 / n as f32);
        // Centre of mass relative to the joint, and the inertia about the joint (parallel axis).
        let c = -(s.rot * p.joint);
        let r = Mat3::from_quat(s.rot);
        let inertia = r * Mat3::from_diagonal(p.inertia) * r.transpose() + (Mat3::from_diagonal(Vec3::splat(c.length_squared())) - outer(c, c));
        let mut torque = c.cross(field);
        if p.spring > 0.0 {
            torque -= p.spring * log(s.rot * tgt.inverse());
        }
        let det = inertia.determinant();
        let acc = if det.abs() > 1e-12 { inertia.inverse() * torque } else { Vec3::ZERO };
        s.spin = ((s.spin + acc * h) * keep).clamp_length_max(MAX_SPIN);
        s.rot = (Quat::from_scaled_axis(s.spin * h) * s.rot).normalize();
        // Limits in the animated bone's frame.
        let rel = log(tgt.inverse() * s.rot);
        let (rel2, push) = limit(p, rel, k);
        if push != Vec3::ZERO {
            s.rot = (tgt * Quat::from_scaled_axis(rel2)).normalize();
            // Remove the spin carrying the body further out (inelastic stop at the limit).
            let mut local = tgt.inverse() * s.spin;
            for a in 0..3 {
                if push[a] != 0.0 && local[a] * push[a] < 0.0 {
                    local[a] = 0.0;
                }
            }
            if p.cone.is_some() {
                let d = -push;
                let out = local.dot(d);
                if out > 0.0 {
                    local -= d * out;
                }
            }
            s.spin = tgt * local;
        }
    }
    s.target_prev = Some(target_rot);
    if !s.rot.is_finite() || !s.spin.is_finite() {
        s.reset(target_rot);
    }
    let rot = target_rot.slerp(s.rot, p.alpha).normalize();
    Pose { rot, origin: joint - rot * p.joint }
}

fn outer(a: Vec3, b: Vec3) -> Mat3 {
    Mat3::from_cols(a * b.x, a * b.y, a * b.z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::decode::animdyn::LinearLimit;

    fn node() -> DynNode {
        DynNode {
            node: "n".into(),
            bound_bone: "b".into(),
            chain_end: None,
            box_extents: [10.0, 10.0, 10.0],
            joint_offset: [-10.0, 0.0, 0.0],
            gravity_scale: 1.0,
            linear_spring: None,
            angular_spring: None,
            linear_damping: None,
            angular_damping: None,
            angular_bias: None,
            linear_types: [LinearLimit::Limited; 3],
            linear_min: [0.0; 3],
            linear_max: [0.0; 3],
            cone: None,
            angular_min: [-30.0; 3],
            angular_max: [30.0; 3],
            acc_scale: [1.0; 3],
            acc_clamp: [100000.0; 3],
            alpha: 1.0,
            sim_space: "Component".into(),
            wind: false,
            lod_threshold: -1,
        }
    }

    const DOWN: Vec3 = Vec3::NEG_Y;

    /// A bone hanging straight down (its +X along -Y) is in equilibrium: it stays put.
    #[test]
    fn hanging_body_at_rest_stays_at_rest() {
        let p = Params::from_hl(&node());
        let mut s = State::default();
        let target = Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2); // +X -> -Y
        let mut last = Pose { rot: target, origin: Vec3::ZERO };
        for _ in 0..600 {
            last = step(&p, &mut s, target, Vec3::new(0.0, 1.0, 0.0), Vec3::ZERO, DOWN, 1.0 / 60.0);
        }
        assert!(last.rot.angle_between(target) < 1e-3, "drifted {}", last.rot.angle_between(target));
        assert!((last.origin - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-3);
    }

    /// A horizontal body swings down under gravity, stops at HL's limit (+ the soft slack), and
    /// settles there without blowing up.
    #[test]
    fn gravity_swings_into_the_limit_and_settles() {
        let p = Params::from_hl(&node());
        let mut s = State::default();
        let target = Quat::IDENTITY; // +X horizontal
        let mut max_dev: f32 = 0.0;
        let mut pose = Pose { rot: target, origin: Vec3::ZERO };
        for _ in 0..600 {
            pose = step(&p, &mut s, target, Vec3::ZERO, Vec3::ZERO, DOWN, 1.0 / 60.0);
            max_dev = max_dev.max(pose.rot.angle_between(target));
        }
        let limit = 30f32.to_radians();
        assert!(max_dev > limit * 0.8, "never swung ({max_dev})");
        assert!(max_dev <= limit * 3f32.sqrt() + LIMIT_SLACK + 1e-3, "past the hard cap ({max_dev})");
        // Tip went down.
        assert!((pose.rot * Vec3::X).y < -0.2);
        assert!(s.spin.length() < 0.05, "still moving {}", s.spin.length());
    }

    /// Damping: a free pendulum knocked by a start/stop of the component loses its energy.
    #[test]
    fn pendulum_settles_after_a_kick() {
        let mut n = node();
        n.angular_min = [-80.0; 3];
        n.angular_max = [80.0; 3];
        let p = Params::from_hl(&n);
        let mut s = State::default();
        let target = Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2);
        for i in 0..900 {
            let acc = if i < 10 { Vec3::new(20.0, 0.0, 0.0) } else { Vec3::ZERO };
            step(&p, &mut s, target, Vec3::ZERO, acc, DOWN, 1.0 / 60.0);
            if i == 12 {
                assert!(s.rot.angle_between(target) > 0.05, "the kick did nothing");
            }
        }
        assert!(s.rot.angle_between(target) < 0.02, "not settled: {}", s.rot.angle_between(target));
    }

    /// Angular springs pull the body back to the animated pose.
    #[test]
    fn spring_returns_to_the_animated_pose() {
        let mut n = node();
        n.gravity_scale = 0.0;
        n.angular_spring = Some(300.0);
        n.joint_offset = [-1.0, 0.0, 0.0];
        let p = Params::from_hl(&n);
        let mut s = State::default();
        s.reset(Quat::IDENTITY);
        s.rot = Quat::from_rotation_y(0.4);
        for _ in 0..900 {
            step(&p, &mut s, Quat::IDENTITY, Vec3::ZERO, Vec3::ZERO, DOWN, 1.0 / 60.0);
        }
        assert!(s.rot.angle_between(Quat::IDENTITY) < 0.01, "{}", s.rot.angle_between(Quat::IDENTITY));
    }

    /// Locked axes (HL hair: limits 0) only let the body lag a little behind a turning parent.
    #[test]
    fn locked_body_lags_but_follows() {
        let mut n = node();
        n.angular_min = [0.0; 3];
        n.angular_max = [0.0; 3];
        n.joint_offset = [-1.0, 0.0, 0.0];
        n.angular_damping = Some(0.99);
        let p = Params::from_hl(&n);
        let mut s = State::default();
        let mut worst: f32 = 0.0;
        let mut target = Quat::IDENTITY;
        for i in 0..240 {
            target = Quat::from_rotation_y((i as f32 * 0.05).min(3.0));
            let pose = step(&p, &mut s, target, Vec3::ZERO, Vec3::ZERO, DOWN, 1.0 / 60.0);
            worst = worst.max(pose.rot.angle_between(target));
        }
        assert!(worst <= LIMIT_SLACK + 1e-3, "lagged {worst}");
        assert!(s.rot.angle_between(target) < 0.1, "did not catch up: {}", s.rot.angle_between(target));
    }

    /// Hitches, absurd accelerations and NaN inputs stay bounded and finite.
    #[test]
    fn never_explodes() {
        let p = Params::from_hl(&node());
        let mut s = State::default();
        let mut pos = Vec3::ZERO;
        for i in 0..400 {
            pos += Vec3::new(if i % 2 == 0 { 50.0 } else { -50.0 }, 0.0, 0.0);
            let dt = if i % 37 == 0 { 0.5 } else { 1.0 / 60.0 };
            let acc = if i % 5 == 0 { Vec3::splat(1e6) } else { Vec3::ZERO };
            let pose = step(&p, &mut s, Quat::from_rotation_x(i as f32 * 0.3), pos, acc, DOWN, dt);
            assert!(pose.rot.is_finite() && pose.origin.is_finite());
            assert!(s.spin.length() <= MAX_SPIN + 1e-3);
        }
        let pose = step(&p, &mut s, Quat::IDENTITY, Vec3::new(f32::NAN, 0.0, 0.0), Vec3::ZERO, DOWN, 1.0 / 60.0);
        let _ = pose;
        let pose = step(&p, &mut s, Quat::IDENTITY, Vec3::ZERO, Vec3::ZERO, DOWN, 1.0 / 60.0);
        assert!(pose.rot.is_finite());
    }

    /// UE -> glTF conversion: Y/Z swap, angular limits mirrored.
    #[test]
    fn hl_values_convert_to_gltf_axes() {
        let mut n = node();
        n.joint_offset = [-10.0, 2.0, 3.0];
        n.angular_min = [-5.0, -10.0, -20.0];
        n.angular_max = [1.0, 2.0, 3.0];
        let p = Params::from_hl(&n);
        assert!((p.joint - Vec3::new(-0.1, 0.03, 0.02)).length() < 1e-6);
        assert!((p.ang_min - Vec3::new(-1.0, -3.0, -2.0).map(f32::to_radians)).length() < 1e-6);
        assert!((p.ang_max - Vec3::new(5.0, 20.0, 10.0).map(f32::to_radians)).length() < 1e-6);
    }
}
