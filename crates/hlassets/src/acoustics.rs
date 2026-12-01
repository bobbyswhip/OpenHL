//! Room acoustics (rc109, moved here from the client in rc111 so the server's voice relay uses the
//! same model): how a sound gets from its source to the listener between HL's Wwise rooms and
//! portals ([`crate::export::ak_rooms`], [`crate::reverb`]). Engine-neutral: plain `glam` maths
//! (the same crate and version Bevy re-exports, so `Vec3` here is Bevy's `Vec3`).
//!
//! - same room (or both outdoors): heard directly;
//! - another room: the louder of (a) the shortest path through open portals (at most
//!   [`MAX_PORTALS`]): its length is the distance, the bend round each doorway edge is Wwise's
//!   diffraction through the obstruction curve, the sound seems to come from the first doorway;
//!   and (b) straight through the wall: the larger of the two rooms' transmission loss through the
//!   occlusion curve (HL's castle rooms: 1.0 = silent);
//! - a portal is as open as the caller says ([`Graph::set_state`]: doors, judged doorways),
//!   else HL's `InitialState` (or every portal open: [`Graph::unknown_open`], the server);
//!
//! [`Graph::hear_ue`] / [`Graph::hear`] is the whole query; the callers keep their own rates.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use glam::{DQuat, DVec3, Vec3};

use crate::export::ak_rooms::{Portal as HlPortal, Room as HlRoom};
use crate::reverb::{EnvCurve, ObsOcc};

/// Wwise low-pass value (0..100) -> a one-pole cutoff (Hz), as the client's SFX path maps it.
pub fn lpf_cutoff_hz(lpf: f32) -> f64 {
    let v = (lpf / 100.0).clamp(0.0, 1.0) as f64;
    20_000.0 * 10f64.powf(-3.0 * v)
}

/// rc111: HL's maps that make up separate world `key` (a dungeon, cave, vault), from its
/// `<rt>/worlds/<key>/index.json` (the region's map packages, by short name). `None`: not built.
pub fn separate_world_levels(rt: &std::path::Path, key: &str) -> Option<HashSet<String>> {
    let b = std::fs::read(rt.join("worlds").join(crate::export::sanitize(key)).join("index.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
    let maps: HashSet<String> = v
        .get("regions")?
        .as_array()?
        .iter()
        .filter_map(|r| r.get("detail").and_then(|d| d.as_array()))
        .flatten()
        .filter_map(|m| m.as_str())
        .map(|m| m.rsplit('/').next().unwrap_or(m).to_owned())
        .collect();
    (!maps.is_empty()).then_some(maps)
}

/// rc111: the rooms and portals of `levels` only (a separate world's own maps).
pub fn of_levels(rooms: &[HlRoom], portals: &[HlPortal], levels: &HashSet<String>) -> (Vec<HlRoom>, Vec<HlPortal>) {
    let has = |l: &str| levels.iter().any(|x| x.eq_ignore_ascii_case(l));
    (rooms.iter().filter(|r| has(&r.level)).cloned().collect(), portals.iter().filter(|p| has(&p.level)).cloned().collect())
}

/// Portals on one path (Wwise's propagation depth; two rooms away = 2).
pub const MAX_PORTALS: usize = 3;
/// Paths longer than this (m) are not searched.
pub const MAX_PATH_M: f64 = 80.0;
/// Level reported for a source no path reaches (dB).
pub const SILENT_DB: f32 = -120.0;
/// A portal less open than this is closed.
const OPEN_MIN: f32 = 0.02;
/// How far past a portal's faces its two rooms are looked up (cm).
const SIDE_PROBE_CM: f64 = 30.0;
/// A room with a half extent past this (2 km) and a priority above 0 is a mis-scaled volume of a
/// streamed level (as [`super::reverb`]).
const MAX_ROOM_HALF_CM: f64 = 200_000.0;
/// rc110: a point in no room this close to a room's box (cm) is in that room.
const EDGE_PAD_CM: f64 = 50.0;
/// A door this close to a portal's box (cm) opens and closes it (the sweep's rule).
const DOOR_PAD_CM: f64 = crate::export::ak_rooms::DOOR_PAD_CM;
/// rc110: a portal HL starts open takes a door only this close to its box (cm): a door beside a
/// wide archway (the Potions stairwell, 11 m across, next to the classroom door) is not in it.
const DOOR_PAD_OPEN_CM: f64 = 30.0;
/// rc110: the low-pass (Wwise 0..100, about 450 Hz) of the next-door leak.
pub const LEAK_LPF: f32 = 55.0;

/// How the sound reached the listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Same room, or both outdoors.
    Direct,
    /// Through this many open portals.
    Portals(u8),
    /// Through the wall (transmission).
    Wall,
    /// Nothing gets through.
    Silent,
}

/// What reaches the listener from one source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heard {
    pub route: Route,
    /// Level change on the way (diffraction / transmission / door), dB; the distance curve is the
    /// caller's, at [`Heard::dist_m`].
    pub gain_db: f32,
    /// Wwise low-pass value (0..100) added to the sound's own.
    pub lpf: f32,
    /// How far the sound travels (m): the path length.
    pub dist_m: f32,
    /// Where it seems to come from (Bevy space): the first doorway's direction at the path length.
    pub apparent: Vec3,
    /// Room slots ([`Graph::room_name`]); `None` = outdoors.
    pub listener_room: Option<u32>,
    pub source_room: Option<u32>,
}

impl Heard {
    pub fn cutoff_hz(&self) -> f64 {
        lpf_cutoff_hz(self.lpf)
    }

    pub fn silent(&self) -> bool {
        self.route == Route::Silent
    }

    /// Only the wall (or nothing) carries it.
    pub fn through_wall(&self) -> bool {
        matches!(self.route, Route::Wall | Route::Silent)
    }

    /// rc110: heard directly after all (the source is in plain view: [`SEEN_DIRECT_M`]).
    pub fn seen(self, source: Vec3, dist_m: f32) -> Heard {
        Heard { route: Route::Direct, gain_db: 0.0, lpf: 0.0, dist_m, apparent: source, ..self }
    }
}

/// rc110: a source the rooms put behind a wall but that the listener can see (no world collider
/// on the straight line, and no shut doorway on it: the client's `in_plain_view`) within this distance (m) is
/// heard directly. HL's room boxes sometimes cut through open space (the Slytherin dungeon
/// stairwell's box reaches 3 m up into the entrance hall at a higher priority, so a speaker 4 m
/// away in plain view read "silent"); if you can see them, you hear them.
pub const SEEN_DIRECT_M: f32 = 25.0;

struct PortalNode {
    c: DVec3,
    q: DQuat,
    half: DVec3,
    /// Room slots on the two sides (`rooms.len()` = outdoors): along +`axis`, along -`axis`.
    sides: [u32; 2],
    /// The local front / back axis.
    axis: DVec3,
    /// Shut at start: HL's `InitialState` is `Closed` and a door stands in it.
    closed: bool,
    /// HL starts it `Closed` (with or without a door).
    hl_closed: bool,
    /// The HL door standing in it (`<level>:<actor>`), if any.
    door: Option<String>,
    /// `<level>:<portal actor>`, for logs.
    label: String,
}

impl PortalNode {
    /// The point of the portal's box nearest to `p`.
    fn clamp(&self, p: DVec3) -> DVec3 {
        let l = self.q.inverse() * (p - self.c);
        self.c + self.q * l.clamp(-self.half, self.half)
    }

    fn near(&self, p: DVec3, pad: f64) -> bool {
        let l = (self.q.inverse() * (p - self.c)).abs();
        l.x <= self.half.x + pad && l.y <= self.half.y + pad && l.z <= self.half.z + pad
    }
}

