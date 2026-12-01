//! HL's `PhysicalResponseComponent` (docs/design/spell-world-interactions.md §1.2 #3): spell-
//! reactive clutter — crate stacks, quills, ink pots, bells, bird cages, book rows, wall
//! hangings, paintings, the Room of Requirement's trash piles (18,139 placed). Each component is
//! a pivot with meshes attached under it and a `PhysicalResponseConfig` (`DA_PhysResponse_*`):
//! authored rotation / translation curves (plus per-axis additive ones), axis locks, a distance
//! falloff (full within 30 cm, nothing past 2.5 m) and random magnitude / time / direction
//! ranges. A spell landing near it plays the curves away from the hit, and the piece returns to
//! rest — it is not rigid-body physics.
//!
//! **Multiplayer:** the wobble is a pure function of a server event every client receives (the
//! `SpellFx` impact: position, direction, server tick) and the object's data; it starts at that
//! event's server tick on the shared render timeline and is seeded by (object, pivot, tick), so
//! every client draws the same wobble. Nothing persists (it lasts at most ~3 s), so there is no
//! replicated state and a late joiner simply sees the clutter at rest.

use std::sync::Arc;

use bevy::prelude::*;
use shared::movement::TICK_HZ;

use crate::{
    net::RenderTick,
    objects::{
        ObjectPart,
        data::{CurveJson, CurveKeys, PhysResponseJson},
    },
};

/// A spell hit the world here at server `tick` (written by `net::combat` when it plays the
/// server's impact / hit / fizzle, and for cone spells along the cone).
#[derive(Message, Clone, Copy, Debug)]
pub struct WorldImpact {
    pub pos: Vec3,
    /// The spell's travel direction (the push when the hit is right on the pivot).
    pub dir: Vec3,
    /// Blast radius (m): pieces within it count as hit at distance 0.
    pub radius: f32,
    pub tick: u32,
}

/// Beyond this (m) from the hit nothing reacts, whatever the falloff curve says.
const MAX_REACH_M: f32 = 2.6;

/// A `PhysicalResponseConfig` ready to evaluate.
#[derive(Debug)]
pub struct Response {
    rotation: Option<CurveJson>,
    translation: Option<CurveJson>,
    add_rotation: [Option<CurveJson>; 3],
    add_translation: [Option<CurveJson>; 3],
    falloff: Option<CurveJson>,
    /// UE local axes: [X+, X-, Y+, Y-, Z+, Z-] rotation locks, [X, Y, Z+, Z-] translation locks.
    rot_lock: [bool; 6],
    trans_lock: [bool; 4],
    /// Push direction jitter (deg, either way).
    yaw_jitter: f32,
    magnitude: [f32; 2],
    time: [f32; 2],
    duration: f32,
}

impl Response {
    pub fn from_json(j: &PhysResponseJson) -> Response {
        let c = |k: &Option<CurveKeys>| k.as_ref().filter(|k| !k.is_empty()).map(|k| CurveJson { keys: k.clone() });
        let v = |a: &Option<Vec<Option<CurveKeys>>>| -> [Option<CurveJson>; 3] {
            let get = |i: usize| a.as_ref().and_then(|a| a.get(i)).and_then(c);
            [get(0), get(1), get(2)]
        };
        let lock = |n: &str| j.locks.iter().any(|l| l == n);
        let rotation = c(&j.rotation);
        let translation = c(&j.translation);
        let add_rotation = v(&j.add_rotation);
        let add_translation = v(&j.add_translation);
        let duration = rotation
            .iter()
            .chain(translation.iter())
            .chain(add_rotation.iter().flatten())
            .chain(add_translation.iter().flatten())
            .map(|c| c.keys.last().map_or(0.0, |k| k.0))
            .fold(0.0f32, f32::max);
        let rr = j.random_rotation.unwrap_or([0.0; 3]);
        Response {
            rotation,
            translation,
            add_rotation,
            add_translation,
            falloff: c(&j.falloff),
            rot_lock: [lock("XRotationPositive"), lock("XRotationNegative"), lock("YRotationPositive"), lock("YRotationNegative"), lock("ZRotationPositive"), lock("ZRotationNegative")],
            trans_lock: [lock("XTranslation"), lock("YTranslation"), lock("ZTranslationUp"), lock("ZTranslationDown")],
            yaw_jitter: rr[0].abs().max(rr[1].abs()).max(rr[2].abs()),
            magnitude: j.random_magnitude.map(|x| x * j.magnitude_at_mass0),
            time: j.random_time.map(|x| x * j.time_at_mass0.max(0.05)),
            duration,
        }
    }

