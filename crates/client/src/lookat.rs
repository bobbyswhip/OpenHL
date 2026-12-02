//! Head look-at (polish ledger item 5): remote players and NPCs turn their head (and a little of
//! the neck) toward the local camera when it is close and in front, with HL's own idle-eye timing
//! (`DA_IdleAimEyes`: a micro-look every 1-2 s, `CentralFocusWeight` 0.85 = mostly centred on the
//! target). HL does this in its `IKDriver_AimAtConstrained` + the `Hu_BM_Idle_LookAt_Aim_*` additive
//! poses; those poses are not ported (their bone axes would need a visual pass), so the turn is a
//! procedural rotation of the `Head`/`Neck1`/`Neck` bones in the character's own frame, smoothed,
//! limited to +-70 deg yaw / +-30 deg pitch in total, and faded out beyond [`FULL_M`]..[`MAX_M`] metres.
//! The turn is applied once per character body: a modular character carries several meshes with
//! morph targets (head, brows, lashes, ...), and turning the shared neck bones once for each of
//! them multiplied the limit into an owl's 150-200 deg (trailer2, 2026-12-01).
//! The local player's own head is never turned (the camera drives it). Runs after animation and
//! before transform propagation, so it adds to the animated pose each frame (no accumulation).
//! `OPENHL_LOOKAT=0` disables. Cost: per near head one smoothing step and three bone writes.

use std::collections::HashMap;

use bevy::{mesh::morph::MorphWeights, prelude::*};

use crate::camera::LocalPlayer;

const FULL_M: f32 = 4.0;
const MAX_M: f32 = 9.0;
/// The whole turn (the bones' [`SHARE`]s add up to 1): about what a neck and upper spine allow.
pub const MAX_YAW: f32 = 70f32.to_radians();
pub const MAX_PITCH: f32 = 30f32.to_radians();
/// Share of the turn each bone takes (head, upper neck, neck).
const SHARE: [f32; 3] = [0.55, 0.25, 0.20];
const BONES: [&str; 3] = ["head", "neck1", "neck"];
/// Only in front of the character: beyond this angle (rad) from its forward it looks ahead.
const FOV: f32 = 110f32.to_radians();
/// Micro-look gaze jitter (rad) every 1-2 s (`DA_IdleAimEyes.MinTimeBetweenMicroLook..Max`).
const MICRO: f32 = 4f32.to_radians();

/// Head look-at on (`OPENHL_LOOKAT`, default on). `face::saccade` aims remote players' eyes by the
/// same rule only while it is.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_LOOKAT").is_ok_and(|v| v == "0"))
}

pub fn plugin(app: &mut App) {
    if !enabled() {
        return;
    }
    // Eye saccades (`face::saccade`) add to the turned head afterwards.
    app.add_systems(PostUpdate, look_at.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate).before(crate::face::FaceSet::Eyes));
}

/// Where an NPC's head looks: set by `net::npcs::task_overlays` (`net::npc_life`), turned by
/// `net::npcs::npc_look_at` (conversation partners, players nearby). Rigs carrying it are left alone
/// here (they don't stare at the camera). `role` is what the NPC is doing, for the `npc-anim` log.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct NpcLook {
    pub target: Option<Vec3>,
    /// Share of the full turn.
    pub weight: f32,
    pub role: &'static str,
    /// The body sits turned round (HL's `_180` aisle clips): the head turns from its back.
    pub turned: bool,
}

struct Rig {
    /// head, neck1, neck bone entities (any may be missing).
    bones: [Option<Entity>; 3],
    /// The entity whose rotation is the character's body facing (forward = -Z).
    body: Entity,
    yaw: f32,
    pitch: f32,
    micro: Vec2,
    next_micro: f32,
}

#[derive(Default)]
pub struct State {
    /// Head mesh (a `MorphWeights` entity) -> its character body, `None` = not turned here.
    heads: HashMap<Entity, Option<Entity>>,
    /// One rig per character body, however many morph meshes it has.
    rigs: HashMap<Entity, Rig>,
    seed: u32,
}

