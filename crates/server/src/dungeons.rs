//! Dungeons & separate worlds (backlog item 4, docs/design/dungeons.md). Each separate world (a
//! cave, a castle dungeon, the Room of Requirement...) is built on demand from the install the
//! first time anyone enters it (`hlassets::worldindex::build_separate_world` +
//! `RtWorld::open_separate_world`), then kept resident for the rest of the run — "one shared
//! instance per dungeon" (the design's simplification; no per-party instancing yet: everyone who
//! goes through the same door shares it). Direct runtime world only: `--cache` servers have no
//! [`DungeonFactory`], same posture as Floo without a game DB.
//!
//! **Isolation.** Every separate world sits in its own small *local* frame near the engine
//! origin (`origin_ue_cm = [0,0,0]`), so two simultaneously active dungeons would otherwise
//! occupy the same raw coordinates as each other and as the Overland near its own origin. Avian
//! `CollisionLayers` keeps them apart: the Overland and ordinary players use the engine default
//! (membership + filter bit 0, i.e. every entity without this module's say-so), each dungeon
//! instance gets its own single higher bit for both its colliders and any player currently inside
//! it, and bit masks never overlap — see [`DungeonInstances::alloc_layer`].
//!
//! **Flow** (mirrors `floo`'s two-phase hold). A marker in reach sends [`DungeonEnterRequest`]
//! (a `DungeonEntrances.DungeonName`, or [`data::EXIT_TOKEN`] meaning "take me out of here").
//! [`receive_requests`] validates it (a known marker, in reach, not already travelling) and
//! inserts [`DungeonHold`] (pins the player at the origin, like [`crate::TpHold`]) + bumps
//! [`DungeonFx`] right away, so every client raises the loading overlay / starts its own copy of
//! the destination's content immediately. Building the destination instance (or, when leaving,
//! just confirming the Overland's own collision) happens on a background thread; [`advance`]
//! releases the hold once it is ready (or after a timeout): snaps position/rotation, switches
//! [`PlayerWorld`], the player's room and its physics layer, and leaves a plain [`crate::TpHold`]
//! for the final ground snap, exactly like Floo's own arrival.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use avian3d::prelude::*;
use bevy::prelude::*;
use hlassets::export::world::RtWorld;
use lightyear::prelude::{MessageReceiver, MessageSender, RoomAllocator, RoomId, Rooms, server::ClientOf};
use shared::{
    movement::FLOAT_HEIGHT,
    net::{DungeonEnterRequest, DungeonFx, PlayerName, PlayerWorld, ReliableChannel, ServerNotice},
    worldcol::{MeshCache, TierColStats, build_tier_colliders_par},
};

#[path = "../../client/src/dungeons/data.rs"]
mod data;
pub use data::{DungeonMarker, ROOM_OF_REQUIREMENT, is_room_of_requirement};

/// The Overland's collision layer bit (every ordinary entity, by avian's own default).
pub const OVERLAND_LAYER: u32 = 1;
/// Highest dungeon slot (`1 << 1 ..= 1 << MAX_SLOT`): 28 distinct worlds visited in one server
/// run before new entrance requests start being refused (logged; a restart clears it; unloaded
/// worlds' bits are reused). Not a per-instance cap — "one shared instance per dungeon" has no
/// limit on occupants. Bit 29 is HL's invisible player blockers
/// (`shared::worldcol::colliders::BLOCKER_LAYER`), 30 the client's creature proxies, 31 client-only.
const MAX_SLOT: u32 = 28;
/// This module's tunables as `dungeons.*` properties (docs/properties/dungeons.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "dungeons";
        /// Entering or leaving a dungeon holds the player at least this long (the door transition plays).
        #[prop(unit = "s", min = 0.0)]
        pub static MIN_HOLD_S: f32 = 1.0;
        /// ...and at most this long while the destination's collision loads.
        #[prop(unit = "s", min = 0.0)]
        pub static HOLD_TIMEOUT_S: f32 = 30.0;
        /// M08: a dungeon world nobody has been in (or travelling to) for this long is unloaded:
        /// its collision, puzzle/chest state and creatures are dropped and its physics layer slot
        /// freed, so a long-running public server doesn't keep every visited world in memory. The
        /// next entry rebuilds it fresh, like a reset. 0 = never unload. Keep it above
        /// `dungeon.reset_secs` so an unload never cuts a cycle short.
        #[prop(unit = "s", min = 0.0)]
        pub static UNLOAD_AFTER_S: f32 = 900.0;
        /// rc151: ...or this long, when it has nothing to remember: no door open, brazier lit,
        /// puzzle solved, gate unlocked, chest looted or boss down this cycle (its rebuild is the
        /// same world). A dirty world still waits for its empty reset (`dungeon.reset_secs`),
        /// after which it is clean. Each loaded world holds its collision (about 0.1-0.5 GB).
        /// 0 = only `unload_after_s`. `OPENHL_UNLOAD_CLEAN=0`: only `unload_after_s` (rc150).
        #[prop(unit = "s", min = 0.0)]
        pub static UNLOAD_CLEAN_AFTER_S: f32 = 120.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// The jail's tunables as `jail.*` properties (docs/properties/jail.md; see [`Jailed`]).
pub mod jail_tuning {
    shared::tunables! {
        prefix = "jail";
        /// The server-side switch for the jail (Stream W, 2026-10-21): `true` lets admins
        /// (`/dungeon jail <player> [minutes]`) and plugins (the built-in `openhl.jail` service,
        /// `call-service("openhl.jail", "send", ...)`) send a player to `jail.world`; off, every such
        /// request is refused (logged) and anyone still held is released. The jail is server-only:
        /// a held player is taken there wherever they are (out of another dungeon first), its way
        /// out refuses them, and a knock-out there brings them straight back from the Hospital Wing.
        /// The world's Overland entrance stays as `dungeons.disabled` says (sealed by default).
        #[prop()]
        pub static ENABLED: bool = false;
        /// The separate world the jail sends players to (HL's Azkaban by default: its `_Tech`
        /// PlayerStart is the arrival, its 2 baked probe volumes light it).
        #[prop()]
        pub static WORLD: String = "Azkaban_Dungeon".to_owned();
        /// A sentence's length when the request names none (minutes; 0 = until released).
        #[prop(unit = "min", min = 0.0)]
        pub static DEFAULT_MINUTES: f32 = 10.0;
    }
}

/// What the install can build on demand, mirroring the Overland's own `RtWorld` (set only when
/// the server opened its direct runtime world; see `main::open_direct`).
#[derive(Resource, Clone)]
pub struct DungeonFactory {
    pub provider: Arc<hlassets::provider::Provider>,
    pub build: String,
    pub cache_root: PathBuf,
}

/// Every `DungeonEntrances` marker (loaded once like Floo's points; see [`load_points`]).
#[derive(Resource, Default)]
pub struct DungeonPoints(pub Vec<DungeonMarker>);

/// Opens `db` read-only (same convention as `floo::load_points` / `population.rs`: no [`Install`],
/// no pak extraction — the client must have run at least once) and converts every row.
pub fn load_points(db: &std::path::Path, origin_ue_cm: [f32; 3]) -> anyhow::Result<Vec<DungeonMarker>> {
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| anyhow::anyhow!("{}: {e}", db.display()))?;
    let rows = hlassets::gamedb::dungeon_entrance_rows(&conn)?;
    Ok(data::markers_from_rows(rows, origin_ue_cm))
}

/// Collision bodies plus the real exit door's position (`objects.json`'s nearest `"door"`-family
/// object to the local origin — docs/design/dungeons.md "Next"; `None` if the sweep found none),
/// found on the same background thread since it's already holding the open `RtWorld`.
/// rc153: the last item is each collider's mass properties, worked out on the build thread ([`premass`]; `None`:
/// `OPENHL_DUNGEON_FAST_INSERT=0`, avian's own insert as before).
type BuildResult = (Vec<(Collider, Transform)>, TierColStats, Option<[f32; 3]>, PathBuf, Option<Vec3>, Vec<Vec3>, Option<Vec<Option<ColliderMassProperties>>>);

/// rc153: one collider waiting to be spawned: the shape, its pose, one of HL's invisible player blockers, its mass
/// properties when the build thread worked them out.
type Todo = (Collider, Transform, bool, Option<ColliderMassProperties>);

enum Collision {
    // `Mutex`: `Receiver` is `Send` but not `Sync`, and a `Resource` must be both (matches
    // `WorldCollision::done`'s own wrapping of its channel receiver).
    Building(Mutex<mpsc::Receiver<Result<BuildResult, String>>>),
    /// rc152: built; its colliders go in a chunk a frame within [`PACE_BUDGET_MS`] while its
    /// travellers stay in their hold. `todo` is drained from the end by a queued world command
    /// ([`pace_spawns`]); the bool: one of HL's invisible player blockers.
    Spawning { todo: Shared<Todo>, spawned: Shared<Entity>, since: std::time::Instant, frames: u32 },
    // The entities aren't read back yet (kept for a future "unload an empty instance" pass —
    // docs/design/dungeons.md "Next"); only whether this is `Ready` matters today.
    #[allow(dead_code)]
    Ready(Vec<Entity>),
    Failed,
}

/// One separate world kept alive for the run.
struct Instance {
    layer: u32,
    collision: Collision,
    /// The real door nearest the local origin, once its objects have been read (`None` until
    /// then, or if the sweep found no door object at all).
    exit: Option<Vec3>,
    /// The instance's one tier dir (its `objects.json`: `crate::dungeon_world`'s puzzles and
    /// chests), once built.
    tier_dir: Option<PathBuf>,
    /// Feet where the first ordinary arrival landed (the ground the release found under the
    /// local origin). With no door, the exit stand-in sits at [`data::LOCAL_EXIT_MARKER`]
    /// relative to it, not to the origin: in a world whose floor isn't at y 0 (Castle_Dungeon_19
    /// lands at y 19.3) an origin-relative marker was out of reach from anywhere a player stands.
    landing: Option<Vec3>,
    /// Where an ordinary arrival is placed when the local origin has no floor ([`arrival_spot`]);
    /// `None`: at the origin, as before.
    arrival: Option<Vec3>,
}

/// On every static collider of a dungeon instance (and its gate blockers): which world it
/// belongs to, so a spell door can disable its own pieces without touching the Overland's
/// colliders at the same raw coordinates (docs/design/dungeons.md §3).
#[derive(Component, Clone, Debug)]
pub struct DungeonCollider(pub String);

/// Lazily built separate worlds, by world key (`DungeonMarker::world_key`).
#[derive(Resource)]
pub struct DungeonInstances {
    by_key: HashMap<String, Instance>,
    next_slot: u32,
    /// Layer bits of unloaded worlds, reused before a new slot (M08).
    free: Vec<u32>,
    /// rc152: unloaded worlds whose colliders are still being despawned a chunk a frame; each
    /// holds its layer bit until the last one is gone.
    draining: Vec<Drain>,
    /// rc152: the main-thread time of the paced collider spawns / despawns.
    pace: SpawnPace,
    /// rc152: most collider operations of each kind a frame (tests; normally only the clock).
    pace_cap: usize,
    /// rc153: how long the rest of the last frames took ([`spawn_budget_ms`]).
    frame: FrameClock,
}

/// rc153: the server's own frame work outside the paced spawns/despawns, for [`spawn_budget_ms`]
/// ([`frame_start`] in `First`, [`frame_end`] in `Last`).
#[derive(Default)]
struct FrameClock {
    start: Option<std::time::Instant>,
    /// The last two frames' work without the paced batches (ms): a frame with a fixed tick is longer than one without.
    other_ms: [f32; 2],
}

impl Default for DungeonInstances {
    fn default() -> Self {
        DungeonInstances { by_key: HashMap::new(), next_slot: 0, free: vec![], draining: vec![], pace: SpawnPace::default(), pace_cap: usize::MAX, frame: FrameClock::default() }
    }
}

/// rc152: a list a queued world command works through (see [`pace_spawns`], [`pace_despawns`]).
type Shared<T> = Arc<Mutex<Vec<T>>>;

/// rc152: an unloaded world's colliders still to despawn (see [`DungeonInstances::draining`]).
struct Drain {
    key: String,
    layer: u32,
    ents: Shared<Entity>,
    since: std::time::Instant,
}

/// rc152 (`OPENHL_DUNGEON_PACED`, default on): a dungeon world's colliders are spawned (on entry)
/// and despawned (after an unload) a chunk a frame within [`PACE_BUDGET_MS`] of main-thread time,
/// so nobody but its travellers notices a world being built or dropped. Before, all 3-20k went in
/// or out in one frame: a 0.3-1.1 s whole-server stall on every build and 0.05-0.25 s on every
/// unload. Off: one frame (rc151).
pub(crate) fn paced_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_DUNGEON_PACED"))
}

/// rc152: main-thread time a frame may spend spawning dungeon colliders, and as much again
/// despawning them (ms). The server frame is 8.3 ms at 120 Hz; the Overland's own streaming takes
/// 2.5 ms. One collider costs 2 µs to over 1 ms (avian computes a trimesh's mass properties as it
/// is inserted), so the batch is cut by the clock, not by a count.
const PACE_BUDGET_MS: f32 = 4.0;

/// rc152: the main-thread time the paced batches took (logged when a world is in or out).
#[derive(Clone, Default)]
struct SpawnPace(Arc<Mutex<PaceState>>);

#[derive(Default)]
struct PaceState {
    /// The longest batch and the batch total since the last [`SpawnPace::take_report`] (ms).
    max_ms: f32,
    sum_ms: f32,
    /// rc153: this frame's batches (ms), taken by [`frame_end`].
    frame_ms: f32,
}

impl SpawnPace {
    fn record(&self, ms: f32) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.max_ms = s.max_ms.max(ms);
        s.sum_ms += ms;
        s.frame_ms += ms;
    }

    /// rc153: this frame's batches so far (ms), reset.
    fn take_frame(&self) -> f32 {
        std::mem::take(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()).frame_ms)
    }

    /// (longest batch, total) since the last call, ms.
    fn take_report(&self) -> (f32, f32) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (std::mem::take(&mut s.max_ms), std::mem::take(&mut s.sum_ms))
    }
}

/// rc152: works through `jobs` (pops from the end, `op` on each) until `budget` has passed, at
/// least one a frame; at most `cap` (tests). Returns how many ran.
fn run_paced<T>(jobs: &[Shared<T>], budget: std::time::Duration, cap: usize, mut op: impl FnMut(usize, T)) -> usize {
    let t0 = std::time::Instant::now();
    let mut n = 0;
    for (j, list) in jobs.iter().enumerate() {
        let mut list = list.lock().unwrap_or_else(|e| e.into_inner());
        while n < cap && (n == 0 || t0.elapsed() < budget) {
            let Some(x) = list.pop() else { break };
            op(j, x);
            n += 1;
        }
    }
    n
}

/// rc152: one frame's collider spawns for every world spawning (queued; runs where commands apply).
/// `jobs`: (key, world layer bit, its todo, its spawned list). rc153: `budget_ms` ([`spawn_budget_ms`]).
fn pace_spawns(commands: &mut Commands, pace: &SpawnPace, cap: usize, budget_ms: f32, jobs: Vec<(String, u32, Shared<Todo>, Shared<Entity>)>) {
    let pace = pace.clone();
    commands.queue(move |world: &mut World| {
        let t0 = std::time::Instant::now();
        let todos: Vec<_> = jobs.iter().map(|j| j.2.clone()).collect();
        run_paced(&todos, std::time::Duration::from_secs_f32(budget_ms / 1000.0), cap, |j, (c, tf, b, mass)| {
            let (key, bit, _, spawned) = &jobs[j];
            let layers = if b { shared::worldcol::colliders::blocker_layers(*bit) } else { layer_of(*bit) };
            let e = spawn_collider(world, key, c, tf, layers, mass);
            spawned.lock().unwrap_or_else(|e| e.into_inner()).push(e);
        });
        pace.record(t0.elapsed().as_secs_f32() * 1000.0);
    });
}

/// rc153: one dungeon collider into `world`. `mass` (the build thread's [`premass`]; `None`: avian's own insert, rc152)
/// takes the cheap insert, which ends with the same components, pose and shape:
/// - the pose goes in as `Position` / `Rotation` (avian then sets the `Transform` to match). From a `Transform`,
///   avian's insert derives a `GlobalTransform` whose scale comes back out of the rotated matrix as 1 +- 1e-7, and its
///   collider hook "rescales" the shape to that: a rotated trimesh was copied vertex by vertex with a fresh BVH (a
///   ball became a convex hull), only for the first physics step to put the unit shape back. Most of a collider's
///   main-thread cost, and the reset made the mass pass walk it again;
/// - the collider goes in as a `Sensor` (whose mass the hook sets to zero without reading the shape), its
///   `ColliderDensity` is lifted and then the `Sensor` (so avian's "sensor removed" observer, which would compute the
///   mass, finds nothing to do), and the density and the precomputed mass properties go back on. No `Sensor` and no
///   sensor flag on its tree proxy are left.
fn spawn_collider(world: &mut World, key: &str, c: Collider, tf: Transform, layers: CollisionLayers, mass: Option<ColliderMassProperties>) -> Entity {
    let name = Name::new(format!("DungeonCollider:{key}"));
    let Some(mass) = mass.filter(|_| tf.scale == Vec3::ONE) else {
        return world.spawn((name, RigidBody::Static, c, tf, layers, DungeonCollider(key.to_owned()))).id();
    };
    let mut e = world.spawn((name, RigidBody::Static, c, Position(tf.translation), Rotation(tf.rotation), layers, DungeonCollider(key.to_owned()), Sensor));
    let density = e.take::<ColliderDensity>().unwrap_or_default();
    e.remove::<Sensor>();
    e.insert((density, mass));
    e.id()
}

/// rc153 (`OPENHL_DUNGEON_FAST_INSERT`, default on): dungeon colliders take [`spawn_collider`]'s cheap insert (their
/// mass properties worked out on the build thread, once per shared mesh: [`premass`]), and the server's
/// collider-mass pass skips a dungeon collider just spawned (`main::update_non_world_collider_mass`: its insert set
/// them). Off: avian's own insert from a `Transform` and the mass pass again on the next fixed tick (rc152).
pub(crate) fn fast_insert_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_DUNGEON_FAST_INSERT"))
}

/// rc153: each collider's mass properties exactly as avian's insert hook computes them (default density, unit scale:
/// the build bakes every scale into the shape), once per shared shape (the build gives every instance of a mesh the
/// same `Arc`). `None` for a collider with a scale of its own (the hook would rescale it first).
fn premass(cols: &[(Collider, Transform)]) -> Vec<Option<ColliderMassProperties>> {
    let density = ColliderDensity::default().0;
    let mut seen: HashMap<*const (), ColliderMassProperties> = HashMap::new();
    cols.iter()
        .map(|(c, _)| {
            if c.scale() != Vec3::ONE {
                return None;
            }
            let id = Arc::as_ptr(&c.shape_scaled().0) as *const ();
            Some(*seen.entry(id).or_insert_with(|| ColliderMassProperties::from(c.mass_properties(density))))
        })
        .collect()
}

/// rc153 (`OPENHL_DUNGEON_PACE_ADAPT`, default on): spawns get the frame's headroom under the fixed tick: what is left
/// of one 60 Hz tick ([`TICK_MS`], less [`FRAME_SLACK_MS`]) after the rest of the last two frames' work
/// ([`FrameClock`]), never less than rc152's [`PACE_BUDGET_MS`]. A frame that stays inside one tick never makes the
/// fixed loop catch up, so nobody's simulation or snapshots slow; the server loop (120 Hz) runs fewer, fuller frames
/// while a world goes in. Off: [`PACE_BUDGET_MS`] (rc152).
fn pace_adapt_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_DUNGEON_PACE_ADAPT"))
}

/// rc153 (`OPENHL_DUNGEON_PACE_SOLO`, default on, needs `OPENHL_DUNGEON_PACE_ADAPT`): while every player on the server
/// is in a dungeon hold (behind the loading curtain) a longer frame slows nobody's play: spawns get
/// [`SOLO_BUDGET_MS`]. Off: the frame's spare time only.
fn pace_solo_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_DUNGEON_PACE_SOLO"))
}

/// rc153: one fixed tick (ms) and the slack kept under it.
const TICK_MS: f32 = 1000.0 / shared::movement::TICK_HZ as f32;
const FRAME_SLACK_MS: f32 = 2.0;
/// rc153: spawn time a frame while only travellers are on the server (ms): two fixed ticks at most, far under the
/// 250 ms `server stall` line.
const SOLO_BUDGET_MS: f32 = 24.0;