    /// Strength 0..1 at `dist_cm` from the hit (HL's `DistanceFalloff`; 30 cm → 1, 250 cm → 0).
    fn falloff(&self, dist_cm: f32) -> f32 {
        match &self.falloff {
            Some(c) => c.eval(dist_cm).clamp(0.0, 1.0),
            None => (1.0 - (dist_cm - 30.0) / 220.0).clamp(0.0, 1.0),
        }
    }

    /// The pivot-local offset (glTF axes, m) and rotation at curve time `ct` (s) of a hit pushing
    /// along `push` (pivot-local, glTF axes, horizontal unit) with strength `mag`.
    pub fn pose(&self, ct: f32, push: Vec3, mag: f32) -> (Vec3, Quat) {
        let ev = |c: &Option<CurveJson>| c.as_ref().map_or(0.0, |c| c.eval(ct));
        // Tilt away from the hit (the top leans along the push), then the additive per-axis
        // rotations. UE (x, y, z) is glTF (x, z, y), a handedness flip: a UE angle is the negated
        // glTF angle about the mapped axis.
        let tilt_axis = Vec3::Y.cross(push).normalize_or_zero();
        let mut rv = tilt_axis * ev(&self.rotation).to_radians();
        let ar = [ev(&self.add_rotation[0]), ev(&self.add_rotation[1]), ev(&self.add_rotation[2])].map(f32::to_radians);
        rv += Vec3::new(-ar[0], -ar[2], -ar[1]);
        rv *= mag;
        // Locks, in UE terms: UE x-angle = -gl.x, UE y-angle = -gl.z, UE z-angle = -gl.y.
        let mut ue = [-rv.x, -rv.z, -rv.y];
        for (i, a) in ue.iter_mut().enumerate() {
            if (*a > 0.0 && self.rot_lock[2 * i]) || (*a < 0.0 && self.rot_lock[2 * i + 1]) {
                *a = 0.0;
            }
        }
        let rv = Vec3::new(-ue[0], -ue[2], -ue[1]);
        // Translation (cm): along the push, plus the additive per-axis curves (UE local axes).
        let at = [ev(&self.add_translation[0]), ev(&self.add_translation[1]), ev(&self.add_translation[2])];
        let mut t = push * ev(&self.translation) + Vec3::new(at[0], at[2], at[1]);
        t *= mag * 0.01;
        if self.trans_lock[0] {
            t.x = 0.0;
        }
        if self.trans_lock[1] {
            t.z = 0.0;
        }
        if (t.y > 0.0 && self.trans_lock[2]) || (t.y < 0.0 && self.trans_lock[3]) {
            t.y = 0.0;
        }
        (t, Quat::from_scaled_axis(rv))
    }
}

/// One pivot of an object and the pieces attached under it.
pub struct WobbleGroup {
    /// Pivot transform, object-root-local.
    pub pivot: Transform,
    pub response: Arc<Response>,
    /// Piece entities and their rest transforms (object-root-local).
    pub pieces: Vec<(Entity, Transform)>,
    pub seed: u64,
    run: Option<Run>,
}

