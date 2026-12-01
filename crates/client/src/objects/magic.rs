//! Castle magic (docs/design/castle-magic.md): HL's ambient enchanted props. Looping and scheduled
//! motion here is a pure function of the shared ambient clock and the actor's own HL seed, so every
//! client (and a late joiner) shows the same pose with nothing replicated.
//!
//! - **Self-arranging books** (`BP_SelfArrangingBooks_C`, family `selfarrange`): a row of books that
//!   lift off their shelf, fly along one of the actor's two splines tumbling on HL's `Rot1..4`
//!   curves, and settle at the far end; the next run flies them back. The run times come from the
//!   Blueprint's `MinTimerDelay`/`MaxTimerDelay` timer, the flight speed from its play rate
//!   (`PlayRate * 550 / splineLength` on the 6 s `PathCurve` timeline), each book starts 0.2 s after
//!   the one before. HL only moves them when the player is within `DistanceLoadInArea`.

use bevy::prelude::*;
use serde_json::Value;

use super::{
    ObjectPart, ObjectSettings,
    behave::{AmbientClock, Focus},
    data::{CurveJson, Loaded, ObjectJson},
};

/// Seconds between the starts of consecutive books (the Blueprint's 0.2 s stagger).
const STAGGER_S: f32 = 0.2;
/// Length of HL's `PathCurve` / `Rot*Curve` timelines, in timeline seconds.
const TIMELINE_S: f32 = 6.0;
/// The Blueprint divides this (cm) by the spline length to scale the play rate.
const SPEED_REF_CM: f32 = 550.0;
/// Spline samples per arc-length lookup table (per segment).
const LUT_PER_SEGMENT: usize = 24;

/// The clock the magic runs on: the shared ambient clock, or (screenshots only)
/// `OPENHL_MAGIC_AT=<secs>` (`OPENHL_BOOKS_AT` is the older name) freezes it at one time.
fn magic_clock(clock: &AmbientClock, time: &Time, settings: &ObjectSettings) -> f64 {
    static FORCE: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    FORCE
        .get_or_init(|| ["OPENHL_MAGIC_AT", "OPENHL_BOOKS_AT"].iter().find_map(|k| std::env::var(k).ok().and_then(|v| v.parse().ok())))
        .unwrap_or_else(|| clock.now(time, settings))
}

// ---------------------------------------------------------------------------
// Splines
// ---------------------------------------------------------------------------

/// A UE spline (Hermite, cubic in `InVal`) resampled by arc length.
#[derive(Debug, Clone, Default)]
pub struct Spline {
    pts: Vec<Vec3>,
    /// Cumulative length at each sample (m).
    cum: Vec<f32>,
}

impl Spline {
    /// From the exporter's `points` (`{t, p, a, l}`: InVal, position, arrive and leave tangents, in
    /// glTF metres of the actor's local frame).
    pub fn from_json(points: &[Value]) -> Option<Self> {
        let v3 = |p: &Value, k: &str| -> Option<Vec3> {
            let a = p.get(k)?.as_array()?;
            Some(Vec3::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32))
        };
        let ctl: Vec<(Vec3, Vec3, Vec3)> = points.iter().filter_map(|p| Some((v3(p, "p")?, v3(p, "a")?, v3(p, "l")?))).collect();
        (ctl.len() >= 2).then(|| Self::from_controls(&ctl))
    }

    /// `(position, arrive tangent, leave tangent)` per key, unit InVal spacing.
    pub fn from_controls(ctl: &[(Vec3, Vec3, Vec3)]) -> Self {
        let mut pts = vec![ctl[0].0];
        for w in ctl.windows(2) {
            let (p0, l0) = (w[0].0, w[0].2);
            let (p1, a1) = (w[1].0, w[1].1);
            for i in 1..=LUT_PER_SEGMENT {
                let s = i as f32 / LUT_PER_SEGMENT as f32;
                let (s2, s3) = (s * s, s * s * s);
                pts.push(p0 * (2.0 * s3 - 3.0 * s2 + 1.0) + l0 * (s3 - 2.0 * s2 + s) + p1 * (-2.0 * s3 + 3.0 * s2) + a1 * (s3 - s2));
            }
        }
        let mut cum = vec![0.0];
        for w in pts.windows(2) {
            cum.push(cum.last().copied().unwrap_or(0.0) + w[0].distance(w[1]));
        }
        Self { pts, cum }
    }

    /// Total length (m).
    pub fn length(&self) -> f32 {
        self.cum.last().copied().unwrap_or(0.0)
    }

    /// Point at `alpha` (0..1) of the length.
    pub fn at(&self, alpha: f32) -> Vec3 {
        let d = alpha.clamp(0.0, 1.0) * self.length();
        let i = self.cum.partition_point(|&c| c <= d).clamp(1, self.pts.len().saturating_sub(1).max(1));
        if self.pts.len() < 2 {
            return self.pts.first().copied().unwrap_or(Vec3::ZERO);
        }
        let (c0, c1) = (self.cum[i - 1], self.cum[i]);
        let f = if c1 > c0 { ((d - c0) / (c1 - c0)).clamp(0.0, 1.0) } else { 0.0 };
        self.pts[i - 1].lerp(self.pts[i], f)
    }
}