/// rc153: this frame's spawn budget (ms): [`PACE_BUDGET_MS`] (rc152), or with [`pace_adapt_enabled`] the frame's
/// spare time (`other_ms`: [`FrameClock`]; less the despawn budget while a world is `draining`), or
/// [`SOLO_BUDGET_MS`] when `solo` (only travellers on the server).
fn spawn_budget_ms(other_ms: [f32; 2], draining: bool, solo: bool) -> f32 {
    if !pace_adapt_enabled() {
        return PACE_BUDGET_MS;
    }
    if solo && pace_solo_enabled() {
        return SOLO_BUDGET_MS;
    }
    let other = other_ms[0].max(other_ms[1]) + if draining { PACE_BUDGET_MS } else { 0.0 };
    (TICK_MS - FRAME_SLACK_MS - other).max(PACE_BUDGET_MS)
}

/// rc153: [`FrameClock`]'s start of a frame (`First`).
pub fn frame_start(instances: Option<ResMut<DungeonInstances>>) {
    if let Some(mut i) = instances {
        i.bypass_change_detection().frame.start = Some(std::time::Instant::now());
    }
}

/// rc153: [`FrameClock`]'s end of a frame (`Last`): its work less this frame's paced batches.
pub fn frame_end(instances: Option<ResMut<DungeonInstances>>) {
    let Some(mut i) = instances else { return };
    let i = i.bypass_change_detection();
    let Some(t0) = i.frame.start.take() else { return };
    let work = t0.elapsed().as_secs_f32() * 1000.0;
    let paced = i.pace.take_frame();
    i.frame.other_ms = [i.frame.other_ms[1], (work - paced).max(0.0)];
}

/// rc152: work for the one `dungeon-free` thread, in order: an unloaded world's colliders are
/// freed there, and the heap trim after its last batch follows them (so it finds their pages).
enum FreeJob {
    Drop(Vec<Collider>),
    Trim,
}

/// rc152: hands `job` to the `dungeon-free` thread (started on first use); inline if it can't run.
fn off_thread(job: FreeJob) {
    static TX: std::sync::OnceLock<Option<Mutex<mpsc::Sender<FreeJob>>>> = std::sync::OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<FreeJob>();
        std::thread::Builder::new()
            .name("dungeon-free".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        FreeJob::Drop(v) => drop(v),
                        FreeJob::Trim => trim_heap(),
                    }
                }
            })
            .ok()
            .map(|_| Mutex::new(tx))
    });
    let job = match tx {
        Some(tx) => match tx.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
            Ok(()) => return,
            Err(mpsc::SendError(job)) => job,
        },
        None => job,
    };
    match job {
        FreeJob::Drop(v) => drop(v),
        FreeJob::Trim => trim_heap(),
    }
}

/// rc152: one frame's collider despawns of every unloaded world (queued, like [`pace_spawns`]).
fn pace_despawns(commands: &mut Commands, pace: &SpawnPace, cap: usize, jobs: Vec<Shared<Entity>>) {
    let pace = pace.clone();
    commands.queue(move |world: &mut World| {
        let t0 = std::time::Instant::now();
        // The colliders themselves are freed on a thread: one big trimesh took up to 37 ms.
        let mut shapes = vec![];
        run_paced(&jobs, std::time::Duration::from_secs_f32(PACE_BUDGET_MS / 1000.0), cap, |_, e| {
            if let Ok(mut em) = world.get_entity_mut(e) {
                shapes.extend(em.take::<Collider>());
                em.despawn();
            }
        });
        pace.record(t0.elapsed().as_secs_f32() * 1000.0);
        if !shapes.is_empty() {
            off_thread(FreeJob::Drop(shapes));
        }
    });
}

impl DungeonInstances {
    /// This instance's physics layer bit (both membership and filter — see the module doc),
    /// `None` once [`MAX_SLOT`] distinct worlds have been visited this run.
    fn alloc_layer(&mut self, key: &str) -> Option<u32> {
        if let Some(i) = self.by_key.get(key) {
            return Some(i.layer);
        }
        if let Some(bit) = self.free.pop() {
            return Some(bit);
        }
        if self.next_slot >= MAX_SLOT {
            return None;
        }
        self.next_slot += 1;
        Some(1 << self.next_slot)
    }

    pub(crate) fn ready_colliders(&self, key: &str) -> Option<bool> {
        self.by_key.get(key).map(|i| matches!(i.collision, Collision::Ready(_) | Collision::Failed))
    }

    /// `key`'s physics layer, for anything else that needs to spawn isolated to that instance
    /// (M4b dungeon enemies — `enemies.rs`'s `spawn_enemy`). `None` before anyone has ever
    /// requested entry to `key` (no slot allocated yet), which an enemy spawner simply treats as
    /// "not active"; it never spawns bodies for a world nobody has entered.
    pub(crate) fn layer(&self, key: &str) -> Option<CollisionLayers> {
        self.by_key.get(key).map(|i| layer_of(i.layer))
    }

    /// `key`'s real exit door (see [`Instance::exit`]), for [`receive_requests`]'s "take me out"
    /// reach check — falls back to [`data::LOCAL_EXIT_MARKER`] exactly where the client's own exit
    /// marker does, so the two can never disagree on where the way out is.
    /// Built instances: (world key, layer bit, tier dir) — `crate::dungeon_world` loads each
    /// one's puzzles and chests from it.
    pub(crate) fn ready_worlds(&self) -> impl Iterator<Item = (&str, u32, &std::path::Path)> {
        self.by_key.iter().filter(|(_, i)| matches!(i.collision, Collision::Ready(_))).filter_map(|(k, i)| i.tier_dir.as_deref().map(|d| (k.as_str(), i.layer, d)))
    }

    /// rc149: where an arrival in `key` stands when nothing better is known (a rescue with no footing there, a saved
    /// spot with no floor): its arrival spot, else the first landing, else the local origin.
    pub(crate) fn arrival_of(&self, key: &str) -> Vec3 {
        self.by_key.get(key).and_then(|i| i.arrival.or(i.landing)).unwrap_or(Vec3::ZERO)
    }

    /// Tests: one built world `key` whose arrival spot is `at`.
    #[cfg(test)]
    pub(crate) fn with_arrival(key: &str, at: Vec3) -> Self {
        let mut d = DungeonInstances::default();
        d.by_key.insert(key.into(), Instance { layer: 2, collision: Collision::Failed, exit: None, tier_dir: None, landing: None, arrival: Some(at) });
        d
    }

    /// Is `key` built or building (M08: per-world caches elsewhere drop the rest)?
    pub(crate) fn is_loaded(&self, key: &str) -> bool {
        self.by_key.contains_key(key)
    }

    /// M08: forgets a built (or failed) world and frees its layer bit. Not one still building
    /// (its thread would deliver into nothing). The caller despawns its colliders and bodies.
    /// rc152: `ents` (its colliders) are despawned by [`Self::drain`], which frees the bit after
    /// the last one; none: freed at once. Not one still spawning its colliders either.
    fn unload(&mut self, key: &str, ents: Vec<Entity>) -> bool {
        if !self.can_unload(key) {
            return false;
        }
        let Some(i) = self.by_key.remove(key) else { return false };
        if ents.is_empty() {
            self.free.push(i.layer);
        } else {
            self.draining.push(Drain { key: key.to_owned(), layer: i.layer, ents: Arc::new(Mutex::new(ents)), since: std::time::Instant::now() });
        }
        true
    }

    /// Whether [`Self::unload`] would take `key` (built or failed, not building or spawning).
    fn can_unload(&self, key: &str) -> bool {
        self.by_key.get(key).is_some_and(|i| !matches!(i.collision, Collision::Building(_) | Collision::Spawning { .. }))
    }

    /// rc152: despawns this frame's share of unloaded worlds' colliders (all of them with pacing
    /// off, as before) and frees each world's layer bit once its last collider is gone (the frame
    /// after its last batch applied). `true`: one finished.
    fn drain(&mut self, commands: &mut Commands) -> bool {
        if self.draining.is_empty() {
            return false;
        }
        if !paced_enabled() {
            for d in &self.draining {
                for e in d.ents.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                    commands.entity(e).try_despawn();
                }
            }
        }
        let mut finished = false;
        let (free, pace) = (&mut self.free, &self.pace);
        self.draining.retain(|d| {
            if !d.ents.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return true;
            }
            if paced_enabled() {
                let (max, sum) = pace.take_report();
                info!("dungeon {}: collision despawned over {:.0} ms (main thread {sum:.0} ms, longest batch {max:.1} ms); layer bit {:#x} free", d.key, d.since.elapsed().as_secs_f32() * 1000.0, d.layer);
            }
            free.push(d.layer);
            finished = true;
            false
        });
        if !self.draining.is_empty() {
            pace_despawns(commands, &self.pace, self.pace_cap, self.draining.iter().map(|d| d.ents.clone()).collect());
        }
        finished
    }

    fn exit(&self, key: &str) -> Vec3 {
        let i = self.by_key.get(key);
        i.and_then(|i| i.exit).or_else(|| i.and_then(|i| i.landing).map(|l| l + data::LOCAL_EXIT_MARKER)).unwrap_or(data::LOCAL_EXIT_MARKER)
    }
}

/// M08: unloads dungeon worlds nobody has been in, or travelling to, for
/// [`tuning::UNLOAD_AFTER_S`]: despawns every collider tagged with the world
/// ([`DungeonCollider`]: statics, gate and sealed-door blockers), every non-player body still in
/// it (sleeping creatures), its puzzle/chest objects (`dungeon_world`), then frees its layer bit.
/// Checked once a second. A player who logged out inside it is taken back in by a rebuild.
#[allow(clippy::type_complexity)]
pub fn unload_idle(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut instances: ResMut<DungeonInstances>,
    mut worlds: Option<ResMut<crate::dungeon_world::DungeonWorlds>>,
    players: Query<&PlayerWorld, With<crate::ServerPlayer>>,
    holds: Query<&DungeonHold>,
    bodies: Query<(Entity, &PlayerWorld), Without<crate::ServerPlayer>>,
    colliders: Query<(Entity, &DungeonCollider)>,
    (mut idle_since, mut next, mut trim): (Local<HashMap<String, f32>>, Local<f32>, Local<bool>),
) {
    // rc151: the frame after an unload (its despawns applied), the freed pages go back to the OS.
    // rc152: after its last paced despawn.
    if std::mem::take(&mut *trim) {
        // rc152: off the main thread with pacing on (measured 0.3-88 ms on it), after the
        // unloaded colliders' own frees.
        if paced_enabled() {
            off_thread(FreeJob::Trim);
        } else {
            trim_heap();
        }
    }
    let now = time.elapsed_secs();
    if now >= *next {
        *next = now + 1.0;
        unload_due(&mut commands, now, &mut instances, worlds.as_deref_mut(), &players, &holds, &bodies, &colliders, &mut idle_since);
    }
    // rc152: unloaded worlds' colliders go a chunk a frame (all at once with pacing off, as
    // before); the trim follows the last one.
    if instances.drain(&mut commands) {
        *trim = heap_trim_enabled();
    }
}

/// [`unload_idle`]'s once-a-second pass: unloads every world empty for its [`unload_wait`].
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn unload_due(
    commands: &mut Commands,
    now: f32,
    instances: &mut DungeonInstances,
    mut worlds: Option<&mut crate::dungeon_world::DungeonWorlds>,
    players: &Query<&PlayerWorld, With<crate::ServerPlayer>>,
    holds: &Query<&DungeonHold>,
    bodies: &Query<(Entity, &PlayerWorld), Without<crate::ServerPlayer>>,
    colliders: &Query<(Entity, &DungeonCollider)>,
    idle_since: &mut HashMap<String, f32>,
) {
    let (full, clean_after, clean_rule) = (UNLOAD_AFTER_S.get(), UNLOAD_CLEAN_AFTER_S.get(), unload_clean_enabled());
    let mut busy: std::collections::HashSet<&str> = players.iter().filter_map(|w| if let PlayerWorld::Dungeon(k) = w { Some(k.as_str()) } else { None }).collect();
    busy.extend(holds.iter().filter_map(|h| if let Dest::Dungeon { key, .. } = &h.dest { Some(key.as_str()) } else { None }));
    let keys: Vec<String> = instances.by_key.keys().cloned().collect();
    idle_since.retain(|k, _| instances.by_key.contains_key(k));
    for key in keys {
        if busy.contains(key.as_str()) {
            idle_since.remove(&key);
            continue;
        }
        let since = *idle_since.entry(key.clone()).or_insert(now);
        // rc151: a world with nothing to remember goes early (its rebuild is the same world).
        let dirty = worlds.as_deref().and_then(|w| w.worlds.get(&key)).is_some_and(|d| d.cycle_dirty());
        let Some(after) = unload_wait(full, clean_after, dirty, clean_rule) else { continue };
        if now - since < after || !instances.can_unload(&key) {
            continue;
        }
        let ents: Vec<Entity> = colliders.iter().filter(|(_, c)| c.0 == key).map(|(e, _)| e).collect();
        let n_cols = ents.len();
        instances.unload(&key, ents);
        idle_since.remove(&key);
        let mut n_bodies = 0;
        for (e, w) in bodies {
            if matches!(w, PlayerWorld::Dungeon(k) if *k == key) {
                commands.entity(e).try_despawn();
                n_bodies += 1;
            }
        }
        let objects = worlds.as_deref_mut().map_or(0, |w| w.forget(&key, commands));
        info!("dungeon {key}: unloaded after {:.0} s empty, {} ({n_cols} colliders, {n_bodies} bodies, {objects} objects; {} world(s) still loaded)", now - since, if dirty { "dirty" } else { "clean" }, instances.by_key.len());
    }
}

/// rc151: how long a world must stand empty before [`unload_idle`] drops it: `full`
/// ([`UNLOAD_AFTER_S`]), or `clean_after` ([`UNLOAD_CLEAN_AFTER_S`]) when it has nothing to remember
/// (`!dirty`: `DWorld::cycle_dirty`) and the rule is on. `None`: never (`full` 0).
fn unload_wait(full: f32, clean_after: f32, dirty: bool, clean_rule: bool) -> Option<f32> {
    if full <= 0.0 {
        return None;
    }
    Some(if clean_rule && !dirty && clean_after > 0.0 { clean_after.min(full) } else { full })
}

/// rc151 (`OPENHL_HEAP_TRIM`, default on): [`trim_heap`] after an unload; `0`: the freed pages stay
/// with the heap (rc150).
fn heap_trim_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_HEAP_TRIM"))
}

/// rc151: hands the heap's free pages back to the OS. Measured: an unloaded world's collision was
/// freed to the process heap, which kept the pages committed (an unload lowered nothing; the next
/// build reused them, a different-sized one grew the process again). Windows:
/// `HeapSetInformation(HeapOptimizeResources)` (all heaps: caches flushed, free pages decommitted)
/// and `HeapCompact` on the process heap (Rust's `System` allocator); glibc: `malloc_trim(0)`.
fn trim_heap() {
    let t0 = std::time::Instant::now();
    #[allow(unused_mut, unused_assignments)]
    let mut split = 0.0f32;
    #[cfg(windows)]
    {
        use core::ffi::c_void;
        #[repr(C)]
        struct HeapOptimizeResourcesInformation {
            version: u32,
            flags: u32,
        }
        unsafe extern "system" {
            fn GetProcessHeap() -> *mut c_void;
            fn HeapCompact(heap: *mut c_void, flags: u32) -> usize;
            fn HeapSetInformation(heap: *mut c_void, class: i32, info: *const c_void, len: usize) -> i32;
        }
        const HEAP_OPTIMIZE_RESOURCES: i32 = 3;
        let info = HeapOptimizeResourcesInformation { version: 1, flags: 0 };
        // SAFETY: plain kernel32 calls; `info` outlives the call and `len` is its size; a null heap
        // means every heap of the process (documented for this class); the process heap handle is
        // always valid.
        unsafe {
            HeapSetInformation(std::ptr::null_mut(), HEAP_OPTIMIZE_RESOURCES, (&info as *const HeapOptimizeResourcesInformation).cast(), std::mem::size_of::<HeapOptimizeResourcesInformation>());
            split = t0.elapsed().as_secs_f32() * 1000.0;
            HeapCompact(GetProcessHeap(), 0);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: glibc's own trim of its free lists; no pointers.
        unsafe {
            malloc_trim(0);
        }
    }
    info!("dungeons: heap trimmed after an unload in {:.1} ms ({split:.1} ms optimising resources; OPENHL_HEAP_TRIM=0: keep the pages)", t0.elapsed().as_secs_f32() * 1000.0);
}

/// rc151 (`OPENHL_UNLOAD_CLEAN`, default on): empty worlds with nothing to remember unload after
/// [`UNLOAD_CLEAN_AFTER_S`]; `0`: every world waits [`UNLOAD_AFTER_S`] (rc150).
fn unload_clean_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_UNLOAD_CLEAN"))
}

/// `LayerMask`/`CollisionLayers` for `bit` alone (both membership and filter: see the module doc),
/// the filter plus HL's invisible player blockers (`colliders::BLOCKER_LAYER`): a character on
/// this layer collides with its world's blockers (theirs filter `bit` alone, so never another
/// world's), static colliders on it are unaffected (statics never pair).
pub(crate) fn layer_of(bit: u32) -> CollisionLayers {
    CollisionLayers::new(bit, bit | shared::worldcol::colliders::BLOCKER_LAYER)
}

/// Every dungeon slot's layer bit (`1 << 1 ..= 1 << MAX_SLOT`).
const DUNGEON_BITS: u32 = ((1u32 << (MAX_SLOT + 1)) - 1) & !OVERLAND_LAYER;

/// rc152: the spatial-query mask for a body with layers `l` (the fall guard, `/stuck`, the
/// release's ground probe): its own filter without HL's invisible blockers, and for an Overland
/// body no dungeon's colliders either. A player who has never been in a dungeon keeps avian's
/// default filter (every bit), so near the Overland origin, where the dungeons' local frames sit,
/// its probes hit a world being built there (b0: "St2's standing capsule overlaps
/// DungeonCollider:Cav_Dungeon_06", a rescue at the spawn). `OPENHL_DUNGEON_QUERY_MASK=0`: the
/// filter alone (rc151).
pub(crate) fn query_mask(l: &CollisionLayers) -> LayerMask {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let m = l.filters & shared::worldcol::colliders::WITHOUT_BLOCKERS;
    if l.memberships.0 & OVERLAND_LAYER != 0 && *ON.get_or_init(|| shared::social::env_on("OPENHL_DUNGEON_QUERY_MASK")) { m & LayerMask(!DUNGEON_BITS) } else { m }
}

/// On a player entity, while travelling: pinned at `origin` until the destination is ready.
#[derive(Component)]
pub(crate) struct DungeonHold {
    origin: Vec3,
    dest: Dest,
    since: f32,
}

impl DungeonHold {
    /// A hold at `origin` bound for `key`'s arrival (tests of other modules: the fields stay this module's).
    #[cfg(test)]
    pub(crate) fn test_into(origin: Vec3, key: &str) -> DungeonHold {
        DungeonHold { origin, dest: Dest::Dungeon { key: key.to_owned(), pos: Vec3::ZERO, yaw: 0.0 }, since: 0.0 }
    }
}

enum Dest {
    Dungeon { key: String, pos: Vec3, yaw: f32 },
    Overland { pos: Vec3, yaw: f32 },
}

impl DungeonHold {
    /// For `crate::transit`: (departure feet, destination feet in its own world's frame, the
    /// destination is the Overland).
    pub(crate) fn transit(&self) -> (Vec3, Vec3, bool) {
        match &self.dest {
            Dest::Dungeon { pos, .. } => (self.origin, *pos, false),
            Dest::Overland { pos, .. } => (self.origin, *pos, true),
        }
    }
}


/// rc153: one lock per world around opening it and exporting its tier, shared by [`start_build`] and [`prewarm`]
/// (two `RtWorld`s of one key would export the same files at once; a traveller's build waits for a prewarm already
/// exporting its world instead of doing it again).
fn tier_lock(key: &str) -> Arc<Mutex<()>> {
    static L: std::sync::OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = std::sync::OnceLock::new();
    L.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner()).entry(key.to_ascii_lowercase()).or_default().clone()
}

/// rc153: travellers' builds running now ([`prewarm`] steps aside while there is one).
static BUILDS_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// rc153 (`OPENHL_DUNGEON_PREWARM`, default on): at start-up, a background thread exports every dungeon world's
/// tier the home's cache doesn't hold yet ([`prewarm`]). Off: a world's tier is exported by the first entry into it
/// (rc152; measured 1.3-8.3 s of the traveller's hold on a fresh home, HauntedShop_Dungeon_03 8.3 s).
fn prewarm_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_DUNGEON_PREWARM"))
}

