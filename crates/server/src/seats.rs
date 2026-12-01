//! M4a seats: real desk/bench/chair points for a classroom, so students sit in an
//! actual seat instead of spreading randomly round the location's point. HL's own
//! `Locations` table has no per-seat rows for a classroom (`HOG_Class_Transfiguration`
//! is itself one `StationSite` point with a spread volume, same as any other schedule
//! location) — the seats are the room's own furniture, so this finds them the way
//! `doors.rs` finds doors: read the region's `level.json` (the tier the collision loader
//! already materialised) the first time a character comes near it, keyword-match seat
//! meshes, and attach each one to the closest classroom location within [`SEAT_RADIUS_M`].
//!
//! Confirmed live (2026-09-30, `hwi_westhall_int`, the Transfiguration classroom's wing):
//! `SM_Desk_Transfig_Flat_{Left,Right}_1s` cluster tightly around
//! `HOG_Class_Transfiguration`'s point (within ~10 m; 12 desks found), while other
//! wing furniture (a chess table's chairs, the Three Broomsticks' stools, faculty desks)
//! sits well outside that radius — so the radius alone separates a classroom's own seats
//! from everything else sharing its interior region, no per-room authoring needed.

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::{Character, Seated, ambient::NpcTask, movement::FLOAT_HEIGHT, net::NetLoco, net::Npc, worldcol::aabb_dist};

use crate::ServerSettings;

// ---------------------------------------------------------------------------
// Seat validation (polish 2026-10-30, owner RC55b: "NPCs sitting in the middle of nowhere in the air")
// ---------------------------------------------------------------------------
//
// Root cause: HL's `BP_StationGroundSit{1P,4P}_C` stations (students sitting cross-legged on the
// grass: Grounds, courtyards) matched the `sit` keyword, so their people took the seated task and
// the client's only seat clip — a bench sit (`sit_enter` / `sit_loop`, hips at bench height) — on
// open grass, with nothing under them. OpenHL has no HL ground-sit clip bound, so a ground-sit
// place is now a standing one (a 2-4 person place a conversation circle, a 1-person place a
// look-around). A seated body also only sits once it is at its seat: a path that ended short of
// it (`steer`'s 2 m "arrived" margin) snaps onto the seat point within [`SIT_SNAP_M`], and stands
// beyond it; a crowd member's seated place stays at HL's station point (the seat clip's root)
// instead of being lifted onto whatever the ground ray hit first (the bench top / desk).
//
// `OPENHL_SEAT_VALIDATE=0` restores the old behaviour (both rules).

/// Horizontal reach within which an arrived body is put on its seat point to sit (m).
pub const SIT_SNAP_M: f32 = 2.5;
/// Vertical reach for the same (m): a seat on another storey is never snapped to.
pub const SIT_SNAP_DY: f32 = 1.0;

/// `OPENHL_SEAT_VALIDATE` (default on).
pub fn validate_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SEAT_VALIDATE").is_ok_and(|v| v == "0"))
}

/// HL's ground-sit stations: no furniture, the body sits on the floor (`BP_StationGroundSit{1P,4P}_C`,
/// `BP_Station_Ground_Studying_2P_C`).
pub fn is_ground_sit(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    ["groundsit", "ground_sit", "sitground", "sit_ground", "station_ground_", "groundstudy"].iter().any(|k| c.contains(k))
}

/// `OPENHL_NPC_GROUND_SIT` (default on; NPC alive round 2, protocol 0033): HL's ground-sit stations
/// seat their people on the ground with HL's own `FreeSit_*` loops (`NpcTask::GroundSit`). `0`: the
/// seat-polish rule (a standing conversation / look-around there).
pub fn ground_sit_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_NPC_GROUND_SIT").is_ok_and(|v| v == "0"))
}

/// The task a station of `class` (with `slots` places) gives its people, after seat validation:
/// a ground-sit place sits on the ground (round 2, [`ground_sit_on`]) or is a standing one (the
/// seat polish; see the module notes above).
pub fn station_task(class: &str, slots: u32, validate: bool) -> NpcTask {
    let task = station_task_with(class, slots, validate, ground_sit_on());
    if hl_station_actions() { hl_station_task(class, slots, task, ground_sit_on()) } else { task }
}

/// rc183 (`OPENHL_NPC_HL_STATIONS`, default on): station tasks follow HL's own action table and
/// generic site markers are no place to stand (`population::usable_station`). `0`: the keyword
/// table alone (before rc183).
pub fn hl_station_actions() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_NPC_HL_STATIONS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc183: the keyword task (`task`) corrected by HL's action for the station's prop type
/// (`SocialStationActionChoices.AvailableAction` by `PropType`, read from the game DB):
/// - `Railing1p` is `Observe` (standing at the rail looking out; the table lean-against clip had the
///   body lean back into the drop), `Railing1x3p` / 2-person rails `Observe` / `Debate` / `Gossip` /
///   `FriendlyConversation`: a lone place is HL's standing idle with its idle breaks (`Idle`, the
///   client's `Observe`), a shared one a conversation. Lean-back rails keep `Lean`.
/// - `Stand1p`, look-around / looking-at spots, `StandInQue` (`Bored`), `Fireside` (`Brood`), the
///   vendor's place, and every class the keywords could not place: `Observe` too, not the planter
///   investigate loop (`Browse` played bent over a planter in the middle of a corridor). `Browse`
///   stays where HL browses: shelves, window shops, candy displays, telescopes, planters, potion
///   stations, notes.
/// - `GroundEat1P` (food on the grass; HL's `GroundSit` actions): sitting on the ground.
pub fn hl_station_task(class: &str, slots: u32, task: NpcTask, ground_sit: bool) -> NpcTask {
    let c = class.to_ascii_lowercase();
    let has = |ks: &[&str]| ks.iter().any(|k| c.contains(k));
    let observe = if slots > 1 { NpcTask::Talk } else { NpcTask::Idle };
    if has(&["groundeat"]) && ground_sit {
        return NpcTask::GroundSit;
    }
    if has(&["railing", "rail_"]) && !has(&["leanback"]) {
        return observe;
    }
    if task == NpcTask::Browse && !has(&["shel", "windowshop", "candy", "telescope", "investigate", "planter", "herbology", "potion", "globe", "notes"]) {
        return observe;
    }
    task
}

/// [`station_task`] with the ground-sit rule given (tests).
pub fn station_task_with(class: &str, slots: u32, validate: bool, ground_sit: bool) -> NpcTask {
    let task = NpcTask::from_station_class(class);
    if validate && task.seated() && is_ground_sit(class) {
        if ground_sit {
            NpcTask::GroundSit
        } else if slots > 1 {
            NpcTask::Talk
        } else {
            NpcTask::Browse
        }
    } else {
        task
    }
}

