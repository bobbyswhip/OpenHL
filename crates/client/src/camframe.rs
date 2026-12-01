//! Screenshot framing for scripted runs (bot `frame` step; testqueue README "Bot steps").
//!
//! `frame npc <name|class> [dist] [yaw°] [pitch°]`, `frame obj <name> [dist] [yaw°] [pitch°]` and
//! `frame at <x> <y> <z> [dist] [yaw°] [pitch°]` and `frame me [dist] [yaw°] [pitch°]` put the
//! camera `dist` m from the target, `yaw` degrees around it and `pitch` degrees above it, looking at
//! it. A last optional number `lift` (m) raises or lowers the look point (`-0.9` = the feet).
//! `frame off` hands the camera back.
//! - **npc:** the replicated NPC nearest the local player whose character name contains the
//!   text (case-insensitive) or whose class (`student`, `staff`, `ghost`, `vendor`, ...) is it, or
//!   `role:<role>` (what `net::npc_life` has it doing: `role:meal-talk` = a diner talking at the
//!   table). The NPC found is kept until the step changes (a role moving on to someone else doesn't
//!   jump the camera). The look point is the head bone, else eye height above the feet (seated or
//!   standing). Yaw 0 = in front of its face (a seated diner: from across its table): the front is
//!   read from the eye bones (`face_front`), so a head turned by its idle or look-at, or a root
//!   whose forward is not where the mesh faces, still gets a face shot; without eye bones, the
//!   root's forward.
//! - **obj:** the nearest entity whose `Name` contains the text (`portrait`, an object id, ...),
//!   looking at its origin. Yaw 0 = in front of its local -Z.
//! - **at:** a world point, yaw 0 = the camera on the point's +Z side.
//! - **me:** the local player's body centre (feet = lift -0.9), yaw 0 = in front of the face (eye
//!   bones under the player entity, as for an NPC), else in front of the body's input heading.
//! - **player:** another player (`frame player <name>`, a substring of its name) as another client
//!   sees it: its body centre, yaw 0 = in front of its face (eye bones), else its root's forward.
//!
//! The target is re-resolved every frame, so a moving NPC stays framed. Client-side camera only:
//! the body, its input and the server never see it. It runs after the follow camera and replaces
//! its pose (no wall pull-in: framing a face through a bench back is the point). It is reachable
//! only from a `--bot` script.

use bevy::{prelude::*, transform::TransformSystems};
use shared::net::Npc;

use crate::camera::{LocalPlayer, OrbitCam};

/// What to frame (set by the bot `frame` step).
#[derive(Clone, Debug, PartialEq)]
pub enum FrameTarget {
    Npc(String),
    /// A hostile creature whose HL row id or art key contains this (`frame enemy mage`).
    Enemy(String),
    Object(String),
    At(Vec3),
    Me,
    /// Another player whose name contains this (`frame player bot`): a remote rider seen by an observer.
    Player(String),
}

#[derive(Resource, Default, Clone, Debug, PartialEq)]
pub struct ScriptFrame {
    pub target: Option<FrameTarget>,
    pub dist: f32,
    /// Radians.
    pub yaw: f32,
    pub pitch: f32,
    /// Metres added to the look point's height.
    pub lift: f32,
}

pub struct CamFramePlugin;

impl Plugin for CamFramePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ScriptFrame>()
            .add_systems(PostUpdate, apply_frame.after(crate::camera::follow).before(TransformSystems::Propagate));
    }
}

/// Default distances when the step leaves them out (a face, an object).
pub const NPC_DIST: f32 = 1.3;
pub const OBJ_DIST: f32 = 3.0;

