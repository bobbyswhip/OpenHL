//! M4a server navigation (docs/research/npc-navigation.md §3): our own walkable
//! grid, sampled lazily from the world collision the server already streams
//! (HL's NavPower data is unreadable). A 2.5D A* over 0.5 m cells: each node is
//! a ground point found by a down-ray from just above its parent, so it follows
//! the storey it is on (stairs up to `STEP_UP` per cell), and every step is swept
//! with knee- and chest-high spheres so walls, railings and closed doors block.
//! The result is string-pulled to a few waypoints.
//!
//! - **Shared cache** ([`NavCache`]): ground samples and step checks are world
//!   facts, reused by every search (cleared when the loaded collision changes).
//! - **Time-sliced** ([`Search::step`]): a search runs a bounded number of
//!   expansions per call, so a long route never stalls the 60 Hz simulation.
//! - A search that exhausts [`MAX_EXPANSIONS`] returns the path to the closest
//!   reachable node (`complete = false`), with counters of why neighbours were
//!   rejected for diagnosis.

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, HashSet},
};

use avian3d::prelude::*;
use bevy::prelude::*;

/// Grid spacing (m).
pub const CELL: f32 = 0.5;
/// Highest step up / furthest step down between neighbouring cells (m).
const STEP_UP: f32 = 0.55;
const STEP_DOWN: f32 = 1.2;
/// W01: the highest single ledge the body's controller actually climbs (HL's `MaxStepHeight`).
/// A cell's rise above this is only walkable as a staircase: split at the half cell, each half
/// must fit (one 0.5 m ledge used to pass `STEP_UP` and left students stuck re-planning and
/// warping up stair towers).
const CLIMB: f32 = shared::movement::MAX_STEP_HEIGHT;
/// Steepest walkable surface (|normal.y| of 50°, the controller's max slope).
const MIN_NORMAL_Y: f32 = 0.64;
/// Probe radius (under the capsule's 0.35 m, so 0.7 m gaps pass) and heights.
const PROBE_R: f32 = 0.25;
const KNEE: f32 = 0.6;
const CHEST: f32 = 1.3;
/// rc94: a third probe at handrail height. The knee (0.35-0.85 m) and chest (1.05-1.55 m) spheres
/// left a gap a rail on posts at ~0.9-1 m slipped through: the crowd's first pathed strolls in the
/// Grand Staircase brushed the flights' handrails. `OPENHL_NPC_STAIRS=0`: knee and chest only.
const WAIST: f32 = 0.95;

fn probe_heights() -> &'static [f32] {
    if crate::npc_stairs::enabled() { &[KNEE, WAIST, CHEST] } else { &[KNEE, CHEST] }
}
/// Total budget of one search.
pub const MAX_EXPANSIONS: usize = 80_000;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    x: i32,
    z: i32,
    /// Floor height in 0.5 m steps (separates storeys over the same cell).
    y: i32,
}

fn key_of(p: Vec3) -> Key {
    Key { x: (p.x / CELL).round() as i32, z: (p.z / CELL).round() as i32, y: (p.y / 0.5).round() as i32 }
}

/// Why neighbours were rejected (diagnostics).
#[derive(Default, Clone, Copy, Debug)]
pub struct Rejects {
    pub no_ground: u32,
    pub steep: u32,
    pub step: u32,
    pub blocked: u32,
}

/// rc94: a walkable shape the searches count as ground although it is not (always) in the
/// spatial queries: the Grand Staircase's flying-stair `_COL` parts, which only exist while their
/// flight is built (`crate::npc_stairs`). With them as standing ground (and the live stair
/// colliders left out of the filter) a route over a flight is the same whether the flight is
/// built or apart at planning time, so the cache stays valid; the walker waits at the flight for
/// it to build.
#[derive(Clone)]
pub struct ExtraGround {
    pub collider: Collider,
    pub pos: Vec3,
    pub rot: Quat,
    /// World AABB.
    pub min: Vec3,
    pub max: Vec3,
}

impl ExtraGround {
    pub fn new(collider: Collider, pos: Vec3, rot: Quat) -> Self {
        let aabb = collider.aabb(pos, rot);
        Self { collider, pos, rot, min: aabb.min, max: aabb.max }
    }

    /// Down-ray hit (distance, |normal.y|) from `from` within `max`.
    pub fn down_hit(&self, from: Vec3, max: f32) -> Option<(f32, f32)> {
        if from.x < self.min.x || from.x > self.max.x || from.z < self.min.z || from.z > self.max.z || from.y < self.min.y || from.y - max > self.max.y {
            return None;
        }
        // Hollow: a ray starting inside the closed `_COL` shell meets its top from below.
        self.collider.cast_ray(self.pos, self.rot, from, Vec3::NEG_Y, max, false).map(|(d, n)| (d, n.y.abs()))
    }
}

/// The nearest down-ray hit among `extra` (distance, |normal.y|).
pub fn extra_down_hit(extra: &[ExtraGround], from: Vec3, max: f32) -> Option<(f32, f32)> {
    extra.iter().filter_map(|e| e.down_hit(from, max)).min_by(|a, b| a.0.total_cmp(&b.0))
}

/// Ground samples and step checks, shared by all searches.
#[derive(Resource, Default)]
pub struct NavCache {
    ground: HashMap<(i32, i32, i32), Result<f32, bool>>,
    pass: HashMap<(Key, Key), bool>,
    pub hits: u64,
    pub misses: u64,
    /// rc94: extra standing ground ([`ExtraGround`]); set it with [`NavCache::set_extra`].
    pub extra: std::sync::Arc<Vec<ExtraGround>>,
}

impl NavCache {
    pub fn clear(&mut self) {
        self.ground.clear();
        self.pass.clear();
    }

    /// Replaces the extra standing ground (clears the cached samples when it changed).
    pub fn set_extra(&mut self, extra: std::sync::Arc<Vec<ExtraGround>>) {
        if !std::sync::Arc::ptr_eq(&self.extra, &extra) {
            self.extra = extra;
            self.clear();
        }
    }

    /// Ground under (cell x, z) near height `y_ref`; `Err(true)` = too steep, `Err(false)` = none.
    fn ground(&mut self, spatial: &SpatialQuery, filter: &SpatialQueryFilter, x: i32, z: i32, y_ref: f32) -> Result<f32, bool> {
        let k = (x, z, (y_ref / 0.25).round() as i32);
        if let Some(r) = self.ground.get(&k) {
            self.hits += 1;
            return *r;
        }
        self.misses += 1;
        let r = ground_ray_with(spatial, filter, &self.extra, x as f32 * CELL, z as f32 * CELL, y_ref);
        self.ground.insert(k, r);
        r
    }

    fn passable(&mut self, spatial: &SpatialQuery, filter: &SpatialQueryFilter, a: Vec3, b: Vec3) -> bool {
        let k = (key_of(a), key_of(b));
        if let Some(r) = self.pass.get(&k) {
            self.hits += 1;
            return *r;
        }
        self.misses += 1;
        let r = passable_with(spatial, filter, &self.extra, a, b);
        self.pass.insert(k, r);
        r
    }
}