/// Where an arrived body at `feet` sits for the seat at `seat`: on the seat point when within
/// reach ([`SIT_SNAP_M`] / [`SIT_SNAP_DY`]), `None` (stand) beyond it. With validation off, where
/// it stands (the old behaviour).
pub fn sit_point(feet: Vec3, seat: Vec3, validate: bool) -> Option<Vec3> {
    if !validate {
        return Some(feet);
    }
    let dh = feet.with_y(0.0).distance(seat.with_y(0.0));
    (dh <= SIT_SNAP_M && (feet.y - seat.y).abs() <= SIT_SNAP_DY).then_some(seat)
}

/// Seated-body check, every [`CHECK_SECS`]: each seated NPC (named body or crowd member) against
/// the nearest seated station place / classroom seat — on it, beside it, or nowhere near any seat.
const CHECK_SECS: f32 = 10.0;

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct SeatCheck {
    pub seated: u32,
    /// Within 0.35 m (horizontal) and 0.25 m (vertical) of a seat place.
    pub on_seat: u32,
    /// A seat place within 2.5 m, but not on it (height or position off).
    pub off_seat: u32,
    /// No seat place within 2.5 m: sitting in the open.
    pub no_seat: u32,
    /// Sitting at an HL ground-sit place (a bench pose on the floor; only with validation off).
    pub ground_sit: u32,
    /// Largest |feet y - seat y| of the bodies with a seat place nearby.
    pub max_dy: f32,
}

impl SeatCheck {
    pub fn add(&mut self, feet: Vec3, nearest: Option<Vec3>, ground_sit: bool) {
        self.seated += 1;
        self.ground_sit += u32::from(ground_sit);
        let Some(p) = nearest else {
            self.no_seat += 1;
            return;
        };
        let (dh, dy) = (feet.with_y(0.0).distance(p.with_y(0.0)), (feet.y - p.y).abs());
        if dh > 2.5 {
            self.no_seat += 1;
            return;
        }
        self.max_dy = self.max_dy.max(dy);
        if dh <= 0.35 && dy <= 0.25 { self.on_seat += 1 } else { self.off_seat += 1 }
    }
}

/// The nearest seat place to `feet` (seated-task station slots and classroom seats), and whether
/// it is an HL ground-sit place.
fn nearest_seat(stations: &crate::stations::Stations, seats: &Seats, feet: Vec3) -> Option<(Vec3, bool)> {
    let mut best: Option<(f32, Vec3, bool)> = None;
    let mut consider = |p: Vec3, ground: bool| {
        let d = p.distance(feet);
        if best.is_none_or(|(b, ..)| d < b) {
            best = Some((d, p, ground));
        }
    };
    for i in stations.near(feet, 3.0, 2.0, "station") {
        let s = &stations.all[i];
        if s.task.seated() {
            for slot in 0..s.slots {
                consider(stations.slot_pose(i, slot).0, is_ground_sit(&s.class));
            }
        }
    }
    for p in seats.points.values().flatten() {
        if p.distance(feet) < 3.0 {
            consider(*p, false);
        }
    }
    best.map(|(_, p, g)| (p, g))
}

/// Logs `seats: seated check` (see [`SeatCheck`]) every [`CHECK_SECS`] while anyone sits.
fn check_seated(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    stations: Option<Res<crate::stations::Stations>>,
    seats: Res<Seats>,
    q: Query<(&Position, Option<&Seated>, Option<&NetLoco>, Has<Character>), With<Npc>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + CHECK_SECS;
    let Some(stations) = stations else { return };
    let mut c = SeatCheck::default();
    for (pos, seated, loco, body) in &q {
        let sits = seated.is_some_and(|s| s.0) || (seated.is_none() && loco.is_some_and(|l| l.seated));
        if !sits {
            continue;
        }
        // Named bodies float `FLOAT_HEIGHT` above their feet; crowd members are placed 5 cm higher still.
        let feet = pos.0 - Vec3::Y * (FLOAT_HEIGHT + if body { 0.0 } else { 0.05 });
        let near = nearest_seat(&stations, &seats, feet);
        c.add(feet, near.map(|n| n.0), near.is_some_and(|n| n.1 && n.0.distance(feet) < 1.5));
    }
    if c.seated > 0 {
        info!(
            "seats: seated check: {} seated NPC(s): {} on a seat, {} off their seat, {} with no seat within 2.5 m, {} on an HL ground-sit place; max height off a seat {:.2} m (validation {})",
            c.seated,
            c.on_seat,
            c.off_seat,
            c.no_seat,
            c.ground_sit,
            c.max_dy,
            if validate_on() { "on" } else { "off" }
        );
    }
}

/// Mesh-name substrings that mark student seating furniture.
const SEAT_KEYWORDS: [&str; 4] = ["desk", "chair", "bench", "stool"];
/// Excluded even if a keyword matches: not a student's seat.
const SEAT_EXCLUDE: [&str; 4] = ["faculty", "lamp", "side", "lectern"];
/// How far a seat mesh may be from a classroom location's own point to belong to it.
const SEAT_RADIUS_M: f32 = 12.0;
/// Regions within this of a character have their furniture scanned for seats.
const SCAN_RADIUS: f32 = 40.0;

fn is_seat_mesh(mesh: &str) -> bool {
    let low = mesh.to_lowercase();
    SEAT_KEYWORDS.iter().any(|k| low.contains(k)) && !SEAT_EXCLUDE.iter().any(|k| low.contains(k))
}

/// `OPENHL_NPC_CLASS_SEATS` (rc184, default on): a classroom seat faces where its furniture faces and
/// puts the sitter's hips on its seat ([`seat_pose`]), and its sitter holds HL's forward-authored desk
/// clip (`task_read`, `HUM_STN_SIT_TableChair_Read`). Before, every classroom seat took its location's
/// yaw (HL's `Locations.ZRot`, near world +X in every classroom: the Transfiguration desks face each
/// other across the aisle at 27 / -153 degrees, History of Magic's are an arc) with the feet on the
/// mesh origin, and two in three sitters held the plain seat pose `sit_loop`
/// (`STU_STN_SIT_Desk_BeforeClass_BookRead`, authored turned round: facing -Z, hips 0.66 m along +Z):
/// students knelt in front of chairs or lay across desks. `0`: before rc184.
pub fn class_seats_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_NPC_CLASS_SEATS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// Where a sitter is on the seat mesh `mesh` placed at `at` / `rot` / `scale`: (feet, yaw), the feet
/// [`shared::ambient::SEAT_HIP_M`] in front of the seat's centre facing the way the furniture says
/// (away from a backrest; from a desk's built-in seat to its top). `None`: the mesh does not tell.
fn seat_pose(world: &std::path::Path, mesh: &str, at: Vec3, rot: Quat, scale: Vec3, cache: &mut HashMap<String, Option<Furniture>>) -> Option<(Vec3, f32)> {
    let f = furniture(world, mesh, cache)?;
    let s = f.sitter?;
    let fwd = (rot * Vec3::new(s.x, 0.0, s.y)).with_y(0.0).normalize_or_zero();
    if fwd == Vec3::ZERO {
        return None;
    }
    let c = f.seat.unwrap_or(Vec2::ZERO);
    let seat = at + rot * (Vec3::new(c.x, 0.0, c.y) * scale);
    Some((seat.with_y(at.y) + fwd * shared::ambient::SEAT_HIP_M, f32::atan2(-fwd.x, -fwd.z)))
}

