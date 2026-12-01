//! HL's map content, read the way HL's map screen fills itself: the points of interest from the
//! game DB (`PhoenixGameData.sqlite`) with HL's own map icons (`/Game/UI/Icons/Map/*`), HL's
//! per-icon-type visibility by zoom tier (`/Game/UI/Map/UI_DT_MapTIerTable`), HL's map filter
//! categories (`UI_BP_MapFilterType`'s display names) and the overland regions with HL's level
//! ranges (`UI_DT_RegionSplineNames`, falling back to the DB's `WorldRegionAdjustments`).
//!
//! - **Icons**: Hogsmeade shops and landmarks (`HogsmeadeMapLocations`, its `IconName` per shop),
//!   hamlets, bandit camps by size, beast dens by kind (troll / spider / dugbog / inferi / wolf),
//!   Ancient Magic hot spots, treasure vaults, Merlin Trials (`SphinxPuzzleInstance`), astronomy
//!   tables, dungeons (`DungeonEntrances`, at their beacon). Each carries HL's beacon type + state
//!   (`EBeaconType` / `EBeaconState`), which picks its row in HL's tier table: at each of HL's 5
//!   zoom tiers an icon shows as its icon, as a dot, or not at all. Demiguise statues and broom
//!   balloons have no icon at any tier in HL (they are found, not shown), so they are not listed.
//! - **Regions**: HL's 14 overland regions, HL's region name key (`RegionName*`) and enemy level
//!   range (what `UI_BP_RegionInfo`'s `MinLevel` / `MaxLevel` show), and their shapes: HL's
//!   `BP_RegionSpline` actors in `/Game/Levels/Overland/Overland_Global_Map` (one closed spline
//!   per region / sub-region, world space; `RegionCenterPoint` where HL set one) give the label
//!   point and [`MapData::region_at`]. Our own bands
//!   (docs/design/progression.md §6.1) are derived from HL's ranges by [`band_of`].
//! - **Hogwarts wings** (`MapHogwartsRegions`): the castle map's wing labels and their positions.
//!
//! Loaded once on a background thread (sqlite open / package reads on a cold cache take a moment).

use std::collections::HashMap;

use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future};

/// HL's map filter categories (`UI_BP_MapFilterType`, the field guide's map filters), the ones we
/// have map data for. Shops and Hogsmeade landmarks are not filterable in HL.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum IconKind {
    Dungeon,
    Bandit,
    Hamlet,
    Vault,
    Beast,
    #[allow(dead_code)] // cut from the release (no hotspots listed)
    AncientMagic,
    Astronomy,
    SpiderDen,
    TrollDen,
    Sphinx,
}

impl IconKind {
    /// (Ancient Magic hotspots are cut from the release: no filter row, no icons.)
    pub const ALL: [IconKind; 9] = [IconKind::Dungeon, IconKind::Bandit, IconKind::Hamlet, IconKind::Vault, IconKind::Beast, IconKind::Astronomy, IconKind::SpiderDen, IconKind::TrollDen, IconKind::Sphinx];
    /// HL's display name for the filter (`UI_BP_MapFilterType`'s `DisplayNameMap`).
    pub fn label(self) -> &'static str {
        match self {
            IconKind::Dungeon => "Dungeon",
            IconKind::Bandit => "Bandit",
            IconKind::Hamlet => "Hamlet",
            IconKind::Vault => "Vault",
            IconKind::Beast => "Beast",
            IconKind::AncientMagic => "Ancient Magic",
            IconKind::Astronomy => "Astronomy",
            IconKind::SpiderDen => "Spider Den",
            IconKind::TrollDen => "Troll Den",
            IconKind::Sphinx => "Sphinx",
        }
    }
    /// HL's icon for the filter row.
    pub fn legend_icon(self) -> &'static str {
        match self {
            IconKind::Dungeon => "/Game/UI/Icons/Map/UI_T_Dungeon",
            IconKind::Bandit => "/Game/UI/Icons/Map/UI_T_BanditCamp",
            IconKind::Hamlet => "/Game/UI/Icons/Map/UI_T_Hamlet",
            IconKind::Vault => "/Game/UI/Icons/Map/UI_T_TreasureVault",
            IconKind::Beast => "/Game/UI/Icons/Map/UI_T_BeastDen",
            IconKind::AncientMagic => "/Game/UI/Icons/Map/UI_T_AncientMagic",
            IconKind::Astronomy => "/Game/UI/Icons/Map/UI_T_Astronomy",
            IconKind::SpiderDen => "/Game/UI/Icons/Map/UI_T_SpiderDen",
            IconKind::TrollDen => "/Game/UI/Icons/Map/UI_T_TrollDen",
            IconKind::Sphinx => "/Game/UI/Icons/Map/UI_T_SphinxPuzzle",
        }
    }
}

