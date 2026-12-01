//! Economy Stage B (docs/design/economy.md §2): shared, finite gathering nodes.
//!
//! - **Zones.** A node in HL's allowance regions (castle, Hogsmeade, the valley:
//!   `gathering.allowance_regions`) keeps today's per-player respawn (`gathering.shared_regrow_s`
//!   `allowance_s`, yield 1). Everywhere else a node is **shared**: it holds a few picks
//!   (`gathering.node_stock`) that everyone takes from and that grow back one at a time
//!   (`gathering.shared_regrow_s`). Contested ground (`gathering.contested_regions`, and dungeons)
//!   yields more (`node_stock.contested_yield_mul`, bigger Moonstone deposits).
//! - **Regional rarity.** HL's `TileForegeableSpawning.Density` per world tile and category: the
//!   top quarter of a category's tiles (`node_stock.tile_top_share`) give `tile_top_yield` a pick.
//! - **Seasons and weather** (`gathering.season_mods`): multipliers on regrowth (0 = dormant) and
//!   extra yield, from the server's season, rain and the full moon ([`Climate`]).
//! - **Persistence.** [`NodeStock`] keeps only the nodes that aren't full; dirty rows go to the
//!   store's `node_state` (migration 11) in batches, so a restart doesn't refill the world.
//!
//! Escapes ([`NodeRules`], docs/properties/env-escapes.md): `OPENHL_SHARED_NODES=0`,
//! `OPENHL_NODE_SEASONS=0`, `OPENHL_CONTESTED_REGIONS=0`, `OPENHL_PVP_MATERIAL_DROP=0`,
//! `OPENHL_DUNGEON_NODES=0`.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

fn env_on(key: &str) -> bool {
    !std::env::var(key).is_ok_and(|v| v.trim() == "0" || v.trim().eq_ignore_ascii_case("off"))
}

/// The Stage B switches (a resource, so tests run the old and new rules in one process).
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeRules {
    /// Shared, finite nodes outside the allowance ring (`OPENHL_SHARED_NODES=0`: per player, as before).
    pub shared: bool,
    /// Season / weather / moon modifiers (`OPENHL_NODE_SEASONS=0`).
    pub seasons: bool,
    /// The Contested regions (`OPENHL_CONTESTED_REGIONS=0`: only dungeons are Contested).
    pub contested: bool,
    /// A Contested knock-out also takes a share of one raw-material stack (`OPENHL_PVP_MATERIAL_DROP=0`).
    pub material_drop: bool,
    /// Gathering nodes inside dungeon worlds (`OPENHL_DUNGEON_NODES=0`: Overland only, as before).
    pub dungeon_nodes: bool,
}

impl NodeRules {
    pub const ON: NodeRules = NodeRules { shared: true, seasons: true, contested: true, material_drop: true, dungeon_nodes: true };
    pub const OFF: NodeRules = NodeRules { shared: false, seasons: false, contested: false, material_drop: false, dungeon_nodes: false };

    pub fn env() -> NodeRules {
        NodeRules {
            shared: env_on("OPENHL_SHARED_NODES"),
            seasons: env_on("OPENHL_NODE_SEASONS"),
            contested: env_on("OPENHL_CONTESTED_REGIONS"),
            material_drop: env_on("OPENHL_PVP_MATERIAL_DROP"),
            dungeon_nodes: env_on("OPENHL_DUNGEON_NODES"),
        }
    }
}

impl Default for NodeRules {
    fn default() -> Self {
        Self::env()
    }
}

/// Where a node (or a player) stands, for the economy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum Zone {
    /// The allowance ring: per-player respawn.
    #[default]
    Ring,
    /// Shared, normal yields.
    Wilds,
    /// Shared, better yields, Contested knock-outs (the Contested regions and dungeons).
    Contested,
}

/// What a node is, for its stock and the season table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    /// A forageable (Leech Juice, Lacewing Flies, Horklump, Ashwinder Eggs, Leaping Toadstool, Timber).
    Forage,
    /// A wild plant pot (`BP_Plant_*`) or the Mandrake population.
    Plant,
    /// A Moonstone deposit: `BP_StoneResource` A, B or C (0, 1, 2).
    Stone(u8),
}

// ---------------------------------------------------------------------------
// Property tables
// ---------------------------------------------------------------------------

/// `gathering.shared_regrow_s`: seconds for one unit to grow back on a shared node.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct RegrowTable {
    /// Forageables (s).
    pub forage_s: f32,
    /// Moonstone deposits (s).
    pub moonstone_s: f32,
    /// Wild plants: HL's `PlantDefinition.RegrowthTimeSec` × this.
    pub plant_mul: f32,
    /// Per-player respawn inside the allowance ring (s).
    pub allowance_s: f32,
}

