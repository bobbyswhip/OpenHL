//! Headless world collision (M3): the static colliders of the converted world
//! (docs/design/M2.5-world-format.md) for the regions around given points, with
//! no renderer and no asset server. Used by `openhl-server` and headless bots.
//!
//! Same data and rules as the client's tier loader (`client/src/world/tier.rs`):
//! - per region, the **detail** tier; a region counts as near when the distance
//!   from a focus point to its bounds (overland tiles: their World Composition grid
//!   cell) is within [`CollisionSettings::radius_m`];
//! - per instance with `collision: true` and a sidecar `collision` object:
//!   the sidecar's simple shapes baked at the instance scale (the client's own
//!   [`colliders::build`], shared verbatim), or, with `use_trimesh`, a trimesh of
//!   the mesh glb's lowest-detail LOD nodes (instance scale applied by avian).
//!
//! - (M4b) the tier's landscape (`terrain.json`): one heightfield per component (a
//!   trimesh where UE's visibility layer cuts holes), as the client's terrain module.
//!
//! Known gap vs the client: water volumes are not loaded.
//!
//! Loading runs on [`CollisionSettings::loader_threads`] background threads, nearest region
//! first (the queue is re-scored against the focus points 4x a second);
//! [`CollisionStreamPlugin`] spawns the results a chunk per frame and despawns regions nobody
//! is near any more.

// The client's collider baking, compiled here unchanged so server, bots and the
// windowed client build byte-identical shapes. (Moving the file into `shared`
// would touch the client's world module while it is being worked on; this keeps
// the change additive.)
#[path = "../../client/src/world/colliders.rs"]
pub mod colliders;

// The exporter's permanent-boundary / run-time-gate / light-card rules (`hlassets::decode::gates`,
// std only), compiled here unchanged: caches exported before them still hold those colliders, and
// server, bots and client must drop the same ones (docs/design/asset-gaps.md, "Invisible walls").
#[path = "../../hlassets/src/decode/gates.rs"]
pub mod gates;

use std::{
    collections::{HashMap, HashSet},
    path::{Component as PathComponent, Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{Receiver, channel},
    },
    time::Instant,
};

use avian3d::prelude::*;
use bevy::prelude::*;
use serde::Deserialize;
use serde_json::Value;

use colliders::{Shape, ShapeCounts};

// `movement` (always built) names the blocker layer bit too.
const _: () = assert!(colliders::BLOCKER_LAYER == crate::movement::BLOCKER_LAYER);

// ---------------------------------------------------------------------------
// world.json index
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct WorldJson {
    #[serde(default)]
    origin_ue_cm: Option<Vec<f32>>,
    #[serde(default)]
    player_start: Option<Vec<f32>>,
    regions: Vec<RegionJson>,
}

#[derive(Deserialize)]
struct BoundsJson {
    min: [f32; 3],
    max: [f32; 3],
}

#[derive(Deserialize)]
struct RegionJson {
    key: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    always_loaded: bool,
    #[serde(default)]
    bounds: Option<BoundsJson>,
    #[serde(default)]
    tiers: HashMap<String, Option<String>>,
    #[serde(default)]
    hl: Option<Value>,
}

/// One world.json region, reduced to what collision and interest management need.
#[derive(Clone, Debug)]
pub struct Region {
    pub key: String,
    pub kind: String,
    pub always_loaded: bool,
    /// Streaming bounds (Bevy space): overland tiles use their grid cell.
    pub bounds: Option<(Vec3, Vec3)>,
    /// Detail tier dir (absolute), if the region has one.
    pub detail: Option<PathBuf>,
}

impl Region {
    /// Regions that are not a place you stand in (sky, vista, water, the castle shell).
    pub fn is_backdrop(&self) -> bool {
        matches!(self.kind.as_str(), "global" | "shell")
    }

    /// HL's per-meal food levels (`SUB_Meal_<meal>_<place>`), streamed by meal time.
    pub fn is_scheduled_food(&self) -> bool {
        self.key.to_ascii_lowercase().starts_with("sub_meal_")
    }

    /// The server's collision loader streams this region near a player (in any season: a variant
    /// region only while its season is active, [`season_region_active`]).
    pub fn server_streams(&self) -> bool {
        self.detail.is_some() && self.bounds.is_some() && colliders::server_collides(&self.kind, true) && !self.is_scheduled_food()
    }
}

/// Parsed world.json.
#[derive(Clone, Debug)]
pub struct WorldIndex {
    pub dir: PathBuf,
    pub regions: Vec<Region>,
    /// (feet, Bevy yaw) from world.json `player_start`.
    pub player_start: Option<(Vec3, f32)>,
    /// UE world position (cm) of our origin: Bevy = (ue.x, ue.z, ue.y) - origin, x 0.01.
    pub origin_ue_cm: [f32; 3],
}

/// Distance from `p` to an AABB (0 inside).
pub fn aabb_dist(p: Vec3, b: (Vec3, Vec3)) -> f32 {
    (b.0 - p).max(p - b.1).max(Vec3::ZERO).length()
}

/// Gap between two AABBs (0 when they overlap).
pub fn aabb_gap(a: (Vec3, Vec3), b: (Vec3, Vec3)) -> f32 {
    (b.0 - a.1).max(a.0 - b.1).max(Vec3::ZERO).length()
}

/// world.json / level.json `player_start` → (feet, Bevy yaw); same maths as the client.
pub fn player_start(p: &[f32]) -> Option<(Vec3, f32)> {
    if p.len() < 3 {
        return None;
    }
    // yaw_deg is a glb-space rotation about +Y; the unrotated facing is +X.
    let yaw = p.get(3).copied().unwrap_or(0.0).to_radians();
    let fwd = Vec3::new(yaw.cos(), 0.0, -yaw.sin());
    Some((Vec3::new(p[0], p[1], p[2]), f32::atan2(-fwd.x, -fwd.z)))
}

impl WorldIndex {
    /// `dir` holds world.json.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("world.json");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let w: WorldJson = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let origin = w
            .origin_ue_cm
            .as_deref()
            .filter(|o| o.len() >= 3)
            .map_or([354430.0, -443246.0, -83000.0], |o| [o[0], o[1], o[2]]);
        // Collision dungeon-1: hallways whose vault room this world builds are never sealed.
        colliders::register_vault_hosts(colliders::vault_hosts(w.regions.iter().map(|r| r.hl.as_ref())));
        let regions = w
            .regions
            .into_iter()
            .map(|r| {
                let grid = grid_bounds(r.hl.as_ref(), origin);
                let geo = r.bounds.as_ref().map(|b| {
                    let (a, c) = (Vec3::from(b.min), Vec3::from(b.max));
                    (a.min(c), a.max(c))
                });
                Region {
                    bounds: if r.kind == "overland_tile" { grid.or(geo) } else { geo },
                    detail: r.tiers.get("detail").cloned().flatten().map(|d| normalize(&dir.join(d))),
                    key: r.key,
                    kind: r.kind,
                    always_loaded: r.always_loaded,
                }
            })
            .collect();
        Ok(Self {
            dir: dir.to_path_buf(),
            regions,
            player_start: w.player_start.as_deref().and_then(player_start),
            origin_ue_cm: origin,
        })
    }

    /// The region a point is "in" for interest management: the smallest
    /// non-backdrop region whose bounds contain it, else the nearest one.
    pub fn cell_at(&self, p: Vec3) -> Option<usize> {
        let vol = |b: (Vec3, Vec3)| (b.1 - b.0).max(Vec3::splat(0.01)).element_product();
        let places = || self.regions.iter().enumerate().filter(|(_, r)| !r.is_backdrop()).filter_map(|(i, r)| Some((i, r.bounds?)));
        places()
            .filter(|(_, b)| aabb_dist(p, *b) == 0.0)
            .min_by(|a, b| vol(a.1).total_cmp(&vol(b.1)))
            .or_else(|| places().min_by(|a, b| aabb_dist(p, a.1).total_cmp(&aabb_dist(p, b.1))))
            .map(|(i, _)| i)
    }

    /// Non-backdrop regions whose bounds come within `gap_m` of region `i`'s (incl. `i`).
    pub fn neighbours(&self, i: usize, gap_m: f32) -> Vec<usize> {
        let Some(bi) = self.regions.get(i).and_then(|r| r.bounds) else { return vec![i] };
        self.regions
            .iter()
            .enumerate()
            .filter(|(j, r)| *j == i || (!r.is_backdrop() && r.bounds.is_some_and(|bj| aabb_gap(bi, bj) <= gap_m)))
            .map(|(j, _)| j)
            .collect()
    }
}

/// Overland tile grid cell (`hl.level_bounds_ue_cm`) in Bevy space.
fn grid_bounds(hl: Option<&Value>, origin: [f32; 3]) -> Option<(Vec3, Vec3)> {
    let b = hl?.get("level_bounds_ue_cm")?;
    let v = |k: &str| -> Option<Vec3> {
        let a = b.get(k)?.as_array()?;
        let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
        // glTF = (ue.x, ue.z, ue.y) * 0.01, relative to the origin.
        Some(Vec3::new(f(0)? - origin[0], f(2)? - origin[2], f(1)? - origin[1]) * 0.01)
    };
    let (a, c) = (v("min")?, v("max")?);
    Some((a.min(c), a.max(c)))
}

/// Lexical `..` / `.` resolution (the tier paths are relative to world.json).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            PathComponent::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            PathComponent::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tier → colliders
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LevelJson {
    #[serde(default)]
    meshes: HashMap<String, MeshRef>,
    #[serde(default)]
    instances: Vec<InstanceJson>,
    #[serde(default)]
    asset_root: Option<String>,
    /// HL's invisible player blockers ([`colliders::blocker`]; GATHER_VERSION 3 exports).
    #[serde(default)]
    blockers: Vec<Value>,
}

/// Drops what [`gates`] says never collides from a parsed level.json: run-time gate blockers and
/// [`gates::record_never_collides`] instances (light-blocker cards, portrait passages, VT path
/// ribbons; no-ops on caches exported with the rules). The client applies the same rule
/// (`world::tier::drop_gated`). Returns how many.
fn drop_gated(json: &mut LevelJson) -> usize {
    let before = json.blockers.len();
    json.blockers.retain(|b| {
        let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("");
        gates::blocker_record_gate(s("source"), s("class")).is_none()
    });
    let mut n = before - json.blockers.len();
    for inst in json.instances.iter_mut().filter(|i| i.collision) {
        if gates::record_never_collides(&inst.source, json.meshes.get(&inst.mesh).map_or("", |m| m.path.as_str())) {
            inst.collision = false;
            n += inst.transforms.len();
        }
    }
    n
}

#[derive(Deserialize)]
struct MeshRef {
    glb: String,
    #[serde(default)]
    sidecar: Option<String>,
    /// HL mesh package path (`/Engine/BasicShapes/Plane`): [`gates::record_is_lighting_card`].
    #[serde(default)]
    path: String,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct InstanceJson {
    mesh: String,
    transforms: Vec<Vec<f32>>,
    #[serde(default = "yes")]
    collision: bool,
    /// `level:actor.component` ([`gates`]).
    #[serde(default)]
    source: String,
    /// HL `SeasonSelectorComponent`: the seasons this part exists in (absent = all).
    #[serde(default)]
    seasons_only: Option<Vec<String>>,
}

/// HL's default look (no calendar yet): spring selectors, no variant regions. Clients without a
/// season (no server sync, no preview) build exactly that (`client::world::seasons`).
pub const COLLISION_SEASON: &str = "spring";

/// M02 (upgrade checklist): the season whose content collides, process-wide. It must be the
/// season the clients build, or a player predicts against a world the server doesn't simulate
/// (the M3 join rollback storm had a Christmas-decoration variant colliding on the server only).
/// The server sets it from its calendar (`server::seasons`) and replicates the same value
/// (`net::SeasonSync`); a client sets it from what it builds. HL index: 0 = default look
/// (spring selectors, no variant regions), fall 1, winter 2, spring 3, summer 4.
static ACTIVE_SEASON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// 0 none, 1 Halloween, 2 Christmas.
static ACTIVE_HOLIDAY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Sets the active season / holiday (see [`ACTIVE_SEASON`]). Tiers loaded from now on use it
/// (as the client's selectors); variant regions follow at the next collision wants pass.
pub fn set_active_season(season: u8, holiday: u8) {
    ACTIVE_SEASON.store(season.min(4), std::sync::atomic::Ordering::Relaxed);
    ACTIVE_HOLIDAY.store(holiday.min(2), std::sync::atomic::Ordering::Relaxed);
}

/// HL season index → name (`fall`/`winter`/`spring`/`summer`; 0 = the default, spring).
pub fn season_name(ix: u8) -> &'static str {
    match ix {
        1 => "fall",
        2 => "winter",
        4 => "summer",
        _ => COLLISION_SEASON,
    }
}

/// Name → HL season index.
pub fn season_index(name: &str) -> Option<u8> {
    Some(match name.to_ascii_lowercase().as_str() {
        "fall" | "autumn" => 1,
        "winter" => 2,
        "spring" => 3,
        "summer" => 4,
        _ => return None,
    })
}

/// Holiday name → index (0 none, 1 Halloween, 2 Christmas).
pub fn holiday_index(name: &str) -> u8 {
    match name.to_ascii_lowercase().as_str() {
        "halloween" => 1,
        "christmas" => 2,
        _ => 0,
    }
}

fn holiday_name(ix: u8) -> Option<&'static str> {
    match ix {
        1 => Some("halloween"),
        2 => Some("christmas"),
        _ => None,
    }
}

/// The calendar rule (M4d): meteorological seasons, Halloween 20 Oct–1 Nov, Christmas
/// 10 Dec–6 Jan (`month` 1..=12) → (HL season index, holiday index).
pub fn calendar(month: u32, day: u32) -> (u8, u8) {
    let season = match month {
        3..=5 => 3,
        6..=8 => 4,
        9..=11 => 1,
        _ => 2,
    };
    let holiday = match (month, day) {
        (10, 20..) | (11, 1) => 1,
        (12, 10..) | (1, ..=6) => 2,
        _ => 0,
    };
    (season, holiday)
}

/// (month 1..=12, day 1..=31) of a UNIX time, UTC (Howard Hinnant's civil-from-days): the date
/// [`calendar`] is evaluated for, on the server and in a client's guess before its `SeasonSync`.
pub fn utc_month_day(unix: i64) -> (u32, u32) {
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (m, d)
}

/// The season name selector parts are evaluated for right now.
pub fn collision_season() -> &'static str {
    season_name(ACTIVE_SEASON.load(std::sync::atomic::Ordering::Relaxed))
}

/// `<region>@<season|holiday>` variant regions (world.json kinds `seasonal` / `holiday`).
pub fn is_season_variant(kind: &str) -> bool {
    matches!(kind, "seasonal" | "holiday")
}

/// M02: does region (`kind`, `key`) belong to the active seasonal look? Ordinary regions always;
/// a variant region only when its `@<name>` is the active season or holiday — the client's own
/// rule (`client::world::seasons::want_for`), and never under the default look.
pub fn season_region_active(kind: &str, key: &str) -> bool {
    variant_active(kind, key, ACTIVE_SEASON.load(std::sync::atomic::Ordering::Relaxed), ACTIVE_HOLIDAY.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`season_region_active`] for an explicit season / holiday index.
fn variant_active(kind: &str, key: &str, season: u8, holiday: u8) -> bool {
    if !is_season_variant(kind) {
        return true;
    }
    if season == 0 {
        return false;
    }
    let Some((_, tag)) = key.rsplit_once('@') else { return false };
    tag.eq_ignore_ascii_case(season_name(season)) || holiday_name(holiday).is_some_and(|h| tag.eq_ignore_ascii_case(h))
}

/// Mirrors `client::world::tier::InstanceJson::in_season` (incl. its `OPENHL_SEASON_SELECTORS=0`
/// A/B switch) for [`collision_season`].
fn in_collision_season(seasons_only: Option<&Vec<String>>) -> bool {
    static SELECTORS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*SELECTORS.get_or_init(|| std::env::var("OPENHL_SEASON_SELECTORS").map_or(true, |v| v != "0")) {
        return true;
    }
    let season = collision_season();
    seasons_only.is_none_or(|s| s.iter().any(|x| x == season))
}

/// Collision part of a mesh sidecar.
#[derive(Default)]
struct MeshCol {
    has_collision: bool,
    use_trimesh: bool,
    /// A decorative trimesh fallback ([`colliders::decorative_trimesh`]) or one HL gives no pawn collision
    /// ([`colliders::no_simple_collision`]): pawns don't collide.
    decorative: bool,
    shapes: Vec<Shape>,
    /// Built lazily (use_trimesh only); `Some(None)` = build failed.
    trimesh: Option<Option<Collider>>,
    /// Baked simple colliders by quantised scale.
    simple: HashMap<[i32; 3], Option<Collider>>,
    /// rc117: the last tier build that used it ([`MeshCache`]'s clock) and the approximate bytes of
    /// its built colliders ([`collider_bytes`]), for [`mesh_cache_mb`].
    used: u64,
    bytes: usize,
}

/// Per-mesh cache shared by all tiers (mesh keys are unique across the world pool), and a clock
/// counting the tier builds (rc117: the least recently used meshes go over [`mesh_cache_mb`]).
#[derive(Default)]
pub struct MeshCache(HashMap<String, MeshCol>, u64);

/// rc117: a loader thread's mesh cache keeps at most this much built collision (MB): the meshes no
/// tier used for longest go first (a mesh needed again is rebuilt from its glb on the loader
/// thread). Unbounded, it held every colliding mesh of every area visited, once per loader thread.
/// `OPENHL_WORLDCOL_MESH_MB=<n>` (0 = unbounded, as before).
fn mesh_cache_mb() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WORLDCOL_MESH_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(MESH_MB_DEFAULT))
}
const MESH_MB_DEFAULT: usize = 128;

impl MeshCache {
    /// Drops the least recently used meshes over `max_bytes` (0 = none); the meshes the last tier
    /// build used are kept whatever they hold.
    fn trim(&mut self, max_bytes: usize) {
        if max_bytes == 0 {
            return;
        }
        let now = self.1;
        let items: Vec<(&str, u64, usize, bool)> = self.0.iter().map(|(k, m)| (k.as_str(), m.used, m.bytes, m.used == now)).collect();
        let gone: Vec<String> = kept_to_evict(&items, usize::MAX, max_bytes).into_iter().map(str::to_owned).collect();
        for k in gone {
            self.0.remove(&k);
        }
    }
}

/// What one tier produced.
#[derive(Default, Debug, Clone)]
pub struct TierColStats {
    pub bodies: usize,
    pub trimesh_instances: usize,
    pub trimesh_meshes: usize,
    pub trimesh_failed: usize,
    pub shapes: ShapeCounts,
    pub no_collision: usize,
    /// Instances of decorative trimesh fallbacks left out ([`colliders::decorative_trimesh`]).
    pub decorative: usize,
    /// Instances an objects.json moving part takes over ([`claimed_level_instances`]): the
    /// behaviour that moves them owns their collision.
    pub claimed: usize,
    /// M4b: landscape components (heightfields / holed trimeshes).
    pub terrain_components: usize,
    /// Gate blockers and light-card instances left out ([`drop_gated`]).
    pub gated: usize,
    /// HL's invisible player blockers (level.json `blockers`, [`colliders::blocker`]): the last
    /// `blockers` colliders [`build_tier_colliders_from`] returns.
    pub blockers: usize,
    pub warnings: Vec<String>,
    pub ms: f32,
    /// rc117: approximate heap bytes of the colliders built ([`collider_bytes`]), for the kept-build
    /// budget ([`keep_mb`]).
    pub bytes: usize,
    /// rc154: wall time spent reading the tier's files (level.json, sidecars, glbs) and the bytes read: a build that
    /// takes far longer than its CPU time is waiting on these.
    pub read_ms: f32,
    pub read_bytes: u64,
}

impl TierColStats {
    /// Index of the first invisible blocker in a build's `n` colliders (`n`: none). Blockers go on
    /// [`colliders::blocker_layers`]; everything before them is ordinary static world.
    pub fn first_blocker(&self, n: usize) -> usize {
        n.saturating_sub(self.blockers)
    }
}

