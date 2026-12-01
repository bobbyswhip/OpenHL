//! M4a: the server owns doors (docs/design/objects-format.md `door`; the client's
//! objects module keeps the single-player rules). HL doors are overlap-opened:
//! a door opens while any character (player or NPC) is within reach and closes
//! [`CLOSE_AFTER`] after the last one left. Door leaves carry no static
//! collision in the world data; an unlocked door is always open by the time anyone
//! can touch its leaf (the leaf lies well inside [`REACH`]), so only **locked**
//! doors block: while a door is locked the server holds a static collider of its
//! leaf (the same shapes, at the same closed transform, as the client's leaf
//! collider, which joins the predicted world exactly while the replicated lock is
//! on — `client/src/objects/behave.rs`), so walking through a locked door is
//! stopped on the server and in prediction alike (docs/design/asset-gaps.md "Doors").
//!
//! Doors are read from each region's `objects.json` (the tier the collision
//! loader materialised) the first time a character comes near the region, and
//! replicated as `WorldObjectId` + `InteractState` through the region's room, so
//! only nearby clients receive them. Clients apply them to their own door objects
//! (`crates/client/src/net/doors.rs`).
//!
//! rc91 (owner: "if someone is inside a room a locked door should just open so they never get
//! stuck"): a locked door always opens for a player on its **inside**, the side nobody can reach
//! without passing it. Each side is judged by flooding the walkable floor from it (`nav::Fill`,
//! the door's own doorway walled off): a side whose floor ends within [`INSIDE_ESCAPE_M`] is an
//! enclosed room. HL's data can't say it (FrontIsExterior is left at its default on most doors,
//! the streaming / acoustic room volumes span both sides of 35 of the 51 locked doors:
//! `scratch\notes\rc91-doors-protocol.md`). However a player got there (login, respawn, rescue,
//! `/stuck`, a teleport, a door unlocked by someone else), the way out opens.
//!
//! rc92 (owner: "rooms should still be locked but if someone is inside a locked room they should
//! be able to leave easily"): an inside exit never unlocks the door. It opens like any door for
//! the player inside ([`INSIDE_EXIT`]) and stays open while they are at it on the inside or in its
//! doorway, then shuts [`CLOSE_AFTER`] later, exactly as locked as before (`NetLocked` never
//! changes, the leaf blocks again). Someone outside can only follow in during that brief cycle;
//! standing at it outside never holds it open. Outside, the Alohomora tier still applies (`locks`).
//!
//! rc92 (owner: "unlocks door for everyone nearby not on the world"): an Alohomora unlock is for
//! the picker and the players within [`UNLOCK_GROUP_M`] of the door at that moment ([`UnlockGroup`],
//! only those present then: nobody joins later). Their clients alone receive a `NetLocked(false)`
//! entity (`NetworkTarget::Only` their peers); everyone else still sees it locked and needs their
//! own pick. It opens as a member nears it (open for whoever is there, so a player right behind
//! can follow through), and ends once no member has been within `UNLOCK_GROUP_M` for
//! [`GROUP_LINGER_S`], at most [`RELOCK_SECS`] after the pick, never on a member at it.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    Character,
    locks::RELOCK_SECS,
    net::{InteractState, NetLocked, WorldObjectId},
};

use crate::{CellRooms, ServerSettings, nav};

/// This module's tunables as `doors.*` properties (docs/properties/doors.md).
pub mod tuning {
    shared::tunables! {
        prefix = "doors";
        /// rc92: a locked door opens for a player on its inside (the side nobody reaches without passing it) to pass, and shuts again, still locked, as soon as its doorway is clear; it never unlocks it. `false`: locked doors never open from the inside (rc90).
        #[prop()]
        pub static INSIDE_EXIT: bool = true;
        /// rc92: an Alohomora unlock opens the door for the picker and every player within this distance (m) of it at that moment, no one else; it lasts while any of them stays this near (then 10 s), at most `RELOCK_SECS` (300 s).
        #[prop(unit = "m", min = 0.0)]
        pub static UNLOCK_GROUP_M: f32 = 15.0;
        /// rc91: a side of a locked door is its inside when the walkable floor flooded from it ends within this distance of the door (m); floor that goes further, or into collision not loaded yet, leads on.
        #[prop(unit = "m", min = 5.0)]
        pub static INSIDE_ESCAPE_M: f32 = 40.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// Reach that opens a door (the client's `door_auto_radius` 3 m + its 0.8 m slack).
const REACH: f32 = 3.8;
/// Hysteresis (m): an open door stays open while anyone is still within `REACH + REACH_HYST`, so a
/// character standing or shuffling at the edge of the reach doesn't toggle it (RC22 handoff: one
/// authority for doors online, with hysteresis — the client mirrors, never re-opens).
const REACH_HYST: f32 = 1.0;
/// Reach (m, horizontal) that opens a door for an NPC (RC24: "doors open everywhere"). HL opens a
/// door from its `EnterTriggerBox` (a box in the doorway), not a radius: a student idling or walking
/// *past* a door 3.8 m away never touches it. Players keep [`REACH`] (the client's approach rule +
/// slack, so the server's open lands as the player arrives); NPCs open a door only when they are in
/// its doorway, and it closes [`CLOSE_AFTER`] after they have passed.
const NPC_REACH: f32 = 1.8;
const CLOSE_AFTER: f32 = 1.5;
/// Regions within this of a character have their doors loaded.
const LOAD_RADIUS: f32 = 40.0;
/// rc91: a locked door's inside is judged while a player is within this (m) of it.
const INSIDE_JUDGE_M: f32 = 12.0;
/// rc91: a verdict is judged again after this long (s): collision streams in and out.
const INSIDE_TTL_S: f32 = 60.0;
/// rc91: most walkable cells one side's flood visits before it counts as leading on.
const INSIDE_CAP: usize = 20_000;
/// rc91: flood expansions per frame, all doors together (~1-2 ms).
const INSIDE_BUDGET: usize = 2000;
/// rc91: the flood's wall in the doorway: this thick either side of the leaf plane (m) and this
/// much wider than the leaf each way, so no step slips past the leaf's edges.
const DOORWAY_SLAB: f32 = 0.45;
const DOORWAY_PAD: f32 = 0.6;
/// rc91: a player this close to the leaf plane (m) is on neither side yet.
const SIDE_MIN: f32 = 0.1;
/// rc92: a player who opened a locked door from its inside holds it open while within this (m)
/// of the leaf plane in its opening (passing through), so it never shuts on them.
const PASS_SLAB: f32 = 1.0;
/// rc92: a player counts as passing for this long (s) after they were last at the door's inside.
const PASS_KEEP_S: f32 = 10.0;

/// rc91: where a door's opening is (from its leaf at the closed pose).
#[derive(Clone, Copy, Debug)]
struct Doorway {
    /// Middle of the leaf (world).
    centre: Vec3,
    /// Horizontal unit normal of the leaf (its thin axis): `+` is the door's "front" here.
    normal: Vec3,
    /// Horizontal unit along the leaf's width.
    along: Vec3,
    /// Half the leaf's width (m).
    half_w: f32,
    /// The door's floor (its root).
    floor: f32,
}

impl Doorway {
    /// Signed distance of `p` from the leaf plane (`+`: front).
    fn side(&self, p: Vec3) -> f32 {
        (p - self.centre).with_y(0.0).dot(self.normal)
    }

    fn across(&self, p: Vec3) -> f32 {
        (p - self.centre).with_y(0.0).dot(self.along).abs()
    }

    /// The flood's wall: a step (feet `a` -> `b`) into the doorway or across its plane within the
    /// opening, on this storey.
    fn blocks(&self, a: Vec3, b: Vec3) -> bool {
        let w = self.half_w + DOORWAY_PAD;
        let storey = |p: Vec3| (p.y - self.floor).abs() < 2.5;
        if storey(b) && self.side(b).abs() < DOORWAY_SLAB && self.across(b) <= w {
            return true;
        }
        let (sa, sb) = (self.side(a), self.side(b));
        if sa * sb < 0.0 {
            let p = a + (b - a) * (sa / (sa - sb));
            return storey(p) && self.across(p) <= w;
        }
        false
    }

    /// From the leaf's sidecar (`bounds` in mesh space) at its closed world transform.
    fn of_leaf(sidecar: &std::path::Path, tf: &Transform, floor: f32) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(sidecar).ok()?).ok()?;
        let b = v.get("bounds")?;
        let arr = |k: &str| -> Option<Vec3> {
            let a = b.get(k)?.as_array()?;
            Some(Vec3::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32))
        };
        let (lo, hi) = (arr("min")?, arr("max")?);
        Self::from_bounds(lo, hi, tf, floor)
    }

    fn from_bounds(lo: Vec3, hi: Vec3, tf: &Transform, floor: f32) -> Option<Self> {
        let ext = (hi - lo) * tf.scale.abs();
        // The thin horizontal axis of the leaf is its normal; the other one its width.
        let (thin, wide, half_w) = if ext.x < ext.z { (Vec3::X, Vec3::Z, ext.z * 0.5) } else { (Vec3::Z, Vec3::X, ext.x * 0.5) };
        let normal = (tf.rotation * thin).with_y(0.0).try_normalize()?;
        let along = (tf.rotation * wide).with_y(0.0).try_normalize()?;
        Some(Self { centre: tf.transform_point((lo + hi) * 0.5), normal, along, half_w, floor })
    }
}

