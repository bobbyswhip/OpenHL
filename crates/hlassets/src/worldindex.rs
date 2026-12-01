//! World index, built from the retail install at first launch (metadata only,
//! no meshes/textures) and cached: the regions HL streams around the castle,
//! discovered exactly like hlconv's `WorldExport` (docs/design/M2.5-world-format.md),
//! plus HL's own streaming data per region (docs/design/M2.6-areas.md §1):
//! every `AvaLevelStreamingVolumeSet` that feeds a region with its trigger
//! volumes (shape + world transform), padding, flags and placement proxy.
//!
//! - castle wings: `Hogwarts_Levels` sets → `SUB_*_STREAM` levels → their sets'
//!   content (`_EXT` detail; `_EXT_LOD1/2` proxies); `Hogwarts_Global_STREAM`
//!   clusters; castle **interiors** (non-exterior sets: room levels + TECH/LIGHTING/COL);
//! - shell (`Hogwarts_LOD_Unified`) and the always-loaded `Overland_Global_*`;
//! - Overland tiles (`HOG/XX_YY`) whose `LevelBounds` lie within 3 km of the castle.
//!
//! Region bounds come from HL's own data (placed trigger volumes, tile
//! `LevelBounds`), not from geometry, so the index needs no mesh loads.
//! The client state machine is not implemented here; the data is exposed as
//! documented, serialisable structs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::decode::level::{Gatherer, Options};
use crate::decode::math::{D3, DQ, Xf};
use crate::export::sanitize;
use crate::props::Value;
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// v2: castle wing / interior bounds from the content's LevelBounds (volumes as fallback).
/// v3: Hogsmeade sets, far tiles, portal graph, DungeonEntrances.
/// v4: World Composition tree; Hogsmeade non-exterior sets are interiors.
/// v5: far-foliage regions (`ff_<tile>`).
/// v6: far-foliage types resolved through the manager's components (`StaticMesh`).
/// v7: STREAM umaps placed through streamer hints (two discovery passes).
/// v8: seasonal dependents / seasonal proxies per region (M4d).
/// v9: holiday decoration levels attached by name (`placement_like`).
/// v10: portal front/back room membership also tested against castle_wing/town regions (not
/// just interior/town_interior), and computed for `door` portals too, not only `ak_portal`
/// (M4a room graph: castle exterior wings and doorways now resolve to a room, not "exterior").
/// v11: shell regions carry their `AvaShellVolumeSet` (trigger volumes in `streaming`) and the
/// set's intersection volume (`hl.intersect`): the client's shell swap (docs/research/hl-lod-system.md).
/// v12: overland `<level>_Tech` maps attached to their region as `objects_only` (Merlin Trials,
/// Lumos glowbugs, moths, Accio rings reach the objects layer).
/// v13: every World Composition layer with drawable content becomes a region (asset-gap audit,
/// docs/design/asset-gaps.md): tech levels (now geometry too, not `objects_only`), render splits,
/// lighting and VFX levels — e.g. Percival's Tower, Castle Saints, the goblin camp, the Quidditch
/// pitch towers, lamp posts; and exterior-flagged sets streaming an interior level (Owlery,
/// Underground Harbor) become interior regions.
/// v14: interior sets' unclassified levels (named without `_INT`, e.g. the Hufflepuff dormitories
/// `SUB_HufflepuffBasement_Dorms`) become interior regions.
/// v15: skipped lighting / FX levels no region holds join the skipping region (`adopt_orphans`).
/// v16: and skipped interior-tech levels (`SUB_Garden_Tech`, the bridges' / boathouse stairway's TECH).
/// v17: `meal` regions — HL's scheduled food levels `SUB_Meal_<meal>_<place>` (keyed by the level name,
/// placed like the level holding their `BP_MealManager_C`; streamed by the client's meal gate, never
/// collided; docs/design/ambient-life.md "Meals").
/// v18: v17 placed them at the manager's transform on top of that (100 m off): host placement only.
/// v19: plus each place's `SUB_Meal_Prep_<place>` (the schedule's Prep slot; not in `MealMaps`).
/// v20: HL vaults — every Overland vault hallway's `AvaStreamingVolumeComponent` instance of a
/// `Vault_*_STREAM` template becomes a placed `feature` region (`hl.vault`, [`Disc::discover_vaults`]);
/// before, the room behind every hallway was never streamed (owner 2026-10-15: the Cairn vault's
/// hallway ended in a void and the player fell out of the map).
/// v21: a separate world whose maps share a folder with others (`find_world_root`'s loose case,
/// e.g. Azkaban_Dungeon under `/Game/Environment/Azkaban/Maps`) also takes the levels its root
/// streams (`LevelStreaming*.WorldAsset`: Azkaban's `_Tech` with its PlayerStart, `_Light`,
/// `Azkaban_Render_1`, ...); before, only `<key>` / `Sub_<key>_*` were kept and Azkaban had no floor.
/// v22: dive-entered vaults stream only within [`VAULT_DIVE_RADIUS_M`] (`hl.dive`).
pub const INDEX_FORMAT: u32 = 22;
/// Vault rooms stream in detail within this of their bounds (m). HL streams one while the player is
/// inside its hallway's `AvaStreamingVolume` (a ~60×40×25 m half-extent box, hidden by the hallway's
/// L-turn); we load it from further out so it is resident and collidable well before the turn.
pub const VAULT_STREAM_RADIUS_M: f64 = 150.0;
/// A vault HL enters only by a dive whirlpool (`swim_teleports`: the 6 underwater vaults, 200–370 m
/// under the Overland): streamed only while inside its bounds — where the dive puts you; the dive's
/// own transit prefetch loads it. From the surface (RC39 render-151: the HN_AU Merlin-area one,
/// 14k instances, bounds 27 m from the open-world baseline spot) it streamed for nothing.
pub const VAULT_DIVE_RADIUS_M: f64 = 0.0;

/// Whether a dive whirlpool lands inside `bounds` (UE cm, +5 m): that vault is entered by diving.
fn dive_entered(bounds: (D3, D3), teleports: &[SwimTeleport]) -> bool {
    teleports.iter().any(|t| {
        let d = D3::new(t.dest[0], t.dest[1], t.dest[2]);
        d.x >= bounds.0.x - 500.0 && d.x <= bounds.1.x + 500.0 && d.y >= bounds.0.y - 500.0 && d.y <= bounds.1.y + 500.0 && d.z >= bounds.0.z - 500.0 && d.z <= bounds.1.z + 500.0
    })
}
const HW: &str = "/Game/Environment/Hogwarts";
const OL: &str = "/Game/Levels/Overland";
pub const DEFAULT_ORIGIN: [f64; 3] = [354430.0, -443246.0, -83000.0];
const DEFAULT_STREAM_RADIUS_M: f64 = 800.0;
const TILE_RADIUS_M: f64 = 3000.0;
const CASTLE_PAD_M: f64 = 400.0;
/// Seasonal dependent-level properties of a volume set and their season.
const SEASON_PROPS: [(&str, &str); 4] = [
    ("DependentFallLevelsToStream", "fall"),
    ("DependentWinterLevelsToStream", "winter"),
    ("DependentSpringLevelsToStream", "spring"),
    ("DependentSummerLevelsToStream", "summer"),
];

/// The holiday a seasonal level decorates (`christmas` / `halloween`), by name.
pub fn holiday_of(level: &str) -> Option<&'static str> {
    let n = level.rsplit('/').next().unwrap_or(level).to_lowercase();
    if n.contains("christmas") {
        Some("christmas")
    } else if n.contains("halloween") {
        Some("halloween")
    } else {
        None
    }
}

/// Pseudo source of a `farfoliage` region's detail tier: `farfoliage:<tile index>` into
/// [`WorldIndex::far_foliage`] (no umap: the instances come from the manager's data).
pub const FAR_FOLIAGE_SOURCE: &str = "farfoliage:";
/// `FarFoliage.MaxDrawRadius` at Epic scalability (3.25 km).
pub const FAR_FOLIAGE_RADIUS_M: f64 = 3250.0;

/// One trigger volume of a streaming set, in UE world space (cm).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Volume {
    pub name: String,
    /// box | sphere | capsule | convex
    pub shape: String,
    pub center: [f64; 3],
    /// UE quaternion (x, y, z, w).
    pub rotation: [f64; 4],
    /// Box half extents (scaled) / sphere radius in [0] / capsule (radius, half_height).
    pub size: [f64; 3],
    /// Convex hull points (world), for brush `TriggerVolume`s.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f64; 3]>,
    /// Per-volume overrides (`AvaStreamingVolumeComponent` / `AvaAssetStreamingVolumeComponent`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<String, serde_json::Value>,
}

/// One `AAvaLevelStreamingVolumeSet` (or asset/shell/tile-region set).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct StreamingSet {
    pub name: String,
    pub class: String,
    /// Umap holding the set.
    pub stream_umap: String,
    pub level_to_stream: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependents: Vec<String>,
    /// LevelLodToStream0/1/2.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lods: Vec<String>,
    /// Set-level serialized flags and scalars (bIsExterior, bPauseTileStreaming, AdditionalBoundsRadius, …).
    pub flags: BTreeMap<String, serde_json::Value>,
    /// Placement proxy world transform (UE): translation, quaternion, scale.
    pub placement: Option<([f64; 3], [f64; 4], [f64; 3])>,
    pub volumes: Vec<Volume>,
    /// `Dependent{Fall,Winter,Spring,Summer}LevelsToStream`: season (lowercase) → extra levels.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seasonal: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Region {
    pub key: String,
    /// global | shell | castle_wing | interior | overland_tile
    pub kind: String,
    pub always_loaded: bool,
    pub detail: Vec<String>,
    pub proxy: Vec<String>,
    pub proxy_lod2: Vec<String>,
    pub stream_radius_m: f64,
    /// UE cm AABB from HL's streaming data (volumes / LevelBounds), when known.
    pub bounds_ue: Option<([f64; 3], [f64; 3])>,
    pub hl: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Sets that stream this region's content (with their volumes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streaming: Vec<StreamingSet>,
    /// M4d: levels streamed only in a season (season → levels; holiday decorations included,
    /// see [`holiday_of`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seasonal: BTreeMap<String, Vec<String>>,
    /// M4d: per-season LOD proxies replacing `proxy` (Overland tiles: `<tile>_LOD1_<Season>`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seasonal_proxy: BTreeMap<String, Vec<String>>,
    /// Levels read only for the objects layer (overland `<level>_Tech` maps: Merlin Trials, Lumos
    /// glowbugs, moths, Accio rings — gameplay actors, no geometry drawn or collided).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects_only: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct WorldIndex {
    pub format: u32,
    pub build: String,
    pub origin_ue_cm: [f64; 3],
    pub regions: Vec<Region>,
    /// Level path (lowercased) → the umap whose volume set streams it (placement hints).
    pub streamer_of: BTreeMap<String, String>,
    /// Level (lowercase) → the level whose placement it takes (holiday decorations no set lists).
    #[serde(default)]
    pub placement_like: BTreeMap<String, String>,
    /// Room / portal / door graph nodes of the castle and town levels (M2.6 §1.4).
    #[serde(default)]
    pub portals: Vec<Portal>,
    /// `DungeonEntrances` rows from the game database: links to separate worlds (M2.6 §2.1).
    #[serde(default)]
    pub dungeon_entrances: Vec<serde_json::Value>,
    /// World Composition tile tree of the Overland (layers, distances, bounds, parents).
    #[serde(default)]
    pub wc_tiles: Vec<WcTile>,
    /// Far trees (`BP_DynamicFarFoliageManager.WorldFoliageData`, M2.6 §3.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub far_foliage: Option<FarFoliage>,
    /// v20: HL's dive transitions (`BP_WorldTeleport_Swimming`: a whirlpool in the water whose sphere
    /// sends a swimmer to its paired actor — how HL's 6 underwater vaults are entered and left).
    #[serde(default)]
    pub swim_teleports: Vec<SwimTeleport>,
    pub notes: Vec<String>,
    pub build_ms: f64,
}

/// One `BP_WorldTeleport_Swimming` actor (UE world space): entering `radius_cm` of `at` while
/// swimming moves the player to `dest` (its `Teleport Destination` actor's root +
/// `TeleportDestinationOffset`), behind HL's fade (`UseFadeInOut`).
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct SwimTeleport {
    /// `<level>:<actor>`.
    pub name: String,
    pub at: [f64; 3],
    pub radius_cm: f64,
    pub dest: [f64; 3],
    /// `UnderwaterVault - IsEntrance` (the surface whirlpool going down).
    pub entrance: bool,
    /// `StartActivated` (default true; HL opens the way back out after the vault's puzzle).
    pub start_activated: bool,
    /// `Location ID (Destination)` (`FT_DIVE_...`).
    pub location_id: String,
}

/// One World Composition tile (`FWorldTileInfo`) from the retail loose file
/// `Phoenix/Content/Data/WorldComposition/Game/Levels/Overland/DA_Overland.bin`
/// (cooked packages drop the tile infos; the game stages them as this file).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct WcTile {
    pub package: String,
    /// Tile position (UE cm).
    pub position: [i32; 3],
    /// UE AABB (cm) when valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<([f32; 3], [f32; 3])>,
    pub layer: String,
    /// Layer streaming distance (cm), before HL's `TileStreaming.LayerDistance.*` scalability overrides.
    pub streaming_distance_cm: i32,
    pub distance_streaming: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent: String,
    /// LOD relative streaming distances (cm).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lods: Vec<i32>,
    pub z_order: i32,
    /// HL extension (between the parent and the LOD list): two i32s, meaning unknown
    /// (0/1 values; e.g. (0,1) on 245 tiles).
    #[serde(default, skip_serializing_if = "is_zero2")]
    pub hl_flags: [i32; 2],
    /// HL extension: split sublevel short names (`CO_AA` → `CO_AA_Render`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub split_levels: Vec<String>,
    /// HL extension: the tile's LOD packages (`…LOD/CO_AA_LOD1`, `_LOD2`, seasonal variants).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lod_packages: Vec<String>,
    /// HL extension: trailing byte array (e.g. `01 01 00 00` on LOD'd tiles), raw.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hl_bytes: Vec<u8>,
}

fn is_zero2(a: &[i32; 2]) -> bool {
    a.iter().all(|x| *x == 0)
}

/// Parses a WorldComposition tile list: `i32 count`, then per tile `FString package` +
/// UE4.27 `FWorldTileInfo` (Position, Bounds, Layer{Name, Reserved0, Reserved1,
/// StreamingDistance, DistanceStreamingEnabled}, bHideInTileView, ParentTilePackageName,
/// [HL: 2 × i32], LODList[{RelativeStreamingDistance, 4 reserved}], ZOrder,
/// [HL: TArray<FString> split levels, TArray<FString> LOD packages, TArray<u8>]).
/// Layout verified by parsing all 2,275 retail entries to the exact end of the file.
pub fn parse_wc_tiles(b: &[u8]) -> Result<Vec<WcTile>> {
    let mut r = crate::reader::Reader::new(b);
    let n = r.count(40)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let package = r.fstring()?;
        let position = [r.i32()?, r.i32()?, r.i32()?];
        let (lo, hi, valid) = (r.vec3()?, r.vec3()?, r.u8()? != 0);
        let layer = r.fstring()?;
        r.skip(4 + 8)?;
        let streaming_distance_cm = r.i32()?;
        let distance_streaming = r.bool32()?;
        let _hide = r.bool32()?;
        let parent = r.fstring()?;
        let hl_flags = [r.i32()?, r.i32()?];
        let nl = r.count(20)?;
        let mut lods = Vec::with_capacity(nl);
        for _ in 0..nl {
            lods.push(r.i32()?);
            r.skip(16)?;
        }
        let z_order = r.i32()?;
        let mut strings = || -> Result<Vec<String>> { (0..r.count(4)?).map(|_| r.fstring()).collect() };
        let split_levels = strings()?;
        let lod_packages = strings()?;
        let n = r.count(1)?;
        let hl_bytes = r.take(n)?.to_vec();
        out.push(WcTile {
            package,
            position,
            bounds: valid.then_some((lo, hi)),
            layer,
            streaming_distance_cm,
            distance_streaming,
            parent,
            lods,
            z_order,
            hl_flags,
            split_levels,
            lod_packages,
            hl_bytes,
        });
    }
    anyhow::ensure!(r.remaining() == 0, "{} trailing bytes after {n} tiles", r.remaining());
    Ok(out)
}

/// HL's far-tree layer: per Overland tile, imposter tree placements drawn while that tile
/// is not loaded in detail (out to `FarFoliage.MaxDrawRadius`, 3.25 km at Epic).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct FarFoliage {
    /// Instance type index → (type object path, static mesh path when known).
    pub types: Vec<(String, Option<String>)>,
    pub tiles: Vec<FarFoliageTile>,
    pub total_instances: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct FarFoliageTile {
    /// The tile level (as serialized).
    pub level: String,
    /// UE world AABB (cm) when serialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<([f64; 3], [f64; 3])>,
    /// Flat, 8 per instance: x, y, z (UE cm, rounded), pitch, yaw, roll (degrees, 0.1),
    /// uniform scale (0.001), type index.
    pub instances: Vec<f32>,
}

/// A node of the room / portal graph, UE world space (cm).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Portal {
    /// `ak_portal` (AkAcousticPortal: a doorway), `ak_room` (AkSpatialAudioVolume with a room), `door` (ADoor actor).
    pub kind: String,
    pub name: String,
    pub class: String,
    /// Region whose content level holds it.
    pub region: String,
    pub level: String,
    pub center: [f64; 3],
    /// UE quaternion (x, y, z, w) of the actor root (portals face along its X axis).
    pub rotation: [f64; 4],
    /// World AABB of the brush (portals / rooms); empty for doors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aabb: Option<([f64; 3], [f64; 3])>,
    /// Regions whose streaming volumes contain the points 1 m in front of / behind the portal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub front: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub back: Vec<String>,
    /// Serialized scalars/flags (InitialState, DoorName, DoorID, DoorState, …).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub props: BTreeMap<String, serde_json::Value>,
}