/// HL's `BP_Door_Template` with `UseDoorFrame = false` (frameless doors: 35 in rt_v14, among them
/// padlocked ones like the North Hall's, DADA 1's and the School Dungeon's) turns its `DoorMesh`
/// a quarter turn in its construction script, which the exported component transform doesn't
/// carry: the exported leaf lies 90° off its doorway, i.e. it stood wide open at rest (RC27
/// playtest: "Alohomora-locked doors are open by default" — shut and blocking, but drawn open).
/// Measured against the level's doorway meshes, every frameless door's closed leaf is the exported
/// one turned +90° about +Y (Bevy); framed doors are already closed. `params`: the object's
/// `params`. `Some(rotation)` to apply to the leaf's rotation relative to the door's root.
pub fn door_leaf_closed_fix(params: Option<&Value>) -> Option<Quat> {
    // rc90: an export that already turned every door (`params.door.native_turn`, hlassets
    // `gates::door_native_rotator`: ADoor's own quarter turn on leaf and frame) needs no fix.
    if params?.pointer("/door/native_turn").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let frameless = params?.pointer("/hl/UseDoorFrame").and_then(Value::as_bool) == Some(false);
    frameless.then(|| Quat::from_rotation_y(std::f32::consts::FRAC_PI_2))
}

/// The leaf's closed world transform: `leaf` (world, as exported) turned by `fix` about its own
/// pivot in the door root's space (`root`, world) — UE's relative-rotation change.
pub fn door_leaf_closed_world(root: &Transform, leaf: &Transform, fix: Quat) -> Transform {
    let mut local = Transform::from_matrix(root.to_matrix().inverse() * leaf.to_matrix());
    local.rotation = (fix * local.rotation).normalize();
    Transform::from_matrix(root.to_matrix() * local.to_matrix())
}

/// One door object of a region's `objects.json` (family `door`): what the server's locked-door
/// blocker (`server::doors`) and a headless bot's mirror of it (`client::net::bot`) build from.
#[cfg(feature = "net")]
#[derive(Clone, Debug)]
pub struct DoorDef {
    pub id: String,
    pub pos: Vec3,
    /// HL `PadlockComponent` that starts locked: `Some(level)` (Alohomora tier, `None` = needs a
    /// key) — `locks::initial_lock`.
    pub lock: Option<Option<u8>>,
    /// The leaf's sidecar and closed world transform (blocks while locked).
    pub leaf: Option<(PathBuf, Transform)>,
}

/// The doors of the region tier in `dir`, from its parsed `objects.json` (`v`).
#[cfg(feature = "net")]
pub fn door_defs(dir: &Path, v: &Value) -> Vec<DoorDef> {
    let root = dir.join(v.get("asset_root").and_then(Value::as_str).unwrap_or("../../.."));
    v.get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| o.get("family").and_then(Value::as_str) == Some("door"))
        .filter_map(|o| {
            let id = o.get("id")?.as_str()?.to_owned();
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
            let pos = Vec3::new(f(0)?, f(1)?, f(2)?);
            // The leaf part (`params.door.leaf`, HL's `DoorMesh` by default) at its closed pose.
            let leaf_name = o.pointer("/params/door/leaf").and_then(Value::as_str).unwrap_or("DoorMesh");
            let door_tf = parse_tf(&t.iter().filter_map(|x| x.as_f64().map(|x| x as f32)).collect::<Vec<_>>());
            let fix = door_leaf_closed_fix(o.get("params"));
            let leaf = o.get("parts").and_then(Value::as_array).and_then(|ps| ps.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(leaf_name))).and_then(|p| {
                let mesh = p.get("mesh")?.as_str()?;
                let t: Vec<f32> = p.get("t")?.as_array()?.iter().filter_map(|x| x.as_f64().map(|x| x as f32)).collect();
                let mut tf = parse_tf(&t)?;
                // Frameless doors: the closed leaf (the blocker must stand where the client draws it).
                if let (Some(fix), Some(door)) = (fix, door_tf) {
                    tf = door_leaf_closed_world(&door, &tf, fix);
                }
                Some((root.join("meshes").join(format!("{mesh}.json")), tf))
            });
            Some(DoorDef { id, pos, lock: crate::locks::initial_lock(o.get("params")), leaf })
        })
        .collect()
}

pub fn parse_tf(t: &[f32]) -> Option<Transform> {
    if t.len() < 7 || t.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let q = Quat::from_xyzw(t[3], t[4], t[5], t[6]);
    let rotation = if q.length_squared() > 1e-8 { q.normalize() } else { Quat::IDENTITY };
    let scale = if t.len() >= 10 { Vec3::new(t[7], t[8], t[9]) } else { Vec3::ONE };
    Some(Transform { translation: Vec3::new(t[0], t[1], t[2]), rotation, scale })
}

fn quant(s: Vec3) -> [i32; 3] {
    let q = |x: f32| (x * 1000.0).round() as i32;
    [q(s.x), q(s.y), q(s.z)]
}

fn read_sidecar(path: &Path, warnings: &mut Vec<String>) -> MeshCol {
    let v: Value = match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("sidecar {}: {e}", path.display()));
            return MeshCol::default();
        }
    };
    let mut m = MeshCol::default();
    if let Some(c) = v.get("collision").filter(|c| c.is_object()) {
        m.has_collision = true;
        m.use_trimesh = c.get("use_trimesh").and_then(Value::as_bool).unwrap_or(false);
        for sh in c.get("shapes").and_then(Value::as_array).into_iter().flatten() {
            match Shape::parse(sh) {
                Ok(x) => m.shapes.push(x),
                Err(e) => warnings.push(format!("{}: {e}", path.display())),
            }
        }
        if colliders::never_collides(v.get("path").and_then(Value::as_str).unwrap_or("")) {
            m.has_collision = false;
        }
        if m.use_trimesh && m.shapes.is_empty() && (colliders::decorative_trimesh(v.get("path").and_then(Value::as_str).unwrap_or("")) || colliders::no_simple_collision(c)) {
            m.has_collision = false;
            m.decorative = true;
        }
    }
    m
}

/// `_LOD<n>` suffix of a node or mesh name (same rule as the client).
fn lod_of(name: &str) -> Option<u32> {
    let i = name.to_ascii_uppercase().rfind("_LOD")?;
    name[i + 4..].parse().ok()
}

/// Vertices + triangles of the glb's lowest-detail LOD nodes, in mesh-local space.
pub fn glb_trimesh_data(path: &Path) -> Result<(Vec<Vec3>, Vec<[u32; 3]>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    glb_trimesh_from(path, &bytes)
}

/// [`glb_trimesh_data`] of a glb already read.
fn glb_trimesh_from(path: &Path, bytes: &[u8]) -> Result<(Vec<Vec3>, Vec<[u32; 3]>), String> {
    let g = gltf::Gltf::from_slice(bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let blob = g.blob.as_deref();
    let doc = &g.document;
    // Walk from the scene roots (or every parentless node), accumulating transforms.
    let children: HashSet<usize> = doc.nodes().flat_map(|n| n.children().map(|c| c.index())).collect();
    let mut stack: Vec<(gltf::Node, Mat4, Option<u32>)> =
        doc.nodes().filter(|n| !children.contains(&n.index())).map(|n| (n, Mat4::IDENTITY, None)).collect();
    let mut found: Vec<(u32, Mat4, gltf::Mesh)> = vec![];
    while let Some((n, parent, lod)) = stack.pop() {
        let tf = parent * Mat4::from_cols_array_2d(&n.transform().matrix());
        let lod = lod.or_else(|| n.name().and_then(lod_of));
        if let Some(m) = n.mesh() {
            found.push((lod.or_else(|| m.name().and_then(lod_of)).unwrap_or(0), tf, m));
        }
        for c in n.children() {
            stack.push((c, tf, lod));
        }
    }
    let max_lod = found.iter().map(|f| f.0).max().unwrap_or(0);
    let (mut verts, mut tris) = (Vec::<Vec3>::new(), Vec::<[u32; 3]>::new());
    for (_, tf, m) in found.iter().filter(|f| f.0 == max_lod) {
        for p in m.primitives().filter(|p| p.mode() == gltf::mesh::Mode::Triangles) {
            let r = p.reader(|b| match b.source() {
                gltf::buffer::Source::Bin => blob,
                gltf::buffer::Source::Uri(_) => None,
            });
            let Some(pos) = r.read_positions() else { continue };
            let base = verts.len() as u32;
            let n0 = verts.len();
            verts.extend(pos.map(|p| tf.transform_point3(Vec3::from(p))));
            let n = (verts.len() - n0) as u32;
            let idx: Vec<u32> = match r.read_indices() {
                Some(i) => i.into_u32().collect(),
                None => (0..n).collect(),
            };
            tris.extend(idx.as_chunks::<3>().0.iter().filter(|t| t.iter().all(|x| *x < n)).map(|t| [base + t[0], base + t[1], base + t[2]]));
        }
    }
    Ok((verts, tris))
}

/// The collision of one pooled mesh for an object part the tier doesn't carry (the Grand
/// Staircase's `_COL` proxies, docs/design/ambient-life.md): the sidecar's simple shapes, else —
/// HL authors its `_COL` meshes complex-as-simple, so their sidecars read
/// `{"shapes": [], "use_trimesh": true}` — the glb's trimesh. Built once per mesh and placed per
/// instance with [`place_proxy`]; server (`server::ambient`) and client (`objects::behave`) go
/// through the same two functions, so the predicted body and the server collide alike.
#[derive(Clone)]
pub enum MeshProxy {
    Shapes(Vec<Shape>),
    /// Unit-scale base trimesh (mesh-local space).
    Trimesh(Collider),
}

/// Reads a mesh's collision for [`place_proxy`]. `None`: the mesh has no collision at all (no
/// `collision` block, an editor mesh, a decorative trimesh, or a glb that yields no triangles).
/// Paths are absolute; `src` materialises missing files (direct world).
pub fn mesh_proxy(sidecar: &Path, glb: &Path, src: Option<&dyn TierSource>) -> Option<MeshProxy> {
    if let Some(s) = src
        && !sidecar.is_file()
        && let Err(e) = s.ensure_mesh(sidecar)
    {
        warn!("worldcol: materialising {}: {e}", sidecar.display());
    }
    let mut warnings = vec![];
    let mc = read_sidecar(sidecar, &mut warnings);
    if !mc.has_collision {
        return None;
    }
    if !mc.shapes.is_empty() {
        return Some(MeshProxy::Shapes(mc.shapes));
    }
    if !mc.use_trimesh {
        return None;
    }
    if let Some(s) = src
        && !glb.is_file()
        && let Err(e) = s.ensure_mesh(glb)
    {
        warn!("worldcol: materialising {}: {e}", glb.display());
    }
    let (v, i) = glb_trimesh_data(glb).map_err(|e| warn!("worldcol: {e}")).ok()?;
    colliders::trimesh(v, i).map(MeshProxy::Trimesh)
}

/// A base trimesh with `scale` baked into its vertices, as a unit-scale collider:
/// [`colliders::scale_trimesh`], the one bake both tier loaders use (signed: a mirrored instance
/// collides where the renderer draws it).
pub fn scaled_trimesh(base: &Collider, scale: Vec3) -> Collider {
    colliders::scale_trimesh(base, scale)
}

/// `proxy` placed at `tf`: the instance scale is baked into the collider and the returned
/// transform carries rotation + translation only (avian scales a compound's children along their
/// own axes, which is wrong under a rotated, non-uniformly scaled child).
pub fn place_proxy(proxy: &MeshProxy, tf: Transform) -> Option<(Collider, Transform)> {
    let placed = Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE };
    match proxy {
        MeshProxy::Shapes(shapes) => {
            let (c, _) = colliders::build(shapes, tf.scale);
            Some((c?, placed))
        }
        MeshProxy::Trimesh(base) => Some((scaled_trimesh(base, tf.scale), placed)),
    }
}

/// [`mesh_proxy`] + [`place_proxy`] for one instance.
pub fn mesh_collider(sidecar: &Path, glb: &Path, tf: Transform, src: Option<&dyn TierSource>) -> Option<(Collider, Transform)> {
    place_proxy(&mesh_proxy(sidecar, glb, src)?, tf)
}

/// Test fixtures shared by the server's and the client's collision tests (a pooled mesh is a glb
/// plus a sidecar; these make the smallest real ones).
#[doc(hidden)]
pub mod fixtures {
    /// A valid binary glTF holding one node + mesh: a horizontal quad `half` m each way at y 0
    /// (two triangles, u32 indices) — what a `_COL` tread looks like to [`super::glb_trimesh_data`].
    pub fn quad_glb(half: f32) -> Vec<u8> {
        let mut bin = Vec::new();
        for (x, z) in [(-half, -half), (half, -half), (half, half), (-half, half)] {
            for f in [x, 0.0f32, z] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        for i in [0u32, 1, 2, 0, 2, 3] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let json = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0,"name":"SM_Quad"}}],"#,
                r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"mode":4}}]}}],"#,
                r#""accessors":[{{"bufferView":0,"componentType":5126,"count":4,"type":"VEC3","min":[{n},0,{n}],"max":[{h},0,{h}]}},"#,
                r#"{{"bufferView":1,"componentType":5125,"count":6,"type":"SCALAR"}}],"#,
                r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":48}},{{"buffer":0,"byteOffset":48,"byteLength":24}}],"#,
                r#""buffers":[{{"byteLength":72}}]}}"#
            ),
            n = -half,
            h = half
        );
        let mut json = json.into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&((12 + 8 + json.len() + 8 + bin.len()) as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    /// The sidecar HL's `_COL` meshes export with (complex-as-simple: no simple shapes).
    pub fn trimesh_only_sidecar(path: &str) -> String {
        format!(r#"{{"path": "{path}", "bounds": {{"min": [-1, 0, -1], "max": [1, 0, 1]}}, "material_slots": [], "collision": {{"shapes": [], "use_trimesh": true}}}}"#)
    }
}

/// A door leaf's blocker: the sidecar's simple shapes only (no trimesh), scale baked, exactly what
/// the client's objects module builds for its leaf collider — so the server's locked-door
/// collider and the predicted one are the same shape (docs/design/asset-gaps.md "Doors").
pub fn mesh_shape_collider(sidecar: &Path, tf: Transform, src: Option<&dyn TierSource>) -> Option<(Collider, Transform)> {
    if let Some(s) = src
        && !sidecar.is_file()
        && let Err(e) = s.ensure_mesh(sidecar)
    {
        warn!("worldcol: materialising {}: {e}", sidecar.display());
    }
    let mut warnings = vec![];
    let mc = read_sidecar(sidecar, &mut warnings);
    if mc.shapes.is_empty() {
        return None;
    }
    let (c, _) = colliders::build(&mc.shapes, tf.scale);
    Some((c?, Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE }))
}

/// Where tier files come from when they may not be on disk yet: the direct
/// runtime world (docs/design/runtime-assets.md) materialises a tier / a mesh
/// from the game on first use. The pre-exported cache needs none.
pub trait TierSource: Send + Sync + 'static {
    /// Make sure the tier in `dir` exists (its level.json).
    fn ensure_tier(&self, dir: &Path) -> Result<(), String>;
    /// Make sure a mesh file (glb / sidecar) the tier references exists.
    fn ensure_mesh(&self, path: &Path) -> Result<(), String>;
}

/// Builds every static collider of one tier dir. `cache` persists across tiers.
pub fn build_tier_colliders(tier_dir: &Path, cache: &mut MeshCache) -> Result<(Vec<(Collider, Transform)>, TierColStats), String> {
    build_tier_colliders_from(tier_dir, cache, None)
}

/// Level instances the tier's objects.json takes over, by mesh → quantised (cm) level positions:
/// parts that are `in_level` (their `level_t` is the level copy's transform), that **move**, and
/// that don't keep the tier's collider (`keep_collider`). Parity with the client's objects layer
/// (`client::objects::claim_new` despawns the tier's render copy *and* collider at `level_t`):
/// the behaviour that moves such a part owns its collision — the Grand Staircase's `_COL`
/// proxies (`server::ambient`, per landed section), door leaves (`server::doors`, while locked),
/// chest lids, swinging lights. RC22 (objects format 17 put the 134 stair proxies into level.json
/// as ordinary static instances): the server stood players on invisible, apart stairs the
/// predicting client had no collider for — a rollback storm, the body hovering under the steps
/// (`grounded=0`, vy −4…−6 m/s, position constant) for up to 25 s at a time.
pub fn claimed_level_instances(tier_dir: &Path) -> HashMap<String, HashSet<[i32; 3]>> {
    let mut out: HashMap<String, HashSet<[i32; 3]>> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(tier_dir.join("objects.json")) else { return out };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return out };
    for p in v.get("objects").and_then(Value::as_array).into_iter().flatten().filter_map(|o| o.get("parts").and_then(Value::as_array)).flatten() {
        let flag = |k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(false);
        if !flag("in_level") || !flag("moves") || flag("keep_collider") {
            continue;
        }
        let (Some(mesh), Some(lt)) = (p.get("mesh").and_then(Value::as_str), p.get("level_t").and_then(Value::as_array)) else { continue };
        let f: Vec<f32> = lt.iter().filter_map(Value::as_f64).map(|x| x as f32).collect();
        if let Some(tf) = parse_tf(&f) {
            out.entry(mesh.to_owned()).or_default().insert(quant_cm(tf.translation));
        }
    }
    out
}

/// A position to whole centimetres (level.json and `level_t` print the same export floats).
fn quant_cm(p: Vec3) -> [i32; 3] {
    [(p.x * 100.0).round() as i32, (p.y * 100.0).round() as i32, (p.z * 100.0).round() as i32]
}

/// The region key of a tier dir (`.../regions/<key>/<tier>`).
fn region_of_tier(tier_dir: &Path) -> String {
    tier_dir.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// [`build_tier_colliders`], materialising missing files through `src` first.
pub fn build_tier_colliders_from(
    tier_dir: &Path,
    cache: &mut MeshCache,
    src: Option<&dyn TierSource>,
) -> Result<(Vec<(Collider, Transform)>, TierColStats), String> {
    build_tier_colliders_with(tier_dir, cache, src, 1)
}

/// rc154: [`build_tier_colliders`] with the tier's new meshes read and built on `threads` threads first (their
/// sidecars, glbs and trimeshes: the file reads and the BVH builds); the colliders, their order, the stats and the
/// warnings are the same as one thread's. `threads` <= 1: one thread, as before. A dungeon world's build (server
/// `dungeons::start_build`) spent most of its wall time waiting on these reads while a game client on the same PC
/// loaded the same dungeon (rc154 notes).
pub fn build_tier_colliders_par(tier_dir: &Path, cache: &mut MeshCache, threads: usize) -> Result<(Vec<(Collider, Transform)>, TierColStats), String> {
    build_tier_colliders_with(tier_dir, cache, None, threads)
}

/// rc154: one new mesh read and built ahead of [`build_tier_colliders_with`]'s ordered pass: its sidecar (and that
/// read's warnings), its trimesh when the sidecar asks for one (`Err` = the warning the pass would have pushed), the
/// bytes and wall time of the reads.
struct Prebuilt {
    col: MeshCol,
    warnings: Vec<String>,
    trimesh: Option<Result<Option<Collider>, String>>,
    read_ms: f32,
    read_bytes: u64,
}

/// rc154: [`Prebuilt`] for `mesh`, made as the ordered pass makes it.
fn prebuild(mesh: &str, mref: &MeshRef, asset_dir: &Path) -> Prebuilt {
    let mut p = Prebuilt { col: MeshCol::default(), warnings: vec![], trimesh: None, read_ms: 0.0, read_bytes: 0 };
    if let Some(sc) = &mref.sidecar {
        let t = Instant::now();
        p.col = read_sidecar(&asset_dir.join(sc), &mut p.warnings);
        p.read_ms += t.elapsed().as_secs_f32() * 1000.0;
    }
    let mc = &p.col;
    if mc.has_collision && mc.use_trimesh {
        let glb = asset_dir.join(&mref.glb);
        let t = Instant::now();
        let bytes = std::fs::read(&glb).map_err(|e| format!("{}: {e}", glb.display()));
        p.read_ms += t.elapsed().as_secs_f32() * 1000.0;
        p.read_bytes += bytes.as_ref().map_or(0, |b| b.len() as u64);
        p.trimesh = Some(bytes.and_then(|b| glb_trimesh_from(&glb, &b)).map_err(|e| format!("mesh {mesh}: {e}")).map(|(v, i)| colliders::trimesh(v, i)));
    }
    p
}

/// rc154: [`prebuild`] of every mesh in `jobs` on `threads` scoped threads (each takes the next job in turn).
fn prebuild_all(jobs: &[(&str, &MeshRef)], asset_dir: &Path, threads: usize) -> HashMap<String, Prebuilt> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(HashMap::with_capacity(jobs.len()));
    std::thread::scope(|sc| {
        for _ in 0..threads.min(jobs.len()) {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((mesh, mref)) = jobs.get(i) else { break };
                    let p = prebuild(mesh, mref, asset_dir);
                    done.lock().unwrap_or_else(|e| e.into_inner()).insert((*mesh).to_owned(), p);
                }
            });
        }
    });
    done.into_inner().unwrap_or_else(|e| e.into_inner())
}

