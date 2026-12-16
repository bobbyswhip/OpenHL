//! Potions, gathering & magical beasts (docs/design/potions-gathering.md), server side:
//! HL's harvest points, brewing stations and potting tables; per-player timed jobs (brews,
//! pots, node regrowth) persisted in the M8 store; potion effects the server applies; the
//! captured-beast collection and its by-products. Wild beasts themselves live in `beasts.rs`.
//!
//! - **Data**: `PotionDefinition` (7 recipes: ingredients, `TimeToBrewSec`, `Yield`),
//!   `PlantDefinition` (8 plants: product, `GrowthTimeSec`, regrowth, yields), the recipe /
//!   seed items of `ItemDefinition` (`Recipe_Potion` / `Recipe_Plant`, joined by `LockID`),
//!   `CreatureDefinition` (by-product, count, production time, capture rules) — all read
//!   once from the player's own game DB. Placements come from the level sweep
//!   (`hlassets::export::gathering`, cached as `gathering.json` next to the runtime world).
//! - **Nodes** spawn as replicated [`HarvestNode`] entities within [`NODE_WAKE_M`] of a
//!   player and are culled again past [`NODE_CULL_M`] (rooms per region, like everything else;
//!   a dungeon's nodes in that dungeon's room).
//! - **Economy Stage B** (docs/design/economy.md §2, [`stock`], [`regions`]): inside the
//!   allowance ring (castle, Hogsmeade, the valley) respawn is per player: picking a node starts
//!   *your* regrowth timer (a `node:<id>` job) and the node stays for everyone else. In the Wilds,
//!   Contested regions and dungeons a node is **shared and finite** ([`NodeStock`]): a few picks for
//!   everyone, regrowing one at a time by season, weather and region; Contested ground yields more.
//! - **Every inventory change** here is one store transaction with its audit rows and the
//!   job rows that go with it (`persist::commit_craft`), so a brew can't exist without its
//!   ingredients having been spent, nor be collected twice.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use shared::{
    combat::{CombatState, Cooldowns, PlayerId, SPELL_COUNT, Spell, Vitals, ticks},
    enemy::Creature,
    gathering::*,
    inventory::{ConsumeEffect, InventorySync, ItemStack},
    movement::FLOAT_HEIGHT,
    net::{PlayerWorld, ReliableChannel},
};

use crate::{
    CellRooms, ClientInfo, ServerPlayer, ServerSettings,
    inventory::{Inventory, PotionUsed},
    persist::{Persisted, Restore},
    store::{BeastRow, CraftOp, CraftSave, JobRow, Store},
};

pub mod regions;
#[cfg(test)]
pub(crate) mod sim;
#[cfg(test)]
mod stage_c;
#[cfg(test)]
mod tiers;
pub mod stock;

pub use regions::{ContestedGround, ContestedKo, RegionIndex};
pub use stock::{Climate, Growth, NodeKind, NodeRules, NodeStock, Zone};

/// This module's tunables as `gathering.*` properties (docs/properties/gathering.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "gathering";
        /// Per-player respawn of an Overland forageable (s). HL respawns its forageables when their
        /// area streams back in; an MMO world never unloads, so this stands in. --harvest-respawn sets it.
        #[prop(unit = "s", min = 5.0, reload = Restart)]
        pub static FORAGE_RESPAWN_S: f32 = shared::gathering::FORAGE_RESPAWN_S;
        /// Nodes within this of a player are spawned (m).
        #[prop(unit = "m", min = 0.0)]
        pub static NODE_WAKE_M: f32 = 80.0;
        /// ... and culled beyond this (m).
        #[prop(unit = "m", min = 0.0)]
        pub static NODE_CULL_M: f32 = 110.0;
        /// Grid cell for the node index (m).
        #[prop(unit = "m", min = 1.0, reload = Restart)]
        pub static GRID_M: f32 = 64.0;
        /// Most captured beasts one character keeps (ours: HL's Nab-Sack + Vivarium capacities are
        /// talent- and biome-dependent).
        #[prop(min = 0.0)]
        pub static MAX_BEASTS: usize = 24;
        /// Thunderbrew: storm radius (m), strike period (s), damage, stun (s). Ours (HL's numbers live
        /// in the ability blueprint, not the DB).
        #[prop(unit = "m", min = 0.0)]
        pub static THUNDER_RADIUS: f32 = 8.0;
        /// Thunderbrew: seconds between lightning strikes.
        #[prop(unit = "s", min = 0.05)]
        pub static THUNDER_PERIOD: f32 = 1.5;
        /// Thunderbrew: damage of one strike.
        #[prop(min = 0.0)]
        pub static THUNDER_DAMAGE: f32 = 12.0;
        /// Thunderbrew: stun of one strike (s).
        #[prop(unit = "s", min = 0.0)]
        pub static THUNDER_STUN: f32 = 0.6;
        /// Focus Potion: remaining spell cooldowns are scaled by this while it lasts (ours).
        #[prop(min = 0.0)]
        pub static FOCUS_COOLDOWN_SCALE: f32 = 0.5;
        /// Economy Stage B (docs/design/economy.md §2.1): seconds for one unit to grow back on a
        /// shared node — forageables (`forage_s`), Moonstone (`moonstone_s`), wild plants (HL's
        /// `RegrowthTimeSec` × `plant_mul`) — and the per-player respawn inside the allowance ring
        /// (`allowance_s`).
        #[prop()]
        pub static SHARED_REGROW_S: shared::props::Table<super::stock::RegrowTable> = shared::props::Table(super::stock::RegrowTable::default());
        /// Economy Stage B: picks a full shared node holds (forageables, wild plants, Moonstone A/B/C,
        /// bigger deposits in Contested ground), the Contested yield multiplier, and the regional
        /// yield: the top `tile_top_share` of a category's HL tiles (`TileForegeableSpawning`) give
        /// `tile_top_yield` a pick.
        #[prop(reload = Restart)]
        pub static NODE_STOCK: shared::props::Table<super::stock::StockTable> = shared::props::Table(super::stock::StockTable::default());
        /// Economy Stage B (docs/design/economy.md §2.2): season, rain and full-moon modifiers on
        /// shared nodes: `when` (`spring`/`summer`/`autumn`/`winter`/`rain`/`fullmoon`), `items`
        /// (item ids, `@plants`, `@all`), `regrow_mul` (0 = dormant), `yield_add`, `outdoor`.
        #[prop()]
        pub static SEASON_MODS: shared::props::Table<super::stock::SeasonMods> = shared::props::Table(super::stock::SeasonMods::default());
        /// Economy Stage B: HL regions (`WorldRegions`) where nodes stay per player (the allowance
        /// ring: a new student is never locked out).
        #[prop(reload = Restart)]
        pub static ALLOWANCE_REGIONS: Vec<String> = vec!["HogwartsRegion".to_owned(), "HogsmeadeRegion".to_owned(), "HogwartsValleyRegion".to_owned()];
        /// Economy Stage B (owner decision §11.1 #3): HL regions that are Contested ground — better
        /// yields, and a knock-out takes galleons and materials. Empty: only dungeons are Contested.
        #[prop(reload = Restart)]
        pub static CONTESTED_REGIONS: Vec<String> = vec!["ForbiddenForestRegion".to_owned(), "NorthSwamp".to_owned(), "SouthSwampRegion".to_owned()];
        /// Economy Stage B (owner decision §11.1 #4): a Contested knock-out takes this share of one
        /// random raw-material stack (forageables, plant products, enemy drops, Moonstone) ...
        #[prop(min = 0.0, max = 1.0)]
        pub static KO_MATERIAL_FRAC: f32 = 0.25;
        /// ... and at most this many units.
        #[prop(min = 0.0)]
        pub static KO_MATERIAL_CAP: u32 = 10;
        /// Economy Stage B: shared node stock is saved to the store at most this often (s).
        #[prop(unit = "s", min = 1.0)]
        pub static NODE_SAVE_S: f32 = 10.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

// ---------------------------------------------------------------------------
// Catalog (game DB)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PotionRow {
    pub id: String,
    pub ingredients: Vec<(String, u32)>,
    pub brew_s: i64,
    pub yield_qty: u32,
    /// The `Recipe_Potion` item that teaches it (`None`: no lock, known from the start).
    pub recipe_item: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PlantRow {
    pub id: String,
    pub product: String,
    pub growth_s: i64,
    pub regrowth_s: i64,
    pub multi: bool,
    pub yield_planted: u32,
    pub yield_foraged: u32,
    /// `PlantSizes` index: 0 small, 1 medium, 2 large (which pots it fits).
    pub size: u8,
}

#[derive(Clone, Debug, Default)]
pub struct CreatureRow {
    pub byproduct: Option<String>,
    pub harvest_count: u32,
    pub production_s: i64,
    pub capturable: bool,
    pub capture_s: f32,
    pub capture_m: f32,
    pub only_kneeling: bool,
    pub aggressive: bool,
}

/// Everything crafting needs from the DB.
#[derive(Resource, Default)]
pub struct CraftCatalog {
    pub potions: HashMap<String, PotionRow>,
    pub plants: HashMap<String, PlantRow>,
    /// Seed item (`Mandrake_Seed`) → `PlantID`.
    pub seeds: HashMap<String, String>,
    pub creatures: HashMap<String, CreatureRow>,
    /// Economy Stage B: the raw materials a Contested knock-out may take (HL `ItemType` in
    /// [`regions::RAW_MATERIAL_TYPES`]).
    pub raw_materials: HashSet<String>,
    /// Economy Stage B: (world tile, `TileForegeableSpawning` category) pairs in the top share of
    /// their category's density (the regional yield).
    pub tile_top: HashSet<(String, String)>,
    /// Economy Stage C: HL's Room of Requirement generators (`crate::plots`).
    pub gens: crate::plots::GenCatalog,
    /// Economy Stage C: HL's `CreatureColorVariationBreeding` (parent, parent, child, weight).
    pub breeding: Vec<(String, String, String, f64)>,
}

fn get_f(v: ValueRef) -> Option<f64> {
    match v {
        ValueRef::Integer(i) => Some(i as f64),
        ValueRef::Real(r) => Some(r),
        ValueRef::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
        _ => None,
    }
}

fn get_s(v: ValueRef) -> Option<String> {
    match v {
        ValueRef::Text(t) => std::str::from_utf8(t).ok().map(str::to_owned).filter(|s| !s.is_empty() && s != "None"),
        _ => None,
    }
}

impl CraftCatalog {
    pub fn load(c: &Connection) -> Result<Self, String> {
        let err = |e: rusqlite::Error| e.to_string();
        let mut cat = CraftCatalog::default();
        // `ItemDefinition` recipe / seed items, keyed by the `LockID` they unlock.
        let mut by_lock: HashMap<String, (String, String, f64)> = HashMap::new();
        {
            let mut st = c.prepare("SELECT ItemID, ItemType, LockID, EconomyValue FROM ItemDefinition WHERE ItemType IN ('Recipe_Potion', 'Recipe_Plant')").map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let s = |i: usize| r.get_ref(i).ok().and_then(get_s);
                if let (Some(id), Some(ty), Some(lock)) = (s(0), s(1), s(2)) {
                    by_lock.insert(lock, (id, ty, r.get_ref(3).ok().and_then(get_f).unwrap_or(0.0)));
                }
            }
        }
        {
            let mut st = c
                .prepare("SELECT PotionID, LockID, Ingredient1, Quantity1, Ingredient2, Quantity2, Ingredient3, Quantity3, Ingredient4, Quantity4, Ingredient5, Quantity5, Ingredient6, Quantity6, TimeToBrewSec, Yield FROM PotionDefinition")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let s = |i: usize| r.get_ref(i).ok().and_then(get_s);
                let f = |i: usize| r.get_ref(i).ok().and_then(get_f);
                let Some(id) = s(0) else { continue };
                let mut ingredients = vec![];
                for k in 0..6 {
                    if let Some(item) = s(2 + k * 2) {
                        ingredients.push((item, f(3 + k * 2).unwrap_or(1.0).max(1.0) as u32));
                    }
                }
                // Only a potion with no lock (Wiggenweld) is known from the start. rc102: Edurus and
                // Felix have price-0 cards because HL's story hands them out; here the card, the class
                // (Edurus, Year 3) or the N.E.W.T. (Felix) teaches them ([`story_recipes_locked`]).
                let recipe_item = s(1).and_then(|l| by_lock.get(&l)).filter(|(_, ty, price)| ty == "Recipe_Potion" && (*price > 0.0 || story_recipes_locked())).map(|(item, ..)| item.clone());
                cat.potions.insert(id.clone(), PotionRow { id, ingredients, brew_s: f(14).unwrap_or(60.0) as i64, yield_qty: f(15).unwrap_or(1.0).max(1.0) as u32, recipe_item });
            }
        }
        let sizes: HashMap<String, u8> = c
            .prepare("SELECT PlantSizeID, PlantSizeIndex FROM PlantSizes")
            .and_then(|mut st| st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u8)))?.collect())
            .unwrap_or_default();
        {
            let mut st = c
                .prepare("SELECT PlantID, Plant_LockID, Plant_Product, PlotSize, GrowthTimeSec, IsMultiHarvestable, RegrowthTimeSec, Yield_Planted, Yield_Foraged FROM PlantDefinition")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let s = |i: usize| r.get_ref(i).ok().and_then(get_s);
                let f = |i: usize| r.get_ref(i).ok().and_then(get_f);
                let (Some(id), Some(product)) = (s(0), s(2)) else { continue };
                if let Some((seed, ..)) = s(1).and_then(|l| by_lock.get(&l)) {
                    cat.seeds.insert(seed.clone(), id.clone());
                }
                let size = s(3).and_then(|p| sizes.get(&p).copied()).unwrap_or(0);
                let growth_s = f(4).unwrap_or(600.0) as i64;
                cat.plants.insert(
                    id.clone(),
                    PlantRow {
                        id,
                        product,
                        growth_s,
                        regrowth_s: f(6).map_or(growth_s, |v| v as i64),
                        multi: f(5).unwrap_or(0.0) != 0.0,
                        yield_planted: f(7).unwrap_or(1.0).max(1.0) as u32,
                        yield_foraged: f(8).unwrap_or(1.0).max(1.0) as u32,
                        size,
                    },
                );
            }
        }
        {
            let mut st = c
                .prepare("SELECT CreatureID, ByProduct, ByproductHarvestCount, ByproductProductionTimeSec, CanBeCaptured, CapturingTime, CapturingDistanceMax, OnlyCapturableWhenNearDeathKneeling, isAgressive FROM CreatureDefinition")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let s = |i: usize| r.get_ref(i).ok().and_then(get_s);
                let f = |i: usize| r.get_ref(i).ok().and_then(get_f);
                let Some(id) = s(0) else { continue };
                cat.creatures.insert(
                    id,
                    CreatureRow {
                        byproduct: s(1),
                        harvest_count: f(2).unwrap_or(1.0).max(1.0) as u32,
                        production_s: f(3).unwrap_or(1500.0) as i64,
                        capturable: f(4).unwrap_or(0.0) != 0.0,
                        capture_s: f(5).unwrap_or(3.0) as f32,
                        capture_m: (f(6).unwrap_or(1250.0) as f32 * 0.01).max(3.0),
                        only_kneeling: f(7).unwrap_or(0.0) != 0.0,
                        aggressive: f(8).unwrap_or(0.0) != 0.0,
                    },
                );
            }
        }
        // Economy Stage B: the raw materials and the richest tiles (both optional: an older DB
        // without them just has no regional yield / no material share).
        {
            let types = regions::RAW_MATERIAL_TYPES.iter().map(|t| format!("'{t}'")).collect::<Vec<_>>().join(", ");
            if let Ok(mut st) = c.prepare(&format!("SELECT ItemID FROM ItemDefinition WHERE ItemType IN ({types})")) {
                cat.raw_materials = st.query_map([], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default();
            }
            let tiles: Vec<(String, String, f64)> = c
                .prepare("SELECT Tile, Category, Density FROM TileForegeableSpawning")
                .and_then(|mut st| st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get_ref(2).ok().and_then(get_f).unwrap_or(0.0))))?.collect())
                .unwrap_or_default();
            cat.tile_top = stock::top_tiles(&tiles, NODE_STOCK.get().0.tile_top_share);
        }
        // Economy Stage C: the generators and HL's breeding colours (optional, like the above).
        cat.gens = crate::plots::GenCatalog::load(c);
        cat.breeding = c
            .prepare("SELECT ParentVariation1, ParentVariation2, ChildVariation, ChanceWeight FROM CreatureColorVariationBreeding")
            .and_then(|mut st| st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get_ref(3).ok().and_then(get_f).unwrap_or(0.0))))?.collect())
            .unwrap_or_default();
        Ok(cat)
    }

    /// Economy Stage C: every beast by-product (what the poacher fence buys).
    pub fn byproducts(&self) -> HashSet<&str> {
        self.creatures.values().filter_map(|c| c.byproduct.as_deref()).collect()
    }

    /// The `PlantDefinition` row a wild `BP_Plant_<Name>_C` pot stands for.
    pub fn wild_plant(&self, name: &str) -> Option<&PlantRow> {
        self.plants.get(name).or_else(|| self.plants.get(&format!("{name}_Plant")))
    }

    /// Potions this inventory can brew (free recipes + recipe items carried + recipes learned in
    /// class, `taught`: guidance pass, [`knows_recipe`]).
    pub fn known_recipes(&self, inv: &Inventory, taught: &HashSet<String>) -> Vec<RecipeInfo> {
        let mut v: Vec<RecipeInfo> = self
            .potions
            .values()
            .filter(|p| p.recipe_item.as_ref().is_none_or(|r| knows_recipe(r, inv, taught)))
            .map(|p| RecipeInfo {
                potion: p.id.clone(),
                ingredients: p.ingredients.iter().map(|(i, q)| ItemStack { id: i.clone(), qty: *q }).collect(),
                brew_s: p.brew_s.max(0) as u32,
                yield_qty: p.yield_qty,
            })
            .collect();
        v.sort_by(|a, b| a.potion.cmp(&b.potion));
        v
    }

    /// Every plant a seed grows.
    pub fn plant_infos(&self) -> Vec<PlantInfo> {
        let mut v: Vec<PlantInfo> = self
            .seeds
            .iter()
            .filter_map(|(seed, id)| self.plants.get(id).map(|p| PlantInfo { seed: seed.clone(), product: p.product.clone(), grow_s: p.growth_s.max(0) as u32, yield_qty: p.yield_planted, size: p.size }))
            .collect();
        v.sort_by(|a, b| a.seed.cmp(&b.seed));
        v
    }
}

