//! Animation health diagnostic (RC24 owner report, 2026-10-12: "a lot of passive NPCs are walking
//! with no animation / frozen", "I got on my broom and my animation didn't play for like 15
//! seconds ... T-posed on top of my broom").
//!
//! Every rig with a state machine gets a [`PoseProbe`]: one trunk joint (`Spine1`, else `Spine`,
//! `Hips`, else the root bone's first child) whose local rotation is compared every frame with the
//! frame before and with its rest (bind-pose) rotation. Every HL clip moves the trunk (idles
//! breathe), so a probe that has not moved for seconds is a rig whose pose is not being evaluated.
//!
//! - `animhealth:` (every 5 s): per set, how many rigs are on screen, how many of those are
//!   **frozen** (pose unchanged for more than [`FROZEN_S`]) and how many are in **T-pose** (never
//!   left the bind pose since they attached), with the worst offenders' state and the reason the
//!   probe can see (graph swapped out by animation LOD, the joint untargeted by the freeze, no
//!   weighted clip, a clip asset missing).
//! - `animhealth: LOCAL` (at once, warn): the local player's rig has not moved for
//!   [`LOCAL_STALL_S`] while drawn, with the same reasons. The local player must never stall.
//!
//! RC26 (render-134 F): "on screen" means inside the active 3D camera's frustum continuously for
//! the whole window judged ([`PoseProbe::seen_s`]). Behind a transit curtain there is no active
//! world camera and nothing is drawn, so nothing counts as on screen (render-134 counted every
//! shown rig then: frozen 76 / T-pose 5 for rigs that were off screen, legitimately frozen by
//! `net::npcs::freeze_offscreen_rigs`). A rig that just came into view gets [`FROZEN_S`] to start
//! moving (the off-screen thaw is throttled), and a rig with no trunk joint (the broom prop) is
//! watched through a few joints spread over its skeleton, not only the root's first child (a
//! fixed seat bone that no clip moves: render-134's permanent "broom frozen 1").
//!
//! Read-only; `OPENHL_ANIM_HEALTH=0` turns it off.

use bevy::{
    animation::{AnimatedBy, graph::AnimationNodeType},
    camera::primitives::{Frustum, Sphere},
    prelude::*,
};

use super::{AnimLibrary, AnimSm};

/// On screen and unchanged this long (s): frozen.
pub(crate) const FROZEN_S: f32 = 2.0;
/// The local player's rig unchanged this long (s) while drawn: warned at once.
pub(crate) const LOCAL_STALL_S: f32 = 0.6;
/// Summary period (s, real time).
const PERIOD_S: f32 = 5.0;
/// Extra joints watched on a rig without a trunk joint.
const EXTRA_JOINTS: usize = 4;
/// Trunk joints a probe watches, in order of preference (the first the rig has).
pub(crate) const TRUNK_BONES: [&str; 5] = ["Spine1", "Spine", "spine_01", "Hips", "pelvis"];

/// The trunk joint a rig's pose is watched through.
#[derive(Component, Debug, Clone, Copy)]
pub(crate) struct PoseProbe {
    pub(crate) joint: Entity,
    /// More joints watched (rigs without a trunk joint): any of them moving is movement.
    pub(crate) extra: [Option<Entity>; EXTRA_JOINTS],
    extra_last: [Transform; EXTRA_JOINTS],
    pub(crate) rest: Quat,
    pub(crate) last: Quat,
    /// Seconds (real) the probe's rotation has not changed.
    pub(crate) still_s: f32,
    /// Seconds since the probe was installed.
    pub(crate) age_s: f32,
    /// Has the probe ever left its rest rotation?
    pub(crate) posed: bool,
    /// Seconds (real) the rig has been inside the active camera's frustum without a break.
    pub(crate) seen_s: f32,
    /// The local player's rig.
    pub(crate) local: bool,
    /// The local stall warning fired for the current stall.
    warned: bool,
    /// The rig's last world position and its smoothed horizontal speed (m/s).
    prev_pos: Option<Vec3>,
    pub(crate) speed: f32,
    /// Seconds the rig has travelled while its machine was told it stands (sliding in its idle).
    pub(crate) slide_s: f32,
}

impl PoseProbe {
    pub(crate) fn new(joint: Entity, rest: Quat, local: bool) -> Self {
        PoseProbe {
            joint,
            extra: [None; EXTRA_JOINTS],
            extra_last: [Transform::IDENTITY; EXTRA_JOINTS],
            rest,
            last: rest,
            still_s: 0.0,
            age_s: 0.0,
            posed: false,
            seen_s: 0.0,
            local,
            warned: false,
            prev_pos: None,
            speed: 0.0,
            slide_s: 0.0,
        }
    }

