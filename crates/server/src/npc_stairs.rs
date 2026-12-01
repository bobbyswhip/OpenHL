//! rc94: NPCs on the Grand Staircase's flying stairs (docs/design/ambient-life.md "Grand Staircase").
//!
//! Owner (rc93 live): "i see some npcs having issues where they spawn in standing on stair
//! handrails / floating on stairs that are currently rescessed, npcs should be able to walk on
//! them as well." What rc93 did with NPCs there:
//! - the seat-filler crowd (kinematic bodies, no `Character`) never built a flight, and grounded a
//!   new member with a 2.5 m down-ray: the first thing under its spot, a flight a player happened
//!   to have built, or a balustrade's top rail. When the flight came apart the member stood in air;
//! - named NPCs built flights through HL's whole trigger (it covers the landings), and their route
//!   searches sampled the flights as they happened to be at the time (and cached that), so a route
//!   could cross an apart flight (into the air) or miss a built one.
//!
//! HL (`BP_FlyingStairManager`, scratch\rc92\stairs): `AddToStairs` turns a flight on for any actor
//! entering its trigger and `RemoveFromStairs` turns it off only once no `Pawn` overlaps it: its
//! NPCs are pawns, so they build and hold flights like the player. Now:
//! - [`FlightGround`]: every loaded flight's `_COL` parts as standing ground for NPC queries
//!   whether the flight is built or not (`nav::ExtraGround`), with the live stair colliders left
//!   out of those queries ([`FlightGround::filter`]), so a route, a stroll or a spot check is the
//!   same at any phase; plus which flights stand now (built, all proxies live and settled).
//! - An NPC (not a ghost) within `npc.stair_lead_m` of a flight builds it and within
//!   `npc.stair_hold_m` holds it (`crate::ambient::drive_staircases`); a walker reaching a flight
//!   that does not stand yet waits there (`crate::population`), as a pawn in HL waits for it.
//! - [`spot_ok`]: a spawn / idle / goal point in the staircase volume must be real floor: away
//!   from every flight, a patch of floor all round (a rail's top is not), the body clear of
//!   geometry, and the region's managers read. [`nearest_ok`] finds the closest one that is.
//! - [`audit`] (`OPENHL_NPC_STAIR_AUDIT=<csv>`): every NPC in the volume classified once a second.
//!
//! `OPENHL_NPC_STAIRS=0`: rc93 (named NPCs build by HL's trigger, the crowd never; no checks).

use std::{
    collections::{HashMap, HashSet},
    io::Write as _,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use avian3d::prelude::*;
use bevy::prelude::*;
use shared::{
    Character, Seated,
    ambient::NpcKind,
    movement::FLOAT_HEIGHT,
    net::{NetLoco, Npc},
    stairs::{StairColliders, StairDefs},
    worldcol::aabb_dist,
};

use crate::{
    ServerSettings,
    ambient::Staircases,
    nav::{self, ExtraGround},
    npc_tuning as tuning,
};

/// `OPENHL_NPC_STAIRS=0`: NPCs and the flying stairs as in rc93.
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_NPC_STAIRS").map_or(true, |v| v != "0"))
}

/// Points within this (m) of a manager's trigger cylinder are in the staircase volume.
const VOLUME_GROW: f32 = 4.0;
/// Steepest flight surface counted as ground (|normal.y|; `nav`'s walk limit).
const MIN_NORMAL_Y: f32 = 0.64;
/// Floor-patch check: probes this far out from a spot, six round it; a spot with this many or more
/// missing the spot's floor height is a ledge or a rail's top (a rail ~0.25 m wide keeps two).
const PATCH_R: f32 = 0.3;
const PATCH_MISSES: usize = 4;
const PATCH_DY: f32 = 0.25;

/// Microseconds spent in NPC stair work (the build test, refreshes), for [`audit`]'s cost line.
pub static COST_US: AtomicU64 = AtomicU64::new(0);
/// Crowd strolls that took a searched path (`crate::population::stroll_crowd`), for [`audit`].
pub static STROLL_PATHS: AtomicU64 = AtomicU64::new(0);

struct Flight {
    id: String,
    trigger: Vec3,
    radius: f32,
    half_h: f32,
    min: Vec3,
    max: Vec3,
    parts: std::ops::Range<usize>,
    standable: bool,
}

/// Every loaded flight's walkable parts as NPC standing ground, and which flights stand now.
#[derive(Resource, Default)]
pub struct FlightGround {
    flights: Vec<Flight>,
    parts: Arc<Vec<ExtraGround>>,
    by_id: HashMap<String, usize>,
    /// The stair colliders live now: left out of NPC spatial queries ([`FlightGround::filter`]).
    pub live: Vec<Entity>,
    /// Grand Staircase regions whose managers are not read yet (`Staircases::unread_regions`).
    pending: Vec<(Vec3, Vec3)>,
    defs_seen: usize,
}