/// rc91: which side of a locked door is its inside (nobody reaches it without passing the door).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Inside {
    /// Not judged yet (or no doorway / floor to judge from).
    #[default]
    Unknown,
    Front,
    Back,
    /// Both sides are enclosed: whoever is at it is shut in.
    Both,
    /// Both sides lead on: the door shuts nobody in.
    Neither,
}

impl Inside {
    fn of(front: nav::FillEnd, back: nav::FillEnd) -> Self {
        use nav::FillEnd::{Enclosed, Escaped};
        match (front, back) {
            (Enclosed(_), Escaped) => Self::Front,
            (Escaped, Enclosed(_)) => Self::Back,
            (Enclosed(_), Enclosed(_)) => Self::Both,
            (Escaped, Escaped) => Self::Neither,
        }
    }

    /// A player `side` m from the leaf plane is on the inside.
    fn holds(self, side: f32) -> bool {
        match self {
            Self::Front => side > SIDE_MIN,
            Self::Back => side < -SIDE_MIN,
            Self::Both => true,
            Self::Unknown | Self::Neither => false,
        }
    }
}

/// A player's body (origin ~1.1 m above the feet) at `doorway` on its inside.
fn at_door_inside(dw: &Doorway, inside: Inside, body: Vec3) -> bool {
    body.with_y(0.0).distance(dw.centre.with_y(0.0)) < REACH && (body.y - 1.1 - dw.floor).abs() < 2.5 && inside.holds(dw.side(body))
}

/// rc92: a body in the door's opening (within [`PASS_SLAB`] of the leaf plane, this storey).
fn in_doorway(dw: &Doorway, body: Vec3) -> bool {
    (body.y - 1.1 - dw.floor).abs() < 2.5 && dw.side(body).abs() < PASS_SLAB && dw.across(body) <= dw.half_w + DOORWAY_PAD
}

/// rc91: one side's flood in progress / done.
struct Judging {
    fills: [Option<nav::Fill>; 2],
    ends: [Option<nav::FillEnd>; 2],
}

struct DoorDef {
    id: String,
    pos: Vec3,
    cell: Option<usize>,
    /// HL `PadlockComponent` that starts locked: `Some(level)` (Alohomora tier, `None` = needs a
    /// key) — `shared::locks::initial_lock`.
    lock: Option<Option<u8>>,
    /// The leaf's sidecar and closed world transform (blocks while locked).
    leaf: Option<(std::path::PathBuf, Transform)>,
    /// rc91: the opening (locked doors only).
    doorway: Option<Doorway>,
}

#[derive(Default)]
struct DoorRt {
    entity: Option<Entity>,
    open: bool,
    last_near: f32,
    /// rc92: Alohomora unlocks, each for the players at the door when it was picked.
    groups: Vec<UnlockGroup>,
    /// rc92: expired groups' `NetLocked` entities, despawned at the time given (once the relock
    /// has replicated).
    retiring: Vec<(Entity, f32)>,
    /// The locked door's leaf collider.
    blocker: Option<Entity>,
    /// rc92: players who were at the locked door's inside, and when last (they hold it open while
    /// in its doorway).
    passers: Vec<(Entity, f32)>,
    /// rc92: last time a passer or a group member held the locked door open.
    pass_last: f32,
}

/// rc92 (owner: "unlocks door for everyone nearby not on the world"): one Alohomora unlock, for
/// the players within [`UNLOCK_GROUP_M`] of the door when it was picked (the picker among them).
/// Their clients alone get a `WorldObjectId` + `NetLocked(false)` entity (replicated only to their
/// peers); everyone else still sees the door locked.
struct UnlockGroup {
    members: Vec<Entity>,
    /// The members' `NetLocked` entity.
    entity: Option<Entity>,
    since: f32,
    /// Last time a member was within [`UNLOCK_GROUP_M`] of the door.
    last_near: f32,
}

/// rc92: a group's unlock ends once none of its members has been near the door this long (s)...
const GROUP_LINGER_S: f32 = 10.0;
/// rc92: ...the relock replicates, then its entity goes after this long (s).
const RETIRE_S: f32 = 2.0;

#[derive(Resource, Default)]
pub struct Doors {
    /// Per region index: its doors (loaded once).
    loaded: HashMap<usize, Vec<DoorDef>>,
    state: HashMap<String, DoorRt>,
    opened: u32,
    /// rc91: each locked door's inside, and when it was judged.
    inside: HashMap<String, (Inside, f32, Option<[nav::FillEnd; 2]>)>,
    judging: HashMap<String, Judging>,
}

pub struct DoorsPlugin;

impl Plugin for DoorsPlugin {
    fn build(&self, app: &mut App) {
        tuning::register();
        app.init_resource::<Doors>().add_systems(Update, (load_doors, judge_insides, drive_doors).chain());
    }
}

fn inside_rule_on() -> bool {
    INSIDE_EXIT.get()
}

/// `OPENHL_DOOR_BLOCKERS=0`: locked doors don't block (the old behaviour, A/B; set it on the
/// clients too).
fn blockers_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DOOR_BLOCKERS").map_or(true, |v| v != "0"))
}

/// A character's body (origin ~1.1 m above its feet) is within reach of a door at `door` (+ `extra`
/// m): players from [`REACH`], NPCs only from its doorway ([`NPC_REACH`]).
fn in_reach(body: Vec3, player: bool, door: Vec3, extra: f32) -> bool {
    let r = if player { REACH } else { NPC_REACH } + extra;
    body.with_y(0.0).distance(door.with_y(0.0)) < r && (body.y - door.y).abs() < 3.0
}

fn read_doors(dir: &std::path::Path, world: &shared::worldcol::WorldIndex) -> Vec<DoorDef> {
    // Parsed once, off the main thread, shared by every module (`crate::objcache`).
    let Some(v) = crate::objcache::get(dir) else { return vec![] };
    // The parse is shared with the headless bots' mirror (`shared::worldcol::door_defs`).
    shared::worldcol::door_defs(dir, &v)
        .into_iter()
        .map(|d| {
            let doorway = d.lock.and(d.leaf.as_ref()).and_then(|(side, tf)| Doorway::of_leaf(side, tf, d.pos.y));
            DoorDef { cell: world.cell_at(d.pos), id: d.id, pos: d.pos, lock: d.lock, leaf: d.leaf, doorway }
        })
        .collect()
}