impl Default for RegrowTable {
    fn default() -> Self {
        RegrowTable { forage_s: 900.0, moonstone_s: 1800.0, plant_mul: 2.0, allowance_s: 1800.0 }
    }
}

/// `gathering.node_stock`: picks a full shared node holds, and the regional yields.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct StockTable {
    pub forage: u8,
    pub plant: u8,
    /// `BP_StoneResource` A / B / C.
    pub stone: [u8; 3],
    /// The same in Contested ground.
    pub contested_stone: [u8; 3],
    /// Yield multiplier in Contested ground (regions and dungeons).
    pub contested_yield_mul: u32,
    /// The top share of a category's tiles (HL `TileForegeableSpawning.Density`, non-zero tiles)...
    pub tile_top_share: f32,
    /// ... gives this many a pick (the rest 1).
    pub tile_top_yield: u32,
}

impl Default for StockTable {
    fn default() -> Self {
        StockTable { forage: 2, plant: 1, stone: [3, 2, 1], contested_stone: [4, 3, 1], contested_yield_mul: 2, tile_top_share: 0.25, tile_top_yield: 2 }
    }
}

impl StockTable {
    /// A full node's picks.
    pub fn max(&self, kind: NodeKind, zone: Zone) -> u8 {
        match kind {
            NodeKind::Forage => self.forage,
            NodeKind::Plant => self.plant,
            NodeKind::Stone(i) => {
                let i = (i as usize).min(2);
                if zone == Zone::Contested { self.contested_stone[i] } else { self.stone[i] }
            }
        }
        .max(1)
    }
}

/// One row of `gathering.season_mods`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SeasonMod {
    /// `spring`, `summer`, `autumn` (or `fall`), `winter`, `rain` (rain or storm) or `fullmoon`
    /// (a clear night under a real full moon).
    pub when: String,
    /// Item ids (`LacewingFlies`, `Dittany_Byproduct`...), `@plants` (wild plant pots) or `@all`.
    pub items: Vec<String>,
    /// Regrowth time × this (lower is faster; 0 = dormant, nothing grows back).
    #[serde(default = "one")]
    pub regrow_mul: f32,
    /// Extra units per pick.
    #[serde(default)]
    pub yield_add: u32,
    /// Only for nodes in the open (the Overland), not in caves and dungeons.
    #[serde(default)]
    pub outdoor: bool,
}

fn one() -> f32 {
    1.0
}

/// `gathering.season_mods`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SeasonMods {
    pub mods: Vec<SeasonMod>,
}

impl Default for SeasonMods {
    /// docs/design/economy.md §2.2.
    fn default() -> Self {
        let m = |when: &str, items: &[&str], regrow_mul: f32, yield_add: u32, outdoor: bool| SeasonMod { when: when.into(), items: items.iter().map(|s| (*s).into()).collect(), regrow_mul, yield_add, outdoor };
        SeasonMods {
            mods: vec![
                m("spring", &["@plants"], 0.75, 0, false),
                m("spring", &["Dittany_Byproduct", "Knotgrass_Byproduct", "Mallowsweet_Byproduct"], 1.0, 1, false),
                m("summer", &["LacewingFlies"], 0.75, 0, false),
                m("summer", &["HorklumpJuice"], 1.25, 0, false),
                m("autumn", &["LeapingToadstool_Byproduct", "Fluxweed_Byproduct"], 1.0, 1, false),
                m("winter", &["@plants"], 0.0, 0, true),
                m("winter", &["Moonstone"], 0.75, 0, false),
                m("winter", &["AshwinderEggs"], 1.0, 1, false),
                m("rain", &["LeechJuice", "HorklumpJuice"], 0.5, 0, false),
                m("rain", &["LacewingFlies"], 1.5, 0, false),
                m("fullmoon", &["Fluxweed_Byproduct"], 1.0, 1, false),
            ],
        }
    }
}

// ---------------------------------------------------------------------------
// Climate
// ---------------------------------------------------------------------------

/// The conditions the season table reads (refreshed every second from `seasons`, `weather`, `clock`).
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Climate {
    /// HL index: fall 1, winter 2, spring 3, summer 4.
    pub season: u8,
    /// Rain or storm (`weather::WeatherDirector::wet`).
    pub wet: bool,
    /// A night (game clock 20:00–06:00) under a real full moon ([`full_moon`]).
    pub full_moon: bool,
}