/// One map icon at a world position.
#[derive(Clone, Debug)]
pub struct MapIcon {
    /// Its filter (`None`: always shown, as HL's shops / landmarks).
    pub kind: Option<IconKind>,
    /// DB key (also the localisation key for most rows).
    pub key: String,
    /// World UE (x, y) cm.
    pub ue: Vec2,
    /// HL's icon texture (`/Game/UI/Icons/Map/...`).
    pub icon: String,
    /// HL's beacon row (`EBeaconType` / `EBeaconState` names without their prefixes), e.g.
    /// `BANDITCAMPLARGE/UNDISCOVERED`.
    pub beacon: &'static str,
}

/// How an icon shows at one of HL's zoom tiers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TierShow {
    Icon,
    Dot,
    Hidden,
}

/// HL's `UI_DT_MapTIerTable` row: per tier (1 = pulled furthest out .. 5 = closest), bit
/// `1 << (tier-1)` set when the icon / dot / name shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct TierRule {
    pub icon: u8,
    pub dot: u8,
    pub name: u8,
}

/// One of HL's overland regions with HL's enemy level range.
#[derive(Clone, Debug)]
pub struct MapRegion {
    pub key: String,
    /// HL's localisation key for the region name (`RegionNameHogwartsValley`).
    pub loc_key: String,
    pub hl_min: u32,
    pub hl_max: u32,
    /// Where the region's name sits (world UE x, y cm), when known.
    pub label_at: Option<Vec2>,
    /// HL's region outline(s) (world UE x, y cm), from its `BP_RegionSpline`s.
    pub shapes: Vec<Vec<Vec2>>,
}

#[derive(Resource, Default)]
pub struct MapData {
    pub icons: Vec<MapIcon>,
    pub regions: Vec<MapRegion>,
    /// Hogwarts wings (`MapHogwartsRegions`): key, world UE (x, y) cm.
    pub wings: Vec<(String, Vec2)>,
    /// HL's tier table by beacon row (`TYPE/STATE`).
    pub tiers: HashMap<String, TierRule>,
    /// HL's castle floors (`UI_DT_MiniMapNHogwartsLevelData`): floor N's bottom (UE z cm), N = 1..
    pub floors: Vec<f32>,
    /// HL's classroom locations (`Locations`, `HOG_Class_*`): the timetable's `location` ids →
    /// world UE (x, y, z) cm (the class objectives: map pins and HUD beacons).
    pub classes: HashMap<String, Vec3>,
    pub loaded: bool,
}

impl MapData {
    /// Name labels for a map tab: castle wings on the Hogwarts map, regions on the overland
    /// (the region's label point, once known).
    pub fn labels(&self, scene: super::map3d::MapScene) -> Vec<(String, Vec2)> {
        match scene {
            super::map3d::MapScene::Hogwarts => self.wings.clone(),
            super::map3d::MapScene::Overland => self.regions.iter().filter_map(|r| Some((r.key.clone(), r.label_at?))).collect(),
            super::map3d::MapScene::Hogsmeade => vec![],
        }
    }
    /// HL's rule for a beacon row at a tier (1..=5). Rows HL's table lacks show as an icon.
    pub fn show(&self, beacon: &str, tier: u8) -> TierShow {
        let Some(r) = self.tiers.get(beacon) else { return TierShow::Icon };
        let bit = 1u8 << (tier.clamp(1, 5) - 1);
        if r.icon & bit != 0 {
            TierShow::Icon
        } else if r.dot & bit != 0 {
            TierShow::Dot
        } else {
            TierShow::Hidden
        }
    }
}

