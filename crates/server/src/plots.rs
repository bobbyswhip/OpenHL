//! Economy Stage C: Herbology plots and the Room of Requirement's generators
//! (docs/design/economy.md §3, §3.2). Pure rules over a player's [`Crafting`] and [`Inventory`];
//! `gathering::act` calls into them, so every change lands in the same one-transaction commit
//! (`persist::commit_craft`) as every other craft action.
//!
//! - **A seed gives a fixed number of harvests** (`plots.seed_harvests`; HL's `PlantDefinition`
//!   rows are all `IsMultiHarvestable`, so before this a pot regrew forever). A pot's job carries
//!   the harvests left after the one growing now; the last harvest empties the pot.
//!   `OPENHL_SEED_HARVESTS=0`: HL's endless regrowth.
//! - **Fertiliser** (HL `Fertiliser`, a `SanctuaryItem`) spread on a growing pot halves what is left
//!   of its cycle (`plots.fertiliser_mul`), once a cycle.
//! - **Wild seeds**: picking a wild herb drops its seed `plots.wild_seed_chance` of the time
//!   (combat plants' seeds stay a Herbology master's unlock, Stage F).
//! - **The Room of Requirement plot** ([`shared::gathering::ROR_PLOT_STATION`], a virtual potting table worked anywhere
//!   inside the Room, world `Sanctuary`): 6 or 12 pots for a weekly rent in Moonstone and galleons
//!   (`plots.rent`), paid inside the Room. An unpaid plot stops growing (its timers are pushed back
//!   by the unpaid time when the rent is paid again); nothing is deleted. `OPENHL_PLOTS=0`: no plot.
//! - **Soil and seasons** (fun pass 2, fun-review §2 "growing is quickly solved"): each pot remembers its
//!   last crop. Planting the same plant again in a tired pot yields less (`plots.soil`), so a grower
//!   rotates crops or spreads Fertiliser (from the Composter, so from the Vivarium), which freshens the
//!   soil. HL's season table (`gathering.season_mods`, the pots' "+1" of economy.md §2.2) adds its extra
//!   yield to pots too: Dittany, Knotgrass and Mallowsweet in spring, Fluxweed in autumn and under a full
//!   moon. Indoor pots never go dormant. `OPENHL_SOIL=0`: neither.
//! - **Generators** (HL `SanctuaryItemGeneratorData`: Dung Composter, Chopping Station, Material
//!   Refiner, Hopping Pot), conjured once for Moonstone, each run taking an input
//!   (`plots.generators`) and giving one roll of HL's own `SANCT_*` loot category on HL's timer.

use std::collections::HashMap;

use bevy::prelude::*;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use shared::{
    gathering::{GeneratorInfo, PlotInfo},
    inventory::ItemStack,
};

use crate::{
    gathering::{CraftCatalog, Crafting, Done, PlantRow},
    inventory::Inventory,
    store::{CraftOp, JobRow},
};

/// This module's tunables as `plots.*` properties (docs/properties/plots.md).
pub mod tuning {
    shared::tunables! {
        prefix = "plots";
        /// Economy Stage C (docs/design/economy.md §3): harvests one planted seed gives, by HL
        /// `PlantDefinition.PlantID` (`default` for the rest). `OPENHL_SEED_HARVESTS=0`: no limit.
        #[prop()]
        pub static SEED_HARVESTS: shared::props::Table<super::HarvestTable> = shared::props::Table(super::HarvestTable::default());
        /// Fertiliser: what is left of a growing cycle is multiplied by this (HL: halves growth).
        #[prop(min = 0.0, max = 1.0)]
        pub static FERTILISER_MUL: f32 = 0.5;
        /// Picking a wild herb drops its seed this often (combat plants excepted).
        #[prop(min = 0.0, max = 1.0)]
        pub static WILD_SEED_CHANCE: f32 = 0.10;
        /// The Room of Requirement plot: per tier its pots (small, medium, large), a week's rent in
        /// Moonstone and galleons; and the rent period (s).
        #[prop()]
        pub static RENT: shared::props::Table<super::RentTable> = shared::props::Table(super::RentTable::default());
        /// HL's Room of Requirement generators: Moonstone to conjure one, the Year it needs and what a run takes
        /// (`dung` = one Vivarium collection's dung; `@potion` = the chosen potion's ingredients). Timers are HL's.
        #[prop()]
        pub static GENERATORS: shared::props::Table<super::GenTable> = shared::props::Table(super::GenTable::default());
        /// Plot, generator and Vivarium work only inside the Room of Requirement (false: anywhere).
        #[prop()]
        pub static REQUIRE_ROOM: bool = true;
        /// rc127: while the Room of Requirement is closed (`ror.enabled` false), the Material Refiner is
        /// conjured, run and emptied anywhere in the Overland (`/room conjure|run|take refiner`), as beast
        /// care is (`vivarium.care_outside_room`). Same conjuring, input, timer and HL output as in the Room.
        #[prop()]
        pub static REFINER_OUTSIDE_ROOM: bool = false;
        /// Beast-loop pass: while the Room of Requirement is closed, the Dung Composter is conjured, run and emptied
        /// anywhere in the Overland (`/room conjure|run|take composter`), as the Refiner is by its switch, so a keeper's
        /// dung becomes Fertiliser for growers. On by default: unlike the Refiner's Moonstone (a board order), Fertiliser
        /// is on no board and the fence won't take it; the two shops that stock it buy it back only inside the
        /// account's capped buy-back (`economy.buyback_daily_max`), so no gold ceiling moves.
        #[prop()]
        pub static COMPOSTER_OUTSIDE_ROOM: bool = true;
        /// Fun pass 2: tired soil. A pot planted with the plant it last grew yields `repeat_loss` fewer
        /// a harvest for each time in a row (at most `max_loss` fewer, never below `min_yield`; plants
        /// that yield one are spared). Fertiliser freshens the pot. `seasons`: the season table's extra
        /// yield applies to pots.
        #[prop()]
        pub static SOIL: shared::props::Table<super::SoilTable> = shared::props::Table(super::SoilTable::default());
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// `plots.seed_harvests`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct HarvestTable {
    pub default: u32,
    /// `PlantID` → harvests.
    pub plants: HashMap<String, u32>,
}

impl Default for HarvestTable {
    fn default() -> Self {
        let one = ["Mandrake", "ChompingCabbage_Plant", "VenomousTentacula"];
        HarvestTable { default: 3, plants: one.iter().map(|p| ((*p).to_owned(), 1)).collect() }
    }
}

impl HarvestTable {
    pub fn of(&self, plant: &str) -> u32 {
        self.plants.get(plant).copied().unwrap_or(self.default).max(1)
    }
}

/// `plots.soil`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct SoilTable {
    pub repeat_loss: u32,
    pub max_loss: u32,
    pub min_yield: u32,
    pub seasons: bool,
}