    /// One frame of the rig's travel: world position `pos`, and the ground speed its machine is fed.
    pub(crate) fn travel(&mut self, pos: Vec3, fed_speed: f32, dt: f32) {
        if dt <= 0.0 {
            return;
        }
        if let Some(p) = self.prev_pos {
            let v = (pos - p).with_y(0.0).length() / dt;
            // A teleport / snap is not travel.
            let v = if v > 20.0 { self.speed } else { v };
            let k = (dt / 0.25).min(1.0);
            self.speed += (v - self.speed) * k;
        }
        self.prev_pos = Some(pos);
        if self.speed > 0.8 && fed_speed < 0.3 {
            self.slide_s += dt;
        } else {
            self.slide_s = 0.0;
        }
    }

    pub(crate) fn sliding(&self) -> bool {
        self.slide_s > 1.0
    }

    /// One frame: the joint's local rotation now.
    pub(crate) fn sample(&mut self, rot: Quat, dt: f32) {
        self.sample_with(rot, false, dt);
    }

    /// One frame of the extra joint `i`: did its local transform change since the last frame?
    fn extra_moved(&mut self, i: usize, t: &Transform) -> bool {
        let l = self.extra_last[i];
        self.extra_last[i] = *t;
        !(t.rotation.abs_diff_eq(l.rotation, 1e-6) && t.translation.abs_diff_eq(l.translation, 1e-5))
    }

    /// One frame: the trunk joint's rotation, and whether any extra joint moved.
    pub(crate) fn sample_with(&mut self, rot: Quat, extra_moved: bool, dt: f32) {
        self.age_s += dt;
        if extra_moved {
            self.posed = true;
        }
        if rot.abs_diff_eq(self.last, 1e-6) && !extra_moved {
            self.still_s += dt;
        } else {
            self.still_s = 0.0;
            self.warned = false;
        }
        self.last = rot;
        if !rot.abs_diff_eq(self.rest, 1e-4) {
            self.posed = true;
        }
    }

    /// One frame of on-screen tracking: inside the active camera's frustum (`false` with no active
    /// world camera, e.g. behind a transit curtain).
    pub(crate) fn view(&mut self, on_screen: bool, dt: f32) {
        self.seen_s = if on_screen { self.seen_s + dt } else { 0.0 };
    }

    /// Never left the bind pose, given a grace period to attach and evaluate, while on screen.
    pub(crate) fn tpose(&self) -> bool {
        !self.posed && self.age_s > 1.0 && self.seen_s > 1.0
    }

    /// Unchanged for [`FROZEN_S`] of the time it has been on screen (a rig that just came into view
    /// holds its off-screen pose until its thaw and next evaluation; that is not a freeze).
    pub(crate) fn frozen(&self) -> bool {
        self.still_s.min(self.seen_s) > FROZEN_S
    }
}

/// `OPENHL_ANIM_REPAIR=0`: only report a stalled local rig, don't re-target it.
fn repair_local() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_ANIM_REPAIR").map_or(true, |v| v != "0"))
}

fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_ANIM_HEALTH").map_or(true, |v| v != "0"))
}

pub(super) fn build(app: &mut App) {
    if !enabled() {
        return;
    }
    app.add_systems(Update, install_probes).add_systems(
        PostUpdate,
        (sample_probes, report).chain().after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate),
    );
}

/// The probe joint: a trunk bone every clip moves, else the root bone's first child (then also
/// the root, whose skeleton [`spread_joints`] samples for more joints to watch).
fn probe_joint(rig: Entity, root_bone: &str, children: &Query<&Children>, names: &Query<&Name>) -> Option<(Entity, Option<Entity>)> {
    for want in TRUNK_BONES {
        if let Some(e) = children.iter_descendants(rig).find(|d| names.get(*d).is_ok_and(|n| n.as_str() == want)) {
            return Some((e, None));
        }
    }
    let root = children.iter_descendants(rig).find(|d| names.get(*d).is_ok_and(|n| n.as_str() == root_bone))?;
    Some((children.get(root).ok()?.iter().find(|c| names.contains(*c))?, Some(root)))
}

