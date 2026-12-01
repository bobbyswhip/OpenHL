//! HL's robe "cloth joints" (research: docs/design/M4-customization.md, "Robe cloth").
//!
//! A robe mesh (`*_ClothJoint`) carries five extra joints that the biped skeleton lacks:
//! `Hips_Cloth`, `LeftUpLeg_Cloth`, `LeftLeg_Cloth`, `RightUpLeg_Cloth`, `RightLeg_Cloth`. HL animates them
//! with a secondary AnimBP, `/Game/RiggedObjects/Characters/Human/Clothing/ABP_Robe_ClothJoints_Base`:
//! `CopyPoseFromMesh` (root `Reference`), then one **Constraint** node per cloth joint
//! (`BoneToModify = X_Cloth`, `TargetBone = X`, `Offset_RefPose`, rotation only, all three axes, weight 1,
//! alpha 1), then `LookAt` nodes on the same joints (alpha = `ClothTargetAlpha`, off by default) and a
//! Chaos **cloth interactor** (tether / bending stiffness, velocity scales) that parameterises the robe's
//! cloth simulation. So the robe skirt follows the legs through those constraints: the joints are NOT a
//! chain a spring simulation could drive (there are no panel bones; the panels are cloth-sim vertices
//! skinned to these five joints), and without the constraint the cloth legs stay at the rest pose while the
//! real legs swing, which is exactly "the legs walk straight through the coat".
//!
//! This module is the constraint: every frame, after animation and before transform propagation, each
//! cloth joint takes its target's animated component-space rotation, offset by their rest-pose
//! difference, expressed in its parent's frame. Deterministic, a handful of quaternion products per robed
//! character, LOD'd by distance.

use bevy::prelude::*;

/// A robe cloth joint following a rig bone (`ABP_Robe_ClothJoints_Base`'s Constraint node).
#[derive(Component, Debug)]
pub struct ClothDrive {
    /// The rig bone it copies (`Hips` for `Hips_Cloth`, ...).
    pub target: Entity,
    /// Rest-pose rotation of the target's frame relative to this joint's (`target_ref^-1 * joint_ref`, component space).
    pub offset: Quat,
    /// Evaluation order in the chain (0 `Hips_Cloth`, 1 `*UpLeg_Cloth`, 2 `*Leg_Cloth`).
    pub order: u8,
    /// The LookAt node on this joint while riding: its aim axis (joint space, glTF) and which
    /// `ClothMountTargets` socket it aims at ([`TARGET_SOCKETS`] index).
    pub aim: Vec3,
    pub side: u8,
}

/// The creature's / broom's cloth-target sockets (`ClothMountTargets`: left, right, hips).
pub const TARGET_SOCKETS: [&str; 3] = ["LeftClothTargetSocket", "RightClothTargetSocket", "HipsClothTargetSocket"];

/// `ABP_Robe_ClothJoints_Base`'s LookAt nodes (alpha `ClothTargetAlpha`, linear, no clamp, no look-up
/// axis): `LeftUpLeg_Cloth` / `LeftLeg_Cloth` aim local +X at `ClothTargetLeft`, the right ones -X at
/// `ClothTargetRight`, `Hips_Cloth` +Y at `ClothTargetHips`. UE bone axes in glTF joint space (the
/// exporter's `(x, z, y)` swap, as `animdyn::clothsim::gl`).
pub fn cloth_aim(target: &str) -> (Vec3, u8) {
    if target == "Hips" {
        (Vec3::Z, 2)
    } else if target.starts_with("Right") {
        (Vec3::NEG_X, 1)
    } else {
        (Vec3::X, 0)
    }
}

/// The rig bone a cloth joint follows (`LeftLeg_Cloth` -> `LeftLeg`) and its chain order.
pub fn cloth_target(joint: &str) -> Option<(&str, u8)> {
    let t = joint.strip_suffix("_Cloth")?;
    let order = if t == "Hips" {
        0
    } else if t.ends_with("UpLeg") {
        1
    } else {
        2
    };
    (!t.is_empty()).then_some((t, order))
}