/// An NPC's look point: the highest head bone (several nodes are called `head`: the skeleton's
/// bone, and the head mesh's node, which sits at the feet) if it is above the knees, else eye
/// height. `origin` is the avatar's origin, which floats `FLOAT_HEIGHT` above the feet.
///
/// Before 2026-10-11 a head had to be 0.5 m above the *origin* — a seated diner's head is only
/// ~0.25 m above it, so it fell back to 1.55 m above the origin (2.45 m above the floor, 1.3 m over
/// the diner's head) and `frame npc` on a diner framed the air above the table from any yaw.
pub fn npc_look_point(origin: Vec3, heads: impl Iterator<Item = Vec3>, seated: bool) -> Vec3 {
    let feet = origin - Vec3::Y * shared::movement::FLOAT_HEIGHT;
    heads.filter(|h| h.y > feet.y + 0.6).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap_or(feet + Vec3::Y * if seated { 1.15 } else { 1.6 })
}

/// Camera position for a look point, the target's facing (unit, horizontal; the "front") and the
/// frame's distance / yaw / pitch.
pub fn camera_at(look: Vec3, front: Vec3, dist: f32, yaw: f32, pitch: f32) -> Vec3 {
    let h = Quat::from_rotation_y(yaw) * Vec3::new(front.x, 0.0, front.z).normalize_or(Vec3::Z);
    look + (h * pitch.cos() + Vec3::Y * pitch.sin()) * dist
}

/// The horizontal direction a face looks along, from its eye bones: perpendicular to the eye line,
/// on the side of the eyes' midpoint away from the head bone (eyes sit in front of it). `None`
/// when the eyes are missing or degenerate, so the caller keeps the root's forward.
pub fn face_front(head: Vec3, eye_l: Vec3, eye_r: Vec3) -> Option<Vec3> {
    let across = Vec3::new(eye_r.x - eye_l.x, 0.0, eye_r.z - eye_l.z);
    if across.length() < 0.02 {
        return None;
    }
    let perp = Vec3::Y.cross(across).normalize();
    let ahead = (eye_l + eye_r) * 0.5 - head;
    let ahead = Vec3::new(ahead.x, 0.0, ahead.z);
    // The eyes sit a few cm in front of the head joint; with no usable offset the sign is unknown.
    (ahead.length() > 0.005).then(|| if perp.dot(ahead) >= 0.0 { perp } else { -perp })
}

/// `face_front` for a body: its `eye_left` / `eye_right` descendants (the first of each) and `head`.
fn body_face_front(body: Entity, head: Vec3, children: &Query<&Children>, named: &Query<(&Name, &GlobalTransform)>) -> Option<Vec3> {
    let (mut l, mut r) = (None, None);
    for (n, g) in children.iter_descendants(body).filter_map(|c| named.get(c).ok()) {
        let n = n.as_str().to_ascii_lowercase();
        let n = n.rsplit(':').next().unwrap_or(&n);
        match n {
            "eye_left" if l.is_none() => l = Some(g.translation()),
            "eye_right" if r.is_none() => r = Some(g.translation()),
            _ => {}
        }
    }
    face_front(head, l?, r?)
}

/// Does an NPC match `needle`? A character name substring, or its class (`student`), or `seated`
/// (a seated task: sitting, eating, reading), or `seated:<name or class>` for both at once, or
/// `task:<task>` (`task:talk`: someone in a standing conversation).
pub fn npc_matches(npc: &Npc, needle: &str) -> bool {
    let n = needle.to_ascii_lowercase();
    // `task:talk`: whatever its task is called (`Talk`, `Browse`, `Sit`, ...).
    if let Some(task) = n.strip_prefix("task:") {
        return format!("{:?}", npc.task).eq_ignore_ascii_case(task);
    }
    if let Some(rest) = n.strip_prefix("seated") {
        let rest = rest.strip_prefix(':').unwrap_or(rest);
        return npc.task.seated() && (rest.is_empty() || npc_matches(npc, rest));
    }
    npc.character.to_ascii_lowercase().contains(&n) || format!("{:?}", npc.kind).eq_ignore_ascii_case(&n)
}