fn build_tier_colliders_with(
    tier_dir: &Path,
    cache: &mut MeshCache,
    src: Option<&dyn TierSource>,
    threads: usize,
) -> Result<(Vec<(Collider, Transform)>, TierColStats), String> {
    let t0 = Instant::now();
    if let Some(s) = src {
        s.ensure_tier(tier_dir)?;
    }
    // A mesh that can't be materialised is reported, never dropped silently (RC2: a v14 cache
    // with carried tiers and no mesh keys built 0 bodies with no error in the log).
    let need_errors = std::cell::RefCell::new(Vec::<String>::new());
    let need = |p: &Path| {
        if let Some(s) = src
            && !p.is_file()
            && let Err(e) = s.ensure_mesh(p)
        {
            need_errors.borrow_mut().push(format!("materialising {}: {e}", p.display()));
        }
    };
    let lj = tier_dir.join("level.json");
    let t_read = Instant::now();
    let text = std::fs::read_to_string(&lj).map_err(|e| format!("{}: {e}", lj.display()))?;
    let (mut read_ms, mut read_bytes) = (t_read.elapsed().as_secs_f32() * 1000.0, text.len() as u64);
    let mut json: LevelJson = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", lj.display()))?;
    let asset_dir = normalize(&json.asset_root.as_ref().map_or(tier_dir.to_path_buf(), |r| tier_dir.join(r)));
    let mut st = TierColStats::default();
    st.gated = drop_gated(&mut json);
    // Vault hallways end in an unbuilt vault: sealed (colliders::vault_seals; the client appends
    // the same blockers in `world::tier`).
    let seals = colliders::vault_seals(json.instances.iter().flat_map(|i| i.transforms.iter().filter_map(|t| parse_tf(t)).map(|tf| (i.source.as_str(), tf.translation, tf.rotation))), colliders::vault_built(&region_of_tier(tier_dir)));
    json.blockers.extend(seals);
    let mut out = vec![];
    // Trimeshes scaled here (this loader thread), once per mesh and scale in this tier: left to
    // avian, every instance's insert hook rebuilt its own scaled copy on the main thread while the
    // spawn commands applied (docs/design/transitions.md §6f). Tier-local, so the copies go with
    // the tier's colliders.
    let mut scaled_trimesh: HashMap<(String, [i32; 3]), Collider> = HashMap::new();
    let claimed = claimed_level_instances(tier_dir);
    cache.1 += 1;
    let clock = cache.1;
    // rc154: the new meshes read and built on `threads` threads (a `src` materialises files one at a time: none).
    let mut pre: HashMap<String, Prebuilt> = HashMap::new();
    if threads > 1 && src.is_none() {
        let mut seen = HashSet::new();
        let jobs: Vec<(&str, &MeshRef)> = json
            .instances
            .iter()
            .filter(|i| i.collision && in_collision_season(i.seasons_only.as_ref()) && !cache.0.contains_key(&i.mesh))
            .filter_map(|i| json.meshes.get(&i.mesh).map(|m| (i.mesh.as_str(), m)))
            .filter(|(k, _)| seen.insert(*k))
            .collect();
        pre = prebuild_all(&jobs, &asset_dir, threads);
    }
    for inst in &json.instances {
        if !inst.collision || !in_collision_season(inst.seasons_only.as_ref()) {
            st.no_collision += inst.transforms.len();
            continue;
        }
        let claimed_here = claimed.get(&inst.mesh);
        let Some(mref) = json.meshes.get(&inst.mesh) else { continue };
        if !cache.0.contains_key(&inst.mesh) {
            let col = match pre.get_mut(&inst.mesh) {
                Some(p) => {
                    st.warnings.append(&mut p.warnings);
                    read_ms += p.read_ms;
                    read_bytes += p.read_bytes;
                    std::mem::take(&mut p.col)
                }
                None => match &mref.sidecar {
                    Some(s) => {
                        need(&asset_dir.join(s));
                        let t = Instant::now();
                        let c = read_sidecar(&asset_dir.join(s), &mut st.warnings);
                        read_ms += t.elapsed().as_secs_f32() * 1000.0;
                        c
                    }
                    None => MeshCol::default(),
                },
            };
            cache.0.insert(inst.mesh.clone(), col);
        }
        let mc = cache.0.get_mut(&inst.mesh).expect("inserted above");
        mc.used = clock;
        if !mc.has_collision || (!mc.use_trimesh && mc.shapes.is_empty()) {
            if mc.decorative {
                st.decorative += inst.transforms.len();
            }
            st.no_collision += inst.transforms.len();
            continue;
        }
        if mc.use_trimesh && mc.trimesh.is_none() {
            let built = match pre.get_mut(&inst.mesh).and_then(|p| p.trimesh.take()) {
                Some(r) => r.map_err(|e| st.warnings.push(e)).ok().flatten(),
                None => {
                    need(&asset_dir.join(&mref.glb));
                    let glb = asset_dir.join(&mref.glb);
                    let t = Instant::now();
                    let bytes = std::fs::read(&glb).map_err(|e| format!("{}: {e}", glb.display()));
                    read_ms += t.elapsed().as_secs_f32() * 1000.0;
                    read_bytes += bytes.as_ref().map_or(0, |b| b.len() as u64);
                    bytes
                        .and_then(|b| glb_trimesh_from(&glb, &b))
                        .map_err(|e| st.warnings.push(format!("mesh {}: {e}", inst.mesh)))
                        .ok()
                        .and_then(|(v, i)| colliders::trimesh(v, i))
                }
            };
            if let Some(c) = &built {
                st.trimesh_meshes += 1;
                mc.bytes += collider_bytes(c, &mut HashSet::new());
            } else {
                st.trimesh_failed += 1;
            }
            mc.trimesh = Some(built);
        }
        for t in &inst.transforms {
            let Some(tf) = parse_tf(t) else { continue };
            // Taken over by an objects.json moving part: its behaviour owns the collision.
            if claimed_here.is_some_and(|s| s.contains(&quant_cm(tf.translation))) {
                st.claimed += 1;
                continue;
            }
            if mc.use_trimesh {
                if let Some(Some(col)) = &mc.trimesh {
                    // Signed bake (colliders::scale_trimesh): mirrored instances included.
                    let key = quant(tf.scale);
                    let c = if key == [1000, 1000, 1000] {
                        col.clone()
                    } else {
                        scaled_trimesh.entry((inst.mesh.clone(), key)).or_insert_with(|| colliders::scale_trimesh(col, tf.scale)).clone()
                    };
                    out.push((c, Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE }));
                    st.trimesh_instances += 1;
                }
            } else {
                let key = quant(tf.scale);
                if !mc.simple.contains_key(&key) {
                    let (c, n) = colliders::build(&mc.shapes, tf.scale);
                    st.shapes.add(&n);
                    mc.bytes += c.as_ref().map_or(0, |c| collider_bytes(c, &mut HashSet::new()));
                    mc.simple.insert(key, c);
                }
                if let Some(c) = mc.simple.get(&key).cloned().flatten() {
                    out.push((c, Transform { translation: tf.translation, rotation: tf.rotation, scale: Vec3::ONE }));
                }
            }
        }
    }
    // M4b: the tier's landscape (overland ground: without it nothing stands on the open world).
    let tj = tier_dir.join("terrain.json");
    if tj.is_file() {
        match terrain_colliders(&tj) {
            Ok(t) => {
                st.terrain_components += t.len();
                out.extend(t);
            }
            Err(e) => st.warnings.push(format!("{}: {e}", tj.display())),
        }
    }
    // HL's invisible player blockers: BlockingVolumes and `Collision_*_Player` invisible walls
    // (docs/design/asset-gaps.md, "Viaduct Courtyard lower terrace"), as the client builds them.
    // Last: the result's final `st.blockers` entries are these ([`TierColStats::first_blocker`]),
    // spawned on [`colliders::blocker_layers`] (characters only).
    for b in &json.blockers {
        match colliders::blocker(b) {
            Some(x) => {
                out.push(x);
                st.blockers += 1;
            }
            None => st.warnings.push(format!("blocker without a usable hull: {}", b.get("source").and_then(Value::as_str).unwrap_or("?"))),
        }
    }
    // First, so the log's first lines say why meshes are missing.
    st.warnings.splice(0..0, need_errors.into_inner());
    st.bodies = out.len();
    (st.read_ms, st.read_bytes) = (read_ms, read_bytes);
    cache.trim(mesh_cache_mb() * 1024 * 1024);
    let mut seen = HashSet::new();
    st.bytes = out.iter().map(|(c, _)| collider_bytes(c, &mut seen)).sum();
    st.ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok((out, st))
}

// ---------------------------------------------------------------------------
// Landscape (terrain.json, docs/design/M2.5-terrain-format.md)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct TerrainJson {
    format: u32,
    grid: TerrainGrid,
    heights_file: String,
    weights_file: String,
    layers: Vec<TerrainLayer>,
    components: Vec<TerrainComp>,
}

#[derive(Deserialize)]
struct TerrainGrid {
    quads: usize,
    verts: usize,
}

#[derive(Deserialize)]
struct TerrainLayer {
    kind: String,
}

#[derive(Deserialize)]
struct TerrainSpan {
    offset: u64,
    bytes: u64,
}

#[derive(Deserialize)]
struct TerrainWeights {
    offset: u64,
    bytes: u64,
    layers: Vec<usize>,
}

#[derive(Deserialize)]
struct TerrainComp {
    origin_m: [f64; 3],
    step_x_m: [f64; 3],
    step_y_m: [f64; 3],
    up_m: [f64; 3],
    heights: TerrainSpan,
    weights: TerrainWeights,
    #[serde(default)]
    holes: bool,
}