// ---------------------------------------------------------------------------
// Schedule
// ---------------------------------------------------------------------------

/// Deterministic uniform 0..1 from a seed and an index (SplitMix64 finaliser).
fn rand01(seed: u32, k: u32) -> f32 {
    let mut x = (seed as u64) << 32 | k as u64;
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    ((x >> 40) as f32) / (1u64 << 24) as f32
}

/// The books' run schedule: run `k` starts at `t_k`; even runs fly forward on spline
/// `rand(k / 2) % n`, odd runs fly the same spline back.
#[derive(Debug, Clone)]
pub struct Plan {
    pub seed: u32,
    pub first_s: f64,
    pub min_s: f32,
    pub max_s: f32,
    pub play_rate: f32,
    /// Spline lengths (m).
    pub lengths: Vec<f32>,
    pub books: usize,
}

/// Where the books are at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// Per-book timeline seconds (0..6) and whether the timeline plays forward; `None` = at rest.
    pub active: Option<(usize, bool, f32)>,
    /// Rest alpha along `spline` (0 at the shelf, 1 at the far end) when no run is active.
    pub rest_spline: usize,
    pub rest_alpha: f32,
    /// Seconds into the active run (0 when idle).
    pub dt: f32,
}

impl Plan {
    fn spline_of(&self, pair: u32) -> usize {
        (rand01(self.seed ^ 0x5bd1_e995, pair) * self.lengths.len() as f32) as usize % self.lengths.len().max(1)
    }

    /// Timeline seconds per real second on `spline` (the Blueprint's `PlayRate * 550 / length`).
    pub fn rate(&self, spline: usize) -> f32 {
        let len_cm = (self.lengths.get(spline).copied().unwrap_or(1.0) * 100.0).max(1.0);
        self.play_rate * SPEED_REF_CM / len_cm
    }

    /// Real seconds one run lasts, last book included.
    pub fn run_s(&self, k: u32) -> f32 {
        let s = self.spline_of(k / 2);
        TIMELINE_S / self.rate(s) + STAGGER_S * self.books.saturating_sub(1) as f32
    }

    /// Start of run `k + 1` given run `k` started at `t`.
    fn next_start(&self, k: u32, t: f64) -> f64 {
        t + self.run_s(k) as f64 + (self.min_s + (self.max_s - self.min_s) * rand01(self.seed, k)) as f64
    }

    /// The run in progress at `t`: walks the schedule from `(k, t_k)` (a cursor the caller keeps;
    /// start at `(0, first_s)`; call again from the start if the clock went backwards).
    pub fn advance(&self, k: &mut u32, t_k: &mut f64, t: f64) {
        for _ in 0..1_000_000 {
            let next = self.next_start(*k, *t_k);
            if t >= next {
                *k += 1;
                *t_k = next;
            } else {
                break;
            }
        }
    }

    /// The pose at `t` for cursor `(k, t_k)` already advanced to `t`.
    pub fn pose(&self, k: u32, t_k: f64, t: f64) -> Pose {
        let dt = t - t_k;
        if dt >= 0.0 && dt < self.run_s(k) as f64 {
            let spline = self.spline_of(k / 2);
            return Pose { active: Some((spline, k % 2 == 0, self.rate(spline))), rest_spline: spline, rest_alpha: 0.0, dt: dt as f32 };
        }
        // Idle: `k` runs are finished before this one (before the first run: none).
        let done = if dt < 0.0 { k } else { k + 1 };
        let pair = if done % 2 == 1 { (done - 1) / 2 } else { done / 2 };
        Pose { active: None, rest_spline: self.spline_of(pair), rest_alpha: (done % 2) as f32, dt: 0.0 }
    }
}

/// One book's `(alpha along its spline, rotation angle rad)` in a pose.
pub fn book_state(pose: &Pose, j: usize, path: &CurveJson, rot: &CurveJson) -> (f32, f32) {
    match pose.active {
        None => (pose.rest_alpha, 0.0),
        Some((_, forward, rate)) => {
            let tt = ((pose.dt - STAGGER_S * j as f32).max(0.0) * rate).min(TIMELINE_S);
            let tt = if forward { tt } else { TIMELINE_S - tt };
            (path.eval(tt).clamp(0.0, 1.0), rot.eval(tt))
        }
    }
}

// ---------------------------------------------------------------------------
// Component + systems
// ---------------------------------------------------------------------------

