//! Open-world dungeons (docs/design/dungeons-open-world.md): what happens *inside* a dungeon's
//! one shared instance (`crate::dungeons` owns entering, leaving and the instance itself).
//!
//! - **Puzzles gate navigation.** Read from the instance's own `objects.json` the moment its
//!   collision is built: Depulso doors and Revelio hidden ways (their pieces' level colliders
//!   block until the spell opens them), padlocked doors / gates (Alohomora), and **brazier
//!   gates** — a cluster of braziers locks the nearest door or gate until every brazier in it is
//!   lit with Incendio. A locked gate holds a static blocker on the dungeon's own physics layer
//!   and replicates `NetLocked(true)`, so it stays shut for everyone, server and clients alike.
//! - **Shared, server-authoritative state** in the dungeon's lightyear room: one
//!   `WorldObjectId` + `InteractState` (+ `NetLocked`) entity per puzzle piece, the same shapes the
//!   Overland's doors / braziers / spell doors use, so the clients' existing appliers draw them.
//!   State persists while anyone is inside and **resets** once the dungeon has stood empty for
//!   [`LootConfig::reset_secs`]: doors shut, gates relock, braziers go out, chests refill.
//! - **Chests** (`crate::dungeon_loot`): stashes are per player, caches are first-come and boss
//!   caches open only once that boss has fallen this cycle.
//! - **Contested PvP** (progression.md §5.1/§5.2): everyone in a dungeon is PvP-able; a player
//!   knocked out by another player drops 10 % of their galleons (cap 200) to the victor, at most
//!   once per pair per [`PVP_REPEAT_SECS`] (anti-farm). KO → Hospital Wing is `crate::dungeons`.
//!
//! Every lookup is keyed by world: a dungeon's local frame shares raw coordinates with the
//! Overland's castle and with every other dungeon (docs/design/dungeons.md §3), so a spell, a
//! body or a chest request only ever counts in the world its caster / owner is in.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, MessageSender, NetworkTarget, Replicate, RoomAllocator, RoomId, Rooms, server::ClientOf};
use serde_json::Value;
use shared::{
    Character,
    combat::{CombatState, PlayerId, Spell},
    enemy::{LastAttacker, is_creature_id},
    inventory::InventorySync,
    locks::REACH_M as LOCK_REACH_M,
    net::{ChestLooted, InteractState, NetLocked, PlayerName, PlayerWorld, ReliableChannel, ServerNotice, WorldObjectId},
    utility::REVELIO_HIDDEN_M,
    worldcol::parse_tf,
    worldfx::{GoneCause, ReactDef, WorldReact},
};

use crate::{
    combat::{WorldSpellCone, WorldSpellHit},
    dungeon_puzzles::{self as puzzles, PieceKind},
    dungeon_loot::{self, LootConfig},
    dungeons::{DungeonCollider, DungeonInstances, DungeonRooms, layer_of},
    utility::RevelioPulse,
};

/// This module's tunables as `dungeon.*` properties (docs/properties/dungeon.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "dungeon";
        /// A Depulso / Accio impact within this of a door's centre moves it (m; `spelldoors`' reach).
        #[prop(unit = "m", min = 0.0)]
        pub static SPELL_REACH_M: f32 = 3.5;
        /// An Incendio impact within this of a brazier lights it (m; `collectibles`' hit radius).
        #[prop(unit = "m", min = 0.0)]
        pub static BRAZIER_HIT_M: f32 = 3.0;
        /// Braziers this close to each other form one puzzle (m).
        #[prop(unit = "m", min = 0.0)]
        pub static CLUSTER_M: f32 = 8.0;
        /// A brazier cluster gates the nearest door / gate within this of its centre (m, horizontal).
        #[prop(unit = "m", min = 0.0)]
        pub static GATE_LINK_M: f32 = 20.0;
        /// A chest this close to a boss's spawn volume is that boss's cache (m).
        #[prop(unit = "m", min = 0.0)]
        pub static BOSS_CACHE_M: f32 = 25.0;
        /// Opening reach for doors / gates and chests (m; `doors` / `collectibles`).
        #[prop(unit = "m", min = 0.0)]
        pub static REACH: f32 = 3.8;
        /// A dungeon door closes this long after the last character left its reach (s).
        #[prop(unit = "s", min = 0.0)]
        pub static CLOSE_AFTER: f32 = 1.5;
        /// The same player pair pays galleons at most once per this (s).
        #[prop(unit = "s", min = 0.0)]
        pub static PVP_REPEAT_SECS: f32 = 1800.0;
        /// Contested defeat: share of the victim's purse and its cap (progression.md §5.2).
        #[prop(min = 0.0, max = 1.0)]
        pub static PVP_DROP_FRAC: f32 = 0.10;
        /// Contested defeat: the most galleons one knock-out can drop (economy Stage A: 40 on the
        /// ÷5 price scale; `OPENHL_ECON_PRICE_SCALE=0` restores 200).
        #[prop(min = 0.0)]
        pub static PVP_DROP_CAP: u32 = 40;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

struct SpellDoor {
    id: String,
    revelio: bool,
    /// `depulso` | `revelio` | `moth` | `puzzle` (a puzzle door opens when its pieces are solved).
    trigger: String,
    /// Puzzle pieces (indices into `DWorld::pieces`) this door waits for.
    needs: Vec<usize>,
    /// Moth doors: HL's `MothTarget1..n` slots and how many moths have been delivered.
    moth_slots: u8,
    moths_in: u8,
    center: Vec3,
    across: Vec3,
    level_parts: Vec<Transform>,
    open: bool,
    side: f32,
    colliders_off: bool,
    /// G39: a sealed gate with no level colliders of its own (HL's skeletal `BP_MagicJailDoor`,
    /// `BP_TrickWall`): its skeletal pieces' bind-pose bounds as boxes (full size, world
    /// transform), held as static blockers on this dungeon's layer while the door is shut.
    shut_boxes: Vec<(Vec3, Transform)>,
    blockers: Vec<Entity>,
}

/// A web / vine / briar / egg sac across a passage (`burnable` family): its level colliders
/// block until fire burns it away (HL's MPD timings, `shared::worldfx::ReactDef`). Stays gone
/// until the dungeon resets.
struct Burnable {
    id: String,
    center: Vec3,
    radius: f32,
    def: ReactDef,
    level_parts: Vec<Transform>,
    state: WorldReact,
    colliders_off: bool,
}

struct Brazier {
    id: String,
    pos: Vec3,
    lit: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum GateWhy {
    /// HL padlock: Alohomora level (`None` = needs a key).
    Lock(Option<u8>),
    /// Every brazier of cluster `n` lit.
    Braziers(usize),
    /// Every one of these puzzle pieces solved (`crate::dungeon_puzzles`).
    Pieces(Vec<usize>),
}

/// A puzzle piece (moth target / torch, Accio ring / switch, lever, rune, platform, spell cube).
struct Piece {
    id: String,
    kind: PieceKind,
    pos: Vec3,
    solved: bool,
}

struct Gate {
    id: String,
    pos: Vec3,
    why: GateWhy,
    /// Blocking pieces while locked: mesh sidecar + closed world transform.
    leaf: Vec<(PathBuf, Transform)>,
    unlocked: bool,
    open: bool,
    last_near: f32,
    blockers: Vec<Entity>,
}

struct Chest {
    id: String,
    pos: Vec3,
    /// Contested (first-come) cache.
    cache: bool,
    /// A boss cache: sealed until the boss has fallen this cycle.
    boss: bool,
    /// A real container ([`is_container`]), the only kind that can be a boss cache.
    container: bool,
    lock: Option<Option<u8>>,
    /// Who looted this stash this cycle: accounts (rc76), else characters (`PlayerId`; `OPENHL_DUNGEON_GOODS=0`).
    looted_by: HashSet<u64>,
    /// A cache someone took this cycle.
    taken: bool,
}

/// A moving part (`shared::movers`: HL's `BP_ControlledObjects`, `BP_RaiseActors`,
/// `BP_GM_PullPlatform`): its replicated motion and the level colliders it drives.
struct MoverRt {
    def: shared::movers::Mover,
    state: WorldReact,
    /// Indices into `DWorld::pieces` whose solving starts it (Controlled / Raise).
    triggers: Vec<usize>,
    /// Pull: its Accio rings' placed positions (they ride along).
    rings: Vec<Vec3>,
    /// Its level colliders (entity, placed position), kinematic once found.
    colliders: Vec<(Entity, Vec3)>,
    found: bool,
}

/// One replicated piece (spawned once, updated on change).
#[derive(Default)]
struct Net {
    entity: Option<Entity>,
    dirty: bool,
}

pub struct DWorld {
    pub key: String,
    layer: u32,
    room: RoomId,
    pub band: u8,
    doors: Vec<(SpellDoor, Net)>,
    burnables: Vec<(Burnable, Net)>,
    braziers: Vec<(Brazier, Net)>,
    clusters: Vec<Vec<usize>>,
    pieces: Vec<(Piece, Net)>,
    movers: Vec<(MoverRt, Net)>,
    /// Loose moths (HL `BP_Moth`): position, taken this cycle.
    moths: Vec<(Vec3, bool)>,
    /// Moths each wand (`PlayerId`) is leading.
    carrying: HashMap<u64, u8>,
    gates: Vec<(Gate, Net)>,
    chests: Vec<(Chest, Net)>,
    boss_spots: Vec<Vec3>,
    /// `dungeon.guardian_cache`: a bossless dungeon's final volume, whose clearing opens its guardian's cache (the
    /// chest nearest it, a boss cache); `None`: HL's boss guards the caches, or no chest is near enough.
    guardian: Option<Vec3>,
    pub cycle: u32,
    /// Economy Stage A: when this cycle began (Unix s), the daily purse's cycle id (it survives a
    /// restart's reset of `cycle` to 0 without matching an older claim).
    pub opened_at: i64,
    pub boss_down: bool,
    occupants: usize,
    empty_since: Option<f32>,
}

/// Every dungeon world whose objects are loaded, by world key.
#[derive(Resource)]
pub struct DungeonWorlds {
    pub worlds: HashMap<String, DWorld>,
    pub cfg: LootConfig,
    /// Instances waiting for their `objects.json` parse.
    pending: HashSet<String>,
    /// `/dungeon loot <player>`: players whose queued chest uses skip the reach and padlock checks
    /// (admin / headless tests), cleared by the next `chests` pass.
    pub(crate) reach_any: HashSet<Entity>,
    /// rc152: worlds whose objects are being parsed on a thread ([`load_worlds`]; `Mutex`: a
    /// `Receiver` is not `Sync`).
    parsing: HashMap<String, std::sync::Mutex<std::sync::mpsc::Receiver<DWorld>>>,
}

impl DungeonWorlds {
    /// rc149 (the quest guide's dungeon-chest waypoint): in world `key`, the chests none of `looters` (account, character)
    /// has looted this cycle that open now (no padlock, not a cache someone took, not a boss cache while its guardian lives).
    pub fn open_chests(&self, key: &str, looters: &[u64]) -> Vec<Vec3> {
        let Some(w) = self.worlds.get(key) else { return vec![] };
        w.chests.iter().filter(|(c, _)| c.lock.is_none() && !(c.cache && c.taken) && !(c.boss && !w.boss_down) && !looters.iter().any(|l| c.looted_by.contains(l))).map(|(c, _)| c.pos).collect()
    }

    /// M08 (`dungeons::unload_idle`): drops `key`'s puzzle/chest state and despawns its
    /// replicated objects. The number despawned.
    pub fn forget(&mut self, key: &str, commands: &mut Commands) -> usize {
        self.pending.remove(key);
        self.parsing.remove(key);
        let Some(w) = self.worlds.remove(key) else { return 0 };
        let nets = w.doors.iter().map(|x| &x.1).chain(w.burnables.iter().map(|x| &x.1)).chain(w.braziers.iter().map(|x| &x.1)).chain(w.pieces.iter().map(|x| &x.1)).chain(w.movers.iter().map(|x| &x.1)).chain(w.gates.iter().map(|x| &x.1)).chain(w.chests.iter().map(|x| &x.1));
        let mut n = 0;
        for e in nets.filter_map(|n| n.entity) {
            commands.entity(e).try_despawn();
            n += 1;
        }
        n
    }
}

#[cfg(test)]
impl DungeonWorlds {
    /// The econ sim: these worlds under `cfg`.
    pub(crate) fn test_new(worlds: Vec<DWorld>, cfg: LootConfig) -> Self {
        DungeonWorlds { worlds: worlds.into_iter().map(|w| (w.key.clone(), w)).collect(), cfg, pending: HashSet::new(), reach_any: HashSet::new(), parsing: HashMap::new() }
    }
}

impl Default for DungeonWorlds {
    fn default() -> Self {
        DungeonWorlds { worlds: HashMap::new(), cfg: LootConfig::load_or_default(), pending: HashSet::new(), reach_any: HashSet::new(), parsing: HashMap::new() }
    }
}

/// `PlayerId`s currently inside a dungeon (and which): the Overland's own spell ↔ world modules
/// skip their hits (a dungeon's frame overlaps the castle's coordinates), and this module resolves
/// a hit's world from it.
#[derive(Resource, Default)]
pub struct DungeonPresence(pub HashMap<u64, String>);

impl DungeonPresence {
    /// Is this caster inside a dungeon (so an Overland object must ignore its spell)?
    pub fn in_dungeon(&self, caster: u64) -> bool {
        self.0.contains_key(&caster)
    }
}

/// Spell-effect scoping (`SpellFx` / `UtilityFx`): which world each body is in and which peers are
/// in each dungeon, refreshed every frame by [`occupancy`]. A process-wide table (not a resource)
/// so `combat`'s many send sites, some deep in helper functions, can ask without new parameters.
#[derive(Default)]
struct FxScope {
    world_of: HashMap<u64, String>,
    peers: HashMap<String, Vec<lightyear::prelude::PeerId>>,
    in_dungeons: Vec<lightyear::prelude::PeerId>,
}

static FX_SCOPE: std::sync::LazyLock<std::sync::RwLock<FxScope>> = std::sync::LazyLock::new(Default::default);

/// Who should see an effect caused by body `id` (a `PlayerId`): inside a dungeon, only the peers
/// in that dungeon; in the Overland, everyone who isn't in a dungeon (a dungeon's frame overlaps
/// the castle's coordinates, so its flashes must not draw there, and vice versa).
pub fn fx_target(id: u64) -> NetworkTarget {
    let s = FX_SCOPE.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    match s.world_of.get(&id) {
        Some(k) => NetworkTarget::Only(s.peers.get(k).map(|v| v.iter().copied().collect()).unwrap_or_default()),
        None if s.in_dungeons.is_empty() => NetworkTarget::All,
        None => NetworkTarget::AllExcept(s.in_dungeons.iter().copied().collect()),
    }
}

/// [`fx_target`] for a spell event: its caster, else (a caster-less impact) its target.
pub fn fx_scope(fx: &shared::combat::SpellFx) -> NetworkTarget {
    fx_target(if fx.caster != 0 { fx.caster } else { fx.target.unwrap_or(0) })
}

/// `ObjectUseRequest`s `collectibles` didn't recognise (dungeon chests): (player entity, object id).
#[derive(Resource, Default)]
pub struct DungeonUses(pub Vec<(Entity, String)>);

/// Keeps `DungeonWorlds::cfg` equal to the `dungeon.loot` property (live `/prop set`).
fn follow_loot(mut dw: ResMut<DungeonWorlds>, mut rev: Local<Option<u64>>) {
    let now = shared::props::revision();
    if rev.replace(now) == Some(now) {
        return;
    }
    let cfg = LootConfig::load_or_default();
    if cfg != dw.cfg {
        dw.cfg = cfg;
    }
}

/// Admin console lines (`/dungeon ...`).
#[derive(Resource, Default)]
pub struct DungeonCommands(pub Vec<String>);

/// rc80: `/dungeon reach <player>` asks (player names), answered by [`reach_report`].
#[derive(Resource, Default)]
pub struct DungeonReach(pub Vec<String>);

pub struct DungeonWorldPlugin;

impl Plugin for DungeonWorldPlugin {
    fn build(&self, app: &mut App) {
        if let Some(line) = dungeon_loot::import_legacy_file() {
            warn!("{line}");
        }
        let cfg = LootConfig::load_or_default();
        info!("dungeons: open-world rules on (loot table: {} bands, reset after {:.0} s empty, Contested PvP)", cfg.bands.len(), cfg.reset_secs);
        app.insert_resource(DungeonWorlds { worlds: HashMap::new(), cfg, pending: HashSet::new(), reach_any: HashSet::new(), parsing: HashMap::new() })
            .init_resource::<DungeonPresence>()
            .init_resource::<DungeonUses>()
            .init_resource::<DungeonCommands>()
            .init_resource::<DungeonReach>()
            .add_systems(
                Update,
                (follow_loot, load_worlds, occupancy, spells, moths, drive_gates, chests, boss_events, contested_pvp, commands_in, reach_report, replicate, door_colliders)
                    .chain()
                    .after(crate::dungeons::poll_instance_builds),
            )
            // Moving parts: the kinematic colliders follow the motion every physics tick (before
            // tnua reads the floor a rider stands on).
            .add_systems(FixedUpdate, drive_movers)
            // The jail (`jail.*`): requests from the console / plugins, then where each sentence
            // puts its player (after `advance`, so a just-finished transit is seen settled).
            .init_resource::<crate::dungeons::JailRequests>()
            .add_systems(Update, (crate::dungeons::jail_requests, crate::dungeons::enforce_jail).chain().after(commands_in).after(crate::dungeons::advance));
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

fn tf_of(v: Option<&Value>) -> Option<Transform> {
    let t: Vec<f32> = v?.as_array()?.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
    parse_tf(&t)
}

/// G39: the bind-pose bounds (min, max; metres, the mesh's own frame) of a glTF binary's
/// `POSITION` accessors — glTF requires `min`/`max` on them, so only the JSON chunk is read.
fn glb_bounds(path: &Path) -> Option<(Vec3, Vec3)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 20];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"glTF" || &head[16..20] != b"JSON" {
        return None;
    }
    let len = u32::from_le_bytes(head[12..16].try_into().ok()?) as usize;
    let mut json = vec![0u8; len.min(64 << 20)];
    f.read_exact(&mut json).ok()?;
    glb_json_bounds(&serde_json::from_slice(&json).ok()?)
}

fn glb_json_bounds(j: &Value) -> Option<(Vec3, Vec3)> {
    let v3 = |a: &Value| -> Option<Vec3> {
        let a = a.as_array()?;
        Some(Vec3::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32))
    };
    let accessors = j.get("accessors")?.as_array()?;
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for prim in j.get("meshes")?.as_array()?.iter().filter_map(|m| m.get("primitives")?.as_array()).flatten() {
        let Some(a) = prim.pointer("/attributes/POSITION").and_then(Value::as_u64).and_then(|i| accessors.get(i as usize)) else { continue };
        if let (Some(mn), Some(mx)) = (a.get("min").and_then(v3), a.get("max").and_then(v3)) {
            lo = lo.min(mn);
            hi = hi.max(mx);
        }
    }
    (lo.x <= hi.x).then_some((lo, hi))
}