/// One static collider per landscape component, exactly as the client's terrain module
/// builds them (`client/src/terrain`: heightfield when axis-aligned without holes, else a
/// trimesh with UE's visibility-layer holes cut out).
pub fn terrain_colliders(file: &Path) -> Result<Vec<(Collider, Transform)>, String> {
    let dir = file.parent().ok_or("terrain.json has no parent dir")?;
    let json: TerrainJson = serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    if json.format != 1 {
        return Err(format!("terrain.json format {} (expected 1)", json.format));
    }
    let (q, v) = (json.grid.quads, json.grid.verts);
    if v != q + 1 || q == 0 {
        return Err("bad terrain grid".into());
    }
    let heights = std::fs::read(dir.join(&json.heights_file)).map_err(|e| format!("{}: {e}", json.heights_file))?;
    let vis = json.layers.iter().position(|l| l.kind == "visibility");
    let weights = if json.components.iter().any(|c| c.holes) && vis.is_some() { std::fs::read(dir.join(&json.weights_file)).ok() } else { None };
    let v3 = |a: [f64; 3]| Vec3::new(a[0] as f32, a[1] as f32, a[2] as f32);
    let mut out = Vec::with_capacity(json.components.len());
    for c in &json.components {
        let (a, b) = (c.heights.offset as usize, (c.heights.offset + c.heights.bytes) as usize);
        if b > heights.len() || b - a < v * v * 2 {
            continue;
        }
        let hb = &heights[a..b];
        let (sx, sy, up) = (v3(c.step_x_m), v3(c.step_y_m), v3(c.up_m));
        let pos: Vec<Vec3> = (0..v * v)
            .map(|i| {
                let h = u16::from_le_bytes([hb[i * 2], hb[i * 2 + 1]]) as f32;
                sx * (i % v) as f32 + sy * (i / v) as f32 + up * ((h - 32768.0) / 128.0)
            })
            .collect();
        // Holes: a quad goes when any corner is a hole vertex (weight >= 0.5), as the client.
        let hole: Option<Vec<bool>> = match (c.holes, vis, &weights) {
            (true, Some(vl), Some(wb)) => c.weights.layers.iter().position(|l| *l == vl).and_then(|k| {
                let start = c.weights.offset as usize + k * v * v;
                let w = wb.get(start..start + v * v)?;
                let _ = c.weights.bytes;
                Some((0..q * q).map(|i| {
                    let (x, y) = (i % q, i / q);
                    [w[y * v + x], w[y * v + x + 1], w[(y + 1) * v + x], w[(y + 1) * v + x + 1]].iter().any(|w| *w >= 128)
                }).collect())
            }),
            _ => None,
        };
        let origin = v3(c.origin_m);
        let aligned = sx.normalize_or_zero().dot(Vec3::X) > 0.9999 && sy.normalize_or_zero().dot(Vec3::Z) > 0.9999;
        if hole.is_none() && aligned {
            let hts: Vec<Vec<f32>> = (0..v).map(|x| (0..v).map(|y| pos[y * v + x].y).collect()).collect();
            let (size_x, size_z) = (sx.length() * q as f32, sy.length() * q as f32);
            out.push((Collider::heightfield(hts, Vec3::new(size_x, 1.0, size_z)), Transform::from_translation(origin + Vec3::new(size_x * 0.5, 0.0, size_z * 0.5))));
        } else {
            let flip = sx.cross(sy).dot(up) < 0.0;
            let mut tris = Vec::with_capacity(q * q * 2);
            for y in 0..q {
                for x in 0..q {
                    if hole.as_ref().is_some_and(|h| h[y * q + x]) {
                        continue;
                    }
                    let a = (y * v + x) as u32;
                    let (b, c2) = (a + 1, a + v as u32);
                    let d = c2 + 1;
                    if flip {
                        tris.extend([[a, c2, b], [b, c2, d]]);
                    } else {
                        tris.extend([[a, b, c2], [b, d, c2]]);
                    }
                }
            }
            if !tris.is_empty() {
                out.push((Collider::trimesh(pos, tris), Transform::from_translation(origin)));
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Terrain heights for the flight ground sense (WP-FL7)
// ---------------------------------------------------------------------------

/// One landscape component's height grid (world space), as [`terrain_colliders`] builds it.
struct HeightComp {
    origin: Vec3,
    /// Inverse of the (step_x, step_y) xz basis: world xz offset -> grid (i, j).
    inv: Mat2,
    q: usize,
    v: usize,
    /// World y per vertex (row-major, `j * v + i`).
    y: Vec<f32>,
    /// Hole quads (UE visibility layer), the collider's cut-outs.
    hole: Option<Vec<bool>>,
    /// xz bounds (quick reject).
    min: Vec2,
    max: Vec2,
}

impl HeightComp {
    fn at(&self, x: f32, z: f32) -> Option<f32> {
        if x < self.min.x || z < self.min.y || x > self.max.x || z > self.max.y {
            return None;
        }
        let g = self.inv * (Vec2::new(x, z) - Vec2::new(self.origin.x, self.origin.z));
        let qf = self.q as f32;
        if !(0.0..=qf).contains(&g.x) || !(0.0..=qf).contains(&g.y) {
            return None;
        }
        let (i, j) = ((g.x.floor() as usize).min(self.q - 1), (g.y.floor() as usize).min(self.q - 1));
        if self.hole.as_ref().is_some_and(|h| h[j * self.q + i]) {
            return None;
        }
        let (fx, fy) = (g.x - i as f32, g.y - j as f32);
        let y = |a: usize, b: usize| self.y[b * self.v + a];
        let top = y(i, j) + (y(i + 1, j) - y(i, j)) * fx;
        let bot = y(i, j + 1) + (y(i + 1, j + 1) - y(i, j + 1)) * fx;
        Some(top + (bot - top) * fy)
    }
}

/// The height grids of one tier's `terrain.json` (same decoding as [`terrain_colliders`]).
fn load_heights(file: &Path) -> Result<Vec<HeightComp>, String> {
    let dir = file.parent().ok_or("terrain.json has no parent dir")?;
    let json: TerrainJson = serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    if json.format != 1 {
        return Err(format!("terrain.json format {} (expected 1)", json.format));
    }
    let (q, v) = (json.grid.quads, json.grid.verts);
    if v != q + 1 || q == 0 {
        return Err("bad terrain grid".into());
    }
    let heights = std::fs::read(dir.join(&json.heights_file)).map_err(|e| format!("{}: {e}", json.heights_file))?;
    let vis = json.layers.iter().position(|l| l.kind == "visibility");
    let weights = if json.components.iter().any(|c| c.holes) && vis.is_some() { std::fs::read(dir.join(&json.weights_file)).ok() } else { None };
    let v3 = |a: [f64; 3]| Vec3::new(a[0] as f32, a[1] as f32, a[2] as f32);
    let mut out = Vec::with_capacity(json.components.len());
    for c in &json.components {
        let (a, b) = (c.heights.offset as usize, (c.heights.offset + c.heights.bytes) as usize);
        if b > heights.len() || b - a < v * v * 2 {
            continue;
        }
        let hb = &heights[a..b];
        let (sx, sy, up, origin) = (v3(c.step_x_m), v3(c.step_y_m), v3(c.up_m), v3(c.origin_m));
        let basis = Mat2::from_cols(Vec2::new(sx.x, sx.z), Vec2::new(sy.x, sy.z));
        if basis.determinant().abs() < 1e-6 {
            continue;
        }
        let pts: Vec<Vec3> = (0..v * v)
            .map(|i| {
                let h = u16::from_le_bytes([hb[i * 2], hb[i * 2 + 1]]) as f32;
                origin + sx * (i % v) as f32 + sy * (i / v) as f32 + up * ((h - 32768.0) / 128.0)
            })
            .collect();
        let hole: Option<Vec<bool>> = match (c.holes, vis, &weights) {
            (true, Some(vl), Some(wb)) => c.weights.layers.iter().position(|l| *l == vl).and_then(|k| {
                let start = c.weights.offset as usize + k * v * v;
                let w = wb.get(start..start + v * v)?;
                Some(
                    (0..q * q)
                        .map(|i| {
                            let (x, y) = (i % q, i / q);
                            [w[y * v + x], w[y * v + x + 1], w[(y + 1) * v + x], w[(y + 1) * v + x + 1]].iter().any(|w| *w >= 128)
                        })
                        .collect(),
                )
            }),
            _ => None,
        };
        let (mut min, mut max) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in &pts {
            min = min.min(Vec2::new(p.x, p.z));
            max = max.max(Vec2::new(p.x, p.z));
        }
        out.push(HeightComp { origin, inv: basis.inverse(), q, v, y: pts.iter().map(|p| p.y).collect(), hole, min, max });
    }
    Ok(out)
}

enum HeightTile {
    /// Loaded (empty: the tier has no landscape).
    Ready(Arc<Vec<HeightComp>>),
    /// Not on disk yet (direct world): look again after this time.
    Missing(Instant),
}

/// [`crate::flight::HeightSource`] over a world's `terrain.json` files: the flight ground sense
/// that the server and the predicting client compute from the same data (WP-FL7). A tile is read
/// from disk the first time a flyer is over it (~1 MB, a few ms, in the fixed tick that needs it;
/// never in the collider streaming's arrival path) and kept. Tiles not materialised yet are
/// requested from the [`TierSource`] on a background thread ([`crate::flight::HeightSource::prefetch`])
/// and re-checked twice a second.
pub struct TerrainHeights {
    /// (region, detail dir, xz min, xz max) of every region that can carry a landscape.
    regions: Vec<(usize, PathBuf, Vec2, Vec2)>,
    tiles: Mutex<HashMap<usize, HeightTile>>,
    /// Regions handed to the prefetch thread (each once).
    asked: Mutex<HashSet<usize>>,
    prefetch: Option<Mutex<std::sync::mpsc::Sender<PathBuf>>>,
}

impl TerrainHeights {
    /// `None` for a separate world (dungeon: a local frame at the origin, no Overland terrain).
    pub fn new(index: &WorldIndex, src: Option<Arc<dyn TierSource>>) -> Option<Self> {
        if index.origin_ue_cm == [0.0, 0.0, 0.0] {
            return None;
        }
        let regions = index
            .regions
            .iter()
            .enumerate()
            .filter(|(_, r)| !is_season_variant(&r.kind) && !r.is_scheduled_food() && !r.is_backdrop())
            .filter_map(|(i, r)| {
                let (a, b) = r.bounds?;
                Some((i, r.detail.clone()?, Vec2::new(a.x, a.z), Vec2::new(b.x, b.z)))
            })
            .collect();
        let prefetch = src.map(|src| {
            let (tx, rx) = channel::<PathBuf>();
            std::thread::Builder::new()
                .name("flightground".into())
                .spawn(move || {
                    while let Ok(dir) = rx.recv() {
                        if !dir.join("level.json").is_file()
                            && let Err(e) = src.ensure_tier(&dir)
                        {
                            warn!("flight ground: {}: {e}", dir.display());
                        }
                    }
                })
                .expect("spawn flightground thread");
            Mutex::new(tx)
        });
        Some(Self { regions, tiles: Mutex::new(HashMap::new()), asked: Mutex::new(HashSet::new()), prefetch })
    }

    /// Regions that can carry a landscape.
    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    fn candidates(&self, x: f32, z: f32) -> impl Iterator<Item = &(usize, PathBuf, Vec2, Vec2)> + '_ {
        self.regions.iter().filter(move |(_, _, a, b)| x >= a.x && z >= a.y && x <= b.x && z <= b.y)
    }

    fn tile(&self, i: usize, dir: &Path) -> Option<Arc<Vec<HeightComp>>> {
        let mut tiles = self.tiles.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match tiles.get(&i) {
            Some(HeightTile::Ready(t)) => return Some(t.clone()),
            Some(HeightTile::Missing(at)) if Instant::now() < *at => return None,
            _ => {}
        }
        // A tier dir without level.json is not materialised yet; with it but without
        // terrain.json the region has no landscape (castle wings, towns): empty for good.
        let tj = dir.join("terrain.json");
        let state = if tj.is_file() {
            match load_heights(&tj) {
                Ok(c) => HeightTile::Ready(Arc::new(c)),
                Err(e) => {
                    warn!("flight ground: {}: {e}", tj.display());
                    HeightTile::Ready(Arc::new(vec![]))
                }
            }
        } else if dir.join("level.json").is_file() {
            HeightTile::Ready(Arc::new(vec![]))
        } else {
            HeightTile::Missing(Instant::now() + std::time::Duration::from_millis(500))
        };
        let out = match &state {
            HeightTile::Ready(t) => Some(t.clone()),
            HeightTile::Missing(_) => None,
        };
        tiles.insert(i, state);
        out
    }
}

impl crate::flight::HeightSource for TerrainHeights {
    fn terrain_y(&self, x: f32, z: f32, below_y: f32) -> Option<f32> {
        let mut best: Option<f32> = None;
        for (i, dir, _, _) in self.candidates(x, z) {
            let Some(t) = self.tile(*i, dir) else { continue };
            for c in t.iter() {
                if let Some(y) = c.at(x, z)
                    && y <= below_y
                    && best.is_none_or(|b| y > b)
                {
                    best = Some(y);
                }
            }
        }
        best
    }

    fn prefetch(&self, p: Vec3, v: Vec3) {
        let Some(tx) = &self.prefetch else { return };
        // Under the flyer and 2 s ahead.
        let ahead = p + Vec3::new(v.x, 0.0, v.z) * 2.0;
        let mut asked = self.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for q in [p, ahead] {
            for (i, dir, _, _) in self.candidates(q.x, q.z) {
                if asked.insert(*i) {
                    let _ = tx.lock().map(|tx| tx.send(dir.clone()));
                }
            }
        }
    }
}

/// Server and headless bots: the flight ground source of the world the collision streams.
fn install_flight_ground(mut commands: Commands, wc: Res<WorldCollision>) {
    match TerrainHeights::new(&wc.index, wc.source.clone()) {
        Some(h) => {
            info!("flight ground: terrain heights over {} regions", h.region_count());
            commands.insert_resource(crate::flight::FlightGround(Arc::new(h)));
        }
        None => commands.remove_resource::<crate::flight::FlightGround>(),
    }
}

// ---------------------------------------------------------------------------
// Placement clearance (every server-driven placement: /tp, Floo, respawn, travel)
// ---------------------------------------------------------------------------

/// How far from a blocked landing [`clear_feet`] looks for a free pose (m).
pub const CLEAR_SEARCH_RADIUS_M: f32 = 4.0;
/// Ring spacing of the search (m): one capsule radius, so no gap a body fits through is skipped.
const CLEAR_RING_M: f32 = 0.35;
/// Floors considered in each column: within this far above / below the landing (m).
const CLEAR_WINDOW_M: f32 = 2.2;
/// A metre of height away from the landing costs this many metres of sideways offset (a floor
/// beside a table beats the table top, a pose on the same storey beats the one above).
const CLEAR_DY_WEIGHT: f32 = 3.0;
/// render-128: a metre *up* from the landing costs this much instead: clutter (beams, roots,
/// invisible blockers, shelves) sits above floors, so of two poses equally far away the lower
/// one is the floor.
const CLEAR_UP_WEIGHT: f32 = 4.5;
/// How far above the asked-for feet a surface still counts as "the floor there" (a step, a target
/// a little under the floor). Anything higher over a floor at / below the asked height is
/// clutter over that floor ([`landing_floor`]).
pub const LANDING_STEP_M: f32 = 0.6;
/// [`supported`]: footprint samples this far from the feet (inside the capsule's 0.35 m radius).
const SUPPORT_OFFSET_M: f32 = 0.25;
/// [`supported`]: a sample has ground within this far below the feet (and up to a step above).
const SUPPORT_DROP_M: f32 = 0.4;
/// [`supported`]: footprint samples (of 4) that must have ground: all of them (a beam narrower
/// than 2 x [`SUPPORT_OFFSET_M`] always leaves one side bare, even under a pose on its edge; a
/// floor, a stair, a slope or a floor beside a wall carries all 4).
const SUPPORT_MIN: usize = 4;
/// Margin inside the real capsule for the overlap test: resting contact is not "in" something.
const CLEAR_SKIN_M: f32 = 0.03;

/// The outcome of a placement check ([`clear_feet`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// The landing itself is clear.
    Clear,
    /// The landing was blocked; `feet` is the nearest free pose on walkable ground.
    Moved { feet: Vec3, dist: f32, tried: u32 },
    /// Blocked, and nothing free within the search radius.
    NoneFound { tried: u32 },
}

/// The search itself, over abstract queries (unit-tested without physics): `floors(x, z, y_ref)`
/// lists the walkable floor heights in a column within [`CLEAR_WINDOW_M`] of `y_ref`, and
/// `blocked(feet)` says whether a standing body's capsule there overlaps anything. The landing is
/// kept when it is free; otherwise rings of [`CLEAR_RING_M`] go outward to `radius`, and the pose
/// with the least sideways offset + [`CLEAR_DY_WEIGHT`] × height drop ([`CLEAR_UP_WEIGHT`] ×
/// height rise) wins (the search stops as soon as a nearer ring cannot beat the best found).
/// A moved pose must also be `supported` (ground under the capsule's footprint, not a beam or a
/// root a body balances on: render-128's Herbology dungeon arrival).
pub fn search_clear_feet(
    landing: Vec3,
    radius: f32,
    mut floors: impl FnMut(f32, f32, f32) -> Vec<f32>,
    mut blocked: impl FnMut(Vec3) -> bool,
    mut supported: impl FnMut(Vec3) -> bool,
) -> Placement {
    if !blocked(landing) {
        return Placement::Clear;
    }
    let mut tried = 1u32;
    let mut best: Option<(f32, Vec3)> = None;
    let rings = (radius / CLEAR_RING_M).ceil() as u32;
    for k in 0..=rings {
        let r = k as f32 * CLEAR_RING_M;
        if best.is_some_and(|(c, _)| c <= r) {
            break;
        }
        let n = if k == 0 { 1 } else { ((std::f32::consts::TAU * r / CLEAR_RING_M).ceil() as u32).max(8) };
        for j in 0..n {
            // Stagger alternate rings so the samples don't line up along a few rays.
            let a = (j as f32 + if k % 2 == 1 { 0.5 } else { 0.0 }) / n as f32 * std::f32::consts::TAU;
            let (x, z) = (landing.x + r * a.cos(), landing.z + r * a.sin());
            for y in floors(x, z, landing.y) {
                let dy = y - landing.y;
                let cost = r + dy.abs() * if dy > 0.0 { CLEAR_UP_WEIGHT } else { CLEAR_DY_WEIGHT };
                if best.is_some_and(|(c, _)| c <= cost) || (k == 0 && dy.abs() < 0.01) {
                    continue;
                }
                let feet = Vec3::new(x, y, z);
                tried += 1;
                if !blocked(feet) && supported(feet) {
                    best = Some((cost, feet));
                }
            }
        }
    }
    match best {
        Some((_, feet)) => Placement::Moved { feet, dist: feet.distance(landing), tried },
        None => Placement::NoneFound { tried },
    }
}

/// Walkable floors in the column at (x, z) within [`CLEAR_WINDOW_M`] of `y_ref`, top first. A ray
/// that starts inside a solid (distance 0) steps down through it; faces steeper than the walkable
/// slope are skipped (trimesh faces count either way up, as elsewhere).
pub fn column_floors(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, x: f32, z: f32, y_ref: f32) -> Vec<f32> {
    column_floors_in(spatial, filter, ignore, x, z, y_ref + CLEAR_WINDOW_M, y_ref - CLEAR_WINDOW_M)
}

/// [`column_floors`] between `top` and `bottom`. A ray that starts inside a solid continues from
/// where it leaves *that* solid, ignoring it for the next cast, so a surface the solid rests on
/// (a table top under the Great Hall's blocker, a floor under a table) still counts.
pub fn column_floors_in(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, x: f32, z: f32, top: f32, bottom: f32) -> Vec<f32> {
    let mut y = top;
    let mut out = vec![];
    let mut skip: Option<Entity> = None;
    for _ in 0..12 {
        if y <= bottom {
            break;
        }
        let from = Vec3::new(x, y, z);
        let Some(hit) = spatial.cast_ray_predicate(from, Dir3::NEG_Y, y - bottom, true, filter, &|e| !ignore(e) && Some(e) != skip) else { break };
        if hit.distance <= 1e-4 {
            // Inside a solid shape: its exit along the ray (a hollow cast against it alone), then
            // just above that exit with the shape ignored.
            let inside = hit.entity;
            match spatial.cast_ray_predicate(from, Dir3::NEG_Y, y - bottom, false, filter, &|e| e == inside) {
                Some(exit) if exit.distance > 1e-4 => {
                    y -= (exit.distance - 0.05).max(0.01);
                    skip = Some(inside);
                }
                _ => {
                    y -= 0.05;
                    skip = None;
                }
            }
            continue;
        }
        skip = None;
        let hy = y - hit.distance;
        if hit.normal.y.abs() >= crate::movement::WALKABLE_NORMAL_Y {
            out.push(hy);
        }
        y = hy - 0.05;
    }
    out
}

/// Whether a standing body with its feet at `feet` overlaps anything (the movement capsule, held
/// where a released body floats, a [`CLEAR_SKIN_M`] inside its real size).
pub fn capsule_blocked(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3) -> bool {
    capsule_hit(spatial, filter, ignore, feet).is_some()
}

/// [`capsule_blocked`]'s first overlapping entity (rc150: the fall guard names what it judged a body to be inside).
pub fn capsule_hit(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3) -> Option<Entity> {
    let (shape, centre) = standing_capsule(feet);
    let mut hit = None;
    spatial.shape_intersections_callback(&shape, centre, Quat::IDENTITY, filter, |e| {
        if !ignore(e) {
            hit = Some(e);
        }
        hit.is_none()
    });
    hit
}

/// The standing body [`capsule_blocked`] tests for feet at `feet`: the movement capsule a [`CLEAR_SKIN_M`] inside
/// its real size, and its centre where a released body floats.
pub fn standing_capsule(feet: Vec3) -> (Collider, Vec3) {
    use crate::movement::{CAPSULE_RADIUS, COLLIDER_HEIGHT, FLOAT_HEIGHT};
    (Collider::capsule(CAPSULE_RADIUS - CLEAR_SKIN_M, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS), feet + Vec3::Y * (FLOAT_HEIGHT + 0.05))
}

/// rc150: the controller's ground sensor (`movement::on_character_added`: a flat disc of
/// [`crate::movement::sensor_radius`]) and the window over the feet it rides up within (a ledge up to
/// [`crate::movement::MAX_STEP_HEIGHT`] under the footprint lifts the body onto it).
fn rest_disc() -> (Collider, f32) {
    use crate::movement::{CAPSULE_RADIUS, MAX_STEP_HEIGHT, sensor_radius};
    (Collider::cylinder(sensor_radius(CAPSULE_RADIUS), 0.0), MAX_STEP_HEIGHT)
}

/// rc150: whether a body put down with its feet at `feet` has no room to stand: the standing capsule overlaps
/// something there, or at the height the body really rests at, which is the highest surface under the sensor disc
/// within the step window (`disc_hit(disc, from, max)`: the distance down from `from` to the first hit, `None` =
/// none). Cav_Dungeon_06's arrival: free with the feet on the floor, but a leaning rock under the footprint 0.13 m up
/// held the floating body there, where the capsule is 0.1 m into the rock: rescued every 2 s, and pinned.
/// `OPENHL_STANDING_REST=0`: the capsule at `feet` only (rc149).
pub fn standing_blocked_by(feet: Vec3, disc_hit: impl FnOnce(&Collider, Vec3, f32) -> Option<f32>, mut capsule_hits: impl FnMut(&Collider, Vec3) -> bool) -> bool {
    let (shape, centre) = standing_capsule(feet);
    if capsule_hits(&shape, centre) {
        return true;
    }
    if !standing_rest_enabled() {
        return false;
    }
    let (disc, window) = rest_disc();
    let from = feet + Vec3::Y * window;
    match disc_hit(&disc, from, window) {
        Some(d) if window - d > 0.02 => {
            let (shape, centre) = standing_capsule(from - Vec3::Y * d);
            capsule_hits(&shape, centre)
        }
        _ => false,
    }
}

/// [`standing_blocked_by`] on the loaded colliders (the fall guard's own query and filter).
pub fn standing_blocked(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3) -> bool {
    standing_blocked_by(
        feet,
        |disc, from, max| spatial.cast_shape_predicate(disc, from, Quat::IDENTITY, Dir3::NEG_Y, &ShapeCastConfig::from_max_distance(max), filter, &|e| !ignore(e)).map(|h| h.distance),
        |shape, centre| {
            let mut hit = false;
            spatial.shape_intersections_callback(shape, centre, Quat::IDENTITY, filter, |e| {
                hit = !ignore(e);
                !hit
            });
            hit
        },
    )
}

/// [`standing_blocked_by`] on a plain collider list (a world still being built, `server::dungeons::arrival_for`).
pub fn standing_blocked_in(cols: &[(Collider, Transform)], feet: Vec3) -> bool {
    use avian3d::collision::collider::contact_query::{intersection_test, time_of_impact};
    // Only colliders whose bounds come within 3 m of the feet can touch a standing body.
    let near: Vec<&(Collider, Transform)> = cols
        .iter()
        .filter(|(c, tf)| {
            let a = c.aabb(tf.translation, tf.rotation);
            aabb_dist(feet + Vec3::Y, (a.min, a.max)) < 3.0
        })
        .collect();
    standing_blocked_by(
        feet,
        |disc, from, max| {
            near.iter()
                .filter_map(|(c, tf)| time_of_impact(disc, from, Quat::IDENTITY, Vec3::NEG_Y, c, tf.translation, tf.rotation, Vec3::ZERO, max).ok().flatten())
                .map(|t| t.time_of_impact)
                .min_by(f32::total_cmp)
        },
        |shape, centre| near.iter().any(|(c, tf)| intersection_test(shape, centre, Quat::IDENTITY, c, tf.translation, tf.rotation).unwrap_or(false)),
    )
}

/// `OPENHL_STANDING_REST=0`: [`standing_blocked_by`] tests the capsule at the given feet only (rc149).
pub fn standing_rest_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_STANDING_REST").is_ok_and(|v| v.trim() == "0"))
}

/// The nearest free standing pose to `landing` (feet) on walkable ground, within `radius`
/// ([`search_clear_feet`] over the loaded colliders). `ignore`: entities that never block (sensors,
/// other characters).
pub fn clear_feet(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, landing: Vec3, radius: f32) -> Placement {
    search_clear_feet(
        landing,
        radius,
        |x, z, y| column_floors(spatial, filter, ignore, x, z, y),
        |feet| standing_blocked(spatial, filter, ignore, feet),
        |feet| supported(spatial, filter, ignore, feet),
    )
}

/// render-128: of the walkable floors in a column (`floors`, any order), the one a body asked to
/// stand at `asked_y` lands on: the highest at or below `asked_y` + [`LANDING_STEP_M`], else the
/// nearest above. A surface well over the asked height with a floor under it is clutter over that
/// floor (the Herbology dungeon's beams and roots 3 m over its floor, the Great Hall's invisible
/// blocker 3.4 m over its tables), not where the body was sent.
pub fn landing_floor(floors: &[f32], asked_y: f32) -> Option<f32> {
    let top = asked_y + LANDING_STEP_M;
    floors.iter().copied().filter(|&y| y <= top).max_by(f32::total_cmp).or_else(|| floors.iter().copied().filter(|&y| y > top).min_by(f32::total_cmp))
}

/// Whether a body standing with its feet at `feet` has ground under its footprint: at least
/// [`SUPPORT_MIN`] of 4 samples [`SUPPORT_OFFSET_M`] out from the feet find a walkable surface
/// within [`SUPPORT_DROP_M`] below (or a step above). A beam, a root or a rail narrower than the
/// body fails; a floor, a stair or a slope passes.
pub fn supported(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3) -> bool {
    let up = 0.3;
    let n = [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z]
        .into_iter()
        .filter(|d| {
            let from = feet + *d * SUPPORT_OFFSET_M + Vec3::Y * up;
            spatial.cast_ray_predicate(from, Dir3::NEG_Y, up + SUPPORT_DROP_M, true, filter, &|e| !ignore(e)).is_some_and(|h| h.distance > 1e-4 && h.normal.y.abs() >= crate::movement::WALKABLE_NORMAL_Y)
        })
        .count();
    n >= SUPPORT_MIN
}

// ---------------------------------------------------------------------------
// Streaming plugin
// ---------------------------------------------------------------------------

/// Entities whose position keeps the regions around them collidable.
#[derive(Component, Default)]
pub struct CollisionFocus;

/// Marks spawned world colliders (and which region they belong to).
#[derive(Component)]
pub struct WorldCollider(pub usize);

#[derive(Clone, Debug)]
pub struct CollisionSettings {
    pub radius_m: f32,
    pub hysteresis_m: f32,
    /// Collider entities spawned per frame. Small enough that a region arriving while players
    /// are connected doesn't stall the fixed tick (measured on a 45k-collider castle start:
    /// 4000/frame = 433 ms worst server frame, 500 = 179 ms, the rest is startup work; per region
    /// in play it is a few frames of ~10 ms instead of one long one).
    pub spawn_per_frame: usize,
    /// [`WorldCollision::ground_ready`]: regions within this distance of a point must be in
    /// before a player is dropped there. The rest of `radius_m` keeps streaming nearest-first
    /// behind it (a jogging player needs ~10 s to cross it).
    pub place_radius_m: f32,
    /// Background threads building colliders (one queue, nearest region first).
    pub loader_threads: usize,
    /// Main-thread time a frame may spend applying collider spawns + despawns (ms; measured per
    /// batch, see [`OpCost`]); `spawn_per_frame` stays the count cap on top. 0 = count budget only.
    /// `OPENHL_WORLDCOL_BUDGET_MS` (default 2.5; docs/design/transitions.md §6f).
    pub budget_ms: f32,
}

impl Default for CollisionSettings {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        // `OPENHL_WORLDCOL_RADIUS=<m>` (test only): e.g. a headless bot with a small radius stands
        // in for a windowed client that lacks the server's colliders (flight prediction tests).
        let radius_m = std::env::var("OPENHL_WORLDCOL_RADIUS").ok().and_then(|v| v.parse().ok()).unwrap_or(60.0);
        let budget_ms = std::env::var("OPENHL_WORLDCOL_BUDGET_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2.5);
        Self { radius_m, hysteresis_m: 30.0, spawn_per_frame: 500, place_radius_m: 8.0, loader_threads: loader_threads(cores), budget_ms }
    }
}

/// Background collider builders for `cores` logical CPUs: half the cores, at least 2, at most 4
/// (a cold start is ~100 castle regions of tier materialisation, glb parsing and trimesh building,
/// 0-8 s each, and the server shares a PC with a game client). rc89: was at least 1, so the
/// 2-vCPU realm host (m9g.large) built every region on one thread, one after the other: a cold
/// region in flight held everyone's ground behind it, and the other vCPU sat idle between the
/// main thread's ticks. `OPENHL_WORLDCOL_THREADS=<n>` overrides (1 = the old 2-vCPU behaviour).
pub fn loader_threads(cores: usize) -> usize {
    match std::env::var("OPENHL_WORLDCOL_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) => n.clamp(1, 16),
        None => (cores / 2).clamp(2, 4),
    }
}

/// A [`CollisionFocus`] someone is waiting on right now: a joined player not placed yet, a body
/// held at a teleport / rescue pin, a departure's destination. Regions within
/// [`CollisionSettings::place_radius_m`] of it go to the front of the loader queue and of the
/// collider spawn order, ahead of every other player's ring and of the standing pre-warm foci
/// (rc89: they all scored by plain distance, so a joining player's ground shared "distance 0"
/// with the ~80 regions under the boot warm-up and waited in that backlog).
#[derive(Component, Default)]
pub struct UrgentFocus;

/// A standing pre-warm focus (the default spawn, the common rooms): kept resident, but built after
/// the regions players stand in.
#[derive(Component, Default)]
pub struct WarmFocus;

/// What a focus point is for, in loader / spawn order ([`focus_score`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FocusKind {
    Urgent,
    Normal,
    Warm,
}