impl Volume {
    /// Whether a UE world point lies inside the volume inflated by `pad` cm.
    pub fn contains(&self, p: [f64; 3], pad: f64) -> bool {
        let c = D3::new(self.center[0], self.center[1], self.center[2]);
        let q = DQ::new(self.rotation[0], self.rotation[1], self.rotation[2], self.rotation[3]);
        let local = q.conj().rotate(D3::new(p[0], p[1], p[2]).sub(c));
        match self.shape.as_str() {
            "box" => local.x.abs() <= self.size[0] + pad && local.y.abs() <= self.size[1] + pad && local.z.abs() <= self.size[2] + pad,
            "sphere" => local.len() <= self.size[0] + pad,
            "capsule" => {
                let seg = (self.size[1] - self.size[0]).max(0.0);
                let z = local.z.clamp(-seg, seg);
                D3::new(local.x, local.y, local.z - z).len() <= self.size[0] + pad
            }
            _ => {
                if self.points.is_empty() {
                    return false;
                }
                let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
                for q in &self.points {
                    lo = lo.min(D3::new(q[0], q[1], q[2]));
                    hi = hi.max(D3::new(q[0], q[1], q[2]));
                }
                (0..3).all(|i| p[i] >= lo.arr()[i] - pad && p[i] <= hi.arr()[i] + pad)
            }
        }
    }

    /// World AABB (UE cm) of the volume inflated by `pad` cm (exact for boxes).
    pub fn aabb(&self, pad: f64) -> ([f64; 3], [f64; 3]) {
        let q = DQ::new(self.rotation[0], self.rotation[1], self.rotation[2], self.rotation[3]);
        let c = self.center;
        let half = match self.shape.as_str() {
            "box" => {
                let (ax, ay, az) = (q.rotate(D3::new(self.size[0], 0.0, 0.0)), q.rotate(D3::new(0.0, self.size[1], 0.0)), q.rotate(D3::new(0.0, 0.0, self.size[2])));
                [ax.x.abs() + ay.x.abs() + az.x.abs(), ax.y.abs() + ay.y.abs() + az.y.abs(), ax.z.abs() + ay.z.abs() + az.z.abs()]
            }
            "sphere" => [self.size[0]; 3],
            "capsule" => [self.size[0].max(self.size[1]); 3],
            _ => {
                let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
                for p in &self.points {
                    for k in 0..3 {
                        lo[k] = lo[k].min(p[k] - pad);
                        hi[k] = hi[k].max(p[k] + pad);
                    }
                }
                return (lo, hi);
            }
        };
        ([c[0] - half[0] - pad, c[1] - half[1] - pad, c[2] - half[2] - pad], [c[0] + half[0] + pad, c[1] + half[1] + pad, c[2] + half[2] + pad])
    }
}

impl Region {
    /// A vault instance ([`Disc::discover_vaults`]): placed per region, not per level.
    pub fn is_vault(&self) -> bool {
        self.hl.get("vault").and_then(serde_json::Value::as_bool) == Some(true)
    }
    /// The instance placement (UE world) of a placed region — a town set or a vault — if it has one.
    pub fn instance_placement(&self) -> Option<Xf> {
        let (t, q, s) = self.streaming.first()?.placement?;
        Some(Xf { t: D3::new(t[0], t[1], t[2]), r: DQ::new(q[0], q[1], q[2], q[3]), s: D3::new(s[0], s[1], s[2]) })
    }
}

impl WorldIndex {
    /// Level (lowercase, no `.umap`) → every instance placement of the vault regions that stream it
    /// (one template level, many placements). Extractors that place a level's volumes once
    /// (`resolve_placement`) use these instead for the levels listed here.
    pub fn vault_placements(&self) -> HashMap<String, Vec<Xf>> {
        let mut out: HashMap<String, Vec<Xf>> = HashMap::new();
        for r in self.regions.iter().filter(|r| r.is_vault()) {
            let Some(x) = r.instance_placement() else { continue };
            for l in &r.detail {
                out.entry(l.trim_end_matches(".umap").to_lowercase()).or_default().push(x);
            }
        }
        out
    }

    pub fn region(&self, key: &str) -> Option<&Region> {
        self.regions.iter().find(|r| r.key.eq_ignore_ascii_case(key))
    }
    pub fn hints(&self) -> HashMap<String, String> {
        self.streamer_of.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

fn short(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)).then(|| &s[prefix.len()..])
}

/// Strips one trailing umap-type suffix (already-lowercased `s`), if present — see
/// `Disc::discover_holidays`'s sibling match.
fn strip_core_suffix(s: &str) -> &str {
    const SUFFIXES: [&str; 7] = ["_ext", "_int", "_tech", "_col", "_lighting", "_stream", "_master"];
    for suf in SUFFIXES {
        if let Some(stripped) = s.strip_suffix(suf) {
            return stripped;
        }
    }
    s
}

fn wing_key(stream_or_level: &str) -> String {
    let mut n = short(stream_or_level).to_owned();
    if n.len() >= 7 && n[n.len() - 7..].eq_ignore_ascii_case("_STREAM") {
        n.truncate(n.len() - 7);
    }
    let n = strip_ci(&n, "SUB_HW_").or_else(|| strip_ci(&n, "SUB_")).unwrap_or(&n).to_owned();
    format!("hw_{}", sanitize(&n).to_lowercase())
}

fn is_stream_level(path: &str) -> bool {
    short(path).to_lowercase().contains("stream")
}

/// `OPENHL_VAULTS=0`: world.json leaves out the vault regions (index v20) — the pre-2026-10-15
/// world, A/B / escape. Read by `export::world::write_world_json`, so it takes effect on the next
/// launch without rebuilding the index.
pub fn vaults_enabled() -> bool {
    std::env::var("OPENHL_VAULTS").map_or(true, |v| v != "0")
}

/// A vault template set's levels worth a tier: `LevelToStream` + dependents, minus navigation and
/// audio levels (nothing drawn or collided), each once.
fn vault_levels(lts: &str, dependents: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in std::iter::once(lts).chain(dependents.iter().map(String::as_str)) {
        let n = short(l).to_lowercase();
        if n.ends_with("_nav") || n.contains("audio") || out.iter().any(|o| o.eq_ignore_ascii_case(l)) {
            continue;
        }
        out.push(l.to_owned());
    }
    out
}

/// Farthest corner of `a` from box `b` (UE cm boxes), in metres.
fn farthest_corner_m(a: (D3, D3), b: (D3, D3)) -> f64 {
    let mut m: f64 = 0.0;
    for i in 0..8 {
        let c = D3::new(if i & 1 == 0 { a.0.x } else { a.1.x }, if i & 2 == 0 { a.0.y } else { a.1.y }, if i & 4 == 0 { a.0.z } else { a.1.z });
        let d = |v: f64, lo: f64, hi: f64| (lo - v).max(v - hi).max(0.0);
        m = m.max((d(c.x, b.0.x, b.1.x).powi(2) + d(c.y, b.0.y, b.1.y).powi(2) + d(c.z, b.0.z, b.1.z).powi(2)).sqrt() / 100.0);
    }
    m
}

/// A vault room's detail radius: [`VAULT_STREAM_RADIUS_M`], or more when HL's trigger reaches
/// further (its farthest corner + 30 m to load in).
fn vault_stream_radius(trigger_far_m: f64) -> f64 {
    VAULT_STREAM_RADIUS_M.max(trigger_far_m + 30.0)
}

/// Region key of a vault instance: `vault_<host region without its olf_/ol_ prefix>`, suffixed
/// `_2`, `_3`… when one host level streams several vaults.
fn vault_region_key(host_key: &str, used: &mut HashSet<String>) -> String {
    let base = format!("vault_{}", host_key.trim_start_matches("olf_").trim_start_matches("oli_").trim_start_matches("ol_"));
    let mut key = base.clone();
    let mut n = 1;
    while !used.insert(key.clone()) {
        n += 1;
        key = format!("{base}_{n}");
    }
    key
}

/// hlconv `Classify`.
fn classify(path: &str, set_is_exterior: bool) -> &'static str {
    let n = short(path).to_lowercase();
    let has_lod = n.as_bytes().windows(5).any(|w| &w[..4] == b"_lod" && w[4].is_ascii_digit());
    if n.contains("shadowcaster") {
        "shadowcaster"
    } else if has_lod {
        "lod"
    } else if n.contains("audio") {
        "audio"
    } else if n.contains("_nav") {
        "nav"
    } else if n.contains("pvr") {
        "pvr"
    } else if n.contains("lighting") {
        "lighting"
    } else if n.ends_with("_int") || n.contains("_int_") || n.ends_with("_interior") {
        "interior"
    } else if n.ends_with("_ext") || n.contains("_ext_") {
        "detail"
    } else if n.ends_with("_tech") || n.ends_with("_col") {
        if set_is_exterior { "detail" } else { "interior_tech" }
    } else if set_is_exterior {
        "detail"
    } else {
        "unclassified"
    }
}

fn wing_folder(path: &str) -> String {
    let Some(rest) = strip_ci(path, &format!("{HW}/")) else {
        return path[..path.rfind('/').unwrap_or(0)].to_owned();
    };
    match rest.find('/') {
        Some(i) => format!("{HW}/{}", &rest[..i]),
        None => HW.to_owned(),
    }
}

struct Disc<'p> {
    g: Gatherer<'p>,
    regions: Vec<Region>,
    by_key: HashMap<String, usize>,
    seen_content: HashSet<String>,
    seen_streams: HashSet<String>,
    notes: Vec<String>,
    streamer_of: BTreeMap<String, String>,
    sets_cache: HashMap<String, Vec<(ObjRef, Arc<Object>, String)>>,
    /// Level (lowercase) → a level whose placement it shares (holiday decorations).
    placement_like: BTreeMap<String, String>,
    /// All sets read, by stream umap (for interiors and streaming blocks).
    set_infos: HashMap<(String, String), StreamingSet>,
    /// v20: HL's dive transitions found in the host levels ([`Disc::discover_vaults`]).
    swim_teleports: Vec<SwimTeleport>,
}

fn soft_of(o: &Object, prop: &str) -> Option<String> {
    let p = o.props.soft(prop)?;
    let p = p.split('.').next().unwrap_or(p);
    (!p.is_empty() && p != "None").then(|| p.to_owned())
}

fn softs_of(o: &Object, prop: &str) -> Vec<String> {
    o.props
        .array(prop)
        .unwrap_or(&[])
        .iter()
        .filter_map(|v| v.as_soft())
        .map(|p| p.split('.').next().unwrap_or(p).to_owned())
        .filter(|p| !p.is_empty() && p != "None")
        .collect()
}

fn f32_of(o: &Object, prop: &str) -> Option<f64> {
    o.props.f32(prop).map(|x| x as f64)
}

/// Serialized scalars/flags worth exposing (whatever is present on the object).
fn flags_of(props: &crate::props::Properties) -> BTreeMap<String, serde_json::Value> {
    let mut m = BTreeMap::new();
    for p in &props.0 {
        let v = match &p.value {
            Value::Bool(b) => serde_json::json!(b),
            Value::Float(f) => serde_json::json!(f),
            Value::Int(i) => serde_json::json!(i),
            Value::Byte(b) => serde_json::json!(b),
            Value::Name(n) if p.name != "VolumeLoadIdentifier" && !p.name.starts_with('b') && !n.contains("::") => continue,
            Value::Name(n) => serde_json::json!(n),
            Value::Array(a) if p.name == "LevelLODDistances" => serde_json::json!(a.iter().filter_map(Value::as_f32).collect::<Vec<_>>()),
            _ => continue,
        };
        m.insert(p.name.clone(), v);
    }
    m
}

impl<'p> Disc<'p> {
    fn region(&mut self, key: &str, kind: &str) -> &mut Region {
        let i = *self.by_key.entry(key.to_owned()).or_insert_with(|| {
            self.regions.push(Region { key: key.to_owned(), kind: kind.to_owned(), stream_radius_m: DEFAULT_STREAM_RADIUS_M, hl: serde_json::json!({}), ..Default::default() });
            self.regions.len() - 1
        });
        &mut self.regions[i]
    }