/// Seat mesh instances in `dir`'s `level.json`, each attached to the closest of
/// `locs` (population location index, feet) within [`SEAT_RADIUS_M`]: (feet, facing if the mesh
/// tells, [`class_seats_on`]).
fn read_seats(dir: &std::path::Path, world: &std::path::Path, locs: &[(usize, Vec3)], cache: &mut HashMap<String, Option<Furniture>>) -> HashMap<usize, Vec<(Vec3, Option<f32>)>> {
    let mut out: HashMap<usize, Vec<(Vec3, Option<f32>)>> = HashMap::new();
    if locs.is_empty() {
        return out;
    }
    let Ok(text) = std::fs::read_to_string(dir.join("level.json")) else { return out };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return out };
    // rc184: every seat-like mesh's position, for the heap check below.
    let piled: Vec<Vec3> = if class_seats_on() {
        v.get("instances")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|i| i.get("mesh").and_then(Value::as_str).is_some_and(|m| SEAT_KEYWORDS.iter().any(|k| m.to_ascii_lowercase().contains(k))))
            .flat_map(|i| i.get("transforms").and_then(Value::as_array).into_iter().flatten())
            .filter_map(|t| t.as_array().and_then(|a| vec3_of(a.as_slice())))
            .collect()
    } else {
        vec![]
    };
    for inst in v.get("instances").and_then(Value::as_array).into_iter().flatten() {
        let Some(mesh) = inst.get("mesh").and_then(Value::as_str) else { continue };
        if !is_seat_mesh(mesh) {
            continue;
        }
        for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
            let Some(a) = t.as_array() else { continue };
            let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32).unwrap_or(0.0);
            let pos = Vec3::new(f(0), f(1), f(2));
            let nearest = locs.iter().min_by(|a, b| a.1.distance(pos).total_cmp(&b.1.distance(pos)));
            if let Some(&(loc, p)) = nearest
                && p.distance(pos) < SEAT_RADIUS_M
            {
                let g = |i: usize, d: f32| a.get(i).and_then(Value::as_f64).map_or(d, |x| x as f32);
                let rot = Quat::from_xyzw(g(3, 0.0), g(4, 0.0), g(5, 0.0), g(6, 1.0)).normalize();
                let scale = Vec3::new(g(7, 1.0), g(8, 1.0), g(9, 1.0));
                // rc184: a seat stands upright on the classroom's floor with nothing piled on it; a heap of
                // tilted chairs stacked 1-6 m up (`hwi_dada_1_int` beside Transfiguration) is no place to sit,
                // nor are the upright chairs at its foot.
                let heaped = || piled.iter().any(|q| q.y > pos.y + 0.5 && q.with_y(0.0).distance(pos.with_y(0.0)) < 0.8);
                if class_seats_on() && ((rot * Vec3::Y).y < 0.98 || (pos.y - p.y).abs() > 1.2 || heaped()) {
                    continue;
                }
                let seat = if class_seats_on() { seat_pose(world, mesh, pos, rot, scale, cache) } else { None };
                out.entry(loc).or_default().push(seat.map_or((pos, None), |(feet, yaw)| (feet, Some(yaw))));
            }
        }
    }
    for v in out.values_mut() {
        v.sort_by(|a, b| a.0.x.total_cmp(&b.0.x).then(a.0.z.total_cmp(&b.0.z)));
    }
    out
}

#[derive(Resource, Default)]
pub struct Seats {
    /// Region index -> scanned already (whether or not it had any classroom nearby).
    scanned: HashSet<usize>,
    /// Population location index -> its seat points (feet).
    points: HashMap<usize, Vec<Vec3>>,
    /// ... and each seat's facing, where its furniture tells (rc184, [`class_seats_on`]).
    faces: HashMap<usize, Vec<Option<f32>>>,
    /// (location index, seat index) -> the population index sitting there.
    occupied: HashMap<(usize, usize), usize>,
    pub found: u32,
}

impl Seats {
    /// Claims a free seat at `loc` for npc `n`; `None` when it's full or has no known
    /// furniture yet (the caller spreads around the location as before).
    pub fn take(&mut self, loc: usize, n: usize) -> Option<(usize, Vec3)> {
        let seats = self.points.get(&loc)?;
        (0..seats.len()).find(|i| !self.occupied.contains_key(&(loc, *i))).map(|i| {
            self.occupied.insert((loc, i), n);
            (i, seats[i])
        })
    }

    /// The facing of seat `seat` at `loc`, where its furniture tells (rc184).
    pub fn face(&self, loc: usize, seat: usize) -> Option<f32> {
        self.faces.get(&loc).and_then(|f| f.get(seat)).copied().flatten()
    }

    /// Frees a held seat (the student stood up, left, or was reassigned).
    pub fn free(&mut self, loc: usize, seat: usize) {
        self.occupied.remove(&(loc, seat));
    }

    /// (classrooms with known seats, total seats, seats occupied right now) for the log line.
    pub fn totals(&self) -> (usize, usize, usize) {
        (self.points.len(), self.points.values().map(Vec::len).sum(), self.occupied.len())
    }
}

pub struct SeatsPlugin;

impl Plugin for SeatsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Seats>().add_systems(Update, (scan_seats, check_seated));
    }
}

/// Scans a region's furniture once its detail tier is on disk and a character is near
/// it, mirroring `doors::load_doors`. `classroom_locs` are (population location index,
/// feet) pairs worth searching for — everything else is skipped, cheaply.
pub(crate) fn scan_seats(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    pop: Option<Res<crate::population::Population>>,
    mut seats: ResMut<Seats>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
    mut furniture_cache: Local<HashMap<String, Option<Furniture>>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let (Some(w), Some(pop)) = (&settings.world, &pop) else { return };
    let classroom_locs = pop.classroom_points();
    if classroom_locs.is_empty() {
        return;
    }
    // rc156: only bodies in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = chars.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    for (i, r) in w.regions.iter().enumerate() {
        if seats.scanned.contains(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| aabb_dist(*e, b) < SCAN_RADIUS) {
            continue;
        }
        if !dir.join("level.json").is_file() {
            continue;
        }
        let found = read_seats(dir, &w.dir, &classroom_locs, &mut furniture_cache);
        if !found.is_empty() {
            let n: usize = found.values().map(Vec::len).sum();
            let faced: usize = found.values().flatten().filter(|s| s.1.is_some()).count();
            seats.found += n as u32;
            info!("seats: {n} found in {} across {} classroom(s), {faced} facing their furniture", r.key, found.len());
        }
        for (loc, pts) in found {
            seats.points.entry(loc).or_default().extend(pts.iter().map(|p| p.0));
            seats.faces.entry(loc).or_default().extend(pts.iter().map(|p| p.1));
        }
        seats.scanned.insert(i);
    }
}