/// rc91: judges the inside of each locked door a player is near (time-sliced floods, see the
/// module doc).
pub(crate) fn judge_insides(
    time: Res<Time<Real>>,
    mut doors: ResMut<Doors>,
    spatial: SpatialQuery,
    chars: Query<(Entity, &Position, Has<crate::ServerPlayer>, Option<&shared::net::PlayerWorld>), With<Character>>,
    wc: Option<Res<shared::worldcol::WorldCollision>>,
    mut cache: Local<nav::NavCache>,
    mut colliders: Local<usize>,
    mut next_start: Local<f32>,
) {
    if !inside_rule_on() {
        return;
    }
    let now = time.elapsed_secs();
    // World collision changed: ground samples may be stale (as `population::invalidate_nav_cache`).
    if let Some(wc) = &wc {
        let n = wc.summary().2;
        if n != *colliders {
            *colliders = n;
            cache.clear();
        }
    }
    let doors = &mut *doors;
    let filter = SpatialQueryFilter::from_excluded_entities(chars.iter().map(|(e, ..)| e).collect::<Vec<_>>());
    if now >= *next_start {
        *next_start = now + 0.5;
        // rc156: only players in the Overland (`dungeons::overland_eye`).
        let players: Vec<Vec3> = chars.iter().filter(|(_, _, p, w)| *p && crate::dungeons::overland_eye(*w)).map(|(_, p, ..)| p.0).collect();
        for d in doors.loaded.values().flatten() {
            let Some(dw) = &d.doorway else { continue };
            if doors.judging.contains_key(&d.id) {
                continue;
            }
            if doors.inside.get(&d.id).is_some_and(|(_, at, _)| now - at < INSIDE_TTL_S) {
                continue;
            }
            if !players.iter().any(|p| p.distance(dw.centre) < INSIDE_JUDGE_M) {
                continue;
            }
            // A start on each side's floor, clear of the doorway wall.
            let mut fills = [None, None];
            let mut ends = [None, None];
            for (i, s) in [1.0f32, -1.0].into_iter().enumerate() {
                let start = [1.0f32, 1.4, 1.8].into_iter().find_map(|off| {
                    let p = (dw.centre + dw.normal * s * off).with_y(dw.floor + 0.3);
                    nav::snap_to_ground(&spatial, &filter, p, 1.0).filter(|g| dw.side(*g) * s > DOORWAY_SLAB && (g.y - dw.floor).abs() < 1.0)
                });
                match start {
                    Some(g) => fills[i] = Some(nav::Fill::new(g, dw.centre, INSIDE_ESCAPE_M.get(), INSIDE_CAP)),
                    // No floor to stand on there: nobody is shut in on that side.
                    None => ends[i] = Some(nav::FillEnd::Escaped),
                }
            }
            doors.judging.insert(d.id.clone(), Judging { fills, ends });
        }
    }
    if doors.judging.is_empty() {
        return;
    }
    // Memo of "collision loaded here" per 4 m cell (a region still loading is never a wall).
    let mut loaded_memo: HashMap<(i32, i32, i32), bool> = HashMap::new();
    let mut loaded = |p: Vec3| -> bool {
        let Some(wc) = &wc else { return true };
        *loaded_memo.entry(((p.x / 4.0).floor() as i32, (p.y / 4.0).floor() as i32, (p.z / 4.0).floor() as i32)).or_insert_with(|| wc.ground_ready(p))
    };
    let mut budget = INSIDE_BUDGET;
    let mut done = vec![];
    let defs: HashMap<&str, &DoorDef> = doors.loaded.values().flatten().map(|d| (d.id.as_str(), d)).collect();
    for (id, j) in doors.judging.iter_mut() {
        let Some(dw) = defs.get(id.as_str()).and_then(|d| d.doorway) else {
            done.push((id.clone(), Inside::Unknown, None));
            continue;
        };
        for i in 0..2 {
            if budget == 0 {
                break;
            }
            if j.ends[i].is_some() {
                continue;
            }
            let Some(f) = j.fills[i].as_mut() else { continue };
            let before = f.expansions;
            let end = f.step(&mut cache, &spatial, &filter, budget, |a, b| dw.blocks(a, b), &mut loaded);
            budget = budget.saturating_sub((f.expansions - before).max(1));
            j.ends[i] = end;
        }
        if let [Some(front), Some(back)] = j.ends {
            let n: usize = j.fills.iter().flatten().map(|f| f.expansions).sum();
            done.push((id.clone(), Inside::of(front, back), Some([front, back])));
            info!("doors: {id} inside {:?} (front {front:?}, back {back:?}, {n} cells)", Inside::of(front, back));
        }
    }
    for (id, verdict, ends) in done {
        doors.judging.remove(&id);
        doors.inside.insert(id, (verdict, now, ends));
    }
}

/// rc92: the `NetLocked(false)` an unlock group's clients alone receive (`client::net::doors`
/// applies it to their own copy of the door; nobody else's changes).
fn spawn_group_lock(commands: &mut Commands, rooms: &CellRooms, id: &str, cell: Option<usize>, peers: Vec<PeerId>) -> Entity {
    commands
        .spawn((Name::new(format!("Door unlock {id}")), WorldObjectId(id.to_owned()), NetLocked(false), rooms.player_rooms(cell), Replicate::to_clients(NetworkTarget::Only(peers.into_iter().collect()))))
        .id()
}

pub(crate) fn load_doors(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    mut doors: ResMut<Doors>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(w) = &settings.world else { return };
    // rc156: only bodies in the Overland (`dungeons::overland_eye`).
    let eyes: Vec<Vec3> = chars.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| p.0).collect();
    for (i, r) in w.regions.iter().enumerate() {
        if doors.loaded.contains_key(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| shared::worldcol::aabb_dist(*e, b) < LOAD_RADIUS) {
            continue;
        }
        // Materialised with the region's colliders; wait until it is on disk (and parsed).
        if !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        let list = read_doors(dir, w);
        if !list.is_empty() {
            info!("doors: {} in {}", list.len(), r.key);
        }
        doors.loaded.insert(i, list);
    }
}