/// Score offsets ([`focus_score`]): an urgent focus's place radius beats any distance, a warm
/// focus loses to any player's ring.
const URGENT_BIAS: f32 = 1.0e6;
const WARM_BIAS: f32 = 1.0e4;

/// `OPENHL_WORLDCOL_PRIORITY=0`: every focus scores by plain distance again (before rc89).
fn priority_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WORLDCOL_PRIORITY").map_or(true, |v| v.trim() != "0"))
}

/// Loader / spawn priority of something with world bounds `b` (lower first): the nearest focus by
/// distance, with an urgent focus's place radius (`place_r`) first of all and warm foci last.
pub fn focus_score(points: &[(Vec3, FocusKind)], b: (Vec3, Vec3), place_r: f32) -> f32 {
    let prio = priority_enabled();
    points
        .iter()
        .map(|&(p, kind)| {
            let d = aabb_dist(p, b);
            match kind {
                _ if !prio => d,
                FocusKind::Urgent if d <= place_r => d - URGENT_BIAS,
                FocusKind::Warm => d + WARM_BIAS,
                _ => d,
            }
        })
        .fold(f32::MAX, f32::min)
}

/// Built regions kept after they unload ([`WorldCollision`]'s `built`): a region walked back into
/// (hysteresis band left and re-entered, a player returning to where another just was) spawns from
/// memory instead of re-reading its tier and rebuilding every collider. The shapes are shared with
/// the spawned colliders while the region is in, so the cache costs memory only for regions out.
/// `OPENHL_WORLDCOL_KEEP=<n>` (0 = off).
fn keep_regions() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WORLDCOL_KEEP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64))
}

/// rc117: the kept builds of regions out ([`keep_regions`]) may hold at most this much (MB,
/// [`TierColStats::bytes`]); the least recently used go first. The count cap alone let a long
/// session keep 64 regions' colliders (a headless bot ~0.5 GB an area, the kept tier-local scaled
/// trimesh copies above all). `OPENHL_WORLDCOL_KEEP_MB=<n>` (0 = no byte cap, the count cap only).
fn keep_mb() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WORLDCOL_KEEP_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(KEEP_MB_DEFAULT))
}
const KEEP_MB_DEFAULT: usize = 256;

/// The kept builds to drop, least recently used first: only regions out (`in_now` false) go, until
/// at most `max_regions` are kept in all and the regions out hold at most `max_out_bytes`
/// (0 = no byte cap). Items: (region, last used, bytes, in now).
fn kept_to_evict<K: Copy>(kept: &[(K, u64, usize, bool)], max_regions: usize, max_out_bytes: usize) -> Vec<K> {
    let mut out: Vec<&(K, u64, usize, bool)> = kept.iter().filter(|k| !k.3).collect();
    out.sort_by_key(|k| k.1);
    let mut n = kept.len();
    let mut bytes: usize = out.iter().map(|k| k.2).sum();
    let mut gone = vec![];
    for k in out {
        if n <= max_regions && (max_out_bytes == 0 || bytes <= max_out_bytes) {
            break;
        }
        gone.push(k.0);
        n -= 1;
        bytes -= k.2;
    }
    gone
}

/// rc117: `OPENHL_WORLDCOL_MEMLOG=<s>` (diagnostic, off by default): every `<s>` seconds one
/// `worldcol mem:` line with the collision memory this process holds (regions in, built results
/// kept for regions out, the loader threads' mesh caches), so a long session's growth can be
/// attributed without a heap profiler (the server has none).
fn memlog_every() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_WORLDCOL_MEMLOG").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s > 0.0))
}

/// Approximate heap bytes of a collider's shapes (parry's buffers: vertices, triangles, BVH,
/// topology, heights), each shared shape counted once per `seen` (shapes are `Arc`s shared between
/// instances, the mesh cache and the kept builds). An estimate for [`memlog_every`], not exact.
pub fn collider_bytes(c: &Collider, seen: &mut HashSet<usize>) -> usize {
    shape_bytes(c.shape(), seen) + shape_bytes(c.shape_scaled(), seen)
}

fn shape_bytes(s: &avian3d::parry::shape::SharedShape, seen: &mut HashSet<usize>) -> usize {
    use avian3d::parry::shape::TypedShape;
    if !seen.insert(Arc::as_ptr(&s.0) as *const () as usize) {
        return 0;
    }
    // A BVH node pair per leaf (2 x 32 bytes, parry 0.27 `BvhNode`).
    let bvh = |leaves: usize| leaves * 64;
    let own = match s.0.as_typed_shape() {
        TypedShape::TriMesh(t) => {
            let (v, f) = (t.vertices().len(), t.indices().len());
            // vertices + triangles + BVH, plus the topology / pseudo-normals avian's fix flags build.
            v * 12 + f * 12 + bvh(f) + t.topology().map_or(0, |_| f * 3 * 12 + v * 4 + f * 4) + t.pseudo_normals().map_or(0, |_| v * 12 + f * 36)
        }
        TypedShape::HeightField(h) => h.nrows() * h.ncols() * 5 + bvh(h.nrows() * h.ncols() * 2),
        TypedShape::Compound(c) => return 64 + c.shapes().len() * (64 + 64) + c.shapes().iter().map(|(_, s)| shape_bytes(s, seen)).sum::<usize>(),
        TypedShape::ConvexPolyhedron(p) => p.points().len() * 12 * 3 + p.edges().len() * 32 + p.faces().len() * 32,
        _ => 0,
    };
    64 + own
}

/// The mesh cache's (entries, approximate bytes) ([`collider_bytes`]).
fn mesh_cache_bytes(cache: &MeshCache) -> (usize, usize) {
    let mut seen = HashSet::new();
    let mut b = 0;
    for m in cache.0.values() {
        b += m.shapes.len() * 64;
        if let Some(Some(c)) = &m.trimesh {
            b += collider_bytes(c, &mut seen);
        }
        for c in m.simple.values().flatten() {
            b += collider_bytes(c, &mut seen);
        }
    }
    (cache.0.len(), b)
}

/// A region still loading this long (s) is logged (a stuck build used to be silent: the ground
/// under it simply never came).
const LOADING_SLOW_S: f32 = 30.0;

/// A collider waiting to be spawned, with its world AABB (nearest-first order, ground readiness).
struct Pending {
    collider: Collider,
    tf: Transform,
    aabb: (Vec3, Vec3),
    /// One of HL's invisible player blockers: spawned on [`colliders::blocker_layers`].
    blocker: bool,
}

enum RegionState {
    Loading,
    /// Colliders spawned a chunk per frame; `todo` is sorted farthest-first (drained from the end).
    Spawning { todo: Vec<Pending>, spawned: Vec<Entity> },
    Ready(Vec<Entity>),
}

/// Measured main-thread cost of one collider spawn / despawn: a command before and one after each
/// frame's batch time it where it is applied (commands are deferred, so `stream_collision` can't).
#[derive(Default)]
struct OpCost {
    started: Mutex<Option<(std::time::Instant, usize)>>,
    /// Exponential average, microseconds per operation (0 = not measured yet).
    us_per_op: std::sync::atomic::AtomicU32,
}

impl OpCost {
    fn per_op_us(&self) -> f32 {
        match self.us_per_op.load(std::sync::atomic::Ordering::Relaxed) {
            0 => 60.0,
            v => v as f32 / 100.0,
        }
    }
}

type Job = (usize, PathBuf);
type Done = (usize, Result<(Vec<(Collider, Transform)>, TierColStats), String>);

/// A region's built colliders, kept for a quick reload ([`keep_regions`]).
struct BuiltRegion {
    cols: Vec<(Collider, Transform)>,
    first_blocker: usize,
    /// [`TierColStats::bytes`].
    bytes: usize,
    season: (u8, u8),
    used: u64,
}

/// The collision season the colliders are built for now (built results of another are stale).
fn season_stamp() -> (u8, u8) {
    (ACTIVE_SEASON.load(std::sync::atomic::Ordering::Relaxed), ACTIVE_HOLIDAY.load(std::sync::atomic::Ordering::Relaxed))
}

/// One loader job, a panic included: rc89 — a panic anywhere in a tier build (a malformed glb, a
/// terrain file cut short, the direct world's export) killed its loader thread, and with one
/// loader thread (the 2-vCPU realm host) every region queued after it stayed "loading" for the
/// life of the process: joins placed only by the 60 s fallback, every teleport / rescue held 170 s.
fn run_job(dir: &Path, cache: &mut MeshCache, src: Option<&dyn TierSource>) -> Result<(Vec<(Collider, Transform)>, TierColStats), String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build_tier_colliders_from(dir, cache, src))) {
        Ok(r) => r,
        Err(p) => {
            // The mesh cache may hold a half-built entry from the panicking mesh: start it afresh.
            *cache = MeshCache::default();
            let msg = p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "(non-text panic)".into());
            Err(format!("building {} panicked: {msg}", dir.display()))
        }
    }
}

/// Collider builds waiting for the loader thread, each scored by its distance to the nearest
/// focus. The thread always takes the lowest score, so the ground under a joining player is
/// built first instead of wherever it happened to land in a 98-region backlog.
#[derive(Default)]
struct JobQueue {
    /// (score, job) and "closed" (the resource was dropped: the thread exits).
    state: Mutex<(Vec<(f32, Job)>, bool)>,
    wake: Condvar,
}

impl JobQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, (Vec<(f32, Job)>, bool)> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn push(&self, score: f32, job: Job) {
        self.lock().0.push((score, job));
        self.wake.notify_one();
    }

    /// Blocks until a job is queued (nearest first) or the queue is closed (None).
    fn pop(&self) -> Option<Job> {
        let mut g = self.lock();
        loop {
            if g.1 {
                return None;
            }
            if let Some(k) = g.0.iter().enumerate().min_by(|a, b| a.1.0.total_cmp(&b.1.0)).map(|(k, _)| k) {
                return Some(g.0.swap_remove(k).1);
            }
            g = self.wake.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn close(&self) {
        self.lock().1 = true;
        self.wake.notify_all();
    }
}

/// World collision around every [`CollisionFocus`]. Insert with [`WorldCollision::new`].
#[derive(Resource)]
pub struct WorldCollision {
    pub index: Arc<WorldIndex>,
    pub settings: CollisionSettings,
    regions: HashMap<usize, RegionState>,
    queue: Arc<JobQueue>,
    done: Mutex<Receiver<Done>>,
    /// Regions currently wanted (for [`WorldCollision::covered`]).
    wanted: HashSet<usize>,
    /// The focus points of the last wants pass and what each is for (spawn order: [`focus_score`]).
    focus_points: Vec<(Vec3, FocusKind)>,
    /// Built results kept for regions that unloaded ([`keep_regions`]): colliders, first blocker
    /// index, the collision season they were built for, and when last used (LRU).
    built: HashMap<usize, BuiltRegion>,
    /// When each region in `Loading` was queued (the slow-build log, [`LOADING_SLOW_S`]).
    loading_since: HashMap<usize, (f32, bool)>,
    /// Colliders of unloaded regions, despawned twice [`CollisionSettings::spawn_per_frame`] a frame.
    despawn: Vec<Entity>,
    next_check: f32,
    /// Wanted regions that only flyers (and their lead points) want, and whether any focus flies.
    flyer_only: HashSet<usize>,
    flyers: bool,
    /// The tier source (direct world), kept for [`TerrainHeights`].
    source: Option<Arc<dyn TierSource>>,
    /// Per-operation cost of collider spawns / despawns, for [`CollisionSettings::budget_ms`].
    op_cost: Arc<OpCost>,
    /// rc117 [`memlog_every`]: each loader thread's mesh cache (entries, approximate bytes), the
    /// approximate bytes of each region's last build, and when the next `worldcol mem:` line is due.
    mesh_stats: Arc<Vec<(std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize)>>,
    region_bytes: HashMap<usize, usize>,
    next_memlog: f32,
}

impl WorldCollision {
    pub fn new(index: WorldIndex, settings: CollisionSettings) -> Self {
        Self::with_source(index, settings, None)
    }

    /// The tier source (direct world) this collision materialises through, if any.
    pub fn source(&self) -> Option<Arc<dyn TierSource>> {
        self.source.clone()
    }

    /// Like [`WorldCollision::new`], materialising tiers through `src` (direct world).
    pub fn with_source(index: WorldIndex, settings: CollisionSettings, src: Option<Arc<dyn TierSource>>) -> Self {
        let queue = Arc::new(JobQueue::default());
        let (done_tx, done) = channel::<Done>();
        // Several loaders on the one nearest-first queue (the direct world's tier/mesh
        // materialisation is safe to call concurrently: per-tier locks, claimed files).
        let source = src.clone();
        let mesh_stats: Arc<Vec<_>> = Arc::new((0..settings.loader_threads.max(1)).map(|_| Default::default()).collect());
        for k in 0..settings.loader_threads.max(1) {
            let (jobs, done_tx, src, stats) = (queue.clone(), done_tx.clone(), src.clone(), mesh_stats.clone());
            std::thread::Builder::new()
                .name(format!("worldcol{k}"))
                .spawn(move || {
                    let mut cache = MeshCache::default();
                    while let Some((i, dir)) = jobs.pop() {
                        let r = run_job(&dir, &mut cache, src.as_deref());
                        if memlog_every().is_some() {
                            let (n, b) = mesh_cache_bytes(&cache);
                            let s: &(std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize) = &stats[k];
                            s.0.store(n, std::sync::atomic::Ordering::Relaxed);
                            s.1.store(b, std::sync::atomic::Ordering::Relaxed);
                        }
                        if done_tx.send((i, r)).is_err() {
                            break;
                        }
                    }
                })
                .expect("spawn worldcol thread");
        }
        Self {
            index: Arc::new(index),
            settings,
            regions: HashMap::new(),
            queue,
            done: Mutex::new(done),
            wanted: HashSet::new(),
            focus_points: Vec::new(),
            built: HashMap::new(),
            loading_since: HashMap::new(),
            despawn: Vec::new(),
            next_check: 0.0,
            flyer_only: HashSet::new(),
            flyers: false,
            source,
            op_cost: Arc::default(),
            mesh_stats,
            region_bytes: HashMap::new(),
            next_memlog: 0.0,
        }
    }

    /// rc117 [`memlog_every`]: one `worldcol mem:` line (approximate bytes, [`collider_bytes`]).
    fn log_memory(&self) {
        let mb = |b: usize| b as f64 / 1048576.0;
        let (mut in_n, mut in_b, mut cols) = (0usize, 0usize, 0usize);
        for (i, s) in &self.regions {
            match s {
                RegionState::Ready(e) | RegionState::Spawning { spawned: e, .. } => {
                    in_n += 1;
                    cols += e.len();
                    in_b += self.region_bytes.get(i).copied().unwrap_or(0);
                }
                RegionState::Loading => {}
            }
        }
        let loading = self.regions.values().filter(|s| matches!(s, RegionState::Loading)).count();
        let (mut out_n, mut out_b) = (0usize, 0usize);
        for i in self.built.keys().filter(|i| !self.regions.contains_key(i)) {
            out_n += 1;
            out_b += self.region_bytes.get(i).copied().unwrap_or(0);
        }
        let meshes: Vec<String> = self.mesh_stats.iter().map(|s| format!("{} meshes ~{:.0} MB", s.0.load(std::sync::atomic::Ordering::Relaxed), mb(s.1.load(std::sync::atomic::Ordering::Relaxed)))).collect();
        let mesh_b: usize = self.mesh_stats.iter().map(|s| s.1.load(std::sync::atomic::Ordering::Relaxed)).sum();
        info!(
            "worldcol mem: in {in_n} regions ({cols} colliders, ~{:.0} MB), {loading} loading, kept out {out_n} regions (~{:.0} MB, {} kept in all), mesh caches [{}] (~{:.0} MB), {} despawns queued; total ~{:.0} MB",
            mb(in_b),
            mb(out_b),
            self.built.len(),
            meshes.join(", "),
            mb(mesh_b),
            self.despawn.len(),
            mb(in_b + out_b + mesh_b)
        );
    }

    /// Detail-tier regions that should collide around `p` (`loaded`: with hysteresis).
    fn near(&self, p: Vec3, extra: f32) -> impl Iterator<Item = usize> + '_ {
        let r = self.settings.radius_m + extra;
        self.index
            .regions
            .iter()
            .enumerate()
            // Scheduled food (`SUB_Meal_*`) never collides (see `stream_collision`); it must not
            // count here either, or `ground_ready` waits forever under the Great Hall (every
            // teleport there held the full 20 s timeout, docs/design/transitions.md).
            .filter(move |(_, reg)| reg.server_streams() && season_region_active(&reg.kind, &reg.key) && reg.bounds.is_some_and(|b| aabb_dist(p, b) <= r))
            .map(|(i, _)| i)
    }

    /// True when every region that should collide around `p` has its colliders spawned.
    pub fn covered(&self, p: Vec3) -> bool {
        self.near(p, 0.0).all(|i| matches!(self.regions.get(&i), Some(RegionState::Ready(_))))
    }

    /// True when the regions under and right around `p` (within
    /// [`CollisionSettings::place_radius_m`]) have their colliders spawned: enough to drop a
    /// player there. Waiting for the whole [`covered`](Self::covered) radius held a joining
    /// player for ~57 s on a cold start (98 castle regions, one loader thread).
    pub fn ground_ready(&self, p: Vec3) -> bool {
        let extra = self.settings.place_radius_m - self.settings.radius_m;
        self.near(p, extra).all(|i| self.region_ready_at(i, p))
    }

    /// A region counts as in around `p` once it is spawned, or while it is still spawning when
    /// none of its pending colliders reaches into the place radius (the time-budgeted spawn goes
    /// nearest-first, so a player waits for the colliders around them, not for the whole region).
    fn region_ready_at(&self, i: usize, p: Vec3) -> bool {
        match self.regions.get(&i) {
            Some(RegionState::Ready(_)) => true,
            Some(RegionState::Spawning { todo, .. }) => todo.iter().all(|t| aabb_dist(p, t.aabb) > self.settings.place_radius_m),
            _ => false,
        }
    }

    /// The regions [`ground_ready`](Self::ground_ready) at `p` is still waiting for, and why (logs).
    pub fn ground_pending(&self, p: Vec3) -> Vec<String> {
        let extra = self.settings.place_radius_m - self.settings.radius_m;
        self.near(p, extra)
            .filter_map(|i| {
                if self.region_ready_at(i, p) {
                    return None;
                }
                let why = match self.regions.get(&i) {
                    Some(RegionState::Ready(_)) => return None,
                    Some(RegionState::Loading) => "loading",
                    Some(RegionState::Spawning { .. }) => "spawning",
                    None => if self.wanted.contains(&i) { "wanted, not requested" } else { "not wanted" },
                };
                Some(format!("{} ({why})", self.index.regions[i].key))
            })
            .collect()
    }

    /// Whether the ground at `p` is still on its way: some region [`ground_ready`](Self::ground_ready)
    /// waits for is loading, spawning or queued (wanted). On a cold cache "loading" includes building
    /// the region's tier from the install, which can take far longer than a warm load (render-124:
    /// Hogsmeade's terrain tile was still building 26 s after a `/tp` on a fresh server home).
    pub fn ground_building(&self, p: Vec3) -> bool {
        let extra = self.settings.place_radius_m - self.settings.radius_m;
        self.near(p, extra).any(|i| {
            !self.region_ready_at(i, p)
                && match self.regions.get(&i) {
                    Some(RegionState::Loading) | Some(RegionState::Spawning { .. }) => true,
                    Some(RegionState::Ready(_)) => false,
                    None => self.wanted.contains(&i),
                }
        })
    }

    /// (ready, wanted) region counts for [`ground_ready`](Self::ground_ready) at `p` (logs).
    pub fn ground_progress(&self, p: Vec3) -> (usize, usize) {
        let extra = self.settings.place_radius_m - self.settings.radius_m;
        self.near(p, extra).fold((0, 0), |(r, n), i| (r + self.region_ready_at(i, p) as usize, n + 1))
    }

    /// (ready, loading) region counts and spawned collider count.
    pub fn summary(&self) -> (usize, usize, usize) {
        let mut out = (0, 0, 0);
        for s in self.regions.values() {
            match s {
                RegionState::Ready(e) => {
                    out.0 += 1;
                    out.2 += e.len();
                }
                _ => out.1 += 1,
            }
        }
        out
    }
}