// ---------------------------------------------------------------------------
// Headless census: `openhl-server seats census [--world <dir>]`
// ---------------------------------------------------------------------------

/// Mesh-name substrings that count as something a seated station's body can sit on (furniture,
/// steps, low walls, ledges, logs, rocks), wider than [`SEAT_KEYWORDS`] (classroom seats).
const FURNITURE_KEYWORDS: [&str; 24] = [
    "bench", "chair", "stool", "seat", "sofa", "couch", "settee", "pew", "desk", "table", "stair", "step", "bed", "throne", "booth", "wall",
    "ledge", "sill", "log", "rock", "crate", "barrel", "box", "trunk",
];
/// A seated station's furniture: a matching mesh instance within this (horizontal) ...
const FURNITURE_RADIUS_M: f32 = 1.5;
/// ... and this far below / above the station point.
const FURNITURE_DY: (f32, f32) = (-1.5, 1.2);

/// What [`census`] counted.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Census {
    /// Regions in the world, and those whose detail tier is on disk (only those are counted).
    pub regions: usize,
    pub regions_on_disk: usize,
    /// Seated-task stations (deduplicated by HL id) under the old rule (`NpcTask::from_station_class`).
    pub seated_before: usize,
    /// ... of which with no furniture under / beside them.
    pub no_furniture_before: usize,
    /// ... of which HL ground-sit stations.
    pub ground_sit: usize,
    /// Seated-task stations under the validated rule ([`station_task`]) and those of them with no furniture.
    pub seated_after: usize,
    pub no_furniture_after: usize,
    /// Seated stations whose nearest furniture pivot is more than 0.3 m above / below the station
    /// point (informational: a mesh pivot need not be at its foot).
    pub furniture_height_off: usize,
    /// Classroom seat meshes (`is_seat_mesh`) found.
    pub classroom_seat_meshes: usize,
    /// (class, region, point) of the validated-rule seated stations with no furniture.
    pub bare: Vec<(String, String, Vec3)>,
}

fn region_dirs(world: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
    let mut out: Vec<(String, std::path::PathBuf)> = std::fs::read_dir(world.join("regions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    out.sort();
    out
}

fn vec3_of(t: &[Value]) -> Option<Vec3> {
    let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
    Some(Vec3::new(f(0)?, f(1)?, f(2)?))
}

/// Every exported region tier under `world` (`regions/<key>/detail/{objects,level}.json`): HL's
/// seated stations against the furniture around them, before and after seat validation.
pub fn census(world: &std::path::Path) -> Census {
    let mut c = Census::default();
    let dirs = region_dirs(world);
    c.regions = dirs.len();
    let mut seen = HashSet::new();
    for (key, dir) in dirs {
        let detail = dir.join("detail");
        let (Ok(objs), Ok(level)) = (std::fs::read(detail.join("objects.json")), std::fs::read(detail.join("level.json"))) else { continue };
        c.regions_on_disk += 1;
        let (Ok(objs), Ok(level)) = (serde_json::from_slice::<Value>(&objs), serde_json::from_slice::<Value>(&level)) else { continue };
        // This region's furniture in 4 m cells (a region's stations sit on its own furniture:
        // measured 2026-10-30, every furniture match came from the station's own region).
        let mut grid: HashMap<(i32, i32), Vec<Vec3>> = HashMap::new();
        for inst in level.get("instances").and_then(Value::as_array).into_iter().flatten() {
            let Some(mesh) = inst.get("mesh").and_then(Value::as_str) else { continue };
            let low = mesh.to_ascii_lowercase();
            let seat = is_seat_mesh(mesh);
            if !seat && !FURNITURE_KEYWORDS.iter().any(|k| low.contains(k)) {
                continue;
            }
            for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
                let Some(p) = t.as_array().and_then(|a| vec3_of(a.as_slice())) else { continue };
                if seat {
                    c.classroom_seat_meshes += 1;
                }
                grid.entry(((p.x / 4.0).floor() as i32, (p.z / 4.0).floor() as i32)).or_default().push(p);
            }
        }
        for m in objs.get("markers").and_then(Value::as_array).into_iter().flatten() {
            if m.get("kind").and_then(Value::as_str).unwrap_or("station") != "station" {
                continue;
            }
            let (Some(id), Some(class), Some(p)) = (m.get("id").and_then(Value::as_str), m.get("class").and_then(Value::as_str), m.get("t").and_then(Value::as_array).and_then(|a| vec3_of(a.as_slice()))) else {
                continue;
            };
            let slots = m.get("slots").and_then(Value::as_u64).unwrap_or(1).clamp(1, 8) as u32;
            if !NpcTask::from_station_class(class).seated() || !seen.insert(id.to_owned()) {
                continue;
            }
            let (cx, cz) = ((p.x / 4.0).floor() as i32, (p.z / 4.0).floor() as i32);
            let mut nearest: Option<(f32, Vec3)> = None;
            for gx in cx - 1..=cx + 1 {
                for gz in cz - 1..=cz + 1 {
                    for q in grid.get(&(gx, gz)).into_iter().flatten() {
                        let (dh, dy) = (q.with_y(0.0).distance(p.with_y(0.0)), q.y - p.y);
                        if dh < FURNITURE_RADIUS_M && dy > FURNITURE_DY.0 && dy < FURNITURE_DY.1 && nearest.is_none_or(|(b, _)| dh < b) {
                            nearest = Some((dh, *q));
                        }
                    }
                }
            }
            let furnished = nearest.is_some();
            c.seated_before += 1;
            c.no_furniture_before += usize::from(!furnished);
            c.ground_sit += usize::from(is_ground_sit(class));
            if nearest.is_some_and(|(_, q)| (q.y - p.y).abs() > 0.3) {
                c.furniture_height_off += 1;
            }
            if station_task(class, slots, true).seated() {
                c.seated_after += 1;
                if !furnished {
                    c.no_furniture_after += 1;
                    c.bare.push((class.to_owned(), key.clone(), p));
                }
            }
        }
    }
    c
}

// ---------------------------------------------------------------------------
// rc184 facing audit: every seated station against the furniture that says how HL's sitter sits
// ---------------------------------------------------------------------------

/// Seat meshes whose backrest tells which way a sitter faces.
const BACKREST_MESHES: [&str; 5] = ["chair", "stool", "sofa", "couch", "throne"];
/// Meshes a sitter faces (excluding their dressing and the seats round them).
const TABLE_MESHES: [&str; 2] = ["table", "desk"];
const NOT_TABLE: [&str; 8] = ["runner", "lamp", "light", "cloth", "poseprop", "chair", "stool", "bench"];
/// A sitter facing more than this off the furniture's way is wrong (degrees).
const FACING_TOL_DEG: f32 = 30.0;

/// Seated stations of one place (region, station class) judged by their furniture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FacingCount {
    /// Seated stations with furniture that tells which way the sitter faces.
    pub checked: u32,
    /// ... sitting wrong (facing off by more than [`FACING_TOL_DEG`], or the hips off the seat /
    /// inside the table top) under the pre-rc184 rule (the actor's +X, the marker point as the feet).
    pub wrong_before: u32,
    /// ... and with the server's stations (`stations::marker_station`, `shared::ambient::station_pose`).
    pub wrong_after: u32,
}