/// G39: a box (full size, world transform) covering a skeletal part's bind pose: the mesh bounds
/// placed by the part's own transform (scale baked into the size). Thin walls get a 0.3 m minimum
/// so a fast body can't tunnel through a 13 cm slab.
fn bounds_box(lo: Vec3, hi: Vec3, part: Transform) -> (Vec3, Transform) {
    let size = ((hi - lo) * part.scale.abs()).max(Vec3::splat(0.3));
    let center = part.transform_point((lo + hi) * 0.5);
    (size, Transform { translation: center, rotation: part.rotation, scale: Vec3::ONE })
}

/// Single-link clusters of points within `link` of each other.
pub fn clusters(points: &[Vec3], link: f32) -> Vec<Vec<usize>> {
    let mut group: Vec<usize> = (0..points.len()).collect();
    fn root(g: &mut [usize], mut i: usize) -> usize {
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    for i in 0..points.len() {
        for j in i + 1..points.len() {
            if points[i].distance(points[j]) <= link {
                let (a, b) = (root(&mut group, i), root(&mut group, j));
                group[a] = b;
            }
        }
    }
    let mut by: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..points.len() {
        let r = root(&mut group, i);
        by.entry(r).or_default().push(i);
    }
    let mut out: Vec<Vec<usize>> = by.into_values().collect();
    out.sort();
    out
}

/// Which door each brazier cluster gates: the nearest door within [`GATE_LINK_M`]
/// (horizontally, within a storey) of the cluster's centre that isn't already gated or padlocked.
/// Returns (door index, cluster index) pairs.
pub fn link_gates(braziers: &[Vec3], clusters: &[Vec<usize>], doors: &[(Vec3, bool)]) -> Vec<(usize, usize)> {
    let mut taken: HashSet<usize> = doors.iter().enumerate().filter(|(_, d)| d.1).map(|(i, _)| i).collect();
    let mut out = vec![];
    for (ci, c) in clusters.iter().enumerate() {
        let centre = c.iter().map(|&i| braziers[i]).sum::<Vec3>() / c.len().max(1) as f32;
        let best = doors
            .iter()
            .enumerate()
            .filter(|(i, d)| !taken.contains(i) && (d.0.y - centre.y).abs() < 6.0)
            .map(|(i, d)| (i, d.0.with_y(0.0).distance(centre.with_y(0.0))))
            .filter(|(_, dist)| *dist <= GATE_LINK_M.get())
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((i, _)) = best {
            taken.insert(i);
            out.push((i, ci));
        }
    }
    out
}

/// Parses one dungeon's `objects.json` into its puzzle pieces and chests.
fn parse_world(key: &str, dir: &Path, v: &Value, layer: u32, room: RoomId, band: u8, boss_spots: Vec<Vec3>, guardian: Option<Vec3>) -> DWorld {
    let root = dir.join(v.get("asset_root").and_then(Value::as_str).unwrap_or("../../.."));
    let skeletal_glb = |name: &str| v.pointer(&format!("/skeletal/{name}/glb")).and_then(Value::as_str).map(|g| root.join(g));
    let mut doors = vec![];
    let mut burnables = vec![];
    let mut braziers = vec![];
    let mut gate_cands: Vec<(String, Vec3, Option<Option<u8>>, Vec<(PathBuf, Transform)>)> = vec![];
    let mut chests = vec![];
    let mut pieces: Vec<(Piece, Vec<String>)> = vec![];
    let mut moths = vec![];
    let mut door_links: HashMap<String, Vec<String>> = HashMap::new();
    let ids: HashSet<&str> = v.get("objects").and_then(Value::as_array).into_iter().flatten().filter_map(|o| o.get("id").and_then(Value::as_str)).collect();
    // Moving parts (`shared::movers`): what they move comes partly from the level (attached static
    // meshes), so its `level.json` is read, only when the tier has one.
    let has_movers = shared::movers::on() && v.get("objects").and_then(Value::as_array).into_iter().flatten().any(|o| o.get("class").and_then(Value::as_str).is_some_and(shared::movers::is_mover_class));
    let level: Option<Value> = has_movers.then(|| std::fs::read(dir.join("level.json")).ok().and_then(|b| serde_json::from_slice(&b).ok())).flatten();
    let mover_defs = if has_movers { shared::movers::parse(v, level.as_ref()) } else { vec![] };
    // Rings and docks of pull platforms are the platform's, not door pieces; raisers are movers.
    let mover_owned: HashSet<String> = mover_defs.iter().filter(|m| m.kind == shared::movers::MoverKind::Pull).flat_map(|m| m.triggers.iter().chain(&m.docks).cloned()).collect();
    let mover_triggers: HashSet<String> = mover_defs.iter().filter(|m| m.kind != shared::movers::MoverKind::Pull).flat_map(|m| m.triggers.iter().cloned()).collect();
    for o in v.get("objects").and_then(Value::as_array).into_iter().flatten() {
        let (Some(id), Some(family), Some(t)) = (o.get("id").and_then(Value::as_str), o.get("family").and_then(Value::as_str), tf_of(o.get("t"))) else { continue };
        let parts: Vec<&Value> = o.get("parts").and_then(Value::as_array).into_iter().flatten().collect();
        let part = |n: &str| parts.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(n)).copied();
        let links = || puzzles::refs(o.pointer("/params/hl")).into_iter().filter(|r| r != id && ids.contains(r.as_str())).collect::<Vec<_>>();
        let class = o.get("class").and_then(Value::as_str).unwrap_or("");
        let movers_own = has_movers && (shared::movers::is_mover_class(class) || mover_owned.contains(id));
        if let Some(kind) = o.pointer("/params/puzzle/kind").and_then(Value::as_str).and_then(|k| PieceKind::from_export(k, class)).filter(|_| !movers_own) {
            pieces.push((Piece { id: id.to_owned(), kind, pos: t.translation, solved: false }, links()));
        }
        if o.pointer("/params/lumos/role").and_then(Value::as_str) == Some("moth") {
            moths.push((t.translation, false));
        }
        if matches!(family, "spell_door" | "door" | "gate") {
            door_links.insert(id.to_owned(), links());
        }
        match family {
            "spell_door" => {
                let Some(sp) = o.pointer("/params/spell_door") else { continue };
                if let Some(d) = crate::spelldoors::parse_spell_door(id, t, &parts, sp) {
                    // G39: no level colliders to lift (skeletal jail doors / trick walls): block with
                    // the moving pieces' own bounds instead, else the gate never sealed anything.
                    let shut_boxes: Vec<(Vec3, Transform)> = if d.level_parts.is_empty() {
                        sp.get("pieces")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|pc| part(pc.get("part")?.as_str()?))
                            .filter_map(|p| {
                                let glb = skeletal_glb(p.get("skeletal")?.as_str()?)?;
                                let (lo, hi) = glb_bounds(&glb)?;
                                Some(bounds_box(lo, hi, tf_of(p.get("t"))?))
                            })
                            .collect()
                    } else {
                        vec![]
                    };
                    let moth_slots = o.pointer("/params/hl").and_then(Value::as_object).map_or(0, |m| m.keys().filter(|k| k.starts_with("MothTarget")).count()) as u8;
                    let moth_slots = if d.trigger == "moth" { moth_slots.clamp(1, 3) } else { 0 };
                    doors.push((SpellDoor { id: d.id, revelio: d.revelio, trigger: d.trigger, needs: vec![], moth_slots, moths_in: 0, center: d.center, across: d.across, level_parts: d.level_parts, open: false, side: 1.0, colliders_off: false, shut_boxes, blockers: vec![] }, Net { entity: None, dirty: true }));
                }
            }
            "burnable" => {
                let pts: Vec<Vec3> = parts.iter().filter(|p| p.get("mesh").is_some() && p.get("visible").and_then(Value::as_bool) != Some(false)).filter_map(|p| tf_of(p.get("t")).map(|t| t.translation)).collect();
                let center = if pts.is_empty() { t.translation } else { pts.iter().sum::<Vec3>() / pts.len() as f32 };
                let radius = (pts.iter().map(|p| p.distance(center)).fold(0.0f32, f32::max) + 1.0).clamp(0.5, 8.0);
                let level_parts = parts.iter().filter(|p| p.get("in_level").and_then(Value::as_bool) == Some(true)).filter_map(|p| tf_of(p.get("level_t"))).collect();
                let def = ReactDef::from_json("burnable", o.pointer("/params/react"));
                burnables.push((Burnable { id: id.to_owned(), center, radius, def, level_parts, state: WorldReact::default(), colliders_off: false }, Net::default()));
            }
            "brazier" => braziers.push((Brazier { id: id.to_owned(), pos: t.translation, lit: false }, Net::default())),
            "door" | "gate" => {
                let leaf_names: Vec<String> = if family == "door" {
                    vec![o.pointer("/params/door/leaf").and_then(Value::as_str).unwrap_or("DoorMesh").to_owned()]
                } else {
                    parts.iter().filter(|p| p.get("mesh").is_some()).filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_owned)).collect()
                };
                // Frameless doors' closed leaf (`shared::worldcol::door_leaf_closed_fix`).
                let fix = (family == "door").then(|| shared::worldcol::door_leaf_closed_fix(o.get("params"))).flatten();
                let leaf = leaf_names
                    .iter()
                    .filter_map(|n| {
                        let p = part(n)?;
                        let tf = tf_of(p.get("t"))?;
                        let tf = fix.map_or(tf, |fix| shared::worldcol::door_leaf_closed_world(&t, &tf, fix));
                        Some((root.join("meshes").join(format!("{}.json", p.get("mesh")?.as_str()?)), tf))
                    })
                    .collect();
                gate_cands.push((id.to_owned(), t.translation, shared::locks::initial_lock(o.get("params")), leaf));
            }
            "chest" => {
                let lock = shared::locks::initial_lock(o.get("params"));
                let container = is_container(class);
                let boss = container && boss_spots.iter().any(|b| b.distance(t.translation) <= BOSS_CACHE_M.get());
                chests.push((Chest { id: id.to_owned(), pos: t.translation, cache: boss || lock.is_some(), boss, container, lock, looted_by: HashSet::new(), taken: false }, Net::default()));
            }
            _ => {}
        }
    }
    let bpos: Vec<Vec3> = braziers.iter().map(|(b, _)| b.pos).collect();
    let clusters = clusters(&bpos, CLUSTER_M.get());
    let links = link_gates(&bpos, &clusters, &gate_cands.iter().map(|g| (g.1, g.2.is_some())).collect::<Vec<_>>());
    // Puzzle pieces → doors (HL's references first, then the nearest-door rule).
    let puzzle_doors: Vec<usize> = (0..doors.len()).filter(|&i| matches!(doors[i].0.trigger.as_str(), "moth" | "puzzle")).collect();
    let mut door_in: Vec<puzzles::DoorIn> = puzzle_doors
        .iter()
        .map(|&i| puzzles::DoorIn { id: doors[i].0.id.clone(), pos: doors[i].0.center, puzzle: true, taken: false, links: door_links.get(&doors[i].0.id).cloned().unwrap_or_default() })
        .collect();
    door_in.extend(gate_cands.iter().enumerate().map(|(i, g)| puzzles::DoorIn { id: g.0.clone(), pos: g.1, puzzle: false, taken: g.2.is_some() || links.iter().any(|l| l.0 == i), links: door_links.get(&g.0).cloned().unwrap_or_default() }));
    // Switches that start a mover drive it, not the nearest door.
    let free: Vec<usize> = (0..pieces.len()).filter(|&i| !mover_triggers.contains(&pieces[i].0.id)).collect();
    let piece_in: Vec<puzzles::PieceIn> = free.iter().map(|&i| puzzles::PieceIn { id: pieces[i].0.id.clone(), pos: pieces[i].0.pos, links: pieces[i].1.clone() }).collect();
    let mut assigned = vec![None; pieces.len()];
    for (k, a) in puzzles::assign(&piece_in, &door_in).into_iter().enumerate() {
        assigned[free[k]] = a;
    }
    let mut gate_pieces: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut from_hl = 0;
    for (pi, a) in assigned.iter().enumerate() {
        let Some((di, hl)) = *a else { continue };
        from_hl += hl as usize;
        if di < puzzle_doors.len() {
            doors[puzzle_doors[di]].0.needs.push(pi);
        } else {
            gate_pieces.entry(di - puzzle_doors.len()).or_default().push(pi);
        }
    }
    if !pieces.is_empty() {
        info!("dungeon {key}: {} puzzle piece(s), {} linked to a door ({from_hl} from HL's own references), {} moth(s)", pieces.len(), assigned.iter().flatten().count(), moths.len());
    }
    let mut gates = vec![];
    for (i, (id, pos, lock, leaf)) in gate_cands.into_iter().enumerate() {
        let why = match (lock, links.iter().find(|l| l.0 == i), gate_pieces.remove(&i)) {
            (Some(l), _, _) => GateWhy::Lock(l),
            (None, Some((_, c)), _) => GateWhy::Braziers(*c),
            (None, None, Some(v)) => GateWhy::Pieces(v),
            (None, None, None) => continue,
        };
        gates.push((Gate { id, pos, why, leaf, unlocked: false, open: false, last_near: 0.0, blockers: vec![] }, Net { entity: None, dirty: true }));
    }
    // Doors and pieces replicate their closed / unsolved state at once, so a client sees the
    // change (and plays the opening) instead of a door that is "already open on first sight".
    let pieces: Vec<(Piece, Net)> = pieces.into_iter().map(|(p, _)| (p, Net { entity: None, dirty: true })).collect();
    let placed = |id: &str| v.get("objects").and_then(Value::as_array).into_iter().flatten().find(|o| o.get("id").and_then(Value::as_str) == Some(id)).and_then(|o| tf_of(o.get("t"))).map(|t| t.translation);
    let movers: Vec<(MoverRt, Net)> = mover_defs
        .into_iter()
        .map(|def| {
            let triggers = pieces.iter().enumerate().filter(|(_, (p, _))| def.triggers.contains(&p.id)).map(|(i, _)| i).collect();
            let rings = if def.kind == shared::movers::MoverKind::Pull { def.triggers.iter().filter_map(|r| placed(r)).collect() } else { vec![] };
            // Replicated at once: a raiser's members start lowered on every client.
            (MoverRt { def, state: WorldReact::default(), triggers, rings, colliders: vec![], found: false }, Net { entity: None, dirty: true })
        })
        .collect();
    if !movers.is_empty() {
        let kinds: Vec<String> = movers.iter().map(|(m, _)| format!("{:?} {} ({} switch(es), {} collider(s), {} level part(s), {} object(s))", m.def.kind, m.def.id, m.triggers.len().max(m.rings.len()), m.def.colliders.len(), m.def.level_parts.len(), m.def.objects.len())).collect();
        info!("dungeon {key}: {} mover(s): {}", movers.len(), kinds.join("; "));
    }
    let guardian = if boss_spots.is_empty() { guard_nearest(key, &mut chests, guardian) } else { None };
    // A boss with no chest within reach still guards one: the chest nearest it.
    if !chests.iter().any(|(c, _)| c.boss) {
        guard_nearest(key, &mut chests, boss_spots.first().copied());
    }
    DWorld { key: key.to_owned(), layer, room, band, doors, burnables, braziers, clusters, pieces, movers, moths, carrying: HashMap::new(), gates, chests, boss_spots, guardian, cycle: 0, opened_at: crate::store::now(), boss_down: false, occupants: 0, empty_since: None }
}