/// HL's zoom tier for a map camera radius within the scene's radius limits: 5 at the closest,
/// 1 pulled all the way out (even steps in log radius; HL picks tiers in native code).
pub fn tier_for(radius: f32, limits: Vec2) -> u8 {
    let lo = limits.x.max(1.0);
    let hi = limits.y.max(lo * 1.001);
    let t = ((radius.max(lo) / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0);
    (5 - (t * 5.0).floor().min(4.0) as i32) as u8
}

/// HL's Hogwarts minimap tiles (`UI_DT_MiniMapParametersHogwarts`, a native row read by hand:
/// `BottomLeft` (333900, -434700), `Width` = `Height` = 44100 cm): every floor tile
/// `UI_T_MapMini_Hogwarts_Level_NN_D` covers world X 333900..378000, Y -478800..-434700, image u
/// along +X and v along +Y (the overland minimap's convention). Checked by plotting HL's
/// `MapHogwartsLocations` onto a tile: every room lands on its drawing.
pub const HOG_TILE_MIN: Vec2 = Vec2::new(333_900.0, -478_800.0);
pub const HOG_TILE_SIZE: f32 = 44_100.0;

/// World UE (x, y) cm → uv on HL's Hogwarts floor tiles (`None` outside them).
pub fn hog_uv(ue: Vec2) -> Option<Vec2> {
    let uv = (ue - HOG_TILE_MIN) / HOG_TILE_SIZE;
    (uv.cmpge(Vec2::ZERO).all() && uv.cmple(Vec2::ONE).all()).then_some(uv)
}

/// HL's floor tile for floor `n` (1-based).
pub fn hog_floor_tile(n: usize) -> String {
    format!("/Game/UI/HUD/MiniMap/MiniMapTiles/Hogwarts/UI_T_MapMini_Hogwarts_Level_{n:02}_D")
}

/// One of our objectives (HL's mission icons on the map and HUD): the class in session (active)
/// and the next class today, from the server's timetable and HL's game clock, at HL's classroom
/// location.
#[derive(Clone, Debug, PartialEq)]
pub struct Objective {
    pub title: String,
    pub desc: String,
    /// World UE (x, y, z) cm.
    pub ue: Vec3,
    pub active: bool,
}

pub fn class_objectives(sync: &shared::school::SchoolSync, game: Option<&crate::daynight::GameTime>, data: &MapData) -> Vec<Objective> {
    let Some(g) = game else { return vec![] };
    let (weekday, minutes) = (((g.weekday0 as u32 + g.days()) % 7) as u8, g.minutes());
    let hhmm = (minutes as u32 / 60 * 100 + minutes as u32 % 60) as u16;
    let today: Vec<&shared::school::ClassSlot> = sync.timetable.iter().filter(|c| c.days & (1 << weekday) != 0).collect();
    let current = today.iter().find(|c| c.start <= hhmm && hhmm < c.end);
    let next = today.iter().filter(|c| c.start > hhmm).min_by_key(|c| c.start);
    let mut out = vec![];
    for (c, active) in [(current, true), (next, false)] {
        let Some(c) = c else { continue };
        let Some(ue) = data.classes.get(&c.location).copied() else { continue };
        let when = format!("{}-{}", shared::school::hhmm_label(c.start), shared::school::hhmm_label(c.end));
        out.push(Objective {
            title: format!("{} (Year {})", c.subject.name(), c.year),
            desc: format!("{} · {} · {}\n{}", if active { "In session now" } else { "Next class" }, c.room, when, c.professor),
            ue,
            active,
        });
    }
    out
}

/// Point in polygon (even-odd).
fn inside(poly: &[Vec2], p: Vec2) -> bool {
    let mut c = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + n - 1) % n]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            c = !c;
        }
    }
    c
}

/// Area-weighted centroid and area of a polygon.
fn centroid(poly: &[Vec2]) -> (Vec2, f32) {
    let (mut a, mut c) = (0.0f32, Vec2::ZERO);
    for i in 0..poly.len() {
        let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
        let k = p.x * q.y - q.x * p.y;
        a += k;
        c += (p + q) * k;
    }
    if a.abs() < 1e-3 {
        return (poly.iter().sum::<Vec2>() / poly.len().max(1) as f32, 0.0);
    }
    (c / (3.0 * a), a.abs() * 0.5)
}

