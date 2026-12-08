//! Name-based clip retargeting (shared by the viewer and the state machine).
//!
//! Bevy's glTF loader keys each curve by the hash of the node-name *path* from
//! the file's scene root. Clips converted from separate files may have
//! different roots, so we re-key every curve by the leaf joint NAME alone
//! ([`bone_id`]) and give every named node of the rig the same id.

use std::collections::{HashMap, HashSet};

use bevy::{
    animation::{AnimationTargetId, animated_field},
    gltf::GltfNode,
    prelude::*,
};

use super::def::RootMotion;

/// Name-only target id; must match on both the skeleton and the clips.
pub fn bone_id(name: &str) -> AnimationTargetId {
    AnimationTargetId::from_iter(["openhl-bone", name])
}

/// Maps each of a glb's path-based target ids to the leaf node name, mirroring
/// the glTF loader (path = names from a scene root node down to the node).
pub fn target_names(gltf: &Gltf, nodes: &Assets<GltfNode>) -> HashMap<AnimationTargetId, String> {
    let all: Vec<&GltfNode> = gltf.nodes.iter().filter_map(|h| nodes.get(h)).collect();
    let by_index: HashMap<usize, &GltfNode> = all.iter().map(|n| (n.index, *n)).collect();
    let child_ids: HashSet<usize> = all
        .iter()
        .flat_map(|n| n.children.iter().filter_map(|h| nodes.get(h).map(|c| c.index)))
        .collect();
    let mut out = HashMap::new();
    let mut stack: Vec<(usize, Vec<String>)> = all
        .iter()
        .filter(|n| !child_ids.contains(&n.index))
        .map(|n| (n.index, vec![]))
        .collect();
    let mut seen = HashSet::new();
    while let Some((idx, mut path)) = stack.pop() {
        if !seen.insert(idx) {
            continue;
        }
        let Some(node) = by_index.get(&idx) else { continue };
        path.push(node.name.clone());
        out.insert(AnimationTargetId::from_iter(path.iter()), node.name.clone());
        for c in node.children.iter().filter_map(|h| nodes.get(h)) {
            stack.push((c.index, path.clone()));
        }
    }
    out
}

/// Re-keys `clip`'s curves from path ids to [`bone_id`]s using `map`
/// (from [`target_names`]). Returns (tracks re-keyed, tracks unresolved).
pub fn retarget_clip(clip: &mut AnimationClip, map: &HashMap<AnimationTargetId, String>) -> (usize, usize) {
    let old = std::mem::take(clip.curves_mut());
    let (mut hit, mut unknown) = (0, 0);
    for (id, curves) in old {
        match map.get(&id) {
            Some(bone) => {
                hit += 1;
                clip.curves_mut().entry(bone_id(bone)).or_default().extend(curves);
            }
            None => unknown += 1,
        }
    }
    (hit, unknown)
}

/// Does any track of `clip` change over its length? Each curve is sampled at 9 points across its
/// domain and compared with its first sample (rotations by quaternion distance, translations and
/// scales by 0.01 mm). A track of a type this does not know counts as moving. A clip with no
/// tracks does not move.
pub fn clip_has_motion(clip: &AnimationClip) -> bool {
    clip.curves().values().flatten().any(curve_moves)
}

/// Does the clip move the bone `name` (any of its tracks changes)? `None`: no track for it.
pub fn bone_has_motion(clip: &AnimationClip, name: &str) -> Option<bool> {
    clip.curves_for_target(bone_id(name)).map(|cs| cs.iter().any(curve_moves))
}

fn curve_moves(c: &bevy::animation::VariableCurve) -> bool {
    let d = c.0.domain();
    let (a, b) = (if d.has_finite_start() { d.start() } else { 0.0 }, if d.has_finite_end() { d.end() } else { 0.0 });
    if b <= a {
        return false;
    }
    let at = |i: usize| c.0.sample_clamped(a + (b - a) * i as f32 / 8.0);
    let first = at(0);
    (1..=8).any(|i| {
        let v = at(i);
        if let (Some(x), Some(y)) = (first.downcast_ref::<Vec3>(), v.downcast_ref::<Vec3>()) {
            !x.abs_diff_eq(*y, 1e-5)
        } else if let (Some(x), Some(y)) = (first.downcast_ref::<Quat>(), v.downcast_ref::<Quat>()) {
            // q and -q are the same rotation.
            x.dot(*y).abs() < 1.0 - 1e-7
        } else {
            true
        }
    })
}

