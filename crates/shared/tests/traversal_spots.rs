//! rc95 traversal spots (`#[ignore]`d, run by hand): over real collision tiers of the local cache (built as the
//! server builds them), finds places where a jog with the jump held should vault a thin waist-high wall or climb
//! a ~1 m ledge, then **runs the real movement stack** (`movement.traversal` on) at each from 3 m back and keeps
//! the ones that really traverse. Prints `SPOT <kind> <tier>: start feet (x, y, z) yaw <deg>` (the frame the server
//! and its `/tp` use; yaw is `PlayerInput::yaw`, i.e. the bot's `run <gait> <yaw> <secs>`).
//!
//! Run: `cargo test -p shared --features worldcol --test traversal_spots -- --ignored --nocapture`
//! (`OPENHL_TEST_WORLD` = a `.../rt_vN/world` dir; `OPENHL_SPOT_REGIONS` = comma-separated tier keys).
#![cfg(feature = "worldcol")]

use std::path::PathBuf;
use std::time::Duration;

use avian3d::prelude::*;
use bevy::{asset::AssetPlugin, ecs::system::RunSystemOnce, prelude::*, time::TimeUpdateStrategy, transform::TransformPlugin};
use shared::flight::{Flight, MoveMode, MovePhase};
use shared::movement::*;
use shared::worldcol::{self, MeshCache, colliders};

fn world_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("OPENHL_TEST_WORLD") {
        return Some(PathBuf::from(p));
    }
    let base = PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("OpenHL").join("cache");
    let mut best: Option<(u32, PathBuf)> = None;
    for build in std::fs::read_dir(base).ok()?.flatten() {
        for rt in std::fs::read_dir(build.path()).into_iter().flatten().flatten() {
            let name = rt.file_name().to_string_lossy().to_string();
            let Some(v) = name.strip_prefix("rt_v").and_then(|v| v.parse::<u32>().ok()) else { continue };
            let w = rt.path().join("world");
            if w.join("regions").is_dir() && best.as_ref().is_none_or(|(b, _)| v > *b) {
                best = Some((v, w));
            }
        }
    }
    best.map(|(_, w)| w)
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), MovementPlugin))
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
    app.init_asset::<Mesh>();
    app.finish();
    app.cleanup();
    app
}

fn spawn_tier(app: &mut App, dir: &std::path::Path, cache: &mut MeshCache) -> Option<(Vec3, Vec3)> {
    let (cols, st) = worldcol::build_tier_colliders(dir, cache).ok()?;
    let first_blocker = st.first_blocker(cols.len());
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for (k, (c, tf)) in cols.into_iter().enumerate() {
        let aabb = c.aabb(tf.translation, tf.rotation);
        lo = lo.min(aabb.min);
        hi = hi.max(aabb.max);
        let mut e = app.world_mut().spawn((RigidBody::Static, c, tf));
        if k >= first_blocker {
            e.insert(colliders::blocker_layers(LayerMask::DEFAULT.0));
        }
    }
    (lo.x < hi.x).then_some((lo, hi))
}

#[derive(Clone, Copy, Debug)]
struct Cand {
    feet: Vec3,
    fwd: Vec3,
    vault: bool,
    h: f32,
}

/// Geometric candidates: a near-vertical face 0.4-1.2 m ahead at knee height, a top 0.8-1.2 m up; thin with
/// the floor beyond level with ours (a vault), or deep (a climb); 3.5 m of level run-up behind.
fn candidates(spatial: &SpatialQuery, lo: Vec3, hi: Vec3) -> Vec<Cand> {
    let filter = SpatialQueryFilter::default();
    let ignore = |_: Entity| false;
    let ray = |from: Vec3, dir: Dir3, len: f32| spatial.cast_ray(from, dir, len, true, &filter);
    let body = Collider::capsule(CAPSULE_RADIUS, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS);
    let free = |feet: Vec3| spatial.shape_intersections(&body, feet + Vec3::Y * (FLOAT_HEIGHT + 0.02), Quat::IDENTITY, &filter).is_empty();
    let level = |p: Vec3| ray(p + Vec3::Y * 0.4, Dir3::NEG_Y, 0.6).is_some_and(|r| (r.distance - 0.4).abs() < 0.08 && r.normal.y > 0.95);
    let mut out = vec![];
    let step = 0.5;
    let (nx, nz) = (((hi.x - lo.x) / step) as i32, ((hi.z - lo.z) / step) as i32);
    for ix in 0..=nx {
        for iz in 0..=nz {
            let (x, z) = (lo.x + ix as f32 * step, lo.z + iz as f32 * step);
            for y in worldcol::column_floors_in(spatial, &filter, &ignore, x, z, hi.y, lo.y) {
                let feet = Vec3::new(x, y + 0.01, z);
                if !free(feet) {
                    continue;
                }
                for k in 0..16 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_8;
                    let fwd = Vec3::new(a.sin(), 0.0, -a.cos());
                    let Some(wall) = ray(feet + Vec3::Y * 0.5, Dir3::new(fwd).unwrap(), 1.2) else { continue };
                    if wall.distance < 0.4 || wall.normal.y.abs() > 0.2 || -wall.normal.dot(fwd) < 0.97 {
                        continue;
                    }
                    let face = feet + fwd * wall.distance;
                    let tx = face + fwd * 0.3;
                    let Some(top) = ray(Vec3::new(tx.x, feet.y + 1.8, tx.z), Dir3::NEG_Y, 1.4) else { continue };
                    let h = 1.8 - top.distance;
                    if !(0.8..=1.2).contains(&h) || top.normal.y < 0.9 {
                        continue;
                    }
                    let back = face + fwd * 1.05;
                    let beyond = ray(Vec3::new(back.x, feet.y + h + 0.3, back.z), Dir3::NEG_Y, h + 0.6);
                    let thin = beyond.is_none_or(|r| r.distance > 0.6);
                    let vault = thin && beyond.is_some_and(|r| (feet.y + h + 0.3 - r.distance - feet.y).abs() < 0.15) && free(feet + fwd * (wall.distance + 1.6));
                    if thin && !vault {
                        continue;
                    }
                    // Room for the body over the top (the vault's apex over the wall, the climb's landing).
                    let over = if vault { face + fwd * 0.15 } else { face + fwd * 0.45 };
                    if !free(Vec3::new(over.x, feet.y + h + if vault { 0.3 } else { 0.03 }, over.z)) {
                        continue;
                    }
                    if (1..=7).all(|i| {
                        let p = feet - fwd * (i as f32 * 0.5);
                        level(Vec3::new(p.x, feet.y, p.z)) && free(p)
                    }) {
                        out.push(Cand { feet, fwd, vault, h });
                    }
                }
            }
        }
    }
    out
}