/// `dungeon.guardian_cache`: the chest nearest `spot` (the final volume of a dungeon with no boss) becomes its
/// guardian's cache (a boss cache), however far it stands: every dungeon with a container has one. [`CACHE_AT`]
/// names the chest where the nearest one stands badly. Returns `spot` when one did.
fn guard_nearest(key: &str, chests: &mut [(Chest, Net)], spot: Option<Vec3>) -> Option<Vec3> {
    let spot = spot?;
    let named = CACHE_AT.iter().find(|c| c.0 == key).map(|c| c.1);
    let pick = match named.and_then(|id| chests.iter().position(|(c, _)| c.id == id)) {
        Some(i) => &mut chests[i].0,
        None => {
            // A container, unless the nearest stands a whole wing away (Pensieve_Tomb_2's arena holds only statues).
            let near = |only: bool| chests.iter().enumerate().filter(|(_, (c, _))| c.container || !only).min_by(|a, b| a.1.0.pos.distance_squared(spot).total_cmp(&b.1.0.pos.distance_squared(spot))).map(|(i, (c, _))| (i, c.pos.distance(spot)));
            let i = near(true).filter(|(_, d)| *d <= CACHE_FAR_M).or_else(|| near(false))?.0;
            &mut chests[i].0
        }
    };
    pick.cache = true;
    pick.boss = true;
    Some(spot)
}

/// Beyond this from the fight (m) a container is no longer its cache: the nearest stash of any kind is.
const CACHE_FAR_M: f32 = 150.0;

/// Guardian's caches placed by hand where the nearest-chest rule lands badly: (world key, chest id, the centre of the
/// volume that guards it, when that is not the final volume).
const CACHE_AT: &[(&str, &str, Option<Vec3>)] = &[
    // The final volume is two snipers; the Accromantula's arena is the fight. Its medium chest, ~27 m from the arena.
    ("Cav_Dungeon_03", "Sub_Cav_Dungeon_03_Tech:BP_M_Container_0", Some(Vec3::new(22.12, -0.42, 61.03))),
    // The nearest chest to the final fight (63 m) is nearer the arrival (58 m); this one is 69 m from the fight, 101 m in.
    ("Castle_Dungeon_19", "Sub_Castle_Dungeon_19_Tech:BP_M_Container2_5", None),
];

/// [`CACHE_AT`]: the volume guarding `key`'s cache, when it is not the final volume.
fn guardian_override(key: &str) -> Option<Vec3> {
    CACHE_AT.iter().find(|c| c.0 == key).and_then(|c| c.2)
}

/// A real container (HL's chests and bags). Every actor with a loot drop is exported as a "chest": also corpses, egg
/// sacs, Moonstone nodes and Tomb Protector statues, which stay plain stashes and never become a boss cache.
fn is_container(class: &str) -> bool {
    (class.contains("Container") || class.contains("Chest")) && !class.contains("Corpse")
}

/// The econ sim and tests: a dungeon world with only chests, `(id, position, cache)`.
#[cfg(test)]
pub(crate) fn test_world(key: &str, band: u8, chests: &[(&str, Vec3, bool)]) -> DWorld {
    let room: RoomId = serde_json::from_str("0").expect("room id");
    let chests = chests.iter().map(|(id, pos, cache)| (Chest { id: (*id).to_owned(), pos: *pos, cache: *cache, boss: false, container: true, lock: None, looted_by: HashSet::new(), taken: false }, Net::default())).collect();
    DWorld {
        key: key.to_owned(),
        layer: 0,
        room,
        band,
        doors: vec![],
        burnables: vec![],
        braziers: vec![],
        clusters: vec![],
        pieces: vec![],
        movers: vec![],
        moths: vec![],
        carrying: HashMap::new(),
        gates: vec![],
        chests,
        boss_spots: vec![],
        guardian: None,
        cycle: 0,
        opened_at: 1_000,
        boss_down: false,
        occupants: 0,
        empty_since: None,
    }
}

#[cfg(test)]
impl DWorld {
    /// The econ sim: the dungeon stood empty long enough (a new cycle at `opened_at`).
    pub(crate) fn test_reset(&mut self, opened_at: i64) {
        self.reset();
        self.opened_at = opened_at;
    }

    /// The econ sim: chest `id` is the boss's cache, and the boss fell this cycle.
    pub(crate) fn test_boss(&mut self, id: &str) {
        for (c, _) in &mut self.chests {
            if c.id == id {
                c.boss = true;
                c.cache = true;
            }
        }
        self.boss_down = true;
    }
}