impl WobbleGroup {
    pub fn new(pivot: Transform, response: Arc<Response>, pieces: Vec<(Entity, Transform)>, seed: u64) -> WobbleGroup {
        WobbleGroup { pivot, response, pieces, seed, run: None }
    }
}

#[derive(Clone, Copy, Debug)]
struct Run {
    /// Server tick the hit landed.
    start: u32,
    /// Pivot-local push (glTF axes).
    push: Vec3,
    mag: f32,
    time_scale: f32,
}

/// On an object root: its wobbling pivots.
#[derive(Component)]
pub struct Wobble(pub Vec<WobbleGroup>);

#[derive(Resource, Default)]
struct WobbleStats {
    hits: u32,
    started: u32,
    last_log: f32,
}

pub struct WobblePlugin;

impl Plugin for WobblePlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<WorldImpact>().init_resource::<WobbleStats>().add_systems(Update, (start_wobbles, drive_wobbles).chain().in_set(crate::net::NetSet));
    }
}

/// splitmix64.
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn unit(x: u64) -> f32 {
    (x >> 40) as f32 / (1u64 << 24) as f32
}

fn start_wobbles(mut impacts: MessageReader<WorldImpact>, mut objects: Query<(&GlobalTransform, &mut Wobble)>, mut stats: ResMut<WobbleStats>) {
    let hits: Vec<WorldImpact> = impacts.read().copied().collect();
    if hits.is_empty() {
        return;
    }
    for (gt, mut w) in &mut objects {
        let root = gt.compute_transform();
        // Cheap reject on the object's origin (pieces sit within a few metres of it).
        if hits.iter().all(|h| h.pos.distance(root.translation) > MAX_REACH_M + h.radius + 4.0) {
            continue;
        }
        let root_rot_inv = root.rotation.inverse();
        for g in &mut w.0 {
            let pivot_world = gt.transform_point(g.pivot.translation);
            for h in &hits {
                let dist = (pivot_world.distance(h.pos) - h.radius).max(0.0);
                if dist > MAX_REACH_M {
                    continue;
                }
                let f = g.response.falloff(dist * 100.0);
                if f <= 0.01 {
                    continue;
                }
                let r = mix(g.seed ^ (h.tick as u64).wrapping_mul(0x2545_f491_4f6c_dd1d));
                let (r1, r2, r3) = (unit(r), unit(mix(r)), unit(mix(r ^ 0x5555)));
                let resp = &g.response;
                let mag = f * (resp.magnitude[0] + (resp.magnitude[1] - resp.magnitude[0]) * r1);
                let time_scale = (resp.time[0] + (resp.time[1] - resp.time[0]) * r2).max(0.05);
                // Away from the hit, flattened; straight along the spell when it is on the pivot.
                let mut away = (pivot_world - h.pos).with_y(0.0);
                if away.length_squared() < 0.01 {
                    away = h.dir.with_y(0.0);
                }
                let away = Quat::from_rotation_y(((r3 * 2.0 - 1.0) * resp.yaw_jitter).to_radians()) * away.normalize_or(Vec3::X);
                let push = (g.pivot.rotation.inverse() * (root_rot_inv * away)).with_y(0.0).normalize_or(Vec3::X);
                // A stronger new hit restarts it; a weaker one doesn't cut a running wobble short.
                if g.run.is_none_or(|run| mag >= run.mag * 0.5 || h.tick > run.start + (resp.duration * time_scale * TICK_HZ as f32) as u32) {
                    g.run = Some(Run { start: h.tick, push, mag, time_scale });
                    stats.started += 1;
                }
            }
        }
    }
    stats.hits += hits.len() as u32;
}