/// HL's rooms and portals, ready for [`Graph::hear_ue`].
pub struct Graph {
    origin: [f64; 3],
    rooms: Vec<HlRoom>,
    portals: Vec<PortalNode>,
    /// Room slot -> portals on it; the last slot is outdoors.
    touching: Vec<Vec<u32>>,
    curves: ObsOcc,
    /// Per portal, how open it is (0..1): its `InitialState`, or its door's swing.
    open: Mutex<Vec<f32>>,
    /// Test overrides (`soundscape-render --portal i=v`), applied after the doors.
    forced: Mutex<HashMap<u32, f32>>,
    /// rc110: an empty doorway HL starts shut, judged against our world's collision: passable
    /// (open) or blocked (shut); absent = not judged yet (shut, as HL).
    walkable: Mutex<HashMap<u32, bool>>,
    /// rc110: room pairs one portal apart (outdoors = `rooms.len()`), for the next-door leak.
    adjacent: HashSet<(u32, u32)>,
    /// rc110: the next-door leak floor (dB, 0 = off; the client's `OPENHL_ACOUSTICS_LEAK_DB`).
    pub leak_db: f32,
    /// rc111: every portal starts open instead of at HL's `InitialState` (the server: a doorway it
    /// knows no door state for may be open on the client, so it must not silence it).
    pub unknown_open: bool,
}

fn curve(points: &[(f32, f32, u32)], scaling: u8) -> EnvCurve {
    EnvCurve { enabled: true, scaling, points: points.to_vec() }
}

/// Used only when `Init.bnk` has no `ENVS` chunk: a plain obstruction (-10 dB, LPF 50 at 100) and
/// occlusion (-30 dB, LPF 70 at 100), linear.
fn fallback_curves() -> ObsOcc {
    let off = EnvCurve::default();
    ObsOcc {
        obstruction: [curve(&[(0.0, 0.0, 4), (100.0, -0.684, 4)], 2), curve(&[(0.0, 0.0, 4), (100.0, 50.0, 4)], 0), off.clone()],
        occlusion: [curve(&[(0.0, 0.0, 4), (100.0, -0.968, 4)], 2), curve(&[(0.0, 0.0, 4), (100.0, 70.0, 4)], 0), off],
    }
}

fn dv(a: [f64; 3]) -> DVec3 {
    DVec3::new(a[0], a[1], a[2])
}

impl Graph {
    /// From the sweep: the enabled Wwise rooms, the portals whose two sides are different spaces.
    pub fn new(all_rooms: &[HlRoom], all_portals: &[HlPortal], envs: Option<&ObsOcc>, origin: [f64; 3]) -> Self {
        let rooms: Vec<HlRoom> = all_rooms.iter().filter(|r| r.room && !(r.room_priority > 0.0 && r.half_cm.iter().cloned().fold(0.0, f64::max) > MAX_ROOM_HALF_CM)).cloned().collect();
        let mut g = Graph {
            origin,
            rooms,
            portals: vec![],
            touching: vec![],
            curves: envs.cloned().unwrap_or_else(fallback_curves),
            open: Mutex::new(vec![]),
            forced: Mutex::new(HashMap::new()),
            walkable: Mutex::new(HashMap::new()),
            adjacent: Default::default(),
            leak_db: 0.0,
            unknown_open: false,
        };
        let out = g.rooms.len() as u32;
        g.touching = vec![vec![]; g.rooms.len() + 1];
        for p in all_portals {
            let (c, q, half) = (dv(p.ue), DQuat::from_xyzw(p.rot[0], p.rot[1], p.rot[2], p.rot[3]).normalize(), dv(p.half_cm));
            // Wwise: the portal's local X is its front / back axis; a box laid the other way is
            // tried along Y.
            let room = |p: DVec3| g.room_of(p).unwrap_or(out);
            let sides = [DVec3::X, DVec3::Y].into_iter().find_map(|ax| {
                let o = q * (ax * (half.dot(ax) + SIDE_PROBE_CM));
                let (a, b) = (room(c + o), room(c - o));
                (a != b).then_some(([a, b], ax))
            });
            let Some((sides, axis)) = sides else { continue };
            let i = g.portals.len() as u32;
            for s in sides {
                g.touching[s as usize].push(i);
            }
            g.adjacent.insert((sides[0].min(sides[1]), sides[0].max(sides[1])));
            let label = format!("{}:{}", p.level, p.name);
            g.portals.push(PortalNode { c, q, half, sides, axis, closed: p.closed, hl_closed: p.closed, door: p.door.clone(), label });
        }
        let open = g.portals.iter().map(|p| if p.closed { 0.0 } else { 1.0 }).collect();
        g.open = Mutex::new(open);
        g
    }

    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    pub fn portal_count(&self) -> usize {
        self.portals.len()
    }

    /// rc110: (HL shut at start, of those with a door in them).
    pub fn shut_counts(&self) -> (usize, usize) {
        (self.portals.iter().filter(|p| p.hl_closed).count(), self.portals.iter().filter(|p| p.hl_closed && p.door.is_some()).count())
    }

    /// rc110: the empty doorways HL starts shut: (portal, its centre, its front / back axis, the
    /// box's half depth along it in m), Bevy space.
    pub fn empty_doorways(&self) -> Vec<(u32, Vec3, Vec3, f32)> {
        (0..self.portals.len() as u32)
            .filter_map(|i| {
                let p = &self.portals[i as usize];
                (p.hl_closed && p.door.is_none()).then(|| {
                    let ax = p.q * p.axis;
                    (i, self.to_bevy(p.c), Vec3::new(ax.x as f32, ax.z as f32, ax.y as f32), (p.half.dot(p.axis.abs()) / 100.0) as f32)
                })
            })
            .collect()
    }

    /// rc110: empty doorway `i` is passable in our world (open) or blocked (stays shut); returns
    /// the previous judgement.
    pub fn set_walkable(&self, i: u32, passable: bool) -> Option<bool> {
        self.walkable.lock().unwrap().insert(i, passable)
    }

    /// rc110: portal `i`'s `<level>:<actor>`, its door and how open it is now, for logs.
    pub fn portal_label(&self, i: u32) -> String {
        let Some(p) = self.portals.get(i as usize) else { return format!("portal {i}?") };
        let open = self.open.lock().unwrap().get(i as usize).copied().unwrap_or(1.0);
        format!("portal {i} {} ({} at start, door {}, open {open:.2})", p.label, if p.hl_closed { "shut" } else { "open" }, p.door.as_deref().unwrap_or("none"))
    }

    fn outdoors(&self) -> u32 {
        self.rooms.len() as u32
    }

    /// rc111: the two points are in rooms one portal apart (any state), where the client's
    /// next-door leak may make a shut door or a silent wall audible.
    pub fn next_door_ue(&self, l: DVec3, s: DVec3) -> bool {
        let (a, b) = (self.listener_slot(l), self.slot(s));
        self.adjacent.contains(&(a.min(b), a.max(b)))
    }

    /// rc111: the wall between the rooms of two points passes some sound (the larger transmission
    /// loss of the two below full), whichever route [`Graph::hear_ue`] picks with the doorways as
    /// they are now: with a doorway shut the route falls back to it.
    pub fn wall_passes_ue(&self, l: DVec3, s: DVec3) -> bool {
        let occ = self.tl(self.listener_slot(l)).max(self.tl(self.slot(s))) * 100.0;
        self.curves.occlusion[0].db(occ).is_finite()
    }

    /// rc111: the room slots of two points are the same space.
    pub fn same_space_ue(&self, l: DVec3, s: DVec3) -> bool {
        self.listener_slot(l) == self.slot(s)
    }

    /// The Wwise room around UE point `p` (cm): the highest room priority, then the smallest box.
    pub fn room_of(&self, p: DVec3) -> Option<u32> {
        let mut best: Option<(usize, f32, f64)> = None;
        for (i, r) in self.rooms.iter().enumerate() {
            let reach = r.half_cm[0].max(r.half_cm[1]).max(r.half_cm[2]) * 1.8;
            if (p.x - r.ue[0]).abs() > reach || (p.y - r.ue[1]).abs() > reach || (p.z - r.ue[2]).abs() > reach || !r.contains(p.to_array()) {
                continue;
            }
            let v = r.volume();
            if best.is_none_or(|(_, bp, bv)| r.room_priority > bp || (r.room_priority == bp && v < bv)) {
                best = Some((i, r.room_priority, v));
            }
        }
        best.map(|b| b.0 as u32)
    }

    /// The room slot of source `p`. A point in no room but inside a doorway (the wall's thickness,
    /// where HL's room boxes leave a gap) belongs to the side of the portal it is on; rc110: else
    /// one within [`EDGE_PAD_CM`] of a room's box belongs to that room (an emitter HL mounts on the
    /// wall, a hair outside its room's box: the clock tower's stair creaks and rats).
    fn slot(&self, p: DVec3) -> u32 {
        let s = self.listener_slot(p);
        if s != self.outdoors() {
            return s;
        }
        self.padded_room(p).unwrap_or(s)
    }