/// Up to [`EXTRA_JOINTS`] joints spread evenly over the skeleton under `root` (depth-first order),
/// the root itself excluded.
fn spread_joints(root: Entity, children: &Query<&Children>, names: &Query<&Name>) -> [Option<Entity>; EXTRA_JOINTS] {
    let all: Vec<Entity> = children.iter_descendants(root).filter(|d| names.contains(*d)).collect();
    spread_indices(all.len()).map(|k| k.map(|k| all[k]))
}

/// [`EXTRA_JOINTS`] indices spread evenly over `n` items (the middle of each stride).
fn spread_indices(n: usize) -> [Option<usize>; EXTRA_JOINTS] {
    let mut out = [None; EXTRA_JOINTS];
    let k = EXTRA_JOINTS.min(n);
    for (i, slot) in out.iter_mut().take(k).enumerate() {
        *slot = Some(((2 * i + 1) * n / (2 * k)).min(n - 1));
    }
    out
}

fn install_probes(
    mut commands: Commands,
    lib: Res<AnimLibrary>,
    rigs: Query<(Entity, &AnimSm), Without<PoseProbe>>,
    children: Query<&Children>,
    names: Query<&Name>,
    transforms: Query<&Transform>,
    parents: Query<&ChildOf>,
    locals: Query<(), With<crate::play::PlayerVisual>>,
) {
    for (e, sm) in &rigs {
        let Some(c) = lib.compiled(sm.set_index()) else { continue };
        let Some((j, spread_root)) = probe_joint(e, &c.root_bone, &children, &names) else { continue };
        let Ok(t) = transforms.get(j) else { continue };
        let local = locals.contains(e) || parents.iter_ancestors(e).take(6).any(|a| locals.contains(a));
        let mut probe = PoseProbe::new(j, t.rotation, local);
        if let Some(root) = spread_root {
            probe.extra = spread_joints(root, &children, &names);
            for i in 0..EXTRA_JOINTS {
                if let Some(t) = probe.extra[i].and_then(|x| transforms.get(x).ok()) {
                    probe.extra_last[i] = *t;
                }
            }
        }
        commands.entity(e).try_insert(probe);
    }
}

/// The active world camera's frustum (none behind a transit curtain: nothing is drawn then).
fn active_frustum(cams: &Query<(&Camera, &Frustum), With<Camera3d>>) -> Option<Frustum> {
    cams.iter().find(|(c, _)| c.is_active).map(|(_, f)| f.clone())
}

/// Inside the frustum; never with no active world camera.
fn in_view(frustum: Option<&Frustum>, at: Vec3) -> bool {
    frustum.is_some_and(|f| f.intersects_sphere(&Sphere { center: at.into(), radius: 1.0 }, true))
}

fn sample_probes(
    time: Res<Time<Real>>,
    mut rigs: Query<(&mut PoseProbe, &GlobalTransform, Option<&super::Locomotion>, Option<&InheritedVisibility>)>,
    joints: Query<(&Transform, &GlobalTransform)>,
    cams: Query<(&Camera, &Frustum), With<Camera3d>>,
) {
    let dt = time.delta_secs();
    let frustum = active_frustum(&cams);
    for (mut p, gt, loc, vis) in &mut rigs {
        if let Ok((t, jgt)) = joints.get(p.joint) {
            let mut moved = false;
            for i in 0..EXTRA_JOINTS {
                if let Some(x) = p.extra[i]
                    && let Ok((xt, _)) = joints.get(x)
                {
                    moved |= p.extra_moved(i, xt);
                }
            }
            p.sample_with(t.rotation, moved, dt);
            let shown = vis.is_none_or(|v| v.get());
            p.view(shown && in_view(frustum.as_ref(), jgt.translation()), dt);
        }
        // Seated bodies are pinned by their seat; flying / swimming ones by other states.
        if let Some(l) = loc.filter(|l| !l.seated && l.mode == shared::flight::MoveMode::Ground) {
            p.travel(gt.translation(), l.ground_speed, dt);
        }
    }
}