// ---------------------------------------------------------------------------
// Placements
// ---------------------------------------------------------------------------

pub(crate) struct NodeDef {
    pub(crate) id: u64,
    pub(crate) item: String,
    /// Per-player yield (HL's numbers; `OPENHL_SHARED_NODES=0`).
    qty: u32,
    class: String,
    pub(crate) pos: Vec3,
    parts: Vec<Vec3>,
    /// Per-player respawn before Stage B (s); a wild plant's HL `RegrowthTimeSec`.
    respawn_s: i64,
    /// Moonstone deposits also break under a damage spell (HL's only way to get them).
    breakable: bool,
    // -- economy Stage B --
    pub(crate) kind: NodeKind,
    /// The dungeon world it stands in (`None`: the Overland).
    pub(crate) world: Option<String>,
    pub(crate) zone: Zone,
    /// HL's region (Overland only).
    pub(crate) region: Option<String>,
    /// Units a shared pick gives before the Contested multiplier and the season (the regional
    /// tile yield, or a wild plant's `Yield_Foraged`).
    pub(crate) yield_base: u32,
}

impl NodeDef {
    /// Shared (Stage B) or per player (the allowance ring, or the escape)?
    pub(crate) fn shared(&self, rules: &NodeRules) -> bool {
        rules.shared && self.zone != Zone::Ring
    }

    /// The shared regrowth before season and weather (s).
    fn base_regrow_s(&self, t: &stock::RegrowTable) -> i64 {
        let s = match self.kind {
            NodeKind::Forage => t.forage_s,
            NodeKind::Stone(_) => t.moonstone_s,
            NodeKind::Plant => self.respawn_s as f32 * t.plant_mul,
        };
        s.max(1.0).round() as i64
    }

    /// This node's numbers now: full stock, regrowth (season and weather applied; `None` dormant).
    pub(crate) fn growth(&self, rules: &NodeRules, climate: &Climate) -> Growth {
        let base_s = timed(self.base_regrow_s(&SHARED_REGROW_S.get().0));
        let mul = if rules.seasons { SEASON_MODS.get().0.effect(climate, &self.item, self.kind, self.world.is_none()).0 } else { 1.0 };
        Growth { max: NODE_STOCK.get().0.max(self.kind, self.zone), regrow_s: (mul > 0.0).then(|| ((base_s as f32 * mul).round() as i64).max(1)), base_s }
    }

    /// Picks a full node holds (`gathering.node_stock`; a per-player node shows it always).
    pub(crate) fn max_stock(&self) -> u8 {
        NODE_STOCK.get().0.max(self.kind, self.zone)
    }

    /// Units one shared pick gives now (before Felix's luck).
    pub(crate) fn shared_yield(&self, rules: &NodeRules, climate: &Climate) -> u32 {
        let mul = if self.zone == Zone::Contested { NODE_STOCK.get().0.contested_yield_mul.max(1) } else { 1 };
        let add = if rules.seasons { SEASON_MODS.get().0.effect(climate, &self.item, self.kind, self.world.is_none()).1 } else { 0 };
        self.yield_base.max(1) * mul + add
    }
}

struct StationDef {
    id: u64,
    kind: StationKind,
    pos: Vec3,
    yaw: f32,
    key: String,
}

#[derive(Resource, Default)]
pub struct Placements {
    pub(crate) nodes: Vec<NodeDef>,
    by_id: HashMap<u64, usize>,
    /// Overland nodes by grid cell.
    grid: HashMap<(i32, i32), Vec<usize>>,
    /// Dungeon nodes by world key (lower case), each in that world's own frame.
    by_world: HashMap<String, Vec<usize>>,
    stations: Vec<StationDef>,
    /// Spawned node entities (index → entity).
    spawned: HashMap<usize, Entity>,
}

impl Placements {
    fn cell(p: Vec3) -> (i32, i32) {
        ((p.x / GRID_M.get()).floor() as i32, (p.z / GRID_M.get()).floor() as i32)
    }

    fn near(&self, p: Vec3, r: f32) -> impl Iterator<Item = usize> + '_ {
        let (cx, cz) = Self::cell(p);
        let n = (r / GRID_M.get()).ceil() as i32;
        (-n..=n).flat_map(move |dx| (-n..=n).map(move |dz| (cx + dx, cz + dz))).flat_map(move |c| self.grid.get(&c).into_iter().flatten().copied()).filter(move |&i| self.nodes[i].pos.distance(p) <= r)
    }

    /// [`Self::near`] in `world` (a dungeon's nodes are few: a plain scan of that world's list).
    fn near_in<'a>(&'a self, world: &'a PlayerWorld, p: Vec3, r: f32) -> Box<dyn Iterator<Item = usize> + 'a> {
        match world {
            PlayerWorld::Overland => Box::new(self.near(p, r)),
            PlayerWorld::Dungeon(k) => Box::new(self.by_world.get(&k.to_ascii_lowercase()).into_iter().flatten().copied().filter(move |&i| self.nodes[i].pos.distance(p) <= r)),
        }
    }

    /// The node `id`, if it stands in `world`.
    fn node_in(&self, id: u64, world: &PlayerWorld) -> Option<&NodeDef> {
        let n = &self.nodes[*self.by_id.get(&id)?];
        let here = match (world, &n.world) {
            (PlayerWorld::Overland, None) => true,
            (PlayerWorld::Dungeon(k), Some(w)) => k.eq_ignore_ascii_case(w),
            _ => false,
        };
        here.then_some(n)
    }

    /// A node by id.
    pub(crate) fn node(&self, id: u64) -> Option<&NodeDef> {
        self.by_id.get(&id).map(|&i| &self.nodes[i])
    }

    fn station(&self, id: u64) -> Option<&StationDef> {
        self.stations.iter().find(|s| s.id == id)
    }

    /// rc98: every station (id, kind, position), for the operator's `/crafts stations`.
    pub(crate) fn station_list(&self) -> impl Iterator<Item = (u64, StationKind, Vec3)> + '_ {
        self.stations.iter().map(|s| (s.id, s.kind, s.pos))
    }

    /// Guidance pass: where a station stands (the guide's waypoint to a finished pot or brew).
    pub(crate) fn station_pos(&self, id: u64) -> Option<Vec3> {
        self.station(id).map(|s| s.pos)
    }
}

/// rc168-gather: how far the guide looks for a harvest node or a station (m): a short walk.
pub const GUIDE_NODE_M: f32 = 400.0;

/// rc170: height a walk to a node takes in its stride (stairs, a slope; m) ...
pub const NODE_LEVEL_FREE_M: f32 = 4.0;
/// ... and the metres of walking each metre of height beyond it counts as.
pub const NODE_LEVEL_COST: f32 = 4.0;

/// rc170 (`scratch/notes/rc170-first-protocol.md`): how far a node at `n` is for a player at `p`, for the guide's choice.
/// Straight-line distance sent a player at the Clock Tower to a node 50 m below in the ravine under the wooden bridge
/// (the nearest in a line, far on foot): the height beyond [`NODE_LEVEL_FREE_M`] counts [`NODE_LEVEL_COST`] times.
/// `OPENHL_GUIDE_NODE_LEVEL=0`: the straight-line distance, as before.
pub fn walk_cost(p: Vec3, n: Vec3) -> f32 {
    if !shared::social::env_on("OPENHL_GUIDE_NODE_LEVEL") {
        return p.distance(n);
    }
    p.with_y(0.0).distance(n.with_y(0.0)) + NODE_LEVEL_COST * ((n.y - p.y).abs() - NODE_LEVEL_FREE_M).max(0.0)
}

/// rc168-gather: what the guide reads to point a harvest step at a real node (`quests::guide::waypoint`).
pub struct NodeGuide<'a> {
    pub places: &'a Placements,
    pub stock: &'a NodeStock,
    pub rules: NodeRules,
    /// Unix seconds (the clock a node's `node:<id>` regrowth job is stamped with).
    pub now: i64,
}

impl NodeGuide<'_> {
    /// A pick on `n` would succeed for this player now: a shared node with stock left, or a per-player node whose
    /// regrowth (`craft`'s `node:<id>` job) is over.
    pub(crate) fn ready(&self, n: &NodeDef, craft: Option<&Crafting>) -> bool {
        if n.shared(&self.rules) {
            return self.stock.stock(n.id, n.max_stock()) > 0;
        }
        craft.is_none_or(|c| c.jobs.get(&format!("node:{}", n.id)).is_none_or(|j| j.ready_at <= self.now))
    }

    /// The nearest node in `world` within [`GUIDE_NODE_M`] of `p` that is ready for this player, by [`walk_cost`].
    pub fn nearest_ready(&self, world: &PlayerWorld, p: Vec3, craft: Option<&Crafting>) -> Option<Vec3> {
        self.places.near_in(world, p, GUIDE_NODE_M).map(|i| &self.places.nodes[i]).filter(|n| self.ready(n, craft)).map(|n| n.pos).min_by(|a, b| walk_cost(p, *a).total_cmp(&walk_cost(p, *b)))
    }

    /// The nearest station of `kind` within [`GUIDE_NODE_M`] of `p` (stations stand in the Overland).
    pub fn nearest_station(&self, kind: StationKind, p: Vec3) -> Option<Vec3> {
        self.places.stations.iter().filter(|s| s.kind == kind && s.pos.distance(p) <= GUIDE_NODE_M).map(|s| s.pos).min_by(|a, b| a.distance_squared(p).total_cmp(&b.distance_squared(p)))
    }
}

/// Levels that aren't part of the shared Overland/castle world (dungeons and the Room of
/// Requirement are separate worlds; missions and world events are scripted copies).
fn separate_world(level: &str) -> bool {
    let l = level.to_ascii_lowercase();
    l.contains("dungeon") || l.contains("/missions/") || l.contains("/worldevents/") || l.contains("sanctuary") || l.contains("/cinematics/") || l.contains("/m_")
}

/// Economy Stage B (economy-audit §3.1, the Haunted Shop's wild Mandrake): the dungeon world a
/// level belongs to, from HL's dungeon keys (`DungeonEntrances.DungeonName`). A dungeon's maps sit
/// in a folder named after it (`.../HauntedShop_Dungeon_03/Sub_HauntedShop_Dungeon_03_Rendering`)
/// or carry its name (`Sub_Sanctum_Dungeon_Cavern2_Tech2`): the longest key that the folder or the
/// map (less a `Sub_` prefix) is, or starts with followed by `_`.
fn dungeon_of(level: &str, keys: &[String]) -> Option<String> {
    let l = level.to_ascii_lowercase();
    if !l.contains("dungeon") || l.contains("/missions/") || l.contains("/worldevents/") || l.contains("/cinematics/") {
        return None;
    }
    let mut segs = l.rsplit('/');
    let map = segs.next().unwrap_or("");
    let map = map.strip_prefix("sub_").unwrap_or(map);
    let folder = segs.next().unwrap_or("");
    keys.iter()
        .filter(|k| {
            let k = k.to_ascii_lowercase();
            [map, folder].iter().any(|c| *c == k || c.strip_prefix(k.as_str()).is_some_and(|rest| rest.starts_with('_')))
        })
        .max_by_key(|k| k.len())
        .cloned()
}

/// What Stage B needs to place nodes: HL's regions, HL's dungeon keys and the switches.
pub(crate) struct Zoning<'a> {
    pub regions: &'a RegionIndex,
    pub dungeon_keys: &'a [String],
    pub rules: NodeRules,
}

