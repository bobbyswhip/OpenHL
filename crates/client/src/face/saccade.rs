//! The face bones' one writer: eyes, upper lids, jaw pair (and the few other face bones HL's facial
//! clips move), for every face within [`super::LOD_M`]. Runs after every head turn (`lookat`) and adds
//! to the pose the animation left. Per bone, in the bone's own frame:
//!
//! 1. **HL's clip bones** ([`FaceHead::bones`], composed by the arbiter from `Hu_Facial_Idle` and the
//!    expression clips' bone tracks, plus the pose-table jaw of a speaking line): the eyes' held
//!    looks and glances, the lids following them, the jaw pair.
//! 2. **Eye aim** ([`super::bones::eye_aim`]): a remote player looking at someone (`lookat`'s
//!    [`crate::lookat::PlayerGaze`]: the one it faces, a passer-by it glances at; never the camera)
//!    lands BOTH eyes on them, each on its own line (so they converge instead of staring parallel),
//!    up to 30 deg past where the head and the clip leave them. The eyes reach it at once (a saccade) while `lookat`'s head eases in over
//!    0.25 s, so the eyes lead the head and counter-turn as it arrives, like HL's AimEyes.
//! 3. **Micro-looks** (`DA_IdleAimEyes`): every `MinTimeBetweenMicroLook`..`Max` = 1-2 s a new gaze
//!    offset, `CentralFocusWeight` 0.85 a tiny correction near centre; while aiming at someone the rest
//!    are HL's weighted glances (mostly down-left, `InternalMemoryWeight`, [`super::bones::GLANCES`]).
//!    Without a target the idle clip already glances, so only the centred corrections are added.
//! 4. **Lid follows gaze**: whatever pitch 2-3 add to an eye, its upper lid gets HL's quarter of it.
//!
//! A bone the animation rewrote this frame is taken as it is; one nobody touched still carries last
//! frame's offset, which is taken off first, so nothing accumulates. NPC rigs already have an eye
//! writer (`net::npcs::npc_look_at`, which turns the eyes with the head toward what the NPC looks at):
//! for those the eye offsets (clip glances, micro-looks, vergence on the target) are handed to it
//! through [`Gazes`] per eye, so each eye bone has one writer; their lids and jaw are written here.

use std::collections::HashMap;

use bevy::prelude::*;

use super::{
    FaceHead, LOD_M, bones,
    clips::{EYE_L, EYE_R, FACE_BONES, FaceLibrary, LID_L, LID_R},
};

const NB: usize = FACE_BONES.len();
/// HL `DA_IdleAimEyes` (the values `lookat` documents): micro-look spacing and the centred share.
const MICRO_LOOK_S: [f32; 2] = [1.0, 2.0];
const CENTRAL_FOCUS: f32 = 0.85;
/// Gaze offsets (rad): a centred correction, and the old uniform glance box (`OPENHL_EYE_AIM=0`).
const CENTRE: f32 = 0.8 * std::f32::consts::PI / 180.0;
const GLANCE: Vec2 = Vec2::new(7.0 * std::f32::consts::PI / 180.0, 3.5 * std::f32::consts::PI / 180.0);
/// Saccade time constant (s): ~90 % of the jump in 70 ms.
const TAU_S: f32 = 0.03;
/// Eye-aim weight time constant (s): the eyes get there well before the head (`lookat`: 0.25 s).
const AIM_TAU_S: f32 = 0.06;
/// A written rotation closer than this (rad) to the bone's current one isn't written again.
const WRITE_EPS: f32 = 1e-4;

/// Per-eye saccade offsets (left, up in rad, in the body's frame; `[left eye, right eye]`) for the NPC
/// rigs whose eyes `net::npcs::npc_look_at` turns, by avatar (body) entity. Absent = no offset.
#[derive(Resource, Default, Debug)]
pub struct Gazes(HashMap<Entity, [Vec2; 2]>);

impl Gazes {
    pub fn of(&self, body: Entity) -> [Vec2; 2] {
        self.0.get(&body).copied().unwrap_or([Vec2::ZERO; 2])
    }
}