/// rc153: exports the `dungeon/detail` tier of every world in `keys` that isn't current in the home's cache, one at a
/// time on one background thread, pausing while a traveller's own build runs ([`BUILDS_ACTIVE`]); open entrances
/// first, sealed ones (`dungeons.disabled`: the jail, the Room) after. Only the files: nothing is loaded or kept.
pub fn prewarm(factory: &DungeonFactory, points: &[DungeonMarker]) {
    if !prewarm_enabled() {
        return;
    }
    let mut keys: Vec<(bool, String)> = points.iter().filter(|m| !m.is_exit).map(|m| (entry_disabled(m), m.world_key.clone())).collect();
    keys.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase())));
    keys.dedup_by(|a, b| a.1.eq_ignore_ascii_case(&b.1));
    if keys.is_empty() {
        return;
    }
    let (provider, build, cache_root) = (factory.provider.clone(), factory.build.clone(), factory.cache_root.clone());
    let spawned = std::thread::Builder::new().name("dungeon-prewarm".into()).spawn(move || {
        let t0 = std::time::Instant::now();
        let (mut done, mut current) = (0, 0);
        for (_, key) in keys {
            while BUILDS_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            let lock = tier_lock(&key);
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            let t = std::time::Instant::now();
            let rt = match RtWorld::open_separate_world(provider.clone(), &build, &cache_root, &key) {
                Ok(rt) => rt.for_server(),
                Err(e) => {
                    warn!("dungeons: prewarm {key}: {e:#}");
                    continue;
                }
            };
            if rt.tier_state("dungeon", "detail") == hlassets::export::world::TierState::Current {
                current += 1;
                continue;
            }
            match rt.ensure_tier("dungeon", "detail") {
                Ok(_) => {
                    done += 1;
                    info!("dungeons: prewarm {key}: tier exported in {:.0} ms", t.elapsed().as_secs_f32() * 1000.0);
                }
                Err(e) => warn!("dungeons: prewarm {key}: {e:#}"),
            }
        }
        info!("dungeons: prewarm done in {:.0} s: {done} tier(s) exported, {current} already current (OPENHL_DUNGEON_PREWARM=0: on first entry)", t0.elapsed().as_secs_f32());
    });
    if let Err(e) = spawned {
        warn!("dungeons: no prewarm thread: {e}");
    }
}

/// rc154 (`OPENHL_DUNGEON_BUILD_THREADS=<n>`, default 8, at most 16): a traveller's build reads and builds its
/// world's new meshes (sidecars, glbs, trimeshes) on this many threads before the ordered pass that makes the colliders
/// (`shared::worldcol::build_tier_colliders_par`: same colliders, order, stats and warnings). With a windowed client
/// loading the same dungeon on this PC (rc154 notes), a one-thread build waited on its file reads: ~20 ms a file,
/// 2.0-4.1 s of reads for 4-12 MB, holds 2.2-4.4 s where a headless sweep holds 1.0 s; 4 threads overlapped them
/// 2.5-3.5x, 16 threads 8.6x. With the files in the OS cache the reads take 18-50 ms and the threads change little.
/// `1`: one thread (rc153).
fn build_threads() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_BUILD_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).clamp(1, 16))
}

/// Starts materialising `key`'s collision (a background thread: open the runtime world, ensure
/// its one `dungeon/detail` tier, build every static collider) unless already building/built.
fn start_build(instances: &mut DungeonInstances, factory: &DungeonFactory, key: &str, layer: u32) {
    if instances.by_key.contains_key(key) {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let (provider, build, cache_root, key_owned) = (factory.provider.clone(), factory.build.clone(), factory.cache_root.clone(), key.to_owned());
    std::thread::Builder::new()
        .name(format!("dungeon-{key}"))
        .spawn(move || {
            // rc153: a prewarm steps aside while this runs (a guard: also on an early error or a panic).
            struct Active;
            impl Drop for Active {
                fn drop(&mut self) {
                    BUILDS_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            BUILDS_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let active = Active;
            let r = (|| -> Result<BuildResult, String> {
                // rc153: each phase's wall time, logged with the result (the traveller waits on all of them).
                let t0 = std::time::Instant::now();
                let lap = |t: &mut std::time::Instant| {
                    let ms = t.elapsed().as_secs_f32() * 1000.0;
                    *t = std::time::Instant::now();
                    ms
                };
                let mut t = t0;
                // rc154 (`OPENHL_STALL_PROBE=1`): this thread's CPU against the wall time, per phase.
                let probe = crate::stallprobe::enabled();
                let cpu = || {
                    let (u, k) = crate::stallprobe::thread_times();
                    (u + k) as f32 / 10_000.0
                };
                let mut cpu_laps: Vec<(f32, u32)> = vec![(cpu(), crate::stallprobe::processor())];
                let mut cpu_lap = |on: bool| {
                    if on {
                        cpu_laps.push((cpu(), crate::stallprobe::processor()));
                    }
                };
                // rc153: not while a prewarm exports this world (it waits for that instead).
                let lock = tier_lock(&key_owned);
                let held = lock.lock().unwrap_or_else(|e| e.into_inner());
                let rt = RtWorld::open_separate_world(provider.clone(), &build, &cache_root, &key_owned).map_err(|e| format!("{e:#}"))?.for_server();
                let open_ms = lap(&mut t);
                cpu_lap(probe);
                let rep = rt.ensure_tier("dungeon", "detail").map_err(|e| format!("{e:#}"))?;
                drop(held);
                let tier_ms = lap(&mut t);
                cpu_lap(probe);
                if !rep.failures.is_empty() {
                    warn!("dungeon {key_owned}: {} tier failures (first: {})", rep.failures.len(), rep.failures[0]);
                }
                let tier_dir = rt.tier_dir("dungeon", "detail");
                let mut cache = MeshCache::default();
                let (cols, st) = build_tier_colliders_par(&tier_dir, &mut cache, build_threads())?;
                let cols_ms = lap(&mut t);
                cpu_lap(probe);
                // The Room of Requirement leaves by HL's own door back to the castle
                // (`BP_LevelChange_Hogwarts`), which isn't a `door`-family object.
                let door = if data::is_room_of_requirement(&key_owned) {
                    let hl = hlassets::worldindex::level_change_exit(&provider, &key_owned);
                    match &hl {
                        Some((p, name)) => info!("dungeon {key_owned}: Room of Requirement exit at HL's {name} ({:.1}, {:.1}, {:.1})", p[0], p[1], p[2]),
                        None => warn!("dungeon {key_owned}: no BP_LevelChange actor in its root map; exit falls back to the nearest door"),
                    }
                    hl.map(|(p, _)| p)
                } else {
                    None
                };
                let door = door.or_else(|| hlassets::export::objects::nearest_door(&tier_dir.join("objects.json")));
                let door_ms = lap(&mut t);
                cpu_lap(probe);
                // Never onto an invisible blocker's top.
                // HL's own PlayerStart (where HL itself puts an arriving player: Azkaban_Dungeon's is
                // in `Azkaban_Dungeon_Tech`, nowhere near the origin; four worlds' origins sit on a
                // ledge while their PlayerStart has floor all round), else the origin, else the
                // dungeon's furniture.
                let solid = &cols[..st.first_blocker(cols.len())];
                let starts = player_starts(&tier_dir.join("level.json"));
                let arrival = arrival_for(solid, &starts, &interior_points(&tier_dir.join("objects.json")), START_ARRIVAL.contains(&key_owned.as_str()));
                let arrival_ms = lap(&mut t);
                cpu_lap(probe);
                let quiet = usable_starts(solid, &starts);
                let quiet_ms = lap(&mut t);
                cpu_lap(probe);
                let mass = (paced_enabled() && fast_insert_enabled()).then(|| premass(&cols));
                let mass_ms = lap(&mut t);
                cpu_lap(probe);
                info!(
                    "dungeon {key_owned}: built in {:.0} ms (open {open_ms:.0}, tier {tier_ms:.0}{}, colliders {cols_ms:.0}, door {door_ms:.0}, arrival {arrival_ms:.0}, starts {quiet_ms:.0}, mass {mass_ms:.0})",
                    t0.elapsed().as_secs_f32() * 1000.0,
                    if rep.cached { "" } else { " exported" }
                );
                if probe {
                    let d: Vec<String> = cpu_laps.windows(2).map(|w| format!("{:.0}", w[1].0 - w[0].0)).collect();
                    let cpus: Vec<String> = cpu_laps.iter().map(|c| c.1.to_string()).collect();
                    info!(
                        "dungeon {key_owned}: build thread cpu {:.0} ms of {:.0} ms wall (open, tier, colliders, door, arrival, starts, mass: {}); on processor(s) {}; tier files read in {:.0} ms ({:.0} MB)",
                        cpu_laps.last().map_or(0.0, |l| l.0) - cpu_laps[0].0,
                        t0.elapsed().as_secs_f32() * 1000.0,
                        d.join(", "),
                        cpus.join(" "),
                        st.read_ms,
                        st.read_bytes as f64 / 1e6
                    );
                }
                Ok((cols, st, door, tier_dir, arrival, quiet, mass))
            })();
            drop(active);
            let _ = tx.send(r);
        })
        .expect("spawn dungeon build thread");
    instances.by_key.insert(key.to_owned(), Instance { layer, collision: Collision::Building(Mutex::new(rx)), exit: None, tier_dir: None, landing: None, arrival: None });
    info!("dungeon {key}: building (layer bit {layer:#x})");
}

/// Feet probe of [`arrival_spot`]: the first surface under `p + up`, at most `up + down` down.
/// render-128: a probe that starts inside a solid (a root over a chest) hits it at 0 m, which put
/// Herbology_Forgotten_Dungeon's arrival at the probe's own height in the roots (and a beam 4.4 m
/// over its floor); those hits are skipped, and only walkable surfaces count.
fn floor_under(cols: &[(Collider, Transform)], p: Vec3, up: f32, down: f32) -> Option<Vec3> {
    let from = p + Vec3::Y * up;
    cols.iter()
        .filter_map(|(c, tf)| c.cast_ray(tf.translation, tf.rotation, from, Vec3::NEG_Y, up + down, true))
        .filter(|(d, n)| *d > 1e-4 && n.y.abs() >= shared::movement::WALKABLE_NORMAL_Y)
        .map(|(d, _)| d)
        .min_by(f32::total_cmp)
        .map(|d| from - Vec3::Y * d)
}

/// [`arrival_spot`]'s probe window around a placed object's pivot (m, up and down): objects stand
/// on their floor, so the floor is the walkable surface within this of the pivot (render-128: a
/// probe from 1.5 m up over Herbology's chest found the roots, and 3 m down from 0.5 m up beside it
/// a lower level 4 m under the chest's floor).
const ARRIVAL_PROBE_M: f32 = 0.5;
/// The spot 1.5 m off the object counts only on the object's own floor (within this, m).
const ARRIVAL_SAME_FLOOR_M: f32 = 0.3;

/// G42 (Cairn_Dungeon_2): some dungeon maps aren't built around their local origin, so an
/// arrival there fell through the void forever (the fall guard's rescue only put it back). When
/// nothing is under the origin, arrivals go to the floor next to the dungeon's own furniture
/// instead: `points` in preference order (chests nearest the origin first, then other placed
/// objects), each tried 1.5 m towards the origin first (off the object; only when that is the
/// object's own floor), then on the spot (the release's clearance moves the body off it).
/// `None` when the origin has a floor or no point does.
fn arrival_spot(cols: &[(Collider, Transform)], points: &[Vec3]) -> Option<Vec3> {
    if floor_under(cols, Vec3::ZERO, 2.0, 10.0).is_some() {
        return None;
    }
    beside_objects(cols, points, false)
}

/// [`arrival_spot`]'s search over `points`: the first point with a floor, off it when that has room to stand
/// ([`roomy`], rc150), else on it, else off it as before (the release's clearance steps out of a chest or the roots
/// over it). `need_room` (an origin floor with no room, rc150): only a spot with room counts.
fn beside_objects(cols: &[(Collider, Transform)], points: &[Vec3], need_room: bool) -> Option<Vec3> {
    points.iter().take(40).find_map(|&p| {
        let flat = Vec3::new(-p.x, 0.0, -p.z).normalize_or_zero();
        let on = floor_under(cols, p, ARRIVAL_PROBE_M, ARRIVAL_PROBE_M);
        let off = floor_under(cols, p + flat * 1.5, ARRIVAL_PROBE_M, ARRIVAL_PROBE_M).filter(|o| on.is_none_or(|on| (o.y - on.y).abs() <= ARRIVAL_SAME_FLOOR_M));
        let room = off.filter(|&o| roomy(cols, o)).or(on.filter(|&o| roomy(cols, o)));
        if need_room { room } else { room.or(off).or(on) }
    })
}

/// rc150: an arrival candidate a standing body fits at, by the fall guard's own measure
/// ([`shared::worldcol::standing_blocked_in`]: the standing capsule at the feet and at the height the body rests at, the
/// same test `transit::footing_ok` and the release's clearance make on the loaded colliders). Cav_Dungeon_06's origin
/// "floor" (8 of 8 open) was the tops of a stalagmite cluster under a leaning rock: every arrival was rescued every 2 s.
/// `OPENHL_ARRIVAL_STANDING=0`: any floor counts (rc149).
fn roomy(cols: &[(Collider, Transform)], feet: Vec3) -> bool {
    !arrival_standing_enabled() || !shared::worldcol::standing_blocked_in(cols, feet)
}

/// rc150: an arrival candidate a body can stand at and walk away from: [`roomy`] itself, or with room on
/// [`OPEN_FLOOR_RING`] of 8 sides 1 m out ([`room_ring`]: the release's clearance, which uses the same standing test,
/// steps it there; Cairn_Dungeon_8's and HM_ExtortionistHideout_Dungeon's origins). Cav_Dungeon_06's origin has room on
/// 5 sides only: a pocket the release put the body in, pinned (four 3 s jogs moved it under 1 m).
fn usable(cols: &[(Collider, Transform)], feet: Vec3) -> bool {
    roomy(cols, feet) || room_ring(cols, feet, 1.0) >= OPEN_FLOOR_RING
}

/// rc150: HL's PlayerStart floors with room to stand (in order), for [`quiet_arrival`].
fn usable_starts(cols: &[(Collider, Transform)], starts: &[Vec3]) -> Vec<Vec3> {
    starts.iter().filter_map(|&p| floor_under(cols, p, ARRIVAL_PROBE_M, ARRIVAL_PROBE_M)).filter(|&a| usable(cols, a)).collect()
}

/// rc150: an arrival (`at`, the origin for `None`) inside an enemy volume's wake radius (`wakes`: centre, radius) gives
/// way to HL's first usable PlayerStart outside every one (Castle_Dungeon_10: the origin is 5.6 m from an Extortionist
/// volume, its PlayerStart 71 m from the nearest; an idle Year-7 was knocked out 6 s after arriving). `None`: keep it.
/// `OPENHL_ARRIVAL_QUIET=0`: never (rc149).
fn quiet_arrival(at: Option<Vec3>, starts: &[Vec3], wakes: &[(Vec3, f32)]) -> Option<Vec3> {
    if !shared::social::env_on("OPENHL_ARRIVAL_QUIET") {
        return None;
    }
    let woken = |p: Vec3| wakes.iter().any(|(c, r)| c.distance(p) < *r);
    if !woken(at.unwrap_or(Vec3::ZERO)) {
        return None;
    }
    starts.iter().copied().find(|&s| !woken(s))
}

fn arrival_standing_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_ARRIVAL_STANDING"))
}

/// HL's `PlayerStart` actors of a tier (`level.json` `player_starts`, Bevy metres, index v20 /
/// gather v4), the first [`arrival_spot`] candidates. `OPENHL_DUNGEON_PLAYERSTART=0`: ignored.
fn player_starts(level_json: &std::path::Path) -> Vec<Vec3> {
    if std::env::var("OPENHL_DUNGEON_PLAYERSTART").is_ok_and(|v| v == "0") {
        return vec![];
    }
    let Some(v) = std::fs::read(level_json).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return vec![] };
    v.get("player_starts")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let a = p.as_array()?;
            let f = |i: usize| a.get(i)?.as_f64().map(|x| x as f32);
            Some(Vec3::new(f(0)?, f(1)?, f(2)?))
        })
        .collect()
}

/// Floor around `at` (feet): of 8 points 1 m out, how many have a floor within +0.6 / -1.2 m.
fn floor_ring(cols: &[(Collider, Transform)], at: Vec3) -> usize {
    (0..8)
        .filter(|k| {
            let t = *k as f32 / 8.0 * std::f32::consts::TAU;
            floor_under(cols, at + Vec3::new(t.cos(), 0.0, t.sin()), 0.6, 1.2).is_some()
        })
        .count()
}

/// rc150: [`floor_ring`] at `r` m counting only floors a body has room to stand on ([`roomy`]): how open the spot
/// is for a body that has to walk away from it.
fn room_ring(cols: &[(Collider, Transform)], at: Vec3, r: f32) -> usize {
    (0..8)
        .filter(|k| {
            let t = *k as f32 / 8.0 * std::f32::consts::TAU;
            floor_under(cols, at + Vec3::new(t.cos(), 0.0, t.sin()) * r, 0.6, 1.2).is_some_and(|f| roomy(cols, f))
        })
        .count()
}

/// Floor all round (of [`floor_ring`]'s 8): a spot to stand on, not a ledge.
const OPEN_FLOOR_RING: usize = 6;

/// Worlds whose arrival is HL's PlayerStart whatever is under the origin. GobMine_Dungeon_07
/// (rc143): a plate 1 m over the origin reads as open floor, and an arrival placed under it
/// dropped into a chamber 29 m below the mine's start. rc144: the Pensieve tombs' origin lies under
/// their shared boss arena's floor (1.1 m of headroom); they arrive at their `_Tech` PlayerStart (a
/// start at the origin, Pensieve_Tomb_1's in `_LightBlockers`, is the origin and is passed over).
const START_ARRIVAL: &[&str] = &["GobMine_Dungeon_07", "Pensieve_Tomb_1", "Pensieve_Tomb_2"];

/// A world's arrival (`None` = the origin):
/// - the origin when it has floor all round ([`OPEN_FLOOR_RING`]), unless `prefer_start`
///   ([`START_ARRIVAL`]);
/// - else HL's first PlayerStart with a floor under it, when that floor is at least as open as
///   the origin's (RC40 render-152: Cav_Dungeon_03's origin is a ledge (5/8) the player dropped
///   7 m off into a fight; its PlayerStart has floor all round. Cairn_Dungeon_8's PlayerStart is on
///   a scaffold, but its origin is open floor, so it is never used there);
/// - else beside the dungeon's furniture ([`arrival_spot`]).
/// rc150: a candidate must also be [`usable`] (room to stand by the fall guard's own test, there or all round it); an
/// origin floor that is not counts as no origin floor (its PlayerStart, else the furniture, else the origin as before).
/// Cairn_Dungeon_8's origin "open floor" has no room to stand within 3 m (the release stepped the body 3.5 m to an
/// unrelated pose), so it now arrives at its PlayerStart (room all round, no enemy group in range).
fn arrival_for(cols: &[(Collider, Transform)], starts: &[Vec3], objects: &[Vec3], prefer_start: bool) -> Option<Vec3> {
    let origin_floor = floor_under(cols, Vec3::ZERO, 2.0, 10.0);
    let origin_room = origin_floor.is_some_and(|o| usable(cols, o));
    let origin_ring = origin_floor.filter(|_| origin_room).map(|o| floor_ring(cols, o));
    if !prefer_start && origin_ring.is_some_and(|r| r >= OPEN_FLOOR_RING) {
        return None;
    }
    let need = if prefer_start { 1 } else { origin_ring.unwrap_or(0).max(1) };
    // HL's starts that qualify; the first with room to stand, else the first as before (the release's clearance).
    let fit: Vec<Vec3> = starts
        .iter()
        .filter(|p| !prefer_start || p.length() > 1.0)
        .filter_map(|&p| floor_under(cols, p, ARRIVAL_PROBE_M, ARRIVAL_PROBE_M))
        .filter(|&a| floor_ring(cols, a) >= need)
        .collect();
    let start = fit.iter().copied().find(|&a| usable(cols, a)).or(fit.first().copied());
    start.or_else(|| match (origin_floor, origin_room) {
        (None, _) => beside_objects(cols, objects, false),
        (Some(_), true) => None,
        // A floor at the origin with no room (rc150): beside the furniture where there is room, else the origin (the
        // release's clearance).
        (Some(_), false) => beside_objects(cols, objects, true),
    })
}