impl Default for SoilTable {
    fn default() -> Self {
        SoilTable { repeat_loss: 1, max_loss: 3, min_yield: 2, seasons: true }
    }
}

impl SoilTable {
    /// A planting's yield per harvest and the pot's new run of that plant: `last` = the pot's soil row
    /// (plant id, plantings in a row).
    pub fn planting(&self, last: Option<(&str, u32)>, plant: &str, yield_planted: u32) -> (u32, u32) {
        let run = last.filter(|(p, _)| *p == plant).map_or(0, |(_, n)| n);
        if yield_planted <= 1 {
            return (yield_planted, run + 1);
        }
        let loss = (self.repeat_loss.saturating_mul(run)).min(self.max_loss);
        (yield_planted.saturating_sub(loss).max(self.min_yield.min(yield_planted)), run + 1)
    }
}

/// A pot's soil row (job kind `soil`, slot `soil:<pot slot>`): its last plant and how many times in a row.
pub(crate) fn soil_slot(pot: &str) -> String {
    format!("soil:{pot}")
}

/// One plot tier.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RentTier {
    /// Pots by size (small, medium, large).
    pub pots: [u8; 3],
    pub moonstone: u32,
    pub gold: u32,
}

/// `plots.rent`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct RentTable {
    pub tiers: Vec<RentTier>,
    pub period_s: i64,
}

impl Default for RentTable {
    fn default() -> Self {
        RentTable { tiers: vec![RentTier { pots: [2, 2, 2], moonstone: 20, gold: 10 }, RentTier { pots: [4, 4, 4], moonstone: 50, gold: 25 }], period_s: 7 * 86_400 }
    }
}

impl RentTable {
    pub fn tier(&self, t: u8) -> Option<&RentTier> {
        (t >= 1).then(|| self.tiers.get(t as usize - 1)).flatten()
    }
}

/// One generator's rules.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GenRule {
    pub conjure_moonstone: u32,
    pub min_year: u8,
    /// (item id, qty); `dung` is the Vivarium's dung heap; `@potion` the chosen potion's ingredients.
    pub input: Vec<(String, u32)>,
}

/// `plots.generators`, by HL `ItemGenerator` id.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct GenTable(pub HashMap<String, GenRule>);

impl Default for GenTable {
    fn default() -> Self {
        let r = |m: u32, y: u8, input: &[(&str, u32)]| GenRule { conjure_moonstone: m, min_year: y, input: input.iter().map(|(i, q)| ((*i).to_owned(), *q)).collect() };
        GenTable(
            [
                (COMPOSTER, r(50, 1, &[(DUNG, 1)])),
                ("Sanc_ChoppingStation", r(80, 1, &[("Mallowsweet_Byproduct", 2)])),
                // HL's `RONE_Materials` is 10 Moonstone: Moonstone in would print Moonstone, so the
                // Refiner takes the commonest fighter's drop instead (Stage C deviation, economy.md §10).
                (REFINER, r(120, 1, &[("Wolf_Byproduct", 4)])),
                ("Sanc_HoppingPot", r(200, 5, &[(POTION_INPUT, 1)])),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
        )
    }
}

pub const COMPOSTER: &str = "Sanc_DungComposter";
/// HL's Material Refiner.
pub const REFINER: &str = "Sanc_MaterialRefiner";

/// rc127: the Material Refiner works in the Overland ([`REFINER_OUTSIDE_ROOM`] while the Room is closed).
pub fn refiner_outside_room() -> bool {
    !shared::ror::enabled() && REFINER_OUTSIDE_ROOM.get()
}

/// Beast-loop pass: the Dung Composter works in the Overland ([`COMPOSTER_OUTSIDE_ROOM`] while the Room is closed).
pub fn composter_outside_room() -> bool {
    !shared::ror::enabled() && COMPOSTER_OUTSIDE_ROOM.get()
}
/// A generator input meaning one Vivarium collection's dung.
pub const DUNG: &str = "dung";
/// A generator input meaning the chosen potion's whole ingredient set.
pub const POTION_INPUT: &str = "@potion";
pub const FERTILISER: &str = "Fertiliser";
pub const MOONSTONE: &str = "Moonstone";

/// The escapes (a resource, so tests run the old and new rules in one process).
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HusbandryRules {
    /// `OPENHL_SEED_HARVESTS`: a seed gives a fixed number of harvests.
    pub seed_harvests: bool,
    /// `OPENHL_PLOTS`: the Room of Requirement plot and generators.
    pub plots: bool,
    /// `OPENHL_VIVARIUM_NEEDS`: feed, brushing, dung, pens and the licence.
    pub needs: bool,
    /// `OPENHL_POACHER_FENCE`: the poacher fence buys by-products.
    pub fence: bool,
    /// `OPENHL_POACHER_RAIDS`: the poacher raid happening.
    pub raids: bool,
    /// Fun pass 2, `OPENHL_SOIL`: tired soil and seasonal pots (`plots.soil`).
    pub soil: bool,
}

impl Default for HusbandryRules {
    fn default() -> Self {
        HusbandryRules { seed_harvests: true, plots: true, needs: true, fence: true, raids: true, soil: true }
    }
}

impl HusbandryRules {
    pub fn env() -> Self {
        let on = shared::social::env_on;
        HusbandryRules { seed_harvests: on("OPENHL_SEED_HARVESTS"), plots: on("OPENHL_PLOTS"), needs: on("OPENHL_VIVARIUM_NEEDS"), fence: on("OPENHL_POACHER_FENCE"), raids: on("OPENHL_POACHER_RAIDS"), soil: on("OPENHL_SOIL") }
    }

