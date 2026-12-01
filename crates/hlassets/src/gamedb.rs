//! The game's SQLite database (PhoenixGameData), extracted to the local cache.
//!
//! Dev fallback: `OPENHL_GAMEDB=<path to .sqlite>` opens that file instead of
//! the retail copy (e.g. the Creator Kit's). [`GameDb::source`] says which.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};

use crate::locate::{Install, cache_dir};
use crate::pak;

pub const ENTRY_SUFFIX: &str = "PhoenixGameData.sqlite";

/// Where the opened database came from.
#[derive(Clone, Debug)]
pub enum DbSource {
    /// Extracted from a retail pak into the cache.
    Retail { pak: PathBuf, entry: String, cached: PathBuf },
    /// `OPENHL_GAMEDB` dev override.
    EnvOverride(PathBuf),
}

impl fmt::Display for DbSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbSource::Retail { pak, entry, cached } => write!(
                f,
                "retail pak {} :: {entry} -> {}",
                pak.file_name().unwrap_or_default().to_string_lossy(),
                cached.display()
            ),
            DbSource::EnvOverride(p) => write!(f, "DEV OVERRIDE (OPENHL_GAMEDB) {}", p.display()),
        }
    }
}

/// Read-only handle on PhoenixGameData.
pub struct GameDb {
    conn: Connection,
    pub source: DbSource,
}

impl GameDb {
    /// Opens the override if set, else extracts (once per build id) and opens the retail copy.
    /// The retail entry is Oodle-compressed (built-in decoder; [`pak::OodleRequired`] only if an
    /// `OPENHL_OODLE` DLL fails to load).
    pub fn open(install: &Install) -> Result<Self> {
        if let Some(p) = std::env::var_os("OPENHL_GAMEDB") {
            let p = PathBuf::from(p);
            return Ok(Self { conn: open_ro(&p)?, source: DbSource::EnvOverride(p) });
        }
        let (pak_path, entry) = pak::find_entry(install, ENTRY_SUFFIX)?
            .with_context(|| format!("no retail pak entry ends with {ENTRY_SUFFIX}"))?;
        let cached = cache_dir(&install.build_id)?.join(ENTRY_SUFFIX);
        if !cached.is_file() {
            pak::extract(install, &pak_path, &entry, &cached)?;
        }
        Ok(Self { conn: open_ro(&cached)?, source: DbSource::Retail { pak: pak_path, entry, cached } })
    }

    /// Number of tables.
    pub fn table_count(&self) -> Result<i64> {
        self.count("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'")
    }

    /// Rows in `FastTravelLocations`.
    pub fn fast_travel_count(&self) -> Result<i64> {
        self.count("SELECT COUNT(*) FROM FastTravelLocations")
    }

    /// Rows in `Locations`.
    pub fn location_count(&self) -> Result<i64> {
        self.count("SELECT COUNT(*) FROM Locations")
    }

    /// Every row of `FastTravelLocations` (floo-map.md): 176 rows, mixing real player-usable
    /// fast-travel/Floo points with one-off mission/cutscene teleport markers. Raw UE units;
    /// `client::floo::data` (also compiled into `openhl-server`) filters and converts them.
    pub fn fast_travel_rows(&self) -> Result<Vec<FastTravelRow>> {
        fast_travel_rows(&self.conn)
    }

    /// Every row of `DungeonEntrances` (backlog item 4, docs/design/dungeons.md): the 47
    /// entrance/exit markers into HL's separate worlds (dungeons, caves, the Room of
    /// Requirement, vaults, Pensieve tombs).
    pub fn dungeon_entrance_rows(&self) -> Result<Vec<DungeonEntranceRow>> {
        dungeon_entrance_rows(&self.conn)
    }

    /// `LevelName` of every `SchedulesForLevels` row with `DEV_ShippingLevel = 1`, minus the
    /// Overland itself and the intro: the separate worlds a `DungeonEntrances` row can open
    /// (docs/research/area-streaming.md §2.1).
    pub fn dungeon_world_keys(&self) -> Result<Vec<String>> {
        dungeon_world_keys(&self.conn)
    }

    /// Every row of `KnowledgeInvestigatable` (docs/design/collectibles.md): 236 placed Field
    /// Guide pages (`Collect_*_AccioPage*`), moth paintings (`Collect_*_MothFrame*`) and the lone
    /// astronomy telescope (`KIO_HW_Astronomy*`), all sharing the one `BP_Knowledge_Investigatable_Object_C`
    /// "ghost page hint" class (docs/research/world-objects.md §1a).
    pub fn knowledge_investigatable_rows(&self) -> Result<Vec<NamedPoint>> {
        named_points(&self.conn, "KnowledgeInvestigatable", None)
    }

