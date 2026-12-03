//! Direct runtime world: tiers produced on demand, in-process, straight from
//! the game files — no pre-exported cache.
//!
//! Layout under `%LOCALAPPDATA%\OpenHL\cache\<build>\rt\world\` is the M2.5
//! world format (world.json, regions/<key>/<tier>/level.json, meshes/, materials/)
//! so the existing client loaders consume it unchanged; nothing exists until a
//! tier is first requested. [`RtWorld::ensure_tier`] gathers the tier's umaps,
//! decodes every mesh / material / texture it needs that isn't there yet
//! (in parallel) and writes the files atomically (`*.part` + rename). The whole
//! directory is a cache: safe to delete, rebuilt on demand, size-capped by
//! [`crate::cache`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Map, Value, Value as J, json};

use super::{MeshKeys, bake, foliage, level_json, material_json, mesh as mesh_export, texture as tex_export, to_gl};
use crate::decode::level::{self, Options};
use crate::decode::math::{D3, Xf, gl, world_aabb};
use crate::decode::{material, staticmesh, texture};
use crate::provider::Provider;
use crate::worldindex::{self, WorldIndex};
use crate::zen::{ObjRef, Object};

/// Timings / counts of one tier materialisation.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct TierReport {
    pub tier: String,
    pub cached: bool,
    pub sources: Vec<String>,
    pub instances: usize,
    pub meshes: usize,
    pub meshes_written: usize,
    pub materials: usize,
    pub materials_written: usize,
    pub textures_written: usize,
    pub bakes_written: usize,
    pub bytes_written: u64,
    pub failures: Vec<String>,
    pub ms_gather: f64,
    pub ms_meshes: f64,
    pub ms_materials: f64,
    /// Terrain layer (Overland tile detail tiers): components, layer textures written.
    #[serde(default)]
    pub terrain_components: usize,
    #[serde(default)]
    pub terrain_textures_written: usize,
    #[serde(default)]
    pub ms_terrain: f64,
    /// objects.json (detail tiers): objects written.
    #[serde(default)]
    pub objects: usize,
    #[serde(default)]
    pub ms_objects: f64,
    /// Static merge (docs/design/render-performance.md).
    #[serde(default)]
    pub merge: Option<super::merge::MergeReport>,
    #[serde(default)]
    pub ms_merge: f64,
    pub ms_total: f64,
}

/// glTF positions of the level parts a tier's objects layer draws itself (`objects.json`
/// parts with `in_level` + `moves`): the static merge must leave those instanced, because the
/// client's objects layer despawns the tier's copy at exactly that transform.
fn claimed_positions(dir: &Path) -> Vec<[f32; 3]> {
    let Some(j) = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return vec![] };
    j["objects"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|o| o["parts"].as_array().into_iter().flatten())
        .filter(|p| p["in_level"].as_bool() == Some(true) && p["moves"].as_bool() == Some(true))
        .filter_map(|p| {
            let t = p["level_t"].as_array()?;
            Some([t.first()?.as_f64()? as f32, t.get(1)?.as_f64()? as f32, t.get(2)?.as_f64()? as f32])
        })
        .collect()
}

/// Bump when objects.json changes: detail tiers with an older one are redone.
/// 4: world interactivity (backlog item 6, docs/design/collectibles.md) — new families
/// `collectible`, `demiguise`, `balloon`, `brazier`, `trial_lumos`, `trial_pulley`.
/// 5: `brazier` no longer misclassifies `BP_FastTravel_Brazier_C` (the decorative prop at every
/// Floo point) — confirmed live against the real `BP_Brazier_Incendio_Dragon_C` class instead.
/// 6: spell ↔ world interactions (docs/design/spell-world-interactions.md) — families
/// `burnable`, `breakable`, `explosive`, `spellcube`, `puddle` with `params.react` (HL's
/// `ObjectStateComponent` + `MaterialPropertyData`), their meshes claimed (`moves`) with
/// `keep_collider`.
/// 7: `params.react.death_fx` / `death_sfx` read through the archetype chain (placed instances'
/// `MultiFX2_*` copies only hold what differs from the Blueprint's).
/// 8: `puddle` parts are no longer claimed (the tier keeps drawing them with the water shader).
/// 9: NPC schedules / ambient life (docs/design/npc-schedules.md) — a top-level `markers` list
/// (HL stations, ghost spawners, meal managers: class, kind, slots, root `t`), and
/// objects.json is now written for tiers that only have markers.
/// 10: spell-reactive clutter — `throwable` (`BP_OPP_*`) and `wobble` families, `params.wobble`
/// (`PhysicalResponseComponent` pivots + pieces, pieces claimed with `keep_collider`) and a
/// top-level `phys_responses` table (docs/design/spell-world-interactions.md).
/// 11: overland `_Tech` maps reach the objects layer; `params.lumos` on moths, moth frames, Lumos
/// glowbugs and crystals.
/// 12: `spell_door` family (Depulso doors, Revelio hidden ways) with `params.spell_door`.
/// 13: suits of armour (`BP_HW_Armor_Kit_C`) carry their `ArmorPoseMap` pose animation as the
/// skeletal part's `anim` (they stood in their bind pose; docs/design/ambient-life.md).
/// 14: index v13 moves overland `_Tech` maps from `objects_only` into their own regions
/// (docs/design/asset-gaps.md): tiers that read them for objects are redone so no object is
/// listed twice.
/// 15: skeletal parts' materials are exported (read from the skeletal mesh's native slot list; the
/// tagged array is empty when cooked): the giant clock, gears, owls, chests drew with the neutral
/// fallback (docs/design/asset-gaps.md).
/// 16: plain `SkeletalMeshActor`s (rag fences / windows) and the Floo toad statues get the
/// `animated` family (drawn by nothing before; docs/design/asset-gaps.md).
/// 17: dungeon puzzles (docs/design/dungeons-open-world.md §4): `params.puzzle` on puzzle pieces, a
/// `puzzle` family for the ones that drew nothing, and puzzle doors (moth / magic / jail / rune
/// doors) as `spell_door`s with their own triggers.
pub const OBJECTS_VERSION: u64 = 17;

/// Castle-magic exporter version (docs/design/castle-magic.md): bump when the magic families change
/// (`selfarrange` + `params.books`). Only tiers whose source maps hold one of [`MAGIC_MAPS`] are
/// redone for it, so a magic bump does not regenerate the whole world (unlike `OBJECTS_VERSION`).
/// 1: self-arranging books. 2: child-actor shelves borrow the Tomes flight splines. 3: armour idle
/// breaks (`params.armor`), looping clips for standing clocks and wizard chess (`ambient_clip`).
/// 7 (world-motion pass): the Great Hall's 16 `BP_Banner_C` house banners (`banner` family: one part
/// per house, their mesh set by the Blueprint at run time, so the level had none), `auto: false` on
/// emitters that wait to be triggered, and the Quidditch pitch's cosmetic brooms re-exported (a
/// broken later LOD no longer fails the whole skeletal mesh).
pub const MAGIC_VERSION: u64 = 7;

/// Source maps (name substrings) that contain castle-magic actors.
const MAGIC_MAPS: &[&str] = &[
    // self-arranging books
    "SUB_Tomes_FX", "SUB_RavenclawTower_Tech", "SUB_HeadmasterOffice_INT", "Sub_HauntedShop_Dungeon_03_Tech", "Sub_Sanctum_Dungeon_Cavern2_Render_4",
    // suits of armour (idle breaks)
    "SUB_GrandStaircaseTower_Int", "SUB_NorthHall_INT", "SUB_SlytherinDungeon_Int", "SUB_ViaductEntrance_INT", "SUB_DADA_4_INT", "SUB_CentralHall_INT",
    "SUB_LongGallery_INT", "SUB_NorthHallBasement_INT", "SUB_GryffindorCommonRoom_INT", "SUB_DADA_1_INT", "SUB_Ravenclaw_INT", "SUB_Slytherin_INT",
    "SUB_GreatHallAirlocks_INT", "SUB_BellTowers_INT", "SUB_RavenclawTower_Int", "SUB_Faculty_Rooms_1_INT", "SUB_SlytherinSpiral_INT", "SUB_DADA_6_INT",
    "SUB_QuadSouthHall_Int", "SUB_FacultyTowerHalls_INT", "SUB_GryffindorSpiralStairs_INT", "SUB_LibraryStorage_INT", "SUB_AstronomyTower_EXT", "SUB_AstronomyTower_INT",
    // standing clocks, wizard chess
    "SUB_FacultyTowerAttic_INT", "SUB_DADA_3_Classroom_INT", "SUB_PotionsClassroom_INT", "SUB_Faculty_Rooms_3_INT", "SUB_DeathDayDungeon_INT", "SUB_HufflepuffBasement_Int",
    "SUB_WestHall_INT", "SUB_Faculty_Rooms_4_INT",
    // House Cup hourglass (4: `houseglass` family)
    "SUB_ReceptionHall_INT",
    // Great Hall ceiling day/night (5: `ceiling` family); house banners (7: `banner` family)
    "SUB_GreatHall_Int",
    // Quidditch pitch cosmetic brooms (7: skeletal LODs past an unreadable one are skipped)
    "SUB_Quidditch_POP",
    // Hogsmeade shop-window toys (6: `params.cycle`)
    "SUB_Zonkos_POP", "SUB_HoneyDukes_EXT",
];

/// World-life breakables exporter version (docs/design/polish-ledger.md "World life"): bump when what the
/// `breakable` family exports changes. 1: `BP_Int_*` crates, jugs, pots, buckets, bottles, baskets, wood piles, cairn
/// vessels and goblin crates join the family (they were static meshes), and `BP_WorldEventLocator_C` actors are
/// exported as `we_locator` markers (descriptors, stream distances, sockets). Like [`MAGIC_VERSION`] this only redoes
/// tiers whose source maps hold such a prop ([`BREAK_MAPS`], from the world census: 769 maps), not the whole world.
pub const BREAK_VERSION: u64 = 1;

/// Moving-parts exporter version (dungeon-interact pass, `shared::movers`): bump when what the
/// `mover` family exports changes. 1: `BP_GM_PullPlatform_C` joins as `mover` (its docks and speed in
/// `params.hl`). Like [`BREAK_VERSION`] this only redoes tiers whose source maps hold one
/// ([`MOVER_MAPS`]: the goblin mines), not the whole world.
pub const MOVER_VERSION: u64 = 1;

/// Source map name substrings that place a `BP_GM_PullPlatform`.
const MOVER_MAPS: &[&str] = &["gobmine"];

fn is_mover_tier<'a>(sources: impl Iterator<Item = &'a String>) -> bool {
    sources.into_iter().any(|s| {
        let s = s.to_ascii_lowercase();
        MOVER_MAPS.iter().any(|m| s.contains(m))
    })
}

/// Source map names (one per line) that place a `BP_Int_*` breakable prop.
const BREAK_MAPS: &str = include_str!("worldlife_maps.txt");

fn is_break_tier<'a>(sources: impl Iterator<Item = &'a String>) -> bool {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let names = NAMES.get_or_init(|| BREAK_MAPS.lines().map(|l| l.trim().to_ascii_lowercase()).filter(|l| !l.is_empty()).collect());
    sources.into_iter().any(|s| {
        let s = s.to_ascii_lowercase();
        names.iter().any(|m| s.contains(m.as_str()))
    })
}

fn is_magic_tier<'a>(sources: impl Iterator<Item = &'a String>) -> bool {
    sources.into_iter().any(|s| {
        let s = s.to_ascii_lowercase();
        MAGIC_MAPS.iter().any(|m| s.contains(&m.to_ascii_lowercase()))
    })
}

/// Bump when what the level gatherer emits for a tier changes (every tier kind is redone; pooled
/// assets are reused). 1: bent spline-mesh segments exported as their own deformed meshes instead of
/// dropped, segments with omitted (default) `SplineParams` no longer dropped, deferred decals
/// exported as a `decals.json` layer, run-time child actors instantiated from their Blueprint's
/// construction script (docs/design/asset-gaps.md). 2: HL's invisible collision meshes (`*_COL`,
/// `/Collision/` assets on hidden components that block pawns) kept as collision-only records
/// (stab-1: Hogsmeade's street and plaza floors; players fell through them). 3: HL's invisible
/// player blockers (`BlockingVolume` brushes, `Collision_Box/Capsule/Sphere_Player_*` invisible walls)
/// exported as level.json `blockers`, collided by the client and the server (docs/design/asset-gaps.md,
/// "Viaduct Courtyard lower terrace").
/// Not bumped for the run-time gate / light-card rules (`decode::gates`, RC24 "Invisible walls"):
/// the exporter applies them, and the server and client apply the same rules when they load a
/// version-3 tier (`shared::worldcol::drop_gated`, `client::world::tier::drop_gated`), so caches
/// need no regeneration; only the tag-based gates wait for the next bump.
/// 4 (2026-10-15): meshes of `bHidden` actors (HL's editor locators / blockout cubes — the grey cube
/// in every vault hallway and the pale slabs around the vault rooms) written undrawn (`actor_hidden`);
/// level.json `player_starts` (HL's PlayerStart feet, separate-world arrivals).
/// v5 (RC41): level lights carry `inverse_squared` / `falloff_exponent`.
/// v6 (rc89 collision audit): hidden pawn-blocking engine shapes kept collision-only
/// (`decode::level::hidden_shape_collision`: the HN_AU moon bridge's deck), runtime-virtual-texture
/// writers (`VirtualTextureRenderPassType = Never`, the VT path ribbons) exported without collision.
/// (The VT rule is also applied at load time, `decode::gates::record_never_collides`, so a v5 tier
/// is already safe from the ribbons; the bump brings the bridge decks in.)
/// v7 (rc90 doors): ADoor's leaf and frame carry the native quarter turn
/// (`decode::gates::door_native_rotator`) in level.json and objects.json (`params.door.native_turn`).
/// v8 (rc179): pooled mesh sidecars carry `collision.body` (`export::mesh::BodyKind`: HL's simple shapes,
/// complex-as-simple, or none); a re-gathered tier adds it to the older sidecars it uses in place
/// (`upgrade_sidecar_body`, BodySetup only), so the loaders can drop trimesh fallbacks HL's pawns never meet.
pub const GATHER_VERSION: u64 = 8;
/// UE's `APlayerStart` capsule half height (cm): its actor location is the capsule centre.
const PLAYERSTART_HALF_HEIGHT_CM: f64 = 92.0;