/// A curve with keys over a time span; a constant one (`ConstantCurve`) is defined everywhere.
fn is_keyed(d: &Interval) -> bool {
    d.has_finite_start() && d.has_finite_end()
}

/// Root-bone translation measured before stripping.
#[derive(Debug, Clone, Copy, Default)]
pub struct RootTravel {
    /// End minus start position of the root bone.
    pub displacement: Vec3,
    /// Lowest / highest root Y over the clip.
    pub min_y: f32,
    pub max_y: f32,
    pub duration: f32,
    /// Whether the clip has a translation track on the root bone at all.
    pub found: bool,
}

impl RootTravel {
    /// Horizontal (X/Z) speed in m/s.
    pub fn horizontal_speed(&self) -> f32 {
        if self.duration > 0.0 {
            Vec2::new(self.displacement.x, self.displacement.z).length() / self.duration
        } else {
            0.0
        }
    }
}

/// Measures the root bone's translation track (on an already retargeted clip)
/// and pins it per `mode`. The replacement curve is resampled at 60 Hz, which
/// reproduces hlconv's 30 fps linear keys exactly.
pub fn strip_root_motion(clip: &mut AnimationClip, root_bone: &str, mode: RootMotion) -> RootTravel {
    let translation = animated_field!(Transform::translation);
    let tid = translation.evaluator_id();
    let mut out = RootTravel {
        duration: clip.duration(),
        ..default()
    };
    let Some(curves) = clip.curves_mut().get_mut(&bone_id(root_bone)) else {
        return out;
    };
    let Some(curve) = curves.iter_mut().find(|c| c.0.evaluator_id() == tid) else {
        return out;
    };
    let domain = curve.0.domain();
    if !is_keyed(&domain) {
        // A constant track (one key, or collapsed as read, `super::clipmem`): nothing travels and
        // nothing moves to pin.
        let Ok(v) = curve.0.sample_clamped(0.0).downcast::<Vec3>().map(|b| *b) else { return out };
        out.found = true;
        (out.min_y, out.max_y) = (v.y, v.y);
        if mode == RootMotion::Lock {
            curves.retain(|c| c.0.evaluator_id() != tid);
        }
        return out;
    }
    let (start, end) = (
        if domain.has_finite_start() { domain.start() } else { 0.0 },
        if domain.has_finite_end() { domain.end() } else { 0.0 },
    );
    let sample = |t: f32| curve.0.sample_clamped(t).downcast::<Vec3>().map(|b| *b).ok();
    let (Some(first), Some(last)) = (sample(start), sample(end)) else {
        return out;
    };
    out.found = true;
    out.displacement = last - first;
    let n = (((end - start) * 60.0).ceil() as usize).max(1);
    let mut keys = Vec::with_capacity(n + 1);
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for i in 0..=n {
        let t = start + (end - start) * i as f32 / n as f32;
        let v = sample(t).unwrap_or(first);
        lo = lo.min(v.y);
        hi = hi.max(v.y);
        keys.push((t, v));
    }
    out.min_y = lo;
    out.max_y = hi;
    if mode == RootMotion::Keep {
        return out;
    }
    if mode == RootMotion::Lock {
        curves.retain(|c| c.0.evaluator_id() != tid);
        return out;
    }
    for (_, v) in &mut keys {
        v.x = first.x;
        v.z = first.z;
        if mode == RootMotion::StripAll {
            v.y = first.y;
        } else {
            // The root never goes below the floor it started on: HL's character movement ignores
            // root-motion Z and its capsule stands on the ground, so a clip's falling tail (the
            // knockdown Starts drop ~28 m) is never shown. Kept, it sank knocked-down and
            // knocked-out bodies through the floor (owner report, night duel).
            // (A clip that starts in the air may still come down to the floor, 0.)
            v.y = v.y.max(first.y.min(0.0));
        }
    }
    match AnimatableKeyframeCurve::new(keys) {
        Ok(c) => *curve = VariableCurve::new(AnimatableCurve::new(animated_field!(Transform::translation), c)),
        Err(e) => warn!("root motion strip failed on {root_bone}: {e:?}"),
    }
    out
}

