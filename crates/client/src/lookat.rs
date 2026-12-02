//! Head look-at (polish ledger item 5): remote players turn their head (and a little of the neck)
//! toward the people around them, as HL's `IKDriver_AimAtConstrained` + `Hu_BM_Idle_LookAt_Aim_*`
//! poses do. Never toward the camera: aiming every remote head at the camera had the people in
//! every trailer6 shot staring into the lens (2026-12-02), and in play it is the same stare at the
//! orbit camera instead of at the player. What a remote player looks at ([`choose_target`]):
//! - standing and facing someone (within [`FACE_CONE`] of its forward, [`FACE_M`]): that one, the
//!   person it talks to, trades with or duels;
//! - else, briefly ([`GLANCE_S`] every [`GLANCE_EVERY_S`], each body on its own phase), the nearest
//!   person in front within [`GLANCE_M`] (less far while walking);
//! - else nothing: the head follows the body, so walkers look where they walk.
//! People are the other players' heads: remote players with a face, and the local player while it
//! is drawn (a hidden filming body is nobody). [`PlayerGaze`] hands the target to `face::saccade`,
//! which lands the eyes on it.
//! The turn is a procedural rotation of the `Head`/`Neck1`/`Neck` bones in the character's own
//! frame (HL's additive poses are not ported), smoothed, limited to +-70 deg yaw / +-30 deg pitch in
//! total. It is applied once per character body: a modular character carries several meshes with
//! morph targets (head, brows, lashes, ...), and turning the shared neck bones once for each of
//! them multiplied the limit into an owl's 150-200 deg (trailer2, 2026-12-01).
//! The local player's own head is never turned (the camera drives it); NPCs turn by their own
//! targets (`net::npcs::npc_look_at`). Runs after animation and before transform propagation, so it
//! adds to the animated pose each frame (no accumulation). Heads beyond [`LOOK_M`] of the camera
//! ease back and are skipped. `OPENHL_LOOKAT=0` disables. Cost: per near head one target pick, one
//! smoothing step and three bone writes.

use std::collections::HashMap;

use bevy::{mesh::morph::MorphWeights, prelude::*};

use crate::camera::LocalPlayer;

/// Beyond this from the camera nobody sees a head turn: it eases back to centred and is skipped.
const LOOK_M: f32 = 25.0;
/// Standing and facing someone this close, within [`FACE_CONE`] of its forward: it looks at them.
pub const FACE_M: f32 = 12.0;
pub const FACE_CONE: f32 = 45f32.to_radians();
/// Glances reach the nearest person in front this far (standing) ...
pub const GLANCE_M: f32 = 6.0;
/// ... or this far while walking.
pub const WALK_GLANCE_M: f32 = 3.5;
/// A glance lasts this long (s) ...
pub const GLANCE_S: f32 = 1.4;
/// ... once every this long (s; each body its own period in the range, and its own phase).
pub const GLANCE_EVERY_S: [f32; 2] = [7.0, 12.0];
/// A glance turns the head most of the way; the eyes (`face::saccade`) land the rest.
const GLANCE_WEIGHT: f32 = 0.8;
/// Faster than this (m/s) a body is walking.
const MOVING_MPS: f32 = 0.6;
/// The local player's eyes above its body origin (the capsule centre).
const LOCAL_EYES: f32 = 1.6 - shared::movement::FLOAT_HEIGHT;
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
    app.init_resource::<PlayerGaze>().add_systems(PostUpdate, look_at.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate).before(crate::face::FaceSet::Eyes));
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

/// What each remote player looks at, by character body: (point, share of the full turn). Written
/// by [`look_at`] every frame; `face::saccade` aims the eyes by it. Absent = looking ahead.
#[derive(Resource, Default, Debug)]
pub struct PlayerGaze(pub HashMap<Entity, (Vec3, f32)>);