    /// Every switch off: the rules before Stage C (tests and sims).
    #[cfg(test)]
    pub fn legacy() -> Self {
        HusbandryRules { seed_harvests: false, plots: false, needs: false, fence: false, raids: false, soil: false }
    }
}

// ---------------------------------------------------------------------------
// HL data: the generators
// ---------------------------------------------------------------------------

/// HL's `SanctuaryItemGeneratorData` (timer and loot category) and each category's outputs
/// (`LootContainerContents`, virtual containers resolved one level).
#[derive(Clone, Debug, Default)]
pub struct GenCatalog {
    /// Generator id → (run seconds, [(item, qty, weight)]).
    pub gens: HashMap<String, (i64, Vec<(String, u32, f64)>)>,
}

impl GenCatalog {
    pub fn load(c: &Connection) -> Self {
        let mut out = GenCatalog::default();
        let rows: Vec<(String, String, f64)> = c
            .prepare("SELECT ItemGenerator, LootCategoryID, GenerationTimeSec FROM SanctuaryItemGeneratorData")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?.unwrap_or(600.0))))?.collect())
            .unwrap_or_default();
        for (gen_id, cat, secs) in rows {
            let mut outputs = vec![];
            let contents: Vec<(String, f64)> = c
                .prepare("SELECT ContainerID, ContainerRandomWeight FROM LootContainerContents WHERE LootCategoryID = ?1")
                .and_then(|mut s| s.query_map([&cat], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<f64>>(1)?.unwrap_or(1.0))))?.collect())
                .unwrap_or_default();
            for (container, weight) in contents {
                match container.strip_prefix("ITEM_") {
                    Some(item) => outputs.push((item.to_owned(), 1, weight)),
                    None => {
                        let inner: Vec<(String, i64)> = c
                            .prepare("SELECT ItemID, ItemQuantity FROM VirtualContainerContents WHERE VContainerID = ?1")
                            .and_then(|mut s| s.query_map([&container], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(1))))?.collect())
                            .unwrap_or_default();
                        for (item, qty) in inner {
                            outputs.push((item, qty.max(1) as u32, weight));
                        }
                    }
                }
            }
            out.gens.insert(gen_id, (secs.max(1.0) as i64, outputs));
        }
        out
    }

    /// One weighted pick of `gen`'s outputs (`roll` in 0..1).
    pub(crate) fn pick(&self, gen_id: &str, roll: f64) -> Option<(String, u32)> {
        let (_, outs) = self.gens.get(gen_id)?;
        let total: f64 = outs.iter().map(|o| o.2.max(0.0)).sum();
        let mut x = roll * total.max(1e-9);
        for (item, qty, w) in outs {
            x -= w.max(0.0);
            if x <= 0.0 {
                return Some((item.clone(), *qty));
            }
        }
        outs.last().map(|o| (o.0.clone(), o.1))
    }
}

// ---------------------------------------------------------------------------
// Pots
// ---------------------------------------------------------------------------

/// The pots a planting / harvest works on: a greenhouse potting table's three (one per size) or
/// the Room of Requirement plot's.
pub(crate) struct Pots {
    /// Job slot prefix (`pot:<station>:`, `plot:`).
    pub prefix: String,
    /// Pot index → size (0 small, 1 medium, 2 large).
    pub sizes: Vec<u8>,
}

impl Pots {
    /// A greenhouse potting table: HL's three pot sizes, slot `pot:<station>:<size>` (as before Stage C).
    pub fn table(station: u64) -> Self {
        Pots { prefix: format!("pot:{station}:"), sizes: vec![0, 1, 2] }
    }

    /// The Room of Requirement plot of `tier` (`plot:<i>`).
    pub fn plot(tier: u8) -> Self {
        let sizes = RENT.get().0.tier(tier).map(|t| (0..3u8).flat_map(|s| std::iter::repeat_n(s, t.pots[s as usize] as usize)).collect()).unwrap_or_default();
        Pots { prefix: "plot:".into(), sizes }
    }

    fn slot(&self, i: usize) -> String {
        format!("{}{i}", self.prefix)
    }
}

/// The plot's tier now, refusing an unpaid or missing plot.
pub(crate) fn plot_pots(c: &Crafting, rules: &HusbandryRules, now: i64) -> Result<Pots, String> {
    if !rules.plots {
        return Err("there is no plot to tend here".into());
    }
    match c.plot {
        Some((tier, paid)) if tier > 0 && paid > now => Ok(Pots::plot(tier)),
        Some((tier, _)) if tier > 0 => Err("your plot's rent is due: the Room stops tending it until you pay".into()),
        _ => Err("you have no plot in the Room yet: pay a week's rent to have one".into()),
    }
}

/// The plant a pot's product comes from.
fn plant_of<'a>(cat: &'a CraftCatalog, product: &str) -> Option<&'a PlantRow> {
    cat.plants.values().find(|p| p.product == product)
}

/// Harvests a fresh seed of `pl` gives, after the first (-1: no limit, the escape).
fn left_after_first(pl: &PlantRow, rules: &HusbandryRules) -> i32 {
    if !rules.seed_harvests {
        return -1;
    }
    SEED_HARVESTS.get().0.of(&pl.id) as i32 - 1
}