impl MapData {
    /// HL's region at a world point (UE x, y cm).
    pub fn region_at(&self, ue: Vec2) -> Option<&MapRegion> {
        self.regions.iter().find(|r| r.shapes.iter().any(|s| inside(s, ue)))
    }

    /// HL's castle floor for a height (UE z cm): the highest floor whose bottom is at or below it
    /// (`None` below the lowest floor or before the table is in).
    pub fn floor_at(&self, z: f32) -> Option<usize> {
        let n = self.floors.iter().take_while(|b| **b <= z).count();
        (n > 0).then_some(n)
    }
}

#[derive(Resource)]
struct LoadTask(Task<anyhow::Result<MapData>>);

pub fn register(app: &mut App) {
    app.init_resource::<MapData>().add_systems(Startup, start_load).add_systems(Update, poll_load);
}

fn start_load(mut commands: Commands) {
    let task = AsyncComputeTaskPool::get().spawn(async move {
        let install = hlassets::locate::find_install()?;
        let db = hlassets::gamedb::GameDb::open(&install)?;
        let mut d = load(&db)?;
        match crate::world::direct::shared_provider() {
            Ok(p) => hl_tables(&p, &mut d),
            Err(e) => warn!("mapdata: HL's map tables unavailable ({e:#})"),
        }
        Ok(d)
    });
    commands.insert_resource(LoadTask(task));
}

fn poll_load(mut commands: Commands, task: Option<ResMut<LoadTask>>, mut data: ResMut<MapData>) {
    let Some(mut t) = task else { return };
    let Some(r) = block_on(future::poll_once(&mut t.0)) else { return };
    match r {
        Ok(d) => {
            info!("mapdata: {} map icons, {} regions, {} Hogwarts wings, {} tier rows", d.icons.len(), d.regions.len(), d.wings.len(), d.tiers.len());
            *data = MapData { loaded: true, ..d };
        }
        Err(e) => {
            warn!("mapdata: no HL map data ({e:#})");
            data.loaded = true;
        }
    }
    commands.remove_resource::<LoadTask>();
}

const ICONS: &str = "/Game/UI/Icons/Map/";

fn num(v: &Option<String>) -> f32 {
    v.as_deref().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0)
}

/// Kind, icon and beacon row for an `EnemyDenLocations` row (`TrollC_...`, `SpiderC_...`).
fn den(name: &str) -> (IconKind, &'static str, &'static str) {
    match name.split('_').next().unwrap_or("") {
        "TrollC" => (IconKind::TrollDen, "UI_T_TrollDen", "TROLLDEN/UNDISCOVERED"),
        "SpiderC" => (IconKind::SpiderDen, "UI_T_SpiderDen", "SPIDERDEN/UNDISCOVERED"),
        "DugbogC" => (IconKind::Beast, "UI_T_Map_DugbogDen", "DUGBOGDEN/UNDISCOVERED"),
        "InferiC" => (IconKind::Beast, "UI_T_Map_InferiDen", "INFERIDEN/UNDISCOVERED"),
        "WolfC" => (IconKind::Beast, "UI_T_Map_WolvesDen", "WOLVESDEN/UNDISCOVERED"),
        _ => (IconKind::Beast, "UI_T_BeastDen", "BEASTDEN/UNDISCOVERED"),
    }
}

/// Icon and beacon row for a `BanditCampLocations` row (`BC_LRG_...`, `BC_MED_...`, `BC_SML_...`).
fn camp(name: &str) -> (&'static str, &'static str) {
    let size = name.split('_').nth(1).unwrap_or("").to_ascii_uppercase();
    match size.as_str() {
        "LRG" => ("UI_T_Map_BanditCamp_Lrg", "BANDITCAMPLARGE/UNDISCOVERED"),
        "MED" => ("UI_T_Map_BanditCamp_Med", "BANDITCAMPMEDIUM/UNDISCOVERED"),
        _ => ("UI_T_Map_BanditCamp_Sml", "BANDITCAMPSMALL/UNDISCOVERED"),
    }
}