    /// `KnowledgeLocations` rows named `KO_Demiguise_*` (30 of 140 — the rest are enemy
    /// kill-location markers, out of scope here).
    pub fn demiguise_statue_rows(&self) -> Result<Vec<NamedPoint>> {
        named_points(&self.conn, "KnowledgeLocations", Some("KO_Demiguise%"))
    }

    /// `MiscLocations` rows named `FlyingBroom_Balloon_*` (32 of 1,682 — that table is mostly
    /// chest spawn markers, already covered by the `chest` object family).
    pub fn balloon_rows(&self) -> Result<Vec<NamedPoint>> {
        named_points(&self.conn, "MiscLocations", Some("FlyingBroom_Balloon%"))
    }

    /// Real, shipped Merlin Trial instances (docs/design/collectibles.md "Merlin Trials"):
    /// `SphinxPuzzleInstance` rows whose `WorldName = 'Overland'` and type is `LumosPuzzleV1` or
    /// `PulleyPuzzleV1` — the two simple types this milestone wires up. Every other row in that
    /// table (almost all `ObeliskPuzzleV1` map-icon markers, or dev sandbox levels named
    /// `Untitled_*`/`HoloSphinxPuzzle`) is not a real placement; see the design doc for how this
    /// was verified against the data.
    pub fn sphinx_trial_rows(&self) -> Result<Vec<SphinxTrialRow>> {
        sphinx_trial_rows(&self.conn)
    }

    /// HL's Room of Requirement conjuration data ([`conjuration_rows`]).
    pub fn conjuration_rows(&self) -> Result<ConjurationRows> {
        conjuration_rows(&self.conn)
    }