/// Plants `seed` in the smallest free pot that fits it.
pub(crate) fn plant(cat: &CraftCatalog, c: &mut Crafting, inv: &mut Inventory, pots: &Pots, seed: &str, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    let pl = cat.seeds.get(seed).and_then(|p| cat.plants.get(p)).ok_or("not a seed")?;
    if inv.qty(seed) == 0 {
        return Err(format!("no {seed} carried"));
    }
    let pot = (0..pots.sizes.len())
        .filter(|&i| pots.sizes[i] >= pl.size && !c.jobs.contains_key(&pots.slot(i)))
        .min_by_key(|&i| (pots.sizes[i], i))
        .ok_or("no free pot here big enough")?;
    inv.take(seed, 1);
    let slot = pots.slot(pot);
    let left = left_after_first(pl, rules);
    // Fun pass 2: the pot remembers its last crop; the same plant again finds the soil tired.
    let mut ops = vec![];
    let (qty, tired) = if rules.soil {
        let soil = soil_slot(&slot);
        let last = c.jobs.get(&soil).map(|j| (j.item.as_str(), j.qty));
        let (qty, run) = SOIL.get().0.planting(last, &pl.id, pl.yield_planted);
        let row = JobRow { slot: soil.clone(), kind: "soil".into(), item: pl.id.clone(), qty: run, started: now, ready_at: i64::MAX, left: -1, fertilised: false };
        c.jobs.insert(soil, row.clone());
        ops.push(CraftOp::PutJob(row));
        (qty, qty < pl.yield_planted)
    } else {
        (pl.yield_planted, false)
    };
    let job = JobRow { slot: slot.clone(), kind: "grow".into(), item: pl.product.clone(), qty, started: now, ready_at: now + crate::gathering::timed(pl.growth_s), left, fertilised: false };
    c.jobs.insert(slot, job.clone());
    ops.insert(0, CraftOp::PutJob(job));
    let harvests = if left < 0 { String::new() } else { format!(", {} harvest(s)", left + 1) };
    let soil = if tired { format!("; this pot's soil is tired of {}: {qty} a harvest (grow something else in it, or spread Fertiliser)", pl.id) } else { String::new() };
    Ok(Done::new("plant", format!("planted {} ({} s to grow{harvests}){soil}", pl.id, pl.growth_s), vec![], vec![ItemStack { id: seed.to_owned(), qty: 1 }], ops, "plant"))
}

/// Harvests the first grown pot. The pot regrows while it has harvests left, then empties.
pub(crate) fn harvest(cat: &CraftCatalog, c: &mut Crafting, inv: &mut Inventory, pots: &Pots, lucky: bool, rules: &HusbandryRules, climate: Option<&crate::gathering::Climate>, now: i64) -> Result<Done, String> {
    // rc100: a lesson's class pot is the class's (`school::practical`), never this harvest's.
    let own = |k: &String| k.starts_with(&pots.prefix) && c.jobs[k].kind != crate::school::practical::CLASS_KIND;
    let slot = c.jobs.keys().filter(|k| own(k)).filter(|k| c.jobs[*k].ready_at <= now).min().cloned();
    let Some(slot) = slot else {
        let soon = c.jobs.iter().filter(|(k, _)| own(k)).map(|(_, j)| j.ready_at - now).min();
        return Err(match soon {
            Some(s) => format!("not grown yet ({s} s left)"),
            None => "nothing planted here".into(),
        });
    };
    let mut j = c.jobs[&slot].clone();
    // `OPENHL_SEED_HARVESTS=0`: HL's endless regrowth whatever the pot was planted with.
    if !rules.seed_harvests {
        j.left = -1;
    }
    // Fun pass 2: the season's extra yield for this crop (HL's indoor pots never go dormant).
    let season = match climate {
        Some(cl) if rules.soil && SOIL.get().0.seasons => crate::gathering::SEASON_MODS.get().0.effect(cl, &j.item, crate::gathering::NodeKind::Plant, false).1,
        _ => 0,
    };
    let qty = j.qty.max(1) + u32::from(lucky) + season;
    inv.add(&j.item, qty);
    let pl = plant_of(cat, &j.item);
    let (op, after) = match pl {
        // Harvests left (Stage C), or HL's endless `IsMultiHarvestable` regrowth (the escape).
        Some(pl) if j.left > 0 || (j.left < 0 && pl.multi) => {
            let again = JobRow { started: now, ready_at: now + crate::gathering::timed(pl.regrowth_s), left: if j.left > 0 { j.left - 1 } else { -1 }, fertilised: false, ..j.clone() };
            let after = if again.left >= 0 { format!("; {} more harvest(s)", again.left + 1) } else { String::new() };
            c.jobs.insert(slot.clone(), again.clone());
            (CraftOp::PutJob(again), after)
        }
        _ => {
            c.jobs.remove(&slot);
            (CraftOp::DeleteJob(slot), "; the pot is empty".to_owned())
        }
    };
    Ok(Done::new("harvestplant", format!("harvested {qty} x {}{after}", j.item), vec![ItemStack { id: j.item.clone(), qty }], vec![], vec![op], "harvest_plant"))
}