pub(crate) fn drive_doors(
    mut commands: Commands,
    time: Res<Time<Real>>,
    rooms: Res<CellRooms>,
    mut doors: ResMut<Doors>,
    chars: Query<(Entity, &Position, Has<crate::ServerPlayer>, Option<&shared::net::PlayerName>, Option<&shared::net::PlayerWorld>), With<Character>>,
    mut states: Query<&mut InteractState>,
) {
    let now = time.elapsed_secs();
    // rc156: a body in a dungeon opens no Overland door (`dungeons::overland_eye`: its own frame shares the castle's coordinates).
    let bodies: Vec<(Vec3, bool)> = chars.iter().filter(|(.., w)| crate::dungeons::overland_eye(*w)).map(|(_, p, player, ..)| (p.0, player)).collect();
    let doors = &mut *doors;
    let inside_exit = inside_rule_on();
    for list in doors.loaded.values() {
        for d in list {
            // Characters' body origins float ~1.1 m above their feet.
            // NPCs: only from inside the doorway ([`NPC_REACH`]); players from [`REACH`].
            let within = |extra: f32| bodies.iter().any(|(b, player)| in_reach(*b, *player, d.pos, extra));
            let near = within(0.0);
            let rt = doors.state.entry(d.id.clone()).or_default();
            // Hysteresis: an open door counts someone at the edge of the reach as still near.
            if near || (rt.open && within(REACH_HYST)) {
                rt.last_near = now;
            }
            // Padlocked: shut for everyone but the unlock groups (Alohomora: the players at it when
            // it was picked) and a player leaving from its inside.
            let mut pass_hold = false;
            if d.lock.is_some() {
                // rc92: a group's unlock lasts while a member stays near (then GROUP_LINGER_S), at
                // most RELOCK_SECS, and never ends on a member at the door.
                let group_m = UNLOCK_GROUP_M.get();
                let at = |e: Entity, r: f32| chars.get(e).is_ok_and(|(_, p, .., w)| crate::dungeons::overland_eye(w) && p.0.distance(d.pos) < r);
                let reach = if rt.open { REACH + REACH_HYST } else { REACH };
                let (retiring, groups) = (&mut rt.retiring, &mut rt.groups);
                groups.retain_mut(|g| {
                    if g.members.iter().any(|m| at(*m, group_m)) {
                        g.last_near = now;
                    }
                    let over = now - g.last_near > GROUP_LINGER_S || now - g.since > RELOCK_SECS;
                    if !over || g.members.iter().any(|m| chars.get(*m).is_ok_and(|(_, p, player, _, w)| player && crate::dungeons::overland_eye(w) && in_reach(p.0, true, d.pos, reach - REACH))) {
                        return true;
                    }
                    info!("doors: {} locked again for its group of {}", d.id, g.members.len());
                    if let Some(e) = g.entity {
                        commands.entity(e).insert(NetLocked(true));
                        retiring.push((e, now + RETIRE_S));
                    }
                    false
                });
                rt.retiring.retain(|(e, t)| {
                    if now < *t {
                        return true;
                    }
                    commands.entity(*e).try_despawn();
                    false
                });
                // A member at it opens it (for whoever is there: following through is accepted).
                let members_near = rt.groups.iter().flat_map(|g| &g.members).any(|m| chars.get(*m).is_ok_and(|(_, p, player, _, w)| player && crate::dungeons::overland_eye(w) && in_reach(p.0, true, d.pos, reach - REACH)));
                if members_near {
                    pass_hold = true;
                }
                // rc92: a player on its inside opens it to pass (it stays locked); a passer in its
                // doorway holds it open. Nobody outside does.
                rt.passers.retain(|(_, t)| now - *t < PASS_KEEP_S);
                if inside_exit
                    && let Some(dw) = &d.doorway
                    && let Some((inside, ..)) = doors.inside.get(&d.id)
                {
                    for (e, pos, player, name, world) in &chars {
                        if !player || !crate::dungeons::overland_eye(world) {
                            continue;
                        }
                        if at_door_inside(dw, *inside, pos.0) {
                            pass_hold = true;
                            match rt.passers.iter_mut().find(|(p, _)| *p == e) {
                                Some(p) => p.1 = now,
                                None => {
                                    rt.passers.push((e, now));
                                    info!(
                                        "doors: {} opens from its inside ({inside:?}) for {} at ({:.1}, {:.1}, {:.1}); stays locked",
                                        d.id,
                                        name.map_or("a player", |n| n.0.as_str()),
                                        pos.0.x,
                                        pos.0.y,
                                        pos.0.z
                                    );
                                }
                            }
                        } else if in_doorway(dw, pos.0) && rt.passers.iter().any(|(p, _)| *p == e) {
                            pass_hold = true;
                        }
                    }
                } else {
                    rt.passers.clear();
                }
                if pass_hold {
                    rt.pass_last = now;
                }
            }
            let locked = d.lock.is_some();
            // rc92: locked, it opens only for an unlock group's member at it or a player passing
            // out from its inside, and shuts `CLOSE_AFTER` once they have gone; other doors open
            // for anyone near.
            let want = if locked { pass_hold || (rt.open && now - rt.pass_last < CLOSE_AFTER) } else { near || (rt.open && now - rt.last_near < CLOSE_AFTER) };
            // Locked and shut: the leaf blocks (same collider the predicted world gets from the
            // lock while the door is shut).
            match (locked && !want && blockers_on(), rt.blocker) {
                (true, None) => {
                    if let Some((side, tf)) = &d.leaf
                        && let Some((col, ctf)) = shared::worldcol::mesh_shape_collider(side, *tf, None)
                    {
                        rt.blocker = Some(commands.spawn((Name::new(format!("Door blocker {}", d.id)), RigidBody::Static, col, ctf)).id());
                        info!("doors: {} blocks (locked) at ({:.1}, {:.1}, {:.1})", d.id, d.pos.x, d.pos.y, d.pos.z);
                    }
                }
                (false, Some(b)) => {
                    commands.entity(b).try_despawn();
                    rt.blocker = None;
                }
                _ => {}
            }
            if want == rt.open {
                continue;
            }
            rt.open = want;
            if want {
                doors.opened += 1;
                debug!("doors: {} opens", d.id);
            } else if locked {
                debug!("doors: {} shut, still locked", d.id);
            }
            match rt.entity {
                Some(e) => match states.get_mut(e) {
                    Ok(mut s) => s.open = want,
                    // Spawned this frame (an Alohomora unlock): not queryable yet — never spawn a
                    // second entity for the same door (clients would see both, flickering).
                    Err(_) => {
                        commands.entity(e).insert(InteractState { open: want, looted: false, progress: 0.0 });
                    }
                },
                None => {
                    let e = commands
                        .spawn((
                            Name::new(format!("Door {}", d.id)),
                            WorldObjectId(d.id.clone()),
                            InteractState { open: want, looted: false, progress: 0.0 },
                            rooms.player_rooms(d.cell),
                            Replicate::to_clients(NetworkTarget::All),
                        ))
                        .id();
                    rt.entity = Some(e);
                }
            }
        }
    }
}

impl Doors {
    /// A padlocked door's (position, Alohomora level needed — `None`: needs a key, locked now for
    /// `player`: rc92, unless they are in one of its unlock groups).
    pub fn lock_of(&self, id: &str, player: Entity) -> Option<(Vec3, Option<u8>, bool)> {
        let d = self.loaded.values().flatten().find(|d| d.id == id)?;
        let level = d.lock?;
        Some((d.pos, level, !self.unlocked_for(id, player)))
    }

    /// rc92: `player` is in one of door `id`'s unlock groups.
    pub fn unlocked_for(&self, id: &str, player: Entity) -> bool {
        self.state.get(id).is_some_and(|r| r.groups.iter().any(|g| g.members.contains(&player)))
    }

    /// Alohomora worked: the door is unlocked for `group` (the picker and every player within
    /// [`UNLOCK_GROUP_M`] of it now: entity, peer), replicated as `NetLocked(false)` to their
    /// clients only; it opens as any of them nears it.
    pub fn unlock(&mut self, commands: &mut Commands, rooms: &CellRooms, id: &str, now: f32, group: Vec<(Entity, PeerId)>) {
        let Some(cell) = self.loaded.values().flatten().find(|d| d.id == id).map(|d| d.cell) else { return };
        let rt = self.state.entry(id.to_owned()).or_default();
        let peers = group.iter().map(|(_, p)| *p).collect();
        let entity = Some(spawn_group_lock(commands, rooms, id, cell, peers));
        info!("doors: {id} unlocked for a group of {}", group.len());
        rt.groups.push(UnlockGroup { members: group.into_iter().map(|(e, _)| e).collect(), entity, since: now, last_near: now });
    }
    /// rc91: the judged inside of door `id` (tests and audits).
    #[cfg(test)]
    pub fn inside_of(&self, id: &str) -> Inside {
        self.inside.get(id).map_or(Inside::Unknown, |(i, ..)| *i)
    }
}