    /// The underlying connection, for typed lookups built elsewhere.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Every row of a read-only query, each column as text (`NULL` → `None`; numbers formatted).
    /// For small lookup tables read by crates without their own sqlite dependency (the map
    /// screen's regions / icons, `client::hlui::mapdata`).
    pub fn text_rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
        use rusqlite::types::ValueRef;
        let mut stmt = self.conn.prepare(sql).with_context(|| sql.to_owned())?;
        let n = stmt.column_count();
        let rows = stmt.query_map([], |r| {
            (0..n)
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        ValueRef::Null => None,
                        ValueRef::Integer(v) => Some(v.to_string()),
                        ValueRef::Real(v) => Some(v.to_string()),
                        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn count(&self, sql: &str) -> Result<i64> {
        self.conn.query_row(sql, [], |r| r.get(0)).with_context(|| sql.to_owned())
    }
}

/// Reads every row of `FastTravelLocations` from an already-open read-only connection
/// (`openhl-server` opens the cached sqlite file directly, the same way `population.rs` does,
/// without needing an [`Install`] — see [`GameDb::fast_travel_rows`] for the client side).
pub fn fast_travel_rows(conn: &Connection) -> Result<Vec<FastTravelRow>> {
    let mut stmt = conn.prepare("SELECT Name, LocationX, LocationY, LocationZ, WorldName, IsSaveLocation, IsFloo, ZRot, ShowOnMap FROM FastTravelLocations")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(FastTravelRow {
                name: r.get(0)?,
                x: r.get(1)?,
                y: r.get(2)?,
                z: r.get(3)?,
                world_name: r.get(4)?,
                is_save_location: to_bool(r.get(5)?),
                is_floo: to_bool(r.get(6)?),
                z_rot: r.get::<_, f64>(7)? as f32,
                show_on_map: to_bool(r.get(8)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One `FastTravelLocations` row, raw UE units (centimeters, degrees).
#[derive(Clone, Debug)]
pub struct FastTravelRow {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub world_name: String,
    pub is_save_location: bool,
    /// Almost always `false` even on real fast-travel points — see [`GameDb::fast_travel_rows`].
    pub is_floo: bool,
    pub z_rot: f32,
    pub show_on_map: bool,
}

/// Reads every row of `DungeonEntrances` (see [`GameDb::dungeon_entrance_rows`]); same
/// already-open-connection convention as [`fast_travel_rows`] (the server opens the cached
/// sqlite file directly, no [`Install`] needed).
pub fn dungeon_entrance_rows(conn: &Connection) -> Result<Vec<DungeonEntranceRow>> {
    let mut stmt = conn.prepare("SELECT DungeonName, EntranceIndex, XPos, YPos, ZPos, ZRot, BeaconXPos, BeaconYPos, BeaconZPos FROM DungeonEntrances")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(DungeonEntranceRow {
                dungeon_name: r.get(0)?,
                entrance_index: r.get(1)?,
                x: r.get(2)?,
                y: r.get(3)?,
                z: r.get(4)?,
                z_rot: r.get::<_, f64>(5)? as f32,
                beacon_x: r.get(6)?,
                beacon_y: r.get(7)?,
                beacon_z: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One `DungeonEntrances` row, raw UE units. `DungeonName` is the marker's own name, not
/// always the world key it opens (`client::dungeons::data::world_key_of`, also compiled into
/// `openhl-server`, resolves the Room-of-Requirement aliases and `_EXIT` rows; docs/design/dungeons.md).
#[derive(Clone, Debug)]
pub struct DungeonEntranceRow {
    pub dungeon_name: String,
    pub entrance_index: i64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub z_rot: f32,
    pub beacon_x: f64,
    pub beacon_y: f64,
    pub beacon_z: f64,
}

/// See [`GameDb::dungeon_world_keys`].
pub fn dungeon_world_keys(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT LevelName FROM SchedulesForLevels WHERE DEV_ShippingLevel = 1 ORDER BY LevelName")?;
    let rows: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(rows.into_iter().filter(|n| !matches!(n.as_str(), "Overland" | "RootLevel" | "Intro_Sky")).collect())
}

/// A row shaped like `(Name, XPos, YPos, ZPos, ZRot)` — `KnowledgeInvestigatable`,
/// `KnowledgeLocations`, `MiscLocations` and `SphinxPuzzleLocations` all share it (raw UE units).
#[derive(Clone, Debug)]
pub struct NamedPoint {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub z_rot: f32,
}

/// Reads every `(Name, XPos, YPos, ZPos, ZRot)` row of `table`, optionally filtered to names
/// `LIKE pattern`. See [`GameDb::knowledge_investigatable_rows`] / [`GameDb::demiguise_statue_rows`]
/// / [`GameDb::balloon_rows`] for the specific tables and patterns this backs.
pub fn named_points(conn: &Connection, table: &str, pattern: Option<&str>) -> Result<Vec<NamedPoint>> {
    let sql = match pattern {
        Some(_) => format!("SELECT Name, XPos, YPos, ZPos, ZRot FROM \"{table}\" WHERE Name LIKE ?1"),
        None => format!("SELECT Name, XPos, YPos, ZPos, ZRot FROM \"{table}\""),
    };
    let mut stmt = conn.prepare(&sql)?;
    let map = |r: &rusqlite::Row| Ok(NamedPoint { name: r.get(0)?, x: r.get(1)?, y: r.get(2)?, z: r.get(3)?, z_rot: r.get::<_, f64>(4)? as f32 });
    let rows = match pattern {
        Some(p) => stmt.query_map([p], map)?.collect::<rusqlite::Result<Vec<_>>>()?,
        None => stmt.query_map([], map)?.collect::<rusqlite::Result<Vec<_>>>()?,
    };
    Ok(rows)
}

/// One confirmed-real `SphinxPuzzleInstance` row (see [`GameDb::sphinx_trial_rows`]).
#[derive(Clone, Debug)]
pub struct SphinxTrialRow {
    pub guid: String,
    pub type_id: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// See [`GameDb::sphinx_trial_rows`].
pub fn sphinx_trial_rows(conn: &Connection) -> Result<Vec<SphinxTrialRow>> {
    let mut stmt = conn.prepare(
        "SELECT SphinxPuzzleGUID, SphinxPuzzleTypeID, PuzzleName, XPos, YPos, ZPos FROM SphinxPuzzleInstance \
         WHERE WorldName = 'Overland' AND SphinxPuzzleTypeID IN ('LumosPuzzleV1', 'PulleyPuzzleV1')",
    )?;
    let rows = stmt
        .query_map([], |r| Ok(SphinxTrialRow { guid: r.get(0)?, type_id: r.get(1)?, name: r.get(2)?, x: r.get(3)?, y: r.get(4)?, z: r.get(5)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Chest loot table (docs/research/world-objects.md §5.2, `LootCategories` → `LootContainerContents`
/// → `VirtualContainerContents`): `category`'s roll count (`ContainerRollsLow..High`) of picks,
/// deterministic per `seed` (a chest's stable `Level:Actor` id) so the same chest always rolls
/// the same way for the same player. Shared by the server's per-player chest looting
/// (`server::collectibles`) and dungeon chests (`server::dungeon_loot`).
///
/// G28 (upgrade checklist): a `ContainerID` is either a direct item (`ITEM_<id>`) or — in 451 of
/// HL's 835 rows — a *virtual container* (`VirtualContainerList`: `GRP_Clothing_Mid`,
/// `KNUTS_1-15`, `RONE_Gear_Back_Rare`, ...), resolved here into real items: its
/// `ItemRollCount` weighted picks over `VirtualContainerContents` (`ItemRandomWeight`; all-zero
/// weights = uniform), each with a quantity in `ItemQuantity..=ItemQuantityHigh`, and a row whose
/// `ContainerID` names another virtual container recursing into it (HL's `GRP_Loot_T<n>_Evil`
/// chain), with a depth/cycle guard. `RollType = InOrderByWeight` categories roll each row in
/// order with its weight as a percent chance. Each result is `"<item id> x<count>"`; money comes
/// out as HL's `Knuts` item (`server::inventory::grant_chest_loot` credits it to the purse).
pub fn roll_loot(conn: &Connection, category: Option<&str>, seed: &str) -> Vec<String> {
    const DEFAULT_CATEGORY: &str = "Clothing_M";
    let cat = category.unwrap_or(DEFAULT_CATEGORY);
    let (lo, hi, in_order) = conn
        .query_row("SELECT ContainerRollsLow, ContainerRollsHigh, RollType FROM LootCategories WHERE CategoryID = ?1", [cat], |r| {
            Ok((r.get::<_, Option<i64>>(0)?.unwrap_or(1), r.get::<_, Option<i64>>(1)?.unwrap_or(1), r.get::<_, Option<String>>(2)?.as_deref() == Some("InOrderByWeight")))
        })
        .unwrap_or((1, 1, false));
    let rows: Vec<LootRow> = conn
        .prepare("SELECT ContainerID, ContainerRandomWeight, ItemRollCount FROM LootContainerContents WHERE LootCategoryID = ?1")
        .and_then(|mut s| {
            s.query_map([cat], |r| {
                Ok(LootRow { id: r.get::<_, String>(0)?, weight: r.get::<_, Option<f64>>(1)?.unwrap_or(1.0), count: r.get::<_, Option<i64>>(2)?.unwrap_or(1), high: 0 })
            })?
            .collect()
        })
        .unwrap_or_default();
    let mut rng = LootRng::new(seed);
    let mut out = vec![];
    for (id, count) in pick_rows(&rows, lo, hi, in_order, &mut rng) {
        resolve_container(conn, &id, count, &mut rng, 0, &mut out);
    }
    out
}

/// One weighted row: a category's container (`count` = `ItemRollCount`), or a virtual
/// container's item (`count..=high` = its quantity range).
#[derive(Clone, Debug)]
struct LootRow {
    id: String,
    weight: f64,
    count: i64,
    high: i64,
}

/// xorshift over a seed hash: deterministic per chest and player.
struct LootRng(u64);

impl LootRng {
    fn new(seed: &str) -> Self {
        LootRng(seed.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |h, b| (h ^ b as u64).wrapping_mul(0x1000_0000_01B3)))
    }
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    /// A weighted index (all-zero weights: uniform).
    fn weighted(&mut self, rows: &[LootRow]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let total: f64 = rows.iter().map(|r| r.weight.max(0.0)).sum();
        if total <= 0.0 {
            return Some(((self.next() * rows.len() as f64) as usize).min(rows.len() - 1));
        }
        let mut x = self.next() * total;
        for (i, r) in rows.iter().enumerate() {
            x -= r.weight.max(0.0);
            if x <= 0.0 && r.weight > 0.0 {
                return Some(i);
            }
        }
        rows.iter().rposition(|r| r.weight > 0.0)
    }
}

/// The category's container picks: `lo..=hi` weighted picks (HL `RandomByWeight`), or every row
/// in order with its weight as a percent chance, at most `max(lo, hi)` of them (`InOrderByWeight`).
fn pick_rows(rows: &[LootRow], lo: i64, hi: i64, in_order: bool, rng: &mut LootRng) -> Vec<(String, i64)> {
    if rows.is_empty() {
        return vec![];
    }
    let (lo, hi) = (lo.min(hi).max(1), lo.max(hi).max(1));
    if in_order {
        let mut v = vec![];
        for r in rows {
            if (v.len() as i64) < hi && rng.next() * 100.0 < r.weight.clamp(0.0, 100.0) {
                v.push((r.id.clone(), r.count.max(1)));
            }
        }
        return v;
    }
    let rolls = lo + ((hi - lo + 1) as f64 * rng.next()).floor() as i64;
    (0..rolls.max(1)).filter_map(|_| rng.weighted(rows).map(|i| (rows[i].id.clone(), rows[i].count.max(1)))).collect()
}

/// How deep virtual containers may nest (HL's deepest chain, `GRP_Loot_T10_Evil` → `T1`, is 10).
const MAX_LOOT_DEPTH: u32 = 12;

/// Resolves one container pick into `out`: a direct `ITEM_<id>` is `count` of that item; a
/// virtual container is `count` weighted picks over its contents (recursing into nested
/// containers); an id that is neither is kept as a bare item id.
fn resolve_container(conn: &Connection, id: &str, count: i64, rng: &mut LootRng, depth: u32, out: &mut Vec<String>) {
    if let Some(item) = id.strip_prefix("ITEM_") {
        out.push(format!("{item} x{}", count.max(1)));
        return;
    }
    let Some(rows) = virtual_contents(conn, id) else {
        if id != "None" && !id.is_empty() {
            out.push(format!("{id} x{}", count.max(1)));
        }
        return;
    };
    if depth >= MAX_LOOT_DEPTH {
        return;
    }
    for _ in 0..count.clamp(1, 16) {
        let Some(i) = rng.weighted(&rows) else { break };
        let r = &rows[i];
        if let Some(nested) = r.id.strip_prefix('>') {
            resolve_container(conn, nested, 1, rng, depth + 1, out);
            continue;
        }
        let qty = if r.high > r.count { r.count + ((r.high - r.count + 1) as f64 * rng.next()).floor() as i64 } else { r.count };
        if qty > 0 {
            out.push(format!("{} x{qty}", r.id));
        }
    }
}

/// A virtual container's rows (`None` when `id` isn't one): items as their id, nested containers
/// (`ItemID = 'None'`, `ContainerID` set) as `">" + container`.
fn virtual_contents(conn: &Connection, id: &str) -> Option<Vec<LootRow>> {
    let listed = conn.query_row("SELECT 1 FROM VirtualContainerList WHERE VContainerID = ?1", [id], |_| Ok(())).is_ok();
    let rows: Vec<LootRow> = conn
        .prepare("SELECT ItemID, ContainerID, ItemQuantity, ItemQuantityHigh, ItemRandomWeight FROM VirtualContainerContents WHERE VContainerID = ?1")
        .and_then(|mut s| {
            s.query_map([id], |r| {
                let item: Option<String> = r.get(0)?;
                let nested: Option<String> = r.get(1)?;
                let real = |v: &Option<String>| v.as_deref().filter(|s| !s.is_empty() && *s != "None").map(str::to_owned);
                let id = match (real(&item), real(&nested)) {
                    (Some(i), _) => i,
                    (None, Some(c)) => format!(">{c}"),
                    (None, None) => String::new(),
                };
                Ok(LootRow { id, weight: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0), count: r.get::<_, Option<i64>>(2)?.unwrap_or(1), high: r.get::<_, Option<i64>>(3)?.unwrap_or(0) })
            })?
            .collect()
        })
        .unwrap_or_default();
    let rows: Vec<LootRow> = rows.into_iter().filter(|r| !r.id.is_empty()).collect();
    (listed || !rows.is_empty()).then_some(rows)
}

/// Room of Requirement decorating (ror-decor pass, 2026-11-01): HL's conjuration data, raw.
/// `client::ror::data` (also compiled into `openhl-server`) turns it into the decor catalog.
#[derive(Clone, Debug, Default)]
pub struct ConjurationRows {
    /// `TransfigurationObjects`.
    pub objects: Vec<ConjObjectRow>,
    /// `TransfigurationClasses`: (class, SupportsColovaria, SupportsRotation, SupportsVanishment).
    pub classes: Vec<(String, bool, bool, bool)>,
    /// `ConjurationContextDefinition`: (context, conjuration category).
    pub context: Vec<(String, String)>,
    /// `ConjurationContext`: (context, ConjurationBudget, MainAreaBudgetRatio).
    pub budgets: Vec<(String, u32, f32)>,
    /// `CollectionActions` `Collect` rows: (recipe item, `TransfigurationObjects.Category`). Only 41 of
    /// HL's 86 decor kinds match by name; [`Self::recipe_locks`] is HL's real unlock path.
    pub recipes: Vec<(String, String)>,
    /// `ItemDefinition` `Recipe_Transfiguration_*`: (recipe item, the `LockID` it unlocks).
    pub recipe_locks: Vec<(String, String)>,
    /// `TransfigurationObjectLocks`: (object item, `LockID`).
    pub object_locks: Vec<(String, String)>,
    /// `VirtualContainerContents` of HL's random recipe roll `RONE_Recipe_Transfig`.
    pub recipe_roll: Vec<String>,
    /// `TransfigurationColors`.
    pub colours: Vec<String>,
    /// `TransfigurationClasses` HL transforms (`SupportsTransformation` with a `TransformationStyle`: the
    /// Room's floors, walls, ceilings and architecture, restyled by the Transformation tool).
    pub transform_classes: Vec<String>,
    /// Conjured objects of HL's own decorated-Room states (`DEV_TransfigTest_*`, `IsConjured = 1`,
    /// levels under `SUB_Sanctuary_Study`): where HL's designers placed conjurations in the Room.
    pub spots: Vec<ConjSpotRow>,
}

/// One `TransfigurationObjects` row.
#[derive(Clone, Debug, Default)]
pub struct ConjObjectRow {
    pub category: String,
    pub conj_category: String,
    pub snapping: String,
    pub class: String,
    pub budget: u32,
    pub sorting: i64,
    /// `Item1..8` (the style variants), in order, empty ones dropped.
    pub items: Vec<String>,
    /// `Resource<n>_ID` / `Resource<n>_Required` with a non-zero count.
    pub resources: Vec<(String, u32)>,
}

/// One conjured object of an HL decorated-Room state (UE cm, degrees).
#[derive(Clone, Debug, Default)]
pub struct ConjSpotRow {
    pub type_id: String,
    pub level: String,
    pub loc: [f64; 3],
    pub yaw_deg: f32,
    pub colour: String,
}

/// See [`ConjurationRows`]. Missing tables give empty lists (an older or partial DB).
pub fn conjuration_rows(conn: &Connection) -> Result<ConjurationRows> {
    let mut out = ConjurationRows::default();
    let opt = |r: &rusqlite::Row, i: usize| -> rusqlite::Result<String> { Ok(r.get::<_, Option<String>>(i)?.unwrap_or_default()) };
    let mut st = conn.prepare(
        "SELECT Category, ConjurationCategory, Snapping, Class, BudgetCost, SortingIndex, Item1, Item2, Item3, Item4, Item5, Item6, Item7, Item8,
                Resource1_ID, Resource1_Required, Resource2_ID, Resource2_Required, Resource3_ID, Resource3_Required, Resource4_ID, Resource4_Required, Resource5_ID, Resource5_Required
         FROM TransfigurationObjects",
    )?;
    out.objects = st
        .query_map([], |r| {
            let items = (6..14).map(|i| opt(r, i)).collect::<rusqlite::Result<Vec<_>>>()?.into_iter().filter(|s| !s.is_empty() && s != "None").collect();
            let mut resources = vec![];
            for k in 0..5 {
                let id = opt(r, 14 + 2 * k)?;
                let n = r.get::<_, Option<i64>>(15 + 2 * k)?.unwrap_or(0);
                if !id.is_empty() && id != "None" && n > 0 {
                    resources.push((id, n as u32));
                }
            }
            Ok(ConjObjectRow {
                category: opt(r, 0)?,
                conj_category: opt(r, 1)?,
                snapping: opt(r, 2)?,
                class: opt(r, 3)?,
                budget: r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u32,
                sorting: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                items,
                resources,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Ok(mut st) = conn.prepare("SELECT Class, SupportsColovaria, SupportsRotation, SupportsVanishment FROM TransfigurationClasses") {
        out.classes = st
            .query_map([], |r| Ok((opt(r, 0)?, to_bool(r.get(1)?), to_bool(r.get(2)?), to_bool(r.get(3)?))))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT ConjurationContext, ConjurationCategory FROM ConjurationContextDefinition") {
        out.context = st.query_map([], |r| Ok((opt(r, 0)?, opt(r, 1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT ConjurationContext, ConjurationBudget, MainAreaBudgetRatio FROM ConjurationContext") {
        out.budgets = st
            .query_map([], |r| Ok((opt(r, 0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u32, r.get::<_, Option<f64>>(2)?.unwrap_or(1.0) as f32)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT SubjectID, ItemID FROM CollectionActions WHERE KnowledgeAction = 'Collect' AND SubjectID LIKE 'Recipe_Transfiguration_%' AND ItemID IS NOT NULL") {
        out.recipes = st.query_map([], |r| Ok((opt(r, 0)?, opt(r, 1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT ItemID, LockID FROM ItemDefinition WHERE ItemID LIKE 'Recipe_Transfiguration_%' AND LockID IS NOT NULL") {
        out.recipe_locks = st.query_map([], |r| Ok((opt(r, 0)?, opt(r, 1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT ObjectID, LockID FROM TransfigurationObjectLocks") {
        out.object_locks = st.query_map([], |r| Ok((opt(r, 0)?, opt(r, 1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT ItemID FROM VirtualContainerContents WHERE VContainerID = 'RONE_Recipe_Transfig' ORDER BY ItemID") {
        out.recipe_roll = st.query_map([], |r| opt(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT Class FROM TransfigurationClasses WHERE SupportsTransformation = 1 AND TransformationStyle IS NOT NULL AND TransformationStyle <> ''") {
        out.transform_classes = st.query_map([], |r| opt(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if let Ok(mut st) = conn.prepare("SELECT Color FROM TransfigurationColors") {
        out.colours = st.query_map([], |r| opt(r, 0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    for table in ["DEV_TransfigTest_StateofPlay_RORDecorated_PerfectSpace_Welcome", "DEV_TransfigTest_StateOfPlay", "DEV_TransfigTest_GoboAttractiveSanctuary"] {
        let sql = format!("SELECT TypeID, LevelName, LocX, LocY, LocZ, RotZ, ColorID FROM \"{table}\" WHERE IsConjured = 1 AND LevelName LIKE '%/SUB_Sanctuary_Study/%'");
        let Ok(mut st) = conn.prepare(&sql) else { continue };
        let rows = st
            .query_map([], |r| {
                Ok(ConjSpotRow {
                    type_id: opt(r, 0)?,
                    level: opt(r, 1)?,
                    loc: [r.get::<_, Option<f64>>(2)?.unwrap_or(0.0), r.get::<_, Option<f64>>(3)?.unwrap_or(0.0), r.get::<_, Option<f64>>(4)?.unwrap_or(0.0)],
                    yaw_deg: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0) as f32,
                    colour: opt(r, 6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.spots.extend(rows);
    }
    Ok(out)
}

/// A handful of `FastTravelLocations` boolean columns are declared `BOOLEAN` but store `TEXT`
/// ("0"/"1") on some rows; read as `rusqlite::types::Value` and coerce either way.
fn to_bool(v: rusqlite::types::Value) -> bool {
    match v {
        rusqlite::types::Value::Integer(i) => i != 0,
        rusqlite::types::Value::Real(f) => f != 0.0,
        rusqlite::types::Value::Text(s) => s.parse::<i64>().map(|i| i != 0).unwrap_or(false),
        _ => false,
    }
}

/// Opens with `immutable=1` so SQLite never creates journals or locks beside the file.
fn open_ro(path: &Path) -> Result<Connection> {
    if !path.is_file() {
        anyhow::bail!("{} does not exist", path.display());
    }
    let mut uri = String::from("file:");
    for c in std::path::absolute(path)?.to_string_lossy().chars() {
        match c {
            '\\' => uri.push('/'),
            ' ' => uri.push_str("%20"),
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3F"),
            '#' => uri.push_str("%23"),
            c => uri.push(c),
        }
    }
    if !uri.starts_with("file:/") {
        uri.insert(5, '/');
    }
    uri.push_str("?immutable=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(&uri, flags).with_context(|| format!("opening {}", path.display()))
}

#[cfg(test)]
mod tests {
    /// G28: a tiny in-memory copy of HL's three loot tables (real row shapes).
    fn loot_db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE LootCategories (CategoryID TEXT, TypeID TEXT, ContainerRollsLow INT, ContainerRollsHigh INT, RollType TEXT);
             CREATE TABLE LootContainerContents (LootCategoryID TEXT, ContainerID TEXT, ContainerRandomWeight REAL, ItemRollCount INT);
             CREATE TABLE VirtualContainerList (VContainerID TEXT, SubtypeID TEXT);
             CREATE TABLE VirtualContainerContents (VContainerID TEXT, ItemID TEXT, ItemQuantity INT, ItemQuantityHigh INT, ItemRandomWeight REAL, ContainerID TEXT);
             INSERT INTO LootCategories VALUES ('Clothing_M','Common',1,2,'RandomByWeight'), ('Evil','Common',1,1,'RandomByWeight'), ('Loop','Common',1,1,'RandomByWeight'), ('Sanc','Common',3,1,'InOrderByWeight');
             INSERT INTO LootContainerContents VALUES ('Clothing_M','GRP_Clothing_Mid',300,1), ('Clothing_M','KNUTS_1-15',30,1), ('Evil','GRP_T2',100,1), ('Loop','LOOP_A',100,1), ('Sanc','ITEM_Moonstone',100,1), ('Sanc','ITEM_Spider_Fang',0,1);
             INSERT INTO VirtualContainerList VALUES ('GRP_Clothing_Mid','LootDrop'), ('KNUTS_1-15','LootDrop'), ('GRP_T1','GearCategory'), ('GRP_T2','GearCategory'), ('LOOP_A','LootDrop'), ('LOOP_B','LootDrop');
             INSERT INTO VirtualContainerContents VALUES ('GRP_Clothing_Mid','Back_Generic_01',1,1,100,'None'), ('GRP_Clothing_Mid','Head_Generic_01',1,1,100,'None'),
               ('KNUTS_1-15','Knuts',1,15,10,'None'), ('GRP_T1','Back_056_Common',1,1,100,'None'), ('GRP_T2','None',1,1,100,'GRP_T1'),
               ('LOOP_A','None',1,1,100,'LOOP_B'), ('LOOP_B','None',1,1,100,'LOOP_A');",
        )
        .unwrap();
        c
    }

    #[test]
    fn nested_categories_resolve_to_real_items() {
        let c = loot_db();
        let mut seen = std::collections::HashSet::new();
        for i in 0..200 {
            for e in super::roll_loot(&c, Some("Clothing_M"), &format!("chest{i}")) {
                let (id, n) = e.rsplit_once(" x").unwrap();
                let n: i64 = n.parse().unwrap();
                assert!(["Back_Generic_01", "Head_Generic_01", "Knuts"].contains(&id), "unresolved {e}");
                if id == "Knuts" {
                    assert!((1..=15).contains(&n));
                } else {
                    assert_eq!(n, 1);
                }
                seen.insert(id.to_owned());
            }
        }
        assert_eq!(seen.len(), 3, "every branch reachable: {seen:?}");
        // Deterministic per seed.
        assert_eq!(super::roll_loot(&c, Some("Clothing_M"), "x"), super::roll_loot(&c, Some("Clothing_M"), "x"));
        // A container chain (GRP_T2 -> GRP_T1) resolves; a cycle terminates with nothing.
        assert_eq!(super::roll_loot(&c, Some("Evil"), "s"), vec!["Back_056_Common x1".to_owned()]);
        assert!(super::roll_loot(&c, Some("Loop"), "s").is_empty());
        // InOrderByWeight: weight as a percent chance (100 always, 0 never).
        assert_eq!(super::roll_loot(&c, Some("Sanc"), "s"), vec!["Moonstone x1".to_owned()]);
        // Unknown category: nothing.
        assert!(super::roll_loot(&c, Some("Nope"), "s").is_empty());
    }

    /// Needs a real install and network on first run: `cargo test -p hlassets -- --ignored`.
    #[test]
    #[ignore]
    fn retail_db() {
        assert!(std::env::var_os("OPENHL_GAMEDB").is_none(), "unset OPENHL_GAMEDB for this test");
        let install = crate::locate::find_install().unwrap();
        let db = super::GameDb::open(&install).unwrap();
        println!("oodle: {}", crate::oodle::locate().unwrap());
        println!("game db: {}", db.source);
        let counts = (db.table_count().unwrap(), db.fast_travel_count().unwrap(), db.location_count().unwrap());
        println!("tables/fast travel/locations: {counts:?}");
        assert!(matches!(db.source, super::DbSource::Retail { .. }));
    }
}