impl Drop for WorldCollision {
    fn drop(&mut self) {
        self.queue.close();
    }
}

/// A flyer's collision lead: the ring around where it will be this far ahead (s), at most
/// [`FLYER_LEAD_MAX_M`] away.
pub const FLYER_LEAD_S: f32 = 2.0;
pub const FLYER_LEAD_MAX_M: f32 = 60.0;
/// Collider spawns (and half the despawns) a frame for regions only flyers want: a 30 m/s flyer
/// crosses the 60 m ring every 2 s and kept the server at 500 ops (16-31 ms Update frames,
/// docs/research/flight-rendering.md J4).
pub const FLYER_SPAWN_PER_FRAME: usize = 200;

/// Streams world colliders around [`CollisionFocus`] entities (needs a [`WorldCollision`] resource).
pub struct CollisionStreamPlugin;

/// rc156: the `Update` set the streaming runs in, so a system that adds or removes a [`CollisionFocus`]
/// (the server's dungeon travellers) can do it before the frame's region check.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct CollisionStreamSystems;

impl Plugin for CollisionStreamPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, stream_collision.in_set(CollisionStreamSystems).run_if(resource_exists::<WorldCollision>))
            .add_systems(PreUpdate, install_flight_ground.run_if(resource_added::<WorldCollision>));
    }
}

/// Colliders as spawn work, nearest a focus last (`todo` is drained from the end): the colliders
/// around whoever waits go in first.
fn pending_from(cols: Vec<(Collider, Transform)>, first_blocker: usize, points: &[(Vec3, FocusKind)], place_r: f32) -> Vec<Pending> {
    let mut todo: Vec<Pending> = cols
        .into_iter()
        .enumerate()
        .map(|(k, (collider, tf))| {
            let a = <Collider as SimpleCollider>::aabb(&collider, tf.translation, tf.rotation);
            Pending { collider, tf, aabb: (a.min, a.max), blocker: k >= first_blocker }
        })
        .collect();
    todo.sort_by_cached_key(|t| std::cmp::Reverse(ordered(focus_score(points, t.aabb, place_r))));
    todo
}

/// A total order key for an f32 score (NaN last).
fn ordered(s: f32) -> i64 {
    if s.is_nan() { i64::MAX } else { (s as f64 * 1000.0) as i64 }
}

impl WorldCollision {
    /// Keeps a region's built colliders for a later reload ([`keep_regions`]), evicting the least
    /// recently used region that is not in now when over the cap.
    fn keep_built(&mut self, i: usize, cols: &[(Collider, Transform)], first_blocker: usize, stamp: u64, bytes: usize) {
        if keep_regions() == 0 {
            return;
        }
        self.built.insert(i, BuiltRegion { cols: cols.to_vec(), first_blocker, bytes, season: season_stamp(), used: stamp });
        self.trim_built();
    }

    /// Drops the least recently used kept builds of regions out over the count / byte caps
    /// ([`keep_regions`], [`keep_mb`]); run when a build is kept and when a region unloads.
    fn trim_built(&mut self) {
        let kept: Vec<(usize, u64, usize, bool)> = self.built.iter().map(|(&k, b)| (k, b.used, b.bytes, self.regions.contains_key(&k))).collect();
        for k in kept_to_evict(&kept, keep_regions(), keep_mb() * 1024 * 1024) {
            self.built.remove(&k);
        }
    }

    /// A kept build of region `i` for the current season (taken out of the cache's LRU order).
    fn take_built(&mut self, i: usize, stamp: u64) -> Option<(Vec<(Collider, Transform)>, usize)> {
        let b = self.built.get_mut(&i)?;
        if b.season != season_stamp() {
            self.built.remove(&i);
            return None;
        }
        b.used = stamp;
        Some((b.cols.clone(), b.first_blocker))
    }
}

/// Monotonic use counter for the built-region LRU.
static BUILT_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

type FocusQuery<'a> = (&'a GlobalTransform, Option<&'a crate::flight::Flight>, Option<&'a LinearVelocity>, Has<UrgentFocus>, Has<WarmFocus>);

fn stream_collision(mut commands: Commands, time: Res<Time>, mut wc: ResMut<WorldCollision>, focus: Query<FocusQuery, With<CollisionFocus>>) {
    let wc = &mut *wc;
    let now = time.elapsed_secs();
    if let Some(every) = memlog_every()
        && now >= wc.next_memlog
    {
        wc.next_memlog = now + every;
        wc.log_memory();
    }
    // Region wants, 4x a second.
    if now >= wc.next_check {
        wc.next_check = now + 0.25;
        let hyst = wc.settings.hysteresis_m;
        let mut want: HashSet<usize> = HashSet::new();
        // Flight (WP-FL7 J4): a flyer also wants the ring around where it will be in
        // [`FLYER_LEAD_S`], so its colliders are in before it arrives (the server and the
        // predicting client then sweep the same walls); regions only flyers want are spawned
        // under the smaller [`FLYER_SPAWN_PER_FRAME`] budget.
        let mut ground_want: HashSet<usize> = HashSet::new();
        for (gt, flight, vel, _, _) in &focus {
            let p = gt.translation();
            let mut here: Vec<usize> = wc.near(p, 0.0).collect();
            // Keep what is already loaded within the hysteresis band.
            here.extend(wc.near(p, hyst).filter(|i| wc.regions.contains_key(i)));
            let flyer = flight.is_some_and(|f| matches!(f.mode, crate::flight::MoveMode::Broom | crate::flight::MoveMode::MountFly));
            if flyer {
                let lead = vel.map_or(Vec3::ZERO, |v| (v.0 * FLYER_LEAD_S).clamp_length_max(FLYER_LEAD_MAX_M));
                if lead.length_squared() > 1.0 {
                    here.extend(wc.near(p + lead, 0.0));
                }
            } else {
                ground_want.extend(here.iter().copied());
            }
            want.extend(here);
        }
        wc.flyer_only = want.difference(&ground_want).copied().collect();
        wc.flyers = focus.iter().any(|(_, f, ..)| f.is_some_and(|f| matches!(f.mode, crate::flight::MoveMode::Broom | crate::flight::MoveMode::MountFly)));
        // HL's scheduled food (`SUB_Meal_*` levels) is decoration that comes and goes with the
        // meal (client-only, docs/design/ambient-life.md "Meals"): never server collision, so
        // the local prediction (which doesn't collide with it either) agrees.
        want.retain(|&i| !wc.index.regions[i].is_scheduled_food());
        // Focus points -> region bounds (the loader's priority, [`focus_score`]): whoever waits on
        // ground first, players' rings next, standing warm-ups last.
        let points: Vec<(Vec3, FocusKind)> = focus
            .iter()
            .map(|(gt, _, _, urgent, warm)| (gt.translation(), if urgent { FocusKind::Urgent } else if warm { FocusKind::Warm } else { FocusKind::Normal }))
            .collect();
        wc.focus_points.clone_from(&points);
        let index = wc.index.clone();
        let place_r = wc.settings.place_radius_m;
        let score = |i: usize| index.regions[i].bounds.map_or(f32::MAX, |b| focus_score(&points, b, place_r));
        let mut wanted_now: Vec<usize> = want.iter().copied().filter(|i| !wc.regions.contains_key(i)).collect();
        wanted_now.sort_by_key(|&i| ordered(score(i)));
        for i in wanted_now {
            let stamp = BUILT_CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some((cols, first_blocker)) = wc.take_built(i, stamp) {
                // Built before and kept: no tier read, no rebuild (rc89).
                info!("worldcol: {} from memory ({} bodies)", wc.index.regions[i].key, cols.len());
                let todo = pending_from(cols, first_blocker, &points, place_r);
                wc.regions.insert(i, RegionState::Spawning { todo, spawned: vec![] });
                continue;
            }
            let reg = &wc.index.regions[i];
            let dir = reg.detail.clone().expect("near() only yields regions with a detail tier");
            info!("worldcol: loading {} ({})", reg.key, dir.display());
            wc.queue.push(score(i), (i, dir));
            wc.regions.insert(i, RegionState::Loading);
            wc.loading_since.insert(i, (now, false));
        }
        // A build that never finishes used to be silent (the ground under it simply never came).
        for (&i, (since, logged)) in wc.loading_since.iter_mut() {
            if !*logged && now - *since >= LOADING_SLOW_S && matches!(wc.regions.get(&i), Some(RegionState::Loading)) {
                *logged = true;
                warn!("worldcol: {} still loading after {:.0} s ({} queued for {} loader thread(s))", index.regions[i].key, now - *since, wc.queue.lock().0.len(), wc.settings.loader_threads.max(1));
            }
        }
        // Players move (and join elsewhere): keep the backlog ordered by what is near now.
        for (s, (i, _)) in wc.queue.lock().0.iter_mut() {
            *s = score(*i);
        }
        let drop: Vec<usize> = wc.regions.keys().copied().filter(|i| !want.contains(i)).collect();
        let unloads = !drop.is_empty();
        for i in drop {
            // A region still loading is dropped when its result arrives.
            match wc.regions.remove(&i) {
                Some(RegionState::Ready(ents) | RegionState::Spawning { spawned: ents, .. }) => {
                    info!("worldcol: unloading {} ({} colliders)", wc.index.regions[i].key, ents.len());
                    // Time-sliced below: a long jump leaves ~10-15k colliders behind at once.
                    wc.despawn.extend(ents);
                }
                Some(RegionState::Loading) => {
                    wc.regions.insert(i, RegionState::Loading);
                }
                None => {}
            }
        }
        wc.wanted = want;
        // Regions just unloaded count against the kept-build caps from now on.
        if unloads {
            wc.trim_built();
        }
    }
    // Finished loads.
    let finished: Vec<Done> = wc.done.lock().map(|rx| rx.try_iter().collect()).unwrap_or_default();
    for (i, r) in finished {
        wc.loading_since.remove(&i);
        if !wc.wanted.contains(&i) {
            wc.regions.remove(&i);
            // Built all the same: kept for when someone comes back (rc89).
            if let Ok((cols, st)) = &r {
                wc.region_bytes.insert(i, st.bytes);
                let stamp = BUILT_CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                wc.keep_built(i, cols, st.first_blocker(cols.len()), stamp, st.bytes);
            }
            continue;
        }
        let index = wc.index.clone();
        let key = &index.regions[i].key;
        match r {
            Ok((cols, st)) => {
                info!(
                    "worldcol: {key}: {} bodies ({} trimesh instances of {} meshes, {} failed; box {} sphere {} capsule {} convex {}; {} decorative trimesh dropped, {} taken over by objects; {} invisible blockers, {} gated / light cards dropped) in {:.0} ms",
                    st.bodies,
                    st.trimesh_instances,
                    st.trimesh_meshes,
                    st.trimesh_failed,
                    st.shapes.boxes,
                    st.shapes.spheres,
                    st.shapes.capsules,
                    st.shapes.convex,
                    st.decorative,
                    st.claimed,
                    st.blockers,
                    st.gated,
                    st.ms
                );
                for w in st.warnings.iter().take(3) {
                    warn!("worldcol: {key}: {w}");
                }
                // Farthest first (drained from the end): the colliders nearest a focus go in first.
                let first_blocker = st.first_blocker(cols.len());
                wc.region_bytes.insert(i, st.bytes);
                let stamp = BUILT_CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                wc.keep_built(i, &cols, first_blocker, stamp, st.bytes);
                let todo = pending_from(cols, first_blocker, &wc.focus_points, wc.settings.place_radius_m);
                wc.regions.insert(i, RegionState::Spawning { todo, spawned: vec![] });
            }
            Err(e) => {
                warn!("worldcol: {key}: {e}");
                wc.regions.insert(i, RegionState::Ready(vec![]));
            }
        }
    }
    // Time budget (docs/design/transitions.md §6f): this frame's collider operations, from the
    // measured cost per operation. Spawns (nearest a focus first) take it first; despawns get what
    // is left plus a trickle, so they trail behind an arrival instead of competing with it.
    let timed = wc.settings.budget_ms > 0.0;
    let ops = if timed { ((wc.settings.budget_ms * 1000.0 / wc.op_cost.per_op_us()) as usize).max(MIN_OPS_PER_FRAME) } else { usize::MAX };
    let cost = wc.op_cost.clone();
    if timed && (!wc.despawn.is_empty() || wc.regions.values().any(|s| matches!(s, RegionState::Spawning { .. }))) {
        let cost = cost.clone();
        commands.queue(move |_: &mut World| *cost.started.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((std::time::Instant::now(), 0)));
    }
    let mut ops_done = 0usize;
    // Spawn a chunk of the pending regions, nearest a focus first: the ground under a player
    // waiting on a teleport goes in before the rest of the newly wanted ring (it was HashMap
    // order, so a held player could wait behind thousands of far colliders). Within a region,
    // nearest collider first (`todo` is sorted farthest-first and drained from the end).
    let mut budget = wc.settings.spawn_per_frame.min(ops);
    let mut flyer_budget = FLYER_SPAWN_PER_FRAME;
    let index = wc.index.clone();
    let place_r = wc.settings.place_radius_m;
    let near = |i: usize| index.regions[i].bounds.map_or(f32::MAX, |b| focus_score(&wc.focus_points, b, place_r));
    let mut order: Vec<(f32, usize)> = wc.regions.iter().filter(|(_, s)| matches!(s, RegionState::Spawning { .. })).map(|(&i, _)| (near(i), i)).collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, i) in order {
        if budget == 0 {
            break;
        }
        let Some(state) = wc.regions.get_mut(&i) else { continue };
        let RegionState::Spawning { todo, spawned } = state else { continue };
        let n = todo.len().min(budget);
        // Regions only flyers want (WP-FL7 J4): a smaller per-frame share, on top of the budget.
        let n = if wc.flyer_only.contains(&i) {
            let n = n.min(flyer_budget);
            flyer_budget -= n;
            n
        } else {
            n
        };
        budget -= n;
        ops_done += n;
        let at = todo.len() - n;
        // Static world colliders never move: without a GlobalTransform avian's per-tick transform
        // sync, propagation and collider-scale passes skip them (~61k on a server, every fixed tick
        // incl. catch-up ticks; docs/design/transitions.md §6f server trace). avian makes Transform a
        // required component of Position / Rotation, so the transform components are removed right
        // after the spawn. Unit scale (everything `build_tier_colliders*` makes: scale is baked,
        // trimeshes on the loader thread): spawned with explicit Position / Rotation, the cheap
        // path (~3x cheaper per collider than deriving them from a Transform). Anything still
        // scaled is spawned with its Transform so avian's insert hook scales the collider (a
        // collider's scale is only read at insert, and nothing re-inserts it).
        // `OPENHL_WORLDCOL_TRANSFORM=1` keeps the transforms (A/B only).
        let keep_tf = std::env::var("OPENHL_WORLDCOL_TRANSFORM").is_ok_and(|v| v == "1");
        spawned.extend(todo.drain(at..).map(|Pending { collider: c, tf, blocker, .. }| {
            let mut e = if keep_tf {
                commands.spawn((WorldCollider(i), RigidBody::Static, c, tf))
            } else if tf.scale.abs_diff_eq(Vec3::ONE, 1e-4) {
                let mut e = commands.spawn((WorldCollider(i), RigidBody::Static, c, Position(tf.translation), Rotation(tf.rotation)));
                e.remove::<(Transform, GlobalTransform, TransformTreeChanged)>();
                e
            } else {
                let mut e = commands.spawn((WorldCollider(i), RigidBody::Static, c, tf));
                e.remove::<(Transform, GlobalTransform, TransformTreeChanged)>();
                e
            };
            if blocker {
                // `BlockOnlyPawns`: the Overland's characters only (bit 0), as the client's `world::tier`.
                e.insert(colliders::blocker_layers(LayerMask::DEFAULT.0));
            }
            e.id()
        }));
        if todo.is_empty() {
            *state = RegionState::Ready(std::mem::take(spawned));
        }
    }
    // Despawn a chunk of what unloaded regions left (no 15k-collider frame after a long jump).
    let n = wc.despawn.len().min(wc.settings.spawn_per_frame.max(1) * 2);
    // Flyers leave regions behind continuously: their despawns never need to be fast.
    let n = if wc.flyers { n.min(FLYER_SPAWN_PER_FRAME * 2) } else { n };
    let n = if timed { n.min(ops.saturating_sub(ops_done).max(DESPAWN_TRICKLE)) } else { n };
    ops_done += n;
    let at = wc.despawn.len() - n;
    for e in wc.despawn.drain(at..) {
        commands.entity(e).try_despawn();
    }
    if timed && ops_done > 0 {
        commands.queue(move |_: &mut World| {
            let Some((t0, _)) = cost.started.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
            if ops_done < MIN_OPS_PER_FRAME {
                return;
            }
            let us = t0.elapsed().as_secs_f32() * 1e6 / ops_done as f32;
            let old = cost.per_op_us();
            let new = if cost.us_per_op.load(std::sync::atomic::Ordering::Relaxed) == 0 { us } else { old * 0.8 + us * 0.2 };
            cost.us_per_op.store((new * 100.0).clamp(1.0, 1e7) as u32, std::sync::atomic::Ordering::Relaxed);
        });
    }
}

/// [`CollisionSettings::budget_ms`]: at least this many collider operations a frame (progress
/// even when one costs more than the budget), and despawns always get this many.
const MIN_OPS_PER_FRAME: usize = 8;
const DESPAWN_TRICKLE: usize = 16;

#[cfg(test)]
mod tests {
    use super::*;