impl FlightGround {
    pub fn from_defs(defs: &StairDefs) -> Self {
        let mut flights = vec![];
        let mut parts = vec![];
        let mut by_id = HashMap::new();
        for d in defs.iter() {
            let start = parts.len();
            let (mut min, mut max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            for (_, c, tf) in &d.colliders {
                let e = ExtraGround::new(c.clone(), tf.translation, tf.rotation);
                min = min.min(e.min);
                max = max.max(e.max);
                parts.push(e);
            }
            if parts.len() == start {
                continue;
            }
            by_id.insert(d.id.clone(), flights.len());
            flights.push(Flight { id: d.id.clone(), trigger: d.trigger, radius: d.radius, half_h: d.half_h, min, max, parts: start..parts.len(), standable: false });
        }
        Self { flights, parts: Arc::new(parts), by_id, live: vec![], pending: vec![], defs_seen: defs.iter().count() }
    }

    /// The parts, for `nav::NavCache::set_extra` (the same `Arc` until the flights change).
    pub fn extra(&self) -> Arc<Vec<ExtraGround>> {
        self.parts.clone()
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    pub fn standable(&self, fi: usize) -> bool {
        self.flights.get(fi).is_some_and(|f| f.standable)
    }

    /// Test hook: whether flight `id` stands now.
    #[cfg(test)]
    pub fn set_standable(&mut self, id: &str, on: bool) {
        if let Some(&i) = self.by_id.get(id) {
            self.flights[i].standable = on;
        }
    }

    /// Test hook: a Grand Staircase region not read yet.
    #[cfg(test)]
    pub fn set_pending(&mut self, pending: Vec<(Vec3, Vec3)>) {
        self.pending = pending;
    }

    /// In the staircase volume: near a manager's trigger, or in a staircase region not read yet.
    pub fn in_volume(&self, p: Vec3) -> bool {
        self.flights.iter().any(|f| (p.y - f.trigger.y).abs() < f.half_h + VOLUME_GROW && p.with_y(0.0).distance(f.trigger.with_y(0.0)) < f.radius + VOLUME_GROW)
            || !self.ready(p)
    }

    /// The managers of the staircase region at `p` (if any) have been read.
    pub fn ready(&self, p: Vec3) -> bool {
        !self.pending.iter().any(|b| aabb_dist(p, *b) < 1.0)
    }

    /// Distance from `feet` to flight `fi`'s parts, when within `max`.
    pub fn flight_distance(&self, fi: usize, feet: Vec3, max: f32) -> Option<f32> {
        let f = self.flights.get(fi)?;
        if aabb_dist(feet, (f.min, f.max)) > max {
            return None;
        }
        self.parts[f.parts.clone()]
            .iter()
            .filter(|e| aabb_dist(feet, (e.min, e.max)) <= max)
            .map(|e| e.collider.distance_to_point(e.pos, e.rot, feet, false))
            .filter(|d| *d <= max)
            .min_by(f32::total_cmp)
    }

    /// The nearest flight within `max` of `feet`.
    pub fn nearest_flight(&self, feet: Vec3, max: f32) -> Option<(usize, f32)> {
        (0..self.flights.len()).filter_map(|i| self.flight_distance(i, feet, max).map(|d| (i, d))).min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// The topmost walkable flight surface under `p` from `up` above it to `down` below: (y, flight).
    pub fn flight_ground(&self, p: Vec3, up: f32, down: f32) -> Option<(f32, usize)> {
        let from = p + Vec3::Y * up;
        let mut best: Option<(f32, usize)> = None;
        for (fi, f) in self.flights.iter().enumerate() {
            if aabb_dist(p, (f.min, f.max)) > up.max(down) {
                continue;
            }
            for e in &self.parts[f.parts.clone()] {
                if let Some((d, ny)) = e.down_hit(from, up + down)
                    && ny >= MIN_NORMAL_Y
                    && best.is_none_or(|b| d < b.0)
                {
                    best = Some((d, fi));
                }
            }
        }
        best.map(|(d, fi)| (from.y - d, fi))
    }

    /// The flight a walker at `feet` would step onto at `ahead` (its surface within a step of the
    /// walker's level) when it does not stand yet: wait there for it.
    pub fn blocking(&self, feet: Vec3, ahead: Vec3) -> Option<usize> {
        self.flight_ground(ahead.with_y(feet.y), 0.6, 0.9).map(|(_, fi)| fi).filter(|&fi| !self.standable(fi))
    }

    /// A query filter for NPC ground checks: `exclude` and the live stair colliders left out (the
    /// flights count through [`FlightGround::flight_ground`] / `nav::ExtraGround` instead).
    pub fn filter(&self, exclude: impl IntoIterator<Item = Entity>) -> SpatialQueryFilter {
        SpatialQueryFilter::from_excluded_entities(exclude.into_iter().chain(self.live.iter().copied()))
    }
}

/// Ground for an NPC near `p` within `window` up or down, the flights counted at any phase:
/// (feet, the flight it is on if the flight's surface is the top one).
pub fn walk_ground(spatial: &SpatialQuery, filter: &SpatialQueryFilter, fg: &FlightGround, p: Vec3, window: f32) -> Option<(Vec3, Option<usize>)> {
    let world = nav::snap_to_ground(spatial, filter, p, window);
    let flight = fg.flight_ground(p, window, window);
    match (world, flight) {
        (Some(w), Some((y, fi))) if y > w.y + 0.01 => Some((p.with_y(y), Some(fi))),
        (Some(w), _) => Some((w, None)),
        (None, Some((y, fi))) => Some((p.with_y(y), Some(fi))),
        (None, None) => None,
    }
}

/// How many of the six probes round `feet` miss its floor (none, or more than a step off).
fn patch_misses(spatial: &SpatialQuery, filter: &SpatialQueryFilter, feet: Vec3) -> usize {
    (0..6)
        .filter(|k| {
            let a = *k as f32 * std::f32::consts::TAU / 6.0;
            let from = feet + Vec3::new(a.cos() * PATCH_R, 0.4, a.sin() * PATCH_R);
            !spatial.cast_ray(from, Dir3::NEG_Y, 0.8, true, filter).is_some_and(|h| h.distance > 1e-4 && (from.y - h.distance - feet.y).abs() <= PATCH_DY)
        })
        .count()
}

/// Whether an NPC may be put down / stand idle at `feet` (on the ground already). Outside the
/// staircase volume: always (unchanged). Inside: the region's managers are read, no flight within
/// `npc.stair_lead_m + 0.3` (it neither stands on one, nor where one builds, nor holds one built
/// by standing beside it), real floor under it and all round it (not a rail's top or a ledge),
/// and the body clear of geometry.
pub fn spot_ok(spatial: &SpatialQuery, filter: &SpatialQueryFilter, fg: &FlightGround, feet: Vec3) -> bool {
    if !enabled() || !fg.in_volume(feet) {
        return true;
    }
    if !fg.ready(feet) || fg.nearest_flight(feet, tuning::STAIR_LEAD_M.get() + 0.3).is_some() {
        return false;
    }
    let from = feet + Vec3::Y * 0.4;
    if !spatial.cast_ray(from, Dir3::NEG_Y, 0.8, true, filter).is_some_and(|h| h.distance > 1e-4 && (from.y - h.distance - feet.y).abs() <= PATCH_DY) {
        return false;
    }
    if patch_misses(spatial, filter, feet) >= PATCH_MISSES {
        return false;
    }
    spatial.shape_intersections(&Collider::capsule(0.2, 0.7), feet + Vec3::Y * 1.0, Quat::IDENTITY, filter).is_empty()
}

/// `p` itself when [`spot_ok`], else the nearest grounded point within `reach` (rings of 8 at
/// 0.75 m steps, within 1.25 m of `p`'s height: off a rail's top onto the floor beside it, not onto
/// another storey) that is; `None` when there is none.
pub fn nearest_ok(spatial: &SpatialQuery, filter: &SpatialQueryFilter, fg: &FlightGround, p: Vec3, reach: f32) -> Option<Vec3> {
    if spot_ok(spatial, filter, fg, p) {
        return Some(p);
    }
    let mut r = 0.75;
    while r <= reach + 1e-3 {
        for k in 0..8 {
            let a = k as f32 * std::f32::consts::TAU / 8.0;
            let q = p + Vec3::new(a.cos(), 0.0, a.sin()) * r;
            if let Some(g) = nav::snap_to_ground(spatial, filter, q, 1.0)
                && (g.y - p.y).abs() < 1.25
                && spot_ok(spatial, filter, fg, g)
            {
                return Some(g);
            }
        }
        r += 0.75;
    }
    None
}

/// Keeps [`FlightGround`] in step with the loaded managers and their phases (after
/// `crate::ambient::note_solid`).
pub fn refresh_flight_ground(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Option<Res<ServerSettings>>,
    defs: Res<StairDefs>,
    stairs: Res<Staircases>,
    cols: Res<StairColliders>,
    mut fg: ResMut<FlightGround>,
) {
    let t0 = std::time::Instant::now();
    let n = defs.iter().count();
    if n != fg.defs_seen {
        let pending = std::mem::take(&mut fg.pending);
        *fg = FlightGround::from_defs(&defs);
        fg.pending = pending;
        info!("npc stairs: {} flights, {} walkable parts as NPC ground", fg.flights.len(), fg.parts.len());
    }
    let fg = &mut *fg;
    for f in &mut fg.flights {
        f.standable = stairs.standable(&f.id);
    }
    fg.live.clear();
    fg.live.extend(cols.live.values().flatten().map(|(_, e)| *e));
    let now = time.elapsed_secs();
    if now >= *next {
        *next = now + 1.0;
        fg.pending = settings.as_ref().and_then(|s| s.world.as_deref()).map(|w| stairs.unread_regions(w)).unwrap_or_default();
    }
    COST_US.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Feet of the NPCs that build / hold flights (everyone but ghosts: they float through).
pub fn npc_stair_feet<'a>(npcs: impl Iterator<Item = (&'a Position, &'a Npc)>) -> Vec<Vec3> {
    npcs.filter(|(_, n)| n.kind != NpcKind::Ghost).map(|(p, _)| p.0 - Vec3::Y * FLOAT_HEIGHT).collect()
}

/// Where an NPC's feet are, for [`audit`]: (class, detail).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Footing {
    Floor,
    BuiltFlight,
    ApartFlight,
    Handrail,
    Airborne,
    Embedded,
    Seated,
}

impl Footing {
    pub fn label(self) -> &'static str {
        match self {
            Footing::Floor => "on-floor",
            Footing::BuiltFlight => "on-built-flight",
            Footing::ApartFlight => "on-apart-flight",
            Footing::Handrail => "on-handrail",
            Footing::Airborne => "airborne",
            Footing::Embedded => "embedded",
            Footing::Seated => "seated",
        }
    }
}

/// Classifies `feet` against the server's real collision (`filter` keeps the live stair colliders
/// in; `live` are those colliders) and the flights' parts.
pub fn classify(spatial: &SpatialQuery, filter: &SpatialQueryFilter, fg: &FlightGround, live: &HashSet<Entity>, feet: Vec3) -> Footing {
    if !spatial.shape_intersections(&Collider::capsule(0.2, 0.7), feet + Vec3::Y * 1.0, Quat::IDENTITY, filter).is_empty() {
        return Footing::Embedded;
    }
    let from = feet + Vec3::Y * 0.5;
    match spatial.cast_ray(from, Dir3::NEG_Y, 0.85, true, filter) {
        Some(h) if h.distance <= 1e-4 => Footing::Embedded,
        Some(h) if live.contains(&h.entity) => Footing::BuiltFlight,
        Some(h) => {
            if patch_misses(spatial, filter, from - Vec3::Y * h.distance) >= PATCH_MISSES {
                Footing::Handrail
            } else {
                Footing::Floor
            }
        }
        None if fg.flight_ground(feet, 0.35, 0.35).is_some() => Footing::ApartFlight,
        None => Footing::Airborne,
    }
}

/// `OPENHL_NPC_STAIR_AUDIT=<csv path>`: once a second every NPC in the staircase volume is
/// classified ([`classify`]) and appended to the csv (`t_s,game,name,kind,x,y,z,class,flight`);
/// every 60 s a summary line goes to the log (counts per class, flights standing, the NPC stair
/// work's cost).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn audit(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut file: Local<Option<std::fs::File>>,
    mut totals: Local<HashMap<Footing, u64>>,
    mut last_log: Local<f32>,
    clock: Option<Res<crate::clock::GameClock>>,
    spatial: SpatialQuery,
    fg: Res<FlightGround>,
    stairs: Res<Staircases>,
    characters: Query<Entity, With<Character>>,
    npcs: Query<(&Position, &Npc, Has<Collider>, Option<&Seated>, Option<&NetLoco>, Option<&shared::net::PlayerName>)>,
    names_q: Query<&Name>,
) {
    static PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(path) = PATH.get_or_init(|| std::env::var("OPENHL_NPC_STAIR_AUDIT").ok().filter(|p| !p.is_empty())) else { return };
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    if file.is_none() {
        match std::fs::OpenOptions::new().create(true).append(true).open(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "t_s,game,name,kind,x,y,z,class,flight");
                *file = Some(f);
            }
            Err(e) => {
                warn!("npc stairs: audit file {path}: {e}");
                return;
            }
        }
    }
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter());
    let live: HashSet<Entity> = fg.live.iter().copied().collect();
    let game = clock.map_or(0, |c| c.hhmm());
    let mut lines = String::new();
    for (pos, npc, physical, seated, net, name) in &npcs {
        // Named NPCs float `FLOAT_HEIGHT` over their ground; crowd bodies are put 5 cm higher.
        let feet = pos.0 - Vec3::Y * (FLOAT_HEIGHT + if physical { 0.0 } else { 0.05 });
        if !fg.in_volume(feet) || npc.kind == NpcKind::Ghost {
            continue;
        }
        let class = if seated.is_some_and(|s| s.0) || net.is_some_and(|n| n.seated) { Footing::Seated } else { classify(&spatial, &filter, &fg, &live, feet) };
        let mut flight = fg.nearest_flight(feet, 0.6).map_or(String::new(), |(fi, _)| fg.flights[fi].id.clone());
        if class == Footing::Embedded {
            // What the body is in (diagnostics): the first collider's name.
            let hit = spatial.shape_intersections(&Collider::capsule(0.2, 0.7), feet + Vec3::Y * 1.0, Quat::IDENTITY, &filter);
            let what = hit.first().map_or("start-inside".to_owned(), |e| names_q.get(*e).map_or(format!("{e}"), |n| n.as_str().to_owned()));
            flight = format!("{flight} [in {}]", what.replace(',', " "));
        }
        *totals.entry(class).or_default() += 1;
        let name = name.map_or(npc.character.as_str(), |n| n.0.as_str());
        lines.push_str(&format!(
            "{now:.1},{game},{},{},{:.2},{:.2},{:.2},{},{flight}\n",
            name.replace(',', " "),
            if physical { "named" } else { "crowd" },
            feet.x,
            feet.y,
            feet.z,
            class.label()
        ));
    }
    if let Some(f) = file.as_mut()
        && !lines.is_empty()
    {
        let _ = f.write_all(lines.as_bytes());
    }
    if now - *last_log >= 60.0 {
        *last_log = now;
        let mut t: Vec<_> = totals.iter().map(|(k, v)| format!("{} {v}", k.label())).collect();
        t.sort();
        let standing = (0..fg.flights.len()).filter(|&i| fg.standable(i)).count();
        info!(
            "npc stairs audit: {} | flights standing {standing}/{} | builds {} | crowd strolls by path {} | NPC stair work {:.1} ms total",
            t.join(", "),
            fg.flights.len(),
            stairs.builds,
            STROLL_PATHS.load(Ordering::Relaxed),
            COST_US.load(Ordering::Relaxed) as f32 / 1000.0
        );
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;
    use lightyear::prelude::{LocalTimeline, Replicate, RoomAllocator};
    use shared::{
        ambient::StairPhase,
        stairs::{StairCollisionPlugin, StairDef},
    };

    use super::*;

    const ID: &str = "SUB_GrandStaircaseMiddle_TECH:BP_FlyingStairManager_Test";

    /// The test flight: a 2 m wide ramp from (2, 0) up to (10, 3) along +x (20.6 deg; HL's flights
    /// are 16.7-21 deg), between a floor at y 0 and a landing at y 3 (x 10..20).
    fn ramp() -> (Collider, Transform) {
        let a = f32::atan2(3.0, 8.0);
        let centre = Vec3::new(6.0 + 0.15 * a.sin(), 1.5 - 0.15 * a.cos(), 0.0);
        (Collider::cuboid(8.0f32.hypot(3.0), 0.3, 2.0), Transform::from_translation(centre).with_rotation(Quat::from_rotation_z(a)))
    }

    fn defs() -> StairDefs {
        let (c, tf) = ramp();
        let d = StairDef { id: ID.into(), trigger: Vec3::new(6.0, 1.5, 0.0), radius: 10.0, half_h: 3.0, sections: 1, cell: None, colliders: vec![(0, c, tf)] };
        StairDefs { loaded: HashMap::from([(0, vec![d])]) }
    }

    /// The flight is NPC ground at any phase: its surface under a point, how near a body is, and
    /// whether a walker's next step is onto it while it is not standing.
    #[test]
    fn a_flight_is_npc_ground_built_or_apart() {
        let mut fg = FlightGround::from_defs(&defs());
        let fi = fg.index(ID).expect("the flight");
        let (y, f) = fg.flight_ground(Vec3::new(6.0, 1.5, 0.0), 0.6, 0.6).expect("its surface");
        assert_eq!(f, fi);
        assert!((y - 1.5).abs() < 0.05, "on the ramp's surface: {y}");
        assert!(fg.flight_ground(Vec3::new(6.0, 5.0, 0.0), 0.6, 0.9).is_none(), "nothing 3.5 m over it");
        assert!(fg.flight_ground(Vec3::new(6.0, 1.5, 3.0), 0.6, 0.9).is_none(), "nothing beside it");
        assert!(fg.nearest_flight(Vec3::new(6.0, 1.5, 0.0), 0.3).is_some());
        assert!(fg.flight_distance(fi, Vec3::new(0.5, 0.0, 0.0), 1.8).is_some(), "1.5 m short of its foot: within the lead");
        assert!(fg.flight_distance(fi, Vec3::new(-3.0, 0.0, 0.0), 2.5).is_none(), "5 m off: not");
        // A walker at the foot about to step on: wait while it does not stand.
        let (feet, ahead) = (Vec3::new(1.6, 0.0, 0.0), Vec3::new(2.2, 0.0, 0.0));
        assert_eq!(fg.blocking(feet, ahead), Some(fi));
        fg.set_standable(ID, true);
        assert_eq!(fg.blocking(feet, ahead), None, "standing: walk on");
        assert_eq!(fg.blocking(Vec3::new(-3.0, 0.0, 0.0), Vec3::new(-2.4, 0.0, 0.0)), None);
        // The staircase volume, and a region whose managers are not read yet.
        assert!(fg.in_volume(Vec3::new(-3.0, 0.0, 0.0)) && !fg.in_volume(Vec3::new(40.0, 0.0, 40.0)));
        fg.set_pending(vec![(Vec3::new(30.0, -5.0, 30.0), Vec3::new(50.0, 5.0, 50.0))]);
        assert!(!fg.ready(Vec3::new(40.0, 0.0, 40.0)) && fg.in_volume(Vec3::new(40.0, 0.0, 40.0)));
    }

    fn physics_app() -> App {
        physics_app_with(|_| {})
    }

    fn physics_app_with(plugins: impl FnOnce(&mut App)) -> App {
        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)));
        plugins(&mut app);
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app
    }

    /// Floor (y 0), landing (y 3, x 10..20), a balustrade along x -0.5 (0.2 m wide, top at y 1)
    /// and a wall block; the flight built (its collider live, as a player near it makes it).
    fn staircase(app: &mut App) -> Entity {
        for (c, at) in [
            (Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0)),
            (Collider::cuboid(10.0, 1.0, 20.0), Vec3::new(15.0, 2.5, 0.0)),
            (Collider::cuboid(0.2, 1.0, 10.0), Vec3::new(-0.5, 0.5, 0.0)),
            (Collider::cuboid(1.0, 4.0, 2.0), Vec3::new(-2.5, 2.0, -4.0)),
        ] {
            app.world_mut().spawn((RigidBody::Static, c, Transform::from_translation(at)));
        }
        let (c, tf) = ramp();
        let live = app.world_mut().spawn((RigidBody::Static, c, tf)).id();
        let mut fg = FlightGround::from_defs(&defs());
        fg.live = vec![live];
        fg.set_standable(ID, true);
        app.insert_resource(fg);
        for _ in 0..4 {
            app.update();
        }
        live
    }

    /// The owner's rc93 report: crowd members were put down on a flight a player had built (and
    /// floated when it came apart) and on balustrade tops. A spot in the staircase volume is only
    /// real floor clear of the flights, rails and walls; [`nearest_ok`] moves a bad one onto floor.
    #[test]
    fn spawn_spots_keep_off_flights_rails_and_walls() {
        if !enabled() {
            return;
        }
        let mut app = physics_app();
        staircase(&mut app);
        let r = app
            .world_mut()
            .run_system_once(|spatial: SpatialQuery, fg: Res<FlightGround>| {
                let filter = fg.filter([]);
                let ok = |p: Vec3| spot_ok(&spatial, &filter, &fg, p);
                // rc93's ground for a member over the built flight: the ramp's top (the live collider).
                let rc93 = nav::snap_to_ground(&spatial, &SpatialQueryFilter::default(), Vec3::new(6.0, 1.5, 0.0), 2.5).unwrap();
                // Now: the flight is not ground for a spot; the floor under it is too close to it.
                let under = nav::snap_to_ground(&spatial, &filter, Vec3::new(6.0, 1.5, 0.0), 2.5).unwrap();
                let moved = nearest_ok(&spatial, &filter, &fg, Vec3::new(-0.5, 1.0, 0.0), 1.5);
                let checks = [ok(under), ok(Vec3::new(-2.5, 0.0, 3.0)), ok(Vec3::new(-0.5, 1.0, 0.0)), ok(Vec3::new(-2.5, 0.0, -4.0)), ok(Vec3::new(1.0, 0.0, 1.5)), ok(Vec3::new(40.0, 0.0, 0.0))];
                (rc93, under, checks, moved)
            })
            .unwrap();
        let (rc93, under, [under_ok, floor_ok, rail_ok, wall_ok, approach_ok, far_ok], moved) = r;
        assert!((rc93.y - 1.5).abs() < 0.1, "rc93 stood it on the built flight: {rc93}");
        assert!(under.y.abs() < 0.05, "the floor under the flight: {under}");
        assert!(!under_ok, "under a flight is where it builds: refused");
        assert!(floor_ok, "open floor in the volume is fine");
        assert!(!rail_ok, "a balustrade's top is not floor");
        assert!(!wall_ok, "inside a wall is not");
        assert!(!approach_ok, "1 m from the flight's side (it would hold it built): refused");
        let moved = moved.expect("floor next to the rail");
        assert!(moved.y.abs() < 0.05 && (moved.x + 0.5).abs() > 0.3, "off the rail onto the floor: {moved}");
        assert!(far_ok, "outside the staircase: unchanged");
    }

    /// The audit's classes against real colliders: the floor, the built flight, a rail, the air
    /// over an apart flight, the plain air, and inside a wall.
    #[test]
    fn audit_classes_npc_footing() {
        let mut app = physics_app();
        let live = staircase(&mut app);
        let r = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery, fg: Res<FlightGround>| {
                let filter = SpatialQueryFilter::default();
                let built: HashSet<Entity> = HashSet::from([live]);
                let c = |p: Vec3| classify(&spatial, &filter, &fg, &built, p);
                let apart = FlightGround::from_defs(&defs());
                let c_apart = |p: Vec3| classify(&spatial, &SpatialQueryFilter::from_excluded_entities([live]), &apart, &HashSet::new(), p);
                [c(Vec3::new(-2.5, 0.0, 3.0)), c(Vec3::new(6.0, 1.5, 0.0)), c(Vec3::new(-0.5, 1.0, 3.0)), c_apart(Vec3::new(6.0, 1.5, 0.0)), c(Vec3::new(-2.5, 6.0, 3.0)), c(Vec3::new(-2.5, 0.5, -4.0))]
            })
            .unwrap();
        assert_eq!(r, [Footing::Floor, Footing::BuiltFlight, Footing::Handrail, Footing::ApartFlight, Footing::Airborne, Footing::Embedded]);
    }

    /// rc94 in a World (`drive_staircases`, the collider sync, `note_solid` and the refresh): a
    /// crowd member (an `Npc` without `Character`) walking up to a flight builds it and holds it
    /// while on it; standing on the landing inside HL's trigger but away from the flight it does
    /// not (neither does a named NPC there); a ghost on it never does; a player there does (HL's
    /// trigger, as before).
    #[test]
    fn an_npc_at_a_flight_builds_it_one_standing_by_does_not() {
        use bevy::time::TimeUpdateStrategy;
        if !enabled() || shared::ambient::stair_landed_only() {
            return;
        }
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, StairCollisionPlugin)).insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(0.5)));
        let mut rooms = RoomAllocator::default();
        app.insert_resource(crate::CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).insert_resource(LocalTimeline::default());
        app.insert_resource(defs()).init_resource::<Staircases>().init_resource::<FlightGround>();
        crate::ambient::add_stair_systems_for_tests(&mut app);
        app.add_systems(First, |mut t: ResMut<LocalTimeline>| t.apply_delta(30));
        app.add_observer(|t: On<Add, Replicate>, mut c: Commands| {
            c.entity(t.entity).remove::<Replicate>();
        });
        let built = |app: &mut App| app.world_mut().query::<&StairPhase>().iter(app.world()).next().is_some_and(|p| p.built);
        let npc = |kind: NpcKind| Npc { character: "SF:test".into(), activity: "FreeTime".into(), kind, task: default(), look: None };
        let body = |feet: Vec3| Position(feet + Vec3::Y * FLOAT_HEIGHT);
        // On the landing 5 m from the flight, inside HL's 10 m trigger: nothing builds.
        let crowd = app.world_mut().spawn((npc(NpcKind::Student), body(Vec3::new(-3.0, 0.0, 3.0)))).id();
        let named = app.world_mut().spawn((npc(NpcKind::Student), Character, body(Vec3::new(-3.0, 0.0, -3.0)))).id();
        app.world_mut().spawn((npc(NpcKind::Ghost), body(Vec3::new(4.0, 1.0, 0.0))));
        for _ in 0..3 {
            app.update();
        }
        assert!(app.world().resource::<FlightGround>().index(ID).is_some(), "the refresh read the flight");
        assert!(!built(&mut app), "people standing about the landing (and a ghost on the flight) hold no flight");
        // The crowd member walks up to its foot: it builds; on it, it stays built.
        app.world_mut().entity_mut(crowd).insert(body(Vec3::new(0.8, 0.0, 0.0)));
        app.update();
        assert!(built(&mut app), "within npc.stair_lead_m of the flight: built");
        app.world_mut().entity_mut(crowd).insert(body(Vec3::new(6.0, 1.5, 0.0)));
        for _ in 0..8 {
            app.update();
        }
        assert!(built(&mut app), "held while it is on it");
        std::thread::sleep(std::time::Duration::from_millis(200));
        app.update();
        assert!(app.world().resource::<FlightGround>().standable(0), "standing ground for walkers once settled");
        // Off it, back on the landing: apart after the linger.
        app.world_mut().entity_mut(crowd).insert(body(Vec3::new(-3.0, 0.0, 3.0)));
        for _ in 0..6 {
            app.update();
        }
        assert!(!built(&mut app), "apart once no NPC is near it");
        // A player standing where the named NPC stands: HL's trigger builds it.
        app.world_mut().entity_mut(named).remove::<Npc>();
        app.update();
        assert!(built(&mut app), "a player in the trigger builds it as before");
    }

    /// The owner's rc93 report end to end, in one World with physics and the server's stair systems
    /// (`drive_staircases`, the collider sync, `note_solid`, the refresh): a player on the landing
    /// builds the flight; a crowd member is put down at a spot over it (`population::crowd_spot`, the
    /// crowd's own placement); the player leaves and the flight comes apart. rc93's placement stood the
    /// member on the built flight, so it is left in the air over the apart one; now it stands on the
    /// floor, off the flight, before and after.
    #[test]
    fn a_student_put_down_while_a_player_holds_a_flight_is_on_the_floor_when_it_comes_apart() {
        if !enabled() || shared::ambient::stair_landed_only() {
            return;
        }
        let mut app = physics_app_with(|app| {
            app.add_plugins(StairCollisionPlugin);
        });
        let mut rooms = RoomAllocator::default();
        app.insert_resource(crate::CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).insert_resource(LocalTimeline::default());
        app.insert_resource(defs()).init_resource::<Staircases>().init_resource::<FlightGround>();
        crate::ambient::add_stair_systems_for_tests(&mut app);
        app.add_systems(First, |mut t: ResMut<LocalTimeline>| t.apply_delta(1));
        app.add_observer(|t: On<Add, Replicate>, mut c: Commands| {
            c.entity(t.entity).remove::<Replicate>();
        });
        for (c, at) in [(Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0)), (Collider::cuboid(10.0, 1.0, 20.0), Vec3::new(15.0, 2.5, 0.0))] {
            app.world_mut().spawn((RigidBody::Static, c, Transform::from_translation(at)));
        }
        let player = app.world_mut().spawn((Character, Position(Vec3::new(-3.0, FLOAT_HEIGHT, 3.0)))).id();
        let live = |app: &App| app.world().resource::<StairColliders>().live_count();
        for _ in 0..10 {
            app.update();
        }
        assert_eq!(live(&app), 1, "the player in the trigger built the flight");
        let over = Vec3::new(6.0, 1.5, 0.0);
        let (rc93, now) = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery, fg: Res<FlightGround>| {
                let all = SpatialQueryFilter::default();
                let rc93 = crate::population::crowd_spot(&spatial, &all, None, nav::snap_to_ground(&spatial, &all, over, 2.5).unwrap(), false).unwrap();
                let filter = fg.filter([]);
                let now = crate::population::crowd_spot(&spatial, &filter, Some(&fg), nav::snap_to_ground(&spatial, &filter, over, 2.5).unwrap(), false);
                (rc93, now)
            })
            .unwrap();
        assert!((rc93.y - 1.5).abs() < 0.1, "rc93 put it on the built flight: {rc93}");
        // Over the middle of a 2 m flight no floor within 1.5 m is clear of it: not put down there at
        // all (the member waits and tries again elsewhere). A spot beside the flight is taken as is.
        assert_eq!(now, None, "never put down on (or under) a flight");
        let now = app
            .world_mut()
            .run_system_once(|spatial: SpatialQuery, fg: Res<FlightGround>| {
                let filter = fg.filter([]);
                crate::population::crowd_spot(&spatial, &filter, Some(&fg), nav::snap_to_ground(&spatial, &filter, Vec3::new(6.0, 0.5, 2.5), 2.5).unwrap(), false)
            })
            .unwrap()
            .expect("floor next to the flight");
        assert!(now.y.abs() < 0.05, "on the floor: {now}");
        // The player leaves; the flight comes apart (linger, then the sections fly away).
        app.world_mut().entity_mut(player).insert(Position(Vec3::new(60.0, FLOAT_HEIGHT, 60.0)));
        let mut frames = 0;
        while live(&app) > 0 && frames < 2000 {
            app.update();
            frames += 1;
        }
        assert_eq!(live(&app), 0, "apart after {frames} frames");
        for _ in 0..3 {
            app.update();
        }
        let classes = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery, fg: Res<FlightGround>| {
                let c = |p: Vec3| classify(&spatial, &SpatialQueryFilter::default(), &fg, &HashSet::new(), p);
                (c(rc93), c(now))
            })
            .unwrap();
        assert_eq!(classes, (Footing::ApartFlight, Footing::Floor), "rc93's member floats over the apart flight; ours stands on the floor");
    }

    /// rc94 follow-up (the crowd's first pathed strolls cut through a flight's side): a flight blocks a
    /// step at any phase as it is ground at any phase. Under the apart test flight (its soffit ~1.2 m
    /// over the floor at x 6) a step across it is refused with the flights as extra shapes.
    #[test]
    fn an_apart_flight_still_blocks_a_step_through_it() {
        let mut app = physics_app();
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 40.0), Transform::from_xyz(0.0, -0.5, 0.0)));
        app.insert_resource(FlightGround::from_defs(&defs()));
        for _ in 0..3 {
            app.update();
        }
        let (plain, with, beside) = app
            .world_mut()
            .run_system_once(|spatial: SpatialQuery, fg: Res<FlightGround>| {
                let f = SpatialQueryFilter::default();
                let (a, b) = (Vec3::new(6.0, 0.0, -2.0), Vec3::new(6.0, 0.0, 2.0));
                (nav::passable_with(&spatial, &f, &[], a, b), nav::passable_with(&spatial, &f, &fg.extra(), a, b), nav::passable_with(&spatial, &f, &fg.extra(), Vec3::new(-4.0, 0.0, -2.0), Vec3::new(-4.0, 0.0, 2.0)))
            })
            .unwrap();
        assert!(plain, "nothing in the spatial queries (the flight is apart)");
        assert!(!with, "the flight's shell blocks the step");
        assert!(beside, "a step beside the flight is clear");
    }

    /// A route over an apart flight: with the flights as the search's extra ground it climbs the
    /// ramp to the landing 3 m up; without them there is no way up.
    #[test]
    fn a_route_climbs_an_apart_flight() {
        let mut app = physics_app();
        let live = staircase(&mut app);
        app.world_mut().despawn(live);
        for _ in 0..3 {
            app.update();
        }
        let (without, with) = app
            .world_mut()
            .run_system_once(|spatial: SpatialQuery, fg: Res<FlightGround>| {
                let filter = SpatialQueryFilter::default();
                let (from, to) = (Vec3::new(-2.0, 0.0, 0.5), Vec3::new(15.0, 3.0, 0.0));
                let run = |cache: &mut nav::NavCache| {
                    let mut s = nav::Search::new(from, to);
                    loop {
                        if let Some(p) = s.step(cache, &spatial, &filter, 5000) {
                            return p;
                        }
                    }
                };
                let without = run(&mut nav::NavCache::default());
                let mut cache = nav::NavCache::default();
                cache.set_extra(fg.extra());
                (without.complete, run(&mut cache))
            })
            .unwrap();
        assert!(!without, "no way up without the flight");
        assert!(with.complete, "up the flight: {:?}", with.points);
        assert!(with.points.last().is_some_and(|p| (p.y - 3.0).abs() < 0.1), "{:?}", with.points);
    }
}
