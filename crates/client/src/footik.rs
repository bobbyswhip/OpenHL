//! Foot ground adjustment (polish ledger item 5): feet of nearby grounded characters plant on stairs
//! and slopes instead of sliding through them. HL does this with its `IKDriver_GroundAdjustment`
//! (and dedicated `*_IK_COL` stair collision proxies); that driver's tuning lives in native anim
//! graph code we cannot read, so this is the standard rebuild of the same idea: per leg a ray down
//! from the animated foot, a planted weight from how low the animated foot is (swinging feet are
//! left alone), a pelvis drop so both feet can reach, then a two-bone solve (thigh + calf, knee
//! side kept from the animated pose) done in world space, so it does not depend on the bone axes.
//! The foot keeps its animated world orientation. Flat ground (|offset| < 2 cm) does nothing.
//!
//! Applied only within [`NEAR_M`] of the camera, at most [`MAX_CHARS`] characters per frame (nearest
//! first), after animation and before transform propagation. Bones: `LeftUpLeg/LeftLeg/LeftFoot`
//! and the right set. `OPENHL_FOOTIK=0` disables.

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::{mesh::morph::MorphWeights, prelude::*};

use shared::movement::FLOAT_HEIGHT;

use crate::{camera::LocalPlayer, play::CharacterVisual};

const NEAR_M: f32 = 14.0;
const MAX_CHARS: usize = 24;
/// Largest adjustment (m) either way.
const MAX_OFFSET: f32 = 0.35;
/// Hips this close to the feet point (m) = a body lying on the ground (standing hips ~0.95 m).
const LYING_HIPS: f32 = 0.45;
/// How far (m) a lying body is snapped up or down to the floor under its hips.
const LYING_REACH: f32 = 0.6;
const NAMES: [[&str; 3]; 2] = [["leftupleg", "leftleg", "leftfoot"], ["rightupleg", "rightleg", "rightfoot"]];

pub fn plugin(app: &mut App) {
    if std::env::var("OPENHL_FOOTIK").is_ok_and(|v| v == "0") {
        return;
    }
    app.add_systems(PostUpdate, foot_ik.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate));
}

struct Leg {
    bones: [Entity; 3],
    /// Eased ground offset under this foot (m, + = ground above the character's base).
    off: f32,
}

struct Rig {
    body: Entity,
    /// The character's visual root ([`crate::play::CharacterVisual`]): its origin is the feet.
    /// The body above it is the physics capsule's centre, `FLOAT_HEIGHT` higher. Measuring the
    /// ground against that put every foot 1.05 m "below" the base, so the clamp lowered everyone
    /// by `MAX_OFFSET` (0.35 m): characters walked shin-deep in the floor (the owner's
    /// "half under the floor" report, 2026-10-06).
    feet: Entity,
    hips: Entity,
    hips_parent: Entity,
    legs: [Leg; 2],
    pelvis: f32,
    /// The pelvis drop applied last frame (the stale hips transform already contains it).
    applied: f32,
}

#[derive(Default)]
pub struct State {
    /// Per character (its topmost entity).
    rigs: HashMap<Entity, Option<Rig>>,
    /// When a character without a rig yet is looked at again.
    retry: HashMap<Entity, f32>,
}

fn find_rig(head: Entity, parents: &Query<&ChildOf>, children: &Query<&Children>, names: &Query<&Name>, local: &Query<(), With<LocalPlayer>>, visuals: &Query<(), With<CharacterVisual>>) -> Option<Rig> {
    let mut top = head;
    let mut feet = None;
    for _ in 0..16 {
        if feet.is_none() && visuals.contains(top) {
            feet = Some(top);
        }
        match parents.get(top) {
            Ok(p) => top = p.parent(),
            Err(_) => break,
        }
    }
    // No character visual root (a prop with legs?): not a character this pass knows the feet of.
    let feet = feet?;
    let _ = local;
    let mut found: [[Option<Entity>; 3]; 2] = [[None; 3]; 2];
    for e in children.iter_descendants(top) {
        let Ok(n) = names.get(e) else { continue };
        for (s, set) in NAMES.iter().enumerate() {
            for (i, want) in set.iter().enumerate() {
                if found[s][i].is_none() && n.as_str().eq_ignore_ascii_case(want) {
                    found[s][i] = Some(e);
                }
            }
        }
    }
    let l = |s: usize| Some(Leg { bones: [found[s][0]?, found[s][1]?, found[s][2]?], off: 0.0 });
    let legs = [l(0)?, l(1)?];
    let hips = parents.get(legs[0].bones[0]).ok()?.parent();
    let hips_parent = parents.get(hips).ok()?.parent();
    Some(Rig { body: top, feet, hips, hips_parent, legs, pelvis: 0.0, applied: 0.0 })
}