    /// rc113: the room slot of listener `p`: HL's box, or the doorway it stands in; no edge pad
    /// (that is for emitters on walls). A listener in the street 30 cm past a house's room box
    /// (Hogsmeade's GEN_E, whose upper storey overhangs the street) is outdoors, not in the house.
    fn listener_slot(&self, p: DVec3) -> u32 {
        if let Some(r) = self.room_of(p) {
            return r;
        }
        for q in &self.portals {
            if q.near(p, 0.0) {
                let local = q.q.inverse() * (p - q.c);
                return if local.dot(q.axis) >= 0.0 { q.sides[0] } else { q.sides[1] };
            }
        }
        self.outdoors()
    }

    /// rc110: the room whose box is nearest `p` within [`EDGE_PAD_CM`].
    fn padded_room(&self, p: DVec3) -> Option<u32> {
        let mut best: Option<(u32, f64)> = None;
        for (i, r) in self.rooms.iter().enumerate() {
            let reach = r.half_cm[0].max(r.half_cm[1]).max(r.half_cm[2]) + EDGE_PAD_CM;
            if (p.x - r.ue[0]).abs() > reach || (p.y - r.ue[1]).abs() > reach || (p.z - r.ue[2]).abs() > reach {
                continue;
            }
            let q = DQuat::from_xyzw(r.rot[0], r.rot[1], r.rot[2], r.rot[3]).normalize();
            let out = ((q.inverse() * (p - dv(r.ue))).abs() - dv(r.half_cm)).max(DVec3::ZERO).length();
            if out <= EDGE_PAD_CM && best.is_none_or(|b| out < b.1) {
                best = Some((i as u32, out));
            }
        }
        best.map(|b| b.0)
    }

    /// `#slot level/bus` (or `outdoors`), for logs.
    pub fn room_name(&self, slot: Option<u32>) -> String {
        match slot.and_then(|s| self.rooms.get(s as usize).map(|r| (s, r))) {
            Some((s, r)) => format!("#{s} {}/{}", r.level, if r.bus.is_empty() { "-" } else { r.bus.as_str() }),
            None => "outdoors".into(),
        }
    }

    fn tl(&self, slot: u32) -> f32 {
        self.rooms.get(slot as usize).map_or(0.0, |r| r.wall_occlusion.clamp(0.0, 1.0))
    }

    /// Bevy point -> UE cm.
    pub fn to_ue(&self, p: Vec3) -> DVec3 {
        DVec3::new(p.x as f64 * 100.0 + self.origin[0], p.z as f64 * 100.0 + self.origin[1], p.y as f64 * 100.0 + self.origin[2])
    }

    /// UE cm -> Bevy point.
    pub fn to_bevy(&self, u: DVec3) -> Vec3 {
        Vec3::new(((u.x - self.origin[0]) / 100.0) as f32, ((u.z - self.origin[2]) / 100.0) as f32, ((u.y - self.origin[1]) / 100.0) as f32)
    }

    /// Sets how open portal `i` is (0 closed .. 1 open).
    pub fn set_open(&self, i: u32, open: f32) {
        if let Some(o) = self.open.lock().unwrap().get_mut(i as usize) {
            *o = open.clamp(0.0, 1.0);
        }
    }

    /// Every portal's `InitialState` (an empty doorway judged passable: open; rc111: all open
    /// with [`Graph::unknown_open`]).
    pub fn initial_open(&self) -> Vec<f32> {
        if self.unknown_open {
            return vec![1.0; self.portals.len()];
        }
        let walk = self.walkable.lock().unwrap();
        self.portals.iter().enumerate().map(|(i, p)| if p.closed && !walk.get(&(i as u32)).copied().unwrap_or(false) { 0.0 } else { 1.0 }).collect()
    }

    /// rc111: the new state in one swap (`hear` runs on other threads): every portal at its
    /// [`Graph::initial_open`], those in `doors` as open as their door (0..1), then the test
    /// overrides. Returns the previous state.
    pub fn set_state(&self, doors: &HashMap<u32, f32>) -> Vec<f32> {
        let mut next = self.initial_open();
        for (&p, &a) in doors.iter().chain(self.forced.lock().unwrap().iter()) {
            if let Some(o) = next.get_mut(p as usize) {
                *o = a.clamp(0.0, 1.0);
            }
        }
        std::mem::replace(&mut *self.open.lock().unwrap(), next)
    }

    /// rc110: the portals HL starts shut with no door in them: (index, `<level>:<actor>`).
    pub fn empty_shut(&self) -> Vec<(u32, String)> {
        self.portals.iter().enumerate().filter(|(_, p)| p.hl_closed && p.door.is_none()).map(|(i, p)| (i as u32, p.label.clone())).collect()
    }

    /// Back to every portal's `InitialState`.
    #[cfg(test)]
    fn reset_open(&self) -> Vec<f32> {
        let init = self.initial_open();
        std::mem::replace(&mut *self.open.lock().unwrap(), init)
    }

    /// Holds portal `i` at `open` whatever its door does (evidence renders).
    pub fn force(&self, i: u32, open: f32) {
        self.forced.lock().unwrap().insert(i, open);
        self.set_open(i, open);
    }

    /// Whether portal `i` is open now (> 0.5).
    pub fn is_open(&self, i: u32) -> bool {
        self.open.lock().unwrap().get(i as usize).is_some_and(|o| *o > 0.5)
    }

    /// The portals on room slot `slot` (`None` = outdoors) and the room each leads to.
    pub fn neighbours(&self, slot: Option<u32>) -> Vec<(u32, Option<u32>)> {
        let s = slot.unwrap_or(self.outdoors());
        self.touching.get(s as usize).map_or(vec![], |v| {
            v.iter()
                .map(|&i| {
                    let p = &self.portals[i as usize];
                    let o = if p.sides[0] == s { p.sides[1] } else { p.sides[0] };
                    (i, (o != self.outdoors()).then_some(o))
                })
                .collect()
        })
    }

    /// A point to stand in room `slot` (Bevy): its box centre at ear height over the box floor.
    pub fn room_point(&self, slot: u32) -> Option<Vec3> {
        let r = self.rooms.get(slot as usize)?;
        let c = DVec3::new(r.ue[0], r.ue[1], r.ue[2] - r.half_cm[2] + 160.0);
        Some(self.to_bevy(c))
    }

    /// Portal `i`'s centre (Bevy).
    pub fn portal_point(&self, i: u32) -> Option<Vec3> {
        self.portals.get(i as usize).map(|p| self.to_bevy(p.c))
    }

    /// The portals a door at UE point `p` stands in (HL sometimes stacks two in one doorway): one
    /// HL starts shut within [`DOOR_PAD_CM`] of its box, one it starts open within
    /// [`DOOR_PAD_OPEN_CM`]. rc112: a door in a doorway HL starts shut closes only those; the
    /// open arch behind it is not its own (the Three Broomsticks' front door shut its 5 m inner
    /// arch, cutting the main room off from the rest of the inn).
    pub fn portals_at_door(&self, p: DVec3) -> Vec<u32> {
        let near: Vec<u32> = (0..self.portals.len() as u32)
            .filter(|&i| {
                let q = &self.portals[i as usize];
                q.near(p, if q.hl_closed { DOOR_PAD_CM } else { DOOR_PAD_OPEN_CM })
            })
            .collect();
        let shut: Vec<u32> = near.iter().copied().filter(|&i| self.portals[i as usize].hl_closed).collect();
        if shut.is_empty() { near } else { shut }
    }