/// The turn (yaw, pitch; rad) a character may take toward a target at body-frame angles
/// `(yaw, pitch)` with distance gain `gain`: clamped to the neck's [`MAX_YAW`] / [`MAX_PITCH`].
pub fn clamp_turn(yaw: f32, pitch: f32, gain: f32) -> (f32, f32) {
    let ok = |v: f32| if v.is_finite() { v } else { 0.0 };
    ((ok(yaw) * gain).clamp(-MAX_YAW, MAX_YAW), (ok(pitch) * gain).clamp(-MAX_PITCH, MAX_PITCH))
}

fn rand01(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    (*seed >> 8) as f32 / (1u32 << 24) as f32
}

/// The fraction (0..1) of the look-at that applies at distance `d` metres.
pub fn distance_gain(d: f32) -> f32 {
    ((MAX_M - d) / (MAX_M - FULL_M)).clamp(0.0, 1.0)
}

/// Yaw/pitch (rad) from a body frame to a point, `local` = target in the body's own axes
/// (forward = -Z, up = +Y, right = +X); `None` when behind the character.
pub fn aim(local: Vec3) -> Option<(f32, f32)> {
    let yaw = (-local.x).atan2(-local.z);
    if yaw.abs() > FOV {
        return None;
    }
    let pitch = local.y.atan2(Vec2::new(local.x, local.z).length());
    Some((yaw, pitch))
}

/// The character body a head mesh belongs to: the topmost entity above it (<= 10 levels);
/// `None` for the local player and for NPCs (they turn by their own look targets,
/// `net::npcs::npc_look_at`).
fn body_of(head: Entity, parents: &Query<&ChildOf>, local: &Query<(), With<LocalPlayer>>, npcs: &Query<(), With<NpcLook>>) -> Option<Entity> {
    let mut top = head;
    let mut hops = 0;
    while let Ok(p) = parents.get(top) {
        if local.contains(top) {
            return None;
        }
        top = p.parent();
        hops += 1;
        if hops > 10 {
            break;
        }
    }
    (!local.contains(top) && !npcs.contains(top)).then_some(top)
}

/// The neck bones under `body`. A piece's own copy of a bone (its glb keeps its skeleton nodes
/// after it is skinned to the rig) loses to the rig joint the animation drives.
fn find_rig(body: Entity, children: &Query<&Children>, names: &Query<&Name>, animated: &Query<(), With<bevy::animation::AnimatedBy>>) -> Option<Rig> {
    let mut bones: [Option<Entity>; 3] = [None; 3];
    for e in children.iter_descendants(body) {
        if let Ok(n) = names.get(e) {
            for (i, b) in BONES.iter().enumerate() {
                if n.as_str().eq_ignore_ascii_case(b) && bones[i].is_none_or(|had| !animated.contains(had) && animated.contains(e)) {
                    bones[i] = Some(e);
                }
            }
        }
    }
    bones[0]?;
    Some(Rig { bones, body, yaw: 0.0, pitch: 0.0, micro: Vec2::ZERO, next_micro: 0.0 })
}

