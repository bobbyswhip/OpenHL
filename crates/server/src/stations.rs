//! HL's NPC stations and ambient-life markers (docs/design/npc-schedules.md "Stations"):
//! the `markers` list of each region's `objects.json` (`hlassets::export::objects::marker_kind`,
//! objects format 9) — 6,772 `StationComponent`s world-wide, e.g. the Great Hall's 192
//! `BP_Station_Table_GreatHall_Propless_1p_C` bench places, classroom desks, common-room
//! armchairs, 2-4 person conversation spots, railings to lean on — plus `BP_GhostSpawner_C`,
//! owl perches and meal managers.
//!
//! Loaded per region the first time a character comes near it (like `doors.rs`), once the
//! region's detail tier is on disk. NPCs (named and crowd) claim a free station inside their
//! schedule location's volume and stand / sit there facing the station's forward, doing the
//! station's task (`shared::ambient::NpcTask::from_station_class`).

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;
use shared::{
    Character,
    ambient::NpcTask,
    worldcol::{WorldIndex, aabb_dist},
};

use crate::ServerSettings;

/// Seconds before a region whose tier was not ready is probed again.
const RETRY_S: f32 = 5.0;

/// Regions within this of a character have their markers loaded.
const LOAD_RADIUS: f32 = 70.0;

#[derive(Clone, Debug)]
pub struct Station {
    pub id: String,
    pub class: String,
    /// `station`, `ghost_spawner`, `owl`, `meal`.
    pub kind: String,
    pub pos: Vec3,
    /// Facing (rotation about +Y; the body's forward is `-Z` rotated by it).
    pub yaw: f32,
    pub task: NpcTask,
    pub slots: u32,
}

/// Who holds a station place: a named character (population index) or a crowd member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    Named(usize),
    Crowd(usize, u16),
    /// A player sitting down (`crate::social`).
    Player(Entity),
}

#[derive(Resource, Default)]
pub struct Stations {
    loaded: HashSet<usize>,
    /// Regions whose tier was not ready (not materialised / old exporter / still parsing): do not look again before this time.
    retry: HashMap<usize, f32>,
    pub all: Vec<Station>,
    /// (station index, slot) → holder.
    held: HashMap<(usize, u32), Holder>,
    /// Spatial buckets (8 m cells, x/z) → station indices.
    grid: HashMap<(i32, i32), Vec<usize>>,
    /// rc184: regions probed with no tier on disk that nothing will materialise (not streamed by
    /// the collision loader): they never load markers.
    dead: HashSet<usize>,
}

const CELL: f32 = 8.0;

/// `OPENHL_NPC_FILL_AHEAD` (rc184, default on): a place's crowd fills as soon as a player comes
/// within HL's `FillDistance`. [`Stations::settled_at`] skips regions whose markers never load (an
/// off-season variant, a meal's food level, a tier nobody materialises); before, the Great Hall
/// overlapped ~10 of them and every row waited the full `npc.crowd_station_wait_secs` (20 s), then
/// one 12-body pass every 20 s (the wait restarted). Markers load room first (smallest region among
/// equally near ones) and never for an off-season variant. `0`: before rc184.
pub fn fill_ahead() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NPC_FILL_AHEAD").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// A region whose markers [`load_near`] never loads: a seasonal / holiday variant out of its
/// season, or one of HL's per-meal food levels (`SUB_Meal_*`, no stations).
pub fn never_loads(r: &shared::worldcol::Region) -> bool {
    !shared::worldcol::season_region_active(&r.kind, &r.key) || r.is_scheduled_food()
}

/// rc183 (`OPENHL_NPC_HL_STATIONS`): a rail or wall station's people stand side by side along it
/// facing its way (HL's `Railing1x3p` / `Wall1x3p`: three abreast at the rail). The conversation
/// circle round the station's point put one of a rail pair in front of the rail, over the drop.
pub fn along_edge(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    crate::seats::hl_station_actions() && ["railing", "rail_", "wall"].iter().any(|k| c.contains(k))
}