    /// The listener at `l`, the source at `s` (UE cm).
    pub fn hear_ue(&self, l: DVec3, s: DVec3) -> Heard {
        let open = self.open.lock().unwrap().clone();
        let (ls, ss) = (self.listener_slot(l), self.slot(s));
        let to_room = |x: u32| (x != self.outdoors()).then_some(x);
        let straight = (s - l).length() / 100.0;
        let mut h = Heard { route: Route::Direct, gain_db: 0.0, lpf: 0.0, dist_m: straight as f32, apparent: self.to_bevy(s), listener_room: to_room(ls), source_room: to_room(ss) };
        if ls == ss {
            return h;
        }
        // Straight through the wall: the larger of the two rooms' transmission loss (outdoors 0).
        let occ = self.tl(ls).max(self.tl(ss)) * 100.0;
        let wall = (self.curves.occlusion[0].db(occ), self.curves.occlusion[1].lpf(occ));
        let portal = self.portal_path(l, s, ls, ss, &open);
        // The louder at the listener, the distance falloff included (inverse distance from 2 m).
        let falloff = |m: f64| -20.0 * (m.max(2.0) / 2.0).log10() as f32;
        let wall_level = wall.0 + falloff(straight);
        match portal {
            Some((len, diff, open_db, first)) if open_db + self.curves.obstruction[0].db(diff) + falloff(len) >= wall_level => {
                h.route = Route::Portals(first.1);
                h.gain_db = open_db + self.curves.obstruction[0].db(diff);
                h.lpf = self.curves.obstruction[1].lpf(diff);
                h.dist_m = len as f32;
                let dir = (first.0 - l).try_normalize().unwrap_or(DVec3::X);
                h.apparent = self.to_bevy(l + dir * len * 100.0);
            }
            _ if wall.0.is_finite() => {
                h.route = Route::Wall;
                h.gain_db = wall.0;
                h.lpf = wall.1;
            }
            _ => {
                h.route = Route::Silent;
                h.gain_db = SILENT_DB;
                h.lpf = 100.0;
            }
        }
        // rc110: the next-door leak (off by default): a room one portal away is never quieter
        // than the floor, muffled.
        if self.leak_db < 0.0 && matches!(h.route, Route::Wall | Route::Silent) && h.gain_db < self.leak_db && self.adjacent.contains(&(ls.min(ss), ls.max(ss))) {
            h.route = Route::Wall;
            h.gain_db = self.leak_db;
            h.lpf = LEAK_LPF.max(if wall.1.is_finite() { wall.1 } else { 0.0 });
        }
        h
    }

    /// The shortest open-portal path from room `ls` at `l` to room `ss` at `s`: (length m,
    /// diffraction 0..100, door openness dB, (first doorway point, portal count)).
    fn portal_path(&self, l: DVec3, s: DVec3, ls: u32, ss: u32, open: &[f32]) -> Option<(f64, f32, f32, (DVec3, u8))> {
        struct Node {
            room: u32,
            at: DVec3,
            dist: f64,
            path: Vec<u32>,
        }
        let max_cm = MAX_PATH_M * 100.0;
        let mut queue = vec![Node { room: ls, at: l, dist: 0.0, path: vec![] }];
        let mut best_seen: HashMap<(u32, u32), f64> = HashMap::new();
        let mut best: Option<(f64, Vec<u32>)> = None;
        while let Some(k) = (0..queue.len()).min_by(|&a, &b| queue[a].dist.total_cmp(&queue[b].dist)) {
            let n = queue.swap_remove(k);
            if best.as_ref().is_some_and(|b| n.dist >= b.0) {
                break;
            }
            if n.path.len() >= MAX_PORTALS {
                continue;
            }
            for &pi in &self.touching[n.room as usize] {
                if n.path.contains(&pi) || open.get(pi as usize).copied().unwrap_or(1.0) < OPEN_MIN {
                    continue;
                }
                let p = &self.portals[pi as usize];
                let next = if p.sides[0] == n.room { p.sides[1] } else { p.sides[0] };
                // Where the path crosses: the portal point nearest the line on to the source.
                let x = p.clamp(closest_on_segment(n.at, s, p.c));
                let d = n.dist + (x - n.at).length();
                if d + (s - x).length() > max_cm || best_seen.get(&(pi, next)).is_some_and(|&b| b <= d) {
                    continue;
                }
                best_seen.insert((pi, next), d);
                let mut path = n.path.clone();
                path.push(pi);
                if next == ss {
                    let total = d + (s - x).length();
                    if best.as_ref().is_none_or(|b| total < b.0) {
                        best = Some((total, path));
                    }
                } else {
                    queue.push(Node { room: next, at: x, dist: d, path });
                }
            }
        }
        let (_, path) = best?;
        // Refine the crossing points (each the portal point nearest the line between its
        // neighbours), then measure the length and the bends.
        let mut pts: Vec<DVec3> = path.iter().map(|&i| self.portals[i as usize].c).collect();
        for _ in 0..3 {
            for k in 0..pts.len() {
                let prev = if k == 0 { l } else { pts[k - 1] };
                let next = if k + 1 == pts.len() { s } else { pts[k + 1] };
                let p = &self.portals[path[k] as usize];
                pts[k] = p.clamp(closest_on_segment(prev, next, pts[k]));
            }
        }
        let mut chain = vec![l];
        chain.extend(&pts);
        chain.push(s);
        let len_cm: f64 = chain.windows(2).map(|w| (w[1] - w[0]).length()).sum();
        let mut turn_deg = 0.0;
        for w in chain.windows(3) {
            let (a, b) = ((w[1] - w[0]).try_normalize(), (w[2] - w[1]).try_normalize());
            if let (Some(a), Some(b)) = (a, b) {
                turn_deg += a.dot(b).clamp(-1.0, 1.0).acos().to_degrees();
            }
        }
        let diff = ((turn_deg / 180.0).min(1.0) * 100.0) as f32;
        let open_db: f32 = path.iter().map(|&i| 20.0 * open.get(i as usize).copied().unwrap_or(1.0).max(1e-6).log10()).sum();
        Some((len_cm / 100.0, diff, open_db, (pts[0], path.len() as u8)))
    }

    /// [`Graph::hear_ue`] in Bevy space.
    pub fn hear(&self, listener: Vec3, source: Vec3) -> Heard {
        self.hear_ue(self.to_ue(listener), self.to_ue(source))
    }

    /// rc110: the straight line from `a` to `b` (UE cm) passes through a portal that is shut now
    /// (a door leaf is not always a collider: the line of sight alone would hear through it).
    pub fn shut_between_ue(&self, a: DVec3, b: DVec3) -> bool {
        let open = self.open.lock().unwrap();
        let (lo, hi) = (a.min(b), a.max(b));
        self.portals.iter().enumerate().any(|(i, p)| {
            if open.get(i).copied().unwrap_or(1.0) >= OPEN_MIN {
                return false;
            }
            let r = p.half.max_element();
            if (p.c - lo).cmplt(-DVec3::splat(r)).any() || (p.c - hi).cmpgt(DVec3::splat(r)).any() {
                return false;
            }
            // Slab test in the portal's own frame.
            let inv = p.q.inverse();
            let (o, d) = (inv * (a - p.c), inv * (b - a));
            let (mut t0, mut t1) = (0.0f64, 1.0f64);
            for k in 0..3 {
                let (ok, dk, hk) = (o[k], d[k], p.half[k]);
                if dk.abs() < 1e-9 {
                    if ok.abs() > hk {
                        return false;
                    }
                    continue;
                }
                let (mut u, mut v) = ((-hk - ok) / dk, (hk - ok) / dk);
                if u > v {
                    std::mem::swap(&mut u, &mut v);
                }
                t0 = t0.max(u);
                t1 = t1.min(v);
                if t0 > t1 {
                    return false;
                }
            }
            true
        })
    }

