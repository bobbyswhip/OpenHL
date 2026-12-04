//! Area streaming (docs/design/M2.6-areas.md §2): HL's own volume sets decide which
//! interiors are loaded, what is visible and when tile streaming pauses. Data: the runtime
//! world's index (`<rt>/index.json`, hlassets::worldindex). Without an index (the hlconv
//! cache) everything here is inactive and the distance streamer runs alone.
//!
//! - **Interest points** ([`AreaState::points`]): the local player, the camera (tiles
//!   only), and a lead point `player + velocity · t` (1.5 s walking, 3 s flying).
//! - **Volumes**: every set volume of the interior regions (castle rooms, Hogsmeade shops
//!   and dressing) with its padding (`max(set, volume AdditionalBoundsRadius)`, door
//!   preload volumes 3.3 m). Evaluated 10× per second against a coarse 32 m grid.
//! - **Wanted interiors**: a player or lead point inside a padded volume, or the camera (on a
//!   broom: also the player) inside a room's own shape + 3 m (v28 `camera_room_points`). Hysteresis: kept
//!   while within pad + 5 m, then for 2 s more. The last 3 interiors left stay loaded
//!   but hidden ([`WARM_INTERIORS`]).
//! - **Context** ([`AreaContext`]), from the unpadded volumes at the player: `Exterior`,
//!   `Interior` (an InsideLoaded volume), `DeepInterior` (`bPreventExteriorRendering`:
//!   exterior tiers are hidden — not unloaded; for wings and towns only those whose sets HL
//!   flags `bIsExterior` and doesn't exempt, `OPENHL_EXT_FLAGS=0` = all — unless an exterior-view volume
//!   (`bIsExterior` + exempt) also contains the player), `Flight` (on a broom: no padded / lead /
//!   door-preload interior loads, only the rooms the camera or player is in), `Loading` (before the initial set).
//!   `bPauseTileStreaming` freezes Overland tile decisions; `TileRenderingMaxLod` hides
//!   tile tiers above that LOD (−1: all).
//! - **Portal culling**: rooms linked by HL's acoustic portals (index `portals`) form a
//!   graph; inside, interiors more than two portals away are hidden. Rooms without
//!   portals are never culled.
//! - **Door gate** (HL's `Doors.*` values, docs/research/hl-streaming-method.md): doors
//!   within 50 m (`SlowPlayerInFrontOfDoorsFastTickDistance`) are checked every frame. The
//!   rooms behind a door the player approaches (facing it within 20 m, or within 8 m whatever
//!   the heading) are wanted and served first. A door whose far side isn't streamed in — tier
//!   spawned, colliders built, shown, first textures on the GPU (HL's
//!   `IsStreamingCompleteAtLocation` with texture/mesh checks) — stays shut: locally
//!   ([`HeldForStreaming`], respected by the objects module's auto-open) **and** against the
//!   server's replicated open ([`AreaState::door_pending`], `net::doors` defers it: the server
//!   opens doors for whoever is near, on any client's behalf), the loader gets HL's priority
//!   extra time, the player is eased down (never snapped): jog speed within 3.75 m while facing
//!   it, walk speed within 2.5 m, and stopped within 1.3 m ([`AreaState::block_move`], applied
//!   to the move input so the server agrees — the leaf's own collider is client-only). The door
//!   opens (its normal animation) the moment the room is complete. A door with an exterior side
//!   (HL's `FrontIsExterior`, else the volume test) that is open or being approached is a view
//!   out: the deep-interior exterior cull lifts while it is.
//! - **Visibility** (UE level visibility): hiding / showing a tier's entities is
//!   time-sliced and diffed per tier ([`VIS_BUDGET_MS`]), shows (nearest first) before hides.
//! - **Far foliage**: `farfoliage` regions (one per tile) are wanted within HL's `FarFoliage.MaxDrawRadius` for the quality (1–3.25 km) while
//!   their tile is not in detail (HL's `ETileState::Near` rule).
//! - **Level of detail** (docs/research/hl-lod-system.md): shells (`AvaShellVolumeSet`) swap
//!   whole: outside their trigger + pad only the shell is drawn and the regions whose volumes
//!   it disables unload once it is; inside, the shell hides when every covered region has a
//!   tier on screen. Castle wings are in detail while an interest point is inside a volume of
//!   their own sets + the set's padding (100 m), else their LOD1 proxy. `OPENHL_HL_LOD=0` = old rule.
//!
//! `OPENHL_AREAS=0` disables all of it (A/B).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

use bevy::prelude::*;
use hlassets::worldindex::{Volume, WorldIndex};

use super::stream::WorldStream;
use super::tier::{TierIndex, TierKey, TierKind, TierMember, Tiers};
use crate::camera::LocalPlayer;

/// Interiors kept loaded (hidden) after the player leaves them.
pub const WARM_INTERIORS: usize = 3;

/// Perf-2: a warm interior is dropped once the player is this far (cm) from its bounds.
/// `OPENHL_WARM_INTERIOR_FAR_M=<m>` (default 250; `0` = never, the old count-only LRU).
fn warm_interior_far_cm() -> Option<f64> {
    static V: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let m = std::env::var("OPENHL_WARM_INTERIOR_FAR_M").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(250.0);
        (m > 0.0).then_some(m * 100.0)
    })
}
/// rc173 (owner: "a lot of the interior is not rendering, i can see through some floors"): a room
/// streams once the player (or the lead point) is this close (cm) to one of its volumes, on top of
/// HL's own padding (0 for nearly every castle room). HL loads a room from its pak in a frame or two;
/// a tier here takes 2-8 s, so with HL's padding alone the player walked into rooms (and looked down
/// stairwells onto floors) that did not exist yet. `OPENHL_INTERIOR_PRELOAD_M=<m>` (default 15;
/// `0` = HL's padding only, as before).
fn interior_preload_cm() -> f64 {
    static V: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INTERIOR_PRELOAD_M").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(INTERIOR_PRELOAD_M).max(0.0) * 100.0)
}
const INTERIOR_PRELOAD_M: f64 = 15.0;
const EVAL_HZ: f32 = 10.0;
const HYST_EXTRA_CM: f64 = 500.0;
const HYST_S: f32 = 2.0;
// HL's door cvars (UE4Editor-Phoenix.dll defaults; windows scalability turns
// `Doors.SlowPlayerInFrontOfDoors` on at every quality level).
/// `Doors.SlowPlayerInFrontOfDoorsFastTickDistance` (5000 cm): doors closer than this are checked every frame.
const DOOR_TICK_M: f32 = 50.0;
/// `Doors.SlowPlayerInFrontOfDoorsDistance` (375 cm) / `...Speed` (450 cm/s): jog cap.
const SLOW_DIST_M: f32 = 3.75;
const SLOW_SPEED: f32 = 4.5;
/// `Doors.SlowPlayerInFrontOfDoorsDistanceWalk` (250 cm) / `...SpeedWalk` (240 cm/s): walk cap.
const SLOW_WALK_DIST_M: f32 = 2.5;
const SLOW_WALK_SPEED: f32 = 2.4;
/// `Doors.SlowPlayerInFrontOfDoorsAngle` (0.87): facing the door within ~30°.
const SLOW_ANGLE_DOT: f32 = 0.87;
/// A door's far-side rooms are prefetched and prioritised from this far (m) while facing it
/// (a jog covers it in ~4.5 s, about what a cold interior tier takes to spawn and collide), and
/// from [`DOOR_PREFETCH_NEAR_M`] whatever the heading.
const DOOR_PREFETCH_M: f32 = 20.0;
const DOOR_PREFETCH_NEAR_M: f32 = 8.0;
/// Doors this close (m) are checked for an unstreamed far side every frame, so a server-opened
/// door (the server's reach is 3.8 m) is already known to be pending when its open arrives.
const DOOR_PENDING_M: f32 = 25.0;
/// Every door within this (m) — doors are drawn at any distance (`objects::view_range`), the rooms
/// behind far doors are never streamed in, so those doors must stay shut — has its
/// far side judged (RC24: the gate only covered doors within [`DOOR_PENDING_M`], so a door opened by
/// an NPC or another player further away swung open onto an unloaded room). Doors beyond
/// [`DOOR_PENDING_M`] are re-judged every [`DOOR_FAR_RECHECK_S`].
const DOOR_VIEW_M: f32 = 300.0;
const DOOR_FAR_RECHECK_S: f32 = 0.25;
/// An open door is shut again only once its far side has been undrawn this long (s): a room's
/// visibility or texture pass flickering for a frame or two must not slam doors (seen live: two
/// Great Hall airlock doors shut and re-opened 0.2 s later).
const DOOR_SHUT_AGAIN_S: f32 = 0.6;
/// The open-doors log line (`areas: doors near the player ...`): every this many seconds, counting
/// doors within [`DOOR_COUNT_M`].
const DOOR_LOG_S: f32 = 10.0;
const DOOR_COUNT_M: f32 = 30.0;
/// Facing a held door this close (m): the move input is zeroed — the door is shut and blocks.
const DOOR_BLOCK_M: f32 = 1.3;
/// ...and within this straight-line distance (m) of it: a door on another storey (RC31: a door
/// ~3.5 m above or below in the Ravenclaw tower stopped the player) never blocks.
const DOOR_BLOCK_D3_M: f32 = 2.5;
/// A block lasting longer than this (s) is a streaming fault, not a gate: released with a warning
/// (until the player stops pressing into that door), so nobody is ever trapped in front of one.
const DOOR_BLOCK_MAX_S: f32 = 3.0;
/// A door near the player whose far side has been pending this long (s) stops being held for
/// streaming: it opens and closes normally (the rooms behind it keep streaming, wanted first). HL's
/// gate waits for a load that always finishes; here a far side can stay "not ready" for good (RC31:
/// 33-38 doors pending for minutes in the Gryffindor / faculty towers), and a door must never stay
/// shut on the player because of it.
const DOOR_HOLD_MAX_S: f32 = 10.0;
/// RC35 door hold v2 ([`door_hold_v2`]): a far side whose tier is still loading is waited on this
/// long (s) per phase (RC34: a cold `hwi_clocktower_int` load took 40.7 s and its door gave up
/// 1.7 s before the room settled). Settling (colliders / show / textures) and hidden far sides
/// keep [`DOOR_HOLD_MAX_S`]; a far side not even requested yet restarts the phase timer.
const DOOR_HOLD_LOADING_MAX_S: f32 = 45.0;
/// v2 safety net: whatever the phases, a door is never held longer than this (s) in all.
const DOOR_HOLD_ABS_MAX_S: f32 = 60.0;
/// RC84 (owner: "make sure doors never lock people in"): a door the player stands at (within the
/// gate's check range) stays shut for its far side at most this long (s); then it opens anyway and
/// the rooms behind it keep streaming in (they were requested the moment the player came within
/// [`DOOR_PREFETCH_NEAR_M`]). Padlocked doors are the server's and stay shut. `OPENHL_DOOR_AT_DOOR_S`
/// (seconds, `0` = the RC35 phase caps only).
const DOOR_AT_DOOR_MAX_S: f32 = 2.0;

fn door_at_door_max_s() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_DOOR_AT_DOOR_S").ok().and_then(|v| v.trim().parse::<f32>().ok()) {
        Some(s) if s <= 0.0 => None,
        Some(s) => Some(s),
        None => Some(DOOR_AT_DOOR_MAX_S),
    })
}
/// Speed-cap easing (m/s²): how fast the cap closes in / lets go (no snap to walk).
const CAP_EASE_IN: f32 = 6.0;
const CAP_EASE_OUT: f32 = 3.0;
/// Visibility toggles: main-thread time and entity count per frame (UE's
/// `s.UnregisterComponentsTimeLimit` / granularity idea: level visibility changes are
/// incremental, never a whole-world sweep in one frame).
pub const VIS_BUDGET_MS: f32 = 3.0;
/// Measured: each toggle costs the render world ~6 µs (visible-set / bin changes in every
/// view): 20k in one frame is a ~120 ms frame, but slicing much finer smears the cost over
/// seconds of half-shown world (worse overall), so the exterior swap takes a few frames.
const VIS_MAX_PER_FRAME: usize = 20_000;
/// Leaving a deep interior, the exit door waits only for exterior tiers this close (m) to
/// be shown again (they are shown nearest first; the far ones follow within seconds).
const EXTERIOR_GATE_M: f32 = 60.0;
/// Deep-interior exterior hiding waits this long (s) so a doorway flicker doesn't churn.
const HIDE_EXTERIOR_DELAY_S: f32 = 1.0;
/// HL `r.CullInteriorExterior.OpenDoorLingerTime` (0.5 s): a closed door still counts as open
/// for the interior/exterior cull this long (docs/research/hl-castle-streaming.md step 7).
const OPEN_DOOR_LINGER_S: f32 = 0.5;
const GRID_CM: f64 = 3200.0;
const PORTAL_DEPTH: usize = 2;
/// Rooms this close (cm) are never portal-culled.
const PORTAL_GUARD_CM: f64 = 3000.0;
/// Features / towns keep a LOD proxy only this close (m).
const FAR_PROXY_M: f32 = 2000.0;
/// Castle wing `_EXT` sets' `AdditionalBoundsRadius` (10000 cm), for wings without volume data.
const WING_DEFAULT_PAD_CM: f64 = 10000.0;

/// Whether the deep-interior cull may hide the exterior (after [`HIDE_EXTERIOR_DELAY_S`]).
/// Never on a broom (render-138 ROOF, RC28 "Black Lake void"): a flight over the castle roofs
/// crossed `hwi_centraltower_int`'s InsideLoaded volume (PreventExterior), the context went
/// DeepInterior and 674 exterior tiers, the landscape and the lake among them, were hidden for
/// ~10 s while the camera looked out over them: beige void, floating buildings. HL dismounts
/// brooms before any interior, so a flying player is outside by definition.
fn may_hide_exterior(deep: bool, ext_view: bool, door_open_out: bool, flying: bool) -> bool {
    deep && !ext_view && !door_open_out && !flying
}

/// What the unpadded volumes at a point say ([`AreaIndex::classify`]).
#[derive(Clone, Debug, Default, PartialEq)]
struct PointContext {
    /// Interior regions whose room volumes hold the point.
    inside: Vec<String>,
    inside_loaded: bool,
    /// A room volume wants `bPreventExteriorRendering`.
    deep: bool,
    /// A room volume wants `bPauseTileStreaming`.
    pause: bool,
    /// The room volumes' `TileRenderingMaxLod` (lowest).
    room_lod: Option<i64>,
    /// Inside HL exterior-view volume(s) (`bIsExterior` + exempt): their own
    /// `TileRenderingMaxLod` (lowest; `None` = not set, tiles render).
    view: Option<Option<i64>>,
    /// The rooms come from the gap rule ([`ROOM_GAP_CM`]).
    gap: bool,
}

/// Inputs of [`tile_rules`].
#[derive(Clone, Copy, Debug, Default)]
struct TileInputs {
    deep: bool,
    flying: bool,
    view: Option<Option<i64>>,
    door_open_out: bool,
    pause: bool,
    room_lod: Option<i64>,
}

/// `OPENHL_VIEW_TILES=0`: HL's exterior-view volumes and open exterior doors lift only the
/// exterior-level hide, not the room's tile cap and tile pause (the rc94 rule: no landscape or
/// water on the castle bridges).
fn view_tiles() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VIEW_TILES").map_or(true, |v| v.trim() != "0"))
}

/// Overland tile pause and render cap at the player: `(pause_tiles, tile_max_lod)`.
///
/// rc95 (owner, rc94: "the world was severely unloaded" on the bridge out of the castle): HL's room
/// volumes reach out over the castle's bridges, courtyards and balconies (`SlytherinDungeon_INT_STREAM_6`
/// lies along the stone bridge), and their sets want `bPreventExteriorRendering`, `bPauseTileStreaming`
/// and `TileRenderingMaxLod -1` (no tile drawn: no landscape, no lake). HL's exterior-view volumes
/// (`bIsExterior` + exempt, 65 of the 71 view spots sit in such rooms) mark those spots as outside:
/// a view volume's own `TileRenderingMaxLod` replaces the room's (the three view volumes that must
/// still hide tiles, inside the Great Hall and the clock tower, carry `-1` themselves; the other 213
/// set nothing), and tiles stream there. An open door with an exterior side is a view out too
/// (`r.CullInteriorExterior.OpenDoorLingerTime`): no cap while it is.
fn tile_rules(t: TileInputs, on: bool) -> (bool, Option<i64>) {
    if t.flying {
        return (false, None);
    }
    let room_cap = if t.deep { t.room_lod } else { None };
    if !on {
        return (t.pause, room_cap);
    }
    // A view volume that sets no cap (or one that draws tiles) is the outdoors: tiles stream.
    let outside = t.view.is_some_and(|own| own.is_none_or(|l| l >= 0));
    let pause = t.pause && !outside;
    let cap = if t.door_open_out {
        None
    } else if let Some(own) = t.view {
        if t.deep { own } else { None }
    } else {
        room_cap
    };
    (pause, cap)
}