/// Rest-pose component-space rotation of `joint` (a cloth joint, not yet re-parented in the ECS):
/// its local rotations up to the first ancestor the rig has a rest pose for.
pub fn rest_component_rot(joint: Entity, parent_of: impl Fn(Entity) -> Option<Entity>, local_rot: impl Fn(Entity) -> Quat, rig_rest_rot: impl Fn(Entity) -> Option<Quat>) -> Quat {
    let (mut acc, mut cur) = (Quat::IDENTITY, joint);
    for _ in 0..16 {
        if let Some(r) = rig_rest_rot(cur) {
            return r * acc;
        }
        acc = local_rot(cur) * acc;
        match parent_of(cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    acc
}

/// Component-space (root-relative) rotation of `e`: its parents' local rotations, root first.
fn component_rot(e: Entity, parents: &Query<&ChildOf>, tf: &Query<&mut Transform>) -> Option<Quat> {
    let mut q = Quat::IDENTITY;
    let mut cur = e;
    for _ in 0..40 {
        q = tf.get(cur).ok()?.rotation * q;
        match parents.get(cur) {
            Ok(p) => cur = p.parent(),
            Err(_) => return Some(q),
        }
    }
    None
}

/// Binds `joint` (a robe piece joint, named `X_Cloth`) to its constraint: the rig bone `X` it follows.
/// Call at bind time, while the piece's own skeleton is still at its rest pose. `true` if attached.
pub fn attach(
    commands: &mut Commands,
    joint: Entity,
    name: &str,
    bones: &std::collections::HashMap<String, Entity>,
    rest: &std::collections::HashMap<String, Mat4>,
    parents: &Query<&ChildOf>,
    names: &Query<&Name>,
    transforms: &Query<&Transform>,
) -> bool {
    let Some((target_name, order)) = cloth_target(name) else { return false };
    let (Some(&target), Some(trest)) = (bones.get(target_name), rest.get(target_name)) else { return false };
    let rot = |m: &Mat4| m.to_scale_rotation_translation().1;
    let joint_rest = rest_component_rot(
        joint,
        |e| parents.get(e).ok().map(|p| p.parent()),
        |e| transforms.get(e).map_or(Quat::IDENTITY, |t| t.rotation),
        |e| {
            let n = names.get(e).ok()?;
            rest.get(n.as_str()).or_else(|| rest.get(&format!("SKT_{}", n.as_str()))).map(rot)
        },
    );
    let (aim, side) = cloth_aim(target_name);
    commands.entity(joint).try_insert(ClothDrive { target, offset: (rot(trest).inverse() * joint_rest).normalize(), order, aim, side });
    true
}

/// World (top-level) affine of `e` from this frame's local transforms (before propagation).
fn world_affine(e: Entity, parents: &Query<&ChildOf>, tf: &Query<&mut Transform>) -> Option<bevy::math::Affine3A> {
    let mut m = bevy::math::Affine3A::IDENTITY;
    let mut cur = e;
    for _ in 0..48 {
        m = tf.get(cur).ok()?.compute_affine() * m;
        match parents.get(cur) {
            Ok(p) => cur = p.parent(),
            Err(_) => return Some(m),
        }
    }
    None
}

/// Seconds `ClothTargetAlpha` takes to blend fully in or out (an interpretation: the AnimBP eases
/// `ClothTargetAlpha` towards `ClothTargetAlphaDesired` in script we do not run).
const TARGET_BLEND_S: f32 = 0.3;

/// A rider's cloth targets: what it rides, its cloth joints and the target sockets, and the alpha.
#[derive(Default)]
pub struct Ride {
    root: Option<Entity>,
    alpha: f32,
    joints: Vec<Entity>,
    sockets: [Option<Entity>; 3],
}

/// Per rider visual (an owner of a `ClothMount`).
#[derive(Default)]
pub struct Rides(std::collections::HashMap<Entity, Ride>);

/// Farther than this (m) from the camera a cloth joint keeps its last pose; between `NEAR` and `FAR` it is
/// evaluated every other frame.
const NEAR_M: f32 = 25.0;
const FAR_M: f32 = 70.0;

/// The Constraint nodes of `ABP_Robe_ClothJoints_Base`.
///
/// A joint whose target bone and parent were not re-posed since the last run (an NPC rig its animation
/// LOD skipped or froze this frame) keeps its pose: nothing it follows moved, and writing it anyway
/// re-propagated and re-uploaded the robe's skin joints for every robed NPC every frame (npcperf,
/// 2026-10-11). `OPENHL_CLOTH_EVERY_FRAME=1` writes them regardless (the old behaviour).
#[allow(clippy::too_many_arguments)]
pub fn drive_cloth_joints(
    mut frame: Local<u32>,
    mut every_frame: Local<Option<bool>>,
    mut rides: Local<Rides>,
    time: Res<Time>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    drives: Query<(Entity, Ref<ClothDrive>, &GlobalTransform)>,
    mounts: Query<(Entity, &crate::animdyn::cloth::ClothMount)>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    mut tf: Query<&mut Transform>,
) {
    *frame = frame.wrapping_add(1);
    let every_frame = *every_frame.get_or_insert_with(|| std::env::var("OPENHL_CLOTH_EVERY_FRAME").is_ok_and(|v| v == "1")) || crate::anim::npc_perf_old();
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation());
    // Riders: the LookAt nodes aim their cloth joints at what they ride (`ClothMountTargets`),
    // blended by `ClothTargetAlpha` (in while seated, out after).
    let aims = ride_targets(&mut rides, time.delta_secs(), &mounts, &drives, &children, &names, &parents, &tf);
    for order in 0..3u8 {
        for (e, d, gt) in drives.iter().filter(|(_, d, _)| d.order == order) {
            let aim = aims.get(&e).and_then(|(a, t)| t[d.side as usize].map(|t| (*a, t)));
            if let Some(cam) = cam.filter(|_| aim.is_none()) {
                let dist = gt.translation().distance(cam);
                // (Gated by change below, the every-other-frame skip would lose a re-pose that lands
                // on a skipped frame: an NPC rig evaluated every 2nd frame could never be followed.)
                if dist > FAR_M || (every_frame && dist > NEAR_M && (*frame as u64 + e.to_bits()) % 2 == 1) {
                    continue;
                }
            }
            // Re-posed since the last run: the bone it copies, or its parent (a rig bone, or the cloth
            // joint before it in the chain, written earlier in this run).
            if !every_frame && !d.is_added() && aim.is_none() {
                let target_moved = tf.get_mut(d.target).is_ok_and(|m| m.is_changed());
                let parent_moved = parents.get(e).is_ok_and(|p| tf.get_mut(p.parent()).is_ok_and(|m| m.is_changed()));
                if !target_moved && !parent_moved {
                    continue;
                }
            }
            let Some(target) = component_rot(d.target, &parents, &tf) else { continue };
            let Ok(parent) = parents.get(e) else { continue };
            let Some(parent_rot) = component_rot(parent.parent(), &parents, &tf) else { continue };
            let mut want = (target * d.offset).normalize();
            if let Some((alpha, at)) = aim
                && let (Some(pw), Ok(local)) = (world_affine(parent.parent(), &parents, &tf), tf.get(e).map(|t| t.translation))
            {
                want = look_at(want, pw.transform_point3(local), d.aim, at, alpha);
            }
            if let Ok(mut t) = tf.get_mut(e) {
                t.rotation = (parent_rot.inverse() * want).normalize();
            }
        }
    }
}

/// UE's LookAt (`AnimationCore::SolveAim` without a look-up axis or clamp), blended by `alpha`:
/// the world rotation `rot` of a joint at `pos` turned so its `axis` points at `target`.
pub fn look_at(rot: Quat, pos: Vec3, axis: Vec3, target: Vec3, alpha: f32) -> Quat {
    let (Some(from), Some(to)) = ((rot * axis).try_normalize(), (target - pos).try_normalize()) else { return rot };
    let aimed = (Quat::from_rotation_arc(from, to) * rot).normalize();
    rot.slerp(aimed, alpha.clamp(0.0, 1.0)).normalize()
}

/// Per cloth joint of a rider whose `ClothTargetAlpha` is above zero: (alpha, the world positions
/// of the three target sockets).
type Aims = std::collections::HashMap<Entity, (f32, [Option<Vec3>; 3])>;

/// Advances every rider's `ClothTargetAlpha` and gathers its joints' targets ([`Aims`]).
#[allow(clippy::too_many_arguments)]
fn ride_targets(
    rides: &mut Rides,
    dt: f32,
    mounts: &Query<(Entity, &crate::animdyn::cloth::ClothMount)>,
    drives: &Query<(Entity, Ref<ClothDrive>, &GlobalTransform)>,
    children: &Query<&Children>,
    names: &Query<&Name>,
    parents: &Query<&ChildOf>,
    tf: &Query<&mut Transform>,
) -> Aims {
    let mut out = Aims::new();
    if (rides.0.is_empty() && mounts.is_empty()) || !crate::animdyn::cloth::rider_cloth() || !crate::animdyn::cloth::rider_cloth_aim() {
        return out;
    }
    for (owner, m) in mounts.iter() {
        if m.seated || rides.0.contains_key(&owner) {
            let r = rides.0.entry(owner).or_default();
            if r.root != Some(m.root) {
                *r = Ride { root: Some(m.root), alpha: r.alpha, ..default() };
            }
        }
    }
    let step = dt / TARGET_BLEND_S;
    let mut done = vec![];
    for (owner, r) in rides.0.iter_mut() {
        let seated = mounts.get(*owner).is_ok_and(|(_, m)| m.seated && Some(m.root) == r.root);
        r.alpha = (r.alpha + if seated { step } else { -step }).clamp(0.0, 1.0);
        // (Blended fully out: written once more at alpha 0, then dropped.)
        if r.alpha <= 0.0 && !seated {
            done.push(*owner);
        }
        let Some(root) = r.root else { continue };
        if r.joints.is_empty() || r.joints.iter().any(|j| !drives.contains(*j)) {
            r.joints = children.iter_descendants(*owner).filter(|d| drives.contains(*d)).collect();
        }
        if r.sockets.iter().any(|s| s.is_none_or(|s| !names.contains(s))) {
            for d in children.iter_descendants(root) {
                if let Ok(n) = names.get(d)
                    && let Some(k) = TARGET_SOCKETS.iter().position(|s| *s == n.as_str())
                {
                    r.sockets[k] = Some(d);
                }
            }
        }
        let at = r.sockets.map(|s| s.and_then(|s| world_affine(s, parents, tf)).map(|m| Vec3::from(m.translation)));
        for j in &r.joints {
            out.insert(*j, (r.alpha, at));
        }
    }
    for o in done {
        rides.0.remove(&o);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// npcperf: a cloth joint is written when the bone it follows (or its parent) was re-posed, and
    /// left alone otherwise (an NPC rig skipped by animation LOD).
    #[test]
    fn cloth_joints_follow_only_moved_targets() {
        let mut app = App::new();
        app.insert_resource(Time::<()>::default()).add_systems(Update, drive_cloth_joints);
        let w = app.world_mut();
        let hips = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY)).id();
        let leg = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(hips))).id();
        let cloth = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(hips), ClothDrive { target: leg, offset: Quat::IDENTITY, order: 1, aim: Vec3::X, side: 0 })).id();
        app.update();
        app.update();
        // Nothing moved: a marker rotation on the cloth joint survives.
        let marker = Quat::from_rotation_z(0.3);
        app.world_mut().get_mut::<Transform>(cloth).unwrap().rotation = marker;
        app.update();
        app.update();
        assert!(app.world().get::<Transform>(cloth).unwrap().rotation.angle_between(marker) < 1e-6);
        // The leg is re-posed: the cloth joint follows it.
        let pose = Quat::from_rotation_x(0.6);
        app.world_mut().get_mut::<Transform>(leg).unwrap().rotation = pose;
        app.update();
        assert!(app.world().get::<Transform>(cloth).unwrap().rotation.angle_between(pose) < 1e-5);
    }

    /// rc94 rider cloth: seated on a mount, a thigh's cloth joint turns (over `ClothTargetAlpha`'s
    /// blend) to aim its LookAt axis at the creature's `LeftClothTargetSocket`, so the skirt panel
    /// drapes down the flank instead of following the thigh; unseated, it blends back to the thigh.
    #[test]
    fn seated_cloth_joints_aim_at_the_mount() {
        use crate::animdyn::cloth::ClothMount;
        let mut app = App::new();
        app.insert_resource(Time::<()>::default()).add_systems(Update, drive_cloth_joints);
        let w = app.world_mut();
        // The rider: hips at 1 m, the thigh pointing forward (+Z) as when sitting.
        let rider = w.spawn(Transform::IDENTITY).id();
        let hips = w.spawn((Transform::from_xyz(0.0, 1.0, 0.0), ChildOf(rider))).id();
        let thigh_pose = Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2); // local +X -> world +Z
        let leg = w.spawn((Transform::from_rotation(thigh_pose), ChildOf(hips))).id();
        let cloth = w.spawn((Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(hips), ClothDrive { target: leg, offset: Quat::IDENTITY, order: 1, aim: Vec3::X, side: 0 })).id();
        // The creature: its left target socket below and to the left of the hips.
        let mount = w.spawn(Transform::IDENTITY).id();
        w.spawn((Name::new("LeftClothTargetSocket"), Transform::from_xyz(0.3, 0.2, 0.0), ChildOf(mount)));
        w.entity_mut(rider).insert(ClothMount { root: mount, physics: "SK_Test_Rider_Cloth_Physics".into(), seated: true });
        let tick = |app: &mut App| {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
            app.update();
        };
        let axis = |app: &App| app.world().get::<Transform>(cloth).unwrap().rotation * Vec3::X;
        tick(&mut app);
        let early = axis(&app);
        for _ in 0..40 {
            tick(&mut app);
        }
        let want = (Vec3::new(0.3, 0.2, 0.0) - Vec3::new(0.0, 1.0, 0.0)).normalize();
        assert!(axis(&app).angle_between(want) < 1e-3, "aimed at the socket: {} vs {want}", axis(&app));
        assert!(early.angle_between(want) > 0.2, "blended in, not snapped: {early}");
        // Unseated: back on the thigh.
        app.world_mut().get_mut::<ClothMount>(rider).unwrap().seated = false;
        for _ in 0..40 {
            tick(&mut app);
        }
        assert!(axis(&app).angle_between(Vec3::Z) < 1e-3, "follows the thigh again: {}", axis(&app));
    }

    #[test]
    fn look_at_turns_the_axis_onto_the_target() {
        let r = look_at(Quat::IDENTITY, Vec3::ZERO, Vec3::X, Vec3::new(0.0, -2.0, 0.0), 1.0);
        assert!((r * Vec3::X).angle_between(Vec3::NEG_Y) < 1e-5);
        let half = look_at(Quat::IDENTITY, Vec3::ZERO, Vec3::X, Vec3::new(0.0, -2.0, 0.0), 0.5);
        assert!(((half * Vec3::X).angle_between(Vec3::X) - std::f32::consts::FRAC_PI_4).abs() < 1e-4);
        assert_eq!(cloth_aim("Hips"), (Vec3::Z, 2));
        assert_eq!(cloth_aim("RightUpLeg"), (Vec3::NEG_X, 1));
        assert_eq!(cloth_aim("LeftLeg"), (Vec3::X, 0));
    }

    #[test]
    fn targets_and_order() {
        assert_eq!(cloth_target("Hips_Cloth"), Some(("Hips", 0)));
        assert_eq!(cloth_target("LeftUpLeg_Cloth"), Some(("LeftUpLeg", 1)));
        assert_eq!(cloth_target("RightLeg_Cloth"), Some(("RightLeg", 2)));
        assert_eq!(cloth_target("Hips"), None);
    }

    #[test]
    fn rest_rotation_composes_to_the_first_rig_ancestor() {
        // joint -> mid (cloth) -> hips (rig, rest = 90 deg about Y)
        let mut world = World::new();
        let (joint, mid, hips) = (world.spawn_empty().id(), world.spawn_empty().id(), world.spawn_empty().id());
        let q = Quat::from_rotation_y(1.0);
        let r = rest_component_rot(
            joint,
            |e| if e == joint { Some(mid) } else if e == mid { Some(hips) } else { None },
            |e| if e == joint { Quat::from_rotation_x(0.5) } else { Quat::from_rotation_z(0.25) },
            |e| (e == hips).then_some(q),
        );
        let want = q * Quat::from_rotation_z(0.25) * Quat::from_rotation_x(0.5);
        assert!(r.angle_between(want) < 1e-5);
    }
}