    fn volume_sets(&mut self, umap: &str) -> Vec<(ObjRef, Arc<Object>, String)> {
        if let Some(v) = self.sets_cache.get(&umap.to_lowercase()) {
            return v.clone();
        }
        let mut out = vec![];
        if let Ok(h) = self.g.p.header_by_path(umap) {
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.is_template() || e.data_offset == u64::MAX {
                    continue;
                }
                let cls = self.g.p.class_name(&h, i);
                if !cls.ends_with("VolumeSet") {
                    continue;
                }
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                if let Some(o) = self.g.obj(r) {
                    out.push((r, o, cls));
                }
            }
        }
        self.sets_cache.insert(umap.to_lowercase(), out.clone());
        out
    }

    /// Set info with placed trigger volumes (cached per (umap, set)).
    fn set_info(&mut self, stream_umap: &str, set: ObjRef, o: &Object, class: &str) -> StreamingSet {
        let key = (stream_umap.to_lowercase(), o.name().to_owned());
        if let Some(s) = self.set_infos.get(&key) {
            return s.clone();
        }
        let placement = self.g.resolve_placement(stream_umap, 0);
        let mut s = StreamingSet {
            name: o.name().to_owned(),
            class: class.to_owned(),
            stream_umap: stream_umap.to_owned(),
            level_to_stream: soft_of(o, "LevelToStream"),
            dependents: softs_of(o, "DependentLevelsToStream"),
            lods: ["LevelLodToStream0", "LevelLodToStream1", "LevelLodToStream2"].iter().filter_map(|p| soft_of(o, p)).collect(),
            flags: flags_of(&o.props),
            seasonal: SEASON_PROPS.iter().filter_map(|(prop, season)| { let l = softs_of(o, prop); (!l.is_empty()).then(|| (season.to_string(), l)) }).collect(),
            ..Default::default()
        };
        // Placement proxy (world): the set's LevelPlacementActor root, composed with the STREAM level's placement.
        if let Some(actor) = self.g.prop_obj(set, "LevelPlacementActor").filter(|a| matches!(a, ObjRef::Export { .. }))
            && let Some(root) = self.g.prop_obj(actor, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }))
            && self.g.obj(root).is_some()
        {
            let x = Xf::compose(self.g.component_level_xf(root, 0), placement);
            s.placement = Some((x.t.arr(), [x.r.x, x.r.y, x.r.z, x.r.w], x.s.arr()));
        }
        // Trigger volumes: shape components attached to the set's root component.
        if let Some(root) = self.g.prop_obj(set, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }))
            && let ObjRef::Export { pkg, .. } = set
            && let Ok(h) = self.g.p.header(pkg)
        {
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.is_template() || e.data_offset == u64::MAX {
                    continue;
                }
                let chain = self.g.p.class_chain(&h, i);
                let shape = if chain.iter().any(|c| c == "BoxComponent") {
                    "box"
                } else if chain.iter().any(|c| c == "SphereComponent") {
                    "sphere"
                } else if chain.iter().any(|c| c == "CapsuleComponent") {
                    "capsule"
                } else if chain.iter().any(|c| c == "BrushComponent") {
                    "convex"
                } else {
                    continue;
                };
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                if self.g.prop_obj(r, "AttachParent") != Some(root) {
                    continue;
                }
                let actor = self.g.p.resolve(&h, e.outer);
                let name = self.g.p.obj_name(actor).unwrap_or_else(|| e.name.clone());
                let mut v = self.shape_volume(r, shape, placement, name);
                // Per-volume streaming components on the same actor.
                for j in 0..h.exports.len() {
                    let ej = &h.exports[j];
                    if ej.outer != e.outer || ej.is_template() {
                        continue;
                    }
                    let cls = self.g.p.class_name(&h, j);
                    if cls == "AvaStreamingVolumeComponent" || cls == "AvaAssetStreamingVolumeComponent" {
                        if let Some(c) = self.g.obj(ObjRef::Export { pkg: h.id, index: j as u32 }) {
                            v.flags.extend(flags_of(&c.props));
                        }
                        v.flags.insert("component".into(), serde_json::json!(cls));
                    }
                }
                s.volumes.push(v);
            }
        }
        self.set_infos.insert(key, s.clone());
        s
    }

    /// A trigger shape component (`shape`: box | sphere | capsule | convex) in UE world space.
    fn shape_volume(&mut self, r: ObjRef, shape: &str, placement: Xf, name: String) -> Volume {
        let w = Xf::compose(self.g.component_level_xf(r, 0), placement);
        let mut v = Volume { name, shape: shape.to_owned(), center: w.t.arr(), rotation: [w.r.x, w.r.y, w.r.z, w.r.w], ..Default::default() };
        let s3 = w.s;
        match shape {
            "box" => {
                let ext = self.g.prop(r, "BoxExtent", |_, v| v.as_vector()).unwrap_or([32.0; 3]);
                v.size = [ext[0] as f64 * s3.x.abs(), ext[1] as f64 * s3.y.abs(), ext[2] as f64 * s3.z.abs()];
            }
            "sphere" => {
                let rad = self.g.prop_f32(r, "SphereRadius").unwrap_or(32.0) as f64;
                v.size = [rad * s3.max_abs(), 0.0, 0.0];
            }
            "capsule" => {
                let rad = self.g.prop_f32(r, "CapsuleRadius").unwrap_or(22.0) as f64;
                let hh = self.g.prop_f32(r, "CapsuleHalfHeight").unwrap_or(44.0) as f64;
                v.size = [rad * s3.x.abs().max(s3.y.abs()), hh * s3.z.abs(), 0.0];
            }
            _ => {
                // Brush: BrushBodySetup.AggGeom convex hulls.
                if let Some(bs) = self.g.prop_obj(r, "BrushBodySetup").and_then(|b| self.g.obj(b))
                    && let Some(agg) = bs.props.strukt("AggGeom")
                {
                    for cv in agg.array("ConvexElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                        for p in cv.array("VertexData").unwrap_or(&[]).iter().filter_map(Value::as_vector) {
                            v.points.push(w.apply(D3::from_f32(p)).arr());
                        }
                    }
                }
            }
        }
        v
    }

    /// A shell set's `VolumeToIntersectAgainsStreamingVolumes` (a trigger actor): its shape in
    /// UE world space. HL disables the streaming volumes that intersect it while the player is
    /// outside the shell volume (`UAvaStreamingManager::DisableVolumes`), so the shell stands in
    /// for the levels inside.
    fn shell_intersect_volume(&mut self, set: ObjRef, umap: &str) -> Option<Volume> {
        let actor = self.g.prop_obj(set, "VolumeToIntersectAgainsStreamingVolumes").filter(|a| matches!(a, ObjRef::Export { .. }))?;
        let root = self.g.prop_obj(actor, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }))?;
        let chain = self.g.class_chain(root);
        let shape = if chain.iter().any(|c| c == "BoxComponent") {
            "box"
        } else if chain.iter().any(|c| c == "SphereComponent") {
            "sphere"
        } else if chain.iter().any(|c| c == "CapsuleComponent") {
            "capsule"
        } else if chain.iter().any(|c| c == "BrushComponent") {
            "convex"
        } else {
            return None;
        };
        let placement = self.g.resolve_placement(umap, 0);
        let name = match actor {
            ObjRef::Export { pkg, index } => self.g.p.header(pkg).ok().and_then(|h| h.exports.get(index as usize).map(|e| e.name.clone())).unwrap_or_default(),
            _ => String::new(),
        };
        Some(self.shape_volume(root, shape, placement, name))
    }

    fn discover_shell_global(&mut self) {
        let shell_sets: Vec<_> = self.volume_sets(&format!("{HW}/Hogwarts")).into_iter().filter(|s| s.2 == "AvaShellVolumeSet").collect();
        let shell = self.region("shell", "shell");
        shell.always_loaded = true;
        shell.stream_radius_m = 0.0;
        shell.detail.push(format!("{HW}/HogwartsLOD/Hogwarts_LOD_Unified"));
        let umap = format!("{HW}/Hogwarts");
        for (sr, o, cls) in shell_sets {
            // v11: the shell's trigger volumes and its intersection volume (areas: shell swap).
            let info = self.set_info(&umap, sr, &o, &cls);
            let intersect = self.shell_intersect_volume(sr, &umap);
            let shell = self.region("shell", "shell");
            shell.hl["set"] = serde_json::json!(o.name());
            if let Some(abr) = f32_of(&o, "AdditionalBoundsRadius") {
                shell.hl["additional_bounds_radius_m"] = serde_json::json!(abr / 100.0);
            }
            if let Some(v) = intersect {
                shell.hl["intersect"] = serde_json::to_value(v).unwrap_or_default();
            }
            shell.streaming.push(info);
        }
        for (key, name) in [("global_sky", "Overland_Global_Sky"), ("global_water", "Overland_Global_Water"), ("global_vista", "Overland_Global_Vista"), ("global_farfoliage", "Overland_Global_FarFoliage")] {
            let g = self.region(key, "global");
            g.always_loaded = true;
            g.stream_radius_m = 0.0;
            g.detail.push(format!("{OL}/{name}"));
        }
    }

    fn discover_castle(&mut self) {
        let lv = format!("{HW}/Hogwarts_Levels");
        for (_, o, cls) in self.volume_sets(&lv) {
            if cls != "AvaLevelStreamingVolumeSet" {
                continue;
            }
            let abr = f32_of(&o, "AdditionalBoundsRadius").unwrap_or(0.0);
            let dabr = f32_of(&o, "DependentLevelAdditionalBoundsRadius").unwrap_or(0.0);
            let lts = soft_of(&o, "LevelToStream");
            let deps = softs_of(&o, "DependentLevelsToStream");
            if let Some(l) = &lts {
                self.streamer_of.entry(l.to_lowercase()).or_insert_with(|| lv.clone());
            }
            for d in &deps {
                self.streamer_of.entry(d.to_lowercase()).or_insert_with(|| lv.clone());
            }
            if let Some(l) = lts {
                let r = if abr > 0.0 { abr / 100.0 } else { DEFAULT_STREAM_RADIUS_M };
                self.visit_stream(&l, r, &format!("Hogwarts_Levels.{}.LevelToStream", o.name()));
            }
            for d in deps {
                let r = if dabr > 0.0 { dabr / 100.0 } else if abr > 0.0 { abr / 100.0 } else { DEFAULT_STREAM_RADIUS_M };
                self.visit_stream(&d, r, &format!("Hogwarts_Levels.{}.DependentLevelsToStream", o.name()));
            }
        }
        // STREAM umaps no set reaches (reported, not guessed).
        let unreached: Vec<String> = self
            .g
            .p
            .packages()
            .filter(|(_, p, m)| *m && strip_ci(p, &format!("{HW}/")).is_some() && p.to_lowercase().ends_with("_stream"))
            .map(|(_, p, _)| p.to_owned())
            .filter(|p| !self.seen_streams.contains(&p.to_lowercase()))
            .collect();
        for u in unreached {
            self.notes.push(format!("{u}: not streamed by any AvaLevelStreamingVolumeSet reachable from Hogwarts_Levels"));
        }
    }

    fn visit_stream(&mut self, stream: &str, radius_m: f64, via: &str) {
        if !self.seen_streams.insert(stream.to_lowercase()) {
            return;
        }
        let is_global = short(stream).eq_ignore_ascii_case("Hogwarts_Global_STREAM");
        let sets: Vec<_> = self.volume_sets(stream).into_iter().filter(|s| s.2 == "AvaLevelStreamingVolumeSet").collect();
        if sets.is_empty() && self.g.p.package_id(stream).is_none() {
            self.notes.push(format!("{stream}: package not found"));
            return;
        }
        for (sr, o, cls) in sets {
            let exterior = o.props.bool("bIsExterior").unwrap_or(false);
            let abr = f32_of(&o, "AdditionalBoundsRadius").unwrap_or(0.0);
            let lod_dist: Option<Vec<f64>> = o.props.array("LevelLODDistances").map(|a| a.iter().filter_map(Value::as_f32).map(|x| x as f64 / 100.0).collect());
            let mut content = vec![];
            if let Some(l) = soft_of(&o, "LevelToStream") {
                content.push(l);
            }
            content.extend(softs_of(&o, "DependentLevelsToStream"));
            let seasonal: Vec<(String, &str)> = ["DependentFallLevelsToStream", "DependentWinterLevelsToStream", "DependentSpringLevelsToStream", "DependentSummerLevelsToStream"]
                .iter()
                .flat_map(|p| softs_of(&o, p).into_iter().map(move |x| (x, *p)))
                .collect();
            let info = self.set_info(stream, sr, &o, &cls);
            let mut set_has_detail = false;
            for lvl in &content {
                self.streamer_of.entry(lvl.to_lowercase()).or_insert_with(|| stream.to_owned());
                if is_stream_level(lvl) {
                    self.visit_stream(lvl, radius_m, &format!("{}.{}", short(stream), o.name()));
                    continue;
                }
                let key = if is_global { wing_key(lvl) } else { wing_key(stream) };
                let cls = classify(lvl, exterior);
                let first_seen = self.seen_content.insert(lvl.to_lowercase());
                let r = self.region(&key, "castle_wing");
                if !first_seen {
                    r.skipped.push(format!("{lvl} (already in another region)"));
                    continue;
                }
                if cls == "detail" {
                    set_has_detail = true;
                    r.detail.push(lvl.clone());
                    r.stream_radius_m = radius_m;
                    if r.hl.get("stream_umap").is_none() {
                        r.hl["stream_umap"] = serde_json::json!(stream);
                        r.hl["via"] = serde_json::json!(via);
                    }
                    let sets = r.hl.as_object_mut().unwrap().entry("sets").or_insert_with(|| serde_json::json!({}));
                    sets[o.name()] = serde_json::json!({
                        "level": short(lvl),
                        "additional_bounds_radius_m": if abr > 0.0 { Some(abr / 100.0) } else { None },
                        "level_lod_distances_m": lod_dist,
                        "is_exterior": exterior,
                    });
                    if !r.streaming.iter().any(|s| s.name == info.name && s.stream_umap == info.stream_umap) {
                        r.streaming.push(info.clone());
                    }
                } else {
                    r.skipped.push(format!("{lvl} ({cls})"));
                }
            }
            for (s, prop) in &seasonal {
                let key = if is_global { wing_key(s) } else { wing_key(stream) };
                if let Some(&i) = self.by_key.get(&key) {
                    self.regions[i].skipped.push(format!("{s} (seasonal {prop})"));
                    let season = SEASON_PROPS.iter().find(|x| x.0 == *prop).map_or("?", |x| x.1).to_owned();
                    let list = self.regions[i].seasonal.entry(season).or_default();
                    if !list.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                        list.push(s.clone());
                    }
                }
            }
            if content.is_empty() || is_global || !set_has_detail {
                continue;
            }
            let folder = wing_folder(&content[0]);
            let rk = wing_key(stream);
            let Some(&ri) = self.by_key.get(&rk) else { continue };
            let l1 = soft_of(&o, "LevelLodToStream0").filter(|l| wing_folder(l).eq_ignore_ascii_case(&folder));
            if let Some(l1) = &l1
                && !self.regions[ri].proxy.iter().any(|x| x.eq_ignore_ascii_case(l1))
            {
                self.regions[ri].proxy.push(l1.clone());
                self.streamer_of.entry(l1.to_lowercase()).or_insert_with(|| stream.to_owned());
            }
            if let Some(l2) = soft_of(&o, "LevelLodToStream1").filter(|l| wing_folder(l).eq_ignore_ascii_case(&folder))
                && !self.regions[ri].proxy_lod2.iter().any(|x| x.eq_ignore_ascii_case(&l2))
            {
                self.regions[ri].proxy_lod2.push(l2.clone());
                self.streamer_of.entry(l2.to_lowercase()).or_insert_with(|| stream.to_owned());
                let l1_ext = l1.as_ref().is_some_and(|l| short(l).to_lowercase().contains("_ext"));
                if !l1_ext && short(&l2).to_lowercase().contains("_ext") && !self.regions[ri].proxy.iter().any(|x| x.eq_ignore_ascii_case(&l2)) {
                    self.regions[ri].proxy.push(l2);
                }
            }
        }
    }

    /// Castle interiors (M2.6): every non-exterior set seen in the castle STREAM levels.
    fn discover_interiors(&mut self) {
        let mut sets: Vec<StreamingSet> = self.set_infos.values().cloned().collect();
        sets.sort_by_key(|s| (s.stream_umap.to_lowercase(), s.name.clone()));
        let claimed: HashSet<String> = self.regions.iter().flat_map(|r| r.detail.iter()).map(|l| l.to_lowercase()).collect();
        for s in sets {
            if s.class != "AvaLevelStreamingVolumeSet" {
                continue;
            }
            let Some(lts) = s.level_to_stream.clone() else { continue };
            let exterior_set = s.flags.get("bIsExterior").and_then(|v| v.as_bool()).unwrap_or(false);
            // Interior sets may stream a level named without `_INT` (the Hufflepuff dormitories,
            // `SUB_HufflepuffBasement_Dorms`): unclassified levels of non-exterior sets count too.
            let class = classify(&lts, false);
            if is_stream_level(&lts) || !(class == "interior" || (class == "unclassified" && !exterior_set && !claimed.contains(&lts.to_lowercase()))) {
                continue;
            }
            // Exterior-flagged sets streaming an interior level (the Owlery's and the Underground
            // Harbor's `_INT`, `bExemptFromInteriorExteriorCulling`): the wing skips the level as an
            // interior, so it is an interior region here unless a region already holds it
            // (docs/design/asset-gaps.md).
            if s.flags.get("bIsExterior").and_then(|v| v.as_bool()).unwrap_or(false) && claimed.contains(&lts.to_lowercase()) {
                continue;
            }
            let key = format!("hwi_{}", sanitize(strip_ci(short(&lts), "SUB_").unwrap_or(short(&lts))).to_lowercase());
            let mut detail = vec![lts.clone()];
            let mut skipped = vec![];
            for d in &s.dependents {
                match classify(d, false) {
                    "interior" | "interior_tech" | "lighting" | "unclassified" => detail.push(d.clone()),
                    c => skipped.push(format!("{d} ({c})")),
                }
            }
            for l in detail.iter().chain(s.lods.iter()) {
                self.streamer_of.entry(l.to_lowercase()).or_insert_with(|| s.stream_umap.clone());
            }
            let r = self.region(&key, "interior");
            if !r.detail.is_empty() {
                r.streaming.push(s);
                continue;
            }
            r.detail = detail;
            r.skipped = skipped;
            r.proxy = s.lods.first().cloned().into_iter().collect();
            r.seasonal = s.seasonal.clone();
            r.stream_radius_m = 0.0;
            r.hl = serde_json::json!({"stream_umap": s.stream_umap, "set": s.name});
            r.streaming.push(s);
        }
    }

    fn discover_tiles(&mut self) {
        let lv = format!("{HW}/Hogwarts_Levels");
        let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
        for (_, o, _) in self.volume_sets(&lv) {
            if soft_of(&o, "LevelToStream").is_none() {
                continue;
            }
            let Some(actor) = o.props.object("LevelPlacementActor").map(|i| o.resolve(self.g.p, i)).and_then(|a| self.g.obj(a)) else { continue };
            let Some(root) = actor.props.object("RootComponent").map(|i| actor.resolve(self.g.p, i)).and_then(|r| self.g.obj(r)) else { continue };
            let p = root.props.vector("RelativeLocation").map_or(D3::ZERO, D3::from_f32);
            if p.x == 0.0 && p.y == 0.0 {
                continue;
            }
            lo = lo.min(p);
            hi = hi.max(p);
        }
        if lo.x > hi.x {
            self.notes.push("no castle placement proxies found; tiles skipped".into());
            return;
        }
        let pad = D3::new(CASTLE_PAD_M * 100.0, CASTLE_PAD_M * 100.0, CASTLE_PAD_M * 100.0);
        let (lo, hi) = (lo.sub(pad), hi.add(pad));
        let mut tiles: Vec<String> = self
            .g
            .p
            .packages()
            .filter(|(_, _, m)| *m)
            .filter_map(|(_, p, _)| {
                let t = strip_ci(p, &format!("{OL}/HOG/"))?;
                let b = t.as_bytes();
                (b.len() == 5 && b[2] == b'_' && b.iter().enumerate().all(|(i, c)| i == 2 || c.is_ascii_alphabetic())).then(|| t.to_uppercase())
            })
            .collect();
        tiles.sort();
        tiles.dedup();
        let mut near = vec![];
        for tile in &tiles {
            let Some((bmin, bmax)) = self.level_bounds(&format!("{OL}/HOG/{tile}")) else {
                self.notes.push(format!("{tile}: no LevelBounds"));
                continue;
            };
            let dx = (lo.x - bmax.x).max(bmin.x - hi.x).max(0.0);
            let dy = (lo.y - bmax.y).max(bmin.y - hi.y).max(0.0);
            let d = (dx * dx + dy * dy).sqrt() / 100.0;
            // Every tile (M2.6: the far ones too); those beyond TILE_RADIUS_M are marked `far`.
            near.push((tile.clone(), (bmin, bmax), d));
        }
        let n_near = near.iter().filter(|t| t.2 <= TILE_RADIUS_M).count();
        self.notes.push(format!("tiles_total {}, tiles_within_{}m {n_near}, far {}", tiles.len(), TILE_RADIUS_M, near.len() - n_near));
        near.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
        for (tile, (bmin, bmax), d) in near {
            let umap = format!("{OL}/HOG/{tile}");
            let render = format!("{OL}/SubLevels/{tile}_Render");
            let lod1 = format!("{OL}/HOG/{tile}LOD/{tile}_LOD1");
            let lod2 = format!("{OL}/HOG/{tile}LOD/{tile}_LOD2");
            let exists = |p: &str| self.g.p.package_id(p).is_some_and(|id| self.g.p.is_map(id));
            let (has_render, has_l1, has_l2) = (exists(&render), exists(&lod1), exists(&lod2));
            let r = self.region(&format!("ol_{}", tile.to_lowercase()), "overland_tile");
            r.detail.push(umap);
            if has_render {
                r.detail.push(render);
            }
            if has_l1 {
                r.proxy.push(lod1);
            }
            if has_l2 {
                r.proxy_lod2.push(lod2);
            }
            r.stream_radius_m = DEFAULT_STREAM_RADIUS_M;
            r.bounds_ue = Some((bmin.arr(), bmax.arr()));
            r.hl = serde_json::json!({"level_bounds_ue_cm": {"min": bmin.arr(), "max": bmax.arr()}, "distance_to_castle_m": d.round(), "far": d > TILE_RADIUS_M});
        }
    }

    /// `ALevelBounds`: BoxComponent under an actor named LevelBounds*: (center ± |scale| / 2).
    fn level_bounds(&mut self, umap: &str) -> Option<(D3, D3)> {
        let h = self.g.p.header_by_path(umap).ok()?;
        for i in 0..h.exports.len() {
            if self.g.p.class_name(&h, i) != "BoxComponent" {
                continue;
            }
            let outer = self.g.p.resolve(&h, h.exports[i].outer);
            if !self.g.p.obj_name(outer).is_some_and(|n| n.starts_with("LevelBounds")) {
                continue;
            }
            let o = self.g.obj(ObjRef::Export { pkg: h.id, index: i as u32 })?;
            let c = D3::from_f32(o.props.vector("RelativeLocation")?);
            let s = o.props.vector("RelativeScale3D")?;
            let half = D3::new(s[0].abs() as f64, s[1].abs() as f64, s[2].abs() as f64).scale(0.5);
            return Some((c.sub(half), c.add(half)));
        }
        None
    }

    /// Level-frame AABB of a level's static mesh component origins, padded by 5 m (no mesh
    /// loads: an approximation of the content bounds for levels without `LevelBounds`).
    fn component_bounds(&mut self, umap: &str) -> Option<(D3, D3)> {
        let h = self.g.p.header_by_path(umap).ok()?;
        let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX || !self.g.p.class_chain(&h, i).iter().any(|c| c == "StaticMeshComponent") {
                continue;
            }
            let t = self.g.component_level_xf(ObjRef::Export { pkg: h.id, index: i as u32 }, 0).t;
            lo = lo.min(t);
            hi = hi.max(t);
        }
        let pad = D3::new(500.0, 500.0, 500.0);
        (lo.x <= hi.x).then(|| (lo.sub(pad), hi.add(pad)))
    }

    /// Region bounds (castle wings / interiors): the content's `LevelBounds` actors (union over
    /// the detail umaps, like hlconv's content bounds) when present, else the sets' placed
    /// trigger volumes (which are padded camera zones, so they stream far more).