/// Region kinds whose loading the volume sets control.
pub fn is_interior_kind(kind: &str) -> bool {
    matches!(kind, "interior" | "town_interior")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AreaContext {
    #[default]
    Loading,
    Exterior,
    Interior,
    DeepInterior,
    Flight,
}

#[derive(Clone, Debug)]
struct Vol {
    region: usize,
    v: Volume,
    pad_cm: f64,
    lo: [f64; 3],
    hi: [f64; 3],
    inside_loaded: bool,
    prevent_exterior: bool,
    pause_tiles: bool,
    exterior_view: bool,
    /// `bForcedState` (AvaAssetStreamingVolumeComponent): HL forces a state through it; it
    /// loads its set but doesn't decide the player's context (the Grand Staircase has 26).
    forced: bool,
    tile_max_lod: Option<i64>,
}

impl Vol {
    /// An InsideLoaded room volume: it decides the player's context (keep-alive envelopes
    /// `P___*`, door preload boxes and forced volumes load rooms but don't make you "inside").
    fn is_room(&self) -> bool {
        self.inside_loaded && self.pad_cm == 0.0 && !self.forced && !self.exterior_view
    }
}

/// UE-space AABB (cm): (min, max).
type UeAabb = ([f64; 3], [f64; 3]);

/// RC31 "Exterior, inside []" in the Ravenclaw dormitories: HL's room volumes leave gaps the
/// player can stand in (the dorms' top floor sits 0.7-2.5 m above the dome of
/// `SVS_P3_RavenclawTower_INT2`'s capsule; similar gaps in the greenhouses, the North Hall
/// basement, the clock tower airlocks). Outside every room volume, the player still counts as
/// inside an interior when that interior is the place they stand in (the server's region rule,
/// [`AreaIndex::place_at`]) and one of its room volumes is within this distance (cm).
const ROOM_GAP_CM: f64 = 300.0;

/// An `AvaShellVolumeSet` (docs/research/hl-lod-system.md): inside its trigger volumes
/// (+ `AdditionalBoundsRadius`) the shell level goes away and the streaming volumes that
/// intersect its intersection volume are enabled; outside, those volumes are disabled and
/// the shell stands in for everything they stream.
#[derive(Clone, Debug)]
struct Shell {
    key: String,
    trig: Vec<Volume>,
    pad_cm: f64,
    /// Intersection volume AABB (UE cm).
    intersect: ([f64; 3], [f64; 3]),
}

/// One volume of an exterior wing's own sets (castle `_EXT` / `_TECH` sets): the wing is in
/// detail while an interest point is inside it, padded by the set's `AdditionalBoundsRadius`.
#[derive(Clone, Debug)]
struct ExtVol {
    region: String,
    v: Volume,
    pad_cm: f64,
    lo: [f64; 3],
    hi: [f64; 3],
    /// The shell that disables this volume while the player is outside it.
    shell: Option<usize>,
}

/// The index data the area logic needs (loaded once per world).
#[derive(Default)]
struct AreaIndex {
    shells: Vec<Shell>,
    ext_vols: Vec<ExtVol>,
    /// Castle wings with volume data → their volumes (indices into `ext_vols`).
    wing_vols: HashMap<String, Vec<usize>>,
    /// Castle wings without volume data: UE AABB + the shell covering it.
    wing_bounds: HashMap<String, (UeAabb, Option<usize>)>,
    /// Regions every volume of which a shell disables (shell index), and each shell's
    /// member regions (any volume disabled by it): the shell hides once they are ready.
    covered_by: HashMap<String, usize>,
    shell_members: Vec<Vec<String>>,
    dir: PathBuf,
    origin: [f64; 3],
    regions: Vec<String>,
    /// Region key → UE AABB (cm), for the portal-culling distance guard.
    bounds: HashMap<String, ([f64; 3], [f64; 3])>,
    /// Per region (index as `regions`): its UE AABB when it is a place you stand in (not a
    /// backdrop: `global` / `shell`), and whether it is an interior ([`AreaIndex::place_at`]).
    places: Vec<Option<UeAabb>>,
    interior: Vec<bool>,
    /// Interior region → its InsideLoaded room volumes (unpadded, not forced; indices into `vols`).
    room_vols: HashMap<usize, Vec<usize>>,
    vols: Vec<Vol>,
    grid: HashMap<(i64, i64), Vec<usize>>,
    /// Volumes too large for the grid (tested every time).
    big: Vec<usize>,
    /// Portal adjacency between region keys (and `exterior`).
    graph: HashMap<String, HashSet<String>>,
    /// Far-foliage region → its tile region.
    ff_tile: HashMap<String, String>,
    /// Castle wings / towns HL's deep-interior cull hides ([`culled_by_deep_interior`]).
    ext_culled: HashSet<String>,
}

/// Whether HL's `bPreventExteriorRendering` hides a castle wing / town region: only levels of
/// sets flagged `bIsExterior` and not `bExemptFromInteriorExteriorCulling` are exterior to
/// it. Wing sets without `bIsExterior` (`SVS_P3_GrandStaircaseTower_EXT`, `_GrandStaircase_EXT`,
/// `_Library_EXT`, `_FacultyTower_EXT`, `_RavenclawTower_EXT`, …) stream geometry seen from
/// inside — the Headmaster's office floors, balcony and stairs, the staircase windows — and
/// stay drawn. A region merging several sets is hidden only if every one of them is exterior.
/// A region without set data keeps the old rule (hidden).
fn culled_by_deep_interior(sets: &[hlassets::worldindex::StreamingSet]) -> bool {
    sets.iter().all(|s| flag_bool(&s.flags, "bIsExterior").unwrap_or(false) && !flag_bool(&s.flags, "bExemptFromInteriorExteriorCulling").unwrap_or(false))
}

/// What the area logic decided (read by the streamer and the visibility pass).
#[derive(Resource, Default)]
pub struct AreaState {
    pub active: bool,
    pub context: AreaContext,
    /// Interior regions to load (includes the warm ones).
    pub wanted: HashSet<String>,
    /// Interior regions whose unpadded volumes contain the player.
    pub inside: Vec<String>,
    /// Interior regions loaded but hidden (warm LRU, portal-culled).
    pub hidden_interiors: HashSet<String>,
    pub hide_exterior: bool,
    pub pause_tiles: bool,
    pub tile_max_lod: Option<i64>,
    /// A stricter tile cap is pending since (applied after [`HIDE_EXTERIOR_DELAY_S`]).
    tile_cap_since: Option<Instant>,
    /// Far-foliage region → tile region key.
    pub ff_tile: HashMap<String, String>,
    /// A door is holding the player back (its room isn't streamed in yet): the loader
    /// gets HL's priority extra time.
    pub gate_active: bool,
    /// Speed cap (m/s) the door slowdown wants for the player, if any.
    pub speed_cap: Option<f32>,
    /// The player faces a held door within [`DOOR_BLOCK_M`]: no movement this frame.
    pub block_move: bool,
    /// The local player's raw move intent (world space, recorded by `slow_player` *before* the
    /// door slowdown scales or zeroes the input). `door_gate` judges the heading from it: judging
    /// it from the gated input latched the block on for good (RC31 movement freeze: the zeroed
    /// input read as "no heading", which counted as facing the door).
    pub move_intent: Vec3,
    /// The block's on / off / safety-release state ([`BlockLatch`]).
    block_latch: BlockLatch,
    /// The player's context comes from the room-volume gap rule ([`ROOM_GAP_CM`]).
    in_gap: bool,
    /// Door entities (within [`DOOR_PENDING_M`]) whose far side this client hasn't streamed in:
    /// they stay shut here whatever the server's replicated state says (`net::doors`).
    pub door_pending: HashSet<Entity>,
    /// Open doors whose far side is no longer drawn here with nobody local in the doorway: shut
    /// them (`net::doors`); they re-open once the far side is back. An area behind a door is never
    /// visible through it unless it is drawn.
    pub door_close: HashSet<Entity>,
    /// Rooms behind the doors the player is approaching: wanted and served first.
    pub door_rooms: HashSet<String>,
    /// Shell regions whose trigger volume holds an interest point (their levels inside stream).
    pub shell_inside: HashSet<String>,
    /// Shell regions currently drawn (ready, shown): regions they cover may unload.
    pub shell_shown: HashSet<String>,
    /// rc175-lod: since when every interest point has been beyond a shell's exit distance ([`shell_exit_hold_s`]).
    shell_out_since: HashMap<String, Instant>,
    /// Castle wings with an interest point inside a padded, enabled volume of their own sets.
    pub wing_near: HashSet<String>,
    wing_since: HashMap<String, Instant>,
    /// Tier ids whose show/hide is still being applied (time-sliced).
    pub vis_pending: HashSet<u32>,
    /// Incoming tiers kept hidden until complete while their region's other tier is still
    /// drawn (UE's LOD package swap: the new level shows, then the old one goes; never both
    /// half-drawn at once, never a hole).
    pub swap_hidden: HashSet<u32>,
    /// An exterior tier is still being shown (leaving a deep interior).
    pub exterior_vis_pending: bool,
    /// The local player is on a broom (render-139): never deep inside, whatever volume the flight
    /// path crosses (exposure and the exterior cull read it).
    pub flying: bool,
    /// Bumped whenever the wanted/inside/door sets change (the streamer re-evaluates).
    pub generation: u64,
    pub points: Vec<Vec3>,
    /// `player + velocity · t`: loads along the way you're heading are served next.
    pub lead: Option<Vec3>,
    index: Option<AreaIndex>,
    near_since: HashMap<String, Instant>,
    warm: VecDeque<String>,
    last_eval: Option<Instant>,
    prev_player: Option<(Vec3, Instant)>,
    velocity: Vec3,
    deep_since: Option<Instant>,
    /// Last time a door with an exterior side was open (or being approached) near the player:
    /// HL's interior/exterior cull treats an open door as a view out, so the exterior stays
    /// shown in a deep interior while it is (+ [`OPEN_DOOR_LINGER_S`]).
    pub exterior_door_at: Option<Instant>,
}

/// On a door the streamer keeps shut until the room behind it is ready.
#[derive(Component)]
pub struct HeldForStreaming;

/// Level-visibility state: which tiers should be hidden, what was applied, and the
/// time-sliced work left.
#[derive(Resource, Default)]
struct VisState {
    /// Tier ids that should be hidden.
    want: HashSet<u32>,
    /// Entities this pass hid → the visibility they had before.
    prev: HashMap<Entity, Visibility>,
    /// Tiers whose entities may not match `want` yet (shows first, nearest first).
    dirty: Vec<u32>,
    /// The tier being applied: (tier, snapshot of its entities, cursor).
    job: Option<(u32, Vec<Entity>, usize)>,
}

pub(crate) fn build(app: &mut App) {
    app.init_resource::<AreaState>()
        .init_resource::<VisState>()
        .add_observer(vis_on_added)
        .add_observer(vis_on_removed)
        .add_systems(Update, apply_visibility.after(super::tier::TierSystems).before(super::lodpark::unpark_shown));
    app.add_systems(Update, door_gate.before(crate::objects::ObjectSystems::Behave));
    app.add_systems(RunFixedMainLoop, slow_player.in_set(RunFixedMainLoopSystems::BeforeFixedMainLoop));
}

/// A tier entity spawned while its tier is hidden starts hidden.
fn vis_on_added(add: On<Add, TierMember>, mut vs: ResMut<VisState>, mut q: Query<(&TierMember, &mut Visibility)>) {
    if vs.want.is_empty() {
        return;
    }
    if let Ok((m, mut v)) = q.get_mut(add.entity)
        && vs.want.contains(&m.0.0)
    {
        vs.prev.insert(add.entity, *v);
        *v = Visibility::Hidden;
    }
}

fn vis_on_removed(rm: On<Remove, TierMember>, mut vs: ResMut<VisState>) {
    if !vs.prev.is_empty() {
        vs.prev.remove(&rm.entity);
    }
}

fn flag_bool(f: &std::collections::BTreeMap<String, serde_json::Value>, k: &str) -> Option<bool> {
    f.get(k).and_then(serde_json::Value::as_bool)
}

fn load_index(dir: &std::path::Path, origin: [f64; 3]) -> Option<AreaIndex> {
    let file = dir.parent()?.join("index.json");
    let ix: WorldIndex = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
    let mut a = AreaIndex { dir: dir.to_path_buf(), origin, ..Default::default() };
    for r in &ix.regions {
        if r.kind == "farfoliage"
            && let Some(t) = r.hl.get("tile").and_then(|v| v.as_str())
        {
            a.ff_tile.insert(r.key.clone(), t.to_owned());
        }
        if let Some(b) = r.bounds_ue {
            a.bounds.insert(r.key.clone(), b);
        }
        let interior = is_interior_kind(&r.kind);
        if r.kind == "shell"
            && let Some(iv) = r.hl.get("intersect").and_then(|v| serde_json::from_value::<Volume>(v.clone()).ok())
        {
            let trig: Vec<Volume> = r.streaming.iter().flat_map(|s| s.volumes.iter().cloned()).collect();
            let pad_cm = r.streaming.iter().filter_map(|s| s.flags.get("AdditionalBoundsRadius").and_then(|v| v.as_f64())).fold(0.0, f64::max);
            if !trig.is_empty() {
                a.shells.push(Shell { key: r.key.clone(), trig, pad_cm, intersect: iv.aabb(0.0) });
            }
        }
        if r.kind == "castle_wing" || r.kind == "town" {
            if culled_by_deep_interior(&r.streaming) {
                a.ext_culled.insert(r.key.clone());
            }
            for s in &r.streaming {
                let set_pad = s.flags.get("AdditionalBoundsRadius").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let ignore = flag_bool(&s.flags, "bIgnoreShellVolumes").unwrap_or(false);
                for v in &s.volumes {
                    let vpad = v.flags.get("AdditionalBoundsRadius").and_then(|x| x.as_f64()).unwrap_or(0.0);
                    let pad_cm = set_pad.max(vpad);
                    let (lo, hi) = v.aabb(pad_cm);
                    // `shell` is resolved below, once every shell is known (usize::MAX = ignores shells).
                    a.ext_vols.push(ExtVol { region: r.key.clone(), v: v.clone(), pad_cm, lo, hi, shell: ignore.then_some(usize::MAX) });
                }
            }
            if r.kind == "castle_wing" && r.streaming.iter().all(|s| s.volumes.is_empty()) && let Some(b) = r.bounds_ue {
                a.wing_bounds.insert(r.key.clone(), (b, None));
            }
        }
        // Exterior sets only contribute exterior-view volumes (windows, arches).
        let ri = a.regions.len();
        a.regions.push(r.key.clone());
        a.places.push(r.bounds_ue.filter(|_| !matches!(r.kind.as_str(), "global" | "shell")));
        a.interior.push(interior);
        for s in &r.streaming {
            let set_pad = s.flags.get("AdditionalBoundsRadius").and_then(|v| v.as_f64()).unwrap_or(0.0);
            for v in &s.volumes {
                let f = |k: &str| flag_bool(&v.flags, k).or_else(|| flag_bool(&s.flags, k)).unwrap_or(false);
                let exterior_view = flag_bool(&v.flags, "bIsExterior").unwrap_or(false) && f("bExemptFromInteriorExteriorCulling");
                if !interior && !exterior_view {
                    continue;
                }
                let door = flag_bool(&v.flags, "bIsDoorPreloadVolume").unwrap_or(false);
                let vpad = v.flags.get("AdditionalBoundsRadius").and_then(|x| x.as_f64()).unwrap_or(if door { 333.0 } else { 0.0 });
                let load_id = v.flags.get("VolumeLoadIdentifier").or_else(|| s.flags.get("VolumeLoadIdentifier")).and_then(|x| x.as_str()).unwrap_or("");
                let pad_cm = if interior { set_pad.max(vpad) } else { 0.0 };
                let (lo, hi) = vol_aabb(v, pad_cm);
                a.vols.push(Vol {
                    region: ri,
                    v: v.clone(),
                    pad_cm,
                    lo,
                    hi,
                    inside_loaded: interior && load_id.contains("InsideLoaded"),
                    prevent_exterior: interior && f("bPreventExteriorRendering"),
                    pause_tiles: interior && f("bPauseTileStreaming"),
                    exterior_view,
                    forced: flag_bool(&v.flags, "bForcedState").unwrap_or(false),
                    tile_max_lod: v.flags.get("TileRenderingMaxLod").or_else(|| s.flags.get("TileRenderingMaxLod")).and_then(|x| x.as_i64()),
                });
            }
        }
    }
    // Shells: which exterior volumes each one disables (HL: volumes intersecting the shell's
    // intersection volume, unless their set has `bIgnoreShellVolumes`).
    let overlaps = |a: &([f64; 3], [f64; 3]), b: &([f64; 3], [f64; 3])| (0..3).all(|k| a.0[k] <= b.1[k] && b.0[k] <= a.1[k]);
    let shell_of = |b: &([f64; 3], [f64; 3])| a.shells.iter().position(|s| overlaps(&s.intersect, b));
    let resolved: Vec<Option<usize>> = a.ext_vols.iter().map(|e| if e.shell == Some(usize::MAX) { None } else { shell_of(&e.v.aabb(0.0)) }).collect();
    for (e, s) in a.ext_vols.iter_mut().zip(resolved) {
        e.shell = s;
    }
    let wb: Vec<(String, Option<usize>)> = a.wing_bounds.iter().map(|(k, (b, _))| (k.clone(), shell_of(b))).collect();
    for (k, s) in wb {
        if let Some(e) = a.wing_bounds.get_mut(&k) {
            e.1 = s;
        }
    }
    a.shell_members = vec![vec![]; a.shells.len()];
    let mut by_region: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, e) in a.ext_vols.iter().enumerate() {
        by_region.entry(e.region.clone()).or_default().push(i);
    }
    for (k, vols) in &by_region {
        let shells: HashSet<Option<usize>> = vols.iter().map(|&i| a.ext_vols[i].shell).collect();
        for s in shells.iter().flatten() {
            a.shell_members[*s].push(k.clone());
        }
        if shells.len() == 1
            && let Some(Some(s)) = shells.iter().next()
        {
            a.covered_by.insert(k.clone(), *s);
        }
    }
    for (k, (_, s)) in &a.wing_bounds {
        if let Some(s) = s {
            a.shell_members[*s].push(k.clone());
            a.covered_by.insert(k.clone(), *s);
        }
    }
    a.wing_vols = by_region.into_iter().filter(|(k, _)| ix.regions.iter().any(|r| &r.key == k && r.kind == "castle_wing")).collect();
    for (s, m) in a.shells.iter().zip(&a.shell_members) {
        info!("areas: shell {} (trigger pad {:.0} m) covers {} regions ({} entirely)", s.key, s.pad_cm / 100.0, m.len(), a.covered_by.values().filter(|x| a.shells[**x].key == s.key).count());
    }
    for (i, v) in a.vols.iter().enumerate() {
        if v.is_room() {
            a.room_vols.entry(v.region).or_default().push(i);
        }
        let (x0, y0) = ((v.lo[0] / GRID_CM).floor() as i64, (v.lo[1] / GRID_CM).floor() as i64);
        let (x1, y1) = ((v.hi[0] / GRID_CM).floor() as i64, (v.hi[1] / GRID_CM).floor() as i64);
        if (x1 - x0) * (y1 - y0) > 4096 {
            a.big.push(i);
            continue;
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                a.grid.entry((x, y)).or_default().push(i);
            }
        }
    }
    for p in ix.portals.iter().filter(|p| p.kind == "ak_portal") {
        for f in &p.front {
            for b in &p.back {
                if f != b {
                    a.graph.entry(f.clone()).or_default().insert(b.clone());
                    a.graph.entry(b.clone()).or_default().insert(f.clone());
                }
            }
        }
    }
    info!(
        "areas: {} volumes over {} regions, {} grid cells, portal graph {} nodes, {} far-foliage regions, {} wings/towns exterior to deep interiors",
        a.vols.len(),
        a.regions.len(),
        a.grid.len(),
        a.graph.len(),
        a.ff_tile.len(),
        a.ext_culled.len()
    );
    Some(a)
}