#[derive(Default)]
struct FaceRig {
    bones: Option<[Option<Entity>; NB]>,
    /// Per bone: the rotation written last and the local delta it carried (`base * delta`).
    written: [Option<(Quat, Quat)>; NB],
    gaze: Vec2,
    target: Vec2,
    next: f32,
    aim_w: f32,
}

#[derive(Default)]
pub struct State {
    rigs: HashMap<Entity, FaceRig>,
    seed: u32,
}

fn rand01(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*seed >> 8) as f32 / (1u32 << 24) as f32
}

/// The next gaze target: a small centred correction (`CENTRAL_FOCUS` of the time) or a glance (HL's
/// weighted kinds when `hl`, else the old uniform box). `glances` false: centred only.
pub fn pick_target(seed: &mut u32, glances: bool, hl: bool) -> Vec2 {
    let centred = !glances || rand01(seed) < CENTRAL_FOCUS;
    let (x, y) = (rand01(seed) * 2.0 - 1.0, rand01(seed) * 2.0 - 1.0);
    if centred {
        Vec2::new(x, y) * CENTRE
    } else if hl {
        bones::glance(rand01(seed), None) * (0.7 + 0.3 * (x * 0.5 + 0.5))
    } else {
        Vec2::new(x * GLANCE.x, y * GLANCE.y)
    }
}