/// Spreads one Fertiliser on the soonest growing, unfertilised pot.
pub(crate) fn fertilise(c: &mut Crafting, inv: &mut Inventory, pots: &Pots, now: i64) -> Result<Done, String> {
    if inv.qty(FERTILISER) == 0 {
        return Err("no Fertiliser carried".into());
    }
    let slot = c.jobs.iter().filter(|(k, j)| k.starts_with(&pots.prefix) && j.kind != crate::school::practical::CLASS_KIND && j.ready_at > now && !j.fertilised).min_by_key(|(k, j)| (j.ready_at, (*k).clone())).map(|(k, _)| k.clone()).ok_or("nothing growing here needs Fertiliser")?;
    let mut j = c.jobs[&slot].clone();
    let left = j.ready_at - now;
    j.ready_at = now + ((left as f32 * FERTILISER_MUL.get().clamp(0.0, 1.0)).round() as i64).max(1);
    j.fertilised = true;
    inv.take(FERTILISER, 1);
    c.jobs.insert(slot.clone(), j.clone());
    let mut ops = vec![CraftOp::PutJob(j.clone())];
    // Fun pass 2: Fertiliser freshens tired soil (the next crop in this pot yields in full).
    let soil = soil_slot(&slot);
    let fresh = if c.jobs.remove(&soil).is_some() {
        ops.push(CraftOp::DeleteJob(soil));
        "; the soil is fresh again"
    } else {
        ""
    };
    Ok(Done::new("fertilise", format!("fertilised the {} ({} s left){fresh}", j.item, j.ready_at - now), vec![], vec![ItemStack { id: FERTILISER.into(), qty: 1 }], ops, "fertilise"))
}

/// A wild herb's seed, sometimes (`bonus`: rc98's Herbology tiers, economy.md §3). Combat plants' seeds
/// (one harvest a seed) drop only for a Herbology master (`master`, economy.md §5.1).
pub(crate) fn wild_seed(cat: &CraftCatalog, product: &str, roll: f64, rules: &HusbandryRules, bonus: f32, master: bool) -> Option<String> {
    if !rules.seed_harvests || roll >= (WILD_SEED_CHANCE.get() + bonus.max(0.0)) as f64 {
        return None;
    }
    let pl = plant_of(cat, product)?;
    if SEED_HARVESTS.get().0.of(&pl.id) <= 1 && !master {
        return None;
    }
    cat.seeds.iter().find(|(_, p)| **p == pl.id).map(|(s, _)| s.clone())
}

// ---------------------------------------------------------------------------
// Rent
// ---------------------------------------------------------------------------