fn load_worlds(
    mut dw: ResMut<DungeonWorlds>,
    instances: Res<DungeonInstances>,
    mut rooms: ResMut<DungeonRooms>,
    mut alloc: ResMut<RoomAllocator>,
    enemies: Option<Res<crate::enemies::Enemies>>,
) {
    // rc152 (`OPENHL_DUNGEON_PACED`): parsed on a thread (GobMine_Dungeon_06's movers took
    // 70-103 ms on the main thread, a hitch for everyone); added the frame it arrives.
    let paced = crate::dungeons::paced_enabled();
    let arrived: Vec<(String, DWorld)> = dw
        .parsing
        .iter()
        .filter_map(|(k, rx)| rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv().ok().map(|w| (k.clone(), w)))
        .collect();
    for (key, w) in arrived {
        dw.parsing.remove(&key);
        if instances.ready_worlds().any(|(k, l, _)| k == key && l == w.layer) {
            add_world(&mut dw, w);
        }
    }
    for (key, layer, dir) in instances.ready_worlds() {
        if dw.worlds.contains_key(key) || dw.parsing.contains_key(key) {
            continue;
        }
        if !crate::objcache::ready(dir) {
            dw.pending.insert(key.to_owned());
            continue;
        }
        dw.pending.remove(key);
        let room = rooms.room(key, &mut alloc);
        let band = dw.cfg.band_of(key);
        let bosses = enemies.as_ref().map(|e| e.boss_spots(key)).unwrap_or_default();
        let guardian = enemies.as_ref().filter(|_| bosses.is_empty() && dungeon_loot::GUARDIAN_CACHE.get()).and_then(|e| e.guardian_spot(key, instances.arrival_of(key))).map(|g| guardian_override(key).unwrap_or(g));
        let v = crate::objcache::get(dir);
        let key = key.to_owned();
        let (k, dir) = (key.clone(), dir.to_owned());
        let parse = move || {
            let key = k;
            let t0 = std::time::Instant::now();
            let mut w = match v {
                Some(v) => parse_world(&key, &dir, &v, layer, room, band, bosses, guardian),
                None => parse_world(&key, &dir, &Value::Null, layer, room, band, bosses, guardian),
            };
            // The Room of Requirement is a plain shared room: its placed chests stay shut (no loot).
            if crate::dungeons::is_room_of_requirement(&key) {
                plain_room(&mut w);
            }
            let lock_gates = w.gates.iter().filter(|g| matches!(g.0.why, GateWhy::Lock(_))).count();
            info!(
                "dungeon {key}: T{band}, {} spell door(s) ({} Revelio), {} web(s) / vine(s), {} brazier(s) in {} puzzle(s), {} gate(s) ({} padlocked, {} brazier-locked), {} chest(s) ({} cache(s), {} boss), {} boss spawn(s) (read in {:.1} ms)",
                w.doors.len(),
                w.doors.iter().filter(|d| d.0.revelio).count(),
                w.burnables.len(),
                w.braziers.len(),
                w.clusters.len(),
                w.gates.len(),
                lock_gates,
                w.gates.len() - lock_gates,
                w.chests.len(),
                w.chests.iter().filter(|c| c.0.cache).count(),
                w.chests.iter().filter(|c| c.0.boss).count(),
                w.boss_spots.len(),
                t0.elapsed().as_secs_f32() * 1000.0
            );
            w
        };
        if !paced {
            let w = parse();
            add_world(&mut dw, w);
            continue;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let name = format!("dungeon-objects-{key}");
        match std::thread::Builder::new().name(name).spawn(move || {
            let _ = tx.send(parse());
        }) {
            Ok(_) => {
                dw.parsing.insert(key, std::sync::Mutex::new(rx));
            }
            Err(e) => warn!("dungeon {key}: can't start its objects thread: {e}"),
        }
    }
}

/// [`load_worlds`]: a parsed world joins the loaded ones.
fn add_world(dw: &mut DungeonWorlds, w: DWorld) {
    dw.worlds.insert(w.key.clone(), w);
}

/// The Room of Requirement as a plain room (`dungeons::is_room_of_requirement`): no chests (they
/// stay as HL's scenery, nobody can open them) and no boss caches. Its doors and puzzle pieces
/// stay, so nothing that blocks a way through stays shut.
fn plain_room(w: &mut DWorld) {
    if !w.chests.is_empty() {
        info!("dungeon {}: Room of Requirement: {} chest(s) left closed (a plain room, no loot)", w.key, w.chests.len());
    }
    w.chests.clear();
    w.boss_spots.clear();
    w.guardian = None;
}

// ---------------------------------------------------------------------------
// Occupancy and reset
// ---------------------------------------------------------------------------

impl DWorld {
    fn reset(&mut self) {
        for (d, n) in &mut self.doors {
            if d.open {
                d.open = false;
                n.dirty = true;
            }
        }
        for (b, n) in &mut self.burnables {
            if b.state.burn_since != 0 {
                b.state = WorldReact { revision: b.state.revision + 1, ..default() };
                n.dirty = true;
            }
        }
        for (b, n) in &mut self.braziers {
            if b.lit {
                b.lit = false;
                n.dirty = true;
            }
        }
        for (d, _) in &mut self.doors {
            d.moths_in = 0;
        }
        for (p, n) in &mut self.pieces {
            if p.solved {
                p.solved = false;
                n.dirty = true;
            }
        }
        for m in &mut self.moths {
            m.1 = false;
        }
        // Moving parts go back to where HL places them (raisers lowered, platforms at their dock).
        for (m, n) in &mut self.movers {
            if m.state.move_since != 0 {
                m.state = WorldReact { revision: m.state.revision + 1, ..default() };
                n.dirty = true;
            }
        }
        self.carrying.clear();
        for (g, n) in &mut self.gates {
            g.unlocked = false;
            g.open = false;
            n.dirty = true;
        }
        for (c, n) in &mut self.chests {
            c.looted_by.clear();
            if c.taken {
                c.taken = false;
                n.dirty = true;
            }
        }
        self.cycle += 1;
        self.opened_at = crate::store::now();
        self.boss_down = false;
        info!("dungeon {}: reset (empty); cycle {}", self.key, self.cycle);
    }

    /// Are all braziers of cluster `c` lit?
    fn cluster_lit(&self, c: usize) -> bool {
        self.clusters.get(c).is_some_and(|ix| ix.iter().all(|&i| self.braziers[i].0.lit))
    }

    /// A padlocked gate's (position, Alohomora level, still locked) — `crate::locks`.
    pub fn lock_of(&self, id: &str) -> Option<(Vec3, Option<u8>, bool)> {
        let (g, _) = self.gates.iter().find(|(g, _)| g.id == id)?;
        let GateWhy::Lock(level) = g.why else { return None };
        Some((g.pos, level, !g.unlocked))
    }

    /// Alohomora worked on a padlocked gate: unlocked for everyone until the reset.
    pub fn unlock(&mut self, id: &str) {
        if let Some((g, n)) = self.gates.iter_mut().find(|(g, _)| g.id == id) {
            g.unlocked = true;
            n.dirty = true;
            info!("dungeon {}: {} unlocked (Alohomora)", self.key, g.id);
        }
    }

    /// A padlocked chest's (position, Alohomora level) — per player, like the Overland's.
    pub fn chest_lock(&self, id: &str) -> Option<(Vec3, Option<u8>)> {
        let (c, _) = self.chests.iter().find(|(c, _)| c.id == id)?;
        c.lock.map(|l| (c.pos, l))
    }
}

fn occupancy(
    time: Res<Time<Real>>,
    mut dw: ResMut<DungeonWorlds>,
    mut presence: ResMut<DungeonPresence>,
    players: Query<(&PlayerId, &PlayerWorld), With<crate::ServerPlayer>>,
    everyone: Query<(&PlayerId, &PlayerWorld, Option<&crate::ServerPlayer>, Option<&crate::persist::Persisted>, Option<&crate::ror::RoomHost>)>,
) {
    let now = time.elapsed_secs();
    // Who may see whose spell effects (`fx_target`): every body's world, every dungeon's peers.
    // ror-decor pass: the Room of Requirement scopes by instance (`ror::room_key`), not by world.
    let mut scope = FxScope::default();
    for (pid, w, sp, p, chosen) in &everyone {
        if let PlayerWorld::Dungeon(k) = w {
            let k = &crate::ror::room_key(k, crate::ror::instance_host(chosen, crate::ror::host_id(p, pid.0)));
            scope.world_of.insert(pid.0, k.clone());
            if let Some(sp) = sp {
                scope.peers.entry(k.clone()).or_default().push(sp.peer);
                scope.in_dungeons.push(sp.peer);
            }
        }
    }
    *FX_SCOPE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = scope;
    presence.0.clear();
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (pid, w) in &players {
        if let PlayerWorld::Dungeon(k) = w {
            presence.0.insert(pid.0, k.clone());
            *count.entry(k.as_str()).or_default() += 1;
        }
    }
    let reset_secs = dw.cfg.reset_secs;
    for w in dw.worlds.values_mut() {
        w.occupants = count.get(w.key.as_str()).copied().unwrap_or(0);
        if w.occupants > 0 {
            w.empty_since = None;
            continue;
        }
        let since = *w.empty_since.get_or_insert(now);
        let dirty = w.cycle_dirty();
        if dirty && now - since >= reset_secs {
            w.reset();
            w.empty_since = Some(now);
        }
    }
}

impl DWorld {
    /// Anything to reset (so an untouched empty dungeon doesn't bump its cycle forever).
    pub(crate) fn cycle_dirty(&self) -> bool {
        self.doors.iter().any(|d| d.0.open)
            || self.burnables.iter().any(|b| b.0.state.burn_since != 0)
            || self.braziers.iter().any(|b| b.0.lit)
            || self.pieces.iter().any(|p| p.0.solved)
            || self.movers.iter().any(|m| m.0.state.move_since != 0)
            || self.moths.iter().any(|m| m.1)
            || self.gates.iter().any(|g| g.0.unlocked)
            || self.chests.iter().any(|c| c.0.taken || !c.0.looted_by.is_empty())
            || self.boss_down
    }
}

// ---------------------------------------------------------------------------
// Spells
// ---------------------------------------------------------------------------

fn in_cone(origin: Vec3, dir: Vec3, range: f32, half_deg: f32, p: Vec3) -> bool {
    let d = p - origin;
    let len = d.length();
    len <= range + 1.0 && (len < 0.5 || d.normalize().dot(dir.normalize_or(Vec3::Z)) >= half_deg.to_radians().cos())
}

fn spells(timeline: Res<LocalTimeline>, mut dw: ResMut<DungeonWorlds>, presence: Res<DungeonPresence>, mut hits: MessageReader<WorldSpellHit>, mut cones: MessageReader<WorldSpellCone>, mut pulses: MessageReader<RevelioPulse>) {
    // (world, Incendio impact point, Incendio cone) to light braziers with.
    let mut fire: Vec<(String, Option<Vec3>, Option<(Vec3, Vec3, f32, f32)>)> = vec![];
    let now_tick = timeline.tick().0;
    for h in hits.read() {
        let Some(key) = presence.0.get(&h.caster) else { continue };
        let Some(w) = dw.worlds.get_mut(key) else { continue };
        // HL `BP_GM_PullPlatform`: Accio on one of its rings pulls it to the dock on the caster's
        // side (the bolt flew from there), from wherever it is.
        if h.spell == Spell::Accio {
            for (m, n) in w.movers.iter_mut().filter(|(m, _)| m.def.kind == shared::movers::MoverKind::Pull) {
                let off = m.def.offset(&m.state, now_tick as f32);
                if !m.rings.iter().any(|r| (*r + off).distance(h.pos) <= puzzles::PIECE_HIT_M) {
                    continue;
                }
                let (a, b) = (m.def.a, m.def.b);
                let to = if (b - a).dot(-h.dir) > 0.0 { b } else { a };
                if m.def.rests_at(&m.state, now_tick as f32, to) || (m.state.move_since != 0 && m.state.move_to == to && (now_tick as f32) < m.state.move_until as f32) {
                    continue;
                }
                m.state = m.def.start(&m.state, now_tick, to);
                n.dirty = true;
                info!("dungeon {key}: Accio pulls {} toward {} ({:.1} s)", m.def.id, if to == b { "its far dock" } else { "its home dock" }, (m.state.move_until - m.state.move_since) as f32 / shared::movement::TICK_HZ as f32);
            }
        }
        // Depulso pushes a door open, Accio pulls it shut (HL `DepulsoAccioFlip`).
        let opens = match h.spell {
            Spell::Depulso => Some(true),
            Spell::Accio => Some(false),
            _ => None,
        };
        if let Some(opens) = opens {
            for (d, n) in w.doors.iter_mut().filter(|(d, _)| d.trigger == "depulso" && d.center.distance(h.pos) <= SPELL_REACH_M.get()) {
                if d.open != opens {
                    let fwd = Vec3::Y.cross(d.across);
                    d.side = if h.dir.dot(fwd) >= 0.0 { 1.0 } else { -1.0 };
                    d.open = opens;
                    n.dirty = true;
                    info!("dungeon {key}: {:?} {} {}", h.spell, if opens { "pushes open" } else { "pulls shut" }, d.id);
                }
            }
        }
        // Puzzle pieces worked by this spell (Accio rings, levers, runes, platforms, cubes).
        for (p, n) in w.pieces.iter_mut().filter(|(p, _)| !p.solved && p.kind.worked_by(h.spell) && p.pos.distance(h.pos) <= puzzles::PIECE_HIT_M) {
            p.solved = true;
            n.dirty = true;
            info!("dungeon {key}: {:?} works {} ({:?})", h.spell, p.id, p.kind);
        }
        // A puzzle door with no pieces of its own: any spell on it.
        for (d, n) in w.doors.iter_mut().filter(|(d, _)| d.trigger == "puzzle" && d.needs.is_empty() && !d.open && d.center.distance(h.pos) <= SPELL_REACH_M.get()) {
            d.open = true;
            n.dirty = true;
            info!("dungeon {key}: {:?} opens puzzle door {}", h.spell, d.id);
        }
        if matches!(h.spell, Spell::Incendio | Spell::Confringo) {
            fire.push((key.clone(), Some(h.pos), None));
        }
    }
    for c in cones.read().filter(|c| c.spell == Spell::Incendio) {
        if let Some(k) = presence.0.get(&c.caster) {
            fire.push((k.clone(), None, Some((c.origin, c.dir, c.range, c.half_angle_deg))));
        }
    }
    let tick = timeline.tick().0;
    for (key, at, cone) in fire {
        let Some(w) = dw.worlds.get_mut(&key) else { continue };
        if let Some((o, d, r, h)) = cone {
            for (p, n) in w.pieces.iter_mut().filter(|(p, _)| !p.solved && p.kind.worked_by(Spell::Incendio) && in_cone(o, d, r, h, p.pos)) {
                p.solved = true;
                n.dirty = true;
                info!("dungeon {key}: Incendio works {} ({:?})", p.id, p.kind);
            }
        }
        for (b, n) in &mut w.burnables {
            let reached = at.filter(|p| p.distance(b.center) <= b.radius + 1.0).or_else(|| cone.filter(|&(o, d, r, h)| in_cone(o, d, r + b.radius, h, b.center)).map(|_| b.center));
            if let Some(from) = reached
                && b.state.burn_since == 0
                && b.def.burns()
            {
                ignite(&mut b.state, &b.def, b.radius, from, tick);
                n.dirty = true;
                info!("dungeon {key}: {} catches fire; gone in {:.1} s", b.id, b.state.gone_since.saturating_sub(tick) as f32 / shared::movement::TICK_HZ as f32);
            }
        }
        for (b, n) in &mut w.braziers {
            let reached = at.is_some_and(|p| p.distance(b.pos) <= BRAZIER_HIT_M.get()) || cone.is_some_and(|(o, d, r, h)| in_cone(o, d, r, h, b.pos));
            if reached && !b.lit {
                b.lit = true;
                n.dirty = true;
                info!("dungeon {key}: brazier {} lit (Incendio)", b.id);
            }
        }
    }
    let pulses: Vec<RevelioPulse> = pulses.read().cloned().collect();
    for p in pulses {
        let Some(key) = presence.0.get(&p.caster) else { continue };
        let Some(w) = dw.worlds.get_mut(key) else { continue };
        for (d, n) in w.doors.iter_mut().filter(|(d, _)| d.revelio && !d.open) {
            if d.center.with_y(0.0).distance(p.pos.with_y(0.0)) <= REVELIO_HIDDEN_M + 1.0 && (d.center.y - p.pos.y).abs() <= 4.5 {
                d.open = true;
                d.side = 1.0;
                n.dirty = true;
                info!("dungeon {key}: Revelio reveals {}", d.id);
            }
        }
        for (pc, n) in w.pieces.iter_mut().filter(|(pc, _)| !pc.solved && pc.kind == PieceKind::Rune && pc.pos.distance(p.pos) <= REVELIO_HIDDEN_M + 1.0) {
            pc.solved = true;
            n.dirty = true;
            info!("dungeon {key}: Revelio wakes rune {}", pc.id);
        }
    }
}

/// Moth puzzles (Cairns): a Lumos-lit wand picks up loose moths it passes, lights moth targets /
/// torches / spinners it stands at, and delivers its moths to a moth door's slots.
fn moths(mut dw: ResMut<DungeonWorlds>, lit: Query<(&PlayerId, &Position, &PlayerWorld, &shared::utility::LumosLit)>) {
    for (pid, pos, world, l) in &lit {
        let PlayerWorld::Dungeon(key) = world else { continue };
        if !l.0 {
            continue;
        }
        let Some(w) = dw.worlds.get_mut(key) else { continue };
        let at = pos.0;
        let carried = w.carrying.entry(pid.0).or_default();
        for m in w.moths.iter_mut().filter(|m| !m.1 && m.0.distance(at) <= puzzles::MOTH_PICKUP_M) {
            if *carried >= puzzles::MOTHS_CARRIED {
                break;
            }
            m.1 = true;
            *carried += 1;
            info!("dungeon {key}: a moth follows player {:#x}'s light ({carried} led)", pid.0);
        }
        for (p, n) in w.pieces.iter_mut().filter(|(p, _)| !p.solved && p.kind == PieceKind::Moth && p.pos.distance(at) <= puzzles::MOTH_LIGHT_M) {
            p.solved = true;
            n.dirty = true;
            info!("dungeon {key}: Lumos lights moth piece {}", p.id);
        }
        for (d, _) in w.doors.iter_mut().filter(|(d, _)| d.trigger == "moth" && d.moths_in < d.moth_slots && d.center.distance(at) <= puzzles::MOTH_DOOR_M) {
            let give = (*carried).min(d.moth_slots - d.moths_in);
            if give > 0 {
                d.moths_in += give;
                *carried -= give;
                info!("dungeon {key}: {give} moth(s) settle on {} ({}/{})", d.id, d.moths_in, d.moth_slots);
            }
        }
    }
}

/// Fire on a burnable (`worldfx`'s rule, without the Overland's respawn: it stays gone until the
/// dungeon resets).
fn ignite(s: &mut WorldReact, def: &ReactDef, radius: f32, from: Vec3, tick: u32) {
    let burn = def.burn_secs((radius * 200.0).max(50.0));
    s.burn_since = tick;
    s.burn_from = from;
    s.charred_at = tick + shared::combat::ticks(burn);
    s.gone_since = s.charred_at + shared::combat::ticks(if def.destroy_when_charred { def.destroy_delay_s } else { 0.5 });
    s.cause = GoneCause::Burnt;
    s.respawn_at = 0;
    s.revision += 1;
}

// ---------------------------------------------------------------------------
// Gates
// ---------------------------------------------------------------------------

fn notify_world(links: &mut Query<&mut MessageSender<ServerNotice>, With<ClientOf>>, players: &Query<(&crate::ServerPlayer, &PlayerWorld)>, key: &str, text: &str) {
    for (sp, w) in players.iter() {
        if matches!(w, PlayerWorld::Dungeon(k) if k == key)
            && let Ok(mut tx) = links.get_mut(sp.link)
        {
            tx.send::<ReliableChannel>(ServerNotice { text: text.to_owned(), kicked: false });
        }
    }
}

fn drive_gates(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut dw: ResMut<DungeonWorlds>,
    bodies: Query<(&Position, &PlayerWorld), With<Character>>,
    players: Query<(&crate::ServerPlayer, &PlayerWorld)>,
    mut links: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    let mut near_by: HashMap<&str, Vec<Vec3>> = HashMap::new();
    for (p, w) in &bodies {
        if let PlayerWorld::Dungeon(k) = w {
            near_by.entry(k.as_str()).or_default().push(p.0);
        }
    }
    let mut notices: Vec<(String, String)> = vec![];
    for w in dw.worlds.values_mut() {
        // Puzzle doors open once their pieces are solved (and a moth door's slots are full).
        let solved: Vec<bool> = w.pieces.iter().map(|p| p.0.solved).collect();
        for (d, n) in w.doors.iter_mut().filter(|(d, _)| !d.open && matches!(d.trigger.as_str(), "moth" | "puzzle")) {
            let pieces_done = d.needs.iter().all(|&i| solved[i]);
            let ready = match d.trigger.as_str() {
                "moth" => pieces_done && d.moths_in >= d.moth_slots,
                _ => pieces_done && !d.needs.is_empty(),
            };
            if ready {
                d.open = true;
                n.dirty = true;
                info!("dungeon {}: puzzle solved; {} opens", w.key, d.id);
                notices.push((w.key.clone(), "Something heavy grinds open.".into()));
            }
        }
        // Moving parts: HL's `#ofSwitches` of a mover's switches solved → it travels to its end
        // (pillars rise, false walls sink, raised floors come up). Stays until the reset.
        let tick = timeline.tick().0;
        for (m, n) in w.movers.iter_mut().filter(|(m, _)| m.def.kind != shared::movers::MoverKind::Pull && m.state.move_since == 0) {
            let done = m.triggers.iter().filter(|&&i| solved[i]).count() as u32;
            if !m.triggers.is_empty() && done >= m.def.switches.min(m.triggers.len() as u32) {
                m.state = m.def.start(&m.state, tick, m.def.b);
                n.dirty = true;
                info!("dungeon {}: {:?} {} moves ({done} switch(es); {:.1} s)", w.key, m.def.kind, m.def.id, m.def.secs);
            }
        }
        let lit: Vec<bool> = (0..w.clusters.len()).map(|c| w.cluster_lit(c)).collect();
        let bodies = near_by.get(w.key.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let layer = layer_of(w.layer);
        for (g, n) in &mut w.gates {
            if let GateWhy::Braziers(c) = g.why
                && !g.unlocked
                && lit.get(c).copied().unwrap_or(false)
            {
                g.unlocked = true;
                n.dirty = true;
                info!("dungeon {}: every brazier lit; {} unlocks", w.key, g.id);
                notices.push((w.key.clone(), "The braziers blaze — a way opens.".into()));
            }
            if let GateWhy::Pieces(v) = &g.why
                && !g.unlocked
                && v.iter().all(|&i| solved[i])
            {
                g.unlocked = true;
                n.dirty = true;
                info!("dungeon {}: puzzle solved; {} unlocks", w.key, g.id);
                notices.push((w.key.clone(), "A lock clicks somewhere — the way is open.".into()));
            }
            // Locked: the leaf blocks on this dungeon's own layer only.
            if !g.unlocked && g.blockers.is_empty() && !g.leaf.is_empty() {
                g.blockers = g
                    .leaf
                    .iter()
                    .filter_map(|(side, tf)| shared::worldcol::mesh_shape_collider(side, *tf, None))
                    .map(|(c, tf)| commands.spawn((Name::new(format!("Dungeon gate blocker {}", g.id)), RigidBody::Static, c, tf, layer, DungeonCollider(w.key.clone()))).id())
                    .collect();
                if !g.blockers.is_empty() {
                    info!("dungeon {}: {} blocks ({:?})", w.key, g.id, g.why);
                }
            } else if g.unlocked && !g.blockers.is_empty() {
                for b in g.blockers.drain(..) {
                    commands.entity(b).try_despawn();
                }
            }
            let near = bodies.iter().any(|b| b.with_y(0.0).distance(g.pos.with_y(0.0)) < REACH.get() && (b.y - g.pos.y).abs() < 3.0);
            if near {
                g.last_near = now;
            }
            let want = g.unlocked && (near || (g.open && now - g.last_near < CLOSE_AFTER.get()));
            if want != g.open {
                g.open = want;
                n.dirty = true;
            }
        }
    }
    for (k, t) in notices {
        notify_world(&mut links, &players, &k, &t);
    }
}

// ---------------------------------------------------------------------------
// Chests
// ---------------------------------------------------------------------------

pub(crate) fn chests(
    mut dw: ResMut<DungeonWorlds>,
    mut uses: ResMut<DungeonUses>,
    mut players: Query<(&Position, &PlayerWorld, &PlayerId, &PlayerName, &crate::ServerPlayer, Option<&crate::locks::UnlockedChests>, Option<&mut crate::inventory::Inventory>, Option<&crate::persist::Persisted>)>,
    mut loot_tx: Query<&mut MessageSender<ChestLooted>, With<ClientOf>>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    mut notice_tx: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
    mut claims: MessageWriter<crate::persist::ChestClaimed>,
    db: Option<Res<crate::collectibles::WorldObjects>>,
    mut conn: Local<Option<rusqlite::Connection>>,
    (mut daily, switches, store, mut pools, gear_cat): (Option<ResMut<crate::economy::EconomyDaily>>, Option<Res<crate::economy::Switches>>, Option<Res<crate::store::Store>>, Local<Option<dungeon_loot::GearPools>>, Option<Res<crate::inventory::GearCatalog>>),
    ids: Query<(Entity, &PlayerId), With<crate::ServerPlayer>>,
) {
    let sw = crate::economy::Switches::of(switches.as_deref());
    let purse_daily = sw.purse_daily && dungeon_loot::PURSE_DAILY.get();
    // rc76 (launch economy; `OPENHL_DUNGEON_GOODS=0`: rc75): stashes per account, a daily gold and rare-find allowance.
    let goods = sw.dungeon_goods;
    let (gold_max, rare_max) = if goods { (dungeon_loot::GOLD_DAILY_MAX.get(), dungeon_loot::RARE_DAILY.get()) } else { (0, 0) };
    if uses.0.is_empty() {
        return;
    }
    if conn.is_none()
        && let Some(p) = db.as_ref().and_then(|d| d.db_path.clone())
    {
        *conn = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
    }
    if pools.is_none()
        && let Some(c) = conn.as_ref()
    {
        let p = dungeon_loot::GearPools::load(c);
        info!("dungeon loot: HL gear pools {:?} piece(s) per rarity", p.by.iter().map(|s| s.iter().map(Vec::len).sum::<usize>()).collect::<Vec<_>>());
        *pools = Some(p);
    }
    let rolls = crate::gear::ROLLS.get();
    let dw = &mut *dw;
    let admin = std::mem::take(&mut dw.reach_any);
    // Legendary finds to announce, by world.
    let mut legendary: Vec<(String, String)> = vec![];
    // Social pass: who stands where (a study group shares a cache; `crate::groups`).
    let share = crate::groups::switches().cache_share;
    let bodies: Vec<(Entity, u64, Vec3, PlayerWorld, i64)> = if share && !uses.0.is_empty() {
        ids.iter().filter_map(|(e, pid)| players.get(e).ok().map(|p| (e, pid.0, p.0.0, p.1.clone(), crate::economy::account_key(p.7, pid.0)))).collect()
    } else {
        vec![]
    };
    // (mate, opener's name, gold, items, chest id, claim id, gear tier) handed out after the loop.
    let mut shared_out: Vec<(Entity, String, u32, Vec<String>, String, String, u8)> = vec![];
    for (pe, id) in std::mem::take(&mut uses.0) {
        let Ok((pos, world, pid, name, sp, unlocked, inv, persisted)) = players.get_mut(pe) else { continue };
        let PlayerWorld::Dungeon(key) = world else { continue };
        let Some(w) = dw.worlds.get_mut(key) else { continue };
        let (band, cycle, boss_down, opened_at) = (w.band, w.cycle, w.boss_down, w.opened_at);
        let run_share = if goods { dungeon_loot::run_share(w.chests.len(), dungeon_loot::RUN_CHESTS.get()) } else { 1.0 };
        let Some((c, n)) = w.chests.iter_mut().find(|(c, _)| c.id == id) else { continue };
        let mut say = |text: String| {
            if let Ok(mut tx) = notice_tx.get_mut(sp.link) {
                tx.send::<ReliableChannel>(ServerNotice { text, kicked: false });
            }
        };
        // `/dungeon loot <player>` (admin / headless tests): every chest as if reached and unpicked.
        let any = admin.contains(&pe);
        if !any && c.pos.distance(pos.0) > REACH.get().max(LOCK_REACH_M) + 1.2 {
            continue;
        }
        if !any && c.lock.is_some() && !unlocked.is_some_and(|u| u.0.contains(&id)) {
            info!("dungeon {key}: {} tried {id}: still padlocked for them", name.0);
            continue;
        }
        if c.boss && !boss_down {
            info!("dungeon {key}: {} tried boss cache {id}: sealed (boss alive)", name.0);
            say("The cache is sealed while its guardian lives.".into());
            continue;
        }
        // rc76: a stash is looted once per account a cycle (a relog or an alt doesn't roll it again).
        let account = crate::economy::account_key(persisted, pid.0);
        let looter = if goods { account as u64 } else { pid.0 };
        if c.cache && c.taken {
            info!("dungeon {key}: {} tried cache {id}: already taken this cycle", name.0);
            say(taken_notice(c, looter).into());
            continue;
        }
        if !c.looted_by.insert(looter) && !c.cache {
            continue;
        }
        if c.cache {
            c.taken = true;
            n.dirty = true;
        }
        let seed = format!("{key}|{id}|{}|{cycle}", pid.0);
        // rc167: the chest's gear tier (`gear.drops`): its band, a boss cache one up; pieces from every HL piece of
        // the rarity (`gear::pick`). `gear.rolls = false`: HL's dungeon pools (rc166).
        let tier = band + c.boss as u8;
        let gear_pick = |r: shared::inventory::Rarity, seed: &str| {
            if rolls && let Some(cat) = gear_cat.as_deref() {
                crate::gear::pick(cat, crate::gear::names(), None, r, tier, seed, false)
            } else {
                pools.as_ref().and_then(|p| p.pick(r, seed))
            }
        };
        let mut roll = dungeon_loot::roll(&dw.cfg, band, dungeon_loot::ChestKind::of(c.cache, c.boss), &seed, |cat, s| conn.as_ref().map(|db| crate::inventory::roll_loot(db, Some(cat), s)).unwrap_or_default(), gear_pick);
        // rc76: a many-chest dungeon pays a run's worth.
        dungeon_loot::thin(&mut roll, run_share, &seed);
        // Economy Stage A: gold only in this account's first cycle of this dungeon today.
        if purse_daily
            && let Some(d) = daily.as_deref_mut()
            && d.purse(store.as_deref(), account, key, opened_at, dungeon_loot::PURSES_DAILY.get()) == crate::economy::PurseCheck::Spent
        {
            roll = dungeon_loot::goods_only(&dw.cfg, band, roll, &seed);
        }
        // rc76: the account's daily dungeon gold and rare-find allowances (every realm: the stored book).
        if let Some(d) = daily.as_deref_mut() {
            if gold_max > 0 && roll.gold > 0 {
                let left = gold_max.saturating_sub(d.tally(account, dungeon_loot::GOLD_TALLY));
                if roll.gold > left {
                    info!("dungeon {key}: {} reached the day's dungeon gold ({gold_max} g): {} g of {id} withheld", name.0, roll.gold - left);
                    roll.gold = left;
                }
            }
            if rare_max > 0 {
                let left = rare_max.saturating_sub(d.tally(account, dungeon_loot::RARE_TALLY));
                let kept = dungeon_loot::cap_rare(&mut roll, left, gear_pick, &seed);
                d.add_tally(store.as_deref(), account, dungeon_loot::RARE_TALLY, kept);
            }
        }
        // A chest the share and the purse rules left with nothing holds one of the band's commonest materials.
        if dungeon_loot::NEVER_EMPTY.get() {
            dungeon_loot::never_empty(&dw.cfg, band, &mut roll);
        }
        for f in roll.finds.iter().filter(|f| f.rarity == shared::inventory::Rarity::Legendary) {
            info!("dungeon {key}: {} found Legendary {}", name.0, f.id);
            // rc167: the piece by HL's name (`gear.rolls = false`: "a Legendary piece").
            let what = crate::gear::label(&f.id).filter(|_| rolls).unwrap_or_else(|| "a Legendary piece".into());
            legendary.push((key.clone(), format!("{} found {what} in this dungeon.", name.0)));
        }
        roll.join_finds();
        // Social pass: a cache opened by a study group member is split across the accounts of the
        // mates present (one roll's gold, never more; each share under its account's purse rule).
        if share && c.cache {
            let mates = crate::groups::mates_of_id(pid.0);
            // Fun pass 2: every mate in this dungeon by default (`groups.cache_share_m` 0).
            let reach = crate::groups::CACHE_SHARE_M.get();
            let here: Vec<&(Entity, u64, Vec3, PlayerWorld, i64)> = bodies.iter().filter(|b| mates.contains(&b.1) && b.3 == *world && (reach <= 0.0 || b.2.distance(c.pos) <= reach + shared::movement::FLOAT_HEIGHT)).collect();
            if !here.is_empty() {
                let mut sharers = vec![(pid.0, crate::economy::account_key(persisted, pid.0), true)];
                for b in &here {
                    let open = roll.gold == 0 || !purse_daily || daily.as_deref_mut().is_none_or(|d| d.purse(store.as_deref(), b.4, key, opened_at, dungeon_loot::PURSES_DAILY.get()) == crate::economy::PurseCheck::Pays);
                    sharers.push((b.1, b.4, open));
                }
                let mut shares = crate::groups::party::split_cache(&sharers, roll.gold, &roll.items).into_iter();
                if let Some(mine) = shares.next() {
                    roll.gold = mine.gold;
                    roll.items = mine.items;
                }
                for mut s in shares {
                    if let Some(b) = here.iter().find(|b| b.1 == s.player) {
                        // rc76: a mate's share counts against the mate's own daily dungeon gold.
                        if gold_max > 0
                            && let Some(d) = daily.as_deref_mut()
                        {
                            s.gold = s.gold.min(gold_max.saturating_sub(d.tally(b.4, dungeon_loot::GOLD_TALLY)));
                            d.add_tally(store.as_deref(), b.4, dungeon_loot::GOLD_TALLY, s.gold);
                        }
                        shared_out.push((b.0, name.0.clone(), s.gold, s.items, id.clone(), format!("dungeon:{key}:{id}#{cycle}"), tier));
                    }
                }
                info!("dungeon {key}: {} shares cache {id} with {} study group mate(s)", name.0, here.len());
            }
        }
        // A boss or guardian cache's rare Felix Felicis: the opener's, once a day per account.
        let found = daily.as_deref_mut().map_or(0, |d| d.tally(account, dungeon_loot::FELIX_TALLY));
        if dungeon_loot::felix_find(dungeon_loot::ChestKind::of(c.cache, c.boss), &seed, dungeon_loot::BOSS_FELIX_CHANCE.get(), found) {
            info!("dungeon {key}: {} found Felix Felicis in {id}", name.0);
            roll.items.push("FelixFelicis x1".into());
            if let Some(d) = daily.as_deref_mut() {
                d.add_tally(store.as_deref(), account, dungeon_loot::FELIX_TALLY, 1);
            }
        }
        if gold_max > 0
            && let Some(d) = daily.as_deref_mut()
        {
            d.add_tally(store.as_deref(), account, dungeon_loot::GOLD_TALLY, roll.gold);
        }
        info!("dungeon {key}: {} looted {} {id} (T{band}): {} g + {:?}", name.0, if c.boss { "boss-cache" } else if c.cache { "cache" } else { "stash" }, roll.gold, roll.items);
        if let Some(mut inv) = inv {
            crate::economy::credit(&mut inv, roll.gold, crate::economy::Reason::DungeonPurse);
            if let Ok(mut tx) = inv_tx.get_mut(sp.link) {
                tx.send::<ReliableChannel>(inv.sync());
            }
        }
        if let Ok(mut tx) = loot_tx.get_mut(sp.link) {
            let mut items = roll.items.clone();
            if roll.gold > 0 {
                items.insert(0, galleons(roll.gold));
            }
            tx.send::<ReliableChannel>(ChestLooted { id: id.clone(), items });
        }
        // `inventory` grants the items and M8 audits the claim; the id carries the world and
        // cycle so the same chest can be looted again after a reset (claims are unique per id).
        claims.write(crate::persist::ChestClaimed { player: pe, id: format!("dungeon:{key}:{id}#{cycle}"), items: roll.items, tier });
    }
    for (mate, opener, gold, items, chest, claim, tier) in shared_out {
        let Ok((_, _, _, name, sp, _, inv, _)) = players.get_mut(mate) else { continue };
        info!("dungeon: {} takes {gold} g + {:?} of {opener}'s cache", name.0, items);
        if let Some(mut inv) = inv {
            crate::economy::credit(&mut inv, gold, crate::economy::Reason::DungeonPurse);
            if let Ok(mut tx) = inv_tx.get_mut(sp.link) {
                tx.send::<ReliableChannel>(inv.sync());
            }
        }
        if let Ok(mut tx) = loot_tx.get_mut(sp.link) {
            let mut shown = items.clone();
            if gold > 0 {
                shown.insert(0, galleons(gold));
            }
            tx.send::<ReliableChannel>(ChestLooted { id: chest, items: shown });
        }
        if let Ok(mut tx) = notice_tx.get_mut(sp.link) {
            tx.send::<ReliableChannel>(ServerNotice { text: format!("{opener} shared the cache with your study group."), kicked: false });
        }
        claims.write(crate::persist::ChestClaimed { player: mate, id: claim, items, tier });
    }
    // rc76: a Legendary find is news for everyone in that dungeon.
    if dungeon_loot::ANNOUNCE_LEGENDARY.get() {
        for (k, text) in legendary {
            for (_, world, _, _, sp, ..) in players.iter() {
                if matches!(world, PlayerWorld::Dungeon(w) if *w == k)
                    && let Ok(mut tx) = notice_tx.get_mut(sp.link)
                {
                    tx.send::<ReliableChannel>(ServerNotice { text: text.clone(), kicked: false });
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Bosses
// ---------------------------------------------------------------------------

fn boss_events(
    mut dw: ResMut<DungeonWorlds>,
    loot: Option<Res<crate::enemies::LootDrops>>,
    enemies: Option<Res<crate::enemies::Enemies>>,
    mut cursor: Local<usize>,
    players: Query<(&crate::ServerPlayer, &PlayerWorld)>,
    mut links: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    let mut notices = vec![];
    // `dungeon.guardian_cache`: the final room cleared opens its guardian's cache.
    if let Some(en) = enemies.as_deref() {
        for w in dw.worlds.values_mut().filter(|w| !w.boss_down) {
            if guardian_opens(w, |k, at| en.cleared_at(k, at, BOSS_CACHE_M.get())) {
                info!("dungeon {}: the final room is clear; the guardian's cache opens (cycle {})", w.key, w.cycle);
                notices.push((w.key.clone(), GUARDIAN_OPEN.to_owned()));
            }
        }
    }
    let Some(loot) = loot else {
        for (k, t) in notices {
            notify_world(&mut links, &players, &k, &t);
        }
        return;
    };
    let start = (*cursor).min(loot.0.len());
    for drop in &loot.0[start..] {
        let PlayerWorld::Dungeon(key) = &drop.world else { continue };
        if !dungeon_loot_is_boss(&drop.enemy) {
            continue;
        }
        // A second boss of the same cycle (GobMine_Dungeon_07 has two chieftains) opens nothing new: no second notice.
        let name = enemies.as_deref().and_then(|e| e.display_name(&drop.enemy)).unwrap_or(&drop.enemy);
        if let Some(w) = dw.worlds.get_mut(key)
            && let Some(text) = boss_falls(w, name)
        {
            info!("dungeon {key}: boss {} defeated; boss caches open (cycle {})", drop.enemy, w.cycle);
            notices.push((key.clone(), text));
        }
    }
    *cursor = loot.0.len();
    for (k, t) in notices {
        notify_world(&mut links, &players, &k, &t);
    }
}

/// "1 galleon", "12 galleons".
fn galleons(n: impl Into<i64>) -> String {
    let n = n.into();
    format!("{n} galleon{}", if n == 1 { "" } else { "s" })
}

/// What everyone inside hears when the final room's guardian falls.
const GUARDIAN_OPEN: &str = "The last room is clear — the guardian's cache is open!";

/// Boss `name` (as its body is called) fell in `w`: its caches open, and everyone inside hears so, the first time
/// this cycle only.
fn boss_falls(w: &mut DWorld, name: &str) -> Option<String> {
    if w.boss_down {
        return None;
    }
    w.boss_down = true;
    for (c, n) in &mut w.chests {
        if c.boss {
            n.dirty = true;
        }
    }
    Some(format!("{name} has fallen — the guardian's cache is open!"))
}

/// What `looter` hears at a cache taken this cycle: their own, or someone else's.
fn taken_notice(c: &Chest, looter: u64) -> &'static str {
    if c.looted_by.contains(&looter) { "You have already emptied this cache." } else { "Someone got here first — the cache is empty." }
}

/// A world whose guardian (its final volume) `cleared(key, spot)` says is beaten opens its guardian's cache this
/// cycle. Returns whether it just opened.
fn guardian_opens(w: &mut DWorld, cleared: impl Fn(&str, Vec3) -> bool) -> bool {
    let Some(at) = w.guardian.filter(|_| !w.boss_down) else { return false };
    if !cleared(&w.key, at) {
        return false;
    }
    w.boss_down = true;
    for (c, n) in &mut w.chests {
        if c.boss {
            n.dirty = true;
        }
    }
    true
}

/// A boss-rank enemy id (shared with the inventory doc's census: `dungeons::inventory::is_boss`).
pub fn dungeon_loot_is_boss(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    // HL's dungeon bosses are its named enemies (`Named_Troll_River_1`, `Anak`, the goblin
    // chieftain) plus the explicit `*Boss*` fights.
    l.contains("boss") || l.starts_with("named_") || l == "anak" || l == "dw_victorrookwood" || l.starts_with("ranrak") || l.contains("chieftain")
}

// ---------------------------------------------------------------------------
// Contested PvP
// ---------------------------------------------------------------------------

/// The galleons a Contested defeat drops (progression.md §5.2).
pub fn pvp_drop(purse: u32) -> u32 {
    pvp_drop_with(purse, crate::economy::Switches::env())
}

/// [`pvp_drop`] under `sw` (the cap is 200 again with `OPENHL_ECON_PRICE_SCALE=0`).
pub fn pvp_drop_with(purse: u32, sw: crate::economy::Switches) -> u32 {
    ((purse as f32 * PVP_DROP_FRAC.get()) as u32).min(crate::economy::pvp_cap(PVP_DROP_CAP.get(), sw))
}

pub(crate) fn contested_pvp(
    time: Res<Time<Real>>,
    victims: Query<(Entity, &PlayerId, &PlayerName, &CombatState, &LastAttacker, &PlayerWorld, &crate::ServerPlayer)>,
    ids: Query<(Entity, &PlayerId, &PlayerName, &crate::ServerPlayer)>,
    mut invs: Query<&mut crate::inventory::Inventory>,
    mut inv_tx: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    mut notice_tx: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
    mut seen: Local<HashMap<Entity, u32>>,
    mut pairs: Local<HashMap<(u64, u64), f32>>,
    // Economy Stage B: Contested regions, the material share and its one-transaction commit.
    mut ko: crate::gathering::ContestedKo,
) {
    let now = time.elapsed_secs();
    for (ve, vid, vname, st, la, world, vsp) in &victims {
        if st.ko_until == 0 || seen.get(&ve) == Some(&st.ko_until) {
            continue;
        }
        seen.insert(ve, st.ko_until);
        // A dungeon (not the Room of Requirement: PvP there is the ordinary kind) or a Contested region.
        let Some(key) = ko.place(ve, world) else { continue };
        if la.0 == 0 || is_creature_id(la.0) || la.0 == vid.0 {
            continue;
        }
        let Some((ke, _, kname, ksp)) = ids.iter().find(|(_, id, _, _)| id.0 == la.0) else { continue };
        if pairs.get(&(la.0, vid.0)).is_some_and(|t| now - t < PVP_REPEAT_SECS.get()) {
            info!("dungeon {key}: {} defeated {} again within {:.0} s — no galleons (anti-farm)", kname.0, vname.0, PVP_REPEAT_SECS.get());
            continue;
        }
        pairs.insert((la.0, vid.0), now);
        let Ok([mut vinv, mut kinv]) = invs.get_many_mut([ve, ke]) else { continue };
        let mut amount = pvp_drop(vinv.money);
        if amount == 0 || !crate::economy::debit(&mut vinv, amount, crate::economy::Reason::Pvp) {
            amount = 0;
        } else {
            crate::economy::credit(&mut kinv, amount, crate::economy::Reason::Pvp);
        }
        let took = ko.take_material(&mut vinv, &mut kinv, (vid.0 << 20) ^ st.ko_until as u64);
        if amount == 0 && took.is_none() {
            continue;
        }
        if took.is_some() {
            ko.commit((ve, &vinv), (ke, &kinv));
        }
        let goods = match (amount, &took) {
            (0, Some(s)) => format!("{} {}", s.qty, crate::quests::model::item_label(&s.id)),
            (a, Some(s)) => format!("{} and {} {}", galleons(a), s.qty, crate::quests::model::item_label(&s.id)),
            (a, None) => galleons(a),
        };
        info!("contested {key}: {} defeated {} on Contested ground: {goods} change hands", kname.0, vname.0);
        for (link, inv, text) in [(vsp.link, &*vinv, format!("{} took {goods} from you.", kname.0)), (ksp.link, &*kinv, format!("You took {goods} from {}.", vname.0))] {
            if let Ok(mut tx) = inv_tx.get_mut(link) {
                tx.send::<ReliableChannel>(inv.sync());
            }
            if let Ok(mut tx) = notice_tx.get_mut(link) {
                tx.send::<ReliableChannel>(ServerNotice { text, kicked: false });
            }
        }
    }
    seen.retain(|e, _| victims.contains(*e));
}

// ---------------------------------------------------------------------------
// Replication and collision
// ---------------------------------------------------------------------------

fn put(commands: &mut Commands, net: &mut Net, room: RoomId, id: &str, label: &str, st: InteractState, locked: Option<bool>) {
    net.dirty = false;
    match net.entity {
        Some(e) => {
            let mut ec = commands.entity(e);
            ec.insert(st);
            if let Some(l) = locked {
                ec.insert(NetLocked(l));
            }
        }
        None => {
            let mut ec = commands.spawn((Name::new(format!("Dungeon {label} {id}")), WorldObjectId(id.to_owned()), st, Rooms::single(room), Replicate::to_clients(NetworkTarget::All)));
            if let Some(l) = locked {
                ec.insert(NetLocked(l));
            }
            net.entity = Some(ec.id());
        }
    }
}

fn replicate(mut commands: Commands, mut dw: ResMut<DungeonWorlds>) {
    for w in dw.worlds.values_mut() {
        let room = w.room;
        for (b, n) in w.burnables.iter_mut().filter(|(_, n)| n.dirty) {
            n.dirty = false;
            match n.entity {
                Some(e) => {
                    commands.entity(e).insert(b.state.clone());
                }
                None => {
                    n.entity = Some(commands.spawn((Name::new(format!("Dungeon burnable {}", b.id)), WorldObjectId(b.id.clone()), b.state.clone(), Rooms::single(room), Replicate::to_clients(NetworkTarget::All))).id());
                }
            }
        }
        for (m, n) in w.movers.iter_mut().filter(|(_, n)| n.dirty) {
            n.dirty = false;
            match n.entity {
                Some(e) => {
                    commands.entity(e).insert(m.state.clone());
                }
                None => {
                    n.entity = Some(commands.spawn((Name::new(format!("Dungeon mover {}", m.def.id)), WorldObjectId(m.def.id.clone()), m.state.clone(), Rooms::single(room), Replicate::to_clients(NetworkTarget::All))).id());
                }
            }
        }
        for (d, n) in w.doors.iter_mut().filter(|(_, n)| n.dirty) {
            put(&mut commands, n, room, &d.id, "spell door", InteractState { open: d.open, looted: false, progress: d.side }, None);
        }
        for (p, n) in w.pieces.iter_mut().filter(|(_, n)| n.dirty) {
            put(&mut commands, n, room, &p.id, "puzzle piece", InteractState { open: p.solved, looted: false, progress: 0.0 }, None);
        }
        for (b, n) in w.braziers.iter_mut().filter(|(_, n)| n.dirty) {
            put(&mut commands, n, room, &b.id, "brazier", InteractState { open: b.lit, looted: false, progress: 0.0 }, None);
        }
        for (g, n) in w.gates.iter_mut().filter(|(_, n)| n.dirty) {
            put(&mut commands, n, room, &g.id, "gate", InteractState { open: g.open, looted: false, progress: 0.0 }, Some(!g.unlocked));
        }
        let boss_down = w.boss_down;
        for (c, n) in w.chests.iter_mut().filter(|(_, n)| n.dirty) {
            // `looted` = a taken cache; `open` = a boss cache that can be opened now.
            put(&mut commands, n, room, &c.id, "chest", InteractState { open: !c.boss || boss_down, looted: c.taken, progress: 0.0 }, None);
        }
    }
}

/// Moving parts (FixedUpdate): each mover's level colliders become kinematic bodies on first sight
/// and follow `Mover::offset` at the server tick, with the motion's velocity, so a player standing
/// on a rising pillar or a pulled platform is carried (tnua reads the floor's velocity).
fn drive_movers(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    dw: Option<ResMut<DungeonWorlds>>,
    colliders: Query<(Entity, &Transform, &DungeonCollider)>,
    mut bodies: Query<(&mut Position, Option<&mut LinearVelocity>)>,
) {
    let Some(mut dw) = dw else { return };
    let t = timeline.tick().0 as f32;
    for w in dw.worlds.values_mut() {
        for (m, _) in w.movers.iter_mut() {
            if !m.found {
                m.found = true;
                for (e, tf, dc) in &colliders {
                    if dc.0 == w.key && m.def.colliders.iter().any(|(p, r)| crate::worldfx::same_place_at(tf, *p, *r)) {
                        m.colliders.push((e, tf.translation));
                        commands.entity(e).insert((RigidBody::Kinematic, LinearVelocity::ZERO));
                    }
                }
                info!("dungeon {}: mover {} drives {} collider(s) ({} expected)", w.key, m.def.id, m.colliders.len(), m.def.colliders.len());
            }
            let off = m.def.offset(&m.state, t);
            let vel = m.def.velocity(&m.state, t);
            for (e, placed) in &m.colliders {
                let Ok((mut pos, lv)) = bodies.get_mut(*e) else { continue };
                let want = *placed + off;
                if pos.0.distance_squared(want) > 1e-10 {
                    pos.0 = want;
                }
                if let Some(mut lv) = lv
                    && lv.0 != vel
                {
                    lv.0 = vel;
                }
            }
        }
    }
}

/// Open spell doors' level colliders don't block (this dungeon's own colliders only).
fn door_colliders(mut commands: Commands, timeline: Res<LocalTimeline>, mut dw: ResMut<DungeonWorlds>, colliders: Query<(Entity, &Transform, &DungeonCollider, Has<ColliderDisabled>)>) {
    let tick = timeline.tick().0;
    for w in dw.worlds.values_mut() {
        // Burnt-away webs / vines stop blocking (and block again after a reset).
        for (b, _) in &mut w.burnables {
            let off = b.state.gone(tick);
            if b.level_parts.is_empty() || off == b.colliders_off {
                continue;
            }
            b.colliders_off = off;
            let mut n = 0;
            for (e, tf, dc, disabled) in &colliders {
                if dc.0 != w.key || !b.level_parts.iter().any(|p| crate::worldfx::same_place(p, tf)) {
                    continue;
                }
                if off && !disabled {
                    commands.entity(e).insert(ColliderDisabled);
                    n += 1;
                } else if !off && disabled {
                    commands.entity(e).remove::<ColliderDisabled>();
                    n += 1;
                }
            }
            info!("dungeon {}: {n} collider(s) of {} {}", w.key, b.id, if off { "disabled: burnt away" } else { "restored" });
        }
        // G39: sealed gates without level colliders block with their pieces' bounds while shut.
        let layer = layer_of(w.layer);
        for (d, _) in &mut w.doors {
            if !d.open && d.blockers.is_empty() && !d.shut_boxes.is_empty() {
                d.blockers = d
                    .shut_boxes
                    .iter()
                    .map(|(size, tf)| commands.spawn((Name::new(format!("Dungeon sealed-door blocker {}", d.id)), RigidBody::Static, Collider::cuboid(size.x, size.y, size.z), *tf, layer, DungeonCollider(w.key.clone()))).id())
                    .collect();
                info!("dungeon {}: {} sealed ({} blocker(s))", w.key, d.id, d.blockers.len());
            } else if d.open && !d.blockers.is_empty() {
                for b in d.blockers.drain(..) {
                    commands.entity(b).try_despawn();
                }
                info!("dungeon {}: {} unsealed", w.key, d.id);
            }
        }
        for (d, _) in &mut w.doors {
            if d.level_parts.is_empty() || d.open == d.colliders_off {
                continue;
            }
            d.colliders_off = d.open;
            let mut n = 0;
            for (e, tf, dc, disabled) in &colliders {
                if dc.0 != w.key || !d.level_parts.iter().any(|p| crate::worldfx::same_place(p, tf)) {
                    continue;
                }
                if d.open && !disabled {
                    commands.entity(e).insert(ColliderDisabled);
                    n += 1;
                } else if !d.open && disabled {
                    commands.entity(e).remove::<ColliderDisabled>();
                    n += 1;
                }
            }
            info!("dungeon {}: {n} collider(s) of {} {}", w.key, d.id, if d.open { "disabled" } else { "restored" });
        }
    }
}

// ---------------------------------------------------------------------------
// Console
// ---------------------------------------------------------------------------

/// `/dungeon` (status of every loaded dungeon) | `/dungeon list <key>` (every puzzle piece and
/// chest with its id and position) | `/dungeon reset <key>` | `/dungeon send <player> <key> [x y z]`
/// (admin: take a player straight into a dungeon, the resume path).
fn commands_in(
    mut cmds: ResMut<DungeonCommands>,
    time: Res<Time>,
    mut dw: ResMut<DungeonWorlds>,
    mut instances: ResMut<DungeonInstances>,
    factory: Option<Res<crate::dungeons::DungeonFactory>>,
    mut players: Query<(Entity, &PlayerName, &Position, &mut shared::net::DungeonFx)>,
    mut commands: Commands,
    points: Option<Res<crate::dungeons::DungeonPoints>>,
    timeline: Res<LocalTimeline>,
    (mut jail, mut uses, worlds_of, mut reach): (Option<ResMut<crate::dungeons::JailRequests>>, ResMut<DungeonUses>, Query<&PlayerWorld>, ResMut<DungeonReach>),
) {
    for line in std::mem::take(&mut cmds.0) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.get(1).copied() {
            None | Some("status") => {
                println!("{} dungeon world(s) loaded:", dw.worlds.len());
                for d in dw.worlds.values() {
                    println!(
                        "  {:<28} T{} occupants {} cycle {} boss {} | doors {}/{} open, braziers {}/{} lit, gates {}/{} unlocked, chests {} ({} caches taken)",
                        d.key,
                        d.band,
                        d.occupants,
                        d.cycle,
                        if d.boss_down { "down" } else { "up" },
                        d.doors.iter().filter(|x| x.0.open).count(),
                        d.doors.len(),
                        d.braziers.iter().filter(|x| x.0.lit).count(),
                        d.braziers.len(),
                        d.gates.iter().filter(|x| x.0.unlocked).count(),
                        d.gates.len(),
                        d.chests.len(),
                        d.chests.iter().filter(|x| x.0.taken).count()
                    );
                }
            }
            Some("list") => {
                let Some(d) = w.get(2).and_then(|k| dw.worlds.get(*k)) else {
                    println!("usage: /dungeon list <loaded world key>");
                    continue;
                };
                let p = |v: Vec3| format!("({:.2}, {:.2}, {:.2})", v.x, v.y, v.z);
                for (x, _) in &d.doors {
                    println!("  door {} {} {} {}{}", x.trigger, x.id, p(x.center), if x.open { "open" } else { "shut" }, if x.trigger == "moth" { format!(" moths {}/{}", x.moths_in, x.moth_slots) } else { String::new() });
                }
                for (i, (x, _)) in d.pieces.iter().enumerate() {
                    let door = d.doors.iter().find(|(dd, _)| dd.needs.contains(&i)).map(|(dd, _)| dd.id.clone()).or_else(|| d.gates.iter().find(|(g, _)| matches!(&g.why, GateWhy::Pieces(v) if v.contains(&i))).map(|(g, _)| g.id.clone()));
                    println!("  piece {:?} {} {}{} -> {}", x.kind, x.id, p(x.pos), if x.solved { " solved" } else { "" }, door.as_deref().unwrap_or("-"));
                }
                for (x, _) in &d.burnables {
                    println!("  burnable {} {} r {:.1}{}", x.id, p(x.center), x.radius, if x.state.burn_since != 0 { " burnt" } else { "" });
                }
                for (m, _) in &d.movers {
                    let switches: Vec<&str> = m.triggers.iter().map(|&i| d.pieces[i].0.id.as_str()).collect();
                    println!(
                        "  mover {:?} {} {} a {} b {} {:.1} s, {} collider(s){}, rings {:?}, switches {:?}",
                        m.def.kind,
                        m.def.id,
                        p(m.def.root),
                        p(m.def.a),
                        p(m.def.b),
                        m.def.secs,
                        m.colliders.len(),
                        if m.state.move_since != 0 { format!(" moved to {}", p(m.state.move_to)) } else { String::new() },
                        m.rings.iter().map(|r| p(*r)).collect::<Vec<_>>(),
                        switches
                    );
                }
                for (i, c) in d.clusters.iter().enumerate() {
                    for &b in c {
                        let x = &d.braziers[b].0;
                        println!("  brazier #{i} {} {} {}", x.id, p(x.pos), if x.lit { "lit" } else { "out" });
                    }
                }
                for (x, _) in &d.gates {
                    println!("  gate {:?} {} {} {}", x.why, x.id, p(x.pos), if x.unlocked { "unlocked" } else { "locked" });
                }
                for (x, _) in &d.chests {
                    println!("  chest {} {} {}{}", if x.boss { "boss-cache" } else if x.cache { "cache" } else { "stash" }, x.id, p(x.pos), if x.taken { " taken" } else { "" });
                }
                for (m, taken) in &d.moths {
                    println!("  moth {}{}", p(*m), if *taken { " taken" } else { "" });
                }
                for b in &d.boss_spots {
                    println!("  boss spawn {}", p(*b));
                }
            }
            Some("points") => {
                // G42: every DungeonEntrances marker (Overland frame), for route sweeps.
                let Some(points) = &points else {
                    println!("/dungeon points: dungeons are off on this server");
                    continue;
                };
                println!("{} dungeon marker(s):", points.0.len());
                for m in &points.0 {
                    println!("  point {} {} {} {:.2} {:.2} {:.2}", if m.is_exit { "exit" } else { "entrance" }, m.dungeon_name, m.world_key, m.pos.x, m.pos.y, m.pos.z);
                }
            }
            // `/dungeon move <key> <mover id text>`: admin / test — the mover travels to its other end
            // (as if solved; again: back), exactly as a switch would drive it.
            Some("move") => {
                let tick = timeline.tick().0;
                let Some(d) = w.get(2).and_then(|k| dw.worlds.get_mut(*k)) else {
                    println!("usage: /dungeon move <loaded world key> <mover id text>");
                    continue;
                };
                let want = w.get(3).copied().unwrap_or("");
                let key = d.key.clone();
                for (m, n) in d.movers.iter_mut().filter(|(m, _)| !want.is_empty() && m.def.id.contains(want)) {
                    let at_b = m.def.rests_at(&m.state, tick as f32, m.def.b) && m.state.move_since != 0;
                    let to = if at_b { m.def.a } else { m.def.b };
                    m.state = m.def.start(&m.state, tick, to);
                    n.dirty = true;
                    println!("dungeon {key}: {} moves to {}", m.def.id, if at_b { "a" } else { "b" });
                }
            }
            // `/dungeon loot <player>` (admin / headless tests): the player opens every chest of the dungeon
            // they are in, as if they had reached each one and picked its padlock; the boss counts as
            // fallen. The usual rules (cache race, stash once a cycle, purse and allowances) apply.
            Some("loot") => {
                let Some(who) = w.get(2) else {
                    println!("usage: /dungeon loot <player>");
                    continue;
                };
                let Some((e, name, ..)) = players.iter().find(|p| p.1.0.eq_ignore_ascii_case(who)) else {
                    println!("/dungeon loot: no player {who}");
                    continue;
                };
                let Some(key) = worlds_of.get(e).ok().and_then(|pw| if let PlayerWorld::Dungeon(k) = pw { Some(k.clone()) } else { None }) else {
                    println!("/dungeon loot: {} is not in a dungeon", name.0);
                    continue;
                };
                let Some(d) = dw.worlds.get_mut(&key) else {
                    println!("/dungeon loot: {key} isn't loaded yet");
                    continue;
                };
                d.boss_down = true;
                let ids: Vec<String> = d.chests.iter().map(|(c, _)| c.id.clone()).collect();
                println!("/dungeon loot: {} opens {} chest(s) in {key} (T{}, cycle {})", name.0, ids.len(), d.band, d.cycle);
                dw.reach_any.insert(e);
                uses.0.extend(ids.into_iter().map(|id| (e, id)));
            }
            Some("reset") => match w.get(2).and_then(|k| dw.worlds.get_mut(*k)) {
                Some(d) => d.reset(),
                None => println!("usage: /dungeon reset <loaded world key>"),
            },
            Some("send") => {
                let (Some(who), Some(key)) = (w.get(2), w.get(3)) else {
                    println!("usage: /dungeon send <player> <world key> [x y z]");
                    continue;
                };
                let Some(factory) = &factory else {
                    println!("/dungeon send: dungeons are off on this server");
                    continue;
                };
                let at = (w.len() >= 7).then(|| w[4..7].iter().filter_map(|s| s.parse::<f32>().ok()).collect::<Vec<_>>()).filter(|v| v.len() == 3).map(|v| Vec3::new(v[0], v[1], v[2])).unwrap_or(Vec3::ZERO);
                let Some((e, name, pos, mut fx)) = players.iter_mut().find(|p| p.1.0.eq_ignore_ascii_case(who)) else {
                    println!("/dungeon send: no player {who}");
                    continue;
                };
                let origin = pos.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
                if crate::dungeons::resume_inside(&mut commands, &mut instances, factory, e, origin, key, at, 0.0, time.elapsed_secs(), &mut fx) {
                    println!("sending {} into {key} at ({:.1}, {:.1}, {:.1})", name.0, at.x, at.y, at.z);
                } else {
                    println!("/dungeon send: {} not sent into {key} (closed: the Room needs ror.enabled true; else too many worlds this run)", name.0);
                }
            }
            // `/dungeon jail <player> [minutes]` / `/dungeon release <player>`: the jail (`jail.*`).
            Some(verb @ ("jail" | "release")) => {
                let Some(who) = w.get(2) else {
                    println!("usage: /dungeon jail <player> [minutes, 0 = until released] | /dungeon release <player>");
                    continue;
                };
                let Some((e, ..)) = players.iter().find(|p| p.1.0.eq_ignore_ascii_case(who)) else {
                    println!("/dungeon {verb}: no player {who}");
                    continue;
                };
                let release = verb == "release";
                if !release && !crate::dungeons::jail_tuning::ENABLED.get() {
                    println!("/dungeon jail: the jail is off (set jail.enabled = true)");
                    continue;
                }
                let minutes = w.get(3).and_then(|m| m.parse::<f32>().ok());
                match jail.as_mut() {
                    Some(j) => {
                        j.0.push(crate::dungeons::JailRequest { player: e, minutes, release, by: "console".into() });
                        println!("/dungeon {verb}: {who} queued");
                    }
                    None => println!("/dungeon {verb}: the jail isn't running on this server"),
                }
            }
            Some("reach") => match w.get(2) {
                Some(who) => reach.0.push(who.to_string()),
                None => println!("usage: /dungeon reach <player>"),
            },
            _ => println!("usage: /dungeon [status] | /dungeon list <key> | /dungeon points | /dungeon loot <player> | /dungeon reach <player> | /dungeon reset <key> | /dungeon move <key> <mover id text> | /dungeon send <player> <key> [x y z] | /dungeon jail <player> [minutes] | /dungeon release <player>"),
        }
    }
}

/// rc80 (new-player walk): `/dungeon reach <player>`: from where the player stands in their dungeon,
/// a walking route (the NPCs' own grid search: steps and drops a body takes, no jumps, no spells) to
/// every chest with the doors, gates and webs as they are now. A blocked route names the shut thing
/// nearest where it stops. The nearest reachable chest's waypoints are printed for a scripted walk.
pub fn reach_report(
    mut asks: ResMut<DungeonReach>,
    dw: Res<DungeonWorlds>,
    instances: Res<DungeonInstances>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    players: Query<(&PlayerName, &Position, &PlayerWorld)>,
) {
    for who in std::mem::take(&mut asks.0) {
        let Some((name, pos, world)) = players.iter().find(|p| p.0.0.eq_ignore_ascii_case(&who)) else {
            println!("/dungeon reach: no player {who}");
            continue;
        };
        let Some(d) = (match world {
            PlayerWorld::Dungeon(k) => dw.worlds.get(k),
            PlayerWorld::Overland => None,
        }) else {
            println!("/dungeon reach: {} is not in a loaded dungeon", name.0);
            continue;
        };
        let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>()).with_mask(crate::dungeons::world_mask(world, &instances));
        let feet = pos.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let mut cache = crate::nav::NavCache::default();
        let shut: Vec<(String, Vec3)> = d
            .doors
            .iter()
            .filter(|x| !x.0.open)
            .map(|x| (format!("door {} {}", x.0.trigger, x.0.id), x.0.center))
            .chain(d.gates.iter().filter(|x| !x.0.unlocked).map(|x| (format!("gate {:?} {}", x.0.why, x.0.id), x.0.pos)))
            .chain(d.burnables.iter().filter(|x| x.0.state.burn_since == 0).map(|x| (format!("burnable {}", x.0.id), x.0.center)))
            .chain(d.movers.iter().filter(|x| x.0.state.move_since == 0).map(|x| (format!("mover {:?} {}", x.0.def.kind, x.0.def.id), x.0.def.root)))
            .collect();
        let mut best: Option<(f32, String, Vec<Vec3>)> = None;
        let (mut ok, mut all) = (0, 0);
        for (c, _) in &d.chests {
            all += 1;
            let mut s = crate::nav::Search::new(feet, c.pos);
            let path = loop {
                if let Some(p) = s.step(&mut cache, &spatial, &filter, 20_000) {
                    break p;
                }
            };
            let end = path.points.last().copied().unwrap_or(feet);
            let reached = end.with_y(0.0).distance(c.pos.with_y(0.0)) <= REACH.get() && (end.y - c.pos.y).abs() < 2.0;
            let len: f32 = std::iter::once(feet).chain(path.points.iter().copied()).collect::<Vec<_>>().windows(2).map(|w| w[0].distance(w[1])).sum();
            let kind = if c.boss { "boss-cache" } else if c.cache { "cache" } else { "stash" };
            let lock = match c.lock {
                Some(Some(l)) => format!(" padlock Alohomora {l}"),
                Some(None) => " padlock (key)".to_owned(),
                None => String::new(),
            };
            if reached {
                ok += 1;
                if c.lock.is_none() && !c.boss && best.as_ref().is_none_or(|b| len < b.0) {
                    best = Some((len, c.id.clone(), path.points.clone()));
                }
                println!("  reach {kind} {} ({:.1}, {:.1}, {:.1}){lock}: walkable, {len:.0} m", c.id, c.pos.x, c.pos.y, c.pos.z);
            } else {
                let by = shut.iter().min_by(|a, b| a.1.distance(end).total_cmp(&b.1.distance(end))).map_or("nothing shut nearby".to_owned(), |(n, p)| format!("{n}, {:.0} m from the stop", p.distance(end)));
                println!("  reach {kind} {} ({:.1}, {:.1}, {:.1}){lock}: BLOCKED {:.0} m short at ({:.1}, {:.1}, {:.1}); nearest shut: {by}", c.id, c.pos.x, c.pos.y, c.pos.z, path.short_m, end.x, end.y, end.z);
            }
        }
        println!("/dungeon reach: {} in {} (T{}): {ok} of {all} chest(s) walkable without spells from ({:.1}, {:.1}, {:.1})", name.0, d.key, d.band, feet.x, feet.y, feet.z);
        if let Some((len, id, pts)) = best {
            let route: Vec<String> = pts.iter().map(|p| format!("{:.2} {:.2}", p.x, p.z)).collect();
            println!("/dungeon reach: nearest open chest {id}, {len:.0} m: route {}", route.join(" ; "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc80: `/dungeon reach`'s system (spatial query + player queries) initialises.
    #[test]
    fn reach_report_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(reach_report);
        s.initialize(&mut w);
    }

    /// G42: `commands_in` (now also reading the entrance markers for `/dungeon points`) initialises.
    #[test]
    fn commands_in_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(commands_in);
        s.initialize(&mut w);
    }

    /// Dungeon-interact pass: the mover driver (collider + body queries) and the gates driver
    /// (now with the timeline) initialise.
    #[test]
    fn mover_systems_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(drive_movers);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(drive_gates);
        s.initialize(&mut w);
    }

    /// follow_loot initialises and mirrors the dungeon.loot property.
    #[test]
    fn follow_loot_initialises() {
        let mut world = World::new();
        world.insert_resource(DungeonWorlds { worlds: HashMap::new(), cfg: LootConfig { reset_secs: -1.0, ..LootConfig::default() }, pending: HashSet::new(), reach_any: HashSet::new(), parsing: HashMap::new() });
        use bevy::ecs::system::RunSystemOnce;
        world.run_system_once(follow_loot).expect("follow_loot params valid");
        assert_eq!(world.resource::<DungeonWorlds>().cfg, LootConfig::load_or_default());
    }

    /// G39: a skeletal sealed gate (HL `BP_MagicJailDoor`, `BP_TrickWall`) becomes a blocker box
    /// from its mesh's glTF bounds, placed by the part transform (rotation + scale).
    #[test]
    fn sealed_door_box_from_glb_bounds() {
        // VFX_SK_MagicJailDoor's real accessor bounds (rt_v13 cache).
        let j = serde_json::json!({
            "accessors": [{"min": [-2.009, 0.0158, -0.0835], "max": [2.0217, 3.6162, 0.1651]}, {"min": [0.0], "max": [1.0]}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "TEXCOORD_0": 1}}]}]
        });
        let (lo, hi) = glb_json_bounds(&j).expect("bounds");
        assert!((hi.x - lo.x - 4.0307).abs() < 1e-3);
        // Castle_Dungeon_10:BP_MagicJailDoor_5: rotated 90 degrees about Y, scale 1.05.
        let part = Transform { translation: Vec3::new(21.9098, -4.8707, -35.996), rotation: Quat::from_xyzw(0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2), scale: Vec3::splat(1.05) };
        let (size, tf) = bounds_box(lo, hi, part);
        assert!((size.x - 4.0307 * 1.05).abs() < 1e-2, "{size}");
        assert!((size.y - 3.6004 * 1.05).abs() < 1e-2);
        assert_eq!(size.z, 0.3, "thin slab padded to 0.3 m");
        // Centre lifted to mid-height above the door's base, still in the doorway's plane.
        assert!((tf.translation.y - (-4.8707 + 1.05 * (0.0158 + 3.6162) / 2.0)).abs() < 1e-3);
        assert!((tf.translation.x - 21.9098).abs() < 0.1);
        // No POSITION bounds: nothing to block with.
        assert!(glb_json_bounds(&serde_json::json!({"accessors": [], "meshes": []})).is_none());
    }

    #[test]
    fn braziers_cluster_and_gate_the_nearest_door() {
        let braziers = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(4.0, 0.0, 0.0), Vec3::new(60.0, 0.0, 0.0)];
        let c = clusters(&braziers, CLUSTER_M.get());
        assert_eq!(c, vec![vec![0, 1], vec![2]]);
        // Door 0 is padlocked (already a gate), door 1 is near the first pair, door 2 is too far
        // from the lone brazier, door 3 is a storey up.
        let doors = [(Vec3::new(3.0, 0.0, 2.0), true), (Vec3::new(10.0, 0.5, 0.0), false), (Vec3::new(90.0, 0.0, 0.0), false), (Vec3::new(2.0, 9.0, 0.0), false)];
        assert_eq!(link_gates(&braziers, &c, &doors), vec![(1, 0)]);
    }

    #[test]
    fn contested_drop_is_a_tenth_capped() {
        use crate::economy::Switches;
        assert_eq!(pvp_drop_with(150, Switches::ON), 15);
        assert_eq!(pvp_drop_with(5000, Switches::ON), 40, "economy Stage A: cap 40");
        assert_eq!(pvp_drop_with(5000, Switches::OFF), 200, "escape: the old cap");
        assert_eq!(pvp_drop_with(5, Switches::ON), 0);
    }

    #[test]
    fn a_burnt_web_is_gone_until_the_reset() {
        let def = ReactDef::from_json("burnable", None);
        let mut s = WorldReact::default();
        ignite(&mut s, &def, 1.5, Vec3::ZERO, 100);
        assert!(s.burning(101));
        assert!(s.gone_since > s.charred_at && s.charred_at > 100);
        assert!(s.gone(s.gone_since + 1_000_000), "no respawn: only the dungeon reset brings it back");
    }

    /// The Room of Requirement keeps its doors but has no chests to loot.
    #[test]
    fn the_room_of_requirement_is_a_plain_room() {
        let v = serde_json::json!({"objects": [
            {"id": "L:Chest_1", "family": "chest", "class": "BP_Chest_C", "t": [1.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]},
            {"id": "L:Door_1", "family": "door", "class": "BP_Door_Template_C", "t": [3.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0], "params": {"locked": 1}}
        ]});
        let mut w = parse_world("Sanctuary", Path::new("."), &v, 2, RoomAllocator::default().allocate(), 1, vec![Vec3::new(1.0, 0.0, 2.0)], None);
        assert_eq!(w.chests.len(), 1);
        let gates = w.gates.len();
        plain_room(&mut w);
        assert!(w.chests.is_empty() && w.boss_spots.is_empty() && w.guardian.is_none());
        assert_eq!(w.gates.len(), gates, "doors stay as they were");
        assert!(crate::dungeons::is_room_of_requirement("Sanctuary") && !crate::dungeons::is_room_of_requirement("Cav_Dungeon_03"));
    }

    /// Loopcheck: no dungeon chest is padlocked in HL's data and only GobMine_Dungeon_07's chieftain guards a cache, so
    /// the cache pool was out of reach. A bossless dungeon's final volume guards the one chest nearest it (within
    /// `dungeon.boss_cache_m`); a dungeon with a boss keeps HL's caches; too far, no cache.
    #[test]
    fn the_final_room_guards_a_cache() {
        let chest = |id: &str, x: f32| serde_json::json!({"id": id, "family": "chest", "class": "BP_M_Container_C", "t": [x, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]});
        let v = serde_json::json!({"objects": [chest("L:Near", 104.0), chest("L:Nearer", 102.0), chest("L:Far", 10.0)]});
        let room = || RoomAllocator::default().allocate();
        let spot = Vec3::new(100.0, 0.0, 0.0);
        let w = parse_world("Cav_Dungeon_05", Path::new("."), &v, 2, room(), 2, vec![], Some(spot));
        let kind = |w: &DWorld, id: &str| w.chests.iter().find(|c| c.0.id == id).map(|c| (c.0.cache, c.0.boss)).unwrap();
        assert_eq!(w.guardian, Some(spot));
        assert_eq!((kind(&w, "L:Nearer"), kind(&w, "L:Near"), kind(&w, "L:Far")), ((true, true), (false, false), (false, false)), "only the nearest");
        // A boss guards its own caches; the final room adds none.
        let mut b = parse_world("GobMine_Dungeon_07", Path::new("."), &v, 2, room(), 4, vec![Vec3::new(9.0, 0.0, 0.0)], Some(spot));
        assert_eq!((b.guardian, kind(&b, "L:Far"), kind(&b, "L:Nearer")), (None, (true, true), (false, false)));
        // No chest within reach of the final volume, or of a boss: the nearest one in the dungeon is still its cache.
        let far = parse_world("Cav_Dungeon_05", Path::new("."), &v, 2, room(), 2, vec![], Some(Vec3::new(500.0, 0.0, 0.0)));
        assert!(far.guardian.is_some() && kind(&far, "L:Near") == (true, true) && far.chests.iter().filter(|c| c.0.cache).count() == 1);
        let lone = parse_world("Pensieve_Tomb_1", Path::new("."), &v, 2, room(), 4, vec![Vec3::new(-400.0, 0.0, 0.0)], None);
        assert!(lone.guardian.is_none() && kind(&lone, "L:Far") == (true, true) && lone.chests.iter().filter(|c| c.0.boss).count() == 1);
        let none = parse_world("Cav_Dungeon_05", Path::new("."), &serde_json::Value::Null, 2, room(), 2, vec![], Some(spot));
        assert!(none.guardian.is_none(), "no chest, no guardian");
        assert!(crate::dungeon_loot::GUARDIAN_CACHE.get(), "default on");
        // Sealed until the final volume is cleared this cycle; opened once; sealed again after the reset.
        let mut w = w;
        assert!(!guardian_opens(&mut w, |_, _| false) && !w.boss_down);
        assert!(guardian_opens(&mut w, |k, at| k == "Cav_Dungeon_05" && at == spot) && w.boss_down);
        assert!(!guardian_opens(&mut w, |_, _| true), "already open this cycle");
        w.reset();
        assert!(!w.boss_down && w.guardian == Some(spot), "a new cycle seals it again");
        assert!(!guardian_opens(&mut b, |_, _| true), "a boss's dungeon opens on the boss, not the room");
    }

    /// Cachecheck: Pensieve_Tomb_2's boss caches were Tomb Protector statues and Cav_Dungeon_05's corpses and Moonstone
    /// nodes (every loot-drop actor is exported as a "chest"); Cav_Dungeon_03's cache followed two snipers, not the
    /// Accromantula's arena, and Castle_Dungeon_19's stood nearer the arrival than the fight.
    #[test]
    fn only_containers_are_caches_and_some_are_placed_by_hand() {
        let obj = |id: &str, class: &str, x: f32| serde_json::json!({"id": id, "family": "chest", "class": class, "t": [x, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]});
        let named = "Sub_Cav_Dungeon_03_Tech:BP_M_Container_0";
        let v = serde_json::json!({"objects": [
            obj("L:Statue", "BP_TombProtector_C", 100.0), obj("L:Corpse", "BP_Corpse_Container_WebbedBody_A_C", 101.0),
            obj("L:Ore", "BP_Moonstone_L_C", 99.0), obj("L:Bag", "BP_S_BagContainer_C", 130.0), obj(named, "BP_M_Container_C", 400.0)
        ]});
        let room = || RoomAllocator::default().allocate();
        let spot = Vec3::new(100.0, 0.0, 0.0);
        let caches = |w: &DWorld| w.chests.iter().filter(|c| c.0.boss).map(|c| c.0.id.clone()).collect::<Vec<_>>();
        let b = parse_world("Pensieve_Tomb_2", Path::new("."), &v, 2, room(), 5, vec![spot], None);
        assert_eq!(caches(&b), ["L:Bag"], "a boss among a statue, a corpse and an ore node guards the nearest container");
        assert!(b.chests.iter().filter(|c| c.0.id != "L:Bag").all(|c| !c.0.cache), "the others stay stashes");
        let w = parse_world("Cav_Dungeon_05", Path::new("."), &v, 2, room(), 2, vec![], Some(spot));
        assert_eq!((caches(&w), w.guardian), (vec!["L:Bag".to_owned()], Some(spot)));
        let c = parse_world("Cav_Dungeon_03", Path::new("."), &v, 2, room(), 1, vec![], Some(spot));
        assert_eq!(caches(&c), [named], "the hand-placed chest, however far");
        let far = parse_world("Pensieve_Tomb_2", Path::new("."), &v, 2, room(), 5, vec![Vec3::new(-400.0, 0.0, 0.0)], None);
        assert_eq!(caches(&far), ["L:Ore"], "no container within reach of the fight: the nearest stash");
        assert_eq!(guardian_override("Cav_Dungeon_03"), Some(Vec3::new(22.12, -0.42, 61.03)));
        assert_eq!((guardian_override("Castle_Dungeon_19"), guardian_override("Cav_Dungeon_05")), (None, None));
        assert!(CACHE_AT.iter().any(|c| c.0 == "Castle_Dungeon_19"));
        assert!(["BP_M_Container_C", "BP_S_Container_C", "BP_S_BagContainer_C", "BP_M_ContainerBlue_C", "BP_M_TreasureChest_C", "BP_Chest_C"].iter().all(|c| is_container(c)));
        assert!(["BP_SpiderEggs_C", "BP_Moonstone_L_C", "BP_TombProtector_Grunt_Melee_C", "BP_Corpse_Container_Inferi_A_C", "BP_Troll_Crate_C", ""].iter().all(|c| !is_container(c)));
    }

    /// Loopcheck 2 (GobMine_Dungeon_07): both chieftains fell together and everyone heard "GoblinChieftain has fallen"
    /// twice; and the player who emptied a cache was told someone else got there first.
    #[test]
    fn a_boss_falls_once_a_cycle_and_a_cache_knows_its_opener() {
        let mut w = test_world("GobMine_Dungeon_07", 4, &[("L:Cache", Vec3::ZERO, true)]);
        w.chests[0].0.boss = true;
        assert_eq!(boss_falls(&mut w, "Goblin Chieftain").as_deref(), Some("Goblin Chieftain has fallen — the guardian's cache is open!"));
        assert!(w.boss_down && w.chests[0].1.dirty);
        assert_eq!(boss_falls(&mut w, "Goblin Chieftain"), None, "the second chieftain: no second notice");
        w.reset();
        assert!(boss_falls(&mut w, "Goblin Chieftain").is_some(), "a new cycle");
        let c = &mut w.chests[0].0;
        c.taken = true;
        c.looted_by.insert(7);
        assert_eq!(taken_notice(c, 7), "You have already emptied this cache.");
        assert_eq!(taken_notice(c, 8), "Someone got here first — the cache is empty.");
    }

    #[test]
    fn incendio_cone_reaches_ahead_only() {
        assert!(in_cone(Vec3::ZERO, Vec3::Z, 6.0, 30.0, Vec3::new(0.5, 0.0, 4.0)));
        assert!(!in_cone(Vec3::ZERO, Vec3::Z, 6.0, 30.0, Vec3::new(0.0, 0.0, -4.0)));
        assert!(!in_cone(Vec3::ZERO, Vec3::Z, 6.0, 30.0, Vec3::new(0.0, 0.0, 12.0)));
    }

    /// rc76: the launch economy in the real `chests` system: a stash rolls once per account a cycle (an alt
    /// or a relog doesn't roll it again), stashes pay no gold, caches pay under the account's daily gold
    /// allowance, and `/dungeon loot`'s admin reach opens chests from anywhere. `OPENHL_DUNGEON_GOODS=0`
    /// (Switches::RC75 + rc75's table) puts the stash purse and per-character stashes back.
    #[test]
    fn chests_pay_goods_per_account() {
        use crate::{economy::{EconomyDaily, Switches}, inventory::{GearCatalog, Inventory}, persist::{ChestClaimed, Persisted}};
        let run = |sw: Switches, cfg: LootConfig, spent: u32| {
            let mut app = App::new();
            app.add_plugins(MinimalPlugins);
            app.add_message::<ChestClaimed>();
            let conn = rusqlite::Connection::open_in_memory().unwrap();
            let spec: Vec<(String, Vec3, bool)> = (0..12).map(|i| (format!("C{i:02}"), Vec3::new(100.0, 0.0, 0.0), i >= 6)).collect();
            let refs: Vec<(&str, Vec3, bool)> = spec.iter().map(|(a, b, c)| (a.as_str(), *b, *c)).collect();
            app.insert_resource(sw)
                .insert_resource({
                    let mut d = EconomyDaily::default();
                    d.pinned_day = Some(1);
                    d.add_tally(None, 7, crate::dungeon_loot::GOLD_TALLY, spent);
                    d
                })
                .init_resource::<DungeonUses>()
                .insert_resource(DungeonWorlds::test_new(vec![test_world("Cairn_Dungeon_8", 3, &refs)], cfg))
                .insert_resource(crate::collectibles::WorldObjects::with_db(None))
                .insert_resource(GearCatalog::load(&conn))
                .add_systems(Update, (chests, crate::inventory::grant_chest_loot).chain());
            let body = |app: &mut App, pid: u64| {
                app.world_mut()
                    .spawn((
                        crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(pid), placed: true, spawned_at: 0.0, cell: None },
                        Position(Vec3::ZERO),
                        PlayerWorld::Dungeon("Cairn_Dungeon_8".into()),
                        PlayerId(pid),
                        PlayerName(format!("p{pid}")),
                        Inventory::default(),
                        shared::inventory::GearPower::default(),
                        Persisted::new(7, pid as i64, 0.0, None, 30.0),
                    ))
                    .id()
            };
            let (main, alt) = (body(&mut app, 1), body(&mut app, 2));
            app.update();
            // Out of reach: nothing; with the admin reach: every chest.
            let ids: Vec<String> = spec.iter().map(|c| c.0.clone()).collect();
            app.world_mut().resource_mut::<DungeonUses>().0.extend(ids.iter().map(|id| (main, id.clone())));
            app.update();
            assert_eq!(app.world().get::<Inventory>(main).unwrap().money, 0, "out of reach");
            app.world_mut().resource_mut::<DungeonWorlds>().reach_any.insert(main);
            app.world_mut().resource_mut::<DungeonUses>().0.extend(ids.iter().map(|id| (main, id.clone())));
            app.update();
            let main_gold = app.world().get::<Inventory>(main).unwrap().money;
            let main_items: u32 = app.world().get::<Inventory>(main).unwrap().items.iter().map(|s| s.qty).sum();
            // The alt (same account) tries the stashes in the same cycle.
            app.world_mut().resource_mut::<DungeonWorlds>().reach_any.insert(alt);
            app.world_mut().resource_mut::<DungeonUses>().0.extend(ids.iter().take(6).map(|id| (alt, id.clone())));
            app.update();
            let alt_items: u32 = app.world().get::<Inventory>(alt).unwrap().items.iter().map(|s| s.qty).sum();
            let tally = app.world_mut().resource_mut::<EconomyDaily>().tally(7, crate::dungeon_loot::GOLD_TALLY);
            (main_gold, main_items, alt_items, tally)
        };
        let (gold, items, alt, tally) = run(Switches::ON, LootConfig::default(), 0);
        assert!(gold > 0 && gold <= crate::dungeon_loot::GOLD_DAILY_MAX.get(), "caches pay under the allowance: {gold}");
        assert!(gold >= 6, "every chest pays a small purse (T3 3-7 x 1.25): {gold}");
        assert_eq!(tally, gold, "the day's dungeon gold is tallied for the account");
        assert!(items > 0);
        assert_eq!(alt, 0, "an alt can't roll the account's stashes again this cycle");
        let (gold75, _, alt75, _) = run(Switches::RC75, LootConfig::stage_a(), 0);
        assert!(gold75 > gold, "rc75 paid every chest: {gold75} vs {gold}");
        assert!(alt75 > 0, "rc75: stashes per character");
        // Most of the day's allowance already taken (another dungeon, character or realm): the rest only.
        let max = crate::dungeon_loot::GOLD_DAILY_MAX.get();
        let (capped, _, _, total) = run(Switches::ON, LootConfig::default(), max - 3);
        assert_eq!((capped, total), (3, max), "the day's allowance");
    }
}