/// Why a rig's pose isn't changing, as far as the components can tell.
fn reasons(
    p: &PoseProbe,
    player: Option<&AnimationPlayer>,
    graph: Option<&AnimationGraphHandle>,
    graphs: &Assets<AnimationGraph>,
    clips: &Assets<AnimationClip>,
    targeted: bool,
) -> String {
    let mut r: Vec<String> = vec![];
    if !targeted {
        r.push("probe joint untargeted (frozen rig / coarse)".into());
    }
    match graph {
        None => r.push("no graph handle".into()),
        Some(h) if h.0.id() == AssetId::default() => r.push("graph swapped out this frame (anim LOD skip)".into()),
        Some(h) => match graphs.get(&h.0) {
            None => r.push("graph asset missing".into()),
            Some(g) => {
                if let Some(pl) = player {
                    let mut w = 0.0;
                    let mut missing = 0;
                    for (node, a) in pl.playing_animations() {
                        if a.weight() <= 0.0 {
                            continue;
                        }
                        w += a.weight();
                        if let Some(n) = g.get(*node)
                            && let AnimationNodeType::Clip(c) = &n.node_type
                            && !clips.contains(c.id())
                        {
                            missing += 1;
                        }
                    }
                    if w <= 1e-3 {
                        r.push("no weighted clip".into());
                    }
                    if missing > 0 {
                        r.push(format!("{missing} weighted clip asset(s) missing"));
                    }
                } else {
                    r.push("no AnimationPlayer".into());
                }
            }
        },
    }
    if !p.posed {
        r.push("never left the bind pose".into());
    }
    if r.is_empty() { "no visible cause".into() } else { r.join(", ") }
}

/// A rig in a state whose clips are all static poses (the broom prop: HL's clips are one 6-frame
/// still pose) is never frozen or T-posed: it is posed as authored and is expected to sit still.
fn exempt_static(static_state: bool, frozen: bool, tpose: bool) -> (bool, bool) {
    if static_state { (false, false) } else { (frozen, tpose) }
}