/// What a furniture mesh says (mesh space, unscaled).
#[derive(Clone)]
pub(crate) struct Furniture {
    lo: Vec3,
    hi: Vec3,
    /// The way a sitter faces: away from the backrest (seats), or from the built-in seat to the
    /// top (a desk with its seat, `SM_Desk_Transfig_Flat_2s`).
    sitter: Option<Vec2>,
    /// The top's (centre, half extents) in x / z.
    top: Option<(Vec2, Vec2)>,
    /// The seat's centre in x / z (vertices at seat height, 0.35-0.5 m).
    seat: Option<Vec2>,
}

fn furniture(world: &std::path::Path, mesh: &str, cache: &mut HashMap<String, Option<Furniture>>) -> Option<Furniture> {
    if let Some(f) = cache.get(mesh) {
        return f.clone();
    }
    let f = (|| {
        let (v, _) = shared::worldcol::glb_trimesh_data(&world.join("meshes").join(format!("{mesh}.glb"))).ok()?;
        if v.is_empty() {
            return None;
        }
        let (lo, hi) = v.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(a, b), p| (a.min(*p), b.max(*p)));
        let mean = |s: &[Vec3]| s.iter().fold(Vec2::ZERO, |a, p| a + xz(*p)) / s.len().max(1) as f32;
        let low = mesh.to_ascii_lowercase();
        let mut sitter = None;
        let mut top = None;
        let seat_band: Vec<Vec3> = v.iter().copied().filter(|p| (0.35..0.5).contains(&p.y)).collect();
        let seat = (!seat_band.is_empty()).then(|| mean(&seat_band));
        if (BACKREST_MESHES.iter().any(|k| low.contains(k)) || low.contains("bench")) && hi.y - lo.y > 0.7 {
            let mut ys: Vec<f32> = v.iter().map(|p| p.y).collect();
            ys.sort_by(f32::total_cmp);
            let cut = ys[ys.len() * 85 / 100];
            let back: Vec<Vec3> = v.iter().copied().filter(|p| p.y >= cut).collect();
            let d = mean(&v) - mean(&back);
            // A bench's backrest must stand out more (a desk-bench's top is high too).
            sitter = (d.length() > if low.contains("bench") { 0.08 } else { 0.03 }).then(|| d.normalize());
        } else if TABLE_MESHES.iter().any(|k| low.contains(k)) && !NOT_TABLE.iter().any(|k| low.contains(k)) {
            let band: Vec<Vec3> = v.iter().copied().filter(|p| p.y >= hi.y - 0.08).collect();
            let (a, b) = band.iter().fold((Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)), |(a, b), p| (a.min(xz(*p)), b.max(xz(*p))));
            top = (!band.is_empty()).then(|| ((a + b) * 0.5, (b - a) * 0.5));
            let d = mean(&band) - mean(&seat_band);
            sitter = (!seat_band.is_empty() && d.length() > 0.15).then(|| d.normalize());
        } else {
            return None;
        }
        Some(Furniture { lo, hi, sitter, top, seat })
    })();
    cache.insert(mesh.to_owned(), f.clone());
    f
}

/// A placed mesh instance: (mesh, position, rotation, scale).
type Placed = (String, Vec3, Quat, Vec3);

fn xz(v: Vec3) -> Vec2 {
    Vec2::new(v.x, v.z)
}

/// How a sitter at `feet` facing `fwd` (horizontal) sits against the furniture around the marker
/// at `p`: `None` when nothing there tells; `Some(true)` when wrong.
fn judge(world: &std::path::Path, near: &[&Placed], p: Vec3, feet: Vec3, fwd: Vec3, cache: &mut HashMap<String, Option<Furniture>>) -> Option<bool> {
    let hips = feet - fwd * shared::ambient::SEAT_HIP_M;
    let off = |truth: Vec3| fwd.angle_between(truth.with_y(0.0).normalize_or_zero()).to_degrees() > FACING_TOL_DEG;
    let local = |(_, at, rot, scale): &Placed, w: Vec3| (rot.inverse() * (w - *at)) / scale.max(Vec3::splat(1e-3));
    // A seat on the marker point with a backrest: face away from it, hips on the seat.
    let seat = near
        .iter()
        .filter(|i| xz(i.1).distance(xz(p)) <= 0.3 && (i.1.y - p.y).abs() < 0.6)
        .filter_map(|i| Some((*i, furniture(world, &i.0, cache)?)))
        .filter(|(i, f)| f.top.is_none() && f.sitter.is_some() && !i.0.to_ascii_lowercase().contains("bench"))
        .min_by(|a, b| a.0.1.distance(p).total_cmp(&b.0.1.distance(p)));
    if let Some((i, f)) = seat {
        let s = f.sitter?;
        let h = local(i, hips);
        let on = (f.lo.x - 0.1..=f.hi.x + 0.1).contains(&h.x) && (f.lo.z - 0.1..=f.hi.z + 0.1).contains(&h.z);
        return Some(off(i.2 * Vec3::new(s.x, 0.0, s.y)) || !on);
    }
    // A table / desk within reach: face it across the edge the marker is at (or seat -> top for a
    // desk with its seat built in); the hips never inside its top.
    let mut best: Option<(f32, &Placed, Furniture)> = None;
    for &i in near {
        let Some(f) = furniture(world, &i.0, cache) else { continue };
        let Some(_) = f.top else { continue };
        if !(0.3..1.4).contains(&(i.1.y + f.hi.y * i.3.y - p.y)) {
            continue;
        }
        let l = local(i, p) * i.3;
        let (lo, hi) = (f.lo * i.3, f.hi * i.3);
        let gap = Vec2::new((lo.x - l.x).max(l.x - hi.x).max(0.0), (lo.z - l.z).max(l.z - hi.z).max(0.0)).length();
        if gap < 0.6 && best.as_ref().is_none_or(|b| gap < b.0) {
            best = Some((gap, i, f));
        }
    }
    let (_, i, f) = best?;
    let (tc, th) = f.top?;
    let truth = match f.sitter {
        Some(s) => i.2 * Vec3::new(s.x, 0.0, s.y),
        None => {
            let l = local(i, p);
            let (c, half) = (xz((f.lo + f.hi) * 0.5), xz((f.hi - f.lo) * 0.5));
            let (u, w) = (l.x - c.x, l.z - c.y);
            let dir = if u.abs() <= half.x {
                if w.abs() < 0.15 * half.y {
                    return None;
                }
                Vec3::new(0.0, 0.0, -w.signum())
            } else if w.abs() <= half.y {
                Vec3::new(-u.signum(), 0.0, 0.0)
            } else {
                return None;
            };
            i.2 * dir
        }
    };
    let h = local(i, hips);
    let inside = (h.x - tc.x).abs() < th.x - 0.05 && (h.z - tc.y).abs() < th.y - 0.05 && h.y < f.hi.y;
    Some(off(truth) || inside)
}