fn build_placements(points: &[hlassets::export::gathering::Point], origin: [f32; 3], cat: &CraftCatalog, forage_respawn: f32, zoning: &Zoning) -> Placements {
    use hlassets::export::gathering::Category;
    let to_bevy = |v: [f64; 3], o: [f32; 3]| Vec3::new((v[0] - o[0] as f64) as f32, (v[2] - o[2] as f64) as f32, (v[1] - o[1] as f64) as f32) * 0.01;
    let mut out = Placements::default();
    let mut seen = HashSet::new();
    let top_yield = NODE_STOCK.get().0.tile_top_yield.max(1);
    for p in points {
        // Dungeon maps (Stage B): their nodes in that dungeon's own frame (origin 0, like
        // `dungeons`); every other separate world stays out.
        let world = if zoning.rules.dungeon_nodes { dungeon_of(&p.level, zoning.dungeon_keys) } else { None };
        if world.is_none() && separate_world(&p.level) {
            continue;
        }
        let frame = if world.is_some() { [0.0; 3] } else { origin };
        let to_bevy = |v: [f64; 3]| to_bevy(v, frame);
        match p.category {
            Category::Population | Category::Actor => {
                // Moonstone deposits placed as actors carry a `LootDropComponent`: the objects
                // layer already serves them as per-player loot (`collectibles.rs` "chest").
                if p.class.starts_with("BP_Moonstone_") {
                    continue;
                }
                let (item, qty, respawn_s, kind, plant_yield) = match forage_for_class(&p.class) {
                    Some(f) => {
                        let kind = match p.class.strip_prefix("BP_StoneResource").and_then(|r| r.bytes().next()) {
                            Some(b @ b'A'..=b'C') => NodeKind::Stone(b - b'A'),
                            _ if f.item == "Mandrake_Byproduct" => NodeKind::Plant,
                            _ => NodeKind::Forage,
                        };
                        let respawn = if kind == NodeKind::Plant { cat.wild_plant("Mandrake").map_or(600, |pl| pl.regrowth_s.max(60)) } else { forage_respawn as i64 };
                        (f.item.to_owned(), f.qty, respawn, kind, None)
                    }
                    None => match wild_plant_of(&p.class).and_then(|n| cat.wild_plant(n)) {
                        Some(pl) => (pl.product.clone(), pl.yield_foraged, pl.regrowth_s.max(60), NodeKind::Plant, Some(pl.yield_foraged)),
                        None => continue,
                    },
                };
                let id = stable_id(&p.key);
                if !seen.insert(id) {
                    continue;
                }
                let i = out.nodes.len();
                let pos = to_bevy(p.ue);
                let (zone, region) = match &world {
                    // Dungeons are Contested (and stay so under `OPENHL_CONTESTED_REGIONS=0`).
                    Some(_) => (Zone::Contested, None),
                    None => {
                        let (z, r) = zoning.regions.zone_at_ue(p.ue[0] as f32, p.ue[1] as f32, &zoning.rules);
                        (z, r.map(str::to_owned))
                    }
                };
                // Regional rarity: HL's richest tiles for this category give more a pick.
                let tile_rich = stock::tile_of(&p.level).zip(stock::tile_category(&p.class)).is_some_and(|(t, c)| cat.tile_top.contains(&(t.to_owned(), c.to_owned())));
                let yield_base = plant_yield.unwrap_or(if tile_rich { top_yield } else { 1 });
                match &world {
                    Some(w) => out.by_world.entry(w.to_ascii_lowercase()).or_default().push(i),
                    None => out.grid.entry(Placements::cell(pos)).or_default().push(i),
                }
                out.by_id.insert(id, i);
                out.nodes.push(NodeDef {
                    id,
                    item,
                    qty,
                    class: p.class.clone(),
                    pos,
                    parts: p.parts.iter().map(|q| to_bevy(*q)).collect(),
                    respawn_s,
                    breakable: p.class.starts_with("BP_StoneResource"),
                    kind,
                    world: world.clone(),
                    zone,
                    region,
                    yield_base,
                });
            }
            Category::BrewStation | Category::PottingTable if world.is_none() => {
                let kind = if p.category == Category::BrewStation { StationKind::Brewing } else { StationKind::Potting };
                out.stations.push(StationDef { id: stable_id(&p.key), kind, pos: to_bevy(p.ue), yaw: (-p.yaw_deg as f32).to_radians(), key: p.key.clone() });
            }
            Category::BrewStation | Category::PottingTable | Category::Den => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Per-player state
// ---------------------------------------------------------------------------

#[derive(Default)]
enum LoadState {
    #[default]
    New,
    Loading(Mutex<mpsc::Receiver<Result<CraftSave, String>>>),
    Ready,
}

/// `OPENHL_CLASS_RECIPES=0`: a recipe learned in class is not known (only the carried card counts,
/// as before the guidance pass).
pub fn class_recipes_enabled() -> bool {
    shared::social::env_on("OPENHL_CLASS_RECIPES")
}

/// rc102: HL's price-0 recipe cards (Edurus, Felix: story rewards) lock their potion like any card.
/// `OPENHL_STORY_RECIPES_LOCKED=0`: they are known from the start again.
pub fn story_recipes_locked() -> bool {
    shared::social::env_on("OPENHL_STORY_RECIPES_LOCKED")
}

/// rc152: a collect at a cauldron holding none of our brews takes our brew from another cauldron within
/// reach. `OPENHL_COLLECT_NEARBY=0`: only the cauldron asked ("nothing brewing here").
pub fn collect_nearby() -> bool {
    shared::social::env_on("OPENHL_COLLECT_NEARBY")
}

/// Does this character know the recipe of `recipe_item` (carried, or learned in class)?
pub fn knows_recipe(recipe_item: &str, inv: &Inventory, taught: &HashSet<String>) -> bool {
    inv.qty(recipe_item) > 0 || (class_recipes_enabled() && taught.contains(recipe_item))
}

/// The `Recipe_*` items a student's learned curriculum keys (`Recipe:Maxima`, ...) stand for.
pub fn taught_recipes<'a>(cat: &CraftCatalog, learned: impl IntoIterator<Item = &'a String>) -> HashSet<String> {
    learned
        .into_iter()
        .filter_map(|k| k.strip_prefix("Recipe:"))
        .filter_map(|r| cat.potions.get(crate::school::lessons::potion_id(r)))
        .filter_map(|p| p.recipe_item.clone())
        .collect()
}

/// rc107 (`shops.recipe_year_gate`): the Year whose Potions class teaches the potion the recipe card `card`
/// unlocks (`shared::school::teaches`, the curriculum the practicals use); `None` when no class teaches it.
pub fn recipe_card_year(cat: &CraftCatalog, card: &str) -> Option<u8> {
    (1..=7u8).find(|&y| {
        shared::school::teaches(shared::school::Subject::Potions, y)
            .iter()
            .filter_map(|k| k.strip_prefix("Recipe:"))
            .filter_map(|r| cat.potions.get(crate::school::lessons::potion_id(r)))
            .any(|p| p.recipe_item.as_deref() == Some(card))
    })
}

/// Guidance pass: keeps [`Crafting::taught`] in step with what the student has learned in class.
pub fn track_taught(cat: Res<CraftCatalog>, mut q: Query<(&crate::school::Student, &mut Crafting), Changed<crate::school::Student>>) {
    for (st, mut c) in &mut q {
        if !st.loaded {
            continue;
        }
        let t = taught_recipes(&cat, &st.learned);
        if t != c.taught {
            c.taught = t;
            c.dirty = true;
        }
    }
}

/// On a player: their timed jobs and beasts (server-only; the owner gets [`CraftSync`]).
#[derive(Component, Default)]
pub struct Crafting {
    state: LoadState,
    pub jobs: HashMap<String, JobRow>,
    pub beasts: Vec<BeastRow>,
    /// Economy Stage C: the Room of Requirement plot (tier, rent paid until).
    pub plot: Option<(u8, i64)>,
    /// Economy Stage C: the generators conjured.
    pub generators: Vec<String>,
    /// Economy Stage C: the Vivarium book.
    pub viv: crate::store::VivRow,
    /// Economy Stage C: the character's Year (0 until the school record loads; `vivarium::track_year`).
    pub year: u8,
    /// Economy Stage C: a per-character counter for ids and rolls.
    pub(crate) rng: u64,
    /// Economy Stage F: craft skills and mastery (`crate::crafts`; they load with the rest).
    pub skills: crate::crafts::Skills,
    /// Guidance pass (fun-review backlog 5): the `Recipe_*` items whose recipe this character learned
    /// in class (from `school::Student::learned`'s `Recipe:X` keys, [`taught_recipes`]). Known like a
    /// carried card, and bound by nature: nothing to trade, lend or lose.
    pub taught: HashSet<String>,
    /// The perk of the character's house's finished project this term (`school::house::Projects::perk`), set at
    /// each request: its pots or brews run faster (`crafts::after_act`, `crafts::job_secs`).
    pub(crate) perk: Option<shared::crafts::ProjectPerk>,
    dirty: bool,
    next_thunder: f32,
    /// Focus Potion: the cooldowns seen last frame.
    focus_seen: [u32; SPELL_COUNT],
}

impl Crafting {
    fn ready(&self) -> bool {
        matches!(self.state, LoadState::Ready)
    }

    /// Economy Stage F: loaded (or nothing to load).
    pub(crate) fn is_ready(&self) -> bool {
        self.ready()
    }

    /// Economy Stage C: resend [`CraftSync`] (a change made outside `gathering`).
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// The character's Year (1 until the school record says otherwise).
    pub(crate) fn year(&self) -> u8 {
        self.year.max(1)
    }

    /// A roll in 0..1 for this character now (seed drops, generator loot, breeding colours).
    pub(crate) fn roll(&mut self, salt: u64, now: i64) -> f64 {
        self.rng = self.rng.wrapping_add(1);
        let mut x = (salt ^ (now as u64).rotate_left(17) ^ self.rng.wrapping_mul(0x9E37_79B9_7F4A_7C15)).wrapping_add(0x2545_F491_4F6C_DD1D);
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }

    /// rc99: the recipes this character can brew, with the time and bottles a brew started now would have
    /// (`crafts::job_secs` / `brew_yield`, the job's own rules).
    pub(crate) fn recipe_previews(&self, cat: &CraftCatalog, inv: &Inventory) -> Vec<RecipeInfo> {
        let mut v = cat.known_recipes(inv, &self.taught);
        for r in &mut v {
            let base = cat.potions.get(&r.potion).map_or(r.brew_s as i64, |p| p.brew_s);
            r.brew_s = crate::crafts::job_secs(&self.skills, self.perk, "brew", base) as u32;
            r.yield_qty = crate::crafts::brew_yield(&self.skills, &r.potion, r.yield_qty);
        }
        v
    }

    /// rc99: every seed's plant, with the time and harvest a pot planted now would have.
    pub(crate) fn plant_previews(&self, cat: &CraftCatalog) -> Vec<PlantInfo> {
        let mut v = cat.plant_infos();
        for p in &mut v {
            let base = cat.seeds.get(&p.seed).and_then(|id| cat.plants.get(id)).map_or(p.grow_s as i64, |pl| pl.growth_s);
            p.grow_s = crate::crafts::job_secs(&self.skills, self.perk, "grow", base) as u32;
            p.yield_qty = crate::crafts::plant_yield(&self.skills, p.yield_qty);
        }
        v
    }

    fn sync(&self, cat: &CraftCatalog, inv: &Inventory, now: i64, husbandry: &crate::plots::HusbandryRules) -> CraftSync {
        let mut jobs = vec![];
        let mut cooldowns = vec![];
        for j in self.jobs.values() {
            match j.kind.as_str() {
                // Fun pass 2: a pot's soil memory (`plots::soil_slot`) is the server's alone.
                "soil" => {}
                "node" => {
                    if j.ready_at > now
                        && let Some(id) = j.slot.strip_prefix("node:").and_then(|s| s.parse::<u64>().ok())
                    {
                        cooldowns.push((id, j.ready_at));
                    }
                }
                k => {
                    // `brew:<station>`, `pot:<station>:<size>`; Stage C: `plot:<pot>`, `gen:<id>`, `breed:<species>`.
                    let (station, slot) = match j.slot.split_once(':') {
                        Some(("plot", i)) => (ROR_PLOT_STATION, i.to_owned()),
                        Some(("gen" | "breed", rest)) => (0, rest.to_owned()),
                        Some((_, rest)) => (rest.split(':').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0), rest.split(':').nth(1).unwrap_or("").to_owned()),
                        None => (0, String::new()),
                    };
                    let kind = match k {
                        "brew" => JobKind::Brew,
                        // rc101: a Potions practical's class brew (`brew:<station>:class`, kind `class`).
                        _ if j.slot.starts_with("brew:") => JobKind::Brew,
                        "gen" => JobKind::Generate,
                        "breed" => JobKind::Breed,
                        _ => JobKind::Grow,
                    };
                    jobs.push(CraftJob { station, kind, item: j.item.clone(), qty: j.qty, started: j.started, ready_at: j.ready_at, left: j.left, fertilised: j.fertilised, slot });
                }
            }
        }
        jobs.sort_by_key(|j| (j.ready_at, j.station));
        cooldowns.sort();
        CraftSync {
            server_unix: now,
            jobs,
            recipes: self.recipe_previews(cat, inv),
            plants: self.plant_previews(cat),
            cooldowns,
            beasts: self.beasts.iter().map(crate::vivarium::owned).collect(),
            plot: crate::plots::plot_info(cat, self),
            generators: crate::plots::generator_infos(cat, self),
            vivarium: crate::vivarium::info(self, husbandry),
        }
    }
}

/// Wall-clock Unix seconds (jobs run while their owner is offline).
fn unix() -> i64 {
    crate::store::now()
}

/// `OPENHL_CRAFT_SPEED=<x>` (tests only; default 1 = HL's own times): brew / growth / regrowth /
/// by-product timers run `x` times faster.
pub(crate) fn timed(secs: i64) -> i64 {
    static SPEED: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    let k = *SPEED.get_or_init(|| std::env::var("OPENHL_CRAFT_SPEED").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0).unwrap_or(1.0));
    ((secs as f64 / k).ceil() as i64).max(1)
}

fn on_player_spawned(add: On<Add, ServerPlayer>, mut commands: Commands) {
    commands.entity(add.entity).insert((Crafting::default(), PotionEffects::default()));
}