pub fn look_at(
    time: Res<Time>,
    cams: Query<&GlobalTransform, (With<Camera3d>, Without<MorphWeights>)>,
    heads: Query<(Entity, &GlobalTransform), With<MorphWeights>>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    names: Query<&Name>,
    local: Query<(), With<LocalPlayer>>,
    npcs: Query<(), With<NpcLook>>,
    animated: Query<(), With<bevy::animation::AnimatedBy>>,
    globals: Query<&GlobalTransform, Without<MorphWeights>>,
    mut transforms: Query<&mut Transform>,
    mut st: Local<State>,
    mut done: Local<std::collections::HashSet<Entity>>,
) {
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    if st.seed == 0 {
        st.seed = 0xA5A5_1234;
    }
    let (now, dt) = (time.elapsed_secs(), time.delta_secs().min(0.1));
    let st = &mut *st;
    // Bodies turned this frame: the first of its morph meshes turns a body, the rest are skipped.
    done.clear();
    for (head, htf) in &heads {
        let Some(body) = *st.heads.entry(head).or_insert_with(|| body_of(head, &parents, &local, &npcs)) else { continue };
        if !done.insert(body) {
            continue;
        }
        let hp = htf.translation();
        let d = hp.distance(cam);
        if d > MAX_M + 2.0 {
            // Far: release (drop the smoothed state so the next approach eases in from centred).
            if let Some(r) = st.rigs.get_mut(&body) {
                r.yaw = 0.0;
                r.pitch = 0.0;
            }
            continue;
        }
        // A re-spawned rig (a new look): its old bones are gone, find the new ones.
        if st.rigs.get(&body).is_some_and(|r| r.bones[0].is_some_and(|b| !transforms.contains(b))) {
            st.rigs.remove(&body);
        }
        if !st.rigs.contains_key(&body) {
            let Some(r) = find_rig(body, &children, &names, &animated) else {
                st.heads.insert(head, None);
                continue;
            };
            st.rigs.insert(body, r);
        }
        let Some(rig) = st.rigs.get_mut(&body) else { continue };
        let Ok(body_tf) = globals.get(rig.body) else { continue };
        // HL's micro-looks are an EYE behaviour (`DA_IdleAimEyes`): with the eye aim on
        // (`face::saccade`) the eyes do them and the head holds steady on the target; a head that
        // twitched up to 4 deg every 1-2 s read as robotic (2026-10-27).
        if crate::face::bones::eye_aim() {
            rig.micro = Vec2::ZERO;
        } else if now >= rig.next_micro {
            rig.micro = Vec2::new(rand01(&mut st.seed) - 0.5, rand01(&mut st.seed) - 0.5) * 2.0 * MICRO;
            rig.next_micro = now + 1.0 + rand01(&mut st.seed);
        }
        let to = body_tf.affine().inverse().transform_point3(cam) - body_tf.affine().inverse().transform_point3(hp);
        let (ty, tp) = match aim(to) {
            Some((y, p)) => clamp_turn(y + rig.micro.x, p + rig.micro.y, distance_gain(d)),
            None => (0.0, 0.0),
        };
        // Ease toward the target (about 0.25 s).
        let k = 1.0 - (-dt / 0.25).exp();
        rig.yaw += (ty - rig.yaw) * k;
        rig.pitch += (tp - rig.pitch) * k;
        if rig.yaw.abs() < 1e-3 && rig.pitch.abs() < 1e-3 {
            continue;
        }
        // The turn in world space: yaw about the body's up, pitch about its right (yawed).
        let body_rot = body_tf.rotation();
        let (up, right) = (body_rot * Vec3::Y, body_rot * Vec3::X);
        for (i, bone) in rig.bones.iter().enumerate() {
            let Some(bone) = *bone else { continue };
            let s = SHARE[i];
            // +yaw turns toward -X-side targets' opposite: aim() returns atan2(-x,-z), positive = to the left (+Y rotation).
            let delta = Quat::from_axis_angle(up, rig.yaw * s) * Quat::from_axis_angle(Quat::from_axis_angle(up, rig.yaw * s) * right, rig.pitch * s);
            let Ok(parent) = parents.get(bone) else { continue };
            let Ok(ptf) = globals.get(parent.parent()) else { continue };
            let prot = ptf.rotation();
            let Ok(mut t) = transforms.get_mut(bone) else { continue };
            t.rotation = (prot.inverse() * delta * prot * t.rotation).normalize();
        }
    }
    if st.heads.len() > 512 {
        st.heads.retain(|e, _| heads.contains(*e));
        let alive: std::collections::HashSet<Entity> = st.heads.values().flatten().copied().collect();
        st.rigs.retain(|b, _| alive.contains(b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aim_is_zero_straight_ahead_and_signed() {
        let (y, p) = aim(Vec3::new(0.0, 0.0, -3.0)).unwrap();
        assert!(y.abs() < 1e-5 && p.abs() < 1e-5);
        let (y, _) = aim(Vec3::new(-2.0, 0.0, -2.0)).unwrap();
        assert!(y > 0.7 && y < 0.8, "left target = positive yaw {y}");
        let (_, p) = aim(Vec3::new(0.0, 2.0, -2.0)).unwrap();
        assert!(p > 0.7 && p < 0.8);
        assert!(aim(Vec3::new(0.0, 0.0, 3.0)).is_none(), "behind");
    }

    #[test]
    fn turn_is_clamped_to_the_neck() {
        let (y, p) = clamp_turn(3.0, -2.0, 1.0);
        assert_eq!((y, p), (MAX_YAW, -MAX_PITCH));
        assert_eq!(clamp_turn(f32::NAN, f32::INFINITY, 1.0), (0.0, 0.0), "a bad aim never poses the neck");
        assert!(MAX_YAW <= 70f32.to_radians() + 1e-6);
    }

    /// trailer2's owl: a remote body with several morph meshes (head, brows, lashes) and the camera
    /// well to its side. The head may turn at most [`MAX_YAW`] from the body, not once per mesh.
    #[test]
    fn several_morph_meshes_turn_the_head_once() {
        use std::time::Duration;

        use bevy::{time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 30.0)))
            .add_systems(PostUpdate, look_at.before(bevy::transform::TransformSystems::Propagate));
        let w = app.world_mut();
        // Camera 4 m away, 80 deg to the body's left (inside the 110 deg field), at head height.
        let a = 80f32.to_radians();
        w.spawn((Camera3d::default(), Transform::from_xyz(-4.0 * a.sin(), 1.6, -4.0 * a.cos())));
        let body = w.spawn((Transform::default(), Visibility::default())).id();
        let neck = w.spawn((Name::new("Neck"), Transform::from_xyz(0.0, 1.45, 0.0), ChildOf(body))).id();
        let neck1 = w.spawn((Name::new("Neck1"), Transform::from_xyz(0.0, 0.07, 0.0), ChildOf(neck))).id();
        let head = w.spawn((Name::new("Head"), Transform::from_xyz(0.0, 0.08, 0.0), ChildOf(neck1))).id();
        for _ in 0..3 {
            w.spawn((MorphWeights::default(), Transform::default(), ChildOf(head)));
        }
        // The animation re-poses the bones every frame (before the look-at).
        #[derive(Component)]
        struct Pose(Transform);
        for b in [neck, neck1, head] {
            let t = *app.world().get::<Transform>(b).unwrap();
            app.world_mut().entity_mut(b).insert(Pose(t));
        }
        app.add_systems(PostUpdate, (|mut q: Query<(&Pose, &mut Transform)>| {
            for (p, mut t) in &mut q {
                *t = p.0;
            }
        })
        .before(look_at));
        for _ in 0..90 {
            app.update();
        }
        let r = app.world().get::<GlobalTransform>(head).unwrap().rotation();
        let fwd = r * Vec3::NEG_Z;
        let yaw = (-fwd.x).atan2(-fwd.z);
        assert!(yaw > 60f32.to_radians(), "the head turns toward the camera ({:.0} deg)", yaw.to_degrees());
        assert!(yaw <= MAX_YAW + 1e-3, "head turned {:.0} deg: past the neck's {:.0}", yaw.to_degrees(), MAX_YAW.to_degrees());
    }

    #[test]
    fn gain_fades_with_distance() {
        assert_eq!(distance_gain(2.0), 1.0);
        assert_eq!(distance_gain(12.0), 0.0);
        assert!((distance_gain(6.5) - 0.5).abs() < 1e-5);
    }
}