/// The pelvis bone names an emote's trunk height is read from (biped `Hips`, UE mannequin `pelvis`).
pub const PELVIS_BONES: [&str; 2] = ["Hips", "pelvis"];

/// The first key of `bone`'s translation track.
pub fn track_start(clip: &AnimationClip, bone: &str) -> Option<Vec3> {
    let translation = animated_field!(Transform::translation);
    let tid = translation.evaluator_id();
    let curve = clip.curves_for_target(bone_id(bone))?.iter().find(|c| c.0.evaluator_id() == tid)?;
    let d = curve.0.domain();
    curve.0.sample_clamped(if d.has_finite_start() { d.start() } else { 0.0 }).downcast::<Vec3>().ok().map(|b| *b)
}

/// Shifts the whole of `bone`'s translation track so it starts at `to`, when it starts more than
/// `min_m` away from it; the clip's own motion relative to its start is kept. Returns the shift
/// applied. HL's ghost clips (`GhostM_WEA_Stand_Bow01`, `_Dance`) hold `Hips` 0.94 m over a
/// standing student's: played on a player, the body rose into the air.
pub fn rebase_track(clip: &mut AnimationClip, bone: &str, to: Vec3, min_m: f32) -> Option<Vec3> {
    let translation = animated_field!(Transform::translation);
    let tid = translation.evaluator_id();
    let curve = clip.curves_mut().get_mut(&bone_id(bone))?.iter_mut().find(|c| c.0.evaluator_id() == tid)?;
    let d = curve.0.domain();
    let (start, end) = (if d.has_finite_start() { d.start() } else { 0.0 }, if d.has_finite_end() { d.end() } else { 0.0 });
    let sample = |t: f32| curve.0.sample_clamped(t).downcast::<Vec3>().map(|b| *b).ok();
    let shift = to - sample(start)?;
    if shift.length() <= min_m {
        return None;
    }
    if !is_keyed(&d) {
        let v = sample(start)? + shift;
        *curve = VariableCurve::new(AnimatableCurve::new(animated_field!(Transform::translation), ConstantCurve::new(Interval::EVERYWHERE, v)));
        return Some(shift);
    }
    let n = (((end - start) * 60.0).ceil() as usize).max(1);
    let keys: Vec<(f32, Vec3)> = (0..=n)
        .filter_map(|i| {
            let t = start + (end - start) * i as f32 / n as f32;
            sample(t).map(|v| (t, v + shift))
        })
        .collect();
    match AnimatableKeyframeCurve::new(keys) {
        Ok(c) => *curve = VariableCurve::new(AnimatableCurve::new(animated_field!(Transform::translation), c)),
        Err(e) => {
            warn!("trunk re-base failed on {bone}: {e:?}");
            return None;
        }
    }
    Some(shift)
}