/// Jogs (jump held) from 3 m before `c` along its direction with traversal on: the phases seen and the end feet.
fn try_spot(app: &mut App, c: &Cand) -> (Vec<MovePhase>, Vec3, f32) {
    let start = c.feet - c.fwd * 3.0;
    let yaw = f32::atan2(-c.fwd.x, -c.fwd.z);
    let e = app.world_mut().spawn((Character, Transform::from_translation(start + Vec3::Y * FLOAT_HEIGHT).with_rotation(Quat::from_rotation_y(yaw)))).id();
    for _ in 0..20 {
        app.update();
    }
    *app.world_mut().get_mut::<PlayerInput>(e).unwrap() = PlayerInput { move_dir: Vec2::Y, yaw, jump: true, ..default() };
    let (mut phases, mut top) = (vec![], f32::MIN);
    for _ in 0..150 {
        app.update();
        let f = *app.world().get::<Flight>(e).unwrap();
        if f.mode == MoveMode::Mantle && phases.last() != Some(&f.phase) {
            phases.push(f.phase);
        }
        top = top.max(app.world().get::<Position>(e).unwrap().0.y - FLOAT_HEIGHT);
    }
    let end = app.world().get::<Position>(e).unwrap().0 - Vec3::Y * FLOAT_HEIGHT;
    app.world_mut().despawn(e);
    app.update();
    (phases, end, top)
}

#[test]
#[ignore = "survey: run by hand over the local cache"]
fn traversal_spots() {
    let Some(world) = world_dir() else {
        eprintln!("no exported world cache found; set OPENHL_TEST_WORLD");
        return;
    };
    shared::traversal::tuning::register();
    shared::props::Layers::default().set_console("movement.traversal", &shared::props::PropValue::Bool(true)).unwrap();
    let regions: Vec<String> = std::env::var("OPENHL_SPOT_REGIONS").map(|s| s.split(',').map(str::to_owned).collect()).unwrap_or_else(|_| vec!["hm_hogsmeade_streaming".into()]);
    for r in &regions {
        let dir = world.join("regions").join(r).join("detail");
        let mut app = app();
        let mut cache = MeshCache::default();
        let Some((lo, hi)) = spawn_tier(&mut app, &dir, &mut cache) else {
            eprintln!("{r}: no tier");
            continue;
        };
        app.update();
        let cands = app.world_mut().run_system_once(move |spatial: SpatialQuery| candidates(&spatial, lo, hi)).unwrap();
        let (nv, nc) = (cands.iter().filter(|c| c.vault).count(), cands.iter().filter(|c| !c.vault).count());
        println!("{r}: {nv} vault and {nc} climb candidates");
        let (mut vaults, mut climbs) = (0, 0);
        for c in cands.iter().filter(|c| c.vault).take(400).chain(cands.iter().filter(|c| !c.vault).take(400)) {
            if (c.vault && vaults >= 5) || (!c.vault && climbs >= 5) {
                continue;
            }
            let (phases, end, top) = try_spot(&mut app, c);
            let want = if c.vault { MovePhase::Vault } else { MovePhase::Climb };
            let ok = phases == [want] && if c.vault { (end.y - c.feet.y).abs() < 0.3 && (end - c.feet).dot(c.fwd) > 1.0 } else { (end.y - c.feet.y - c.h).abs() < 0.15 };
            if ok {
                let s = c.feet - c.fwd * 3.0;
                let yaw = f32::atan2(-c.fwd.x, -c.fwd.z).to_degrees();
                println!("SPOT {} {r}: start feet ({:.2}, {:.2}, {:.2}) yaw {yaw:.0} | wall at ({:.2}, {:.2}, {:.2}) h {:.2}, end ({:.2}, {:.2}, {:.2}), highest {:.2}", if c.vault { "vault" } else { "climb" }, s.x, s.y, s.z, c.feet.x, c.feet.y, c.feet.z, c.h, end.x, end.y, end.z, top);
                if c.vault {
                    vaults += 1;
                } else {
                    climbs += 1;
                }
            } else {
                println!("  miss {} at ({:.1}, {:.1}, {:.1}): phases {phases:?}, end ({:.2}, {:.2}, {:.2})", if c.vault { "vault" } else { "climb" }, c.feet.x, c.feet.y, c.feet.z, end.x, end.y, end.z);
            }
        }
    }
}