/// Pays a week of `tier`'s rent (Moonstone + galleons). After a lapse, the plot's growing timers
/// move on by the unpaid time (it stopped growing).
pub(crate) fn pay_rent(c: &mut Crafting, inv: &mut Inventory, tier: u8, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    if !rules.plots {
        return Err("the Room offers no plots".into());
    }
    let table = RENT.get().0;
    let t = table.tier(tier).ok_or("no such plot")?.clone();
    // A smaller plot must not strand planted pots.
    let pots = Pots::plot(tier).sizes.len();
    if let Some(i) = c.jobs.keys().filter_map(|k| k.strip_prefix("plot:")).filter_map(|i| i.parse::<usize>().ok()).find(|i| *i >= pots) {
        return Err(format!("harvest pot {} first: the smaller plot has {pots} pots", i + 1));
    }
    if inv.qty(MOONSTONE) < t.moonstone {
        return Err(format!("the rent is {} Moonstone and {} galleons (you carry {} Moonstone)", t.moonstone, t.gold, inv.qty(MOONSTONE)));
    }
    if inv.money < t.gold {
        return Err(format!("the rent is {} galleons", t.gold));
    }
    crate::economy::debit(inv, t.gold, crate::economy::Reason::Kind("plot_rent"));
    inv.take(MOONSTONE, t.moonstone);
    let (_, paid) = c.plot.unwrap_or((0, 0));
    let mut ops = vec![];
    if paid > 0 && paid < now {
        let gap = now - paid;
        for (slot, j) in c.jobs.iter_mut().filter(|(k, _)| k.starts_with("plot:")) {
            if j.ready_at > paid {
                j.ready_at += gap;
                j.started += gap;
                ops.push(CraftOp::PutJob(JobRow { slot: slot.clone(), ..j.clone() }));
            }
        }
    }
    let until = paid.max(now) + table.period_s.max(1);
    c.plot = Some((tier, until));
    ops.push(CraftOp::SetPlot { tier, paid_until: until });
    Ok(Done::new(
        "rent",
        format!("your {}-pot plot is paid for {} days", pots, (until - now + 43_199) / 86_400),
        vec![],
        vec![ItemStack { id: MOONSTONE.into(), qty: t.moonstone }],
        ops,
        "plot_rent",
    ))
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn gen_rule(id: &str) -> Result<GenRule, String> {
    GENERATORS.get().0.0.get(id).cloned().ok_or_else(|| format!("{id} is not one of the Room's generators"))
}

pub(crate) fn conjure(cat: &CraftCatalog, c: &mut Crafting, inv: &mut Inventory, id: &str, rules: &HusbandryRules) -> Result<Done, String> {
    if !rules.plots {
        return Err("the Room conjures nothing here".into());
    }
    let r = gen_rule(id)?;
    if !cat.gens.gens.contains_key(id) {
        return Err(format!("{id} is not in this game's data"));
    }
    if c.generators.iter().any(|g| g == id) {
        return Err("already conjured".into());
    }
    if c.year() < r.min_year {
        return Err(format!("needs Year {}", r.min_year));
    }
    if inv.qty(MOONSTONE) < r.conjure_moonstone {
        return Err(format!("conjuring it takes {} Moonstone", r.conjure_moonstone));
    }
    inv.take(MOONSTONE, r.conjure_moonstone);
    c.generators.push(id.to_owned());
    Ok(Done::new("conjure", format!("conjured the {}", label(id)), vec![], vec![ItemStack { id: MOONSTONE.into(), qty: r.conjure_moonstone }], vec![CraftOp::AddGenerator(id.to_owned())], "conjure"))
}

/// HL id → a name for messages (`Sanc_DungComposter` → `Dung Composter`).
pub fn label(id: &str) -> String {
    let core = id.strip_prefix("Sanc_").unwrap_or(id);
    let mut s = String::new();
    for (i, ch) in core.chars().enumerate() {
        if i > 0 && ch.is_ascii_uppercase() {
            s.push(' ');
        }
        s.push(ch);
    }
    s
}

pub(crate) fn run_generator(cat: &CraftCatalog, c: &mut Crafting, inv: &mut Inventory, id: &str, input: &str, roll: f64, rules: &HusbandryRules, now: i64) -> Result<Done, String> {
    if !rules.plots {
        return Err("the Room conjures nothing here".into());
    }
    let r = gen_rule(id)?;
    if !c.generators.iter().any(|g| g == id) {
        return Err(format!("conjure the {} first", label(id)));
    }
    let slot = format!("gen:{id}");
    if c.jobs.contains_key(&slot) {
        return Err(format!("the {} is already at work", label(id)));
    }
    let (secs, _) = cat.gens.gens.get(id).cloned().ok_or("not in this game's data")?;
    // What goes in.
    let mut need: Vec<(String, u32)> = vec![];
    let mut dung = 0;
    let mut out: Option<(String, u32)> = None;
    for (item, q) in &r.input {
        match item.as_str() {
            DUNG => dung += q,
            POTION_INPUT => {
                let p = cat.potions.get(input).ok_or("choose a potion for the Hopping Pot")?;
                if let Some(rec) = &p.recipe_item
                    && !crate::gathering::knows_recipe(rec, inv, &c.taught)
                {
                    return Err(format!("you don't know this recipe ({rec})"));
                }
                need.extend(p.ingredients.iter().map(|(i, n)| (i.clone(), n * q)));
                out = Some((p.id.clone(), p.yield_qty * q));
            }
            _ => need.push((item.clone(), *q)),
        }
    }
    if dung > c.viv.dung {
        return Err(format!("the Composter needs {dung} dung from your Vivarium (you have {})", c.viv.dung));
    }
    let missing: Vec<String> = need.iter().filter(|(i, q)| inv.qty(i) < *q).map(|(i, q)| format!("{q} x {i}")).collect();
    if !missing.is_empty() {
        return Err(format!("missing: {}", missing.join(", ")));
    }
    let (item, qty) = match out {
        Some(o) => o,
        None => cat.gens.pick(id, roll).ok_or("this generator makes nothing in this game's data")?,
    };
    for (i, q) in &need {
        inv.take(i, *q);
    }
    let mut ops = vec![];
    if dung > 0 {
        c.viv.dung -= dung;
        ops.push(CraftOp::SetVivarium(c.viv.clone()));
    }
    let job = JobRow { slot: slot.clone(), kind: "gen".into(), item: item.clone(), qty, started: now, ready_at: now + crate::gathering::timed(secs), left: -1, fertilised: false };
    c.jobs.insert(slot, job.clone());
    ops.push(CraftOp::PutJob(job));
    let lost = need.iter().map(|(i, q)| ItemStack { id: i.clone(), qty: *q }).collect();
    Ok(Done::new("generate", format!("the {} is at work ({secs} s)", label(id)), vec![], lost, ops, "generator"))
}

pub(crate) fn collect_generator(c: &mut Crafting, inv: &mut Inventory, id: &str, now: i64) -> Result<Done, String> {
    let slot = format!("gen:{id}");
    let j = c.jobs.get(&slot).ok_or_else(|| format!("the {} is idle", label(id)))?;
    if j.ready_at > now {
        return Err(format!("not ready yet ({} s left)", j.ready_at - now));
    }
    let (item, qty) = (j.item.clone(), j.qty.max(1));
    inv.add(&item, qty);
    c.jobs.remove(&slot);
    Ok(Done::new("generate_collect", format!("collected {qty} x {item}"), vec![ItemStack { id: item, qty }], vec![], vec![CraftOp::DeleteJob(slot)], "generator_collect"))
}

// ---------------------------------------------------------------------------
// Sync
// ---------------------------------------------------------------------------

pub(crate) fn plot_info(cat: &CraftCatalog, c: &Crafting) -> PlotInfo {
    let table = RENT.get().0;
    let (tier, paid_until) = c.plot.unwrap_or((0, 0));
    let mut harvests: Vec<(String, u32)> = cat.plants.values().map(|p| (p.product.clone(), SEED_HARVESTS.get().0.of(&p.id))).collect();
    harvests.sort();
    PlotInfo {
        tier,
        paid_until,
        pots: table.tier(tier).map_or([0; 3], |t| t.pots),
        rent: table.tiers.iter().enumerate().map(|(i, t)| (i as u8 + 1, t.moonstone, t.gold)).collect(),
        harvests,
    }
}

pub(crate) fn generator_infos(cat: &CraftCatalog, c: &Crafting) -> Vec<GeneratorInfo> {
    let table = GENERATORS.get().0;
    let mut v: Vec<GeneratorInfo> = table
        .0
        .iter()
        .filter(|(id, _)| cat.gens.gens.contains_key(*id))
        .map(|(id, r)| GeneratorInfo {
            id: id.clone(),
            conjured: c.generators.contains(id),
            conjure_moonstone: r.conjure_moonstone,
            input: r.input.iter().map(|(i, q)| ItemStack { id: i.clone(), qty: *q }).collect(),
            run_s: cat.gens.gens.get(id).map_or(0, |g| g.0.max(0) as u32),
            min_year: r.min_year as u32,
        })
        .collect();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> CraftCatalog {
        let mut cat = CraftCatalog::default();
        cat.plants.insert("Dittany".into(), PlantRow { id: "Dittany".into(), product: "Dittany_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
        cat.plants.insert("Mandrake".into(), PlantRow { id: "Mandrake".into(), product: "Mandrake_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 1, yield_foraged: 1, size: 0 });
        cat.seeds.insert("Dittany_Seed".into(), "Dittany".into());
        cat.seeds.insert("Mandrake_Seed".into(), "Mandrake".into());
        cat.gens.gens.insert(COMPOSTER.into(), (240, vec![(FERTILISER.into(), 1, 100.0)]));
        cat
    }

    /// The proof's first line (economy.md §10 Stage C): Dittany gives exactly 3 harvests, then the
    /// pot is empty; Mandrake 1; the escape regrows forever.
    #[test]
    fn a_seed_gives_a_fixed_number_of_harvests() {
        let cat = cat();
        let rules = HusbandryRules::default();
        let pots = Pots::table(7);
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        inv.add("Dittany_Seed", 1);
        let mut t = 1_000;
        plant(&cat, &mut c, &mut inv, &pots, "Dittany_Seed", &rules, t).unwrap();
        let mut got = 0;
        for _ in 0..5 {
            t += 10_000;
            match harvest(&cat, &mut c, &mut inv, &pots, false, &rules, None, t) {
                Ok(_) => got += 1,
                Err(e) => assert_eq!(e, "nothing planted here"),
            }
        }
        assert_eq!((got, inv.qty("Dittany_Byproduct")), (3, 15));
        assert!(c.jobs.values().all(|j| j.kind == "soil"), "the pot is empty (it remembers its crop)");
        inv.add("Mandrake_Seed", 1);
        plant(&cat, &mut c, &mut inv, &pots, "Mandrake_Seed", &rules, t).unwrap();
        harvest(&cat, &mut c, &mut inv, &pots, false, &rules, None, t + 10_000).unwrap();
        assert!(c.jobs.values().all(|j| j.kind == "soil"), "a combat plant gives one harvest");
        // The escape: HL's endless regrowth.
        let legacy = HusbandryRules::legacy();
        inv.add("Dittany_Seed", 1);
        plant(&cat, &mut c, &mut inv, &pots, "Dittany_Seed", &legacy, t).unwrap();
        for k in 1..=10 {
            harvest(&cat, &mut c, &mut inv, &pots, false, &legacy, None, t + k * 10_000).unwrap();
        }
        assert_eq!(c.jobs.values().filter(|j| j.kind == "grow").count(), 1);
    }

    /// Fun pass 2: the same crop again tires a pot; another crop, or Fertiliser, freshens it; HL's
    /// season table adds to pots (Dittany in spring); `OPENHL_SOIL=0` (rules.soil false): neither.
    #[test]
    fn tired_soil_rotation_and_seasonal_pots() {
        let mut cat = cat();
        cat.plants.insert("Mallowsweet".into(), PlantRow { id: "Mallowsweet".into(), product: "Mallowsweet_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
        cat.seeds.insert("Mallowsweet_Seed".into(), "Mallowsweet".into());
        let rules = HusbandryRules::default();
        let pots = Pots { prefix: "pot:9:".into(), sizes: vec![0] };
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        let mut t = 1_000;
        // One seed's three harvests, in summer (no season bonus for Dittany): the yield per harvest.
        let summer = crate::gathering::Climate { season: 4, wet: false, full_moon: false };
        let grow = |c: &mut Crafting, inv: &mut Inventory, seed: &str, cl: &crate::gathering::Climate, rules: &HusbandryRules, t: &mut i64| -> (u32, String) {
            inv.add(seed, 1);
            let d = plant(&cat, c, inv, &pots, seed, rules, *t).unwrap();
            let mut per = 0;
            for _ in 0..3 {
                *t += 10_000;
                let before = inv.items.iter().map(|s| s.qty).sum::<u32>();
                harvest(&cat, c, inv, &pots, false, rules, Some(cl), *t).unwrap();
                per = inv.items.iter().map(|s| s.qty).sum::<u32>() - before;
            }
            (per, d.text)
        };
        let runs: Vec<u32> = (0..5).map(|_| grow(&mut c, &mut inv, "Dittany_Seed", &summer, &rules, &mut t).0).collect();
        assert_eq!(runs, vec![5, 4, 3, 2, 2], "Dittany after Dittany: the soil tires (never below 2)");
        let (y, text) = grow(&mut c, &mut inv, "Dittany_Seed", &summer, &rules, &mut t);
        assert!(y == 2 && text.contains("tired of Dittany"), "{text}");
        assert_eq!(grow(&mut c, &mut inv, "Mallowsweet_Seed", &summer, &rules, &mut t).0, 5, "rotation: another crop yields in full");
        assert_eq!(grow(&mut c, &mut inv, "Dittany_Seed", &summer, &rules, &mut t).0, 5, "and Dittany is welcome back");
        assert_eq!(grow(&mut c, &mut inv, "Dittany_Seed", &summer, &rules, &mut t).0, 4);
        // Fertiliser on a growing pot freshens the soil for the next crop.
        inv.add("Dittany_Seed", 1);
        plant(&cat, &mut c, &mut inv, &pots, "Dittany_Seed", &rules, t).unwrap();
        inv.add(FERTILISER, 1);
        let f = fertilise(&mut c, &mut inv, &pots, t + 1).unwrap();
        assert!(f.text.contains("fresh again") && f.ops.iter().any(|o| matches!(o, CraftOp::DeleteJob(s) if s == "soil:pot:9:0")), "{}", f.text);
        for k in 1..=3 {
            harvest(&cat, &mut c, &mut inv, &pots, false, &rules, Some(&summer), t + k * 10_000).unwrap();
        }
        t += 40_000;
        assert_eq!(grow(&mut c, &mut inv, "Dittany_Seed", &summer, &rules, &mut t).0, 5, "fresh soil: full yield");
        // Spring: HL's season table adds 1 to Dittany pots (economy.md §2.2).
        let spring = crate::gathering::Climate { season: 3, wet: false, full_moon: false };
        assert_eq!(grow(&mut c, &mut inv, "Mallowsweet_Seed", &spring, &rules, &mut t).0, 6);
        // The escape: no soil memory, no season.
        let off = HusbandryRules { soil: false, ..HusbandryRules::default() };
        let runs: Vec<u32> = (0..3).map(|_| grow(&mut c, &mut inv, "Dittany_Seed", &spring, &off, &mut t).0).collect();
        assert_eq!(runs, vec![5, 5, 5]);
        // The table itself: plants that yield one are spared.
        let s = SoilTable::default();
        assert_eq!(s.planting(Some(("Mandrake", 4)), "Mandrake", 1), (1, 5));
        assert_eq!(s.planting(Some(("Dittany", 2)), "Mallowsweet", 5), (5, 1));
    }

    /// rc98: the wild seed chance rises with Herbology (economy.md §3), and combat plants' seeds (one harvest a
    /// seed) drop only for a Herbology master (§5.1).
    #[test]
    fn wild_seeds_by_skill_and_mastery() {
        let cat = cat();
        let rules = HusbandryRules::default();
        let base = WILD_SEED_CHANCE.get() as f64;
        assert_eq!(wild_seed(&cat, "Dittany_Byproduct", base + 0.02, &rules, 0.0, false), None);
        assert_eq!(wild_seed(&cat, "Dittany_Byproduct", base + 0.02, &rules, 0.05, false).as_deref(), Some("Dittany_Seed"));
        assert_eq!(wild_seed(&cat, "Mandrake_Byproduct", 0.0, &rules, 0.0, false), None, "combat plants: a master's unlock");
        assert_eq!(wild_seed(&cat, "Mandrake_Byproduct", 0.0, &rules, 0.0, true).as_deref(), Some("Mandrake_Seed"));
        assert_eq!(wild_seed(&cat, "Dittany_Byproduct", 0.0, &HusbandryRules::legacy(), 0.2, true), None, "the escape drops none");
    }

    #[test]
    fn fertiliser_halves_the_cycle_once() {
        let cat = cat();
        let pots = Pots::table(7);
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        inv.add("Dittany_Seed", 1);
        inv.add(FERTILISER, 2);
        plant(&cat, &mut c, &mut inv, &pots, "Dittany_Seed", &HusbandryRules::default(), 0).unwrap();
        fertilise(&mut c, &mut inv, &pots, 100).unwrap();
        assert_eq!(c.jobs.values().next().unwrap().ready_at, 100 + 250);
        assert!(fertilise(&mut c, &mut inv, &pots, 110).is_err(), "once a cycle");
        assert_eq!(inv.qty(FERTILISER), 1);
    }

    #[test]
    fn plot_rent_lapse_and_pots() {
        let cat = cat();
        let rules = HusbandryRules::default();
        let mut c = Crafting::default();
        let mut inv = Inventory { money: 100, ..Default::default() };
        inv.add(MOONSTONE, 100);
        assert!(plot_pots(&c, &rules, 0).is_err(), "no plot yet");
        pay_rent(&mut c, &mut inv, 1, &rules, 0).unwrap();
        assert_eq!((inv.money, inv.qty(MOONSTONE)), (90, 80));
        let pots = plot_pots(&c, &rules, 10).unwrap();
        assert_eq!(pots.sizes, vec![0, 0, 1, 1, 2, 2]);
        inv.add("Dittany_Seed", 7);
        for _ in 0..6 {
            plant(&cat, &mut c, &mut inv, &pots, "Dittany_Seed", &rules, 10).unwrap();
        }
        assert!(plant(&cat, &mut c, &mut inv, &pots, "Dittany_Seed", &rules, 10).is_err(), "6 pots");
        // The week runs out before the plants grow? They don't: a lapse stops growth.
        let week = RENT.get().0.period_s;
        let lapse_at = week; // paid until `week`
        assert!(plot_pots(&c, &rules, lapse_at + 5).is_err(), "rent due");
        let ready_before = c.jobs["plot:0"].ready_at;
        assert!(ready_before < lapse_at, "grown before the lapse");
        // Pay 1,000 s late: a pot still growing then would move on by 1,000 s.
        c.jobs.get_mut("plot:1").unwrap().ready_at = lapse_at + 100;
        pay_rent(&mut c, &mut inv, 1, &rules, lapse_at + 1_000).unwrap();
        assert_eq!(c.jobs["plot:0"].ready_at, ready_before, "grown before the lapse: untouched");
        assert_eq!(c.jobs["plot:1"].ready_at, lapse_at + 1_100);
        // Moving down to the smaller plot can't strand pots; the large one has 12.
        let mut c2 = Crafting::default();
        c2.plot = Some((2, week));
        c2.jobs.insert("plot:9".into(), JobRow { slot: "plot:9".into(), kind: "grow".into(), ..Default::default() });
        assert!(pay_rent(&mut c2, &mut inv, 1, &rules, 0).is_err());
        assert!(pay_rent(&mut Crafting::default(), &mut inv, 1, &HusbandryRules::legacy(), 0).is_err(), "OPENHL_PLOTS=0");
    }

    #[test]
    fn generators_take_input_and_give_hl_loot() {
        let cat = cat();
        let rules = HusbandryRules::default();
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        inv.add(MOONSTONE, 60);
        assert!(run_generator(&cat, &mut c, &mut inv, COMPOSTER, "", 0.5, &rules, 0).is_err(), "not conjured");
        conjure(&cat, &mut c, &mut inv, COMPOSTER, &rules).unwrap();
        assert_eq!(inv.qty(MOONSTONE), 10);
        assert!(run_generator(&cat, &mut c, &mut inv, COMPOSTER, "", 0.5, &rules, 0).is_err(), "no dung");
        c.viv.dung = 2;
        run_generator(&cat, &mut c, &mut inv, COMPOSTER, "", 0.5, &rules, 0).unwrap();
        assert_eq!(c.viv.dung, 1);
        assert!(collect_generator(&mut c, &mut inv, COMPOSTER, 100).is_err(), "HL's 240 s");
        collect_generator(&mut c, &mut inv, COMPOSTER, 240).unwrap();
        assert_eq!(inv.qty(FERTILISER), 1);
        assert_eq!(label("Sanc_MaterialRefiner"), "Material Refiner");
    }
}