/// HL's scheduled food (docs/design/ambient-life.md "Meals"): each `BP_MealManager_C` lists its
    /// `SUB_Meal_<meal>_<place>` levels in `MealMaps` and loads the current meal's as a level
    /// instance. Each becomes a `meal` region keyed by the level name (the client's meal gate
    /// streams it only while its meal is on; it never collides), placed like the level that holds
    /// the manager (the `streaming` set's placement, applied like a town set's) and bounded by
    /// that room.
    fn discover_meals(&mut self) {
        fn softs(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::SoftObject { path, .. } => out.push(path.split('.').next().unwrap_or(path).to_owned()),
                Value::Array(a) => a.iter().for_each(|x| softs(x, out)),
                Value::Map(m) => m.iter().for_each(|(k, x)| {
                    softs(k, out);
                    softs(x, out);
                }),
                Value::Struct { props, .. } => props.0.iter().for_each(|p| softs(&p.value, out)),
                _ => {}
            }
        }
        let hosts: Vec<(usize, String)> = self
            .regions
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r.kind.as_str(), "interior" | "castle_wing"))
            .flat_map(|(i, r)| r.detail.iter().map(move |l| (i, l.clone())))
            .collect();
        let mut n = 0;
        for (ri, host) in hosts {
            let Ok(h) = self.g.p.header_by_path(&host) else { continue };
            for i in 0..h.exports.len() {
                if h.exports[i].is_template() || self.g.p.class_name(&h, i) != "BP_MealManager_C" {
                    continue;
                }
                let actor = ObjRef::Export { pkg: h.id, index: i as u32 };
                let Some(o) = self.g.obj(actor) else { continue };
                let mut levels = vec![];
                if let Some(v) = o.props.get("MealMaps") {
                    softs(v, &mut levels);
                }
                levels.retain(|l| short(l).to_lowercase().starts_with("sub_meal_"));
                // The schedule's `Prep` slot (`SUB_Meal_Prep_<place>`) isn't in `MealMaps`: add each
                // place's Prep level from the same folder when the install has it.
                let preps: Vec<String> = levels
                    .iter()
                    .filter_map(|l| {
                        let (dir, name) = l.rsplit_once('/')?;
                        let place = name.rsplit('_').next()?;
                        let prep = format!("{dir}/SUB_Meal_Prep_{place}");
                        self.g.p.package_id(&prep).is_some_and(|id| self.g.p.is_map(id)).then_some(prep)
                    })
                    .collect();
                levels.extend(preps);
                levels.sort();
                levels.dedup();
                // The meal levels are authored in the host level's frame (checked: the Great Hall's lunch
                // lands on the tables; composing the manager's own transform put it 100 m off).
                let xf = self.g.resolve_placement(&h.path, 0);
                let bounds = self.regions[ri].bounds_ue;
                let name = h.exports[i].name.clone();
                for l in levels {
                    let key = short(&l).to_lowercase();
                    if self.by_key.contains_key(&key) {
                        continue;
                    }
                    let r = self.region(&key, "meal");
                    r.detail = vec![l.clone()];
                    r.stream_radius_m = 60.0;
                    r.bounds_ue = bounds;
                    r.hl = serde_json::json!({"meal_manager": name, "host": h.path});
                    r.streaming.push(StreamingSet {
                        name: name.clone(),
                        class: "BP_MealManager_C".into(),
                        stream_umap: h.path.clone(),
                        level_to_stream: Some(l.clone()),
                        placement: Some((xf.t.arr(), [xf.r.x, xf.r.y, xf.r.z, xf.r.w], xf.s.arr())),
                        ..Default::default()
                    });
                    n += 1;
                }
            }
        }
        self.notes.push(format!("meals: {n} scheduled-food levels"));
    }

    /// HL's vaults (docs/research/area-streaming.md §2.3). An Overland vault hallway level
    /// (`*_Feature_VaultHallway{CairnL,CastleR,CaveL,GoblinR}_NN`) holds a `BP_OL_Vault` whose
    /// `AvaStreamingVolumeComponent` streams a vault template (`Vault_<Type>_<X>_STREAM`) as a level
    /// instance at its `LevelPlacementActor` (the vault actor itself, at its `VaultLocations` row).
    /// The template's one `AvaLevelStreamingVolumeSet` streams the room (`Vault_*_Main`), its puzzle
    /// parts, its lighting (render settings, height fog, global-lighting and inside volumes, lights)
    /// and the hallway's inner half (`Vault_Hallway*_Inside*`), placed by the set's own placement
    /// actor inside the template. Each instance becomes one `feature` region (`hl.vault`) placed
    /// like a town set (`instanced_placement`, applied by `export::world::RtWorld::ensure_tier`),
    /// detail-streamed by distance ([`VAULT_STREAM_RADIUS_M`]) and collided like any feature.
    fn discover_vaults(&mut self) {
        let hosts: Vec<(String, String)> = self
            .regions
            .iter()
            .filter(|r| matches!(r.kind.as_str(), "feature" | "overland_tile" | "overland_interior") && r.hl.get("vault").is_none())
            .flat_map(|r| r.detail.iter().map(|l| (r.key.clone(), l.trim_end_matches(".umap").to_owned())))
            .collect();
        let mut used: HashSet<String> = self.regions.iter().map(|r| r.key.clone()).collect();
        let (mut n, mut no_place) = (0, 0);
        for (host_key, umap) in hosts {
            let Ok(h) = self.g.p.header_by_path(&umap) else { continue };
            let host_xf = self.g.resolve_placement(&umap, 0);
            self.discover_swim_teleports(&h, &umap, host_xf);
            let comps: Vec<usize> = (0..h.exports.len())
                .filter(|&i| !h.exports[i].is_template() && h.exports[i].data_offset != u64::MAX && self.g.p.class_name(&h, i) == "AvaStreamingVolumeComponent")
                .collect();
            if comps.is_empty() {
                continue;
            }
            for i in comps {
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                let Some(o) = self.g.obj(r) else { continue };
                let Some(stream) = soft_of(&o, "LevelToStream").filter(|s| is_stream_level(s)) else { continue };
                let root = self
                    .g
                    .prop_obj(r, "LevelPlacementActor")
                    .filter(|a| matches!(a, ObjRef::Export { .. }))
                    .and_then(|a| self.g.prop_obj(a, "RootComponent"))
                    .filter(|c| matches!(c, ObjRef::Export { .. }));
                let Some(root) = root else {
                    no_place += 1;
                    self.notes.push(format!("vault {stream} in {umap}: no LevelPlacementActor; skipped"));
                    continue;
                };
                let inst = Xf::compose(self.g.component_level_xf(root, 0), host_xf);
                // The hallway's streaming volume (UE world), HL's own trigger for this instance.
                let vx = Xf::compose(self.g.component_level_xf(r, 0), host_xf);
                let ext = self.g.prop(r, "BoxExtent", |_, v| v.as_vector()).unwrap_or([1.0; 3]);
                let mut volume = Volume {
                    name: "AvaStreamingVolume".into(),
                    shape: "box".into(),
                    center: vx.t.arr(),
                    rotation: [vx.r.x, vx.r.y, vx.r.z, vx.r.w],
                    size: [ext[0] as f64 * vx.s.x.abs(), ext[1] as f64 * vx.s.y.abs(), ext[2] as f64 * vx.s.z.abs()],
                    flags: flags_of(&o.props),
                    ..Default::default()
                };
                volume.flags.insert("component".into(), serde_json::json!("AvaStreamingVolumeComponent"));
                for (sr, so, cls) in self.volume_sets(&stream) {
                    if cls != "AvaLevelStreamingVolumeSet" {
                        continue;
                    }
                    let Some(lts) = soft_of(&so, "LevelToStream") else { continue };
                    let dependents = softs_of(&so, "DependentLevelsToStream");
                    let local = self
                        .g
                        .prop_obj(sr, "LevelPlacementActor")
                        .filter(|a| matches!(a, ObjRef::Export { .. }))
                        .and_then(|a| self.g.prop_obj(a, "RootComponent"))
                        .filter(|c| matches!(c, ObjRef::Export { .. }))
                        .map_or(Xf::IDENTITY, |c| self.g.component_level_xf(c, 0));
                    let x = Xf::compose(local, inst);
                    let detail: Vec<String> = vault_levels(&lts, &dependents).into_iter().filter(|l| self.g.p.package_id(l).is_some_and(|id| self.g.p.is_map(id))).collect();
                    if detail.is_empty() {
                        continue;
                    }
                    // Bounds: the content's LevelBounds placed at this instance (union), else the volume.
                    let mut lb: Option<(D3, D3)> = None;
                    for u in &detail {
                        if let Some((a, b)) = self.level_bounds(u).or_else(|| self.component_bounds(u)) {
                            let (a, b) = crate::decode::math::world_aabb(a.add(b).scale(0.5), b.sub(a).scale(0.5), &x);
                            lb = Some(lb.map_or((a, b), |(lo, hi)| (lo.min(a), hi.max(b))));
                        }
                    }
                    let bounds = lb.unwrap_or_else(|| {
                        let q = DQ::new(volume.rotation[0], volume.rotation[1], volume.rotation[2], volume.rotation[3]);
                        let vxf = Xf { t: D3::new(volume.center[0], volume.center[1], volume.center[2]), r: q, s: D3::new(1.0, 1.0, 1.0) };
                        crate::decode::math::world_aabb(D3::ZERO, D3::new(volume.size[0], volume.size[1], volume.size[2]), &vxf)
                    });
                    // Wanted from anywhere in HL's own trigger (the hallway's streaming volume, which can
                    // reach 200+ m from the room on long hallways), with a margin to load in.
                    let trig = {
                        let q = DQ::new(volume.rotation[0], volume.rotation[1], volume.rotation[2], volume.rotation[3]);
                        let vxf = Xf { t: D3::new(volume.center[0], volume.center[1], volume.center[2]), r: q, s: D3::new(1.0, 1.0, 1.0) };
                        crate::decode::math::world_aabb(D3::ZERO, D3::new(volume.size[0], volume.size[1], volume.size[2]), &vxf)
                    };
                    let dive = dive_entered(bounds, &self.swim_teleports);
                    let radius = if dive { VAULT_DIVE_RADIUS_M } else { vault_stream_radius(farthest_corner_m(trig, bounds)) };
                    let placement = (x.t.arr(), [x.r.x, x.r.y, x.r.z, x.r.w], x.s.arr());
                    let info = StreamingSet {
                        name: so.name().to_owned(),
                        class: cls.clone(),
                        stream_umap: stream.clone(),
                        level_to_stream: Some(lts.clone()),
                        dependents: dependents.clone(),
                        lods: ["LevelLodToStream0", "LevelLodToStream1"].iter().filter_map(|p| soft_of(&so, p)).collect(),
                        flags: flags_of(&so.props),
                        placement: Some(placement),
                        volumes: vec![volume.clone()],
                        ..Default::default()
                    };
                    let key = vault_region_key(&host_key, &mut used);
                    let reg = self.region(&key, "feature");
                    reg.detail = detail;
                    reg.stream_radius_m = radius;
                    reg.bounds_ue = Some((bounds.0.arr(), bounds.1.arr()));
                    reg.hl = serde_json::json!({
                        "vault": true, "dive": dive, "host": host_key, "hallway": umap, "stream_umap": stream,
                        "set": so.name(), "level": short(&lts), "instanced_placement": placement,
                    });
                    reg.streaming.push(info);
                    n += 1;
                }
            }
        }
        self.notes.push(format!("vaults: {n} instanced vault regions ({no_place} streaming volumes without a placement actor)"));
    }

    /// HL's dive transitions in one host level (see [`SwimTeleport`]).
    fn discover_swim_teleports(&mut self, h: &crate::zen::PackageHeader, umap: &str, host_xf: Xf) {
        for i in 0..h.exports.len() {
            let e = &h.exports[i];
            if e.is_template() || e.data_offset == u64::MAX || !self.g.p.class_chain(h, i).iter().any(|c| c == "BP_WorldTeleport_Swimming_C") {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let Some(o) = self.g.obj(r) else { continue };
            let root_xf = |g: &mut Gatherer, a: ObjRef| g.prop_obj(a, "RootComponent").filter(|c| matches!(c, ObjRef::Export { .. })).map(|c| Xf::compose(g.component_level_xf(c, 0), host_xf));
            let Some(sphere) = self.g.prop_obj(r, "Sphere").filter(|c| matches!(c, ObjRef::Export { .. })) else { continue };
            let sx = Xf::compose(self.g.component_level_xf(sphere, 0), host_xf);
            let radius = self.g.prop_f32(sphere, "SphereRadius").unwrap_or(32.0) as f64 * sx.s.max_abs();
            let Some(dest_actor) = self.g.prop_obj(r, "Teleport Destination").filter(|a| matches!(a, ObjRef::Export { .. })) else { continue };
            let Some(dx) = root_xf(&mut self.g, dest_actor) else { continue };
            let off = o.props.vector("TeleportDestinationOffset").map_or(D3::ZERO, D3::from_f32);
            self.swim_teleports.push(SwimTeleport {
                name: format!("{}:{}", short(umap), e.name),
                at: sx.t.arr(),
                radius_cm: radius,
                dest: dx.t.add(off).arr(),
                entrance: o.props.bool("UnderwaterVault - IsEntrance").unwrap_or(false),
                start_activated: o.props.bool("StartActivated").unwrap_or(true),
                location_id: o.props.get("Location ID (Destination)").and_then(Value::as_str).unwrap_or_default().to_owned(),
            });
        }
    }

    fn volume_bounds(&mut self) {
        for i in 0..self.regions.len() {
            let r = &self.regions[i];
            // Town sets can place one level several times (generic houses): volumes only.
            if r.bounds_ue.is_some() || r.always_loaded || !matches!(r.kind.as_str(), "castle_wing" | "interior") {
                continue;
            }
            let umaps: Vec<String> = r.detail.iter().map(|u| u.trim_end_matches(".umap").to_owned()).collect();
            let mut lb: Option<(D3, D3)> = None;
            for u in &umaps {
                // LevelBounds are in the level's frame: place them like the level's content.
                let x = self.g.resolve_placement(u, 0);
                let local = self.level_bounds(u).or_else(|| self.component_bounds(u));
                if let Some((a, b)) = local {
                    let (a, b) = crate::decode::math::world_aabb(a.add(b).scale(0.5), b.sub(a).scale(0.5), &x);
                    lb = Some(match lb {
                        Some((lo, hi)) => (lo.min(a), hi.max(b)),
                        None => (a, b),
                    });
                }
            }
            if let Some((lo, hi)) = lb {
                self.regions[i].bounds_ue = Some((lo.arr(), hi.arr()));
            }
        }
        for r in &mut self.regions {
            if r.bounds_ue.is_some() || r.always_loaded {
                continue;
            }
            let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
            for s in &r.streaming {
                for v in &s.volumes {
                    let q = DQ::new(v.rotation[0], v.rotation[1], v.rotation[2], v.rotation[3]);
                    let c = D3::new(v.center[0], v.center[1], v.center[2]);
                    let e = match v.shape.as_str() {
                        "box" => D3::new(v.size[0], v.size[1], v.size[2]),
                        "sphere" => D3::new(v.size[0], v.size[0], v.size[0]),
                        "capsule" => D3::new(v.size[0], v.size[0], v.size[0] + v.size[1]),
                        _ => {
                            for p in &v.points {
                                lo = lo.min(D3::new(p[0], p[1], p[2]));
                                hi = hi.max(D3::new(p[0], p[1], p[2]));
                            }
                            continue;
                        }
                    };
                    let (a, b) = crate::decode::math::world_aabb(D3::ZERO, e, &Xf { t: c, r: q, s: D3::ONE });
                    lo = lo.min(a);
                    hi = hi.max(b);
                }
            }
            if lo.x <= hi.x {
                r.bounds_ue = Some((lo.arr(), hi.arr()));
            }
        }
    }
}

/// Town content classes: what a town set's level list contributes to its region.
fn town_class(path: &str) -> &'static str {
    let n = short(path).to_lowercase();
    let has_lod = n.as_bytes().windows(5).any(|w| &w[..4] == b"_lod" && w[4].is_ascii_digit());
    if has_lod || n.contains("lod_unified") {
        "lod"
    } else if n.contains("audio") {
        "audio"
    } else if n.ends_with("_fx") || n.contains("_fx_") || n.contains("vfx") {
        "fx"
    } else if n.contains("_nav") {
        "nav"
    } else if n.contains("mission") {
        "mission"
    } else if ["fall", "winter", "spring", "summer", "halloween", "christmas"].iter().any(|s| n.contains(s)) {
        "seasonal"
    } else {
        "keep"
    }
}