    /// rc110 (test tooling, the bot's `acoustics <r>` step): what a listener at `ear` (Bevy) hears
    /// from points around it (16 directions at r/4, r/2, r), with `sees(a, b)` = no world collider
    /// between. Flags `SILENT IN VIEW` (a point in plain view that the rooms make silent or 20 dB
    /// down: a hall split by a shut portal, a room box that misses the space) and `NO ROOM
    /// INDOORS?` (outdoors under a roof), and lists the listener room's portals.
    pub fn probe(&self, ear: Vec3, r: f32, sees: impl Fn(Vec3, Vec3) -> bool) -> Vec<String> {
        let ls = self.listener_slot(self.to_ue(ear));
        let room = (ls != self.outdoors()).then_some(ls);
        let roofed = !sees(ear, ear + Vec3::Y * 30.0);
        let mut out = vec![format!(
            "listener room {}{}",
            self.room_name(room),
            if room.is_none() && roofed { " NO ROOM INDOORS? (a roof within 30 m)" } else { "" }
        )];
        let (mut n, mut in_view, mut flagged) = (0, 0, vec![]);
        for k in 0..16 {
            let a = k as f32 / 16.0 * std::f32::consts::TAU;
            let dir = Vec3::new(a.cos(), 0.0, a.sin());
            for d in [r * 0.25, r * 0.5, r] {
                let p = ear + dir * d;
                if !sees(ear, p) {
                    continue;
                }
                n += 1;
                let h = self.hear(ear, p);
                if h.route == Route::Direct {
                    in_view += 1;
                } else if h.silent() || h.gain_db < -20.0 {
                    flagged.push(format!("  SILENT IN VIEW {d:.0} m at {:.0} deg ({:.1}, {:.1}, {:.1}): {}", a.to_degrees(), p.x, p.y, p.z, describe_in(self, &h)));
                }
            }
        }
        out.push(format!("  {n} points in view: {in_view} same room, {} flagged", flagged.len()));
        out.extend(flagged.into_iter().take(12));
        for (i, other) in self.neighbours(room) {
            let at = self.portal_point(i).unwrap_or_default();
            if at.distance(ear) > 40.0 {
                continue;
            }
            out.push(format!("  {} at ({:.1}, {:.1}, {:.1}) -> {}", self.portal_label(i), at.x, at.y, at.z, self.room_name(other)));
        }
        out
    }
}

/// [`describe`] against a given graph.
pub fn describe_in(g: &Graph, h: &Heard) -> String {
    let route = match h.route {
        Route::Direct => "direct".to_string(),
        Route::Portals(n) => format!("{n} portal(s)"),
        Route::Wall => "through wall".into(),
        Route::Silent => "silent".into(),
    };
    format!(
        "listener room {}, source room {}, path {route} ({:.1} m), gain {:+.1} dB, low-pass {:.0} Hz",
        g.room_name(h.listener_room),
        g.room_name(h.source_room),
        h.dist_m,
        h.gain_db,
        if h.lpf > 0.0 { h.cutoff_hz() } else { 20_000.0 }
    )
}

/// The point of segment a-b nearest to `p`.
fn closest_on_segment(a: DVec3, b: DVec3, p: DVec3) -> DVec3 {
    let ab = b - a;
    let t = if ab.length_squared() > 1e-9 { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) } else { 0.0 };
    a + ab * t
}
#[cfg(test)]
mod tests {
    use super::*;

    fn room(c: [f64; 3], half: [f64; 3], tl: f32) -> HlRoom {
        HlRoom { bus: "IndoorHogwartsSmall".into(), level: "L".into(), ue: c, rot: [0.0, 0.0, 0.0, 1.0], half_cm: half, priority: 1.0, room: true, room_priority: 1.0, wall_occlusion: tl, send: 1.0, reverb: true }
    }

    fn portal(c: [f64; 3], half: [f64; 3], closed: bool) -> HlPortal {
        // A doorway HL starts shut has its door in it (the castle's bedrooms, the Great Hall).
        HlPortal { level: "L".into(), name: "P".into(), ue: c, rot: [0.0, 0.0, 0.0, 1.0], half_cm: half, closed, door: closed.then(|| "L:BP_Door_Template".into()) }
    }

    /// HL's own curves' shape (Init.bnk ENVS as the probe reads it): obstruction -12 dB / LPF 57
    /// at 100, occlusion silent / LPF 60, reciprocal-sine volume segments. Synthetic copies here so
    /// the test needs no install.
    fn curves() -> ObsOcc {
        let off = EnvCurve::default();
        ObsOcc {
            obstruction: [curve(&[(0.0, 0.0, 7), (100.0, -0.7488, 4)], 2), curve(&[(0.0, 0.0, 4), (100.0, 57.0, 4)], 0), off.clone()],
            occlusion: [curve(&[(0.0, 0.0, 7), (100.0, -1.0, 4)], 2), curve(&[(0.0, 0.0, 4), (100.0, 60.0, 4)], 0), off],
        }
    }

    /// A corridor A (x -1000..1000) with a classroom B north of it (y 300..1300, a door at x 0),
    /// a store room C north of B (door at x 600), and an annex D east of A with no doorway.
    /// Units: UE cm; z up. Origin 0 so Bevy = (x, z, y) / 100.
    fn castle(door_b_closed: bool) -> Graph {
        let rooms = vec![
            room([0.0, 0.0, 150.0], [1000.0, 290.0, 150.0], 1.0),     // 0 A corridor
            room([0.0, 800.0, 150.0], [1000.0, 490.0, 150.0], 1.0),   // 1 B classroom
            room([600.0, 1800.0, 150.0], [400.0, 490.0, 150.0], 1.0), // 2 C store
            room([1600.0, 0.0, 150.0], [590.0, 290.0, 150.0], 1.0),   // 3 D annex, no portal
        ];
        // Portal local X = the front/back axis: B's door faces along world Y, so turn it 90 deg.
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let turn = |mut p: HlPortal| {
            p.rot = [0.0, 0.0, s, s];
            p
        };
        let portals = vec![turn(portal([0.0, 300.0, 120.0], [20.0, 80.0, 120.0], door_b_closed)), turn(portal([600.0, 1300.0, 120.0], [20.0, 80.0, 120.0], false))];
        Graph::new(&rooms, &portals, Some(&curves()), [0.0; 3])
    }

    fn at(x: f64, y: f64) -> DVec3 {
        DVec3::new(x, y, 160.0)
    }

    #[test]
    fn portals_join_their_rooms() {
        let g = castle(false);
        assert_eq!(g.room_count(), 4);
        assert_eq!(g.portal_count(), 2);
        assert_eq!(g.room_of(at(0.0, 0.0)), Some(0));
        assert_eq!(g.room_of(at(0.0, 900.0)), Some(1));
        assert_eq!(g.room_of(at(0.0, 5000.0)), None);
    }

    #[test]
    fn same_room_is_direct() {
        let g = castle(false);
        let h = g.hear_ue(at(-500.0, 0.0), at(500.0, 0.0));
        assert_eq!(h.route, Route::Direct);
        assert_eq!((h.gain_db, h.lpf), (0.0, 0.0));
        assert!((h.dist_m - 10.0).abs() < 1e-3);
    }

    #[test]
    fn next_room_through_an_open_door_comes_from_the_doorway() {
        let g = castle(false);
        // Listener in the corridor 6 m east of the door, source in the classroom 4 m in.
        let (l, s) = (at(600.0, 0.0), at(0.0, 700.0));
        let h = g.hear_ue(l, s);
        assert_eq!(h.route, Route::Portals(1));
        assert!(h.gain_db < -0.5 && h.gain_db > -12.1, "diffraction loss {h:?}");
        assert!(h.lpf > 0.0 && h.lpf < 57.0);
        assert!(h.dist_m as f64 > (s - l).length() / 100.0, "path round the corner is longer");
        // Appears from the doorway's direction (west-north-west of the listener).
        let dir = (h.apparent - g.to_bevy(l)).normalize();
        let door = (g.to_bevy(at(0.0, 300.0)) - g.to_bevy(l)).normalize();
        assert!(dir.dot(door) > 0.95, "{dir:?} vs {door:?}");
    }

    #[test]
    fn a_straight_view_through_the_doorway_has_no_diffraction() {
        let g = castle(false);
        let h = g.hear_ue(at(0.0, -200.0), at(0.0, 1000.0));
        assert_eq!(h.route, Route::Portals(1));
        assert!(h.gain_db.abs() < 0.01 && h.lpf < 0.01, "{h:?}");
    }