/// Does a creature match `needle` (a substring of its HL row id or art key; empty matches any)?
pub fn creature_matches(c: &shared::enemy::Creature, needle: &str) -> bool {
    let n = needle.to_ascii_lowercase();
    n.is_empty() || c.def.to_ascii_lowercase().contains(&n) || c.kind.to_ascii_lowercase().contains(&n)
}

type Avatars<'w, 's> = Query<'w, 's, (Entity, &'static GlobalTransform, &'static crate::net::avatar::RemoteAvatar)>;

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_frame(
    frame: Res<ScriptFrame>,
    mut cam: Query<&mut Transform, With<OrbitCam>>,
    me: Query<(Entity, &GlobalTransform, &shared::PlayerInput), With<LocalPlayer>>,
    npcs: Query<&Npc>,
    creatures: Query<&shared::enemy::Creature>,
    avatars: Avatars,
    named: Query<(&Name, &GlobalTransform)>,
    children: Query<&Children>,
    mut warned: Local<Option<FrameTarget>>,
    mut logged: Local<(Option<Entity>, Option<bool>)>,
    mut latched: Local<Option<(FrameTarget, Entity)>>,
    looks: Query<&crate::lookat::NpcLook>,
    players: Query<&shared::net::PlayerName, (Without<Npc>, Without<shared::enemy::Creature>)>,
) {
    let Some(target) = frame.target.clone() else { return };
    let Ok(mut tf) = cam.single_mut() else { return };
    let from = me.single().map_or(tf.translation, |(_, g, _)| g.translation());
    let found: Option<(Vec3, Vec3)> = match &target {
        FrameTarget::At(p) => Some((*p, Vec3::Z)),
        // The body's heading is the input yaw it walks along (the capsule's own rotation is not
        // where the character faces).
        FrameTarget::Me => me.single().ok().map(|(e, g, input)| {
            let heading = Quat::from_rotation_y(input.yaw) * Vec3::NEG_Z;
            let head = children.iter_descendants(e).filter_map(|c| named.get(c).ok()).filter(|(n, _)| is_head_bone(n.as_str())).map(|(_, hg)| hg.translation()).max_by(|a, b| a.y.total_cmp(&b.y));
            (g.translation(), head.and_then(|h| body_face_front(e, h, &children, &named)).unwrap_or(heading))
        }),
        FrameTarget::Npc(needle) | FrameTarget::Enemy(needle) => {
            let role = needle.strip_prefix("role:").map(str::to_ascii_lowercase);
            let matches = |e: Entity, a: &crate::net::avatar::RemoteAvatar| match &target {
                FrameTarget::Enemy(_) => creatures.get(a.data).is_ok_and(|c| c.hostile && creature_matches(c, needle)),
                _ => match &role {
                    Some(r) => npcs.contains(a.data) && looks.get(e).is_ok_and(|l| l.role.eq_ignore_ascii_case(r)),
                    None => npcs.get(a.data).is_ok_and(|n| npc_matches(n, needle)),
                },
            };
            // The one found for this step stays framed while it exists (by role: even when it stops
            // talking), else the nearest match.
            let kept = latched.as_ref().filter(|(t, _)| *t == target).and_then(|(_, e)| avatars.get(*e).ok());
            let found = kept.or_else(|| {
                avatars
                    .iter()
                    // An avatar parked at the world origin hasn't been placed yet (polish-30: a "seated
                    // student" at feet (0, 0, 0) beat the one next to the player).
                    .filter(|(_, g, _)| g.translation().length_squared() > 1.0)
                    .filter(|(e, _, a)| matches(*e, a))
                    .min_by(|a, b| a.1.translation().distance(from).total_cmp(&b.1.translation().distance(from)))
            });
            *latched = found.map(|(e, _, _)| (target.clone(), e));
            found.map(|(e, g, a)| {
                let seated = npcs.get(a.data).is_ok_and(|n| n.task.seated());
                let heads = children.iter_descendants(e).filter_map(|c| named.get(c).ok()).filter(|(n, _)| is_head_bone(n.as_str())).map(|(_, hg)| hg.translation());
                let head = npc_look_point(g.translation(), heads, seated);
                if logged.0 != Some(a.data) {
                    logged.0 = Some(a.data);
                    logged.1 = None;
                    let name = npcs
                        .get(a.data)
                        .map(|n| format!("{} ({:?}, {:?})", n.character, n.kind, n.task))
                        .or_else(|_| creatures.get(a.data).map(|c| format!("{} ({})", c.def, c.kind)))
                        .unwrap_or_default();
                    info!("camframe: framing {name} at feet ({:.1}, {:.1}, {:.1}), look point y {:.2}", g.translation().x, g.translation().y, g.translation().z, head.y);
                }
                let front = body_face_front(e, head, &children, &named);
                if logged.0 == Some(a.data) && logged.1 != Some(front.is_some()) {
                    logged.1 = Some(front.is_some());
                    info!("camframe: front from {}", if front.is_some() { "the eye bones" } else { "the root's forward (no eye bones yet)" });
                }
                (head, front.unwrap_or_else(|| g.forward().as_vec3()))
            })
        }
        FrameTarget::Player(needle) => {
            let n = needle.to_ascii_lowercase();
            avatars
                .iter()
                .filter(|(_, g, a)| g.translation().length_squared() > 1.0 && players.get(a.data).is_ok_and(|p| p.0.to_ascii_lowercase().contains(&n)))
                .min_by(|a, b| a.1.translation().distance(from).total_cmp(&b.1.translation().distance(from)))
                .map(|(e, g, _)| {
                    let head = children.iter_descendants(e).filter_map(|c| named.get(c).ok()).filter(|(n, _)| is_head_bone(n.as_str())).map(|(_, hg)| hg.translation()).max_by(|a, b| a.y.total_cmp(&b.y));
                    (g.translation(), head.and_then(|h| body_face_front(e, h, &children, &named)).unwrap_or_else(|| g.forward().as_vec3()))
                })
        }
        FrameTarget::Object(needle) => {
            let n = needle.to_ascii_lowercase();
            named
                .iter()
                .filter(|(name, _)| name.as_str().to_ascii_lowercase().contains(&n))
                .min_by(|a, b| a.1.translation().distance(from).total_cmp(&b.1.translation().distance(from)))
                .map(|(_, g)| (g.translation(), g.forward().as_vec3()))
        }
    };
    let Some((look, front)) = found else {
        if warned.as_ref() != Some(&target) {
            warn!("camframe: nothing matches {target:?} yet; the camera stays on the player");
            *warned = Some(target);
        }
        return;
    };
    if warned.as_ref() == Some(&target) {
        *warned = None;
    }
    let dist = if frame.dist > 0.0 { frame.dist } else if matches!(target, FrameTarget::Npc(_)) { NPC_DIST } else { OBJ_DIST };
    let look = look + Vec3::Y * frame.lift;
    let pos = camera_at(look, front, dist, frame.yaw, frame.pitch);
    *tf = Transform::from_translation(pos).looking_at(look, Vec3::Y);
}