/// Two-bone solve: the knee position for hip `a`, current knee `b`, target ankle `t` (bone lengths
/// `l1` = a-b, `l2` = b-ankle); the knee keeps the side it already has.
pub fn solve_knee(a: Vec3, b: Vec3, l1: f32, l2: f32, t: Vec3) -> Vec3 {
    let at = t - a;
    let d = at.length().clamp(0.05, (l1 + l2 - 1e-3).max(0.06));
    let u = if at.length_squared() > 1e-9 { at.normalize() } else { Vec3::NEG_Y };
    let ab = b - a;
    let pole = (ab - u * ab.dot(u)).try_normalize().unwrap_or(Vec3::Z);
    let along = (l1 * l1 - l2 * l2 + d * d) / (2.0 * d);
    let h = (l1 * l1 - along * along).max(0.0).sqrt();
    a + u * along + pole * h
}

#[allow(clippy::too_many_arguments)]
fn foot_ik(
    time: Res<Time>,
    spatial: SpatialQuery,
    sensors: Query<Entity, With<Sensor>>,
    cams: Query<&GlobalTransform, (With<Camera3d>, Without<MorphWeights>)>,
    heads: Query<(Entity, &GlobalTransform), With<MorphWeights>>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    names: Query<&Name>,
    local: Query<(), With<LocalPlayer>>,
    globals: Query<&GlobalTransform, Without<MorphWeights>>,
    mut transforms: Query<&mut Transform>,
    mut st: Local<State>,
    visuals: Query<(), With<CharacterVisual>>,
) {
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let dt = time.delta_secs().min(0.1);
    let k = 1.0 - (-dt / 0.08).exp();
    // Nearest characters first.
    let mut near: Vec<(f32, Entity)> = heads.iter().map(|(e, t)| (t.translation().distance_squared(cam), e)).filter(|(d, _)| *d < NEAR_M * NEAR_M).collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    // One solve per character: a modular character has several morph meshes (head, brows, lashes),
    // and solving once per mesh lowered its pelvis and bent its legs that many times over.
    let mut seen = std::collections::HashSet::new();
    let near: Vec<(Entity, Entity)> = near.into_iter().map(|(_, h)| (h, top_of(h, &parents))).filter(|(_, top)| seen.insert(*top)).take(MAX_CHARS).collect();
    let now = time.elapsed_secs();
    let st = &mut *st;
    for (head, top) in near {
        // A re-spawned rig (new look) or one still assembling (no legs yet, retried every 2 s).
        let stale = match st.rigs.get(&top) {
            Some(Some(r)) => !transforms.contains(r.hips),
            Some(None) => st.retry.get(&top).is_none_or(|t| now >= *t),
            None => false,
        };
        if stale {
            st.rigs.remove(&top);
            st.retry.remove(&top);
        }
        let rig = st.rigs.entry(top).or_insert_with(|| find_rig(head, &parents, &children, &names, &local, &visuals));
        if rig.is_none() {
            st.retry.entry(top).or_insert(now + 2.0);
        }
        let Some(rig) = rig else { continue };
        // Only a character standing on its feet: a ghost's float, a rider's or swimmer's visual
        // moves its root off the body's foot point (`-FLOAT_HEIGHT`), and planting those on the
        // floor below would drag them down.
        let standing = transforms.get(rig.feet).is_ok_and(|t| (t.translation.y + FLOAT_HEIGHT).abs() < 0.05);
        if !standing {
            rig.pelvis = 0.0;
            rig.applied = 0.0;
            for l in &mut rig.legs {
                l.off = 0.0;
            }
            continue;
        }
        let (Ok(body_tf), Ok(hips_g), Ok(hp_g)) = (globals.get(rig.feet), globals.get(rig.hips), globals.get(rig.hips_parent)) else { continue };
        // The hips transform is from last frame's propagation: take our own drop back out.
        let mut hc = hips_g.compute_transform();
        hc.translation.y -= rig.applied;
        let hips_g = &GlobalTransform::from(hc);
        let ground_ref = body_tf.translation().y;
        let filter = SpatialQueryFilter::from_excluded_entities(std::iter::once(rig.body).chain(sensors.iter())).with_mask(avian3d::prelude::LayerMask(!crate::net::creature_proxy::PROXY_LAYER) & crate::world::colliders::WITHOUT_BLOCKERS);
        // A body lying on the ground (knocked down / knocked out: hips below LYING_HIPS): its
        // pelvis sits up to a metre from the feet point, so on a slope or a stair it would float or
        // sink. Snap the whole pose to a floor ray under the hips (up or down) instead of the
        // legs-only plant below.
        let hp = hips_g.translation();
        if hp.y - ground_ref < LYING_HIPS {
            let from = Vec3::new(hp.x, ground_ref + LYING_REACH, hp.z);
            let target = spatial.cast_ray(from, Dir3::NEG_Y, 2.0 * LYING_REACH, true, &filter).map_or(0.0, |h| (LYING_REACH - h.distance).clamp(-LYING_REACH, LYING_REACH));
            rig.pelvis += (target - rig.pelvis) * k;
            for l in &mut rig.legs {
                l.off = 0.0;
            }
            if rig.pelvis.abs() < 0.01 {
                rig.applied = 0.0;
                continue;
            }
            rig.applied = rig.pelvis;
            if let Ok(mut ht) = transforms.get_mut(rig.hips) {
                ht.translation += hp_g.rotation().inverse() * (Vec3::Y * rig.pelvis);
            }
            continue;
        }
        // World chain of each leg from the (previous-frame) hips and this frame's local poses.
        struct Chain {
            g: [GlobalTransform; 3],
            w: f32,
            target_off: f32,
        }
        let mut chains: [Option<Chain>; 2] = [None, None];
        for (si, leg) in rig.legs.iter_mut().enumerate() {
            let (Ok(tu), Ok(tl), Ok(tf_)) = (transforms.get(leg.bones[0]), transforms.get(leg.bones[1]), transforms.get(leg.bones[2])) else { continue };
            let up_g = hips_g.mul_transform(*tu);
            let leg_g = up_g.mul_transform(*tl);
            let foot_g = leg_g.mul_transform(*tf_);
            let fp = foot_g.translation();
            let hit = spatial.cast_ray(fp + Vec3::Y * 0.45, Dir3::NEG_Y, 1.1, true, &filter);
            let (target, w) = match hit {
                Some(h) => {
                    let y = fp.y + 0.45 - h.distance;
                    // Planted weight: 1 near the base, 0 once the animated foot is lifted 30 cm.
                    let lift = (fp.y - ground_ref).max(0.0);
                    let t = ((lift - 0.10) / 0.20).clamp(0.0, 1.0);
                    ((y - ground_ref).clamp(-MAX_OFFSET, MAX_OFFSET), 1.0 - t * t * (3.0 - 2.0 * t))
                }
                None => (0.0, 0.0),
            };
            leg.off += (target * w - leg.off) * k;
            chains[si] = Some(Chain { g: [up_g, leg_g, foot_g], w, target_off: leg.off });
        }
        let (Some(c0), Some(c1)) = (&chains[0], &chains[1]) else { continue };
        let want_pelvis = c0.target_off.min(c1.target_off).min(0.0);
        rig.pelvis += (want_pelvis - rig.pelvis) * k;
        if rig.legs[0].off.abs() < 0.02 && rig.legs[1].off.abs() < 0.02 && rig.pelvis.abs() < 0.02 {
            rig.applied = 0.0;
            continue;
        }
        rig.applied = rig.pelvis;
        let shift = Vec3::Y * rig.pelvis;
        // Lower the pelvis (in its parent's frame).
        if let Ok(mut ht) = transforms.get_mut(rig.hips) {
            ht.translation += hp_g.rotation().inverse() * shift;
        }
        let hips_rot = hips_g.rotation();
        for (si, chain) in chains.iter().enumerate() {
            let Some(c) = chain else { continue };
            let leg = &rig.legs[si];
            let [up_g, leg_g, foot_g] = &c.g;
            let (a, b, f) = (up_g.translation() + shift, leg_g.translation() + shift, foot_g.translation() + shift);
            let anim_foot_y = foot_g.translation().y;
            // Target: the ground-adjusted height of the animated foot (before the pelvis drop).
            let t = Vec3::new(f.x, anim_foot_y + leg.off, f.z);
            let (l1, l2) = ((b - a).length(), (f - b).length());
            if l1 < 1e-3 || l2 < 1e-3 {
                continue;
            }
            let nb = solve_knee(a, b, l1, l2, t);
            let q1 = Quat::from_rotation_arc((b - a).normalize(), (nb - a).normalize());
            let q2 = Quat::from_rotation_arc((q1 * (f - b)).normalize(), (t - nb).normalize_or_zero());
            let thigh_world = up_g.rotation();
            let calf_world = leg_g.rotation();
            let foot_world = foot_g.rotation();
            // Thigh.
            if let Ok(mut tr) = transforms.get_mut(leg.bones[0]) {
                tr.rotation = (hips_rot.inverse() * q1 * hips_rot * tr.rotation).normalize();
            }
            // Calf: parent (thigh) is now q1 * thigh_world.
            let calf_new_world = q2 * q1 * calf_world;
            if let Ok(mut tr) = transforms.get_mut(leg.bones[1]) {
                tr.rotation = ((q1 * thigh_world).inverse() * calf_new_world).normalize();
            }
            // Foot: keep the animated world orientation, eased by how planted it is.
            let kept = (q2 * q1 * foot_world).slerp(foot_world, c.w.max(0.5));
            if let Ok(mut tr) = transforms.get_mut(leg.bones[2]) {
                tr.rotation = (calf_new_world.inverse() * kept).normalize();
            }
        }
    }
    if st.rigs.len() > 512 {
        st.rigs.retain(|e, _| transforms.contains(*e));
        st.retry.retain(|e, _| transforms.contains(*e));
    }
}