/// The capture's input timeline at two chosen spots (the bot's `run jog <yaw> a`, `jump` (0.3 s), `run jog <yaw> b`
/// from 3 m back): which jump offsets traverse. `OPENHL_SPOT_TIMING` = `tier;x,y,z;yaw;...` repeated with `|`.
#[test]
#[ignore = "survey: run by hand over the local cache"]
fn traversal_spot_timing() {
    let Some(world) = world_dir() else { return };
    let Ok(spec) = std::env::var("OPENHL_SPOT_TIMING") else { return };
    shared::traversal::tuning::register();
    shared::props::Layers::default().set_console("movement.traversal", &shared::props::PropValue::Bool(true)).unwrap();
    for s in spec.split('|') {
        let f: Vec<&str> = s.split(';').collect();
        let p: Vec<f32> = f[1].split(',').map(|v| v.parse().unwrap()).collect();
        let (start, yaw) = (Vec3::new(p[0], p[1], p[2]), f[2].parse::<f32>().unwrap().to_radians());
        let mut app = app();
        let mut cache = MeshCache::default();
        spawn_tier(&mut app, &world.join("regions").join(f[0]).join("detail"), &mut cache).expect("tier");
        app.update();
        for k in 0..12 {
            let at = 0.1 * k as f32;
            let e = app.world_mut().spawn((Character, Transform::from_translation(start + Vec3::Y * FLOAT_HEIGHT).with_rotation(Quat::from_rotation_y(yaw)))).id();
            for _ in 0..20 {
                app.update();
            }
            let mut phases = vec![];
            let mut began = None;
            for i in 0..150 {
                let t = i as f32 / TICK_HZ as f32;
                *app.world_mut().get_mut::<PlayerInput>(e).unwrap() = PlayerInput { move_dir: Vec2::Y, yaw, jump: t >= at && t < at + 0.3, ..default() };
                app.update();
                let fl = *app.world().get::<Flight>(e).unwrap();
                if fl.mode == MoveMode::Mantle && phases.last() != Some(&fl.phase) {
                    phases.push(fl.phase);
                    began.get_or_insert(t);
                }
            }
            let end = app.world().get::<Position>(e).unwrap().0 - Vec3::Y * FLOAT_HEIGHT;
            println!("TIMING {} jump at {at:.1} s: {phases:?} from {began:?} s, end ({:.2}, {:.2}, {:.2})", f[0], end.x, end.y, end.z);
            app.world_mut().despawn(e);
            app.update();
        }
    }
}

/// One traversal the safety sweep found and what it leads to.
#[derive(Clone, Debug)]
struct Finding {
    what: &'static str,
    kind: shared::traversal::Kind,
    feet: Vec3,
    fwd: Vec3,
    h: f32,
    end: Vec3,
    note: String,
}

/// A navigation cell: lattice column (x, z in [`NAV_STEP`]s) and half-metre storey.
type Cell = (i32, i32, i32);
/// The navigation lattice's spacing (m).
const NAV_STEP: f32 = 0.5;
/// Off a ledge a body may drop this far in one move (m; a player on foot takes no fall damage, and
/// the server's fall rescue only fires with nothing at all underneath).
const NAV_DROP: f32 = 12.0;
/// The start's walkable region (level walking from the start, no drops or traversals): at most this
/// many cells (~100 m^2).
const START_CAP: usize = 400;
/// The landing's search stops (open ground, undecided: `far`) past this many cells (~1500 m^2).
const LAND_CAP: usize = 6000;
/// A start whose walkable region has fewer cells than this (~10 m^2) is a perch: reported, not counted.
const PERCH_CELLS: usize = 40;

fn cell_of(p: Vec3) -> Cell {
    ((p.x / NAV_STEP).round() as i32, (p.z / NAV_STEP).round() as i32, (p.y * 2.0).floor() as i32)
}

/// How a body gets from one cell to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    /// Walking, up or down at most a step.
    Level,
    /// Walking off a ledge onto walkable floor below.
    Down,
    /// Sliding down a slope too steep to stand on (only ever further down).
    Slide,
    /// A traversal `plan` takes (step-up, climb, vault), aimed along the lattice or straight at the wall.
    Traverse,
}

/// Lazily built navigation edges (cached per tier: every finding's search shares them).
#[derive(Default)]
struct Nav {
    edges: std::collections::HashMap<Cell, Vec<(Cell, Vec3, Edge)>>,
}

/// What the landing's search found.
#[derive(Debug)]
enum Reach {
    /// Back in the start's walkable region.
    Back,
    /// The landing's whole region (these cells, within these bounds) never reaches it.
    /// `start` is the size of the start's walkable region (cells).
    Sealed { cells: usize, lo: Vec3, hi: Vec3, start: usize },
    /// Undecided: more than [`LAND_CAP`] cells reachable, none of them the start's.
    Far,
}

/// The walking / jumping / traversing player's moves over real collision (the safety sweep's
/// reachability: "sealed" means no sequence of these gets back).
struct NavQ<'a, 'w, 's> {
    spatial: &'a SpatialQuery<'w, 's>,
    solids: &'a shared::traversal::Solids<'w, 's>,
    filter: SpatialQueryFilter,
    body: Collider,
}