/// One self-arranging bookshelf actor (on the object root).
#[derive(Component)]
pub struct SelfArrange {
    books: Vec<(Entity, Transform)>,
    splines: Vec<Spline>,
    plan: Plan,
    path: CurveJson,
    rot: [CurveJson; 4],
    near_m: f32,
    k: u32,
    t_k: f64,
    last_t: f64,
    /// The pose last written, so an idle shelf costs nothing.
    last: Option<(Option<usize>, u32)>,
}

/// Build the component for a `selfarrange` object (called from `behave::attach`).
pub fn attach(commands: &mut Commands, root: Entity, o: &ObjectJson, parts: &std::collections::HashMap<String, Entity>, d: &Loaded) {
    let Some(b) = o.params.get("books") else { return };
    let curve = |k: Option<&Value>| k.and_then(Value::as_str).and_then(|k| d.json.curves.get(k)).cloned();
    let (Some(path), Some(splines_j)) = (curve(b.get("path_curve")), b.get("splines").and_then(Value::as_array)) else { return };
    let rot_j = b.get("rot_curves").and_then(Value::as_array);
    let rot: Vec<CurveJson> = (0..4).map(|i| rot_j.and_then(|r| curve(r.get(i))).unwrap_or_default()).collect();
    let splines: Vec<Spline> = splines_j.iter().filter_map(|s| Spline::from_json(s.get("points")?.as_array()?)).collect();
    if splines.is_empty() {
        return;
    }
    // Books in row order (their placed offsets run along the shelf; the Blueprint's array order is
    // the component order, which the exporter keeps).
    let books: Vec<(Entity, Transform)> = o
        .parts
        .iter()
        .filter(|p| p.kind == "StaticMeshComponent" && p.mesh.is_some())
        .filter_map(|p| {
            let e = *parts.get(&p.name)?;
            let local = Transform::from_matrix(Mat4::from(super::data::tf(&o.t).compute_affine().inverse() * super::data::tf(&p.t).compute_affine()));
            Some((e, local))
        })
        .take(4)
        .collect();
    if books.is_empty() {
        return;
    }
    let f = |k: &str, d: f32| b.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32);
    let plan = Plan {
        seed: b.get("seed").and_then(Value::as_i64).unwrap_or(0) as i32 as u32,
        first_s: f("random_timer_s", 3.0) as f64,
        min_s: f("min_delay_s", 5.0),
        max_s: f("max_delay_s", 20.0).max(f("min_delay_s", 5.0)),
        play_rate: f("play_rate", 1.3),
        lengths: splines.iter().map(Spline::length).collect(),
        books: books.len(),
    };
    commands.entity(root).insert(SelfArrange {
        books,
        splines,
        path,
        rot: [rot[0].clone(), rot[1].clone(), rot[2].clone(), rot[3].clone()],
        near_m: f("near_cm", 2100.0) * 0.01,
        k: 0,
        t_k: plan.first_s,
        last_t: f64::MIN,
        plan,
        last: None,
    });
}

/// Drive every shelf near the focus from the shared clock.
pub(super) fn drive_books(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    clock: Res<AmbientClock>,
    focus: Res<Focus>,
    mut shelves: Query<(&mut SelfArrange, &GlobalTransform)>,
    mut parts: Query<&mut Transform, With<ObjectPart>>,
) {
    let t = magic_clock(&clock, &time, &settings);
    for (mut s, gt) in &mut shelves {
        // HL only runs the shelf near the player; far shelves keep their last pose and catch up
        // (the schedule is pure in the clock) the moment the player returns.
        if focus.pos().is_some_and(|f| gt.translation().distance_squared(f) > s.near_m * s.near_m * 4.0) {
            continue;
        }
        let s = &mut *s;
        if t < s.last_t {
            // The clock went backwards (reconnect, time scale change): restart the cursor.
            s.k = 0;
            s.t_k = s.plan.first_s;
            s.last = None;
        }
        s.last_t = t;
        s.plan.advance(&mut s.k, &mut s.t_k, t);
        let pose = s.plan.pose(s.k, s.t_k, t);
        if pose.active.is_none() && s.last == Some((None, s.k)) {
            continue;
        }
        s.last = Some((pose.active.map(|_| 0), s.k));
        let spline = &s.splines[pose.active.map_or(pose.rest_spline, |a| a.0).min(s.splines.len() - 1)];
        for (j, (e, rest)) in s.books.iter().enumerate() {
            let (alpha, angle) = book_state(&pose, j, &s.path, &s.rot[j.min(3)]);
            let Ok(mut tf) = parts.get_mut(*e) else { continue };
            tf.translation = rest.translation + spline.at(alpha);
            // Tumble about the book's own vertical axis (HL's curves are the angle in radians).
            tf.rotation = rest.rotation * Quat::from_rotation_y(angle);
            tf.scale = rest.scale;
        }
    }
}

// ---------------------------------------------------------------------------
// Suits of armour: idle breaks
// ---------------------------------------------------------------------------