/// Loads a persisted character's jobs and beasts once its inventory is restored.
fn load_crafting(store: Option<Res<Store>>, mut q: Query<(&mut Crafting, Option<&Persisted>, Has<Restore>)>) {
    for (mut c, p, restoring) in &mut q {
        match &c.state {
            LoadState::Ready => {}
            LoadState::New => {
                if restoring {
                    continue;
                }
                match (store.as_deref(), p) {
                    (Some(s), Some(p)) => {
                        let id = p.character_id;
                        let rx = s.call(move |r| r.load_crafting(id).map_err(|e| format!("{e:#}")));
                        c.state = LoadState::Loading(Mutex::new(rx));
                    }
                    _ => {
                        c.state = LoadState::Ready;
                        c.dirty = true;
                    }
                }
            }
            LoadState::Loading(rx) => {
                let got = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
                match got {
                    Ok(Ok(save)) => {
                        info!("gathering: loaded {} job(s), {} beast(s)", save.jobs.len(), save.beasts.len());
                        c.jobs = save.jobs.into_iter().map(|j| (j.slot.clone(), j)).collect();
                        c.beasts = save.beasts;
                        c.plot = save.plot;
                        c.generators = save.generators;
                        c.viv = save.vivarium;
                        c.skills = crate::crafts::Skills::from_rows(&save.skills);
                        c.state = LoadState::Ready;
                        c.dirty = true;
                    }
                    Ok(Err(e)) => {
                        error!("gathering: loading jobs failed: {e}");
                        c.state = LoadState::Ready;
                        c.dirty = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        c.state = LoadState::Ready;
                        c.dirty = true;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming nodes & stations
// ---------------------------------------------------------------------------

fn spawn_stations(mut commands: Commands, settings: Res<ServerSettings>, rooms: Res<CellRooms>, places: Res<Placements>) {
    for s in &places.stations {
        let cell = settings.world.as_ref().and_then(|w| w.cell_at(s.pos));
        commands.spawn((
            Name::new(format!("CraftStation {}", s.key)),
            CraftStation { id: s.id, kind: s.kind, pos: s.pos, yaw: s.yaw },
            rooms.player_rooms(cell),
            Replicate::to_clients(NetworkTarget::All),
        ));
    }
    info!(
        "gathering: {} brewing station(s), {} potting table(s), {} harvest node(s) in this world",
        places.stations.iter().filter(|s| s.kind == StationKind::Brewing).count(),
        places.stations.iter().filter(|s| s.kind == StationKind::Potting).count(),
        places.nodes.len()
    );
}

fn stream_nodes(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut places: ResMut<Placements>,
    stock: Res<NodeStock>,
    // Stage B: a dungeon's nodes replicate in that dungeon's room only.
    mut dungeon_rooms: Option<ResMut<crate::dungeons::DungeonRooms>>,
    mut alloc: Option<ResMut<RoomAllocator>>,
    players: Query<(&Position, &ServerPlayer, &PlayerWorld)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    // Who looks from where, per world (`None`: the Overland; dungeon keys in lower case).
    let mut eyes: HashMap<Option<String>, Vec<Vec3>> = HashMap::new();
    for (p, sp, w) in &players {
        if sp.placed {
            let key = match w {
                PlayerWorld::Overland => None,
                PlayerWorld::Dungeon(k) => Some(k.to_ascii_lowercase()),
            };
            eyes.entry(key).or_default().push(p.0);
        }
    }
    let mut want: HashSet<usize> = HashSet::new();
    for (w, es) in &eyes {
        for e in es {
            match w {
                None => want.extend(places.near(*e, NODE_WAKE_M.get())),
                Some(k) => want.extend(places.by_world.get(k).into_iter().flatten().copied().filter(|&i| places.nodes[i].pos.distance(*e) <= NODE_WAKE_M.get())),
            }
        }
    }
    // Cull what nobody in its world is near any more.
    let far = |i: usize| {
        let n = &places.nodes[i];
        eyes.get(&n.world.as_ref().map(|w| w.to_ascii_lowercase())).is_none_or(|es| es.iter().all(|e| e.distance(n.pos) > NODE_CULL_M.get()))
    };
    let gone: Vec<usize> = places.spawned.keys().copied().filter(|i| !want.contains(i) && far(*i)).collect();
    for i in gone {
        if let Some(e) = places.spawned.remove(&i) {
            commands.entity(e).try_despawn();
        }
    }
    let mut added = 0;
    for i in want {
        if places.spawned.contains_key(&i) {
            continue;
        }
        let n = &places.nodes[i];
        let node = HarvestNode { id: n.id, item: n.item.clone(), qty: n.qty, class: n.class.clone(), pos: n.pos, parts: n.parts.clone(), stock: stock.stock(n.id, n.max_stock()) };
        let mut ec = commands.spawn((Name::new(format!("HarvestNode {}", n.item)), node, Replicate::to_clients(NetworkTarget::All)));
        match &n.world {
            None => {
                ec.insert(rooms.player_rooms(settings.world.as_ref().and_then(|w| w.cell_at(n.pos))));
            }
            Some(key) => match (dungeon_rooms.as_deref_mut(), alloc.as_deref_mut()) {
                (Some(dr), Some(a)) => {
                    ec.insert(Rooms::single(dr.room(key, a)));
                }
                _ => {
                    ec.despawn();
                    continue;
                }
            },
        }
        let e = ec.id();
        places.spawned.insert(i, e);
        added += 1;
    }
    if added > 0 {
        debug!("gathering: {added} node(s) streamed in ({} live)", places.spawned.len());
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Gathering → beasts: start a Nab-Sack capture.
#[derive(Message, Clone, Debug)]
pub struct CaptureStart {
    pub player: Entity,
    pub player_id: u64,
    pub beast: u64,
}

/// Beasts → gathering: how a capture went.
#[derive(Message, Clone, Debug)]
pub enum CaptureOutcome {
    Started { player: Entity, species: String, secs: f32 },
    Refused { player: Entity, why: String },
    Cancelled { player: Entity, why: String },
    /// rc148: already in the collection (or rescued) when this is written ([`keep_captured`], in the
    /// pass that takes the beast from its den); `capture_outcomes` only answers the player.
    Captured { player: Entity, species: String, ok: bool, text: String, gained: Vec<ItemStack> },
}

#[derive(Debug)]
pub(crate) struct Done {
    pub(crate) action: &'static str,
    pub(crate) text: String,
    pub(crate) gained: Vec<ItemStack>,
    pub(crate) lost: Vec<ItemStack>,
    pub(crate) ops: Vec<CraftOp>,
    pub(crate) reason: &'static str,
}

impl Done {
    pub(crate) fn new(action: &'static str, text: String, gained: Vec<ItemStack>, lost: Vec<ItemStack>, ops: Vec<CraftOp>, reason: &'static str) -> Self {
        Done { action, text, gained, lost, ops, reason }
    }
}

fn stack(id: &str, qty: u32) -> ItemStack {
    ItemStack { id: id.to_owned(), qty }
}

fn in_reach(player: Vec3, at: Vec3, reach: f32) -> bool {
    let feet = player - Vec3::Y * FLOAT_HEIGHT;
    feet.with_y(0.0).distance(at.with_y(0.0)) <= reach + 0.5 && (feet.y - at.y).abs() <= 3.5
}

/// Economy Stage B: the switches, the climate and the shared stock, for [`act`].
pub(crate) struct NodeCtx<'a> {
    pub rules: NodeRules,
    pub climate: Climate,
    pub stock: &'a mut NodeStock,
    /// Economy Stage C's switches (`crate::plots::HusbandryRules`).
    pub husbandry: crate::plots::HusbandryRules,
}

/// [`NodeCtx`] as a system parameter.
#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct NodeParams<'w> {
    rules: Res<'w, NodeRules>,
    climate: Res<'w, Climate>,
    stock: ResMut<'w, NodeStock>,
    husbandry: Res<'w, crate::plots::HusbandryRules>,
}

impl NodeParams<'_> {
    fn ctx(&mut self) -> NodeCtx<'_> {
        NodeCtx { rules: *self.rules, climate: *self.climate, stock: &mut self.stock, husbandry: *self.husbandry }
    }
}

/// rc124: where a keeper may feed, brush and release their beasts: in the Room of Requirement, or in the
/// Overland when `outside` ([`crate::vivarium::care_outside_room`]); anywhere when the Room isn't required.
pub(crate) fn beast_care_here(world: &PlayerWorld, outside: bool, require_room: bool) -> Result<(), String> {
    let in_room = matches!(world, PlayerWorld::Dungeon(k) if crate::dungeons::is_room_of_requirement(k));
    if in_room || !require_room || (outside && crate::dungeons::in_overland(world)) {
        return Ok(());
    }
    Err(if outside {
        "not here".into()
    } else if shared::ror::enabled() {
        "that is done in the Room of Requirement".into()
    } else {
        "that is done in the Room of Requirement, which is closed on this server".into()
    })
}

/// rc127: conjuring, running or emptying the Material Refiner.
fn refiner_work(action: &GatherAction) -> bool {
    generator_work(action, crate::plots::REFINER)
}

/// Beast-loop pass: conjuring, running or emptying the Dung Composter.
fn composter_work(action: &GatherAction) -> bool {
    generator_work(action, crate::plots::COMPOSTER)
}

fn generator_work(action: &GatherAction, id: &str) -> bool {
    matches!(action, GatherAction::Conjure { generator } | GatherAction::RunGenerator { generator, .. } | GatherAction::CollectGenerator { generator } if generator == id)
}

/// Applies one action to the player's state (inventory + jobs, or a shared node's stock) or
/// refuses it, touching nothing.
pub(crate) fn act(
    action: &GatherAction,
    cat: &CraftCatalog,
    places: &Placements,
    world: &PlayerWorld,
    pos: Vec3,
    inv: &mut Inventory,
    c: &mut Crafting,
    nodes: &mut NodeCtx,
    lucky: bool,
    now: i64,
) -> Result<Done, String> {
    let hr = nodes.husbandry;
    // Economy Stage C: the Room of Requirement's plot, generators and Vivarium are worked inside the Room.
    let in_room = matches!(world, PlayerWorld::Dungeon(k) if crate::dungeons::is_room_of_requirement(k));
    let room_work = match action {
        GatherAction::Plant { station, .. } | GatherAction::HarvestPlant { station } | GatherAction::Fertilise { station } => *station == ROR_PLOT_STATION,
        GatherAction::PayRent { .. }
        | GatherAction::Conjure { .. }
        | GatherAction::RunGenerator { .. }
        | GatherAction::CollectGenerator { .. }
        | GatherAction::Feed { .. }
        | GatherAction::Brush { .. }
        | GatherAction::Breed { .. }
        | GatherAction::ExpandPen { .. } => true,
        _ => false,
    };
    if matches!(action, GatherAction::Feed { .. } | GatherAction::Brush { .. }) {
        // rc124: with the Room closed a keeper cares for their beasts in the Overland too.
        beast_care_here(world, crate::vivarium::care_outside_room(), crate::plots::REQUIRE_ROOM.get())?;
    } else if refiner_work(action) {
        // rc127: and their Material Refiner, when `plots.refiner_outside_room` says so.
        beast_care_here(world, crate::plots::refiner_outside_room(), crate::plots::REQUIRE_ROOM.get())?;
    } else if composter_work(action) {
        // Beast-loop pass: and their Dung Composter, by `plots.composter_outside_room`.
        beast_care_here(world, crate::plots::composter_outside_room(), crate::plots::REQUIRE_ROOM.get())?;
    } else if room_work {
        if !in_room && crate::plots::REQUIRE_ROOM.get() {
            // RC63: a closed Room (`ror.enabled` false) says so.
            return Err(if shared::ror::enabled() { "that is done in the Room of Requirement" } else { "that is done in the Room of Requirement, which is closed on this server" }.into());
        }
    } else if matches!(action, GatherAction::CollectByproducts) {
        // By-products: anywhere in the Overland (as before) or in the Vivarium.
        if !crate::dungeons::in_overland(world) && !in_room {
            return Err("not here".into());
        }
    } else if !matches!(action, GatherAction::Harvest { .. } | GatherAction::BuyLicence) && !crate::dungeons::in_overland(world) {
        // Stations, pots and beasts are in the Overland; harvest nodes also in dungeons (Stage B).
        return Err("not here".into());
    }
    match action {
        GatherAction::Harvest { node } => {
            let n = places.node_in(*node, world).ok_or("no such harvest spot")?;
            if !in_reach(pos, n.pos, REACH_M) {
                return Err("too far away".into());
            }
            // Economy Stage B: a shared node — one pick from everyone's stock.
            if n.shared(&nodes.rules) {
                if !nodes.stock.loaded {
                    return Err("the world is still waking up; try again in a moment".into());
                }
                let left = nodes.stock.take(n.id, n.growth(&nodes.rules, &nodes.climate), now).map_err(|wait| format!("picked clean; it grows back in {wait} s"))?;
                let qty = n.shared_yield(&nodes.rules, &nodes.climate) + u32::from(lucky);
                inv.add(&n.item, qty);
                let mut gained = vec![stack(&n.item, qty)];
                let seed = wild_seed(cat, n, c, inv, &hr, now, &mut gained);
                return Ok(Done { action: "harvest", text: format!("gathered {qty} x {} ({left} left here){seed}", n.item), gained, lost: vec![], ops: vec![], reason: "harvest" });
            }
            let slot = format!("node:{}", n.id);
            if let Some(j) = c.jobs.get(&slot).filter(|j| j.ready_at > now) {
                return Err(format!("already picked; it grows back in {} s", j.ready_at - now));
            }
            // The allowance ring (Stage B): yield 1, its own respawn; the escape: HL's numbers.
            let (base, respawn_s) = if nodes.rules.shared { (1, SHARED_REGROW_S.get().0.allowance_s.max(1.0).round() as i64) } else { (n.qty, n.respawn_s) };
            let qty = base + u32::from(lucky);
            inv.add(&n.item, qty);
            let mut gained = vec![stack(&n.item, qty)];
            let seed = wild_seed(cat, n, c, inv, &hr, now, &mut gained);
            // Drop this player's expired regrowth rows (memory and store) while we're here.
            c.jobs.retain(|_, j| j.kind != "node" || j.ready_at > now);
            let job = JobRow { slot: slot.clone(), kind: "node".into(), item: n.item.clone(), qty: 0, started: now, ready_at: now + timed(respawn_s), ..Default::default() };
            c.jobs.insert(slot, job.clone());
            Ok(Done {
                action: "harvest",
                text: format!("gathered {qty} x {}{seed}", n.item),
                gained,
                lost: vec![],
                ops: vec![CraftOp::DeleteExpired { kind: "node".into(), before: now }, CraftOp::PutJob(job)],
                reason: "harvest",
            })
        }
        GatherAction::Brew { station, potion } => {
            let s = places.station(*station).filter(|s| s.kind == StationKind::Brewing).ok_or("not a potion station")?;
            if !in_reach(pos, s.pos, REACH_M) {
                return Err("too far from the potion station".into());
            }
            // rc98 (progression §7.1, Potioneering 100): a second cauldron on the same station (`brew:<id>:2`).
            let slot = brew_slots(s.id, c).into_iter().find(|k| !c.jobs.contains_key(k)).ok_or_else(|| format!("this station is already brewing your {}", c.jobs.get(&format!("brew:{}", s.id)).map_or("potion", |j| j.item.as_str())))?;
            let p = cat.potions.get(potion).ok_or("unknown potion")?;
            if let Some(r) = &p.recipe_item
                && !knows_recipe(r, inv, &c.taught)
            {
                return Err(format!("you don't know this recipe ({r})"));
            }
            let missing: Vec<String> = p.ingredients.iter().filter(|(i, q)| inv.qty(i) < *q).map(|(i, q)| format!("{q} x {i}")).collect();
            if !missing.is_empty() {
                return Err(format!("missing ingredients: {}", missing.join(", ")));
            }
            for (i, q) in &p.ingredients {
                inv.take(i, *q);
            }
            let job = JobRow { slot: slot.clone(), kind: "brew".into(), item: p.id.clone(), qty: p.yield_qty, started: now, ready_at: now + timed(p.brew_s), ..Default::default() };
            c.jobs.insert(slot, job.clone());
            Ok(Done {
                action: "brew",
                text: format!("brewing {} ({} s)", p.id, p.brew_s),
                gained: vec![],
                lost: p.ingredients.iter().map(|(i, q)| stack(i, *q)).collect(),
                ops: vec![CraftOp::PutJob(job)],
                reason: "brew",
            })
        }
        GatherAction::Collect { station } => {
            let s = places.station(*station).filter(|s| s.kind == StationKind::Brewing).ok_or("not a potion station")?;
            if !in_reach(pos, s.pos, REACH_M) {
                return Err("too far from the potion station".into());
            }
            // rc98: either cauldron (`brew:<id>`, `brew:<id>:2`), the first ready one (a second brew outlives a skill drop).
            let mut mine: Vec<String> = [format!("brew:{}", s.id), format!("brew:{}:2", s.id)].into_iter().filter(|k| c.jobs.contains_key(k)).collect();
            // rc152: the classroom's cauldrons stand 1-2 m apart, so "the nearest" is often the one beside the
            // brew; nothing of ours here: our brews at the other cauldrons within reach.
            if mine.is_empty() && collect_nearby() {
                mine = places.stations.iter().filter(|o| o.kind == StationKind::Brewing && o.id != s.id && in_reach(pos, o.pos, REACH_M)).flat_map(|o| [format!("brew:{}", o.id), format!("brew:{}:2", o.id)]).filter(|k| c.jobs.contains_key(k)).collect();
            }
            let slot = mine.iter().find(|k| c.jobs[*k].ready_at <= now).or_else(|| mine.iter().min_by_key(|k| c.jobs[*k].ready_at)).cloned().ok_or("nothing brewing here")?;
            let j = &c.jobs[&slot];
            if j.ready_at > now {
                return Err(format!("{} is not ready yet ({} s left)", j.item, j.ready_at - now));
            }
            let (item, qty) = (j.item.clone(), j.qty.max(1));
            inv.add(&item, qty);
            c.jobs.remove(&slot);
            Ok(Done { action: "collect", text: format!("collected {qty} x {item}"), gained: vec![stack(&item, qty)], lost: vec![], ops: vec![CraftOp::DeleteJob(slot)], reason: "brew_collect" })
        }
        // Economy Stage C (`crate::plots`): a seed's harvests, the Room of Requirement plot, Fertiliser.
        GatherAction::Plant { station, seed } => {
            let pots = pots_for(places, c, *station, pos, &hr, now)?;
            crate::plots::plant(cat, c, inv, &pots, seed, &hr, now)
        }
        GatherAction::HarvestPlant { station } => {
            let pots = pots_for(places, c, *station, pos, &hr, now)?;
            crate::plots::harvest(cat, c, inv, &pots, lucky, &hr, Some(&nodes.climate), now)
        }
        GatherAction::Fertilise { station } => {
            let pots = pots_for(places, c, *station, pos, &hr, now)?;
            crate::plots::fertilise(c, inv, &pots, now)
        }
        GatherAction::PayRent { tier } => crate::plots::pay_rent(c, inv, *tier, &hr, now),
        GatherAction::Conjure { generator } => crate::plots::conjure(cat, c, inv, generator, &hr),
        GatherAction::RunGenerator { generator, input } => {
            let roll = c.roll(stable_id(generator), now);
            crate::plots::run_generator(cat, c, inv, generator, input, roll, &hr, now)
        }
        GatherAction::CollectGenerator { generator } => crate::plots::collect_generator(c, inv, generator, now),
        // Economy Stage C (`crate::vivarium`): needs gate production; pens, licence, breeding.
        GatherAction::CollectByproducts => crate::vivarium::collect(cat, c, inv, &hr, now),
        GatherAction::Feed { beast } => crate::vivarium::feed(cat, c, inv, *beast, &hr, now),
        GatherAction::Brush { beast } => crate::vivarium::brush(c, inv, *beast, &hr, now),
        GatherAction::Breed { species } => {
            let roll = c.roll(stable_id(species), now);
            crate::vivarium::breed(cat, c, species, roll, &hr, now)
        }
        GatherAction::BuyLicence => crate::vivarium::buy_licence(c, inv, &hr),
        GatherAction::ExpandPen { biome } => crate::vivarium::expand_pen(c, inv, biome, &hr),
        GatherAction::Capture { .. } | GatherAction::Sync | GatherAction::FenceSell { .. } => Err("internal".into()),
    }
}

/// Economy Stage C: the pots a planting works on — a greenhouse potting table in reach, or the
/// Room of Requirement plot (paid up).
fn pots_for(places: &Placements, c: &Crafting, station: u64, pos: Vec3, hr: &crate::plots::HusbandryRules, now: i64) -> Result<crate::plots::Pots, String> {
    if station == ROR_PLOT_STATION {
        return crate::plots::plot_pots(c, hr, now);
    }
    let s = places.station(station).filter(|s| s.kind == StationKind::Potting).ok_or("not a potting table")?;
    if !in_reach(pos, s.pos, REACH_M) {
        return Err("too far from the potting table".into());
    }
    // rc98 (progression §7.1, Herbology 75): a fourth pot, a large one.
    let mut pots = crate::plots::Pots::table(s.id);
    if c.skills.tier(shared::crafts::Craft::Herbology, 75) {
        pots.sizes.push(2);
    }
    Ok(pots)
}

/// rc98: a brewing station's cauldrons for this character: `brew:<id>`, and `brew:<id>:2` at Potioneering 100
/// (progression §7.1).
fn brew_slots(station: u64, c: &Crafting) -> Vec<String> {
    let mut v = vec![format!("brew:{station}")];
    if c.skills.tier(shared::crafts::Craft::Potioneering, 100) {
        v.push(format!("brew:{station}:2"));
    }
    v
}

/// Economy Stage C: a wild herb sometimes drops its seed (added to `gained`); the text to append.
fn wild_seed(cat: &CraftCatalog, n: &NodeDef, c: &mut Crafting, inv: &mut Inventory, hr: &crate::plots::HusbandryRules, now: i64, gained: &mut Vec<ItemStack>) -> String {
    if n.kind != NodeKind::Plant {
        return String::new();
    }
    let roll = c.roll(n.id, now);
    // rc98: +5 % per 25 Herbology (economy.md §3); a Herbology master's combat-plant seeds (§5.1).
    let (bonus, master) = (crate::crafts::seed_bonus(&c.skills), c.skills.master(shared::crafts::Craft::Herbology));
    match crate::plots::wild_seed(cat, &n.item, roll, hr, bonus, master) {
        Some(seed) => {
            inv.add(&seed, 1);
            let t = format!(" and a {seed}");
            gained.push(stack(&seed, 1));
            t
        }
        None => String::new(),
    }
}

/// A request's short name (the `GatherResult::action` of a refusal).
fn action_name(a: &GatherAction) -> &'static str {
    match a {
        GatherAction::Harvest { .. } => "harvest",
        GatherAction::Brew { .. } => "brew",
        GatherAction::Collect { .. } => "collect",
        GatherAction::Plant { .. } => "plant",
        GatherAction::HarvestPlant { .. } => "harvestplant",
        GatherAction::Capture { .. } => "capture",
        GatherAction::CollectByproducts => "byproducts",
        GatherAction::Sync => "sync",
        GatherAction::Fertilise { .. } => "fertilise",
        GatherAction::PayRent { .. } => "rent",
        GatherAction::Conjure { .. } => "conjure",
        GatherAction::RunGenerator { .. } => "generate",
        GatherAction::CollectGenerator { .. } => "generate_collect",
        GatherAction::Feed { .. } => "feed",
        GatherAction::Brush { .. } => "brush",
        GatherAction::Breed { .. } => "breed",
        GatherAction::BuyLicence => "licence",
        GatherAction::ExpandPen { .. } => "pens",
        GatherAction::FenceSell { .. } => "fence",
    }
}

/// Quests hook (docs/design/rp-loop.md): what a finished gathering action means to the quest engine.
fn quest_event(bus: Option<&crate::quests::feed::GameBus>, player: Entity, done: &Done) {
    use crate::quests::model::Ev;
    let item = done.gained.first().map(|s| s.id.clone()).unwrap_or_default();
    let ev = match done.action {
        "harvest" | "harvestplant" => Ev::Harvest { item },
        "brew" => Ev::Brew { item },
        // First-hour pass: the opening chain's "plant your seed" step (the seed is what left the bag).
        "plant" => Ev::Plant { item: done.lost.first().map(|s| s.id.clone()).unwrap_or_default() },
        _ => return,
    };
    crate::quests::emit(bus, player, ev);
}

/// Every player request: validate, change the state, persist (one transaction), answer.
fn handle_requests(
    cat: Res<CraftCatalog>,
    places: Res<Placements>,
    store: Option<Res<Store>>,
    timeline: Res<LocalTimeline>,
    mut links: Query<(&mut MessageReceiver<GatherRequest>, &ClientInfo, &mut MessageSender<GatherResult>, &mut MessageSender<CraftSync>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<(&Position, &PlayerId, &PlayerWorld, &mut Inventory, &mut Crafting, Option<&mut Persisted>, &PotionEffects, Option<&crate::school::Student>)>,
    mut captures: MessageWriter<CaptureStart>,
    mut fence: MessageWriter<crate::vivarium::FenceSale>,
    quest_bus: Option<Res<crate::quests::feed::GameBus>>,
    mut nodes: NodeParams,
    // Contraband pass: where the picker stands (castle grounds?) for a moonlit pick.
    (server, sps): (Option<Res<ServerSettings>>, Query<&ServerPlayer>),
    // rc100: a lesson's practical at the potting tables (`school::practical`).
    mut class_work: Option<ResMut<crate::school::practical::ClassWork>>,
    // The gatherer's pick-up clip for everyone else (`social::relay_gather`).
    mut clips: (Option<Res<crate::social::SocialSwitches>>, Query<(&mut shared::social::Social, &shared::Locomotion, &shared::Seated)>),
    // A finished house project's perk (pots grow, brews finish, sooner this term).
    projects: Option<Res<crate::school::house::Projects>>,
) {
    let tick = timeline.tick().0;
    for (mut rx, info, mut result, mut sync, mut inv_tx) in &mut links {
        let reqs: Vec<GatherRequest> = rx.receive().take(8).collect(); // M07: bounded per frame
        if reqs.is_empty() {
            continue;
        }
        let Some(player) = info.player else { continue };
        let Ok((pos, pid, world, mut inv, mut c, mut persisted, fx, student)) = players.get_mut(player) else { continue };
        let house = student.map(|s| s.house);
        let sheet = student.map(|s| s.sheet);
        let perk = house.zip(projects.as_deref()).and_then(|(h, p)| p.perk(h, unix()));
        if c.perk != perk {
            c.perk = perk;
        }
        for GatherRequest(action) in reqs {
            let now = unix();
            let refuse = |result: &mut MessageSender<GatherResult>, action: &str, why: String| {
                info!("gathering: {} refused for {:#x}: {why}", action, pid.0);
                result.send::<ReliableChannel>(GatherResult { ok: false, action: action.into(), text: why, ..default() });
            };
            match &action {
                GatherAction::Sync => {
                    sync.send::<ReliableChannel>(c.sync(&cat, &inv, now, &nodes.husbandry));
                    continue;
                }
                GatherAction::Capture { beast } => {
                    captures.write(CaptureStart { player, player_id: pid.0, beast: *beast });
                    continue;
                }
                // Economy Stage C: the fence needs the shop prices and the school record (`crate::vivarium`).
                GatherAction::FenceSell { item, qty } => {
                    fence.write(crate::vivarium::FenceSale { player, item: item.clone(), qty: *qty });
                    continue;
                }
                _ => {}
            }
            let name = action_name(&action);
            if !c.ready() || persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
                refuse(&mut result, name, "your character is still loading".into());
                continue;
            }
            // rc100: the class seed and the class pot of a Herbology practical, rc101 the class brew of a Potions one (no item, gold, skill or store row).
            if let Some(work) = class_work.as_deref_mut()
                && crate::dungeons::in_overland(world)
            {
                let near = match &action {
                    GatherAction::Plant { station, .. } | GatherAction::HarvestPlant { station } => places.station(*station).filter(|s| s.kind == StationKind::Potting).map(|s| in_reach(pos.0, s.pos, REACH_M)),
                    // rc101: the class potion of a Potions practical.
                    GatherAction::Brew { station, .. } | GatherAction::Collect { station } => places.station(*station).filter(|s| s.kind == StationKind::Brewing).map(|s| in_reach(pos.0, s.pos, REACH_M)),
                    _ => None,
                };
                if let Some(r) = crate::school::practical::intercept(work, player, &action, near, &mut c, &inv, now) {
                    match r {
                        Ok(done) => {
                            info!("gathering: {:#x} {} (class): {}", pid.0, done.action, done.text);
                            result.send::<ReliableChannel>(GatherResult { ok: true, action: done.action.into(), text: done.text, gained: vec![], lost: vec![] });
                        }
                        Err(why) => refuse(&mut result, name, why),
                    }
                    continue;
                }
            }
            // Economy Stage F: master-only actions (`crate::crafts`).
            if let Err(why) = crate::crafts::before_act(&action, &c) {
                refuse(&mut result, name, why);
                continue;
            }
            match act(&action, &cat, &places, world, pos.0, &mut inv, &mut c, &mut nodes.ctx(), fx.felix_until > tick, now) {
                Ok(mut done) => {
                    // Economy Stage F: mastery unlocks, the house bonus and the skill point.
                    crate::crafts::after_act(&mut done, &mut inv, &mut c, house, sheet, now);
                    // Contraband pass (fun review #12): a castle-grounds pick out after curfew yields more
                    // and is contraband until home (`crate::contraband`).
                    if let GatherAction::Harvest { node } = &action
                        && let Some(n) = places.node(*node)
                    {
                        let ring = n.world.is_none() && n.zone == Zone::Ring;
                        let cell = sps.get(player).ok().and_then(|s| s.cell);
                        let in_grounds = server.as_deref().is_none_or(|s| crate::school::curfew::in_school(s, cell));
                        crate::contraband::moonlit_pick(&mut done, &mut inv, &n.item, ring, in_grounds, student, player);
                        if let Ok((mut social, loco, seated)) = clips.1.get_mut(player) {
                            crate::social::relay_gather(clips.0.as_deref(), &mut social, loco, seated.0);
                        }
                    }
                    // Quests hook (docs/design/rp-loop.md): harvests and brews are quest events.
                    quest_event(quest_bus.as_deref(), player, &done);
                    if let (Some(s), Some(p)) = (store.as_deref(), persisted.as_mut()) {
                        crate::persist::commit_craft(s, p, &inv, done.reason, done.ops, |_| {});
                    }
                    info!("gathering: {:#x} {}: {}", pid.0, done.action, done.text);
                    result.send::<ReliableChannel>(GatherResult { ok: true, action: done.action.into(), text: done.text, gained: done.gained, lost: done.lost });
                    inv_tx.send::<ReliableChannel>(inv.sync());
                    c.dirty = true;
                }
                Err(why) => refuse(&mut result, name, why),
            }
        }
    }
}

/// HL breaks Moonstone deposits with any damaging spell: a world hit next to one is a harvest
/// for the caster (same per-player rules as `E`).
fn spell_harvest(
    mut hits: MessageReader<crate::combat::WorldSpellHit>,
    cat: Res<CraftCatalog>,
    places: Res<Placements>,
    store: Option<Res<Store>>,
    timeline: Res<LocalTimeline>,
    mut players: Query<(&ServerPlayer, &PlayerId, &PlayerWorld, &mut Inventory, &mut Crafting, Option<&mut Persisted>, &PotionEffects)>,
    mut links: Query<(&mut MessageSender<GatherResult>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut nodes: NodeParams,
) {
    let tick = timeline.tick().0;
    for hit in hits.read() {
        let Some((sp, pid, world, mut inv, mut c, mut persisted, fx)) = players.iter_mut().find(|q| q.1.0 == hit.caster) else { continue };
        // The caster's world: a hit's position is in that world's frame.
        let Some(i) = places.near_in(world, hit.pos, 2.5).find(|&i| places.nodes[i].breakable) else { continue };
        if !c.ready() || persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
            continue;
        }
        let n = &places.nodes[i];
        // Spells reach further than an arm: the reach test is the node's own.
        let at = n.pos + Vec3::Y * FLOAT_HEIGHT;
        if let Ok(done) = act(&GatherAction::Harvest { node: n.id }, &cat, &places, world, at, &mut inv, &mut c, &mut nodes.ctx(), fx.felix_until > tick, unix()) {
            if let (Some(s), Some(p)) = (store.as_deref(), persisted.as_mut()) {
                crate::persist::commit_craft(s, p, &inv, done.reason, done.ops, |_| {});
            }
            info!("gathering: {:#x} broke a moonstone deposit with {:?}: {}", pid.0, hit.spell, done.text);
            if let Ok((mut r, mut s)) = links.get_mut(sp.link) {
                r.send::<ReliableChannel>(GatherResult { ok: true, action: done.action.into(), text: done.text, gained: done.gained, lost: done.lost });
                s.send::<ReliableChannel>(inv.sync());
            }
            c.dirty = true;
        }
    }
}

/// A captured beast joins `c` (one transaction): (kept or rescued, the player's line, items gained).
/// rc148: called by `beasts::captures` in the same pass that takes the beast from its den, so a
/// player leaving between the two can't lose it (it used to be granted here a system later).
pub(crate) fn keep_captured(
    cat: &CraftCatalog,
    store: Option<&Store>,
    rules: &crate::plots::HusbandryRules,
    (inv, c, persisted): (&mut Inventory, &mut Crafting, Option<&mut Persisted>),
    seq: &mut u32,
    species: &str,
    variant: u8,
) -> (bool, String, Vec<ItemStack>) {
    let mut gained = vec![];
    // Economy Stage C: pens and the licence (`OPENHL_VIVARIUM_NEEDS=0`: `gathering.max_beasts`).
    match crate::vivarium::can_keep(c, species, rules) {
        // rc76 (launch audit A4): with the Room closed nobody can expand a pen, so a full pen lets
        // the beast go free; the rescue still counts for tasks and challenges (the quest feed reads
        // this outcome), and the line says so (`OPENHL_HIDE_CLOSED_ROOM=0`: rc75's line).
        Err(_) if !shared::ror::enabled() && shared::social::env_on("OPENHL_HIDE_CLOSED_ROOM") => (true, format!("you rescued the {species} and set it free (your pens are full); the rescue counts"), gained),
        Err(why) => (false, format!("{why}; the {species} got away"), gained),
        Ok(()) => {
            let now = unix();
            // Ids are minted here (no store round trip): Unix time + a per-process counter.
            *seq = seq.wrapping_add(1);
            // Shared store phase 3: a shared store's realms mint apart (`store::mint_id`).
            let id = if crate::store::realm::slot() == 0 { (now << 16) | (*seq as i64 & 0xFFFF) } else { crate::store::mint_id(*seq) };
            let production = timed(cat.creatures.get(species).map_or(1500, |r| r.production_s));
            let mut row = BeastRow { id, species: species.to_owned(), variant, captured_at: now, byproduct_at: now + production, ..Default::default() };
            let mut ops = vec![CraftOp::AddBeast { id, species: species.to_owned(), variant, captured_at: now, byproduct_at: now + production }];
            if rules.needs {
                // It arrives fed and brushed for its first cycle; HL hands the petting brush over
                // with your first beast.
                crate::vivarium::arrive(&mut row);
                ops.push(CraftOp::BeastNeeds { id, byproduct_at: row.byproduct_at, fed_until: row.fed_until, brushed_until: row.brushed_until });
                if inv.qty(crate::vivarium::BRUSH) == 0 {
                    inv.add(crate::vivarium::BRUSH, 1);
                    gained.push(stack(crate::vivarium::BRUSH, 1));
                }
            }
            c.beasts.push(row);
            c.dirty = true;
            if let (Some(s), Some(p)) = (store, persisted) {
                crate::persist::commit_craft(s, p, inv, "capture", ops, |_| {});
            }
            (true, format!("captured a {species}"), gained)
        }
    }
}

/// Beasts' capture outcomes → the player's answer (a captured beast is already in the collection).
pub(crate) fn capture_outcomes(
    mut outcomes: MessageReader<CaptureOutcome>,
    players: Query<(&ServerPlayer, &Inventory)>,
    mut links: Query<(&mut MessageSender<GatherResult>, &mut MessageSender<InventorySync>), With<ClientOf>>,
) {
    for o in outcomes.read() {
        let (player, ok, text, gained) = match o {
            CaptureOutcome::Started { player, species, secs } => (*player, true, format!("capturing a {species} ({secs:.0} s, stay close)"), vec![]),
            CaptureOutcome::Refused { player, why } | CaptureOutcome::Cancelled { player, why } => (*player, false, why.clone(), vec![]),
            CaptureOutcome::Captured { player, ok, text, gained, .. } => (*player, *ok, text.clone(), gained.clone()),
        };
        let action = "capture";
        info!("gathering: capture: {text}");
        if let Ok((sp, inv)) = players.get(player)
            && let Ok((mut tx, mut inv_tx)) = links.get_mut(sp.link)
        {
            if !gained.is_empty() {
                inv_tx.send::<ReliableChannel>(inv.sync());
            }
            tx.send::<ReliableChannel>(GatherResult { ok, action: action.into(), text, gained, ..default() });
        }
    }
}

/// Sends [`CraftSync`] to owners whose jobs / recipes / beasts changed.
fn send_syncs(cat: Res<CraftCatalog>, rules: Res<crate::plots::HusbandryRules>, mut players: Query<(&ServerPlayer, &Inventory, &mut Crafting), Or<(Changed<Crafting>, Changed<Inventory>)>>, mut links: Query<&mut MessageSender<CraftSync>, With<ClientOf>>, mut known: Local<HashMap<Entity, usize>>) {
    for (sp, inv, mut c) in &mut players {
        if !c.ready() {
            continue;
        }
        // A new recipe item (bought / looted) changes what can be brewed.
        let n = cat.known_recipes(inv, &c.taught).len();
        let recipes_changed = known.insert(sp.link, n) != Some(n);
        if !c.dirty && !recipes_changed {
            continue;
        }
        c.dirty = false;
        if let Ok(mut tx) = links.get_mut(sp.link) {
            tx.send::<ReliableChannel>(c.sync(&cat, inv, unix(), &rules));
        }
    }
}

// ---------------------------------------------------------------------------
// Economy Stage B: shared stock, climate, persistence
// ---------------------------------------------------------------------------

/// The saved node stock on its way from the store.
#[derive(Resource)]
struct NodeLoad(Mutex<mpsc::Receiver<Result<Vec<(u64, u8, i64)>, String>>>);

/// Starts reading `node_state` (no store: nothing to read, shared picks open at once).
fn start_node_load(mut commands: Commands, store: Option<Res<Store>>, mut stock: ResMut<NodeStock>) {
    match store.as_deref() {
        Some(s) => commands.insert_resource(NodeLoad(Mutex::new(s.call(|r| r.load_node_state().map_err(|e| format!("{e:#}")))))),
        None => stock.loaded = true,
    }
}

fn poll_node_load(mut commands: Commands, load: Option<Res<NodeLoad>>, mut stock: ResMut<NodeStock>) {
    let Some(load) = load else { return };
    let got = load.0.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
    match got {
        Ok(Ok(rows)) => {
            info!("gathering: {} shared node(s) still regrowing from the last run", rows.len());
            stock.load(rows);
        }
        Ok(Err(e)) => {
            error!("gathering: reading the shared node stock failed ({e}); every node starts full");
            stock.loaded = true;
        }
        Err(mpsc::TryRecvError::Empty) => return,
        Err(mpsc::TryRecvError::Disconnected) => stock.loaded = true,
    }
    commands.remove_resource::<NodeLoad>();
}

/// The season, rain and full moon the node table reads (once a second).
fn tick_climate(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    season: Option<Res<crate::seasons::ServerSeason>>,
    weather: Option<Res<crate::weather::WeatherDirector>>,
    clock: Option<Res<crate::clock::GameClock>>,
    mut climate: ResMut<Climate>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let night = clock.as_deref().is_some_and(|c| !(6.0 * 60.0..20.0 * 60.0).contains(&c.minutes));
    let c = Climate { season: season.as_deref().map_or(climate.season, |s| s.season), wet: weather.as_deref().is_some_and(|w| w.wet()), full_moon: night && stock::full_moon(unix()) };
    if *climate != c {
        info!("gathering: nodes now grow by {} (rain {}, full moon {})", shared::worldcol::season_name(c.season), c.wet, c.full_moon);
        *climate = c;
    }
}

/// Shared nodes grow back (once a second).
fn regrow_nodes(time: Res<Time<Real>>, mut next: Local<f32>, places: Res<Placements>, mut nodes: NodeParams) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let ctx = nodes.ctx();
    let (rules, climate) = (ctx.rules, ctx.climate);
    ctx.stock.regrow(unix(), |id| places.node(id).map(|n| n.growth(&rules, &climate)));
}

/// A shared node's new stock → its replicated [`HarvestNode`] (clients hide it at 0).
fn sync_node_stock(places: Res<Placements>, mut stock: ResMut<NodeStock>, mut q: Query<&mut HarvestNode>) {
    for id in stock.take_changed() {
        let Some(&i) = places.by_id.get(&id) else { continue };
        let Some(e) = places.spawned.get(&i) else { continue };
        let s = stock.stock(id, places.nodes[i].max_stock());
        if let Ok(mut h) = q.get_mut(*e)
            && h.stock != s
        {
            h.stock = s;
        }
    }
}

/// Writes the changed shared nodes to the store (`node_state`), every `gathering.node_save_s`.
fn save_nodes(time: Res<Time<Real>>, mut next: Local<f32>, store: Option<Res<Store>>, mut stock: ResMut<NodeStock>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + NODE_SAVE_S.get().max(1.0);
    let rows = stock.take_dirty();
    if let (false, Some(s)) = (rows.is_empty(), store.as_deref()) {
        s.save("node state", move |r| r.save_node_state(&rows));
    }
}

// ---------------------------------------------------------------------------
// Potion effects
// ---------------------------------------------------------------------------

/// A thrown plant's brain (server only).
#[derive(Component)]
struct TurretBrain {
    owner: u64,
    period: f32,
    damage: f32,
    stun: f32,
    radius: f32,
    next: f32,
    until: f32,
    spell: Spell,
}

/// `PotionUsed` → the timed effects and the replicated drink cue.
fn apply_potions(
    mut commands: Commands,
    mut used: MessageReader<PotionUsed>,
    time: Res<Time>,
    timeline: Res<LocalTimeline>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut players: Query<(&PlayerId, &Rotation, &mut PotionEffects, &mut Crafting)>,
) {
    let tick = timeline.tick().0;
    for u in used.read() {
        let Ok((pid, rot, mut fx, mut c)) = players.get_mut(u.player) else { continue };
        fx.use_seq = fx.use_seq.wrapping_add(1);
        fx.last_item = u.item.clone();
        match u.effect {
            ConsumeEffect::Focus { secs } => {
                fx.focus_until = tick + ticks(secs);
                info!("potion: {:#x} drank {} — spell cooldowns shortened for {secs:.0} s", pid.0, u.item);
            }
            ConsumeEffect::Thunderbrew { secs } => {
                fx.thunder_until = tick + ticks(secs);
                c.next_thunder = time.elapsed_secs() + 0.5;
                info!("potion: {:#x} drank {} — a storm surrounds them for {secs:.0} s", pid.0, u.item);
            }
            ConsumeEffect::Felix { secs } => {
                fx.felix_until = tick + ticks(secs);
                info!("potion: {:#x} drank {} — lucky for {:.0} min", pid.0, u.item, secs / 60.0);
            }
            ConsumeEffect::PlantTurret { secs, radius, period, damage, stun } => {
                // Thrown ~2.5 m ahead of the thrower (HL lobs it at the aim point).
                let fwd = rot.0 * Vec3::NEG_Z;
                let at = u.at - Vec3::Y * FLOAT_HEIGHT + fwd.with_y(0.0).normalize_or_zero() * 2.5;
                let cell = settings.world.as_ref().and_then(|w| w.cell_at(at));
                let spell = if u.item.contains("Tentacula") { Spell::Diffindo } else { Spell::BasicCast };
                commands.spawn((
                    Name::new(format!("PlantTurret {}", u.item)),
                    PlantTurret { item: u.item.clone(), owner: pid.0, pos: at, until_tick: tick + ticks(secs), radius },
                    TurretBrain { owner: pid.0, period, damage, stun, radius, next: time.elapsed_secs() + 0.5, until: time.elapsed_secs() + secs, spell },
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                ));
                info!("potion: {:#x} threw {} at ({:.1}, {:.1}, {:.1}) for {secs:.0} s", pid.0, u.item, at.x, at.y, at.z);
            }
            ConsumeEffect::Heal(a) => info!("potion: {:#x} drank {} (+{a:.0} health)", pid.0, u.item),
            ConsumeEffect::BuffDefence { secs } => info!("potion: {:#x} drank {} (defence up {secs:.0} s)", pid.0, u.item),
            ConsumeEffect::BuffOffence { secs } => info!("potion: {:#x} drank {} (spell damage up {secs:.0} s)", pid.0, u.item),
            ConsumeEffect::Stealth { secs } => info!("potion: {:#x} drank {} (invisible {secs:.0} s: enemies lose sight)", pid.0, u.item),
            ConsumeEffect::ThrowStun { .. } => info!("potion: {:#x} used {}", pid.0, u.item),
            // Unreachable: `server::inventory::handle_use` refuses `UseItem("FlooPowder")` before
            // this `PotionUsed` message is ever written (docs/design/floo-map.md "Economy").
            ConsumeEffect::FlooPowder => {}
        }
    }
}

/// One strike on the nearest hostile creature within `radius` of `at` (Thunderbrew, plants),
/// proposed through the hit gate (gameplay v7: `combat::WorldHits::push_strike`, cause `Spell`;
/// applied by `combat::apply_hits` with the pre-v7 numbers: damage, stun, credit, a `Hit` FX).
/// The creature's (name, hp left if the hit lands ungated).
#[allow(clippy::too_many_arguments)]
fn strike(at: Vec3, radius: f32, owner: u64, damage: f32, stun: f32, spell: Spell, tick: u32, creatures: &Creatures, rivals: &RivalQuery, hits: &mut crate::combat::WorldHits) -> Option<(String, f32)> {
    let (e, c, tid, tpos, vit, _) = creatures
        .iter()
        .filter(|(_, c, _, p, v, s)| c.hostile && v.hp > 0.0 && !s.knocked_out(tick) && p.0.distance(at) <= radius)
        .min_by(|a, b| a.3.0.distance(at).total_cmp(&b.3.0.distance(at)))?;
    let attacker = rivals.iter().find(|r| r.1.0 == owner).map(|r| crate::combat::HitParty { entity: r.0, id: owner, is_player: true, pos: r.2.0 });
    let victim = crate::combat::HitParty { entity: e, id: tid.0, is_player: false, pos: tpos.0 };
    hits.push_strike(victim, attacker, owner, damage, stun, spell, at, format!("a {} strike", spell.def().name));
    Some((c.def.clone(), (vit.hp - damage).max(0.0)))
}

/// Hostile creatures a strike may hit.
type Creatures<'w, 's> = Query<'w, 's, (Entity, &'static Creature, &'static PlayerId, &'static Position, &'static Vitals, &'static CombatState), Without<ServerPlayer>>;

/// Players as plant / Thunderbrew targets: (entity, id, feet-or-body position, world, hp, state).
type RivalQuery<'w, 's> = Query<'w, 's, (Entity, &'static PlayerId, &'static Position, &'static PlayerWorld, &'static Vitals, &'static CombatState), With<ServerPlayer>>;

/// PvP is unrestricted (docs/design/combat-feel.md): a thrown plant or a Thunderbrew storm also
/// bites the nearest *other* player within `radius` of `at` in its owner's world, alive and not
/// dodging. Returns the owner's entity (the strike's attacker), the target and its distance.
fn nearest_rival(at: Vec3, radius: f32, owner: u64, tick: u32, rivals: &RivalQuery) -> Option<(Entity, Entity, f32)> {
    let (oe, _, _, ow, _, _) = rivals.iter().find(|r| r.1.0 == owner)?;
    // Polish pass: the owner's study-group mates are no target (the hit gate would cancel the
    // strike anyway, wasting it); `OPENHL_PLANTS_SPARE_MATES=0` aims at them as before.
    let mates = if crate::groups::plants_spare_mates() { crate::groups::mates_of_id(owner) } else { vec![] };
    rivals
        .iter()
        .filter(|(_, id, p, w, v, s)| id.0 != owner && !mates.contains(&id.0) && *w == ow && v.hp > 0.0 && !s.knocked_out(tick) && p.0.distance(at) <= radius)
        .map(|(e, _, p, ..)| (oe, e, p.0.distance(at)))
        .min_by(|a, b| a.2.total_cmp(&b.2))
}

/// One strike from `at`: the nearer of the nearest hostile creature ([`strike`]) and the nearest
/// rival player ([`nearest_rival`], resolved by `combat::apply_melee`: dodge, Protego facing the
/// plant, damage, a small shove when the plant stuns, KO). The creature hit's (name, hp), or the
/// player hit's queued.
#[allow(clippy::too_many_arguments)]
fn strike_any(
    at: Vec3,
    radius: f32,
    owner: u64,
    damage: f32,
    stun: f32,
    spell: Spell,
    tick: u32,
    creatures: &Creatures,
    rivals: &RivalQuery,
    melee: &mut crate::combat::MeleeHits,
    hits: &mut crate::combat::WorldHits,
) -> Option<(String, f32)> {
    let rival = nearest_rival(at, radius, owner, tick, rivals);
    let reach = rival.map_or(radius, |r| r.2 - 1e-3);
    if let Some(hit) = strike(at, reach, owner, damage, stun, spell, tick, creatures, rivals, hits) {
        return Some(hit);
    }
    let (attacker, target, _) = rival?;
    melee.0.push(crate::combat::MeleeHit { attacker, target, damage, unblockable: false, shove: if stun > 0.0 { 2.5 } else { 0.0 }, origin: Some(at) });
    None
}

/// Thunderbrew storms and thrown plants at work; Focus shortening fresh cooldowns.
fn potion_ticks(
    mut commands: Commands,
    time: Res<Time>,
    timeline: Res<LocalTimeline>,
    mut players: Query<(&PlayerId, &Position, &PotionEffects, &mut Crafting, &mut Cooldowns), With<ServerPlayer>>,
    mut turrets: Query<(Entity, &mut TurretBrain, &PlantTurret)>,
    creatures: Creatures,
    rivals: RivalQuery,
    mut melee: ResMut<crate::combat::MeleeHits>,
    mut hits: ResMut<crate::combat::WorldHits>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    for (pid, pos, fx, mut c, mut cd) in &mut players {
        if fx.thunder_until > tick && now >= c.next_thunder {
            c.next_thunder = now + THUNDER_PERIOD.get();
            if let Some((who, hp)) = strike_any(pos.0, THUNDER_RADIUS.get(), pid.0, THUNDER_DAMAGE.get(), THUNDER_STUN.get(), Spell::Stupefy, tick, &creatures, &rivals, &mut melee, &mut hits) {
                info!("potion: Thunderbrew strikes {who} for {:.0} ({hp:.0} hp left)", THUNDER_DAMAGE.get());
            }
        }
        // Focus: any cooldown started since last frame runs at FOCUS_COOLDOWN_SCALE.
        let focus = fx.focus_until > tick;
        let mut changed = false;
        let mut next_seen = c.focus_seen;
        for (i, ready) in cd.spell_ready.iter().copied().enumerate() {
            if focus && ready > c.focus_seen[i] && ready > tick {
                let scaled = tick + ((ready - tick) as f32 * FOCUS_COOLDOWN_SCALE.get()) as u32;
                next_seen[i] = scaled;
                changed = true;
            } else {
                next_seen[i] = ready;
            }
        }
        if changed {
            for (i, v) in next_seen.iter().enumerate() {
                cd.spell_ready[i] = *v;
            }
        }
        if c.focus_seen != next_seen {
            c.focus_seen = next_seen;
        }
    }
    for (e, mut t, plant) in &mut turrets {
        if now >= t.until {
            commands.entity(e).try_despawn();
            continue;
        }
        if now < t.next {
            continue;
        }
        t.next = now + t.period;
        if let Some((who, hp)) = strike_any(plant.pos, t.radius, t.owner, t.damage, t.stun, t.spell, tick, &creatures, &rivals, &mut melee, &mut hits) {
            info!("potion: {} attacks {who} for {:.0} ({hp:.0} hp left)", plant.item, t.damage);
        }
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct GatheringConfig {
    pub db: PathBuf,
    pub points: Vec<hlassets::export::gathering::Point>,
    pub forage_respawn: f32,
    /// Economy Stage B: HL's region outlines (`hlassets::export::regions`; empty: every Overland
    /// node stays per player).
    pub regions: Vec<hlassets::export::regions::RegionShape>,
}

/// HL's region names (`WorldRegions.Name`).
pub(crate) fn world_regions(c: &Connection) -> Vec<String> {
    c.prepare("SELECT Name FROM WorldRegions").and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect()).unwrap_or_default()
}

/// HL's dungeon world keys (`DungeonEntrances.DungeonName`).
fn dungeon_keys(c: &Connection) -> Vec<String> {
    let mut v: Vec<String> = c.prepare("SELECT DISTINCT DungeonName FROM DungeonEntrances").and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect()).unwrap_or_default();
    v.retain(|k| !k.ends_with("_EXIT"));
    v
}

pub struct GatheringPlugin(pub GatheringConfig);

impl Plugin for GatheringPlugin {
    fn build(&self, app: &mut App) {
        let (cat, keys, known) = match Connection::open_with_flags(&self.0.db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string()).and_then(|c| Ok((CraftCatalog::load(&c)?, dungeon_keys(&c), world_regions(&c)))) {
            Ok(c) => c,
            Err(e) => {
                warn!("gathering: disabled ({e})");
                return;
            }
        };
        let origin = app.world().resource::<ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        let rules = app.world().get_resource::<NodeRules>().copied().unwrap_or_else(NodeRules::env);
        // Economy Stage C's switches (`crate::plots`, `crate::vivarium`).
        let husbandry = app.world().get_resource::<crate::plots::HusbandryRules>().copied().unwrap_or_else(crate::plots::HusbandryRules::env);
        let regions = RegionIndex::new(self.0.regions.clone(), origin, &known);
        if regions.shapes.is_empty() && rules.shared {
            warn!("gathering: no HL region outlines; every Overland node keeps per-player respawn (the allowance ring's rules)");
        }
        let places = build_placements(&self.0.points, origin, &cat, self.0.forage_respawn, &Zoning { regions: &regions, dungeon_keys: &keys, rules });
        let mut zones: HashMap<(Zone, bool), usize> = HashMap::new();
        for n in &places.nodes {
            *zones.entry((n.zone, n.world.is_some())).or_default() += 1;
        }
        info!(
            "gathering: economy Stage B {} — {} region outline(s); nodes: ring {}, wilds {}, contested {} (+{} in {} dungeon world(s)); {} raw materials, {} rich tiles",
            if rules.shared { "on" } else { "off (OPENHL_SHARED_NODES=0)" },
            regions.shapes.len(),
            zones.get(&(Zone::Ring, false)).copied().unwrap_or(0),
            zones.get(&(Zone::Wilds, false)).copied().unwrap_or(0),
            zones.get(&(Zone::Contested, false)).copied().unwrap_or(0),
            zones.get(&(Zone::Contested, true)).copied().unwrap_or(0),
            places.by_world.len(),
            cat.raw_materials.len(),
            cat.tile_top.len()
        );
        let mut by: HashMap<&str, usize> = HashMap::new();
        for n in &places.nodes {
            *by.entry(n.item.as_str()).or_default() += 1;
        }
        let mut by: Vec<_> = by.into_iter().collect();
        by.sort();
        info!(
            "gathering: {} potion recipes, {} plants ({} seeds), {} creatures; harvest nodes by item: {:?}",
            cat.potions.len(),
            cat.plants.len(),
            cat.seeds.len(),
            cat.creatures.len(),
            by
        );
        app.insert_resource(cat)
            .insert_resource(places)
            .insert_resource(rules)
            .insert_resource(husbandry)
            .insert_resource(regions)
            .init_resource::<Climate>()
            .init_resource::<NodeStock>()
            // Plants and Thunderbrew bite rival players through combat's melee path.
            .init_resource::<crate::combat::MeleeHits>()
            .add_message::<CaptureStart>()
            .add_message::<CaptureOutcome>()
            .add_message::<crate::vivarium::FenceSale>()
            .add_message::<PotionUsed>()
            .add_observer(on_player_spawned)
            .add_systems(Startup, (spawn_stations, start_node_load))
            .add_systems(
                Update,
                (
                    poll_node_load,
                    tick_climate,
                    load_crafting,
                    stream_nodes,
                    handle_requests,
                    spell_harvest,
                    regrow_nodes,
                    sync_node_stock,
                    save_nodes,
                    regions::tag_players,
                    capture_outcomes,
                    apply_potions,
                    potion_ticks,
                    // Guidance pass: recipes learned in class count as known.
                    track_taught,
                    send_syncs,
                )
                    .chain(),
            );
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::*;

    /// Economy Stage C: `handle_requests` (the fence's message writer, Stage C's switches),
    /// `capture_outcomes` (a mutable inventory next to the craft state) and `send_syncs` initialise in a World.
    #[test]
    fn stage_c_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((handle_requests, capture_outcomes, track_taught, send_syncs).chain());
        schedule.initialize(&mut world).expect("Stage C's gathering systems initialise");
    }

    /// Guidance pass (fun-review backlog 5): a Potions practical passed at >= 50 % puts `Recipe:X` in
    /// `Student::learned` (the lesson code, unchanged); [`track_taught`] turns it into the HL recipe card
    /// it stands for, and the recipe is known without carrying (or being able to trade) a card.
    #[test]
    fn recipes_learned_in_class_are_known() {
        let mut cat = CraftCatalog::default();
        let row = |id: &str, card: Option<&str>| PotionRow { id: id.into(), ingredients: vec![("LeechJuice".into(), 1)], brew_s: 30, yield_qty: 1, recipe_item: card.map(Into::into) };
        cat.potions.insert("Maxima".into(), row("Maxima", Some("Recipe_Maxima")));
        cat.potions.insert("AMFillPotion".into(), row("AMFillPotion", Some("Recipe_AMFillPotion")));
        cat.potions.insert("WoundCleaning".into(), row("WoundCleaning", None));
        assert!(shared::school::teaches(shared::school::Subject::Potions, 3).contains(&"Recipe:Maxima"), "Year 3 Potions teaches Maxima");
        let learned: Vec<String> = ["Recipe:Maxima", "Recipe:Wiggenweld", "Lumos"].iter().map(|s| s.to_string()).collect();
        let taught = taught_recipes(&cat, &learned);
        assert_eq!(taught, HashSet::from(["Recipe_Maxima".to_owned()]), "Wiggenweld needs no card; spells aren't recipes");
        let inv = Inventory::default();
        let names = |t: &HashSet<String>| cat.known_recipes(&inv, t).into_iter().map(|r| r.potion).collect::<Vec<_>>();
        assert_eq!(names(&HashSet::new()), ["WoundCleaning"]);
        assert_eq!(names(&taught), ["Maxima", "WoundCleaning"], "the class recipe is known");
        assert!(knows_recipe("Recipe_Maxima", &inv, &taught) && !knows_recipe("Recipe_AMFillPotion", &inv, &taught));
        // Through the system: a student who learned Maxima, in a World.
        let mut app = App::new();
        app.insert_resource(cat).add_systems(Update, track_taught);
        let mut st = crate::school::Student::new(shared::appearance::House::Hufflepuff, false, None);
        st.loaded = true;
        st.learned.insert("Recipe:Maxima".into());
        let e = app.world_mut().spawn((st, Crafting::default())).id();
        app.update();
        assert_eq!(app.world().get::<Crafting>(e).unwrap().taught, HashSet::from(["Recipe_Maxima".to_owned()]));
    }

    /// rc102: HL's price-0 cards (Edurus, Felix: story rewards) lock their potion. A new character knows
    /// Wiggenweld only (no lock); Edurus comes from the card or Year 3's class, Felix from the card.
    #[test]
    fn a_new_character_knows_only_the_unlocked_recipe() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE ItemDefinition (ItemID TEXT, ItemType TEXT, LockID TEXT, EconomyValue REAL);
             INSERT INTO ItemDefinition VALUES ('Recipe_Edurus','Recipe_Potion','Potion_Edurus',0), ('Recipe_FelixFelicis','Recipe_Potion','Potion_FelixFelicis',0),
               ('Recipe_Maxima','Recipe_Potion','Potion_Maxima',500);
             CREATE TABLE PotionDefinition (PotionID TEXT, LockID TEXT, Ingredient1 TEXT, Quantity1 REAL, Ingredient2 TEXT, Quantity2 REAL, Ingredient3 TEXT, Quantity3 REAL,
               Ingredient4 TEXT, Quantity4 REAL, Ingredient5 TEXT, Quantity5 REAL, Ingredient6 TEXT, Quantity6 REAL, TimeToBrewSec REAL, Yield REAL);
             INSERT INTO PotionDefinition (PotionID, LockID, Ingredient1, Quantity1, TimeToBrewSec, Yield) VALUES ('WoundCleaning','None','HorklumpJuice',1,15,1),
               ('Edurus','Potion_Edurus','AshwinderEggs',1,30,1), ('FelixFelicis','Potion_FelixFelicis','LacewingFlies',1,60,1), ('Maxima','Potion_Maxima','LeechJuice',1,30,1);
             CREATE TABLE PlantDefinition (PlantID TEXT, Plant_LockID TEXT, Plant_Product TEXT, PlotSize TEXT, GrowthTimeSec REAL, IsMultiHarvestable REAL, RegrowthTimeSec REAL, Yield_Planted REAL, Yield_Foraged REAL);
             CREATE TABLE CreatureDefinition (CreatureID TEXT, ByProduct TEXT, ByproductHarvestCount REAL, ByproductProductionTimeSec REAL, CanBeCaptured REAL, CapturingTime REAL, CapturingDistanceMax REAL, OnlyCapturableWhenNearDeathKneeling REAL, isAgressive REAL);",
        )
        .unwrap();
        let cat = CraftCatalog::load(&c).unwrap();
        let card = |p: &str| cat.potions[p].recipe_item.clone();
        assert_eq!((card("WoundCleaning"), card("Edurus"), card("FelixFelicis")), (None, Some("Recipe_Edurus".into()), Some("Recipe_FelixFelicis".into())));
        let names = |inv: &Inventory, t: &HashSet<String>| cat.known_recipes(inv, t).into_iter().map(|r| r.potion).collect::<Vec<_>>();
        let fresh = Inventory::default();
        assert_eq!(names(&fresh, &HashSet::new()), ["WoundCleaning"], "a new Year 1 knows Wiggenweld only");
        let year3 = taught_recipes(&cat, &["Recipe:Edurus".to_owned(), "Recipe:Maxima".to_owned()]);
        assert_eq!(names(&fresh, &year3), ["Edurus", "Maxima", "WoundCleaning"], "Year 3's class teaches Edurus");
        let carded = Inventory { items: vec![ItemStack { id: "Recipe_FelixFelicis".into(), qty: 1 }], ..Default::default() };
        assert_eq!(names(&carded, &HashSet::new()), ["FelixFelicis", "WoundCleaning"], "a carried card still teaches");
        // rc103: the N.E.W.T. Potions O award's learned key (`school::awards`) is the Felix card.
        let newt = taught_recipes(&cat, &[crate::school::awards::AWARDS[0].learns.to_owned()]);
        assert_eq!(names(&fresh, &newt), ["FelixFelicis", "WoundCleaning"], "the N.E.W.T. Potions O teaches Felix");
        // The brew refuses what the station list leaves out.
        let mut places = Placements::default();
        places.stations.push(StationDef { id: 1, kind: StationKind::Brewing, pos: Vec3::ZERO, yaw: 0.0, key: "s".into() });
        let mut inv = Inventory { items: vec![ItemStack { id: "AshwinderEggs".into(), qty: 1 }], ..Default::default() };
        let mut craft = Crafting::default();
        let mut stock = NodeStock::default();
        let mut brew = |inv: &mut Inventory, craft: &mut Crafting| {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: Climate::default(), stock: &mut stock, husbandry: Default::default() };
            act(&GatherAction::Brew { station: 1, potion: "Edurus".into() }, &cat, &places, &PlayerWorld::Overland, Vec3::ZERO, inv, craft, &mut ctx, false, 0)
        };
        assert_eq!(brew(&mut inv, &mut craft).err(), Some("you don't know this recipe (Recipe_Edurus)".to_owned()));
        craft.taught = year3;
        assert!(brew(&mut inv, &mut craft).is_ok(), "known after the class");
    }

    /// rc152 (live: a Focus brewed at the Potions Classroom's `BP_StationPotion1p2`, collected 1 m away at the
    /// next cauldron, was refused "nothing brewing here"): a collect takes our brew from a cauldron within reach,
    /// never one out of reach, and a cauldron holding our own brew still answers for itself first.
    #[test]
    fn collect_takes_our_brew_from_the_cauldron_beside() {
        let mut cat = CraftCatalog::default();
        cat.potions.insert("WoundCleaning".into(), PotionRow { id: "WoundCleaning".into(), ingredients: vec![], brew_s: 15, yield_qty: 1, recipe_item: None });
        let mut places = Placements::default();
        for (id, x) in [(1, 0.0), (2, 1.5), (3, 10.0)] {
            places.stations.push(StationDef { id, kind: StationKind::Brewing, pos: Vec3::new(x, 0.0, 0.0), yaw: 0.0, key: format!("s{id}") });
        }
        let mut inv = Inventory::default();
        let mut craft = Crafting::default();
        let mut stock = NodeStock::default();
        let mut go = |a: GatherAction, at: Vec3, inv: &mut Inventory, craft: &mut Crafting, now: i64| {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: Climate::default(), stock: &mut stock, husbandry: Default::default() };
            act(&a, &cat, &places, &PlayerWorld::Overland, at + Vec3::Y * FLOAT_HEIGHT, inv, craft, &mut ctx, false, now)
        };
        assert!(go(GatherAction::Brew { station: 1, potion: "WoundCleaning".into() }, Vec3::ZERO, &mut inv, &mut craft, 0).is_ok());
        assert_eq!(go(GatherAction::Collect { station: 2 }, Vec3::X * 1.5, &mut inv, &mut craft, 5).err(), Some("WoundCleaning is not ready yet (10 s left)".to_owned()), "the brew beside is ours");
        assert_eq!(go(GatherAction::Collect { station: 3 }, Vec3::X * 10.0, &mut inv, &mut craft, 20).err(), Some("nothing brewing here".to_owned()), "out of reach: not taken");
        assert!(go(GatherAction::Collect { station: 2 }, Vec3::X * 1.5, &mut inv, &mut craft, 20).is_ok());
        assert_eq!(inv.qty("WoundCleaning"), 1);
        assert!(craft.jobs.is_empty(), "the job is gone");
    }

    /// `potion_ticks` gained a players query next to its creatures query: they must not conflict
    /// (initialise-in-World, per the build rules).
    #[test]
    fn potion_ticks_initialises() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(potion_ticks);
        schedule.initialize(&mut world).expect("potion_ticks initialises");
    }

    /// PvP is unrestricted: a plant thrown by Ada bites Ben (nearest, same world), never Ada
    /// herself, a player in a dungeon, or a knocked-out one.
    #[test]
    fn plants_bite_the_nearest_rival_in_the_owners_world() {
        let mut world = World::new();
        let player = |id: u64, at: Vec3, w: PlayerWorld| {
            (
                crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None },
                PlayerId(id),
                Position(at),
                w,
                Vitals::default(),
                CombatState::default(),
            )
        };
        let ada = world.spawn(player(1, Vec3::ZERO, PlayerWorld::Overland)).id();
        let ben = world.spawn(player(2, Vec3::new(0.0, 0.0, 3.0), PlayerWorld::Overland)).id();
        world.spawn(player(3, Vec3::new(0.0, 0.0, 1.0), PlayerWorld::Dungeon("d".into())));
        world.spawn((player(4, Vec3::new(0.0, 0.0, 2.0), PlayerWorld::Overland).0, PlayerId(4), Position(Vec3::new(0.0, 0.0, 2.0)), PlayerWorld::Overland, Vitals { hp: 0.0, ..default() }, CombatState::default()));
        let got = world.run_system_once(|q: RivalQuery| (nearest_rival(Vec3::new(0.0, 0.0, 0.5), 5.0, 1, 100, &q), nearest_rival(Vec3::ZERO, 2.0, 1, 100, &q))).unwrap();
        let (hit, out_of_reach) = got;
        let (attacker, target, d) = hit.expect("Ben is in reach");
        assert_eq!((attacker, target), (ada, ben));
        assert!((d - 2.5).abs() < 1e-4);
        assert!(out_of_reach.is_none(), "only Ben (3 m) is a valid target, beyond 2 m");
        // Polish pass: Ada and Ben study together: Ada's plant passes Ben over for Cal, further off.
        let cal = world.spawn(player(5, Vec3::new(0.0, 0.0, 4.5), PlayerWorld::Overland)).id();
        let mut g = crate::groups::party::Groups::default();
        g.invite(1, 2, 5, 0.0).unwrap();
        g.accept(2, 5, 0.0).unwrap();
        let _l = crate::groups::lock_published();
        crate::groups::publish(&g, &std::collections::HashMap::new());
        let hit = world.run_system_once(|q: RivalQuery| nearest_rival(Vec3::new(0.0, 0.0, 0.5), 5.0, 1, 100, &q)).unwrap();
        crate::groups::publish(&crate::groups::party::Groups::default(), &std::collections::HashMap::new());
        assert_eq!(hit.map(|h| h.1), Some(cal), "a mate is no target");
    }

    /// rc124: with the Room closed (`ror.enabled` false) a kept Mooncalf goes hungry after its first cycle,
    /// is fed Penny's Creature Feed and brushed in the Overland and gives its by-products again; pens and
    /// breeding stay Room work. `vivarium.care_outside_room` false (or the Room open): Room work, as before.
    #[test]
    fn beasts_are_cared_for_with_the_room_closed() {
        let mut cat = CraftCatalog::default();
        cat.creatures.insert("Mooncalf".into(), CreatureRow { byproduct: Some("Mooncalf_Byproduct".into()), harvest_count: 5, production_s: 1500, ..Default::default() });
        let places = Placements::default();
        let mut stock = NodeStock::default();
        let mut inv = Inventory::default();
        inv.add(crate::vivarium::BRUSH, 1);
        let mut c = Crafting::default();
        let mut b = crate::store::BeastRow { id: 1, species: "Mooncalf".into(), byproduct_at: 1500, ..Default::default() };
        crate::vivarium::arrive(&mut b);
        c.beasts.push(b);
        let mut go = |a: GatherAction, world: &PlayerWorld, inv: &mut Inventory, c: &mut Crafting, now: i64| {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: Climate::default(), stock: &mut stock, husbandry: Default::default() };
            act(&a, &cat, &places, world, Vec3::ZERO, inv, c, &mut ctx, false, now)
        };
        let o = PlayerWorld::Overland;
        assert_eq!(go(GatherAction::CollectByproducts, &o, &mut inv, &mut c, 1500).unwrap().gained, [ItemStack { id: "Mooncalf_Byproduct".into(), qty: 5 }]);
        assert!(go(GatherAction::CollectByproducts, &o, &mut inv, &mut c, 3000).unwrap_err().contains("hungry"));
        inv.add("CreatureFeed", 1);
        if !crate::vivarium::care_outside_room() {
            assert!(go(GatherAction::Feed { beast: 0 }, &o, &mut inv, &mut c, 9000).unwrap_err().contains("Room of Requirement"));
            return;
        }
        let d = go(GatherAction::Feed { beast: 0 }, &o, &mut inv, &mut c, 9000).unwrap();
        assert_eq!(d.lost, [ItemStack { id: "CreatureFeed".into(), qty: 1 }]);
        assert!(go(GatherAction::Brush { beast: 0 }, &o, &mut inv, &mut c, 9000).is_ok());
        assert!(go(GatherAction::CollectByproducts, &o, &mut inv, &mut c, 10_000).unwrap_err().contains("ready yet"));
        go(GatherAction::CollectByproducts, &o, &mut inv, &mut c, 10_500).unwrap();
        assert_eq!(inv.qty("Mooncalf_Byproduct"), 10, "a second cycle");
        // Not in a dungeon; pens and breeding are still the Room's.
        let dungeon = PlayerWorld::Dungeon("SomeDungeon".into());
        assert_eq!(go(GatherAction::Brush { beast: 0 }, &dungeon, &mut inv, &mut c, 10_500).unwrap_err(), "not here");
        for a in [GatherAction::ExpandPen { biome: "Grassland_Biome".into() }, GatherAction::Breed { species: "Mooncalf".into() }] {
            assert!(go(a, &o, &mut inv, &mut c, 10_500).unwrap_err().contains("Room of Requirement"));
        }
    }

    /// rc127 (`plots.refiner_outside_room`, default false): with the switch off the Material Refiner stays Room work
    /// (refused in the Overland, as before); on, it is conjured, run on 4 Wolf hair and emptied in the Overland (not
    /// in a dungeon) with the Room's rules and HL's output. The other generators stay the Room's either way.
    #[test]
    fn the_refiner_works_outside_the_room_by_its_switch() {
        use crate::plots::{MOONSTONE, REFINER};
        assert!(!crate::plots::REFINER_OUTSIDE_ROOM.get(), "off by default");
        let mut cat = CraftCatalog::default();
        // HL's `RONE_Materials`: 10 Moonstone on a 600 s timer.
        cat.gens.gens.insert(REFINER.into(), (600, vec![(MOONSTONE.into(), 10, 1.0)]));
        cat.gens.gens.insert(crate::plots::COMPOSTER.into(), (240, vec![(crate::plots::FERTILISER.into(), 1, 1.0)]));
        cat.gens.gens.insert("Sanc_ChoppingStation".into(), (540, vec![("Dittany_Byproduct".into(), 1, 1.0)]));
        let places = Placements::default();
        let mut stock = NodeStock::default();
        let mut inv = Inventory::default();
        inv.add(MOONSTONE, 120);
        inv.add("Wolf_Byproduct", 6);
        let mut c = Crafting::default();
        let mut go = |a: GatherAction, world: &PlayerWorld, inv: &mut Inventory, c: &mut Crafting, now: i64| {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: Climate::default(), stock: &mut stock, husbandry: Default::default() };
            act(&a, &cat, &places, world, Vec3::ZERO, inv, c, &mut ctx, false, now)
        };
        let o = PlayerWorld::Overland;
        let refiner = || GatherAction::Conjure { generator: REFINER.into() };
        assert!(refiner_work(&refiner()) && refiner_work(&GatherAction::CollectGenerator { generator: REFINER.into() }));
        assert!(!refiner_work(&GatherAction::Conjure { generator: crate::plots::COMPOSTER.into() }));
        // The Chopping Station stays the Room's (the Composter has its own switch, `plots.composter_outside_room`).
        assert!(go(GatherAction::Conjure { generator: "Sanc_ChoppingStation".into() }, &o, &mut inv, &mut c, 0).unwrap_err().contains("Room of Requirement"), "the Chopping Station is the Room's");
        if !crate::plots::refiner_outside_room() {
            for a in [refiner(), GatherAction::RunGenerator { generator: REFINER.into(), input: String::new() }, GatherAction::CollectGenerator { generator: REFINER.into() }] {
                assert!(go(a, &o, &mut inv, &mut c, 0).unwrap_err().contains("Room of Requirement"));
            }
            assert_eq!((inv.qty(MOONSTONE), inv.qty("Wolf_Byproduct")), (120, 6), "nothing taken");
        } else {
            assert_eq!(go(refiner(), &PlayerWorld::Dungeon("SomeDungeon".into()), &mut inv, &mut c, 0).unwrap_err(), "not here");
            go(refiner(), &o, &mut inv, &mut c, 0).unwrap();
            go(GatherAction::RunGenerator { generator: REFINER.into(), input: String::new() }, &o, &mut inv, &mut c, 0).unwrap();
            assert!(go(GatherAction::CollectGenerator { generator: REFINER.into() }, &o, &mut inv, &mut c, 599).is_err());
            go(GatherAction::CollectGenerator { generator: REFINER.into() }, &o, &mut inv, &mut c, 600).unwrap();
            assert_eq!((inv.qty(MOONSTONE), inv.qty("Wolf_Byproduct")), (10, 2));
        }
        // The switch on (the rule `act` applies): the Overland, never a dungeon.
        assert!(beast_care_here(&o, true, true).is_ok());
        assert_eq!(beast_care_here(&PlayerWorld::Dungeon("SomeDungeon".into()), true, true).unwrap_err(), "not here");
        // And the Refiner's own rules, wherever it stands: conjured for 120 Moonstone, 4 Wolf hair a run, HL's 10
        // Moonstone after HL's 600 s.
        let (mut inv, mut c, hr) = (Inventory::default(), Crafting::default(), crate::plots::HusbandryRules::default());
        inv.add(MOONSTONE, 120);
        inv.add("Wolf_Byproduct", 6);
        crate::plots::conjure(&cat, &mut c, &mut inv, REFINER, &hr).unwrap();
        let run = crate::plots::run_generator(&cat, &mut c, &mut inv, REFINER, "", 0.3, &hr, 0).unwrap();
        assert_eq!(run.lost, [ItemStack { id: "Wolf_Byproduct".into(), qty: 4 }]);
        assert!(crate::plots::run_generator(&cat, &mut c, &mut inv, REFINER, "", 0.3, &hr, 10).is_err(), "one run at a time");
        assert!(crate::plots::collect_generator(&mut c, &mut inv, REFINER, 599).is_err());
        assert_eq!(crate::plots::collect_generator(&mut c, &mut inv, REFINER, 600).unwrap().gained, [ItemStack { id: MOONSTONE.into(), qty: 10 }]);
        assert!(crate::plots::run_generator(&cat, &mut c, &mut inv, REFINER, "", 0.3, &hr, 600).unwrap_err().contains("missing"), "2 hair left");
    }

    /// Beast-loop pass (`plots.composter_outside_room`, default true): with the Room closed a keeper conjures, runs and
    /// empties the Dung Composter in the Overland (not in a dungeon): a collection's dung in, HL's Fertiliser out after
    /// HL's 240 s, and the Fertiliser halves a pot's growing. With the switch off (or the Room open) it is Room work.
    #[test]
    fn the_composter_works_outside_the_room() {
        use crate::plots::{COMPOSTER, FERTILISER, MOONSTONE};
        assert!(crate::plots::COMPOSTER_OUTSIDE_ROOM.get(), "on by default");
        let mut cat = CraftCatalog::default();
        cat.gens.gens.insert(COMPOSTER.into(), (240, vec![(FERTILISER.into(), 1, 1.0)]));
        let places = Placements::default();
        let mut stock = NodeStock::default();
        let mut inv = Inventory::default();
        inv.add(MOONSTONE, 50);
        let mut c = Crafting::default();
        c.viv.dung = 2;
        let mut go = |a: GatherAction, world: &PlayerWorld, inv: &mut Inventory, c: &mut Crafting, now: i64| {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: Climate::default(), stock: &mut stock, husbandry: Default::default() };
            act(&a, &cat, &places, world, Vec3::ZERO, inv, c, &mut ctx, false, now)
        };
        let (o, dungeon) = (PlayerWorld::Overland, PlayerWorld::Dungeon("SomeDungeon".into()));
        let conjure = || GatherAction::Conjure { generator: COMPOSTER.into() };
        let run = || GatherAction::RunGenerator { generator: COMPOSTER.into(), input: String::new() };
        let take = || GatherAction::CollectGenerator { generator: COMPOSTER.into() };
        assert!(composter_work(&conjure()) && composter_work(&run()) && composter_work(&take()) && !refiner_work(&conjure()));
        if !crate::plots::composter_outside_room() {
            assert!(go(conjure(), &o, &mut inv, &mut c, 0).unwrap_err().contains("Room of Requirement"));
            return;
        }
        assert_eq!(go(conjure(), &dungeon, &mut inv, &mut c, 0).unwrap_err(), "not here");
        go(conjure(), &o, &mut inv, &mut c, 0).unwrap();
        assert_eq!(inv.qty(MOONSTONE), 0, "conjured for HL's 50 Moonstone");
        assert_eq!(go(run(), &o, &mut inv, &mut c, 0).unwrap().ops.len(), 2);
        assert_eq!(c.viv.dung, 1, "one collection's dung in");
        assert!(go(take(), &o, &mut inv, &mut c, 239).is_err());
        assert_eq!(go(take(), &o, &mut inv, &mut c, 240).unwrap().gained, [ItemStack { id: FERTILISER.into(), qty: 1 }]);
        go(run(), &o, &mut inv, &mut c, 240).unwrap();
        assert!(go(run(), &o, &mut inv, &mut c, 480).unwrap_err().contains("already at work"));
        go(take(), &o, &mut inv, &mut c, 480).unwrap();
        assert!(go(run(), &o, &mut inv, &mut c, 480).unwrap_err().contains("dung"), "no dung left");
        assert_eq!((inv.qty(FERTILISER), inv.money), (2, 0), "Fertiliser, never gold");
    }

    /// rc124: where beasts are cared for, by the switch (`outside`) and `plots.require_room`.
    #[test]
    fn where_beasts_are_cared_for() {
        let (o, room, dungeon) = (PlayerWorld::Overland, PlayerWorld::Dungeon(shared::ror::ROOM_KEY.into()), PlayerWorld::Dungeon("SomeDungeon".into()));
        assert!(beast_care_here(&o, true, true).is_ok() && beast_care_here(&room, true, true).is_ok());
        assert_eq!(beast_care_here(&dungeon, true, true).unwrap_err(), "not here");
        // The switch off: the Room only (the old rule).
        assert!(beast_care_here(&o, false, true).unwrap_err().contains("Room of Requirement"));
        assert!(beast_care_here(&dungeon, false, true).is_err() && beast_care_here(&room, false, true).is_ok());
        // `plots.require_room` false: anywhere (the old rule).
        assert!(beast_care_here(&o, false, false).is_ok() && beast_care_here(&dungeon, false, false).is_ok());
    }
}