struct Rig {
    /// head, neck1, neck bone entities (any may be missing).
    bones: [Option<Entity>; 3],
    /// The entity whose rotation is the character's body facing (forward = -Z).
    body: Entity,
    yaw: f32,
    pitch: f32,
    micro: Vec2,
    next_micro: f32,
    /// Where the body was last frame and its smoothed ground speed (m/s): walking or standing.
    last: Option<Vec3>,
    speed: f32,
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

/// Whether the body keyed `key` is glancing at clock time `t` (s): [`GLANCE_S`] out of every
/// period in [`GLANCE_EVERY_S`], period and phase from the key, so a crowd never glances in step.
pub fn glancing(key: u64, t: f32) -> bool {
    let mut h = key.wrapping_add(0x9E37_79B9_7F4A_7C15).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 29;
    let u = |s: u32| ((h >> s) & 0xFFFF) as f32 / 65535.0;
    let period = GLANCE_EVERY_S[0] + u(8) * (GLANCE_EVERY_S[1] - GLANCE_EVERY_S[0]);
    (t + u(32) * period).rem_euclid(period) < GLANCE_S
}

/// What a remote player looks at (see the module doc): `body` its frame (forward -Z), `head` its
/// head, `moving` whether it walks, `others` the heads of the people around it (its own may be in
/// the list), `t` the clock. `(point, share of the full turn)`, `None` = ahead. Never the camera.
pub fn choose_target(key: u64, body: &bevy::math::Affine3A, head: Vec3, moving: bool, others: &[Vec3], t: f32) -> Option<(Vec3, f32)> {
    let inv = body.inverse();
    let from = inv.transform_point3(head);
    let reach = if moving { WALK_GLANCE_M } else { GLANCE_M };
    let (mut face, mut near): (Option<(f32, Vec3)>, Option<(f32, Vec3)>) = (None, None);
    for &o in others {
        let d = o.distance(head);
        if !d.is_finite() || d < 0.3 {
            continue;
        }
        let Some((yaw, _)) = aim(inv.transform_point3(o) - from) else { continue };
        if !moving && d < FACE_M && yaw.abs() < FACE_CONE && face.is_none_or(|(fd, _)| d < fd) {
            face = Some((d, o));
        }
        if d < reach && near.is_none_or(|(nd, _)| d < nd) {
            near = Some((d, o));
        }
    }
    if let Some((_, o)) = face {
        return Some((o, 1.0));
    }
    near.filter(|_| glancing(key, t)).map(|(_, o)| (o, GLANCE_WEIGHT))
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
fn body_of(head: Entity, parents: &Query<&ChildOf>, local: &Query<Entity, With<LocalPlayer>>, npcs: &Query<(), With<NpcLook>>) -> Option<Entity> {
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

/// Whether the local player's character is drawn: some child with visibility shows (its
/// `PlayerVisual`), or it has no such child at all.
fn local_drawn(me: Entity, children: &Query<&Children>, shown: &Query<&InheritedVisibility>) -> bool {
    let Ok(kids) = children.get(me) else { return true };
    let mut any = false;
    for k in kids.iter() {
        if let Ok(v) = shown.get(k) {
            if v.get() {
                return true;
            }
            any = true;
        }
    }
    !any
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
    Some(Rig { bones, body, yaw: 0.0, pitch: 0.0, micro: Vec2::ZERO, next_micro: 0.0, last: None, speed: 0.0 })
}

#[allow(clippy::too_many_arguments)]
pub fn look_at(
    time: Res<Time>,
    cams: Query<&GlobalTransform, (With<Camera3d>, Without<MorphWeights>)>,
    heads: Query<Entity, With<MorphWeights>>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    names: Query<&Name>,
    local: Query<Entity, With<LocalPlayer>>,
    npcs: Query<(), With<NpcLook>>,
    animated: Query<(), With<bevy::animation::AnimatedBy>>,
    shown: Query<&InheritedVisibility>,
    globals: Query<&GlobalTransform, Without<MorphWeights>>,
    mut transforms: Query<&mut Transform>,
    mut gaze: ResMut<PlayerGaze>,
    mut st: Local<State>,
    mut near: Local<Vec<(Entity, Vec3)>>,
    mut people: Local<Vec<Vec3>>,
) {
    let cam = cams.iter().next().map(GlobalTransform::translation);
    if st.seed == 0 {
        st.seed = 0xA5A5_1234;
    }
    let (now, dt) = (time.elapsed_secs(), time.delta_secs().min(0.1));
    let st = &mut *st;
    // A body without visibility components counts as drawn.
    let visible = |e: Entity| shown.get(e).map_or(true, |v| v.get());
    // Pass 1: every character body near the camera (once, however many morph meshes it has), with
    // its head; and the people a head may look at.
    near.clear();
    people.clear();
    for head in &heads {
        let Some(body) = *st.heads.entry(head).or_insert_with(|| body_of(head, &parents, &local, &npcs)) else { continue };
        if near.iter().any(|(b, _)| *b == body) {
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
        let Some(hp) = rig.bones[0].and_then(|b| globals.get(b).ok()).map(GlobalTransform::translation) else { continue };
        if cam.is_some_and(|c| hp.distance(c) > LOOK_M) {
            // Far: release (drop the smoothed state so the next approach eases in from centred).
            (rig.yaw, rig.pitch, rig.last) = (0.0, 0.0, None);
            gaze.0.remove(&body);
            continue;
        }
        if visible(body) {
            people.push(hp);
        }
        near.push((body, hp));
    }
    // The local player, while it is drawn (a hidden filming body is nobody to look at).
    if let Some(me) = local.iter().find_map(|e| globals.get(e).ok().map(|g| (e, g.translation())))
        && visible(me.0)
        && local_drawn(me.0, &children, &shown)
    {
        people.push(me.1 + Vec3::Y * LOCAL_EYES);
    }
    gaze.0.retain(|b, _| near.iter().any(|(n, _)| n == b));
    // Pass 2: each near body picks its target and turns toward it.
    for &(body, hp) in near.iter() {
        let Some(rig) = st.rigs.get_mut(&body) else { continue };
        let Ok(body_tf) = globals.get(rig.body) else { continue };
        let at = body_tf.translation();
        if let Some(last) = rig.last
            && dt > 0.0
        {
            let v = (at - last).with_y(0.0).length() / dt;
            rig.speed += (v.min(20.0) - rig.speed) * (1.0 - (-dt / 0.3).exp());
        }
        rig.last = Some(at);
        let target = choose_target(body.to_bits(), &body_tf.affine(), hp, rig.speed > MOVING_MPS, &people, now);
        match target {
            Some(t) => gaze.0.insert(body, t),
            None => gaze.0.remove(&body),
        };
        // HL's micro-looks are an EYE behaviour (`DA_IdleAimEyes`): with the eye aim on
        // (`face::saccade`) the eyes do them and the head holds steady on the target; a head that
        // twitched up to 4 deg every 1-2 s read as robotic (2026-10-27).
        if crate::face::bones::eye_aim() {
            rig.micro = Vec2::ZERO;
        } else if now >= rig.next_micro {
            rig.micro = Vec2::new(rand01(&mut st.seed) - 0.5, rand01(&mut st.seed) - 0.5) * 2.0 * MICRO;
            rig.next_micro = now + 1.0 + rand01(&mut st.seed);
        }
        let (ty, tp) = match target.and_then(|(t, w)| {
            let inv = body_tf.affine().inverse();
            aim(inv.transform_point3(t) - inv.transform_point3(hp)).map(|a| (a, w))
        }) {
            Some(((y, p), w)) => clamp_turn(y + rig.micro.x, p + rig.micro.y, w),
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

    /// A remote body facing -Z with neck, upper neck and head bones and three morph meshes under the
    /// head (head, brows, lashes), re-posed by a stand-in animation every frame; `extra` spawns the
    /// rest of the scene. Runs `secs` of 30 fps frames and returns the head's yaw from the body (rad)
    /// every frame.
    fn run_rig(extra: impl FnOnce(&mut World), secs: f32) -> Vec<f32> {
        use std::time::Duration;

        use bevy::{time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 30.0)))
            .init_resource::<PlayerGaze>()
            .add_systems(PostUpdate, look_at.before(bevy::transform::TransformSystems::Propagate));
        let w = app.world_mut();
        extra(w);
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
        (0..(secs * 30.0) as usize)
            .map(|_| {
                app.update();
                let fwd = app.world().get::<GlobalTransform>(head).unwrap().rotation() * Vec3::NEG_Z;
                (-fwd.x).atan2(-fwd.z)
            })
            .collect()
    }

    /// trailer2's owl: a remote body with several morph meshes and someone well to its side (the
    /// local player, 80 deg left, 4 m). Its glances at them turn the head at most [`MAX_YAW`], not
    /// once per mesh.
    #[test]
    fn several_morph_meshes_turn_the_head_once() {
        let a = 80f32.to_radians();
        let yaws = run_rig(|w| {
            w.spawn((Camera3d::default(), Transform::from_xyz(0.0, 1.7, 3.0)));
            w.spawn((LocalPlayer, Transform::from_xyz(-4.0 * a.sin(), 1.6 - LOCAL_EYES, -4.0 * a.cos())));
        }, 15.0);
        let max = yaws.iter().copied().fold(0.0, f32::max);
        assert!(max > 55f32.to_radians(), "the head turns toward them on a glance ({:.0} deg)", max.to_degrees());
        assert!(max <= MAX_YAW + 1e-3, "head turned {:.0} deg: past the neck's {:.0}", max.to_degrees(), MAX_YAW.to_degrees());
        let turned = yaws.iter().filter(|y| **y > 20f32.to_radians()).count() as f32 / yaws.len() as f32;
        assert!(turned < 0.4, "a glance is brief, not a stare: turned {:.0} % of the time", turned * 100.0);
    }

    /// trailer6's stare: the camera straight in front, 2 m away at eye height, nobody else. The head
    /// never turns to it (it used to follow the camera wherever it went).
    #[test]
    fn never_looks_at_the_camera() {
        let yaws = run_rig(|w| {
            w.spawn((Camera3d::default(), Transform::from_xyz(-1.2, 1.6, -1.6)));
        }, 4.0);
        assert!(yaws.iter().all(|y| y.abs() < 1e-3), "turned toward the camera: {:.1} deg", yaws.iter().copied().fold(0.0, |m: f32, y| m.max(y.abs())).to_degrees());
    }

    /// Standing and facing someone: look at them all the time (a trade, a talk, a duel); walking: only
    /// the odd glance; someone behind or the body itself: never.
    #[test]
    fn faces_the_one_in_front_and_glances_at_passers_by() {
        let body = bevy::math::Affine3A::IDENTITY;
        let head = Vec3::new(0.0, 1.6, 0.0);
        let front = Vec3::new(-0.8, 1.6, -2.5);
        let samples: Vec<f32> = (0..600).map(|i| i as f32 * 0.1).collect();
        assert!(samples.iter().all(|t| choose_target(7, &body, head, false, &[head, front], *t) == Some((front, 1.0))));
        let walking = samples.iter().filter(|t| choose_target(7, &body, head, true, &[head, front], **t).is_some()).count() as f32 / samples.len() as f32;
        assert!(walking > 0.05 && walking < 0.25, "walking glances {:.0} % of the time", walking * 100.0);
        let behind = Vec3::new(0.0, 1.6, 2.5);
        assert!(samples.iter().all(|t| choose_target(7, &body, head, false, &[head, behind], *t).is_none()));
        assert!(samples.iter().all(|t| choose_target(7, &body, head, false, &[head], *t).is_none()));
    }

    /// A crowd never glances in step: at any moment only a few of 20 bodies glance.
    #[test]
    fn glances_are_spread_over_a_crowd() {
        for i in 0..400 {
            let t = i as f32 * 0.25;
            let n = (0..20u64).filter(|k| glancing(k * 0x1_0000_0001 + 3, t)).count();
            assert!(n <= 8, "{n} of 20 glance at once at t {t}");
        }
        let share = (0..2000).filter(|i| glancing(11, *i as f32 * 0.05)).count() as f32 / 2000.0;
        assert!((0.08..0.25).contains(&share), "{share}");
    }
}