impl Disc<'_> {
    fn find_umap(&self, name: &str) -> Option<String> {
        self.g.p.packages().find(|(_, p, m)| *m && short(p).eq_ignore_ascii_case(name)).map(|(_, p, _)| p.to_owned())
    }

    /// Hogsmeade (M2.6 §2.2): the sets of `LOC_Hogsmeade_STREAM` (town, districts, buildings)
    /// and `TECH_LOC_Hogsmeade` (shop / house interiors), plus the town silhouette shell.
    /// One region per set (generic houses are instanced: one set per placement proxy).
    fn discover_hogsmeade(&mut self) {
        let Some(root) = self.find_umap("LOC_Hogsmeade_STREAM") else {
            self.notes.push("LOC_Hogsmeade_STREAM not found".into());
            return;
        };
        let mut streams = vec![root];
        streams.extend(self.find_umap("TECH_LOC_Hogsmeade"));
        let (mut n_sets, mut n_int) = (0, 0);
        for stream in streams {
            self.seen_streams.insert(stream.to_lowercase());
            for (sr, o, cls) in self.volume_sets(&stream) {
                let info = self.set_info(&stream, sr, &o, &cls);
                if cls == "AvaShellVolumeSet" {
                    let lod = self.find_umap("Hogsmeade_LOD_Unified");
                    let intersect = self.shell_intersect_volume(sr, &stream);
                    let r = self.region("hm_shell", "shell");
                    r.detail.extend(lod);
                    r.stream_radius_m = f32_of(&o, "AdditionalBoundsRadius").map_or(DEFAULT_STREAM_RADIUS_M, |x| x / 100.0);
                    r.hl = serde_json::json!({"stream_umap": stream, "set": o.name()});
                    if let Some(v) = intersect {
                        r.hl["intersect"] = serde_json::to_value(v).unwrap_or_default();
                    }
                    r.streaming.push(info);
                    continue;
                }
                if cls != "AvaLevelStreamingVolumeSet" {
                    continue;
                }
                let Some(lts) = info.level_to_stream.clone() else { continue };
                n_sets += 1;
                let exterior = info.flags.get("bIsExterior").and_then(|v| v.as_bool()).unwrap_or(false);
                let (mut detail, mut skipped) = (vec![], vec![]);
                for l in std::iter::once(&lts).chain(&info.dependents) {
                    self.streamer_of.entry(l.to_lowercase()).or_insert_with(|| stream.clone());
                    match town_class(l) {
                        "keep" if !is_stream_level(l) => detail.push(l.clone()),
                        c => skipped.push(format!("{l} ({c})")),
                    }
                }
                for l in &info.lods {
                    self.streamer_of.entry(l.to_lowercase()).or_insert_with(|| stream.clone());
                }
                // Every non-exterior set is an interior: `_INT` rooms and the `_POP` dressing
                // sets (shop contents, `SUB_*_POP_*`) that stream with them.
                let interior = !exterior;
                n_int += interior as usize;
                let key = format!("hm_{}", sanitize(o.name()).to_lowercase());
                let abr = f32_of(&o, "AdditionalBoundsRadius").unwrap_or(0.0) / 100.0;
                let r = self.region(&key, if interior { "town_interior" } else { "town" });
                r.detail = detail;
                r.skipped = skipped;
                r.proxy = info.lods.first().cloned().into_iter().collect();
                r.proxy_lod2 = info.lods.get(1).cloned().into_iter().collect();
                r.seasonal = info.seasonal.clone();
                r.stream_radius_m = if interior { 0.0 } else { abr };
                r.hl = serde_json::json!({"stream_umap": stream, "set": o.name(), "level": short(&lts), "instanced_placement": info.placement});
                r.streaming.push(info);
            }
        }
        self.notes.push(format!("hogsmeade: {n_sets} level sets ({n_int} interiors)"));
    }

    /// World Composition: the retail tile list gives every Overland sublevel's layer, streaming
    /// distance, bounds and parent. Tiles get their layer data; feature / area sublevels and
    /// Overland interiors (M2.6 §3.2) become `feature` / `overland_interior` regions.
    fn discover_wc(&mut self) -> Vec<WcTile> {
        let file = self.g.p.legacy_files().ok().and_then(|mut it| it.find(|f| f.to_lowercase().ends_with("worldcomposition/game/levels/overland/da_overland.bin")).map(str::to_owned));
        let tiles = match file.as_deref().map(|f| self.g.p.read_pak_file(f).and_then(|b| parse_wc_tiles(&b))) {
            Some(Ok(t)) => t,
            Some(Err(e)) => {
                self.notes.push(format!("DA_Overland.bin: {e:#}"));
                return vec![];
            }
            None => {
                self.notes.push("DA_Overland.bin not found in the retail paks".into());
                return vec![];
            }
        };
        let by_pkg: HashMap<String, usize> = tiles.iter().enumerate().map(|(i, t)| (t.package.to_lowercase(), i)).collect();
        let mut claimed: HashSet<String> = self.regions.iter().flat_map(|r| r.detail.iter().chain(&r.proxy)).map(|l| l.to_lowercase()).collect();
        for r in self.regions.iter_mut().filter(|r| r.kind == "overland_tile") {
            if let Some(&i) = r.detail.first().and_then(|d| by_pkg.get(&d.to_lowercase())) {
                // Seasonal LOD1 proxies (`…LOD/<tile>_LOD1_<Season>`) replace the proxy tier.
                for l in &tiles[i].lod_packages {
                    let n = short(l).to_lowercase();
                    if let Some(season) = n.strip_prefix(&format!("{}_lod1_", short(&tiles[i].package).to_lowercase()))
                        && matches!(season, "fall" | "winter" | "spring" | "summer")
                    {
                        r.seasonal_proxy.entry(season.to_owned()).or_default().push(l.clone());
                    }
                }
                r.hl["wc_layer"] = serde_json::json!(tiles[i].layer);
                r.hl["wc_distance_m"] = serde_json::json!(tiles[i].streaming_distance_cm as f64 / 100.0);
            }
        }
        let (mut nf, mut ni) = (0, 0);
        for t in &tiles {
            let layer = t.layer.to_lowercase();
            let interior = layer.contains("interior");
            // Every layer HL streams by distance with drawable content (docs/design/asset-gaps.md):
            // features, ruins, render splits ("Render 30k", "29k Split Render Files", "150K",
            // "Uncategorized"), tech levels (station furniture, climbing walls, crates, the
            // Quidditch pitch towers — geometry, not just gameplay actors), lighting levels (lamp
            // posts, lanterns, torches) and VFX levels (their props). Not: the Octree / Nav / Audio
            // helper layers, water (the water layer), mission-gated content ("Mission", "No
            // Stream"), the global levels and base tiles (their own regions).
            const SKIP: &[&str] = &["octree", "nav", "audio", "water", "mission", "no stream", "200k", "global", "lightingoverride", "basetiles"];
            if SKIP.iter().any(|s| layer.contains(s)) || !claimed.insert(t.package.to_lowercase()) {
                continue;
            }
            let key = format!("{}_{}", if interior { "oli" } else { "olf" }, sanitize(short(&t.package)).to_lowercase());
            let r = self.region(&key, if interior { "overland_interior" } else { "feature" });
            r.detail = vec![t.package.clone()];
            let seasonal = |l: &&String| ["_fall", "_winter", "_summer", "_spring"].iter().any(|s| l.to_lowercase().ends_with(s));
            let mut lods = t.lod_packages.iter().filter(|l| !seasonal(l));
            r.proxy = lods.next().cloned().into_iter().collect();
            r.proxy_lod2 = lods.next().cloned().into_iter().collect();
            r.stream_radius_m = t.streaming_distance_cm as f64 / 100.0;
            r.bounds_ue = t.bounds.map(|(a, b)| (D3::from_f32(a).arr(), D3::from_f32(b).arr()));
            r.hl = serde_json::json!({"wc_layer": t.layer, "wc_distance_m": t.streaming_distance_cm as f64 / 100.0, "parent": t.parent});
            if interior {
                ni += 1;
            } else {
                nf += 1;
            }
        }
        self.notes.push(format!("world composition: {} tiles; {nf} feature and {ni} interior sublevels added", tiles.len()));
        tiles
    }

    /// Holiday decoration levels no volume set lists (HL switches most of them on through its
    /// holiday logic, not streaming data): every `*_Christmas` / `*_Halloween` map under
    /// Hogwarts / Hogsmeade joins the region of its sibling level (same name without the
    /// holiday; `SUB_Christmas_<X>` → `<X>`), streamed and placed like that sibling.
    fn discover_holidays(&mut self) {
        let maps: Vec<String> = self
            .g
            .p
            .packages()
            .filter(|(_, p, m)| *m && (strip_ci(p, &format!("{HW}/")).is_some() || strip_ci(p, "/Game/Environment/Hogsmeade/").is_some()))
            .map(|(_, p, _)| p.to_owned())
            .filter(|p| holiday_of(p).is_some())
            .collect();
        let known: HashSet<String> = self.regions.iter().flat_map(|r| r.seasonal.values().flatten()).map(|l| l.to_lowercase()).collect();
        let (mut added, mut unplaced) = (0, vec![]);
        for l in maps {
            if known.contains(&l.to_lowercase()) {
                continue;
            }
            let h = holiday_of(&l).unwrap_or("christmas");
            let n = short(&l).to_lowercase();
            let base = n.replace(&format!("_{h}"), "").replace(&format!("{h}_"), "");
            let base_core = base.trim_start_matches("sub_").to_owned();
            // Sibling: a region level whose name starts with the base (same folder first).
            let folder = l[..l.rfind('/').unwrap_or(0)].to_lowercase();
            let mut best: Option<(usize, String, i32)> = None;
            for (ri, r) in self.regions.iter().enumerate() {
                for d in &r.detail {
                    let dn = short(d).to_lowercase();
                    let dcore = dn.trim_start_matches("sub_");
                    // A building's umap-type suffix (`_Ext`, `_Int`, ...) doesn't help match its
                    // *name*: a holiday decoration with no such suffix (`SUB_Christmas_EntranceHallWing`)
                    // or a different extra qualifier (`SUB_ViaductEntrance_Balcony_Christmas`) would
                    // otherwise never prefix-match its sibling (`SUB_EntranceHall_Ext`,
                    // `SUB_ViaductEntrance_EXT`) even though it clearly belongs there.
                    let dcore_bare = strip_core_suffix(dcore);
                    let score = if dn.starts_with(&base) {
                        3
                    } else if dcore.starts_with(&base_core)
                        || base_core.starts_with(dcore)
                        || dcore_bare.starts_with(&base_core)
                        || base_core.starts_with(dcore_bare)
                    {
                        2
                    } else if r.key.contains(&base_core.replace('_', "")) {
                        1
                    } else {
                        continue;
                    } + if d.to_lowercase().starts_with(&folder) { 2 } else { 0 };
                    if best.as_ref().is_none_or(|b| score > b.2) {
                        best = Some((ri, d.clone(), score));
                    }
                }
            }
            let Some((ri, sibling, _)) = best else {
                unplaced.push(short(&l).to_owned());
                continue;
            };
            let season = if h == "halloween" { "fall" } else { "winter" };
            self.regions[ri].seasonal.entry(season.into()).or_default().push(l.clone());
            self.placement_like.insert(l.to_lowercase(), sibling);
            added += 1;
        }
        self.notes.push(format!("holidays: {added} decoration levels attached by name{}", if unplaced.is_empty() { String::new() } else { format!(", unplaced {unplaced:?}") }));
    }

    /// Far trees from `Overland_Global_FarFoliage`'s `BP_DynamicFarFoliageManager`
    /// (its foliage components are empty; `WorldFoliageData` carries the placements).
    fn discover_far_foliage(&mut self) -> Option<FarFoliage> {
        let umap = format!("{OL}/Overland_Global_FarFoliage");
        let h = self.g.p.header_by_path(&umap).ok()?;
        let i = (0..h.exports.len()).find(|&i| !h.exports[i].is_template() && self.g.p.class_name(&h, i).contains("FarFoliageManager"))?;
        let mgr = self.g.obj(ObjRef::Export { pkg: h.id, index: i as u32 })?;
        let mut ff = FarFoliage::default();
        // Types: the object array whose entries are the FT_FarFoliage_* foliage types.
        for p in &mgr.props.0 {
            let Value::Array(a) = &p.value else { continue };
            let refs: Vec<ObjRef> = a.iter().filter_map(Value::as_object).map(|x| mgr.resolve(self.g.p, x)).collect();
            if refs.is_empty() || refs.len() != a.len() {
                continue;
            }
            let paths: Vec<String> = refs.iter().map(|r| self.g.p.obj_package_path(*r).unwrap_or_default()).collect();
            if !paths.iter().any(|p| p.to_lowercase().contains("farfoliage")) {
                continue;
            }
            for (r, path) in refs.iter().zip(paths) {
                // FoliageType (`Mesh`) or the manager's own instanced components (`StaticMesh`).
                let mesh = self.g.prop_obj(*r, "Mesh").or_else(|| self.g.prop_obj(*r, "StaticMesh")).and_then(|m| self.g.p.obj_package_path(m));
                let name = self.g.p.obj_name(*r).map_or(path.clone(), |n| format!("{path}:{n}"));
                ff.types.push((name, mesh));
            }
            self.notes.push(format!("far foliage: {} types from {}", ff.types.len(), p.name));
            break;
        }
        let quat_to_rot = |q: [f32; 4]| -> [f64; 3] {
            let (x, y, z, w) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
            let st = z * x - w * y;
            let pitch = (2.0 * st).clamp(-1.0, 1.0).asin().to_degrees();
            let yaw = (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z)).to_degrees();
            let roll = (-2.0 * (w * x + y * z)).atan2(1.0 - 2.0 * (x * x + y * y)).to_degrees();
            [pitch, yaw, roll]
        };
        let r1 = |v: f64, k: f64| ((v * k).round() / k) as f32;
        for d in mgr.props.array("WorldFoliageData").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let level = match d.get("Level") {
                Some(v) => v
                    .as_soft()
                    .map(str::to_owned)
                    .or_else(|| v.as_object().and_then(|x| self.g.p.obj_package_path(mgr.resolve(self.g.p, x))))
                    .or_else(|| v.as_name().map(str::to_owned))
                    .unwrap_or_default(),
                None => String::new(),
            };
            let bounds = match d.get("LevelBoundsMinMax") {
                Some(Value::Box { min, max, .. }) => Some((D3::from_f32(*min).arr(), D3::from_f32(*max).arr())),
                _ => d.strukt("LevelBoundsMinMax").and_then(|b| Some((b.vector("Min")?, b.vector("Max")?))).map(|(a, b)| (D3::from_f32(a).arr(), D3::from_f32(b).arr())),
            };
            let types: Vec<i64> = d.array("TypeIndex").unwrap_or(&[]).iter().filter_map(|v| if let Value::Int(i) = v { Some(*i) } else { None }).collect();
            let mut inst = vec![];
            for (k, t) in d.array("FoliageTransforms").unwrap_or(&[]).iter().filter_map(Value::as_struct).enumerate() {
                let tr = t.vector("Translation").unwrap_or([0.0; 3]);
                let q = match t.get("Rotation") {
                    Some(Value::Quat(q)) => *q,
                    _ => [0.0, 0.0, 0.0, 1.0],
                };
                let s = t.vector("Scale3D").unwrap_or([1.0; 3]);
                let rot = quat_to_rot(q);
                let scale = (s[0] + s[1] + s[2]) as f64 / 3.0;
                inst.extend([
                    r1(tr[0] as f64, 1.0),
                    r1(tr[1] as f64, 1.0),
                    r1(tr[2] as f64, 1.0),
                    r1(rot[0], 10.0),
                    r1(rot[1], 10.0),
                    r1(rot[2], 10.0),
                    r1(scale, 1000.0),
                    types.get(k).copied().unwrap_or(-1) as f32,
                ]);
            }
            ff.total_instances += inst.len() / 8;
            ff.tiles.push(FarFoliageTile { level, bounds, instances: inst });
        }
        self.notes.push(format!("far foliage: {} tiles, {} instances", ff.tiles.len(), ff.total_instances));
        (!ff.tiles.is_empty()).then_some(ff)
    }

    /// Room / portal / door nodes in the castle and town content levels.
    fn discover_portals(&mut self) -> Vec<Portal> {
        let mut out = vec![];
        let jobs: Vec<(String, String)> = self
            .regions
            .iter()
            .filter(|r| matches!(r.kind.as_str(), "castle_wing" | "interior" | "town" | "town_interior"))
            .flat_map(|r| r.detail.iter().map(move |l| (r.key.clone(), l.clone())))
            .collect();
        for (region, level) in jobs {
            let Ok(h) = self.g.p.header_by_path(&level) else { continue };
            let place = self.g.resolve_placement(&level, 0);
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.is_template() || e.data_offset == u64::MAX {
                    continue;
                }
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                let cls = self.g.p.class_name(&h, i);
                let kind = match cls.as_str() {
                    "AkAcousticPortal" => "ak_portal",
                    "AkSpatialAudioVolume" => "ak_room",
                    // BP_Door_Template_C < PadlockDoor (< ADoor): the chain stops at the first script class.
                    _ if self.g.p.class_chain(&h, i).iter().any(|c| c.ends_with("Door") && !c.starts_with("SM_")) => "door",
                    _ => continue,
                };
                let Some(root) = self.g.prop_obj(r, "RootComponent").filter(|x| matches!(x, ObjRef::Export { .. })) else { continue };
                if self.g.obj(root).is_none() {
                    continue;
                }
                let w = Xf::compose(self.g.component_level_xf(root, 0), place);
                let mut p = Portal {
                    kind: kind.into(),
                    name: e.name.clone(),
                    class: cls.clone(),
                    region: region.clone(),
                    level: short(&level).to_owned(),
                    center: w.t.arr(),
                    rotation: [w.r.x, w.r.y, w.r.z, w.r.w],
                    ..Default::default()
                };
                if let Some(o) = self.g.obj(r) {
                    p.props = flags_of(&o.props);
                }
                if kind != "door" {
                    // Brush bounds: BrushBodySetup convex hull points of the root brush.
                    let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
                    if let Some(bs) = self.g.prop_obj(root, "BrushBodySetup").and_then(|b| self.g.obj(b))
                        && let Some(agg) = bs.props.strukt("AggGeom")
                    {
                        for cv in agg.array("ConvexElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                            for v in cv.array("VertexData").unwrap_or(&[]).iter().filter_map(Value::as_vector) {
                                let q = w.apply(D3::from_f32(v));
                                lo = lo.min(q);
                                hi = hi.max(q);
                            }
                        }
                    }
                    if lo.x <= hi.x {
                        p.aabb = Some((lo.arr(), hi.arr()));
                    }
                }
                if kind == "ak_portal" || kind == "door" {
                    // M4a room graph (npc-navigation.md §3): which two rooms this doorway
                    // connects, for a coarse graph above the grid A*. Castle exterior wings
                    // (courtyards, towers) are rooms here too, not just interiors — most of
                    // the failing long routes cross wing-to-wing, never through an interior.
                    let fwd = w.r.rotate(D3::new(100.0, 0.0, 0.0));
                    let (f, b) = (w.t.add(fwd).arr(), w.t.sub(fwd).arr());
                    for reg in self.regions.iter().filter(|r| matches!(r.kind.as_str(), "castle_wing" | "interior" | "town_interior" | "town")) {
                        let hit = |pt: [f64; 3]| reg.streaming.iter().flat_map(|s| &s.volumes).any(|v| v.contains(pt, 0.0));
                        if hit(f) {
                            p.front.push(reg.key.clone());
                        }
                        if hit(b) {
                            p.back.push(reg.key.clone());
                        }
                    }
                    // A side in no known room's volume (open sky, a camera zone): `exterior`,
                    // a single synthetic room so unmatched sides still don't drop the edge.
                    for side in [&mut p.front, &mut p.back] {
                        if side.is_empty() {
                            side.push("exterior".into());
                        }
                    }
                }
                out.push(p);
            }
        }
        let count = |k: &str| out.iter().filter(|p| p.kind == k).count();
        self.notes.push(format!("portals: {} acoustic portals, {} rooms, {} doors", count("ak_portal"), count("ak_room"), count("door")));
        out
    }
}

