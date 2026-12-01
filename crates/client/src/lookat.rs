//! Head look-at (polish ledger item 5): remote players and NPCs turn their head (and a little of
//! the neck) toward the local camera when it is close and in front, with HL's own idle-eye timing
//! (`DA_IdleAimEyes`: a micro-look every 1-2 s, `CentralFocusWeight` 0.85 = mostly centred on the
//! target). HL does this in its `IKDriver_AimAtConstrained` + the `Hu_BM_Idle_LookAt_Aim_*` additive
//! poses; those poses are not ported (their bone axes would need a visual pass), so the turn is a
//! procedural rotation of the `Head`/`Neck1`/`Neck` bones in the character's own frame, smoothed,
//! limited to +-65 deg yaw / +-30 deg pitch, and faded out beyond [`FULL_M`]..[`MAX_M`] metres.
//! The local player's own head is never turned (the camera drives it). Runs after animation and
//! before transform propagation, so it adds to the animated pose each frame (no accumulation).
//! `OPENHL_LOOKAT=0` disables. Cost: per near head one smoothing step and three bone writes.

use std::collections::HashMap;

use bevy::{mesh::morph::MorphWeights, prelude::*};

use crate::camera::LocalPlayer;

const FULL_M: f32 = 4.0;
const MAX_M: f32 = 9.0;
const MAX_YAW: f32 = 65f32.to_radians();
const MAX_PITCH: f32 = 30f32.to_radians();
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
    rigs: HashMap<Entity, Option<Rig>>,
    seed: u32,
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

fn find_rig(
    head: Entity,
    parents: &Query<&ChildOf>,
    children: &Query<&Children>,
    names: &Query<&Name>,
    local: &Query<(), With<LocalPlayer>>,
    npcs: &Query<(), With<NpcLook>>,
) -> Option<Rig> {
    // The character root: climb until a LocalPlayer (reject) or the topmost entity (<= 10 levels).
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
    if local.contains(top) || npcs.contains(top) {
        // NPCs turn their heads by their own look targets (`net::npcs::npc_look_at`).
        return None;
    }
    let mut bones = [None; 3];
    for e in children.iter_descendants(top) {
        if let Ok(n) = names.get(e) {
            for (i, b) in BONES.iter().enumerate() {
                if bones[i].is_none() && n.as_str().eq_ignore_ascii_case(b) {
                    bones[i] = Some(e);
                }
            }
        }
    }
    bones[0]?;
    Some(Rig { bones, body: top, yaw: 0.0, pitch: 0.0, micro: Vec2::ZERO, next_micro: 0.0 })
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
    globals: Query<&GlobalTransform, Without<MorphWeights>>,
    mut transforms: Query<&mut Transform>,
    mut st: Local<State>,
) {
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    if st.seed == 0 {
        st.seed = 0xA5A5_1234;
    }
    let (now, dt) = (time.elapsed_secs(), time.delta_secs().min(0.1));
    let st = &mut *st;
    for (head, htf) in &heads {
        let hp = htf.translation();
        let d = hp.distance(cam);
        if d > MAX_M + 2.0 {
            // Far: release (drop the smoothed state so the next approach eases in from centred).
            if let Some(Some(r)) = st.rigs.get_mut(&head) {
                r.yaw = 0.0;
                r.pitch = 0.0;
            }
            continue;
        }
        let rig = st.rigs.entry(head).or_insert_with(|| find_rig(head, &parents, &children, &names, &local, &npcs));
        let Some(rig) = rig else { continue };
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
            Some((y, p)) => {
                let g = distance_gain(d);
                (((y + rig.micro.x) * g).clamp(-MAX_YAW, MAX_YAW), ((p + rig.micro.y) * g).clamp(-MAX_PITCH, MAX_PITCH))
            }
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
    if st.rigs.len() > 512 {
        st.rigs.retain(|e, _| heads.contains(*e));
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
    fn gain_fades_with_distance() {
        assert_eq!(distance_gain(2.0), 1.0);
        assert_eq!(distance_gain(12.0), 0.0);
        assert!((distance_gain(6.5) - 0.5).abs() < 1e-5);
    }
}