/// Down-ray from above (x, z) at `y_ref`: the walkable surface within step range.
pub fn ground_ray(spatial: &SpatialQuery, filter: &SpatialQueryFilter, x: f32, z: f32, y_ref: f32) -> Result<f32, bool> {
    ground_ray_with(spatial, filter, &[], x, z, y_ref)
}

/// [`ground_ray`] with [`ExtraGround`] counted as solid: the nearer surface of the two.
pub fn ground_ray_with(spatial: &SpatialQuery, filter: &SpatialQueryFilter, extra: &[ExtraGround], x: f32, z: f32, y_ref: f32) -> Result<f32, bool> {
    let from = Vec3::new(x, y_ref + STEP_UP + 0.45, z);
    let max = STEP_UP + 0.45 + STEP_DOWN;
    let world = spatial.cast_ray(from, Dir3::NEG_Y, max, true, filter).map(|h| (h.distance, h.normal.y.abs()));
    let (distance, normal_y) = match (world, extra_down_hit(extra, from, max)) {
        (Some(w), Some(e)) => {
            if e.0 < w.0 {
                e
            } else {
                w
            }
        }
        (Some(h), None) | (None, Some(h)) => h,
        (None, None) => return Err(false),
    };
    // Started inside a solid (a table, a wall): not standable.
    if distance <= 1e-4 {
        return Err(false);
    }
    // Trimesh triangles may face either way; a floor is a floor.
    if normal_y < MIN_NORMAL_Y {
        return Err(true);
    }
    Ok(from.y - distance)
}

/// Ground near `p` (feet) within `window` metres up or down. A ray that starts inside a solid
/// (a table, a low beam, a blocking volume above the point) reports distance 0: it is retried
/// from lower starts, so a point under furniture still finds the floor it stands on
/// (docs/design/npc-schedules.md: Great Hall bench places).
pub fn snap_to_ground(spatial: &SpatialQuery, filter: &SpatialQueryFilter, p: Vec3, window: f32) -> Option<Vec3> {
    for up in [window, window * 0.5, 0.6, 0.25] {
        let from = p + Vec3::Y * up;
        if let Some(hit) = spatial.cast_ray(from, Dir3::NEG_Y, up + window, true, filter)
            && hit.distance > 1e-4
        {
            return Some(from - Vec3::Y * hit.distance);
        }
    }
    None
}

/// Can a character step from `a` to `b` (feet)? Knee- and chest-high sweeps.
pub(crate) fn passable(spatial: &SpatialQuery, filter: &SpatialQueryFilter, a: Vec3, b: Vec3) -> bool {
    let probe = Collider::sphere(PROBE_R);
    let rise = (b.y - a.y).max(0.0);
    for &h in probe_heights() {
        let (p, q) = (a + Vec3::Y * (h + rise), b + Vec3::Y * h);
        let d = q - p;
        let Ok(dir) = Dir3::new(d) else { continue };
        let cfg = ShapeCastConfig { max_distance: d.length(), ignore_origin_penetration: true, ..default() };
        if spatial.cast_shape(&probe, p, Quat::IDENTITY, dir, &cfg, filter).is_some() {
            return false;
        }
    }
    true
}

/// [`passable`], with [`ExtraGround`] as solid too (rc94: a flight's walls and soffit block a step
/// whether or not the flight is built, as its walkable top is ground either way): the knee- and
/// chest-high probe points every 0.25 m along the step are kept `PROBE_R` off every extra shape.
pub(crate) fn passable_with(spatial: &SpatialQuery, filter: &SpatialQueryFilter, extra: &[ExtraGround], a: Vec3, b: Vec3) -> bool {
    passable(spatial, filter, a, b) && !extra_blocks(extra, a, b)
}

fn extra_blocks(extra: &[ExtraGround], a: Vec3, b: Vec3) -> bool {
    if extra.is_empty() {
        return false;
    }
    let (lo, hi) = (a.min(b) - Vec3::splat(PROBE_R), a.max(b) + Vec3::new(PROBE_R, CHEST + PROBE_R + (b.y - a.y).max(0.0), PROBE_R));
    let near: Vec<&ExtraGround> = extra.iter().filter(|e| e.min.cmple(hi).all() && e.max.cmpge(lo).all()).collect();
    if near.is_empty() {
        return false;
    }
    let rise = (b.y - a.y).max(0.0);
    let n = ((b - a).length() / 0.25).ceil().max(1.0) as usize;
    probe_heights().iter().any(|&h| {
        let (p, q) = (a + Vec3::Y * (h + rise), b + Vec3::Y * h);
        (0..=n).any(|k| {
            let x = p.lerp(q, k as f32 / n as f32);
            near.iter().any(|e| shared::worldcol::aabb_dist(x, (e.min, e.max)) < PROBE_R && e.collider.distance_to_point(e.pos, e.rot, x, false) < PROBE_R)
        })
    })
}

/// A straight walk from `a` to `b` is clear (string pulling): sampled ground
/// along the line never gaps or steps too far, and the sweeps are clear.
/// A rise from `a` through the half-cell ground `mid` to `b` is two climbable ledges.
fn climbable_halves(a: f32, mid: f32, b: f32) -> bool {
    mid - a <= CLIMB && b - mid <= CLIMB && mid >= a - 0.05 && mid <= b + 0.05
}

/// W01: a straightened line climbs no steeper than 45 degrees plus one step. `ground_ray` takes
/// any face as floor, so a chord across a spiral stair's well read the underside of the turn
/// above as ground and pulled the next waypoint 4 m straight up (polish v7 run5: 57 of 58 stalls).
fn slope_ok(rise: f32, run: f32) -> bool {
    rise <= run + CLIMB
}

fn line_clear(spatial: &SpatialQuery, filter: &SpatialQueryFilter, extra: &[ExtraGround], a: Vec3, b: Vec3) -> bool {
    if !passable_with(spatial, filter, extra, a, b) {
        return false;
    }
    let flat = (b - a).with_y(0.0);
    let n = (flat.length() / (CELL * 0.5)).ceil().max(1.0) as usize;
    let mut y = a.y;
    for i in 1..=n {
        let f = i as f32 / n as f32;
        let p = a + flat * f;
        match ground_ray_with(spatial, filter, extra, p.x, p.z, y) {
            Ok(g) if g - y <= CLIMB && y - g <= STEP_UP && slope_ok(g - a.y, flat.length() * f) => y = g,
            _ => return false,
        }
    }
    (y - b.y).abs() < 0.6
}

#[derive(Clone, Copy)]
struct Node {
    feet: Vec3,
    g: f32,
    parent: Option<Key>,
}

#[derive(PartialEq)]
struct Open {
    f: f32,
    key: Key,
}