/// The [`FACE_BONES`] under `body` (by name, any case).
fn find_bones(body: Entity, children: &Query<&Children>, names: &Query<&Name>) -> [Option<Entity>; NB] {
    let mut out = [None; NB];
    for e in children.iter_descendants(body) {
        if let Ok(n) = names.get(e) {
            for (i, want) in FACE_BONES.iter().enumerate() {
                if out[i].is_none() && n.as_str().eq_ignore_ascii_case(want) {
                    out[i] = Some(e);
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn saccades(
    time: Res<Time>,
    player_gaze: Option<Res<crate::lookat::PlayerGaze>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    heads: Query<(Entity, &GlobalTransform, &FaceHead)>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    globals: Query<&GlobalTransform>,
    mut transforms: Query<&mut Transform>,
    npcs: Query<&crate::lookat::NpcLook>,
    lib: Option<Res<FaceLibrary>>,
    mut gazes: ResMut<Gazes>,
    mut st: Local<State>,
) {
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let (now, dt) = (time.elapsed_secs(), time.delta_secs().min(0.1));
    let st = &mut *st;
    if st.seed == 0 {
        st.seed = 0x5ACC_ADE5;
    }
    let (aim_on, clip_bones) = (bones::eye_aim(), bones::enabled());
    let lid_follow = if aim_on { lib.as_deref().and_then(|l| l.poses.as_ref()?.lid_follow).unwrap_or(bones::LID_FOLLOW) } else { 0.0 };
    let k = 1.0 - (-dt / TAU_S).exp();
    let ka = 1.0 - (-dt / AIM_TAU_S).exp();
    for (e, tf, head) in &heads {
        let hp = tf.translation();
        let near = hp.distance_squared(cam) < LOD_M * LOD_M;
        if !near && !st.rigs.contains_key(&e) {
            continue;
        }
        let rig = st.rigs.entry(e).or_default();
        if rig.bones.is_none_or(|b| b[EYE_L].is_none() || b[EYE_R].is_none()) {
            let found = find_bones(head.body, &children, &names);
            if found[EYE_L].is_none() || found[EYE_R].is_none() {
                // No eye bones (yet): look again later.
                if !near {
                    st.rigs.remove(&e);
                }
                continue;
            }
            rig.bones = Some(found);
        }
        let Some(bone_es) = rig.bones else { continue };
        let npc = npcs.get(head.body).ok();
        let Ok(body) = globals.get(head.body) else { continue };
        // The look target: an NPC's own (turned toward by `npc_look_at`), a remote player's `lookat` pick.
        let target = if !near || !aim_on || head.local {
            None
        } else if let Some(look) = npc {
            look.target.filter(|t| t.distance(hp) < 30.0).map(|t| (t, look.weight.clamp(0.0, 1.0)))
        } else {
            player_gaze.as_ref().and_then(|g| g.0.get(&head.body).copied()).filter(|(t, _)| t.distance(hp) < 30.0).map(|(t, w)| (t, w.clamp(0.0, 1.0)))
        };
        let want_w = target.map_or(0.0, |t| t.1);
        rig.aim_w += (want_w - rig.aim_w) * ka;
        if near {
            if now >= rig.next {
                // With a target, HL's glances away from it; without one the idle clip glances itself.
                let glances = !aim_on || rig.aim_w > 0.3 || !clip_bones;
                rig.target = pick_target(&mut st.seed, glances, aim_on);
                rig.next = now + MICRO_LOOK_S[0] + rand01(&mut st.seed) * (MICRO_LOOK_S[1] - MICRO_LOOK_S[0]);
            }
            rig.gaze += (rig.target - rig.gaze) * k;
        }
        let deltas = if near && clip_bones { head.bones } else { [Quat::IDENTITY; NB] };
        // An NPC's eyes are turned by `npc_look_at`: it adds the per-eye offsets.
        if npc.is_some() {
            if near {
                let verge = target.map_or(0.0, |(t, w)| bones::vergence(t.distance(hp)) * w);
                let mut g = [Vec2::ZERO; 2];
                for (i, eye) in [EYE_L, EYE_R].into_iter().enumerate() {
                    // The left eye turns right (toward the nose) to converge, the right eye left.
                    let inward = if i == 0 { -verge } else { verge };
                    g[i] = bones::yaw_pitch(deltas[eye]) + rig.gaze + Vec2::new(inward, 0.0);
                }
                gazes.0.insert(head.body, g);
            } else {
                gazes.0.remove(&head.body);
            }
        }
        let rot = body.rotation();
        let (up, side) = (rot * Vec3::Y, rot * Vec3::X);
        // Pass 1: every bone's base (the animated pose, our last offset taken off).
        let mut base = [None; NB];
        for (i, be) in bone_es.iter().enumerate() {
            let Some(be) = *be else { continue };
            let Ok(t) = transforms.get(be) else { continue };
            base[i] = Some(match rig.written[i] {
                Some((w, d)) if t.rotation == w => (t.rotation * d.inverse()).normalize(),
                _ => t.rotation,
            });
        }
        // Pass 2: the local delta per bone.
        let mut out = deltas;
        let mut added_pitch = [0.0f32; 2];
        if near && npc.is_none() {
            for (i, eye) in [EYE_L, EYE_R].into_iter().enumerate() {
                let (Some(be), Some(b)) = (bone_es[eye], base[eye]) else { continue };
                let Ok(parent) = parents.get(be) else { continue };
                let Ok(pg) = globals.get(parent.parent()) else { continue };
                let e0 = (b * deltas[eye]).normalize();
                let g0 = (pg.rotation() * e0).normalize();
                // Aim: this eye's own line to the target.
                let mut world = Quat::IDENTITY;
                if let Some((t, _)) = target
                    && rig.aim_w > 1e-3
                    && let Ok(eg) = globals.get(be)
                {
                    let to = (t - eg.translation()).normalize_or_zero();
                    let gaze = g0 * Vec3::Y;
                    if to != Vec3::ZERO {
                        let arc = Quat::from_rotation_arc(gaze, to);
                        let a = arc.angle_between(Quat::IDENTITY);
                        let s = if a > bones::MAX_EYE_TURN { bones::MAX_EYE_TURN / a } else { 1.0 };
                        world = Quat::IDENTITY.slerp(arc, s * rig.aim_w);
                    }
                }
                // Micro-look offset about the body's axes.
                let turn = Quat::from_axis_angle(up, rig.gaze.x);
                let sac = turn * Quat::from_axis_angle(turn * side, rig.gaze.y);
                let r = (sac * world).normalize();
                let d = (deltas[eye] * (g0.inverse() * r * g0)).normalize();
                added_pitch[i] = bones::local_pitch(d) - bones::local_pitch(deltas[eye]);
                out[eye] = d;
            }
        } else if near {
            // NPC: `npc_look_at` turns the eyes (micro-looks included); the lids follow those offsets.
            added_pitch = [-rig.gaze.y; 2];
        }
        for (i, lid) in [LID_L, LID_R].into_iter().enumerate() {
            if lid_follow != 0.0 && added_pitch[i] != 0.0 {
                out[lid] = out[lid] * Quat::from_rotation_x(lid_follow * added_pitch[i]);
            }
        }
        // Pass 3: write (NPC eyes are `npc_look_at`'s).
        for (i, be) in bone_es.iter().enumerate() {
            let (Some(be), Some(b)) = (*be, base[i]) else { continue };
            if npc.is_some() && (i == EYE_L || i == EYE_R) {
                continue;
            }
            let Ok(mut t) = transforms.get_mut(be) else { continue };
            let d = if near { out[i] } else { Quat::IDENTITY };
            if d.angle_between(Quat::IDENTITY) < WRITE_EPS {
                if rig.written[i].take().is_some() && t.rotation != b {
                    t.rotation = b;
                }
                continue;
            }
            let r = (b * d).normalize();
            if t.rotation.angle_between(r) > WRITE_EPS || rig.written[i].is_none() {
                t.rotation = r;
            }
            rig.written[i] = Some((t.rotation, d));
        }
        if !near {
            st.rigs.remove(&e);
        }
    }
    if st.rigs.len() > 256 {
        st.rigs.retain(|e, _| heads.contains(*e));
    }
    if gazes.0.len() > 256 {
        gazes.0.retain(|e, _| npcs.contains(*e));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_mostly_centred_and_small() {
        let mut seed = 7;
        let mut centred = 0;
        for _ in 0..2000 {
            let t = pick_target(&mut seed, true, false);
            assert!(t.x.abs() <= GLANCE.x + 1e-6 && t.y.abs() <= GLANCE.y.max(CENTRE) + 1e-6);
            if t.length() <= CENTRE * std::f32::consts::SQRT_2 + 1e-6 {
                centred += 1;
            }
        }
        assert!(centred > 1500, "about 85 % centred: {centred}");
        for _ in 0..200 {
            assert!(pick_target(&mut seed, false, true).length() <= CENTRE * std::f32::consts::SQRT_2 + 1e-6, "no target: centred only");
        }
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(16)))
            .init_resource::<Gazes>()
            .add_systems(Update, saccades);
        app
    }

    /// Rest-pose eye bone under a body facing -Z: the Biped_Skeleton faces +Z with the eyes gazing
    /// along local +Y (rest: 90 deg about X) and the rig turns it round (180 deg about Y).
    fn eye_rest() -> Quat {
        Quat::from_rotation_y(std::f32::consts::PI) * Quat::from_rotation_x(std::f32::consts::FRAC_PI_2)
    }

    /// A body facing world -Z (the client's character frame) with two rest eyes 1.6 m up; the
    /// character's left eye is on -X.
    fn rig(app: &mut App, extra: impl Bundle) -> (Entity, Entity, Entity) {
        let body = app.world_mut().spawn((Transform::default(), GlobalTransform::IDENTITY, extra)).id();
        let mut eye = |name: &str, x: f32| {
            let local = Transform { translation: Vec3::new(x, 1.6, -0.09), rotation: eye_rest(), ..default() };
            app.world_mut().spawn((Name::new(name.to_owned()), local, GlobalTransform::from(local), ChildOf(body))).id()
        };
        let (l, r) = (eye("eye_left", -0.029), eye("eye_right", 0.029));
        (body, l, r)
    }

    /// In an App: the eye bone turns by the gaze offset and doesn't accumulate over frames when
    /// nothing re-poses it.
    #[test]
    fn eye_offset_does_not_accumulate() {
        let mut app = app();
        app.world_mut().spawn((Camera3d::default(), GlobalTransform::from_translation(Vec3::new(0.0, 1.6, 1.0))));
        let (body, l, _) = rig(&mut app, ());
        let names = vec!["eye_blink_l".to_string()];
        app.world_mut().spawn((GlobalTransform::from_translation(Vec3::new(0.0, 1.6, 0.0)), FaceHead::new(names, None, body, true, 1)));
        let mut angles = vec![];
        for _ in 0..120 {
            app.update();
            let r = app.world().get::<Transform>(l).unwrap().rotation;
            angles.push(r.angle_between(eye_rest()));
        }
        assert!(app.world().resource::<Gazes>().0.is_empty(), "not an NPC: no hand-off");
        let max = angles.iter().copied().fold(0.0, f32::max);
        assert!(max > 1e-5, "the eye moves");
        assert!(max <= GLANCE.length() + 1e-3, "never more than one offset: {max}");
    }

    /// A remote player (not local, not an NPC) whose `lookat` target is someone 2 m in front lands
    /// each eye on them: the two gazes cross there (vergence) instead of running parallel.
    #[test]
    fn remote_eyes_converge_on_their_target() {
        let mut app = app();
        // The body faces -Z; the one it looks at 2 m in front of it, 0.3 m to its left.
        let cam = Vec3::new(-0.3, 1.6, -2.0);
        app.world_mut().spawn((Camera3d::default(), GlobalTransform::from_translation(Vec3::new(1.0, 1.7, -3.0))));
        let (body, l, r) = rig(&mut app, ());
        app.world_mut().insert_resource(crate::lookat::PlayerGaze([(body, (cam, 1.0))].into_iter().collect()));
        app.world_mut().spawn((GlobalTransform::from_translation(Vec3::new(0.0, 1.6, 0.0)), FaceHead::new(vec!["eye_blink_l".into()], None, body, false, 1)));
        for _ in 0..60 {
            app.update();
        }
        let gaze = |e: Entity| {
            let t = app.world().get::<Transform>(e).unwrap();
            (t.rotation * Vec3::Y, t.translation)
        };
        for e in [l, r] {
            let (g, p) = gaze(e);
            let to = (cam - p).normalize();
            assert!(g.angle_between(to) < 2.5f32.to_radians(), "eye looks at its target (within the micro-look): {}", g.angle_between(to).to_degrees());
        }
        let ((gl, _), (gr, _)) = (gaze(l), gaze(r));
        assert!(gl.angle_between(gr) > 0.5f32.to_radians(), "the eyes converge, not parallel");
    }

    /// trailer6's stare: with nobody to look at, a remote player's eyes never land on the camera, even
    /// one 2 m straight in front at eye height (they used to aim at it).
    #[test]
    fn remote_eyes_ignore_the_camera() {
        let mut app = app();
        let cam = Vec3::new(-1.0, 1.6, -2.0);
        app.world_mut().spawn((Camera3d::default(), GlobalTransform::from_translation(cam)));
        let (body, l, r) = rig(&mut app, ());
        app.world_mut().init_resource::<crate::lookat::PlayerGaze>();
        app.world_mut().spawn((GlobalTransform::from_translation(Vec3::new(0.0, 1.6, 0.0)), FaceHead::new(vec!["eye_blink_l".into()], None, body, false, 1)));
        for _ in 0..60 {
            app.update();
            for e in [l, r] {
                let t = app.world().get::<Transform>(e).unwrap();
                let to = (cam - t.translation).normalize();
                assert!((t.rotation * Vec3::Y).angle_between(to) > 12f32.to_radians(), "an eye turned to the camera");
            }
        }
    }

    /// An NPC rig's offsets go to `npc_look_at` (through `Gazes`), not onto its eye bones.
    #[test]
    fn npc_eyes_are_handed_off() {
        let mut app = app();
        app.world_mut().spawn((Camera3d::default(), GlobalTransform::from_translation(Vec3::new(0.0, 1.6, -1.0))));
        let look = crate::lookat::NpcLook { target: Some(Vec3::new(0.0, 1.6, -1.0)), weight: 1.0, role: "idle", turned: false };
        let (body, l, _) = rig(&mut app, look);
        app.world_mut().spawn((GlobalTransform::from_translation(Vec3::new(0.0, 1.6, 0.0)), FaceHead::new(vec!["eye_blink_l".into()], None, body, false, 1)));
        let mut verged = false;
        for _ in 0..120 {
            app.update();
            let [gl, gr] = app.world().resource::<Gazes>().of(body);
            verged |= gr.x - gl.x > 0.02;
        }
        assert!(verged, "per-eye offsets converge on the NPC's 1 m target");
        assert_eq!(app.world().get::<Transform>(l).unwrap().rotation, eye_rest(), "its eye bones are left to npc_look_at");
    }
}