/// Every seated station of the regions under `world` whose key passes `keep`, judged by its
/// furniture before and after rc184, by (region, station class).
pub fn facing_audit(world: &std::path::Path, keep: impl Fn(&str) -> bool) -> std::collections::BTreeMap<(String, String), FacingCount> {
    let mut out: std::collections::BTreeMap<(String, String), FacingCount> = Default::default();
    let mut cache = HashMap::new();
    for (key, dir) in region_dirs(world) {
        if !keep(&key) {
            continue;
        }
        let detail = dir.join("detail");
        let (Ok(objs), Ok(level)) = (std::fs::read(detail.join("objects.json")), std::fs::read(detail.join("level.json"))) else { continue };
        let (Ok(objs), Ok(level)) = (serde_json::from_slice::<Value>(&objs), serde_json::from_slice::<Value>(&level)) else { continue };
        let markers: Vec<&Value> = objs.get("markers").and_then(Value::as_array).into_iter().flatten().collect();
        let seated: Vec<(&Value, crate::stations::Station)> =
            markers.into_iter().filter_map(|m| Some((m, crate::stations::marker_station(m)?))).filter(|(_, s)| s.kind == "station" && s.task.seated()).collect();
        if seated.is_empty() {
            continue;
        }
        let mut grid: HashMap<(i32, i32), Vec<Placed>> = HashMap::new();
        for inst in level.get("instances").and_then(Value::as_array).into_iter().flatten() {
            let Some(mesh) = inst.get("mesh").and_then(Value::as_str) else { continue };
            let low = mesh.to_ascii_lowercase();
            if !BACKREST_MESHES.iter().chain(TABLE_MESHES.iter()).any(|k| low.contains(k)) {
                continue;
            }
            for t in inst.get("transforms").and_then(Value::as_array).into_iter().flatten() {
                let Some(a) = t.as_array() else { continue };
                let f = |i: usize, d: f32| a.get(i).and_then(Value::as_f64).map_or(d, |x| x as f32);
                let at = Vec3::new(f(0, 0.0), f(1, 0.0), f(2, 0.0));
                let rot = Quat::from_xyzw(f(3, 0.0), f(4, 0.0), f(5, 0.0), f(6, 1.0)).normalize();
                grid.entry(((at.x / 4.0).floor() as i32, (at.z / 4.0).floor() as i32)).or_default().push((mesh.to_owned(), at, rot, Vec3::new(f(7, 1.0), f(8, 1.0), f(9, 1.0))));
            }
        }
        for (m, s) in seated {
            let Some(t) = m.get("t").and_then(Value::as_array) else { continue };
            let Some(p) = vec3_of(t.as_slice()) else { continue };
            let f = |i: usize| t.get(i).and_then(Value::as_f64).map_or(0.0, |x| x as f32);
            let q = Quat::from_xyzw(f(3), f(4), f(5), f(6)).normalize();
            let (cx, cz) = ((p.x / 4.0).floor() as i32, (p.z / 4.0).floor() as i32);
            // Furniture centres within 4-8 m (a Great Hall table segment is 9 m long).
            let near: Vec<&Placed> = (cx - 2..=cx + 2).flat_map(|x| (cz - 2..=cz + 2).map(move |z| (x, z))).flat_map(|c| grid.get(&c).into_iter().flatten()).collect();
            let before_fwd = (q * Vec3::X).with_y(0.0).normalize_or(Vec3::NEG_Z);
            let after_fwd = Quat::from_rotation_y(s.yaw) * Vec3::NEG_Z;
            let (Some(before), Some(after)) = (judge(world, &near, p, p, before_fwd, &mut cache), judge(world, &near, p, s.pos, after_fwd, &mut cache)) else { continue };
            let c = out.entry((key.clone(), s.class.clone())).or_default();
            c.checked += 1;
            c.wrong_before += u32::from(before);
            c.wrong_after += u32::from(after);
        }
    }
    out
}

/// A castle region (`hw_*`, `hwi_*`).
pub fn castle_region(key: &str) -> bool {
    key.starts_with("hw")
}