/// Conservative UE AABB of a padded volume.
fn vol_aabb(v: &Volume, pad: f64) -> ([f64; 3], [f64; 3]) {
    let r = match v.shape.as_str() {
        "box" => (v.size[0].powi(2) + v.size[1].powi(2) + v.size[2].powi(2)).sqrt(),
        "sphere" => v.size[0],
        "capsule" => v.size[0].max(v.size[1]),
        _ => {
            let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
            for p in &v.points {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k] - pad);
                    hi[k] = hi[k].max(p[k] + pad);
                }
            }
            return (lo, hi);
        }
    } + pad;
    let c = v.center;
    ([c[0] - r, c[1] - r, c[2] - r], [c[0] + r, c[1] + r, c[2] + r])
}

impl AreaIndex {
    fn ue(&self, p: Vec3) -> [f64; 3] {
        [p.x as f64 * 100.0 + self.origin[0], p.z as f64 * 100.0 + self.origin[1], p.y as f64 * 100.0 + self.origin[2]]
    }
    /// Volumes whose (padded by `extra` on top of their own pad, or unpadded) shape contains `p`.
    fn containing(&self, p: [f64; 3], padded: bool, extra: f64) -> Vec<usize> {
        // Every grid cell within `extra` of `p` (a volume `extra` away may sit in the next cell).
        let cell = |x: f64| (x / GRID_CM).floor() as i64;
        let (x0, x1, y0, y1) = (cell(p[0] - extra), cell(p[0] + extra), cell(p[1] - extra), cell(p[1] + extra));
        let mut out: Vec<usize> = (x0..=x1)
            .flat_map(|x| (y0..=y1).map(move |y| (x, y)))
            .flat_map(|c| self.grid.get(&c).into_iter().flatten())
            .chain(&self.big)
            .copied()
            .filter(|&i| {
                let v = &self.vols[i];
                let pad = if padded { v.pad_cm + extra } else { 0.0 };
                (0..3).all(|k| p[k] >= v.lo[k] - extra && p[k] <= v.hi[k] + extra) && v.v.contains(p, pad)
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The region the player stands in by the server's rule (`shared::worldcol::WorldIndex::cell_at`,
    /// what the server logs as `region a -> b`): the smallest place (non-backdrop) whose bounds
    /// contain `p`.
    fn place_at(&self, p: [f64; 3]) -> Option<usize> {
        let vol = |b: &UeAabb| (0..3).map(|k| (b.1[k] - b.0[k]).max(1.0)).product::<f64>();
        self.places
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.as_ref().map(|b| (i, b)))
            .filter(|(_, b)| (0..3).all(|k| p[k] >= b.0[k] && p[k] <= b.1[k]))
            .min_by(|a, b| vol(a.1).total_cmp(&vol(b.1)))
            .map(|(i, _)| i)
    }

    /// Room volumes standing in for a gap ([`ROOM_GAP_CM`]): when no room volume contains `p`, those
    /// of the interior `p` is placed in that come within the gap distance. Empty when the place is
    /// not an interior (outdoors next to a castle wall the place is the wing / courtyard).
    fn gap_rooms(&self, p: [f64; 3]) -> Vec<usize> {
        let Some(place) = self.place_at(p).filter(|&i| self.interior.get(i).copied().unwrap_or(false)) else { return vec![] };
        self.room_vols.get(&place).into_iter().flatten().copied().filter(|&i| self.vols[i].v.contains(p, ROOM_GAP_CM)).collect()
    }

    /// The player's context at `p` (UE cm) from the unpadded volumes there.
    fn classify(&self, p: [f64; 3], flying: bool) -> PointContext {
        let mut c = PointContext::default();
        let mut rooms = vec![];
        for i in self.containing(p, false, 0.0) {
            let v = &self.vols[i];
            if v.exterior_view {
                let own = c.view.flatten();
                c.view = Some(match (own, v.tile_max_lod) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                });
            }
            // Context comes from the InsideLoaded room volumes only; keep-alive envelopes
            // (`P___*`) and door preload boxes load rooms but don't make you "inside".
            if v.is_room() {
                rooms.push(i);
            }
        }
        // A gap between HL's room volumes inside an interior is not the outdoors ([`ROOM_GAP_CM`]).
        // Not on a broom: a flight over the roofs stays a flight (render-138 ROOF).
        if rooms.is_empty() && !flying {
            rooms = self.gap_rooms(p);
            c.gap = !rooms.is_empty();
        }
        for i in rooms {
            let v = &self.vols[i];
            let key = &self.regions[v.region];
            if !c.inside.contains(key) {
                c.inside.push(key.clone());
            }
            c.inside_loaded = true;
            c.deep |= v.prevent_exterior;
            c.pause |= v.pause_tiles;
            if let Some(l) = v.tile_max_lod {
                c.room_lod = Some(c.room_lod.map_or(l, |m: i64| m.min(l)));
            }
        }
        c
    }

    /// Volumes whose own shape (not HL's streaming padding) contains `p` within `margin` cm:
    /// the rooms a camera is in or about to pass into ([`camera_room_points`]).
    fn enclosing(&self, p: [f64; 3], margin: f64) -> Vec<usize> {
        let cell = ((p[0] / GRID_CM).floor() as i64, (p[1] / GRID_CM).floor() as i64);
        self.grid.get(&cell).into_iter().flatten().chain(&self.big).copied()
            .filter(|&i| {
                let v = &self.vols[i];
                !v.exterior_view && v.v.contains(p, margin)
            })
            .collect()
    }
}

/// Runs between the focus update and the streamer's tier choice (see `stream::build`).
pub(crate) fn update(
    stream: Option<Res<WorldStream>>,
    mut st: ResMut<AreaState>,
    players: Query<(&GlobalTransform, Option<&shared::flight::Flight>), With<LocalPlayer>>,
    cams: Query<(&GlobalTransform, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    over: Res<super::stream::StreamOverride>,
    ready: Option<Res<crate::loadscreen::Readiness>>,
) {
    let Some(ws) = stream else { return };
    if std::env::var("OPENHL_AREAS").is_ok_and(|v| v == "0") {
        st.active = false;
        return;
    }
    if st.index.as_ref().is_none_or(|a| a.dir != ws.dir) {
        let origin = ws.world.origin_ue_cm.as_deref().filter(|o| o.len() == 3).map_or([354430.0, -443246.0, -83000.0], |o| [o[0] as f64, o[1] as f64, o[2] as f64]);
        let ix = load_index(&ws.dir, origin);
        st.active = ix.is_some();
        st.ff_tile = ix.as_ref().map(|a| a.ff_tile.clone()).unwrap_or_default();
        st.index = ix;
        st.warm.clear();
        st.near_since.clear();
        st.shell_inside.clear();
        st.shell_shown.clear();
        st.shell_out_since.clear();
        st.wing_near.clear();
        st.wing_since.clear();
    }
    if !st.active {
        return;
    }
    let now = Instant::now();
    if st.last_eval.is_some_and(|t| t.elapsed().as_secs_f32() < 1.0 / EVAL_HZ) {
        return;
    }
    st.last_eval = Some(now);
    // Interest points.
    let player = players.iter().next();
    // The world camera (it has the depth prepass), not the HUD minimap's (v27 decals finding).
    let cam = cams.iter().max_by_key(|c| c.1).map(|c| c.0.translation());
    let flying = player.and_then(|p| p.1).is_some_and(|f| f.mode == shared::flight::MoveMode::Broom);
    // A transition streams its destination's rooms as if the player stood there already
    // (docs/design/transitions.md); its camera is there too once the screen is covered.
    let ppos = over.focus.or(player.map(|p| p.0.translation())).or(cam);
    // rc185-load: no heading while nobody can move (see [`lead_held`]).
    let held = lead_held(ready.as_deref().map(|r| r.held || !r.playable()));
    if let (Some(p), Some((q, t))) = (ppos, st.prev_player) {
        let dt = t.elapsed().as_secs_f32().max(1e-3);
        let v = (p - q) / dt;
        // A teleport (spawn, `--at`, fast travel) is not a heading: no lead point from it.
        st.velocity = if v.length() > 150.0 || held { Vec3::ZERO } else { st.velocity.lerp(v, 0.5) };
    }
    st.prev_player = ppos.map(|p| (p, now));
    // WP-FL1: the flight lead is clamped to LEAD_MAX_FLIGHT_M (a turbo broom would otherwise put
    // it 100+ m out and swing it wide in turns); Overland tiles stream from it too (stream.rs).
    let lead = ppos.map(|p| p + if flying { (st.velocity * 3.0).clamp_length_max(LEAD_MAX_FLIGHT_M) } else { st.velocity * 1.5 });
    st.points = [ppos, lead, cam].into_iter().flatten().collect();
    st.lead = lead;
    let st = &mut *st;
    let Some(ix) = st.index.as_ref() else { return };
    // Context from the unpadded volumes at the player.
    let PointContext { inside, inside_loaded, deep, pause, room_lod, view, gap } = ppos.map(|p| ix.classify(ix.ue(p), flying)).unwrap_or_default();
    let ext_view = view.is_some();
    if gap != st.in_gap {
        st.in_gap = gap;
        if let Some(p) = ppos {
            info!("areas: player at ({:.1}, {:.1}, {:.1}) {} ({:?})", p.x, p.y, p.z, if gap { "in a gap between room volumes: inside its place's rooms" } else { "out of the room-volume gap" }, inside);
        }
    }
    st.context = if !ws.initial_ready {
        AreaContext::Loading
    } else if flying && inside.is_empty() {
        AreaContext::Flight
    } else if deep {
        AreaContext::DeepInterior
    } else if inside_loaded || !inside.is_empty() {
        AreaContext::Interior
    } else {
        AreaContext::Exterior
    };
    // Hide the exterior only once the player has stayed deep inside a moment (a doorway
    // flicker must not churn half a million entities); show it again at once.
    let door_open_out = door_exterior() && st.exterior_door_at.is_some_and(|t| t.elapsed().as_secs_f32() < OPEN_DOOR_LINGER_S);
    st.flying = flying;
    if may_hide_exterior(deep, ext_view, door_open_out, flying) {
        let since = *st.deep_since.get_or_insert(now);
        st.hide_exterior = since.elapsed().as_secs_f32() >= HIDE_EXTERIOR_DELAY_S;
    } else {
        st.deep_since = None;
        st.hide_exterior = false;
    }
    // Nor pause / cap the overland tiles under a broom (render-139: see `may_hide_exterior`), nor in
    // an HL view volume or at an open exterior door (rc95 bridges: see `tile_rules`).
    let (pause_tiles, cap) = tile_rules(TileInputs { deep, flying, view, door_open_out, pause, room_lod }, view_tiles());
    st.pause_tiles = pause_tiles;
    // A cap that hides more waits like the exterior hide (a doorway flicker must not churn every
    // tile tier); one that shows more applies at once.
    let hides_more = view_tiles() && cap.is_some() && cap != st.tile_max_lod;
    if !hides_more || st.tile_cap_since.get_or_insert(now).elapsed().as_secs_f32() >= HIDE_EXTERIOR_DELAY_S {
        st.tile_cap_since = None;
        st.tile_max_lod = cap;
    }
    // Shells + castle wing tiers (docs/research/hl-lod-system.md). Interest points: the player
    // (or camera) and the lead point.
    let lod_pts: Vec<[f64; 3]> = [ppos, lead].into_iter().flatten().map(|p| ix.ue(p)).collect();
    let mut shell_inside: HashSet<String> = HashSet::new();
    for s in &ix.shells {
        // Enter at the padded trigger; leave only beyond it + 5 % (HL: `ExitDistScale`), and (rc175-lod) only
        // once out for `shell_exit_hold_s`.
        let was = st.shell_inside.contains(&s.key);
        let extra = if was { s.pad_cm * 0.05 } else { 0.0 };
        let in_now = lod_pts.iter().any(|p| s.trig.iter().any(|v| v.contains(*p, s.pad_cm + extra)));
        let out_for = if in_now || !was {
            st.shell_out_since.remove(&s.key);
            None
        } else {
            Some(st.shell_out_since.entry(s.key.clone()).or_insert(now).elapsed().as_secs_f32())
        };
        if shell_still_inside(in_now, was, out_for, shell_exit_hold_s()) {
            shell_inside.insert(s.key.clone());
        } else {
            st.shell_out_since.remove(&s.key);
        }
    }
    let enabled = |shell: Option<usize>| shell.is_none_or(|i| shell_inside.contains(&ix.shells[i].key));
    // HL's distance scales on the padding: `LevelStreaming.DistScaleWhenUsingMount` (0.6) while
    // flying, `DistScaleWhenInteriorsLoaded` (0.8) inside, `DistScale` (1.0) otherwise.
    // Far-field flicker (RC53 owner flight): a broom crossing a castle room volume flipped the context
    // Flight -> Interior -> Flight, and the padding scale 0.6 -> 0.8 -> 0.6 with it, so wings swapped
    // detail <-> proxy every few seconds. The mount wins while flying ([`flight_scale_sticky`]).
    let scale = match st.context {
        _ if flying && flight_scale_sticky() => 0.6,
        AreaContext::Flight => 0.6,
        AreaContext::Interior | AreaContext::DeepInterior => 0.8,
        _ => 1.0,
    };
    let mut wing_near: HashSet<String> = HashSet::new();
    let mut wing_keep: HashSet<String> = HashSet::new();
    for e in ix.ext_vols.iter().filter(|e| enabled(e.shell) && ix.wing_vols.contains_key(&e.region)) {
        for p in &lod_pts {
            let keep = HYST_EXTRA_CM * 2.0;
            if !(0..3).all(|k| p[k] >= e.lo[k] - keep && p[k] <= e.hi[k] + keep) {
                continue;
            }
            if e.v.contains(*p, e.pad_cm * scale) {
                wing_near.insert(e.region.clone());
            }
            if e.v.contains(*p, e.pad_cm * scale + keep) {
                wing_keep.insert(e.region.clone());
            }
        }
    }
    for (k, (b, shell)) in &ix.wing_bounds {
        if !enabled(*shell) {
            continue;
        }
        let d = |p: &[f64; 3], pad: f64| (0..3).all(|i| p[i] >= b.0[i] - pad && p[i] <= b.1[i] + pad);
        if lod_pts.iter().any(|p| d(p, WING_DEFAULT_PAD_CM * scale)) {
            wing_near.insert(k.clone());
        }
        if lod_pts.iter().any(|p| d(p, WING_DEFAULT_PAD_CM * scale + HYST_EXTRA_CM * 2.0)) {
            wing_keep.insert(k.clone());
        }
    }
    for k in &wing_near {
        st.wing_since.insert(k.clone(), now);
    }
    let prev_near: Vec<String> = st.wing_near.iter().cloned().collect();
    for k in prev_near {
        // Kept while within the padding + 10 m, and for 2 s after leaving that.
        let recent = st.wing_since.get(&k).is_some_and(|t| t.elapsed().as_secs_f32() < HYST_S);
        if wing_keep.contains(&k) || recent {
            if wing_keep.contains(&k) {
                st.wing_since.insert(k.clone(), now);
            }
            wing_near.insert(k);
        }
    }
    if shell_inside != st.shell_inside || wing_near != st.wing_near {
        info!("areas: shells inside {:?}, wings in detail range {}", shell_inside, wing_near.len());
        st.generation += 1;
    }
    st.shell_inside = shell_inside;
    st.wing_near = wing_near;
    // Wanted interiors: player + lead (not while flying outside), with hysteresis.
    let mut near: HashSet<String> = HashSet::new();
    let mut keep: HashSet<String> = HashSet::new();
    let pts: Vec<Vec3> = if st.context == AreaContext::Flight { vec![] } else { [ppos, lead].into_iter().flatten().collect() };
    let preload_cm = interior_preload_cm();
    for p in &pts {
        let u = ix.ue(*p);
        for i in ix.containing(u, true, preload_cm) {
            let v = &ix.vols[i];
            if !v.exterior_view {
                near.insert(ix.regions[v.region].clone());
            }
        }
        for i in ix.containing(u, true, preload_cm + HYST_EXTRA_CM) {
            let v = &ix.vols[i];
            if !v.exterior_view {
                keep.insert(ix.regions[v.region].clone());
            }
        }
    }
    // rc185-load: `OPENHL_AREAS_WHY=1` (diagnostic): which source asked for each newly wanted room.
    let why_on = areas_why();
    let mut why: HashMap<String, &'static str> = HashMap::new();
    if why_on {
        for k in &near {
            why.insert(k.clone(), "player/lead volumes");
        }
    }
    // v28: the rooms the camera is in (on a broom, also the player's): see `camera_room_points`.
    for p in camera_room_points(st.context, cam.filter(|_| over.focus.is_none()), ppos) {
        let u = ix.ue(p);
        for i in ix.enclosing(u, CAMERA_ROOM_MARGIN_CM) {
            near.insert(ix.regions[ix.vols[i].region].clone());
        }
        for i in ix.enclosing(u, CAMERA_ROOM_MARGIN_CM + HYST_EXTRA_CM) {
            keep.insert(ix.regions[ix.vols[i].region].clone());
        }
    }
    if why_on {
        for k in &near {
            why.entry(k.clone()).or_insert("camera room");
        }
        for k in &inside {
            why.entry(k.clone()).or_insert("inside");
        }
    }
    near.extend(inside.iter().cloned());
    // The rooms behind a door the player is approaching (door_gate): HL's door preload. v2: on
    // a broom too (door_gate then only names doors within DOOR_PREFETCH_NEAR_M): RC34's Flight
    // context right after a teleport never asked for a door's room, and the door timed out.
    if st.context != AreaContext::Flight || door_hold_v2() {
        near.extend(st.door_rooms.iter().cloned());
        if why_on {
            for k in &st.door_rooms {
                why.entry(k.clone()).or_insert("door");
            }
        }
    }
    if why_on {
        let added: Vec<String> = near.iter().filter(|k| !st.wanted.contains(*k)).map(|k| format!("{k} ({})", why.get(k).copied().unwrap_or("?"))).collect();
        if !added.is_empty() {
            info!(
                "areas why: {:?} at {:?} (camera {:?}, lead {:?}): newly wanted {}",
                st.context,
                ppos.map(|p| (p * 10.0).round() / 10.0),
                cam.map(|p| (p * 10.0).round() / 10.0),
                lead.map(|p| (p * 10.0).round() / 10.0),
                added.join(", ")
            );
        }
    }
    for k in &near {
        st.near_since.insert(k.clone(), now);
    }
    let prev: Vec<String> = st.wanted.iter().filter(|k| !st.warm.contains(k)).cloned().collect();
    let mut wanted: HashSet<String> = near.clone();
    for k in prev {
        let recent = st.near_since.get(&k).is_some_and(|t| t.elapsed().as_secs_f32() < HYST_S);
        if keep.contains(&k) || recent {
            wanted.insert(k);
        } else {
            // Left: keep it warm (loaded, hidden).
            st.warm.retain(|w| w != &k);
            st.warm.push_front(k);
        }
    }
    st.warm.retain(|w| !wanted.contains(w));
    st.warm.truncate(WARM_INTERIORS);
    // Perf-2 (asset retention): a warm interior the player is far from goes (its tier unloads and
    // its meshes / materials / textures are released). Kept warm it held thousands of hidden
    // assets for the rest of the session after one castle round trip. Coming back streams it
    // again behind the door gate / transit curtain, as on the first visit.
    if let (Some(p), Some(far_cm)) = (ppos, warm_interior_far_cm()) {
        let u = ix.ue(p);
        st.warm.retain(|k| {
            ix.bounds.get(k).is_none_or(|(lo, hi)| (0..3).map(|i| (lo[i] - u[i]).max(u[i] - hi[i]).max(0.0).powi(2)).sum::<f64>().sqrt() <= far_cm)
        });
    }
    // Portal culling: interiors more than PORTAL_DEPTH portals from where the player is.
    let mut hidden: HashSet<String> = st.warm.iter().cloned().collect();
    if st.context != AreaContext::Loading {
        let start: Vec<String> = if inside.is_empty() { vec!["exterior".to_owned()] } else { inside.clone() };
        let mut seen: HashSet<String> = start.iter().cloned().collect();
        let mut frontier = start;
        for _ in 0..PORTAL_DEPTH {
            let mut next = vec![];
            for n in &frontier {
                for m in ix.graph.get(n).into_iter().flatten() {
                    if seen.insert(m.clone()) {
                        next.push(m.clone());
                    }
                }
            }
            frontier = next;
        }
        // Never cull a room within PORTAL_GUARD_CM of the player (open halls like the Grand
        // Staircase have no portals between their levels).
        let far = |k: &str| match (ppos, ix.bounds.get(k)) {
            (Some(p), Some((lo, hi))) => {
                let u = ix.ue(p);
                (0..3).map(|i| (lo[i] - u[i]).max(u[i] - hi[i]).max(0.0).powi(2)).sum::<f64>().sqrt() > PORTAL_GUARD_CM
            }
            _ => false,
        };
        for k in &wanted {
            if ix.graph.contains_key(k) && !seen.contains(k) && far(k) {
                hidden.insert(k.clone());
            }
        }
    }
    // v2: a room asked for by a door is never hidden (portal cull / warm LRU): the door would wait
    // on it for good (RC34: hwi_slytherinspiral_int settled but warm-hidden, its door gave up).
    if door_hold_v2() {
        hidden.retain(|k| !st.door_rooms.contains(k));
    }
    wanted.extend(st.warm.iter().cloned());
    if wanted != st.wanted || inside != st.inside {
        info!("areas: {:?}, inside {:?}, wanted {} ({} warm), hidden {}", st.context, inside, wanted.len(), st.warm.len(), hidden.len());
        st.generation += 1;
    }
    st.wanted = wanted;
    st.inside = inside;
    st.hidden_interiors = hidden;
}

/// The streamer's per-region decision for area-controlled regions: `Some(want)` overrides
/// the distance rule. `tile_detail` = overland tiles currently wanted in detail.
pub(crate) fn want_for(st: &AreaState, key: &str, kind: &str, dist: f32, radius: f32, current: Option<TierKind>, tile_detail: &HashSet<String>) -> Option<Option<TierKind>> {
    if !st.active {
        return None;
    }
    if is_interior_kind(kind) {
        return Some(st.wanted.contains(key).then_some(TierKind::Detail));
    }
    if hl_lod()
        && let Some(ix) = st.index.as_ref()
    {
        // Shells stay resident (a few hundred instances); visibility swaps them (apply_visibility).
        if kind == "shell" {
            return Some(Some(TierKind::Detail));
        }
        // Covered by a shell the player is outside of: its volumes are disabled, the shell
        // stands in. The region's tiers go once the shell is drawn (never a hole).
        let covered = ix.covered_by.get(key).map(|&s| &ix.shells[s].key).filter(|s| !st.shell_inside.contains(*s));
        if let Some(s) = covered {
            return Some(if st.shell_shown.contains(s) { None } else { current });
        }
        // Castle wings (HL: the wing's `_EXT` set): detail while an interest point is inside
        // one of its volumes + `AdditionalBoundsRadius` (100 m), else its `LevelLodToStream0`
        // proxy (out to `LevelLODDistances[0]`, 5 km: everywhere inside the shell volume).
        if kind == "castle_wing" && (ix.wing_vols.contains_key(key) || ix.wing_bounds.contains_key(key)) {
            return Some(Some(if st.wing_near.contains(key) { TierKind::Detail } else { TierKind::Proxy }));
        }
    }
    if kind == "overland_tile" && st.pause_tiles {
        return Some(paused_tile_want(current, view_tiles()));
    }
    // Overland features / interiors and Hogsmeade: detail within their (World Composition /
    // set padding) distance, their LOD proxy only within FAR_PROXY_M — not world-wide.
    if matches!(kind, "feature" | "overland_interior" | "town") {
        let hyst = if current == Some(TierKind::Detail) { (radius * 0.05).max(10.0) } else { 0.0 };
        return Some(if dist <= radius + hyst {
            Some(TierKind::Detail)
        } else if dist <= far_proxy_m(current) {
            Some(TierKind::Proxy)
        } else {
            None
        });
    }
    if kind == "farfoliage" {
        let tile_near = st.ff_tile.get(key).is_some_and(|t| tile_detail.contains(t));
        return Some((dist <= radius && !tile_near).then_some(TierKind::Detail));
    }
    None
}

/// rc175-lod: [`FAR_PROXY_M`] with an exit band. A feature / town already drawn (detail or proxy) keeps its
/// proxy out to 5 % beyond it: at exactly 2 km (Feldcroft from the castle) the camera's sub-metre movement
/// flipped it proxy <-> none every few seconds in the owner's rc174 session. `OPENHL_FAR_PROXY_BAND=0` = old.
fn far_proxy_m(current: Option<TierKind>) -> f32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var("OPENHL_FAR_PROXY_BAND").map_or(true, |v| v != "0"));
    if on && current.is_some() { FAR_PROXY_M * 1.05 } else { FAR_PROXY_M }
}