/// The topmost entity above `e` (<= 16 levels): the character a mesh belongs to.
fn top_of(mut e: Entity, parents: &Query<&ChildOf>) -> Entity {
    for _ in 0..16 {
        match parents.get(e) {
            Ok(p) => e = p.parent(),
            Err(_) => break,
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knee_keeps_lengths_and_side() {
        let a = Vec3::new(0.0, 1.0, 0.0);
        let b = Vec3::new(0.0, 0.55, 0.12); // knee forward
        let f = Vec3::new(0.0, 0.1, 0.0);
        let (l1, l2) = ((b - a).length(), (f - b).length());
        let t = Vec3::new(0.0, 0.25, 0.0); // ground 15 cm higher
        let nb = solve_knee(a, b, l1, l2, t);
        assert!(((nb - a).length() - l1).abs() < 1e-3);
        assert!(((t - nb).length() - l2).abs() < 1e-3);
        assert!(nb.z > 0.0, "knee stays in front");
    }

    /// The owner's "half under the floor": a character standing on flat ground must not be lowered.
    /// Body (capsule centre) -> visual root at the feet -> hips -> legs, on a floor at y 0.
    /// Hips height after 30 frames with the floor at `floor_y` (feet animated at ~0.06 m), and
    /// whether the rig's ground reference is the visual root (the feet), not the body centre.
    fn settled_hips(floor_y: f32) -> (f32, bool) {
        use std::time::Duration;

        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)))
            .add_plugins(plugin);
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.world_mut().spawn((RigidBody::Static, Collider::half_space(Vec3::Y), Transform::from_xyz(0.0, floor_y, 0.0)));
        app.world_mut().spawn((Camera3d::default(), Transform::from_xyz(0.0, 1.6, 4.0)));
        let w = app.world_mut();
        let body = w.spawn((Transform::from_xyz(0.0, FLOAT_HEIGHT, 0.0), Visibility::default())).id();
        let visual = w.spawn((CharacterVisual, Transform::from_xyz(0.0, -FLOAT_HEIGHT, 0.0), ChildOf(body))).id();
        let hips = w.spawn((Name::new("hips"), Transform::from_xyz(0.0, 0.95, 0.0), ChildOf(visual))).id();
        let mut bones = vec![];
        for (side, x) in [("left", 0.1), ("right", -0.1)] {
            let up = w.spawn((Name::new(format!("{side}upleg")), Transform::from_xyz(x, 0.0, 0.0), ChildOf(hips))).id();
            let leg = w.spawn((Name::new(format!("{side}leg")), Transform::from_xyz(0.0, -0.45, 0.02), ChildOf(up))).id();
            let foot = w.spawn((Name::new(format!("{side}foot")), Transform::from_xyz(0.0, -0.44, -0.02), ChildOf(leg))).id();
            bones.extend([up, leg, foot]);
        }
        w.spawn((MorphWeights::default(), Transform::from_xyz(0.0, 0.6, 0.0), ChildOf(hips)));
        // Animation rewrites the hips and the leg bones every frame where the real animation runs
        // (PostUpdate, before foot_ik). Resetting them between updates instead would let physics'
        // own transform propagation see the un-shifted hips, which foot_ik never sees in game;
        // without the leg reset the IK bends accumulate, the feet rise and unplant.
        #[derive(Component)]
        struct Anim(Transform);
        app.world_mut().entity_mut(hips).insert(Anim(Transform::from_xyz(0.0, 0.95, 0.0)));
        for b in &bones {
            let t = *app.world().get::<Transform>(*b).unwrap();
            app.world_mut().entity_mut(*b).insert(Anim(t));
        }
        app.add_systems(PostUpdate, (|mut q: Query<(&Anim, &mut Transform)>| {
            for (a, mut t) in &mut q {
                *t = a.0;
            }
        })
        .before(foot_ik));
        for _ in 0..30 {
            app.update();
        }
        let mut q = bevy::ecs::system::SystemState::<(Query<&ChildOf>, Query<&Children>, Query<&Name>, Query<(), With<LocalPlayer>>, Query<(), With<CharacterVisual>>, Query<Entity, With<MorphWeights>>)>::new(app.world_mut());
        let (p, c, n, l, v, heads) = q.get(app.world()).unwrap();
        let rig = find_rig(heads.single().unwrap(), &p, &c, &n, &l, &v).expect("rig");
        let feet_ok = rig.feet == visual && rig.body == body;
        (app.world().get::<GlobalTransform>(hips).unwrap().translation().y, feet_ok)
    }

    #[test]
    fn flat_ground_keeps_the_pelvis() {
        let (y, feet_ok) = settled_hips(0.0);
        assert!(feet_ok, "the ground is measured from the visual root (feet), not the capsule centre 1.05 m up");
        assert!((y - 0.95).abs() < 0.03, "pelvis lowered to {y} on flat ground (sunk {:.2} m)", 0.95 - y);
    }

    /// Both feet over a floor 25 cm below the root (stepping down): the pelvis drops toward it,
    /// clamped to MAX_OFFSET, and the feet stay planted.
    #[test]
    fn lower_floor_drops_the_pelvis() {
        let (y, _) = settled_hips(-0.25);
        assert!(y < 0.95 - 0.15, "pelvis only dropped to {y} over a floor 25 cm down");
        assert!(y > 0.95 - MAX_OFFSET - 0.03, "pelvis overshot to {y}");
    }

    #[test]
    fn unreachable_target_straightens() {
        let a = Vec3::new(0.0, 1.0, 0.0);
        let b = Vec3::new(0.0, 0.55, 0.1);
        let f = Vec3::new(0.0, 0.1, 0.0);
        let (l1, l2) = ((b - a).length(), (f - b).length());
        let nb = solve_knee(a, b, l1, l2, Vec3::new(0.0, -2.0, 0.0));
        assert!(nb.is_finite());
    }
}