/// [`arrival_spot`]'s candidates from a tier's `objects.json`: chests (always on a walkable floor
/// inside the dungeon), then every other placed object, each group nearest the origin first.
fn interior_points(objects_json: &std::path::Path) -> Vec<Vec3> {
    let Some(v) = std::fs::read(objects_json).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return vec![] };
    let mut pts: Vec<(bool, Vec3)> = v
        .get("objects")
        .and_then(|o| o.as_array())
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i)?.as_f64().map(|x| x as f32);
            Some((o.get("family").and_then(|f| f.as_str()) != Some("chest"), Vec3::new(f(0)?, f(1)?, f(2)?)))
        })
        .collect();
    pts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.length_squared().total_cmp(&b.1.length_squared())));
    pts.into_iter().map(|(_, p)| p).collect()
}

/// Polls every instance currently building its collision; spawns the finished colliders tagged
/// with that instance's layer. rc152: a budgeted chunk a frame ([`SpawnPace`], shared by every
/// world spawning at once); the world is ready (its travellers released) after the last one.
pub fn poll_instance_builds(mut commands: Commands, mut instances: ResMut<DungeonInstances>, enemies: Option<Res<crate::enemies::Enemies>>, players: Query<Has<DungeonHold>, With<crate::ServerPlayer>>) {
    let DungeonInstances { by_key, draining, pace, pace_cap, frame, .. } = &mut *instances;
    for (key, inst) in by_key.iter_mut() {
        let Collision::Building(rx) = &inst.collision else { continue };
        let Ok(r) = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv() else { continue };
        inst.collision = match r {
            Ok((cols, st, door, tier_dir, mut arrival, quiet, mass)) => {
                // rc150: not into an enemy group's wake when HL's own start is clear of every one.
                if let Some(s) = quiet_arrival(arrival, &quiet, &enemies.as_deref().map(|e| e.wake_spheres(key)).unwrap_or_default()) {
                    let was = arrival.unwrap_or(Vec3::ZERO);
                    info!("dungeon {key}: arrival ({:.1}, {:.1}, {:.1}) is inside an enemy group's wake range; HL's PlayerStart ({:.1}, {:.1}, {:.1}) is clear of all (OPENHL_ARRIVAL_QUIET=0: keep it)", was.x, was.y, was.z, s.x, s.y, s.z);
                    arrival = Some(s);
                }
                if let Some(a) = arrival {
                    info!("dungeon {key}: arrivals land at ({:.1}, {:.1}, {:.1}) (HL's PlayerStart, or beside objects when the origin has no floor)", a.x, a.y, a.z);
                }
                inst.arrival = arrival;
                info!(
                    "dungeon {key}: {} static bodies ({} trimesh instances of {} meshes, ~{:.0} MB) in {:.0} ms{}",
                    st.bodies,
                    st.trimesh_instances,
                    st.trimesh_meshes,
                    st.bytes as f32 / 1048576.0,
                    st.ms,
                    door.map_or_else(|| " (no door object found; exit stays at the stand-in spot)".to_owned(), |d| format!(", exit door at ({:.1}, {:.1}, {:.1})", d[0], d[1], d[2]))
                );
                inst.exit = door.map(Vec3::from);
                inst.tier_dir = Some(tier_dir);
                // HL's invisible player blockers (the build's last `st.blockers`): this world's
                // characters only (`BlockOnlyPawns`), as on the Overland.
                let first_blocker = st.first_blocker(cols.len());
                // Drained from the end: reversed, they go in in the build's order.
                let mut mass = mass.unwrap_or_default().into_iter();
                let todo: Vec<Todo> = cols.into_iter().enumerate().map(|(k, (c, tf))| (c, tf, k >= first_blocker, mass.next().flatten())).rev().collect();
                Collision::Spawning { todo: Arc::new(Mutex::new(todo)), spawned: Arc::default(), since: std::time::Instant::now(), frames: 0 }
            }
            Err(e) => {
                warn!("dungeon {key}: collision build failed: {e}");
                Collision::Failed
            }
        };
    }
    // This frame's share of every built world's colliders (all of them with pacing off).
    let mut jobs = vec![];
    for (key, inst) in by_key.iter_mut() {
        // A rebuild of a world whose old collision is still being despawned waits for it (the
        // spell doors and movers find their colliders by key and pose).
        let waits = draining.iter().any(|d| d.key == *key);
        let Collision::Spawning { todo, spawned, since, frames } = &mut inst.collision else { continue };
        if waits {
            continue;
        }
        if !paced_enabled() {
            // rc151: every collider this frame, ready at once.
            let (layer, blocker) = (layer_of(inst.layer), shared::worldcol::colliders::blocker_layers(inst.layer));
            let list = std::mem::take(&mut *todo.lock().unwrap_or_else(|e| e.into_inner()));
            let ents = list.into_iter().rev().map(|(c, tf, b, _)| commands.spawn((Name::new(format!("DungeonCollider:{key}")), RigidBody::Static, c, tf, if b { blocker } else { layer }, DungeonCollider(key.clone()))).id()).collect();
            inst.collision = Collision::Ready(ents);
            continue;
        }
        // The last batch has been applied: ready (its travellers are released by `advance`).
        if todo.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            let spawned = std::mem::take(&mut *spawned.lock().unwrap_or_else(|e| e.into_inner()));
            let (max, sum) = pace.take_report();
            info!("dungeon {key}: {} colliders spawned over {} frame(s) in {:.0} ms (main thread {sum:.0} ms, longest batch {max:.1} ms)", spawned.len(), frames, since.elapsed().as_secs_f32() * 1000.0);
            inst.collision = Collision::Ready(spawned);
            continue;
        }
        *frames += 1;
        jobs.push((key.clone(), inst.layer, todo.clone(), spawned.clone()));
    }
    if !jobs.is_empty() {
        // rc153: only travellers on the server (every player held) -> the solo budget.
        let budget = spawn_budget_ms(frame.other_ms, !draining.is_empty(), players.iter().all(|held| held));
        pace_spawns(&mut commands, pace, *pace_cap, budget, jobs);
    }
}

/// `DungeonEnterRequest` -> validated start of a transition (see the module doc).
pub fn receive_requests(
    time: Res<Time>,
    points: Res<DungeonPoints>,
    factory: Option<Res<DungeonFactory>>,
    mut instances: ResMut<DungeonInstances>,
    mut links: Query<(&mut MessageReceiver<DungeonEnterRequest>, &crate::ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
    mut players: Query<(&Position, &PlayerWorld, &mut DungeonFx, Option<&DungeonHold>, Option<&crate::TpHold>, Option<&shared::combat::CombatState>, Option<&DungeonEntrySpot>, Has<Jailed>)>,
    mut commands: Commands,
    timeline: Res<lightyear::prelude::LocalTimeline>,
    // Advisory entry gating by danger band (docs/design/dungeons-open-world.md §7).
    (worlds, students): (Option<Res<crate::dungeon_world::DungeonWorlds>>, Query<&crate::school::Student>),
) {
    let now = time.elapsed_secs();
    for (mut rx, info, mut notice) in &mut links {
        let Some(DungeonEnterRequest(name)) = rx.receive().last() else { continue };
        let Some(player) = info.player else { continue };
        let deny = |notice: &mut MessageSender<ServerNotice>, why: &str| {
            notice.send::<ReliableChannel>(ServerNotice { text: format!("{}{why}", shared::net::REFUSED_GO), kicked: false });
        };
        let Some(factory) = &factory else {
            deny(&mut notice, "dungeons are off on this server");
            continue;
        };
        let Ok((pos, world, mut fx, hold, tp, combat, entry_spot, jailed)) = players.get_mut(player) else { continue };
        if hold.is_some() || tp.is_some() {
            deny(&mut notice, shared::net::ALREADY_TRAVELLING);
            continue;
        }
        // The jail: no way out, and no way into anywhere else, until the sentence ends.
        if jailed {
            info!("dungeons: {}'s \"{name}\" refused (jailed)", info.name.as_deref().unwrap_or("?"));
            deny(&mut notice, "you are serving a sentence");
            continue;
        }
        // M07: an entrance is no escape from a fight (the same lock as the Floo's).
        let tick = timeline.tick().0;
        if combat.is_some_and(|st| st.knocked_out(tick) || (st.last_hit != 0 && tick.saturating_sub(st.last_hit) < shared::combat::ticks(crate::floo::FLOO_COMBAT_LOCK_S.get()))) {
            info!("dungeons: {}'s entry refused (in combat)", info.name.as_deref().unwrap_or("?"));
            deny(&mut notice, "not during combat");
            continue;
        }
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let dest = if name == data::EXIT_TOKEN {
            let PlayerWorld::Dungeon(key) = world else {
                deny(&mut notice, "not inside a world to leave");
                continue;
            };
            if feet.distance(instances.exit(key)) > data::REACH_M {
                deny(&mut notice, "not near the way out");
                continue;
            }
            let Some((pos, yaw)) = leave_spot(&points.0, key, entry_spot) else {
                deny(&mut notice, "no way out found (data gap)");
                continue;
            };
            Dest::Overland { pos, yaw }
        } else {
            if !matches!(world, PlayerWorld::Overland) {
                deny(&mut notice, "leave first");
                continue;
            }
            let Some(m) = points.0.iter().find(|m| !m.is_exit && m.dungeon_name == *name) else {
                deny(&mut notice, "unknown entrance");
                continue;
            };
            if entry_disabled(m) {
                info!("dungeons: {}'s entry to \"{}\" refused (dungeons.disabled)", info.name.as_deref().unwrap_or("?"), m.world_key);
                deny(&mut notice, "this way is sealed");
                continue;
            }
            if feet.distance(m.pos) > data::REACH_M {
                deny(&mut notice, "not in reach");
                continue;
            }
            let Some(layer) = instances.alloc_layer(&m.world_key) else {
                deny(&mut notice, "too many worlds visited this run");
                continue;
            };
            start_build(&mut instances, factory, &m.world_key, layer);
            // No danger-band advice for the Room of Requirement (a plain room, not a dungeon).
            if let (Some(w), Ok(st)) = (worlds.as_deref(), students.get(player))
                && !data::is_room_of_requirement(&m.world_key)
                && let Some(text) = crate::dungeon_loot::entry_advice(&m.world_key, w.cfg.band_of(&m.world_key), st.year, st.cl)
            {
                info!("dungeons: warned {player:?}: {text}");
                notice.send::<ReliableChannel>(ServerNotice { text, kicked: false });
            }
            // Where this player really stood at the door: the way back out of a one-door world.
            commands.entity(player).insert(DungeonEntrySpot { key: m.world_key.clone(), feet });
            Dest::Dungeon { key: m.world_key.clone(), pos: Vec3::ZERO, yaw: 0.0 }
        };
        // Clients swap their world on these edges (`client::dungeons::travel`): `leaving` for a
        // way out, `entering` for a way in.
        if matches!(dest, Dest::Overland { .. }) {
            fx.leaving += 1;
        } else {
            fx.entering += 1;
        }
        commands.entity(player).insert(DungeonHold { origin: feet, dest, since: now });
        info!("dungeons: \"{name}\" requested by {player:?}");
    }
}

/// Where a player stood (feet, Overland) when their request to enter `key` was accepted: always a
/// real floor within [`data::REACH_M`] of its entrance marker.
#[derive(Component, Clone, Debug)]
pub struct DungeonEntrySpot {
    pub key: String,
    pub feet: Vec3,
}

/// `OPENHL_EXIT_TO_ENTRY=0`: leaving a one-door world puts you on its `DungeonEntrances` row again
/// (pre-2026-10-15), even where that spot has no floor.
fn exit_to_entry() -> bool {
    std::env::var("OPENHL_EXIT_TO_ENTRY").map_or(true, |v| v != "0")
}

/// Where leaving `key` puts a player (Overland feet, yaw). A world with its own `_EXIT` row: that
/// row (HL's designed way out elsewhere). A one-door world (its exit is its entrance row): the spot
/// this player entered from, when they entered by that door — the row's own XYZ is a marker, not a
/// standing spot (dungeon census 2026-10-15: `Pensieve_Tomb_2`'s has no floor within +40/-12 m),
/// while the entry spot was ground they stood on within reach of it.
pub fn leave_spot(points: &[DungeonMarker], key: &str, entry: Option<&DungeonEntrySpot>) -> Option<(Vec3, f32)> {
    let m = data::exit_point(points, key)?;
    if m.is_exit || !exit_to_entry() {
        return Some((m.pos, m.yaw));
    }
    match entry.filter(|e| e.key == key && e.feet.distance(m.pos) <= data::REACH_M + 1.0) {
        Some(e) => Some((e.feet, m.yaw)),
        None => Some((m.pos, m.yaw)),
    }
}

/// Whether `dungeons.disabled` closes this entrance to ordinary entry requests.
pub fn entry_disabled(m: &DungeonMarker) -> bool {
    shared::net::dungeon_sealed(&m.world_key, &m.dungeon_name)
}

/// Every fixed tick: a travelling player stays put at the origin (mirrors [`crate::pin_held`]).
pub fn pin_dungeon_held(mut q: Query<(&DungeonHold, &mut Position, &mut LinearVelocity)>) {
    for (h, mut pos, mut vel) in &mut q {
        pos.0 = h.origin + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        vel.0 = Vec3::ZERO;
    }
}

/// Releases a travelling player once the destination is ready (or [`HOLD_TIMEOUT_S`] passes) and
/// at least [`MIN_HOLD_S`] has elapsed: switches world/room/physics layer, snaps position/facing,
/// and hands off to a plain [`crate::TpHold`] for the final ground snap (see the module doc).
pub fn advance(
    mut commands: Commands,
    time: Res<Time>,
    instances: Res<DungeonInstances>,
    settings: Res<crate::ServerSettings>,
    rooms: Res<crate::CellRooms>,
    mut dungeon_rooms: ResMut<DungeonRooms>,
    mut alloc: ResMut<RoomAllocator>,
    mut q: Query<(Entity, &DungeonHold, &mut Position, &mut Rotation, &mut Transform, &mut PlayerWorld, &mut crate::ServerPlayer, &PlayerName, RorQ)>,
) {
    let now = time.elapsed_secs();
    for (e, h, mut pos, mut rot, mut tf, mut world, mut sp, name, (pid, persisted, chosen)) in &mut q {
        let waited = now - h.since;
        if waited < MIN_HOLD_S.get() {
            continue;
        }
        let ready = match &h.dest {
            Dest::Dungeon { key, .. } => instances.ready_colliders(key).unwrap_or(false),
            Dest::Overland { .. } => true, // the Overland's own WorldCollision gates the final TpHold, as Floo does.
        };
        if !ready && waited < HOLD_TIMEOUT_S.get() {
            continue;
        }
        let (target, yaw, new_world, layer) = match &h.dest {
            // An ordinary arrival (the origin) lands on the instance's arrival spot when its
            // origin has no floor.
            Dest::Dungeon { key, pos, yaw } => (if *pos == Vec3::ZERO { instances.by_key.get(key).and_then(|i| i.arrival).unwrap_or(*pos) } else { *pos }, *yaw, PlayerWorld::Dungeon(key.clone()), layer_of(instances.by_key.get(key).map_or(OVERLAND_LAYER, |i| i.layer))),
            Dest::Overland { pos, yaw } => (*pos, *yaw, PlayerWorld::Overland, layer_of(OVERLAND_LAYER)),
        };
        let feet = target + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let r = Quat::from_rotation_y(yaw);
        pos.0 = feet;
        rot.0 = r;
        tf.translation = feet;
        tf.rotation = r;
        *world = new_world.clone();
        let room = match &new_world {
            PlayerWorld::Overland => {
                let cell = settings.world.as_ref().and_then(|w| w.cell_at(target));
                sp.cell = cell;
                rooms.player_rooms(cell)
            }
            // ror-decor pass: the Room of Requirement is one lightyear room per host (`ror::room_key`;
            // every other world, and `OPENHL_ROR_INSTANCES=0`, the world's one room).
            PlayerWorld::Dungeon(key) => {
                let host = crate::ror::instance_host(chosen, crate::ror::host_id(persisted, pid.map_or(0, |p| p.0)));
                Rooms::single(dungeon_rooms.room(&crate::ror::room_key(key, host), &mut alloc))
            }
        };
        commands.entity(e).insert(layer).insert(room.clone()).remove::<DungeonHold>().insert(crate::TpHold { feet: target, since: now });
        // rc149: an arrival at a given spot (a relog's saved spot, `/dungeon send ... x y z`) with no floor anywhere near
        // it goes back to this world's arrival spot, not into its void (`transit::release_held`'s "teleport's start").
        if let Some(back) = no_floor_back(&instances, &h.dest) {
            commands.entity(e).insert(crate::transit::TransitFrom(back));
        }
        if let Dest::Dungeon { key, pos, .. } = &h.dest
            && *pos == Vec3::ZERO
        {
            commands.entity(e).insert(DungeonLanding(key.clone(), None));
        }
        commands.entity(sp.link).insert(room);
        info!(
            "dungeons: {} arrived in {} at ({:.1}, {:.1}, {:.1}){} after {waited:.1} s held",
            name.0,
            match &new_world {
                PlayerWorld::Overland => "the Overland".to_owned(),
                PlayerWorld::Dungeon(k) => k.clone(),
            },
            target.x,
            target.y,
            target.z,
            if ready { "" } else { " (timed out waiting for collision, arrived anyway)" }
        );
    }
}

/// ror-decor pass: who a traveller is and whose Room of Requirement they chose (`ror::RoomHost`).
type RorQ<'a> = (Option<&'a shared::combat::PlayerId>, Option<&'a crate::persist::Persisted>, Option<&'a crate::ror::RoomHost>);

/// On a player arriving at a dungeon's local origin (an ordinary entry): recorded as the
/// instance's [`Instance::landing`] [`LANDING_SETTLE_S`] after the transit hold releases it, once
/// the body has settled (G42: Herbology_Forgotten released 1.6 m up a ledge and slid 3.4 m off it,
/// out of reach of a stand-in recorded at the release point). The client places its exit beacon
/// a few seconds after arriving the same way (`client::dungeons::markers`).
#[derive(Component)]
pub struct DungeonLanding(String, Option<f32>);

/// See [`DungeonLanding`].
const LANDING_SETTLE_S: f32 = 2.0;

/// Records the first landing of each loaded instance (see [`Instance::landing`]).
pub fn record_landing(
    mut commands: Commands,
    time: Res<Time>,
    mut instances: ResMut<DungeonInstances>,
    mut q: Query<(Entity, &mut DungeonLanding, &Position, &PlayerWorld, Has<crate::TpHold>)>,
) {
    let now = time.elapsed_secs();
    for (e, mut l, pos, world, held) in &mut q {
        if held {
            // rc149: a new jump after the arrival was released (a `/tp`, a rescue) is no landing: the exit stand-in
            // followed a console `/tp` 78 m away and every way out said "not near the way out".
            if l.1.is_some() && landing_held_fix() {
                commands.entity(e).remove::<DungeonLanding>();
            }
            continue;
        }
        let released = *l.1.get_or_insert(now);
        if now - released < LANDING_SETTLE_S {
            continue;
        }
        commands.entity(e).remove::<DungeonLanding>();
        if !matches!(world, PlayerWorld::Dungeon(k) if *k == l.0) {
            continue;
        }
        if let Some(i) = instances.by_key.get_mut(&l.0)
            && i.landing.is_none()
        {
            let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
            i.landing = Some(feet);
            info!("dungeon {}: arrivals land at ({:.1}, {:.1}, {:.1}){}", l.0, feet.x, feet.y, feet.z, if i.exit.is_none() { "; the exit stand-in follows" } else { "" });
        }
    }
}

/// One lightyear room per visited world key (allocated lazily, the first time anyone enters it).
#[derive(Resource, Default)]
pub struct DungeonRooms(HashMap<String, RoomId>);

impl DungeonRooms {
    /// Shared with `enemies.rs` (M4b dungeon enemies) so a dungeon's bodies land in the same room
    /// its players do, rather than inventing a second allocation.
    pub(crate) fn room(&mut self, key: &str, alloc: &mut RoomAllocator) -> RoomId {
        *self.0.entry(key.to_owned()).or_insert_with(|| alloc.allocate())
    }
}

/// M8 (`persist`): where a character saved inside `world_key` reappears in the Overland before
/// being taken back in — the same spot leaving that world puts you ([`data::exit_point`]).
pub fn overland_exit(points: &[DungeonMarker], world_key: &str) -> Option<(Vec3, f32)> {
    data::exit_point(points, world_key).map(|m| (m.pos, m.yaw))
}

