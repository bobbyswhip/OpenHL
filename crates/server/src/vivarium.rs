//! Economy Stage C: the Vivarium's needs, pens, licence and breeding, the poacher fence and the
//! poacher raid's den lock (docs/design/economy.md §4, §4.3).
//!
//! - **Needs gate production** (`OPENHL_VIVARIUM_NEEDS=0`: HL's free by-products). A by-product
//!   cycle (HL `ByproductProductionTimeSec`) yields only if the beast was **fed** for it (one
//!   `Mallowsweet_Byproduct` or, failing that, Penny's `CreatureFeed`, HL's two feeds; the beast-loop pass made
//!   Penny's a dearer fallback with a daily limit, [`NPC_FEED_PRICE`]) and **brushed** within the last day
//!   (HL's `CreaturePettingBrush`, handed over with the first beast). An unfed beast finishes the cycle
//!   it is in and then stops (nothing dies); feeding it starts a fresh cycle. Beasts arrive fed and
//!   brushed for their first cycle. Each yielding collection also leaves one **dung** for the Room's
//!   Dung Composter (`crate::plots`).
//! - **Pens**: HL's four Vivarium biomes (`SanctuaryBiomeDefinition`) hold `vivarium.pens` beasts each,
//!   more per expansion bought (Moonstone + galleons). A **Beast-keeping licence** (galleons, Year 2+)
//!   is needed above a few beasts.
//! - **Breeding**: two adults of a species → one HL `<Species>Offspring` after `vivarium.breed_s`,
//!   coloured by HL's `CreatureColorVariationBreeding`. It needs the licence (the Beast Husbandry
//!   mastery that should gate it is Stage F) and fills pens.
//! - **The poacher fence** (owner decision §11.1 #6): at HL's poacher camps, beast by-products sell
//!   for `vivarium.fence` `price_mul` × the shop price, no per-player cap, from a server-wide daily
//!   budget. Each sale risks a Ministry patrol: a fine of `fine_per_year` × Year, house points lost
//!   and a **Dark** flag ([`DarkFlag`]) for half an hour. `OPENHL_POACHER_FENCE=0`: no fence.
//! - **Poacher raids** (`quests::happenings::Kind::PoacherRaid`, `OPENHL_POACHER_RAIDS=0`): a camp of
//!   HL poachers by a den cluster; its dens refill every `vivarium.raid` `refill_s` instead of
//!   `beasts.den_refill_s` and refuse captures ([`DenLock`], read by `beasts.rs`) until the school
//!   reaches the goal, when they refill at once.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::HashMap,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use serde::{Deserialize, Serialize};
use shared::{
    combat::PlayerId,
    gathering::{GatherResult, OwnedBeast, VivariumInfo},
    inventory::{InventorySync, ItemStack},
    net::{PlayerWorld, ReliableChannel},
};

use crate::{
    ServerPlayer,
    gathering::{CraftCatalog, Crafting, Done},
    inventory::{Inventory, ItemCatalog},
    persist::Persisted,
    plots::{HusbandryRules, MOONSTONE},
    store::{BeastRow, CraftOp, JobRow, Store, VivRow},
};