fn load(db: &hlassets::gamedb::GameDb) -> anyhow::Result<MapData> {
    let mut icons = vec![];
    let mut push = |kind: Option<IconKind>, key: &str, x: f32, y: f32, icon: &str, beacon: &'static str| {
        icons.push(MapIcon { kind, key: key.to_owned(), ue: Vec2::new(x, y), icon: format!("{ICONS}{icon}"), beacon });
    };
    for r in db.text_rows("SELECT LocationID, XPos, YPos, IconName FROM HogsmeadeMapLocations").unwrap_or_default() {
        let (Some(key), Some(icon)) = (&r[0], &r[3]) else { continue };
        let beacon = if icon.contains("_Vendor") { "VENDOR/VENDOR_ACTIVE" } else { "LOCATIONSHOGSMEADE/DISCOVERED" };
        push(None, key, num(&r[1]), num(&r[2]), icon, beacon);
    }
    let rows = |sql: &str| db.text_rows(sql).unwrap_or_default();
    for r in rows("SELECT Name, XPos, YPos FROM HamletLocations") {
        let Some(k) = &r[0] else { continue };
        push(Some(IconKind::Hamlet), k, num(&r[1]), num(&r[2]), "UI_T_Hamlet_Discovered", "HAMLET/DISCOVERED");
    }
    for r in rows("SELECT Name, XPos, YPos FROM BanditCampLocations") {
        let Some(k) = &r[0] else { continue };
        let (icon, beacon) = camp(k);
        push(Some(IconKind::Bandit), k, num(&r[1]), num(&r[2]), icon, beacon);
    }
    for r in rows("SELECT Name, XPos, YPos FROM EnemyDenLocations") {
        let Some(k) = &r[0] else { continue };
        let (kind, icon, beacon) = den(k);
        push(Some(kind), k, num(&r[1]), num(&r[2]), icon, beacon);
    }
    // Ancient Magic hotspots (`AncientMagicLocations`) are cut from the release (owner 2026-10-06).
    for r in rows("SELECT Name, XPos, YPos FROM VaultLocations") {
        let Some(k) = &r[0] else { continue };
        push(Some(IconKind::Vault), k, num(&r[1]), num(&r[2]), "UI_T_TreasureVault", "TREASUREVAULT/UNDISCOVERED");
    }
    // Merlin Trials: the verified overland trial instances (`collect::data` uses the same rows).
    for t in db.sphinx_trial_rows().unwrap_or_default() {
        push(Some(IconKind::Sphinx), &t.name, t.x as f32, t.y as f32, "UI_T_SphinxPuzzle", "SPHINXPUZZLE/UNDISCOVERED");
    }
    for r in rows("SELECT Name, XPos, YPos FROM KnowledgeLocations WHERE Name LIKE 'KO_Astronomy_%'") {
        let Some(k) = &r[0] else { continue };
        push(Some(IconKind::Astronomy), k, num(&r[1]), num(&r[2]), "UI_T_Astronomy", "ASTRONOMY/UNDISCOVERED");
    }
    for r in rows("SELECT DungeonName, BeaconXPos, BeaconYPos FROM DungeonEntrances WHERE EntranceIndex = 0 AND DungeonName LIKE '%Dungeon%'") {
        let Some(k) = &r[0] else { continue };
        push(Some(IconKind::Dungeon), k, num(&r[1]), num(&r[2]), "UI_T_Dungeon", "DUNGEON/UNDISCOVERED");
    }
    let regions = db
        .text_rows("SELECT r.Name, a.Min, a.Max FROM WorldRegions r LEFT JOIN WorldRegionAdjustments a ON a.Region = r.Name")?
        .into_iter()
        .filter_map(|r| {
            let key = r[0].clone()?;
            Some(MapRegion { loc_key: key.clone(), key, hl_min: num(&r[1]) as u32, hl_max: num(&r[2]) as u32, label_at: None, shapes: vec![] })
        })
        .collect();
    let wings = rows("SELECT Name, LocationX, LocationY FROM MapHogwartsRegions WHERE Name <> 'None'").into_iter().filter_map(|r| Some((r[0].clone()?, Vec2::new(num(&r[1]), num(&r[2]))))).collect();
    let classes = rows("SELECT LocationID, XPos, YPos, ZPos FROM Locations WHERE LocationID LIKE 'HOG_Class%'").into_iter().filter_map(|r| Some((r[0].clone()?, Vec3::new(num(&r[1]), num(&r[2]), num(&r[3]))))).collect();
    Ok(MapData { icons, regions, wings, tiers: HashMap::new(), floors: vec![], classes, loaded: true })
}