impl Default for Climate {
    fn default() -> Self {
        Climate { season: 3, wet: false, full_moon: false }
    }
}

/// Is the real moon full at `unix` (UTC)? Within a day and a half of the middle of the synodic
/// month (29.53 days) counted from the new moon of 2000-01-06 18:14 UTC.
pub fn full_moon(unix: i64) -> bool {
    const SYNODIC: f64 = 29.530_588_853 * 86_400.0;
    const NEW_MOON_2000: f64 = 947_182_440.0;
    let phase = (unix as f64 - NEW_MOON_2000).rem_euclid(SYNODIC) / 86_400.0;
    (phase - 14.765).abs() <= 1.5
}

impl SeasonMod {
    fn applies(&self, c: &Climate) -> bool {
        match self.when.to_ascii_lowercase().as_str() {
            "autumn" | "fall" => c.season == 1,
            "winter" => c.season == 2,
            "spring" => c.season == 3,
            "summer" => c.season == 4,
            "rain" | "wet" => c.wet,
            "fullmoon" | "full_moon" => c.full_moon,
            _ => false,
        }
    }

    fn matches(&self, item: &str, kind: NodeKind, outdoor: bool) -> bool {
        (!self.outdoor || outdoor) && self.items.iter().any(|i| i == "@all" || (i == "@plants" && kind == NodeKind::Plant) || i == item)
    }
}

impl SeasonMods {
    /// (regrowth multiplier, extra yield) for one node now.
    pub fn effect(&self, c: &Climate, item: &str, kind: NodeKind, outdoor: bool) -> (f32, u32) {
        self.mods.iter().filter(|m| m.applies(c) && m.matches(item, kind, outdoor)).fold((1.0, 0), |(mul, add), m| (mul * m.regrow_mul.max(0.0), add + m.yield_add))
    }
}

// ---------------------------------------------------------------------------
// Regional rarity (HL `TileForegeableSpawning`)
// ---------------------------------------------------------------------------

/// HL's `TileForegeableSpawning.Category` for a node class (`BP_LeechJuice_Population_C` → `LeechJuice`).
pub fn tile_category(class: &str) -> Option<&'static str> {
    let core = class.strip_prefix("BP_").unwrap_or(class).strip_suffix("_C").unwrap_or(class);
    let core = core.strip_suffix("_Population").unwrap_or(core);
    Some(match core {
        "LeechJuice" | "LeechForagable" => "LeechJuice",
        "LacewingFlies" | "LacewingFly" => "LacewingFlies",
        "Horklump" => "Horklump",
        "AshwinderEgg" => "AshwinderEgg",
        "LeapingToadstools" | "Forageable_Leaping_Toadstool_Mound" => "LeapingToadstools",
        "StoneResourceA" => "StoneResourceA",
        "StoneResourceB" => "StoneResourceB",
        "StoneResourceC" => "StoneResourceC",
        _ => return None,
    })
}

/// The Overland world tile of a level (`/Game/Levels/Overland/HOG/TU_BB` → `TU_BB`).
pub fn tile_of(level: &str) -> Option<&str> {
    level.strip_prefix("/Game/Levels/Overland/HOG/").filter(|t| !t.contains('/'))
}

/// The (tile, category) pairs in the top `share` of each category's non-zero tiles by density.
pub fn top_tiles(rows: &[(String, String, f64)], share: f32) -> HashSet<(String, String)> {
    let mut by_cat: HashMap<&str, Vec<f64>> = HashMap::new();
    for (_, c, d) in rows.iter().filter(|r| r.2 > 0.0) {
        by_cat.entry(c.as_str()).or_default().push(*d);
    }
    let cut: HashMap<&str, f64> = by_cat
        .into_iter()
        .map(|(c, mut v)| {
            v.sort_by(|a, b| b.total_cmp(a));
            let k = ((v.len() as f32 * share.clamp(0.0, 1.0)).ceil() as usize).clamp(1, v.len());
            (c, v[k - 1])
        })
        .collect();
    rows.iter().filter(|(_, c, d)| *d > 0.0 && cut.get(c.as_str()).is_some_and(|t| d >= t)).map(|(t, c, _)| (t.clone(), c.clone())).collect()
}

// ---------------------------------------------------------------------------
// Shared stock
// ---------------------------------------------------------------------------

/// A shared node that isn't full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Low {
    pub stock: u8,
    /// Unix s when the next unit grows back.
    pub next_at: i64,
}

/// What [`NodeStock::regrow`] needs to know about a node now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Growth {
    pub max: u8,
    /// Seconds for one unit now (season and weather applied); `None` = dormant.
    pub regrow_s: Option<i64>,
    /// The unmodified regrowth (a dormant node rechecks after this).
    pub base_s: i64,
}