impl Eq for Open {}
impl Ord for Open {
    fn cmp(&self, o: &Self) -> Ordering {
        o.f.total_cmp(&self.f)
    }
}
impl PartialOrd for Open {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Outcome of a search.
#[derive(Debug, Clone)]
pub struct NavPath {
    /// Waypoints (feet), excluding the start; the last is the goal (or the
    /// closest reachable point).
    pub points: Vec<Vec3>,
    pub complete: bool,
    pub expansions: usize,
    pub rejects: Rejects,
    /// How far the end is from the goal (0 when complete).
    pub short_m: f32,
}

/// An A* search in progress.
pub struct Search {
    start: Vec3,
    goal: Vec3,
    nodes: HashMap<Key, Node>,
    open: BinaryHeap<Open>,
    best: (f32, Key),
    /// `expansions` when `best` last improved.
    best_at: usize,
    pub expansions: usize,
    pub rejects: Rejects,
}

impl Search {
    pub fn new(start: Vec3, goal: Vec3) -> Self {
        let k = key_of(start);
        let mut nodes = HashMap::new();
        nodes.insert(k, Node { feet: start, g: 0.0, parent: None });
        let mut open = BinaryHeap::new();
        let h = start.distance(goal);
        open.push(Open { f: h, key: k });
        Self { start, goal, nodes, open, best: (h, k), best_at: 0, expansions: 0, rejects: Rejects::default() }
    }

    /// Runs up to `budget` expansions; `Some` when finished.
    pub fn step(&mut self, cache: &mut NavCache, spatial: &SpatialQuery, filter: &SpatialQueryFilter, budget: usize) -> Option<NavPath> {
        let goal = self.goal;
        for _ in 0..budget {
            let Some(Open { key, .. }) = self.open.pop() else { return Some(self.finish(spatial, filter, &cache.extra, None)) };
            let node = self.nodes[&key];
            if node.feet.with_y(0.0).distance(goal.with_y(0.0)) < CELL * 1.2 && (node.feet.y - goal.y).abs() < 1.0 {
                return Some(self.finish(spatial, filter, &cache.extra, Some(key)));
            }
            self.expansions += 1;
            if self.expansions > MAX_EXPANSIONS || (self.best.0 <= crate::npc_tuning::NAV_NEAR_GOAL.get() && self.expansions - self.best_at > crate::npc_tuning::NAV_NEAR_STALL.get()) {
                return Some(self.finish(spatial, filter, &cache.extra, None));
            }
            for (dx, dz) in NEIGHBOURS {
                let Some(feet) = ground_step(cache, spatial, filter, key, node.feet.y, dx, dz, &mut self.rejects) else { continue };
                let gy = feet.y;
                let nk = key_of(feet);
                let g = node.g + node.feet.distance(feet) + (gy - node.feet.y).abs() * 0.5;
                if self.nodes.get(&nk).is_some_and(|n| n.g <= g) {
                    continue;
                }
                if !cache.passable(spatial, filter, node.feet, feet) {
                    self.rejects.blocked += 1;
                    continue;
                }
                self.nodes.insert(nk, Node { feet, g, parent: Some(key) });
                let h = feet.distance(goal);
                if h < self.best.0 {
                    self.best = (h, nk);
                    self.best_at = self.expansions;
                }
                // Weighted A*: greedy enough that long multi-room routes finish (paths
                // stay near-optimal in corridors; string pulling straightens them).
                self.open.push(Open { f: g + h * 1.8, key: nk });
            }
        }
        None
    }

    fn finish(&mut self, spatial: &SpatialQuery, filter: &SpatialQueryFilter, extra: &[ExtraGround], reached: Option<Key>) -> NavPath {
        let complete = reached.is_some();
        let end = reached.unwrap_or(self.best.1);
        let mut chain = vec![];
        let mut k = Some(end);
        while let Some(kk) = k {
            let n = self.nodes[&kk];
            chain.push(n.feet);
            k = n.parent;
        }
        chain.reverse();
        if complete {
            chain.push(self.goal);
        }
        // String pulling: from each anchor, the furthest node still walkable in a line.
        let mut points = vec![];
        let mut anchor = self.start;
        let mut i = 0;
        while i + 1 < chain.len() {
            let mut j = i + 1;
            let top = (i + 32).min(chain.len() - 1);
            let mut k = top;
            while k > i + 1 {
                if line_clear(spatial, filter, extra, anchor, chain[k]) {
                    j = k;
                    break;
                }
                k -= if k - i > 8 { 4 } else { 1 };
            }
            points.push(chain[j]);
            anchor = chain[j];
            i = j;
        }
        if points.is_empty() && complete {
            points.push(self.goal);
        }
        let end_feet = points.last().copied().unwrap_or(self.start);
        NavPath {
            points,
            complete,
            expansions: self.expansions,
            rejects: self.rejects,
            short_m: if complete { 0.0 } else { end_feet.distance(self.goal) },
        }
    }
}

/// The eight grid neighbours.
const NEIGHBOURS: [(i32, i32); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)];

/// The ground of the neighbour (`dx`, `dz`) of cell `key` (feet at `from_y`) when a character can
/// step onto it: ground within step range, a rise above one ledge only as a staircase. The sweeps
/// ([`passable`]) are separate.
#[allow(clippy::too_many_arguments)]
fn ground_step(cache: &mut NavCache, spatial: &SpatialQuery, filter: &SpatialQueryFilter, key: Key, from_y: f32, dx: i32, dz: i32, rejects: &mut Rejects) -> Option<Vec3> {
    let (cx, cz) = (key.x + dx, key.z + dz);
    let gy = match cache.ground(spatial, filter, cx, cz, from_y) {
        Ok(y) => y,
        Err(steep) => {
            if steep {
                rejects.steep += 1;
            } else {
                rejects.no_ground += 1;
            }
            return None;
        }
    };
    if gy - from_y > STEP_UP || from_y - gy > STEP_DOWN {
        rejects.step += 1;
        return None;
    }
    if gy - from_y > CLIMB {
        // More than one ledge: only a staircase (both half-cell rises climbable).
        let mx = (key.x as f32 + dx as f32 * 0.5) * CELL;
        let mz = (key.z as f32 + dz as f32 * 0.5) * CELL;
        let ok = match ground_ray_with(spatial, filter, &cache.extra, mx, mz, from_y) {
            Ok(my) => climbable_halves(from_y, my, gy),
            Err(_) => false,
        };
        if !ok {
            rejects.step += 1;
            return None;
        }
    }
    Some(Vec3::new(cx as f32 * CELL, gy, cz as f32 * CELL))
}

// ---------------------------------------------------------------------------
// Enclosure fill (rc91: the inside of a locked door)
// ---------------------------------------------------------------------------

/// How an enclosure [`Fill`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillEnd {
    /// Every walkable cell reachable from the start was visited (count) and none is
    /// `escape_m` from the origin: an enclosed space.
    Enclosed(usize),
    /// Got `escape_m` away, met unloaded collision, or outgrew the cap: the space goes on.
    Escaped,
}

/// A breadth-first flood of the walkable grid from one point, with the same step rules as
/// [`Search`], that tells an enclosed room from a space that leads on (rc91: the side of a locked
/// door nobody can reach without passing it). Time-sliced like [`Search`].
pub struct Fill {
    origin: Vec3,
    escape_m: f32,
    cap: usize,
    seen: HashSet<Key>,
    queue: std::collections::VecDeque<Vec3>,
    pub expansions: usize,
    pub rejects: Rejects,
}

impl Fill {
    /// From `start` (feet); escapes `escape_m` (horizontal) from `origin` or past `cap` cells.
    pub fn new(start: Vec3, origin: Vec3, escape_m: f32, cap: usize) -> Self {
        let mut seen = HashSet::new();
        seen.insert(key_of(start));
        Self { origin, escape_m, cap, seen, queue: std::collections::VecDeque::from([start]), expansions: 0, rejects: Rejects::default() }
    }