/// M8 (`persist::resume_dungeons`): takes a player who logged out inside `key` (now standing at
/// its Overland exit) back to its saved spot in there — the ordinary entrance flow (build the
/// instance, hold, loading overlay via [`DungeonFx`], [`advance`] switches world/room/layer).
/// `origin` is the player's current (Overland) feet, where the hold pins it meanwhile.
#[allow(clippy::too_many_arguments)]
/// Every way into a world past its door (resume after a relog, the Room's Floo, `/dungeon send`, the
/// jail) comes through here. RC63: the Room of Requirement refuses while `ror.enabled` is off (the
/// player stays where they stand, at its Overland door after a relog). `false`: not sent.
pub fn resume_inside(commands: &mut Commands, instances: &mut DungeonInstances, factory: &DungeonFactory, player: Entity, origin: Vec3, key: &str, feet: Vec3, yaw: f32, now: f32, fx: &mut DungeonFx) -> bool {
    if data::is_room_of_requirement(key) && !shared::ror::enabled() {
        info!("dungeons: {player:?} not sent into {key}: the Room of Requirement is closed (ror.enabled false)");
        return false;
    }
    let Some(layer) = instances.alloc_layer(key) else {
        warn!("dungeons: can't resume {player:?} into {key}: too many worlds visited this run");
        return false;
    };
    start_build(instances, factory, key, layer);
    fx.entering += 1;
    commands.entity(player).insert(DungeonHold { origin, dest: Dest::Dungeon { key: key.to_owned(), pos: feet, yaw }, since: now });
    info!("dungeons: resuming {player:?} inside {key}");
    true
}

/// `update_rooms` (Overland cell tracking) and `floo`'s proximity/travel systems must not run on
/// a player currently inside a dungeon — its `Position` is in that world's own local frame, which
/// has nothing to do with the Overland's regions or Floo points.
pub fn in_overland(world: &PlayerWorld) -> bool {
    matches!(world, PlayerWorld::Overland)
}

/// The spatial-query mask for `world` (open-world dungeons): a ray or shape cast for something
/// in a dungeon must only hit that dungeon's colliders, and an Overland one only the Overland's —
/// the two frames overlap (§3 of docs/design/dungeons.md). Unbuilt dungeons get an empty mask.
pub(crate) fn world_mask(world: &PlayerWorld, instances: &DungeonInstances) -> LayerMask {
    match world {
        PlayerWorld::Overland => LayerMask(OVERLAND_LAYER),
        PlayerWorld::Dungeon(k) => LayerMask(instances.by_key.get(k).map_or(0, |i| i.layer)),
    }
}

/// rc156: whether a body in `world` stands in the Overland's frame. A dungeon's local frame shares raw coordinates with
/// the castle (see the module doc), so a body in a dungeon streams no Overland collision, wakes no Overland content
/// (stations, seats, doors, collectibles, water, staircases, wildlife, world events, the train) and its holds wait for
/// its instance's colliders, not for Overland ground (`transit::release_held`). `None` (an NPC) is the Overland.
/// `OPENHL_OVERLAND_EYES=0`: every body counts wherever it is (rc155: arriving in DADA_Forgotten_Dungeon streamed the
/// DADA tower's regions in and scanned their seats, a 230 ms `Update` frame).
pub fn overland_eye(world: Option<&PlayerWorld>) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*ON.get_or_init(|| shared::social::env_on("OPENHL_OVERLAND_EYES")) || matches!(world, None | Some(PlayerWorld::Overland))
}

/// `OPENHL_OVERLAND_LAYERS=0`: a body spawned without collision layers keeps avian's default (memberships the
/// Overland's bit, filters every layer), as before rc158.
fn overland_layers_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_OVERLAND_LAYERS"))
}

/// rc158: every character spawned without collision layers (a joining player, an NPC, a wild animal, a vignette actor)
/// gets the Overland's own ([`layer_of`]`(OVERLAND_LAYER)`), as a body coming back from a dungeon already does
/// ([`advance`], [`leave_on_respawn`]). The walking code (`shared::movement`) takes a body's filters as its query
/// mask, and avian's default filters are every layer: a player who had never been inside a dungeon stood on, and was
/// pushed out of, the colliders of a dungeon built at its raw coordinates (live rc158 a2: Bea at the castle spawn was
/// shoved 2.2 m and dropped 5 m onto Cairn_Dungeon_8's floor when Ava entered it, rubber-banded on her client for
/// 2 minutes and was rescued by the fall guard when that dungeon unloaded).
/// (A character's collider requires `CollisionLayers`, so "without" means avian's default value or none at all.)
pub fn overland_layers(mut commands: Commands, q: Query<(Entity, Option<&CollisionLayers>), Added<shared::movement::Character>>) {
    if !overland_layers_on() {
        return;
    }
    for (e, l) in &q {
        if l.is_none_or(|l| *l == CollisionLayers::default()) {
            commands.entity(e).insert(layer_of(OVERLAND_LAYER));
        }
    }
}

/// rc156: a player keeps its own `CollisionFocus` only while [`overland_eye`]. Runs after every world switch of the
/// frame ([`advance`], [`leave_on_respawn`]) and before the streaming's region check, so a traveller coming back has
/// its focus the frame its departure focus goes (`transit::sync_transit`); the focus starts where the body is now,
/// not where the last transform propagation put it (in the dungeon).
pub fn overland_focus(
    mut commands: Commands,
    mut q: Query<(Entity, Option<&PlayerWorld>, Has<shared::worldcol::CollisionFocus>, &Transform, &mut GlobalTransform), With<crate::ServerPlayer>>,
) {
    for (e, world, has, tf, mut gt) in &mut q {
        let want = overland_eye(world);
        if want == has {
            continue;
        }
        if want {
            *gt = GlobalTransform::from(*tf);
            commands.entity(e).insert(shared::worldcol::CollisionFocus);
        } else {
            commands.entity(e).remove::<shared::worldcol::CollisionFocus>();
        }
    }
}

/// KO inside a dungeon → the Hospital Wing (docs/design/dungeons-open-world.md §7): `combat`
/// starts the respawn jump (`TransitKind::Respawn` to the infirmary, in the Overland's frame);
/// this moves the body back into the Overland's world, room and physics layer at the same moment
/// and bumps `leaving` so the client swaps its world behind the respawn curtain.
pub fn leave_on_respawn(
    mut commands: Commands,
    settings: Res<crate::ServerSettings>,
    rooms: Res<crate::CellRooms>,
    mut q: Query<(Entity, &crate::transit::TransitKindTag, &crate::transit::TpHold, &mut PlayerWorld, &mut DungeonFx, &mut crate::ServerPlayer, &PlayerName), Changed<crate::transit::TransitKindTag>>,
) {
    for (e, kind, hold, mut world, mut fx, mut sp, name) in &mut q {
        // The respawn and the curfew escort both land in the Overland (the ward / a common room).
        if !matches!(kind.0, shared::net::TransitKind::Respawn | shared::net::TransitKind::Curfew) || !matches!(*world, PlayerWorld::Dungeon(_)) {
            continue;
        }
        let from = std::mem::replace(&mut *world, PlayerWorld::Overland);
        let cell = settings.world.as_ref().and_then(|w| w.cell_at(hold.feet));
        sp.cell = cell;
        fx.leaving += 1;
        commands.entity(e).insert(layer_of(OVERLAND_LAYER)).insert(rooms.player_rooms(cell));
        commands.entity(sp.link).insert(rooms.viewer_rooms(cell));
        info!("dungeons: {} was knocked out in {:?}; back to the Hospital Wing", name.0, from);
    }
}

// ---------------------------------------------------------------------------
// The jail (Stream W, 2026-10-21; docs/design/plugins.md §18.4 "Azkaban later")
// ---------------------------------------------------------------------------

/// A player serving a sentence in `jail.world` (server-only state; plugins persist sentences
/// themselves, e.g. re-sending on `player.join`). See [`jail_tuning::ENABLED`].
#[derive(Component, Clone, Debug, PartialEq)]
pub struct Jailed {
    /// The jail world this sentence is served in (`jail.world` when it was passed).
    pub key: String,
    /// Real server seconds (`Time::elapsed_secs`) the sentence ends at; `None` = until released.
    pub until: Option<f32>,
    /// Released early (admin / plugin): leaves on the next enforcement tick.
    pub release: bool,
}

/// One jail request (the console's `/dungeon jail` / `/dungeon release`, the plugins'
/// `openhl.jail` service), applied by [`jail_requests`].
#[derive(Clone, Debug, PartialEq)]
pub struct JailRequest {
    pub player: Entity,
    /// Sentence length (minutes); `None` = `jail.default_minutes`; 0 = until released.
    pub minutes: Option<f32>,
    pub release: bool,
    /// Who asked (for the log).
    pub by: String,
}

#[derive(Resource, Default)]
pub struct JailRequests(pub Vec<JailRequest>);

/// The sentence a request asks for, at `now` (`None` = until released).
pub fn sentence_until(minutes: Option<f32>, now: f32) -> Option<f32> {
    let m = minutes.unwrap_or_else(|| jail_tuning::DEFAULT_MINUTES.get()).max(0.0);
    (m > 0.0).then_some(now + m * 60.0)
}

/// Applies [`JailRequests`]: a send marks the player [`Jailed`] (the enforcement moves them), a
/// release flags the sentence over. Refused (logged) while `jail.enabled` is off.
pub fn jail_requests(time: Res<Time>, mut reqs: ResMut<JailRequests>, mut commands: Commands, mut q: Query<(&PlayerName, Option<&mut Jailed>)>) {
    let now = time.elapsed_secs();
    for r in std::mem::take(&mut reqs.0) {
        let Ok((name, jailed)) = q.get_mut(r.player) else { continue };
        if r.release {
            match jailed {
                Some(mut j) => {
                    j.release = true;
                    info!("jail: {} released by {}", name.0, r.by);
                }
                None => info!("jail: {} is not jailed ({} asked to release)", name.0, r.by),
            }
            continue;
        }
        if !jail_tuning::ENABLED.get() {
            warn!("jail: {} asked to jail {}, but jail.enabled is off", r.by, name.0);
            continue;
        }
        let until = sentence_until(r.minutes, now);
        let key = jail_tuning::WORLD.get();
        info!("jail: {} jailed in {key} by {} ({})", name.0, r.by, until.map_or("until released".to_owned(), |u| format!("{:.0} min", (u - now) / 60.0)));
        commands.entity(r.player).insert(Jailed { key, until, release: false });
    }
}

/// What enforcement does with a jailed player this tick (pure, for tests).
#[derive(Clone, Debug, PartialEq)]
pub enum JailStep {
    /// In the jail, sentence running.
    Stay,
    /// In the Overland: take them in.
    SendIn,
    /// In some other separate world: take them out first.
    TakeOut(String),
    /// The sentence is over (or the jail was switched off): back to the jail's Overland exit.
    Free { inside: bool },
}

/// rc159: a player jailed inside another world goes from there straight into the jail (as `/dungeon send` moves a
/// player between dungeons). `OPENHL_JAIL_DIRECT=0`: out to that world's Overland exit first, then in (rc158: seen at
/// the exit for a moment, one more loading curtain).
pub fn jail_direct() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_JAIL_DIRECT"))
}

/// rc159: how a player jailed inside another world reaches the jail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JailRoute {
    /// From that world straight into the jail.
    Straight,
    /// Out by that world's Overland exit, then in.
    ByExit,
}

/// [`JailRoute`] when dungeons can (`can_build`, a `DungeonFactory`) or can't be built here.
pub fn jail_route(can_build: bool) -> JailRoute {
    if jail_direct() && can_build { JailRoute::Straight } else { JailRoute::ByExit }
}

/// The line a player sent to the jail reads.
fn sentence_text(j: &Jailed, now: f32) -> String {
    match j.until {
        Some(u) => format!("You have been sent to Azkaban for {:.0} minute(s).", ((u - now) / 60.0).max(1.0).round()),
        None => "You have been sent to Azkaban until released.".to_owned(),
    }
}

pub fn jail_step(j: &Jailed, world: &PlayerWorld, now: f32, enabled: bool) -> JailStep {
    let inside = matches!(world, PlayerWorld::Dungeon(k) if k.eq_ignore_ascii_case(&j.key));
    if !enabled || j.release || j.until.is_some_and(|u| now >= u) {
        return JailStep::Free { inside };
    }
    match world {
        _ if inside => JailStep::Stay,
        PlayerWorld::Overland => JailStep::SendIn,
        PlayerWorld::Dungeon(k) => JailStep::TakeOut(k.clone()),
    }
}

/// Moves jailed players where their sentence says (twice a second; never mid-transit): into the
/// jail (from the Overland, or out of another world first), and out to the jail world's Overland
/// exit when it ends. A knock-out in the jail sends the body to the Hospital Wing like anywhere
/// else (`leave_on_respawn`); it is then taken straight back in from there.
#[allow(clippy::too_many_arguments)]
pub fn enforce_jail(
    mut commands: Commands,
    time: Res<Time>,
    mut next: Local<f32>,
    points: Res<DungeonPoints>,
    factory: Option<Res<DungeonFactory>>,
    mut instances: ResMut<DungeonInstances>,
    mut q: Query<(Entity, &PlayerName, &Position, &PlayerWorld, &mut DungeonFx, &Jailed, &crate::ServerPlayer, Option<&DungeonEntrySpot>), (Without<DungeonHold>, Without<crate::TpHold>)>,
    mut links: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    let enabled = jail_tuning::ENABLED.get();
    for (e, name, pos, world, mut fx, j, sp, entry) in &mut q {
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let mut tell = |text: String| {
            if let Ok(mut tx) = links.get_mut(sp.link) {
                tx.send::<ReliableChannel>(ServerNotice { text, kicked: false });
            }
        };
        match jail_step(j, world, now, enabled) {
            JailStep::Stay => {}
            JailStep::SendIn => {
                let Some(factory) = &factory else {
                    warn!("jail: {} can't be jailed: dungeons are off on this server", name.0);
                    commands.entity(e).remove::<Jailed>();
                    continue;
                };
                resume_inside(&mut commands, &mut instances, factory, e, feet, &j.key, Vec3::ZERO, 0.0, now, &mut fx);
                info!("jail: taking {} into {}", name.0, j.key);
                tell(sentence_text(j, now));
            }
            JailStep::TakeOut(k) => {
                if jail_route(factory.is_some()) == JailRoute::Straight && let Some(factory) = &factory && resume_inside(&mut commands, &mut instances, factory, e, feet, &j.key, Vec3::ZERO, 0.0, now, &mut fx) {
                    info!("jail: taking {} from {k} straight into {}", name.0, j.key);
                    tell(sentence_text(j, now));
                    continue;
                }
                match leave_spot(&points.0, &k, entry) {
                    Some((pos, yaw)) => {
                        send_out(&mut commands, e, feet, pos, yaw, now, &mut fx);
                        info!("jail: taking {} out of {k} on the way to {}", name.0, j.key);
                    }
                    None => {
                        warn!("jail: {} is in {k}, which has no way out; sentence dropped", name.0);
                        commands.entity(e).remove::<Jailed>();
                    }
                }
            }
            JailStep::Free { inside } => {
                commands.entity(e).remove::<Jailed>();
                if inside && let Some((pos, yaw)) = overland_exit(&points.0, &j.key) {
                    send_out(&mut commands, e, feet, pos, yaw, now, &mut fx);
                }
                info!("jail: {} is free{}", name.0, if inside { "; leaving the jail" } else { "" });
                tell("Your sentence is over.".to_owned());
            }
        }
    }
}

/// rc149: where an arrival at a given dungeon spot goes when that spot has no floor (see [`advance`]); `None`: an
/// ordinary entry (the arrival spot itself) or the Overland.
fn no_floor_back(instances: &DungeonInstances, dest: &Dest) -> Option<Vec3> {
    match dest {
        Dest::Dungeon { key, pos, .. } if *pos != Vec3::ZERO && resume_floor_fix() => Some(instances.arrival_of(key)),
        _ => None,
    }
}

/// `OPENHL_DUNGEON_LANDING_JUMP=0`: a jump during the landing's settle still records where it ends as the landing (rc148).
fn landing_held_fix() -> bool {
    shared::social::env_on("OPENHL_DUNGEON_LANDING_JUMP")
}

/// `OPENHL_DUNGEON_RESUME_FLOOR=0`: an arrival at a saved / given dungeon spot with no floor is released there (rc148).
fn resume_floor_fix() -> bool {
    shared::social::env_on("OPENHL_DUNGEON_RESUME_FLOOR")
}

/// `OPENHL_TP_LEAVES_DUNGEON=0`: a console `/tp` keeps a player inside a dungeon in that dungeon's own frame, with the
/// Overland coordinates it was given (rc148: a `/tp` to the Great Hall from OneEyedWitch_Dungeon dropped the body 85 m
/// to a ledge of the dungeon under the hall's coordinates, where it was saved and relogged).
pub fn tp_leaves_dungeon() -> bool {
    shared::social::env_on("OPENHL_TP_LEAVES_DUNGEON")
}

/// rc149: console `/tp`s of players inside a dungeon to an Overland spot (`main::console`): taken out by the ordinary
/// way out ([`console_leaves`]), then placed on the ground there like any `/tp`.
#[derive(Resource, Default)]
pub struct ConsoleLeaves(pub Vec<(Entity, Vec3)>);

/// What a console `/tp` of a player in `from` to a spot in `to` does (see [`ConsoleLeaves`]).
#[derive(Debug, PartialEq)]
pub enum TpRoute {
    /// Same world: an ordinary `/tp` in it.
    Here,
    /// Out of a dungeon to the Overland spot.
    Leave,
    /// Into another dungeon: not a `/tp` (`/dungeon send`).
    Refuse(String),
}

pub fn tp_route(from: &PlayerWorld, to: &PlayerWorld) -> TpRoute {
    match (from, to) {
        _ if from == to || !tp_leaves_dungeon() => TpRoute::Here,
        (PlayerWorld::Dungeon(_), PlayerWorld::Overland) => TpRoute::Leave,
        (_, PlayerWorld::Dungeon(k)) => TpRoute::Refuse(k.clone()),
        _ => TpRoute::Here,
    }
}

/// rc149: carries out [`ConsoleLeaves`]: the player leaves its dungeon for the given Overland feet, as through its door.
pub fn console_leaves(
    mut commands: Commands,
    time: Res<Time>,
    mut leaves: ResMut<ConsoleLeaves>,
    mut q: Query<(&PlayerName, &Position, &PlayerWorld, &mut DungeonFx, Has<DungeonHold>, Has<crate::TpHold>, Has<Jailed>)>,
) {
    for (e, to) in std::mem::take(&mut leaves.0) {
        let Ok((name, pos, world, mut fx, held, tp, jailed)) = q.get_mut(e) else { continue };
        let PlayerWorld::Dungeon(key) = world else { continue };
        if held || tp {
            println!("/tp: {} is already travelling", name.0);
        } else if jailed {
            println!("/tp: {} is serving a sentence in {key} (/dungeon release first)", name.0);
        } else {
            info!("dungeons: {} taken out of {key} by /tp to ({:.1}, {:.1}, {:.1})", name.0, to.x, to.y, to.z);
            send_out(&mut commands, e, pos.0 - Vec3::Y * FLOAT_HEIGHT, to, 0.0, time.elapsed_secs(), &mut fx);
            println!("taking {} out of {key} to ({:.1}, {:.1}, {:.1})", name.0, to.x, to.y, to.z);
        }
    }
}

/// rc158: plugin teleports (`host.teleport`, `plugins::apply`) of players inside a dungeon, decided by
/// [`plugin_teleports`]: (player, feet, yaw, plugin).
#[derive(Resource, Default)]
pub struct PluginTeleports(pub Vec<(Entity, Vec3, f32, String)>);

/// `OPENHL_PLUGIN_TP_LEAVES_DUNGEON=0`: a plugin teleport of a player inside a dungeon always moves the body inside
/// that dungeon's own frame (before rc158: a teleport to an Overland spot held the player 20 s over nothing and put it
/// back where it stood, while the plugin was told it had worked).
pub fn plugin_tp_leaves_dungeon() -> bool {
    shared::social::env_on("OPENHL_PLUGIN_TP_LEAVES_DUNGEON")
}

/// rc158: where a plugin teleport of a body in dungeon `key` to `feet` goes: inside the dungeon when its own
/// colliders have a floor under `feet` (within 2 m over and 10 m under), else out to the Overland's `feet`. The
/// plugin API's `teleport` has no world argument; a spot with this dungeon's floor is taken as the dungeon's.
pub fn plugin_tp_stays(floor_under: bool) -> bool {
    floor_under || !plugin_tp_leaves_dungeon()
}