/// Names (objects.json `anims` keys) of an armour's idle-break clips (`params.armor.idles`).
pub(super) fn idle_clips(o: &ObjectJson) -> Vec<String> {
    o.params.pointer("/armor/idles").or_else(|| o.params.pointer("/cycle/clips")).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// On a magic armour's skeletal scene (next to its `ObjectAnim`, whose `extra` clips are the idle
/// breaks): the pose holds, and now and then (every 25 to 60 s, from the shared clock and the
/// armour's id) it plays one fidget or brush clip and returns to the pose.
#[derive(Component, Default)]
pub(super) struct ArmourIdle {
    /// Shop-window toys: the main clip then the extras play back to back, forever.
    pub(super) cycle: bool,
    seed: u32,
    /// The extra clip playing now (`None` = the pose).
    cur: Option<usize>,
}

impl ArmourIdle {
    pub(super) fn new(cycle: bool) -> Self {
        Self { cycle, ..default() }
    }
}

/// Slot length (s) of an armour's break schedule.
const BREAK_SLOT_MIN_S: f32 = 25.0;
const BREAK_SLOT_SPAN_S: f32 = 35.0;
/// Quiet time kept at the end of each slot so a break never runs into the next.
const BREAK_QUIET_S: f32 = 14.0;
/// Only armour this near the player is posed.
const BREAK_NEAR_M: f32 = 30.0;

/// Which extra clip plays at clock `t` and how far into it: a pure function of `seed` and `t`.
pub fn break_at(seed: u32, t: f64, durations: &[f32]) -> Option<(usize, f32)> {
    if durations.is_empty() {
        return None;
    }
    let slot = BREAK_SLOT_MIN_S + BREAK_SLOT_SPAN_S * rand01(seed, 0xffff_0000);
    let phase = slot * rand01(seed, 0xffff_0001);
    let x = t + phase as f64;
    let n = (x / slot as f64).floor();
    let pos = (x - n * slot as f64) as f32;
    let n = n as i64 as u32;
    let start = rand01(seed, n) * (slot - BREAK_QUIET_S).max(1.0);
    let j = (rand01(seed ^ 0x9e37_79b9, n) * durations.len() as f32) as usize % durations.len();
    let local = pos - start;
    (local >= 0.0 && local < durations[j]).then_some((j, local))
}

/// Which clip of a back-to-back sequence plays at `t`, and how far in.
pub fn cycle_at(t: f64, durations: &[f32]) -> (usize, f32) {
    let total: f64 = durations.iter().map(|d| (*d as f64).max(1e-3)).sum();
    let mut x = t.rem_euclid(total.max(1e-3));
    for (i, d) in durations.iter().enumerate() {
        let d = (*d as f64).max(1e-3);
        if x < d {
            return (i, x as f32);
        }
        x -= d;
    }
    (0, 0.0)
}

pub(super) fn armour_idle(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    clock: Res<AmbientClock>,
    focus: Res<Focus>,
    parents: Query<&ChildOf>,
    objects: Query<&super::WorldObject>,
    mut q: Query<(Entity, &mut ArmourIdle, &mut super::behave::ObjectAnim, &mut AnimationPlayer, &GlobalTransform, Option<&super::behave::AnimMeshes>)>,
    seen: super::behave::PropSeen,
    mut stats: ResMut<super::behave::PropAnimStats>,
) {
    let t = magic_clock(&clock, &time, &settings);
    let view = seen.view();
    for (e, mut st, mut a, mut p, gt, meshes) in &mut q {
        if focus.pos().is_some_and(|f| gt.translation().distance_squared(f) > BREAK_NEAR_M * BREAK_NEAR_M) {
            // Main-thread pass (`OPENHL_PROP_FAR_STOP`): stop the paused clip (same pose; left
            // active, `animate_targets` re-applied it to every joint every frame).
            if super::behave::far_stop_enabled() && (st.cur.is_some() || p.playing_animations().next().is_some()) {
                p.stop_all();
                st.cur = None;
            }
            continue;
        }
        // Main-thread pass (`OPENHL_PROP_ANIM_SEEN`): not seen = not posed; the pose is a pure
        // function of the clock and the object's id, so it is exact again when seen.
        if !seen.seen(&view, meshes, gt.translation()) {
            stats.skipped += 1;
            if st.cur.is_some() || p.playing_animations().next().is_some() {
                p.stop_all();
                st.cur = None;
            }
            continue;
        }
        stats.posed += 1;
        if st.seed == 0 {
            // The scene sits under its part, which sits under the object.
            let id = parents.iter_ancestors(e).find_map(|a| objects.get(a).ok()).map_or("", |o| o.id.as_str());
            st.seed = id.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619)) | 1;
        }
        if st.cycle {
            // Main clip, then the extras, looping; a pure function of the clock and the object's id.
            let mut all = vec![(a.node, a.duration)];
            all.extend(a.extra.iter().copied());
            let (j, local) = cycle_at(t + (st.seed % 1000) as f64 * 0.37, &all.iter().map(|x| x.1).collect::<Vec<_>>());
            if st.cur != Some(j) {
                p.stop_all();
                st.cur = Some(j);
            }
            let node = all[j].0;
            let anim = match p.animation_mut(node) {
                Some(x) => x,
                None => p.start(node).pause(),
            };
            anim.set_seek_time(local);
            a.time = local;
            continue;
        }
        let durations: Vec<f32> = a.extra.iter().map(|x| x.1).collect();
        // `OPENHL_MAGIC_BREAKS=1` (screenshots): every armour is always mid-break.
        static ALWAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let want = if *ALWAYS.get_or_init(|| std::env::var("OPENHL_MAGIC_BREAKS").is_ok_and(|v| v == "1")) && !durations.is_empty() {
            let j = (st.seed as usize) % durations.len();
            Some((j, t.rem_euclid(durations[j] as f64) as f32))
        } else {
            break_at(st.seed, t, &durations)
        };
        let idx = want.map(|w| w.0);
        if st.cur != idx {
            p.stop_all();
            st.cur = idx;
        }
        let (node, local) = match want {
            Some((j, local)) => (a.extra[j].0, local),
            // The pose itself may be a loop (HndFwd's idle): the shared clock, like every looping prop.
            None => (a.node, t.rem_euclid(a.duration as f64) as f32),
        };
        let anim = match p.animation_mut(node) {
            Some(x) => x,
            None => p.start(node).pause(),
        };
        anim.set_seek_time(local);
        a.time = local;
    }
}