/// Bump when what a tier exports for its level `MaterialInstanceDynamic` overrides changes: tiers
/// whose report counted MIDs swapped to their parents (`skipped.mid_override_to_parent`) and whose
/// `mid_version` is older are redone; tiers without MIDs are kept. 1: MIDs with their own values
/// exported as `<parent>__mid<hash>` materials (render lead v29: the castle windows' night glow).
/// 2: light-fixture state (`Emissive Brightness` / `Multiplier`, `AnimatedFlicker`) left to the
/// instance (v1 took the fixtures' saved "off" state: dark lamp glass).
pub const MID_VERSION: u64 = 2;

/// The tier's report predates [`MID_VERSION`] although its levels hold MID overrides.
fn stale_mids(report: &Value) -> bool {
    let has = |k: &str| report.pointer(&format!("/skipped/{k}")).and_then(Value::as_u64).is_some_and(|n| n > 0);
    (has("mid_override_to_parent") || has("mid_override_kept")) && report.get("mid_version").and_then(Value::as_u64) != Some(MID_VERSION)
}

/// Bump when non-Overland tiers' own landscapes change: such detail tiers (the report counts a
/// skipped `LandscapeComponent`) with an older report `sublevel_terrain_version` are redone.
/// 1: sublevel landscapes exported at all (the Transfiguration Courtyard lawn).
/// 2: placed with the level's streaming transform (v1 left the rotated castle sublevels' landscape unmoved).
/// 3 (rc139): every sublevel's landscape, not only the first one's. A v2 tier that already holds every component
/// its levels have (one landscape sublevel) is kept.
pub const SUBLEVEL_TERRAIN_VERSION: u64 = 3;

/// The gathered levels hold a landscape (the level decoder skips its components; the terrain
/// layer exports it).
fn has_sublevel_landscape(g: &level::Gatherer) -> bool {
    g.out.skipped.get("component:LandscapeComponent").is_some_and(|&n| n > 0)
}

/// A detail tier's report predates sublevel-landscape export although its levels hold one.
fn stale_sublevel_terrain(report: &Value) -> bool {
    let in_levels = report.pointer("/skipped/component:LandscapeComponent").and_then(Value::as_u64).unwrap_or(0);
    let version = report.get("sublevel_terrain_version").and_then(Value::as_u64);
    let complete_v2 = version == Some(2) && report.get("terrain_components").and_then(Value::as_u64).is_some_and(|n| n >= in_levels);
    in_levels > 0 && version != Some(SUBLEVEL_TERRAIN_VERSION) && !complete_v2
}

pub struct RtWorld {
    pub provider: Arc<Provider>,
    pub build: String,
    /// `.../rt/world`
    pub root: PathBuf,
    pub index: WorldIndex,
    pub origin: D3,
    pub(crate) keys: Mutex<MeshKeys>,
    /// Material / texture file keys by package path: the object name, plus `_<fnv32>` when
    /// another package already uses that name (hlconv keys by name alone, so e.g. every
    /// Overland tile's `M_M_LandscapeStreamingProxy_0_LOD1` shared one file there).
    mat_keys: Mutex<MeshKeys>,
    tex_keys: Mutex<MeshKeys>,
    /// Names claimed by a thread currently writing them (meshes/materials/textures).
    claimed: Mutex<HashSet<String>>,
    /// One tier generation at a time per key.
    tier_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// [`RtWorld::for_server`]: tiers without what only a client draws ([`SERVER_ONLY_KEY`]).
    server_only: bool,
}

/// `tier_report.json` key of a tier built by a server ([`RtWorld::for_server`]): its level / objects /
/// terrain / water json, meshes and skeletal pool are the client's, but no materials, textures,
/// terrain layer textures, static merge, grass, terrain shading or level VFX. A client counts such a
/// tier as not built and redoes it (pooled meshes reused); a server takes either kind.
/// `OPENHL_SERVER_ONLY_TIERS=0`: servers build full tiers (A/B, or a server sharing a client's cache).
pub const SERVER_ONLY_KEY: &str = "server_only";

/// Whether a tier on disk is usable at the current formats ([`tier_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierState {
    Current,
    /// Built, but by an older format (a version bump since) or for a client that needs more.
    Stale,
    Missing,
}

/// A tier's state from its `tier_report.json` + `level.json` alone (no game files read): what
/// [`RtWorld::ensure_tier`] skips, and a cheap census of a cache (`openhl-server` start-up).
/// `region` is the index's region (None: unknown, its version gates pass); `server_only`: the
/// asker is a server (it takes server-only and full tiers; a client only full ones).
pub fn tier_state(dir: &Path, region: Option<&worldindex::Region>, tier: &str, server_only: bool) -> TierState {
    let report: Option<Value> = std::fs::read(dir.join("tier_report.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
    match report {
        Some(v) if dir.join("level.json").is_file() => {
            if report_current(&v, region, tier, server_only) {
                TierState::Current
            } else {
                TierState::Stale
            }
        }
        _ => TierState::Missing,
    }
}

/// Complete = report + level.json; detail tiers with an older objects layer (report
/// `objects_version`) and tiers with an older static merge (`merge_version`) are redone
/// (pooled assets are reused). The levels the tier is made of now (index v21: a separate world
/// can gain levels): a tier built from another list is redone, whatever its versions say.
fn report_current(v: &Value, r: Option<&worldindex::Region>, tier: &str, server_only: bool) -> bool {
    let want_sources: Option<Vec<String>> = r.and_then(|r| tier_sources(r, tier));
    let overland_tile = r.is_some_and(|r| r.kind == "overland_tile");
    let lean = v.get(SERVER_ONLY_KEY).and_then(Value::as_bool) == Some(true);
    let srcs: Vec<&String> = r.map(|r| want_sources.iter().flatten().chain(&r.objects_only).collect()).unwrap_or_default();
    let gate = |hit: bool, key: &str, want: u64| !is_detail_like(tier) || !hit || v.get(key).and_then(Value::as_u64) == Some(want);
    same_sources(v, want_sources.as_deref())
        && (server_only || !lean)
        && (!is_detail_like(tier) || v.get("objects_version").and_then(Value::as_u64) == Some(OBJECTS_VERSION))
        // A server-only tier has no merge (render only): its merge version is not its business.
        && (lean || v.get("merge_version").and_then(Value::as_u64) == Some(super::merge::MERGE_VERSION as u64))
        && v.get("gather_version").and_then(Value::as_u64) == Some(GATHER_VERSION)
        && gate(is_magic_tier(srcs.iter().copied()), "magic_version", MAGIC_VERSION)
        && gate(is_break_tier(srcs.iter().copied()), "break_version", BREAK_VERSION)
        && gate(is_mover_tier(srcs.iter().copied()), "mover_version", MOVER_VERSION)
        && (tier != "detail" || overland_tile || !stale_sublevel_terrain(v))
        && !stale_mids(v)
        && r.is_none_or(|r| same_root_placed(v, r))
}

/// rc146: a tier was built with its world's root placement (`hl.root_placed`, [`worldindex::root_placed_levels`]):
/// the lists agree, absent = none (every other region and older reports), so only a world gaining or losing it
/// (or flipping `OPENHL_DUNGEON_ROOT_PLACEMENT`) is redone.
fn same_root_placed(report: &Value, r: &worldindex::Region) -> bool {
    let list = |v: Option<&Value>| v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_ascii_lowercase).collect::<Vec<_>>()).unwrap_or_default();
    list(report.get("root_placed")) == list(r.hl.get("root_placed"))
}

/// Servers build server-only tiers unless `OPENHL_SERVER_ONLY_TIERS=0`.
fn server_only_tiers_enabled() -> bool {
    std::env::var("OPENHL_SERVER_ONLY_TIERS").map_or(true, |v| v != "0")
}

/// rc179: a pooled mesh sidecar written before `collision.body` existed (GATHER_VERSION 7 and older) gets it
/// from the mesh's BodySetup, in place (no LOD re-exported). `Ok(None)`: nothing to do (no sidecar yet, no
/// collision block, or it already says); `Ok(Some(bytes))`: rewritten.
pub fn upgrade_sidecar_body(p: &Provider, sidecar: &Path, mesh_path: &str) -> Result<Option<u64>> {
    let Ok(bytes) = std::fs::read(sidecar) else { return Ok(None) };
    let mut v: Value = serde_json::from_slice(&bytes).with_context(|| format!("reading {}", sidecar.display()))?;
    let Some(c) = v.get_mut("collision").filter(|c| c.is_object() && c.get("body").is_none()) else { return Ok(None) };
    let kind = mesh_export::body_kind_of(p, mesh_path).with_context(|| format!("body kind of {mesh_path}"))?;
    c["body"] = json!(kind.as_str());
    let n = write_atomic(sidecar, &serde_json::to_vec_pretty(&v)?)?;
    // `write_atomic` keeps the old file when the rename loses to an open reader: say so (the next gather retries).
    let now: Option<Value> = std::fs::read(sidecar).ok().and_then(|b| serde_json::from_slice(&b).ok());
    anyhow::ensure!(now.is_some_and(|v| v.pointer("/collision/body").is_some()), "{}: body kind not written (file busy)", sidecar.display());
    Ok(Some(n))
}

/// Writes `bytes` to `path` so that a reader sees either the old file or the complete new one,
/// never a torn one: a temp name unique per process + write, then a rename over the target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<u64> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    // Per process + write: the server and a client (or two client threads) may regenerate the
    // same file at once; a shared `.part` name made one writer fail and its reader see nothing
    // (docs/design/asset-gaps.md "missing floor").
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{}-{n}.part", path.extension().and_then(|e| e.to_str()).unwrap_or(""), std::process::id()));
    // A texture identical to its `world/materials` twin becomes a hard link to it (cache.rs "Shared texture pool").
    let linked = crate::cache::shared_texture(path, bytes).is_some_and(|twin| crate::cache::link_twin(&twin, &tmp));
    if !linked {
        std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Another thread/process won the race (or the target is open): keep theirs.
        let _ = std::fs::remove_file(&tmp);
        if !path.is_file() {
            return Err(e).with_context(|| format!("renaming to {}", path.display()));
        }
    }
    Ok(bytes.len() as u64)
}

/// Every Overland water-tile sublevel: `/Game/Levels/Overland/SubLevels/<CODE>_Water` (one per
/// region, e.g. `CO_Water` = the coast/ocean, `HS_Water`, `TU_Water`, `HN_Water`) plus any
/// dedicated `<CODE>_Lake_<letter>` sublevel (the Black Lake's own `HN_Lake_A`, named apart from
/// its region's `_Water` tile because of its size). Excludes `*LOD/` and `ProxyAssets/`
/// children (same names with a LOD/proxy suffix hanging off them). Falls back to the two known
/// sublevels if the install layout doesn't match (so a changed game build degrades gracefully
/// instead of losing water entirely).
fn water_umaps(p: &Provider) -> Vec<String> {
    const DIR: &str = "/Game/Levels/Overland/SubLevels/";
    let is_tile = |name: &str| {
        let base = name.rsplit('/').next().unwrap_or(name);
        if base.contains("LOD") || name.contains("ProxyAssets") {
            return false;
        }
        base.ends_with("_Water") || (base.contains("_Lake_") && base.rsplit('_').next().is_some_and(|l| l.len() == 1 && l.chars().all(|c| c.is_ascii_uppercase())))
    };
    let mut found: Vec<String> = p.packages().map(|(_, path, _)| path).filter(|path| path.starts_with(DIR) && is_tile(path)).map(str::to_owned).collect();
    found.sort();
    found.dedup();
    if found.is_empty() {
        found = ["HN_Lake_A", "HN_Water"].iter().map(|n| format!("{DIR}{n}")).collect();
    }
    found
}