/// HL / glTF head joint names (`head`, `Head`, `*_head`), not `headtop` / `head_end` helpers.
fn is_head_bone(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l == "head" || l.ends_with(":head") || l.ends_with("_head")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_geometry() {
        // In front of a target facing -Z, level: the camera sits on its -Z side looking back at it.
        let p = camera_at(Vec3::new(1.0, 1.5, 2.0), Vec3::NEG_Z, 2.0, 0.0, 0.0);
        assert!(p.distance(Vec3::new(1.0, 1.5, 0.0)) < 1e-5, "{p}");
        // 90° around (its side) and 30° up keep the distance.
        let q = camera_at(Vec3::ZERO, Vec3::NEG_Z, 2.0, 90f32.to_radians(), 30f32.to_radians());
        assert!((q.length() - 2.0).abs() < 1e-5 && (q.y - 1.0).abs() < 1e-5 && q.x.abs() > 1.0, "{q}");
        assert!(is_head_bone("Head") && is_head_bone("SK:head") && !is_head_bone("headtop"));
    }

    /// The face front comes from the eye line, signed by the eyes sitting in front of the head
    /// joint, whatever the root's forward says.
    #[test]
    fn face_front_from_eyes() {
        let head = Vec3::new(5.0, 1.6, 5.0);
        // A face looking along +X: eyes 9 cm ahead (+X), 6 cm apart along Z.
        let f = face_front(head, head + Vec3::new(0.09, 0.05, -0.03), head + Vec3::new(0.09, 0.05, 0.03)).unwrap();
        assert!(f.distance(Vec3::X) < 1e-5, "{f}");
        // Swapped eye labels (a mirrored rig) still give the same front.
        let g = face_front(head, head + Vec3::new(0.09, 0.05, 0.03), head + Vec3::new(0.09, 0.05, -0.03)).unwrap();
        assert!(g.distance(Vec3::X) < 1e-5, "{g}");
        // The camera at yaw 0 sits in front of the face.
        assert!(camera_at(head, f, 1.0, 0.0, 0.0).x > head.x + 0.99);
        assert!(face_front(head, head, head).is_none());
    }

    /// A seated diner's head is only ~0.25 m above its avatar origin (which floats `FLOAT_HEIGHT`
    /// over the feet): it is still the look point; the head mesh's node at the feet never is; with
    /// no head, eye height seated / standing.
    #[test]
    fn look_point_seated_and_standing() {
        let fh = shared::movement::FLOAT_HEIGHT;
        let origin = Vec3::new(142.6, 11.1, -73.5);
        let feet = origin.y - fh;
        let seated_head = Vec3::new(142.6, feet + 1.18, -73.5);
        let mesh_node = Vec3::new(142.6, feet, -73.5);
        assert_eq!(npc_look_point(origin, [mesh_node, seated_head].into_iter(), true), seated_head);
        assert!((npc_look_point(origin, [mesh_node].into_iter(), true).y - (feet + 1.15)).abs() < 1e-4);
        assert!((npc_look_point(origin, std::iter::empty(), false).y - (feet + 1.6)).abs() < 1e-4);
    }

    #[test]
    fn npc_match_by_name_or_class() {
        let npc = Npc { character: "Student_Amit_Thakkar".into(), activity: String::new(), kind: shared::ambient::NpcKind::Student, task: default(), look: None };
        assert!(npc_matches(&npc, "amit") && npc_matches(&npc, "Student") && npc_matches(&npc, "student"));
        assert!(!npc_matches(&npc, "seated"), "standing");
        let sitting = Npc { task: shared::ambient::NpcTask::Sit, ..npc.clone() };
        assert!(npc_matches(&sitting, "seated") && npc_matches(&sitting, "seated:student") && npc_matches(&sitting, "seated:amit") && !npc_matches(&sitting, "seated:ghost"));
        assert!(npc_matches(&sitting, "task:sit") && !npc_matches(&sitting, "task:talk"));
        assert!(!npc_matches(&npc, "ghost"));
    }

    #[test]
    fn frame_step_parses() {
        use crate::net::bot::parse_frame;
        let f = parse_frame(&["frame", "npc", "student", "1.1", "90", "10"]).unwrap().unwrap();
        assert_eq!(f.target, Some(FrameTarget::Npc("student".into())));
        assert!((f.dist - 1.1).abs() < 1e-6 && (f.yaw - 90f32.to_radians()).abs() < 1e-6 && (f.pitch - 10f32.to_radians()).abs() < 1e-6);
        let a = parse_frame(&["frame", "at", "1", "2", "3"]).unwrap().unwrap();
        assert_eq!((a.target, a.dist, a.yaw), (Some(FrameTarget::At(Vec3::new(1.0, 2.0, 3.0))), 0.0, 0.0));
        assert_eq!(parse_frame(&["frame", "off"]).unwrap(), None);
        let m = parse_frame(&["frame", "me", "2.5", "90", "-5", "-0.9"]).unwrap().unwrap();
        assert_eq!((m.target, m.lift), (Some(FrameTarget::Me), -0.9));
        let p = parse_frame(&["frame", "player", "Rider", "4", "180"]).unwrap().unwrap();
        assert_eq!((p.target, p.dist), (Some(FrameTarget::Player("Rider".into())), 4.0));
        assert!(parse_frame(&["frame", "player"]).is_err());
        assert!(parse_frame(&["frame", "at", "1"]).is_err() && parse_frame(&["frame", "npc"]).is_err() && parse_frame(&["frame", "obj", "x", "far"]).is_err());
    }

    /// B0001: the system's queries initialise together in a World, and it frames a named object.
    #[test]
    fn apply_frame_initialises_and_frames() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin)).add_plugins(CamFramePlugin);
        // (`follow` isn't in this app: the ordering constraint is just unused.)
        let cam = app.world_mut().spawn((OrbitCam { yaw: 0.0, pitch: 0.0, dist: 4.0, arm: 4.0, profile: None, fly_pivot: None, boost_pivot: Vec3::ZERO, boost_w: 0.0, foot_pivot: None }, Transform::default())).id();
        app.world_mut().spawn((LocalPlayer, Transform::default()));
        app.world_mut().spawn((Name::new("object BP_Portrait_Test"), Transform::from_xyz(0.0, 2.0, -10.0)));
        app.update();
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), Transform::default(), "no frame set: untouched");
        *app.world_mut().resource_mut::<ScriptFrame>() = ScriptFrame { target: Some(FrameTarget::Object("portrait".into())), dist: 3.0, ..default() };
        app.update();
        app.update();
        let t = app.world().get::<Transform>(cam).unwrap();
        assert!(t.translation.distance(Vec3::new(0.0, 2.0, -13.0)) < 1e-3, "{}", t.translation);
        assert!(t.forward().dot(Vec3::Z) > 0.999, "looks back at the portrait");
    }

    /// rc108: `frame player` frames another player's avatar (an observer watching a remote rider), not an NPC
    /// whose name also matches.
    #[test]
    fn frames_a_remote_player() {
        use crate::net::avatar::RemoteAvatar;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin)).add_plugins(CamFramePlugin);
        let cam = app.world_mut().spawn((OrbitCam { yaw: 0.0, pitch: 0.0, dist: 4.0, arm: 4.0, profile: None, fly_pivot: None, boost_pivot: Vec3::ZERO, boost_w: 0.0, foot_pivot: None }, Transform::default())).id();
        app.world_mut().spawn((LocalPlayer, Transform::default()));
        let npc = Npc { character: "RiderNpc".into(), activity: String::new(), kind: shared::ambient::NpcKind::Student, task: default(), look: None };
        let nd = app.world_mut().spawn((shared::net::PlayerName("RiderNpc".into()), npc)).id();
        app.world_mut().spawn((RemoteAvatar { data: nd }, Transform::from_xyz(1.0, 1.0, 1.5)));
        let pd = app.world_mut().spawn(shared::net::PlayerName("Rider".into())).id();
        app.world_mut().spawn((RemoteAvatar { data: pd }, Transform::from_xyz(5.0, 1.0, 5.0)));
        *app.world_mut().resource_mut::<ScriptFrame>() = ScriptFrame { target: Some(FrameTarget::Player("rider".into())), dist: 3.0, ..default() };
        app.update();
        app.update();
        let t = app.world().get::<Transform>(cam).unwrap();
        assert!(t.translation.distance(Vec3::new(5.0, 1.0, 2.0)) < 1e-3, "in front of the player, not the NPC: {}", t.translation);
    }
}