/// rc111: every Overland door the server has loaded: (id, position, open now), for the voice
/// relay's room model (`voice`).
pub fn door_states(d: &Doors) -> impl Iterator<Item = (&str, Vec3, bool)> + '_ {
    d.loaded.values().flatten().map(|def| (def.id.as_str(), def.pos, d.state.get(&def.id).is_some_and(|s| s.open)))
}

/// (doors known, open now, opened in total) for the stats line.
pub fn door_stats(d: &Doors) -> (usize, usize, u32) {
    (d.loaded.values().map(Vec::len).sum(), d.state.values().filter(|s| s.open).count(), d.opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC24: an NPC walking or idling past a door no longer opens it; one in the doorway does;
    /// a player opens it from the approach reach.
    #[test]
    fn npcs_open_doors_only_from_the_doorway() {
        let door = Vec3::new(10.0, 0.0, 10.0);
        let at = |dx: f32| door + Vec3::new(dx, 1.1, 0.0);
        assert!(in_reach(at(3.0), true, door, 0.0), "player approaching");
        assert!(!in_reach(at(3.0), false, door, 0.0), "NPC passing 3 m away");
        assert!(in_reach(at(1.0), false, door, 0.0), "NPC in the doorway");
        assert!(in_reach(at(2.5), false, door, REACH_HYST), "NPC leaving: hysteresis");
        assert!(!in_reach(door + Vec3::new(0.5, 5.0, 0.0), true, door, 0.0), "a floor above");
    }

    // -----------------------------------------------------------------------------------------
    // rc91: the owner's door (`SUB_FacultyTowerHalls_INT:BP_Door_Template56`, Alohomora level 1)
    // and where they stood shut in (log openhl-20261117-042231.log).
    // -----------------------------------------------------------------------------------------

    const OWNER_DOOR: &str = "SUB_FacultyTowerHalls_INT:BP_Door_Template56";
    /// Feet: logged in at (49.40, 22.03, -64.30); stuck at (47.6, 22.0, -62.0).
    const OWNER_LOGIN: Vec3 = Vec3::new(49.40, 22.03, -64.30);
    const OWNER_STUCK: Vec3 = Vec3::new(47.6, 22.0, -62.0);
    /// Where they stood picking it from the hall in rc89 (21:39:49).
    const OWNER_HALL: Vec3 = Vec3::new(49.31, 22.0, -67.33);

    /// The door's opening from its exported leaf (objects.json `DoorMesh` at its v7 closed pose,
    /// `SM_HW_Door_FT_SM_A` sidecar bounds).
    fn owner_doorway() -> Doorway {
        let tf = Transform { translation: Vec3::new(49.0988, 22.0, -65.3322), rotation: Quat::from_xyzw(0.0, -0.23343, 0.0, 0.972373).normalize(), scale: Vec3::ONE };
        Doorway::from_bounds(Vec3::new(-0.00389, -0.00035, -0.13259), Vec3::new(1.18564, 2.94682, 0.13674), &tf, 22.0).expect("doorway")
    }

    fn body(feet: Vec3) -> Vec3 {
        feet + Vec3::Y * 1.1
    }

    /// The leaf's middle, its normal (thin axis) and width; the owner's places by side: inside the
    /// room in front, the hall behind. The flood's wall: the doorway slab and a step across the
    /// opening, never a step along the wall beside it or a storey away.
    #[test]
    fn the_owner_door_has_two_sides() {
        let dw = owner_doorway();
        assert!((dw.half_w - 0.595).abs() < 0.01, "half width {}", dw.half_w);
        assert!(dw.centre.distance(Vec3::new(49.63, 23.47, -65.07)) < 0.05, "centre {:?}", dw.centre);
        assert!(dw.side(OWNER_LOGIN) > 0.5 && dw.side(OWNER_STUCK) > 3.0, "the room is in front");
        assert!(dw.side(OWNER_HALL) < -1.5, "the hall is behind");
        let c = dw.centre.with_y(22.0);
        assert!(dw.blocks(c + dw.normal * 0.6, c - dw.normal * 0.6), "through the opening");
        assert!(dw.blocks(c + dw.normal * 0.6, c + dw.normal * 0.2), "into the slab");
        assert!(dw.blocks(c + dw.normal * 0.5 + dw.along * 1.0, c - dw.normal * 0.5 + dw.along * 1.0), "past the leaf's edge");
        assert!(!dw.blocks(c + dw.normal * 1.0, c + dw.normal * 1.0 + dw.along * 0.5), "along the room side");
        assert!(!dw.blocks(c + dw.normal * 0.5 + dw.along * 3.0, c - dw.normal * 0.5 + dw.along * 3.0), "through the wall 3 m away (the sweeps judge that)");
        assert!(!dw.blocks(c + dw.normal * 0.6 + Vec3::Y * 4.0, c - dw.normal * 0.6 + Vec3::Y * 4.0), "a storey up");
    }

    /// Verdicts and who they open for.
    #[test]
    fn inside_verdicts() {
        use nav::FillEnd::{Enclosed, Escaped};
        assert_eq!(Inside::of(Enclosed(300), Escaped), Inside::Front);
        assert_eq!(Inside::of(Escaped, Enclosed(300)), Inside::Back);
        assert_eq!(Inside::of(Enclosed(300), Enclosed(40)), Inside::Both);
        assert_eq!(Inside::of(Escaped, Escaped), Inside::Neither);
        assert!(Inside::Front.holds(1.0) && !Inside::Front.holds(-1.0) && !Inside::Front.holds(0.05));
        assert!(Inside::Back.holds(-1.0) && !Inside::Back.holds(1.0));
        assert!(Inside::Both.holds(1.0) && Inside::Both.holds(-1.0));
        assert!(!Inside::Neither.holds(1.0) && !Inside::Unknown.holds(1.0));
        let dw = owner_doorway();
        assert!(at_door_inside(&dw, Inside::Front, body(OWNER_LOGIN)));
        assert!(at_door_inside(&dw, Inside::Front, body(OWNER_STUCK)), "3.7 m from the leaf's middle: within reach");
        assert!(!at_door_inside(&dw, Inside::Front, body(OWNER_HALL)), "the hall side");
        assert!(!at_door_inside(&dw, Inside::Front, body(OWNER_LOGIN + Vec3::Y * 7.0)), "a storey up");
        assert!(!at_door_inside(&dw, Inside::Front, body(OWNER_LOGIN + dw.normal * 6.0)), "out of reach");
        // rc92: the opening a passer holds the door open in.
        let c = dw.centre.with_y(22.0);
        assert!(in_doorway(&dw, body(c)) && in_doorway(&dw, body(c - dw.normal * 0.8)), "in the opening");
        assert!(!in_doorway(&dw, body(OWNER_HALL)) && !in_doorway(&dw, body(OWNER_STUCK)), "the hall / the room");
        assert!(!in_doorway(&dw, body(c + dw.along * 2.0)) && !in_doorway(&dw, body(c + Vec3::Y * 5.0)), "beside it / a storey up");
    }

    /// A physics world around the owner's door: floor, the wall it stands in (its opening the
    /// leaf's width, the locked leaf in it), a 6 x 8 m room in front with no other way out, a 3 m
    /// wide hall behind that runs on for 60 m both ways.
    fn owner_world() -> App {
        owner_world_with(true)
    }

    /// `leaf`: the locked leaf stands in the doorway as a static collider (else only the server's
    /// own blocker, from [`owner_doors_with_leaf`], is there).
    fn owner_world_with(leaf: bool) -> App {
        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        let dw = owner_doorway();
        let n = dw.normal;
        let a = Vec3::Y.cross(n);
        let rot = Quat::from_mat3(&Mat3::from_cols(a, Vec3::Y, n));
        let c = dw.centre.with_y(22.0);
        // (along, side) centre, (along, side) lengths: walls 4 m high on the floor.
        let wall = |u: f32, s: f32, lu: f32, ls: f32| (Collider::cuboid(lu, 4.0, ls), Transform { translation: c + a * u + n * s + Vec3::Y * 2.0, rotation: rot, scale: Vec3::ONE });
        let hw = dw.half_w;
        let mut bodies = vec![
            (Collider::cuboid(300.0, 1.0, 300.0), Transform::from_translation(c - Vec3::Y * 0.5)),
            // The wall with the doorway (both sides of the opening).
            wall(-(hw + 15.0), 0.0, 30.0, 0.3),
            wall(hw + 15.0, 0.0, 30.0, 0.3),
            // The room: far wall and two side walls.
            wall(0.0, 6.0, 8.0, 0.3),
            wall(-4.0, 3.0, 0.3, 6.0),
            wall(4.0, 3.0, 0.3, 6.0),
            // The hall: its far wall 3 m behind, 120 m long.
            wall(0.0, -3.0, 120.0, 0.3),
        ];
        if leaf {
            // The locked leaf (the server's blocker).
            bodies.push((Collider::cuboid(hw * 2.0, 2.9, 0.26), Transform { translation: dw.centre, rotation: rot, scale: Vec3::ONE }));
        }
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(0.5)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        for (col, tf) in bodies {
            app.world_mut().spawn((RigidBody::Static, col, tf));
        }
        for _ in 0..3 {
            app.update();
        }
        app
    }

    /// The flood itself: from the room side it ends (an enclosed room), from the hall it leads on.
    #[test]
    fn the_flood_finds_the_owner_room_enclosed() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = owner_world();
        let dw = owner_doorway();
        let ends = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery| {
                let filter = SpatialQueryFilter::default();
                let mut cache = nav::NavCache::default();
                [1.0f32, -1.0].map(|s| {
                    let start = nav::snap_to_ground(&spatial, &filter, (dw.centre + dw.normal * s * 1.0).with_y(22.3), 1.0).expect("floor");
                    let mut f = nav::Fill::new(start, dw.centre, INSIDE_ESCAPE_M.get(), INSIDE_CAP);
                    loop {
                        if let Some(end) = f.step(&mut cache, &spatial, &filter, 100_000, |a, b| dw.blocks(a, b), |_| true) {
                            break end;
                        }
                    }
                })
            })
            .expect("flood");
        assert!(matches!(ends[0], nav::FillEnd::Enclosed(n) if n > 50 && n < 400), "room: {:?}", ends[0]);
        assert_eq!(ends[1], nav::FillEnd::Escaped, "hall");
        assert_eq!(Inside::of(ends[0], ends[1]), Inside::Front);
    }

    fn owner_doors(app: &mut App) -> Entity {
        let mut rooms = RoomAllocator::default();
        let door = app.world_mut().spawn(InteractState { open: false, looted: false, progress: 0.0 }).id();
        let mut doors = Doors::default();
        let dw = owner_doorway();
        doors.loaded.insert(0, vec![DoorDef { id: OWNER_DOOR.into(), pos: Vec3::new(49.0988, 22.0, -65.3322), cell: None, lock: Some(Some(1)), leaf: None, doorway: Some(dw) }]);
        doors.state.insert(OWNER_DOOR.into(), DoorRt { entity: Some(door), ..default() });
        app.insert_resource(doors).insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() }).add_systems(Update, (judge_insides, drive_doors).chain());
        door
    }

    fn player(app: &mut App, feet: Vec3, name: &str) -> Entity {
        let b = body(feet);
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let peer = lightyear::prelude::PeerId::Netcode(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let sp = crate::ServerPlayer { link: Entity::PLACEHOLDER, peer, placed: true, spawned_at: 0.0, cell: None };
        app.world_mut().spawn((Character, sp, Position(b), Transform::from_translation(b), shared::net::PlayerName(name.into()))).id()
    }

    fn move_to(app: &mut App, e: Entity, feet: Vec3) {
        let b = body(feet);
        app.world_mut().entity_mut(e).insert((Position(b), Transform::from_translation(b)));
    }

    /// rc92: any unlock group on the door.
    fn any_group(app: &App) -> bool {
        app.world().resource::<Doors>().state.get(OWNER_DOOR).is_some_and(|r| !r.groups.is_empty())
    }

    fn unlocked_for(app: &App, who: Entity) -> bool {
        app.world().resource::<Doors>().unlocked_for(OWNER_DOOR, who)
    }

    fn run_s(app: &mut App, secs: f32) {
        for _ in 0..(secs / 0.5).ceil() as usize {
            app.update();
        }
    }

    fn is_open(app: &App, door: Entity) -> bool {
        app.world().get::<InteractState>(door).is_some_and(|s| s.open)
    }

    /// `who`'s pick with Alohomora 0 as `locks` judges it: the door is locked for them, too weak.
    fn weak_pick_refused(app: &App, who: Entity) -> bool {
        let (_, level, locked) = app.world().resource::<Doors>().lock_of(OWNER_DOOR, who).expect("padlocked");
        locked && crate::locks::tier_refuses(level, 0)
    }

    /// rc91 + rc92 regression, the owner's reports: rc90 "im stuck in a room ... your alohomora is
    /// not strong enough"; rc91 "the alohomora lock is no longer working going into the room ...
    /// leaving the door permanantly unlocked it". Alohomora 0, level-1 door, standing where they
    /// were. Inside: the door judges its inside and opens for them, never unlocking (no
    /// `NetLocked(false)`, `lock_of` still locked, a weak pick from the hall still refused); it
    /// stays open while they pass through its doorway and shuts, locked, `CLOSE_AFTER` after they
    /// are through; someone standing at it outside never opens or holds it.
    #[test]
    fn a_locked_door_lets_the_player_inside_out_and_stays_locked() {
        let mut app = owner_world();
        let door = owner_doors(&mut app);
        let dw = owner_doorway();
        let away = |s: f32| OWNER_HALL + dw.along * 20.0 * s;
        // Someone in the hall at the door first: it stays shut and locked, a weak pick is refused.
        let hall = player(&mut app, OWNER_HALL, "hall");
        run_s(&mut app, 5.0);
        assert_eq!(app.world().resource::<Doors>().inside_of(OWNER_DOOR), Inside::Front, "judged while a player is near");
        assert!(!is_open(&app, door) && !any_group(&app), "the hall side never opens it");
        assert!(weak_pick_refused(&app, hall), "outside: the lore refusal");
        // The owner, shut in where they stood: it opens for them, still locked.
        let owner = player(&mut app, OWNER_STUCK, "owner");
        run_s(&mut app, 1.0);
        assert!(is_open(&app, door), "opens for the player inside");
        assert!(!any_group(&app) && !unlocked_for(&app, owner), "an inside exit never unlocks it");
        assert_ne!(app.world().get::<NetLocked>(door), Some(&NetLocked(false)), "no unlock replicated");
        assert!(weak_pick_refused(&app, hall), "a weak pick from the hall is still refused while it is open");
        // Through the doorway: held open while they are in it, however slowly they pass.
        move_to(&mut app, owner, dw.centre.with_y(22.0));
        run_s(&mut app, 5.0);
        assert!(is_open(&app, door), "never shuts on the player passing");
        move_to(&mut app, owner, dw.centre.with_y(22.0) - dw.normal * 0.8);
        run_s(&mut app, 1.0);
        assert!(is_open(&app, door), "still in the opening, hall side");
        // Out into the hall (the hall player still at the door): it shuts, locked, right after.
        move_to(&mut app, owner, away(-1.0));
        run_s(&mut app, 0.5);
        assert!(is_open(&app, door), "a brief normal door cycle (CLOSE_AFTER {CLOSE_AFTER} s)");
        run_s(&mut app, 1.5);
        assert!(!is_open(&app, door), "shut once the doorway is clear, though someone outside stands at it");
        assert!(!any_group(&app) && weak_pick_refused(&app, hall) && weak_pick_refused(&app, owner), "exactly as locked as before");
        // Outside: standing at it, or stepping into its opening, never opens it.
        run_s(&mut app, 10.0);
        move_to(&mut app, hall, dw.centre.with_y(22.0) - dw.normal * 0.6);
        run_s(&mut app, 3.0);
        assert!(!is_open(&app, door), "an outsider in the opening doesn't open or hold it");
        move_to(&mut app, hall, OWNER_HALL);
        // Placed inside again (login / respawn / rescue): the way out opens again, still locked.
        move_to(&mut app, owner, OWNER_LOGIN);
        run_s(&mut app, 1.0);
        assert!(is_open(&app, door) && !any_group(&app), "placed inside: the way out opens");
        move_to(&mut app, owner, away(-1.0));
        run_s(&mut app, 3.0);
        assert!(!is_open(&app, door) && weak_pick_refused(&app, hall));
    }

    /// [`owner_doors`] with the door's leaf (a sidecar box of the exported leaf's bounds at its
    /// closed pose), so the server's own blocker comes and goes with the door.
    fn owner_doors_with_leaf(app: &mut App) -> (Entity, std::path::PathBuf) {
        let door = owner_doors(app);
        let (lo, hi) = (Vec3::new(-0.00389, -0.00035, -0.13259), Vec3::new(1.18564, 2.94682, 0.13674));
        let (c, h) = ((lo + hi) * 0.5, (hi - lo) * 0.5);
        let sidecar = std::env::temp_dir().join(format!("openhl-rc92-leaf-{}.json", std::process::id()));
        let json = format!(
            r#"{{"path": "/Game/test/SM_Leaf", "bounds": {{"min": [{}, {}, {}], "max": [{}, {}, {}]}}, "collision": {{"shapes": [{{"type": "box", "center": [{}, {}, {}], "rotation": [0, 0, 0, 1], "half_extents": [{}, {}, {}]}}], "use_trimesh": false}}}}"#,
            lo.x, lo.y, lo.z, hi.x, hi.y, hi.z, c.x, c.y, c.z, h.x, h.y, h.z
        );
        std::fs::write(&sidecar, json).expect("leaf sidecar");
        let tf = Transform { translation: Vec3::new(49.0988, 22.0, -65.3322), rotation: Quat::from_xyzw(0.0, -0.23343, 0.0, 0.972373).normalize(), scale: Vec3::ONE };
        app.world_mut().resource_mut::<Doors>().loaded.get_mut(&0).expect("door")[0].leaf = Some((sidecar.clone(), tf));
        (door, sidecar)
    }

    /// Something solid across the doorway: a ray from the hall, 1.5 m out, through the opening.
    fn doorway_blocked(app: &mut App) -> bool {
        use bevy::ecs::system::RunSystemOnce;
        let dw = owner_doorway();
        app.world_mut()
            .run_system_once(move |spatial: SpatialQuery| {
                let from = dw.centre - dw.normal * 1.5;
                spatial.cast_ray(from, Dir3::new(dw.normal).expect("normal"), 3.0, true, &SpatialQueryFilter::default()).is_some()
            })
            .expect("ray")
    }

    /// `who`'s pick as `locks::unlock_requests` judges it (reach and timing aside): `Ok` unlocks
    /// for `who` and every player within `UNLOCK_GROUP_M` of the door now (as `locks` gathers
    /// them), `Err(reason)` is the refusal the player sees.
    fn pick(app: &mut App, who: Entity, alohomora: u8) -> Result<(), &'static str> {
        let (at, level, locked) = app.world().resource::<Doors>().lock_of(OWNER_DOOR, who).expect("padlocked");
        if !locked {
            return Err(shared::locks::reason::NOT_LOCKED);
        }
        if crate::locks::tier_refuses(level, alohomora) {
            return Err(shared::locks::reason::LEVEL);
        }
        use bevy::ecs::system::RunSystemOnce;
        app.world_mut()
            .run_system_once(move |mut c: Commands, rooms: Res<CellRooms>, mut d: ResMut<Doors>, t: Res<Time<Real>>, peers: Query<(Entity, &Position, &crate::ServerPlayer)>| {
                let group = peers.iter().filter(|(e, p, _)| *e == who || p.0.distance(at) < UNLOCK_GROUP_M.get()).map(|(e, _, sp)| (e, sp.peer)).collect();
                d.unlock(&mut c, &rooms, OWNER_DOOR, t.elapsed_secs(), group);
            })
            .expect("unlock");
        Ok(())
    }

    /// The unlock groups' `NetLocked` entities (replicated to their members only), by state.
    fn group_locks(app: &mut App) -> Vec<bool> {
        let mut q = app.world_mut().query_filtered::<&NetLocked, (With<WorldObjectId>, Without<InteractState>)>();
        q.iter(app.world()).map(|l| l.0).collect()
    }

    /// rc92 (owner: "unlocks door for everyone nearby not on the world"), Template56: A
    /// (Alohomora 1) picks from the hall with B (Alohomora 0) beside them; C is down the hall,
    /// 30 m off. A and B: unlocked (their own `NetLocked(false)` entity, the door's shared entity
    /// carries none), the door opens as either nears it, no pick for B (`NOT_LOCKED`, never
    /// `LEVEL`), B walks through. C: still locked, refused, the door stays shut and blocking for C
    /// alone at it, also arriving later. The group leaves: locked again for A and B
    /// (`NetLocked(true)` to them, then the entity goes). A group that stays near: at most
    /// `RELOCK_SECS`. The inside exit is the test above.
    #[test]
    fn an_alohomora_unlock_opens_the_door_for_the_players_there() {
        let mut app = owner_world_with(false);
        let (door, sidecar) = owner_doors_with_leaf(&mut app);
        let dw = owner_doorway();
        let a = player(&mut app, OWNER_HALL, "A");
        let b = player(&mut app, OWNER_HALL + dw.along * 0.6, "B");
        let c = player(&mut app, OWNER_HALL + dw.along * 30.0, "C");
        let near = |s: f32| OWNER_HALL + dw.along * 8.0 * s;
        run_s(&mut app, 5.0);
        // Locked: shut, the leaf blocks, B and C (Alohomora 0) are refused.
        assert!(!is_open(&app, door) && !any_group(&app));
        assert!(app.world().resource::<Doors>().state[OWNER_DOOR].blocker.is_some(), "the server's blocker while locked and shut");
        assert!(doorway_blocked(&mut app), "the leaf blocks the doorway");
        assert_eq!(pick(&mut app, b, 0), Err(shared::locks::reason::LEVEL), "B is too weak");
        // A picks: A and B (0.6 m away) are the group, C (30 m) is not.
        assert_eq!(pick(&mut app, a, 1), Ok(()), "A has the tier");
        run_s(&mut app, 1.0);
        assert!(unlocked_for(&app, a) && unlocked_for(&app, b), "unlocked for A and B");
        assert!(!unlocked_for(&app, c) && weak_pick_refused(&app, c), "still locked for C");
        assert_eq!(group_locks(&mut app), vec![false], "one NetLocked(false), for the group's clients only");
        assert_eq!(app.world().get::<NetLocked>(door), None, "the door's shared entity carries no unlock");
        assert!(is_open(&app, door) && app.world().resource::<Doors>().state[OWNER_DOOR].blocker.is_none() && !doorway_blocked(&mut app), "open, no blocker");
        // A and B step back (still near: the unlock lasts): it shuts and blocks again.
        move_to(&mut app, a, near(-1.0));
        move_to(&mut app, b, near(1.0));
        run_s(&mut app, 3.0);
        assert!(!is_open(&app, door) && doorway_blocked(&mut app) && unlocked_for(&app, b), "shut, still unlocked for the group");
        // C arrives later: it stays shut for C, C is refused.
        move_to(&mut app, c, OWNER_HALL);
        run_s(&mut app, 3.0);
        assert!(!is_open(&app, door) && doorway_blocked(&mut app), "C alone at it: shut, blocking");
        assert_eq!(pick(&mut app, c, 0), Err(shared::locks::reason::LEVEL), "C needs their own pick");
        // B (Alohomora 0) comes back: it opens, no pick, and B walks through into the room.
        move_to(&mut app, b, OWNER_HALL + dw.along * 0.6);
        run_s(&mut app, 0.5);
        assert!(is_open(&app, door), "opens for B without a pick");
        assert_eq!(pick(&mut app, b, 0), Err(shared::locks::reason::NOT_LOCKED), "no refusal for B being too weak");
        for feet in [dw.centre.with_y(22.0) - dw.normal * 0.6, dw.centre.with_y(22.0), dw.centre.with_y(22.0) + dw.normal * 0.6, OWNER_STUCK] {
            move_to(&mut app, b, feet);
            run_s(&mut app, 0.5);
            assert!(is_open(&app, door) && !doorway_blocked(&mut app), "B passes at {feet:?}");
        }
        // B out again and away; C still at it: it shuts behind B (C never holds it).
        move_to(&mut app, b, near(1.0));
        run_s(&mut app, 3.0);
        assert!(!is_open(&app, door) && doorway_blocked(&mut app), "shut on C");
        // The group leaves: locked again for A and B after the linger, for their clients too.
        move_to(&mut app, a, OWNER_HALL - dw.along * 40.0);
        move_to(&mut app, b, OWNER_HALL + dw.along * 40.0);
        run_s(&mut app, GROUP_LINGER_S - 2.0);
        assert!(unlocked_for(&app, a), "within the linger");
        run_s(&mut app, 3.0);
        assert!(!any_group(&app) && weak_pick_refused(&app, b), "locked again for the group");
        assert_eq!(group_locks(&mut app), vec![true], "NetLocked(true) to the group's clients");
        run_s(&mut app, RETIRE_S + 0.5);
        assert!(group_locks(&mut app).is_empty(), "then the entity goes");
        // A group that stays near: the unlock lasts at most RELOCK_SECS.
        move_to(&mut app, a, OWNER_HALL);
        move_to(&mut app, b, near(1.0));
        move_to(&mut app, c, OWNER_HALL + dw.along * 30.0);
        assert_eq!(pick(&mut app, a, 1), Ok(()));
        move_to(&mut app, a, near(-1.0));
        run_s(&mut app, RELOCK_SECS - 10.0);
        assert!(unlocked_for(&app, a) && unlocked_for(&app, b) && !unlocked_for(&app, c), "within {RELOCK_SECS} s");
        run_s(&mut app, 15.0);
        assert!(!any_group(&app) && weak_pick_refused(&app, b), "capped at {RELOCK_SECS} s");
        let _ = std::fs::remove_file(sidecar);
    }

    /// Startup-conflict rule: the rc91 systems initialise in a physics World.
    #[test]
    fn door_systems_initialise_in_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = owner_world();
        let mut rooms = RoomAllocator::default();
        app.init_resource::<Doors>().insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() });
        let w = app.world_mut();
        w.run_system_once(judge_insides).expect("judge_insides params valid");
        w.run_system_once(drive_doors).expect("drive_doors params valid");
    }

    /// rc91 audit (dev, real collision; skipped without `OPENHL_TEST_WORLD`): every locked door's
    /// inside, judged by the server's own systems (`load_doors`, `judge_insides`, `drive_doors`)
    /// over the world collision the server streams from a world dir's materialised tiers.
    /// `OPENHL_TEST_WORLD=<world dir> [OPENHL_TEST_INSIDE_OUT=<tsv>] cargo test -p server --bin
    /// openhl-server -- --ignored every_locked_door_has_an_inside --nocapture`
    #[test]
    #[ignore]
    fn every_locked_door_has_an_inside() {
        use std::{fmt::Write as _, sync::Arc};

        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        use shared::worldcol::{CollisionFocus, CollisionSettings, CollisionStreamPlugin, WorldCollision, WorldIndex};
        let Ok(dir) = std::env::var("OPENHL_TEST_WORLD") else { return };
        let index = Arc::new(WorldIndex::load(std::path::Path::new(&dir)).expect("world"));
        let mut list = vec![];
        for r in &index.regions {
            let Some(d) = &r.detail else { continue };
            let Some(v) = std::fs::read(d.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { continue };
            for dd in shared::worldcol::door_defs(d, &v) {
                if let Some(level) = dd.lock {
                    let dw = dd.leaf.as_ref().and_then(|(s, tf)| Doorway::of_leaf(s, tf, dd.pos.y));
                    list.push((dd.id, level, dw));
                }
            }
        }
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 30.0)));
        app.init_asset::<Mesh>();
        app.insert_resource(WorldCollision::new((*index).clone(), CollisionSettings { radius_m: 45.0, ..default() })).add_plugins(CollisionStreamPlugin);
        let mut rooms = RoomAllocator::default();
        app.insert_resource(crate::ServerSettings {
            addr: "127.0.0.1:0".parse().expect("addr"),
            lag: None,
            spawn: (Vec3::ZERO, 0.0),
            spawn_unresolved: false,
            world: Some(index.clone()),
            stats_every: 10.0,
            netcode_key: [0; 32],
        })
        .insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() })
        .init_resource::<Doors>()
        .add_systems(Update, (load_doors, judge_insides, drive_doors).chain());
        app.finish();
        app.cleanup();
        let probe = player(&mut app, Vec3::ZERO, "audit");
        app.world_mut().entity_mut(probe).insert(CollisionFocus);
        let mut out = String::from("id\tlevel\tinside\tfront\tback\tcx\tcy\tcz\n");
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (id, level, dw) in &list {
            let Some(dw) = dw else {
                *counts.entry("no doorway".into()).or_default() += 1;
                let _ = writeln!(out, "{id}\t{level:?}\tno doorway\t\t\t\t\t");
                continue;
            };
            // Above the door: near enough to judge it, never at it (it would open).
            move_to(&mut app, probe, dw.centre + Vec3::Y * 7.0);
            let t0 = std::time::Instant::now();
            // Collision in around the door first, then a fresh verdict.
            while t0.elapsed().as_secs() < 120 && !app.world().resource::<WorldCollision>().covered(dw.centre) {
                app.update();
            }
            for _ in 0..30 {
                app.update();
            }
            app.world_mut().resource_mut::<Doors>().inside.remove(id);
            while t0.elapsed().as_secs() < 240 && !app.world().resource::<Doors>().inside.contains_key(id) {
                app.update();
            }
            let doors = app.world().resource::<Doors>();
            let (inside, ends) = doors.inside.get(id).map_or((Inside::Unknown, None), |(i, _, e)| (*i, *e));
            let end = |k: usize| ends.map_or("-".to_owned(), |e| format!("{:?}", e[k]));
            *counts.entry(format!("{inside:?}")).or_default() += 1;
            let _ = writeln!(out, "{id}\t{level:?}\t{inside:?}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}", end(0), end(1), dw.centre.x, dw.centre.y, dw.centre.z);
            println!("{id}: {inside:?} (front {}, back {})", end(0), end(1));
        }
        println!("locked doors {}: {counts:?}", list.len());
        if let Ok(p) = std::env::var("OPENHL_TEST_INSIDE_OUT") {
            std::fs::write(p, out).expect("write tsv");
        }
    }
}