/// rc158: carries out [`PluginTeleports`]: inside the dungeon (as every plugin teleport did before), or out by the
/// ordinary way out ([`ConsoleLeaves`], as a console `/tp` is since rc149).
pub fn plugin_teleports(
    mut commands: Commands,
    time: Res<Time>,
    instances: Res<DungeonInstances>,
    mut tps: ResMut<PluginTeleports>,
    mut leaves: ResMut<ConsoleLeaves>,
    worlds: Query<&PlayerWorld>,
    mut set: ParamSet<(SpatialQuery, Query<(&mut Position, &mut LinearVelocity, &mut Transform)>)>,
) {
    for (e, to, yaw, plugin) in std::mem::take(&mut tps.0) {
        let Ok(world) = worlds.get(e).cloned() else { continue };
        let filter = SpatialQueryFilter::from_mask(world_mask(&world, &instances)).with_excluded_entities([e]);
        let floor = matches!(world, PlayerWorld::Overland) || set.p0().cast_ray(to + Vec3::Y * 2.0, Dir3::NEG_Y, 12.0, true, &filter).is_some();
        if !plugin_tp_stays(floor) {
            info!("plugin {plugin}: {e:?} taken out of {world:?} to ({:.1}, {:.1}, {:.1}) (no floor of its dungeon there)", to.x, to.y, to.z);
            leaves.0.push((e, to));
            continue;
        }
        if let Ok((mut pos, mut vel, mut tf)) = set.p1().get_mut(e) {
            crate::plugins::teleport_body(&mut commands, e, &mut pos, &mut vel, &mut tf, to, yaw, time.elapsed_secs());
            info!("plugin {plugin}: teleported {e:?} inside {world:?} to ({:.1}, {:.1}, {:.1})", to.x, to.y, to.z);
        }
    }
}