/// `openhl-server seats census [--world <dir>]`: prints the counts (exit 0).
pub fn census_cli(args: &[String], default_world: Option<std::path::PathBuf>) -> i32 {
    let mut world = default_world;
    let mut it = args.iter();
    if it.next().map(String::as_str) != Some("census") {
        eprintln!("usage: openhl-server seats census [--world <world dir>]");
        return 2;
    }
    while let Some(a) = it.next() {
        match a.as_str() {
            "--world" => world = it.next().map(std::path::PathBuf::from),
            other => {
                eprintln!("seats census: unknown argument {other}");
                return 2;
            }
        }
    }
    let Some(world) = world else {
        eprintln!("seats census: no world (pass --world <dir>, e.g. %LOCALAPPDATA%\\OpenHL\\cache\\<build>\\rt_v14\\world)");
        return 2;
    };
    let c = census(&world);
    println!("seats census: {}", world.display());
    println!("  regions {} ({} with an exported detail tier; only those are counted)", c.regions, c.regions_on_disk);
    println!("  classroom seat meshes {}", c.classroom_seat_meshes);
    println!("  seated stations before validation {} ({} with no furniture, {} of them HL ground-sit)", c.seated_before, c.no_furniture_before, c.ground_sit);
    println!("  seated stations after validation {} ({} with no furniture)", c.seated_after, c.no_furniture_after);
    println!("  seated stations whose nearest furniture pivot is > 0.3 m above/below the station point: {}", c.furniture_height_off);
    for (class, region, p) in &c.bare {
        println!("    no furniture: {class} in {region} at ({:.2}, {:.2}, {:.2})", p.x, p.y, p.z);
    }
    // rc184: how every seated station sits against its furniture, per place.
    let audit = facing_audit(&world, |_| true);
    let mut places: std::collections::BTreeMap<&str, FacingCount> = Default::default();
    for ((region, _), n) in &audit {
        let p = places.entry(region.as_str()).or_default();
        (p.checked, p.wrong_before, p.wrong_after) = (p.checked + n.checked, p.wrong_before + n.wrong_before, p.wrong_after + n.wrong_after);
    }
    let all = places.values().fold(FacingCount::default(), |a, n| FacingCount { checked: a.checked + n.checked, wrong_before: a.wrong_before + n.wrong_before, wrong_after: a.wrong_after + n.wrong_after });
    println!("  seated stations judged by their furniture: {} (wrong: {} with the actor's +X, {} now)", all.checked, all.wrong_before, all.wrong_after);
    for (region, n) in &places {
        println!("    {region}: {} judged, wrong {} -> {}", n.checked, n.wrong_before, n.wrong_after);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ground_sit_stands_and_benches_sit() {
        // The seat-polish rule (round 2's ground sit off).
        let station_task = |c: &str, s: u32, v: bool| station_task_with(c, s, v, false);
        assert_eq!(station_task("BP_StationGroundSit4P_C", 4, true), NpcTask::Talk);
        assert_eq!(station_task("BP_StationGroundSit1P_C", 1, true), NpcTask::Browse);
        // Escape off: the old seated task.
        assert_eq!(station_task("BP_StationGroundSit4P_C", 4, false), NpcTask::Sit);
        // Real furniture keeps sitting.
        assert_eq!(station_task("BP_Bench2x2PStation_C", 2, true), NpcTask::Sit);
        assert_eq!(station_task("BP_StationChair1P_C", 1, true), NpcTask::Sit);
        assert_eq!(station_task("BP_Station_Table_GreatHall_Propless_1p_C", 1, true), NpcTask::Eat);
        assert!(!is_ground_sit("BP_StationStairs1P_C"));
        assert!(is_ground_sit("BP_Station_Ground_Studying_2P_C"));
        assert_eq!(station_task("BP_Station_Ground_Studying_2P_C", 2, true), NpcTask::Talk);
    }

    /// NPC alive round 2 (protocol 0033): HL's ground-sit places sit on the ground (no bench pose,
    /// not `seated()`); the escape keeps the polish rule; validation off keeps the raw seat.
    #[test]
    fn ground_sit_sits_on_the_ground() {
        for (class, slots) in [("BP_StationGroundSit4P_C", 4), ("BP_StationGroundSit1P_C", 1), ("BP_Station_Ground_Studying_2P_C", 2)] {
            let t = station_task_with(class, slots, true, true);
            assert_eq!(t, NpcTask::GroundSit, "{class}");
            assert!(!t.seated());
        }
        assert_eq!(station_task_with("BP_StationGroundSit4P_C", 4, false, true), NpcTask::Sit);
        assert_eq!(station_task_with("BP_Bench2x2PStation_C", 2, true, true), NpcTask::Sit);
        assert_eq!(station_task_with("BP_Station_Table_GreatHall_Propless_1p_C", 1, true, true), NpcTask::Eat);
    }

    /// rc183: HL's station actions (`SocialStationActionChoices` by prop type): rails and stand spots
    /// are `Observe` (a lone place idles, a shared one talks), the planter loop only where HL
    /// browses, food on the grass sits on the ground; benches, tables and desks are unchanged.
    #[test]
    fn hl_station_actions_table() {
        let t = |c: &str, s: u32| hl_station_task(c, s, station_task_with(c, s, true, true), true);
        assert_eq!(t("BP_StationRailing1PNoProp_C", 1), NpcTask::Idle);
        assert_eq!(t("BP_StationRailing2pNoProp_C", 2), NpcTask::Talk);
        assert_eq!(t("BP_Station_Rail_LeanBack_3p_C", 3), NpcTask::Lean);
        assert_eq!(t("BP_Station_StandWallLean_1p_C", 1), NpcTask::Lean);
        assert_eq!(t("BP_StationStand1P_C", 1), NpcTask::Idle);
        assert_eq!(t("BP_Station_StandLookAround_1p_C", 1), NpcTask::Idle);
        assert_eq!(t("BP_StationStandingInQue_C", 1), NpcTask::Idle);
        assert_eq!(t("BP_StationBrowsingShelvesLow_C", 1), NpcTask::Browse);
        assert_eq!(t("BP_StationWindowShop_C", 1), NpcTask::Browse);
        assert_eq!(t("BP_StationClassPotion_C", 1), NpcTask::Browse);
        assert_eq!(t("BP_StationGroundEat1P_C", 1), NpcTask::GroundSit);
        assert_eq!(t("BP_Stand4PStation_C", 4), NpcTask::Talk);
        assert_eq!(t("BP_Bench2x2PStation_C", 2), NpcTask::Sit);
        assert_eq!(t("BP_Station_Table_GreatHall_Propless_1p_C", 1), NpcTask::Eat);
        assert_eq!(t("BP_StationDesk2P_C", 2), NpcTask::Read);
        assert_eq!(t("BP_StationLoungeChair_C", 1), NpcTask::Read);
    }

    #[test]
    fn sit_point_snaps_close_and_refuses_far() {
        let seat = Vec3::new(10.0, -33.6, 5.0);
        assert_eq!(sit_point(seat + Vec3::new(1.8, 0.0, 0.0), seat, true), Some(seat), "a path that ended short snaps onto the seat");
        assert_eq!(sit_point(seat + Vec3::new(4.0, 0.0, 0.0), seat, true), None, "too far: stand");
        assert_eq!(sit_point(seat + Vec3::new(0.2, 3.0, 0.0), seat, true), None, "another storey: stand");
        let off = seat + Vec3::new(1.8, 0.0, 0.0);
        assert_eq!(sit_point(off, seat, false), Some(off), "escape: sit where it stands");
    }

    #[test]
    fn seat_check_counts() {
        let mut c = SeatCheck::default();
        let seat = Vec3::new(0.0, 1.0, 0.0);
        c.add(seat + Vec3::new(0.1, 0.05, 0.0), Some(seat), false);
        c.add(seat + Vec3::new(0.0, 0.45, 0.0), Some(seat), true);
        c.add(Vec3::new(9.0, 1.0, 0.0), None, false);
        assert_eq!((c.seated, c.on_seat, c.off_seat, c.no_seat, c.ground_sit), (3, 1, 1, 1, 1));
        assert!((c.max_dy - 0.45).abs() < 1e-4);
    }

    #[test]
    fn census_counts_ground_sit_and_furniture() {
        let dir = std::env::temp_dir().join(format!("openhl-seat-census-{}", std::process::id()));
        let d = dir.join("regions").join("hw_test").join("detail");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("objects.json"),
            r#"{"markers":[
                {"id":"a","class":"BP_Bench2x2PStation_C","kind":"station","slots":2,"t":[0,0,0,0,0,0,1]},
                {"id":"b","class":"BP_StationGroundSit4P_C","kind":"station","slots":4,"t":[20,0,0,0,0,0,1]},
                {"id":"c","class":"BP_StationChair1P_C","kind":"station","slots":1,"t":[40,0,0,0,0,0,1]},
                {"id":"d","class":"BP_Stand2PStation_C","kind":"station","slots":2,"t":[60,0,0,0,0,0,1]}
            ]}"#,
        )
        .unwrap();
        std::fs::write(d.join("level.json"), r#"{"instances":[{"mesh":"SM_HW_StoneBench_A","transforms":[[0,0,0,0,0,0,1,1,1,1]]},{"mesh":"SM_Grass","transforms":[[20,0,0,0,0,0,1,1,1,1]]}]}"#).unwrap();
        let c = census(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((c.regions, c.regions_on_disk), (1, 1));
        assert_eq!((c.seated_before, c.no_furniture_before, c.ground_sit), (3, 2, 1));
        assert_eq!((c.seated_after, c.no_furniture_after), (2, 1), "the chair with no chair mesh is still listed");
        assert_eq!(c.bare[0].0, "BP_StationChair1P_C");
    }

    /// A world dir with an exported Great Hall: `OPENHL_TEST_WORLD`, else the newest local cache
    /// world (`%LOCALAPPDATA%\OpenHL\cache\<build>\{rt,rt_v*}\world`). `None`: the real-data tests skip.
    fn test_world() -> Option<std::path::PathBuf> {
        let hall = |w: &std::path::Path| w.join("regions/hwi_greathall_int/detail/objects.json").is_file();
        if let Some(w) = std::env::var_os("OPENHL_TEST_WORLD").map(std::path::PathBuf::from) {
            return hall(&w).then_some(w);
        }
        let cache = shared::paths::openhl_home()?.join("cache");
        std::fs::read_dir(cache)
            .ok()?
            .flatten()
            .flat_map(|b| std::fs::read_dir(b.path()).into_iter().flatten().flatten().map(|t| t.path().join("world")))
            .filter(|w| hall(w))
            .filter_map(|w| Some((w.join("world.json").metadata().ok()?.modified().ok()?, w)))
            .max_by_key(|(t, _)| *t)
            .map(|(_, w)| w)
    }

    /// rc184 (owner: "students in the great hall are sitting in the table and facing the wrong way"):
    /// all 192 of the Great Hall's bench places, judged against the house tables: the sitter faces
    /// the table and the hips (HL's seated clips: [`shared::ambient::SEAT_HIP_M`] behind the feet)
    /// are on the bench, not inside the table top. Before rc184 every one was wrong.
    #[test]
    fn great_hall_seats_face_the_tables() {
        let Some(world) = test_world() else {
            eprintln!("great_hall_seats_face_the_tables: no exported world, skipped");
            return;
        };
        let audit = facing_audit(&world, |k| k == "hwi_greathall_int");
        let hall = audit.get(&("hwi_greathall_int".to_owned(), "BP_Station_Table_GreatHall_Propless_1p_C".to_owned())).copied().unwrap_or_default();
        eprintln!("Great Hall bench places ({}): {hall:?}; whole hall {audit:?}", world.display());
        assert_eq!(hall.checked, 192, "every bench place judged against its table");
        assert_eq!(hall.wrong_before, 192, "the actor's +X: every diner inside the table, back to the food");
        if shared::ambient::station_facing_on() {
            assert_eq!(hall.wrong_after, 0);
            assert!(audit.values().all(|n| n.wrong_after == 0), "the faculty chairs too: {audit:?}");
        }
    }

    /// rc184: every seated station in the castle judged by its furniture (a chair's backrest, the
    /// table / desk it sits at): at most 4 % sit wrong (measured 17 of 625, 2.7 %: furniture the
    /// judge misreads, e.g. the Hufflepuff common room's L-shaped `SM_HW_HB_Chair_B`, a chair beside
    /// an unrelated side table), was 614 of 625; no place worse than before.
    #[test]
    fn castle_seats_face_their_furniture() {
        let Some(world) = test_world() else {
            eprintln!("castle_seats_face_their_furniture: no exported world, skipped");
            return;
        };
        let audit = facing_audit(&world, castle_region);
        let mut places: std::collections::BTreeMap<&str, FacingCount> = Default::default();
        for ((region, _), n) in &audit {
            let p = places.entry(region.as_str()).or_default();
            (p.checked, p.wrong_before, p.wrong_after) = (p.checked + n.checked, p.wrong_before + n.wrong_before, p.wrong_after + n.wrong_after);
        }
        let (mut checked, mut before, mut after) = (0, 0, 0);
        for (region, n) in &places {
            eprintln!("{region}: {} judged, wrong {} -> {}", n.checked, n.wrong_before, n.wrong_after);
            (checked, before, after) = (checked + n.checked, before + n.wrong_before, after + n.wrong_after);
        }
        eprintln!("castle: {checked} seated stations judged, wrong {before} -> {after}");
        assert!(checked > 500, "the castle's seats were found ({checked})");
        if shared::ambient::station_facing_on() {
            assert!(after * 100 <= checked * 4, "{after} of {checked} wrong");
            assert!(places.values().all(|n| n.wrong_after <= n.wrong_before), "a place got worse");
        }
    }

    /// rc184 (`class_seats_on`): every Transfiguration and History of Magic desk (`SM_Desk_*_Flat_*_1s`:
    /// seat at local x +0.13..+0.36, top at -0.70..-0.04) seats its student facing the top with the
    /// hips on the seat, whichever way the desk is turned (the location yaw had them all face world +X).
    #[test]
    fn classroom_desks_face_their_tops() {
        let Some(world) = test_world() else {
            eprintln!("classroom_desks_face_their_tops: no exported world, skipped");
            return;
        };
        let mut cache = HashMap::new();
        let mut n = 0;
        for key in ["hwi_westhall_int", "hwi_northhall_int"] {
            let Some(level) = std::fs::read(world.join("regions").join(key).join("detail/level.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
            for inst in level["instances"].as_array().into_iter().flatten() {
                let mesh = inst["mesh"].as_str().unwrap_or_default();
                if !(mesh.starts_with("SM_Desk_") && mesh.ends_with("_1s")) {
                    continue;
                }
                for t in inst["transforms"].as_array().into_iter().flatten() {
                    let a: Vec<f32> = t.as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
                    let (at, rot) = (Vec3::new(a[0], a[1], a[2]), Quat::from_xyzw(a[3], a[4], a[5], a[6]).normalize());
                    let (feet, yaw) = seat_pose(&world, mesh, at, rot, Vec3::new(a[7], a[8], a[9]), &mut cache).expect(mesh);
                    let fwd = Quat::from_rotation_y(yaw) * Vec3::NEG_Z;
                    let to_top = (rot * Vec3::NEG_X).with_y(0.0).normalize();
                    assert!(fwd.dot(to_top) > 0.95, "{key} {mesh} at {at}: faces {fwd}, top {to_top}");
                    let hips = rot.inverse() * (feet - fwd * shared::ambient::SEAT_HIP_M - at);
                    assert!((0.1..0.4).contains(&hips.x) && hips.z.abs() < 0.3, "{key} {mesh}: hips {hips} off the seat");
                    n += 1;
                }
            }
        }
        assert!(n >= 20, "desks found: {n}");
        // The heap of chairs beside Transfiguration (`hwi_dada_1_int`, x > -72) seats nobody.
        if class_seats_on() {
            let transfig = Vec3::new(-80.7, -28.0, -173.9);
            let heap = read_seats(&world.join("regions/hwi_dada_1_int/detail"), &world, &[(0, transfig)], &mut cache);
            let in_heap: Vec<Vec3> = heap.values().flatten().map(|s| s.0).filter(|p| p.x > -72.0 && p.z > -175.0 && p.z < -170.0).collect();
            assert!(in_heap.is_empty(), "seats in the chair heap: {in_heap:?}");
        }
    }

    /// `check_seated` and `scan_seats` initialise without a query access conflict.
    #[test]
    fn seat_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((scan_seats, check_seated));
        schedule.initialize(&mut world).expect("seat systems initialise");
    }
}