/// HL's map data tables: the tier table, and the region names / ranges.
fn hl_tables(p: &hlassets::provider::Provider, d: &mut MapData) {
    use hlassets::props::Value;
    let name = |v: Option<&Value>| match v {
        Some(Value::Name(s)) => s.rsplit("::").next().map(str::to_owned),
        _ => None,
    };
    match hlassets::decode::datatable::rows(p, "/Game/UI/Map/UI_DT_MapTIerTable") {
        Ok(rows) => {
            for (_, r) in rows {
                let (Some(ty), Some(state)) = (name(r.get("BeaconType")), name(r.get("BeaconState"))) else { continue };
                let mut rule = TierRule::default();
                for t in 1..=5u8 {
                    let Some(Value::Struct { props, .. }) = r.get(&format!("Tier{t}")) else { continue };
                    let on = |f: &str| matches!(props.get(f), Some(Value::Bool(true)));
                    let bit = 1u8 << (t - 1);
                    rule.icon |= if on("Icon") { bit } else { 0 };
                    rule.dot |= if on("Dot") { bit } else { 0 };
                    rule.name |= if on("Name") { bit } else { 0 };
                }
                let ty = ty.trim_start_matches("BEACONTYPE_").to_owned();
                let state = state.trim_start_matches("BEACONSTATE_").to_owned();
                d.tiers.insert(format!("{ty}/{state}"), rule);
            }
        }
        Err(e) => warn!("mapdata: UI_DT_MapTIerTable: {e:#}"),
    }
    match hlassets::decode::datatable::rows(p, "/Game/UI/Map/UI_DT_MiniMapNHogwartsLevelData") {
        Ok(rows) => {
            let mut f: Vec<(u32, f32)> = rows
                .into_iter()
                .filter_map(|(k, r)| match r.get("BottomZValue") {
                    Some(Value::Float(z)) => Some((k.parse().ok()?, *z)),
                    _ => None,
                })
                .collect();
            f.sort_by_key(|x| x.0);
            d.floors = f.into_iter().map(|x| x.1).collect();
        }
        Err(e) => warn!("mapdata: UI_DT_MiniMapNHogwartsLevelData: {e:#}"),
    }
    if let Err(e) = region_splines(p, d) {
        warn!("mapdata: HL's region splines: {e:#}");
    }
    match hlassets::decode::datatable::rows(p, "/Game/UI/Map/UI_DT_RegionSplineNames") {
        Ok(rows) => {
            for (_, r) in rows {
                let Some(ty) = name(r.get("RegionType")) else { continue };
                let Some(reg) = d.regions.iter_mut().find(|x| x.key == ty) else { continue };
                if let Some(Value::Str(k) | Value::Name(k) | Value::Text(k)) = r.get("RegionLocName") {
                    reg.loc_key = k.clone();
                }
                if let (Some(Value::Int(lo)), Some(Value::Int(hi))) = (r.get("EnemyLevelMin"), r.get("EnemyLevelMax"))
                    && *hi > 0
                {
                    reg.hl_min = *lo as u32;
                    reg.hl_max = *hi as u32;
                }
            }
        }
        Err(e) => warn!("mapdata: UI_DT_RegionSplineNames: {e:#}"),
    }
}