/// Every shared node that isn't full (a full node has no entry), the rows to save, and the node
/// ids whose stock changed (to update their replicated [`shared::gathering::HarvestNode`]).
#[derive(Resource, Default)]
pub struct NodeStock {
    low: HashMap<u64, Low>,
    dirty: HashSet<u64>,
    changed: Vec<u64>,
    /// The saved state has been read (no store: at once). Shared picks wait for it.
    pub loaded: bool,
}

impl NodeStock {
    /// Picks left on a node whose full stock is `max`.
    pub fn stock(&self, id: u64, max: u8) -> u8 {
        self.low.get(&id).map_or(max, |l| l.stock.min(max))
    }

    /// Every node full and nothing to load (no store; tests).
    pub fn ready() -> Self {
        NodeStock { loaded: true, ..Default::default() }
    }

    /// Takes one pick. `Err(wait)`: picked clean, the next unit in `wait` s.
    pub fn take(&mut self, id: u64, g: Growth, now: i64) -> Result<u8, i64> {
        let l = self.low.entry(id).or_insert(Low { stock: g.max, next_at: now + g.regrow_s.unwrap_or(g.base_s).max(1) });
        if l.stock == 0 {
            return Err((l.next_at - now).max(1));
        }
        l.stock = l.stock.min(g.max) - 1;
        let left = l.stock;
        self.dirty.insert(id);
        self.changed.push(id);
        Ok(left)
    }

    /// Grows back what is due by `now`. `growth(id)`: the node's numbers now (`None`: no such
    /// node any more, the row is dropped).
    pub fn regrow(&mut self, now: i64, mut growth: impl FnMut(u64) -> Option<Growth>) {
        let mut full = vec![];
        for (id, l) in self.low.iter_mut().filter(|(_, l)| l.next_at <= now) {
            let Some(g) = growth(*id) else {
                full.push(*id);
                continue;
            };
            let Some(r) = g.regrow_s else {
                // Dormant (winter): nothing grows; look again after the ordinary time.
                l.next_at = now + g.base_s.max(1);
                self.dirty.insert(*id);
                continue;
            };
            let before = l.stock;
            while l.next_at <= now && l.stock < g.max {
                l.stock += 1;
                l.next_at += r.max(1);
            }
            if l.stock >= g.max {
                full.push(*id);
            } else if l.stock == before {
                l.next_at = now + r.max(1);
            }
            self.dirty.insert(*id);
            if l.stock != before {
                self.changed.push(*id);
            }
        }
        for id in full {
            if self.low.remove(&id).is_some() {
                self.dirty.insert(id);
                self.changed.push(id);
            }
        }
    }