/// `DungeonEntrances` rows (all columns) from the retail game database; empty when it can't be opened.
fn dungeon_entrances(notes: &mut Vec<String>) -> Vec<serde_json::Value> {
    let rows = (|| -> Result<Vec<serde_json::Value>> {
        let install = crate::locate::find_install()?;
        let db = crate::gamedb::GameDb::open(&install)?;
        let mut st = db.conn().prepare("SELECT * FROM DungeonEntrances")?;
        let cols: Vec<String> = st.column_names().map(|c| c.to_string()).collect();
        let rows = st.query_map([], |row| {
            let mut m = serde_json::Map::new();
            for (i, c) in cols.iter().enumerate() {
                use rusqlite::types::ValueRef;
                let v = match row.get_ref(i)? {
                    ValueRef::Null => serde_json::Value::Null,
                    ValueRef::Integer(x) => serde_json::json!(x),
                    ValueRef::Real(x) => serde_json::json!(x),
                    ValueRef::Text(t) => serde_json::json!(String::from_utf8_lossy(t)),
                    ValueRef::Blob(b) => serde_json::json!(format!("<{} bytes>", b.len())),
                };
                m.insert(c.clone(), v);
            }
            Ok(serde_json::Value::Object(m))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })();
    match rows {
        Ok(r) => r,
        Err(e) => {
            notes.push(format!("DungeonEntrances: {e:#}"));
            vec![]
        }
    }
}

/// Lighting, FX and interior-tech levels a region skipped (castle wings leave `_LIGHTING` to their interiors, town
/// sets their `_FX`) that no region holds after all: HL streams them with the set, so they join the
/// skipping region's detail (e.g. `SUB_GroundsQ_LIGHTING`: the grounds' lamp posts and their lights;
/// docs/design/asset-gaps.md).
fn adopt_orphans(d: &mut Disc) {
    let held: HashSet<String> = d.regions.iter().flat_map(|r| r.detail.iter().chain(&r.objects_only)).map(|s| s.to_lowercase()).collect();
    let mut taken: HashSet<String> = HashSet::new();
    let mut n = 0;
    for r in &mut d.regions {
        let mut keep = vec![];
        for s in std::mem::take(&mut r.skipped) {
            let (lvl, why) = s.split_once(' ').unwrap_or((s.as_str(), ""));
            let lc = lvl.to_lowercase();
            if matches!(why, "(lighting)" | "(fx)" | "(interior_tech)") && !held.contains(&lc) && taken.insert(lc) {
                r.detail.push(lvl.to_owned());
                n += 1;
            } else {
                keep.push(s);
            }
        }
        r.skipped = keep;
    }
    d.notes.push(format!("orphaned lighting/fx levels adopted: {n}"));
}

/// Builds the index from the install (metadata only).
/// Overland tiles and features keep their gameplay actors (Merlin Trials, Lumos glowbugs and
/// crystals, Accio rings, moths, ...) in a sibling `<level>_Tech` map that no region streams as
/// geometry (World Composition skips `tech` layers). Attach it to the region whose detail level it
/// belongs to, for the objects layer only (`Region::objects_only`).
fn attach_tech_objects(d: &mut Disc) {
    let taken: HashSet<String> = d.regions.iter().flat_map(|r| r.detail.iter().chain(&r.objects_only)).map(|s| s.to_lowercase()).collect();
    let mut claimed = HashSet::new();
    let p = d.g.p;
    let is_map = |path: &str| p.package_id(path).is_some_and(|id| p.is_map(id));
    let mut n = 0;
    for r in &mut d.regions {
        // Vault templates are instanced (one level, many placements): an `objects_only` map would
        // only ever be placed at the template's own frame, so none are attached to them.
        if !matches!(r.kind.as_str(), "overland_tile" | "feature" | "overland_interior") || r.hl.get("vault").is_some() {
            continue;
        }
        for lvl in r.detail.clone() {
            let base = lvl.trim_end_matches(".umap");
            for cand in [format!("{base}_Tech"), format!("{OL}/SubLevels/{}_Tech", short(base))] {
                let lc = cand.to_lowercase();
                if !taken.contains(&lc) && !claimed.contains(&lc) && is_map(&cand) {
                    claimed.insert(lc);
                    r.objects_only.push(cand);
                    n += 1;
                }
            }
        }
    }
    d.notes.push(format!("tech maps attached for objects: {n}"));
}

pub fn build(p: &Provider, build_id: &str) -> Result<WorldIndex> {
    let t0 = std::time::Instant::now();
    let origin = D3::new(DEFAULT_ORIGIN[0], DEFAULT_ORIGIN[1], DEFAULT_ORIGIN[2]);
    // Two passes: the first learns which umap streams which level; the second places every
    // STREAM umap (and so every set's trigger volumes) through those hints — nested STREAM
    // levels (e.g. the Grand Staircase's) are otherwise left in their local frame.
    let mut hints: HashMap<String, String> = HashMap::new();
    let pass = |hints: &HashMap<String, String>| {
        let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin, no_placement: false });
        g.streamer_hints = hints.clone();
        let mut d = Disc {
            g,
            regions: vec![],
            by_key: HashMap::new(),
            seen_content: HashSet::new(),
            seen_streams: HashSet::new(),
            notes: vec![],
            streamer_of: BTreeMap::new(),
            sets_cache: HashMap::new(),
            set_infos: HashMap::new(),
            placement_like: BTreeMap::new(),
            swim_teleports: vec![],
        };
        d.discover_shell_global();
        d.discover_castle();
        d.discover_interiors();
        d.discover_tiles();
        d.discover_hogsmeade();
        d
    };
    let first = pass(&hints);
    hints.extend(first.streamer_of.iter().map(|(k, v)| (k.clone(), v.clone())));
    drop(first);
    let mut d = pass(&hints);
    let wc_tiles = d.discover_wc();
    d.discover_holidays();
    // Content levels are placed through the sets that stream them.
    d.g.streamer_hints = d.streamer_of.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    d.volume_bounds();
    // v20: vault rooms behind the Overland hallways (placed instances; bounds of their own).
    d.discover_vaults();
    let empty: Vec<String> = d.regions.iter().filter(|r| r.detail.is_empty() && r.proxy.is_empty()).map(|r| r.key.clone()).collect();
    for k in &empty {
        d.notes.push(format!("{k}: no exterior content (interior/shadowcaster/pvr only)"));
    }
    d.regions.retain(|r| !r.detail.is_empty() || !r.proxy.is_empty());
    d.discover_meals();
    adopt_orphans(&mut d);
    attach_tech_objects(&mut d);
    let portals = d.discover_portals();
    let dungeon_entrances = dungeon_entrances(&mut d.notes);
    let far_foliage = d.discover_far_foliage();
    // One `farfoliage` region per tile: its far trees (drawn while that tile is not in detail).
    if let Some(ff) = &far_foliage {
        for (i, t) in ff.tiles.iter().enumerate() {
            if t.instances.is_empty() {
                continue;
            }
            let level = t.level.split('.').next().unwrap_or(&t.level);
            let tile = short(level).to_lowercase();
            let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
            for c in t.instances.chunks(8) {
                for k in 0..3 {
                    lo[k] = lo[k].min(c[k] as f64);
                    hi[k] = hi[k].max(c[k] as f64);
                }
            }
            d.regions.push(Region {
                key: format!("ff_{}", sanitize(&tile)),
                kind: "farfoliage".into(),
                detail: vec![format!("{FAR_FOLIAGE_SOURCE}{i}")],
                stream_radius_m: FAR_FOLIAGE_RADIUS_M,
                bounds_ue: Some(t.bounds.unwrap_or((lo, hi))),
                hl: serde_json::json!({"tile": format!("ol_{tile}"), "level": t.level, "instances": t.instances.len() / 8}),
                ..Default::default()
            });
        }
    }
    Ok(WorldIndex {
        format: INDEX_FORMAT,
        build: build_id.to_owned(),
        origin_ue_cm: DEFAULT_ORIGIN,
        regions: d.regions,
        streamer_of: d.streamer_of,
        placement_like: d.placement_like,
        portals,
        dungeon_entrances,
        wc_tiles,
        far_foliage,
        swim_teleports: d.swim_teleports,
        notes: d.notes,
        build_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

// ---------------------------------------------------------------------------
// Separate worlds: dungeons, caves, the Room of Requirement (backlog item 4,
// docs/design/dungeons.md). Unlike the Overland (one world built from ~180
// `AvaLevelStreamingVolumeSet`s), each of these is a small, always-loaded world of its
// own, found generically from its own content tree rather than any streaming-set class.
// ---------------------------------------------------------------------------

/// A world opened through a `DungeonEntrances` row: `dungeon_name` is the marker's own name
/// (e.g. `Cav_Dungeon_05_EXIT`, `Study_LD_P`), `world_key` the separate world it actually opens
/// (resolved per [`dungeon_world_key`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DungeonEntrance {
    pub dungeon_name: String,
    pub world_key: String,
    pub is_exit: bool,
    pub entrance_index: i64,
    pub pos: [f64; 3],
    pub z_rot: f64,
    pub beacon: [f64; 3],
}

/// `DungeonEntrances.DungeonName` -> the world key it opens (`SchedulesForLevels.LevelName`,
/// also [`WorldIndex::origin_ue_cm`]'s `hl.world_key`). A `_EXIT` row is the inside-the-dungeon
/// return point for its base name (same world, not a different one). The Room of Requirement's
/// `Biome_*_LD_P` and `Study_LD_P` rows all sit at the same Overland door and all open the one
/// `Sanctuary` world (its biomes are chosen once inside, not by which row you touch).
pub fn dungeon_world_key(dungeon_name: &str) -> String {
    if let Some(base) = dungeon_name.strip_suffix("_EXIT") {
        return dungeon_world_key(base);
    }
    if dungeon_name.starts_with("Biome_") || dungeon_name == "Study_LD_P" {
        return "Sanctuary".into();
    }
    dungeon_name.to_owned()
}

/// Best-effort inverse of [`find_world_root`]'s own convention (a separate world's root `.umap`
/// is named `key`, directly inside a folder also named `key`, and every sublevel lives under that
/// same folder): given a placed actor's umap path (an encounter sweep's `Dov::level`, M4b dungeon
/// enemies), returns the enclosing folder's own last path segment as a *candidate* world key.
/// Doesn't confirm the key names a real separate world (callers that need that should check it
/// against known entrance data first) and isn't meaningful for an ordinary Overland sublevel,
/// which has no such enclosing-folder convention.
pub fn dungeon_key_for_level(level: &str) -> Option<String> {
    let dir = level.rsplit_once('/')?.0;
    let key = dir.rsplit('/').next()?;
    (!key.is_empty()).then(|| key.to_owned())
}

/// Converts raw [`crate::gamedb::DungeonEntranceRow`]s into [`DungeonEntrance`]s (pure, no I/O:
/// mirrors `client::floo::data::points_from_rows`).
pub fn dungeon_entrances_typed(rows: Vec<crate::gamedb::DungeonEntranceRow>) -> Vec<DungeonEntrance> {
    rows.into_iter()
        .map(|r| DungeonEntrance {
            is_exit: r.dungeon_name.ends_with("_EXIT"),
            world_key: dungeon_world_key(&r.dungeon_name),
            dungeon_name: r.dungeon_name,
            entrance_index: r.entrance_index,
            pos: [r.x, r.y, r.z],
            z_rot: r.z_rot as f64,
            beacon: [r.beacon_x, r.beacon_y, r.beacon_z],
        })
        .collect()
}

/// Room of Requirement basic biome switching (see [`build_separate_world`]): `OPENHL_ROR_BIOME`,
/// upper-cased, kept only if it's one of the four real biomes — an unset/unrecognised value means
/// "the Study hub alone", exactly the old behaviour.
fn ror_biome() -> Option<String> {
    let v = std::env::var("OPENHL_ROR_BIOME").ok()?.to_ascii_uppercase();
    ["BOG", "COAST", "FRST", "GLND"].contains(&v.as_str()).then_some(v)
}

/// HL's four Vivarium biomes (their `SUB_Biome_<code>_*` maps' code) and the folders under
/// `/Game/Environment/Sanctuary/` that hold them.
const ROR_BIOMES: [(&str, &str); 4] = [("BOG", "Biome_Swamp"), ("COAST", "Biome_Coastal"), ("FRST", "Biome_Forest"), ("GLND", "Biome_Grassland")];

/// The sublevel folders [`build_separate_world`] leaves out of `key` (only the Room of
/// Requirement's): every Vivarium biome but `OPENHL_ROR_BIOME`'s. The Vivariums are separate
/// kilometre-wide landscapes ±2.5–3.5 km from the Study hub (their own PlayerStarts), reached
/// only through HL's portal Blueprints; the room is a plain room without them (2026-10-16).
/// The old skip list named `Biome_<code>` folders, which don't exist (the folders are
/// `Biome_Swamp` & co.), so every Vivarium was loaded: `OPENHL_ROOM_OF_REQUIREMENT=0` keeps that.
fn ror_skip(key: &str) -> Vec<String> {
    if !key.eq_ignore_ascii_case("Sanctuary") {
        return vec![];
    }
    let biome = ror_biome();
    let legacy = std::env::var("OPENHL_ROOM_OF_REQUIREMENT").is_ok_and(|v| v == "0");
    ROR_BIOMES.iter().filter(|(code, _)| Some(*code) != biome.as_deref()).map(|(code, folder)| if legacy { format!("Biome_{code}") } else { (*folder).to_owned() }).collect()
}

/// `OPENHL_ROR_SHELL=0`: the Room of Requirement as before the ror-shell pass: every Study level
/// streams (HL's pre-reveal Room of Hidden Things included) and HL's conjured shell isn't built.
pub fn ror_shell_enabled() -> bool {
    !std::env::var("OPENHL_ROR_SHELL").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off"))
}

/// HL's revealed Room as every new Room starts (ror-shell): the reveal mission done, nothing else
/// unlocked. No expansion, no Vivarium, and HL's "clean slate" (`SanctuaryInitialCustomizationChoices`
/// `CleanSlate`: no `Nurture_SancInitialDressing0N` dressing), so each player decorates their own.
pub const ROR_REVEALED: [&str; 1] = ["Mission_SNC_01_Sanctuary_Revealed"];

/// One zone of HL's `SanctuaryStreamingController` (the Room of Requirement's streaming).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamZone {
    pub name: String,
    /// `MinimumLoad` + `ParallelLoad` package paths.
    pub levels: Vec<String>,
    /// `Locks[].SelectedData`.
    pub locks: Vec<String>,
    /// `bMustBeLockedToLoadZone`: streams only while a lock is still locked (the pre-reveal Room).
    pub must_be_locked: bool,
    pub children: Vec<String>,
}

/// HL's rule: a zone streams when its parent zone does (a zone nobody lists as a child: always)
/// and its locks are all unlocked; a must-be-locked zone instead while one of its locks isn't.
pub fn active_zones(zones: &[StreamZone], unlocked: &[&str]) -> HashSet<String> {
    let is_child: HashSet<&str> = zones.iter().flat_map(|z| z.children.iter().map(String::as_str)).collect();
    let open = |z: &StreamZone| {
        let all = z.locks.iter().all(|l| unlocked.iter().any(|u| u.eq_ignore_ascii_case(l)));
        if z.must_be_locked { z.locks.is_empty() || !all } else { all }
    };
    let mut out = HashSet::new();
    let mut stack: Vec<&StreamZone> = zones.iter().filter(|z| !is_child.contains(z.name.as_str())).collect();
    while let Some(z) = stack.pop() {
        if !open(z) || !out.insert(z.name.clone()) {
            continue;
        }
        stack.extend(z.children.iter().filter_map(|c| zones.iter().find(|x| x.name == *c)));
    }
    out
}

/// The levels only inactive zones stream (lowercase package paths, sorted).
pub fn inactive_zone_levels(zones: &[StreamZone], unlocked: &[&str]) -> Vec<String> {
    let active = active_zones(zones, unlocked);
    let lc = |z: &StreamZone| z.levels.iter().map(|l| l.to_ascii_lowercase()).collect::<Vec<_>>();
    let keep: HashSet<String> = zones.iter().filter(|z| active.contains(&z.name)).flat_map(lc).collect();
    let mut out: Vec<String> = zones.iter().filter(|z| !active.contains(&z.name)).flat_map(lc).filter(|l| !keep.contains(l)).collect();
    out.sort();
    out.dedup();
    out
}

/// HL's streaming zones in a world's root map (its `SanctuaryStreamingController`s' islands); none
/// for worlds without one.
pub fn stream_zones(p: &Provider, root: &str) -> Vec<StreamZone> {
    let Ok(h) = p.header_by_path(root) else { return vec![] };
    let mut out = vec![];
    for i in 0..h.exports.len() {
        if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX || p.class_name(&h, i) != "SanctuaryStreamingController" {
            continue;
        }
        let Ok(o) = Object::load(p, h.clone(), i) else { continue };
        for island in o.props.array("Islands").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            for z in island.array("Zones").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                let soft = |k: &str| z.array(k).unwrap_or(&[]).iter().filter_map(Value::as_soft).map(|s| s.split('.').next().unwrap_or(s).to_owned()).collect::<Vec<_>>();
                out.push(StreamZone {
                    name: z.name("ZoneName").unwrap_or_default().to_owned(),
                    levels: soft("MinimumLoad").into_iter().chain(soft("ParallelLoad")).collect(),
                    locks: z
                        .array("Locks")
                        .unwrap_or(&[])
                        .iter()
                        .filter_map(Value::as_struct)
                        .filter_map(|l| l.get("SelectedData").and_then(|v| v.as_str().or_else(|| v.as_name())).map(str::to_owned))
                        .filter(|s| !s.is_empty() && s != "None")
                        .collect(),
                    must_be_locked: z.bool("bMustBeLockedToLoadZone").unwrap_or(false),
                    children: z.array("ChildZones").unwrap_or(&[]).iter().filter_map(Value::as_name).map(str::to_owned).collect(),
                });
            }
        }
    }
    out
}