/// Levels of a region's tier: `detail`, `proxy`, `season_<s>` (the season's extra levels,
/// holiday decorations excluded), `holiday_<h>` (`christmas` / `halloween` decorations) and
/// `proxy_<s>` (the season's LOD proxies). None for an unknown tier.
pub fn tier_sources(r: &worldindex::Region, tier: &str) -> Option<Vec<String>> {
    Some(match tier {
        "detail" => r.detail.clone(),
        "proxy" => r.proxy.clone(),
        // Far-field: World Composition tile LOD2 (beyond layer distance + LODList[0]).
        "lod2" => r.proxy_lod2.clone(),
        t if t.starts_with("season_") => r.seasonal.get(&t[7..])?.iter().filter(|l| worldindex::holiday_of(l).is_none()).cloned().collect(),
        t if t.starts_with("holiday_") => {
            let h = &t[8..];
            r.seasonal.values().flatten().filter(|l| worldindex::holiday_of(l) == Some(h)).cloned().collect()
        }
        t if t.starts_with("proxy_") => r.seasonal_proxy.get(&t[6..])?.clone(),
        _ => return None,
    })
}

/// A crosshatch imposter material whose `__foliage.json` is older than
/// [`foliage::SIDECAR_VERSION`] (checked once per material per process).
fn stale_imposter_sidecar(mat_dir: &Path, name: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    if !SEEN.get_or_init(Default::default).lock().unwrap().insert(name.to_owned()) {
        return false;
    }
    let side = mat_dir.join(format!("{name}__foliage.json"));
    let Ok(b) = std::fs::read(&side) else { return false };
    let Ok(v) = serde_json::from_slice::<Value>(&b) else { return false };
    if v.get("version").and_then(Value::as_u64).unwrap_or(1) >= super::foliage::SIDECAR_VERSION {
        return false;
    }
    std::fs::read_to_string(mat_dir.join(format!("{name}.json"))).is_ok_and(|m| m.contains("MM_CombinedCrosshatch"))
}

/// Tiers whose content is detail (objects are gathered for them).
/// Whether a tier report was built from `want` (its `sources`; order-insensitive). Unknown on
/// either side counts as the same (old reports, regions the index no longer has).
fn same_sources(report: &Value, want: Option<&[String]>) -> bool {
    let (Some(want), Some(have)) = (want, report.get("sources").and_then(Value::as_array)) else { return true };
    let mut a: Vec<String> = want.iter().map(|s| s.trim_end_matches(".umap").to_ascii_lowercase()).collect();
    let mut b: Vec<String> = have.iter().filter_map(Value::as_str).map(|s| s.trim_end_matches(".umap").to_ascii_lowercase()).collect();
    a.sort();
    b.sort();
    a == b
}

fn is_detail_like(tier: &str) -> bool {
    tier == "detail" || tier.starts_with("season_") || tier.starts_with("holiday_")
}

/// `<_keys.json>.lock`, held while a key table is merged and replaced (see `RtWorld::save_keys`).
/// Best effort: after 2 s of waiting (or for a lock older than 30 s, left by a crash) it proceeds
/// anyway; the atomic replace still never leaves a torn file.
struct KeysLock(Option<PathBuf>);

impl KeysLock {
    fn acquire(table: &Path) -> KeysLock {
        let lock = table.with_extension("json.lock");
        let t0 = Instant::now();
        loop {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => return KeysLock(Some(lock)),
                Err(_) => {
                    let stale = std::fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 30);
                    if stale {
                        let _ = std::fs::remove_file(&lock);
                        continue;
                    }
                    if t0.elapsed().as_secs_f32() > 2.0 {
                        return KeysLock(None);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
}

impl Drop for KeysLock {
    fn drop(&mut self) {
        if let Some(l) = &self.0 {
            let _ = std::fs::remove_file(l);
        }
    }
}

/// True the first time this process opens the runtime dir `rt` ([`rt_dir`] validates only then).
/// `rt_dir` is called by ~20 subsystems over a launch; on a cold home the world is being built into
/// the dir between those calls, so a later call must never judge (and quarantine: rename away
/// under the streamer's feet) the build this very process is doing (render-124 part 4: moved aside
/// ~4 s into a first launch, then 250 texture read failures from the rebuild).
fn first_open(rt: &Path) -> bool {
    static OPENED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    OPENED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).insert(rt.to_path_buf())
}

/// The runtime cache dir under a build's cache root (created, format-stamped):
/// `OPENHL_RT_DIR` if set (e.g. a fresh dir to measure a cold start), else `<root>/rt`, or
/// `<root>/rt_v<N>` when `rt` holds an older runtime format (never trusted, never deleted).
///
/// Self-healing: a dir that claims the current format but fails [`crate::cache::validate_rt`]
/// (say, an upgrade that carried tiers without their mesh keys) is renamed aside and rebuilt.
pub fn rt_dir(cache_root: &Path) -> Result<PathBuf> {
    let mut rt = std::env::var_os("OPENHL_RT_DIR").map(PathBuf::from).unwrap_or_else(|| cache_root.join("rt"));
    // The plain dir is only checked when it claims the current format (an older stamp means
    // "use rt_v<N>" below, and a missing one means a brand-new dir).
    // (`first_open` before the stamp test: a brand-new dir stamped by this call is ours from now on.)
    if first_open(&rt)
        && std::fs::read_to_string(rt.join(crate::cache::STAMP)).is_ok_and(|s| s.trim() == crate::cache::FORMAT_VERSION.to_string())
        && let Err(why) = crate::cache::validate_rt(&rt)
    {
        crate::cache::quarantine_rt(&rt, &why)?;
    }
    if !crate::cache::check_stamp(&rt)? {
        rt = cache_root.join(format!("rt_v{}", crate::cache::FORMAT_VERSION));
        if first_open(&rt)
            && let Err(why) = crate::cache::validate_rt(&rt)
        {
            crate::cache::quarantine_rt(&rt, &why)?;
        }
        // A brand-new versioned dir: take over the unchanged pools first (before the stamp,
        // which marks the dir as in use).
        if !rt.join(crate::cache::STAMP).exists() {
            let t = std::time::Instant::now();
            let n = crate::cache::carry_over(&rt);
            if n > 0 {
                eprintln!("cache: {} files carried over into {} in {:.1} s", n, rt.display(), t.elapsed().as_secs_f32());
            }
        }
        crate::cache::check_stamp(&rt)?;
    }
    // Older cache versions and stray test dirs next to it go (background thread, once per process).
    crate::cache::purge_stale_in_background(cache_root, &rt);
    Ok(rt)
}

impl RtWorld {
    /// Opens (and if needed creates) the runtime world for a provider: loads or builds the
    /// world index and writes `world.json`.
    pub fn open(provider: Arc<Provider>, build: &str, cache_root: &Path) -> Result<RtWorld> {
        let rt = rt_dir(cache_root)?;
        // Size cap (OPENHL_RT_CACHE_GB, default cache::DEFAULT_CAP_GB = 20): evict least-recently-used
        // glbs (regenerated on demand).
        match crate::cache::enforce_cap(&rt, crate::cache::cap_bytes()) {
            Ok((n, freed)) if n > 0 => eprintln!("cache: size cap: {n} least-recently-used meshes evicted, {:.1} GB freed", freed as f64 / 1073741824.0),
            Ok(_) => {}
            Err(e) => eprintln!("cache: size cap: {e:#}"),
        }
        let root = rt.join("world");
        std::fs::create_dir_all(root.join("meshes"))?;
        std::fs::create_dir_all(root.join("materials"))?;
        let (index, _) = worldindex::load_or_build(&provider, build, &rt.join("index.json"), false)?;
        let load = |p: PathBuf| {
            std::fs::read(p)
                .ok()
                .and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok())
                .map(|m| MeshKeys::from_map(&m))
                .unwrap_or_default()
        };
        let keys = load(root.join("meshes").join("_keys.json"));
        let mat_keys = load(root.join("materials").join("_keys.json"));
        let tex_keys = load(root.join("materials").join("_texkeys.json"));
        let o = index.origin_ue_cm;
        let w = RtWorld {
            provider,
            build: build.to_owned(),
            root,
            origin: D3::new(o[0], o[1], o[2]),
            index,
            keys: Mutex::new(keys),
            mat_keys: Mutex::new(mat_keys),
            tex_keys: Mutex::new(tex_keys),
            claimed: Mutex::new(HashSet::new()),
            tier_locks: Mutex::new(HashMap::new()),
            server_only: false,
        };
        w.write_world_json()?;
        // M4d: HL's global environment parameters (MP_EnvironmentalGlobals defaults).
        let env = w.root.join("environment.json");
        if !env.is_file() {
            match crate::decode::mpc::environmental_globals(&w.provider) {
                Ok(c) => {
                    write_atomic(&env, &serde_json::to_vec_pretty(&c)?)?;
                }
                Err(e) => eprintln!("environment: {e:#}"),
            }
        }
        Ok(w)
    }

    /// Like [`RtWorld::open`], for one separate world (backlog item 4, docs/design/dungeons.md):
    /// rooted at `<rt>/worlds/<world_key>` instead of `<rt>/world`, built from
    /// [`worldindex::build_separate_world`] instead of the Overland's streaming-set discovery.
    /// No `environment.json` (these worlds use the Overland's, or a flat default) and no mesh/
    /// material/texture key files shared with the Overland world — each separate world is its
    /// own small pool, materialised the first time something asks for its `detail` tier.
    pub fn open_separate_world(provider: Arc<Provider>, build: &str, cache_root: &Path, world_key: &str) -> Result<RtWorld> {
        let rt = rt_dir(cache_root)?;
        // The key may come from a game server: the index is loaded or built (which fails for a key
        // that names no HL world) before any folder is created for it (docs/design/security.md).
        if world_key.is_empty() || world_key.len() > 128 {
            anyhow::bail!("not a world key: {:?}", world_key.chars().take(64).collect::<String>());
        }
        let root = rt.join("worlds").join(crate::export::sanitize(world_key));
        let (index, _) = worldindex::load_or_build_separate_world(&provider, build, world_key, &root.join("index.json"), false)?;
        std::fs::create_dir_all(root.join("meshes"))?;
        std::fs::create_dir_all(root.join("materials"))?;
        let o = index.origin_ue_cm;
        let w = RtWorld {
            provider,
            build: build.to_owned(),
            root,
            origin: D3::new(o[0], o[1], o[2]),
            index,
            keys: Mutex::new(MeshKeys::default()),
            mat_keys: Mutex::new(MeshKeys::default()),
            tex_keys: Mutex::new(MeshKeys::default()),
            claimed: Mutex::new(HashSet::new()),
            tier_locks: Mutex::new(HashMap::new()),
            server_only: false,
        };
        w.write_world_json()?;
        Ok(w)
    }

    /// A server's world: tiers it builds are server-only ([`SERVER_ONLY_KEY`]) unless
    /// `OPENHL_SERVER_ONLY_TIERS=0`.
    pub fn for_server(mut self) -> Self {
        self.server_only = server_only_tiers_enabled();
        self
    }

    /// Whether this world builds server-only tiers ([`RtWorld::for_server`]).
    pub fn server_only(&self) -> bool {
        self.server_only
    }

    /// [`tier_state`] of one tier of this world, as this world's [`RtWorld::ensure_tier`] judges it.
    pub fn tier_state(&self, region: &str, tier: &str) -> TierState {
        tier_state(&self.tier_dir(region, tier), self.index.region(region), tier, self.server_only)
    }

    /// `world.json` (M2.5 contract) from the index. Bounds are HL's streaming bounds in Bevy space.
    pub fn write_world_json(&self) -> Result<()> {
        let o = self.origin;
        let mut regions = vec![];
        // Every area kind (M2.6: Hogsmeade, features, Overland interiors, far tiles, far
        // foliage) is streamed; OPENHL_RT_AREAS=0 restores the M2.5 region set (A/B).
        let all = std::env::var("OPENHL_RT_AREAS").map_or(true, |v| v != "0");
        let today = |r: &crate::worldindex::Region| match r.kind.as_str() {
            "global" | "castle_wing" | "interior" => true,
            "shell" => r.key == "shell",
            "overland_tile" => !r.hl.get("far").and_then(|v| v.as_bool()).unwrap_or(false),
            _ => false,
        };
        // Far-field (docs/research/far-field-rendering.md): World Composition tile LOD distances.
        // UE draws a tile's LOD n out to layer distance + LODList[n].RelativeStreamingDistance
        // (Overland: 290 m + 3 km for LOD1, + 6/10/13 km for LOD2) and nothing beyond.
        let wc_lods: HashMap<String, (i32, &Vec<i32>)> =
            self.index.wc_tiles.iter().filter(|t| !t.lods.is_empty()).map(|t| (t.package.to_lowercase(), (t.streaming_distance_cm, &t.lods))).collect();
        // `OPENHL_VAULTS=0`: no vault rooms (index v20) — escape / A/B, rewritten every open.
        let vaults = crate::worldindex::vaults_enabled();
        for r in self.index.regions.iter().filter(|r| (all || today(r)) && (vaults || !r.is_vault())) {
            let mut tiers = serde_json::Map::new();
            let mut hl = r.hl.clone();
            let mut sources = serde_json::Map::new();
            if !r.detail.is_empty() {
                tiers.insert("detail".into(), json!(format!("regions/{}/detail", r.key)));
                sources.insert("detail".into(), json!(r.detail.iter().map(|s| format!("{s}.umap")).collect::<Vec<_>>()));
            }
            if !r.proxy.is_empty() {
                tiers.insert("proxy".into(), json!(format!("regions/{}/proxy", r.key)));
                sources.insert("proxy".into(), json!(r.proxy.iter().map(|s| format!("{s}.umap")).collect::<Vec<_>>()));
            }
            if !r.proxy_lod2.is_empty() {
                sources.insert("proxy_lod2".into(), json!(r.proxy_lod2.iter().map(|s| format!("{s}.umap")).collect::<Vec<_>>()));
                // Overland tiles: LOD2 is its own tier (`lod2`, not `proxy_*`, which the client
                // reads as seasonal proxies), with HL's LOD reach in `hl.wc_lod_m`.
                if r.kind == "overland_tile"
                    && let Some((layer, lods)) = r.detail.first().and_then(|d| wc_lods.get(&d.to_lowercase()))
                    && let serde_json::Value::Object(m) = &mut hl
                {
                    tiers.insert("lod2".into(), json!(format!("regions/{}/lod2", r.key)));
                    m.insert("wc_lod_m".into(), json!(lods.iter().map(|l| (layer + l) as f64 / 100.0).collect::<Vec<_>>()));
                }
            }
            let bounds = r.bounds_ue.map(|(a, b)| {
                let (a, b) = (gl::pos(D3::new(a[0], a[1], a[2]).sub(o)), gl::pos(D3::new(b[0], b[1], b[2]).sub(o)));
                json!({"min": gl::arr(a.min(b), 3), "max": gl::arr(a.max(b), 3)})
            });
            // M4d: seasonal proxies are alternative proxy tiers of the same region.
            for (s, levels) in &r.seasonal_proxy {
                tiers.insert(format!("proxy_{s}"), json!(format!("regions/{}/proxy_{s}", r.key)));
                sources.insert(format!("proxy_{s}"), json!(levels.iter().map(|l| format!("{l}.umap")).collect::<Vec<_>>()));
            }
            regions.push(json!({
                "key": r.key, "kind": r.kind, "always_loaded": r.always_loaded, "bounds": bounds,
                "stream_radius_m": r.stream_radius_m, "tiers": tiers, "sources": sources, "hl": hl,
            }));
            // M4d: a season's extra levels and each holiday's decorations are their own regions
            // (`<key>@<season|holiday>`), loaded with their parent's detail while active.
            let mut extras: Vec<(String, &str, String)> = vec![];
            for s in r.seasonal.keys() {
                if !tier_sources(r, &format!("season_{s}")).unwrap_or_default().is_empty() {
                    extras.push((format!("season_{s}"), "seasonal", s.clone()));
                }
            }
            for h in ["christmas", "halloween"] {
                if !tier_sources(r, &format!("holiday_{h}")).unwrap_or_default().is_empty() {
                    extras.push((format!("holiday_{h}"), "holiday", h.to_owned()));
                }
            }
            for (tier, kind, name) in extras {
                let levels = tier_sources(r, &tier).unwrap_or_default();
                regions.push(json!({
                    "key": format!("{}@{name}", r.key), "kind": kind, "always_loaded": false, "bounds": bounds,
                    "stream_radius_m": r.stream_radius_m,
                    "tiers": {"detail": format!("regions/{}/{tier}", r.key)},
                    "sources": {"detail": levels.iter().map(|l| format!("{l}.umap")).collect::<Vec<_>>()},
                    "hl": {"parent": r.key, kind: name},
                }));
            }
        }
        let w = json!({
            "format": 1, "build": self.build, "origin_ue_cm": self.index.origin_ue_cm,
            "player_start": [0.0, 0.0, 0.0, 0.0], "regions": regions,
            "direct": true,
        });
        write_atomic(&self.root.join("world.json"), &serde_json::to_vec_pretty(&w)?)?;
        Ok(())
    }

    pub fn tier_dir(&self, region: &str, tier: &str) -> PathBuf {
        self.root.join("regions").join(region).join(tier)
    }

    /// Maps a tier dir back to (region, tier) if it lies under this world.
    pub fn tier_of_dir(&self, dir: &Path) -> Option<(String, String)> {
        let rel = dir.strip_prefix(self.root.join("regions")).ok()?;
        let mut it = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned());
        let (r, t) = (it.next()?, it.next()?);
        it.next().is_none().then_some((r, t))
    }