#[derive(Default, Clone, Copy)]
struct SetCount {
    rigs: u32,
    shown: u32,
    on_screen: u32,
    frozen: u32,
    tpose: u32,
    sliding: u32,
    lod_now: u32,
    untargeted: u32,
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn report(
    mut commands: Commands,
    children: Query<&Children>,
    names: Query<&Name>,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    lib: Res<AnimLibrary>,
    mut rigs: Query<(Entity, &AnimSm, &mut PoseProbe, Option<&AnimationPlayer>, Option<&AnimationGraphHandle>, Option<&InheritedVisibility>)>,
    joints: Query<(&GlobalTransform, Has<AnimatedBy>)>,
    cams: Query<(&Camera, &Frustum), With<Camera3d>>,
    graphs: Res<Assets<AnimationGraph>>,
    clips: Res<Assets<AnimationClip>>,
) {
    let now = time.elapsed_secs();
    let frustum = active_frustum(&cams);
    let on_screen = |gt: &GlobalTransform| in_view(frustum.as_ref(), gt.translation());
    // The local player: at once.
    for (e, sm, mut p, player, graph, vis) in &mut rigs {
        if !p.local || p.warned || p.still_s < LOCAL_STALL_S || !vis.is_none_or(|v| v.get()) {
            continue;
        }
        // Posed as authored (the broom turbo pose holds the trunk): not a stall, nothing to repair.
        if lib.state_is_static(sm) || lib.weighted_trunk_static(sm, player) {
            continue;
        }
        let Ok((_, targeted)) = joints.get(p.joint) else { continue };
        p.warned = true;
        warn!(
            "animhealth: LOCAL rig {e} ({}) has not moved for {:.1} s in state {}: {}",
            lib.set_name(sm),
            p.still_s,
            lib.state_name(sm),
            reasons(&p, player, graph, &graphs, &clips, targeted)
        );
        // The local player never stays unposed: whatever dropped its targets or graph, put them back
        // (idempotent: the same components `runtime::attach` gives a rig).
        if repair_local() {
            let mut n = 0;
            for d in children.iter_descendants(e) {
                if let Ok(name) = names.get(d) {
                    commands.entity(d).try_insert((super::retarget::bone_id(name.as_str()), AnimatedBy(e)));
                    n += 1;
                }
            }
            if let Some(c) = lib.compiled(sm.set_index())
                && graph.is_none_or(|h| h.0.id() != c.graph.id())
            {
                commands.entity(e).try_insert(AnimationGraphHandle(c.graph.clone()));
            }
            warn!("animhealth: LOCAL rig {e} re-targeted ({n} joints) and its graph restored");
        }
    }
    if now < *next {
        return;
    }
    *next = now + PERIOD_S;
    let mut sets: std::collections::BTreeMap<String, SetCount> = Default::default();
    let mut worst: Vec<(f32, String)> = vec![];
    for (e, sm, p, player, graph, vis) in &rigs {
        let name = lib.set_name(sm).to_owned();
        let s = sets.entry(name.clone()).or_default();
        s.rigs += 1;
        if !vis.is_none_or(|v| v.get()) {
            continue;
        }
        s.shown += 1;
        let Ok((gt, targeted)) = joints.get(p.joint) else { continue };
        if !targeted {
            s.untargeted += 1;
        }
        if graph.is_some_and(|h| h.0.id() == AssetId::default()) {
            s.lod_now += 1;
        }
        if !on_screen(gt) {
            continue;
        }
        s.on_screen += 1;
        let (frozen, tpose) = exempt_static(lib.state_is_static(sm) || lib.weighted_trunk_static(sm, player), p.frozen(), p.tpose());
        s.frozen += frozen as u32;
        s.tpose += tpose as u32;
        s.sliding += p.sliding() as u32;
        if p.sliding() && worst.len() < 16 {
            worst.push((p.slide_s, format!("{e} {name} SLIDING at {:.1} m/s for {:.1} s in state {} (machine fed ground speed < 0.3)", p.speed, p.slide_s, lib.state_name(sm))));
        }
        if frozen || tpose {
            worst.push((
                p.still_s,
                format!(
                    "{e} {name}{} state {} still {:.1} s{}: {}",
                    if p.local { " LOCAL" } else { "" },
                    lib.state_name(sm),
                    p.still_s,
                    if tpose { " T-POSE" } else { "" },
                    reasons(p, player, graph, &graphs, &clips, targeted)
                ),
            ));
        }
    }
    if sets.is_empty() {
        return;
    }
    let total = sets.values().fold(SetCount::default(), |a, s| SetCount {
        rigs: a.rigs + s.rigs,
        shown: a.shown + s.shown,
        on_screen: a.on_screen + s.on_screen,
        frozen: a.frozen + s.frozen,
        tpose: a.tpose + s.tpose,
        sliding: a.sliding + s.sliding,
        lod_now: a.lod_now + s.lod_now,
        untargeted: a.untargeted + s.untargeted,
    });
    let per: Vec<String> = sets
        .iter()
        .filter(|(_, s)| s.shown > 0)
        .map(|(n, s)| format!("{n} {}/{} on screen, frozen {}, T-pose {}, sliding {}, lod-skipped {}, untargeted {}", s.on_screen, s.rigs, s.frozen, s.tpose, s.sliding, s.lod_now, s.untargeted))
        .collect();
    info!(
        "animhealth: rigs {} (shown {}, on screen {}) | frozen {} | T-pose {} | sliding {} | {}",
        total.rigs,
        total.shown,
        total.on_screen,
        total.frozen,
        total.tpose,
        total.sliding,
        per.join(" | ")
    );
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, w) in worst.iter().take(4) {
        info!("animhealth:   {w}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_classifies_still_moving_and_bind_pose() {
        let rest = Quat::IDENTITY;
        let mut p = PoseProbe::new(Entity::PLACEHOLDER, rest, false);
        for _ in 0..90 {
            p.sample(rest, 1.0 / 30.0);
            p.view(true, 1.0 / 30.0);
        }
        assert!(p.tpose() && p.frozen(), "{p:?}");
        let mut a = 0.0;
        for _ in 0..30 {
            a += 0.01;
            p.sample(Quat::from_rotation_x(a), 1.0 / 30.0);
            p.view(true, 1.0 / 30.0);
        }
        assert!(!p.tpose() && !p.frozen() && p.posed, "{p:?}");
        for _ in 0..30 {
            p.sample(Quat::from_rotation_x(a), 1.0 / 30.0);
            p.view(true, 1.0 / 30.0);
        }
        assert!(!p.frozen(), "1 s still is not frozen: {p:?}");
        for _ in 0..40 {
            p.sample(Quat::from_rotation_x(a), 1.0 / 30.0);
            p.view(true, 1.0 / 30.0);
        }
        assert!(p.frozen() && !p.tpose(), "{p:?}");
    }

    #[test]
    fn travel_flags_a_body_gliding_in_its_idle() {
        let mut p = PoseProbe::new(Entity::PLACEHOLDER, Quat::IDENTITY, false);
        let dt = 1.0 / 30.0;
        for i in 0..60 {
            p.travel(Vec3::new(i as f32 * 1.5 * dt, 0.0, 0.0), 0.0, dt);
        }
        assert!(p.sliding(), "1.5 m/s with the machine fed 0: {p:?}");
        for i in 60..120 {
            p.travel(Vec3::new(i as f32 * 1.5 * dt, 0.0, 0.0), 1.5, dt);
        }
        assert!(!p.sliding(), "fed its speed: {p:?}");
        // A snap (teleport) is not travel.
        let mut q = PoseProbe::new(Entity::PLACEHOLDER, Quat::IDENTITY, false);
        q.travel(Vec3::ZERO, 0.0, dt);
        q.travel(Vec3::X * 50.0, 0.0, dt);
        for _ in 0..60 {
            q.travel(Vec3::X * 50.0, 0.0, dt);
        }
        assert!(!q.sliding(), "{q:?}");
    }

    /// render-134 F: a rig that comes into view after a long off-screen freeze (or every rig behind
    /// a transit curtain, where nothing is on screen) is not frozen until it has been on screen
    /// and still for FROZEN_S; one that stays still on screen is.
    #[test]
    fn frozen_and_tpose_count_only_time_on_screen() {
        let dt = 1.0 / 30.0;
        let mut p = PoseProbe::new(Entity::PLACEHOLDER, Quat::IDENTITY, false);
        p.sample(Quat::from_rotation_x(0.2), dt);
        for _ in 0..(117 * 30) {
            p.sample(Quat::from_rotation_x(0.2), dt);
            p.view(false, dt);
        }
        assert!(p.still_s > 100.0 && !p.frozen(), "off screen for 117 s: {p:?}");
        for _ in 0..30 {
            p.sample(Quat::from_rotation_x(0.2), dt);
            p.view(true, dt);
        }
        assert!(!p.frozen(), "1 s in view (thaw pending): {p:?}");
        for _ in 0..45 {
            p.sample(Quat::from_rotation_x(0.2), dt);
            p.view(true, dt);
        }
        assert!(p.frozen(), "2.5 s in view and still: {p:?}");
        // Never posed: a T-pose only once on screen for a second.
        let mut q = PoseProbe::new(Entity::PLACEHOLDER, Quat::IDENTITY, false);
        for _ in 0..90 {
            q.sample(Quat::IDENTITY, dt);
            q.view(false, dt);
        }
        assert!(!q.tpose(), "{q:?}");
        for _ in 0..40 {
            q.sample(Quat::IDENTITY, dt);
            q.view(true, dt);
        }
        assert!(q.tpose(), "{q:?}");
    }

    /// The broom's seat bone never moves; its bristles do: a moving extra joint is movement.
    #[test]
    fn extra_joints_count_as_movement() {
        let dt = 1.0 / 30.0;
        let mut p = PoseProbe::new(Entity::PLACEHOLDER, Quat::IDENTITY, false);
        p.extra[0] = Some(Entity::PLACEHOLDER);
        for i in 0..120 {
            let t = Transform::from_rotation(Quat::from_rotation_z(i as f32 * 0.01));
            let moved = p.extra_moved(0, &t);
            p.sample_with(Quat::IDENTITY, moved, dt);
            p.view(true, dt);
        }
        assert!(!p.frozen() && !p.tpose(), "{p:?}");
        let t = Transform::from_rotation(Quat::from_rotation_z(5.0));
        for _ in 0..120 {
            let moved = p.extra_moved(0, &t);
            p.sample_with(Quat::IDENTITY, moved, dt);
            p.view(true, dt);
        }
        assert!(p.frozen(), "{p:?}");
    }

    #[test]
    fn static_clip_states_are_not_frozen() {
        let mut p = PoseProbe::new(Entity::PLACEHOLDER, Quat::IDENTITY, false);
        for _ in 0..600 {
            p.sample(Quat::from_rotation_y(0.3), 0.016);
            p.view(true, 0.016);
        }
        assert!(p.frozen(), "an animated rig this still is frozen: {p:?}");
        assert_eq!(exempt_static(false, p.frozen(), p.tpose()), (true, false));
        assert_eq!(exempt_static(true, p.frozen(), p.tpose()), (false, false));
    }

    #[test]
    fn spread_indices_cover_the_skeleton() {
        assert_eq!(spread_indices(0), [None; EXTRA_JOINTS]);
        assert_eq!(spread_indices(2), [Some(0), Some(1), None, None]);
        assert_eq!(spread_indices(40), [Some(5), Some(15), Some(25), Some(35)]);
    }

    #[test]
    fn health_systems_initialise_in_world() {
        let mut world = World::new();
        IntoSystem::into_system(install_probes).initialize(&mut world);
        IntoSystem::into_system(sample_probes).initialize(&mut world);
        IntoSystem::into_system(report).initialize(&mut world);
    }
}