    /// RC27: the North Hall's padlocked frameless door (`SUB_NorthHall_INT:BP_Door_Template2_2`,
    /// rt_v14 objects.json) is closed once its leaf lies along its doorway
    /// (`SM_HW_DoorwaySmall_05M` at yaw 153°): the exported leaf (yaw 63°) gets +90°; framed doors
    /// and doors without the flag are left alone.
    #[test]
    fn frameless_door_leaf_closes_onto_its_doorway() {
        let p = |v: Value| Some(v);
        assert!(door_leaf_closed_fix(p(serde_json::json!({"hl": {"UseDoorFrame": true}})).as_ref()).is_none());
        assert!(door_leaf_closed_fix(p(serde_json::json!({"hl": {}})).as_ref()).is_none());
        assert!(door_leaf_closed_fix(None).is_none());
        let fix = door_leaf_closed_fix(p(serde_json::json!({"hl": {"UseDoorFrame": false}})).as_ref()).expect("frameless");
        let t = parse_tf(&[-72.2253, -28.0, -203.5261, 0.0, 0.52251, 0.0, 0.852633, 1.0, 1.0, 1.0]).unwrap();
        let closed = door_leaf_closed_world(&t, &t, fix);
        let doorway = Quat::from_xyzw(0.0, 0.97237, 0.0, 0.23345).normalize(); // yaw 153°
        assert!((closed.rotation * Vec3::X).dot(doorway * Vec3::X) > 0.999, "leaf spans the doorway");
        assert!(closed.translation.distance(t.translation) < 1e-4, "turns about its hinge");
        // A non-uniformly scaled root (BP_Door_Template3, scale z 1.344) keeps an unsheared leaf.
        let s = parse_tf(&[-96.0061, -27.0, -188.0883, 0.0, -0.852637, 0.0, 0.522504, 1.0, 1.0, 1.34415]).unwrap();
        let c = door_leaf_closed_world(&s, &s, fix);
        assert!(c.translation.distance(s.translation) < 1e-4 && c.scale.is_finite());
        assert!((c.rotation * Vec3::X).dot(s.rotation * Vec3::Z).abs() > 0.999);
    }