const DIRS8: [(i32, i32); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];

impl NavQ<'_, '_, '_> {
    fn new<'a, 'w, 's>(spatial: &'a SpatialQuery<'w, 's>, solids: &'a shared::traversal::Solids<'w, 's>) -> NavQ<'a, 'w, 's> {
        // The body a hair slimmer (the walk sweep's skin), so the floor and a touched wall don't count.
        NavQ { spatial, solids, filter: SpatialQueryFilter::default(), body: Collider::capsule(CAPSULE_RADIUS - 0.03, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS) }
    }
    fn free(&self, feet: Vec3) -> bool {
        self.spatial.shape_intersections(&self.body, feet + Vec3::Y * (FLOAT_HEIGHT + 0.02), Quat::IDENTITY, &self.filter).is_empty()
    }
    /// The first surface under (x, z) from height `top` down `len`: its height and whether it is
    /// walkable (none when the ray starts inside something; trimesh faces count either way up, as
    /// `column_floors_in`).
    fn surface(&self, x: f32, z: f32, top: f32, len: f32) -> Option<(f32, bool)> {
        let r = self.spatial.cast_ray(Vec3::new(x, top, z), Dir3::NEG_Y, len, true, &self.filter)?;
        (r.distance > 1e-3).then(|| (top - r.distance, r.normal.y.abs() >= WALKABLE_NORMAL_Y))
    }
    /// A free standing spot at lattice column (x, z) on the surface at `y`, nudged up to 0.24 m when
    /// the column itself is too close to a wall (a doorway narrower than the lattice).
    fn fit(&self, x: f32, z: f32, y: f32) -> Option<Vec3> {
        self.fit_within(x, z, y, &[0.0, 0.12, -0.12, 0.24, -0.24])
    }
    /// [`Self::fit`] up to 0.48 m away: where the physics' depenetration puts a body that lands
    /// overlapping something.
    fn fit_landing(&self, l: Vec3) -> Vec3 {
        self.fit_within(l.x, l.z, l.y - 0.01, &[0.0, 0.12, -0.12, 0.24, -0.24, 0.36, -0.36, 0.48, -0.48]).unwrap_or(l)
    }
    fn fit_within(&self, x: f32, z: f32, y: f32, offsets: &[f32]) -> Option<Vec3> {
        for &ox in offsets {
            for &oz in offsets {
                let (qx, qz) = (x + ox, z + oz);
                let Some((qy, _)) = (if ox == 0.0 && oz == 0.0 { Some((y, true)) } else { self.surface(qx, qz, y + 0.3, 0.6) }) else { continue };
                let q = Vec3::new(qx, qy + 0.01, qz);
                if (qy - y).abs() < 0.3 && self.free(q) {
                    return Some(q);
                }
            }
        }
        None
    }
    /// The traversal `plan` takes from feet `p` along `d` (jogging, jump held), from `p` or from right
    /// against the wall ahead (the player walks up to it first): where the body ends up standing.
    fn traverse(&self, p: Vec3, d: Vec3) -> Option<Vec3> {
        use shared::traversal::plan;
        let go = |s: Vec3| plan(self.spatial, self.solids, Entity::PLACEHOLDER, None, s + Vec3::Y * FLOAT_HEIGHT, d, d * JOG_SPEED, true, false).map(|pl| pl.end(s + Vec3::Y * FLOAT_HEIGHT) - Vec3::Y * FLOAT_HEIGHT);
        let end = go(p).or_else(|| {
            let r = self.spatial.cast_ray(p + Vec3::Y * (MAX_STEP_HEIGHT + 0.1), Dir3::new(d).ok()?, 1.5, true, &self.filter)?;
            if r.distance <= CAPSULE_RADIUS + 0.1 {
                return None;
            }
            let s = p + d * (r.distance - CAPSULE_RADIUS - 0.04);
            let (sy, walk) = self.surface(s.x, s.z, p.y + MAX_STEP_HEIGHT, 2.0 * MAX_STEP_HEIGHT)?;
            let s = Vec3::new(s.x, sy + 0.01, s.z);
            (walk && self.free(s)).then_some(())?;
            go(s)
        })?;
        let (y, walk) = self.surface(end.x, end.z, end.y + 0.3, 0.3 + NAV_DROP)?;
        walk.then(|| Vec3::new(end.x, y + 0.01, end.z))
    }
    /// The moves out of cell `c` (body feet `p`), cached in `nav`.
    fn edges(&self, nav: &mut Nav, c: Cell, p: Vec3) -> Vec<(Cell, Vec3, Edge)> {
        if let Some(e) = nav.edges.get(&c) {
            return e.clone();
        }
        let mut out: Vec<(Cell, Vec3, Edge)> = vec![];
        // On a slope too steep to stand on the body only slides, further down.
        let slide = self.surface(p.x, p.z, p.y + 0.3, 0.6).is_some_and(|(_, w)| !w);
        let mut blocked: Vec<Vec3> = vec![];
        for (dx, dz) in DIRS8 {
            let (x, z) = ((c.0 + dx) as f32 * NAV_STEP, (c.1 + dz) as f32 * NAV_STEP);
            let off = Vec3::new(x - p.x, 0.0, z - p.z);
            let Ok(d) = Dir3::new(off) else { continue };
            let mut moved = false;
            if let Some((y, walkable)) = self.surface(x, z, p.y + MAX_STEP_HEIGHT + 0.05, MAX_STEP_HEIGHT + 0.05 + NAV_DROP) {
                let up = y - p.y;
                let kind = if !walkable {
                    Edge::Slide
                } else if up.abs() <= MAX_STEP_HEIGHT && !slide {
                    Edge::Level
                } else {
                    Edge::Down
                };
                if (kind == Edge::Level || up < -0.05)
                    && let Some(q) = self.fit(x, z, y)
                {
                    let hi = p.y.max(q.y);
                    if self.free(((p + q) * 0.5).with_y(hi)) && self.free(q.with_y(hi)) {
                        out.push((cell_of(q), q, kind));
                        moved = true;
                    }
                }
            }
            if !moved && !slide {
                blocked.push(*d);
            }
        }
        // Traversals where the walk is blocked, along the lattice and straight at the wall (a player
        // can face any way; HL's wall must face the move within 20 deg).
        let mut dirs = blocked.clone();
        for d in &blocked {
            if let Some(r) = self.spatial.cast_ray(p + Vec3::Y * (MAX_STEP_HEIGHT + 0.05), Dir3::new(*d).unwrap(), 1.2, true, &self.filter)
                && r.normal.y.abs() < 0.3
            {
                let n = (-r.normal).with_y(0.0).normalize_or_zero();
                if n != Vec3::ZERO && dirs.iter().all(|e| e.dot(n) < 0.996) {
                    dirs.push(n);
                }
            }
        }
        for d in dirs {
            if let Some(q) = self.traverse(p, d)
                && (q - p).with_y(0.0).length() > 0.25
            {
                out.push((cell_of(q), q, Edge::Traverse));
            }
        }
        out.sort_by_key(|e| e.0);
        out.dedup_by_key(|e| e.0);
        nav.edges.insert(c, out.clone());
        out
    }
    /// The start's walkable region: level walking only (no drops, no traversals), at most [`START_CAP`] cells.
    fn region(&self, nav: &mut Nav, from: Vec3) -> std::collections::HashSet<Cell> {
        let mut seen = std::collections::HashSet::from([cell_of(from)]);
        let mut queue = std::collections::VecDeque::from([(cell_of(from), from)]);
        while let Some((c, p)) = queue.pop_front() {
            if seen.len() >= START_CAP {
                break;
            }
            for (n, q, k) in self.edges(nav, c, p) {
                if k == Edge::Level && seen.insert(n) {
                    queue.push_back((n, q));
                }
            }
        }
        seen
    }
    /// From landing feet `from`, can any sequence of moves get back into the walkable region of the
    /// start `goal` (best-first towards it, every move [`Self::edges`] knows)?
    fn reach(&self, nav: &mut Nav, from: Vec3, goal: Vec3) -> Reach {
        let start = self.region(nav, goal);
        let home = |c: Cell| (-1..=1).any(|k| start.contains(&(c.0, c.1, c.2 + k)));
        let key = |p: Vec3| ((p - goal).with_y(0.0).length() * 100.0) as i64 + ((p.y - goal.y).abs() * 100.0) as i64;
        let mut seen = std::collections::HashSet::from([cell_of(from)]);
        let mut nodes = vec![(cell_of(from), from)];
        let mut heap = std::collections::BinaryHeap::from([(std::cmp::Reverse(key(from)), 0usize)]);
        let (mut lo, mut hi) = (from, from);
        while let Some((_, i)) = heap.pop() {
            let (c, p) = nodes[i];
            lo = lo.min(p);
            hi = hi.max(p);
            if home(c) {
                return Reach::Back;
            }
            if seen.len() > LAND_CAP {
                return Reach::Far;
            }
            for (n, q, _) in self.edges(nav, c, p) {
                if seen.insert(n) {
                    heap.push((std::cmp::Reverse(key(q)), nodes.len()));
                    nodes.push((n, q));
                }
            }
        }
        Reach::Sealed { cells: seen.len(), lo, hi, start: start.len() }
    }
}