/// Whether a shell (castle / Hogsmeade HLOD) stands in for `key` now: the player is outside that shell,
/// so the region's own tiers go once the shell is drawn (`want_for`). The streamer's exit hold never
/// delays that swap (the shell and the region would both be drawn meanwhile).
pub(crate) fn shell_stands_in(st: &AreaState, key: &str) -> bool {
    st.active
        && hl_lod()
        && st.index.as_ref().is_some_and(|ix| ix.covered_by.get(key).is_some_and(|&s| !st.shell_inside.contains(&ix.shells[s].key)))
}

/// rc175-lod: a shell the player was inside counts as inside until every interest point has been beyond its
/// exit distance (pad + 5 %) for this long. The flight lead point (up to 150 m ahead) swings across
/// Hogsmeade's 500 m trigger in a turn; each exit swapped Hogsmeade's 56 regions for its HLOD shell and the
/// next entry swapped them back (4 swaps in the owner's rc174 session). `OPENHL_SHELL_EXIT_HOLD_S=<s>`
/// (default 5; `0` = leave at once, the old rule).
fn shell_exit_hold_s() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SHELL_EXIT_HOLD_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(5.0).max(0.0))
}

/// The shell exit hold (pure): inside now, or inside before and out for less than `hold` s.
fn shell_still_inside(in_now: bool, was_inside: bool, out_for_s: Option<f32>, hold: f32) -> bool {
    in_now || (was_inside && out_for_s.is_some_and(|t| t < hold))
}

/// A paused Overland tile keeps its tier (HL: `bPauseTileStreaming` stops tile loads and unloads),
/// but one that has none yet takes its LOD proxy (rc95; `OPENHL_VIEW_TILES=0` = stays empty). HL's
/// hard load puts the tiles round a spawn or fast-travel point in before any room pauses them;
/// here a jump into a paused room (curtain, `/tp`) left them empty for the whole stay, so the first
/// view out (a window, a bridge, an open door) opened onto no landscape. The stream pass keeps only
/// the proxies within World Composition's LOD2 reach, the outdoor rule.
fn paused_tile_want(current: Option<TierKind>, on: bool) -> Option<TierKind> {
    if on { current.or(Some(TierKind::Proxy)) } else { current }
}

/// How close (cm) the camera may come to a room volume's walls before the room streams (HL's door
/// preload boxes pad 300-333 cm): the room is there before the camera passes a window or wall.
const CAMERA_ROOM_MARGIN_CM: f64 = 300.0;

/// v28 (trailer QA #1/#2, owner: "you're in the building but it does not render interiors"): the
/// points whose *enclosing* room volumes (their own shape + [`CAMERA_ROOM_MARGIN_CM`], not HL's
/// streaming padding) stream an interior. HL keys interiors to the player only and turns interior
/// streaming off on a mount (`Mounts.AllowInteriorStreaming` 0), which is safe there because no
/// mount can enter the castle; OpenHL's brooms can, and a chase or cinematic camera can sit in a
/// room the player is not in. So: the camera always, and on a broom the player as well (walking,
/// the player's padded volumes already count, `update`). `OPENHL_CAMERA_ROOMS=0` = old rule.
fn camera_room_points(context: AreaContext, cam: Option<Vec3>, player: Option<Vec3>) -> Vec<Vec3> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_CAMERA_ROOMS").map_or(true, |v| v != "0")) {
        return vec![];
    }
    match context {
        AreaContext::Loading => vec![],
        AreaContext::Flight => [cam, player].into_iter().flatten().collect(),
        _ => cam.into_iter().collect(),
    }
}

/// rc185-load: while the launcher's menus or a loading screen hold the player (`not_playable`), the
/// body only moves by being placed: no velocity, so the lead point stays on the body. The owner's
/// indoor logout spots (rc184 session: the Great Hall Floo flame) and the I1on run: the placement
/// after PLAY read as a ~15 m/s heading, the lead point landed 24 m away in the next rooms
/// (`hwi_quadsouthhall_int`, `hwi_sealeddoor_int`, the Deathday dungeon, the Grand Staircase
/// airlock), and the loading screen's near-tiers gate waited for rooms nobody looked at.
/// `OPENHL_AREAS_LEAD_HOLD=0`: the lead point follows the estimate everywhere (rc184).
fn lead_held(not_playable: Option<bool>) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_AREAS_LEAD_HOLD").is_ok_and(|v| v.trim() == "0")) && not_playable == Some(true)
}

/// rc185-load diagnostic: `OPENHL_AREAS_WHY=1` logs, whenever rooms join the wanted set, the source
/// that asked for each (player / lead volumes, camera room, inside, door) with the interest points.
fn areas_why() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_AREAS_WHY").is_ok_and(|v| v.trim() == "1"))
}

/// Farthest a flying lead point sits ahead of the player (docs/research/flight-rendering.md WP-FL1).
const LEAD_MAX_FLIGHT_M: f32 = 150.0;

/// HL's `FarFoliage.MaxDrawRadius` by view-distance quality (retail `DefaultScalability.ini`:
/// 1000 m Low, 1750 Medium, 2500 High, 3250 Epic). The world index stores Epic's
/// (`hlassets::worldindex::FAR_FOLIAGE_RADIUS_M`); the streamer applies this instead.
pub(crate) fn far_foliage_radius_m(q: crate::render::Quality) -> f32 {
    match q {
        crate::render::Quality::VeryLow => 600.0,
        crate::render::Quality::Low => 1000.0,
        crate::render::Quality::Medium => 1750.0,
        crate::render::Quality::High => 2500.0,
        crate::render::Quality::Ultra => 3250.0,
    }
}

/// HL's level-of-detail tiers (shell swap, wing volumes; docs/research/hl-lod-system.md).
/// `OPENHL_HL_LOD=0`: the old rule (shell always drawn, wings in detail within 600–800 m).
fn hl_lod() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HL_LOD").map_or(true, |v| v != "0"))
}

/// Keep a region's incoming tier hidden until complete (`OPENHL_SWAP_HIDE=0`: draw it while
/// it spawns, over the outgoing tier).
fn swap_hide() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| hl_lod() && std::env::var("OPENHL_SWAP_HIDE").map_or(true, |v| v != "0"))
}