    /// Node ids whose stock changed since the last call.
    pub fn take_changed(&mut self) -> Vec<u64> {
        let mut v = std::mem::take(&mut self.changed);
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Rows to save since the last call: `(node, Some((stock, next_at)))`, or `None` = full (delete).
    pub fn take_dirty(&mut self) -> Vec<(u64, Option<(u8, i64)>)> {
        let mut v: Vec<_> = self.dirty.drain().map(|id| (id, self.low.get(&id).map(|l| (l.stock, l.next_at)))).collect();
        v.sort_unstable_by_key(|r| r.0);
        v
    }

    /// The saved rows (`node_state`), merged under anything picked meanwhile.
    pub fn load(&mut self, rows: Vec<(u64, u8, i64)>) {
        for (id, stock, next_at) in rows {
            self.low.entry(id).or_insert(Low { stock, next_at });
            self.changed.push(id);
        }
        self.loaded = true;
    }

    /// Shared nodes that aren't full.
    pub fn low_count(&self) -> usize {
        self.low.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Growth = Growth { max: 2, regrow_s: Some(900), base_s: 900 };

    #[test]
    fn picks_run_out_and_grow_back_one_at_a_time() {
        let mut s = NodeStock::default();
        assert_eq!(s.take(7, G, 1000), Ok(1));
        assert_eq!(s.take(7, G, 1001), Ok(0));
        assert_eq!(s.take(7, G, 1002), Err(898), "picked clean until the first unit is back");
        s.regrow(1899, |_| Some(G));
        assert_eq!(s.stock(7, 2), 0);
        s.regrow(1900, |_| Some(G));
        assert_eq!(s.stock(7, 2), 1);
        assert_eq!(s.take_changed(), vec![7]);
        s.regrow(2800, |_| Some(G));
        assert_eq!(s.stock(7, 2), 2);
        assert_eq!(s.low_count(), 0, "a full node has no row");
        assert_eq!(s.take_dirty(), vec![(7, None)], "and its saved row is deleted");
    }

    #[test]
    fn a_picked_node_keeps_its_regrowth_running() {
        let mut s = NodeStock::default();
        s.take(1, G, 0).unwrap();
        s.regrow(500, |_| Some(G));
        s.take(1, G, 500).unwrap();
        // The first unit's timer (900) isn't restarted by the second pick.
        s.regrow(900, |_| Some(G));
        assert_eq!(s.stock(1, 2), 1);
    }

    #[test]
    fn dormant_nodes_dont_grow_and_a_restart_catches_up() {
        let mut s = NodeStock::default();
        s.take(3, G, 0).unwrap();
        s.take(3, G, 0).unwrap();
        let winter = Growth { regrow_s: None, ..G };
        for t in (900..20_000).step_by(300) {
            s.regrow(t, |_| Some(winter));
        }
        assert_eq!(s.stock(3, 2), 0, "winter: nothing grows back");
        // A restart: the saved row, long overdue.
        let mut r = NodeStock::default();
        r.load(vec![(3, 0, 100)]);
        r.regrow(5_000, |_| Some(G));
        assert_eq!(r.stock(3, 2), 2);
    }

    #[test]
    fn season_table_effects() {
        let t = SeasonMods::default();
        let winter = Climate { season: 2, ..default() };
        assert_eq!(t.effect(&winter, "Dittany_Byproduct", NodeKind::Plant, true).0, 0.0, "outdoor wild plants are dormant in winter");
        assert_eq!(t.effect(&winter, "Dittany_Byproduct", NodeKind::Plant, false).0, 1.0, "not in a cave");
        assert_eq!(t.effect(&winter, "Moonstone", NodeKind::Stone(0), true), (0.75, 0));
        let spring = Climate { season: 3, ..default() };
        assert_eq!(t.effect(&spring, "Dittany_Byproduct", NodeKind::Plant, true), (0.75, 1));
        let wet_summer = Climate { season: 4, wet: true, ..default() };
        assert_eq!(t.effect(&wet_summer, "LacewingFlies", NodeKind::Forage, true).0, 0.75 * 1.5);
        assert_eq!(t.effect(&wet_summer, "HorklumpJuice", NodeKind::Forage, true).0, 1.25 * 0.5);
        let moon = Climate { season: 1, full_moon: true, ..default() };
        assert_eq!(t.effect(&moon, "Fluxweed_Byproduct", NodeKind::Plant, true), (1.0, 2), "autumn + full moon");
    }

    #[test]
    fn regional_tiles_and_categories() {
        assert_eq!(tile_category("BP_LeechJuice_Population_C"), Some("LeechJuice"));
        assert_eq!(tile_category("BP_Horklump_C"), Some("Horklump"));
        assert_eq!(tile_category("BP_StoneResourceB_Population_C"), Some("StoneResourceB"));
        assert_eq!(tile_category("BP_Plant_Dittany_C"), None);
        assert_eq!(tile_of("/Game/Levels/Overland/HOG/TU_BB"), Some("TU_BB"));
        assert_eq!(tile_of("/Game/Environment/HauntedShop/Maps/HauntedShop_Dungeon_03"), None);
        let rows: Vec<(String, String, f64)> = (0..8).map(|i| (format!("T{i}"), "Horklump".to_string(), i as f64)).collect();
        let top = top_tiles(&rows, 0.25);
        // Non-zero tiles T1..T7 (7): the top quarter is ceil(1.75) = 2 tiles.
        assert_eq!(top.len(), 2);
        assert!(top.contains(&("T7".into(), "Horklump".into())) && top.contains(&("T6".into(), "Horklump".into())));
    }

    #[test]
    fn moon_phase() {
        // 2026-10-26 04:12 UTC was a full moon; 2026-11-09 was a new moon.
        assert!(full_moon(1_792_987_920));
        assert!(!full_moon(1_794_207_720));
        assert!(!full_moon(1_793_448_000), "2026-10-31: waning");
    }

    #[test]
    fn contested_stones_hold_more() {
        let t = StockTable::default();
        assert_eq!(t.max(NodeKind::Stone(0), Zone::Wilds), 3);
        assert_eq!(t.max(NodeKind::Stone(0), Zone::Contested), 4);
        assert_eq!(t.max(NodeKind::Stone(1), Zone::Contested), 3);
        assert_eq!(t.max(NodeKind::Forage, Zone::Contested), 2);
    }
}