fn drive_wobbles(time: Res<Time>, render_tick: Res<RenderTick>, mut objects: Query<&mut Wobble>, mut parts: Query<&mut Transform, With<ObjectPart>>, mut stats: ResMut<WobbleStats>) {
    let t = render_tick.0;
    for mut w in &mut objects {
        for g in &mut w.0 {
            let Some(run) = g.run else { continue };
            let el = (t - run.start as f32) / TICK_HZ as f32;
            if el < 0.0 {
                continue; // the render timeline hasn't reached the hit yet
            }
            let ct = el / run.time_scale;
            let done = ct >= g.response.duration;
            let (off, rot) = if done { (Vec3::ZERO, Quat::IDENTITY) } else { g.response.pose(ct, run.push, run.mag) };
            // piece = pivot · wobble · pivot⁻¹ · rest (all object-root-local).
            let wob = Mat4::from(g.pivot.compute_affine()) * Mat4::from_rotation_translation(rot, off) * Mat4::from(g.pivot.compute_affine().inverse());
            for (e, rest) in &g.pieces {
                if let Ok(mut tf) = parts.get_mut(*e) {
                    let want = if done { *rest } else { Transform::from_matrix(wob * rest.to_matrix()) };
                    if *tf != want {
                        *tf = want;
                    }
                }
            }
            if done {
                g.run = None;
            }
        }
    }
    let now = time.elapsed_secs();
    if stats.hits > 0 && now - stats.last_log > 10.0 {
        stats.last_log = now;
        info!("wobble: {} spell hit(s) near clutter, {} wobble(s) started", stats.hits, stats.started);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(k: &[(f32, f32)]) -> Option<CurveKeys> {
        Some(k.iter().map(|&(t, v)| (t, v, 0.0, 0.0, "linear".to_owned())).collect())
    }

    #[test]
    fn tilts_away_returns_to_rest_and_honours_locks() {
        let j = PhysResponseJson {
            rotation: keys(&[(0.0, 0.0), (0.2, 20.0), (0.6, 0.0)]),
            translation: keys(&[(0.0, 0.0), (0.2, 10.0), (0.6, 0.0)]),
            add_rotation: None,
            add_translation: None,
            falloff: keys(&[(30.0, 1.0), (250.0, 0.0)]),
            locks: vec![],
            random_rotation: None,
            random_magnitude: [1.0, 1.0],
            random_time: [1.0, 1.0],
            magnitude_at_mass0: 1.0,
            time_at_mass0: 1.0,
        };
        let r = Response::from_json(&j);
        assert!((r.duration - 0.6).abs() < 1e-6);
        assert_eq!(r.falloff(10.0), 1.0);
        assert_eq!(r.falloff(300.0), 0.0);
        // Pushed along +X: the top leans toward +X and the piece slides 10 cm along +X.
        let (t, q) = r.pose(0.2, Vec3::X, 1.0);
        assert!((t.x - 0.1).abs() < 1e-4 && t.y.abs() < 1e-6);
        assert!((q * Vec3::Y).x > 0.3);
        let (t0, q0) = r.pose(0.6, Vec3::X, 1.0);
        assert!(t0.length() < 1e-5 && q0.angle_between(Quat::IDENTITY) < 1e-5);
        // A bell (UE: only X rotation, no translation).
        let bell = Response::from_json(&PhysResponseJson {
            locks: ["YRotationPositive", "YRotationNegative", "ZRotationPositive", "ZRotationNegative", "XTranslation", "YTranslation", "ZTranslationUp", "ZTranslationDown"].map(str::to_owned).to_vec(),
            ..j
        });
        // Pushed along glTF +Z (UE +Y): the tilt is about glTF X (UE X) and stays.
        let (t, q) = bell.pose(0.2, Vec3::Z, 1.0);
        assert!(t.length() < 1e-6);
        assert!(q.to_scaled_axis().x.abs() > 0.3);
        // Pushed along +X the tilt is about glTF Z (UE Y): locked.
        let (_, q) = bell.pose(0.2, Vec3::X, 1.0);
        assert!(q.angle_between(Quat::IDENTITY) < 1e-5);
    }
}