/// This module's tunables as `vivarium.*` properties (docs/properties/vivarium.md).
pub mod tuning {
    shared::tunables! {
        prefix = "vivarium";
        /// Economy Stage C (docs/design/economy.md §4): what a beast eats, one per production cycle, the first
        /// one carried in this order. Beast-loop pass: Mallowsweet (grown, gathered or bought from a grower) first,
        /// then HL's `CreatureFeed` (Penny's fallback).
        #[prop()]
        pub static FEED_ITEMS: Vec<String> = vec!["Mallowsweet_Byproduct".to_owned(), "CreatureFeed".to_owned()];
        /// Beast-loop pass: Penny's price for HL's `CreatureFeed` (HL prices it 0, so it sold at the 2 g floor and
        /// no keeper needed a grower's Mallowsweet, which costs a grower about 3 g). Read at start.
        #[prop(unit = "g", min = 1.0, reload = Restart)]
        pub static NPC_FEED_PRICE: u32 = 10;
        /// Beast-loop pass: the most `CreatureFeed` one account buys from Penny a UTC day, every character and realm
        /// together (enough for a starter's beasts for a short session). 0: no limit.
        #[prop(min = 0.0)]
        pub static NPC_FEED_DAILY: u32 = 10;
        /// A brushing lasts this long (s): production needs one within it.
        #[prop(unit = "s", min = 0.0)]
        pub static BRUSH_S: f32 = 86_400.0;
        /// Pens per HL Vivarium biome: free, per expansion, most expansions, an expansion's price.
        #[prop()]
        pub static PENS: shared::props::Table<super::PenTable> = shared::props::Table(super::PenTable::default());
        /// Which HL Vivarium biome each species lives in (`<Species>Offspring` follows its species).
        #[prop()]
        pub static BIOMES: shared::props::Table<super::BiomeTable> = shared::props::Table(super::BiomeTable::default());
        /// The Beast-keeping licence: price (g), beasts kept without it, the Year it needs.
        #[prop()]
        pub static LICENCE: shared::props::Table<super::LicenceTable> = shared::props::Table(super::LicenceTable::default());
        /// Breeding: two adults nurture one offspring in this long (s).
        #[prop(unit = "s", min = 1.0)]
        pub static BREED_S: f32 = 7_200.0;
        /// The poacher fence (owner decision §11.1 #6).
        #[prop()]
        pub static FENCE: shared::props::Table<super::FenceTable> = shared::props::Table(super::FenceTable::default());
        /// Poacher raids (the happening): length, den refill, lock radius, goal, reward, camp.
        #[prop()]
        pub static RAID: shared::props::Table<super::RaidTable> = shared::props::Table(super::RaidTable::default());
        /// Shed hair (econ-smuggler pass 2): a groomed Unicorn or Thestral sheds its hair a few times a
        /// UTC day, less each time, then rests until the next day. `full_per_day` 0: HL's rate all day.
        #[prop()]
        pub static SHED: shared::props::Table<super::ShedTable> = shared::props::Table(super::ShedTable::default());
        /// rc124: while the Room of Requirement is closed (`ror.enabled` false), keepers feed, brush and
        /// release (`/room release <beast>`) their beasts anywhere in the Overland (false: in the Room only,
        /// and no release).
        #[prop()]
        pub static CARE_OUTSIDE_ROOM: bool = true;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// HL's `CreaturePettingBrush`.
pub const BRUSH: &str = "CreaturePettingBrush";
/// HL's `CreatureFeed`, sold by Penny ([`NPC_FEED_PRICE`], [`NPC_FEED_DAILY`]).
pub const NPC_FEED: &str = "CreatureFeed";
/// The `economy_daily` tally of Creature Feed bought from a shop today (`economy::EconomyDaily::tally`).
pub const FEED_TALLY: &str = "feed";

/// Beast-loop pass: the refusal of a buy of `qty` Creature Feed by an account that bought `bought` today, past
/// [`NPC_FEED_DAILY`] (`daily`; 0: no limit). `None`: the buy may go through.
pub fn feed_refusal(qty: u32, bought: u32, daily: u32) -> Option<String> {
    let left = daily.saturating_sub(bought);
    (daily > 0 && qty > left).then(|| if left == 0 { format!("Penny sells {daily} Creature Feed a day; feed Mallowsweet until tomorrow") } else { format!("only {left} more Creature Feed today") })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct PenTable {
    pub free: u32,
    pub per_expansion: u32,
    pub max_expansions: u32,
    pub moonstone: u32,
    pub gold: u32,
}

impl Default for PenTable {
    fn default() -> Self {
        PenTable { free: 4, per_expansion: 4, max_expansions: 3, moonstone: 40, gold: 30 }
    }
}

/// HL's biomes (`SanctuaryBiomeDefinition`) and who lives where (ours: HL's Vivarium lets any beast
/// into any biome; one home per species keeps pens and breeding simple).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct BiomeTable {
    pub biomes: Vec<String>,
    pub species: HashMap<String, String>,
}

impl Default for BiomeTable {
    fn default() -> Self {
        let at = |b: &str, s: &[&str]| s.iter().map(|x| ((*x).to_owned(), b.to_owned())).collect::<Vec<_>>();
        let species = [
            at("Forest_Biome", &["Kneazle", "Niffler", "Thestral", "Unicorn"]),
            at("Grassland_Biome", &["Mooncalf", "Puffskein", "Hippogriff", "Graphorn"]),
            at("Coastal_Biome", &["Fwooper", "Jobberknoll", "Diricawl", "Phoenix"]),
            at("Swamp_Biome", &["GiantPurpleToad"]),
        ]
        .concat()
        .into_iter()
        .collect();
        BiomeTable { biomes: ["Forest_Biome", "Grassland_Biome", "Coastal_Biome", "Swamp_Biome"].map(str::to_owned).to_vec(), species }
    }
}

impl BiomeTable {
    pub fn of(&self, species: &str) -> String {
        let base = species.strip_suffix("Offspring").unwrap_or(species);
        self.species.get(base).cloned().unwrap_or_else(|| self.biomes.first().cloned().unwrap_or_else(|| "Forest_Biome".into()))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct LicenceTable {
    pub gold: u32,
    pub above: u32,
    pub min_year: u8,
}

impl Default for LicenceTable {
    fn default() -> Self {
        LicenceTable { gold: 60, above: 4, min_year: 2 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct FenceTable {
    /// × the scaled shop price.
    pub price_mul: f32,
    pub patrol_chance: f32,
    pub fine_per_year: u32,
    pub house_points: i32,
    pub dark_s: i64,
    /// Galleons the fence pays out a UTC day, server-wide (then it shuts).
    pub budget_daily: u32,
    /// How close to a poacher camp the fence deals (m).
    pub reach_m: f32,
    /// Economy integrity (fun review 2026-10-31): `price_mul` applies to the by-product's living
    /// value (its Exchange median once it has `min_trades` trades this week, else `no_history_frac`
    /// × the shop price), and one unit never pays more than `max_mul` × the shop price.
    pub min_trades: u32,
    pub no_history_frac: f32,
    pub max_mul: f32,
    /// For a by-product a shop sells, one unit never pays more than `now_cap` (at most 1) × what the cheapest shop
    /// asks for it right now (`economy::stock::resale_cap`): an overstocked shop's cut price can't be fenced at a
    /// profit. 1: pay at a shop's normal stock is untouched.
    pub now_cap: f32,
    /// The day's budget opens in `tranches` equal slices across the UTC day, and one account takes at
    /// most `account_share` of the day's budget. Fun pass 2: 24 (hourly; the integrity pass had 4),
    /// and the account's share is paced through the day too (`economy.account_pace_floor`).
    pub tranches: u32,
    pub account_share: f32,
}

impl Default for FenceTable {
    fn default() -> Self {
        FenceTable {
            price_mul: 1.5,
            patrol_chance: 0.2,
            fine_per_year: 25,
            house_points: 10,
            dark_s: 1_800,
            budget_daily: 300,
            reach_m: 15.0,
            min_trades: 5,
            no_history_frac: 0.35,
            max_mul: 1.0,
            now_cap: 1.0,
            tranches: 24,
            account_share: 0.25,
        }
    }
}

/// Shed hair: beasts whose by-product is in `items` give HL's full count (`ByproductHarvestCount`) on
/// their first `full_per_day` collections of a UTC day; each later one gives `fall` × the one before
/// (rounded down), and once that reaches nothing the beast rests until the next UTC day (its feed
/// and brushing are kept for then). HL's Unicorn: 3, then 1, then rest (4 hair a day instead of up
/// to 172 at HL's 3 per 25 minutes). `full_per_day` 0 restores HL's rate all day.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct ShedTable {
    pub items: Vec<String>,
    pub full_per_day: u32,
    pub fall: f32,
}

impl Default for ShedTable {
    fn default() -> Self {
        ShedTable { items: vec!["Unicorn_Byproduct".into(), "Thestral_Byproduct".into()], full_per_day: 1, fall: 0.5 }
    }
}

impl ShedTable {
    pub fn sheds(&self, item: &str) -> bool {
        self.full_per_day > 0 && self.items.iter().any(|i| i == item)
    }

    /// What the `k`-th collection of the day (0-based) of a beast with HL count `count` yields.
    pub fn yield_at(&self, count: u32, k: u32) -> u32 {
        if self.full_per_day == 0 || k < self.full_per_day {
            return count;
        }
        (count as f32 * self.fall.clamp(0.0, 1.0).powi((k - self.full_per_day + 1) as i32)).floor() as u32
    }

    /// Units a beast sheds in a whole UTC day.
    pub fn per_day(&self, count: u32) -> u32 {
        if self.full_per_day == 0 {
            return u32::MAX;
        }
        (0..64).map(|k| self.yield_at(count, k)).take_while(|q| *q > 0).sum()
    }
}

/// `OPENHL_SHED_PERSIST=0`: a beast's collections today are kept in memory only (RC61: a restart
/// forgot them and handed out a fresh day's hair). Default: on the beast's row (store migration 19),
/// written with the collection ([`CraftOp::BeastShed`]).
pub fn shed_persist() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_SHED_PERSIST"))
}

/// `OPENHL_SHED_PERSIST=0` only: collections today per beast id, (UTC day, collections), in memory.
static SHED_DAY: Mutex<Option<HashMap<i64, (i64, u32)>>> = Mutex::new(None);

/// A shedding beast's collection now: (units, rest after it). Not a shedder: (`count`, false).
/// Today's count is the beast's own `shed_day` / `shed_count` (updated here; `collect` writes it with
/// the collection), or the in-memory map with `OPENHL_SHED_PERSIST=0`.
pub fn shed_collect(t: &ShedTable, item: &str, count: u32, b: &mut BeastRow, now: i64) -> (u32, bool) {
    shed_collect_with(t, item, count, b, now, shed_persist())
}

fn shed_collect_with(t: &ShedTable, item: &str, count: u32, b: &mut BeastRow, now: i64, persist: bool) -> (u32, bool) {
    if !t.sheds(item) {
        return (count, false);
    }
    let day = crate::economy::day_of(now);
    let mut g = SHED_DAY.lock().unwrap_or_else(|e| e.into_inner());
    let (mut d, mut n) = if persist { (b.shed_day, b.shed_count) } else { g.as_ref().and_then(|m| m.get(&b.id).copied()).unwrap_or((day, 0)) };
    if d != day {
        (d, n) = (day, 0);
    }
    let q = t.yield_at(count, n);
    if q > 0 {
        n += 1;
    }
    if persist {
        (b.shed_day, b.shed_count) = (d, n);
    } else {
        g.get_or_insert_with(HashMap::new).insert(b.id, (d, n));
    }
    (q, t.yield_at(count, n) == 0)
}

/// The start of the UTC day after `now`'s.
pub fn next_day_start(now: i64) -> i64 {
    (crate::economy::day_of(now) + 1) * 86_400
}

/// `OPENHL_FENCE_LIVING=0`: the fence pays `price_mul` × the static shop price from one server-wide
/// day's budget, first come (Stage C).
pub fn fence_living() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_FENCE_LIVING"))
}

/// One by-product's fence price: `price_mul` × its living value, at most `max_mul` × the shop price
/// (`living = None`: the Stage C rule, `price_mul` × the shop price).
pub fn fence_unit(shop_price: u32, living: Option<u32>) -> u32 {
    let t = FENCE.get().0;
    match living {
        None => ((shop_price as f32 * t.price_mul).round() as u32).max(1),
        Some(v) => ((v as f32 * t.price_mul).round() as u32).min((shop_price as f32 * t.max_mul).round() as u32).max(1),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct RaidTable {
    pub len_s: f32,
    pub refill_s: f32,
    pub radius_m: f32,
    pub goal: u32,
    pub house_points: i32,
    /// HL poachers at the camp: (`EnemyDefinition` id, count).
    pub camp: Vec<(String, u32)>,
}

impl Default for RaidTable {
    fn default() -> Self {
        RaidTable {
            len_s: 1_800.0,
            refill_s: 3_600.0,
            radius_m: 150.0,
            goal: 6,
            house_points: 10,
            camp: vec![("DW_Poacher_Grunt".into(), 3), ("DW_Poacher_Soldier".into(), 2), ("DW_Poacher_Captain".into(), 1)],
        }
    }
}

// ---------------------------------------------------------------------------
// Pens and the licence
// ---------------------------------------------------------------------------

/// `<biome>:<n>,...` → expansions per biome.
fn expansions(v: &VivRow) -> HashMap<String, u32> {
    v.pens.split(',').filter_map(|p| p.split_once(':')).filter_map(|(b, n)| Some((b.to_owned(), n.parse().ok()?))).collect()
}

fn set_expansions(v: &mut VivRow, m: &HashMap<String, u32>) {
    let mut e: Vec<_> = m.iter().filter(|(_, n)| **n > 0).map(|(b, n)| format!("{b}:{n}")).collect();
    e.sort();
    v.pens = e.join(",");
}

/// Pens in `biome`.
pub fn pens(v: &VivRow, biome: &str) -> u32 {
    pens_with(v, biome, 0)
}

/// Pens in `biome` when `extra` expansions past `vivarium.pens.max_expansions` may be held (rc98, Beast
/// Husbandry 75: `crafts::extra_expansions`; they are still conjured and paid for).
pub fn pens_with(v: &VivRow, biome: &str, extra: u32) -> u32 {
    let t = PENS.get().0;
    t.free + t.per_expansion * expansions(v).get(biome).copied().unwrap_or(0).min(t.max_expansions + extra)
}

/// Pens in `biome` for this character.
fn pens_of(c: &Crafting, biome: &str) -> u32 {
    pens_with(&c.viv, biome, crate::crafts::extra_expansions(&c.skills))
}

/// Beasts (and offspring on the way) in `biome`.
fn housed(c: &Crafting, biome: &str) -> u32 {
    let b = BIOMES.get().0;
    (c.beasts.iter().filter(|x| b.of(&x.species) == biome).count() + c.jobs.values().filter(|j| j.kind == "breed" && b.of(&j.item) == biome).count()) as u32
}

/// May this character take in one more `species` (a capture, an offspring)?
pub(crate) fn can_keep(c: &Crafting, species: &str, rules: &HusbandryRules) -> Result<(), String> {
    if !rules.needs {
        let max = crate::gathering::MAX_BEASTS.get();
        return if c.beasts.len() >= max { Err(format!("your collection is full ({max} beasts)")) } else { Ok(()) };
    }
    let biome = BIOMES.get().0.of(species);
    let cap = pens_of(c, &biome);
    if housed(c, &biome) >= cap {
        return Err(format!("your {} pens are full ({cap}): expand them in the Room", biome_label(&biome)));
    }
    let lic = LICENCE.get().0;
    if !c.viv.licence && c.beasts.len() as u32 >= lic.above {
        return Err(format!("keeping more than {} beasts needs a Beast-keeping licence ({} g)", lic.above, lic.gold));
    }
    Ok(())
}

/// `Forest_Biome` → `Forest`.
pub fn biome_label(b: &str) -> &str {
    b.strip_suffix("_Biome").unwrap_or(b)
}

/// A beast arriving (capture, birth): fed and brushed for its first cycle.
pub(crate) fn arrive(row: &mut BeastRow) {
    row.fed_until = row.byproduct_at;
    row.brushed_until = row.byproduct_at;
}

pub(crate) fn buy_licence(c: &mut Crafting, inv: &mut Inventory, rules: &HusbandryRules) -> Result<Done, String> {
    if !rules.needs {
        return Err("no licence is needed".into());
    }
    let lic = LICENCE.get().0;
    if c.viv.licence {
        return Err("you already hold a Beast-keeping licence".into());
    }
    if c.year() < lic.min_year {
        return Err(format!("the Ministry licenses keepers from Year {}", lic.min_year));
    }
    if !crate::economy::debit(inv, lic.gold, crate::economy::Reason::Kind("licence")) {
        return Err(format!("the licence costs {} galleons", lic.gold));
    }
    c.viv.licence = true;
    Ok(Done::new("licence", "you hold a Beast-keeping licence".into(), vec![], vec![], vec![CraftOp::SetVivarium(c.viv.clone())], "licence"))
}

pub(crate) fn expand_pen(c: &mut Crafting, inv: &mut Inventory, biome: &str, rules: &HusbandryRules) -> Result<Done, String> {
    if !rules.needs {
        return Err("the pens are not limited".into());
    }
    let t = PENS.get().0;
    if !BIOMES.get().0.biomes.iter().any(|b| b == biome) {
        return Err(format!("{biome} is not a Vivarium biome"));
    }
    let mut m = expansions(&c.viv);
    let n = m.get(biome).copied().unwrap_or(0);
    if n >= t.max_expansions + crate::crafts::extra_expansions(&c.skills) {
        return Err("those pens can't grow any further".into());
    }
    if inv.qty(MOONSTONE) < t.moonstone || inv.money < t.gold {
        return Err(format!("conjuring {} more pens takes {} Moonstone and {} galleons", t.per_expansion, t.moonstone, t.gold));
    }
    inv.take(MOONSTONE, t.moonstone);
    crate::economy::debit(inv, t.gold, crate::economy::Reason::Kind("pen"));
    m.insert(biome.to_owned(), n + 1);
    set_expansions(&mut c.viv, &m);
    Ok(Done::new(
        "pens",
        format!("the {} pens hold {} now", biome_label(biome), pens_of(c, biome)),
        vec![],
        vec![ItemStack { id: MOONSTONE.into(), qty: t.moonstone }],
        vec![CraftOp::SetVivarium(c.viv.clone())],
        "pen",
    ))
}

// ---------------------------------------------------------------------------
// Needs and production
// ---------------------------------------------------------------------------

fn needs_op(b: &BeastRow) -> CraftOp {
    CraftOp::BeastNeeds { id: b.id, byproduct_at: b.byproduct_at, fed_until: b.fed_until, brushed_until: b.brushed_until }
}

/// Fed for the cycle it is in?
pub fn fed(b: &BeastRow) -> bool {
    b.fed_until >= b.byproduct_at
}

/// Feeds `beast` (0: every hungry one) while food lasts. A beast that stopped (its cycle ended
/// unfed) starts a fresh cycle.
pub(crate) fn feed(cat: &CraftCatalog, c: &mut Crafting, inv: &mut Inventory, beast: i64, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    if !rules.needs {
        return Err("your beasts don't need feeding".into());
    }
    let foods = FEED_ITEMS.get();
    let mut ops = vec![];
    let mut lost: HashMap<String, u32> = HashMap::new();
    let mut n = 0;
    for b in c.beasts.iter_mut().filter(|b| beast == 0 || b.id == beast) {
        if fed(b) {
            continue;
        }
        let Some(food) = foods.iter().find(|f| inv.qty(f) > 0) else { break };
        let food = food.clone();
        inv.take(&food, 1);
        *lost.entry(food).or_default() += 1;
        if b.byproduct_at <= now {
            b.byproduct_at = now + crate::gathering::timed(cat.creatures.get(&b.species).map_or(1500, |r| r.production_s));
        }
        b.fed_until = b.byproduct_at;
        ops.push(needs_op(b));
        n += 1;
    }
    if n == 0 {
        return Err(if foods.iter().all(|f| inv.qty(f) == 0) { format!("you carry no beast food ({})", foods.join(" or ")) } else { "nobody is hungry".into() });
    }
    let mut lost: Vec<ItemStack> = lost.into_iter().map(|(id, qty)| ItemStack { id, qty }).collect();
    lost.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Done::new("feed", format!("fed {n} beast(s)"), vec![], lost, ops, "feed"))
}

/// Brushes `beast` (0: every one) with HL's petting brush.
pub(crate) fn brush(c: &mut Crafting, inv: &Inventory, beast: i64, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    if !rules.needs {
        return Err("your beasts don't need brushing".into());
    }
    if inv.qty(BRUSH) == 0 {
        return Err("you have no petting brush".into());
    }
    let until = now + BRUSH_S.get().max(0.0) as i64;
    let mut ops = vec![];
    for b in c.beasts.iter_mut().filter(|b| beast == 0 || b.id == beast) {
        b.brushed_until = until;
        ops.push(needs_op(b));
    }
    if ops.is_empty() {
        return Err("no such beast".into());
    }
    Ok(Done::new("brush", format!("brushed {} beast(s)", ops.len()), vec![], vec![], ops, "brush"))
}

/// rc124: keepers care for their beasts in the Overland ([`CARE_OUTSIDE_ROOM`] while the Room is closed).
pub fn care_outside_room() -> bool {
    !shared::ror::enabled() && CARE_OUTSIDE_ROOM.get()
}

/// rc124: lets one beast go (`who`: its species or id; of several, a hungry one first), freeing its pen.
pub(crate) fn release(c: &mut Crafting, who: &str) -> Result<Done, String> {
    let who = who.trim();
    if c.beasts.is_empty() {
        return Err("you keep no beasts".into());
    }
    if who.is_empty() {
        let mut kinds: Vec<&str> = c.beasts.iter().map(|b| b.species.as_str()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        return Err(format!("release which beast? {}", kinds.join(", ")));
    }
    let id = who.parse::<i64>().ok();
    let matches = |b: &BeastRow| id == Some(b.id) || b.species.eq_ignore_ascii_case(who);
    let i = c.beasts.iter().position(|b| matches(b) && !fed(b)).or_else(|| c.beasts.iter().position(matches)).ok_or_else(|| format!("you keep no {who}"))?;
    let b = c.beasts.remove(i);
    Ok(Done::new("release", format!("you set your {} free", b.species), vec![], vec![], vec![CraftOp::DeleteBeast { id: b.id }], "release"))
}

static RELEASES: Mutex<Vec<(Entity, String)>> = Mutex::new(Vec::new());

/// rc124: a chat line from `link` (`plugins`' chat route): `/room release <beast>` is taken (`true`).
pub fn intercept(link: Entity, line: &str) -> bool {
    let mut w = line.split_whitespace();
    let (Some(head), Some(sub)) = (w.next(), w.next()) else { return false };
    if !CARE_OUTSIDE_ROOM.get() || !head.eq_ignore_ascii_case("/room") || !sub.eq_ignore_ascii_case("release") {
        return false;
    }
    RELEASES.lock().unwrap_or_else(|e| e.into_inner()).push((link, w.collect::<Vec<_>>().join(" ")));
    true
}

/// rc124: `/room release` → the collection (one transaction) and the player's answer.
fn releases(
    store: Option<Res<Store>>,
    infos: Query<&crate::ClientInfo>,
    mut players: Query<(&PlayerId, &PlayerWorld, &Inventory, &mut Crafting, Option<&mut Persisted>)>,
    mut links: Query<&mut MessageSender<GatherResult>, With<ClientOf>>,
) {
    for (link, who) in std::mem::take(&mut *RELEASES.lock().unwrap_or_else(|e| e.into_inner())) {
        let Some(player) = infos.get(link).ok().and_then(|i| i.player) else { continue };
        let Ok((pid, world, inv, mut c, mut persisted)) = players.get_mut(player) else { continue };
        let r = if !c.is_ready() || persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
            Err("your character is still loading".into())
        } else {
            crate::gathering::beast_care_here(world, care_outside_room(), crate::plots::REQUIRE_ROOM.get()).and_then(|()| release(&mut c, &who))
        };
        let reply = match r {
            Ok(done) => {
                if let (Some(s), Some(p)) = (store.as_deref(), persisted.as_mut()) {
                    crate::persist::commit_craft(s, p, inv, done.reason, done.ops, |_| {});
                }
                c.mark_dirty();
                info!("vivarium: {:#x} {}", pid.0, done.text);
                GatherResult { ok: true, action: "release".into(), text: done.text, ..default() }
            }
            Err(why) => {
                info!("vivarium: release refused for {:#x}: {why}", pid.0);
                GatherResult { ok: false, action: "release".into(), text: why, ..default() }
            }
        };
        if let Ok(mut tx) = links.get_mut(link) {
            tx.send::<ReliableChannel>(reply);
        }
    }
}

/// HL's variation names, by `Creature::variant`.
const VARIANTS: [&str; 6] = ["Default", "Variation1", "Variation2", "Variation3", "Albino", "UniqueVariation1"];

fn variant_of(name: &str) -> u8 {
    VARIANTS.iter().position(|v| *v == name).unwrap_or(0) as u8
}

/// An offspring's variant from HL's `CreatureColorVariationBreeding` (`roll` in 0..1).
pub(crate) fn child_variant(cat: &CraftCatalog, a: u8, b: u8, roll: f64) -> u8 {
    let (na, nb) = (VARIANTS.get(a as usize).copied().unwrap_or("Default"), VARIANTS.get(b as usize).copied().unwrap_or("Default"));
    let rows: Vec<&(String, String, String, f64)> = cat.breeding.iter().filter(|r| (r.0 == na && r.1 == nb) || (r.0 == nb && r.1 == na)).collect();
    let total: f64 = rows.iter().map(|r| r.3.max(0.0)).sum();
    if total <= 0.0 {
        return a;
    }
    let mut x = roll * total;
    for r in &rows {
        x -= r.3.max(0.0);
        if x <= 0.0 {
            return variant_of(&r.2);
        }
    }
    rows.last().map_or(a, |r| variant_of(&r.2))
}

/// Pairs two adults of `species`.
pub(crate) fn breed(cat: &CraftCatalog, c: &mut Crafting, species: &str, roll: f64, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    if !rules.needs {
        return Err("breeding needs the Vivarium's care rules".into());
    }
    // Economy Stage F: a Beast Husbandry master breeds (`crafts::before_act`); the licence gate stays
    // for `OPENHL_CRAFT_MASTERY=0`.
    if !c.viv.licence && !crate::crafts::mastery_on() {
        return Err("breeding beasts needs a Beast-keeping licence".into());
    }
    let child = format!("{species}Offspring");
    if !cat.creatures.contains_key(&child) {
        return Err(format!("a {species} can't be bred"));
    }
    let slot = format!("breed:{species}");
    if c.jobs.contains_key(&slot) {
        return Err(format!("a {species} offspring is already on its way"));
    }
    let adults: Vec<&BeastRow> = c.beasts.iter().filter(|b| b.species == species).collect();
    if adults.len() < 2 {
        return Err(format!("breeding needs two adult {species}s"));
    }
    let variant = child_variant(cat, adults[0].variant, adults[1].variant, roll);
    can_keep(c, &child, rules)?;
    let job = JobRow { slot: slot.clone(), kind: "breed".into(), item: child.clone(), qty: variant as u32, started: now, ready_at: now + crate::gathering::timed(BREED_S.get() as i64), left: -1, fertilised: false };
    c.jobs.insert(slot, job.clone());
    Ok(Done::new("breed", format!("two {species}s are nurturing an offspring ({} s)", BREED_S.get() as i64), vec![], vec![], vec![CraftOp::PutJob(job)], "breed"))
}

/// Collects every beast's ready by-products (fed and brushed ones only, under the needs rules),
/// the dung they leave, and every offspring born.
pub(crate) fn collect(cat: &CraftCatalog, c: &mut Crafting, inv: &mut Inventory, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    let mut gained: HashMap<String, u32> = HashMap::new();
    let mut ops = vec![];
    let mut soonest: Option<i64> = None;
    let (mut hungry, mut unbrushed, mut dung, mut resting) = (0, 0, 0, 0);
    let shed = SHED.get().0;
    for b in &mut c.beasts {
        let Some(row) = cat.creatures.get(&b.species) else { continue };
        let Some(bp) = &row.byproduct else { continue };
        if b.byproduct_at > now {
            soonest = Some(soonest.map_or(b.byproduct_at, |s: i64| s.min(b.byproduct_at)));
            continue;
        }
        if rules.needs {
            if !fed(b) {
                hungry += 1;
                continue;
            }
            if b.brushed_until < b.byproduct_at {
                unbrushed += 1;
                continue;
            }
        }
        // Shed hair (`vivarium.shed`): fewer each collection of the day, then a rest until tomorrow.
        let shed_before = (b.shed_day, b.shed_count);
        let (qty, rest) = shed_collect(&shed, bp, row.harvest_count, b, now);
        if (b.shed_day, b.shed_count) != shed_before {
            // RC61 follow-ups: today's count goes with the collection (one transaction).
            ops.push(CraftOp::BeastShed { id: b.id, day: b.shed_day, count: b.shed_count });
        }
        if qty == 0 {
            // Already shed out today: rests until tomorrow; today's feed is kept for then.
            resting += 1;
            b.byproduct_at = next_day_start(now);
            b.fed_until = b.fed_until.max(b.byproduct_at);
            ops.push(if rules.needs { needs_op(b) } else { CraftOp::BeastByproductAt { id: b.id, at: b.byproduct_at } });
            continue;
        }
        if rules.needs {
            dung += 1;
        }
        *gained.entry(bp.clone()).or_default() += qty;
        b.byproduct_at = now + crate::gathering::timed(row.production_s);
        if rest {
            resting += 1;
            b.byproduct_at = b.byproduct_at.max(next_day_start(now));
        }
        ops.push(if rules.needs { needs_op(b) } else { CraftOp::BeastByproductAt { id: b.id, at: b.byproduct_at } });
    }
    if dung > 0 {
        c.viv.dung += dung;
        ops.push(CraftOp::SetVivarium(c.viv.clone()));
    }
    // Offspring born.
    let mut born = vec![];
    let ready: Vec<String> = c.jobs.iter().filter(|(_, j)| j.kind == "breed" && j.ready_at <= now).map(|(k, _)| k.clone()).collect();
    for slot in ready {
        let j = c.jobs.remove(&slot).unwrap_or_default();
        c.rng = c.rng.wrapping_add(1);
        // Shared store phase 3: a shared store's realms mint apart (`store::mint_id`).
        let id = if crate::store::realm::slot() == 0 { (now << 16) | (c.rng as i64 & 0xFFFF) } else { crate::store::mint_id(c.rng as u32) };
        let production = crate::gathering::timed(cat.creatures.get(&j.item).map_or(1500, |r| r.production_s));
        let mut row = BeastRow { id, species: j.item.clone(), variant: j.qty.min(255) as u8, captured_at: now, byproduct_at: now + production, ..Default::default() };
        arrive(&mut row);
        ops.push(CraftOp::DeleteJob(slot));
        ops.push(CraftOp::AddBeast { id, species: row.species.clone(), variant: row.variant, captured_at: now, byproduct_at: row.byproduct_at });
        ops.push(needs_op(&row));
        born.push(row.species.clone());
        c.beasts.push(row);
    }
    if gained.is_empty() && born.is_empty() {
        let mut why = vec![];
        if hungry > 0 {
            why.push(format!("{hungry} hungry"));
        }
        if unbrushed > 0 {
            why.push(format!("{unbrushed} want brushing"));
        }
        if resting > 0 {
            why.push(format!("{resting} shed out until tomorrow"));
        }
        return Err(match (why.is_empty(), soonest) {
            (false, _) => format!("no by-products: {}", why.join(", ")),
            (true, Some(t)) => format!("no by-products ready yet ({} s left)", t - now),
            (true, None) => "you have no beasts that make by-products".into(),
        });
    }
    let mut gained: Vec<ItemStack> = gained.into_iter().map(|(id, qty)| ItemStack { id, qty }).collect();
    gained.sort_by(|a, b| a.id.cmp(&b.id));
    for g in &gained {
        inv.add(&g.id, g.qty);
    }
    let mut text = format!("collected {}", gained.iter().map(|g| format!("{} x {}", g.qty, g.id)).collect::<Vec<_>>().join(", "));
    if !born.is_empty() {
        text.push_str(&format!("; born: {}", born.join(", ")));
    }
    if hungry + unbrushed > 0 {
        text.push_str(&format!(" ({hungry} hungry, {unbrushed} want brushing)"));
    }
    if resting > 0 {
        text.push_str(&format!("; {resting} shed out until tomorrow"));
    }
    Ok(Done::new("byproducts", text, gained, vec![], ops, "byproducts"))
}

pub(crate) fn owned(b: &BeastRow) -> OwnedBeast {
    OwnedBeast { id: b.id, species: b.species.clone(), variant: b.variant, captured_at: b.captured_at, byproduct_at: b.byproduct_at, fed_until: b.fed_until, brushed_until: b.brushed_until, biome: BIOMES.get().0.of(&b.species) }
}

pub(crate) fn info(c: &Crafting, rules: &HusbandryRules) -> VivariumInfo {
    let t = BIOMES.get().0;
    VivariumInfo {
        needs: rules.needs,
        licence: c.viv.licence,
        dung: c.viv.dung,
        pens: t.biomes.iter().map(|b| (b.clone(), pens_of(c, b), housed(c, b))).collect(),
        licence_above: LICENCE.get().0.above,
    }
}

// ---------------------------------------------------------------------------
// The poacher fence
// ---------------------------------------------------------------------------

/// Gathering → vivarium: a by-product sale to the fence.
#[derive(Message, Clone, Debug)]
pub struct FenceSale {
    pub player: Entity,
    pub item: String,
    pub qty: u32,
}

/// Where the fence deals: HL's poacher camps (camp spawners with `DW_Poacher_*` members), Bevy space.
#[derive(Resource, Default, Clone, Debug)]
pub struct FenceSpots(pub Vec<Vec3>);

impl FenceSpots {
    /// From the swept spawn volumes (`encounters.json`).
    pub fn from_volumes(volumes: &[hlassets::export::encounters::Dov], origin: [f32; 3]) -> Self {
        let mut v: Vec<Vec3> = vec![];
        for d in volumes.iter().filter(|d| !d.camp.is_empty() && d.items.iter().any(|i| i.name.starts_with("DW_Poacher"))) {
            let l = d.level.to_ascii_lowercase();
            if l.contains("dungeon") || l.contains("/missions/") || l.contains("_mission") {
                continue;
            }
            let c = d.center_ue;
            let p = Vec3::new((c[0] - origin[0] as f64) as f32, (c[2] - origin[2] as f64) as f32, (c[1] - origin[1] as f64) as f32) * 0.01;
            if v.iter().all(|q| q.distance(p) > 60.0) {
                v.push(p);
            }
        }
        FenceSpots(v)
    }
}

/// The fence's day (server-wide budget), kept in `world_state` so a restart doesn't refill it.
#[derive(Resource, Default, Debug)]
pub struct FenceBook {
    pub day: i64,
    pub paid: u32,
    /// Economy integrity: galleons paid to each account today.
    pub by_account: HashMap<i64, u32>,
    loaded: bool,
    /// Shared store phase 3: sales waiting for the day's pot (`pots` `fence:<day>`, shared by every realm),
    /// and a reload of the book after a refused draw.
    asked: Vec<(FenceSale, FenceDeal, u32, i64, Mutex<mpsc::Receiver<anyhow::Result<Option<(i64, i64)>>>>)>,
    pot_reload: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(i64, i64)>>>>>,
}

/// Shared store phase 3: the fence's day budget, shared by every realm.
pub fn fence_pot_key(day: i64) -> String {
    format!("fence:{day}")
}

/// Economy integrity (RC61, before the shared pots): `<day>;<account>:<g>,...` (each account's share of the
/// day); read once to seed the day's pot.
const FENCE_ACCOUNTS_KEY: &str = "economy.fence_accounts";

impl FenceBook {
    fn roll_day(&mut self, now: i64) {
        let d = crate::economy::day_of(now);
        if d != self.day {
            self.day = d;
            self.paid = 0;
            self.by_account.clear();
        }
    }

    pub fn left(&mut self, now: i64) -> u32 {
        self.roll_day(now);
        FENCE.get().0.budget_daily.saturating_sub(self.paid)
    }

    /// Economy integrity: what the fence may still pay `account` now: the part of the day's budget
    /// opened so far (`tranches`), and the account's share of the day (`OPENHL_FENCE_LIVING=0`:
    /// [`FenceBook::left`]).
    pub fn left_for(&mut self, account: i64, now: i64) -> u32 {
        let left = self.left(now);
        if !fence_living() {
            return left;
        }
        let t = FENCE.get().0;
        let open = crate::economy::released(t.budget_daily, now, t.tranches).saturating_sub(self.paid);
        let cap = (t.budget_daily as f32 * t.account_share.clamp(0.0, 1.0)).ceil() as u32;
        // Fun pass 2: the account's share follows the day (`economy::paced`).
        let share = crate::economy::paced_now(cap, now, t.tranches).saturating_sub(self.by_account.get(&account).copied().unwrap_or(0));
        left.min(open).min(share)
    }

    /// What `account` could still take today once the whole day has opened (its unpaced share).
    pub fn share_left(&self, account: i64) -> u32 {
        let t = FENCE.get().0;
        ((t.budget_daily as f32 * t.account_share.clamp(0.0, 1.0)).ceil() as u32).saturating_sub(self.by_account.get(&account).copied().unwrap_or(0))
    }

    pub fn note(&mut self, account: i64, paid: u32) {
        self.paid += paid;
        *self.by_account.entry(account).or_default() += paid;
    }

    /// Shared store phase 3: the caps a draw on the day's pot is held to now, as [`FenceBook::left_for`]
    /// reckons them: (the budget opened so far, the account's paced share).
    pub fn caps(&self, now: i64) -> (i64, i64) {
        let t = FENCE.get().0;
        if !fence_living() {
            return (t.budget_daily as i64, i64::MAX);
        }
        let cap = (t.budget_daily as f32 * t.account_share.clamp(0.0, 1.0)).ceil() as u32;
        (crate::economy::released(t.budget_daily, now, t.tranches).min(t.budget_daily) as i64, crate::economy::paced_now(cap, now, t.tranches) as i64)
    }

    /// The day's pot as stored: (account, paid), the total under account 0.
    fn set_pot(&mut self, day: i64, rows: &[(i64, i64)]) {
        let g = |v: i64| v.clamp(0, u32::MAX as i64) as u32;
        self.day = day;
        self.paid = rows.iter().find(|r| r.0 == 0).map_or(0, |r| g(r.1));
        self.by_account = rows.iter().filter(|r| r.0 != 0).map(|r| (r.0, g(r.1))).collect();
    }

    fn parse_accounts(&mut self, s: &str) {
        let Some((d, rest)) = s.split_once(';') else { return };
        if d.parse::<i64>().ok() != Some(self.day) {
            return;
        }
        self.by_account = rest.split(',').filter_map(|e| e.split_once(':')).filter_map(|(a, g)| Some((a.parse().ok()?, g.parse().ok()?))).collect();
    }
}

/// A Dark flag (progression.md §5.2): its consequences live in `crate::conduct` (economy integrity).
pub use crate::conduct::DarkFlag;

/// What one fence sale does (pure): units sold, galleons paid, caught?
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FenceDeal {
    pub sold: u32,
    pub paid: u32,
    pub caught: bool,
    pub fine: u32,
}

/// Prices a sale against the day's budget and rolls the patrol (`roll` in 0..1).
pub fn fence_deal(unit_price: u32, qty: u32, carried: u32, budget_left: u32, year: u8, roll: f64) -> Result<FenceDeal, String> {
    fence_deal_at(fence_unit(unit_price, None), qty, carried, budget_left, year, roll)
}

/// [`fence_deal`] at a final unit price (`fence_unit`).
pub fn fence_deal_at(unit: u32, qty: u32, carried: u32, budget_left: u32, year: u8, roll: f64) -> Result<FenceDeal, String> {
    let t = FENCE.get().0;
    let unit = unit.max(1);
    let want = qty.min(carried);
    if want == 0 {
        return Err("you carry none of that".into());
    }
    let sold = want.min(budget_left / unit);
    if sold == 0 {
        return Err("\"No more gold today. Come back tomorrow.\"".into());
    }
    let caught = roll < t.patrol_chance as f64;
    Ok(FenceDeal { sold, paid: sold * unit, caught, fine: if caught { t.fine_per_year * year.max(1) as u32 } else { 0 } })
}

#[derive(Resource)]
struct FenceLoad(Mutex<mpsc::Receiver<Result<Vec<(i64, i64)>, String>>>);

fn start_fence_load(mut commands: Commands, store: Option<Res<Store>>, mut book: ResMut<FenceBook>) {
    match store.as_deref() {
        // Shared store phase 3: the day's book is the shared pot (seeded once from RC61's `world_state` book).
        Some(s) => commands.insert_resource(FenceLoad(Mutex::new(s.call(|r| {
            let day = crate::economy::day_of(crate::store::now());
            let key = fence_pot_key(day);
            let mut pot = r.load_pot(&key).map_err(|e| format!("{e:#}"))?;
            if pot.is_empty() {
                let rows = r.world_state().map_err(|e| format!("{e:#}"))?;
                let mut old = FenceBook { day, ..Default::default() };
                if let Some((_, v)) = rows.iter().find(|(k, _)| k == FENCE_ACCOUNTS_KEY) {
                    old.parse_accounts(v);
                }
                for (a, g) in old.by_account {
                    r.draw_pot(&key, a, g as i64, i64::MAX, i64::MAX).map_err(|e| format!("{e:#}"))?;
                }
                pot = r.load_pot(&key).map_err(|e| format!("{e:#}"))?;
            }
            Ok(pot)
        })))),
        None => book.loaded = true,
    }
}

fn poll_fence_load(mut commands: Commands, load: Option<Res<FenceLoad>>, mut book: ResMut<FenceBook>) {
    let Some(load) = load else { return };
    let got = load.0.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
    match got {
        Ok(Ok(rows)) => {
            book.set_pot(crate::economy::day_of(crate::store::now()), &rows);
            book.loaded = true;
        }
        Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => book.loaded = true,
        Err(mpsc::TryRecvError::Empty) => return,
    }
    commands.remove_resource::<FenceLoad>();
}

/// Fence sales: validated at a poacher camp, paid from the day's budget, one transaction with the
/// patrol's fine and house points.
fn fence_sales(
    mut commands: Commands,
    mut sales: MessageReader<FenceSale>,
    rules: Res<HusbandryRules>,
    spots: Res<FenceSpots>,
    cat: Res<CraftCatalog>,
    items: Option<Res<ItemCatalog>>,
    store: Option<Res<Store>>,
    mut book: ResMut<FenceBook>,
    mut ledger: Option<ResMut<crate::school::house::HouseLedger>>,
    mut players: Query<(&ServerPlayer, &PlayerId, &Position, &PlayerWorld, &mut Inventory, Option<&mut Persisted>, Option<&mut crate::school::Student>, &Crafting)>,
    mut links: Query<(&mut MessageSender<GatherResult>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut seq: Local<u64>,
    // Economy integrity: the Exchange's price history (the fence's living prices).
    market: Option<Res<crate::economy::exchange::Market>>,
    (vendors, shops): (Option<Res<crate::inventory::VendorCatalogRes>>, Option<Res<crate::economy::stock::ShopStock>>),
) {
    // Shared store phase 3: the day's pot answered these sales (paid now), or refused them.
    let mut answered = vec![];
    for (s, deal, unit, account, rx) in std::mem::take(&mut book.asked) {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => book.asked.push((s, deal, unit, account, rx)),
            got => {
                let got = got.ok().and_then(|r| r.map_err(|e| error!("store: the fence's draw failed: {e:#}")).ok()).flatten();
                answered.push((s, Some((deal, unit, account, got))));
            }
        }
    }
    if let Some(rx) = book.pot_reload.take() {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => book.pot_reload = Some(rx),
            Ok(Ok(rows)) => book.set_pot(crate::economy::day_of(crate::store::now()), &rows),
            other => warn!("vivarium: reloading the fence's book failed ({:?})", other.err()),
        }
    }
    let fresh: Vec<(FenceSale, Option<(FenceDeal, u32, i64, Option<(i64, i64)>)>)> = sales.read().map(|s| (s.clone(), None)).collect();
    for (s, answer) in fresh.into_iter().chain(answered) {
        let Ok((sp, pid, pos, world, mut inv, mut persisted, mut student, c)) = players.get_mut(s.player) else {
            if let (Some((deal, _, account, Some(_))), Some(st)) = (&answer, store.as_deref()) {
                let (key, a, g) = (fence_pot_key(crate::economy::day_of(crate::store::now())), *account, deal.paid as i64);
                st.save("fence draw given back", move |r| r.draw_pot(&key, a, -g, 0, 0).map(|_| ()));
            }
            continue;
        };
        let now = crate::store::now();
        let account = crate::economy::account_key(persisted.as_deref(), pid.0);
        let t = FENCE.get().0;
        let drawn = answer.is_some();
        let result = if let Some((mut deal, unit, account, got)) = answer {
            match got {
                None => {
                    if let Some(st) = store.as_deref() {
                        let key = fence_pot_key(crate::economy::day_of(now));
                        book.pot_reload = Some(Mutex::new(st.call(move |r| r.load_pot(&key))));
                    }
                    Err("\"Another buyer had the last of my gold. Come back later.\"".to_owned())
                }
                Some((total, mine)) => {
                    book.paid = total.clamp(0, u32::MAX as i64) as u32;
                    book.by_account.insert(account, mine.clamp(0, u32::MAX as i64) as u32);
                    // Units sold meanwhile: what isn't carried any more goes back to the pot.
                    let n = deal.sold.min(inv.qty(&s.item));
                    if n < deal.sold
                        && let Some(st) = store.as_deref()
                    {
                        let (key, g) = (fence_pot_key(crate::economy::day_of(now)), ((deal.sold - n) * unit) as i64);
                        st.save("fence draw given back", move |r| r.draw_pot(&key, account, -g, 0, 0).map(|_| ()));
                    }
                    deal.sold = n;
                    deal.paid = n * unit;
                    if n == 0 { Err("you carry none of that".to_owned()) } else { Ok((deal, unit)) }
                }
            }
        } else {
            (|| -> Result<(FenceDeal, u32), String> {
            if !rules.fence {
                return Err("there is no fence here".into());
            }
            if !book.loaded {
                return Err("the fence isn't open yet".into());
            }
            if !crate::dungeons::in_overland(world) || !spots.0.iter().any(|p| p.distance(pos.0) <= t.reach_m) {
                return Err("the fence deals only at a poacher camp".into());
            }
            if !cat.byproducts().contains(s.item.as_str()) {
                return Err("the fence only buys beast by-products".into());
            }
            // Contraband pass: Unicorn and Thestral hair go only to the night smuggler (`crate::contraband`).
            if crate::contraband::smuggler_only(&s.item) {
                return Err("\"Not that. Take it to the Hog's Head alley after dark.\"".into());
            }
            if persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
                return Err("your character is still loading".into());
            }
            let shop = items.as_deref().map_or(2, |i| i.buy_price(&s.item));
            // Economy integrity: priced off the Exchange, the day's budget spread across the day and
            // the accounts (`OPENHL_FENCE_LIVING=0`: the static price, first come).
            let (unit, left) = if fence_living() {
                let v = crate::economy::living_value(market.as_deref(), &s.item, shop, now, t.min_trades, t.no_history_frac);
                (fence_unit(shop, Some(v)), book.left_for(account, now))
            } else {
                (fence_unit(shop, None), book.left(now))
            };
            // Never more than the cheapest shop asks for it now (`vivarium.fence.now_cap`): no buy-and-fence loop.
            let cheapest = vendors.as_deref().and_then(|v| v.cheapest_now(&s.item, shops.as_deref()));
            let unit = crate::economy::stock::resale_cap(unit, cheapest, t.now_cap);
            *seq = seq.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let roll = ((pid.0 ^ *seq ^ now as u64).wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64;
            let year = student.as_deref().filter(|s| s.loaded).map_or(c.year(), |s| s.year);
            if left < unit && fence_living() && book.left(now) >= unit {
                // Fun pass 2: a paced share still has more for this account later in the day.
                let opened = crate::economy::released(t.budget_daily, now, t.tranches).saturating_sub(book.paid) >= unit && book.share_left(account) < unit;
                return Err(if opened {
                    "\"That's all I'll take from you today.\"".to_owned()
                } else {
                    format!("\"Come back after {}. I don't carry that much gold.\"", crate::economy::next_release(now, t.tranches))
                });
            }
            Ok((fence_deal_at(unit, s.qty, inv.qty(&s.item), left, year, roll)?, unit))
            })()
        };
        let (ok, text, gained, lost) = match result {
            Err(why) => (false, why, vec![], vec![]),
            Ok((deal, unit)) if !drawn && store.is_some() => {
                // Shared store phase 3: the galleons come out of the day's pot first (every realm draws on it).
                let (cap_total, cap_account) = book.caps(now);
                let (key, g) = (fence_pot_key(crate::economy::day_of(now)), deal.paid as i64);
                if let Some(st) = store.as_deref() {
                    let rx = st.call(move |r| r.draw_pot(&key, account, g, cap_total, cap_account));
                    book.asked.push((s.clone(), deal, unit, account, Mutex::new(rx)));
                }
                continue;
            }
            Ok((deal, _)) => {
                inv.take(&s.item, deal.sold);
                crate::economy::credit(&mut inv, deal.paid, crate::economy::Reason::Kind("fence"));
                if !drawn {
                    book.note(account, deal.paid);
                }
                let mut text = format!("the fence paid {} g for {} x {}", deal.paid, deal.sold, s.item);
                let mut fined = 0;
                if deal.caught {
                    fined = crate::economy::debit_upto(&mut inv, deal.fine, crate::economy::Reason::Fine);
                    // Economy integrity: the flag survives a relog and has teeth (`crate::conduct`).
                    crate::conduct::mark_dark(&mut commands, s.player, now + t.dark_s, persisted.as_deref().map(|p| p.character_id), store.as_deref());
                    text.push_str(&format!(". A Ministry patrol! Fined {fined} g, -{} points, and marked Dark for {} min", t.house_points, t.dark_s / 60));
                }
                // One transaction: the sale, the fine and the house points.
                let inv_change = persisted.as_mut().and_then(|p| crate::persist::take_inventory_change(p, &inv, "fence"));
                let mut ops = vec![];
                if deal.caught
                    && let (Some(st), Some(l)) = (student.as_deref_mut(), ledger.as_deref_mut())
                {
                    let cid = st.ids.map_or(0, |i| i.1);
                    ops.push(l.award(st, -t.house_points, "caught selling to a poacher", "Ministry patrol", format!("poach:{cid}:{now}:{}", *seq & 0xFFFF)));
                }
                match student.as_deref() {
                    Some(st) if st.ids.is_some() => crate::school::commit(store.as_deref(), st, inv_change, ops),
                    _ => {
                        if let (Some(s), Some(p), Some((snap, audit))) = (store.as_deref(), persisted.as_deref(), inv_change) {
                            let (a, ch) = (p.account_id, p.character_id);
                            let side = crate::store::nodes::InvCommit { account: a, character: ch, snap, audit };
                            s.save("fence", move |r| r.commit_inventories(std::slice::from_ref(&side), now));
                        }
                    }
                }
                info!("vivarium: {:#x} sold {} x {} to the fence for {} g{}", pid.0, deal.sold, s.item, deal.paid, if deal.caught { format!(" — caught, fined {fined} g") } else { String::new() });
                (true, text, vec![], vec![ItemStack { id: s.item.clone(), qty: deal.sold }])
            }
        };
        if let Ok((mut r, mut i)) = links.get_mut(sp.link) {
            r.send::<ReliableChannel>(GatherResult { ok, action: "fence".into(), text, gained, lost });
            if ok {
                i.send::<ReliableChannel>(inv.sync());
            }
        }
    }
}

/// Dark flags run out.
fn expire_dark(mut commands: Commands, time: Res<Time<Real>>, mut next: Local<f32>, q: Query<(Entity, &DarkFlag)>) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 5.0;
    let now = crate::store::now();
    for (e, f) in &q {
        if f.until <= now {
            commands.entity(e).remove::<DarkFlag>();
        }
    }
}

// ---------------------------------------------------------------------------
// Poacher raids: the den lock
// ---------------------------------------------------------------------------

/// Dens a poacher raid holds (read by `beasts.rs`): inside `radius` of `center`, a capture is refused
/// and an emptied den refills after `refill_s`. When the camp is cleared they refill at once
/// (`released` bumps; `beasts.rs` zeroes those dens' timers).
#[derive(Resource, Default, Clone, Debug)]
pub struct DenLock {
    pub center: Option<Vec3>,
    pub radius: f32,
    pub refill_s: f32,
    /// Bumped when a cleared camp frees its dens; `last` is where.
    pub released: u32,
    pub last: Option<(Vec3, f32)>,
}

impl DenLock {
    /// Is a den at `p` held by a raid?
    pub fn holds(&self, p: Vec3) -> bool {
        self.center.is_some_and(|c| c.with_y(0.0).distance(p.with_y(0.0)) <= self.radius)
    }

    /// A den at `p` emptied now refills after this (s).
    pub fn refill_s(&self, p: Vec3, normal: f32) -> f32 {
        if self.holds(p) { self.refill_s.max(normal) } else { normal }
    }
}

/// The raid's side of the happening: picks a den cluster, pitches the camp (HL poachers through the
/// enemies console, `/spawn ... at:`), holds its dens, frees them when the school's goal is reached.
pub(crate) fn raid_tick(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    rules: Res<HusbandryRules>,
    beasts: Option<Res<crate::beasts::Beasts>>,
    happen: Option<ResMut<crate::quests::happenings::Happenings>>,
    mut lock: ResMut<DenLock>,
    mut enemy: Option<ResMut<crate::enemies::EnemyCommands>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(mut happen) = happen else { return };
    let raid = happen.current.as_ref().filter(|r| r.kind == crate::quests::happenings::Kind::PoacherRaid).map(|r| (r.paid, r.at));
    match raid {
        Some((false, None)) if rules.raids => {
            let dens = beasts.as_deref().map(|b| b.den_centers()).unwrap_or_default();
            if dens.is_empty() {
                return;
            }
            let (species, center) = dens[happen.turn % dens.len()];
            let t = RAID.get().0;
            *lock = DenLock { center: Some(center), radius: t.radius_m, refill_s: t.refill_s, released: lock.released, last: lock.last };
            if let Some(r) = happen.current.as_mut() {
                r.at = Some(center);
            }
            happen.dirty = true;
            // The camp: 20 m off the den, HL's poachers (one-off groups that never respawn).
            let camp = center + Vec3::new(20.0, 0.0, 0.0);
            if let Some(e) = enemy.as_deref_mut() {
                for (id, n) in &t.camp {
                    e.0.push(format!("/spawn {id} {n} at:{:.1},{:.1},{:.1}", camp.x, camp.y, camp.z));
                }
            }
            info!("vivarium: poacher raid by the {species} den at ({:.0}, {:.0}, {:.0}); its dens are held", center.x, center.y, center.z);
        }
        // Cleared (goal reached) or over: free the dens (at once when cleared).
        Some((true, _)) | None if lock.center.is_some() => {
            let cleared = raid.is_some();
            let freed = lock.center.take().map(|c| (c, lock.radius));
            if cleared {
                lock.released = lock.released.wrapping_add(1);
                lock.last = freed;
            }
            info!("vivarium: the poacher camp is {}; its dens are free", if cleared { "cleared" } else { "gone" });
        }
        _ => {}
    }
}

static CMDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console lines for this module (`/vivarium ...`, forwarded by main's console).
pub fn push_command(line: String) {
    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// `/vivarium give <player> <species>` (an operator's beast: it arrives fed and brushed, audited as
/// `admin`), `/vivarium release <player> <beast>` (rc124: as their `/room release`), `/vivarium fence` (the
/// fence's day), `/vivarium raid` (the den lock).
fn console(
    cat: Res<CraftCatalog>,
    store: Option<Res<Store>>,
    mut book: ResMut<FenceBook>,
    lock: Res<DenLock>,
    spots: Res<FenceSpots>,
    mut players: Query<(&shared::net::PlayerName, &mut Inventory, &mut Crafting, Option<&mut Persisted>)>,
    links: Query<(&shared::net::PlayerName, &ServerPlayer)>,
) {
    let lines = std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner()));
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.get(1).copied(), w.get(2).copied(), w.get(3).copied()) {
            (Some("give"), Some(who), Some(species)) => {
                let Some((_, mut inv, mut c, mut persisted)) = players.iter_mut().find(|p| p.0.0.eq_ignore_ascii_case(who)) else {
                    println!("/vivarium give: no player {who}");
                    continue;
                };
                let Some(row) = cat.creatures.get(species).filter(|r| r.byproduct.is_some()) else {
                    println!("/vivarium give: {species} is not a beast that makes by-products");
                    continue;
                };
                let now = crate::store::now();
                c.rng = c.rng.wrapping_add(1);
                // Shared store phase 3: a shared store's realms mint apart (`store::mint_id`).
        let id = if crate::store::realm::slot() == 0 { (now << 16) | (c.rng as i64 & 0xFFFF) } else { crate::store::mint_id(c.rng as u32) };
                let mut b = BeastRow { id, species: species.to_owned(), captured_at: now, byproduct_at: now + crate::gathering::timed(row.production_s), ..Default::default() };
                arrive(&mut b);
                let ops = vec![
                    CraftOp::AddBeast { id, species: b.species.clone(), variant: 0, captured_at: now, byproduct_at: b.byproduct_at },
                    CraftOp::BeastNeeds { id, byproduct_at: b.byproduct_at, fed_until: b.fed_until, brushed_until: b.brushed_until },
                ];
                c.beasts.push(b);
                c.mark_dirty();
                // As with a capture: HL's petting brush comes with the first beast.
                if inv.qty(BRUSH) == 0 {
                    inv.add(BRUSH, 1);
                }
                if let (Some(s), Some(p)) = (store.as_deref(), persisted.as_mut()) {
                    crate::persist::commit_craft(s, p, &inv, "admin", ops, |_| {});
                }
                println!("/vivarium give: {who} keeps a {species} ({} beasts)", c.beasts.len());
            }
            (Some("fence"), ..) => {
                let left = book.left(crate::store::now());
                println!("/vivarium fence: {} camp(s); paid {} g today (day {}), {left} g left", spots.0.len(), book.paid, book.day);
            }
            (Some("raid"), ..) => println!("/vivarium raid: {:?}", lock.center.map(|c| (c, lock.radius, lock.refill_s))),
            // rc124: as if the player typed `/room release <beast>` (same reach and store rules).
            (Some("release"), Some(who), _) => match links.iter().find(|p| p.0.0.eq_ignore_ascii_case(who)) {
                Some((_, sp)) if intercept(sp.link, &format!("/room release {}", w[3..].join(" "))) => println!("/vivarium release: {who}: {}", w[3..].join(" ")),
                Some(_) => println!("/vivarium release: off (vivarium.care_outside_room false)"),
                None => println!("/vivarium release: no player {who}"),
            },
            _ => println!("usage: /vivarium give <player> <species> | release <player> <beast> | fence | raid"),
        }
    }
}

/// Keeps [`Crafting::year`] (licence, Hopping Pot) in step with the school record.
fn track_year(mut q: Query<(&crate::school::Student, &mut Crafting), Changed<crate::school::Student>>) {
    for (s, mut c) in &mut q {
        if s.loaded && c.year != s.year {
            c.year = s.year;
        }
    }
}

pub struct VivariumPlugin;

impl Plugin for VivariumPlugin {
    fn build(&self, app: &mut App) {
        let rules = app.world().get_resource::<HusbandryRules>().copied().unwrap_or_else(HusbandryRules::env);
        info!(
            "vivarium: economy Stage C — seed harvests {}, plots {}, needs {}, fence {}, raids {}",
            rules.seed_harvests, rules.plots, rules.needs, rules.fence, rules.raids
        );
        app.insert_resource(rules)
            .init_resource::<FenceSpots>()
            .init_resource::<FenceBook>()
            .init_resource::<DenLock>()
            .add_message::<FenceSale>()
            .add_systems(Startup, start_fence_load)
            .add_systems(Update, (poll_fence_load, track_year, fence_sales, expire_dark, raid_tick, console, releases).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gathering::CreatureRow;

    fn cat() -> CraftCatalog {
        let mut cat = CraftCatalog::default();
        for s in ["Mooncalf", "MooncalfOffspring"] {
            cat.creatures.insert(s.into(), CreatureRow { byproduct: Some("Mooncalf_Byproduct".into()), harvest_count: 5, production_s: 1500, ..Default::default() });
        }
        cat.breeding.push(("Default".into(), "Albino".into(), "Albino".into(), 25.0));
        cat.breeding.push(("Default".into(), "Albino".into(), "Default".into(), 75.0));
        cat
    }

    fn beast(id: i64, at: i64) -> BeastRow {
        let mut b = BeastRow { id, species: "Mooncalf".into(), captured_at: 0, byproduct_at: at, ..Default::default() };
        arrive(&mut b);
        b
    }

    /// Shed hair (`vivarium.shed`): a Unicorn gives 3, then 1 hair on its first collections of a UTC
    /// day, then rests until the next day; a Mooncalf isn't affected; the next day starts over;
    /// `full_per_day` 0 is HL's rate.
    #[test]
    fn unicorn_hair_is_shed_a_few_times_a_day() {
        let t = ShedTable::default();
        assert_eq!((0..4).map(|k| t.yield_at(3, k)).collect::<Vec<_>>(), vec![3, 1, 0, 0]);
        assert_eq!(t.per_day(3), 4);
        let two = ShedTable { full_per_day: 2, ..t.clone() };
        assert_eq!((two.yield_at(3, 1), two.yield_at(3, 2), two.per_day(3)), (3, 1, 7));
        let off = ShedTable { full_per_day: 0, ..t.clone() };
        assert!(!off.sheds("Unicorn_Byproduct") && off.yield_at(3, 40) == 3);
        let mut cat = cat();
        cat.creatures.insert("Unicorn".into(), CreatureRow { byproduct: Some("Unicorn_Byproduct".into()), harvest_count: 3, production_s: 1500, ..Default::default() });
        let rules = HusbandryRules::default();
        let day0 = 20_000 * 86_400;
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        inv.add(BRUSH, 1);
        inv.add("CreatureFeed", 10);
        let mut u = BeastRow { id: 7_001, species: "Unicorn".into(), byproduct_at: day0 + 3600, ..Default::default() };
        arrive(&mut u);
        c.beasts.push(u);
        c.beasts.push(beast(7_002, day0 + 3600));
        brush(&mut c, &inv, 0, &rules, day0 + 3000).unwrap();
        let mut now = day0 + 3600;
        let mut got = vec![];
        for _ in 0..2 {
            let d = collect(&cat, &mut c, &mut inv, &rules, now).unwrap();
            got.push(d.gained.iter().find(|g| g.id == "Unicorn_Byproduct").map_or(0, |g| g.qty));
            assert!(d.gained.iter().any(|g| g.id == "Mooncalf_Byproduct" && g.qty == 5), "a Mooncalf sheds nothing: HL's 5 every cycle");
            feed(&cat, &mut c, &mut inv, 0, &rules, now).ok();
            now += 1500;
        }
        assert_eq!(got, vec![3, 1]);
        let uni = c.beasts.iter().find(|b| b.species == "Unicorn").unwrap();
        assert_eq!(uni.byproduct_at, day0 + 86_400, "shed out: rests until the next UTC day");
        let e = collect(&cat, &mut c, &mut inv, &rules, day0 + 50_000).map(|d| d.gained);
        assert!(e.as_ref().map_or(true, |g| !g.iter().any(|g| g.id == "Unicorn_Byproduct")), "no more hair today: {e:?}");
        // The next day: brushed again, fed, the full count again.
        brush(&mut c, &inv, 0, &rules, day0 + 86_000).unwrap();
        feed(&cat, &mut c, &mut inv, 0, &rules, day0 + 86_000).ok();
        let d = collect(&cat, &mut c, &mut inv, &rules, day0 + 86_400 + 10).unwrap();
        assert!(d.gained.iter().any(|g| g.id == "Unicorn_Byproduct" && g.qty == 3), "{:?}", d.gained);
    }

    /// RC61 follow-ups: today's shed count rides on the beast's row and is written with the
    /// collection, so a restart (the row reloaded from the store) gives 1, not a fresh 3; with
    /// `OPENHL_SHED_PERSIST=0` the in-memory count is lost and the restart grants the extra hair.
    #[test]
    fn shed_count_survives_a_restart() {
        let t = ShedTable::default();
        let day0 = 20_000 * 86_400;
        let mut u = BeastRow { id: 7_101, species: "Unicorn".into(), ..Default::default() };
        assert_eq!(shed_collect_with(&t, "Unicorn_Byproduct", 3, &mut u, day0 + 10, true), (3, false));
        assert_eq!((u.shed_day, u.shed_count), (20_000, 1), "on the row");
        // A restart: the row as the store kept it.
        let mut reloaded = u.clone();
        assert_eq!(shed_collect_with(&t, "Unicorn_Byproduct", 3, &mut reloaded, day0 + 2000, true), (1, true), "the second collection of the day");
        assert_eq!(shed_collect_with(&t, "Unicorn_Byproduct", 3, &mut reloaded, day0 + 86_400 + 5, true), (3, false), "a new UTC day");
        // The collection's ops carry the count.
        let mut cat = cat();
        cat.creatures.insert("Unicorn".into(), CreatureRow { byproduct: Some("Unicorn_Byproduct".into()), harvest_count: 3, production_s: 1500, ..Default::default() });
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        c.beasts.push(BeastRow { id: 7_102, species: "Unicorn".into(), byproduct_at: day0, ..Default::default() });
        let d = collect(&cat, &mut c, &mut inv, &HusbandryRules { needs: false, ..Default::default() }, day0 + 1).unwrap();
        if shed_persist() {
            assert!(d.ops.contains(&CraftOp::BeastShed { id: 7_102, day: 20_000, count: 1 }), "{:?}", d.ops);
        }
        // The RC61 behaviour (`OPENHL_SHED_PERSIST=0`): a restart empties the map: 3 again.
        let mut m = BeastRow { id: 7_103, species: "Unicorn".into(), ..Default::default() };
        assert_eq!(shed_collect_with(&t, "Unicorn_Byproduct", 3, &mut m, day0 + 10, false).0, 3);
        assert_eq!((m.shed_day, m.shed_count), (0, 0), "nothing on the row");
        SHED_DAY.lock().unwrap().as_mut().map(|g| g.remove(&7_103));
        assert_eq!(shed_collect_with(&t, "Unicorn_Byproduct", 3, &mut m, day0 + 2000, false).0, 3, "RC61: a restart's extra hair");
    }

    /// Beast-loop pass: a keeper carrying both feeds feeds Mallowsweet first and keeps Penny's Creature Feed for when it
    /// runs out; Penny's is a dearer fallback (10 g against a grower's ~3 g Mallowsweet, the 2 g floor before) and an
    /// account buys at most `vivarium.npc_feed_daily` a day, whatever it already carries (old stock still feeds).
    #[test]
    fn mallowsweet_is_the_feed_and_pennys_a_fallback() {
        assert_eq!(FEED_ITEMS.get(), ["Mallowsweet_Byproduct", NPC_FEED], "Mallowsweet first");
        assert_eq!((NPC_FEED_PRICE.get(), NPC_FEED_DAILY.get()), (10, 10));
        let cat = cat();
        let rules = HusbandryRules::default();
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        c.beasts.extend([beast(1, 1500), beast(2, 1500)]);
        inv.add("Mallowsweet_Byproduct", 1);
        inv.add(NPC_FEED, 3);
        collect(&cat, &mut c, &mut inv, &rules, 1500).unwrap();
        assert_eq!(feed(&cat, &mut c, &mut inv, 1, &rules, 1500).unwrap().lost, [ItemStack { id: "Mallowsweet_Byproduct".into(), qty: 1 }], "the Mallowsweet first");
        assert_eq!(feed(&cat, &mut c, &mut inv, 0, &rules, 1500).unwrap().lost, [ItemStack { id: NPC_FEED.into(), qty: 1 }], "then Penny's");
        assert_eq!(feed(&cat, &mut c, &mut inv, 0, &rules, 1500).unwrap_err(), "nobody is hungry");
        assert_eq!((inv.qty("Mallowsweet_Byproduct"), inv.qty(NPC_FEED)), (0, 2));
        // Penny's daily limit, per account.
        assert_eq!(feed_refusal(10, 0, 10), None);
        assert_eq!(feed_refusal(4, 6, 10), None);
        assert_eq!(feed_refusal(5, 6, 10).as_deref(), Some("only 4 more Creature Feed today"));
        assert!(feed_refusal(1, 10, 10).is_some_and(|w| w.contains("Mallowsweet")), "spent: Mallowsweet until tomorrow");
        assert_eq!(feed_refusal(500, 9_999, 0), None, "0: no limit");
    }

    /// The proof's second line (economy.md §10 Stage C): an unfed beast yields its first cycle,
    /// then stops; feeding starts a fresh cycle; the escape yields regardless.
    #[test]
    fn an_unfed_beast_stops_after_one_cycle() {
        let cat = cat();
        let rules = HusbandryRules::default();
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        inv.add(BRUSH, 1);
        c.beasts.push(beast(1, 1500));
        // Cycle 1: arrived fed and brushed.
        let d = collect(&cat, &mut c, &mut inv, &rules, 1500).unwrap();
        assert_eq!(d.gained, vec![ItemStack { id: "Mooncalf_Byproduct".into(), qty: 5 }]);
        assert_eq!(c.viv.dung, 1);
        // Cycle 2: nobody fed it.
        let e = collect(&cat, &mut c, &mut inv, &rules, 3000).unwrap_err();
        assert!(e.contains("hungry"), "{e}");
        let e = collect(&cat, &mut c, &mut inv, &rules, 9000).unwrap_err();
        assert!(e.contains("hungry"), "stopped, however long: {e}");
        assert_eq!(inv.qty("Mooncalf_Byproduct"), 5);
        // Fed late: a fresh cycle from now (no banked cycles), but the brushing ran out too.
        inv.add("CreatureFeed", 1);
        feed(&cat, &mut c, &mut inv, 0, &rules, 9000).unwrap();
        assert_eq!(c.beasts[0].byproduct_at, 10_500);
        assert!(feed(&cat, &mut c, &mut inv, 0, &rules, 9000).is_err(), "not hungry");
        brush(&mut c, &inv, 0, &rules, 9000).unwrap();
        collect(&cat, &mut c, &mut inv, &rules, 10_500).unwrap();
        assert_eq!((inv.qty("Mooncalf_Byproduct"), c.viv.dung), (10, 2));
        // Mallowsweet is HL's other feed.
        inv.add("Mallowsweet_Byproduct", 1);
        feed(&cat, &mut c, &mut inv, 1, &rules, 10_600).unwrap();
        assert_eq!(inv.qty("Mallowsweet_Byproduct"), 0);
        // OPENHL_VIVARIUM_NEEDS=0: by-products whatever happens, no dung.
        let mut c = Crafting::default();
        c.beasts.push(BeastRow { id: 2, species: "Mooncalf".into(), byproduct_at: 0, ..Default::default() });
        let legacy = HusbandryRules::legacy();
        for k in 0..3 {
            collect(&cat, &mut c, &mut inv, &legacy, k * 2000).unwrap();
        }
        assert_eq!(c.viv.dung, 0);
    }

    #[test]
    fn pens_licence_and_breeding() {
        let cat = cat();
        let rules = HusbandryRules::default();
        let mut c = Crafting::default();
        c.year = 2;
        for i in 0..4 {
            assert!(can_keep(&c, "Mooncalf", &rules).is_ok());
            c.beasts.push(beast(i, 100));
        }
        assert!(can_keep(&c, "Mooncalf", &rules).unwrap_err().contains("pens are full"));
        assert!(can_keep(&c, "Niffler", &rules).unwrap_err().contains("licence"), "a fifth beast needs the licence");
        let mut inv = Inventory { money: 200, ..Default::default() };
        inv.add(MOONSTONE, 40);
        // Economy Stage F: with craft mastery on, a Beast Husbandry master breeds without the licence.
        let e = breed(&cat, &mut c, "Mooncalf", 0.5, &rules, 0).unwrap_err();
        assert!(e.contains(if crate::crafts::mastery_on() { "pens are full" } else { "licence" }), "{e}");
        buy_licence(&mut c, &mut inv, &rules).unwrap();
        assert_eq!(inv.money, 140);
        assert!(breed(&cat, &mut c, "Mooncalf", 0.5, &rules, 0).unwrap_err().contains("pens are full"));
        expand_pen(&mut c, &mut inv, "Grassland_Biome", &rules).unwrap();
        assert_eq!((pens(&c.viv, "Grassland_Biome"), inv.money, inv.qty(MOONSTONE)), (8, 110, 0));
        breed(&cat, &mut c, "Mooncalf", 0.5, &rules, 0).unwrap();
        assert!(breed(&cat, &mut c, "Mooncalf", 0.5, &rules, 0).is_err(), "one at a time");
        let born = BREED_S.get() as i64;
        let d = collect(&cat, &mut c, &mut inv, &rules, born).unwrap();
        assert!(d.text.contains("born: MooncalfOffspring"), "{}", d.text);
        assert_eq!(c.beasts.len(), 5);
        assert!(fed(c.beasts.last().unwrap()), "arrives fed");
        // HL's colour table: Default × Albino → Albino 25 %.
        assert_eq!(child_variant(&cat, 0, 4, 0.1), 4);
        assert_eq!(child_variant(&cat, 4, 0, 0.9), 0);
        // Year 1 can't buy the licence.
        let mut y1 = Crafting::default();
        y1.year = 1;
        assert!(buy_licence(&mut y1, &mut inv, &rules).is_err());
    }

    #[test]
    fn fence_prices_budget_and_patrol() {
        let d = fence_deal(30, 4, 10, 300, 3, 0.9).unwrap();
        assert_eq!(d, FenceDeal { sold: 4, paid: 180, caught: false, fine: 0 });
        let d = fence_deal(30, 10, 10, 100, 3, 0.1).unwrap();
        assert_eq!(d, FenceDeal { sold: 2, paid: 90, caught: true, fine: 75 });
        assert!(fence_deal(30, 1, 1, 20, 3, 0.5).is_err(), "budget spent");
        assert!(fence_deal(30, 1, 0, 300, 3, 0.5).is_err(), "nothing carried");
    }

    /// The proof's third line: a raid holds a den's refill (and captures) until it is cleared.
    #[test]
    fn a_raid_holds_its_dens() {
        let den = Vec3::new(100.0, 5.0, 100.0);
        let far = Vec3::new(600.0, 5.0, 100.0);
        let mut lock = DenLock::default();
        assert_eq!(lock.refill_s(den, 300.0), 300.0);
        lock = DenLock { center: Some(den + Vec3::X * 30.0), radius: 150.0, refill_s: 3600.0, ..Default::default() };
        assert!(lock.holds(den) && !lock.holds(far));
        assert_eq!((lock.refill_s(den, 300.0), lock.refill_s(far, 300.0)), (3600.0, 300.0));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((poll_fence_load, track_year, fence_sales, expire_dark, raid_tick, console, releases).chain());
        s.initialize(&mut world).unwrap();
    }

    /// rc124: `/room release <beast>` lets one go by species (a hungry one first) or id; the pen is free
    /// again for a capture; the chat line is taken only while the switch is on.
    #[test]
    fn a_released_beast_frees_its_pen() {
        let rules = HusbandryRules::default();
        let mut c = Crafting::default();
        let mut fed = beast(1, 1500);
        fed.species = "Puffskein".into();
        let mut hungry = beast(2, 1500);
        hungry.fed_until = 0;
        c.beasts = vec![fed, beast(3, 1500), hungry, beast(4, 1500)];
        // Four beasts without the licence: the next capture is refused.
        assert!(can_keep(&c, "Mooncalf", &rules).is_err());
        assert_eq!(release(&mut c, "").unwrap_err(), "release which beast? Mooncalf, Puffskein");
        assert_eq!(release(&mut c, "Graphorn").unwrap_err(), "you keep no Graphorn");
        let d = release(&mut c, "mooncalf").unwrap();
        assert_eq!((d.action, d.text.as_str(), d.ops.as_slice()), ("release", "you set your Mooncalf free", &[CraftOp::DeleteBeast { id: 2 }][..]), "the hungry Mooncalf goes first");
        assert!(can_keep(&c, "Mooncalf", &rules).is_ok(), "its pen is free");
        assert_eq!(release(&mut c, "1").unwrap().ops, [CraftOp::DeleteBeast { id: 1 }], "by id");
        assert_eq!(c.beasts.iter().map(|b| b.id).collect::<Vec<_>>(), [3, 4]);
        assert_eq!(release(&mut Crafting::default(), "Mooncalf").unwrap_err(), "you keep no beasts");
        // The chat line.
        let link = Entity::PLACEHOLDER;
        assert_eq!(intercept(link, "/room release Mooncalf"), CARE_OUTSIDE_ROOM.get());
        assert!(!intercept(link, "/room feed") && !intercept(link, "/roomrelease Mooncalf"));
        let queued = std::mem::take(&mut *RELEASES.lock().unwrap());
        if CARE_OUTSIDE_ROOM.get() {
            assert_eq!(queued, [(link, "Mooncalf".to_owned())]);
        }
    }

    /// rc124: a released beast's row goes with the store transaction.
    #[test]
    fn a_released_beast_leaves_the_store() {
        use crate::store::Repo;
        for (be, mut r) in crate::store::tests::backends() {
            let a = r.create_account("ada", "h", 1).unwrap().unwrap();
            let ch = r.save_character(a.id, "Ada", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
            let add = |id| CraftOp::AddBeast { id, species: "Mooncalf".into(), variant: 0, captured_at: 1, byproduct_at: 2 };
            r.commit_craft(a.id, ch, None, &[], &[add(77), add(78)], 1).unwrap();
            r.commit_craft(a.id, ch, None, &[], &[CraftOp::DeleteBeast { id: 77 }], 2).unwrap();
            assert_eq!(r.load_crafting(ch).unwrap().beasts.iter().map(|b| b.id).collect::<Vec<_>>(), [78], "{be}");
        }
    }
}