/// `OPENHL_TILE_SWAP_HIDE=1`: an Overland tile's incoming detail stays hidden until complete
/// (old rule); default: drawn as it spawns over its proxy (WP-FL2).
fn tile_show_spawning() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_TILE_SWAP_HIDE").map_or(true, |v| v != "1"))
}

/// HL's deep-interior exterior culling (`bPreventExteriorRendering`, `TileRenderingMaxLod`);
/// `OPENHL_CULL_EXTERIOR=0` turns it off (A/B). In HL it is a level-visibility flag; here
/// it toggles ~500k entities, which costs the render world ~6 µs each, so the toggles are
/// sliced ([`vis_per_frame`]).
fn cull_exterior() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CULL_EXTERIOR").map_or(true, |v| v != "0"))
}

/// `OPENHL_EXT_FLAGS=0`: the deep-interior cull hides every castle wing and town (old rule,
/// A/B) instead of only HL's exterior-flagged sets.
fn hl_ext_flags() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_EXT_FLAGS").map_or(true, |v| v != "0"))
}

/// `OPENHL_DOOR_EXTERIOR=0`: doors play no part in the deep-interior exterior hide (old rule).
fn door_exterior() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DOOR_EXTERIOR").map_or(true, |v| v != "0"))
}

/// `OPENHL_DOOR_HOLD_V2=0`: the RC34 door hold (flat [`DOOR_HOLD_MAX_S`] from the first sighting,
/// no door prefetch on a broom, door rooms may be portal-culled / kept warm-hidden).
fn door_hold_v2() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DOOR_HOLD_V2").map_or(true, |v| v != "0"))
}

/// HL's `LevelStreaming.DistScaleWhenUsingMount` applies while the player is on a broom, whatever
/// room volume the flight path crosses (the wing padding here, the streamer's mount scale in
/// `stream.rs`). `OPENHL_FLIGHT_SCALE_STICKY=0` = the RC53 rule (follows the area context, so it
/// flipped 0.6 <-> 0.8 / 1.0 over the castle roofs: detail <-> proxy flapping, far-field flicker).
pub fn flight_scale_sticky() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_SCALE_STICKY").map_or(true, |v| v != "0"))
}

/// `OPENHL_DOOR_SLOW_LOCK=0`: jump and dodge stay available while a door slows the player.
fn door_slow_lock() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DOOR_SLOW_LOCK").map_or(true, |v| v != "0"))
}

/// Visibility toggles per frame ([`VIS_MAX_PER_FRAME`], `OPENHL_VIS_PER_FRAME` for A/B).
fn vis_per_frame() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VIS_PER_FRAME").ok().and_then(|v| v.parse().ok()).unwrap_or(VIS_MAX_PER_FRAME))
}

/// Hides (never unloads) the tiers the area state says are out of view — time-sliced
/// like UE level visibility: per frame at most [`VIS_BUDGET_MS`] / [`VIS_MAX_PER_FRAME`]
/// entities change, only the tiers whose wanted state changed are visited (through
/// [`TierIndex`], never a scan over every tier member), shows go first (nearest tier
/// first) because they gate doors, and the previous visibility is kept in a side map (no
/// component inserts: an archetype move per entity would cost more than the hide).
fn apply_visibility(
    mut st: ResMut<AreaState>,
    stream: Option<Res<WorldStream>>,
    mut tiers: ResMut<Tiers>,
    index: Res<TierIndex>,
    mut vs: ResMut<VisState>,
    // `Allow<Disabled>`: parked LOD parts (`lodpark`) must still take the tier's visibility.
    mut vis: Query<&mut Visibility, (With<TierMember>, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>)>,
) {
    let Some(ws) = stream else { return };
    let t0 = Instant::now();
    let mut hide: HashSet<u32> = HashSet::new();
    let mut dist: HashMap<u32, f32> = HashMap::new();
    let mut exterior_ids: HashSet<u32> = HashSet::new();
    let mut shell_ids: Vec<(String, u32)> = vec![];
    let mut swap_hidden: HashSet<u32> = HashSet::new();
    if st.active {
        // A shell hides once the player is inside it and every region it covers has a tier on
        // screen (either one: the old tier stays until the new one is ready), so there is never
        // a hole and never shell + detail at once (docs/research/hl-lod-system.md).
        let mut shell_hide: HashSet<&str> = HashSet::new();
        if hl_lod()
            && let Some(ix) = st.index.as_ref()
        {
            let by_key: HashMap<&str, &super::stream::RegionState> = ws.regions.iter().map(|r| (r.key.as_str(), r)).collect();
            for (s, members) in ix.shells.iter().zip(&ix.shell_members) {
                if !st.shell_inside.contains(&s.key) {
                    continue;
                }
                // Once hidden it stays hidden until the player leaves (HL unloads it on entry).
                let hidden_now = tiers.get(&TierKey { region: s.key.clone(), tier: TierKind::Detail }).is_some_and(|t| vs.want.contains(&t.id.0));
                // Only regions the shell stands in for (they have a LOD proxy) gate it; detail-only
                // dressing (`Cluster_*`) streams in on its own.
                let waiting = !hidden_now && members.iter().any(|m| {
                    let Some(r) = by_key.get(m.as_str()) else { return false };
                    r.want.is_some()
                        && r.proxy.is_some()
                        && ![TierKind::Detail, TierKind::Proxy].into_iter().any(|k| {
                            // rc176: a held or just-started tier is not on screen yet (`world::fade`).
                            tiers.get(&TierKey { region: r.key.clone(), tier: k }).is_some_and(|t| t.is_complete() && t.fade_shown(tiers.fade_now) && !vs.dirty.contains(&t.id.0) && vs.job.as_ref().is_none_or(|j| j.0 != t.id.0))
                        })
                });
                if !waiting {
                    shell_hide.insert(s.key.as_str());
                }
            }
        }
        // The active tiers by borrowed (region, kind): this pass looks every region (~2k) up each
        // frame, and a `TierKey` per lookup was a String allocation each.
        let by_region: HashMap<(&str, TierKind), &super::tier::Tier> = tiers.iter().map(|t| ((t.key.region.as_str(), t.key.tier), t)).collect();
        for r in &ws.regions {
            // Only regions with an active tier have anything to show or hide.
            let tiers_here = [TierKind::Detail, TierKind::Proxy].map(|k| by_region.get(&(r.key.as_str(), k)).copied());
            if tiers_here.iter().all(Option::is_none) {
                continue;
            }
            let exterior = match r.kind.as_str() {
                "shell" | "feature" | "overland_tile" | "farfoliage" => true,
                // HL hides only exterior-flagged, non-exempt sets' levels (`culled_by_deep_interior`).
                "castle_wing" | "town" => !hl_ext_flags() || st.index.as_ref().is_none_or(|ix| ix.ext_culled.contains(&r.key)),
                _ => false,
            };
            for (k, t) in [TierKind::Detail, TierKind::Proxy].into_iter().zip(tiers_here) {
                let Some(t) = t else { continue };
                dist.insert(t.id.0, r.dist);
                if exterior {
                    exterior_ids.insert(t.id.0);
                }
                if r.kind == "shell" {
                    shell_ids.push((r.key.clone(), t.id.0));
                    if shell_hide.contains(r.key.as_str()) {
                        hide.insert(t.id.0);
                    }
                }
                // The incoming tier of a region swapping tiers stays hidden until complete.
                let other = if k == TierKind::Detail { TierKind::Proxy } else { TierKind::Detail };
                // WP-FL2: an Overland tile's detail shows while it spawns, its LOD1 proxy kept drawn
                // underneath until the detail is complete (HL's `LevelStreaming.DitherOutBias` 0.9:
                // the cheap level stays until the full one is nearly in). Wings and towns keep the
                // hide (their proxies overlap the detail visibly; HL dithers those, WP-I).
                let show_spawning = k == TierKind::Detail && r.kind == "overland_tile" && tile_show_spawning();
                if swap_hide()
                    && !show_spawning
                    && !r.always
                    && r.want == Some(k)
                    && !t.is_complete()
                    && tiers.get(&TierKey { region: r.key.clone(), tier: other }).is_some_and(|o| o.is_ready())
                {
                    hide.insert(t.id.0);
                    swap_hidden.insert(t.id.0);
                }
                // Atomic same-key reload (tier.rs `atomic_reload`: an Overland proxy LOD1 <-> LOD2): the
                // old level is still drawn, so the new one stays hidden until complete.
                if super::tier::atomic_reload() && !t.is_complete() && tiers.replacing(&TierKey { region: r.key.clone(), tier: k }) {
                    hide.insert(t.id.0);
                    swap_hidden.insert(t.id.0);
                }
                // TileRenderingMaxLod: −1 no tiles, 1 only their LOD1 proxies.
                let tile_lod_hidden = cull_exterior() && r.kind == "overland_tile" && st.tile_max_lod.is_some_and(|m| m < 0 || (m >= 1 && k == TierKind::Detail));
                if (exterior && st.hide_exterior && cull_exterior()) || tile_lod_hidden || st.hidden_interiors.contains(&r.key) {
                    hide.insert(t.id.0);
                }
            }
        }
    }
    let vs = &mut *vs;
    if hide != vs.want {
        let changed: Vec<u32> = hide.symmetric_difference(&vs.want).copied().collect();
        info!("areas: {} tier(s) hidden ({} changing)", hide.len(), changed.len());
        super::flightstats::bump(&super::flightstats::TIER_VIS, changed.len() as u64);
        for id in changed {
            if !vs.dirty.contains(&id) {
                vs.dirty.push(id);
            }
        }
        vs.want = hide;
        // Shows first (they gate doors and the view out), nearest first; then hides.
        let (want, d) = (&vs.want, &dist);
        vs.dirty.sort_by(|a, b| {
            (want.contains(a), d.get(a).copied().unwrap_or(f32::MAX)).partial_cmp(&(want.contains(b), d.get(b).copied().unwrap_or(f32::MAX))).unwrap_or(std::cmp::Ordering::Equal)
        });
        // A running hide job yields to a newly queued show.
        if let Some((id, _, _)) = &vs.job
            && vs.want.contains(id)
            && vs.dirty.first().is_some_and(|f| !vs.want.contains(f))
        {
            let (id, _, _) = vs.job.take().expect("job");
            vs.dirty.push(id);
        }
    }
    let mut n = 0usize;
    'work: loop {
        if vs.job.is_none() {
            if vs.dirty.is_empty() {
                break;
            }
            let id = vs.dirty.remove(0);
            let list: Vec<Entity> = index.members.get(&super::tier::TierId(id)).map(|s| s.iter().copied().collect()).unwrap_or_default();
            vs.job = Some((id, list, 0));
        }
        let Some((id, list, cursor)) = vs.job.as_mut() else { break };
        let hidden = vs.want.contains(id);
        while *cursor < list.len() {
            let e = list[*cursor];
            *cursor += 1;
            if vs.prev.contains_key(&e) == hidden {
                continue;
            }
            let Ok(mut v) = vis.get_mut(e) else {
                vs.prev.remove(&e);
                continue;
            };
            if hidden {
                vs.prev.insert(e, *v);
                *v = Visibility::Hidden;
            } else {
                *v = vs.prev.remove(&e).unwrap_or(Visibility::Inherited);
            }
            n += 1;
            if n >= vis_per_frame() || (n.is_multiple_of(256) &&t0.elapsed().as_secs_f32() * 1000.0 > VIS_BUDGET_MS) {
                break 'work;
            }
        }
        vs.job = None;
    }
    let pending: HashSet<u32> = vs.dirty.iter().copied().chain(vs.job.as_ref().map(|j| j.0)).collect();
    st.exterior_vis_pending =
        pending.iter().any(|id| exterior_ids.contains(id) && !vs.want.contains(id) && dist.get(id).is_some_and(|d| *d <= EXTERIOR_GATE_M));
    let shown: HashSet<String> = shell_ids
        .into_iter()
        .filter(|(k, id)| !vs.want.contains(id) && !pending.contains(id) && tiers.get(&TierKey { region: k.clone(), tier: TierKind::Detail }).is_some_and(|t| t.is_ready()))
        .map(|(k, _)| k)
        .collect();
    if shown != st.shell_shown {
        info!("areas: shells drawn {:?}", shown);
        st.shell_shown = shown;
        st.generation += 1;
    }
    // Atomic same-key reloads wait for their replacement to be complete and drawn (tier.rs).
    let held: HashSet<u32> = swap_hidden.iter().chain(pending.iter()).copied().collect();
    if held != tiers.swap_held {
        tiers.swap_held = held;
    }
    if pending != st.vis_pending {
        st.vis_pending = pending;
    }
    if swap_hidden != st.swap_hidden {
        st.swap_hidden = swap_hidden;
    }
}

type DoorItem = (Entity, &'static GlobalTransform, &'static crate::objects::InteractState, Has<HeldForStreaming>, Option<&'static crate::objects::WorldObject>, Option<&'static crate::objects::behave::Door>);

/// What the gate does for one door, from its geometry alone: `d_h` horizontal distance to the
/// door (m), `d3` straight-line, `facing` heading within the slow angle, `open` the door's local
/// state, `pending` its far side isn't streamed in.
#[derive(Debug, PartialEq)]
struct DoorDecision {
    /// Want (and prioritise) the rooms behind it.
    prefetch: bool,
    /// Keep it shut ([`HeldForStreaming`]); never slams an open door.
    hold: bool,
    /// Near enough that the far side was checked (the release log's wording).
    checked: bool,
    /// Ease the player down to this speed (m/s).
    cap: Option<f32>,
    /// Stop the player: facing a shut, pending door within [`DOOR_BLOCK_M`].
    block: bool,
}

/// `heading_known`: the player has a heading (a move intent or a velocity). An unknown heading
/// counts as facing for the prefetch and the slowdown, but never blocks (RC31 freeze).
fn door_decision(d_h: f32, d3: f32, facing: bool, heading_known: bool, open: bool, pending: bool) -> DoorDecision {
    let prefetch = (facing && d_h <= DOOR_PREFETCH_M) || d_h <= DOOR_PREFETCH_NEAR_M;
    let checked = d3 <= SLOW_DIST_M.max(4.0);
    let hold = pending && checked && !open;
    let cap = (pending && checked && facing).then(|| if d_h <= SLOW_WALK_DIST_M { SLOW_WALK_SPEED } else { SLOW_SPEED });
    // `hold` implies `checked` (so every block also logs `door ... held`); `d3` keeps a door on
    // another storey from blocking.
    let block = hold && heading_known && facing && d_h <= DOOR_BLOCK_M && d3 <= DOOR_BLOCK_D3_M;
    DoorDecision { prefetch, hold, checked, cap, block }
}

/// Whether a near door whose far side is `pending` (for `pending_for_s`) is still held shut for
/// streaming ([`DOOR_HOLD_MAX_S`]): the RC34 rule (`OPENHL_DOOR_HOLD_V2=0`, = [`DoorHold`] kept
/// in one Settling phase).
#[cfg(test)]
fn still_held(pending: bool, pending_for_s: f32) -> bool {
    pending && pending_for_s <= DOOR_HOLD_MAX_S
}

/// A pending near door's hold phase: v2 = the slowest pending part (the exterior being shown
/// again counts as settling); RC34 (`v2` false) = one flat Settling phase from the first sighting.
fn hold_class(v2: bool, pending: &[(&str, RoomWait)], exterior_pending: bool) -> HoldClass {
    if !v2 {
        return HoldClass::Settling;
    }
    pending.iter().map(|(_, w)| w.class()).chain(exterior_pending.then_some(HoldClass::Settling)).max_by_key(|c| c.rank()).unwrap_or(HoldClass::Settling)
}

/// The player's heading for the door gate: the raw move intent ([`AreaState::move_intent`],
/// never the gated input), else the velocity estimate; horizontal, `None` when neither says.
fn door_heading(intent: Vec3, velocity: Vec3) -> Option<Vec3> {
    let v = if intent.length_squared() > 0.01 {
        intent
    } else if velocity.length_squared() > 0.25 {
        velocity
    } else {
        return None;
    };
    let h = Vec3::new(v.x, 0.0, v.z);
    (h.length_squared() > 1e-6).then(|| h.normalize())
}

/// One door judged from the player at `p` (body) with `heading`: (decision, horizontal distance,
/// facing).
fn judge_door(p: Vec3, c: Vec3, heading: Option<Vec3>, open: bool, pending: bool) -> (DoorDecision, f32, bool) {
    let d = Vec2::new(p.x - c.x, p.z - c.z).length();
    let to_door = Vec3::new(c.x - p.x, 0.0, c.z - p.z).normalize_or_zero();
    let facing = heading.is_none_or(|h| h.dot(to_door) >= SLOW_ANGLE_DOT);
    (door_decision(d, p.distance(c), facing, heading.is_some(), open, pending), d, facing)
}

/// The door block's state over time: on while wanted, released for good after
/// [`DOOR_BLOCK_MAX_S`] (until it stops being wanted), every transition reported once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BlockLatch {
    since: Option<f32>,
    on: bool,
    timed_out: bool,
}