// ---------------------------------------------------------------------------
// House Cup hourglass
// ---------------------------------------------------------------------------

/// The Entrance Hall's `BP_HousePointsHourglass_C`: one jewel column per house (Gryffindor,
/// Hufflepuff, Ravenclaw, Slytherin, the Blueprint's component order). HL's native
/// `CheckHousesScore` (a 20 s timer; the code is in the game executable, not the data) sets the
/// columns; we show the server's House Cup (`HouseStandings`, the same for every client): each
/// column's height is the house's counted points over the leader's, with a stub so an empty house
/// still shows its jewel base. Inferred from the Blueprint's preview `points` array (10, 100, 150,
/// 5), a relative scale in the same way.
#[derive(Component)]
pub struct HouseGlass {
    cols: [(Entity, Transform); 4],
    /// Column height (scale y) now, eased toward the target.
    cur: [f32; 4],
}

const GLASS_HOUSES: [shared::appearance::House; 4] = [
    shared::appearance::House::Gryffindor,
    shared::appearance::House::Hufflepuff,
    shared::appearance::House::Ravenclaw,
    shared::appearance::House::Slytherin,
];
/// Lowest column height (fraction of full) so a house with no points still shows.
const GLASS_MIN: f32 = 0.08;
/// Mesh-local height of the column's base (m), kept fixed while it scales.
const GLASS_BASE_Y: f32 = 0.634;

pub fn glass_targets(rows: &[shared::school::HouseRow]) -> [f32; 4] {
    let lead = rows.iter().map(|r| r.points.max(0)).max().unwrap_or(0).max(1) as f32;
    GLASS_HOUSES.map(|h| {
        let p = rows.iter().find(|r| r.house == h).map_or(0, |r| r.points.max(0)) as f32;
        (p / lead).max(GLASS_MIN)
    })
}

pub(super) fn attach_houseglass(commands: &mut Commands, root: Entity, o: &ObjectJson, parts: &std::collections::HashMap<String, Entity>) {
    let inv = super::data::tf(&o.t).compute_affine().inverse();
    let col = |n: &str| -> Option<(Entity, Transform)> {
        let e = *parts.get(n)?;
        let p = o.parts.iter().find(|p| p.name == n)?;
        Some((e, Transform::from_matrix(Mat4::from(inv * super::data::tf(&p.t).compute_affine()))))
    };
    let (Some(g), Some(h), Some(r), Some(s)) = (col("GryffPoints"), col("HuffPoints"), col("RavPoints"), col("SlyPoints")) else { return };
    commands.entity(root).insert(HouseGlass { cols: [g, h, r, s], cur: [1.0; 4] });
}