    /// RC23 (render-132 part 5, "0 walkable proxies"): HL's `_COL` meshes are complex-as-simple,
    /// so their sidecars have no simple shapes; a proxy built from shapes alone is `None` — which
    /// is what every Grand Staircase manager got since 2026-10-02. The proxy falls back to the glb's
    /// trimesh, placed with the instance scale baked in (as the tier loaders do).
    #[test]
    fn col_mesh_proxy_falls_back_to_the_glb_trimesh() {
        let dir = std::env::temp_dir().join(format!("openhl-colproxy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let (sidecar, glb) = (dir.join("SM_HW_GST_StairMovingInner_COL.json"), dir.join("SM_HW_GST_StairMovingInner_COL.glb"));
        std::fs::write(&sidecar, fixtures::trimesh_only_sidecar("/Game/Environment/Hogwarts/SUB_GrandStaircaseTower/Static_Mesh/Kit_INT/SM_HW_GST_StairMovingInner_COL")).unwrap();
        std::fs::write(&glb, fixtures::quad_glb(1.0)).unwrap();
        assert!(mesh_shape_collider(&sidecar, Transform::IDENTITY, None).is_none(), "shapes alone: nothing (the RC22 bug)");
        let proxy = mesh_proxy(&sidecar, &glb, None).expect("trimesh proxy");
        assert!(matches!(proxy, MeshProxy::Trimesh(_)));
        let tf = Transform { translation: Vec3::new(10.0, 5.0, -3.0), rotation: Quat::from_rotation_y(0.4), scale: Vec3::new(2.0, 1.0, -1.0) };
        let (c, placed) = place_proxy(&proxy, tf).expect("placed");
        assert_eq!((placed.translation, placed.scale), (tf.translation, Vec3::ONE), "scale is baked, not carried");
        let aabb = c.shape_scaled().compute_local_aabb();
        assert!((aabb.maxs.x - 2.0).abs() < 1e-4 && (aabb.maxs.z - 1.0).abs() < 1e-4, "{aabb:?}");
        // A sidecar with simple shapes builds those, as before.
        std::fs::write(&sidecar, r#"{"path": "/Game/x/SM_Box", "collision": {"shapes": [{"type": "box", "center": [0, 0.5, 0], "rotation": [0, 0, 0, 1], "half_extents": [1, 0.5, 1]}], "use_trimesh": false}}"#).unwrap();
        assert!(matches!(mesh_proxy(&sidecar, &glb, None), Some(MeshProxy::Shapes(s)) if s.len() == 1));
        // No collision block at all: no proxy.
        std::fs::write(&sidecar, r#"{"path": "/Game/x/SM_None"}"#).unwrap();
        assert!(mesh_proxy(&sidecar, &glb, None).is_none());
        // rc179: HL's `_COL` meshes say complex-as-simple and keep their trimesh; a mesh HL gives no simple collision
        // (the Hufflepuff tunnel's `SM_HW_SD_SealedDoor_Ceiling`) has none.
        std::fs::write(&sidecar, r#"{"path": "/Game/x/SM_Floor_COL", "collision": {"shapes": [], "use_trimesh": true, "body": "complex_as_simple"}}"#).unwrap();
        assert!(matches!(mesh_proxy(&sidecar, &glb, None), Some(MeshProxy::Trimesh(_))));
        std::fs::write(&sidecar, r#"{"path": "/Game/x/SM_HW_SD_SealedDoor_Ceiling", "collision": {"shapes": [], "use_trimesh": true, "body": "no_simple"}}"#).unwrap();
        assert!(mesh_proxy(&sidecar, &glb, None).is_none());
        let mc = read_sidecar(&sidecar, &mut vec![]);
        assert!(!mc.has_collision && mc.decorative, "left out like a decorative fallback (counted in `decorative`)");
        for f in [&sidecar, &glb] {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// RC22: a level instance an objects.json *moving* part takes over (the Grand Staircase's
    /// `_COL` proxies, `in_level` + `level_t`) is not static server collision; parts that keep the
    /// tier's collider (`keep_collider`), that don't move, or that aren't in the level are.
    /// rc154: a tier built with its meshes read on 4 threads gives the colliders, order, stats and warnings of one
    /// thread (trimesh and simple-shape meshes, scaled and mirrored instances, a missing glb, a mesh with no collision,
    /// a mesh another tier already put in the cache).
    #[test]
    fn parallel_mesh_reads_build_the_same_tier() {
        let dir = std::env::temp_dir().join(format!("openhl-parbuild-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp tier dir");
        let mut meshes = serde_json::Map::new();
        let mut instances = vec![];
        for i in 0..12 {
            let name = format!("SM_Par{i}");
            let side = format!("{name}.json");
            let sidecar = match i % 4 {
                3 => r#"{"path": "/Game/x/SM_Box", "collision": {"shapes": [{"type": "box", "center": [0, 0.5, 0], "rotation": [0, 0, 0, 1], "half_extents": [1, 0.5, 1]}], "use_trimesh": false}}"#.to_owned(),
                2 if i == 6 => r#"{"path": "/Game/x/SM_None"}"#.to_owned(),
                _ => fixtures::trimesh_only_sidecar(&format!("/Game/x/{name}")),
            };
            std::fs::write(dir.join(&side), sidecar).unwrap();
            if i != 5 {
                std::fs::write(dir.join(format!("{name}.glb")), fixtures::quad_glb(0.5 + i as f32)).unwrap();
            }
            meshes.insert(name.clone(), serde_json::json!({"glb": format!("{name}.glb"), "sidecar": side, "path": format!("/Game/x/{name}")}));
            let s = if i % 2 == 0 { 1.0 } else { -2.0 };
            instances.push(serde_json::json!({"mesh": name, "source": "t", "transforms": [[i as f32, 0, 0, 0, 0, 0, 1, 1, 1, 1], [0, i as f32, 3, 0, 0.383, 0, 0.924, s, 1, 1]]}));
        }
        std::fs::write(dir.join("level.json"), serde_json::json!({"format": 1, "meshes": meshes, "instances": instances}).to_string()).unwrap();
        let run = |threads: usize| {
            let mut cache = MeshCache::default();
            // A mesh already cached by an earlier tier is not read again.
            build_tier_colliders_with(&dir, &mut cache, None, 1).expect("warm");
            let warm = build_tier_colliders_with(&dir, &mut cache, None, threads).expect("cached tier");
            let cold = build_tier_colliders_with(&dir, &mut MeshCache::default(), None, threads).expect("tier");
            let key = |(cols, st): &(Vec<(Collider, Transform)>, TierColStats)| {
                let c: Vec<String> = cols.iter().map(|(c, tf)| format!("{:?} {:?}", c.shape_scaled().compute_local_aabb(), tf)).collect();
                (c, st.bodies, st.trimesh_instances, st.trimesh_meshes, st.trimesh_failed, st.no_collision, st.warnings.clone(), st.read_bytes)
            };
            (key(&cold), key(&warm))
        };
        let (one, four) = (run(1), run(4));
        assert_eq!(one, four);
        let (cold, warm) = one;
        assert_eq!(cold.4, 1, "the missing glb fails once");
        assert!(cold.6.iter().any(|w| w.contains("SM_Par5")), "{:?}", cold.6);
        let level = std::fs::metadata(dir.join("level.json")).unwrap().len();
        assert!(cold.1 > 15 && cold.7 > level, "{} bodies, {} bytes read", cold.1, cold.7);
        assert_eq!(warm.7, level, "a cached mesh is not read again: only level.json");
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn level_blockers_become_static_bodies() {
        // A tier holding only HL's invisible walls (level.json `blockers`, GATHER_VERSION 3).
        let dir = std::env::temp_dir().join(format!("openhl-blockers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp tier dir");
        let corners: Vec<[f32; 3]> = (0..8).map(|i| [if i & 1 == 0 { -3.5 } else { 3.5 }, if i & 2 == 0 { -5.0 } else { 5.0 }, if i & 4 == 0 { -1.0 } else { 1.0 }]).collect();
        let level = serde_json::json!({
            "format": 1, "meshes": {}, "instances": [],
            "blockers": [
                {"c": [115.75, 2.19, -200.7], "hulls": [corners], "class": "BP_TriggerBox_C", "source": "SUB_ViaductCourtyard_Tech:Collision_Box_Player_6.CollisionComp"},
                {"c": [0.0, 0.0, 0.0], "hulls": [], "class": "BlockingVolume", "source": "empty"}
            ]
        });
        std::fs::write(dir.join("level.json"), level.to_string()).expect("write level.json");
        let (cols, st) = build_tier_colliders_from(&dir, &mut MeshCache::default(), None).expect("tier");
        assert_eq!((cols.len(), st.blockers, st.bodies), (1, 1, 1));
        assert_eq!(cols[0].1.translation, Vec3::new(115.75, 2.19, -200.7));
        assert!(st.warnings.iter().any(|w| w.contains("empty")), "{:?}", st.warnings);
        // Pre-v3 level.json (no `blockers`) still parses.
        std::fs::write(dir.join("level.json"), r#"{"format": 1, "meshes": {}, "instances": []}"#).expect("write");
        assert_eq!(build_tier_colliders_from(&dir, &mut MeshCache::default(), None).expect("old tier").1.blockers, 0);
        let _ = std::fs::remove_file(dir.join("level.json"));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn claimed_level_instances_follow_the_client_claims() {
        let dir = std::env::temp_dir().join(format!("openhl-claims-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp tier dir");
        let objects = serde_json::json!({
            "objects": [{
                "id": "SUB_GrandStaircaseLower_TECH:BP_FlyingStairManager_Bottom", "family": "staircase", "t": [82.9, -11.0, -110.7, 0, 0, 0, 1, 1, 1, 1],
                "parts": [
                    {"name": "NODE_AddStaticMeshComponent-0", "type": "StaticMeshComponent", "mesh": "SM_HW_GST_StairMovingInner_COL", "t": [82.88, -11.18, -110.7, 0, 0, 0, 1, 1, 1, 1],
                     "collision": true, "in_level": true, "moves": true, "level_t": [82.8813, -11.18, -110.7043, 0.0, -0.976296, 0.0, 0.216441, -1.0, 1.0, 1.0]},
                    {"name": "kept", "type": "StaticMeshComponent", "mesh": "SM_Kept", "t": [1, 2, 3, 0, 0, 0, 1, 1, 1, 1],
                     "collision": true, "in_level": true, "moves": true, "keep_collider": true, "level_t": [1.0, 2.0, 3.0, 0, 0, 0, 1, 1, 1, 1]},
                    {"name": "static", "type": "StaticMeshComponent", "mesh": "SM_Static", "t": [4, 5, 6, 0, 0, 0, 1, 1, 1, 1],
                     "collision": true, "in_level": true, "moves": false, "level_t": [4.0, 5.0, 6.0, 0, 0, 0, 1, 1, 1, 1]},
                    {"name": "InTrigger", "type": "StaticMeshComponent", "mesh": "Cylinder", "t": [82.88, -1.0, -110.7, 0, 0, 0, 1, 15, 20, 15], "collision": false, "moves": true}
                ]
            }]
        });
        std::fs::write(dir.join("objects.json"), objects.to_string()).expect("write objects.json");
        let c = claimed_level_instances(&dir);
        let stair = c.get("SM_HW_GST_StairMovingInner_COL").expect("the stair proxy is claimed");
        // The level instance's own transform floats quantise to the same centimetres.
        assert!(stair.contains(&quant_cm(parse_tf(&[82.8813, -11.18, -110.7043, 0.0, -0.976296, 0.0, 0.216441, -1.0, 1.0, 1.0]).unwrap().translation)));
        assert!(!stair.contains(&quant_cm(Vec3::new(82.88, -10.18, -110.7))), "the next section's proxy is a different claim");
        assert!(!c.contains_key("SM_Kept"), "keep_collider leaves the tier's collider");
        assert!(!c.contains_key("SM_Static"), "a part that doesn't move keeps its static collision");
        assert!(!c.contains_key("Cylinder"), "not in the level: nothing to take over");
        assert!(claimed_level_instances(&dir.join("missing")).is_empty(), "no objects.json: no claims");
        let _ = std::fs::remove_file(dir.join("objects.json"));
        let _ = std::fs::remove_dir(&dir);
    }

    /// The flight ground lookup interpolates the landscape grid, honours holes, and is exact on
    /// the vertices (where the heightfield collider has the same heights).
    #[test]
    fn terrain_height_lookup() {
        // 2x2 quads of 1 m from (10, 0, 20); vertex heights rise 1 m per column (x).
        let (q, v) = (2usize, 3usize);
        let y: Vec<f32> = (0..v * v).map(|i| 5.0 + (i % v) as f32).collect();
        let mut c = HeightComp { origin: Vec3::new(10.0, 0.0, 20.0), inv: Mat2::IDENTITY, q, v, y, hole: None, min: Vec2::new(10.0, 20.0), max: Vec2::new(12.0, 22.0) };
        assert_eq!(c.at(10.0, 20.0), Some(5.0));
        assert_eq!(c.at(12.0, 22.0), Some(7.0));
        assert!((c.at(10.5, 21.3).unwrap() - 5.5).abs() < 1e-5);
        assert_eq!(c.at(9.9, 21.0), None, "outside");
        c.hole = Some(vec![false, true, false, false]);
        assert_eq!(c.at(11.5, 20.5), None, "hole quad");
        assert!(c.at(10.5, 20.5).is_some());
    }

    /// The server collides with what a default-look client builds: no season/holiday variant
    /// regions, and season-selector parts only when they exist in [`collision_season`].
    #[test]
    fn hlod_shells_never_collide() {
        use colliders::server_collides;
        assert!(!server_collides("shell", true) && !server_collides("shell", false));
        assert!(server_collides("overland_tile", true) && !server_collides("interior", false));
        assert!(server_collides("dungeon", false));
        #[cfg(feature = "net")]
        assert_eq!(colliders::client_only_layers(), crate::net::client_only_layers());
    }

    /// A `/tp` target whose terrain tile is still loading (on a cold cache: being built) is
    /// "building" (the server keeps holding the player); one whose regions are all in, or that no
    /// region covers, is not.
    #[test]
    fn ground_building_while_the_region_loads() {
        let region = Region { key: "ol_hn_aw".into(), kind: "overland_tile".into(), always_loaded: false, bounds: Some((Vec3::new(400.0, -50.0, -720.0), Vec3::new(440.0, 50.0, -680.0))), detail: Some(PathBuf::from("ol_hn_aw/detail")) };
        let index = WorldIndex { dir: PathBuf::new(), regions: vec![region], player_start: None, origin_ue_cm: [0.0; 3] };
        let mut wc = WorldCollision::new(index, CollisionSettings { loader_threads: 1, ..Default::default() });
        let hm = Vec3::new(416.6, 1.8, -693.2);
        assert!(!wc.ground_building(hm), "not wanted yet: nothing in progress");
        wc.wanted.insert(0);
        assert!(wc.ground_building(hm), "queued");
        wc.regions.insert(0, RegionState::Loading);
        assert!(wc.ground_building(hm) && !wc.ground_ready(hm), "loading (a cold tier build)");
        wc.regions.insert(0, RegionState::Ready(vec![]));
        assert!(!wc.ground_building(hm) && wc.ground_ready(hm));
        assert!(!wc.ground_building(Vec3::new(5000.0, 0.0, 5000.0)), "no region there");
    }

    /// Placement clearance, pure: a 2 x 1 m table (top at 0.8 m) on a floor at y 0. A landing in it
    /// moves to the nearest floor beside it (not the table top 0.8 m up); a clear landing stays.
    #[test]
    fn clearance_search_steps_out_of_a_table() {
        let table = |p: Vec3| p.x.abs() < 1.0 + 0.32 && p.z.abs() < 0.5 + 0.32 && p.y < 0.8;
        let floors = |x: f32, z: f32, _y: f32| if x.abs() < 1.0 && z.abs() < 0.5 { vec![0.8, 0.0] } else { vec![0.0] };
        assert_eq!(search_clear_feet(Vec3::new(3.0, 0.0, 0.0), 4.0, floors, table, |_| true), Placement::Clear);
        let Placement::Moved { feet, dist, .. } = search_clear_feet(Vec3::new(0.3, 0.0, 0.1), 4.0, floors, table, |_| true) else { panic!("no pose found") };
        assert!(!table(feet) && feet.y == 0.0, "{feet}");
        assert!(dist < 1.2, "nearest side of the table: {dist}");
        // Nothing free anywhere: says so (the caller keeps the landing).
        assert!(matches!(search_clear_feet(Vec3::ZERO, 2.0, floors, |_| true, |_| true), Placement::NoneFound { .. }));
    }

    /// Placement clearance against real avian colliders: a landing whose capsule is in a table
    /// moves out to the floor beside it, clear of the table; a landing on open floor stays.
    #[test]
    fn clear_feet_against_colliders() {
        use std::time::Duration;

        use bevy::{asset::AssetPlugin, ecs::system::RunSystemOnce, time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 40.0), Transform::from_xyz(0.0, -0.5, 0.0)));
        // A Great Hall-like table: 6 x 1 m top at 0.8 m, legs to the floor.
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(6.0, 0.8, 1.0), Transform::from_xyz(0.0, 0.4, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        let none = |_: Entity| false;
        let (inside, open) = (Vec3::new(0.5, 0.0, 0.2), Vec3::new(0.0, 0.0, 3.0));
        let r = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| {
                let f = SpatialQueryFilter::default();
                (capsule_blocked(&s, &f, &none, inside), clear_feet(&s, &f, &none, inside, CLEAR_SEARCH_RADIUS_M), clear_feet(&s, &f, &none, open, CLEAR_SEARCH_RADIUS_M), column_floors(&s, &f, &none, 0.0, 0.0, 0.0))
            })
            .expect("spatial query");
        assert!(r.0, "a landing inside the table is blocked");
        let Placement::Moved { feet, dist, .. } = r.1 else { panic!("{:?}", r.1) };
        assert!(feet.y.abs() < 0.05 && feet.z.abs() >= 0.5 + 0.32, "beside the table on the floor: {feet}");
        assert!(dist < 1.2, "{dist}");
        assert_eq!(r.2, Placement::Clear);
        assert!(r.3.iter().any(|y| (y - 0.8).abs() < 0.01), "the table top is a floor: {:?}", r.3);
    }

    /// render-128: of a column's floors, a body lands on the one at / under the asked height (a
    /// step's worth above still counts), else the nearest above.
    #[test]
    fn landing_floor_prefers_the_floor_under_clutter() {
        // Herbology: beam 14.45, roots 13.9, floor 11.4; arrival asked at 12.9.
        assert_eq!(landing_floor(&[14.45, 13.9, 11.4], 12.9), Some(11.4));
        // Great Hall: blocker top 13.43, table top 10.83, floor 10.05; `/tp` asked at 12.5.
        assert_eq!(landing_floor(&[13.43, 10.83, 10.05], 12.5), Some(10.83));
        // A step / a target a little under the floor: the surface just above.
        assert_eq!(landing_floor(&[10.5, 7.0], 10.0), Some(10.5));
        // Under the ground with nothing below: the nearest surface above.
        assert_eq!(landing_floor(&[20.0, 12.0], 10.0), Some(12.0));
        assert_eq!(landing_floor(&[], 10.0), None);
    }

    /// Static colliders in a fresh physics app, for the spatial-query tests below.
    fn spatial_app(bodies: &[(Collider, Vec3)]) -> App {
        use std::time::Duration;

        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        for (c, at) in bodies {
            app.world_mut().spawn((RigidBody::Static, c.clone(), Transform::from_translation(*at)));
        }
        for _ in 0..4 {
            app.update();
        }
        app
    }

    /// render-128 (Great Hall): a column through HL's invisible blocker over a table lists the
    /// blocker's top, the table top under it and the floor under the table (a solid resting on
    /// another no longer hides the lower one's top).
    #[test]
    fn column_floors_see_through_stacked_solids() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = spatial_app(&[
            (Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0)),
            (Collider::cuboid(6.0, 0.78, 1.1), Vec3::new(0.0, 0.39, 0.0)),
            (Collider::cuboid(6.0, 2.62, 1.1), Vec3::new(0.0, 0.78 + 1.31, 0.0)),
        ]);
        let floors = app
            .world_mut()
            .run_system_once(|s: SpatialQuery| column_floors_in(&s, &SpatialQueryFilter::default(), &|_| false, 0.0, 0.1, 4.5, -1.5))
            .expect("spatial query");
        let has = |y: f32| floors.iter().any(|f| (f - y).abs() < 0.01);
        assert!(has(3.4) && has(0.78) && has(0.0), "blocker top, table top and floor: {floors:?}");
    }

    /// render-128 (Herbology_Forgotten_Dungeon): a blocked landing in a root mass moves to the floor
    /// beside it, not onto a 0.3 m beam a little above (cheaper by height, but a body balances on
    /// it and falls off); a floor pose has ground under its footprint, the beam does not.
    #[test]
    fn clearance_skips_a_beam_for_the_floor() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = spatial_app(&[
            (Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0)),
            // The roots: a mass 1.6 m across, taller than the search window over the landing.
            (Collider::cuboid(1.6, 3.5, 1.6), Vec3::new(0.0, 1.75, 0.0)),
            // A beam beside it: 0.3 m wide, top 1.4 m over the floor.
            (Collider::cuboid(6.0, 0.2, 0.3), Vec3::new(0.0, 1.3, 1.3)),
        ]);
        let landing = Vec3::new(0.0, 1.0, 0.0);
        let r = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| {
                let (f, none) = (SpatialQueryFilter::default(), |_: Entity| false);
                let unsupported = search_clear_feet(landing, CLEAR_SEARCH_RADIUS_M, |x, z, y| column_floors(&s, &f, &none, x, z, y), |p| capsule_blocked(&s, &f, &none, p), |_| true);
                (
                    unsupported,
                    clear_feet(&s, &f, &none, landing, CLEAR_SEARCH_RADIUS_M),
                    supported(&s, &f, &none, Vec3::new(0.0, 1.4, 1.3)),
                    supported(&s, &f, &none, Vec3::new(3.0, 0.0, 3.0)),
                    supported(&s, &f, &none, Vec3::new(0.0, 0.0, 0.8 + 0.4)),
                )
            })
            .expect("spatial query");
        let Placement::Moved { feet: on_beam, .. } = r.0 else { panic!("{:?}", r.0) };
        assert!((on_beam.y - 1.4).abs() < 0.02, "without the footprint check the beam wins: {on_beam}");
        let Placement::Moved { feet, .. } = r.1 else { panic!("{:?}", r.1) };
        assert!(feet.y.abs() < 0.02, "on the floor, not the beam: {feet}");
        assert!(!r.2, "a 0.3 m beam does not carry the footprint");
        assert!(r.3, "open floor does");
        assert!(r.4, "the floor at the foot of the roots does");
    }

    /// The door parse shared by the server's blockers and the headless bots' mirror.
    #[cfg(feature = "net")]
    #[test]
    fn door_defs_read_padlocked_leaves() {
        let v: Value = serde_json::from_str(
            r#"{"asset_root": "../..", "objects": [
                {"id": "a", "family": "door", "t": [1, 2, 3, 0, 0, 0, 1], "params": {"lock": {"locked": true, "difficulty": "Level_2"}},
                 "parts": [{"name": "DoorMesh", "mesh": "SM_Door", "t": [1, 2, 3.5, 0, 0, 0, 1]}]},
                {"id": "b", "family": "door", "t": [5, 0, 0, 0, 0, 0, 1], "parts": []},
                {"id": "c", "family": "chest", "t": [0, 0, 0, 0, 0, 0, 1]}]}"#,
        )
        .unwrap();
        let d = door_defs(Path::new("w/r/detail"), &v);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].id.as_str(), d[0].pos, d[0].lock), ("a", Vec3::new(1.0, 2.0, 3.0), Some(Some(2))));
        let (side, tf) = d[0].leaf.clone().unwrap();
        assert!(side.ends_with("meshes/SM_Door.json") && tf.translation == Vec3::new(1.0, 2.0, 3.5));
        assert!(d[1].lock.is_none() && d[1].leaf.is_none());
    }

    /// rc89: a waiting player's place radius goes before everything, a player's ring before a
    /// standing warm-up; distance orders the rest.
    #[test]
    fn urgent_ground_goes_first_and_warmups_last() {
        let b = |x: f32| (Vec3::new(x, -5.0, -5.0), Vec3::new(x + 10.0, 5.0, 5.0));
        let warm = (Vec3::ZERO, FocusKind::Warm);
        let player = (Vec3::new(200.0, 0.0, 0.0), FocusKind::Normal);
        let joining = (Vec3::new(500.0, 0.0, 0.0), FocusKind::Urgent);
        let pts = [warm, player, joining];
        let under_warm = focus_score(&pts, b(-5.0), 8.0);
        let near_player = focus_score(&pts, b(210.0), 8.0);
        let under_joiner = focus_score(&pts, b(495.0), 8.0);
        let ring_of_joiner = focus_score(&pts, b(520.0), 8.0);
        assert!(under_joiner < near_player && near_player < under_warm, "{under_joiner} {near_player} {under_warm}");
        // Outside its place radius an urgent focus is a plain one (its whole ring is not urgent).
        assert!((ring_of_joiner - 20.0).abs() < 1e-3, "{ring_of_joiner}");
        assert!(near_player < ring_of_joiner, "10 m from a player beats 20 m from the joiner outside its place radius");
        assert_eq!(focus_score(&[], b(0.0), 8.0), f32::MAX);
    }

    /// rc89: the 2-vCPU realm host gets two loader threads (it had one).
    #[test]
    fn two_loader_threads_at_least() {
        if std::env::var_os("OPENHL_WORLDCOL_THREADS").is_some() {
            return;
        }
        assert_eq!((loader_threads(1), loader_threads(2), loader_threads(4), loader_threads(8), loader_threads(28)), (2, 2, 2, 4, 4));
    }

    /// A tier source whose materialisation panics (a broken export).
    struct PanickingSource;
    impl TierSource for PanickingSource {
        fn ensure_tier(&self, _: &Path) -> Result<(), String> {
            panic!("broken tier export");
        }
        fn ensure_mesh(&self, _: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    /// rc89: a panicking build is that region's error, not the loader thread's death (with one
    /// loader thread every later region stayed "loading" forever).
    #[test]
    fn a_panicking_build_is_an_error_and_the_loader_lives_on() {
        let mut cache = MeshCache::default();
        let r = run_job(Path::new("w/regions/x/detail"), &mut cache, Some(&PanickingSource));
        let e = r.expect_err("an error, not a panic");
        assert!(e.contains("panicked") && e.contains("broken tier export"), "{e}");
        // The same loader carries on with the next job (a missing level.json: a plain error).
        let r = run_job(Path::new("w/regions/y/detail"), &mut cache, None);
        assert!(r.is_err_and(|e| !e.contains("panicked")));

        // The real thread: a panicking job, then a good one, both answered.
        let dir = std::env::temp_dir().join(format!("openhl_wc_panic_{}", std::process::id()));
        let good = dir.join("regions").join("good").join("detail");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("level.json"), r#"{"meshes": {}, "instances": []}"#).unwrap();
        let regions = vec![
            Region { key: "bad".into(), kind: "castle_wing".into(), always_loaded: false, bounds: None, detail: Some(dir.join("regions").join("bad").join("detail")) },
            Region { key: "good".into(), kind: "castle_wing".into(), always_loaded: false, bounds: None, detail: Some(good.clone()) },
        ];
        let index = WorldIndex { dir: dir.clone(), regions, player_start: None, origin_ue_cm: [0.0; 3] };
        let wc = WorldCollision::with_source(index, CollisionSettings { loader_threads: 1, ..Default::default() }, Some(Arc::new(PanickingOnBad)));
        wc.queue.push(0.0, (0, dir.join("regions").join("bad").join("detail")));
        wc.queue.push(1.0, (1, good.clone()));
        let rx = wc.done.lock().unwrap();
        let mut got = vec![];
        for _ in 0..2 {
            got.push(rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the one loader thread answered both"));
        }
        drop(rx);
        got.sort_by_key(|(i, _)| *i);
        assert!(got[0].1.as_ref().is_err_and(|e| e.contains("panicked")));
        assert!(got[1].1.as_ref().is_ok_and(|(c, _)| c.is_empty()));
        let _ = std::fs::remove_file(good.join("level.json"));
        for d in [good.clone(), good.parent().unwrap().to_path_buf(), dir.join("regions"), dir.clone()] {
            let _ = std::fs::remove_dir(d);
        }
    }

    /// Panics for the "bad" region only.
    struct PanickingOnBad;
    impl TierSource for PanickingOnBad {
        fn ensure_tier(&self, dir: &Path) -> Result<(), String> {
            if dir.to_string_lossy().contains("bad") {
                panic!("broken tier export");
            }
            Ok(())
        }
        fn ensure_mesh(&self, _: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    /// rc89: a region built once spawns from memory when wanted again (no rebuild), until the
    /// collision season changes; the LRU keeps at most the cap of regions that are out.
    #[test]
    fn built_regions_are_kept_for_a_reload() {
        let region = |k: &str| Region { key: k.into(), kind: "castle_wing".into(), always_loaded: false, bounds: Some((Vec3::splat(-1.0), Vec3::splat(1.0))), detail: Some(PathBuf::from(k)) };
        let index = WorldIndex { dir: PathBuf::new(), regions: (0..3).map(|k| region(&format!("r{k}"))).collect(), player_start: None, origin_ue_cm: [0.0; 3] };
        let mut wc = WorldCollision::new(index, CollisionSettings { loader_threads: 1, ..Default::default() });
        let cols = vec![(Collider::cuboid(1.0, 1.0, 1.0), Transform::default()), (Collider::sphere(0.5), Transform::from_xyz(3.0, 0.0, 0.0))];
        wc.keep_built(0, &cols, 1, 1, 100);
        let (back, fb) = wc.take_built(0, 2).expect("kept");
        assert_eq!((back.len(), fb), (2, 1));
        assert!(wc.take_built(1, 3).is_none(), "never built");
        // Another season: stale, dropped.
        wc.built.get_mut(&0).unwrap().season = (season_stamp().0 ^ 1, 0);
        assert!(wc.take_built(0, 4).is_none() && !wc.built.contains_key(&0));
        // Nearest-first spawn order from a kept build: the focus's collider is drained first.
        let todo = pending_from(cols, 1, &[(Vec3::new(3.0, 0.0, 0.0), FocusKind::Urgent)], 8.0);
        assert!(todo.last().is_some_and(|t| t.tf.translation.x == 3.0 && t.blocker), "nearest last (drained first), blocker flag kept");
    }

    /// rc117: kept builds are capped by bytes as well as by count; only regions out are dropped,
    /// least recently used first, and a region in (whatever its size or age) is never dropped.
    #[test]
    fn kept_builds_are_capped_by_bytes_lru_first() {
        // (region, last used, bytes, in now)
        let kept = [(1, 10, 100, false), (2, 30, 100, false), (3, 5, 500, true), (4, 20, 100, false)];
        assert!(kept_to_evict(&kept, 64, 0).is_empty(), "no byte cap, under the count cap");
        assert!(kept_to_evict(&kept, 64, 300).is_empty(), "the regions out hold 300: at the cap");
        assert_eq!(kept_to_evict(&kept, 64, 250), vec![1], "oldest region out first");
        assert_eq!(kept_to_evict(&kept, 64, 100), vec![1, 4]);
        assert_eq!(kept_to_evict(&kept, 64, 1), vec![1, 4, 2], "every region out, never the one in");
        assert_eq!(kept_to_evict(&kept, 2, 0), vec![1, 4], "count cap as before (rc89)");
        // Through the resource: a kept build of a region out over the byte cap goes once the next
        // build is kept; the newest stays.
        let region = |k: &str| Region { key: k.into(), kind: "castle_wing".into(), always_loaded: false, bounds: Some((Vec3::splat(-1.0), Vec3::splat(1.0))), detail: Some(PathBuf::from(k)) };
        let index = WorldIndex { dir: PathBuf::new(), regions: (0..3).map(|k| region(&format!("r{k}"))).collect(), player_start: None, origin_ue_cm: [0.0; 3] };
        let mut wc = WorldCollision::new(index, CollisionSettings { loader_threads: 1, ..Default::default() });
        let cols = vec![(Collider::cuboid(1.0, 1.0, 1.0), Transform::default())];
        let half = keep_mb() * 1024 * 1024 / 2 + 1;
        wc.keep_built(0, &cols, 1, 1, half);
        wc.keep_built(1, &cols, 1, 2, half);
        assert!(!wc.built.contains_key(&0) && wc.built.contains_key(&1), "over the byte cap: the older region out dropped");
        // A region in is kept whatever it holds; it counts once it unloads.
        wc.regions.insert(2, RegionState::Ready(vec![]));
        wc.keep_built(2, &cols, 1, 3, half);
        assert!(wc.built.contains_key(&1) && wc.built.contains_key(&2));
        wc.regions.remove(&2);
        wc.trim_built();
        assert!(!wc.built.contains_key(&1) && wc.built.contains_key(&2), "after the unload the older one goes");
    }

    /// rc117: a loader thread's mesh cache drops its least recently used meshes over the budget and
    /// never one the last tier build used.
    #[test]
    fn mesh_cache_drops_least_recently_used_over_budget() {
        let mut cache = MeshCache::default();
        for (k, used, bytes) in [("a", 1, 400), ("b", 2, 400), ("c", 3, 400), ("d", 4, 10)] {
            cache.0.insert(k.into(), MeshCol { used, bytes, ..Default::default() });
        }
        cache.1 = 4;
        cache.trim(0);
        assert_eq!(cache.0.len(), 4, "0 = unbounded");
        cache.trim(900);
        let mut left: Vec<&str> = cache.0.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["b", "c", "d"], "the oldest goes first, until 810 <= 900");
        cache.0.get_mut("c").unwrap().used = 4;
        cache.trim(1);
        let mut left: Vec<&str> = cache.0.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["c", "d"], "meshes the last build used stay over the budget");
    }

    /// A build's byte estimate counts shared shapes once.
    #[test]
    fn collider_bytes_count_shared_shapes_once() {
        let c = colliders::trimesh(vec![Vec3::ZERO, Vec3::X, Vec3::Z, Vec3::new(1.0, 0.0, 1.0)], vec![[0, 1, 2], [1, 3, 2]]).expect("trimesh");
        let mut seen = HashSet::new();
        let one = collider_bytes(&c, &mut seen);
        assert!(one > 0);
        assert_eq!(collider_bytes(&c.clone(), &mut seen), 0, "the same Arc again");
    }

    /// rc89: the streaming system with urgent / warm foci initialises and runs in a World (its
    /// focus query reads Flight, LinearVelocity and both markers), and a warm focus's region is
    /// requested like any other.
    #[test]
    fn stream_collision_initialises_with_priority_foci() {
        use bevy::{asset::AssetPlugin, transform::TransformPlugin};
        let region = Region { key: "r0".into(), kind: "castle_wing".into(), always_loaded: false, bounds: Some((Vec3::splat(-10.0), Vec3::splat(10.0))), detail: Some(PathBuf::from("missing/r0/detail")) };
        let index = WorldIndex { dir: PathBuf::new(), regions: vec![region], player_start: None, origin_ue_cm: [0.0; 3] };
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default(), CollisionStreamPlugin));
        app.init_asset::<Mesh>();
        app.insert_resource(WorldCollision::new(index, CollisionSettings { loader_threads: 1, ..Default::default() }));
        app.world_mut().spawn((CollisionFocus, WarmFocus, Transform::default(), GlobalTransform::default()));
        app.world_mut().spawn((CollisionFocus, UrgentFocus, Transform::from_xyz(2.0, 0.0, 0.0), GlobalTransform::from_xyz(2.0, 0.0, 0.0)));
        app.finish();
        app.cleanup();
        for _ in 0..3 {
            app.update();
        }
        let wc = app.world().resource::<WorldCollision>();
        assert!(wc.wanted.contains(&0), "wanted");
        assert_eq!(wc.focus_points.iter().filter(|(_, k)| *k == FocusKind::Urgent).count(), 1);
        assert_eq!(wc.focus_points.iter().filter(|(_, k)| *k == FocusKind::Warm).count(), 1);
    }

    #[test]
    fn utc_month_day_matches_known_dates() {
        assert_eq!(utc_month_day(0), (1, 1));
        assert_eq!(utc_month_day(1_793_318_400), (10, 30)); // 2026-10-30 00:00 UTC
        assert_eq!(utc_month_day(1_709_164_800), (2, 29)); // 2024-02-29
    }

    #[test]
    fn collision_follows_the_clients_default_season() {
        assert!(is_season_variant("holiday") && is_season_variant("seasonal"));
        assert!(!is_season_variant("castle_wing") && !is_season_variant("overland_tile"));
        assert!(in_collision_season(None));
        assert!(in_collision_season(Some(&vec!["spring".into(), "summer".into()])));
        assert!(!in_collision_season(Some(&vec!["winter".into()])));
    }

    /// M02: the active season drives both selector parts and variant regions.
    #[test]
    fn active_season_switches_collision() {
        assert_eq!(calendar(10, 31), (1, 1));
        assert_eq!(calendar(12, 25), (2, 2));
        assert_eq!(calendar(1, 3), (2, 2));
        assert_eq!(calendar(4, 1), (3, 0));
        assert_eq!(calendar(7, 1), (4, 0));
        // Pure form (the process-wide state is left alone: other tests read it in parallel).
        assert!(!variant_active("seasonal", "Hogsmeade@winter", 0, 0), "default look: no variants");
        assert!(variant_active("castle_wing", "Hogsmeade", 0, 0));
        assert!(variant_active("seasonal", "Hogsmeade@winter", 2, 2));
        assert!(variant_active("holiday", "Hogsmeade@Christmas", 2, 2));
        assert!(!variant_active("holiday", "Hogsmeade@halloween", 2, 2));
        assert!(!variant_active("seasonal", "Hogsmeade@fall", 2, 2));
        assert_eq!((season_name(0), season_name(2), season_index("Autumn"), holiday_index("Christmas")), ("spring", "winter", Some(1), 2));
    }
}