    #[test]
    fn a_closed_door_leaves_only_the_wall() {
        let g = castle(true);
        let h = g.hear_ue(at(600.0, 0.0), at(0.0, 700.0));
        // HL's castle rooms: transmission loss 1 = the occlusion curve's end = silent.
        assert_eq!(h.route, Route::Silent);
        assert_eq!(h.gain_db, SILENT_DB);
        // Opening its door opens the portal again.
        g.set_open(0, 1.0);
        assert_eq!(g.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).route, Route::Portals(1));
        // Half open: the same path, 6 dB down.
        let full = g.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).gain_db;
        g.set_open(0, 0.5);
        let half = g.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).gain_db;
        assert!((full - half - 6.02).abs() < 0.05, "{full} {half}");
    }

    #[test]
    fn through_a_wall_with_no_portal() {
        // D has no doorway: HL's full transmission loss is silence...
        let g = castle(false);
        assert_eq!(g.hear_ue(at(800.0, 0.0), at(1400.0, 0.0)).route, Route::Silent);
        // ...a half-transmitting wall (HL sets 0.5 on 7 rooms) muffles it.
        let mut rooms = g.rooms.clone();
        rooms[3].wall_occlusion = 0.5;
        rooms[0].wall_occlusion = 0.5;
        let g2 = Graph::new(&rooms, &[], Some(&curves()), [0.0; 3]);
        let h = g2.hear_ue(at(800.0, 0.0), at(1400.0, 0.0));
        assert_eq!(h.route, Route::Wall);
        assert!(h.gain_db < -2.0 && h.gain_db > -4.0, "{h:?}");
        assert!((h.lpf - 30.0).abs() < 0.01);
        assert!(h.cutoff_hz() < 3_000.0);
    }

    #[test]
    fn two_rooms_away_is_quieter_than_one() {
        let g = castle(false);
        let l = at(600.0, 0.0);
        let one = g.hear_ue(l, at(-400.0, 1000.0));
        let two = g.hear_ue(l, at(300.0, 2100.0));
        assert_eq!(one.route, Route::Portals(1));
        assert_eq!(two.route, Route::Portals(2));
        let level = |h: &Heard| h.gain_db - 20.0 * (h.dist_m / 2.0).log10();
        assert!(level(&two) < level(&one) - 3.0, "{one:?} {two:?}");
        // With the first door shut, the store room is out of reach.
        let shut = castle(true);
        assert_eq!(shut.hear_ue(l, at(300.0, 2100.0)).route, Route::Silent);
    }

    #[test]
    fn outdoors_is_open_air_and_reaches_indoors_through_its_door() {
        // A hall with an exterior door on its west wall.
        let rooms = vec![room([0.0, 0.0, 150.0], [500.0, 500.0, 150.0], 1.0)];
        let portals = vec![portal([-500.0, 0.0, 120.0], [30.0, 80.0, 120.0], false)];
        let g = Graph::new(&rooms, &portals, Some(&curves()), [0.0; 3]);
        assert_eq!(g.hear_ue(at(-3000.0, 0.0), at(-1500.0, 2000.0)).route, Route::Direct, "both outdoors");
        let h = g.hear_ue(at(-1500.0, 0.0), at(200.0, 0.0));
        assert_eq!(h.route, Route::Portals(1));
        assert_eq!(h.listener_room, None);
        assert_eq!(h.source_room, Some(0));
        assert!(h.gain_db.abs() < 0.01, "straight through the door");
        // Round the corner outside the wall: diffracted.
        let side = g.hear_ue(at(-800.0, 900.0), at(200.0, 0.0));
        assert_eq!(side.route, Route::Portals(1));
        assert!(side.gain_db < -0.5, "{side:?}");
    }

    #[test]
    fn walking_through_a_doorway_changes_nothing_suddenly() {
        // Listener walks from the corridor into the classroom past the door; the source stays
        // in the classroom. Level (gain + falloff) and low-pass change by small steps only.
        let g = castle(false);
        let s = at(-500.0, 900.0);
        let mut prev: Option<(f32, f32)> = None;
        let mut y = -250.0;
        while y <= 600.0 {
            let h = g.hear_ue(at(50.0, y), s);
            let level = h.gain_db - 20.0 * (h.dist_m.max(2.0) / 2.0).log10();
            if let Some((pl, pf)) = prev {
                assert!((level - pl).abs() < 1.5, "level jump at y {y}: {pl} -> {level} ({h:?})");
                assert!((h.lpf - pf).abs() < 8.0, "low-pass jump at y {y}: {pf} -> {} ", h.lpf);
            }
            prev = Some((level, h.lpf));
            y += 10.0;
        }
    }

    #[test]
    fn a_door_opens_the_portal_it_stands_in() {
        let g = castle(true);
        assert_eq!(g.portals_at_door(DVec3::new(70.0, 300.0, 0.0)), vec![0]);
        assert!(g.portals_at_door(DVec3::new(3000.0, 300.0, 0.0)).is_empty());
    }

    #[test]
    fn a_door_beside_an_open_archway_is_not_in_it() {
        // B's door is HL-open here: a door 1 m to the side of its box does not take it over; one
        // standing in it does.
        let g = castle(false);
        assert!(g.portals_at_door(DVec3::new(200.0, 300.0, 0.0)).is_empty());
        assert_eq!(g.portals_at_door(DVec3::new(70.0, 300.0, 0.0)), vec![0]);
        // Shut at start (a door there by HL's design): the wider pad.
        assert_eq!(castle(true).portals_at_door(DVec3::new(150.0, 300.0, 0.0)), vec![0]);
    }

    #[test]
    fn a_door_opens_every_portal_stacked_in_its_doorway() {
        let rooms = vec![room([0.0, 0.0, 150.0], [500.0, 290.0, 150.0], 1.0), room([0.0, 800.0, 150.0], [500.0, 490.0, 150.0], 1.0)];
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let mut a = portal([0.0, 300.0, 120.0], [20.0, 80.0, 120.0], true);
        a.rot = [0.0, 0.0, s, s];
        let mut b = a.clone();
        b.name = "P2".into();
        b.ue[2] = 130.0;
        let g = Graph::new(&rooms, &[a, b], Some(&curves()), [0.0; 3]);
        assert_eq!(g.portal_count(), 2);
        assert_eq!(g.portals_at_door(DVec3::new(60.0, 300.0, 0.0)), vec![0, 1]);
    }

    #[test]
    fn a_door_in_a_shut_doorway_leaves_the_open_arch_behind_it() {
        // rc112 (the Three Broomsticks): the front door stands in its own shut-at-start portal;
        // a wide arch HL starts open reaches within 30 cm of the door: the door closes only its own.
        let rooms = vec![room([0.0, 0.0, 150.0], [500.0, 290.0, 150.0], 1.0), room([0.0, 800.0, 150.0], [500.0, 490.0, 150.0], 1.0)];
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let mut door = portal([0.0, 300.0, 120.0], [20.0, 80.0, 120.0], true);
        door.rot = [0.0, 0.0, s, s];
        let mut arch = portal([200.0, 300.0, 120.0], [20.0, 120.0, 120.0], false);
        arch.rot = door.rot;
        arch.name = "Arch".into();
        let g = Graph::new(&rooms, &[door, arch], Some(&curves()), [0.0; 3]);
        assert_eq!(g.portal_count(), 2);
        assert!(g.portals[1].near(DVec3::new(70.0, 300.0, 0.0), DOOR_PAD_OPEN_CM), "the arch is within the open pad");
        assert_eq!(g.portals_at_door(DVec3::new(70.0, 300.0, 0.0)), vec![0]);
        // An open arch with no shut doorway at the door still follows it (as before).
        assert_eq!(g.portals_at_door(DVec3::new(330.0, 300.0, 0.0)), vec![1]);
    }

    #[test]
    fn a_source_a_hair_outside_its_room_box_is_in_the_room() {
        // The annex D (x 1010..2190) has no doorway: from inside it, a source 30 cm past its east
        // wall box is in the room; 2 m past it is outdoors (silent through HL's walls).
        let g = castle(false);
        let l = at(1600.0, 0.0);
        assert_eq!(g.hear_ue(l, at(2220.0, 0.0)).route, Route::Direct);
        assert_eq!(g.hear_ue(l, at(2400.0, 0.0)).route, Route::Silent);
    }

    #[test]
    fn a_listener_a_hair_outside_a_room_box_is_outdoors() {
        // rc113 (Hogsmeade's GEN_E house): the edge pad is for emitters on walls. A listener 30 cm
        // past the annex D's east wall box is outdoors: it hears the street directly and not the
        // annex (no doorway, HL's walls silent); a source on that spot is still the annex's.
        let g = castle(false);
        let (edge, street, annex) = (at(2220.0, 0.0), at(2600.0, 300.0), at(1600.0, 0.0));
        let h = g.hear_ue(edge, street);
        assert_eq!((h.route, h.listener_room), (Route::Direct, None), "{h:?}");
        assert_eq!(g.hear_ue(edge, annex).route, Route::Silent);
        assert_eq!(g.hear_ue(annex, edge).route, Route::Direct, "an emitter there is in the room");
        assert!(!g.same_space_ue(edge, annex) && g.same_space_ue(annex, edge));
        // Inside the box it is the annex's, as before.
        assert_eq!(g.hear_ue(at(2180.0, 0.0), annex).route, Route::Direct);
    }

    #[test]
    fn a_doorway_shut_at_start_with_no_door_opens_once_judged_passable() {
        // HL starts the portal Closed, but nothing stands in the doorway: a player walks through.
        let mut rooms_portals = castle(true);
        assert_eq!(rooms_portals.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).route, Route::Silent);
        let rooms = rooms_portals.rooms.clone();
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let mut p = portal([0.0, 300.0, 120.0], [20.0, 80.0, 120.0], true);
        p.rot = [0.0, 0.0, s, s];
        p.door = None;
        rooms_portals = Graph::new(&rooms, &[p], Some(&curves()), [0.0; 3]);
        assert_eq!(rooms_portals.shut_counts(), (1, 0));
        // Shut (HL) until judged against the collision.
        assert_eq!(rooms_portals.empty_doorways().len(), 1);
        assert_eq!(rooms_portals.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).route, Route::Silent);
        // A sealed door / portrait blocks it: still shut.
        assert_eq!(rooms_portals.set_walkable(0, false), None);
        rooms_portals.reset_open();
        assert_eq!(rooms_portals.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).route, Route::Silent);
        // Passable: open.
        assert_eq!(rooms_portals.set_walkable(0, true), Some(false));
        rooms_portals.reset_open();
        assert_eq!(rooms_portals.hear_ue(at(600.0, 0.0), at(0.0, 700.0)).route, Route::Portals(1));
    }

    #[test]
    fn the_next_door_leak_is_off_by_default_and_muffled_when_set() {
        let mut g = castle(true);
        assert_eq!(g.leak_db, 0.0, "HL's behaviour by default");
        let (l, next, two) = (at(600.0, 0.0), at(0.0, 700.0), at(300.0, 2100.0));
        assert_eq!(g.hear_ue(l, next).route, Route::Silent);
        g.leak_db = -30.0;
        let h = g.hear_ue(l, next);
        assert_eq!(h.route, Route::Wall);
        assert_eq!(h.gain_db, -30.0);
        assert!(h.lpf >= LEAK_LPF && h.cutoff_hz() < 700.0, "{h:?}");
        // Two rooms away and a room with no doorway to ours stay silent.
        assert_eq!(g.hear_ue(l, two).route, Route::Silent);
        assert_eq!(g.hear_ue(at(800.0, 0.0), at(1400.0, 0.0)).route, Route::Silent);
        // An open door is louder than the leak and wins.
        g.set_open(0, 1.0);
        assert_eq!(g.hear_ue(l, next).route, Route::Portals(1));
    }

    #[test]
    fn a_shut_doorway_on_the_line_is_found() {
        let g = castle(true);
        // Straight through B's shut door (x 0, y 300).
        assert!(g.shut_between_ue(at(0.0, 0.0), at(0.0, 700.0)));
        // Beside it, through the wall: no portal on the line.
        assert!(!g.shut_between_ue(at(500.0, 0.0), at(500.0, 700.0)));
        // Open, nothing shut on the line.
        g.set_open(0, 1.0);
        assert!(!g.shut_between_ue(at(0.0, 0.0), at(0.0, 700.0)));
    }

    #[test]
    fn a_source_in_plain_view_is_heard_directly() {
        let g = castle(true);
        let (l, s) = (at(600.0, 0.0), at(0.0, 700.0));
        let h = g.hear_ue(l, s);
        assert!(h.through_wall());
        let seen = h.seen(g.to_bevy(s), 9.2);
        assert_eq!((seen.route, seen.gain_db, seen.lpf, seen.dist_m), (Route::Direct, 0.0, 0.0, 9.2));
        assert_eq!(seen.source_room, h.source_room);
        assert!(!g.hear_ue(at(-500.0, 0.0), at(500.0, 0.0)).through_wall());
    }

    #[test]
    fn probe_flags_silence_in_plain_view() {
        // The doorway shut, every probe ray clear (no colliders): the classroom points are flagged.
        let g = castle(true);
        let lines = g.probe(g.to_bevy(at(0.0, 0.0)), 8.0, |_, _| true);
        assert!(lines[0].contains("listener room #0"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("SILENT IN VIEW")), "{lines:?}");
        let open = castle(false);
        let lines = open.probe(open.to_bevy(at(0.0, 0.0)), 2.0, |_, _| true);
        assert!(!lines.iter().any(|l| l.contains("SILENT IN VIEW")), "{lines:?}");
    }

    #[test]
    fn bevy_and_ue_round_trip() {
        let rooms = vec![room([0.0; 3], [100.0; 3], 1.0)];
        let g = Graph::new(&rooms, &[], None, [354430.0, -443246.0, -83000.0]);
        let p = Vec3::new(12.5, -3.0, 40.25);
        assert!((g.to_bevy(g.to_ue(p)) - p).length() < 1e-3);
    }

    #[test]
    fn many_sources_stay_cheap() {
        // 30 talkers in a classroom, heard from the corridor: well under a millisecond each.
        let g = castle(false);
        let t = std::time::Instant::now();
        for i in 0..30 {
            let _ = g.hear_ue(at(600.0, 0.0), at(-800.0 + i as f64 * 50.0, 700.0 + (i % 5) as f64 * 100.0));
        }
        assert!(t.elapsed().as_millis() < 30, "{:?}", t.elapsed());
    }


    #[test]
    fn unknown_doorways_start_open_and_state_swaps_whole() {
        let mut g = castle(true);
        let (l, s) = (at(600.0, 0.0), at(0.0, 700.0));
        assert_eq!(g.hear_ue(l, s).route, Route::Silent);
        g.unknown_open = true;
        g.set_state(&HashMap::new());
        assert_eq!(g.hear_ue(l, s).route, Route::Portals(1), "the server: no door state = open");
        // A door the caller knows is shut closes it again; the next-door test sees the pair.
        g.set_state(&HashMap::from([(0, 0.0)]));
        assert_eq!(g.hear_ue(l, s).route, Route::Silent);
        assert!(g.next_door_ue(l, s));
        assert!(!g.next_door_ue(l, at(300.0, 2100.0)), "two rooms away");
        assert!(!g.next_door_ue(at(800.0, 0.0), at(1400.0, 0.0)), "no doorway between");
    }

    #[test]
    fn a_separate_world_keeps_its_own_maps() {
        let dir = std::env::temp_dir().join(format!("openhl-acoustics-{}", std::process::id()));
        let w = dir.join("worlds").join("Cav_Dungeon_03");
        std::fs::create_dir_all(&w).unwrap();
        std::fs::write(w.join("index.json"), r#"{"regions":[{"key":"dungeon","detail":["/Game/X/Cav_Dungeon_03/Cav_Dungeon_03","/Game/X/Cav_Dungeon_03/Sub_Cav_Dungeon_03_Audio"]}]}"#).unwrap();
        let levels = separate_world_levels(&dir, "Cav_Dungeon_03").unwrap();
        assert!(levels.contains("Sub_Cav_Dungeon_03_Audio"));
        assert!(separate_world_levels(&dir, "Cav_Dungeon_05").is_none());
        let mut r = room([0.0; 3], [100.0; 3], 1.0);
        r.level = "Sub_Cav_Dungeon_03_Audio".into();
        let mut other = r.clone();
        other.level = "Sub_Cav_Dungeon_05_Audio".into();
        let (rooms, portals) = of_levels(&[r, other], &[], &levels);
        assert_eq!((rooms.len(), portals.len()), (1, 0));
        let _ = std::fs::remove_file(w.join("index.json"));
    }

    /// rc113 (real data, ignored): per listener spot (`OPENHL_RC113_SPOTS` = `name,x,y,z;...`,
    /// Bevy, Overland frame), its room and every placed emitter (`OPENHL_RC113_EMITTERS` = an
    /// `ambient_audio.json`) within `OPENHL_RC113_R` m (default 60): its room and the route with
    /// HL's start states and with every doorway open. `OPENHL_RC113_RT` = rt folder (`reverb.json`).
    #[test]
    #[ignore]
    fn real_emitter_verdicts() {
        let Some(rt) = std::env::var_os("OPENHL_RC113_RT").map(std::path::PathBuf::from) else { return };
        let data = crate::reverb::load_cached(&rt.join("reverb.json")).expect("reverb.json v4");
        // A sweep that is missing or stale is made there from the install (index.json beside it places it).
        let ems = std::env::var_os("OPENHL_RC113_EMITTERS")
            .map(std::path::PathBuf::from)
            .map(|p| {
                crate::export::ambient_audio::load_cached(&p).unwrap_or_else(|| {
                    let install = crate::locate::find_install().unwrap();
                    let pr = crate::provider::Provider::for_install(&install).unwrap();
                    crate::export::ambient_audio::load_or_scan(&pr, &p).unwrap().0
                })
            })
            .unwrap_or_default();
        let r_m: f32 = std::env::var("OPENHL_RC113_R").ok().and_then(|v| v.parse().ok()).unwrap_or(60.0);
        let o = [354430.0, -443246.0, -83000.0];
        let g = Graph::new(&data.rooms, &data.portals, data.envs.as_ref(), o);
        let mut all_open = Graph::new(&data.rooms, &data.portals, data.envs.as_ref(), o);
        all_open.unknown_open = true;
        all_open.set_state(&HashMap::new());
        println!("graph: {} rooms, {} portals; {} emitters", g.room_count(), g.portal_count(), ems.len());
        let name = |s: u32| g.room_name((s != g.outdoors()).then_some(s));
        for spec in std::env::var("OPENHL_RC113_SPOTS").unwrap_or_default().split(';').filter(|s| !s.is_empty()) {
            let v: Vec<f32> = spec.split(',').skip(1).filter_map(|x| x.trim().parse().ok()).collect();
            if v.len() != 3 {
                continue;
            }
            let ear = Vec3::new(v[0], v[1], v[2]);
            let lu = g.to_ue(ear);
            let inside: Vec<String> = (0..g.rooms.len()).filter(|&i| g.rooms[i].contains(lu.to_array())).map(|i| format!("#{i} prio {}", g.rooms[i].room_priority)).collect();
            let ls = g.listener_slot(lu);
            println!("== {} at ({:.1}, {:.1}, {:.1}): {} (as a source {}; boxes {inside:?})", spec.split(',').next().unwrap_or(""), ear.x, ear.y, ear.z, name(ls), name(g.slot(lu)));
            for (i, other) in g.neighbours((ls != g.outdoors()).then_some(ls)) {
                let at = g.portal_point(i).unwrap_or_default();
                println!("   {} at ({:.1}, {:.1}, {:.1}) {:.1} m -> {}", g.portal_label(i), at.x, at.y, at.z, at.distance(ear), g.room_name(other));
            }
            let mut near: Vec<(f32, &crate::export::ambient_audio::Emitter, Vec3)> = ems
                .iter()
                .map(|e| (e, Vec3::new(((e.ue[0] - o[0]) * 0.01) as f32, ((e.ue[2] - o[2]) * 0.01) as f32, ((e.ue[1] - o[1]) * 0.01) as f32)))
                .map(|(e, p)| (p.distance(ear), e, p))
                .filter(|(d, ..)| *d < r_m)
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (d, e, p) in near {
                let h = g.hear(ear, p);
                let ho = all_open.hear(ear, p);
                let short = e.event.rsplit('/').next().unwrap_or("");
                println!(
                    "   {d:5.1} m {short} [{}] at ({:.1}, {:.1}, {:.1}) room {} | start: {} | all open: {:?} {:.1} m {:+.1} dB | shut on line {}",
                    e.level,
                    p.x,
                    p.y,
                    p.z,
                    name(g.slot(g.to_ue(p))),
                    describe_in(&g, &h).split(", path ").nth(1).unwrap_or(""),
                    ho.route,
                    ho.dist_m,
                    ho.gain_db,
                    g.shut_between_ue(lu, g.to_ue(p))
                );
            }
        }
    }

    /// rc111 (real data, ignored): `OPENHL_RC111_RT` = an rt folder holding a v3 sweep
    /// (`reverb.json` + `ak_rooms.json`; scanned there from the install when absent) and,
    /// optionally, `index.json` (placement hints) and `worlds/<key>/index.json`. Prints the graph per world.
    #[test]
    #[ignore]
    fn real_rooms_summary() {
        let Some(rt) = std::env::var_os("OPENHL_RC111_RT").map(std::path::PathBuf::from) else { return };
        let cache = rt.join("reverb.json");
        let data = match crate::reverb::load_cached(&cache) {
            Some(d) => d,
            None => {
                let install = crate::locate::find_install().unwrap();
                let p = crate::provider::Provider::for_install(&install).unwrap();
                let sfx = crate::sfx::SfxCache::open(&install).unwrap();
                crate::reverb::load_or_scan(&p, &sfx, &cache).unwrap().0
            }
        };
        let g = Graph::new(&data.rooms, &data.portals, data.envs.as_ref(), [354430.0, -443246.0, -83000.0]);
        println!("overland: {} rooms, {} portals", g.room_count(), g.portal_count());
        // rc111: named places (Bevy x, y, z, Overland frame): which room HL's data puts them in.
        for spec in std::env::var("OPENHL_RC111_PLACES").unwrap_or_default().split(';').filter(|s| !s.is_empty()) {
            let v: Vec<f32> = spec.split(',').skip(1).filter_map(|x| x.trim().parse().ok()).collect();
            if v.len() == 3 {
                let p = g.to_ue(Vec3::new(v[0], v[1], v[2]));
                let s = g.slot(p);
                println!("place {}: {}", spec.split(',').next().unwrap_or(""), g.room_name((s != g.outdoors()).then_some(s)));
            }
        }
        // rc111: the rooms one and two doorways from a point (Bevy x,y,z), with a point in each and
        // what a talker at the start point sounds like there, every doorway open.
        if let Some(v) = std::env::var("OPENHL_RC111_HOPS").ok().map(|v| v.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).collect::<Vec<f32>>()).filter(|v| v.len() == 3) {
            let mut g2 = Graph::new(&data.rooms, &data.portals, data.envs.as_ref(), [354430.0, -443246.0, -83000.0]);
            g2.unknown_open = true;
            g2.set_state(&HashMap::new());
            let start = Vec3::new(v[0], v[1], v[2]);
            let s0 = g2.slot(g2.to_ue(start));
            println!("hops from {}", g2.room_name(Some(s0)));
            for (i, r1) in g2.neighbours(Some(s0)) {
                let Some(r1) = r1 else { continue };
                let p1 = g2.room_point(r1).unwrap_or_default();
                println!("  1: via {} -> {} at {:.1},{:.1},{:.1}: {}", g2.portal_label(i), g2.room_name(Some(r1)), p1.x, p1.y, p1.z, describe_in(&g2, &g2.hear(p1, start)));
                for (j, r2) in g2.neighbours(Some(r1)) {
                    let Some(r2) = r2.filter(|r| *r != s0) else { continue };
                    let p2 = g2.room_point(r2).unwrap_or_default();
                    println!("    2: via {} -> {} at {:.1},{:.1},{:.1}: {}", g2.portal_label(j), g2.room_name(Some(r2)), p2.x, p2.y, p2.z, describe_in(&g2, &g2.hear(p2, start)));
                }
            }
        }
        for key in std::env::var("OPENHL_RC111_WORLDS").unwrap_or_default().split(',').filter(|k| !k.is_empty()) {
            match separate_world_levels(&rt, key) {
                Some(levels) => {
                    let (r, p) = of_levels(&data.rooms, &data.portals, &levels);
                    let d = Graph::new(&r, &p, data.envs.as_ref(), [0.0; 3]);
                    println!("{key}: {} maps, {} rooms ({} enabled), {} portals ({} join two spaces)", levels.len(), r.len(), d.room_count(), p.len(), d.portal_count());
                }
                None => println!("{key}: not built"),
            }
        }
    }
}