#[derive(Debug, PartialEq)]
enum BlockEvent {
    On,
    /// Released normally after this long (s).
    Off(f32),
    /// Safety release after this long (s).
    TimedOut(f32),
}

impl BlockLatch {
    /// `want`: this frame's gate verdict; `now`: seconds on any monotonic clock.
    fn step(&mut self, want: bool, now: f32) -> Option<BlockEvent> {
        if !want {
            let ev = self.on.then(|| BlockEvent::Off(now - self.since.unwrap_or(now)));
            *self = Self::default();
            return ev;
        }
        let since = *self.since.get_or_insert(now);
        if self.timed_out {
            return None;
        }
        if now - since > DOOR_BLOCK_MAX_S {
            self.timed_out = true;
            self.on = false;
            return Some(BlockEvent::TimedOut(now - since));
        }
        if !self.on {
            self.on = true;
            return Some(BlockEvent::On);
        }
        None
    }
}

/// RC24: an open door whose far side is not drawn here is shut again, unless the player is in its
/// doorway (`d3` within the gate's check range: never slam a door on someone passing through) or
/// it is a door to the outside the player heads for, which is lifting the exterior cull right now.
fn shut_again(pending: bool, open: bool, d3: f32, lifting_exterior: bool) -> bool {
    pending && open && d3 > SLOW_DIST_M.max(4.0) && !lifting_exterior
}

/// Why a room behind a door is not streamed in yet (the failing clause of [`room_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoomWait {
    /// Not in the area set's wanted list and no Ready tier: nobody asked for it.
    NotRequested,
    /// Wanted; its detail tier is missing or not Ready yet.
    Loading,
    /// Ready, colliders still building.
    Colliders,
    /// Ready, its show/hide still being applied (time-sliced).
    VisPending,
    /// Ready, some of its materials' first textures not on the GPU yet.
    Textures,
    /// Loaded but hidden (warm LRU / portal cull).
    Hidden,
}

impl RoomWait {
    /// The door hold phase this wait belongs to.
    fn class(self) -> HoldClass {
        match self {
            Self::NotRequested => HoldClass::NotRequested,
            Self::Loading => HoldClass::Loading,
            Self::Colliders | Self::VisPending | Self::Textures => HoldClass::Settling,
            Self::Hidden => HoldClass::Hidden,
        }
    }
}

/// A room behind a door from its detail tier (`tier`: (ready, settled), `None` = no tier) and the
/// area set: `None` = streamed in (HL: `IsStreamingCompleteAtLocation` with its texture and mesh
/// checks: tier spawned with colliders, entities shown, its materials' first textures on the
/// GPU), else the first clause that fails.
fn room_wait(wanted: bool, tier: Option<(bool, bool)>, vis_pending: bool, hidden: bool, textures_waiting: bool) -> Option<RoomWait> {
    match tier {
        None | Some((false, _)) => Some(if wanted { RoomWait::Loading } else { RoomWait::NotRequested }),
        Some(_) if hidden => Some(RoomWait::Hidden),
        Some((true, false)) => Some(RoomWait::Colliders),
        Some(_) if vis_pending => Some(RoomWait::VisPending),
        Some(_) if textures_waiting => Some(RoomWait::Textures),
        Some(_) => None,
    }
}

fn room_state(key: &str, tiers: &Tiers, st: &AreaState, progress: &crate::hlmaterial::Progress) -> Option<RoomWait> {
    let t = tiers.get(&TierKey { region: key.to_owned(), tier: TierKind::Detail });
    room_wait(
        st.wanted.contains(key),
        t.map(|t| (t.is_ready(), t.is_settled())),
        t.is_some_and(|t| st.vis_pending.contains(&t.id.0)),
        st.hidden_interiors.contains(key),
        t.is_some_and(|t| t.material_names().iter().any(|n| progress.waiting_names.contains(n))),
    )
}

/// The door hold's phase: how long a near door is kept shut for its far side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoldClass {
    /// Its room isn't requested: the phase timer restarts (nothing is being waited on).
    NotRequested,
    /// Its room is loading: up to [`DOOR_HOLD_LOADING_MAX_S`].
    Loading,
    /// Loaded, finishing (colliders / show / textures; or the exterior being shown again).
    Settling,
    /// Loaded but hidden.
    Hidden,
}

impl HoldClass {
    fn cap_s(self) -> Option<f32> {
        match self {
            Self::NotRequested => None,
            Self::Loading => Some(DOOR_HOLD_LOADING_MAX_S),
            Self::Settling | Self::Hidden => Some(DOOR_HOLD_MAX_S),
        }
    }

    /// The phase that decides a door with several pending far-side parts: the slowest one.
    fn rank(self) -> u8 {
        match self {
            Self::Settling => 0,
            Self::Hidden => 1,
            Self::Loading => 2,
            Self::NotRequested => 3,
        }
    }
}

/// One near door's hold over time (seconds on a monotonic clock).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DoorHold {
    first: f32,
    since: f32,
    class: HoldClass,
    gave_up: bool,
}

impl DoorHold {
    fn new(class: HoldClass, now: f32) -> Self {
        Self { first: now, since: now, class, gave_up: false }
    }

    /// This frame: `Some(true)` still held, `Some(false)` gave up just now (log it), `None` gave up
    /// earlier (the door behaves as a normal one until its far side is ready or the player leaves).
    /// A phase change restarts the phase timer; `NotRequested` keeps restarting it. Whatever the
    /// phases, [`DOOR_HOLD_ABS_MAX_S`] in all ends it.
    fn step(&mut self, class: HoldClass, now: f32) -> Option<bool> {
        if self.gave_up {
            return None;
        }
        if class != self.class || class == HoldClass::NotRequested {
            self.class = class;
            self.since = now;
        }
        if class.cap_s().is_some_and(|cap| now - self.since > cap) || now - self.first > DOOR_HOLD_ABS_MAX_S {
            self.gave_up = true;
            return Some(false);
        }
        Some(true)
    }

    /// The player has stood at this door (`at_door_since`, on the same clock) longer than `max_s`
    /// (`door_at_door_max_s`): it gives up now. `true` when this call gave it up (log it).
    fn at_door(&mut self, at_door_since: Option<f32>, now: f32, max_s: Option<f32>) -> bool {
        if self.gave_up || !at_door_since.zip(max_s).is_some_and(|(t, m)| now - t > m) {
            return false;
        }
        self.gave_up = true;
        true
    }
}

/// A door's far side here: (rooms on either side, those not streamed in yet, a side is the
/// exterior, that exterior is not drawn). Rooms are the InsideLoaded room volumes (not keep-alive
/// envelopes) found 1.5 m either side of the leaf and along it. The exterior side is HL's
/// `FrontIsExterior` (79 castle doors), else a sample in no interior volume at all (padding
/// included: a gap between two rooms' volumes is not the exterior). The exterior is "not drawn"
/// while it is being shown again after a deep interior, or (RC24) while a deep interior hides it —
/// before, only the first counted, so a door to the outside opened by someone else showed the void.
fn far_side<'a>(
    ix: &'a AreaIndex,
    c: Vec3,
    gt: &GlobalTransform,
    door: Option<&crate::objects::behave::Door>,
    tiers: &Tiers,
    st: &AreaState,
    progress: &crate::hlmaterial::Progress,
) -> (HashSet<&'a str>, Vec<(&'a str, RoomWait)>, bool, bool) {
    let (ax, az) = (gt.right().as_vec3() * 1.5, gt.forward().as_vec3() * 1.5);
    let mut rooms: HashSet<&str> = HashSet::new();
    let mut sides_without_room = 0;
    let mut exterior_side = false;
    for q in [c + ax, c - ax, c + az, c - az] {
        exterior_side |= ix.containing(ix.ue(q), true, 0.0).iter().all(|&i| ix.vols[i].exterior_view);
        let before = rooms.len();
        let mut any = false;
        for i in ix.containing(ix.ue(q), false, 0.0) {
            let v = &ix.vols[i];
            if v.inside_loaded && v.pad_cm == 0.0 && !v.forced {
                rooms.insert(ix.regions[v.region].as_str());
                any = true;
            }
        }
        if !any && rooms.len() == before {
            sides_without_room += 1;
        }
    }
    // HL's own flag first (RC22: "doors open to reveal outside, but outside is not rendering until
    // I walk through").
    exterior_side |= door.is_some_and(|d| d.is_exterior());
    let pending: Vec<(&str, RoomWait)> = rooms.iter().copied().filter_map(|r| room_state(r, tiers, st, progress).map(|w| (r, w))).collect();
    let exterior_pending = (sides_without_room > 0 && st.exterior_vis_pending) || (exterior_side && (st.hide_exterior || st.exterior_vis_pending));
    (rooms, pending, exterior_side, exterior_pending)
}

/// Doors near the player (HL's door streaming): the rooms behind a door being approached
/// are prefetched and prioritised; a door whose far side isn't streamed in stays shut and
/// the player is eased down to a jog, then a walk, in front of it.
pub(crate) fn door_gate(
    mut st: ResMut<AreaState>,
    tiers: Res<Tiers>,
    progress: Res<crate::hlmaterial::Progress>,
    players: Query<&GlobalTransform, With<LocalPlayer>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    doors: Query<DoorItem>,
    mut commands: Commands,
    mut held_since: Local<HashMap<Entity, Instant>>,
    // The block latch's clock origin.
    mut epoch: Local<Option<Instant>>,
    // Far doors' "far side pending" verdicts and when they were judged.
    mut far_cache: Local<HashMap<Entity, (Instant, bool)>>,
    mut log: Local<Option<(Instant, u32, f32, u32, f32)>>,
    mut undrawn_since: Local<HashMap<Entity, Instant>>,
    // Near doors whose far side is pending: their hold phase ([`DoorHold`]).
    mut pending_since: Local<HashMap<Entity, DoorHold>>,
    // Held doors the player stands at, and since when (the `now_s` clock): [`DOOR_AT_DOOR_MAX_S`].
    mut at_door: Local<HashMap<Entity, f32>>,
) {
    let t0 = Instant::now();
    let now_s = epoch.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
    let v2 = door_hold_v2();
    let flight = st.context == AreaContext::Flight;
    // The player, else the camera (the `level` inspector: doors open for it too).
    let player = players.iter().next();
    let pos = player.map(GlobalTransform::translation).or_else(|| cams.iter().next().map(GlobalTransform::translation));
    // Heading: the raw move intent (HL: the player's direction; never the input this gate has
    // already zeroed), else the velocity estimate. No player: no intent (the inspector camera).
    let heading = door_heading(if player.is_some() { st.move_intent } else { Vec3::ZERO }, st.velocity);
    let mut active = false;
    let mut cap: Option<f32> = None;
    let mut block = false;
    // The door that blocks (for the on/off log): (id, horizontal m, straight-line m).
    let mut block_door: Option<(String, f32, f32)> = None;
    let mut door_rooms: HashSet<String> = HashSet::new();
    let mut door_pending: HashSet<Entity> = HashSet::new();
    let mut door_close: HashSet<Entity> = HashSet::new();
    let mut exterior_door = false;
    let (mut n_near, mut n_open, mut n_held) = (0u32, 0u32, 0u32);
    let mut seen: HashSet<Entity> = HashSet::new();
    let mut near_seen: HashSet<Entity> = HashSet::new();
    for (e, gt, s, held, obj, door) in &doors {
        if s.kind != crate::objects::InteractKind::Door {
            continue;
        }
        let mut gate = false;
        let mut checked = false;
        let c = gt.translation();
        if let Some(p) = pos
            && p.distance(c) <= DOOR_COUNT_M
        {
            n_near += 1;
            n_open += u32::from(s.open);
        }
        // Far doors (beyond the per-frame range, up to their draw distance): judged on a timer.
        let near_check = pos.is_some_and(|p| (Vec2::new(p.x - c.x, p.z - c.z).length() <= DOOR_PENDING_M || p.distance(c) <= 4.0) && p.distance(c) <= DOOR_TICK_M);
        if st.active
            && let (Some(p), Some(ix)) = (pos, st.index.as_ref())
            && !near_check
            && p.distance(c) <= DOOR_VIEW_M
        {
            seen.insert(e);
            let stale = far_cache.get(&e).is_none_or(|(t, _)| t.elapsed().as_secs_f32() >= DOOR_FAR_RECHECK_S);
            if stale {
                let (_, pending, _, exterior_pending) = far_side(ix, c, gt, door, &tiers, &st, &progress);
                far_cache.insert(e, (Instant::now(), !pending.is_empty() || exterior_pending));
            }
            if far_cache.get(&e).is_some_and(|(_, p)| *p) {
                door_pending.insert(e);
                // Nobody local is anywhere near it: an open one is shut again here.
                if s.open {
                    door_close.insert(e);
                }
            }
        }
        if st.active
            && let (Some(p), Some(ix)) = (pos, st.index.as_ref())
            && near_check
        {
            {
                let (rooms, pending, exterior_side, exterior_pending) = far_side(ix, c, gt, door, &tiers, &st, &progress);
                let mut is_pending = !pending.is_empty() || exterior_pending;
                near_seen.insert(e);
                if is_pending {
                    let class = hold_class(v2, &pending, exterior_pending);
                    let hold = pending_since.entry(e).or_insert_with(|| DoorHold::new(class, now_s));
                    let step = hold.step(class, now_s);
                    is_pending = step == Some(true);
                    // At the door: never kept shut on the player for long, whatever the phase.
                    if is_pending && !s.locked && p.distance(c) <= SLOW_DIST_M.max(4.0) {
                        let since = *at_door.entry(e).or_insert(now_s);
                        if hold.at_door(Some(since), now_s, door_at_door_max_s()) {
                            is_pending = false;
                            warn!(
                                "areas: door {} opens without its far side after {:.1} s at it (rooms {:?}{}): the rooms keep streaming in",
                                obj.map_or("?", |o| o.id.as_str()),
                                now_s - since,
                                pending,
                                if exterior_pending { " + exterior not drawn" } else { "" }
                            );
                        }
                    } else {
                        at_door.remove(&e);
                    }
                    if step == Some(false) {
                        // The failing clause per room (RoomWait) and the phase that timed out.
                        warn!(
                            "areas: door {} gave up waiting for its far side after {:.1} s ({:?} phase, {:.1} s; rooms {:?}{}): it behaves as a normal door now",
                            obj.map_or("?", |o| o.id.as_str()),
                            now_s - hold.first,
                            hold.class,
                            now_s - hold.since,
                            pending,
                            if exterior_pending { " + exterior not drawn" } else { "" }
                        );
                    }
                } else {
                    pending_since.remove(&e);
                }
                let (dec, d, facing) = judge_door(p, c, heading, s.open, is_pending);
                // An open door to the outside (or one you head for) is a view out: the exterior
                // stays shown in a deep interior (HL `r.CullInteriorExterior` open-door rule).
                let heading_for = facing || d <= DOOR_PREFETCH_NEAR_M;
                if exterior_side && (s.open || heading_for) {
                    exterior_door = true;
                }
                // Open with its far side not drawn (unloaded / hidden) and the player not in the
                // doorway: shut it here (HL: an area behind a door is only seen once it is drawn).
                // A door you head for that is lifting the exterior cull keeps its state meanwhile.
                if shut_again(is_pending, s.open, p.distance(c), exterior_side && heading_for && pending.is_empty()) {
                    door_close.insert(e);
                }
                // Prefetch + priority: the far side of a door you head for (HL's door preload).
                // v2 on a broom: only the doors within DOOR_PREFETCH_NEAR_M (flying past the castle
                // must not pull in every room it faces).
                if dec.prefetch && (!flight || !v2 || d <= DOOR_PREFETCH_NEAR_M) {
                    door_rooms.extend(rooms.iter().filter(|r| !st.inside.iter().any(|x| x == *r)).map(|r| (*r).to_owned()));
                }
                if is_pending {
                    door_pending.insert(e);
                }
                gate = dec.hold;
                checked = dec.checked;
                if dec.hold && !held {
                    info!("areas: door {} held: {:?}{} not streamed in", obj.map_or("?", |o| o.id.as_str()), pending, if exterior_pending { " + exterior" } else { "" });
                }
                if let Some(want) = dec.cap {
                    cap = Some(cap.map_or(want, |c: f32| c.min(want)));
                }
                if dec.block && block_door.is_none() {
                    block_door = Some((obj.map_or("?", |o| o.id.as_str()).to_owned(), d, p.distance(c)));
                }
                block |= dec.block;
            }
        }
        n_held += u32::from(gate || (door_pending.contains(&e) && !s.open));
        // Only a closed door is held (never slam an open one).
        if gate {
            active = true;
            if !held {
                commands.entity(e).try_insert(HeldForStreaming);
                held_since.insert(e, Instant::now());
            }
        } else if held {
            commands.entity(e).try_remove::<HeldForStreaming>();
            let ms = held_since.remove(&e).map_or(0.0, |t| t.elapsed().as_secs_f32() * 1000.0);
            info!(
                "areas: door {} released after {ms:.0} ms ({})",
                obj.map_or("?", |o| o.id.as_str()),
                if checked { "far side streamed in" } else { "player moved away" }
            );
        }
    }
    far_cache.retain(|e, _| seen.contains(e));
    // A door out of the per-frame range starts its wait afresh when the player comes back.
    pending_since.retain(|e, _| near_seen.contains(e));
    at_door.retain(|e, _| pending_since.contains_key(e));
    // Shut again only once the far side has stayed undrawn for a moment.
    undrawn_since.retain(|e, _| door_close.contains(e));
    for e in &door_close {
        undrawn_since.entry(*e).or_insert_with(Instant::now);
    }
    door_close.retain(|e| undrawn_since.get(e).is_some_and(|t| t.elapsed().as_secs_f32() >= DOOR_SHUT_AGAIN_S));
    // RC24 evidence line: how many doors stand open around the player over time.
    let (since, max_open, sum_open, samples, max_ms) = log.get_or_insert((Instant::now(), 0, 0.0, 0, 0.0));
    *max_ms = max_ms.max(t0.elapsed().as_secs_f32() * 1000.0);
    *max_open = (*max_open).max(n_open);
    *sum_open += n_open as f32;
    *samples += 1;
    if pos.is_some() && since.elapsed().as_secs_f32() >= DOOR_LOG_S {
        info!(
            "areas: doors within {DOOR_COUNT_M:.0} m of the player: {n_near}, open now {n_open} (max {max_open}, mean {:.1} over {:.0} s), shut for streaming {n_held} (pending in view {}, shut-again {}); gate max {:.2} ms",
            *sum_open / (*samples).max(1) as f32,
            since.elapsed().as_secs_f32(),
            door_pending.len(),
            door_close.len(),
            *max_ms
        );
        *log = None;
    }
    if door_close != st.door_close {
        st.door_close = door_close;
    }
    st.gate_active = active;
    st.speed_cap = cap;
    match st.block_latch.step(block, now_s) {
        Some(BlockEvent::On) => {
            let (id, d_h, d3) = block_door.unwrap_or_else(|| ("?".to_owned(), 0.0, 0.0));
            info!("areas: door block on: door {id} (horizontal {d_h:.2} m, {d3:.2} m away), move input held");
        }
        Some(BlockEvent::Off(s)) => info!("areas: door block off after {:.0} ms", s * 1000.0),
        Some(BlockEvent::TimedOut(s)) => warn!(
            "areas: door block on {} released after {s:.1} s (its far side never streamed in): the player may walk on",
            block_door.as_ref().map_or("?", |b| b.0.as_str())
        ),
        None => {}
    }
    st.block_move = st.block_latch.on;
    if exterior_door {
        st.exterior_door_at = Some(Instant::now());
    }
    if door_pending != st.door_pending {
        st.door_pending = door_pending;
    }
    if door_rooms != st.door_rooms {
        st.door_rooms = door_rooms;
        st.generation += 1;
    }
}