/// rc183: two held station places are never closer than this (horizontally, same storey).
pub const PLACE_CLEARANCE: f32 = 0.45;

/// A crowd member's standing place keeps a body width from every other held place, its own
/// station's slots included, so two never arrive at or set off from spots almost touching (a
/// conversation circle of eight fills every other slot). Rail and wall places, 0.6 m apart, stay
/// usable; seated places keep [`PLACE_CLEARANCE`] (HL authors bench seats side by side).
pub const STANDING_CLEARANCE: f32 = 0.59;

/// rc183: a station place is refused while another station's held place overlaps it
/// ([`Stations::overlaps_held`]); `OPENHL_NPC_PLACE_EXCLUSIVE=0`: only the exact (station, slot)
/// is exclusive (before rc183).
pub fn places_exclusive() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_NPC_PLACE_EXCLUSIVE").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

fn cell(p: Vec3) -> (i32, i32) {
    ((p.x / CELL).floor() as i32, (p.z / CELL).floor() as i32)
}

impl Stations {
    /// Station indices of `kind` within `r` of `c` (horizontal) and `dy` vertically.
    pub fn near(&self, c: Vec3, r: f32, dy: f32, kind: &str) -> Vec<usize> {
        let (x0, z0) = cell(c - Vec3::splat(r));
        let (x1, z1) = cell(c + Vec3::splat(r));
        let mut out = vec![];
        for x in x0..=x1 {
            for z in z0..=z1 {
                for &i in self.grid.get(&(x, z)).into_iter().flatten() {
                    let s = &self.all[i];
                    if s.kind == kind && s.pos.with_y(0.0).distance(c.with_y(0.0)) <= r && (s.pos.y - c.y).abs() <= dy {
                        out.push(i);
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// The point of slot `slot` of station `i`: multi-person stations spread their people round
    /// the station's point (conversation circles face the middle; benches sit side by side).
    pub fn slot_pose(&self, i: usize, slot: u32) -> (Vec3, f32) {
        let s = &self.all[i];
        if s.slots <= 1 {
            return (s.pos, s.yaw);
        }
        let fwd = Quat::from_rotation_y(s.yaw) * Vec3::NEG_Z;
        if s.task.seated() || along_edge(&s.class) {
            // Side by side along the seat (or the rail / wall), 0.6 m apart, all facing the station's way.
            let right = Vec3::Y.cross(fwd).normalize_or(Vec3::X);
            let off = (slot as f32 - (s.slots as f32 - 1.0) * 0.5) * 0.6;
            (s.pos + right * off, s.yaw)
        } else {
            // A circle of radius 0.75 m, everyone facing its centre.
            let a = slot as f32 / s.slots as f32 * std::f32::consts::TAU + s.yaw;
            let p = s.pos + Vec3::new(a.sin(), 0.0, a.cos()) * 0.75;
            let to_c = (s.pos - p).with_y(0.0);
            (p, f32::atan2(-to_c.x, -to_c.z))
        }
    }

    /// A free place (station, slot) among `candidates` for `who`, picked deterministically by
    /// `seed` so the same character keeps preferring the same spot.
    pub fn claim(&mut self, candidates: &[usize], who: Holder, seed: u64) -> Option<(usize, u32)> {
        if candidates.is_empty() {
            return None;
        }
        let n = candidates.len();
        let start = (seed % n as u64) as usize;
        let exclusive = places_exclusive();
        for k in 0..n {
            let i = candidates[(start + k) % n];
            let clear = if matches!(who, Holder::Crowd(..)) && !self.all[i].task.seated() { STANDING_CLEARANCE } else { PLACE_CLEARANCE };
            for slot in 0..self.all[i].slots {
                if self.held.contains_key(&(i, slot)) || (exclusive && self.held_within(i, slot, clear)) {
                    continue;
                }
                self.held.insert((i, slot), who);
                return Some((i, slot));
            }
        }
        None
    }

    /// rc183: someone already holds a place of another station within [`PLACE_CLEARANCE`] of slot
    /// `slot` of station `i`. HL stacks stations on one spot (two `BP_StationGroundEat1P` on one
    /// floor point in the Clock Tower, mission variants of a bench) and conversation circles reach
    /// into the next station's place: two bodies stood inside each other (rc182: crowd members 1
    /// and 5 of one row on the same point).
    pub fn overlaps_held(&self, i: usize, slot: u32) -> bool {
        self.held_within(i, slot, PLACE_CLEARANCE)
    }

    /// Someone holds another place within `clear` of slot `slot` of station `i` ([`overlaps_held`],
    /// [`STANDING_CLEARANCE`]).
    fn held_within(&self, i: usize, slot: u32, clear: f32) -> bool {
        let (p, _) = self.slot_pose(i, slot);
        self.near(p, 3.0, 1.0, &self.all[i].kind).into_iter().any(|j| {
            (0..self.all[j].slots).any(|s| {
                (j, s) != (i, slot) && self.held.contains_key(&(j, s)) && {
                    let (q, _) = self.slot_pose(j, s);
                    q.with_y(0.0).distance(p.with_y(0.0)) < clear && (q.y - p.y).abs() < 1.0
                }
            })
        })
    }

    pub fn release(&mut self, place: (usize, u32)) {
        self.held.remove(&place);
    }

    /// Who holds `place`, if anyone (`crate::social`).
    pub fn holder(&self, place: (usize, u32)) -> Option<Holder> {
        self.held.get(&place).copied()
    }

    /// Takes exactly `place` for `who`; false when someone already holds it (`crate::social`:
    /// two players racing for one bench place, a player sitting where an NPC sits).
    pub fn claim_place(&mut self, place: (usize, u32), who: Holder) -> bool {
        match self.held.entry(place) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(who);
                true
            }
            std::collections::hash_map::Entry::Occupied(_) => false,
        }
    }

    /// Test helper: a station placed directly (no region file).
    #[cfg(test)]
    pub fn push_for_test(&mut self, s: Station) -> usize {
        let idx = self.all.len();
        self.grid.entry(cell(s.pos)).or_default().push(idx);
        self.all.push(s);
        idx
    }

    /// Are the markers of every region at `p` loaded? (A crowd row waits for its stations rather
    /// than standing its members in circles that never sit down.) rc184 ([`fill_ahead`]): regions
    /// whose markers never load don't count ([`never_loads`]).
    pub fn settled_at(&self, w: &WorldIndex, p: Vec3) -> bool {
        let ahead = fill_ahead();
        w.regions.iter().enumerate().all(|(i, r)| match (r.bounds, &r.detail) {
            (Some(b), Some(_)) => aabb_dist(p, b) > 1.0 || self.loaded.contains(&i) || (ahead && (never_loads(r) || self.dead.contains(&i))),
            _ => true,
        })
    }

    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    pub fn count(&self, kind: &str) -> usize {
        self.all.iter().filter(|s| s.kind == kind).count()
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    fn st(id: &str, class: &str, pos: Vec3, slots: u32) -> Station {
        Station { id: id.into(), class: class.into(), kind: "station".into(), pos, yaw: 0.0, task: NpcTask::Idle, slots }
    }

    /// rc183: each place is held by one body; a station stacked on another one's spot (HL's twin
    /// `GroundEat1P` markers) or a circle slot reaching into the next station's place is refused while
    /// that place is held, and free again once it is released; places 0.6 m apart (a bench) are fine.
    #[test]
    fn places_are_exclusive() {
        if !places_exclusive() {
            return;
        }
        let mut s = Stations::default();
        let a = s.push_for_test(st("a", "BP_StationGroundEat1P_C", Vec3::new(1.0, 0.0, 1.0), 1));
        let b = s.push_for_test(st("b", "BP_StationGroundEat1P_C", Vec3::new(1.05, 0.0, 1.0), 1));
        let bench = s.push_for_test(st("bench", "BP_Bench2x2PStation_C", Vec3::new(10.0, 0.0, 0.0), 2));
        assert_eq!(s.claim(&[a], Holder::Crowd(0, 0), 0), Some((a, 0)));
        assert_eq!(s.claim(&[a], Holder::Crowd(0, 1), 0), None, "the same place twice");
        assert_eq!(s.claim(&[b], Holder::Crowd(0, 1), 0), None, "a stacked station on a held spot");
        assert_eq!(s.claim(&[a, b], Holder::Named(3), 7), None);
        s.release((a, 0));
        assert_eq!(s.claim(&[b], Holder::Crowd(0, 1), 0), Some((b, 0)), "free once released");
        // A 2-place seat (0.6 m apart, `slot_pose`) holds two.
        assert!(s.claim(&[bench], Holder::Crowd(1, 0), 0).is_some() && s.claim(&[bench], Holder::Crowd(1, 1), 0).is_some());
        assert_eq!(s.held_count(), 3);
    }

    /// Crowd members never take standing places closer than a body width: a circle of eight (0.57 m
    /// between neighbours) fills every other slot, a spot 0.5 m from a held one is refused; a named
    /// character keeps the old clearance, and seats side by side still fill.
    #[test]
    fn crowd_standing_places_keep_a_body_width() {
        if !places_exclusive() {
            return;
        }
        let mut s = Stations::default();
        let circle = s.push_for_test(st("c", "BP_StationTalk8P_C", Vec3::ZERO, 8));
        let filled: Vec<_> = (0..8u16).filter_map(|i| s.claim(&[circle], Holder::Crowd(0, i), 0)).collect();
        assert_eq!(filled.len(), 4, "{filled:?}");
        for (k, a) in filled.iter().enumerate() {
            for b in &filled[k + 1..] {
                assert!(s.slot_pose(a.0, a.1).0.distance(s.slot_pose(b.0, b.1).0) >= STANDING_CLEARANCE);
            }
        }
        let a = s.push_for_test(st("a", "BP_StationLean1P_C", Vec3::new(20.0, 0.0, 0.0), 1));
        let b = s.push_for_test(st("b", "BP_StationLean1P_C", Vec3::new(20.5, 0.0, 0.0), 1));
        assert!(s.claim(&[a], Holder::Crowd(1, 0), 0).is_some());
        assert_eq!(s.claim(&[b], Holder::Crowd(1, 1), 0), None, "0.5 m from a held standing place");
        assert_eq!(s.claim(&[b], Holder::Named(4), 0), Some((b, 0)), "named: the old clearance");
        let mut bench = st("bench", "BP_Bench3PStation_C", Vec3::new(40.0, 0.0, 0.0), 3);
        bench.task = NpcTask::Sit;
        let bench = s.push_for_test(bench);
        assert_eq!((0..3u16).filter_map(|i| s.claim(&[bench], Holder::Crowd(2, i), 0)).count(), 3, "seats side by side");
    }

    /// rc183: a rail pair stands side by side at the rail facing its way, a free-standing pair faces
    /// each other across its point.
    #[test]
    fn rail_places_stand_abreast() {
        let mut s = Stations::default();
        let rail = s.push_for_test(st("r", "BP_StationRailing2pNoProp_C", Vec3::ZERO, 2));
        let stand = s.push_for_test(st("s", "BP_Stand2PStation_C", Vec3::new(10.0, 0.0, 0.0), 2));
        let (a, ya) = s.slot_pose(rail, 0);
        let (b, yb) = s.slot_pose(rail, 1);
        if crate::seats::hl_station_actions() {
            assert!(a.z.abs() < 1e-4 && b.z.abs() < 1e-4, "both on the rail's line: {a} {b}");
            assert!((ya - 0.0).abs() < 1e-4 && (yb - 0.0).abs() < 1e-4, "both facing the rail's way");
        }
        let (c, _) = s.slot_pose(stand, 0);
        let (d, _) = s.slot_pose(stand, 1);
        assert!((c.z - d.z).abs() > 1.0, "a free-standing pair faces each other across the point");
    }

    /// `load_stations` initialises without a query access conflict (a B0001 panics every server start).
    #[test]
    fn load_stations_has_no_access_conflict() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(load_stations);
        schedule.initialize(&mut world).expect("load_stations initialises");
    }
}

pub struct StationsPlugin;

impl Plugin for StationsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Stations>().add_systems(Update, load_stations);
    }
}

/// The tier was written by an exporter that writes `markers` (its tier_report's
/// `objects_version` ≥ 9). A pre-exported (hlconv) cache world has no report: never current.
fn markers_current(dir: &std::path::Path) -> bool {
    std::fs::read(dir.join("tier_report.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("objects_version").and_then(Value::as_u64))
        .is_some_and(|v| v >= 9)
}

/// The `markers` of one tier dir's objects.json.
pub fn read_markers(dir: &std::path::Path) -> Vec<Station> {
    // Parsed once, off the main thread, shared by every module (`crate::objcache`).
    let Some(v) = crate::objcache::get(dir) else { return vec![] };
    v.get("markers").and_then(Value::as_array).into_iter().flatten().filter_map(marker_station).collect()
}

/// One `markers` entry of an objects.json as a station.
pub fn marker_station(m: &Value) -> Option<Station> {
    let t = m.get("t")?.as_array()?;
    let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
    let pos = Vec3::new(f(0)?, f(1)?, f(2)?);
    let q = Quat::from_xyzw(f(3)?, f(4)?, f(5)?, f(6)?).normalize();
    let class = m.get("class")?.as_str()?.to_owned();
    let slots = m.get("slots").and_then(Value::as_u64).unwrap_or(1).clamp(1, 8) as u32;
    // Seat validation (`crate::seats`): an HL ground-sit place is a standing one.
    let task = crate::seats::station_task(&class, slots, crate::seats::validate_on());
    // rc184: where HL's character is (feet, facing), not the actor's +X at its root
    // (`shared::ambient::station_pose`).
    let (pos, fwd) = shared::ambient::station_pose(&class, pos, q, task.seated());
    Some(Station {
        id: m.get("id")?.as_str()?.to_owned(),
        task,
        kind: m.get("kind").and_then(Value::as_str).unwrap_or("station").to_owned(),
        slots,
        yaw: f32::atan2(-fwd.x, -fwd.z),
        pos,
        class,
    })
}

/// Marker files being read off the main schedule: (region, its list when done).
type Reading = Vec<(usize, std::sync::mpsc::Receiver<Vec<Station>>)>;

/// Regions read at once (each on its own short-lived thread).
const READERS: usize = 4;

/// Loads the markers of the regions near players, nearest first. The files are read off the main
/// schedule, up to [`READERS`] at a time: one region a second on the main thread (a big tier's
/// markers take ~0.5 s) left a crowd waiting for its place's stations up to a minute after a
/// player arrived on a freshly started server, and it then appeared next to them (owner report,
/// 1.0.9: NPCs appearing as areas load).
pub(crate) fn load_stations(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut reading: Local<Reading>,
    settings: Res<ServerSettings>,
    mut st: ResMut<Stations>,
    chars: Query<(&Position, Has<crate::ServerPlayer>, Option<&shared::net::PlayerWorld>), With<Character>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.1;
    let Some(w) = &settings.world else { return };
    reading.retain(|(i, rx)| match rx.try_recv() {
        Ok(list) => {
            apply(&mut st, w, *i, list);
            false
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => true,
        // The reader died: look again later.
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            st.retry.insert(*i, now + RETRY_S);
            false
        }
    });
    if reading.len() >= READERS {
        return;
    }
    // rc156: a body in a dungeon is in its own frame (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = chars.iter().filter(|(.., w)| crate::dungeons::overland_eye(*w)).map(|(p, ..)| p.0).collect();
    let players: Vec<Vec3> = chars.iter().filter(|(_, pl, w)| *pl && crate::dungeons::overland_eye(*w)).map(|(p, ..)| p.0).collect();
    let busy: Vec<usize> = reading.iter().map(|(i, _)| *i).collect();
    for i in pick(&mut st, w, &players, &eyes, now, &busy, READERS - reading.len()) {
        let Some(dir) = w.regions[i].detail.clone() else { continue };
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new().name("stations".into()).spawn(move || drop(tx.send(read_markers(&dir)))).is_ok() {
            reading.push((i, rx));
        }
    }
}

/// Loads the markers of every region within [`LOAD_RADIUS`] of `eyes` whose tier is on disk,
/// nearest a player first (`players`; living-npcs: with NPC bodies all over the castle, the index
/// order left the Great Hall's 192 bench places unloaded for minutes after a player arrived, and its
/// seat fillers stood in circles instead of eating).
///
/// Incremental: at most one region is loaded per call (a big tier's markers took ~0.5 s and several arriving together
/// stalled the server), and a region that is not ready is not probed again for [`RETRY_S`] (the probe read and parsed
/// `tier_report.json` every second for every pending region). The server reads them off the main
/// schedule instead ([`load_stations`]).
pub fn load_near(st: &mut Stations, w: &WorldIndex, players: &[Vec3], eyes: &[Vec3], now: f32) {
    for i in pick(st, w, players, eyes, now, &[], 1) {
        let list = w.regions[i].detail.as_deref().map(read_markers).unwrap_or_default();
        apply(st, w, i, list);
    }
}

/// Region `i`'s markers, read: into the index.
fn apply(st: &mut Stations, w: &WorldIndex, i: usize, list: Vec<Station>) {
    if st.loaded.contains(&i) {
        return;
    }
    if !list.is_empty() {
        let kinds = |k: &str| list.iter().filter(|s| s.kind == k).count();
        info!("stations: {} in {} ({} stations, {} ghost spawners, {} owl perches)", list.len(), w.regions[i].key, kinds("station"), kinds("ghost_spawner"), kinds("owl"));
    }
    for s in list {
        let idx = st.all.len();
        st.grid.entry(cell(s.pos)).or_default().push(idx);
        st.all.push(s);
    }
    st.loaded.insert(i);
}

/// The next (at most `n`) regions whose markers are ready to read, nearest a player first; `busy`
/// ones are being read already.
fn pick(st: &mut Stations, w: &WorldIndex, players: &[Vec3], eyes: &[Vec3], now: f32, busy: &[usize], n: usize) -> Vec<usize> {
    let mut out = vec![];
    let ahead = fill_ahead();
    let near = |b, at: &[Vec3]| at.iter().map(|e| aabb_dist(*e, b)).fold(f32::INFINITY, f32::min);
    // rc184 ([`fill_ahead`]): among equally near regions (a player inside a dozen overlapping
    // bounds: the castle wing, the overland tile, the room) the smallest first: the room's stations.
    let volume = |b: (Vec3, Vec3)| if ahead { (b.1 - b.0).max(Vec3::splat(0.01)).element_product() } else { 0.0 };
    let mut order: Vec<(f32, f32, usize)> = w
        .regions
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let b = r.bounds?;
            r.detail.as_ref()?;
            if ahead && never_loads(r) {
                return None;
            }
            (near(b, eyes) < LOAD_RADIUS).then(|| (near(b, players), volume(b), i))
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)));
    for (.., i) in order {
        let r = &w.regions[i];
        if st.loaded.contains(&i) || busy.contains(&i) || st.retry.get(&i).is_some_and(|t| now < *t) {
            continue;
        }
        let Some(dir) = &r.detail else { continue };
        if out.len() >= n {
            break;
        }
        let on_disk = dir.join("level.json").is_file();
        // rc184: no tier on disk and the collision loader does not stream it: nothing will ever
        // materialise it, so a crowd there need not wait for it (`settled_at`).
        if !on_disk && !r.server_streams() {
            st.dead.insert(i);
        } else {
            st.dead.remove(&i);
        }
        if !on_disk || !markers_current(dir) || !crate::objcache::ready(dir) {
            // Not materialised yet, or by an exporter older than the markers (objects format 9):
            // the collision loader re-materialises it; look again later.
            st.retry.insert(i, now + RETRY_S);
            continue;
        }
        out.push(i);
    }
    out
}