/// Takes `player` (standing at `origin` in its current separate world) out to the Overland at
/// `pos`/`yaw`: the ordinary way-out flow (hold, loading overlay via [`DungeonFx`], [`advance`]).
fn send_out(commands: &mut Commands, player: Entity, origin: Vec3, pos: Vec3, yaw: f32, now: f32, fx: &mut DungeonFx) {
    fx.leaving += 1;
    commands.entity(player).insert(DungeonHold { origin, dest: Dest::Overland { pos, yaw }, since: now });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc156: only bodies in the Overland are its eyes (an NPC has no world: the Overland).
    #[test]
    fn only_overland_bodies_are_overland_eyes() {
        assert!(overland_eye(None) && overland_eye(Some(&PlayerWorld::Overland)));
        let d = PlayerWorld::Dungeon("DADA_Forgotten_Dungeon".into());
        assert_eq!(overland_eye(Some(&d)), !shared::social::env_on("OPENHL_OVERLAND_EYES"));
    }

    /// rc156: a player in a dungeon has no `CollisionFocus`; the frame it is moved back into the Overland (by a system
    /// ordered like `advance`), the streaming set already sees its focus, at the new spot.
    #[test]
    fn a_traveller_back_in_the_overland_streams_from_where_it_lands() {
        use shared::worldcol::{CollisionFocus, CollisionStreamSystems};
        #[derive(Resource, Default)]
        struct Seen(Vec<Option<Vec3>>);
        #[derive(Resource)]
        struct Back(bool);
        fn switch(back: Res<Back>, mut q: Query<(&mut PlayerWorld, &mut Transform)>) {
            if back.0 {
                for (mut w, mut tf) in &mut q {
                    *w = PlayerWorld::Overland;
                    tf.translation = Vec3::new(400.0, 10.0, -700.0);
                }
            }
        }
        fn record(mut seen: ResMut<Seen>, q: Query<(&GlobalTransform, Has<CollisionFocus>), With<crate::ServerPlayer>>) {
            seen.0.extend(q.iter().map(|(gt, f)| f.then(|| gt.translation())));
        }
        let mut app = App::new();
        app.init_resource::<Seen>().insert_resource(Back(false));
        app.add_systems(Update, (switch.before(overland_focus), overland_focus.before(CollisionStreamSystems), record.in_set(CollisionStreamSystems)));
        let sp = crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None };
        let at = Vec3::new(-62.0, 4.0, -141.0);
        app.world_mut().spawn((sp, PlayerWorld::Dungeon("DADA_Forgotten_Dungeon".into()), CollisionFocus, Transform::from_translation(at), GlobalTransform::from_translation(at)));
        app.update();
        app.update();
        let off = !shared::social::env_on("OPENHL_OVERLAND_EYES");
        let seen = &app.world().resource::<Seen>().0;
        if off {
            assert!(seen.iter().all(Option::is_some), "OPENHL_OVERLAND_EYES=0: the focus stays (rc155)");
            return;
        }
        assert_eq!(seen.as_slice(), &[None, None], "in the dungeon: no Overland focus");
        app.world_mut().resource_mut::<Back>().0 = true;
        app.update();
        assert_eq!(app.world().resource::<Seen>().0.last().copied().flatten(), Some(Vec3::new(400.0, 10.0, -700.0)), "the switch frame streams the landing");
    }

    /// rc156: the content systems that now read a body's world still initialise (no access conflict).
    #[test]
    fn overland_eye_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((
            overland_focus,
            crate::stations::load_stations,
            crate::seats::scan_seats,
            crate::collectibles::load_regions,
            crate::swim::scan_water,
            crate::spelldoors::load_doors,
            crate::spelldoors::reset,
            crate::doors::load_doors,
            crate::doors::drive_doors,
            crate::doors::judge_insides,
            crate::worldevents::run_world_events,
            crate::worldevents::run_vignettes,
        ));
        s.add_systems((
            crate::ambient::load_staircases,
            crate::ambient::drive_staircases,
            crate::wildlife::herds,
            crate::wildlife::behave,
            crate::enemies::spawners,
        ));
        s.initialize(&mut world).expect("rc156 overland-eye systems initialise");
    }

    /// The jail's state machine: in / out / stay / free, by world and sentence.
    #[test]
    fn jail_steps() {
        let j = Jailed { key: "Azkaban_Dungeon".into(), until: Some(100.0), release: false };
        assert_eq!(jail_step(&j, &PlayerWorld::Overland, 10.0, true), JailStep::SendIn);
        assert_eq!(jail_step(&j, &PlayerWorld::Dungeon("azkaban_dungeon".into()), 10.0, true), JailStep::Stay);
        assert_eq!(jail_step(&j, &PlayerWorld::Dungeon("Cav_Dungeon_05".into()), 10.0, true), JailStep::TakeOut("Cav_Dungeon_05".into()));
        assert_eq!(jail_step(&j, &PlayerWorld::Dungeon("Azkaban_Dungeon".into()), 100.0, true), JailStep::Free { inside: true });
        assert_eq!(jail_step(&j, &PlayerWorld::Overland, 10.0, false), JailStep::Free { inside: false }, "switched off: released");
        let forever = Jailed { until: None, ..j.clone() };
        assert_eq!(jail_step(&forever, &PlayerWorld::Dungeon("Azkaban_Dungeon".into()), 1e9, true), JailStep::Stay);
        assert_eq!(jail_step(&Jailed { release: true, ..forever }, &PlayerWorld::Dungeon("Azkaban_Dungeon".into()), 0.0, true), JailStep::Free { inside: true });
        assert_eq!(sentence_until(Some(2.0), 10.0), Some(130.0));
        assert_eq!(sentence_until(Some(0.0), 10.0), None, "0 = until released");
    }

    /// rc159: a jailed player inside another world goes straight into the jail when dungeons can be built (the factory,
    /// as `/dungeon send` between dungeons); without one, or with `OPENHL_JAIL_DIRECT=0`, by that world's exit as before.
    #[test]
    fn a_player_jailed_in_a_dungeon_goes_straight_in() {
        assert_eq!(jail_route(true), if jail_direct() { JailRoute::Straight } else { JailRoute::ByExit });
        assert_eq!(jail_route(false), JailRoute::ByExit, "no dungeons here: the old way");
        let j = Jailed { key: "Azkaban_Dungeon".into(), until: Some(1e6), release: false };
        assert_eq!(jail_step(&j, &PlayerWorld::Dungeon("Cav_Dungeon_06".into()), 0.0, true), JailStep::TakeOut("Cav_Dungeon_06".into()));
        assert_eq!(sentence_text(&j, 1e6 - 120.0), "You have been sent to Azkaban for 2 minute(s).");
        assert_eq!(sentence_text(&Jailed { until: None, ..j }, 0.0), "You have been sent to Azkaban until released.");
    }

    /// The jail systems (and the entry request system, which now reads `Jailed`) initialise.
    #[test]
    fn jail_systems_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(jail_requests);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(enforce_jail);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(receive_requests);
        s.initialize(&mut w);
    }

    /// rc149: a console `/tp` names an Overland spot: out of a dungeon it leaves the dungeon; to a player in another
    /// dungeon it is refused (that is `/dungeon send`); within one world it stays an ordinary `/tp`.
    #[test]
    fn console_tp_routes_by_world() {
        let (ov, a, b) = (PlayerWorld::Overland, PlayerWorld::Dungeon("OneEyedWitch_Dungeon".into()), PlayerWorld::Dungeon("Cav_Dungeon_05".into()));
        assert_eq!(tp_route(&a, &ov), TpRoute::Leave);
        assert_eq!(tp_route(&ov, &ov), TpRoute::Here);
        assert_eq!(tp_route(&a, &a), TpRoute::Here, "beside another player in the same dungeon");
        assert_eq!(tp_route(&a, &b), TpRoute::Refuse("Cav_Dungeon_05".into()));
        assert_eq!(tp_route(&ov, &a), TpRoute::Refuse("OneEyedWitch_Dungeon".into()));
    }

    /// rc149: [`console_leaves`] takes a dungeon player out by the ordinary way out (a hold bound for the Overland
    /// spot, the client's `leaving` edge); an Overland player or a travelling one is left alone.
    #[test]
    fn console_leave_takes_the_player_out() {
        let mut app = App::new();
        app.add_plugins(bevy::time::TimePlugin).init_resource::<ConsoleLeaves>().add_systems(Update, console_leaves);
        let feet = Vec3::new(5.0, 1.0, 2.0);
        let inside = app.world_mut().spawn((PlayerName("Nova".into()), Position(feet + Vec3::Y * FLOAT_HEIGHT), PlayerWorld::Dungeon("OneEyedWitch_Dungeon".into()), DungeonFx::default())).id();
        let out = app.world_mut().spawn((PlayerName("Ben".into()), Position(Vec3::ZERO), PlayerWorld::Overland, DungeonFx::default())).id();
        let to = Vec3::new(139.0, 10.0, -86.0);
        app.world_mut().resource_mut::<ConsoleLeaves>().0.extend([(inside, to), (out, to)]);
        app.update();
        let h = app.world().get::<DungeonHold>(inside).expect("held for the way out");
        assert_eq!(h.transit(), (feet, to, true));
        assert_eq!(app.world().get::<DungeonFx>(inside).unwrap().leaving, 1);
        assert!(app.world().get::<DungeonHold>(out).is_none());
        assert!(app.world().resource::<ConsoleLeaves>().0.is_empty());
    }

    /// rc158: a character spawned without collision layers gets the Overland's (its walking mask then leaves out every
    /// dungeon's colliders); one with layers (a dungeon enemy) keeps its own. `OPENHL_OVERLAND_LAYERS=0`: untouched.
    #[test]
    fn layerless_characters_get_the_overland_layers() {
        let mut app = App::new();
        app.add_systems(Update, overland_layers);
        let bare = app.world_mut().spawn(shared::movement::Character).id();
        // A player's body: its collider brought avian's default layers along (`Collider` requires them).
        let player = app.world_mut().spawn((shared::movement::Character, CollisionLayers::default())).id();
        let enemy = app.world_mut().spawn((shared::movement::Character, layer_of(1 << 3))).id();
        app.update();
        assert_eq!(app.world().get::<CollisionLayers>(player).copied(), Some(if overland_layers_on() { layer_of(OVERLAND_LAYER) } else { CollisionLayers::default() }));
        let l = |e: Entity| app.world().get::<CollisionLayers>(e).copied();
        if overland_layers_on() {
            assert_eq!(l(bare), Some(layer_of(OVERLAND_LAYER)));
            assert_eq!(l(bare).unwrap().filters & LayerMask(DUNGEON_BITS), LayerMask::NONE, "no dungeon in its walking mask");
        } else {
            assert_eq!(l(bare), None);
        }
        assert_eq!(l(enemy), Some(layer_of(1 << 3)));
    }

    /// rc158: a plugin teleport of a player inside a dungeon stays inside it where the dungeon has a floor, and goes
    /// out to the Overland where it has none (live rc158 a1: `/warp Ava 470 -16 -715` from DADA_Forgotten_Dungeon was
    /// held 20 s and put back). `OPENHL_PLUGIN_TP_LEAVES_DUNGEON=0`: always inside.
    #[test]
    fn a_plugin_teleport_leaves_a_dungeon_only_for_the_overland() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)))
            .init_resource::<ConsoleLeaves>()
            .init_resource::<PluginTeleports>()
            .add_systems(Update, plugin_teleports);
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let mut inst = DungeonInstances::default();
        inst.by_key.insert("D".into(), Instance { layer: 0b100, collision: Collision::Failed, exit: None, tier_dir: None, landing: None, arrival: None });
        app.insert_resource(inst);
        // The dungeon's floor: 20 m square at y = 0 around the origin, on its own layer only.
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(20.0, 1.0, 20.0), Transform::from_xyz(0.0, -0.5, 0.0), CollisionLayers::new(LayerMask(0b100), LayerMask::ALL)));
        let body = |w: &mut World, world: PlayerWorld| w.spawn((Position(Vec3::Y * FLOAT_HEIGHT), LinearVelocity::default(), Transform::default(), world)).id();
        let inside = body(app.world_mut(), PlayerWorld::Dungeon("D".into()));
        let leaving = body(app.world_mut(), PlayerWorld::Dungeon("D".into()));
        for _ in 0..4 {
            app.update();
        }
        let here = Vec3::new(3.0, 0.0, 2.0);
        let far = Vec3::new(470.0, -16.0, -715.0);
        app.world_mut().resource_mut::<PluginTeleports>().0.extend([(inside, here, 0.0, "t".into()), (leaving, far, 0.0, "t".into())]);
        app.update();
        let hold = app.world().get::<crate::TpHold>(inside).expect("teleported inside its dungeon");
        assert_eq!(hold.feet, here);
        let leaves = &app.world().resource::<ConsoleLeaves>().0;
        if plugin_tp_leaves_dungeon() {
            assert_eq!(leaves, &vec![(leaving, far)], "no floor of the dungeon there: out by the way out");
            assert!(app.world().get::<crate::TpHold>(leaving).is_none());
        } else {
            assert!(leaves.is_empty() && app.world().get::<crate::TpHold>(leaving).is_some(), "escape: inside, as before");
        }
        assert!(plugin_tp_stays(true));
    }

    /// rc149: an arrival at a saved spot comes back to the world's arrival spot when the spot has no floor; an
    /// ordinary entry and the Overland have no such fallback.
    #[test]
    fn a_saved_spot_without_floor_falls_back_to_the_arrival() {
        let mut inst = DungeonInstances::default();
        inst.by_key.insert("D".into(), Instance { layer: 2, collision: Collision::Failed, exit: None, tier_dir: None, landing: Some(Vec3::new(0.0, 1.4, 0.0)), arrival: None });
        assert_eq!(inst.arrival_of("D"), Vec3::new(0.0, 1.4, 0.0));
        inst.by_key.get_mut("D").unwrap().arrival = Some(Vec3::new(3.0, 19.3, 1.0));
        assert_eq!(inst.arrival_of("D"), Vec3::new(3.0, 19.3, 1.0), "the arrival spot first");
        assert_eq!(inst.arrival_of("Unbuilt"), Vec3::ZERO);
        let saved = Dest::Dungeon { key: "D".into(), pos: Vec3::new(139.0, -75.4, -86.0), yaw: 0.0 };
        assert_eq!(no_floor_back(&inst, &saved), Some(Vec3::new(3.0, 19.3, 1.0)));
        assert_eq!(no_floor_back(&inst, &Dest::Dungeon { key: "D".into(), pos: Vec3::ZERO, yaw: 0.0 }), None);
        assert_eq!(no_floor_back(&inst, &Dest::Overland { pos: Vec3::ONE, yaw: 0.0 }), None);
    }

    /// rc149: a jump after the arrival's release (a console `/tp` inside) cancels the landing record, so the exit
    /// stand-in stays by the arrival; an undisturbed arrival is recorded after its settle.
    #[test]
    fn a_jump_during_the_settle_is_no_landing() {
        let mut app = App::new();
        app.add_plugins(bevy::time::TimePlugin).init_resource::<DungeonInstances>().add_systems(Update, record_landing);
        app.world_mut().resource_mut::<DungeonInstances>().by_key.insert("D".into(), Instance { layer: 2, collision: Collision::Failed, exit: None, tier_dir: None, landing: None, arrival: None });
        let w = PlayerWorld::Dungeon("D".into());
        let p = app.world_mut().spawn((DungeonLanding("D".into(), None), Position(Vec3::new(0.0, 1.4 + FLOAT_HEIGHT, 0.0)), w.clone())).id();
        app.update();
        assert!(app.world().get::<DungeonLanding>(p).unwrap().1.is_some(), "released: the settle runs");
        app.world_mut().entity_mut(p).insert(crate::TpHold { feet: Vec3::new(76.0, 35.5, -92.0), since: 0.0 });
        app.update();
        assert!(app.world().get::<DungeonLanding>(p).is_none(), "a later jump cancels it");
        assert!(app.world().resource::<DungeonInstances>().by_key["D"].landing.is_none());
        // Held from the start (the arrival's own hold) and then settled: recorded.
        let q = app.world_mut().spawn((DungeonLanding("D".into(), Some(-10.0)), Position(Vec3::new(0.0, 1.4 + FLOAT_HEIGHT, 0.0)), w)).id();
        app.update();
        assert!(app.world().get::<DungeonLanding>(q).is_none());
        assert!(app.world().resource::<DungeonInstances>().by_key["D"].landing.is_some_and(|l| l.distance(Vec3::new(0.0, 1.4, 0.0)) < 1e-3));
    }

    fn marker(name: &str, key: &str, exit: bool, pos: Vec3) -> DungeonMarker {
        DungeonMarker { dungeon_name: name.into(), world_key: key.into(), is_exit: exit, pos, yaw: 1.0 }
    }

    /// One-door worlds return you where you stood at their door; `_EXIT` worlds keep HL's exit row;
    /// an entry spot for another world, or too far from the row, is ignored.
    #[test]
    fn leave_spot_prefers_the_real_entry_spot() {
        let pts = vec![
            marker("Pensieve_Tomb_2", "Pensieve_Tomb_2", false, Vec3::new(-1085.9, -173.1, 1620.5)),
            marker("Cav_Dungeon_05", "Cav_Dungeon_05", false, Vec3::new(657.6, -3.6, -1498.6)),
            marker("Cav_Dungeon_05_EXIT", "Cav_Dungeon_05", true, Vec3::new(681.4, 15.9, -1417.6)),
        ];
        let stood = DungeonEntrySpot { key: "Pensieve_Tomb_2".into(), feet: Vec3::new(-1084.0, -172.0, 1621.0) };
        assert_eq!(leave_spot(&pts, "Pensieve_Tomb_2", Some(&stood)), Some((stood.feet, 1.0)));
        assert_eq!(leave_spot(&pts, "Pensieve_Tomb_2", None), Some((pts[0].pos, 1.0)), "admin send / resume: the row");
        let far = DungeonEntrySpot { key: "Pensieve_Tomb_2".into(), feet: Vec3::new(-1000.0, -172.0, 1621.0) };
        assert_eq!(leave_spot(&pts, "Pensieve_Tomb_2", Some(&far)), Some((pts[0].pos, 1.0)));
        let other = DungeonEntrySpot { key: "Cav_Dungeon_05".into(), feet: Vec3::new(658.0, -3.6, -1498.0) };
        assert_eq!(leave_spot(&pts, "Cav_Dungeon_05", Some(&other)), Some((pts[2].pos, 1.0)), "HL's exit row wins");
        assert_eq!(leave_spot(&pts, "Nowhere", None), None);
    }

    /// level.json `player_starts` read as Bevy points, in order; none when absent.
    #[test]
    fn player_starts_are_read_first() {
        let dir = std::env::temp_dir().join(format!("openhl_ps_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("level.json");
        std::fs::write(&f, r#"{"player_starts": [[12.5, -3.0, 40.25, 90.0], [1, 2, 3, 0]]}"#).unwrap();
        assert_eq!(player_starts(&f), vec![Vec3::new(12.5, -3.0, 40.25), Vec3::new(1.0, 2.0, 3.0)]);
        std::fs::write(&f, r#"{"instances": []}"#).unwrap();
        assert!(player_starts(&f).is_empty());
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::remove_dir(&dir);
    }

    /// M08: an unloaded world frees its layer bit (reused first); a world still building isn't
    /// unloaded; `unload_idle` initialises.
    #[test]
    fn unload_frees_the_layer_slot() {
        let mut inst = DungeonInstances::default();
        let a = inst.alloc_layer("A").unwrap();
        inst.by_key.insert("A".into(), Instance { layer: a, collision: Collision::Ready(vec![]), exit: None, tier_dir: None, landing: None, arrival: None });
        let b = inst.alloc_layer("B").unwrap();
        let (_tx, rx) = mpsc::channel();
        inst.by_key.insert("B".into(), Instance { layer: b, collision: Collision::Building(Mutex::new(rx)), exit: None, tier_dir: None, landing: None, arrival: None });
        assert_ne!(a, b);
        assert!(!inst.unload("B", vec![]), "still building");
        assert!(inst.unload("A", vec![]));
        assert!(!inst.is_loaded("A") && inst.is_loaded("B"));
        assert!(!inst.unload("A", vec![]), "already gone");
        assert_eq!(inst.alloc_layer("C"), Some(a), "the freed bit is reused");
        let mut w = World::new();
        let mut s = IntoSystem::into_system(unload_idle);
        s.initialize(&mut w);
    }

    /// rc152: an Overland body's probes skip every dungeon's colliders (and HL's blockers); a
    /// dungeon body's keep its own world only, as its filter says.
    #[test]
    fn overland_queries_skip_dungeons() {
        let fresh = CollisionLayers::default();
        let m = query_mask(&fresh);
        assert_eq!(m.0 & DUNGEON_BITS, 0);
        assert_ne!(m.0 & OVERLAND_LAYER, 0);
        assert_eq!(m.0 & shared::worldcol::colliders::BLOCKER_LAYER, 0);
        assert_eq!(query_mask(&layer_of(OVERLAND_LAYER)).0, OVERLAND_LAYER);
        assert_eq!(query_mask(&layer_of(1 << 3)).0, 1 << 3, "inside a dungeon: its own bit");
        assert_eq!(DUNGEON_BITS.count_ones(), MAX_SLOT);
    }

    /// rc152: the per-frame operation count follows the measured cost, never below the minimum.
    #[test]
    fn pace_stops_at_the_budget() {
        let jobs: Vec<Shared<u32>> = vec![Arc::new(Mutex::new((0..10).collect())), Arc::new(Mutex::new((10..20).collect()))];
        let mut seen = vec![];
        let n = run_paced(&jobs, std::time::Duration::from_millis(5), usize::MAX, |j, x| {
            std::thread::sleep(std::time::Duration::from_millis(2));
            seen.push((j, x));
        });
        assert!((2..=4).contains(&n), "2 ms each in 5 ms: {n}");
        assert_eq!(seen[0], (0, 9), "popped from the end");
        let n = run_paced(&jobs, std::time::Duration::ZERO, usize::MAX, |_, _| {});
        assert_eq!(n, 1, "one a frame even past the budget");
        let n = run_paced(&jobs, std::time::Duration::from_secs(10), 12, |_, _| {});
        assert_eq!(n, 12, "the cap; across both lists");
        assert!(jobs[0].lock().unwrap().is_empty());
    }

    /// rc152: a built world's colliders go in a chunk a frame; its travellers stay held until the
    /// last one (`ready_colliders`), and only then is it a ready world. Its unload despawns them a
    /// chunk a frame, keeping the layer bit until the last is gone, and a rebuild of the same world
    /// waits for that before spawning its own.
    #[test]
    fn colliders_go_in_and_out_a_chunk_a_frame() {
        let mut app = App::new();
        app.insert_resource(DungeonInstances { pace_cap: 100, ..default() }).add_systems(Update, (poll_instance_builds, unload_idle).chain());
        app.add_plugins(bevy::time::TimePlugin);
        let build = |n: usize| -> BuildResult {
            let cols = (0..n).map(|i| (Collider::cuboid(1.0, 1.0, 1.0), Transform::from_xyz(i as f32, 0.0, 0.0))).collect();
            (cols, TierColStats { blockers: 2, ..default() }, None, PathBuf::from("tier"), Some(Vec3::Y), vec![], None)
        };
        let start = |app: &mut App, key: &str, n: usize| {
            let mut inst = app.world_mut().resource_mut::<DungeonInstances>();
            let layer = inst.alloc_layer(key).unwrap();
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(build(n))).unwrap();
            inst.by_key.insert(key.into(), Instance { layer, collision: Collision::Building(Mutex::new(rx)), exit: None, tier_dir: None, landing: None, arrival: None });
            layer
        };
        // 100 a frame (`pace_cap`; the clock alone would take all of these cheap ones at once).
        let step = |app: &mut App| app.update();
        let count = |app: &mut App, key: &str| app.world_mut().query::<&DungeonCollider>().iter(app.world()).filter(|c| c.0 == key).count();
        let a = start(&mut app, "A", 250);
        let mut frames = 0;
        while app.world().resource::<DungeonInstances>().ready_colliders("A") != Some(true) {
            assert!(app.world().resource::<DungeonInstances>().ready_worlds().next().is_none(), "not a ready world while spawning");
            step(&mut app);
            frames += 1;
            assert!(frames < 10);
            let n = count(&mut app, "A");
            assert!(n <= 100 * frames, "at most the budget a frame: {n} after {frames}");
        }
        assert_eq!(frames, 4, "250 colliders at 100 a frame, ready the frame after the last");
        assert_eq!(count(&mut app, "A"), 250);
        let blockers = app.world_mut().query::<(&DungeonCollider, &CollisionLayers)>().iter(app.world()).filter(|(_, l)| l.memberships.0 & shared::worldcol::colliders::BLOCKER_LAYER != 0).count();
        assert_eq!(blockers, 2, "the build's last two are blockers");
        assert_eq!(app.world().resource::<DungeonInstances>().by_key["A"].arrival, Some(Vec3::Y));
        // The unload: every collider of the world, a chunk a frame.
        let ents: Vec<Entity> = app.world_mut().query::<(Entity, &DungeonCollider)>().iter(app.world()).map(|(e, _)| e).collect();
        assert!(app.world_mut().resource_mut::<DungeonInstances>().unload("A", ents));
        step(&mut app);
        assert_eq!(count(&mut app, "A"), 150);
        assert!(!app.world().resource::<DungeonInstances>().free.contains(&a), "the bit is held while its colliders remain");
        // Re-entered meanwhile: built on another bit, spawned only once the old collision is gone.
        let a2 = start(&mut app, "A", 50);
        assert_ne!(a2, a);
        step(&mut app);
        assert_eq!(count(&mut app, "A"), 50, "old ones still going, new ones wait");
        step(&mut app);
        assert_eq!(count(&mut app, "A"), 0, "old ones gone, new ones not in yet");
        step(&mut app);
        assert!(app.world().resource::<DungeonInstances>().free.contains(&a), "freed after the last despawn");
        assert_eq!(count(&mut app, "A"), 0);
        step(&mut app);
        assert_eq!(count(&mut app, "A"), 50);
        assert_eq!(app.world().resource::<DungeonInstances>().ready_colliders("A"), Some(false));
        step(&mut app);
        assert_eq!(app.world().resource::<DungeonInstances>().ready_colliders("A"), Some(true));
    }

    /// rc153: a collider spawned with the build thread's mass properties ([`spawn_collider`]) ends up with what
    /// avian's own insert gives it (density, mass properties, no `Sensor`), a shared mesh is worked out once, and its
    /// floor holds a falling body exactly like avian's (no sensor flag left on its proxy).
    #[test]
    fn premass_spawn_matches_avian_insert() {
        use bevy::time::TimeUpdateStrategy;
        let cube: Vec<Vec3> = (0..8).map(|i| Vec3::new((i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32) * 2.0 - Vec3::ONE).collect();
        let tris = vec![[0, 2, 1], [1, 2, 3], [4, 5, 6], [5, 7, 6], [0, 1, 4], [1, 5, 4], [2, 6, 3], [3, 6, 7], [0, 4, 2], [2, 4, 6], [1, 3, 5], [3, 7, 5]];
        let mesh = Collider::trimesh(cube, tris);
        // Rotated ones too: avian's insert from a Transform rescales those to 1 +- 1e-7 until the first step.
        let turned = Quat::from_euler(EulerRot::YXZ, 0.7, 0.3, -1.1);
        let cols = vec![
            (mesh.clone(), Transform::from_xyz(0.0, 0.0, 0.0)),
            (mesh, Transform::from_xyz(10.0, 0.0, 0.0).with_rotation(turned)),
            (Collider::cuboid(1.0, 2.0, 3.0), Transform::from_xyz(20.0, 0.0, 0.0)),
            (Collider::sphere(0.05), Transform::from_xyz(30.0, 0.0, 0.0).with_rotation(turned)),
            (Collider::cuboid(20.0, 1.0, 20.0), Transform::from_xyz(0.0, -0.5, 50.0)),
        ];
        let mass = premass(&cols);
        assert!(mass.iter().all(Option::is_some));
        assert_eq!(mass[0], mass[1], "one mesh, one result");
        assert!(mass[0].unwrap().mass > 1.0, "a closed trimesh has volume: {:?}", mass[0]);
        let run = |pre: bool| {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
                .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)))
                // As the server runs them (main.rs): the mass pass runs after avian's insert (rc152: every new dungeon
                // collider), not after the cheap one (the insert set them).
                .configure_sets(FixedPostUpdate, avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::UpdateColliderMassProperties.run_if(move || !pre));
            app.init_asset::<Mesh>();
            app.finish();
            app.cleanup();
            let ids: Vec<Entity> = cols.iter().zip(&mass).map(|((c, tf), m)| spawn_collider(app.world_mut(), "D", c.clone(), *tf, layer_of(2), m.filter(|_| pre))).collect();
            let ball = app.world_mut().spawn((RigidBody::Dynamic, Collider::sphere(0.5), Transform::from_xyz(0.0, 3.0, 50.0), layer_of(2))).id();
            for _ in 0..150 {
                app.update();
            }
            let w = app.world();
            let comps: Vec<String> = ids
                .iter()
                .map(|&e| format!("{:?}", (w.get::<ColliderMassProperties>(e).unwrap(), w.get::<ColliderDensity>(e).unwrap().0, w.get::<Sensor>(e).is_some(), w.get::<Collider>(e).unwrap().scale())))
                .collect();
            let pose: Vec<(Vec3, Quat, Transform)> = ids.iter().map(|&e| (w.get::<Position>(e).unwrap().0, w.get::<Rotation>(e).unwrap().0, *w.get::<Transform>(e).unwrap())).collect();
            (comps, pose, w.get::<Position>(ball).unwrap().0.y)
        };
        let (avian, pose_avian, y_avian) = run(false);
        let (ours, pose_ours, y_ours) = run(true);
        assert_eq!(avian, ours, "mass, density, no sensor, unit scale: bit for bit");
        for (((p, r, a), (q, s, b)), (_, tf)) in pose_avian.iter().zip(&pose_ours).zip(&cols) {
            assert!(p.distance(*q) < 1e-5 && r.angle_between(*s) < 1e-5, "the same pose: {p} {r} / {q} {s}");
            // The Transform the spell doors, movers and worldfx match colliders by (to 2 cm / a dot of 0.9995).
            assert!(b.translation == tf.translation && b.rotation.angle_between(tf.rotation) < 1e-5 && b.scale == Vec3::ONE, "{b:?} / {tf:?}");
            assert!(a.translation == b.translation && a.rotation.angle_between(b.rotation) < 1e-5);
        }
        assert!(ours.iter().all(|c| c.ends_with("1.0, false, Vec3(1.0, 1.0, 1.0))")), "{ours:?}");
        assert!((y_avian - 0.5).abs() < 0.05 && (y_ours - y_avian).abs() < 1e-3, "the floor holds the ball: {y_avian} / {y_ours}");
    }

    /// rc153: the spawn budget: rc152's 4 ms at least, the frame's spare time over it, the despawn's share kept while a
    /// world drains, the solo budget while only travellers are on.
    #[test]
    fn spawn_budget_uses_the_spare_frame() {
        assert!((spawn_budget_ms([1.0, 2.0], false, false) - (TICK_MS - FRAME_SLACK_MS - 2.0)).abs() < 1e-4, "the busier of the last two frames");
        assert_eq!(spawn_budget_ms([14.0, 3.0], false, false), PACE_BUDGET_MS, "a full frame: never under rc152's");
        assert!((spawn_budget_ms([2.0, 2.0], true, false) - (TICK_MS - FRAME_SLACK_MS - 2.0 - PACE_BUDGET_MS)).abs() < 1e-4, "a world draining keeps its own 4 ms");
        assert!(spawn_budget_ms([0.0, 0.0], false, false) < TICK_MS, "inside one tick");
        assert_eq!(spawn_budget_ms([7.0, 7.0], false, true), SOLO_BUDGET_MS, "only travellers");
        let mut w = World::new();
        for mut s in [Box::new(IntoSystem::into_system(frame_start)) as Box<dyn System<In = (), Out = ()>>, Box::new(IntoSystem::into_system(frame_end)), Box::new(IntoSystem::into_system(poll_instance_builds))] {
            s.initialize(&mut w);
        }
    }

    /// rc151: an empty world with nothing to remember unloads after the short wait, a dirty one
    /// (or any, with the rule off) after the full one; 0 still means never.
    #[test]
    fn clean_worlds_unload_early() {
        assert_eq!(unload_wait(900.0, 120.0, false, true), Some(120.0), "clean: the short wait");
        assert_eq!(unload_wait(900.0, 120.0, true, true), Some(900.0), "dirty: waits for its reset, then the full wait");
        assert_eq!(unload_wait(900.0, 120.0, false, false), Some(900.0), "OPENHL_UNLOAD_CLEAN=0: rc150");
        assert_eq!(unload_wait(60.0, 120.0, false, true), Some(60.0), "never longer than the full wait");
        assert_eq!(unload_wait(900.0, 0.0, false, true), Some(900.0), "clean wait 0: the full wait only");
        assert_eq!(unload_wait(0.0, 120.0, false, true), None, "unload_after_s 0: never");
    }

    /// rc151: the heap trim after an unload runs (twice: nothing left to give back is fine) and
    /// leaves live allocations intact.
    #[test]
    fn heap_trim_keeps_live_memory() {
        let freed: Vec<Vec<u8>> = (0..64).map(|i| vec![i as u8; 1 << 16]).collect();
        let kept = vec![7u8; 1 << 20];
        drop(freed);
        trim_heap();
        trim_heap();
        assert!(kept.iter().all(|&b| b == 7));
    }

    /// A door-less world's exit stand-in follows where arrivals landed; `record_landing`
    /// initialises.
    #[test]
    fn exit_stand_in_follows_landing() {
        let mut inst = DungeonInstances::default();
        let a = inst.alloc_layer("A").unwrap();
        inst.by_key.insert("A".into(), Instance { layer: a, collision: Collision::Ready(vec![]), exit: None, tier_dir: None, landing: None, arrival: None });
        assert_eq!(inst.exit("A"), data::LOCAL_EXIT_MARKER);
        inst.by_key.get_mut("A").unwrap().landing = Some(Vec3::new(0.0, 19.3, 0.0));
        assert_eq!(inst.exit("A"), Vec3::new(0.0, 19.3, 0.0) + data::LOCAL_EXIT_MARKER);
        inst.by_key.get_mut("A").unwrap().exit = Some(Vec3::X);
        assert_eq!(inst.exit("A"), Vec3::X, "a real door wins");
        let mut w = World::new();
        let mut s = IntoSystem::into_system(record_landing);
        s.initialize(&mut w);
    }

    /// No floor under the origin: arrivals go next to the nearest chest; a floored origin keeps
    /// them there.
    #[test]
    fn arrival_spot_avoids_a_floorless_origin() {
        let slab = |at: Vec3| (Collider::cuboid(8.0, 0.5, 8.0), Transform::from_translation(at));
        let chest = Vec3::new(-50.0, 5.5, 60.0);
        let away = vec![slab(Vec3::new(-50.0, 5.0, 60.0))];
        let a = arrival_spot(&away, &[Vec3::new(500.0, 0.0, 0.0), chest]).expect("lands by the chest");
        assert!((a.y - 5.25).abs() < 0.01 && a.distance(chest) < 2.0, "{a}");
        let home = vec![slab(Vec3::new(0.0, -0.25, 0.0)), slab(Vec3::new(-50.0, 5.0, 60.0))];
        assert_eq!(arrival_spot(&home, &[chest]), None);
        assert_eq!(arrival_spot(&away, &[]), None);
    }

    /// An open origin always wins (Cairn_Dungeon_8's PlayerStart is on a scaffold); a ledge origin
    /// gives way to an open PlayerStart (Cav_Dungeon_03); with no floor at the origin the PlayerStart
    /// is the arrival (Azkaban_Dungeon).
    #[test]
    fn arrival_prefers_open_floor() {
        let slab = |at: Vec3| (Collider::cuboid(8.0, 0.5, 8.0), Transform::from_translation(at));
        let start = Vec3::new(30.0, 2.25, -12.0);
        let open = vec![slab(Vec3::new(0.0, -0.25, 0.0)), slab(Vec3::new(30.0, 2.0, -12.0))];
        assert_eq!(arrival_for(&open, &[start], &[], false), None, "open origin");
        // A 1 m-wide ledge under the origin.
        let ledge = vec![(Collider::cuboid(1.0, 0.5, 8.0), Transform::from_translation(Vec3::new(0.0, -0.25, 0.0))), slab(Vec3::new(30.0, 2.0, -12.0))];
        assert!(arrival_for(&ledge, &[start], &[], false).is_some_and(|a| a.distance(start) < 0.05), "ledge origin: the open PlayerStart");
        let away = vec![slab(Vec3::new(30.0, 2.0, -12.0))];
        assert!(arrival_for(&away, &[start], &[], false).is_some_and(|a| a.distance(start) < 0.05), "no origin floor: the PlayerStart");
        assert_eq!(arrival_for(&away, &[Vec3::new(500.0, 0.0, 0.0)], &[], false), None, "nothing floored anywhere");
        // rc143 (GobMine_Dungeon_07): a world in START_ARRIVAL takes its PlayerStart over an open origin.
        assert!(arrival_for(&open, &[start], &[], true).is_some_and(|a| a.distance(start) < 0.05), "preferred PlayerStart");
        assert_eq!(arrival_for(&open, &[], &[], true), None, "preferred, but no PlayerStart: the origin");
        // rc144 (Pensieve tombs): a preferred world passes over a PlayerStart at the origin.
        assert!(arrival_for(&open, &[Vec3::ZERO, start], &[], true).is_some_and(|a| a.distance(start) < 0.05), "the start away from the origin");
    }

    /// rc150 (Cav_Dungeon_06): an open origin floor (8 of 8) with a rock leaning over it, which the floating body rides
    /// 0.13 m up onto and is then inside, is no arrival: HL's PlayerStart with room is; with no room anywhere the origin
    /// stays (the release's clearance). Furniture spots need room too.
    #[test]
    fn arrival_needs_room_to_stand() {
        let slab = |at: Vec3| (Collider::cuboid(8.0, 0.5, 8.0), Transform::from_translation(at));
        let start = Vec3::new(30.0, 2.25, -12.0);
        // The pocket: floor top y 0; a 0.13 m ledge under half the footprint (x > 0.1); a rock face from 1.90 m up.
        let pocket = vec![
            slab(Vec3::new(0.0, -0.25, 0.0)),
            (Collider::cuboid(2.0, 0.13, 4.0), Transform::from_xyz(1.1, 0.065, 0.0)),
            (Collider::cuboid(8.0, 1.0, 8.0), Transform::from_xyz(0.0, 2.4, 0.0)),
            slab(Vec3::new(30.0, 2.0, -12.0)),
        ];
        assert!(!shared::worldcol::standing_blocked_in(&pocket[..1], Vec3::ZERO), "the floor alone has room");
        assert!(shared::worldcol::standing_blocked_in(&pocket, Vec3::ZERO), "riding the ledge puts the head in the rock");
        assert!(!shared::worldcol::standing_blocked_in(&pocket, start), "the start has room");
        assert!(arrival_for(&pocket, &[start], &[], false).is_some_and(|a| a.distance(start) < 0.05), "the PlayerStart, not the pocket");
        assert_eq!(arrival_for(&pocket, &[], &[], false), None, "no other candidate: the origin as before");
        // No start: the furniture where there is room; a chest in the pocket itself is passed over.
        let chest = Vec3::new(30.0, 2.25, -14.0);
        let a = arrival_for(&pocket, &[], &[Vec3::new(2.0, 0.0, 0.0), chest], false).expect("beside the chest");
        assert!(a.distance(chest) < 2.0 && !shared::worldcol::standing_blocked_in(&pocket, a), "{a}");
        // Two starts, the first in the pocket: the one with room.
        assert!(arrival_for(&pocket, &[Vec3::new(0.3, 0.0, 0.0), start], &[], false).is_some_and(|a| a.distance(start) < 0.05));
    }

    /// rc150 (Castle_Dungeon_10, HM_ExtortionistHideout_Dungeon): an arrival inside an enemy group's wake radius gives
    /// way to HL's first PlayerStart outside every one; none such, or an arrival already outside: kept. An arrival whose
    /// exact floor is blocked but with room all round 1 m out is usable (the release steps it there: Cairn_Dungeon_8).
    #[test]
    fn arrival_keeps_out_of_an_enemy_wake() {
        let wakes = [(Vec3::new(3.8, 2.2, 3.4), 45.0), (Vec3::new(-60.0, 8.0, 30.0), 20.0)];
        let starts = [Vec3::new(-50.0, 8.5, 20.0), Vec3::new(-67.0, 8.5, 5.0)];
        assert_eq!(quiet_arrival(None, &starts, &wakes), Some(starts[1]), "the origin is 5.6 m from a group; the first start clear of all");
        assert_eq!(quiet_arrival(Some(Vec3::new(200.0, 0.0, 0.0)), &starts, &wakes), None, "already clear");
        assert_eq!(quiet_arrival(None, &starts[..1], &wakes), None, "no start clear of every group");
        assert_eq!(quiet_arrival(None, &[], &wakes), None);
        // A post 0.5 m across standing on an open floor: no room on the spot, room all round it.
        let cols = vec![
            (Collider::cuboid(20.0, 1.0, 20.0), Transform::from_xyz(0.0, -0.5, 0.0)),
            (Collider::cuboid(0.5, 3.0, 0.5), Transform::from_xyz(0.0, 1.5, 0.0)),
        ];
        assert!(!roomy(&cols, Vec3::ZERO) && usable(&cols, Vec3::ZERO));
        assert_eq!(arrival_for(&cols, &[Vec3::new(5.0, 0.0, 5.0)], &[], false), None, "the origin stays");
    }

    /// render-128 (Herbology_Forgotten_Dungeon): a chest under roots, the probe over it starting
    /// inside a root: the arrival is the floor under the roots, not the probe's own
    /// height inside them.
    #[test]
    fn arrival_probe_ignores_the_solid_it_starts_in() {
        let chest = Vec3::new(-50.0, 11.4, 60.0);
        let cols = vec![
            (Collider::cuboid(8.0, 0.5, 8.0), Transform::from_translation(chest - Vec3::Y * 0.25)),
            // A root mass from 11.6 to 13.6 m: the probes start inside it.
            (Collider::cuboid(6.0, 2.0, 6.0), Transform::from_translation(chest + Vec3::Y * 1.2)),
        ];
        let a = arrival_spot(&cols, &[chest]).expect("lands by the chest");
        assert!((a.y - 11.4).abs() < 0.01, "on the floor, not in the roots: {a}");
        // The chest's floor is a ledge; 1.5 m off it is a lower level 2 m down: the arrival stays
        // on the chest's own floor (the release's clearance steps off the chest there).
        let ledge = vec![
            (Collider::cuboid(1.0, 0.5, 1.0), Transform::from_translation(chest - Vec3::Y * 0.25)),
            (Collider::cuboid(20.0, 0.5, 20.0), Transform::from_translation(chest - Vec3::Y * 2.25)),
        ];
        let a = arrival_spot(&ledge, &[chest]).expect("lands by the chest");
        assert!((a.y - 11.4).abs() < 0.01 && a.distance(chest) < 0.1, "on the chest's floor, not the level under it: {a}");
    }

    /// rc146, real data (ignored; needs `OPENHL_TEST_GROUND_SCRATCH`, a scratch cache root tiers are exported into):
    /// every separate world's arrival, exit door and counts exactly as [`start_build`] makes them, one line each
    /// (and `OPENHL_TEST_ARRIVALS_TSV=<out.tsv>`), for before/after comparisons of an exporter change.
    #[test]
    #[ignore]
    fn arrivals_census() {
        let Ok(scratch) = std::env::var("OPENHL_TEST_GROUND_SCRATCH").map(PathBuf::from) else { return };
        assert!(std::env::var_os("OPENHL_RT_DIR").is_none(), "unset OPENHL_RT_DIR: the scratch root decides where exports go");
        let install = hlassets::locate::find_install().expect("HL install");
        let real = hlassets::locate::cache_dir(&install.build_id).expect("cache dir");
        assert!(!scratch.starts_with(&real) && !real.starts_with(&scratch), "the scratch root must not be (inside) the player's cache");
        let provider = Arc::new(hlassets::provider::Provider::for_install(&install).expect("provider"));
        let mut keys: Vec<String> = load_points(&real.join("PhoenixGameData.sqlite"), [354430.0, -443246.0, -83000.0]).expect("markers").into_iter().map(|m| m.world_key).collect();
        keys.push("Sanctuary".into());
        keys.sort_by_key(|k| k.to_ascii_lowercase());
        keys.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        let only = std::env::var("OPENHL_TEST_GROUND_ONLY").ok();
        let f = |v: Option<Vec3>| v.map_or("-".to_owned(), |v| format!("{:.2},{:.2},{:.2}", v.x, v.y, v.z));
        let mut tsv = String::from("world\tcolliders\tsolids\tblockers\tplayer_starts\tarrival\tsolids_within_10m\tdoor\tobjects\tchests\tstanding\torigin_floor\tstart_floor\tstart_standing\torigin_rings\tarrival_rings\n");
        let mut blocked: Vec<String> = vec![];
        for key in keys.iter().filter(|k| only.as_deref().is_none_or(|o| o == k.as_str())) {
            let Ok(rt) = RtWorld::open_separate_world(provider.clone(), &install.build_id, &scratch, key).map(RtWorld::for_server) else {
                println!("{key}: no world");
                continue;
            };
            if let Err(e) = rt.ensure_tier("dungeon", "detail") {
                println!("{key}: BUILD FAILED {e:#}");
                continue;
            }
            let dir = rt.tier_dir("dungeon", "detail");
            let (cols, st) = shared::worldcol::build_tier_colliders_from(&dir, &mut MeshCache::default(), None).expect("colliders");
            let solid = &cols[..st.first_blocker(cols.len())];
            let starts = player_starts(&dir.join("level.json"));
            let arrival = arrival_for(solid, &starts, &interior_points(&dir.join("objects.json")), START_ARRIVAL.contains(&key.as_str()));
            let at = arrival.unwrap_or(Vec3::ZERO);
            let near = solid.iter().filter(|(c, tf)| shared::worldcol::aabb_dist(at, { let a = c.aabb(tf.translation, tf.rotation); (a.min, a.max) }) <= 10.0).count();
            let door = hlassets::export::objects::nearest_door(&dir.join("objects.json")).map(Vec3::from_array);
            let objs: Vec<serde_json::Value> = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| v.get("objects").and_then(|o| o.as_array()).cloned()).unwrap_or_default();
            let chests = objs.iter().filter(|o| o.get("family").and_then(|f| f.as_str()) == Some("chest")).count();
            let line = format!("{key}\t{}\t{}\t{}\t{}\t{}\t{near}\t{}\t{}\t{chests}", cols.len(), solid.len(), cols.len() - solid.len(), starts.len(), arrival.map_or("origin".to_owned(), |a| f(Some(a))), f(door), objs.len());
            // rc150: where the body is put (the arrival, else the origin's floor) is usable by the fall guard's standing test.
            let origin_floor = floor_under(solid, Vec3::ZERO, 2.0, 10.0);
            let standing = arrival.or(origin_floor).map(|p| usable(solid, p));
            let start = starts.first().and_then(|&p| floor_under(solid, p, ARRIVAL_PROBE_M, ARRIVAL_PROBE_M));
            let line = format!(
                "{line}\t{}\t{}\t{}\t{}",
                standing.map_or("-", |s| if s { "ok" } else { "BLOCKED" }),
                f(origin_floor),
                f(start),
                start.map_or("-", |s| if shared::worldcol::standing_blocked_in(solid, s) { "BLOCKED" } else { "ok" })
            );
            if standing == Some(false) {
                blocked.push(key.clone());
            }
            let rings = |p: Option<Vec3>| p.map_or("-".to_owned(), |p| format!("{}/{}/{}/{}", floor_ring(solid, p), room_ring(solid, p, 1.0), room_ring(solid, p, 2.0), room_ring(solid, p, 3.0)));
            let line = format!("{line}\t{}\t{}", rings(origin_floor), rings(arrival.or(origin_floor)));
            println!("ARRIVAL {line}");
            tsv.push_str(&line);
            tsv.push('\n');
        }
        if let Ok(p) = std::env::var("OPENHL_TEST_ARRIVALS_TSV") {
            std::fs::write(p, tsv).expect("tsv");
        }
        // rc150: no arrival the fall guard would judge "inside solid geometry" (only meaningful with the rule on).
        if arrival_standing_enabled() && shared::worldcol::standing_rest_enabled() {
            assert!(blocked.is_empty(), "arrivals without room to stand: {blocked:?}");
        }
    }

    /// rc150 diagnosis, real data (ignored; `OPENHL_TEST_GROUND_SCRATCH`, `OPENHL_TEST_GROUND_ONLY=<key>`, optional
    /// `OPENHL_TEST_PROBE_AT=x,y,z` feet): the world's solid colliders in a physics world, the release's landing at its
    /// arrival, and every collider the fall guard's standing capsule overlaps there (shape, AABB, source mesh).
    #[test]
    #[ignore]
    fn arrival_probe() {
        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let (Ok(scratch), Ok(key)) = (std::env::var("OPENHL_TEST_GROUND_SCRATCH").map(PathBuf::from), std::env::var("OPENHL_TEST_GROUND_ONLY")) else { return };
        let install = hlassets::locate::find_install().expect("HL install");
        let provider = Arc::new(hlassets::provider::Provider::for_install(&install).expect("provider"));
        let rt = RtWorld::open_separate_world(provider, &install.build_id, &scratch, &key).map(RtWorld::for_server).expect("world");
        rt.ensure_tier("dungeon", "detail").expect("tier");
        let dir = rt.tier_dir("dungeon", "detail");
        let (cols, st) = shared::worldcol::build_tier_colliders_from(&dir, &mut MeshCache::default(), None).expect("colliders");
        let solid: Vec<(Collider, Transform)> = cols[..st.first_blocker(cols.len())].to_vec();
        let starts = player_starts(&dir.join("level.json"));
        let arrival = arrival_for(&solid, &starts, &interior_points(&dir.join("objects.json")), START_ARRIVAL.contains(&key.as_str()));
        println!("{key}: {} solids, {} blockers, starts {starts:?}, arrival {arrival:?}", solid.len(), cols.len() - solid.len());
        // Source meshes by placed position (cm).
        let lj: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("level.json")).unwrap()).unwrap();
        let mut src: Vec<(String, Vec3)> = vec![];
        for i in lj.get("instances").and_then(|v| v.as_array()).into_iter().flatten() {
            let mesh = i.get("source").or(i.get("mesh")).and_then(|v| v.as_str()).unwrap_or("?").to_owned();
            for t in i.get("transforms").and_then(|v| v.as_array()).into_iter().flatten() {
                let f: Vec<f32> = t.as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
                if f.len() >= 3 {
                    src.push((mesh.clone(), Vec3::new(f[0], f[1], f[2])));
                }
            }
        }
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let ids: Vec<Entity> = solid.iter().map(|(c, tf)| app.world_mut().spawn((RigidBody::Static, c.clone(), *tf)).id()).collect();
        for _ in 0..4 {
            app.update();
        }
        let at = std::env::var("OPENHL_TEST_PROBE_AT").ok().map(|s| {
            let v: Vec<f32> = s.split(',').map(|x| x.trim().parse().unwrap()).collect();
            Vec3::new(v[0], v[1], v[2])
        });
        let target = arrival.unwrap_or(Vec3::ZERO);
        let describe = move |app: &mut App, feet: Vec3, label: &str| {
            let ids = ids.clone();
            let r = app
                .world_mut()
                .run_system_once(move |s: SpatialQuery| {
                    let f = SpatialQueryFilter::default();
                    let ig = |_e: Entity| false;
                    let shape = Collider::capsule(shared::movement::CAPSULE_RADIUS - 0.03, shared::movement::COLLIDER_HEIGHT - 2.0 * shared::movement::CAPSULE_RADIUS);
                    let hits = s.shape_intersections(&shape, feet + Vec3::Y * (FLOAT_HEIGHT + 0.05), Quat::IDENTITY, &f);
                    let floors = shared::worldcol::column_floors(&s, &f, &ig, feet.x, feet.z, feet.y);
                    let clear = shared::worldcol::clear_feet(&s, &f, &ig, feet, shared::worldcol::CLEAR_SEARCH_RADIUS_M);
                    let ok = crate::transit::footing_ok(&s, &f, &ig, feet);
                    let blocked: Vec<String> = (0..=8).map(|k| format!("{:+.2}:{}", k as f32 * 0.05 - 0.2, shared::worldcol::capsule_blocked(&s, &f, &ig, feet + Vec3::Y * (k as f32 * 0.05 - 0.2)) as u8)).collect();
                    (hits.into_iter().filter_map(|e| ids.iter().position(|x| *x == e)).collect::<Vec<usize>>(), floors, clear, ok, blocked)
                })
                .expect("spatial");
            println!("{label} feet {feet}: footing_ok {} capsule by dy [{}] column floors {:?} clear_feet {:?}", r.3, r.4.join(" "), r.1, r.2);
            r.0
        };
        let mut probes = vec![(target, "arrival target")];
        if let Some(a) = at {
            probes.push((a, "probe"));
        }
        for (p, label) in probes {
            for i in describe(&mut app, p, label) {
                let (c, tf) = &solid[i];
                let a = c.aabb(tf.translation, tf.rotation);
                let mesh = src.iter().find(|(_, q)| q.distance(tf.translation) < 0.02).map_or("terrain/other", |(m, _)| m.as_str());
                println!("  overlaps #{i} {:?} at {} aabb {:?}..{:?} mesh {mesh}", c.shape().shape_type(), tf.translation, a.min, a.max);
            }
        }
    }

    /// rc153 bench, real data (ignored; `OPENHL_TEST_GROUND_SCRATCH` = a cache root whose dungeon tiers are exported,
    /// `OPENHL_TEST_GROUND_ONLY=<key,key,...>`): per world the build thread's phases and the main-thread cost of
    /// spawning its colliders with avian's insert vs the precomputed mass ([`spawn_collider`]), with the components
    /// compared collider by collider.
    #[test]
    #[ignore]
    fn arrival_wait_bench() {
        use bevy::time::TimeUpdateStrategy;
        let (Ok(scratch), Ok(only)) = (std::env::var("OPENHL_TEST_GROUND_SCRATCH").map(PathBuf::from), std::env::var("OPENHL_TEST_GROUND_ONLY")) else { return };
        let install = hlassets::locate::find_install().expect("HL install");
        let provider = Arc::new(hlassets::provider::Provider::for_install(&install).expect("provider"));
        for key in only.split(',') {
            let t = std::time::Instant::now();
            let rt = RtWorld::open_separate_world(provider.clone(), &install.build_id, &scratch, key).map(RtWorld::for_server).expect("world");
            let open = t.elapsed().as_secs_f32() * 1000.0;
            let t = std::time::Instant::now();
            let rep = rt.ensure_tier("dungeon", "detail").expect("tier");
            let tier = t.elapsed().as_secs_f32() * 1000.0;
            let dir = rt.tier_dir("dungeon", "detail");
            let t = std::time::Instant::now();
            let (cols, st) = shared::worldcol::build_tier_colliders(&dir, &mut MeshCache::default()).expect("colliders");
            let build = t.elapsed().as_secs_f32() * 1000.0;
            let solid = &cols[..st.first_blocker(cols.len())];
            let t = std::time::Instant::now();
            let starts = player_starts(&dir.join("level.json"));
            let arrival = arrival_for(solid, &starts, &interior_points(&dir.join("objects.json")), START_ARRIVAL.contains(&key));
            let arr = t.elapsed().as_secs_f32() * 1000.0;
            let t = std::time::Instant::now();
            let _ = usable_starts(solid, &starts);
            let quiet = t.elapsed().as_secs_f32() * 1000.0;
            let t = std::time::Instant::now();
            let mass = premass(&cols);
            let pm = t.elapsed().as_secs_f32() * 1000.0;
            let t = std::time::Instant::now();
            for (c, _) in &cols {
                std::hint::black_box(c.mass_properties(1.0));
            }
            let every = t.elapsed().as_secs_f32() * 1000.0;
            let spawn = |pre: bool| {
                let mut app = App::new();
                app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
                    .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)))
                    .configure_sets(FixedPostUpdate, avian3d::dynamics::rigid_body::mass_properties::MassPropertySystems::UpdateColliderMassProperties.run_if(move || !pre));
                app.init_asset::<Mesh>();
                app.finish();
                app.cleanup();
                app.update();
                let t = std::time::Instant::now();
                let ids: Vec<Entity> = cols.iter().zip(&mass).map(|((c, tf), m)| spawn_collider(app.world_mut(), key, c.clone(), *tf, layer_of(2), m.filter(|_| pre))).collect();
                let ms = t.elapsed().as_secs_f32() * 1000.0;
                let t = std::time::Instant::now();
                app.update();
                let step = t.elapsed().as_secs_f32() * 1000.0;
                app.update();
                let w = app.world();
                let comps: Vec<String> = ids
                    .iter()
                    .map(|&e| format!("{:?}", (w.get::<ColliderMassProperties>(e).unwrap(), w.get::<ColliderDensity>(e).unwrap().0, w.get::<Sensor>(e).is_some(), w.get::<Collider>(e).unwrap().scale())))
                    .collect();
                (ms, step, comps)
            };
            let (a_ms, a_step, a) = spawn(false);
            let (b_ms, b_step, b) = spawn(true);
            // Bit for bit, as text (a flat trimesh's inertia frame can be NaN, which never equals itself).
            let same = a.iter().zip(&b).filter(|(x, y)| x == y).count();
            if let Some((x, y)) = a.iter().zip(&b).find(|(x, y)| x != y) {
                println!("BENCH {key}: first difference: avian {x:?} / premass {y:?}");
            }
            println!(
                "BENCH {key}\tcolliders {}\tmeshes {}\topen {open:.0}\ttier {tier:.0}{}\tbuild {build:.0}\tarrival {arr:.0} ({arrival:?})\tstarts {quiet:.0}\tpremass {pm:.0}\tevery-mass {every:.0}\tspawn avian {a_ms:.0} (+step {a_step:.0})\tspawn premass {b_ms:.0} (+step {b_step:.0})\tsame {same}/{}",
                cols.len(),
                st.trimesh_meshes,
                if rep.cached { "" } else { " exported" },
                a.len()
            );
            assert_eq!(same, a.len(), "{key}: premass spawn differs from avian's");
        }
    }

    /// `dungeons.disabled` closes Azkaban's and Pensieve_Tomb_2's entrances by default (by world key or row name, any
    /// case) and leaves every other entrance open.
    #[test]
    fn disabled_entrances_refuse() {
        let m = |name: &str, key: &str| DungeonMarker { dungeon_name: name.into(), world_key: key.into(), is_exit: false, pos: Vec3::ZERO, yaw: 0.0 };
        assert!(entry_disabled(&m("Azkaban_Dungeon", "Azkaban_Dungeon")));
        assert!(entry_disabled(&m("Azkaban_Entrance", "azkaban_dungeon")));
        assert!(entry_disabled(&m("Pensieve_Tomb_2", "Pensieve_Tomb_2")));
        assert!(!entry_disabled(&m("Pensieve_Tomb_1", "Pensieve_Tomb_1")));
        assert!(!entry_disabled(&m("Cav_Dungeon_03", "Cav_Dungeon_03")));
        // RC63: the Room of Requirement ships later: `ror.enabled` (default false) seals its door.
        assert!(!shared::ror::enabled() && !crate::ror::decor_enabled() && !crate::ror::recipe_sources_enabled());
        assert!(entry_disabled(&m("Sanctuary", "Sanctuary")) && entry_disabled(&m("RoomOfRequirement", "sanctuary")));
        let mut w = World::new();
        let mut s = IntoSystem::into_system(receive_requests);
        s.initialize(&mut w);
    }
}