/// The Room of Requirement's levels HL doesn't stream in a freshly revealed Room ([`ROR_REVEALED`]):
/// the Room of Hidden Things, the expansions, the Vivarium doorways' unlock levels, the dressing.
/// Empty for other worlds (callers apply `OPENHL_ROR_SHELL`).
pub fn ror_dropped_levels(p: &Provider, key: &str) -> Vec<String> {
    if !key.eq_ignore_ascii_case("Sanctuary") {
        return vec![];
    }
    let Some((root, _, _)) = find_world_root(p, key) else { return vec![] };
    inactive_zone_levels(&stream_zones(p, &root), &ROR_REVEALED)
}

/// A separate world index's dropped levels (`hl.dropped`, see [`ror_dropped_levels`]).
pub fn dropped_levels(ix: &WorldIndex) -> Vec<String> {
    ix.regions.first().and_then(|r| r.hl.get("dropped")).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// The skip list a cached separate-world index was built with (`hl.skip`; none before it was kept).
fn cached_skip(ix: &WorldIndex) -> Vec<String> {
    cached_list(ix, "skip")
}

/// A separate world's cached `hl.<field>` string list (empty when absent).
fn cached_list(ix: &WorldIndex, field: &str) -> Vec<String> {
    ix.regions.first().and_then(|r| r.hl.get(field)).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// Finds a separate world's root `.umap`: a map package named exactly `key` (case-insensitive)
/// whose immediate parent folder is also named `key` — true of every family seen
/// (`/Game/Environment/Cavern_Dungeon/Maps/Cav_Dungeon_03/Cav_Dungeon_03`,
/// `/Game/Environment/Sanctuary/Sanctuary`). Returns the root path and its folder.
///
/// Three worlds keep their maps in a folder named something else
/// (docs/design/dungeons-open-world.md §1.3): `OneEyedWitch_Dungeon` and
/// `Herbology_Forgotten_Dungeon` under `Forgotten_Corridors/<X>_Corridor/`, `Sanctum_Dungeon_Cavern2`
/// under `Sanctum_Dungeon/Maps/Sanctum_Dungeon_Cavern/`. For those the root is the map named `key`
/// wherever it sits, and the third element says to take only that folder's `key` / `Sub_<key>_*`
/// maps (the folder may hold other worlds' maps).
fn find_world_root(p: &Provider, key: &str) -> Option<(String, String, bool)> {
    let roots: Vec<&str> = p.packages().filter(|(_, path, m)| *m && short(path).eq_ignore_ascii_case(key) && p.package_id(path).is_some_and(|id| p.is_map(id))).map(|(_, path, _)| path).collect();
    let strict = roots.iter().find_map(|path| {
        let folder = path.rsplit_once('/')?.0.to_owned();
        folder.rsplit('/').next()?.eq_ignore_ascii_case(key).then(|| (path.to_string(), folder, false))
    });
    strict.or_else(|| {
        let mut loose: Vec<&str> = roots.into_iter().filter(|path| path.starts_with("/Game/Environment/")).collect();
        loose.sort_unstable();
        let path = loose.first()?;
        Some((path.to_string(), path.rsplit_once('/')?.0.to_owned(), true))
    })
}

/// A loose world's own maps: `key` itself and `Sub_<key>_*` (see [`find_world_root`]).
fn own_map(path: &str, key: &str) -> bool {
    let n = short(path).to_ascii_lowercase();
    let k = key.to_ascii_lowercase();
    n == k || n.starts_with(&format!("sub_{k}_")) || n == format!("sub_{k}")
}

/// The levels a persistent map streams (its `LevelStreaming*` exports' `WorldAsset`, HL's own
/// sublevel list), as package paths.
fn streamed_levels(p: &Provider, root: &str) -> Vec<String> {
    let Ok(h) = p.header_by_path(root) else { return vec![] };
    let mut g = Gatherer::new(p, Options { world_mode: false, radius_cm: None, origin: D3::ZERO, no_placement: true });
    let mut out = vec![];
    for i in 0..h.exports.len() {
        let e = &h.exports[i];
        if e.is_template() || e.data_offset == u64::MAX || !p.class_name(&h, i).starts_with("LevelStreaming") {
            continue;
        }
        if let Some(w) = g.prop_soft(ObjRef::Export { pkg: h.id, index: i as u32 }, "WorldAsset") {
            out.push(w.split('.').next().unwrap_or(&w).to_owned());
        }
    }
    out
}

/// rc144: `OPENHL_DUNGEON_SHARED_LEVELS=0`: a separate world as before rc144, without [`shared_levels`].
fn shared_levels_enabled() -> bool {
    !std::env::var("OPENHL_DUNGEON_SHARED_LEVELS").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off"))
}

/// rc144: a level a world's root (in `folder`) keeps always loaded from a sibling folder of the same family.
fn is_shared_level(folder: &str, path: &str, always_loaded: bool) -> bool {
    let Some((family, _)) = folder.rsplit_once('/') else { return false };
    let lower = path.to_ascii_lowercase();
    always_loaded && lower.starts_with(&format!("{}/", family.to_ascii_lowercase())) && !lower.starts_with(&format!("{}/", folder.to_ascii_lowercase()))
}

/// rc144: the levels a world's root keeps always loaded from a sibling folder (both Pensieve tombs stream
/// `Sanctum_Dungeon/Maps/Pensieve_Boss_Room`, the arena their Tomb Protector boss volume stands in; no other
/// dungeon has one), and for such a world every level its root streams → the root (placement hints: HL's
/// `LevelTransform` moves `Pensieve_Tomb_2_Tech`, boss volume included, 1.1 km onto the tomb and the arena).
/// Empty for every other world, and with `OPENHL_DUNGEON_SHARED_LEVELS=0`.
pub fn shared_levels(p: &Provider, key: &str) -> (Vec<String>, BTreeMap<String, String>) {
    let s = root_streams(p, key);
    (if shared_levels_enabled() { s.shared } else { vec![] }, s.hints)
}

/// rc146: `OPENHL_DUNGEON_ROOT_PLACEMENT=0`: a separate world without shared levels keeps every level unplaced, as
/// before rc146 (only [`shared_levels`]' worlds are placed by their root).
fn root_placement_enabled() -> bool {
    !std::env::var("OPENHL_DUNGEON_ROOT_PLACEMENT").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off"))
}

/// rc146: the levels of a world's own folder its root streams with a `LevelTransform` that moves them (HL turns
/// Hogsmeade_Dungeon_02's `CaveRender` 180 degrees onto the dungeon, and moves seven Hogwarts_Dungeon_02 levels,
/// `_Tech` included, 114 m onto their `_Transition` door and HL's own probe lighting). Such a world's levels are
/// placed by its root, as [`shared_levels`]' are (its hints). Empty for a world with shared levels (rc144 places
/// those), for every world without such a level, and with `OPENHL_DUNGEON_ROOT_PLACEMENT=0`. The index's
/// `hl.root_placed`: its tier is rebuilt when the list changes.
pub fn root_placed_levels(p: &Provider, key: &str) -> Vec<String> {
    root_streams(p, key).placed
}

/// What a world's root streams: its shared levels (data only, before their escape), the own-folder levels it moves
/// ([`root_placed_levels`], escape applied), and the placement hints (every streamed level → the root) when it has
/// either.
struct RootStreams {
    shared: Vec<String>,
    placed: Vec<String>,
    hints: BTreeMap<String, String>,
}

fn root_streams(p: &Provider, key: &str) -> RootStreams {
    let mut out = RootStreams { shared: vec![], placed: vec![], hints: BTreeMap::new() };
    let Some((root, folder, loose)) = find_world_root(p, key) else { return out };
    let Ok(h) = p.header_by_path(&root) else { return out };
    let mut g = Gatherer::new(p, Options { world_mode: false, radius_cm: None, origin: D3::ZERO, no_placement: true });
    let mut streamed = vec![];
    let own = format!("{}/", folder.to_ascii_lowercase());
    for i in 0..h.exports.len() {
        let e = &h.exports[i];
        let class = p.class_name(&h, i);
        if e.is_template() || e.data_offset == u64::MAX || !class.starts_with("LevelStreaming") {
            continue;
        }
        let r = ObjRef::Export { pkg: h.id, index: i as u32 };
        let Some(w) = g.prop_soft(r, "WorldAsset") else { continue };
        let path = w.split('.').next().unwrap_or(&w).to_owned();
        let map = p.package_id(&path).filter(|&id| p.is_map(id)).map(|id| p.package_path(id).unwrap_or(&path).to_owned());
        if !loose
            && is_shared_level(&folder, &path, class == "LevelStreamingAlwaysLoaded")
            && let Some(m) = &map
        {
            out.shared.push(m.clone());
        }
        if path.to_ascii_lowercase().starts_with(&own)
            && let Some(m) = &map
            && g.prop_struct(r, "LevelTransform").is_some_and(|t| moves(&t))
        {
            out.placed.push(m.clone());
        }
        streamed.push(path);
    }
    out.shared.sort();
    out.shared.dedup();
    out.placed.sort();
    out.placed.dedup();
    if !out.shared.is_empty() || !root_placement_enabled() {
        out.placed.clear();
    }
    let hinted = (shared_levels_enabled() && !out.shared.is_empty()) || !out.placed.is_empty();
    if hinted {
        out.hints = streamed.into_iter().map(|l| (l.to_lowercase(), root.clone())).collect();
    }
    out
}

/// Whether a `LevelTransform` moves its level (more than 1 cm, or any turn or scale).
fn moves(t: &crate::props::Properties) -> bool {
    use crate::props::Value;
    let tr = t.vector("Translation").unwrap_or([0.0; 3]);
    let q = t.get("Rotation").and_then(|v| if let Value::Quat(q) = v { Some(*q) } else { None }).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let s = t.vector("Scale3D").unwrap_or([1.0; 3]);
    tr.iter().any(|v| v.abs() > 1.0) || q[..3].iter().any(|v| v.abs() > 1e-5) || s.iter().any(|v| (v - 1.0).abs() > 1e-5)
}

/// Every map package under `folder` (its root's siblings, recursively), except subfolders whose
/// name starts with one of `skip_prefixes`.
fn collect_world_maps(p: &Provider, folder: &str, skip_prefixes: &[&str]) -> Vec<String> {
    let prefix = format!("{folder}/");
    let mut out: Vec<String> = p
        .packages()
        .filter(|(_, path, m)| *m && path.starts_with(&prefix) && p.package_id(path).is_some_and(|id| p.is_map(id)))
        .map(|(_, path, _)| path.to_owned())
        .filter(|path| !skip_prefixes.iter().any(|s| path[prefix.len()..].starts_with(s)))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Builds one separate world's index on demand: a single always-loaded `dungeon` region holding
/// the root umap plus every sublevel under its folder (Render/Lighting/Tech/Nav/Col/Audio/VFX/
/// Mission variants — found generically, not by guessing suffixes). `origin_ue_cm` is `[0,0,0]`:
/// these worlds sit in their own small local frame near the engine origin
/// (docs/research/area-streaming.md §2.1), unlike the Overland's castle-centred origin.
pub fn build_separate_world(p: &Provider, build_id: &str, key: &str) -> Result<WorldIndex> {
    let t0 = std::time::Instant::now();
    let mut notes = vec![];
    let Some((root, folder, loose)) = find_world_root(p, key) else {
        anyhow::bail!("{key}: no root umap found (expected a map named `{key}` under a `{key}` folder)");
    };
    // Room of Requirement: basic biome switching (docs/design/dungeons.md "Next"). HL chooses one
    // of four interchangeable `Biome_{BOG,COAST,FRST,GLND}` subtrees at the altar, re-streamed
    // through their own `_StreamingTunnel` levels in place of a loading screen; that in-world
    // altar interaction is a later milestone. For now the choice is made once, up front, by
    // `OPENHL_ROR_BIOME` (unset = the Study hub shell alone, as before) — a dev-level switch, not
    // the real UX, but real content: the client and server both read it the same way, so whichever
    // biome is named is the one actually streamed and collided with, not a stub.
    let biome = ror_biome();
    let skip = ror_skip(key);
    let skip: Vec<&str> = skip.iter().map(String::as_str).collect();
    let mut detail = collect_world_maps(p, &folder, &skip);
    if loose {
        let streamed = streamed_levels(p, &root);
        detail.retain(|d| own_map(d, key) || streamed.iter().any(|s| s.eq_ignore_ascii_case(d)));
        notes.push(format!("{key}: its maps sit under {folder} (not a `{key}` folder); {} streamed by its root", streamed.len()));
    }
    detail.retain(|d| !d.eq_ignore_ascii_case(&root));
    // ror-shell: the Room streams what HL streams in a freshly revealed Room (no Room of Hidden Things).
    let dropped = if ror_shell_enabled() { ror_dropped_levels(p, key) } else { vec![] };
    if !dropped.is_empty() {
        let n = detail.len();
        detail.retain(|d| !dropped.contains(&d.to_ascii_lowercase()));
        notes.push(format!("{key}: {} level(s) HL streams only before the reveal or after an unlock left out (OPENHL_ROR_SHELL=0 keeps them)", n - detail.len()));
    }
    detail.insert(0, root.clone());
    notes.push(format!(
        "{key}: root {root}, {} sublevel(s) under {folder}{}",
        detail.len() - 1,
        biome.as_ref().filter(|_| key.eq_ignore_ascii_case("Sanctuary")).map_or_else(String::new, |b| format!(" (Room of Requirement biome: {b})"))
    ));
    let (shared, streamer_of) = shared_levels(p, key);
    if !shared.is_empty() {
        notes.push(format!("{key}: {} shared level(s) its root keeps loaded from a sibling folder, placed by the root", shared.len()));
        detail.extend(shared.iter().cloned());
    }
    let root_placed = root_placed_levels(p, key);
    if !root_placed.is_empty() {
        notes.push(format!("{key}: {} level(s) its root moves with a LevelTransform; every level placed by the root (OPENHL_DUNGEON_ROOT_PLACEMENT=0 leaves them unplaced)", root_placed.len()));
    }
    // `skip` also lists the dropped levels, so a build without them rebuilds this index (and back).
    let mut hl = serde_json::json!({"world_key": key, "root": root, "ror_biome": biome, "skip": skip.iter().map(|s| (*s).to_owned()).chain(dropped.iter().cloned()).collect::<Vec<_>>(), "dropped": dropped, "shared": shared});
    // rc146: only in a world that has such levels (every other world's index is as before).
    if !root_placed.is_empty() {
        hl["root_placed"] = serde_json::json!(root_placed);
    }
    let region = Region { key: "dungeon".into(), kind: "dungeon".into(), always_loaded: true, stream_radius_m: 1.0e9, detail, hl, ..Default::default() };
    Ok(WorldIndex { format: INDEX_FORMAT, build: build_id.to_owned(), origin_ue_cm: [0.0, 0.0, 0.0], regions: vec![region], streamer_of, notes, build_ms: t0.elapsed().as_secs_f64() * 1000.0, ..Default::default() })
}

/// [`load_or_build`] for one separate world: cached at `path`, keyed by format + build + world key
/// (+ the Room of Requirement's current `ror_biome`, so flipping `OPENHL_ROR_BIOME` rebuilds
/// instead of silently reusing a cache built for a different biome or the hub alone).
pub fn load_or_build_separate_world(p: &Provider, build_id: &str, key: &str, path: &std::path::Path, force: bool) -> Result<(WorldIndex, bool)> {
    if !force
        && let Ok(b) = std::fs::read(path)
        && let Ok(ix) = serde_json::from_slice::<WorldIndex>(&b)
        && ix.format == INDEX_FORMAT
        && ix.build == build_id
        && ix.regions.first().and_then(|r| r.hl.get("world_key")).and_then(|v| v.as_str()) == Some(key)
        && ix.regions.first().and_then(|r| r.hl.get("ror_biome")).and_then(|v| v.as_str()).map(str::to_owned) == ror_biome()
        && cached_skip(&ix) == ror_skip(key).into_iter().chain(if ror_shell_enabled() { ror_dropped_levels(p, key) } else { vec![] }).collect::<Vec<_>>()
        // rc144: an index built before (or without) the world's shared levels is rebuilt (absent = none).
        && cached_list(&ix, "shared") == shared_levels(p, key).0
        // rc146: an index built before (or without) the root's placement of its moved levels is rebuilt.
        && cached_list(&ix, "root_placed") == root_placed_levels(p, key)
    {
        return Ok((ix, true));
    }
    let ix = build_separate_world(p, build_id, key)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::cache::write_file_atomic(path, &serde_json::to_vec_pretty(&ix)?)?;
    Ok((ix, false))
}

/// HL's own way out of a separate world: the `BP_LevelChange*` actor placed in its root map (the
/// Room of Requirement's `BP_LevelChange_Hogwarts` in `Sanctuary.umap`, standing at the
/// `BP_Sanc_DoorofRequirement` door that leads back to the castle's 7th floor). Returns its root's
/// position in the world's own local Bevy frame (metres; separate worlds' origin is `[0,0,0]`, so
/// `bevy = (ue.x, ue.z, ue.y) * 0.01`) and the actor's name. When there are several, the one
/// named after Hogwarts wins, else the one nearest the origin. Reads one map header and a few
/// objects: cheap, so the client and the server both resolve it independently and agree.
pub fn level_change_exit(p: &Provider, key: &str) -> Option<([f32; 3], String)> {
    let (root, _, _) = find_world_root(p, key)?;
    let h = p.header_by_path(&root).ok()?;
    let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false });
    let placement = g.resolve_placement(&root, 0);
    let mut found: Vec<(bool, f64, [f32; 3], String)> = vec![];
    for k in 0..h.exports.len() {
        let e = &h.exports[k];
        if e.is_template() || e.data_offset == u64::MAX || !p.class_name(&h, k).starts_with("BP_LevelChange") {
            continue;
        }
        let actor = ObjRef::Export { pkg: h.id, index: k as u32 };
        if g.obj(actor).is_none() {
            continue;
        }
        let Some(rc) = g.prop_obj(actor, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. })) else { continue };
        let w = Xf::compose(g.component_level_xf(rc, 0), placement);
        let bevy = [(w.t.x * 0.01) as f32, (w.t.z * 0.01) as f32, (w.t.y * 0.01) as f32];
        found.push((!e.name.to_ascii_lowercase().contains("hogwarts"), w.t.len(), bevy, e.name.clone()));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    found.into_iter().next().map(|(_, _, t, n)| (t, n))
}