/// Eases the local player's speed down to the door slowdown's cap (and back) by scaling
/// the move input, so the gait changes smoothly instead of snapping to a walk.
fn slow_player(mut st: ResMut<AreaState>, time: Res<Time>, mut players: Query<&mut shared::PlayerInput, With<LocalPlayer>>, mut cur: Local<Option<f32>>) {
    let dt = time.delta_secs().min(0.1);
    let mut intent = Vec3::ZERO;
    for mut i in &mut players {
        // What the player asks for, before this gate touches it (`door_gate` reads it).
        intent = i.world_move();
        let gait = i.gait_speed();
        let top = gait * i.move_dir.length().min(1.0);
        *cur = match (st.speed_cap, *cur) {
            (Some(c), None) => Some((top - CAP_EASE_IN * dt).max(c)),
            (Some(c), Some(x)) => Some(if x > c { (x - CAP_EASE_IN * dt).max(c) } else { (x + CAP_EASE_OUT * dt).min(c) }),
            (None, Some(x)) => Some(x + CAP_EASE_OUT * dt).filter(|v| *v < top),
            (None, None) => None,
        };
        if let Some(c) = *cur
            && top > c
            && top > 0.0
        {
            let s = c / top;
            i.move_dir *= s;
        }
        // A shut door you are pressing into: stopped (the input is what the server simulates,
        // so prediction and server agree; the leaf's own collider is client-only).
        if st.block_move {
            i.move_dir = Vec2::ZERO;
        }
        // HL `TrySlowPlayer` also suppresses dodge-roll and jump while a door holds you back.
        if (st.speed_cap.is_some() || st.block_move) && door_slow_lock() {
            i.jump = false;
            i.dodge = false;
        }
    }
    if st.move_intent != intent {
        st.move_intent = intent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::worldindex::StreamingSet;

    /// rc175-lod: a drawn feature keeps its proxy 5 % past 2 km (no proxy <-> none flip at the edge), and a
    /// shell counts as inside until its points have been out for the whole exit hold.
    #[test]
    fn far_proxy_band_and_shell_exit_hold() {
        let st = AreaState { active: true, ..Default::default() };
        let none = HashSet::new();
        let at = |d: f32, cur: Option<TierKind>| want_for(&st, "f", "feature", d, 100.0, cur, &none).flatten();
        assert_eq!(at(2001.0, None), None);
        if std::env::var("OPENHL_FAR_PROXY_BAND").map_or(true, |v| v != "0") {
            assert_eq!(at(2001.0, Some(TierKind::Proxy)), Some(TierKind::Proxy));
        }
        assert_eq!(at(2101.0, Some(TierKind::Proxy)), None);
        assert_eq!(at(1999.0, None), Some(TierKind::Proxy));
        assert!(shell_still_inside(true, false, None, 5.0));
        assert!(shell_still_inside(false, true, Some(4.9), 5.0));
        assert!(!shell_still_inside(false, true, Some(5.0), 5.0));
        assert!(!shell_still_inside(false, false, None, 5.0));
        assert!(!shell_still_inside(false, true, Some(0.1), 0.0));
    }

    fn set(flags: &[(&str, bool)]) -> StreamingSet {
        StreamingSet { flags: flags.iter().map(|(k, v)| ((*k).to_owned(), serde_json::Value::Bool(*v))).collect(), ..Default::default() }
    }

    /// HL hides only `bIsExterior`, non-exempt sets' levels in a deep interior: the Grand
    /// Staircase Tower's `_EXT` set (no `bIsExterior`) holds the Headmaster's office floors.
    #[test]
    fn deep_interior_cull_follows_hl_exterior_flags() {
        assert!(culled_by_deep_interior(&[set(&[("bIsExterior", true)])]));
        assert!(!culled_by_deep_interior(&[set(&[])]), "SVS_P3_GrandStaircaseTower_EXT");
        assert!(!culled_by_deep_interior(&[set(&[("bIsExterior", true), ("bExemptFromInteriorExteriorCulling", true)])]), "SVS_Cluster_*");
        // hw_clocktowercourtyard: non-exterior EXT set + exterior TECH set → kept.
        assert!(!culled_by_deep_interior(&[set(&[]), set(&[("bIsExterior", true)])]));
        assert!(culled_by_deep_interior(&[set(&[("bIsExterior", true)]), set(&[("bIsExterior", true)])]));
        // No set data: the old rule (hidden).
        assert!(culled_by_deep_interior(&[]));
    }

    /// RC22 streaming gate: an unstreamed far side prefetches from 20 m facing / 8 m regardless,
    /// holds and slows within 4 m, stops the player within 1.3 m of the shut door, never slams or
    /// blocks an open door, and does nothing once the room is in.
    #[test]
    fn door_gate_decisions() {
        let ready = door_decision(2.0, 2.2, true, true, false, false);
        assert_eq!(ready, DoorDecision { prefetch: true, hold: false, checked: true, cap: None, block: false });
        // Far, facing: prefetch only.
        let far = door_decision(15.0, 15.1, true, true, false, true);
        assert_eq!(far, DoorDecision { prefetch: true, hold: false, checked: false, cap: None, block: false });
        assert!(!door_decision(15.0, 15.1, false, true, false, true).prefetch, "not facing, beyond the near prefetch");
        assert!(door_decision(6.0, 6.1, false, true, false, true).prefetch, "within 8 m whatever the heading");
        // Approaching a pending door: held, jog cap, then walk cap, then stopped.
        let jog = door_decision(3.5, 3.6, true, true, false, true);
        assert_eq!(jog, DoorDecision { prefetch: true, hold: true, checked: true, cap: Some(SLOW_SPEED), block: false });
        assert_eq!(door_decision(2.0, 2.2, true, true, false, true).cap, Some(SLOW_WALK_SPEED));
        let stop = door_decision(1.0, 1.4, true, true, false, true);
        assert!(stop.hold && stop.block && stop.cap == Some(SLOW_WALK_SPEED));
        // Standing beside it, not facing: held (it stays shut) but neither slowed nor stopped.
        let beside = door_decision(1.0, 1.4, false, true, false, true);
        assert!(beside.hold && !beside.block && beside.cap.is_none());
        // Already open: never slammed, never blocked (the player may be in the doorway).
        let open = door_decision(1.0, 1.4, true, true, true, true);
        assert!(!open.hold && !open.block && open.cap == Some(SLOW_WALK_SPEED));
        // RC31: no heading at all never blocks (it still counts as facing for the slowdown).
        let unknown = door_decision(1.0, 1.4, true, false, false, true);
        assert!(unknown.hold && !unknown.block && unknown.cap == Some(SLOW_WALK_SPEED));
    }

    /// RC31 movement freeze: the block zeroed the input, the gate read that zeroed input as "no
    /// heading" = facing, and the block held itself on for good. Judged from the raw intent, the
    /// player walking away is free; with no intent and no velocity nothing blocks; a door a storey
    /// up or down never blocks; and a block that lasts is released after DOOR_BLOCK_MAX_S.
    #[test]
    fn door_block_never_latches() {
        // Body 1.0 m in front of a shut, pending door at -Z (door pivot at the floor, body ~1 m up).
        let p = Vec3::new(0.0, 1.0, 0.0);
        let door = Vec3::new(0.0, 0.0, -1.0);
        let into = Vec3::NEG_Z;
        // Pressing into it: blocked.
        let (dec, ..) = judge_door(p, door, door_heading(into, Vec3::ZERO), false, true);
        assert!(dec.block, "pressing into a held door within 1.3 m stops the player");
        // Next frame: the gated input is zero (slow_player zeroed it), the body stands still, but
        // the raw intent is away from the door (S): no block.
        let (dec, ..) = judge_door(p, door, door_heading(-into, Vec3::ZERO), false, true);
        assert!(!dec.block, "walking away from the door is never blocked");
        let (dec, ..) = judge_door(p, door, door_heading(Vec3::X, Vec3::ZERO), false, true);
        assert!(!dec.block, "strafing along the door is never blocked");
        // The old latch input: nothing pressed, no velocity → unknown heading → no block.
        let (dec, ..) = judge_door(p, door, door_heading(Vec3::ZERO, Vec3::ZERO), false, true);
        assert!(!dec.block && dec.hold, "an unknown heading keeps the door shut but never stops the player");
        // A vertical-only velocity (broom rising) is no heading either.
        assert_eq!(door_heading(Vec3::ZERO, Vec3::new(0.0, 3.0, 0.0)), None);
        // A door 3.5 m above (another storey), right overhead and "faced": no block.
        let (dec, d_h, _) = judge_door(p, Vec3::new(0.0, 4.5, -0.6), door_heading(into, Vec3::ZERO), false, true);
        assert!(d_h <= DOOR_BLOCK_M && !dec.block, "a door on another storey never blocks");
        let (dec, ..) = judge_door(p, Vec3::new(0.0, -2.5, -0.6), door_heading(into, Vec3::ZERO), false, true);
        assert!(!dec.block, "nor one 3.5 m below");

        // The latch over time (s).
        let mut l = BlockLatch::default();
        assert_eq!(l.step(true, 10.0), Some(BlockEvent::On));
        assert!(l.on);
        assert_eq!(l.step(true, 11.0), None);
        assert_eq!(l.step(true, 12.9), None);
        assert!(l.on, "held while the far side streams in");
        // Still wanted past DOOR_BLOCK_MAX_S: released with a warning, and stays released.
        assert!(matches!(l.step(true, 13.1), Some(BlockEvent::TimedOut(s)) if s > DOOR_BLOCK_MAX_S));
        assert!(!l.on);
        assert_eq!(l.step(true, 20.0), None);
        assert!(!l.on, "a timed-out block never re-arms while it is still wanted");
        // No longer wanted: re-armed (silently, it was already off); a new block may start.
        assert_eq!(l.step(false, 21.0), None);
        assert_eq!(l.step(true, 22.0), Some(BlockEvent::On));
        assert!(matches!(l.step(false, 22.5), Some(BlockEvent::Off(s)) if (s - 0.5).abs() < 1e-4));
        assert_eq!(l, BlockLatch::default());
        // The door hold itself (second repro, Gryffindor common room): a far side that never
        // streams in stops holding the door after DOOR_HOLD_MAX_S.
        assert!(still_held(true, 0.0) && still_held(true, DOOR_HOLD_MAX_S - 0.1));
        assert!(!still_held(true, DOOR_HOLD_MAX_S + 0.1), "a never-ready far side times out");
        assert!(!still_held(false, 0.0), "a ready far side is never held");
    }

    /// RC35 door hold v2: the far side's failing clause, in order (a missing tier is loading only
    /// once requested; a hidden room is hidden before anything else; then colliders, show,
    /// textures).
    #[test]
    fn door_room_states() {
        assert_eq!(room_wait(false, None, false, false, false), Some(RoomWait::NotRequested));
        assert_eq!(room_wait(true, None, false, false, false), Some(RoomWait::Loading));
        assert_eq!(room_wait(true, Some((false, false)), false, false, false), Some(RoomWait::Loading));
        assert_eq!(room_wait(false, Some((false, false)), false, false, false), Some(RoomWait::NotRequested), "a tier no longer wanted is not waited on");
        assert_eq!(room_wait(true, Some((true, true)), true, true, true), Some(RoomWait::Hidden));
        assert_eq!(room_wait(true, Some((true, false)), true, false, true), Some(RoomWait::Colliders));
        assert_eq!(room_wait(true, Some((true, true)), true, false, true), Some(RoomWait::VisPending));
        assert_eq!(room_wait(true, Some((true, true)), false, false, true), Some(RoomWait::Textures));
        assert_eq!(room_wait(true, Some((true, true)), false, false, false), None, "streamed in");
        // A Ready warm room (in `wanted` via the warm LRU) is Hidden, not ready.
        assert_eq!(room_wait(true, Some((true, true)), false, true, false), Some(RoomWait::Hidden));
        // Phases.
        assert_eq!(RoomWait::NotRequested.class(), HoldClass::NotRequested);
        assert_eq!(RoomWait::Loading.class(), HoldClass::Loading);
        for w in [RoomWait::Colliders, RoomWait::VisPending, RoomWait::Textures] {
            assert_eq!(w.class(), HoldClass::Settling);
        }
        assert_eq!(RoomWait::Hidden.class(), HoldClass::Hidden);
        // A door's phase is its slowest part; the exterior counts as settling; v2 off = flat.
        let p = [("a", RoomWait::Textures), ("b", RoomWait::Loading)];
        assert_eq!(hold_class(true, &p, false), HoldClass::Loading);
        assert_eq!(hold_class(true, &[("a", RoomWait::Hidden)], true), HoldClass::Hidden);
        assert_eq!(hold_class(true, &[], true), HoldClass::Settling);
        assert_eq!(hold_class(true, &[("a", RoomWait::NotRequested), ("b", RoomWait::Loading)], false), HoldClass::NotRequested);
        assert_eq!(hold_class(false, &p, false), HoldClass::Settling);
    }

    /// RC35 door hold v2 over time: not requested never times out (but the absolute cap does),
    /// loading waits DOOR_HOLD_LOADING_MAX_S (RC34's 40.7 s cold load passes), settling and hidden
    /// DOOR_HOLD_MAX_S, each phase on its own clock; a give-up is reported once and sticks.
    /// RC84 ("the door has me locked in"): whatever the phase, a held door the player stands at
    /// opens after DOOR_AT_DOOR_MAX_S, once, and stays a normal door; `0` turns the rule off.
    #[test]
    fn a_door_never_stays_shut_on_the_player() {
        for class in [HoldClass::NotRequested, HoldClass::Loading, HoldClass::Settling, HoldClass::Hidden] {
            let mut h = DoorHold::new(class, 0.0);
            assert_eq!(h.step(class, 1.0), Some(true));
            assert!(!h.at_door(Some(1.0), 1.0 + DOOR_AT_DOOR_MAX_S - 0.1, Some(DOOR_AT_DOOR_MAX_S)), "{class:?}: still waiting");
            assert!(h.at_door(Some(1.0), 1.0 + DOOR_AT_DOOR_MAX_S + 0.1, Some(DOOR_AT_DOOR_MAX_S)), "{class:?}: opens");
            assert!(!h.at_door(Some(1.0), 9.0, Some(DOOR_AT_DOOR_MAX_S)), "reported once");
            assert_eq!(h.step(class, 9.0), None, "{class:?}: a normal door from then on");
        }
        // Not at the door, or the rule off: only the phase caps apply.
        let mut h = DoorHold::new(HoldClass::Loading, 0.0);
        assert!(!h.at_door(None, 30.0, Some(DOOR_AT_DOOR_MAX_S)));
        assert!(!h.at_door(Some(0.0), 30.0, None));
        assert_eq!(h.step(HoldClass::Loading, 30.0), Some(true));
    }

    #[test]
    fn door_hold_phases() {
        // RC34 class 1: cold load 40.7 s, then 3.2 s of colliders: held throughout, never gives up.
        let mut h = DoorHold::new(HoldClass::Loading, 0.0);
        for t in 0..=40 {
            assert_eq!(h.step(HoldClass::Loading, t as f32), Some(true), "loading at {t} s");
        }
        assert_eq!(h.step(HoldClass::Settling, 40.7), Some(true));
        assert_eq!(h.step(HoldClass::Settling, 43.9), Some(true), "settling has its own 10 s");
        // A load stuck past DOOR_HOLD_LOADING_MAX_S gives up, once.
        let mut h = DoorHold::new(HoldClass::Loading, 0.0);
        assert_eq!(h.step(HoldClass::Loading, DOOR_HOLD_LOADING_MAX_S - 0.1), Some(true));
        assert_eq!(h.step(HoldClass::Loading, DOOR_HOLD_LOADING_MAX_S + 0.1), Some(false));
        assert_eq!(h.step(HoldClass::Loading, DOOR_HOLD_LOADING_MAX_S + 5.0), None, "reported once, stays released");
        assert_eq!(h.step(HoldClass::Settling, 50.0), None, "a given-up door stays a normal door");
        // RC34 class 2: not requested (Flight after a teleport) restarts the clock; once requested,
        // a 1.2 s load opens it.
        let mut h = DoorHold::new(HoldClass::NotRequested, 0.0);
        assert_eq!(h.step(HoldClass::NotRequested, 9.0), Some(true));
        assert_eq!(h.step(HoldClass::NotRequested, 16.0), Some(true), "no 10 s give-up while nothing is asked for");
        assert_eq!(h.step(HoldClass::Loading, 16.1), Some(true));
        assert_eq!(h.step(HoldClass::Loading, 17.3), Some(true));
        // Settling / hidden: DOOR_HOLD_MAX_S.
        for c in [HoldClass::Settling, HoldClass::Hidden] {
            let mut h = DoorHold::new(c, 100.0);
            assert_eq!(h.step(c, 100.0 + DOOR_HOLD_MAX_S - 0.1), Some(true));
            assert_eq!(h.step(c, 100.0 + DOOR_HOLD_MAX_S + 0.1), Some(false), "{c:?}");
        }
        // The safety net: phases flapping (or never requested) never hold a door past the cap.
        let mut h = DoorHold::new(HoldClass::NotRequested, 0.0);
        let mut t = 0.0;
        while t <= DOOR_HOLD_ABS_MAX_S - 1.0 {
            assert_eq!(h.step(if (t as i32) % 2 == 0 { HoldClass::NotRequested } else { HoldClass::Settling }, t), Some(true));
            t += 1.0;
        }
        assert_eq!(h.step(HoldClass::NotRequested, DOOR_HOLD_ABS_MAX_S + 0.1), Some(false));
        // OPENHL_DOOR_HOLD_V2=0: one Settling phase = the RC34 flat timer (still_held).
        let mut h = DoorHold::new(hold_class(false, &[("a", RoomWait::Loading)], false), 0.0);
        for t in [0.0, 5.0, DOOR_HOLD_MAX_S - 0.1, DOOR_HOLD_MAX_S + 0.1] {
            assert_eq!(h.step(hold_class(false, &[("a", RoomWait::NotRequested)], false), t) == Some(true), still_held(true, t), "{t}");
        }
    }

    /// The gate systems' parameters (changed for RC31: `slow_player` writes the intent) initialise.
    #[test]
    fn gate_systems_initialise() {
        let mut world = World::new();
        IntoSystem::into_system(door_gate).initialize(&mut world);
        IntoSystem::into_system(slow_player).initialize(&mut world);
    }

    /// RC31 "Exterior, inside []" at feet (28.8, 63.0, -135.0) while the server had the player in
    /// `hwi_ravenclawdorms_int`: the dorms' top floor is 2.5 m outside the dome of
    /// `SVS_P3_RavenclawTower_INT2`'s capsule (real index numbers below). The gap rule puts the
    /// player in the dorms there; the same spot placed in an exterior region, or 4 m off the
    /// volume, stays outside.
    #[test]
    fn room_volume_gaps_inside_an_interior_are_not_the_outdoors() {
        let capsule = Volume {
            name: "dorms".into(),
            shape: "capsule".into(),
            center: [356991.5, -457527.6875, -77970.1094],
            rotation: [0.0, 0.0, 0.0, 1.0],
            size: [1122.1544, 1309.7271, 0.0],
            ..Default::default()
        };
        let vol = |region: usize, v: Volume| {
            let (lo, hi) = vol_aabb(&v, 0.0);
            Vol { region, v, pad_cm: 0.0, lo, hi, inside_loaded: true, prevent_exterior: true, pause_tiles: true, exterior_view: false, forced: false, tile_max_lod: Some(-1) }
        };
        let dorm_bounds: UeAabb = ([355455.6228, -458336.5691, -80713.9844], [359686.311, -453784.4606, -76297.2656]);
        let mut ix = AreaIndex {
            origin: [354430.0, -443246.0, -83000.0],
            regions: vec!["hw_ravenclawtower".into(), "hwi_ravenclawdorms_int".into()],
            places: vec![Some(([354321.0, -460308.4, -83696.2], [360111.9, -453531.7, -72100.0])), Some(dorm_bounds)],
            interior: vec![false, true],
            vols: vec![vol(1, capsule)],
            ..Default::default()
        };
        ix.room_vols.insert(1, vec![0]);
        let freeze = ix.ue(Vec3::new(28.8, 63.0, -135.0));
        assert!(ix.vols.iter().all(|v| !v.v.contains(freeze, 0.0)), "the gap itself: no room volume holds the spot");
        assert_eq!(ix.place_at(freeze), Some(1), "the server's region rule: the dorms (smallest bounds)");
        assert_eq!(ix.gap_rooms(freeze), vec![0], "inside the dorms");
        assert_eq!(ix.gap_rooms(ix.ue(Vec3::new(27.5, 63.0, -138.1))), vec![0], "the /tp return spot too");
        // 4 m above the dome (inside the dorms' bounds): beyond the gap distance.
        assert!(ix.gap_rooms(ix.ue(Vec3::new(28.8, 66.9, -135.0))).is_empty());
        // The same spot placed in an exterior region (smaller bounds round it): outdoors.
        ix.regions.push("hw_cluster_e".into());
        ix.places.push(Some(([357000.0, -457000.0, -77000.0], [357500.0, -456500.0, -76500.0])));
        ix.interior.push(false);
        assert_eq!(ix.place_at(freeze), Some(2));
        assert!(ix.gap_rooms(freeze).is_empty(), "outdoors by the wall stays outdoors");
    }

    /// rc95 (owner rc94, stopped on the stone bridge at feet (23.27, -1.99, -168.75) with no landscape
    /// or lake drawn): real index volumes. The bridge lies in two deep room volumes (tile cap -1, tile
    /// pause) and in an HL exterior-view volume: the view volume makes it outside for the tiles. Inside
    /// the Great Hall, the hall's own view volume says -1 itself, and tiles stay hidden there.
    #[test]
    fn view_volumes_over_deep_rooms_draw_the_landscape() {
        let bx = |name: &str, center: [f64; 3], size: [f64; 3], rotation: [f64; 4]| Volume { name: name.into(), shape: "box".into(), center, rotation, size, ..Default::default() };
        let room = |region: usize, v: Volume| {
            let (lo, hi) = vol_aabb(&v, 0.0);
            Vol { region, v, pad_cm: 0.0, lo, hi, inside_loaded: true, prevent_exterior: true, pause_tiles: true, exterior_view: false, forced: false, tile_max_lod: Some(-1) }
        };
        let view = |region: usize, v: Volume, own: Option<i64>| {
            let (lo, hi) = vol_aabb(&v, 0.0);
            Vol { region, v, pad_cm: 0.0, lo, hi, inside_loaded: false, prevent_exterior: false, pause_tiles: false, exterior_view: true, forced: false, tile_max_lod: own }
        };
        let mut ix = AreaIndex {
            origin: [354430.0, -443246.0, -83000.0],
            regions: vec!["hwi_slytherindungeon_int".into(), "hwi_viaductentrance_int".into(), "hw_entrancehall".into(), "hwi_greathall_int".into(), "hw_greathall".into()],
            places: vec![None; 5],
            interior: vec![true, true, false, true, false],
            vols: vec![
                room(0, bx("P_APTE_SV_SlytherinDungeon_INT_STREAM_6", [356738.3128, -459576.8144, -83292.0313], [124.3271, 1625.3728, 482.7442], [0.0, 0.0, -0.0741, 0.9972])),
                room(1, bx("A_3__SV_ViaductEntrance_INT_STREAM_1", [356620.0602, -460119.8453, -83138.1172], [1360.0, 350.0, 300.0], [0.0, 0.0, -0.7139, -0.7002])),
                view(2, bx("P___3__SV_DADATower_EXT_STREAM30", [356726.9567, -459853.7514, -82425.0], [1215.0, 380.0, 1415.0], [0.0, 0.0, 0.7438, -0.6684]), None),
                room(3, bx("great hall room (test box)", [369270.0539, -451154.4479, -81477.4766], [3000.0, 4000.0, 1000.0], [0.0, 0.0, 0.9962, 0.0872])),
                view(4, bx("P_APTE_SV_GreatHall_INT_STREAM10", [369270.0539, -451154.4479, -81477.4766], [2465.8616, 3716.8054, 650.8245], [0.0, 0.0, 0.9962, 0.0872]), Some(-1)),
            ],
            big: vec![0, 1, 2, 3, 4],
            ..Default::default()
        };
        ix.room_vols.insert(0, vec![0]);
        let bridge = ix.classify(ix.ue(Vec3::new(23.27, -1.99 + 0.9, -168.75)), false);
        assert!(bridge.deep && bridge.pause && bridge.room_lod == Some(-1), "{bridge:?}");
        assert_eq!(bridge.inside, vec!["hwi_slytherindungeon_int".to_string(), "hwi_viaductentrance_int".to_string()]);
        assert_eq!(bridge.view, Some(None), "the view volume sets no cap of its own");
        let t = |c: &PointContext, door_open_out: bool| TileInputs { deep: c.deep, flying: false, view: c.view, door_open_out, pause: c.pause, room_lod: c.room_lod };
        assert_eq!(tile_rules(t(&bridge, false), true), (false, None), "tiles stream and draw on the bridge");
        assert_eq!(tile_rules(t(&bridge, false), false), (true, Some(-1)), "OPENHL_VIEW_TILES=0: the rc94 void");
        let hall = ix.classify(ix.ue(Vec3::new(148.4, 15.2, -79.1)), false);
        assert_eq!(hall.view, Some(Some(-1)));
        assert_eq!(tile_rules(t(&hall, false), true), (true, Some(-1)), "the Great Hall's own view volume keeps tiles hidden and paused");
        assert_eq!(tile_rules(t(&hall, true), true), (true, None), "an open exterior door is a view out");
    }

    /// rc173 preload: a room volume `extra` away is found even when it sits in the next 32 m grid cell
    /// (the lookup used to read only the point's own cell), and only within `extra`.
    #[test]
    fn preload_finds_rooms_in_neighbouring_grid_cells() {
        let v = Volume { name: "room".into(), shape: "box".into(), center: [3300.0 + 500.0, 1600.0, 0.0], rotation: [0.0, 0.0, 0.0, 1.0], size: [500.0, 500.0, 300.0], ..Default::default() };
        let (lo, hi) = vol_aabb(&v, 0.0);
        let mut ix = AreaIndex {
            regions: vec!["hwi_room_int".into()],
            places: vec![None],
            interior: vec![true],
            vols: vec![Vol { region: 0, v, pad_cm: 0.0, lo, hi, inside_loaded: true, prevent_exterior: false, pause_tiles: false, exterior_view: false, forced: false, tile_max_lod: None }],
            ..Default::default()
        };
        // Registered the way load_index does: in every cell its AABB covers (x 3300..4300 cm: cell 1 only).
        ix.grid.entry((1, 0)).or_default().push(0);
        let p = [3000.0, 1600.0, 0.0]; // cell 0, 3 m from the room's west wall
        assert!(ix.containing(p, true, 0.0).is_empty(), "HL's padding alone (0): not wanted yet");
        assert_eq!(ix.containing(p, true, 500.0), vec![0], "5 m preload: wanted from the next cell");
        assert!(ix.containing(p, true, 200.0).is_empty(), "2 m preload: still 3 m short");
        assert!(ix.containing(p, false, 500.0).is_empty(), "unpadded (the context test) ignores the preload");
    }

    #[test]
    fn tile_rules_follow_rooms_views_doors_and_brooms() {
        let deep = TileInputs { deep: true, pause: true, room_lod: Some(-1), ..Default::default() };
        assert_eq!(tile_rules(deep, true), (true, Some(-1)), "deep inside, no view: HL's cap and pause");
        assert_eq!(tile_rules(TileInputs { flying: true, ..deep }, true), (false, None), "render-139: never under a broom");
        assert_eq!(tile_rules(TileInputs { view: Some(Some(1)), ..deep }, true), (false, Some(1)), "a view volume's own cap replaces the room's");
        assert_eq!(tile_rules(TileInputs { door_open_out: true, ..deep }, true), (true, None), "open exterior door: drawn, still paused");
        assert_eq!(tile_rules(TileInputs { door_open_out: true, ..deep }, false), (true, Some(-1)));
        let shallow = TileInputs { deep: false, pause: true, room_lod: Some(-1), ..Default::default() };
        assert_eq!(tile_rules(shallow, true), (true, None), "the cap needs bPreventExteriorRendering");
        assert_eq!(tile_rules(TileInputs { view: Some(Some(-1)), ..shallow }, true), (true, None));
        assert_eq!(tile_rules(TileInputs::default(), true), (false, None), "outdoors");
    }

    #[test]
    fn paused_tiles_keep_their_tier_and_empty_ones_take_the_proxy() {
        assert_eq!(paused_tile_want(Some(TierKind::Detail), true), Some(TierKind::Detail));
        assert_eq!(paused_tile_want(Some(TierKind::Proxy), true), Some(TierKind::Proxy));
        assert_eq!(paused_tile_want(None, true), Some(TierKind::Proxy));
        assert_eq!(paused_tile_want(None, false), None, "OPENHL_VIEW_TILES=0");
    }

    /// RC24: an open door onto an undrawn far side is shut again, except in its doorway or while it
    /// is the view out being opened up.
    #[test]
    fn open_doors_onto_undrawn_areas_are_shut_again() {
        assert!(shut_again(true, true, 12.0, false), "NPC-opened door 12 m away, room unloaded");
        assert!(!shut_again(true, true, 2.0, false), "the player is in the doorway");
        assert!(!shut_again(false, true, 12.0, false), "far side drawn");
        assert!(!shut_again(true, false, 12.0, false), "already shut");
        assert!(!shut_again(true, true, 12.0, true), "exterior door being opened up as the view out");
    }

    /// v28: on a broom the camera's and the player's rooms stream (HL's mount rule wants none);
    /// on foot the camera's (the player's padded volumes count already); none while loading.
    #[test]
    fn lead_point_holds_while_nobody_can_move() {
        assert!(lead_held(Some(true)), "menus / loading screen: the placement is no heading");
        assert!(!lead_held(Some(false)), "in game: the estimate leads");
        assert!(!lead_held(None), "no loading screen (headless, tests): as before");
    }

    #[test]
    fn camera_rooms_follow_the_camera_and_the_flying_player() {
        let (cam, player) = (Some(Vec3::new(1.0, 2.0, 3.0)), Some(Vec3::new(4.0, 5.0, 6.0)));
        assert_eq!(camera_room_points(AreaContext::Flight, cam, player), vec![cam.unwrap(), player.unwrap()]);
        // render-139: the exterior cull never hides the world under a broom.
        assert!(may_hide_exterior(true, false, false, false));
        assert!(!may_hide_exterior(true, false, false, true));
        assert!(!may_hide_exterior(true, true, false, false) && !may_hide_exterior(true, false, true, false) && !may_hide_exterior(false, false, false, false));
        assert_eq!(camera_room_points(AreaContext::Exterior, cam, player), vec![cam.unwrap()]);
        assert_eq!(camera_room_points(AreaContext::DeepInterior, cam, player), vec![cam.unwrap()]);
        assert!(camera_room_points(AreaContext::Loading, cam, player).is_empty());
        assert_eq!(camera_room_points(AreaContext::Flight, None, player), vec![player.unwrap()]);
    }
}