pub(super) fn houseglass(
    time: Res<Time>,
    view: Option<Res<crate::school::SchoolView>>,
    focus: Res<Focus>,
    mut glasses: Query<(&mut HouseGlass, &GlobalTransform)>,
    mut parts: Query<&mut Transform, With<ObjectPart>>,
) {
    let rows = view.as_ref().and_then(|v| v.standings.as_ref()).map(|s| s.rows.as_slice());
    // Offline there are no standings: HL's Blueprint preview values stand in (10 / 100 / 150 / 5).
    let target = rows.map_or([10.0 / 150.0, 100.0 / 150.0, 1.0, 5.0 / 150.0], glass_targets);
    for (mut g, gt) in &mut glasses {
        if focus.pos().is_some_and(|f| gt.translation().distance_squared(f) > 60.0 * 60.0) {
            continue;
        }
        let k = (time.delta_secs() * 0.5).min(1.0);
        for i in 0..4 {
            g.cur[i] += (target[i] - g.cur[i]) * k;
            let (e, rest) = g.cols[i];
            let Ok(mut tf) = parts.get_mut(e) else { continue };
            let s = g.cur[i];
            // Scale the column's own up axis about its base.
            let up = rest.rotation * Vec3::Y;
            tf.scale = rest.scale * Vec3::new(1.0, s, 1.0);
            tf.translation = rest.translation + up * (GLASS_BASE_Y * rest.scale.y * (1.0 - s));
            tf.rotation = rest.rotation;
        }
    }
}

// ---------------------------------------------------------------------------
// Great Hall house banners
// ---------------------------------------------------------------------------

/// The Great Hall's 16 `BP_Banner_C` banners (`shouldReflectLeader`): HL's Blueprint shows the
/// leading house's banner (`DetermineLeaderChange_Banner` → `UpdateBanner` sets the mesh from
/// `houseToMeshA` / `houseToMeshB`). The exporter gives one part per house (`Banner_<House>`); this
/// shows the server's House Cup leader (`HouseStandings.leader`, the same for every client), else the
/// last term's winner, else Gryffindor (the Blueprint's own default mesh, `SM_HW_Banner_Gryf_A`).
/// The banners hang in HL's `MM_ClothMasked` wind material, so `objects::wind` sways them.
/// `OPENHL_BANNERS=0` (export and client): no banners, as before.
#[derive(Component)]
pub struct HouseBanner {
    parts: Vec<(shared::appearance::House, Entity)>,
    shown: Option<shared::appearance::House>,
}

pub(super) fn attach_banner(commands: &mut Commands, root: Entity, parts: &std::collections::HashMap<String, Entity>) {
    if !hlassets::export::objects::banners_enabled() {
        for e in parts.iter().filter(|(n, _)| n.starts_with("Banner_")).map(|(_, e)| e) {
            commands.entity(*e).insert(Visibility::Hidden);
        }
        return;
    }
    let found: Vec<(shared::appearance::House, Entity)> = GLASS_HOUSES.iter().filter_map(|h| parts.get(&format!("Banner_{h:?}")).map(|e| (*h, *e))).collect();
    if found.is_empty() {
        return;
    }
    for (_, e) in &found {
        commands.entity(*e).insert(Visibility::Hidden);
    }
    commands.entity(root).insert(HouseBanner { parts: found, shown: None });
}

/// The house the banners show: the Cup leader, else the last winner, else Gryffindor.
pub fn banner_house(standings: Option<&shared::school::HouseStandings>) -> shared::appearance::House {
    standings.and_then(|s| s.leader.or(s.last_winner)).unwrap_or(shared::appearance::House::Gryffindor)
}

pub(super) fn banners(view: Option<Res<crate::school::SchoolView>>, mut banners: Query<&mut HouseBanner>, mut vis: Query<&mut Visibility, With<ObjectPart>>) {
    if banners.is_empty() {
        return;
    }
    let want = banner_house(view.as_ref().and_then(|v| v.standings.as_ref()));
    for mut b in &mut banners {
        if b.shown == Some(want) {
            continue;
        }
        for (h, e) in &b.parts {
            if let Ok(mut v) = vis.get_mut(*e) {
                *v = if *h == want { Visibility::Inherited } else { Visibility::Hidden };
            }
        }
        b.shown = Some(want);
    }
}

// ---------------------------------------------------------------------------
// Ghost body vapor
// ---------------------------------------------------------------------------

/// HL's ghost vapor systems (`VFX_NS_Ghost_BodyVapor` is the generic one; Peeves and Fastidio have
/// their own per-garment sets, not used here).
pub const GHOST_VAPOR: (&str, &str) = ("VFX_NS_Ghost_BodyVapor", "/Game/VFX/Niagara/Basic/Ghost/VFX_NS_Ghost_BodyVapor");

/// Gives every ghost avatar HL's body-vapor Niagara system (`ambient_fx` plays it within 40 m, at
/// most 24 effects, and follows the ghost). `OPENHL_GHOST_VAPOR=0` turns it off (A/B).
pub(super) fn ghost_vapor(
    mut commands: Commands,
    avatars: Query<(Entity, &crate::net::avatar::RemoteAvatar), Without<super::ambient_fx::AmbientNiagara>>,
    npcs: Query<&shared::net::Npc>,
) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_GHOST_VAPOR").is_ok_and(|v| v != "0") || std::env::var("OPENHL_GHOST_VAPOR").is_err()) {
        return;
    }
    for (e, a) in &avatars {
        let Ok(npc) = npcs.get(a.data) else { continue };
        // Peeves and Fastidio have their own garment systems in HL; skip them rather than fake it.
        let c = npc.character.to_ascii_lowercase();
        if npc.kind == shared::ambient::NpcKind::Ghost && !c.contains("peeves") && !c.contains("fastidio") {
            commands.entity(e).insert(super::ambient_fx::AmbientNiagara::new(GHOST_VAPOR.1));
        }
    }
}