/// Loads the cached index from `path`, or builds and caches it.
pub fn load_or_build(p: &Provider, build_id: &str, path: &std::path::Path, force: bool) -> Result<(WorldIndex, bool)> {
    if !force
        && let Ok(b) = std::fs::read(path)
        && let Ok(ix) = serde_json::from_slice::<WorldIndex>(&b)
        && ix.format == INDEX_FORMAT
        && ix.build == build_id
    {
        return Ok((ix, true));
    }
    let ix = build(p, build_id)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Floats to 4 decimals (0.1 µm in cm, ~0.01° in quaternions): keeps the file compact.
    fn round(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Number(n) if n.is_f64() => {
                let x = (n.as_f64().unwrap_or(0.0) * 1e4).round() / 1e4;
                *v = serde_json::json!(x);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(round),
            serde_json::Value::Object(o) => o.values_mut().for_each(round),
            _ => {}
        }
    }
    let mut v = serde_json::to_value(&ix)?;
    round(&mut v);
    crate::cache::write_file_atomic(path, &serde_json::to_vec(&v)?)?;
    Ok((ix, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc144: a shared level is one the root keeps always loaded from a sibling folder of its family (the
    /// Pensieve tombs' boss arena); its own folder, mission maps, other families and dynamic levels are not.
    #[test]
    fn shared_levels_are_always_loaded_siblings() {
        let tomb = "/Game/Environment/Sanctum_Dungeon/Maps/Pensieve_Tomb_2";
        assert!(is_shared_level(tomb, "/Game/Environment/Sanctum_Dungeon/Maps/Pensieve_Boss_Room/Pensieve_Boss_render", true));
        assert!(!is_shared_level(tomb, "/Game/Environment/Sanctum_Dungeon/Maps/Pensieve_Boss_Room/Pensieve_Boss", false), "dynamic");
        assert!(!is_shared_level(tomb, "/Game/Environment/Sanctum_Dungeon/Maps/Pensieve_Tomb_2/Pensieve_Tomb_2_Tech", true), "its own folder");
        assert!(!is_shared_level("/Game/Environment/Sanctum_Dungeon/Maps/Sanctum_Dungeon_Cavern", "/Game/Environment/Hogwarts/SUB_Sanctum/SUB_Sanctum_Render", true), "another family");
        assert!(!is_shared_level("/Game/Environment/Cavern_Dungeon/Maps/Cav_Dungeon_06", "/Game/Environment/Lighting/Levels/LV_Physical_Exposure", true));
        assert!(!is_shared_level("/Game/Environment/Cairn_Dungeon/Maps/Cairn_Dungeon_3", "/Game/Levels/Missions/M_EVL_02_Cairn", false));
    }

    /// rc146: a root `LevelTransform` moves its level when it shifts it by more than 1 cm or turns or scales it
    /// (Hogsmeade_Dungeon_02's `CaveRender`: 180 degrees; Hogwarts_Dungeon_02's seven levels: 114 m); HL's identity
    /// transform (and a sub-centimetre one) does not, so every other world keeps its levels unplaced.
    #[test]
    fn root_level_transforms_that_move() {
        use crate::props::{Properties, Property, Value};
        let t = |tr: [f32; 3], q: [f32; 4], s: [f32; 3]| {
            Properties(vec![
                Property { name: "Rotation".into(), array_index: 0, value: Value::Quat(q) },
                Property { name: "Translation".into(), array_index: 0, value: Value::Vector(tr) },
                Property { name: "Scale3D".into(), array_index: 0, value: Value::Vector(s) },
            ])
        };
        let id = [0.0, 0.0, 0.0, 1.0];
        assert!(!moves(&t([0.0; 3], id, [1.0; 3])), "identity");
        assert!(!moves(&Properties(vec![])), "no fields = identity");
        assert!(!moves(&t([0.4, -0.3, 0.0], id, [1.0; 3])), "under a centimetre");
        assert!(moves(&t([-29110.0, 15650.0, 510.0], [0.0, 0.0, 1.0, 0.0], [1.0; 3])), "Hogsmeade_Dungeon_02 CaveRender");
        assert!(moves(&t([11400.0, 7050.0, 150.0], id, [1.0; 3])), "Hogwarts_Dungeon_02 Tech");
        assert!(moves(&t([0.0; 3], [0.0, 0.0, 0.70710677, 0.70710677], [1.0; 3])), "a turn alone");
        assert!(moves(&t([0.0; 3], id, [1.0, 1.0, 1.5])), "a scale alone");
    }

    /// The Room of Requirement leaves out HL's real Vivarium folders (not the `Biome_<code>` names
    /// that never matched); no other world skips anything; an index cached with another list is
    /// rebuilt.
    #[test]
    fn room_of_requirement_skips_the_vivariums() {
        if std::env::var_os("OPENHL_ROR_BIOME").is_some() || std::env::var_os("OPENHL_ROOM_OF_REQUIREMENT").is_some() {
            return;
        }
        assert_eq!(ror_skip("Sanctuary"), ["Biome_Swamp", "Biome_Coastal", "Biome_Forest", "Biome_Grassland"]);
        assert!(ror_skip("Cav_Dungeon_03").is_empty());
        let maps = ["Biome_Coastal/SUB_Biome_COAST_Terrain", "SUB_Sanctuary_Study/SUB_Study", "SUB_Global_Light"];
        let skip = ror_skip("Sanctuary");
        let kept: Vec<&str> = maps.iter().copied().filter(|m| !skip.iter().any(|s| m.starts_with(s.as_str()))).collect();
        assert_eq!(kept, ["SUB_Sanctuary_Study/SUB_Study", "SUB_Global_Light"]);
        let ix = |hl: serde_json::Value| WorldIndex { regions: vec![Region { hl, ..Default::default() }], ..Default::default() };
        assert!(cached_skip(&ix(serde_json::json!({"world_key": "Sanctuary"}))).is_empty(), "an index from before `hl.skip`");
        assert_eq!(cached_skip(&ix(serde_json::json!({"skip": ror_skip("Sanctuary")}))), ror_skip("Sanctuary"));
    }

    /// HL's Study zones (`Sanctuary.umap`'s `SanctuaryStreamingController`, reduced): a revealed Room
    /// streams the hub and nothing gated behind an unlock; the pre-reveal Room of Hidden Things (must be
    /// locked on the reveal) and its child zone go; a level an active zone also streams stays.
    #[test]
    fn revealed_room_streams_hls_active_zones() {
        let z = |name: &str, levels: &[&str], locks: &[&str], must: bool, kids: &[&str]| StreamZone {
            name: name.into(),
            levels: levels.iter().map(|l| format!("/Game/S/{l}")).collect(),
            locks: locks.iter().map(|l| (*l).to_owned()).collect(),
            must_be_locked: must,
            children: kids.iter().map(|k| (*k).to_owned()).collect(),
        };
        let zones = vec![
            z("Study_Hub", &["Hub", "Hub_Structure", "LD_P"], &[], false, &["Study_BOG_Unlock", "Study_Dressing01"]),
            z("Study_BOG_Unlock", &["BOG_Unlock", "BOG_Unlock_Structure"], &["Nurture_BiomeUnlock_Swamp"], false, &[]),
            z("Study_Dressing01", &["Hub_Dressing_Potnr"], &["Nurture_SancInitialDressing01"], false, &[]),
            z("Study_EXP_1", &["EXP_1"], &["Nurture_SancExpansion01"], false, &["Study_EXP_1&2_Lighting"]),
            z("Study_EXP_1&2_Lighting", &["EXP_2_Light_P"], &["Nurture_SancExpansion03"], true, &[]),
            z("Study_RoHT", &["RoHT", "RoHT_Structure", "LD_P"], &["Mission_SNC_01_Sanctuary_Revealed"], true, &["Study_RoHT_Decor"]),
            z("Study_RoHT_Decor", &["RoHT_Decor_P"], &[], false, &[]),
        ];
        let active = active_zones(&zones, &ROR_REVEALED);
        let mut a: Vec<&str> = active.iter().map(String::as_str).collect();
        a.sort();
        assert_eq!(a, ["Study_Hub"]);
        let dropped = inactive_zone_levels(&zones, &ROR_REVEALED);
        assert_eq!(dropped.len(), 8, "{dropped:?}");
        assert!(!dropped.contains(&"/game/s/ld_p".to_owned()), "the hub streams LD_P too");
        assert!(dropped.contains(&"/game/s/roht_decor_p".to_owned()) && dropped.contains(&"/game/s/exp_2_light_p".to_owned()));
        // Before the reveal HL streams the Room of Hidden Things and its decor.
        let pre = active_zones(&zones, &[]);
        assert!(pre.contains("Study_RoHT") && pre.contains("Study_RoHT_Decor"));
        // An expansion unlocked (not the third): its lighting zone streams with it.
        let exp = active_zones(&zones, &["Mission_SNC_01_Sanctuary_Revealed", "Nurture_SancExpansion01"]);
        assert!(exp.contains("Study_EXP_1&2_Lighting"));
    }

    /// The Cairn C torch-puzzle template's set (as read from the retail paks, 2026-10-15): the room,
    /// its parts, both lighting levels and the hallway's inner half stay; navigation goes.
    #[test]
    fn vault_template_levels() {
        let m = "/Game/Environment/Vaults/Maps/";
        let deps: Vec<String> = ["Vault_Cairn_C_TorchPuzzle_Parts_1", "Vault_Cairn_C_TorchPuzzle_Nav", "Vault_Cairn_C_MagicTriggerPuzzle_Lighting", "Vault_HallwayLeft_Inside01", "Vault_Cairn_C_Lighting", "Vault_Cairn_C_Audio", "Vault_Cairn_C_Main"]
            .iter()
            .map(|n| format!("{m}{n}"))
            .collect();
        let got = vault_levels(&format!("{m}Vault_Cairn_C_Main"), &deps);
        let names: Vec<&str> = got.iter().map(|l| short(l)).collect();
        assert_eq!(names, ["Vault_Cairn_C_Main", "Vault_Cairn_C_TorchPuzzle_Parts_1", "Vault_Cairn_C_MagicTriggerPuzzle_Lighting", "Vault_HallwayLeft_Inside01", "Vault_Cairn_C_Lighting"]);
    }

    #[test]
    fn vault_keys_are_unique_and_never_clash_with_existing_regions() {
        let mut used: HashSet<String> = ["vault_hn_au_feature_vaulthallwaycairnl_02".to_owned()].into_iter().collect();
        assert_eq!(vault_region_key("olf_hn_au_feature_vaulthallwaycairnl_02", &mut used), "vault_hn_au_feature_vaulthallwaycairnl_02_2");
        assert_eq!(vault_region_key("olf_hn_au_feature_vaulthallwaycairnl_02", &mut used), "vault_hn_au_feature_vaulthallwaycairnl_02_3");
        assert_eq!(vault_region_key("oli_hn_ay_feature_vault_01_render", &mut used), "vault_hn_ay_feature_vault_01_render");
        assert_eq!(vault_region_key("ol_hn_au", &mut used), "vault_hn_au");
    }

    /// Two instances of one template: every level maps to both placements; the town / feature
    /// regions without `hl.vault` contribute nothing.
    #[test]
    fn vault_placements_list_every_instance() {
        let set = |t: [f64; 3]| StreamingSet { placement: Some((t, [0.0, 0.0, 0.0, 1.0], [1.0; 3])), ..Default::default() };
        let vault = |key: &str, t: [f64; 3]| Region {
            key: key.into(),
            kind: "feature".into(),
            detail: vec!["/Game/Environment/Vaults/Maps/Vault_Cairn_C_Main".into(), "/Game/Environment/Vaults/Maps/Vault_Cairn_C_Lighting".into()],
            hl: serde_json::json!({"vault": true}),
            streaming: vec![set(t)],
            ..Default::default()
        };
        let town = Region { key: "hm_x".into(), kind: "town".into(), detail: vec!["/Game/x/Vault_Cairn_C_Main".into()], hl: serde_json::json!({}), streaming: vec![set([9.0; 3])], ..Default::default() };
        let ix = WorldIndex { regions: vec![vault("vault_a", [357980.0, -544041.0, -87197.0]), vault("vault_b", [1.0, 2.0, 3.0]), town.clone()], ..Default::default() };
        assert!(ix.regions[0].is_vault() && !town.is_vault());
        let p = ix.vault_placements();
        let main = &p["/game/environment/vaults/maps/vault_cairn_c_main"];
        assert_eq!(main.len(), 2);
        assert_eq!(main[0].t.arr(), [357980.0, -544041.0, -87197.0]);
        assert_eq!(p.len(), 2, "only the vault regions' levels");
        assert!(town.instance_placement().is_some());
    }

    /// Long hallways (HL's trigger 237 m from the room on `CO_BM` CaveL) widen the radius; short
    /// ones keep the 150 m floor.
    #[test]
    fn vault_radius_covers_hls_trigger() {
        let room = (D3::new(0.0, 0.0, 0.0), D3::new(1000.0, 1000.0, 500.0));
        let near = (D3::new(-3000.0, 0.0, 0.0), D3::new(0.0, 1000.0, 500.0));
        let far = (D3::new(-23700.0, 0.0, 0.0), D3::new(0.0, 1000.0, 500.0));
        assert!((farthest_corner_m(near, room) - 30.0).abs() < 1e-6);
        assert_eq!(vault_stream_radius(farthest_corner_m(near, room)), VAULT_STREAM_RADIUS_M);
        assert!((vault_stream_radius(farthest_corner_m(far, room)) - 267.0).abs() < 1e-6);
    }

    /// A whirlpool landing inside the room marks it dive-entered; one elsewhere does not.
    #[test]
    fn dive_vaults_are_found_by_their_whirlpools() {
        let b = (D3::new(0.0, 0.0, -30000.0), D3::new(10000.0, 10000.0, -14000.0));
        let t = |dest: [f64; 3]| SwimTeleport { dest, ..Default::default() };
        assert!(dive_entered(b, &[t([5000.0, 5000.0, -29900.0])]));
        assert!(!dive_entered(b, &[t([5000.0, 5000.0, -9000.0])]), "the surface whirlpool's own spot");
        assert!(!dive_entered(b, &[]));
    }

    #[test]
    fn vaults_escape_reads_openhl_vaults() {
        // Unset or anything but "0": on (the variable is not set in the test environment).
        if std::env::var_os("OPENHL_VAULTS").is_none() {
            assert!(vaults_enabled());
        }
    }

    #[test]
    fn wing_keys_and_classes() {
        assert_eq!(wing_key("/Game/Environment/Hogwarts/SUB_ClockTowerCourtyard/SUB_ClockTowerCourtyard_STREAM"), "hw_clocktowercourtyard");
        assert_eq!(wing_key("/Game/x/SUB_HW_Cluster_A"), "hw_cluster_a");
        assert_eq!(classify("/Game/x/SUB_A_EXT", false), "detail");
        assert_eq!(classify("/Game/x/SUB_A_EXT_LOD1", true), "lod");
        assert_eq!(classify("/Game/x/SUB_A_TECH", false), "interior_tech");
        assert_eq!(classify("/Game/x/SUB_A_Int", false), "interior");
        assert_eq!(wing_folder("/Game/Environment/Hogwarts/SUB_A/X/Y"), "/Game/Environment/Hogwarts/SUB_A");
    }

    /// `discover_holidays`'s sibling match (same base/dcore/dcore_bare logic) for the two
    /// holiday maps `openhl assets index` reported unplaced: `SUB_Christmas_EntranceHallWing`
    /// (sibling `SUB_EntranceHall_Ext`) and `SUB_ViaductEntrance_Balcony_Christmas` (sibling
    /// `SUB_ViaductEntrance_EXT`) — neither's `dcore` (with its `_ext` suffix) prefix-matched
    /// `base_core` either way until `strip_core_suffix` dropped that suffix.
    #[test]
    fn holiday_siblings_with_umap_suffix() {
        for (holiday, sibling) in [("sub_christmas_entrancehallwing", "sub_entrancehall_ext"), ("sub_viaductentrance_balcony_christmas", "sub_viaductentrance_ext")] {
            let h = holiday_of(holiday).expect("holiday name");
            let base = holiday.replace(&format!("_{h}"), "").replace(&format!("{h}_"), "");
            let base_core = base.trim_start_matches("sub_");
            let dcore = sibling.trim_start_matches("sub_");
            let dcore_bare = strip_core_suffix(dcore);
            assert_ne!(dcore_bare, dcore, "{sibling}: expected a stripped umap suffix");
            assert!(dcore_bare.starts_with(base_core) || base_core.starts_with(dcore_bare), "{holiday} (base_core {base_core:?}) should now match {sibling} (dcore_bare {dcore_bare:?})");
            // The old (pre-fix) comparison must indeed have failed both ways, confirming this
            // case needed the fallback (not just always-true prefix logic).
            assert!(!(dcore.starts_with(base_core) || base_core.starts_with(dcore)), "{holiday} unexpectedly already matched {sibling} without stripping");
        }
    }
}