    /// Runs up to `budget` expansions; `Some` when finished. `wall(a, b)`: a step the fill may not
    /// take (the door's own doorway). `loaded(p)`: the world collision at `p` is in (a cell with
    /// no ground where it is not counts as an escape: unknown is never a wall).
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        cache: &mut NavCache,
        spatial: &SpatialQuery,
        filter: &SpatialQueryFilter,
        budget: usize,
        wall: impl Fn(Vec3, Vec3) -> bool,
        mut loaded: impl FnMut(Vec3) -> bool,
    ) -> Option<FillEnd> {
        for _ in 0..budget {
            let Some(feet) = self.queue.pop_front() else { return Some(FillEnd::Enclosed(self.seen.len())) };
            self.expansions += 1;
            if feet.with_y(0.0).distance(self.origin.with_y(0.0)) >= self.escape_m || self.seen.len() > self.cap {
                return Some(FillEnd::Escaped);
            }
            let key = key_of(feet);
            for (dx, dz) in NEIGHBOURS {
                let before = self.rejects.no_ground;
                let Some(next) = ground_step(cache, spatial, filter, key, feet.y, dx, dz, &mut self.rejects) else {
                    if self.rejects.no_ground > before {
                        let p = Vec3::new((key.x + dx) as f32 * CELL, feet.y, (key.z + dz) as f32 * CELL);
                        if !loaded(p) {
                            return Some(FillEnd::Escaped);
                        }
                    }
                    continue;
                };
                let nk = key_of(next);
                if self.seen.contains(&nk) || wall(feet, next) {
                    continue;
                }
                if !cache.passable(spatial, filter, feet, next) {
                    self.rejects.blocked += 1;
                    continue;
                }
                self.seen.insert(nk);
                self.queue.push_back(next);
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Crowd yielding
// ---------------------------------------------------------------------------

/// Gap a walker keeps between its capsule and a standing body's (m).
const YIELD_GAP: f32 = 0.25;
/// How far ahead a walker reacts to a body in its way (m).
const YIELD_LOOK: f32 = 2.0;
/// Bodies further above / below than this are on another storey or in the air (m).
const YIELD_DY: f32 = 1.6;
/// A turn sharper than this (rad) to get round a body: slow down while turning (HL's walkers
/// check their step rather than swing wide at full pace).
const YIELD_SHARP: f32 = 1.2;

/// How a crowd walker moves this frame ([`yield_to_bodies`]): heading (unit, flat), a factor on its
/// walk speed (0 = wait), and whether it deviates from its straight line at all.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Steer {
    pub dir: Vec3,
    pub speed: f32,
    pub yielding: bool,
}

/// Centre distance two bodies keep (two capsule radii plus [`YIELD_GAP`]).
fn yield_clear() -> f32 {
    2.0 * shared::movement::CAPSULE_RADIUS + YIELD_GAP
}

fn heading(v: Vec3) -> f32 {
    f32::atan2(v.x, v.z)
}

fn wrap(a: f32) -> f32 {
    (a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

/// HL's crowd walkers never walk through a player: one standing in the way is passed with a
/// sidestep (the heading just clears it, on the side the goal already lies), and one standing on
/// the walker's goal makes it wait short of the spot until it is free. `feet` / `goal`: the walker's
/// feet and destination; `bodies`: feet of the bodies to keep clear of (players). Pure, so the
/// rules are unit-tested; the caller checks a deviation is walkable ([`passable`]).
pub fn yield_to_bodies(feet: Vec3, goal: Vec3, bodies: &[Vec3]) -> Steer {
    let to_goal = (goal - feet).with_y(0.0);
    let len = to_goal.length();
    if len < 1e-3 {
        return Steer { dir: Vec3::ZERO, speed: 1.0, yielding: false };
    }
    let straight = to_goal / len;
    let clear = yield_clear();
    let near: Vec<Vec3> = bodies.iter().copied().filter(|b| (b.y - feet.y).abs() < YIELD_DY && b.with_y(0.0).distance(feet.with_y(0.0)) < YIELD_LOOK + clear).collect();
    if near.is_empty() {
        return Steer { dir: straight, speed: 1.0, yielding: false };
    }
    // Its goal is taken: stop short and wait for it to come free.
    if near.iter().any(|b| b.with_y(0.0).distance(goal.with_y(0.0)) < clear) && len < clear + 0.6 {
        return Steer { dir: straight, speed: 0.0, yielding: true };
    }
    // Already touching one (it stepped into the walker): ease away from it.
    if let Some(b) = near.iter().find(|b| b.with_y(0.0).distance(feet.with_y(0.0)) < clear * 0.8) {
        let away = (feet - *b).with_y(0.0).normalize_or(Vec3::new(-straight.z, 0.0, straight.x));
        let dir = (away + straight * 0.5).normalize_or(away);
        return Steer { dir, speed: 0.5, yielding: true };
    }
    // Bodies in the corridor ahead: take the heading that just clears the nearest; re-check the
    // others against the new heading (a few passes cover a small group).
    let mut dir = straight;
    let mut yielding = false;
    for _ in 0..3 {
        let blocker = near
            .iter()
            .map(|b| (*b - feet).with_y(0.0))
            .filter(|rel| {
                let along = rel.dot(dir);
                along > 0.0 && along < len + clear && (*rel - dir * along).length() < clear
            })
            .min_by(|a, b| a.length().total_cmp(&b.length()));
        let Some(rel) = blocker else { break };
        let d = rel.length();
        let half = (clear / d).min(1.0).asin();
        // Pass on the side the goal lies (from the body's bearing); dead ahead: to the right.
        let side = match wrap(heading(straight) - heading(rel)) {
            s if s.abs() < 1e-3 => -1.0,
            s => s.signum(),
        };
        let h = heading(rel) + side * (half + 0.05);
        dir = Vec3::new(h.sin(), 0.0, h.cos());
        yielding = true;
    }
    let turn = wrap(heading(dir) - heading(straight)).abs();
    Steer { dir, speed: if turn > YIELD_SHARP { 0.4 } else { 1.0 }, yielding }
}

/// Centre distance (m) inside which two NPCs ease apart ([`separate`]).
pub const SEPARATE_M: f32 = 0.8;

/// How near (m) the last stretch to a walker's own spot another NPC may stand before the walker
/// holds back ([`arrival_blocked`]): bodies touching. Under `stations::STANDING_CLEARANCE`, so a
/// neighbour on its own place beside the spot never holds anyone up.
pub const ARRIVE_CLEAR_M: f32 = 0.5;

/// Is another NPC (`others`: feet, key; `me` skipped) standing in, or stepping across, the last
/// stretch from `feet` to the walker's own spot `to`: within [`ARRIVE_CLEAR_M`] of it, ahead of the
/// walker, on its storey? The walker then waits rather than walk into them ([`separate`] does not
/// steer the last metre: the walker must reach its spot).
pub fn arrival_blocked(feet: Vec3, to: Vec3, me: u64, others: &[(Vec3, u64)]) -> bool {
    let seg = (to - feet).with_y(0.0);
    let len2 = seg.length_squared();
    others.iter().any(|&(p, key)| {
        let rel = (p - feet).with_y(0.0);
        let along = rel.dot(seg);
        if key == me || (p.y - feet.y).abs() > 1.0 || along <= 0.0 {
            return false;
        }
        let t = if len2 > 1e-6 { (along / len2).min(1.0) } else { 0.0 };
        (rel - seg * t).length() < ARRIVE_CLEAR_M
    })
}

/// How far ahead (m) a walker starts to swing wide of an NPC on its line ([`separate`]).
const SEPARATE_LOOK_M: f32 = 2.5;

/// Slowest a walker goes while it makes way for another NPC ([`separate`]): it never stands still.
const SEPARATE_MIN_SPEED: f32 = 0.3;

/// How a walker keeps out of other NPCs this frame ([`separate`]): heading (unit, flat) and a factor
/// on its walk speed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Apart {
    pub dir: Vec3,
    pub speed: f32,
}

/// NPC-to-NPC local avoidance (trailer2: two walkers walked inside each other). The walker at
/// `feet` heading `dir` (flat) keeps [`SEPARATE_M`] from every other NPC (`others`: feet, key) on
/// its storey:
/// - an NPC on its line within [`SEPARATE_LOOK_M`] ahead is passed wide (aiming [`SEPARATE_M`]
///   beside it), on the side away from it;
/// - inside [`SEPARATE_M`] it takes no step towards one (the part of its heading that closes on it
///   is dropped, so paths that cross at any angle slide past rather than converge) and eases
///   sideways away, harder the closer; it slows as much as it is held back, never below
///   [`SEPARATE_MIN_SPEED`], and never turns back.
///
/// Two bodies on the very same line pass on opposite sides by key. `free(dir)` says whether a
/// step that way stays on walkable floor: a sidestep into a wall is dropped. `me` is the walker's
/// own key (skipped).
pub fn separate(feet: Vec3, dir: Vec3, me: u64, others: &[(Vec3, u64)], free: impl Fn(Vec3) -> bool) -> Apart {
    let dir = dir.with_y(0.0).normalize_or_zero();
    let straight = Apart { dir, speed: 1.0 };
    if dir == Vec3::ZERO {
        return straight;
    }
    let left = Vec3::new(dir.z, 0.0, -dir.x);
    let near: Vec<(Vec3, u64)> = others.iter().copied().filter(|&(p, key)| key != me && (p.y - feet.y).abs() <= 1.0 && p.with_y(0.0).distance(feet.with_y(0.0)) < SEPARATE_LOOK_M).collect();
    if near.is_empty() {
        return straight;
    }
    // The side (+1 left, -1 right of `dir`) to pass `p` on: away from it; on the very line, the lower
    // key passes on one side of the pair's axis and the higher on the other, whichever way each faces.
    let side_of = |p: Vec3, key: u64| {
        let rel = (p - feet).with_y(0.0);
        let lat = rel.dot(left);
        if lat.abs() > 0.05 {
            return -lat.signum();
        }
        let sign = if me < key { 1.0 } else { -1.0 };
        let axis = if me < key { rel } else { -rel };
        let w = if axis.length() > 0.01 { Vec3::new(axis.z, 0.0, -axis.x).normalize() * sign } else { left * sign };
        if w.dot(left) >= 0.0 { 1.0 } else { -1.0 }
    };
    // Swing wide of the nearest NPC on the line ahead: aim beside it.
    let mut v = dir;
    if let Some(&(p, key)) = near
        .iter()
        .filter(|(p, _)| {
            let rel = (*p - feet).with_y(0.0);
            rel.dot(dir) > 0.0 && rel.dot(left).abs() < SEPARATE_M
        })
        .min_by(|a, b| a.0.distance(feet).total_cmp(&b.0.distance(feet)))
    {
        let rel = (p - feet).with_y(0.0);
        let u = rel.normalize_or(dir);
        let mut n = Vec3::new(u.z, 0.0, -u.x);
        if n.dot(left) * side_of(p, key) < 0.0 {
            n = -n;
        }
        v = (rel + n * SEPARATE_M).normalize_or(dir);
    }
    // Inside SEPARATE_M: no step towards anyone, and ease sideways away.
    let mut push = Vec3::ZERO;
    for &(p, key) in &near {
        let rel = (p - feet).with_y(0.0);
        let d = rel.length();
        if d >= SEPARATE_M {
            continue;
        }
        let towards = if d > 0.01 { rel / d } else { -left * side_of(p, key) };
        let closing = v.dot(towards);
        if closing > 0.0 {
            v -= towards * closing;
        }
        let away = -towards - dir * (-towards).dot(dir);
        let away = if away.length() > 0.05 { away.normalize() } else { left * side_of(p, key) };
        push += away * (1.0 - d / SEPARATE_M);
    }
    let mut out = v + push;
    // Never back up: a walker turned round reads as jitter.
    let back = out.dot(dir);
    if back < 0.0 {
        out -= dir * back;
    }
    let speed = out.length().clamp(SEPARATE_MIN_SPEED, 1.0);
    let Some(want) = out.try_normalize() else {
        return Apart { dir, speed: SEPARATE_MIN_SPEED };
    };
    if want == dir || free(want) {
        return Apart { dir: want, speed };
    }
    // The sidestep meets a wall: carry on without it, still taking no step towards anyone (never
    // the mirror side, which is towards them); with no such heading, the straight line slowed.
    match v.try_normalize() {
        Some(slide) if free(slide) => Apart { dir: slide, speed: v.length().clamp(SEPARATE_MIN_SPEED, 1.0) },
        _ => Apart { dir, speed: SEPARATE_MIN_SPEED },
    }
}

// ---------------------------------------------------------------------------
// Room graph
// ---------------------------------------------------------------------------

/// A coarse room-to-room graph above the grid A* (docs/research/npc-navigation.md §3,
/// M4a-population.md "Next"): for a route that crosses several rooms (castle wings,
/// interiors, towers), plan the room sequence and doorway crossings first, then run
/// the grid search only leg by leg, room to room. Without this, a single grid search
/// across many rooms either exhausts [`MAX_EXPANSIONS`] or takes a long time finding
/// its way through doorways it has no idea exist.
///
/// Built from `hlassets`' portal/door graph (`crate::hlassets::worldindex::Portal`),
/// loaded once from the world index cached next to the loaded world
/// (`<world dir>/../index.json`, written by `RtWorld::open` / the hlconv world
/// export). Doors and acoustic portals whose two sides resolve to different rooms
/// become graph edges at the doorway's position; a side that isn't in any known
/// room's streaming volume is a synthetic `exterior` room, so an outdoor-facing
/// doorway still contributes an edge instead of being dropped.
#[derive(Resource, Default)]
pub struct RoomGraph {
    /// Region index -> [(neighbour region index, doorway feet)].
    edges: HashMap<usize, Vec<(usize, Vec3)>>,
}

impl RoomGraph {
    /// `world.dir` holds `world.json`; its sibling `index.json` (one level up, since
    /// `world.json` lives in `<rt>/world/`) is the full `hlassets` index with portals.
    /// Absent (e.g. `--cache` against an older hlconv export, or `--flat`): an empty
    /// graph, and every route falls back to a single direct grid search, as before.
    pub fn load(world: &shared::worldcol::WorldIndex) -> Self {
        let mut g = Self::default();
        let Some(path) = world.dir.parent().map(|p| p.join("index.json")) else { return g };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                info!("room graph: no {} ({e}); long routes use a single grid search", path.display());
                return g;
            }
        };
        let idx: hlassets::worldindex::WorldIndex = match serde_json::from_str(&text) {
            Ok(i) => i,
            Err(e) => {
                warn!("room graph: {}: {e}", path.display());
                return g;
            }
        };
        let origin = world.origin_ue_cm;
        let key_ix: HashMap<&str, usize> = world.regions.iter().enumerate().map(|(i, r)| (r.key.as_str(), i)).collect();
        let mut edges = 0;
        for p in idx.portals.iter().filter(|p| !p.front.is_empty() && !p.back.is_empty()) {
            let at = Vec3::new(p.center[0] as f32 - origin[0], p.center[2] as f32 - origin[2], p.center[1] as f32 - origin[1]) * 0.01;
            for f in &p.front {
                let Some(&fi) = key_ix.get(f.as_str()) else { continue };
                for b in &p.back {
                    let Some(&bi) = key_ix.get(b.as_str()) else { continue };
                    if fi == bi {
                        continue;
                    }
                    g.edges.entry(fi).or_default().push((bi, at));
                    g.edges.entry(bi).or_default().push((fi, at));
                    edges += 1;
                }
            }
        }
        info!("room graph: {} rooms, {edges} doorway edges ({} portal/door nodes) from {}", g.edges.len(), idx.portals.len(), path.display());
        g
    }

    /// Doorway waypoints (feet, in order) to cross to get from region `from` to region
    /// `to`, **excluding** `to` itself (the caller's own grid search covers the last
    /// leg, from the last doorway to the real goal). Empty when they're the same
    /// region, there's no path in the graph, or the graph wasn't loaded — the caller
    /// then does one direct search, same as before this existed.
    pub fn route(&self, start: Vec3, from: usize, to: usize) -> Vec<Vec3> {
        if from == to || !self.edges.contains_key(&from) || !self.edges.contains_key(&to) {
            return vec![];
        }
        // Dijkstra over a small graph (a few hundred rooms): edge cost is the walk
        // across the room being left, from the doorway it was entered through (or the
        // real start position, for the first room) to the doorway being taken.
        #[derive(Clone, Copy)]
        struct Best {
            dist: f32,
            entry: Vec3,
            prev: Option<(usize, Vec3)>,
        }
        let mut best: HashMap<usize, Best> = HashMap::from([(from, Best { dist: 0.0, entry: start, prev: None })]);
        let mut visited: HashSet<usize> = HashSet::new();
        while let Some((&u, &b)) = best.iter().filter(|(k, _)| !visited.contains(*k)).min_by(|a, b| a.1.dist.total_cmp(&b.1.dist)) {
            if u == to {
                break;
            }
            visited.insert(u);
            for &(v, at) in self.edges.get(&u).into_iter().flatten() {
                if visited.contains(&v) {
                    continue;
                }
                let nd = b.dist + b.entry.distance(at);
                if nd < best.get(&v).map_or(f32::INFINITY, |x| x.dist) {
                    best.insert(v, Best { dist: nd, entry: at, prev: Some((u, at)) });
                }
            }
        }
        if !best.contains_key(&to) {
            return vec![];
        }
        let mut points = vec![];
        let mut cur = to;
        while let Some(Best { prev: Some((p, at)), .. }) = best.get(&cur) {
            points.push(*at);
            cur = *p;
        }
        points.reverse();
        points
    }
}

/// `openhl-server --nav-probe "x,y,z>x,y,z" ...`: loads the collision around each
/// pair, runs the searches to completion and prints what happened, then exits.
pub struct NavProbePlugin(pub Vec<(Vec3, Vec3)>);

#[derive(Resource)]
struct Probe {
    pairs: Vec<(Vec3, Vec3)>,
    since: f32,
}

impl Plugin for NavProbePlugin {
    fn build(&self, app: &mut App) {
        for &(a, b) in &self.0 {
            app.world_mut().spawn((shared::worldcol::CollisionFocus, Transform::from_translation(a)));
            app.world_mut().spawn((shared::worldcol::CollisionFocus, Transform::from_translation(b)));
        }
        app.insert_resource(Probe { pairs: self.0.clone(), since: 0.0 }).init_resource::<NavCache>().add_systems(Update, run_probe);
    }
}

fn run_probe(
    time: Res<Time<Real>>,
    probe: Res<Probe>,
    wc: Option<Res<shared::worldcol::WorldCollision>>,
    spatial: SpatialQuery,
    mut cache: ResMut<NavCache>,
    mut frames_ready: Local<u32>,
    mut exit: MessageWriter<AppExit>,
) {
    let now = time.elapsed_secs();
    let ready = probe.pairs.iter().all(|(a, b)| wc.as_ref().is_none_or(|w| w.covered(*a) && w.covered(*b)));
    if !ready && now - probe.since < 60.0 {
        return;
    }
    // A few frames for the new colliders to enter the query pipeline.
    *frames_ready += 1;
    if *frames_ready < 30 {
        return;
    }
    let filter = SpatialQueryFilter::default();
    for (i, &(a, b)) in probe.pairs.iter().enumerate() {
        let ga = snap_to_ground(&spatial, &filter, a, 2.5);
        let gb = snap_to_ground(&spatial, &filter, b, 2.5);
        println!("probe {i}: start {a:.2?} ground {ga:.2?} | goal {b:.2?} ground {gb:.2?}");
        let (Some(a), Some(b)) = (ga, gb.or(Some(b))) else {
            println!("probe {i}: no ground at the start");
            continue;
        };
        let t0 = std::time::Instant::now();
        let mut s = Search::new(a, b);
        let path = loop {
            if let Some(p) = s.step(&mut cache, &spatial, &filter, 100_000) {
                break p;
            }
        };
        let r = path.rejects;
        println!(
            "probe {i}: complete {} | {} waypoints | {} expansions in {:.1} ms | short {:.1} m | rejects: no ground {}, steep {}, step {}, blocked {} | cache hits {} misses {}",
            path.complete,
            path.points.len(),
            path.expansions,
            t0.elapsed().as_secs_f32() * 1000.0,
            path.short_m,
            r.no_ground,
            r.steep,
            r.step,
            r.blocked,
            cache.hits,
            cache.misses
        );
        let pts: Vec<String> = path.points.iter().map(|p| format!("({:.1},{:.1},{:.1})", p.x, p.y, p.z)).collect();
        println!("probe {i}: {}", pts.join(" "));
        // W01 diagnostics: each leg's ground every 0.1 m (the rises the body's controller meets).
        let mut from = a;
        for (l, &to) in path.points.iter().enumerate() {
            let flat = (to - from).with_y(0.0);
            let n = (flat.length() / 0.1).ceil().max(1.0) as usize;
            let (mut y, mut worst, mut gaps, mut prof) = (from.y, 0.0f32, 0, vec![]);
            for k in 1..=n {
                let p = from + flat * (k as f32 / n as f32);
                match ground_ray(&spatial, &filter, p.x, p.z, y) {
                    Ok(g) => {
                        worst = worst.max(g - y);
                        if (g - y).abs() > 0.05 {
                            prof.push(format!("{:.1}m:{:+.2}", k as f32 * 0.1, g - y));
                        }
                        y = g;
                    }
                    Err(_) => gaps += 1,
                }
            }
            println!("probe {i} leg {l}: {:.1} m, rise {:+.2}, worst step {:.2}, no-ground {gaps} | {}", flat.length(), to.y - from.y, worst, prof.join(" "));
            from = to;
        }
    }
    exit.write(AppExit::Success);
}
#[cfg(test)]
mod step_tests {
    use super::*;

    /// W01: a cell's rise over the controller's step is walkable only as a staircase.
    #[test]
    fn tall_ledges_are_not_stairs() {
        // Two 0.25 m risers within one cell: a staircase.
        assert!(climbable_halves(0.0, 0.25, 0.5));
        // One 0.5 m ledge at the cell's far edge (the half point still on the low floor).
        assert!(!climbable_halves(0.0, 0.0, 0.5));
        // ... or at its near edge.
        assert!(!climbable_halves(0.0, 0.5, 0.5));
        // A bump higher than the target in between isn't a staircase either.
        assert!(!climbable_halves(0.0, 0.9, 0.5));
        assert!(CLIMB <= STEP_UP);
        // HL's stair ramps (about 38 degrees) straighten; a chord 4.3 m up over 2.6 m doesn't.
        assert!(slope_ok(2.54, 3.4));
        assert!(!slope_ok(4.3, 2.6));
    }

    /// Walks a stroller from `from` to `goal` at 1.2 m/s, 60 Hz, past a player standing at
    /// `player`; returns the closest centre distance, whether it arrived, and whether it ever yielded.
    fn walk_past(from: Vec3, goal: Vec3, player: Vec3) -> (f32, bool, bool) {
        let (mut p, dt, speed) = (from, 1.0 / 60.0, 1.2);
        let (mut closest, mut yielded) = (f32::INFINITY, false);
        for _ in 0..60 * 30 {
            let len = (goal - p).with_y(0.0).length();
            if len < 0.05 {
                return (closest, true, yielded);
            }
            let s = yield_to_bodies(p, goal, &[player]);
            yielded |= s.yielding;
            let step = (speed * s.speed * dt).min(len);
            p += s.dir * step;
            closest = closest.min(p.with_y(0.0).distance(player.with_y(0.0)));
        }
        (closest, false, yielded)
    }

    /// A stroller yields around a player standing on its line (dead ahead, or a little off it on
    /// either side): it never comes within two capsules of the body, and still arrives. A player off
    /// to the side, or on another storey, changes nothing.
    #[test]
    fn stroller_yields_around_a_standing_player() {
        let two_capsules = 2.0 * shared::movement::CAPSULE_RADIUS;
        for off in [0.0, 0.2, -0.3, 0.6] {
            let (closest, arrived, yielded) = walk_past(Vec3::ZERO, Vec3::new(0.0, 0.0, 8.0), Vec3::new(off, 0.0, 4.0));
            assert!(yielded && arrived, "offset {off}: yielded {yielded} arrived {arrived}");
            assert!(closest >= two_capsules + 0.1, "offset {off}: walked within {closest:.2} m of the player");
        }
        // Well off the line: a straight walk.
        let s = yield_to_bodies(Vec3::ZERO, Vec3::new(0.0, 0.0, 8.0), &[Vec3::new(2.0, 0.0, 4.0)]);
        assert!(!s.yielding && s.dir == Vec3::Z && s.speed == 1.0);
        // On the balcony above: ignored.
        assert!(!yield_to_bodies(Vec3::ZERO, Vec3::new(0.0, 0.0, 8.0), &[Vec3::new(0.0, 4.0, 1.0)]).yielding);
        // Behind it: ignored.
        assert!(!yield_to_bodies(Vec3::ZERO, Vec3::new(0.0, 0.0, 8.0), &[Vec3::new(0.0, 0.0, -1.0)]).yielding);
    }

    /// A player standing on the stroller's station: it waits short of it (never walks into them),
    /// and goes on once they leave. One who steps into a walker is eased away from.
    #[test]
    fn stroller_waits_when_its_spot_is_taken() {
        let goal = Vec3::new(0.0, 0.0, 3.0);
        let s = yield_to_bodies(Vec3::new(0.0, 0.0, 1.8), goal, &[goal]);
        assert_eq!((s.speed, s.yielding), (0.0, true));
        let (closest, arrived, _) = walk_past(Vec3::ZERO, goal, goal);
        assert!(!arrived && closest >= 2.0 * shared::movement::CAPSULE_RADIUS, "{closest}");
        assert_eq!(yield_to_bodies(Vec3::new(0.0, 0.0, 1.8), goal, &[]).speed, 1.0);
        let s = yield_to_bodies(Vec3::ZERO, goal, &[Vec3::new(0.3, 0.0, 0.2)]);
        assert!(s.yielding && s.dir.x < 0.0, "eases away: {:?}", s.dir);
    }

    /// trailer2: two NPCs set off from the same spot along one path (a stroller and its companion,
    /// two students to one class). With [`separate`] they split to either side within a couple of
    /// metres and walk on apart; neither ever stops.
    #[test]
    fn walkers_on_one_path_split_apart() {
        let goal = Vec3::new(0.0, 0.0, -20.0);
        let walk = walk_apart(&[(Vec3::ZERO, goal, 1.3), (Vec3::new(0.01, 0.0, -0.05), goal + Vec3::X * 1.0, 1.3)], 10.0, |_| true, 2.0);
        assert!(walk.closest > 0.6, "still inside each other: {:.2} m apart", walk.closest);
        // Exactly on one line: the keys pick opposite sides.
        let (a, b) = (separate(Vec3::ZERO, Vec3::NEG_Z, 1, &[(Vec3::ZERO, 2)], |_| true), separate(Vec3::ZERO, Vec3::NEG_Z, 2, &[(Vec3::ZERO, 1)], |_| true));
        assert!(a.dir.x * b.dir.x < 0.0, "{a:?} {b:?}");
        // Nobody near, another storey, or itself: straight on at full pace.
        let alone = separate(Vec3::ZERO, Vec3::NEG_Z, 1, &[(Vec3::new(3.0, 0.0, 0.0), 2), (Vec3::new(0.0, 3.0, 0.0), 3), (Vec3::ZERO, 1)], |_| true);
        assert_eq!(alone, Apart { dir: Vec3::NEG_Z, speed: 1.0 });
    }

    /// A walker meets an NPC standing on its line: it passes wide of it and goes on.
    #[test]
    fn walker_bends_round_a_standing_npc() {
        let (goal, standing) = (Vec3::new(0.0, 0.0, -10.0), Vec3::new(0.0, 0.0, -5.0));
        let walk = walk_apart(&[(Vec3::ZERO, goal, 1.3), (standing, standing, 0.0)], 12.0, |_| true, 0.0);
        assert!(walk.closest > 0.7, "walked through it: {:.2} m", walk.closest);
        assert!(walk.arrived[0], "went on to its goal");
    }

    /// Walks NPCs (start, goal, m/s; a speed of 0 stands) with [`separate`] the way the crowd does, on
    /// the floor `free` says is walkable, for `secs`. Returns the closest any two came (after `settle`
    /// seconds) and who reached their goal. Asserts nobody steps off the floor and every walker short
    /// of its goal keeps moving.
    fn walk_apart(walkers: &[(Vec3, Vec3, f32)], secs: f32, free: impl Fn(Vec3) -> bool, settle: f32) -> Walk {
        let dt = 1.0 / 30.0;
        let mut at: Vec<Vec3> = walkers.iter().map(|w| w.0).collect();
        let mut closest = f32::INFINITY;
        for i in 0..(secs / dt) as usize {
            let others: Vec<(Vec3, u64)> = at.iter().enumerate().map(|(k, p)| (*p, k as u64 + 1)).collect();
            for (k, &(_, goal, speed)) in walkers.iter().enumerate() {
                let p = at[k];
                let len = (goal - p).with_y(0.0).length();
                if speed == 0.0 || len < 0.05 {
                    continue;
                }
                let a = if len > 1.0 { separate(p, goal - p, k as u64 + 1, &others, |s| free(p + s * 0.5)) } else { Apart { dir: (goal - p) / len, speed: 1.0 } };
                assert!(a.speed >= SEPARATE_MIN_SPEED, "walker {k} stopped at {p:?}");
                let next = p + a.dir * (speed * a.speed * dt).min(len);
                assert!(free(next), "walker {k} stepped off the floor at {next:?}");
                at[k] = next;
            }
            if i as f32 * dt >= settle {
                for (k, a) in at.iter().enumerate() {
                    for b in &at[k + 1..] {
                        closest = closest.min(a.distance(*b));
                    }
                }
            }
        }
        Walk { closest, arrived: walkers.iter().zip(&at).map(|(w, p)| p.distance(w.1) < 0.1).collect() }
    }

    struct Walk {
        closest: f32,
        arrived: Vec<bool>,
    }

    /// v3-crowd take: two walkers met head-on. Exactly on one line, and a hand off it, they pass
    /// each other [`SEPARATE_M`]-ish apart and both arrive.
    #[test]
    fn head_on_walkers_pass_apart() {
        for off in [0.0, 0.1, 0.3] {
            let walk = walk_apart(&[(Vec3::ZERO, Vec3::new(0.0, 0.0, -12.0), 1.35), (Vec3::new(off, 0.0, -12.0), Vec3::new(off, 0.0, 0.0), 1.3)], 20.0, |_| true, 0.0);
            assert!(walk.closest > 0.7, "offset {off}: {:.2} m apart", walk.closest);
            assert!(walk.arrived.iter().all(|a| *a), "offset {off}: {:?}", walk.arrived);
        }
    }

    /// v3-b (Hogsmeade, 0.28 m): two strollers whose paths crossed at ~70° converged for seconds,
    /// each bending only ~30° away. Crossing at any angle, they slide past each other instead.
    #[test]
    fn crossing_walkers_keep_apart() {
        for deg in [30.0f32, 70.0, 90.0, 135.0] {
            let a = deg.to_radians();
            let dir_b = Vec3::new(a.sin(), 0.0, -a.cos());
            // Both reach the crossing point (the origin) at the same moment.
            let walkers = [(Vec3::new(0.0, 0.0, 6.0), Vec3::new(0.0, 0.0, -6.0), 1.3), (-dir_b * 6.0, dir_b * 6.0, 1.3)];
            let walk = walk_apart(&walkers, 20.0, |_| true, 0.0);
            assert!(walk.closest > 0.6, "{deg}°: {:.2} m apart", walk.closest);
            assert!(walk.arrived.iter().all(|a| *a), "{deg}°: {:?}", walk.arrived);
        }
    }

    /// A walker catching up with a slower one on its line goes round it, not through it.
    #[test]
    fn overtaking_walker_goes_round() {
        let walkers = [(Vec3::ZERO, Vec3::new(0.0, 0.0, -16.0), 1.4), (Vec3::new(0.0, 0.0, -2.0), Vec3::new(0.0, 0.0, -18.0), 0.7)];
        let walk = walk_apart(&walkers, 30.0, |_| true, 0.0);
        assert!(walk.closest > 0.7, "{:.2} m apart", walk.closest);
        assert!(walk.arrived.iter().all(|a| *a), "{:?}", walk.arrived);
    }

    /// The last metre to its own spot: someone standing on it, or crossing the stretch ahead, holds
    /// the walker; a neighbour on the next place (0.6 m off), someone behind, another storey or the
    /// walker itself does not.
    #[test]
    fn arrival_waits_for_someone_in_its_last_stretch() {
        let (feet, to) = (Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0));
        assert!(arrival_blocked(feet, to, 1, &[(to, 2)]), "on its spot");
        assert!(arrival_blocked(feet, to, 1, &[(Vec3::new(0.3, 0.0, -0.5), 2)]), "crossing ahead");
        assert!(arrival_blocked(feet, to, 1, &[(Vec3::new(0.0, 0.0, -1.3), 2)]), "just past the spot");
        assert!(!arrival_blocked(feet, to, 1, &[(Vec3::new(0.6, 0.0, -1.0), 2)]), "a neighbour on the next place");
        assert!(!arrival_blocked(feet, to, 1, &[(Vec3::new(0.0, 0.0, 0.4), 2)]), "behind");
        assert!(!arrival_blocked(feet, to, 1, &[(Vec3::new(0.0, 3.0, -0.5), 2), (Vec3::new(0.0, 0.0, -0.5), 1)]), "another storey, itself");
    }

    /// Head-on in a corridor: 1.4 m wide, they pass apart without leaving it; 0.5 m wide (no room
    /// to pass) they squeeze by slowly, neither stalls and neither steps into a wall.
    #[test]
    fn corridor_walkers_never_leave_it_or_stall() {
        let walkers = [(Vec3::ZERO, Vec3::new(0.0, 0.0, -12.0), 1.35), (Vec3::new(0.05, 0.0, -12.0), Vec3::new(0.05, 0.0, 0.0), 1.3)];
        let walk = walk_apart(&walkers, 25.0, |p| p.x.abs() <= 0.7, 0.0);
        assert!(walk.closest > 0.6, "wide: {:.2} m apart", walk.closest);
        assert!(walk.arrived.iter().all(|a| *a), "wide: {:?}", walk.arrived);
        let walk = walk_apart(&walkers, 40.0, |p| p.x.abs() <= 0.25, 0.0);
        assert!(walk.arrived.iter().all(|a| *a), "narrow: {:?}", walk.arrived);
        // after1 (Hogsmeade): a sidestep into a wall took the mirror heading, straight at the other
        // NPC, flipping every frame. Blocked, it never turns towards the other more than straight on.
        let other = Vec3::new(0.3, 0.0, -0.2);
        for free_x in [0.0, 0.5, 2.0] {
            let a = separate(Vec3::ZERO, Vec3::NEG_Z, 1, &[(other, 2)], |s| s.x >= -free_x && s.x <= 0.05);
            assert!(a.dir.dot(other.normalize()) <= Vec3::NEG_Z.dot(other.normalize()) + 1e-4, "{free_x}: {a:?}");
        }
    }
}