// ---------------------------------------------------------------------------
// Great Hall ceiling
// ---------------------------------------------------------------------------

/// The Great Hall's enchanted ceiling (`VFX_BP_GH_MagicalCeiling_Stars_Constant_C`): HL's Blueprint
/// shows the daylight dome (clouds + sky) by day and the night dome (night clouds + stars mask) by
/// night. The exporter gives it two dome parts; this shows one of them from the day/night cycle.
#[derive(Component)]
pub struct Ceiling {
    day: Entity,
    night: Entity,
    night_now: Option<bool>,
}

pub(super) fn attach_ceiling(commands: &mut Commands, root: Entity, parts: &std::collections::HashMap<String, Entity>) {
    if let (Some(&day), Some(&night)) = (parts.get("Skydome"), parts.get("Skydome_Night")) {
        commands.entity(root).insert(Ceiling { day, night, night_now: None });
    }
}

/// Night when the sun's intensity is nearly gone (the same rule the fixtures' night lamps use);
/// without the cycle the authored daylight dome stays.
pub(super) fn ceiling_switch(dn: Option<Res<crate::daynight::DayNight>>, mut q: Query<&mut Ceiling>, mut vis: Query<&mut Visibility>) {
    let night = dn.as_deref().filter(|_| crate::daynight::enabled()).is_some_and(|d| d.sun_unit < 0.12);
    for mut c in &mut q {
        if c.night_now == Some(night) {
            continue;
        }
        c.night_now = Some(night);
        if let Ok(mut v) = vis.get_mut(c.day) {
            *v = if night { Visibility::Hidden } else { Visibility::Inherited };
        }
        if let Ok(mut v) = vis.get_mut(c.night) {
            *v = if night { Visibility::Inherited } else { Visibility::Hidden };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banners_follow_the_cup_leader_and_initialise_in_world() {
        use bevy::ecs::system::RunSystemOnce;
        use shared::appearance::House;
        use shared::school::HouseStandings;
        assert_eq!(banner_house(None), House::Gryffindor);
        let mut s = HouseStandings { last_winner: Some(House::Ravenclaw), ..Default::default() };
        assert_eq!(banner_house(Some(&s)), House::Ravenclaw);
        s.leader = Some(House::Hufflepuff);
        assert_eq!(banner_house(Some(&s)), House::Hufflepuff);
        // The system runs in a World: only the leader's part is shown.
        let mut w = World::new();
        let rest = Transform::IDENTITY;
        let parts: Vec<(House, Entity)> = [House::Gryffindor, House::Slytherin].iter().map(|h| (*h, w.spawn((ObjectPart { name: format!("Banner_{h:?}"), rest }, Visibility::Hidden)).id())).collect();
        w.spawn(HouseBanner { parts: parts.clone(), shown: None });
        w.run_system_once(banners).unwrap();
        assert_eq!(*w.get::<Visibility>(parts[0].1).unwrap(), Visibility::Inherited);
        assert_eq!(*w.get::<Visibility>(parts[1].1).unwrap(), Visibility::Hidden);
    }

    #[test]
    fn cycle_plays_clips_back_to_back() {
        let d = [2.0f32, 3.0, 1.0];
        assert_eq!(cycle_at(0.5, &d), (0, 0.5));
        assert_eq!(cycle_at(2.0, &d), (1, 0.0));
        assert_eq!(cycle_at(5.5, &d), (2, 0.5));
        assert_eq!(cycle_at(6.25, &d), (0, 0.25));
    }

    #[test]
    fn ghost_vapor_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(ghost_vapor);
        s.initialize(&mut w);
    }

    #[test]
    fn ceiling_switch_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(ceiling_switch);
        s.initialize(&mut w);
    }

    #[test]
    fn glass_columns_follow_the_standings() {
        use shared::{appearance::House, school::HouseRow};
        let row = |house, points| HouseRow { house, points, members: 10, per_capita: 0.0 };
        let t = glass_targets(&[row(House::Slytherin, 300), row(House::Gryffindor, 150), row(House::Ravenclaw, 0)]);
        assert_eq!(t[3], 1.0);
        assert!((t[0] - 0.5).abs() < 1e-6);
        assert_eq!(t[2], GLASS_MIN, "empty house keeps a stub");
        assert_eq!(t[1], GLASS_MIN, "missing row too");
        assert_eq!(glass_targets(&[]), [GLASS_MIN; 4]);
    }

    #[test]
    fn houseglass_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(houseglass);
        s.initialize(&mut w);
    }

    #[test]
    fn armour_breaks_are_pure_sparse_and_bounded() {
        let durs = [3.0f32, 5.5, 4.0];
        let mut seen = std::collections::HashSet::new();
        let (mut active, total) = (0, 20_000);
        for i in 0..total {
            let t = i as f64 * 0.1;
            let a = break_at(77, t, &durs);
            assert_eq!(a, break_at(77, t, &durs));
            if let Some((j, local)) = a {
                assert!(local >= 0.0 && local < durs[j]);
                seen.insert(j);
                active += 1;
            }
        }
        assert_eq!(seen.len(), 3, "all idle clips get used");
        let frac = active as f32 / total as f32;
        assert!((0.03..0.35).contains(&frac), "armour is mostly still: {frac}");
        assert_eq!(break_at(1, 10.0, &[]), None);
    }

    fn plan() -> Plan {
        Plan { seed: 12345, first_s: 3.0, min_s: 5.0, max_s: 20.0, play_rate: 1.3, lengths: vec![2.3, 2.5], books: 4 }
    }

    fn lin(a: f32, b: f32) -> CurveJson {
        CurveJson { keys: vec![(0.0, a, 0.0, 0.0, "linear".into()), (6.0, b, 0.0, 0.0, "linear".into())] }
    }

    #[test]
    fn schedule_is_pure_in_the_clock() {
        let p = plan();
        let pose_at = |t: f64| {
            let (mut k, mut tk) = (0, p.first_s);
            p.advance(&mut k, &mut tk, t);
            (k, p.pose(k, tk, t))
        };
        // A late joiner at t and a client that watched all along agree.
        let (mut k, mut tk) = (0, p.first_s);
        let mut t = 0.0;
        while t < 600.0 {
            p.advance(&mut k, &mut tk, t);
            assert_eq!((k, p.pose(k, tk, t)), pose_at(t), "t={t}");
            t += 0.37;
        }
    }

    #[test]
    fn runs_alternate_out_and_back_on_one_spline() {
        let p = plan();
        let (mut k, mut tk) = (0, p.first_s);
        let mut last_rest = (0usize, 0.0f32);
        let mut runs = 0;
        let mut prev_active: Option<(usize, bool)> = None;
        let mut t = 0.0;
        while t < 400.0 {
            p.advance(&mut k, &mut tk, t);
            let pose = p.pose(k, tk, t);
            match pose.active {
                Some((s, fwd, _)) => {
                    if prev_active.is_none() {
                        // A forward run starts from rest 0, a backward run from rest 1, on the same spline.
                        assert_eq!(pose.rest_alpha, 0.0);
                        assert_eq!(fwd, last_rest.1 == 0.0, "direction follows where the books rest");
                        if !fwd {
                            assert_eq!(s, last_rest.0, "the way back uses the same spline");
                        }
                        runs += 1;
                    }
                    prev_active = Some((s, fwd));
                }
                None => {
                    prev_active = None;
                    last_rest = (pose.rest_spline, pose.rest_alpha);
                }
            }
            t += 0.05;
        }
        assert!(runs >= 15, "{runs} runs in 400 s");
    }

    #[test]
    fn books_start_staggered_and_settle() {
        let p = plan();
        let path = lin(0.0, 1.0);
        let rot = lin(0.0, 0.0);
        let pose = Pose { active: Some((0, true, p.rate(0))), rest_spline: 0, rest_alpha: 0.0, dt: 0.1 };
        assert!(book_state(&pose, 0, &path, &rot).0 > 0.0);
        assert_eq!(book_state(&pose, 1, &path, &rot).0, 0.0, "book 1 waits 0.2 s");
        let end = Pose { dt: p.run_s(0), ..pose };
        assert!((book_state(&end, 3, &path, &rot).0 - 1.0).abs() < 1e-3);
    }

    #[test]
    fn spline_is_arc_length_parametrised() {
        let ctl = vec![(Vec3::ZERO, Vec3::X, Vec3::X), (Vec3::new(1.0, 0.0, 0.0), Vec3::X, Vec3::X), (Vec3::new(2.0, 0.0, 0.0), Vec3::X, Vec3::X)];
        let s = Spline::from_controls(&ctl);
        assert!((s.length() - 2.0).abs() < 1e-3);
        assert!((s.at(0.5).x - 1.0).abs() < 1e-2);
        assert_eq!(s.at(0.0), Vec3::ZERO);
        assert!((s.at(1.0).x - 2.0).abs() < 1e-3);
    }

    #[test]
    fn armour_idle_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(armour_idle);
        s.initialize(&mut w);
    }

    #[test]
    fn drive_books_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(drive_books);
        s.initialize(&mut w);
    }
}