/// Every traversal `plan` takes from a 0.75 m grid of floor points (8 headings, a jog with the jump held), with
/// what it leads to: `void` (no floor under the landing), `drop` (a vault landing more than `MAX_FAR_DROP` under
/// the start), `parapet` (a climb onto a top that ends within 2 m over a drop of more than `MAX_FAR_DROP`),
/// `sealed` (a vault / thin-top climb into floor from which no walk, drop, slide or traversal gets back to the
/// start's walkable region). Reported, not counted unsafe: `far` (not decided within [`LAND_CAP`] cells), `perch`
/// (sealed, but the start itself is an isolated top, [`PERCH_CELLS`]), `cramped` (no room for the body at the landing).
/// `seen` dedupes ledge cells and headings across overlapping tiers.
fn safety_sweep(spatial: &SpatialQuery, solids: &shared::traversal::Solids, lo: Vec3, hi: Vec3, nav: &mut Nav, seen: &mut std::collections::HashSet<(i32, i32, i32, i32)>) -> (usize, Vec<Finding>) {
    use shared::traversal::{Kind, MAX_FAR_DROP, plan};
    let filter = SpatialQueryFilter::default();
    let ignore = |_: Entity| false;
    let body = Collider::capsule(CAPSULE_RADIUS, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS);
    let free = |feet: Vec3| spatial.shape_intersections(&body, feet + Vec3::Y * (FLOAT_HEIGHT + 0.02), Quat::IDENTITY, &filter).is_empty();
    let down = |p: Vec3, len: f32| spatial.cast_ray(p, Dir3::NEG_Y, len, true, &filter).map(|r| p.y - r.distance);
    let me = Entity::PLACEHOLDER;
    let jog = |pos: Vec3, fwd: Vec3| plan(spatial, solids, me, None, pos, fwd, fwd * JOG_SPEED, true, false);
    let q = NavQ::new(spatial, solids);
    let (mut total, mut out) = (0usize, vec![]);
    let step = 0.75;
    let (nx, nz) = (((hi.x - lo.x) / step) as i32, ((hi.z - lo.z) / step) as i32);
    let judge = |nav: &mut Nav, l: Vec3, feet: Vec3, f: &dyn Fn(&'static str, String) -> Finding, out: &mut Vec<Finding>, what: &str| {
        let l = q.fit_landing(l);
        if !q.free(l) {
            out.push(f("cramped", format!("{what}: the landing has no room for the body within 0.48 m")));
            return;
        }
        match q.reach(nav, l, feet) {
            Reach::Back => {}
            // A start whose own walkable region is tiny is a perch (a roof ridge, a post top) a player
            // only reaches from above, if at all.
            Reach::Sealed { cells, lo, hi, start } => out.push(f(
                if start < PERCH_CELLS { "perch" } else { "sealed" },
                format!("{what}: {cells} cells, ({:.1}, {:.1}, {:.1})..({:.1}, {:.1}, {:.1}), start region {start} cells, no way back", lo.x, lo.y, lo.z, hi.x, hi.y, hi.z),
            )),
            Reach::Far => out.push(f("far", format!("{what}: no way back within {LAND_CAP} cells"))),
        }
    };
    for ix in 0..=nx {
        for iz in 0..=nz {
            let (x, z) = (lo.x + ix as f32 * step, lo.z + iz as f32 * step);
            for y in worldcol::column_floors_in(spatial, &filter, &ignore, x, z, hi.y, lo.y) {
                let feet = Vec3::new(x, y + 0.01, z);
                if !free(feet) {
                    continue;
                }
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    let fwd = Vec3::new(a.sin(), 0.0, -a.cos());
                    let pos = feet + Vec3::Y * FLOAT_HEIGHT;
                    let Some(p) = jog(pos, fwd) else { continue };
                    if p.kind == Kind::StepUp {
                        continue;
                    }
                    let end = p.end(pos) - Vec3::Y * FLOAT_HEIGHT;
                    // One finding per ledge cell and heading.
                    if !seen.insert(((end.x * 2.0).round() as i32, (end.z * 2.0).round() as i32, (end.y * 2.0).round() as i32, k)) {
                        continue;
                    }
                    total += 1;
                    let f = |what: &'static str, note: String| Finding { what, kind: p.kind, feet, fwd, h: p.ledge.h, end, note };
                    let land = down(Vec3::new(end.x, feet.y + p.ledge.h + 0.3, end.z), 60.0 + p.ledge.h);
                    match p.kind {
                        Kind::Vault => {
                            let Some(ly) = land else {
                                out.push(f("void", "no floor within 60 m under the landing".into()));
                                continue;
                            };
                            if feet.y - ly > MAX_FAR_DROP + 0.3 {
                                out.push(f("drop", format!("lands {:.1} m under the start", feet.y - ly)));
                                continue;
                            }
                            judge(nav, Vec3::new(end.x, ly + 0.01, end.z), feet, &f, &mut out, "vault");
                        }
                        Kind::Climb | Kind::ClimbHigh => {
                            let top = end.y;
                            // The top's far edge along the move, and what is beyond it.
                            let face = feet + fwd * p.face;
                            let depth = (1..=25).map(|i| i as f32 * 0.1).find(|d| {
                                let q = face + fwd * *d;
                                down(Vec3::new(q.x, top + 0.3, q.z), 0.6).is_none()
                            });
                            // (Only where a body can step off: beyond the edge it must fit at the top's height,
                            // not be inside the wall the top stands against.)
                            if let Some(d) = depth.filter(|d| *d <= 2.0)
                                && free(Vec3::new((face + fwd * (d + 0.4)).x, top + 0.02, (face + fwd * (d + 0.4)).z))
                            {
                                let fq = face + fwd * (d + 0.4);
                                match down(Vec3::new(fq.x, top + 0.3, fq.z), 60.0) {
                                    None => out.push(f("parapet", format!("top {d:.1} m deep, nothing under its far side"))),
                                    Some(fy) if feet.y - fy > MAX_FAR_DROP => out.push(f("parapet", format!("top {d:.1} m deep, far side {:.1} m under the start", feet.y - fy))),
                                    Some(fy) if p.ledge.thin && top - fy > shared::traversal::MAX_CLIMB => {
                                        // Off a thin top onto floor a climb can't come back from.
                                        let l = Vec3::new(fq.x, fy + 0.01, fq.z);
                                        if free(l) {
                                            judge(nav, l, feet, &f, &mut out, &format!("thin top, far floor {:.1} m down", top - fy));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Kind::StepUp => {}
                    }
                }
            }
        }
    }
    (total, out)
}

/// The world caches to read tiers from: `OPENHL_TEST_WORLD` (several joined with `;`, the first
/// holding a tier wins), else the newest exported one.
fn worlds() -> Vec<PathBuf> {
    match std::env::var("OPENHL_TEST_WORLD") {
        Ok(s) => s.split(';').filter(|p| !p.is_empty()).map(PathBuf::from).collect(),
        Err(_) => world_dir().into_iter().collect(),
    }
}

fn tier_dir(worlds: &[PathBuf], r: &str) -> PathBuf {
    let of = |w: &PathBuf| w.join("regions").join(r).join("detail");
    worlds.iter().map(of).find(|d| d.join("level.json").is_file()).unwrap_or_else(|| of(&worlds[0]))
}

/// Tier keys: `OPENHL_SAFETY_REGIONS` (comma-separated, or `@file` with one per line), else every tier
/// of the first world.
fn safety_regions(worlds: &[PathBuf]) -> Vec<String> {
    match std::env::var("OPENHL_SAFETY_REGIONS") {
        Ok(s) if s.starts_with('@') => std::fs::read_to_string(&s[1..]).expect("regions file").lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect(),
        Ok(s) => s.split(',').map(str::to_owned).collect(),
        Err(_) => {
            let mut v: Vec<String> = std::fs::read_dir(worlds[0].join("regions")).into_iter().flatten().flatten().filter(|d| d.path().join("detail").join("level.json").is_file()).map(|d| d.file_name().to_string_lossy().to_string()).collect();
            v.sort();
            v
        }
    }
}

/// Which part of the world a point is in: the smallest tier whose bounds hold it decides (`hw*` castle,
/// `hm*` Hogsmeade, the rest overland; a big overland tier's bounds also cover the castle).
fn area_of(bounds: &[(String, (Vec3, Vec3))], p: Vec3) -> &'static str {
    let vol = |(lo, hi): &(Vec3, Vec3)| (hi.x - lo.x) * (hi.z - lo.z);
    let tier = bounds.iter().filter(|(_, (lo, hi))| p.cmpge(*lo - 0.5).all() && p.cmple(*hi + 0.5).all()).min_by(|a, b| vol(&a.1).total_cmp(&vol(&b.1)));
    match tier.map(|t| t.0.as_str()) {
        Some(t) if t.starts_with("hw") => "castle",
        Some(t) if t.starts_with("hm") => "hogsmeade",
        _ => "overland",
    }
}

/// Loads `regions` into one world (as the server streams neighbours together: a floor beyond a tier's
/// edge belongs to the next): the app and each tier's bounds.
/// Each loaded tier's key and bounds.
type TierBounds = Vec<(String, (Vec3, Vec3))>;

fn load_world(worlds: &[PathBuf], regions: &[String]) -> (App, TierBounds) {
    let mut app = app();
    let mut cache = MeshCache::default();
    let mut bounds = vec![];
    for r in regions {
        match spawn_tier(&mut app, &tier_dir(worlds, r), &mut cache) {
            Some(b) => bounds.push((r.clone(), b)),
            None => println!("{r}: no tier"),
        }
    }
    app.update();
    (app, bounds)
}

/// The rc95 release gate's safety sweep (`#[ignore]`d, by hand): every tier dir under the run's world cache
/// (`OPENHL_TEST_WORLD`), or `OPENHL_SAFETY_REGIONS`. Prints each finding as `UNSAFE <what> <area> <tier>: ...`
/// (`far` as `CHECK far ...`) and the counts by area; fails if anything is unsafe.
#[test]
#[ignore = "survey: run by hand over the local cache"]
fn traversal_safety() {
    let worlds = worlds();
    if worlds.is_empty() {
        eprintln!("no exported world cache found; set OPENHL_TEST_WORLD");
        return;
    }
    shared::traversal::tuning::register();
    shared::props::Layers::default().set_console("movement.traversal", &shared::props::PropValue::Bool(true)).unwrap();
    let regions = safety_regions(&worlds);
    let (mut app, bounds) = load_world(&worlds, &regions);
    let (mut all, mut bad) = (0, 0);
    let mut seen = std::collections::HashSet::new();
    let mut counts: std::collections::BTreeMap<(&'static str, &'static str), usize> = Default::default();
    for (r, (lo, hi)) in bounds.clone() {
        let (lo, hi) = (lo.max(Vec3::splat(-5000.0)), hi.min(Vec3::splat(5000.0)));
        let mut carry = Some(std::mem::take(&mut seen));
        let ((n, found), s) = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery, solids: shared::traversal::Solids| {
                let mut seen = carry.take().unwrap();
                let mut nav = Nav::default();
                (safety_sweep(&spatial, &solids, lo, hi, &mut nav, &mut seen), seen)
            })
            .unwrap();
        seen = s;
        let report_only = |w: &str| matches!(w, "far" | "perch" | "cramped");
        let unsafe_n = found.iter().filter(|x| !report_only(x.what)).count();
        println!("{r}: {n} traversals, {unsafe_n} unsafe, {} to check", found.len() - unsafe_n);
        for x in &found {
            let yaw = f32::atan2(-x.fwd.x, -x.fwd.z).to_degrees();
            let area = area_of(&bounds, x.feet);
            *counts.entry((x.what, area)).or_default() += 1;
            let tag = if report_only(x.what) { "CHECK" } else { "UNSAFE" };
            println!("{tag} {} {area} {r}: {:?} h {:.2} from feet ({:.2}, {:.2}, {:.2}) yaw {yaw:.0} to ({:.2}, {:.2}, {:.2}): {}", x.what, x.kind, x.h, x.feet.x, x.feet.y, x.feet.z, x.end.x, x.end.y, x.end.z, x.note);
        }
        all += n;
        bad += unsafe_n;
    }
    for ((what, area), n) in &counts {
        println!("COUNT {what} {area}: {n}");
    }
    println!("SAFETY: {} tiers, {all} traversals, {bad} unsafe", regions.len());
    assert_eq!(bad, 0, "unsafe traversals (see UNSAFE lines)");
}

/// Hand check of safety findings (`#[ignore]`d): `OPENHL_TRAV_PROBE` = `x,y,z,yaw|...` (feet and yaw as the
/// sweep prints them) over the tiers of `OPENHL_SAFETY_REGIONS`. Prints the plan, the floors in each column
/// along the heading out to 6 m (heights relative to the feet), and the landing's reach.
#[test]
#[ignore = "survey: run by hand over the local cache"]
fn traversal_probe() {
    let worlds = worlds();
    let Ok(spec) = std::env::var("OPENHL_TRAV_PROBE") else { return };
    shared::traversal::tuning::register();
    shared::props::Layers::default().set_console("movement.traversal", &shared::props::PropValue::Bool(true)).unwrap();
    let (mut app, _) = load_world(&worlds, &safety_regions(&worlds));
    let spots: Vec<Vec<f32>> = spec
        .split('|')
        .map(|s| {
            s.split(',').map(|x| x.trim().parse().unwrap()).collect()
        })
        .collect();
    app.world_mut()
        .run_system_once(move |spatial: SpatialQuery, solids: shared::traversal::Solids| {
            use shared::traversal::plan;
            let filter = SpatialQueryFilter::default();
            let ignore = |_: Entity| false;
            let q = NavQ::new(&spatial, &solids);
            let mut nav = Nav::default();
            for v in &spots {
                let [x, y, z, yaw] = [&v[0], &v[1], &v[2], &v[3]];
                let feet = Vec3::new(*x, *y, *z);
                let a = yaw.to_radians();
                let fwd = Vec3::new(-a.sin(), 0.0, -a.cos());
                let pos = feet + Vec3::Y * FLOAT_HEIGHT;
                let p = plan(&spatial, &solids, Entity::PLACEHOLDER, None, pos, fwd, fwd * JOG_SPEED, true, false);
                println!("PROBE ({x:.2}, {y:.2}, {z:.2}) yaw {yaw}: fwd ({:.2}, {:.2}) plan {p:?}", fwd.x, fwd.z);
                for i in 0..=24 {
                    let d = i as f32 * 0.25;
                    let c = feet + fwd * d;
                    let fl: Vec<String> = worldcol::column_floors_in(&spatial, &filter, &ignore, c.x, c.z, feet.y + 3.0, feet.y - 30.0).iter().map(|f| format!("{:+.2}", f - feet.y)).collect();
                    let wall = [0.3f32, 0.9, 1.5].map(|k| spatial.cast_ray(Vec3::new(c.x, feet.y + k, c.z), Dir3::new(fwd).unwrap(), 0.25, true, &filter).is_some());
                    println!("  {d:4.2} m: floors [{}] wall@0.3/0.9/1.5 {wall:?}", fl.join(" "));
                }
                // (`x,y,z,yaw,lx,ly,lz`: the landing given, e.g. the floor past a thin top.)
                let given = (v.len() >= 7).then(|| Vec3::new(v[4], v[5] + 0.3, v[6]));
                if let Some(end) = given.or_else(|| p.map(|p| p.end(pos) - Vec3::Y * FLOAT_HEIGHT))
                    && let Some((ly, _)) = q.surface(end.x, end.z, end.y + 0.3, 60.0)
                {
                    {
                        let l = Vec3::new(end.x, ly + 0.01, end.z);
                        let l = q.fit_landing(l);
                        let r = q.reach(&mut nav, l, feet);
                        println!("  landing ({:.2}, {:.2}, {:.2}): {r:?}; start region {} cells", l.x, l.y, l.z, q.region(&mut nav, feet).len());
                        let e = q.edges(&mut nav, cell_of(l), l);
                        println!("  landing moves: {:?}", e.iter().map(|(_, v, k)| format!("{k:?}({:.1},{:.1},{:.1})", v.x, v.y, v.z)).collect::<Vec<_>>());
                        println!("  landing free {} own surface {:?}", q.free(l), q.surface(l.x, l.z, l.y + 0.3, 0.6));
                        let c = cell_of(l);
                        for (dx, dz) in DIRS8 {
                            let (x, z) = ((c.0 + dx) as f32 * NAV_STEP, (c.1 + dz) as f32 * NAV_STEP);
                            let s = q.surface(x, z, l.y + MAX_STEP_HEIGHT + 0.05, MAX_STEP_HEIGHT + 0.05 + NAV_DROP);
                            let fit = s.and_then(|(y, _)| q.fit(x, z, y));
                            let mid = fit.map(|t| (q.free(((l + t) * 0.5).with_y(l.y.max(t.y))), q.free(t.with_y(l.y.max(t.y)))));
                            println!("    ({dx},{dz}) surface {s:?} fit {fit:?} mid/hop free {mid:?}");
                        }
                    }
                }
            }
        })
        .unwrap();
}