/// Keeps `bone` on its spot: when its translation track wanders more than `min_m` from its first key
/// across the two axes other than `up` (0 = x, 1 = y, 2 = z), each key loses the track's centred
/// `window_s` average there (less the start), so the quick in-place sway stays and the travel goes.
/// Returns the largest wander before. HL's ghost dance carries `Hips` 1.4 m around the floor with
/// no root motion to strip: played in place, the body danced away from where the player stands.
pub fn keep_track_in_place(clip: &mut AnimationClip, bone: &str, up: usize, window_s: f32, min_m: f32) -> Option<f32> {
    let translation = animated_field!(Transform::translation);
    let tid = translation.evaluator_id();
    let curve = clip.curves_mut().get_mut(&bone_id(bone))?.iter_mut().find(|c| c.0.evaluator_id() == tid)?;
    let d = curve.0.domain();
    let (start, end) = (if d.has_finite_start() { d.start() } else { 0.0 }, if d.has_finite_end() { d.end() } else { 0.0 });
    let n = (((end - start) * 60.0).ceil() as usize).max(1);
    let keys: Vec<(f32, Vec3)> = (0..=n)
        .filter_map(|i| {
            let t = start + (end - start) * i as f32 / n as f32;
            curve.0.sample_clamped(t).downcast::<Vec3>().ok().map(|v| (t, *v))
        })
        .collect();
    let first = keys.first()?.1;
    let flat = |v: Vec3| {
        let mut v = v;
        v[up] = 0.0;
        v
    };
    let wander = keys.iter().map(|(_, v)| flat(*v - first).length()).fold(0.0, f32::max);
    if wander <= min_m {
        return None;
    }
    // Keys are evenly spaced: the window is `r` keys either side, its mean from running sums.
    let r = ((window_s * 0.5) / ((end - start) / n as f32).max(1e-4)).round() as usize;
    let mut sums = vec![Vec3::ZERO];
    for (_, v) in &keys {
        sums.push(*sums.last().unwrap() + *v);
    }
    let kept: Vec<(f32, Vec3)> = keys
        .iter()
        .enumerate()
        .map(|(i, &(t, v))| {
            let (a, b) = (i.saturating_sub(r), (i + r + 1).min(keys.len()));
            let mean = (sums[b] - sums[a]) / (b - a) as f32;
            (t, v - flat(mean - first))
        })
        .collect();
    match AnimatableKeyframeCurve::new(kept) {
        Ok(c) => *curve = VariableCurve::new(AnimatableCurve::new(animated_field!(Transform::translation), c)),
        Err(e) => {
            warn!("keep in place failed on {bone}: {e:?}");
            return None;
        }
    }
    Some(wander)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trailer shoot: the `bow` emote (HL's ghost bow) lifted the player 0.94 m. Re-based onto the
    /// standing trunk, the track starts there and keeps its own dip; a clip already standing is
    /// left alone.
    #[test]
    fn rebase_puts_a_hovering_trunk_on_the_stance() {
        let translation = animated_field!(Transform::translation);
        let ghost: Vec<(f32, Vec3)> = (0..=8).map(|i| (i as f32 / 3.0, Vec3::new(0.0, 0.0, -1.889 - 0.04 * (i as f32 / 8.0 * std::f32::consts::PI).sin()))).collect();
        let mut bow = AnimationClip::default();
        bow.add_curve_to_target(bone_id("Hips"), AnimatableCurve::new(translation.clone(), AnimatableKeyframeCurve::new(ghost).unwrap()));
        let stance = Vec3::new(0.0, -0.06, -0.949);
        let shift = rebase_track(&mut bow, "Hips", stance, 0.25).expect("re-based");
        assert!((shift.z - 0.94).abs() < 0.01, "{shift}");
        assert!(track_start(&bow, "Hips").unwrap().distance(stance) < 1e-4);
        let tid = translation.evaluator_id();
        let curve = bow.curves_for_target(bone_id("Hips")).unwrap().iter().find(|c| c.0.evaluator_id() == tid).unwrap();
        let mid = *curve.0.sample_clamped(4.0 / 3.0).downcast::<Vec3>().unwrap();
        assert!((mid.z - (-0.949 - 0.04)).abs() < 0.005, "the bow's own dip is kept: {mid}");
        let mut standing = AnimationClip::default();
        standing.add_curve_to_target(bone_id("Hips"), AnimatableCurve::new(translation, AnimatableKeyframeCurve::new([(0.0, Vec3::new(0.0, 0.012, -0.983)), (1.0, Vec3::new(0.0, 0.012, -0.983))]).unwrap()));
        assert_eq!(rebase_track(&mut standing, "Hips", stance, 0.25), None);
        assert_eq!(rebase_track(&mut standing, "Spine1", stance, 0.25), None, "no track");
    }

    /// rc188 window check: the dance (HL's ghost dance) carried the body 1-1.5 m off the player's spot
    /// on its `Hips` track. Kept in place, the travel goes but the sway and the vertical bob stay; the
    /// bow, which barely leaves its spot, is left alone.
    #[test]
    fn keep_in_place_strips_the_travel_and_keeps_the_sway() {
        let translation = animated_field!(Transform::translation);
        let tid = translation.evaluator_id();
        let pose = |t: f32| Vec3::new(0.12 * t + 0.08 * (std::f32::consts::TAU * t).sin(), 0.05 * t, -0.95 + 0.05 * (std::f32::consts::TAU * t).cos());
        let mut dance = AnimationClip::default();
        dance.add_curve_to_target(bone_id("Hips"), AnimatableCurve::new(translation.clone(), AnimatableKeyframeCurve::new((0..=360).map(|i| (i as f32 / 30.0, pose(i as f32 / 30.0)))).unwrap()));
        let wander = keep_track_in_place(&mut dance, "Hips", 2, 1.0, 0.25).expect("kept in place");
        assert!(wander > 1.4, "{wander}");
        let curve = dance.curves_for_target(bone_id("Hips")).unwrap().iter().find(|c| c.0.evaluator_id() == tid).unwrap();
        let (mut far, mut sway) = (0.0f32, 0.0f32);
        for i in 0..=120 {
            let t = i as f32 * 0.1;
            let v = *curve.0.sample_clamped(t).downcast::<Vec3>().unwrap();
            far = far.max(Vec2::new(v.x - pose(0.0).x, v.y - pose(0.0).y).length());
            sway = sway.max((v.x - pose(0.0).x).abs());
            assert!((v.z - pose(t).z).abs() < 1e-4, "the bob is kept at {t} s");
        }
        assert!(far < 0.15, "stays on its spot: {far}");
        assert!(sway > 0.04, "the sway stays: {sway}");
        let mut bow = AnimationClip::default();
        bow.add_curve_to_target(bone_id("Hips"), AnimatableCurve::new(translation, AnimatableKeyframeCurve::new((0..=8).map(|i| (i as f32 / 3.0, Vec3::new(0.1 * (i as f32 / 8.0 * std::f32::consts::PI).sin(), 0.0, -0.95)))).unwrap()));
        assert_eq!(keep_track_in_place(&mut bow, "Hips", 2, 1.0, 0.25), None);
        assert_eq!(keep_track_in_place(&mut bow, "Spine1", 2, 1.0, 0.25), None, "no track");
    }

    /// Owner report (night duel): HL's `Knockdown_Bwd_Start` root rises 1.25 m, comes back to the
    /// floor at 0.584 s, then keeps falling (-28.9 m at 3.3 s). Stripped, the root must never go
    /// below the floor, but the launch arc stays.
    #[test]
    fn static_pose_clip_has_no_motion_and_a_sway_has() {
        let translation = animated_field!(Transform::translation);
        let rotation = animated_field!(Transform::rotation);
        let q = Quat::from_rotation_y(0.4);
        // HL's broom clips: 6 identical keys over 1/6 s.
        let mut still = AnimationClip::default();
        still.add_curve_to_target(bone_id("broomSocket"), AnimatableCurve::new(translation.clone(), AnimatableKeyframeCurve::new((0..6).map(|i| (i as f32 / 30.0, Vec3::new(0.0, -0.15, -0.2)))).unwrap()));
        still.add_curve_to_target(bone_id("bristles_01"), AnimatableCurve::new(rotation.clone(), AnimatableKeyframeCurve::new((0..6).map(|i| (i as f32 / 30.0, if i % 2 == 0 { q } else { -q }))).unwrap()));
        assert!(!clip_has_motion(&still));
        assert!(!clip_has_motion(&AnimationClip::default()));
        let mut sway = AnimationClip::default();
        sway.add_curve_to_target(bone_id("bristles_01"), AnimatableCurve::new(rotation, AnimatableKeyframeCurve::new((0..6).map(|i| (i as f32 / 30.0, Quat::from_rotation_y(0.4 + 0.02 * i as f32)))).unwrap()));
        assert!(clip_has_motion(&sway));
        let mut slide = AnimationClip::default();
        slide.add_curve_to_target(bone_id("x"), AnimatableCurve::new(translation, AnimatableKeyframeCurve::new((0..6).map(|i| (i as f32 / 30.0, Vec3::X * 0.01 * i as f32))).unwrap()));
        assert!(clip_has_motion(&slide));
        // Per bone: the broom turbo case (a still trunk while other bones move).
        assert_eq!(bone_has_motion(&sway, "bristles_01"), Some(true));
        assert_eq!(bone_has_motion(&still, "broomSocket"), Some(false));
        assert_eq!(bone_has_motion(&sway, "Spine1"), None);
    }

    /// A constant track (collapsed as read, `super::super::clipmem`): the root measures no travel and
    /// stays (a lock still drops it), a hovering trunk is still re-based, a still one is kept in place.
    #[test]
    fn constant_tracks_strip_and_rebase() {
        let translation = animated_field!(Transform::translation);
        let tid = translation.evaluator_id();
        let constant = |v: Vec3| AnimatableCurve::new(translation.clone(), ConstantCurve::new(Interval::EVERYWHERE, v));
        let mut clip = AnimationClip::default();
        clip.add_curve_to_target(bone_id("Reference"), constant(Vec3::new(0.0, 0.3, 0.0)));
        clip.add_curve_to_target(bone_id("Hips"), constant(Vec3::new(0.0, 0.0, -1.89)));
        let t = strip_root_motion(&mut clip, "Reference", RootMotion::Strip);
        assert!(t.found && t.displacement == Vec3::ZERO && t.min_y == 0.3 && t.max_y == 0.3);
        assert_eq!(track_start(&clip, "Reference"), Some(Vec3::new(0.0, 0.3, 0.0)));
        let shift = rebase_track(&mut clip, "Hips", Vec3::new(0.0, 0.0, -0.95), 0.25).expect("re-based");
        assert!((shift.z - 0.94).abs() < 1e-4);
        let hips = clip.curves_for_target(bone_id("Hips")).unwrap().iter().find(|c| c.0.evaluator_id() == tid).unwrap();
        assert!(hips.0.sample_clamped(1.0).downcast_ref::<Vec3>().unwrap().distance(Vec3::new(0.0, 0.0, -0.95)) < 1e-4);
        assert_eq!(keep_track_in_place(&mut clip, "Hips", 2, 1.0, 0.25), None);
        strip_root_motion(&mut clip, "Reference", RootMotion::Lock);
        assert_eq!(track_start(&clip, "Reference"), None, "locked: the track goes");
    }

    #[test]
    fn strip_never_sinks_below_the_floor() {
        let keys: Vec<(f32, Vec3)> = (0..=33).map(|i| {
            let t = i as f32 * 0.1;
            let y = if t <= 0.4 { 1.25 * t / 0.4 } else { 1.25 - (t - 0.4) * 10.6 };
            (t, Vec3::new(0.0, y, -1.5 * t))
        }).collect();
        let mut clip = AnimationClip::default();
        clip.add_curve_to_target(bone_id("Reference"), AnimatableCurve::new(animated_field!(Transform::translation), AnimatableKeyframeCurve::new(keys).unwrap()));
        let t = strip_root_motion(&mut clip, "Reference", RootMotion::Strip);
        assert!(t.found && t.min_y < -25.0, "measured before stripping: {}", t.min_y);
        let translation = animated_field!(Transform::translation);
        let tid = translation.evaluator_id();
        let curve = clip.curves().get(&bone_id("Reference")).unwrap().iter().find(|c| c.0.evaluator_id() == tid).unwrap();
        let mut peak = 0.0f32;
        for i in 0..=330 {
            let v = *curve.0.sample_clamped(i as f32 * 0.01).downcast::<Vec3>().unwrap();
            assert!(v.y >= -1e-4, "root below the floor at {} s: {}", i as f32 * 0.01, v.y);
            assert!(v.x.abs() < 1e-4 && v.z.abs() < 1e-4, "x/z pinned");
            peak = peak.max(v.y);
        }
        assert!(peak > 1.2, "the launch arc is kept");
    }
}