    /// File key of a material object (see `mat_keys`).
    pub fn mat_key(&self, r: ObjRef) -> Option<String> {
        let path = self.provider.obj_package_path(r).filter(|_| matches!(r, ObjRef::Export { .. }))?;
        Some(self.mat_keys.lock().unwrap().assign(&path))
    }

    /// File key of a texture object (see `tex_keys`).
    pub fn tex_key(&self, r: ObjRef) -> Option<String> {
        let path = self.provider.obj_package_path(r).filter(|_| matches!(r, ObjRef::Export { .. }))?;
        Some(self.tex_keys.lock().unwrap().assign(&path))
    }

    /// Writes the dirty key tables. The client and a local server share one cache, and each
    /// process only knows the keys it assigned or loaded: each save merges the table on disk
    /// (entries this process doesn't have) under a lock file, then replaces it atomically
    /// (temp + rename, never a truncated `_keys.json`).
    pub(crate) fn save_keys(&self) -> Result<()> {
        for (reg, file) in [(&self.keys, "meshes/_keys.json"), (&self.mat_keys, "materials/_keys.json"), (&self.tex_keys, "materials/_texkeys.json")] {
            let mut k = reg.lock().unwrap();
            if k.dirty {
                let path = self.root.join(file);
                let _lock = KeysLock::acquire(&path);
                let mut map = k.to_map();
                if let Some(disk) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok()) {
                    k.absorb(&disk);
                    map = k.to_map();
                }
                write_atomic(&path, &serde_json::to_vec_pretty(&map)?)?;
                k.dirty = false;
            }
        }
        Ok(())
    }

    /// Decodes a mesh and writes its LOD glbs + sidecar into the pool. Returns bytes written.
    /// Slot material names become the material file keys.
    fn write_mesh(&self, key: &str, path: &str) -> Result<u64> {
        let p = &*self.provider;
        let mesh_dir = self.root.join("meshes");
        // Plain package or a bent spline segment (`<mesh>#spline{json}`, decode::splinemesh).
        let bent = path.contains(crate::decode::splinemesh::TAG);
        let mut mesh = crate::decode::splinemesh::decode(p, path)?;
        for m in &mut mesh.materials {
            if !m.material_name.is_empty()
                && let Some(k) = self.mat_key(m.material)
            {
                m.material_name = k;
            }
        }
        let mut cs = mesh_export::CollisionStats::default();
        let (files, mut side) = mesh_export::export(p, &mesh, key, &mut cs)?;
        if bent {
            // The BodySetup's simple shapes are in the unbent mesh's space: collide with the bent geometry
            // (its body kind stays the base mesh's: no simple collision bent is still none).
            let kind = side.pointer("/collision/body").cloned();
            side["collision"] = json!({"shapes": [], "use_trimesh": true});
            if let Some(k) = kind {
                side["collision"]["body"] = k;
            }
        }
        let mut n = 0;
        for (f, b) in &files {
            n += write_atomic(&mesh_dir.join(f), b)?;
        }
        // Sidecar last: it marks the mesh complete.
        n += write_atomic(&mesh_dir.join(format!("{key}.json")), &serde_json::to_vec_pretty(&side)?)?;
        Ok(n)
    }

    /// (Re)generates a pooled mesh by key (e.g. a glb deleted from the cache).
    ///
    /// Blocks until the mesh's files exist: a tier loads all LOD glbs of a mesh at once, so a
    /// second reader of the same key must wait for the thread already writing it instead of
    /// reading a file that isn't there yet (which left that LOD — or, for LOD0, the whole mesh
    /// and its collider — failed for the session; docs/design/asset-gaps.md "missing floor").
    pub fn ensure_mesh(&self, key: &str) -> Result<()> {
        let path = self.keys.lock().unwrap().path_of(key).map(str::to_owned).with_context(|| format!("unknown mesh key {key}"))?;
        let claim = format!("mesh:{key}");
        let t0 = Instant::now();
        loop {
            if self.claim(&claim) {
                // Written meanwhile by the holder we waited for (or another process)?
                let r = if self.mesh_files_present(key) { Ok(0) } else { self.write_mesh(key, &path) };
                self.release(&claim);
                return r.map(|_| ());
            }
            if t0.elapsed().as_secs() >= 120 {
                anyhow::bail!("mesh {key}: another thread has been writing it for 120 s");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The sidecar and every glb it lists exist.
    fn mesh_files_present(&self, key: &str) -> bool {
        let dir = self.root.join("meshes");
        let Some(side) = std::fs::read(dir.join(format!("{key}.json"))).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return false };
        let lods = side["lods"].as_array().cloned().unwrap_or_default();
        !lods.is_empty() && lods.iter().all(|l| l["glb"].as_str().is_some_and(|g| self.root.join(g).is_file()))
    }

    fn claim(&self, name: &str) -> bool {
        self.claimed.lock().unwrap().insert(name.to_lowercase())
    }

    /// Claims `name` for writing `done` without blocking: true = this thread writes it; false =
    /// `done` exists, or another thread is writing it (then `(name, done)` goes to `pending`).
    ///
    /// Never waits here: these calls run inside rayon jobs, and a claim holder that joins on
    /// rayon (the provider's parallel block reads) can steal a job that waits on its own claim.
    /// [`Self::wait_pending`] waits afterwards, on the (non-rayon) calling thread.
    fn try_claim(&self, name: &str, done: &Path, pending: &Mutex<Vec<(String, PathBuf)>>) -> bool {
        if done.is_file() {
            return false;
        }
        if self.claim(name) {
            if done.is_file() {
                self.release(name);
                return false;
            }
            return true;
        }
        pending.lock().unwrap().push((name.to_owned(), done.to_path_buf()));
        false
    }

    /// Waits (≤ 120 s) for items other threads were writing; re-does none of them. Returns the
    /// names whose claim was released without their file appearing (their writer failed).
    pub(crate) fn wait_pending(&self, pending: Mutex<Vec<(String, PathBuf)>>) -> Vec<String> {
        let t0 = Instant::now();
        let mut failed = vec![];
        for (name, done) in pending.into_inner().unwrap() {
            while !done.is_file() && self.claimed.lock().unwrap().contains(&name.to_lowercase()) && t0.elapsed().as_secs() < 120 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !done.is_file() {
                failed.push(name);
            }
        }
        failed
    }
    fn release(&self, name: &str) {
        self.claimed.lock().unwrap().remove(&name.to_lowercase());
    }

    /// One tile's far trees (index `far_foliage`) as foliage instances of their imposter meshes.
    fn add_far_foliage(&self, g: &mut level::Gatherer, tile: usize, rep: &mut TierReport) {
        let Some(ff) = &self.index.far_foliage else { return };
        let Some(t) = ff.tiles.get(tile) else {
            rep.failures.push(format!("far foliage tile {tile} not in the index"));
            return;
        };
        let mut by_type: BTreeMap<usize, Vec<crate::decode::math::Xf>> = BTreeMap::new();
        for c in t.instances.chunks(8) {
            if c[7] < 0.0 {
                continue;
            }
            let s = c[6] as f64;
            by_type.entry(c[7] as usize).or_default().push(crate::decode::math::Xf {
                t: D3::new(c[0] as f64, c[1] as f64, c[2] as f64),
                r: crate::decode::math::DQ::from_rotator(c[3] as f64, c[4] as f64, c[5] as f64),
                s: D3::new(s, s, s),
            });
        }
        for (ty, xfs) in by_type {
            match ff.types.get(ty).and_then(|t| t.1.clone()) {
                Some(mesh) => g.add_instances(&mesh, &format!("FarFoliage:{}", t.level), xfs),
                None => rep.failures.push(format!("far foliage type {ty}: no mesh")),
            }
        }
    }

    /// terrain.json + bins into `dir`; layer textures into the shared
    /// `materials/terrain_layers` pool, named by per-package texture key.
    /// `levels`: the umaps (with their placements) whose landscapes make the tier's one terrain.
    fn write_terrain(&self, levels: &[(String, Xf)], dir: &Path, rep: &mut TierReport) -> Result<()> {
        let p = &*self.provider;
        let t = super::terrain::export_levels(p, levels, self.origin)?;
        let Some(t) = t else { return Ok(()) };
        std::fs::create_dir_all(dir)?;
        let pool = self.root.join("materials").join("terrain_layers");
        std::fs::create_dir_all(&pool)?;
        let stems: HashMap<(String, &str), String> = t.jobs.iter().map(|j| ((j.name.clone(), j.kind), self.tex_key(j.r).unwrap_or_else(|| j.name.clone()))).collect();
        let pending = Mutex::new(vec![]);
        // A server reads the heights and the visibility (holes) layer only, never the layer textures.
        let jobs: &[_] = if self.server_only { &[] } else { &t.jobs };
        let written: Vec<Result<u64>> = jobs
            .par_iter()
            .filter_map(|j| {
                let file = super::terrain::layer_tex_file(&stems[&(j.name.clone(), j.kind)], j.kind);
                let claim = format!("tl:{file}");
                if !self.try_claim(&claim, &pool.join(&file), &pending) {
                    return None;
                }
                let r = super::terrain::layer_texture(p, j).and_then(|b| write_atomic(&pool.join(&file), &b)).with_context(|| format!("layer texture {file}"));
                self.release(&claim);
                Some(r)
            })
            .collect();
        for w in written {
            match w {
                Ok(n) => {
                    rep.terrain_textures_written += 1;
                    rep.bytes_written += n;
                }
                Err(e) => rep.failures.push(format!("{e:#}")),
            }
        }
        for n in self.wait_pending(pending) {
            rep.failures.push(format!("{n}: another tier was writing it and did not finish"));
        }
        self.save_keys()?;
        rep.bytes_written += write_atomic(&dir.join("terrain_heights.bin"), &t.heights)?;
        rep.bytes_written += write_atomic(&dir.join("terrain_weights.bin"), &t.weights)?;
        let j = t.json("../../../materials/terrain_layers", |jb| stems[&(jb.name.clone(), jb.kind)].clone());
        // Last: terrain.json marks the layer complete.
        rep.bytes_written += write_atomic(&dir.join("terrain.json"), &serde_json::to_vec_pretty(&j)?)?;
        rep.terrain_components = t.components;
        Ok(())
    }

    /// WP-C: `terrain_shading.json` (+ its layer textures in the `terrain_layers` pool) next to a
    /// tier's `terrain.json`, written when missing or older than `terrain::SHADING_VERSION`.
    fn ensure_terrain_shading_logged(&self, dir: &Path) {
        if let Err(e) = self.ensure_terrain_shading(dir) {
            eprintln!("terrain shading: {}: {e:#}", dir.display());
        }
    }

    pub fn ensure_terrain_shading(&self, dir: &Path) -> Result<bool> {
        let tj = dir.join("terrain.json");
        if !tj.is_file() {
            return Ok(false);
        }
        let out = dir.join(super::terrain::SHADING_FILE);
        let current = std::fs::read(&out).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|j| j["version"].as_u64()) == Some(super::terrain::SHADING_VERSION);
        if current {
            return Ok(false);
        }
        let p = &*self.provider;
        let terrain: Value = serde_json::from_slice(&std::fs::read(&tj)?)?;
        let sh = super::terrain::shading(p, &terrain)?;
        let pool = self.root.join("materials").join("terrain_layers");
        std::fs::create_dir_all(&pool)?;
        let stems: HashMap<(String, &str), String> = sh.jobs.iter().map(|j| ((j.name.clone(), j.kind), self.tex_key(j.r).unwrap_or_else(|| j.name.clone()))).collect();
        let pending = Mutex::new(vec![]);
        let mut failures: Vec<String> = sh
            .jobs
            .par_iter()
            .filter_map(|j| {
                let file = super::terrain::layer_tex_file(&stems[&(j.name.clone(), j.kind)], j.kind);
                let claim = format!("tl:{file}");
                if !self.try_claim(&claim, &pool.join(&file), &pending) {
                    return None;
                }
                let r = super::terrain::layer_texture(p, j).and_then(|b| write_atomic(&pool.join(&file), &b)).with_context(|| format!("layer texture {file}"));
                self.release(&claim);
                r.err().map(|e| format!("{e:#}"))
            })
            .collect();
        failures.extend(self.wait_pending(pending));
        self.save_keys()?;
        if let Some(f) = failures.first() {
            anyhow::bail!("{} layer textures failed (first: {f})", failures.len());
        }
        let j = sh.json("../../../materials/terrain_layers", |jb| stems[&(jb.name.clone(), jb.kind)].clone());
        write_atomic(&out, &serde_json::to_vec_pretty(&j)?)?;
        Ok(true)
    }

    /// Materialises one tier (idempotent; returns quickly when already complete).
    pub fn ensure_tier(&self, region: &str, tier: &str) -> Result<TierReport> {
        let t0 = Instant::now();
        let dir = self.tier_dir(region, tier);
        let lock = self.tier_locks.lock().unwrap().entry(format!("{region}/{tier}")).or_default().clone();
        let _g = lock.lock().unwrap();
        if self.tier_state(region, tier) == TierState::Current {
            self.ensure_client_extras(region, tier, &dir);
            return Ok(TierReport { tier: format!("{region}/{tier}"), cached: true, ms_total: t0.elapsed().as_secs_f64() * 1000.0, ..Default::default() });
        }
        let r = self.index.region(region).with_context(|| format!("unknown region {region}"))?;
        let sources = tier_sources(r, tier).with_context(|| format!("unknown tier {tier}"))?;
        let p = &*self.provider;
        let mut rep = TierReport { tier: format!("{region}/{tier}"), sources: sources.clone(), ..Default::default() };
        // --- gather
        let opts = Options { world_mode: true, radius_cm: None, origin: self.origin, no_placement: false };
        let mut g = level::Gatherer::new(p, opts);
        g.streamer_hints = self.index.hints();
        // Town sets place one level several times (generic houses): use this set's placement.
        // Meal levels are loaded as instances at their meal manager (worldindex `discover_meals`).
        // Vault rooms (index v20) are template levels instanced behind each Overland hallway: same rule.
        if (r.kind.starts_with("town") || r.kind == "meal" || r.is_vault())
            && let Some(x) = r.instance_placement()
        {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.proxy_lod2) {
                g.set_placement(l, x);
            }
        }
        // Holiday decorations take their sibling level's placement.
        for s in &sources {
            if let Some(sib) = self.index.placement_like.get(&s.to_lowercase()) {
                let x = g.resolve_placement(sib, 0);
                g.set_placement(s, x);
            }
        }
        for s in &sources {
            if let Some(i) = s.strip_prefix(worldindex::FAR_FOLIAGE_SOURCE) {
                self.add_far_foliage(&mut g, i.parse().unwrap_or(usize::MAX), &mut rep);
                continue;
            }
            g.gather(s);
        }
        g.finish();
        rep.ms_gather = t0.elapsed().as_secs_f64() * 1000.0;
        for m in &g.out.missing {
            rep.failures.push(format!("missing source {m}"));
        }
        // --- mesh keys
        let used: Vec<level::MeshInfo> = g.out.meshes.values().filter(|m| m.used && m.error.is_none()).cloned().collect();
        let keys: Vec<(String, level::MeshInfo)> = {
            let mut k = self.keys.lock().unwrap();
            used.into_iter().map(|m| (k.assign(&m.path), m)).collect()
        };
        self.save_keys()?;
        rep.meshes = keys.len();
        // --- meshes (parallel)
        let t1 = Instant::now();
        let pending = Mutex::new(vec![]);
        let mesh_jobs: Vec<(String, String)> = keys.iter().map(|(k, m)| (k.clone(), m.path.clone())).collect();
        self.write_meshes(&mesh_jobs, &mut rep, &pending);
        rep.ms_meshes = t1.elapsed().as_secs_f64() * 1000.0;
        // --- materials + textures
        let t2 = Instant::now();
        // Materials and textures are keyed per package (object name, `_<fnv32>` suffix only on a
        // real clash) so e.g. every tile's `M_LandscapeStreamingProxy_0_LOD1` stays distinct.
        let mut mats: BTreeMap<String, ObjRef> = BTreeMap::new();
        for (_, m) in &keys {
            for (n, r) in m.slot_names.iter().zip(&m.slot_refs) {
                if !n.is_empty() {
                    mats.entry(self.mat_key(*r).unwrap_or_else(|| n.clone())).or_insert(*r);
                }
            }
        }
        for i in g.out.instances.iter_mut().filter(|i| !i.world.is_empty()) {
            // Seasonal slot materials (SeasonSelector): keyed and exported like overrides.
            for (si, (_, refs)) in i.season_overrides.iter().enumerate() {
                for (s, o) in refs.iter().enumerate() {
                    let Some(o) = *o else { continue };
                    let Some(k) = self.mat_key(o).or_else(|| p.obj_name(o)) else { continue };
                    if let Some(slot) = i.season_materials.get_mut(si).and_then(|m| m.1.get_mut(s))
                        && slot.is_some()
                    {
                        *slot = Some(k.clone());
                    }
                    mats.entry(k).or_insert(o);
                }
            }
            for (s, o) in i.overrides.iter().enumerate() {
                let Some(o) = *o else { continue };
                // A level MID with its own values (decode::level keeps those): its own material,
                // keyed by its parent's key and its values (identical MIDs share one file).
                let k = match material::mid_signature(p, o) {
                    Some((parent, sig)) => self.mat_key(parent).or_else(|| p.obj_name(parent)).map(|pk| format!("{pk}__mid{:08x}", super::fnv(&sig))),
                    None => self.mat_key(o).or_else(|| p.obj_name(o)),
                };
                let Some(k) = k else { continue };
                if let Some(slot) = i.materials.get_mut(s)
                    && slot.is_some()
                {
                    *slot = Some(k.clone());
                }
                mats.entry(k).or_insert(o);
            }
        }
        // Deferred decals' materials (decals.json, docs/design/asset-gaps.md).
        for d in &g.out.decals {
            if let Some(k) = self.mat_key(d.material).or_else(|| p.obj_name(d.material)) {
                mats.entry(k).or_insert(d.material);
            }
        }
        rep.materials = mats.len();
        if !self.server_only {
            self.write_materials(&mats, &mut rep, &pending)?;
        }
        // Meshes / materials / textures another tier was writing: wait here (not in a rayon job).
        for n in self.wait_pending(pending) {
            rep.failures.push(format!("{n}: another tier was writing it and did not finish"));
        }
        self.save_keys()?;
        rep.ms_materials = t2.elapsed().as_secs_f64() * 1000.0;
        let rep = self.finish_tier(region, tier, r, &sources, &dir, g, rep, t0);
        self.ensure_client_extras(region, tier, &dir);
        rep
    }

    /// What only a client draws next to a tier: WP-B landscape grass (grass.json next to
    /// terrain.json), WP-C terrain layer shading (terrain_shading.json + its layer textures), level
    /// VFX (vfx.json next to decals.json). None for a server-only world.
    fn ensure_client_extras(&self, region: &str, tier: &str, dir: &Path) {
        if self.server_only {
            return;
        }
        super::grass::ensure_logged(self, dir);
        self.ensure_terrain_shading_logged(dir);
        super::levelfx::ensure_logged(self, region, tier, dir);
    }

    /// Writes the skeletal meshes / clips `items` (package, `skeletal` | `anims`) into the
    /// `objects/` pool natively, grouped by rig (skeleton): a rig with any file that fails to
    /// decode is copied from hlconv's pool instead, whole (never a mix of native and hlconv files
    /// on one rig). Returns (bytes written, failures).
    fn skeletal_pool(&self, items: &[(String, &'static str)]) -> (u64, Vec<String>) {
        use super::skelcache;
        let p = &*self.provider;
        let hl_pool = self.root.parent().and_then(Path::parent).map(|c| c.join("world").join("objects"));
        let dst = |sub: &str, path: &str| self.root.join("objects").join(sub).join(format!("{}.glb", super::objects::sk_name(path)));
        let todo: Vec<&(String, &'static str)> = items.iter().filter(|(path, sub)| !skelcache::is_native(&dst(sub, path).with_extension("json"))).collect();
        let decoded: Vec<Result<skelcache::Decoded>> = todo.par_iter().map(|(path, _)| skelcache::decode_file(p, path, None)).collect();
        let skel_of = |i: usize| -> String {
            match &decoded[i] {
                Ok(d) => d.skeleton.clone(),
                Err(_) => skelcache::skeleton_of(p, &todo[i].0).unwrap_or_else(|| todo[i].0.clone()),
            }
        };
        let bad: HashSet<String> = (0..todo.len()).filter(|&i| decoded[i].is_err()).map(skel_of).collect();
        let (mut bytes, mut failures) = (0u64, vec![]);
        for (i, (path, sub)) in todo.iter().enumerate() {
            let glb = dst(sub, path);
            let res: Result<u64> = match &decoded[i] {
                Ok(d) if !bad.contains(&d.skeleton) => skelcache::write_decoded(&glb, d),
                _ => {
                    // Whole-rig fallback: hlconv's files for every file of this rig.
                    let name = super::objects::sk_name(path);
                    match hl_pool.as_ref().map(|d| d.join(sub)).filter(|s| s.join(format!("{name}.glb")).is_file()) {
                        Some(src) if !glb.is_file() => {
                            let mut n = 0;
                            for ext in ["glb", "json"] {
                                if let Ok(b) = std::fs::read(src.join(format!("{name}.{ext}"))) {
                                    n += write_atomic(&glb.with_extension(ext), &b).unwrap_or(0);
                                }
                            }
                            Ok(n)
                        }
                        Some(_) => Ok(0),
                        None => Err(anyhow::anyhow!("no native decode ({}) and no hlconv fallback", decoded[i].as_ref().err().map_or_else(|| format!("rig {} failed", skel_of(i)), |e| format!("{e:#}")))),
                    }
                }
            };
            match res {
                Ok(n) => bytes += n,
                Err(e) => failures.push(format!("objects: {sub} {path}: {e:#}")),
            }
        }
        (bytes, failures)
    }

    /// Re-exports natively every skeletal mesh / clip of the `objects/` pool not written by the
    /// current native exporter (tiers materialised before phase 3 hold hlconv copies there).
    pub fn upgrade_skeletal_pool(&self) -> (usize, Vec<String>) {
        let mut items = vec![];
        for sub in ["skeletal", "anims"] {
            let Ok(rd) = std::fs::read_dir(self.root.join("objects").join(sub)) else { continue };
            for e in rd.flatten() {
                let f = e.path();
                if f.extension().is_some_and(|x| x == "json")
                    && !super::skelcache::is_native(&f)
                    && let Some(path) = std::fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["path"].as_str().map(str::to_owned))
                {
                    items.push((path, if sub == "skeletal" { "skeletal" } else { "anims" }));
                }
            }
        }
        if items.is_empty() {
            return (0, vec![]);
        }
        let (_, failures) = self.skeletal_pool(&items);
        (items.len(), failures)
    }

    /// objects.json for a detail tier (docs/design/objects-format.md): gathers the living objects of
    /// `umaps`, pools their meshes / materials / MID textures like level.json's, copies skeletal
    /// meshes and clips hlconv already converted (native skeletal decoding is not ported yet).
    fn write_objects(&self, umaps: &[String], dir: &Path, g: &mut level::Gatherer, rep: &mut TierReport) -> Result<()> {
        let p = &*self.provider;
        let keymap = { self.keys.lock().unwrap().clone() };
        let mut li: super::objects::LevelIndex = HashMap::new();
        for i in g.out.instances.iter().filter(|i| i.world.len() == 1) {
            let Some(m) = g.out.meshes.get(&i.mesh).filter(|m| m.error.is_none()) else { continue };
            let Some(k) = keymap.get(&m.path) else { continue };
            li.insert(i.source.clone(), (k.to_owned(), to_gl(&i.world[0], self.origin), i.collision));
        }
        let name_mat = |r: ObjRef| self.mat_key(r);
        let obj = super::objects::export(g, umaps, self.origin, &li, &name_mat);
        let n_objects = obj.json["objects"].as_array().map_or(0, Vec::len);
        let n_markers = obj.json["markers"].as_array().map_or(0, Vec::len);
        if n_objects == 0 && n_markers == 0 {
            return Ok(());
        }
        // Meshes.
        let jobs: Vec<(String, String)> = {
            let mut k = self.keys.lock().unwrap();
            obj.mesh_paths.iter().map(|path| (k.assign(path), path.clone())).collect()
        };
        self.save_keys()?;
        let pending = Mutex::new(vec![]);
        self.write_meshes(&jobs, rep, &pending);
        // Materials: the parts' mesh slots + overrides, MID parents, skeletal and VFX materials.
        let mut mats: BTreeMap<String, ObjRef> = BTreeMap::new();
        let mut part_slots: BTreeMap<String, ()> = BTreeMap::new();
        for (_, path) in &jobs {
            if let Ok(sm) = staticmesh::decode_summary(p, path) {
                for m in sm.materials.iter().filter(|m| matches!(m.material, ObjRef::Export { .. })) {
                    let k = self.mat_key(m.material).unwrap_or_else(|| m.material_name.clone());
                    part_slots.insert(k.clone(), ());
                    mats.entry(k).or_insert(m.material);
                }
            }
        }
        for r in &obj.materials {
            if let Some(k) = self.mat_key(*r).or_else(|| p.obj_name(*r)) {
                mats.entry(k).or_insert(*r);
            }
        }
        if !self.server_only {
            self.write_materials(&mats, rep, &pending)?;
            for t in &obj.textures {
                if let Err(e) = self.write_texture(*t, rep, &pending) {
                    rep.failures.push(format!("{e:#}"));
                }
            }
        }
        for n in self.wait_pending(pending) {
            rep.failures.push(format!("{n}: another tier was writing it and did not finish"));
        }
        self.save_keys()?;
        // Skeletal meshes and clips: decoded natively, rig by rig (hlconv's pool is the whole-rig fallback).
        let mut items: Vec<(String, &'static str)> = obj.skeletal.iter().map(|p| (p.clone(), "skeletal")).collect();
        items.extend(obj.anims.iter().map(|p| (p.clone(), "anims")));
        let (bytes, failures) = self.skeletal_pool(&items);
        rep.bytes_written += bytes;
        rep.failures.extend(failures);
        let mut skeletal = Map::new();
        let mut anims = Map::new();
        for (path, sub) in &items {
            let name = super::objects::sk_name(path);
            if self.root.join("objects").join(sub).join(format!("{name}.glb")).is_file() {
                let out = if *sub == "skeletal" { &mut skeletal } else { &mut anims };
                out.insert(name.clone(), json!({"path": path, "glb": format!("objects/{sub}/{name}.glb"), "sidecar": format!("objects/{sub}/{name}.json")}));
            }
        }
        // Mesh paths → pool keys in the parts; the meshes table.
        let key_of: HashMap<String, String> = jobs.iter().map(|(k, path)| (path.to_ascii_lowercase(), k.clone())).collect();
        let mesh_dir = self.root.join("meshes");
        let mut j = obj.json;
        for o in j["objects"].as_array_mut().into_iter().flatten() {
            for part in o["parts"].as_array_mut().into_iter().flatten() {
                if let Some(path) = part["mesh"].as_str().map(str::to_ascii_lowercase) {
                    part["mesh"] = key_of.get(&path).map_or(J::Null, |k| json!(k));
                }
            }
        }
        let mut meshes = Map::new();
        for (k, path) in &jobs {
            if mesh_dir.join(format!("{k}.json")).is_file() {
                meshes.insert(k.clone(), json!({"path": path, "glb": format!("meshes/{k}.glb"), "sidecar": format!("meshes/{k}.json")}));
            }
        }
        // Wind: the tier's materials (level.json slots + overrides) and the parts' slots.
        let mut names = part_slots;
        for i in g.out.instances.iter().filter(|i| !i.world.is_empty()) {
            if let Some(m) = g.out.meshes.get(&i.mesh) {
                for r in &m.slot_refs {
                    if let Some(k) = self.mat_key(*r) {
                        names.insert(k, ());
                    }
                }
            }
            for n in i.materials.iter().flatten() {
                names.insert(n.clone(), ());
            }
        }
        let wind = super::objects::scan_wind(&self.root.join("materials"), &names);
        j["meshes"] = J::Object(meshes);
        j["skeletal"] = J::Object(skeletal);
        j["anims"] = J::Object(anims);
        j["wind"] = wind;
        std::fs::create_dir_all(dir)?;
        rep.bytes_written += write_atomic(&dir.join("objects.json"), &serde_json::to_vec(&j)?)?;
        rep.objects = n_objects;
        Ok(())
    }

    /// One pooled texture (+ variants) by object, keyed per package.
    fn write_texture(&self, r: ObjRef, rep: &mut TierReport, pending: &Mutex<Vec<(String, PathBuf)>>) -> Result<()> {
        let p = &*self.provider;
        let mat_dir = self.root.join("materials");
        let Some(tn) = self.tex_key(r).or_else(|| p.obj_name(r)) else { return Ok(()) };
        if !self.try_claim(&format!("tex:{tn}"), &mat_dir.join(format!("{tn}.json")), pending) {
            return Ok(());
        }
        let res = (|| -> Result<()> {
            let mut t = texture::decode_object(p, &Object::load_ref(p, r)?)?;
            t.name = tn.clone();
            let out = tex_export::export_with(&t, &tex_export::cache_opts_for(p, r))?;
            for (f, b) in &out.files {
                rep.bytes_written += write_atomic(&mat_dir.join(f), b)?;
            }
            rep.bytes_written += write_atomic(&mat_dir.join(format!("{tn}.json")), &serde_json::to_vec_pretty(&out.sidecar)?)?;
            rep.textures_written += 1;
            Ok(())
        })()
        .with_context(|| format!("texture {tn}"));
        self.release(&format!("tex:{tn}"));
        res
    }

    /// Writes pooled meshes (`(key, package path)`, parallel, claimed per key). A pooled sidecar written
    /// before rc179 gets its `collision.body` added in place ([`upgrade_sidecar_body`]).
    pub(crate) fn write_meshes(&self, jobs: &[(String, String)], rep: &mut TierReport, pending: &Mutex<Vec<(String, PathBuf)>>) {
        let mesh_dir = self.root.join("meshes");
        let p = &*self.provider;
        let upgraded: Vec<Result<u64>> = jobs.par_iter().filter_map(|(key, path)| upgrade_sidecar_body(p, &mesh_dir.join(format!("{key}.json")), path).transpose()).collect();
        for r in upgraded {
            match r {
                Ok(n) => rep.bytes_written += n,
                Err(e) => rep.failures.push(format!("{e:#}")),
            }
        }
        let results: Vec<Result<u64>> = jobs
            .par_iter()
            .filter(|(key, _)| self.try_claim(&format!("mesh:{key}"), &mesh_dir.join(format!("{key}.json")), pending))
            .map(|(key, path)| {
                let r = self.write_mesh(key, path).with_context(|| format!("mesh {path}"));
                self.release(&format!("mesh:{key}"));
                r
            })
            .collect();
        for r in results {
            match r {
                Ok(n) => {
                    rep.meshes_written += 1;
                    rep.bytes_written += n;
                }
                Err(e) => rep.failures.push(format!("{e:#}")),
            }
        }
    }

    /// Writes pooled materials (`key → object`) with their textures and bakes (parallel).
    pub(crate) fn write_materials(&self, mats: &BTreeMap<String, ObjRef>, rep: &mut TierReport, pending: &Mutex<Vec<(String, PathBuf)>>) -> Result<()> {
        let p = &*self.provider;
        let mat_dir = self.root.join("materials");
        type MatOut = (u64, usize, usize, Vec<String>);
        let results: Vec<Result<MatOut>> = mats
            .par_iter()
            .filter(|(name, _)| {
                // Far-field: crosshatch imposters whose foliage sidecar predates
                // `foliage::SIDECAR_VERSION` are redone once (scoped to those materials).
                if stale_imposter_sidecar(&mat_dir, name) {
                    return self.claim(&format!("mat:{name}"));
                }
                self.try_claim(&format!("mat:{name}"), &mat_dir.join(format!("{name}.json")), pending)
            })
            .map(|(name, r)| {
                let res = (|| -> Result<MatOut> {
                    let mut m = material::decode(p, *r)?;
                    let (mut bytes, mut texw, mut errors) = (0, 0, vec![]);
                    let mut decoded: HashMap<String, texture::Texture> = HashMap::new();
                    let bake_needs = bake::is_imposter(&m) || foliage::is_foliage(&m);
                    // Texture package path (lowercase) → file key.
                    let mut tex_files: HashMap<String, String> = HashMap::new();
                    for tr in &m.texture_refs {
                        let Some(orig) = p.obj_name(*tr) else { continue };
                        let tn = self.tex_key(*tr).unwrap_or_else(|| orig.clone());
                        if let Some(tp) = p.obj_package_path(*tr) {
                            tex_files.insert(tp.to_ascii_lowercase(), tn.clone());
                        }
                        let need = !mat_dir.join(format!("{tn}.ktx2")).is_file() || !mat_dir.join(format!("{tn}.json")).is_file();
                        // Claimed before anything is decoded: a texture another tier is writing is not
                        // decoded again here unless this material bakes from it.
                        let claimed = need && self.try_claim(&format!("tex:{tn}"), &mat_dir.join(format!("{tn}.json")), pending);
                        if !claimed && !bake_needs {
                            continue;
                        }
                        let keyed = |mut t: texture::Texture| {
                            t.name.clone_from(&tn);
                            t
                        };
                        let opts = tex_export::cache_opts_for(p, *tr);
                        // First run (cold cache): the cache keeps only levels up to `max_dim` of a world
                        // texture, so a plain chain is read from those levels alone (`export_tail`).
                        let tail = match (claimed && !bake_needs, opts.max_dim) {
                            (true, Some(max)) => Object::load_ref(p, *tr).and_then(|o| texture::decode_object_tail(p, &o, max)).ok().and_then(|t| tex_export::export_tail(&keyed(t), &opts).ok().flatten()),
                            _ => None,
                        };
                        let mut t = match tail {
                            Some(_) => None,
                            None => match Object::load_ref(p, *tr).and_then(|o| texture::decode_object(p, &o)) {
                                Ok(t) => Some(t),
                                Err(e) => {
                                    if claimed {
                                        self.release(&format!("tex:{tn}"));
                                    }
                                    errors.push(format!("texture {tn}: {e:#}"));
                                    continue;
                                }
                            },
                        };
                        // The texture sidecar is written last and marks the texture (and its variants) done.
                        if claimed {
                            let out = match tail {
                                Some(out) => Ok(out),
                                // (Kept for the bake only when it bakes; else moved, not copied.)
                                None => {
                                    let full = if bake_needs { t.clone() } else { t.take() };
                                    tex_export::export_with(&keyed(full.expect("decoded above")), &opts)
                                }
                            };
                            let written = out.map(|out| -> Result<u64> {
                                let mut n = 0;
                                for (f, b) in &out.files {
                                    n += write_atomic(&mat_dir.join(f), b)?;
                                }
                                n += write_atomic(&mat_dir.join(format!("{tn}.json")), &serde_json::to_vec_pretty(&out.sidecar)?)?;
                                errors.extend(out.variant_errors.into_iter().map(|e| format!("texture {tn}: {e}")));
                                Ok(n)
                            });
                            self.release(&format!("tex:{tn}"));
                            match written {
                                Ok(n) => {
                                    // A failed write fails the material (no material JSON: redone next time).
                                    bytes += n?;
                                    texw += 1;
                                }
                                Err(e) => errors.push(format!("texture {tn}: {e:#}")),
                            }
                        }
                        // Only a bake reads decoded textures back: no other material holds its textures'
                        // full chains until it finishes.
                        if bake_needs && let Some(t) = t {
                            decoded.insert(tn, t);
                        }
                    }
                    // File names follow the keys: the material's own and its textures' leaves.
                    let rekey = |path: &str| -> Option<String> {
                        let k = tex_files.get(&path.split('.').next().unwrap_or(path).to_ascii_lowercase())?;
                        let (dir, leaf) = path.rsplit_once('/')?;
                        (!leaf.split('.').next().unwrap_or(leaf).eq_ignore_ascii_case(k)).then(|| format!("{dir}/{k}"))
                    };
                    for (_, tp, _) in &mut m.textures {
                        if let Some(n) = tp.as_deref().and_then(rekey) {
                            *tp = Some(n);
                        }
                    }
                    for c in &mut m.chain {
                        for tp in &mut c.referenced_textures {
                            if let Some(n) = rekey(tp) {
                                *tp = n;
                            }
                        }
                    }
                    m.name = name.clone();
                    let mut bakes = 0;
                    let lookup = |n: &str| decoded.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, t)| t.clone());
                    match bake::run(&m, &lookup) {
                        Ok(files) => {
                            for (f, b) in files {
                                bytes += write_atomic(&mat_dir.join(&f), &b)?;
                                bakes += f.ends_with(".ktx2") as usize;
                            }
                        }
                        Err(e) => errors.push(format!("bake: {e:#}")),
                    }
                    // Foliage season tint sidecar (+ per-texel bake for mixed leaf/bark sheets), see export::foliage.
                    if foliage::is_foliage(&m) {
                        match foliage::atlas(p) {
                            Ok(atlas) => match foliage::run(&m, &atlas, foliage::DEFAULT_SEASON, &lookup) {
                                Ok(files) => {
                                    for (f, b) in files {
                                        bytes += write_atomic(&mat_dir.join(&f), &b)?;
                                        bakes += f.ends_with(".ktx2") as usize;
                                    }
                                }
                                Err(e) => errors.push(format!("foliage: {e:#}")),
                            },
                            Err(e) => errors.push(format!("foliage atlas: {e:#}")),
                        }
                    }
                    // The material JSON last: its presence marks the material (and its textures) done.
                    bytes += write_atomic(&mat_dir.join(format!("{name}.json")), &serde_json::to_vec_pretty(&material_json(&m))?)?;
                    Ok((bytes, texw, bakes, errors))
                })()
                .with_context(|| format!("material {name}"));
                self.release(&format!("mat:{name}"));
                res
            })
            .collect();
        for r in results {
            match r {
                Ok((b, t, k, errs)) => {
                    rep.materials_written += 1;
                    rep.bytes_written += b;
                    rep.textures_written += t;
                    rep.bakes_written += k;
                    rep.failures.extend(errs);
                }
                Err(e) => rep.failures.push(format!("{e:#}")),
            }
        }
        Ok(())
    }

    /// Layers (terrain, water, objects), level.json and the report.
    #[allow(clippy::too_many_arguments)]
    fn finish_tier(&self, region: &str, tier: &str, r: &worldindex::Region, sources: &[String], dir: &Path, mut g: level::Gatherer, mut rep: TierReport, t0: Instant) -> Result<TierReport> {
        let p = &*self.provider;
        let dir = dir.to_path_buf();
        let report_path = dir.join("tier_report.json");
        // --- terrain layer (the tile's landscape; hlconv writes it into the detail tier).
        if tier == "detail" && r.kind == "overland_tile"
            && let Some(umap) = r.detail.first()
        {
            let t3 = Instant::now();
            if let Err(e) = self.write_terrain(&[(umap.clone(), Xf::IDENTITY)], &dir, &mut rep) {
                rep.failures.push(format!("terrain {umap}: {e:#}"));
            }
            rep.ms_terrain = t3.elapsed().as_secs_f64() * 1000.0;
        } else if tier == "detail" && has_sublevel_landscape(&g) {
            // A sublevel's own small landscape (the Transfiguration Courtyard lawn: 9 components
            // in SUB_TransfigurationCourtyard_EXT). Without it the lawn was a hole showing the
            // atmosphere's pale ground and the rooms below (docs/design/render-performance.md).
            // rc139: every sublevel's landscape, not only the first one's (Sanctum_Dungeon_Cavern2 holds 371
            // components in 7 sublevels; the first has 44, and the rest of its cave floor had no ground).
            let t3 = Instant::now();
            let levels: Vec<(String, Xf)> = r.detail.iter().map(|umap| (umap.clone(), p.header_by_path(umap).ok().map(|h| g.resolve_placement(&h.path, 0)).unwrap_or(Xf::IDENTITY))).collect();
            if let Err(e) = self.write_terrain(&levels, &dir, &mut rep) {
                rep.failures.push(format!("terrain {}: {e:#}", r.key));
            }
            rep.ms_terrain = t3.elapsed().as_secs_f64() * 1000.0;
        }
        // --- water layer: HL's "Flow" lakes/ponds/swamps/ocean, in the always-loaded water
        // region (as hlconv's world export). Every Overland region has its own water-tile
        // sublevel (`<CODE>_Water`, e.g. `CO_Water` = the coast/ocean, `HS_Water`, `TU_Water`)
        // plus the Black Lake's own dedicated sublevel (`HN_Lake_A`); discovered rather than
        // hardcoded so a newly-found tile (or a future game update) is picked up automatically.
        if tier == "detail" && region == "global_water" {
            let umaps = water_umaps(p);
            match super::water::export(p, &umaps, self.origin) {
                Ok(w) => {
                    // The water pool (textures) is drawn; a server reads water.json's swim volumes only.
                    if !self.server_only {
                        let pool = self.root.join("materials").join("water");
                        std::fs::create_dir_all(&pool)?;
                        for f in &w.files {
                            rep.bytes_written += write_atomic(&pool.join(&f.name), &f.bytes)?;
                        }
                    }
                    std::fs::create_dir_all(&dir)?;
                    rep.bytes_written += write_atomic(&dir.join("water.json"), &serde_json::to_vec_pretty(&w.json)?)?;
                }
                Err(e) => rep.failures.push(format!("water: {e:#}")),
            }
        }
        // --- vault pools (index v20): a vault room's `BP_Dungeon_WaterVolume`s (the underwater vaults'
        // arrival pools) as this tier's swim volumes, placed at this vault (the server's `swim` and the
        // client's water read every tier's water.json near a player).
        if tier == "detail"
            && r.is_vault()
            && let Some(x) = r.instance_placement()
        {
            let umaps: Vec<String> = sources.iter().map(|s| s.trim_end_matches(".umap").to_owned()).collect();
            match super::water::export_placed(p, &umaps, self.origin, Some(x)) {
                Ok(w) if w.swim_volumes > 0 => {
                    std::fs::create_dir_all(&dir)?;
                    rep.bytes_written += write_atomic(&dir.join("water.json"), &serde_json::to_vec_pretty(&w.json)?)?;
                }
                Ok(_) => {
                    let _ = std::fs::remove_file(dir.join("water.json"));
                }
                Err(e) => rep.failures.push(format!("vault water: {e:#}")),
            }
        }
        // --- decals layer: HL's deferred decals as projector boxes (docs/design/asset-gaps.md).
        if g.out.decals.is_empty() {
            let _ = std::fs::remove_file(dir.join("decals.json"));
        } else {
            let list: Vec<Value> = g
                .out
                .decals
                .iter()
                .filter_map(|d| {
                    let m = self.mat_key(d.material).or_else(|| p.obj_name(d.material))?;
                    // The client's box is ±1 m (= ±100 cm): scale by the half extents.
                    let mut w = d.world;
                    w.s = D3::new(w.s.x * d.size.x * 0.01, w.s.y * d.size.y * 0.01, w.s.z * d.size.z * 0.01);
                    let r = (w.s.x * w.s.x + w.s.y * w.s.y + w.s.z * w.s.z).sqrt();
                    Some(json!({"m": m, "t": super::to_gl(&w, self.origin).to_vec(), "r": gl::r(r, 3), "fade": gl::r(d.fade_screen, 5), "sort": d.sort, "src": d.source}))
                })
                .collect();
            std::fs::create_dir_all(&dir)?;
            rep.bytes_written += write_atomic(&dir.join("decals.json"), &serde_json::to_vec(&json!({"format": 1, "decals": list}))?)?;
        }
        // --- objects layer: the living world (doors, gates, clocks, stairs, fixtures, ...).
        if is_detail_like(tier) && std::env::var("OPENHL_RT_OBJECTS").map_or(true, |v| v != "0") {
            let mut umaps: Vec<String> = sources.iter().filter(|s| !s.starts_with(worldindex::FAR_FOLIAGE_SOURCE)).cloned().collect();
            // Overland `_Tech` maps: gameplay actors only (worldindex `attach_tech_objects`).
            if tier == "detail" {
                umaps.extend(r.objects_only.iter().cloned());
            }
            if !umaps.is_empty() {
                let t4 = Instant::now();
                if let Err(e) = self.write_objects(&umaps, &dir, &mut g, &mut rep) {
                    rep.failures.push(format!("objects: {e:#}"));
                }
                rep.ms_objects = t4.elapsed().as_secs_f64() * 1000.0;
            }
        }
        // --- player start: world origin dropped to the ground of the tier containing it.
        let kept: Vec<&level::Instance> = g.out.instances.iter().filter(|i| !i.world.is_empty()).collect();
        rep.instances = kept.iter().map(|i| i.world.len()).sum();
        let mut player_start = None;
        if !kept.is_empty() {
            let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
            for i in &kept {
                let m = &g.out.meshes[&i.mesh];
                for w in &i.world {
                    let (a, b) = world_aabb(m.origin, m.extent, w);
                    lo = lo.min(a);
                    hi = hi.max(b);
                }
            }
            let o = self.origin;
            if o.x >= lo.x && o.x <= hi.x && o.y >= lo.y && o.y <= hi.y
                && let Some(gz) = g.ground_below(o, 500.0, 5000.0)
            {
                player_start = Some([0.0, gl::r((gz - o.z) * 0.01, 3), 0.0, 0.0]);
            }
        }
        let keymap = { self.keys.lock().unwrap().clone() };
        let mut lj = level_json(&g.out, &format!("{region}_{tier}"), self.origin, &keymap, true, player_start);
        // HL's PlayerStart actors (feet, Bevy metres from the origin, + UE yaw in degrees): a separate
        // world's real arrival point (server `dungeons::player_starts`; Azkaban_Dungeon's is far from its
        // origin). A PlayerStart's location is its capsule centre, `PLAYERSTART_HALF_HEIGHT_CM` up.
        if !g.out.player_starts.is_empty() {
            lj["player_starts"] = json!(g.out.player_starts.iter().map(|(_, w)| { let p = gl::pos(w.t.sub(self.origin).sub(D3::new(0.0, 0.0, PLAYERSTART_HALF_HEIGHT_CM))); [gl::r(p.x, 3), gl::r(p.y, 3), gl::r(p.z, 3), gl::r(w.r.yaw_deg(), 2)] }).collect::<Vec<_>>());
        }
        // --- static merge (docs/design/render-performance.md): small single-LOD statics baked
        // per cell + material, so the client spawns hundreds of entities instead of tens of thousands.
        // Render only (merged parts keep their collision records): a server-only tier has none.
        let t5 = Instant::now();
        if !self.server_only {
            let claimed = claimed_positions(&dir);
            let tier_rel = dir.strip_prefix(&self.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let prefix = super::sanitize(&format!("merged__{region}__{tier}"));
            match super::merge::apply(&mut lj, &self.root, &tier_rel, &prefix, r.kind == "farfoliage", &claimed, &|k| self.ensure_mesh(k), |rel, bytes| write_atomic(&dir.join(rel), bytes)) {
                Ok(m) => {
                    rep.bytes_written += m.bytes;
                    rep.merge = Some(m);
                }
                Err(e) => rep.failures.push(format!("merge: {e:#}")),
            }
        }
        rep.ms_merge = t5.elapsed().as_secs_f64() * 1000.0;
        rep.bytes_written += write_atomic(&dir.join("level.json"), &serde_json::to_vec(&lj)?)?;
        rep.ms_total = t0.elapsed().as_secs_f64() * 1000.0;
        let mut rj: Value = serde_json::to_value(&rep)?;
        rj["objects_version"] = json!(OBJECTS_VERSION);
        rj["magic_version"] = json!(MAGIC_VERSION);
        rj["break_version"] = json!(BREAK_VERSION);
        rj["mover_version"] = json!(MOVER_VERSION);
        rj["merge_version"] = json!(super::merge::MERGE_VERSION);
        rj["gather_version"] = json!(GATHER_VERSION);
        rj["sublevel_terrain_version"] = json!(SUBLEVEL_TERRAIN_VERSION);
        rj["mid_version"] = json!(MID_VERSION);
        if self.server_only {
            rj[SERVER_ONLY_KEY] = json!(true);
        }
        rj["skipped"] = json!(g.out.skipped);
        rj["placement"] = json!(g.out.placement);
        if let Some(rp) = r.hl.get("root_placed") {
            rj["root_placed"] = rp.clone();
        }
        if let Some(ps) = player_start {
            rj["player_start"] = json!(ps);
        }
        write_atomic(&report_path, &serde_json::to_vec_pretty(&rj)?)?;
        Ok(rep)
    }
}

#[cfg(test)]
mod mid_tests {
    use super::*;

    /// Only tiers whose levels hold MID overrides are redone for [`MID_VERSION`].
    #[test]
    fn tiers_from_another_level_list_are_redone() {
        let rep = json!({"sources": ["/Game/Environment/Azkaban/Maps/Azkaban_Dungeon"]});
        let now = vec!["/Game/Environment/Azkaban/Maps/Azkaban_Dungeon".to_owned(), "/Game/Environment/Azkaban/Maps/Azkaban_Dungeon_Tech".to_owned()];
        assert!(!same_sources(&rep, Some(&now)));
        assert!(same_sources(&rep, Some(&now[..1])));
        assert!(same_sources(&json!({"sources": ["/game/x/b.umap", "/Game/X/A"]}), Some(&["/Game/X/A".to_owned(), "/Game/X/B".to_owned()])));
        assert!(same_sources(&json!({}), Some(&now)), "old reports without sources: kept");
    }

    /// A server takes full and server-only tiers; a client redoes server-only ones; any version
    /// bump makes both stale; no report / level.json = missing.
    #[test]
    fn server_only_tiers_are_current_for_servers_only() {
        let dir = std::env::temp_dir().join(format!("openhl-tierstate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let full = json!({"objects_version": OBJECTS_VERSION, "merge_version": super::super::merge::MERGE_VERSION, "gather_version": GATHER_VERSION});
        let mut lean = full.clone();
        lean[SERVER_ONLY_KEY] = json!(true);
        lean.as_object_mut().unwrap().remove("merge_version");
        let mut old = full.clone();
        old["gather_version"] = json!(GATHER_VERSION - 1);
        let put = |v: &Value| std::fs::write(dir.join("tier_report.json"), v.to_string()).unwrap();
        assert_eq!(tier_state(&dir, None, "detail", true), TierState::Missing);
        put(&full);
        assert_eq!(tier_state(&dir, None, "detail", true), TierState::Missing, "no level.json yet");
        std::fs::write(dir.join("level.json"), "{}").unwrap();
        assert_eq!(tier_state(&dir, None, "detail", true), TierState::Current);
        assert_eq!(tier_state(&dir, None, "detail", false), TierState::Current);
        put(&lean);
        assert_eq!(tier_state(&dir, None, "detail", true), TierState::Current);
        assert_eq!(tier_state(&dir, None, "detail", false), TierState::Stale, "a client redoes a server-only tier");
        put(&old);
        assert_eq!(tier_state(&dir, None, "detail", true), TierState::Stale);
        assert_eq!(tier_state(&dir, None, "detail", false), TierState::Stale);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// rc179: a pooled sidecar from before `collision.body` gets it in place, once; one without a collision block or
    /// already carrying it is left alone. Real install (skipped without one).
    #[test]
    fn old_sidecars_gain_their_body_kind() {
        let Ok(install) = crate::locate::find_install() else {
            eprintln!("no HL install: skipped");
            return;
        };
        let p = Provider::for_install(&install).expect("provider");
        let dir = std::env::temp_dir().join(format!("openhl-sidecar-body-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ceiling = "/Game/Environment/Hogwarts/SUB_SlytherinDungeon/Static_Mesh/Kit_INT/SM_HW_SD_SealedDoor_Ceiling";
        let side = dir.join("SM_HW_SD_SealedDoor_Ceiling.json");
        let v7 = json!({"path": ceiling, "collision": {"shapes": [], "use_trimesh": true}, "lods": [{"index": 0, "glb": "meshes/x.glb"}]});
        std::fs::write(&side, serde_json::to_vec_pretty(&v7).unwrap()).unwrap();
        assert!(upgrade_sidecar_body(&p, &side, ceiling).unwrap().is_some(), "rewritten");
        let now: Value = serde_json::from_slice(&std::fs::read(&side).unwrap()).unwrap();
        assert_eq!(now["collision"], json!({"shapes": [], "use_trimesh": true, "body": "no_simple"}));
        assert_eq!(now["lods"], v7["lods"], "the rest of the sidecar is kept");
        assert!(upgrade_sidecar_body(&p, &side, ceiling).unwrap().is_none(), "once only");
        let bare = dir.join("bare.json");
        std::fs::write(&bare, r#"{"path": "/Game/x"}"#).unwrap();
        assert!(upgrade_sidecar_body(&p, &bare, "/Game/x").unwrap().is_none(), "no collision block: nothing to say");
        assert!(upgrade_sidecar_body(&p, &dir.join("missing.json"), ceiling).unwrap().is_none(), "not written yet: write_mesh's job");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// rc146: a tier is redone only when its world's root placement (`hl.root_placed`) differs from the one it was
    /// built with: absent on both sides (every world without moved levels, older reports) is current.
    #[test]
    fn tiers_follow_their_root_placement() {
        let region = |hl: Value| worldindex::Region { key: "dungeon".into(), kind: "dungeon".into(), hl, ..Default::default() };
        let placed = json!(["/Game/Environment/Hogsmeade/Maps/Hogsmeade_Dungeon_02/Sub_Hogsmeade_Dungeon_02_CaveRender"]);
        let plain = region(json!({"world_key": "Cav_Dungeon_03"}));
        let moved = region(json!({"world_key": "Hogsmeade_Dungeon_02", "root_placed": placed}));
        assert!(same_root_placed(&json!({}), &plain), "no placement either side");
        assert!(!same_root_placed(&json!({}), &moved), "built before rc146: redone once");
        assert!(same_root_placed(&json!({"root_placed": placed}), &moved));
        assert!(!same_root_placed(&json!({"root_placed": placed}), &plain), "escape flipped off: redone");
    }

    #[test]
    fn only_tiers_with_mids_are_redone() {
        assert!(stale_mids(&json!({"skipped": {"mid_override_to_parent": 10}})));
        assert!(!stale_mids(&json!({"skipped": {"mid_override_to_parent": 10}, "mid_version": MID_VERSION})));
        assert!(!stale_mids(&json!({"skipped": {"component:LandscapeComponent": 3}})));
        // A tier written by an older MID rule (kept MIDs, older version) is redone too.
        assert!(stale_mids(&json!({"skipped": {"mid_override_kept": 4}, "mid_version": 1})));
        assert!(!stale_mids(&json!({})));
    }

    /// rc139: a v2 tier is redone only when its levels hold landscape components its terrain left out.
    #[test]
    fn only_tiers_missing_sublevel_landscapes_are_redone() {
        let rep = |in_levels: u64, exported: u64, version: u64| json!({"skipped": {"component:LandscapeComponent": in_levels}, "terrain_components": exported, "sublevel_terrain_version": version});
        assert!(stale_sublevel_terrain(&rep(371, 44, 2)), "the Sanctum: 327 components left out");
        assert!(!stale_sublevel_terrain(&rep(9, 9, 2)), "one landscape sublevel (the courtyard lawn): kept");
        assert!(!stale_sublevel_terrain(&rep(138, 59, SUBLEVEL_TERRAIN_VERSION)), "redone once (other-grid components stay out)");
        assert!(stale_sublevel_terrain(&rep(9, 9, 1)), "v1 placement: redone");
        assert!(!stale_sublevel_terrain(&json!({})));
    }
}

#[cfg(test)]
mod cold_cache_tests {
    use super::*;

    /// render-124 part 4: a cold first launch quarantined its own cache ~4 s in. Hammer: builders
    /// write a fresh rt dir the way `ensure_tier` does (terrain-only tiers before any key table,
    /// then per tier: keys, mesh files, level.json, all by atomic rename), while other threads keep
    /// opening it (`rt_dir`, as ~20 client subsystems do over a launch), validating it with no
    /// "recently built" grace, and reading the files being replaced. Nothing may be judged broken
    /// or moved aside, and every read must see a whole file (the old one or the new one).
    #[test]
    fn concurrent_build_and_open_never_quarantines_or_tears() {
        let root = std::env::temp_dir().join(format!("openhl-coldrace-{}", std::process::id())).join("20773316");
        std::fs::create_dir_all(&root).unwrap();
        // The first open, as the launch does: a brand-new dir, stamped by this call.
        let rt = rt_dir(&root).unwrap();
        let world = rt.join("world");
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let builders: Vec<_> = (0..3)
            .map(|b| {
                let world = world.clone();
                std::thread::spawn(move || {
                    // Each builder's own key table: merged with the disk under the lock, like `save_keys`.
                    let save_keys = |keys: &BTreeMap<String, String>, file: &str| {
                        let path = world.join(file);
                        let _lock = KeysLock::acquire(&path);
                        let mut map: BTreeMap<String, String> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                        map.extend(keys.clone());
                        write_atomic(&path, &serde_json::to_vec_pretty(&map).unwrap()).unwrap();
                    };
                    let (mut keys, mut mats) = (BTreeMap::new(), BTreeMap::new());
                    for t in 0..40 {
                        let dir = world.join("regions").join(format!("r{b}_{t}")).join("detail");
                        // The first tiers of a cold build: terrain only, no pool mesh, no key yet.
                        if t < 4 {
                            write_atomic(&dir.join("level.json"), br#"{"meshes":{}}"#).unwrap();
                            continue;
                        }
                        let mut meshes = serde_json::Map::new();
                        for m in 0..25 {
                            let (path, key) = (format!("/Game/B{b}/T{t}/SM_{m}"), format!("SM_{b}_{t}_{m}"));
                            keys.insert(path.clone(), key.clone());
                            mats.insert(format!("/Game/B{b}/MI_{m}"), format!("MI_{b}_{m}"));
                            meshes.insert(key.clone(), json!({ "path": path, "glb": format!("meshes/{key}.glb") }));
                        }
                        // ensure_tier: keys saved, meshes written (in parallel, some not yet), level.json last.
                        save_keys(&keys, "meshes/_keys.json");
                        save_keys(&mats, "materials/_keys.json");
                        for m in (0..25).step_by(2) {
                            write_atomic(&world.join("meshes").join(format!("SM_{b}_{t}_{m}.glb")), &vec![t as u8; 4096 + m * 7]).unwrap();
                        }
                        let lj = serde_json::to_vec(&json!({ "meshes": meshes, "asset_root": "../../.." })).unwrap();
                        write_atomic(&dir.join("level.json"), &lj).unwrap();
                        // The same tier redone (a newer merge / objects version): replaced in place by rename.
                        write_atomic(&dir.join("level.json"), &lj).unwrap();
                    }
                })
            })
            .collect();
        let checkers: Vec<_> = (0..4)
            .map(|c| {
                let (root, rt, world, done) = (root.clone(), rt.clone(), world.clone(), done.clone());
                std::thread::spawn(move || {
                    let mut n = 0;
                    while !done.load(std::sync::atomic::Ordering::Relaxed) || n == 0 {
                        assert_eq!(rt_dir(&root).unwrap(), rt, "every open returns the same dir");
                        assert!(rt.join(crate::cache::STAMP).is_file(), "the dir was moved aside under the build");
                        if let Err(why) = crate::cache::validate_rt_with(&rt, 0) {
                            panic!("an in-progress build was judged broken: {why}");
                        }
                        // Readers of files being replaced see a whole file, never a torn or missing one.
                        for f in ["meshes/_keys.json", "materials/_keys.json"] {
                            if let Ok(b) = std::fs::read(world.join(f)) {
                                serde_json::from_slice::<BTreeMap<String, String>>(&b).unwrap_or_else(|e| panic!("{f} torn: {e}"));
                            }
                        }
                        for r in std::fs::read_dir(world.join("regions")).into_iter().flatten().flatten() {
                            if let Ok(b) = std::fs::read(r.path().join("detail").join("level.json")) {
                                serde_json::from_slice::<Value>(&b).unwrap_or_else(|e| panic!("{} torn: {e}", r.path().display()));
                            }
                        }
                        n += 1;
                        if c == 0 {
                            std::thread::yield_now();
                        }
                    }
                    n
                })
            })
            .collect();
        for b in builders {
            b.join().unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let checks: usize = checkers.into_iter().map(|c| c.join().unwrap()).sum();
        assert!(checks > 4, "the checks ran during the build ({checks})");
        // The finished build validates too, and nothing was ever moved aside.
        crate::cache::validate_rt_with(&rt, 0).unwrap();
        let strays: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".invalid-")).collect();
        assert!(strays.is_empty(), "quarantined: {strays:?}");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    /// The old rule's false positive on its own: a cold build whose first tiers have no pool mesh
    /// has tier files and no `world/meshes/_keys.json` yet. Not broken.
    #[test]
    fn terrain_only_tiers_without_a_key_table_are_valid() {
        let rt = std::env::temp_dir().join(format!("openhl-terrainonly-{}", std::process::id())).join("rt");
        let tier = rt.join("world/regions/ol_hn_aw/detail");
        std::fs::create_dir_all(&tier).unwrap();
        std::fs::write(rt.join(crate::cache::STAMP), crate::cache::FORMAT_VERSION.to_string()).unwrap();
        std::fs::write(tier.join("level.json"), br#"{"meshes":{}}"#).unwrap();
        crate::cache::validate_rt_with(&rt, 0).unwrap();
        let _ = std::fs::remove_dir_all(rt.parent().unwrap());
    }
}