/// HL's region outlines: every `BP_RegionSpline_C` in `Overland_Global_Map` whose `Region` is one
/// of the 14 regions and that is not a sub-region / level bound / special case. Points are the
/// spline component's `RelativeLocation` + its curve, sampled along UE's Hermite segments.
fn region_splines(p: &hlassets::provider::Provider, d: &mut MapData) -> anyhow::Result<()> {
    use hlassets::props::{Properties, Value};
    use hlassets::zen::Object;
    const LEVEL: &str = "/Game/Levels/Overland/Overland_Global_Map";
    let h = p.header_by_path(LEVEL)?;
    let v3 = |v: Option<&Value>| match v {
        Some(Value::Vector(a)) => Some(Vec3::from_array(*a)),
        _ => None,
    };
    let flag = |pr: &Properties, n: &str| matches!(pr.get(n), Some(Value::Bool(true)));
    let mut n = 0;
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "BP_RegionSpline_C" {
            continue;
        }
        let Ok(a) = Object::load(p, h.clone(), i) else { continue };
        let pr = &a.props;
        if flag(pr, "IsSubRegion") || flag(pr, "IsLevelBounds") || flag(pr, "IsInnerLevelBounds") || flag(pr, "IsSpecialCase") {
            continue;
        }
        let Some(Value::Name(region)) = pr.get("Region") else { continue };
        let region = region.rsplit("::").next().unwrap_or(region).to_owned();
        let region = spline_region(&region).to_owned();
        let Some(r) = d.regions.iter_mut().position(|r| r.key == region) else { continue };
        let Some(Value::Object(si)) = pr.get("Spline") else { continue };
        if *si <= 0 {
            continue;
        }
        let Ok(sc) = Object::load(p, h.clone(), (*si - 1) as usize) else { continue };
        let base = v3(sc.props.get("RelativeLocation")).unwrap_or(Vec3::ZERO);
        let Some(Value::Struct { props: curves, .. }) = sc.props.get("SplineCurves") else { continue };
        let Some(Value::Struct { props: pos, .. }) = curves.get("Position") else { continue };
        let Some(Value::Array(pts)) = pos.get("Points") else { continue };
        let keys: Vec<(Vec3, Vec3, Vec3)> = pts
            .iter()
            .filter_map(|v| match v {
                Value::Struct { props, .. } => Some((v3(props.get("OutVal"))?, v3(props.get("ArriveTangent")).unwrap_or(Vec3::ZERO), v3(props.get("LeaveTangent")).unwrap_or(Vec3::ZERO))),
                _ => None,
            })
            .collect();
        if keys.len() < 3 {
            continue;
        }
        // Closed loop, 8 samples per segment (UE: Hermite with the leave / arrive tangents).
        let mut poly = vec![];
        for k in 0..keys.len() {
            let (p0, _, m0) = keys[k];
            let (p1, m1, _) = keys[(k + 1) % keys.len()];
            for j in 0..8 {
                let t = j as f32 / 8.0;
                let (t2, t3) = (t * t, t * t * t);
                let q = p0 * (2.0 * t3 - 3.0 * t2 + 1.0) + m0 * (t3 - 2.0 * t2 + t) + p1 * (-2.0 * t3 + 3.0 * t2) + m1 * (t3 - t2);
                poly.push((base + q).truncate());
            }
        }
        let reg = &mut d.regions[r];
        if let Some(c) = v3(pr.get("RegionCenterPoint")) {
            reg.label_at = Some(c.truncate());
        }
        reg.shapes.push(poly);
        n += 1;
    }
    // Regions without HL's centre point: the centroid of their largest outline.
    for reg in &mut d.regions {
        if reg.label_at.is_none()
            && let Some((c, _)) = reg.shapes.iter().map(|s| centroid(s)).max_by(|a, b| a.1.total_cmp(&b.1))
        {
            reg.label_at = Some(c);
        }
    }
    info!("mapdata: {n} HL region outlines");
    Ok(())
}

/// HL's spline enum names the castle's region `HogwartsInitialRegion`; its game DB (`WorldRegions`, the
/// map's region rows) calls it `HogwartsRegion` (the server's `gathering::regions` has the same alias).
/// `OPENHL_MAP_HOGWARTS_OUTLINE=0`: no alias (the castle region has no outline on the map, as before).
fn spline_region(name: &str) -> &str {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| shared::social::env_on("OPENHL_MAP_HOGWARTS_OUTLINE"));
    match name {
        "HogwartsInitialRegion" if on => "HogwartsRegion",
        n => n,
    }
}

/// Our level band for an HL region (docs/design/progression.md §6.1: T1 1-14 .. T5 40-50), from
/// HL's own enemy range for the region: HL's ranges top out at 40, ours at 50; the region's HL
/// midpoint picks the band, so HL's geography of "where it gets harder" carries over.
pub fn band_of(hl_min: u32, hl_max: u32) -> (u8, (u32, u32)) {
    const BANDS: [(u32, u32); 5] = [(1, 14), (12, 22), (20, 32), (30, 42), (40, 50)];
    let mid = (hl_min + hl_max) as f32 * 0.5;
    // HL's 14 regions by midpoint: T1 Hogsmeade / Hogwarts / Mouth of the Forest (10.5-13),
    // T2 Hogwarts Valley / North Swamp (17.5-20), T3 West Hogwarts (27.5), T4 the 20-40 regions
    // (forest, coast lake, north coast, south swamp), T5 the 25-40 / 30-40 coasts.
    let t = match mid {
        m if m < 15.0 => 0,
        m if m < 21.0 => 1,
        m if m < 29.0 => 2,
        m if m < 31.0 => 3,
        _ => 4,
    };
    (t as u8 + 1, BANDS[t])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_tiers_and_rows() {
        // HL's region ranges.
        assert_eq!(band_of(5, 20).0, 1);
        assert_eq!(band_of(1, 25).0, 1);
        assert_eq!(band_of(10, 25).0, 2);
        assert_eq!(band_of(10, 30).0, 2);
        assert_eq!(band_of(15, 40).0, 3);
        assert_eq!(band_of(20, 40).0, 4);
        assert_eq!(band_of(25, 40).0, 5);
        assert_eq!(band_of(30, 40).0, 5);
        assert_eq!(camp("BC_LRG_Chepstow_X=1").1, "BANDITCAMPLARGE/UNDISCOVERED");
        // HL's spline enum calls the castle region `HogwartsInitialRegion` (the DB: `HogwartsRegion`).
        assert_eq!(spline_region("HogwartsInitialRegion"), "HogwartsRegion");
        assert_eq!(spline_region("ForbiddenForestRegion"), "ForbiddenForestRegion");
        assert_eq!(den("SpiderC_HS_AZ").0, IconKind::SpiderDen);
        // Tiers: closest = 5, furthest = 1.
        let lim = Vec2::new(3000.0, 15000.0);
        assert_eq!(tier_for(3000.0, lim), 5);
        assert_eq!(tier_for(4000.0, lim), 5);
        assert_eq!(tier_for(15000.0, lim), 1);
        // HL's camp rule: icon at tier 5, dot at 4, hidden further out.
        let mut d = MapData::default();
        d.tiers.insert("BANDITCAMPSMALL/UNDISCOVERED".into(), TierRule { icon: 0b10000, dot: 0b01000, name: 0 });
        assert_eq!(d.show("BANDITCAMPSMALL/UNDISCOVERED", 5), TierShow::Icon);
        assert_eq!(d.show("BANDITCAMPSMALL/UNDISCOVERED", 4), TierShow::Dot);
        assert_eq!(d.show("BANDITCAMPSMALL/UNDISCOVERED", 2), TierShow::Hidden);
        // Floors and the castle tile (HL's Boathouse sits on the tile's east side).
        d.floors = vec![-91350.66, -90550.0, -89749.0];
        assert_eq!(d.floor_at(-95000.0), None);
        assert_eq!(d.floor_at(-90000.0), Some(2));
        assert_eq!(d.floor_at(-10.0), Some(3));
        let b = hog_uv(Vec2::new(374599.0, -470299.0)).unwrap();
        assert!(b.x > 0.85 && b.y > 0.15 && b.y < 0.25, "{b}");
        assert!(hog_uv(Vec2::new(300000.0, -450000.0)).is_none());
        assert!(hog_floor_tile(7).ends_with("Level_07_D"));
        // Region lookup and centroid.
        let sq = vec![Vec2::ZERO, Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0), Vec2::new(0.0, 10.0)];
        assert!(inside(&sq, Vec2::splat(5.0)) && !inside(&sq, Vec2::new(11.0, 5.0)));
        assert!((centroid(&sq).0 - Vec2::splat(5.0)).length() < 1e-3);
        d.regions.push(MapRegion { key: "R".into(), loc_key: "R".into(), hl_min: 1, hl_max: 2, label_at: None, shapes: vec![sq] });
        assert_eq!(d.region_at(Vec2::splat(3.0)).map(|r| r.key.as_str()), Some("R"));
    }

    #[test]
    fn systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.init_resource::<MapData>().add_systems(Update, poll_load);
        app.update();
    }
}
