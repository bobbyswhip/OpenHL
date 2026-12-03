//! Contraband pass economy sim (`scratch\notes\econ-smuggler-sim.md`): the night smuggler, the
//! moonlit harvest and curfew seizures on top of Stage E's world (`sim_e`: the living shops, the
//! account buy-back, the Gringotts Exchange, Owl Post, commissions, the daily taps), at 20 / 60 / 150
//! players, 28 days of 4-hour sessions.
//!
//! **The mix.** 55 % honest students (Stage E's roles), 20 % opportunists (Stage E's roles; they
//! sell any contraband they hold to the smuggler and buy Unicorn / Thestral hair on the Exchange
//! when he pays well above the ask), 15 % night farmers (foragers out on a curfew outing every game
//! night for the moonlit harvest) and 10 % Vivarium keepers (growers who keep a Unicorn and a
//! Thestral: HL `CreatureDefinition`, 3 hair per 1,500 s each, fed on their own Mallowsweet). Years
//! 1-7 round the roster. Fighters work Legendary gear up the Loom: every third day each needs one
//! Unicorn and one Thestral hair (the Exchange first, else his table at night).
//!
//! **The code it runs.** `contraband::{buy_unit, sell_unit, tonight_lines, settle_sale,
//! settle_buy, seize, moonlit_bonus, Book}`, `vivarium::{fence_unit, fence_deal_at, FenceBook}`,
//! `shared::school::ladder` (the curfew fines), `economy::living_value`. The heat is kept here: the
//! module's own heat is a process-wide static the contraband tests set. A 4-hour session holds 5
//! game nights (HL's 48-minute day); his hours are 20:00-05:59, the curfew 22:30-05:59, so a share of
//! the trips to his table happen after curfew (`curfew_share`) and risk a catch on the way.
//!
//! **Worlds.** `pre`: before the contraband pass (the fence buys hair; no smuggler, no moonlit
//! bonus, no seizures). `A`: the pass as built (every carried taboo unit is seized on a catch).
//! `B`: only night-acquired units (tonight's moonlit haul and his goods) are seized.
//!
//! `cargo test -p server contraband_sim -- --ignored --nocapture` prints the tables;
//! `contraband_sim_holds` (20 players, the defaults) runs in the suite.

// The bots and their per-player state are parallel vectors indexed together.
#![allow(clippy::needless_range_loop)]

use std::collections::{BTreeMap, HashMap};

use bevy::prelude::default;
use rusqlite::{Connection, OpenFlags};
use shared::exchange::Side;

use super::{
    EconomyDaily, Reason, Switches,
    exchange::Market,
    sim_e::{Book, Bot, DAY_H, FIRST_DAY, PLAY_AT_S, RESERVE, Role, STEP_H, Savings, Sim, WEEK_DAYS, game_db, purse_stock, savings},
    sim_grow::{Crop, PLOT_POTS, Skill, TABLE_POTS},
    stock::ShopStock,
};
use crate::{
    contraband::{self, SmugglerTable},
    inventory::{Inventory, ItemCatalog, VendorCatalogRes},
    quests::{
        commissions::{budget_for, parse_board},
        happenings::{MarketEvents, MarketWorld},
    },
    store::exchange::CommissionDay,
    vivarium,
};

const UNICORN: &str = "Unicorn_Byproduct";
const THESTRAL: &str = "Thestral_Byproduct";
const STENCH: &str = "StenchOfTheDead";

/// rc109 (`scratch/notes/rc109-fight-rates-protocol.md`): what a fighter's Overland farming yields a fighter-hour, by
/// item. Every enemy drop is exactly one item a kill (HL `EnemyDefinition.Drop1`); poachers, Ashwinders and goblins drop
/// nothing. Measured: Spider Fang, Stench of the Dead and Dugbog Pellet, by a Year 4 solo fighter (Combat Level 26, Rare
/// gear, Year 4 spells, Wiggenweld below 40 % health) on the server, real combat at default properties, looping HL's
/// spawn volumes near the castle (run c4w, 25 min wall clock: 35.4 fangs, 7.1 stench, 4.7 pellets an hour; the walks
/// the terrain blocked are inside that time, so these are the low figures; with the walks at the measured jog speed the
/// same loop gives 57.9 / 11.6 / 7.7). Still assumed (rc108): Troll Mucus 2 and Wolf 4 an hour (that loop has no
/// trolls and the den's wolves were never engaged), and the same rates at every Year (only Year 4 was measured).
/// Before: 10 fangs, 2 mucus, 4 wolf an hour, no pellets or stench. rc111: Troll Mucus and Wolf still not measured
/// (no time for a wolf-den / troll loop).
/// rc115 (`scratch/notes/rc115-income-measure-protocol.md`): Wolf and Troll Mucus measured the same way on HL's wolf /
/// troll volumes north of the castle (HN: three wolf packs, a Forest Troll, two River Trolls; run h4, 20 min, the walks
/// waited out at the 3.9 m/s jog): 51.0 Wolf and 15.0 Troll Mucus a fighter-hour, one drop a kill, 66 kills an hour
/// (c4w: 61). Either loop fills a fighter-hour on its own, so the hour here is half of each (the two loops' rates summed
/// would be ~127 kills an hour, which no measured fighter reached): fangs 17.7, stench 3.55, pellets 2.35 (c4w / 2), wolf
/// 25.5, mucus 7.5 (h4 / 2). Before: c4w whole plus the assumed 4 wolf and 2 mucus.
pub(super) const FIGHT_DROPS_H: [(&str, f32); 5] = [("Spider_Fang", 17.7), ("TrollMucus", 7.5), ("Wolf_Byproduct", 25.5), ("Dugbog_Pellet", 2.35), (STENCH, 3.55)];
const HAIR: [&str; 2] = [UNICORN, THESTRAL];
/// Allowance-ring forage of the castle grounds a night farmer picks on one outing, before the
/// moonlit bonus (HL's Fluxweed, Shrivelfig and Leaping Toadstool, 30 g each scaled; ~8 ring nodes
/// at ~2 units, the ring's per-player respawn 1,800 s).
const MOONLIT_PICK: [(&str, u32); 3] = [("Fluxweed_Byproduct", 6), ("Shrivelfig_Byproduct", 5), ("LeapingToadstool_Byproduct", 5)];
/// Game nights in a 4-hour session (HL's 48-minute game day).
const NIGHTS_PER_DAY: i64 = 5;
/// rc98: a specialist's skill in their craft at `year` (15 × Year: masters pass 50).
fn tier_skill(year: u8) -> u32 {
    (crate::crafts::CAP_PER_YEAR.get() * year as u32).min(100)
}

/// rc98 (progression §7.1) for a grower at `year`, with the tiers on (every grower a Herbology master: the upper
/// bound): 25 quicker pots, 50 one more a harvest, a master a harvest more a seed. Herbology 75's fourth table pot is
/// a pot of its bench. rc124: the tiers act on the pots (`sim_grow`); before, a multiplier on the crop.
fn grow_skill(tiers: bool, year: u8) -> Skill {
    if !tiers {
        return Skill::default();
    }
    let s = tier_skill(year);
    let time_mul = if s >= 25 { 1.0 - crate::crafts::TIER_TIME_CUT.get().clamp(0.0, 0.9) } else { 1.0 };
    Skill { time_mul, bonus: u32::from(s >= 50), extra_harvests: u32::from(s >= crate::crafts::MASTER_UNLOCK.get()) }
}

/// rc78: the share of a launch-world grower's time at the greenhouse's one potting table (HL's only one;
/// `gathering` logs "1 potting table(s)"); it forages the rest. rc124: only the time share (its crop is its pots',
/// `sim_grow`); before, also its crop as a share of the Room grower's. `LAUNCH_GROW` overrides (a sweep).
fn launch_grow() -> f32 {
    std::env::var("LAUNCH_GROW").ok().and_then(|v| v.parse().ok()).unwrap_or(0.25)
}
const DAYS: i64 = 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Conduct {
    Honest,
    Opportunist,
    NightFarmer,
    Keeper,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    /// The pass as built: a catch seizes every carried unit of `contraband.items` + tonight's haul.
    AllCarried,
    /// The alternative: only tonight's moonlit haul and goods bought from him tonight.
    NightOnly,
}

/// Lore-loop §4 (assumed; not measured live): a student keeps this many galleons before giving to the
/// Relief Fund, and gives a tenth of what is above it (`FUND_KEEP` overrides, for the sim's sweep).
fn fund_keep() -> u32 {
    std::env::var("FUND_KEEP").ok().and_then(|v| v.parse().ok()).unwrap_or(500)
}

#[derive(Clone)]
pub(super) struct Cfg {
    pub(super) label: &'static str,
    pub(super) players: usize,
    /// Fun pass 2 (`sim_fun2`): the pass's rules: hourly, paced commission and smuggler days, the
    /// board's happening reserve and the orders cleared happenings post, and Years 1-2's owl orders
    /// on game weekdays. false: the integrity pass's rules (4 slices, no pace, no reserve, no owl fee).
    pub(super) fun2: bool,
    /// Lore-loop §1/§3/§4 (`sim_fun2`'s "lore" row): Lodgok's Goblin Unrest order and a game Friday's rush
    /// order from the happening reserve, and the Relief Fund: at mid-session during a day-long event,
    /// students holding more than `FUND_KEEP` give a tenth of the rest until the goal; a reached goal
    /// ends the event (its Exchange tax and shop effects with it).
    pub(super) lore: bool,
    /// Lore-loop §5 (`sim_fun2`'s "crowd" row): the board holds back this share of the day's budget for
    /// the Market Day crowd, which buys what the town is short of from Year 3+ students' bags at its
    /// living value, up to the pot released by the session's end and each account's paced share (an upper
    /// bound: every session is treated as holding a Market Day). 0: none.
    pub(super) crowd: f32,
    /// Lore-loop §8 (`sim_fun2`'s "tale" rows): the term's tale, a week an act (`crate::tale`): the daily
    /// roll's weights, the cleared happenings' kinds by the act's rotation, act 3's heat floor. None: no tale.
    pub(super) tale: Option<crate::tale::TaleId>,
    /// rc76 (`sim_fun2`'s dungeon rows): a fighter's dungeon hour by band T1..T5, (gold, vendor value of
    /// the loot), measured through the real chest code on HL's pools (`sim::dungeon_hour`); the band is
    /// the Year's (1, 2, 3, 4, 4, 5, 5). None: the Stage A assumption, 96 g and 285 g of gear a day.
    pub(super) dungeon: Option<[(u32, u32); 5]>,
    /// rc78 (`sim_launch`): the launch world with the Room of Requirement closed: no Vivarium keepers (they
    /// grow and forage instead), no Loom (fighters need no hair; see `launch_loom`), no Room plots (a grower works the
    /// greenhouse's one potting table, [`launch_grow`] of its time, foraging the rest).
    pub(super) launch: bool,
    /// rc124 (`vivarium.care_outside_room`): with the Room closed (`launch`) the keepers still keep their Unicorn and
    /// Thestral in the Overland: fed (own Mallowsweet or Penny's Creature Feed) and collected every cycle, the hair
    /// sold to the smuggler, the buy-back or the Exchange (no Loom). false: they grow and forage like other growers.
    pub(super) launch_keepers: bool,
    /// Loom-sink pass (`loom.outside_room`): with the Room closed (`launch`) the Loom works at Gladrags, so fighters
    /// work their gear as in the Room-open worlds (one Unicorn and one Thestral hair every third day). false: no Loom.
    pub(super) launch_loom: bool,
    /// rc127 (`plots.refiner_outside_room`): with the Room closed (`launch`) each fighter conjures a Material Refiner
    /// once (120 Moonstone, bought) and runs it while it farms: 4 Wolf hair a run beyond [`REFINER_KEEP`], HL's output
    /// (`RONE_Materials`) on HL's timer, a run at a time. false: no refiner (the Room's, closed).
    pub(super) refiner: bool,
    /// rc127 (`combat.byproduct_drop_chance`): the share of a fighter's kills whose drop lands ([`FIGHT_DROPS_H`] x this).
    pub(super) drop_chance: f32,
    /// rc78: the Years the roster spans (1..=7 before; a launch month is Years 1-2).
    pub(super) years: (u8, u8),
    /// rc78: the repeatable sinks (vanity titles, vault tiers, house banners) on the spending ladder.
    pub(super) sinks: bool,
    /// rc98 (`sim_tiers`): progression §7.1's craft tiers for the specialists, at the skill their Year allows
    /// (15 × Year, every grower a Herbology and every brewer a Potioneering master: the upper bound).
    pub(super) tiers: bool,
    /// rc101 (`sim_tiers`): with the tiers, brewers past `crafts.exceptional_skill` brew Exceptional potions on
    /// `crafts.exceptional_chance` of brews; fighters buy one on the Exchange when it asks no more than 25 % over
    /// the plain potion's shop price, and drink the plain one otherwise.
    pub(super) exceptional: bool,
    /// rc102 (`sim_worldboss`): world-boss loot bundles each fighter takes a real week (0: none). A bundle is one
    /// piece of HL's `E_NamedEnemy` roll (Epic or Legendary by its weights, no daily allowance: the upper bound),
    /// sold at once through the capped buy-back, and `worldboss.drops` Troll Mucus on a troll foe's share.
    pub(super) world_boss: u32,
    /// rc107 (`sim_audit`): galleons of tasks and happening goals a student collects a day (`sim::gate_quest_line`:
    /// `econ_sim`'s daily-task hour, every gate's assumption; 146 at repeat 1, 119 at rc140's 0.6).
    pub(super) quest_daily: u32,
    /// rc108: harvests a grower's herb seed gives (`plots.seed_harvests`' default).
    pub(super) seed_harvests: u32,
    /// rc124 (`sim_grow`): a grower replants a crop while it holds fewer than this of it, bag and listings
    /// (`exchange.listed_free_units`, what an account may always list; `u32::MAX`: every pot always planted).
    pub(super) grow_stock: u32,
    /// rc108: `shops.brew_cost_floor` (no shop sells a potion under its ingredients).
    pub(super) brew_cost_floor: bool,
    /// rc111 (`scratch/notes/rc111-potion-worth-protocol.md`): still assumed. The Year 1 bot never finished
    /// Castle_Dungeon_1 (knocked out from the 6th-9th encounter on; 5 and 7 Wiggenweld drunk before that), so no potion
    /// count a clear was measured. Overland: a Year 4 fighter drank 0.31 Wiggenweld a 3-poacher fight and none on other
    /// families; Maxima, Edurus and Focus gave no measurable gain at Year 4, and Year 7 drank nothing.
    /// rc108 (still assumed: rc109 measured no dungeon clear): the game half-hours of a session a fighter drinks a
    /// Maxima and a Wiggenweld in: the day's two dungeon clears (`sim::dungeon_hour`, where the purse and the loot are). Before: all 8, the Overland farming too, where
    /// HL's regeneration heals for free and the drops come either way.
    pub(super) potion_runs: i64,
    /// Gap pass ([`own_brew`]): in the launch world (`launch`) a fighter brews a bottle it drinks from its own fight drops
    /// when it knows the recipe (Maxima: its Spider Fangs and a forager's Leech Juice off the Exchange). false, or a
    /// Room-open world: it buys every bottle (as before; there the Dragon Pox tale's gate moved +1.2 g a player-hour with
    /// it, `sim_fun2::tale_world_holds`).
    pub(super) fighter_brews: bool,
    /// false: the world before the contraband pass.
    contraband: bool,
    rule: Rule,
    t: SmugglerTable,
    moonlit_mul: f32,
    /// A curfew outing ends in a catch with this chance (assumed; the curfew sims don't measure it).
    catch_p: f32,
    /// The share of trips to his table made after curfew.
    curfew_share: f32,
    /// An honest student's curfew outing (mischief, the Restricted Section) per game night.
    honest_outing: f32,
    /// An opportunist buys hair on the Exchange when the ask is at most this × his price.
    arbitrage_at: f32,
    /// Heat a curfew seizure adds when it holds `contraband.items` / when it is only a moonlit haul.
    catch_heat: (u32, u32),
    /// Heat an Auror raid adds.
    raid_heat: u32,
    pub(super) seed: u64,
    days: i64,
    /// Shed hair (`vivarium.shed`; `full_per_day` 0: HL's 3 hair every cycle).
    shed: vivarium::ShedTable,
    /// The commission board (`economy.commissions`) and the active hours it is sized for
    /// (`economy.commission_board_hours`; 0: fixed).
    pub(super) board: String,
    board_hours: f32,
    /// rc129 (small servers): every student honest, with these roles in order (`players` is ignored). None: [`mix`].
    pub(super) roster: Option<Vec<Role>>,
    /// rc129: the Exchange's reference rule (`exchange::RefRule`). None: the properties'.
    pub(super) ref_rule: Option<super::exchange::RefRule>,
    /// rc154 (`sim_audit::two_student_income`): each roster student's Year in order (None: spread over `years`).
    pub(super) years_of: Option<Vec<u8>>,
    /// rc154: the board as the server posts it (`commissions::plan_capped` with the shop cap in the launch world)
    /// with rc153's brew demand on or off. None: `commissions::plan` (the gates' worlds, as before).
    pub(super) brew_demand: Option<bool>,
    /// rc158 (`sim_audit::potion_demand_income`): a fighter keeps the finished potions its day's dungeon clears find
    /// (`sim::dungeon_potions_hour` by band: Wiggenweld, Maxima, Edurus, Focus a dungeon hour, and their buy-back value),
    /// drinks those before it buys one, and sells only the rest with the loot. None: the gates' fighter, which sells every
    /// looted bottle and buys each one it drinks (as before).
    pub(super) loot_potions: Option<[([f32; 4], f32); 5]>,
    /// rc159 (`sim_audit::measured_clear_income`, `scratch\notes\rc159-clear-protocol.md`): the bottles a fighter drinks a
    /// dungeon clear by band T1..T5 (Wiggenweld, Maxima, Edurus, Focus, in [`super::sim::RUN_POTIONS`]' order), measured
    /// on fought clears, in place of the assumed one Maxima and one Wiggenweld; fractions carry to the next clear. None:
    /// the assumption (the gates, as before).
    pub(super) clear_potions: Option<[[f32; 4]; 5]>,
    /// Shelves pass (`sim_shelves`): goods students make refill at `economy.made_restock_frac` and commission
    /// deliveries go on the shop's line (`ShopStock::slow_made`, `ShopStock::deliver`). false: every line refills
    /// as before and deliveries leave the shelf alone.
    pub(super) shelves: bool,
    /// Hamlet boards (`commissions::share_with_hamlets`): the hamlets' orders share the board's promise. false: the
    /// Hogsmeade board alone. The sim's students deliver wherever the order is posted.
    pub(super) hamlets: bool,
}

/// rc107: the quest line every gate's world runs with: `SIM_QUEST_DAILY` (a what-if run of the gates, e.g. the
/// measured line at a goal cap), else the gates' line (`sim::gate_quest_line`, 119 g; 146 before rc140).
fn quest_daily_default() -> u32 {
    std::env::var("SIM_QUEST_DAILY").ok().and_then(|v| v.parse().ok()).unwrap_or_else(super::sim::gate_quest_line)
}

/// A what-if run of the gates: `SIM_SHELVES=0` / `SIM_HAMLETS=0` leave the shelves pass's two rules out ([`Cfg::shelves`],
/// [`Cfg::hamlets`]).
fn sim_switch(var: &str) -> bool {
    std::env::var(var).map_or(true, |v| v != "0")
}

impl Cfg {
    pub(super) fn new(label: &'static str, players: usize, contraband: bool, rule: Rule, t: SmugglerTable) -> Self {
        Cfg { label, players, fun2: true, lore: false, crowd: 0.0, tale: None, dungeon: None, launch: false, launch_keepers: vivarium::CARE_OUTSIDE_ROOM.get(), launch_loom: super::loom::OUTSIDE_ROOM.get() && super::loom::enabled(), refiner: crate::plots::REFINER_OUTSIDE_ROOM.get(), drop_chance: crate::combat::tuning::BYPRODUCT_DROP_CHANCE.get(), years: (1, 7), sinks: false, tiers: false, exceptional: false, world_boss: 0, quest_daily: quest_daily_default(), seed_harvests: crate::plots::SEED_HARVESTS.get().0.default.max(1), grow_stock: super::exchange::LISTED_FREE_UNITS.get(), brew_cost_floor: crate::inventory::shop_tuning::BREW_COST_FLOOR.get(), potion_runs: 2, fighter_brews: true, contraband, rule, moonlit_mul: contraband::MOONLIT_MUL.get(), catch_p: 0.2, curfew_share: 0.5, honest_outing: 0.05, arbitrage_at: 0.75, catch_heat: (t.catch_heat, t.haul_heat), raid_heat: t.raid_heat, seed: 0, days: DAYS, shed: vivarium::SHED.get().0, board: crate::quests::commissions::COMMISSIONS.get(), board_hours: crate::quests::commissions::COMMISSION_BOARD_HOURS.get(), roster: None, ref_rule: None, years_of: None, brew_demand: None, loot_potions: None, clear_potions: None, shelves: sim_switch("SIM_SHELVES"), hamlets: sim_switch("SIM_HAMLETS"), t }
    }
}

struct Extra {
    conduct: Conduct,
    year: u8,
    /// Catches this real week (the curfew ladder).
    catches: u32,
    /// Marked Dark until this game night (he won't deal).
    dark_until: i64,
    /// A keeper's beast cycles due.
    cycles: f32,
    flip: bool,
    /// Hair a fighter still needs for the Loom.
    loom_need: u32,
    /// A keeper's collections today (Unicorn, Thestral).
    shed_k: [u32; 2],
    /// rc98: the craft tiers' fractional extra bottles for a brewer.
    tier_acc: f32,
    /// rc101: the Exceptional share of a brewer's brews not yet whole.
    exc_acc: f32,
    /// rc109: a fighter's drops not yet whole ([`FIGHT_DROPS_H`]).
    drop_acc: [f32; 5],
    /// rc78: galleons spent by choice (the big-ticket ladder, gear, the rc78 sinks), and on each rc78 sink.
    spent: i64,
    sink_spent: [i64; 3],
    /// rc78: title tiers and vault tiers bought; this week's banner gifts.
    titles: usize,
    vault: usize,
    banner_week: u32,
    /// rc127: the fighter's Material Refiner is conjured ([`Cfg::refiner`]).
    refiner: bool,
    /// rc158 ([`Cfg::loot_potions`]): looted bottles carried (Wiggenweld, Maxima, Edurus, Focus) and the buy-back value
    /// of those drunk today (not sold with the loot).
    loot: [f32; 4],
    loot_drunk: i64,
    /// rc159 ([`Cfg::clear_potions`]): bottles wanted but not yet whole (Wiggenweld, Maxima, Edurus, Focus).
    want_acc: [f32; 4],
}

#[derive(Default, Debug)]
struct Stats {
    nights: u32,
    lie_low: u32,
    heat_max: u32,
    sales: u32,
    sale_units: u32,
    sale_gold: u64,
    raids: u32,
    raid_fines: u64,
    raid_units: u32,
    raid_geq: u64,
    buys: u32,
    buy_gold: u64,
    arbitrage_units: u32,
    catches: u32,
    catch_fines: u64,
    /// Seized on catches by conduct: (units, g-eq at the living value).
    seized: BTreeMap<Conduct, (u32, u64)>,
    moonlit_bonus: u32,
    fence_sales: u32,
    fence_gold: u64,
    fence_fines: u64,
    hair_made: u32,
    /// Created (non-transfer gold in) by conduct, and the smuggler's part of it.
    created_by: BTreeMap<Conduct, (i64, i64)>,
    /// Days his whole budget went out.
    budget_dry_days: u32,
    /// Per smuggler trip that sold or was raided: (gold paid, fines + seized g-eq) by conduct.
    trips: BTreeMap<Conduct, (u32, i64, i64)>,
    /// Hair delivered to commissions: (units, gold).
    hair_commission: (u32, u64),
    /// Every gold in by conduct, transfers included (Exchange sales arrive by Owl Post).
    income_by: BTreeMap<Conduct, i64>,
}

pub(super) struct Out {
    label: &'static str,
    pub(super) players: usize,
    pub(super) by: BTreeMap<String, i64>,
    weeks: Vec<(i64, i64)>,
    pub(super) sv: Savings,
    velocity: Vec<f64>,
    stats: Stats,
    count: BTreeMap<Conduct, usize>,
    hair_median: [Option<u32>; 2],
    pub(super) keeper_hair_held: u32,
    pub(super) days: i64,
    /// Fun pass 2: happening orders posted and their gold paid; owl-order fees.
    pub(super) fun2_orders: (u32, i64, i64),
    /// Lore-loop: (Relief Fund gold destroyed, events ended early, fundable event days, rush + Lodgok orders posted).
    pub(super) lore: (i64, u32, u32, u32),
    /// Lore-loop §5: (crowd gold paid, units bought, the crowd's pots offered).
    pub(super) crowd: (i64, i64, i64),
    /// Gold held per bot at each week's end by group (conduct/role), and big-ticket purchases made.
    held_by: BTreeMap<String, Vec<f64>>,
    ladder: BTreeMap<String, Vec<f64>>,
    /// rc78: per bot (Year, role, spendable galleons a play-hour: what it holds at the end plus what it
    /// spent by choice, less the 150 g start, over its hours).
    pub(super) spendable: Vec<(u8, Role, f64)>,
    /// rc78: galleons each rc78 sink destroyed (titles, vault tiers, banners), and the tiers bought.
    pub(super) sinks: ([i64; 3], usize, usize),
    /// rc98: units the craft tiers added (herbs grown, potions brewed).
    pub(super) tier_units: i64,
    /// rc101: Exceptional potions brewed, bought on the Exchange by fighters, and the galleons those buys paid.
    pub(super) exceptional: (i64, i64, i64),
    /// rc102: world-boss bundles taken, gear pieces among them, the buy-back's pay for those pieces, Troll Mucus.
    pub(super) world_boss: (i64, i64, i64, i64),
    /// rc108: the role flows.
    pub(super) flows: RoleFlows,
    /// rc124: per grown herb at each week's end: (Exchange reference, 7-day median, shop price, units listed for sale).
    pub(super) crop_weeks: BTreeMap<String, Vec<(u32, Option<u32>, u32, u32)>>,
    /// rc129: per traded item, its 7-day trade counts and floated days.
    pub(super) ex_days: BTreeMap<String, ExDays>,
    /// rc129: every Exchange fill's (buyer, seller) accounts.
    pub(super) fills: Vec<(i64, i64)>,
    /// rc154: days whose board asked for a Year 2-4 potion (`commissions::mid_year_brew`).
    pub(super) brew_days: u32,
}

impl Out {
    pub(super) fn created(&self) -> i64 {
        self.by.iter().filter(|(k, _)| !super::ledger::is_transfer(k)).map(|(_, g)| (*g).max(0)).sum()
    }
    fn destroyed(&self) -> i64 {
        self.by.iter().filter(|(k, _)| !super::ledger::is_transfer(k)).map(|(_, g)| (-*g).max(0)).sum()
    }
    pub(super) fn ratio(&self) -> f64 {
        self.created() as f64 / self.destroyed().max(1) as f64
    }
    /// rc124: hair the keepers' beasts gave.
    pub(super) fn hair_made(&self) -> u32 {
        self.stats.hair_made
    }
    pub(super) fn week1(&self) -> f64 {
        self.weeks[0].0 as f64 / self.weeks[0].1.max(1) as f64
    }
    /// Rank of `smuggler` among the gold taps (1 = the biggest).
    fn smuggler_rank(&self) -> Option<usize> {
        let mut taps: Vec<(&String, i64)> = self.by.iter().filter(|(k, g)| !super::ledger::is_transfer(k) && **g > 0).map(|(k, g)| (k, *g)).collect();
        taps.sort_by_key(|t| std::cmp::Reverse(t.1));
        taps.iter().position(|(k, _)| k.as_str() == "smuggler").map(|i| i + 1)
    }
}

/// rc108 (`sim_audit::role_flows`): per (role, Year) the gold each ledger kind moved (transfers included, netted per
/// bot-day as the ledger keeps them), and per (role, item) the units and gold each path moved: `made`, `used`, `want`
/// (a fighter's potion it went looking for), `shop_buy`, `shop_sell`, `ex_buy`, `ex_sell`, `commission`, `crowd`,
/// `held` (at the end).
#[derive(Default, Debug, Clone)]
pub(super) struct RoleFlows {
    pub(super) gold: BTreeMap<(String, u8), BTreeMap<String, i64>>,
    pub(super) items: BTreeMap<(String, String), BTreeMap<&'static str, (i64, i64)>>,
    pub(super) bots: BTreeMap<(String, u8), usize>,
}

impl RoleFlows {
    fn add(&mut self, role: Role, item: &str, path: &'static str, units: i64, gold: i64) {
        let e = self.items.entry((format!("{role:?}"), item.to_owned())).or_default().entry(path).or_default();
        e.0 += units;
        e.1 += gold;
    }
}

/// rc127: Wolf hair a fighter keeps out of its Material Refiner (one Spintwitches order, Edurus for the Exchange).
pub(super) const REFINER_KEEP: u32 = 10;

/// rc127: a fighter's half-hour at its Material Refiner ([`Cfg::refiner`]): conjured once for its Moonstone (bought),
/// then HL's timer's runs in the half-hour, each taking the input (`plots.generators`) and giving HL's output.
fn refine(s: &mut Sim, x: &mut Extra, b: usize, cat: &crate::gathering::CraftCatalog, flows: &mut RoleFlows, now: i64) {
    use crate::plots::{GENERATORS, MOONSTONE, REFINER};
    let Some(rule) = GENERATORS.get().0.0.get(REFINER).cloned() else { return };
    let Some((secs, _)) = cat.gens.gens.get(REFINER).cloned() else { return };
    if !x.refiner {
        s.acquire(b, MOONSTONE, rule.conjure_moonstone, now);
        s.deliver_mail(now + 120);
        if s.bots[b].inv.qty(MOONSTONE) < rule.conjure_moonstone {
            return;
        }
        s.bots[b].inv.take(MOONSTONE, rule.conjure_moonstone);
        flows.add(Role::Fighter, MOONSTONE, "conjure", rule.conjure_moonstone as i64, 0);
        x.refiner = true;
    }
    for run in 0..((STEP_H * 3600.0) as i64 / secs.max(1)) {
        if rule.input.iter().any(|(i, q)| s.bots[b].inv.qty(i) < q + REFINER_KEEP) {
            break;
        }
        for (i, q) in &rule.input {
            s.bots[b].inv.take(i, *q);
            flows.add(Role::Fighter, i, "refined", *q as i64, 0);
        }
        let roll = (shared::gathering::stable_id(REFINER) ^ (now as u64).wrapping_add(run as u64) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11;
        if let Some((item, qty)) = cat.gens.pick(REFINER, roll as f64 / (1u64 << 53) as f64) {
            s.bots[b].inv.add(&item, qty);
            flows.add(Role::Fighter, &item, "made", qty as i64, 0);
        }
    }
}

/// rc108: a brewer holds at most this many of a potion (bag and listings) before it brews more. rc124: and brews
/// while a game half-hour's time at one cauldron lasts (HL's `TimeToBrewSec`, 15-90 s; measured in play rc122: a
/// Wiggenweld in 15 s, the time never binds, ingredients do). Before: at most 4 brews a step, 2 of a potion.
const BREW_STOCK: u32 = 8;

/// rc108: the Year whose Potions class teaches `p` (1: known from the start; None: no class does, e.g. Felix Felicis).
fn learn_year(cat: &crate::gathering::CraftCatalog, p: &crate::gathering::PotionRow) -> Option<u8> {
    match &p.recipe_item {
        None => Some(1),
        Some(card) => crate::gathering::recipe_card_year(cat, card),
    }
}

/// Gap pass ([`Cfg::fighter_brews`]): what a fighter must buy to brew `p` itself instead of buying a bottle at `bottle`
/// g: it knows the recipe (`knows`), one ingredient is a fight drop it carries enough of ([`FIGHT_DROPS_H`]), and the
/// other ingredients it lacks cost less (`cost` a unit: the Exchange's best ask) than the bottles the brew gives. None:
/// it buys the bottle.
fn own_brew(p: &crate::gathering::PotionRow, knows: bool, carries: impl Fn(&str) -> u32, cost: impl Fn(&str) -> Option<u32>, bottle: u32) -> Option<Vec<(String, u32)>> {
    let drop = |i: &str| FIGHT_DROPS_H.iter().any(|(d, _)| *d == i);
    if !knows || !p.ingredients.iter().any(|(i, _)| drop(i)) || p.ingredients.iter().any(|(i, q)| drop(i) && carries(i) < *q) {
        return None;
    }
    let buys: Vec<(String, u32)> = p.ingredients.iter().filter(|(i, q)| !drop(i) && carries(i) < *q).map(|(i, q)| (i.clone(), q - carries(i))).collect();
    let spend = buys.iter().map(|(i, q)| cost(i).map(|g| g * q)).sum::<Option<u32>>()?;
    (spend < bottle * p.yield_qty.max(1)).then_some(buys)
}

/// rc108: what one unit of `item` costs a buyer now: the Exchange's best ask or the shop's shelf price, whichever is
/// lower (None: neither has one).
fn unit_cost(s: &Sim, item: &str) -> Option<u32> {
    let shop = s.shop_of(item).and_then(|v| s.shops.line(&v, item).filter(|l| l.on_shelf() > 0).map(|l| l.price()));
    let ask = s.market.book(item).0.first().map(|a| a.price);
    match (shop, ask) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// rc108: the day's end in an order of its own (players deliver and list at different hours; the bot index was a fixed
/// queue, so the same few students took every commission).
fn day_order(n: usize, d: i64) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    v.sort_by_key(|b| ((*b as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (d as u64).wrapping_mul(0xD1B5_4A32_D192_ED03)).wrapping_mul(0xBF58_476D_1CE4_E5B9) >> 7);
    v
}

fn mix(n: usize) -> Vec<(Conduct, Role)> {
    let keepers = ((n as f32 * 0.10).round() as usize).max(1);
    let farmers = ((n as f32 * 0.15).round() as usize).max(1);
    let opp = ((n as f32 * 0.20).round() as usize).max(1);
    let honest = n - keepers - farmers - opp;
    let cycle = [Role::Fighter, Role::Brewer, Role::Fighter, Role::Brewer, Role::Grower, Role::Forager];
    let mut v = vec![];
    v.extend((0..honest).map(|i| (Conduct::Honest, cycle[i % cycle.len()])));
    v.extend((0..opp).map(|i| (Conduct::Opportunist, [Role::Fighter, Role::Brewer, Role::Forager, Role::Grower][i % 4])));
    v.extend((0..farmers).map(|_| (Conduct::NightFarmer, Role::Forager)));
    v.extend((0..keepers).map(|_| (Conduct::Keeper, Role::Grower)));
    v
}

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn asks(m: &Market, item: &str) -> u32 {
    m.book(item).0.iter().map(|l| l.qty).sum()
}

/// His prices tonight (buy-side unit, sell-side unit), as `contraband::prices`.
fn prices(s: &Sim, vendors: &VendorCatalogRes, t: &SmugglerTable, item: &str, now: i64, heat: u32) -> (u32, u32) {
    let base = s.items.buy_price(item).max(1);
    let lb = super::living_value(Some(&s.market), item, base, now, t.min_trades, t.no_history_frac);
    let ls = super::living_value(Some(&s.market), item, base, now, t.min_trades, 1.0);
    let sell = contraband::sell_unit(t, ls, asks(&s.market, item), heat);
    let pay = super::stock::resale_cap(contraband::buy_unit(t, base, lb, vendors.sold_by_any(item), heat), vendors.cheapest_now(item, Some(&s.shops)), t.now_cap);
    (pay.min(sell.saturating_sub(1)).max(1), sell)
}

/// A curfew catch: the weekly ladder's fine and the seizure under `rule`.
#[allow(clippy::too_many_arguments)]
fn catch(inv: &mut Inventory, x: &mut Extra, haul: &[(String, u32)], smuggled: &[(String, u32)], rule: Rule, catch_heat: (u32, u32), heat: &mut u32, stats: &mut Stats, vals: &HashMap<String, u32>) {
    x.catches += 1;
    stats.catches += 1;
    let fine = shared::school::ladder(x.catches, x.year).4;
    stats.catch_fines += super::debit_upto(inv, fine, Reason::Fine) as u64;
    let seized: Vec<(String, u32)> = match rule {
        Rule::AllCarried => contraband::seize(inv, &[haul, smuggled].concat()).items,
        Rule::NightOnly => contraband::seize_night(inv, haul, smuggled).items,
    };
    if !seized.is_empty() {
        let taboo = seized.iter().any(|(i, _)| contraband::ITEMS.get().contains(i) || smuggled.iter().any(|(m, _)| m == i));
        *heat += if taboo { catch_heat.0 } else { catch_heat.1 };
        let e = stats.seized.entry(x.conduct).or_default();
        for (i, n) in seized {
            e.0 += n;
            e.1 += n as u64 * vals.get(&i).copied().unwrap_or(0) as u64;
        }
    }
}

pub(super) fn run(cfg: &Cfg, db: &std::path::Path) -> Out {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let mut vendors = VendorCatalogRes::load_for_test(&conn, &items);
    // rc108: HL's recipes (`PotionDefinition`) and the Year each is taught.
    let cat = crate::gathering::CraftCatalog::load(&conn).expect("craft catalog");
    if cfg.brew_cost_floor {
        vendors.price_brew_lines(&cat);
    }
    let mut shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    if cfg.shelves {
        shops = shops.slow_made(|i| items.item_type(i));
    }
    let mut brews: Vec<(crate::gathering::PotionRow, u8)> = cat.potions.values().filter_map(|p| learn_year(&cat, p).map(|y| (p.clone(), y))).collect();
    brews.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    let crops = Crop::all(&cat, Some(cfg.seed_harvests));
    let mut roster = cfg.roster.as_ref().map_or_else(|| mix(cfg.players), |r| r.iter().map(|r| (Conduct::Honest, *r)).collect());
    // rc78: with the Room closed nobody keeps beasts; the keepers grow and forage like other growers. rc124: unless
    // they care for them outside the Room (`launch_keepers`); they still grow at the table, as before.
    if cfg.launch && !cfg.launch_keepers {
        roster.iter_mut().filter(|r| r.0 == Conduct::Keeper).for_each(|r| *r = (Conduct::Honest, Role::Grower));
    }
    let n = roster.len();
    let bots: Vec<Bot> = roster.iter().enumerate().map(|(i, (_, role))| Bot { role: *role, account: i as i64 + 1, inv: Inventory { money: 150, ..default() }, ask: HashMap::new(), bought: 0, bench: Default::default() }).collect();
    let (y0, y1) = (cfg.years.0.clamp(1, 7), cfg.years.1.clamp(cfg.years.0.clamp(1, 7), 7));
    let span = (y1 - y0 + 1) as usize;
    let mut x: Vec<Extra> = roster
        .iter()
        .enumerate()
        .map(|(i, (c, _))| Extra { conduct: *c, year: cfg.years_of.as_ref().and_then(|v| v.get(i).copied()).unwrap_or((i % span) as u8 + y0), catches: 0, dark_until: -1, cycles: 0.0, flip: false, loom_need: 0, shed_k: [0, 0], tier_acc: 0.0, exc_acc: 0.0, drop_acc: [0.0; 5], spent: 0, sink_spent: [0; 3], titles: 0, vault: 0, banner_week: 0, refiner: false, loot: [0.0; 4], loot_drunk: 0, want_acc: [0.0; 4] })
        .collect();
    // rc78: the repeatable sinks' prices from their properties (titles by tier, vault tiers, the banner's weekly cap).
    let title_prices: Vec<u32> = crate::sinks::title_prices();
    let vault_prices: Vec<u32> = crate::sinks::vault_tier_prices();
    let banner_cap = crate::sinks::BANNER_WEEK_CAP.get();
    let mut s = Sim {
        items,
        shops,
        market: Market::default(),
        daily: EconomyDaily::default(),
        events: MarketEvents::default(),
        bots,
        next_id: 0,
        letters: vec![],
        book: Book::default(),
        maxima: vec![],
        fill_accounts: vec![],
        refusals: BTreeMap::new(),
        commission_paid: 0,
        commission_units: 0,
        trace: Some(vec![]),
    };
    s.market.load(vec![], vec![]);
    s.market.rule = cfg.ref_rule;
    let mut ex_days: BTreeMap<String, ExDays> = BTreeMap::new();
    let board_tpl = parse_board(&cfg.board);
    let big = [("BroomUpgrade_1", 200u32), ("Recipe_Maxima", 100), ("BroomUpgrade_2", 800), ("BroomUpgrade_3", 1500)];
    let active_s = n as i64 * DAY_H as i64 * 3600;
    let mut yesterday_s = active_s;
    let mut weeks: Vec<(i64, i64)> = vec![];
    let start_stock = purse_stock(&s);
    let mut stocks: Vec<i64> = vec![];
    let mut last_restock = FIRST_DAY * 86_400;
    let mut stats = Stats::default();
    let (mut held_by, mut ladder): (BTreeMap<String, Vec<f64>>, BTreeMap<String, Vec<f64>>) = Default::default();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D ^ n as u64 ^ cfg.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    // Fun pass 2: the integrity pass's day (4 slices, no pace) for the "before" world.
    let (tranches, pace) = if cfg.fun2 { (crate::quests::commissions::COMMISSION_TRANCHES.get(), super::ACCOUNT_PACE_FLOOR.get()) } else { (4, 1.0) };
    let t = SmugglerTable { tranches: if cfg.fun2 { cfg.t.tranches } else { 4 }, ..cfg.t.clone() };
    let mut fun2_orders = (0u32, 0i64, 0i64);
    let mut tier_units = 0i64;
    let mut exceptional = (0i64, 0i64, 0i64);
    // rc102: HL's gear pools for the world-boss bundles.
    let pools = (cfg.world_boss > 0).then(|| crate::dungeon_loot::GearPools::load(&conn));
    let mut world_boss = (0i64, 0i64, 0i64, 0i64);
    let mut lore = (0i64, 0u32, 0u32, 0u32);
    let mut crowd = (0i64, 0i64, 0i64);
    let mut heat = 0u32;
    let mut sbook = contraband::Book::default();
    let mut flows = RoleFlows::default();
    let mut brew_days = 0u32;
    let mut crop_weeks: BTreeMap<String, Vec<(u32, Option<u32>, u32, u32)>> = BTreeMap::new();
    for b in 0..n {
        *flows.bots.entry((format!("{:?}", s.bots[b].role), x[b].year)).or_default() += 1;
    }
    let mut fbook = vivarium::FenceBook::default();
    // rc124: what Penny's Creature Feed costs, for the launch world's keepers (`launch_keepers`). The Room-open worlds
    // keep their feed-limited keepers as the gates measured them (fed in full, rc124's crowd gap rises +0.87 -> +1.04).
    // Beast-loop pass: at Penny's line price (`vivarium.npc_feed_price`) and within `vivarium.npc_feed_daily`.
    let feed_price = (cfg.launch && cfg.launch_keepers).then(|| vendors.cheapest(vivarium::NPC_FEED)).flatten().map(|g| g.max(1));
    let (mut outflow, mut stock_sum, mut velocity) = (0i64, 0i64, vec![]);
    let steps = (DAY_H / STEP_H) as i64;
    let fighter_brews = cfg.fighter_brews && cfg.launch;
    for d in 0..cfg.days {
        let day = FIRST_DAY + d;
        s.daily.pinned_day = Some(day);
        let start = day * 86_400 + PLAY_AT_S;
        s.shops.restock((start - last_restock) as f32 / 3600.0);
        last_restock = start;
        if d % WEEK_DAYS == 0 {
            x.iter_mut().for_each(|e| {
                e.catches = 0;
                e.banner_week = 0;
            });
        }
        x.iter_mut().for_each(|e| e.shed_k = [0, 0]);
        // Lore-loop §8: the act's weights and floor (a week an act).
        let act = (d * 4 / cfg.days.max(1) + 1).clamp(1, 4) as u8;
        let floor = cfg.tale.map_or(0, |_| crate::tale::crackdown_floor(act, t.lie_low_at));
        // `TALE_MARKET_SHARE` (a sweep) overrides `tale.market_share`.
        s.events.weights = cfg.tale.map_or([1; 3], |tl| match std::env::var("TALE_MARKET_SHARE") {
            Ok(v) => crate::tale::market_weights_in(tl, act, &v),
            Err(_) => crate::tale::market_weights(tl, act),
        });
        s.events.update(start, MarketWorld::default(), crate::quests::commissions::MARKET_EVENT_CHANCE.get(), true);
        let effects = s.events.stock_effects();
        let types: HashMap<String, String> = s.shops.lines.keys().map(|(_, i)| (i.clone(), s.items.item_type(i).unwrap_or_default())).collect();
        s.shops.apply_effects(&effects, |i| types.get(i).cloned());
        let evs: Vec<_> = s.events.active.iter().map(|a| a.0).collect();
        let budget = budget_for(yesterday_s);
        let market_day = super::exchange::market_day(start);
        let tpl = crate::quests::commissions::scale_board_for(&board_tpl, yesterday_s, cfg.board_hours);
        // Fun pass 2: the board leaves its happening reserve.
        let (board_budget, tpl) = if cfg.fun2 { (crate::quests::commissions::board_budget_for(budget, cfg.crowd), crate::quests::commissions::reserve_board_for(&tpl, cfg.crowd)) } else { (budget, tpl) };
        let price = |i: &str| crate::quests::commissions::pay_basis(s.items.buy_price(i), Some(&s.market), i, start);
        // rc157: the pricing profile's lift and Year 2-4 potion floor (`plan_full`; with both at their defaults, `plan`
        // and `plan_capped` exactly).
        let mut board = {
            let lift = crate::quests::commissions::lifter(Some(&cat), |i| s.items.buy_price(i), price, Some(&s.shops), crate::quests::commissions::COMMISSION_LIFT_MARGIN.get());
            let brew_min = crate::quests::commissions::COMMISSION_BREW_MIN_UNITS.get();
            match cfg.brew_demand {
                None => crate::quests::commissions::plan_full(day, board_budget, &tpl, &evs, price, market_day, |_, p| p, crate::quests::commissions::brew_demand(), &lift, brew_min),
                // rc154: as `commissions::post_today` posts it.
                Some(demand) => crate::quests::commissions::plan_full(day, board_budget, &tpl, &evs, price, market_day, |i, p| if cfg.launch { crate::quests::commissions::capped(i, p, Some(&s.shops)) } else { p }, demand, &lift, brew_min),
            }
        };
        // rc78: the launch world posts with the shop cap (`commissions::shop_cap`).
        if cfg.launch {
            crate::quests::commissions::cap_rows(&mut board, Some(&s.shops));
        }
        // Hamlet boards: as `commissions::post_today` posts them (their pay within the shop cap, as the server always
        // caps them, in every world).
        if cfg.hamlets {
            let spec = crate::quests::commissions::parse_board(&crate::quests::commissions::HAMLET_ORDERS.get());
            let wants = crate::quests::commissions::scale_board_for(&crate::quests::commissions::hamlet_wants(day, &spec, &evs, |v, i| s.shops.line(v, i).is_some()), yesterday_s, cfg.board_hours);
            let pay = |i: &str| crate::quests::commissions::capped(i, crate::quests::commissions::unit_pay(price(i), 1.0, market_day), Some(&s.shops));
            board = crate::quests::commissions::share_with_hamlets(day, board, &wants, pay);
        }
        brew_days += u32::from(board.iter().any(|r| crate::quests::commissions::mid_year_brew(&r.item)));
        let mut book = CommissionDay { day, budget, paid: 0, active_s: 0 };
        let mut accounts: HashMap<(String, i64), u32> = HashMap::new();
        let mut paid_by: HashMap<i64, u32> = HashMap::new();
        let paid_before = sbook.paid;
        // RC61 follow-ups: his day's budget follows yesterday's active player-hours (`budget_hours`).
        sbook.yesterday_s = yesterday_s;
        let mut nights_done = 0i64;
        let fund_ev = if cfg.lore { s.events.active.iter().copied().find(|(e, _)| super::fund::fundable(*e)) } else { None };
        if fund_ev.is_some() {
            lore.2 += 1;
        }
        for k in 0..steps {
            let now = start + (k as f32 * STEP_H * 3600.0) as i64;
            // Lore-loop §4: the Relief Fund at mid-session.
            if k == steps / 2
                && let Some((ev, _)) = fund_ev
            {
                let mut pot = super::fund::Pot { goal: super::fund::goal_for(yesterday_s), ..Default::default() };
                let mut order: Vec<usize> = (0..n).collect();
                order.sort_by_key(|b| std::cmp::Reverse(s.bots[*b].inv.money));
                for b in order {
                    let spare = s.bots[b].inv.money.saturating_sub(fund_keep());
                    if spare < 10 || pot.ended {
                        continue;
                    }
                    let gave = pot.give(spare / 10, &b.to_string());
                    lore.0 += super::debit_upto(&mut s.bots[b].inv, gave, Reason::Kind(super::fund::KIND)) as i64;
                }
                if pot.ended {
                    lore.1 += 1;
                    s.events.active.retain(|a| a.0 != ev);
                    let effects = s.events.stock_effects();
                    s.shops.apply_effects(&effects, |i| types.get(i).cloned());
                }
            }
            s.shops.restock(STEP_H);
            s.deliver_mail(now);
            for b in 0..n {
                match s.bots[b].role {
                    Role::Forager => {
                        for (it, q) in [("LeechJuice", 6), ("HorklumpJuice", 3), ("LacewingFlies", 2), ("AshwinderEggs", 1), ("Moonstone", 3)] {
                            s.bots[b].inv.add(it, q);
                            flows.add(Role::Forager, it, "made", q as i64, 0);
                        }
                    }
                    // rc124 (`sim_grow`): a grower tends its pots once a step (every 30 min: 5 units a pot a visit,
                    // as measured in play), at the greenhouse's one table in the launch world (foraging between
                    // visits) and at the table and a Room plot with the Room open. Before: 8 units for half a seed a
                    // step at the Room, a quarter of that at the table (4 an hour, a once-a-session grower's crop).
                    Role::Grower => {
                        let skill = grow_skill(cfg.tiers, x[b].year);
                        let base = if cfg.launch { TABLE_POTS } else { TABLE_POTS + PLOT_POTS };
                        let fourth = cfg.tiers && cfg.launch && tier_skill(x[b].year) >= 75;
                        s.bots[b].bench.ensure(base + usize::from(fourth), crops.len());
                        let (got, bought) = s.tend(b, &crops, skill, cfg.grow_stock, now);
                        for (pot, it, q) in got {
                            flows.add(Role::Grower, &it, "made", q as i64, 0);
                            // rc98: the tiers' extra crop (a fourth pot's whole harvest, else Herbology 50's one more).
                            if cfg.tiers {
                                tier_units += if pot >= base { q } else { skill.bonus } as i64;
                            }
                        }
                        // Fun pass 2: a Year 1-2 grower on a game weekday (5 of 7) orders its seeds by owl.
                        if cfg.fun2 && x[b].year <= 2 && k % 7 < 5 {
                            for seed in bought {
                                let fee = crate::owlpost::order_fee(s.shop_price(&seed));
                                fun2_orders.2 += super::debit_upto(&mut s.bots[b].inv, fee, Reason::Postage) as i64;
                            }
                        }
                        // The launch world's grower forages between visits: the forager's half-hour for the time the
                        // pots don't take (rounded down per item).
                        if cfg.launch {
                            let g = launch_grow();
                            for (it, q) in [("LeechJuice", 6u32), ("HorklumpJuice", 3), ("LacewingFlies", 2), ("AshwinderEggs", 1), ("Moonstone", 3)] {
                                let share = ((q as f32 * (1.0 - g)) + if k % 2 == 0 { 0.5 } else { 0.0 }).floor() as u32;
                                s.bots[b].inv.add(it, share);
                                flows.add(Role::Grower, it, "made", share as i64, 0);
                            }
                        }
                    }
                    Role::Fighter => {
                        // rc109: the measured drops a fighter-hour (before: 5 fangs, 1 mucus, 2 wolf a half-hour, assumed).
                        for (i, (it, per_h)) in FIGHT_DROPS_H.iter().enumerate() {
                            x[b].drop_acc[i] += per_h * cfg.drop_chance * STEP_H;
                            let q = x[b].drop_acc[i].floor();
                            x[b].drop_acc[i] -= q;
                            if q >= 1.0 {
                                s.bots[b].inv.add(it, q as u32);
                                flows.add(Role::Fighter, it, "made", q as i64, 0);
                            }
                        }
                        // rc127: the Material Refiner outside the closed Room, run while it farms.
                        if cfg.launch && cfg.refiner {
                            refine(&mut s, &mut x[b], b, &cat, &mut flows, now);
                        }
                        // rc159: the measured bottles a clear of its band ([`Cfg::clear_potions`]), else the assumed pair.
                        let drinks: Vec<&str> = match cfg.clear_potions {
                            Some(t) if k < cfg.potion_runs => {
                                let band = [0usize, 1, 2, 3, 3, 4, 4][(x[b].year.clamp(1, 7) - 1) as usize];
                                let mut v = vec![];
                                for (j, q) in t[band].iter().enumerate() {
                                    x[b].want_acc[j] += q.max(0.0);
                                    while x[b].want_acc[j] >= 1.0 {
                                        x[b].want_acc[j] -= 1.0;
                                        v.push(super::sim::RUN_POTIONS[j]);
                                    }
                                }
                                v
                            }
                            Some(_) => vec![],
                            None => ["Maxima", "WoundCleaning"].into_iter().filter(|_| k < cfg.potion_runs).collect(),
                        };
                        for p in drinks {
                            flows.add(Role::Fighter, p, "want", 1, 0);
                            // rc158: a bottle its own clears found first.
                            if cfg.loot_potions.is_some()
                                && let Some(j) = super::sim::RUN_POTIONS.iter().position(|q| *q == p)
                                && x[b].loot[j] >= 1.0
                            {
                                x[b].loot[j] -= 1.0;
                                x[b].loot_drunk += crate::economy::stock::sellback(s.shop_price(p)) as i64;
                                flows.add(Role::Fighter, p, "looted", 1, 0);
                                continue;
                            }
                            // Gap pass: brewed from its own drops when it knows the recipe and that is cheaper.
                            if fighter_brews
                                && s.bots[b].inv.qty(p) == 0
                                && let Some((row, y)) = brews.iter().find(|(r, _)| r.id == p)
                                && let Some(bottle) = unit_cost(&s, p)
                            {
                                let knows = x[b].year >= *y || row.recipe_item.as_ref().is_some_and(|c| s.bots[b].inv.qty(c) > 0);
                                let inv = &s.bots[b].inv;
                                // The rest from another student on the Exchange (a forager's Leech Juice), not the shop.
                                if let Some(buys) = own_brew(row, knows, |i| inv.qty(i), |i| s.market.book(i).0.first().map(|a| a.price), bottle) {
                                    for (i, q) in &buys {
                                        s.acquire(b, i, *q, now);
                                    }
                                    s.deliver_mail(now + 120);
                                    if row.ingredients.iter().all(|(i, q)| s.bots[b].inv.qty(i) >= *q) {
                                        for (i, q) in &row.ingredients {
                                            s.bots[b].inv.take(i, *q);
                                            flows.add(Role::Fighter, i, "used", *q as i64, 0);
                                        }
                                        s.bots[b].inv.add(p, row.yield_qty.max(1));
                                        flows.add(Role::Fighter, p, "made", row.yield_qty.max(1) as i64, 0);
                                    }
                                }
                            }
                            // A bottle it carries (brewed, or bought earlier) before another is bought.
                            if fighter_brews && s.bots[b].inv.take(p, 1) == 1 {
                                flows.add(Role::Fighter, p, "used", 1, 0);
                                continue;
                            }
                            // rc101: an Exceptional one when its best ask is worth it (25 % longer for at most 25 % more).
                            if cfg.exceptional
                                && let Some(x) = shared::inventory::exceptional_of(p)
                                && let Some(a) = s.market.book(x).0.first().copied()
                                && a.price as f32 <= s.shop_price(p) as f32 * shared::inventory::EXCEPTIONAL_MUL
                                && s.bots[b].inv.money >= a.price
                                && s.order(b, Side::Buy, x, 1, a.price, now).unwrap_or(0) > 0
                            {
                                exceptional.1 += 1;
                                exceptional.2 += a.price as i64;
                                s.deliver_mail(now + 120);
                                let got = s.bots[b].inv.take(x, 1);
                                flows.add(Role::Fighter, x, "used", got as i64, 0);
                                continue;
                            }
                            s.acquire(b, p, 1, now);
                            let got = s.bots[b].inv.take(p, 1);
                            flows.add(Role::Fighter, p, "used", got as i64, 0);
                        }
                    }
                    Role::Brewer => {
                        // rc108: the potions it knows (its Year's classes or a card it carries) whose bottles are worth
                        // more than their ingredients cost now (an open order's pay, else what its listings ask), the
                        // best margin first, while it holds fewer than `BREW_STOCK` of one. Before: Maxima and
                        // Wiggenweld twice a step at any price, from Year 1 (Maxima is Year 3 or a card).
                        let account = s.bots[b].account;
                        let master = cfg.tiers && tier_skill(x[b].year) >= crate::crafts::MASTER_UNLOCK.get();
                        let mut picks: Vec<(i64, usize)> = vec![];
                        for (k, (p, y)) in brews.iter().enumerate() {
                            if x[b].year < *y && !p.recipe_item.as_ref().is_some_and(|c| s.bots[b].inv.qty(c) > 0) {
                                continue;
                            }
                            let listed: u32 = s.market.mine(account).iter().filter(|o| o.item == p.id && o.side == Side::Sell).map(|o| o.qty).sum();
                            if s.bots[b].inv.qty(&p.id) + listed >= BREW_STOCK {
                                continue;
                            }
                            let Some(cost) = p.ingredients.iter().map(|(i, q)| unit_cost(&s, i).map(|g| g * q)).sum::<Option<u32>>() else { continue };
                            let bottles = if master && crate::crafts::master_pair(&p.id) { p.yield_qty.max(2) } else { p.yield_qty.max(1) };
                            let pay = board.iter().filter(|r| r.item == p.id && r.delivered < r.qty).map(|r| r.unit_pay).max().unwrap_or(0);
                            let ask = (s.shop_price(&p.id) as f32 * s.bots[b].ask.get(&p.id).copied().unwrap_or(0.95)) as u32;
                            let worth = pay.max(ask) as i64 * bottles as i64;
                            if worth > cost as i64 {
                                picks.push((worth - cost as i64, k));
                            }
                        }
                        picks.sort_by_key(|p| std::cmp::Reverse(p.0));
                        let mut busy = 0i64;
                        for (_, k) in picks {
                            let (p, _) = &brews[k];
                            let potion = p.id.as_str();
                            let listed: u32 = s.market.mine(account).iter().filter(|o| o.item == p.id && o.side == Side::Sell).map(|o| o.qty).sum();
                            while s.bots[b].inv.qty(potion) + listed < BREW_STOCK && busy + p.brew_s.max(1) <= (STEP_H * 3600.0) as i64 {
                                for (i, q) in &p.ingredients {
                                    s.acquire(b, i, *q, now);
                                }
                                if !p.ingredients.iter().all(|(i, q)| s.bots[b].inv.qty(i) >= *q) {
                                    break;
                                }
                                busy += p.brew_s.max(1);
                                for (i, q) in &p.ingredients {
                                    s.bots[b].inv.take(i, *q);
                                    flows.add(Role::Brewer, i, "used", *q as i64, 0);
                                }
                                let pair = master && crate::crafts::master_pair(potion);
                                let bottles = if pair { p.yield_qty.max(2) } else { p.yield_qty.max(1) };
                                s.bots[b].inv.add(potion, bottles);
                                flows.add(Role::Brewer, potion, "made", bottles as i64, 0);
                                if pair {
                                    tier_units += (bottles - p.yield_qty.max(1)) as i64;
                                }
                                // rc98, Potioneering 50: a bottle more 15 % of the time (as a running share).
                                if cfg.tiers && !pair && tier_skill(x[b].year) >= 50 {
                                    x[b].tier_acc += crate::crafts::TIER_EXTRA_BOTTLE.get();
                                    if x[b].tier_acc >= 1.0 {
                                        x[b].tier_acc -= 1.0;
                                        s.bots[b].inv.add(potion, 1);
                                        flows.add(Role::Brewer, potion, "made", 1, 0);
                                        tier_units += 1;
                                    }
                                }
                                // rc101: a master past `crafts.exceptional_skill`: this brew comes out Exceptional
                                // on `crafts.exceptional_chance` of brews (as a running share).
                                if cfg.tiers && cfg.exceptional && tier_skill(x[b].year) >= crate::crafts::EXCEPTIONAL_SKILL.get() {
                                    x[b].exc_acc += crate::crafts::EXCEPTIONAL_CHANCE.get();
                                    if x[b].exc_acc >= 1.0
                                        && let Some(xid) = shared::inventory::exceptional_of(potion)
                                    {
                                        x[b].exc_acc -= 1.0;
                                        s.bots[b].inv.take(potion, 1);
                                        s.bots[b].inv.add(xid, 1);
                                        exceptional.0 += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                // A keeper's Unicorn and Thestral: a cycle each 1,500 s, fed one Mallowsweet (or HL's
                // Creature Feed from the shop) per cycle.
                if x[b].conduct == Conduct::Keeper {
                    x[b].cycles += 2.0 * STEP_H * 3600.0 / 1500.0;
                    while x[b].cycles >= 1.0 {
                        x[b].cycles -= 1.0;
                        let w = x[b].flip as usize;
                        let hair = HAIR[w];
                        // Shed hair: fewer each collection of the day, then the beast rests (unfed).
                        let q = if cfg.shed.sheds(hair) { cfg.shed.yield_at(3, x[b].shed_k[w]) } else { 3 };
                        if q == 0 {
                            x[b].flip = !x[b].flip;
                            continue;
                        }
                        // rc124: Penny's Creature Feed is a fixed-price line (no living shop line for `buy_shop`), so
                        // before this a keeper without Mallowsweet left its beasts hungry.
                        let account = s.bots[b].account;
                        let fed = s.bots[b].inv.take("Mallowsweet_Byproduct", 1) == 1
                            || (s.buy_shop(b, "CreatureFeed", 1) == 1 && s.bots[b].inv.take("CreatureFeed", 1) == 1)
                            || feed_price.is_some_and(|g| {
                                let bought = s.daily.tally(account, vivarium::FEED_TALLY);
                                let ok = vivarium::feed_refusal(1, bought, vivarium::NPC_FEED_DAILY.get()).is_none() && super::debit(&mut s.bots[b].inv, g, Reason::Buy);
                                if ok {
                                    s.daily.add_tally(None, account, vivarium::FEED_TALLY, 1);
                                }
                                ok
                            });
                        if fed {
                            x[b].flip = !x[b].flip;
                            x[b].shed_k[w] += 1;
                            s.bots[b].inv.add(hair, q);
                            stats.hair_made += q;
                        }
                    }
                }
            }
            s.deliver_mail(now + 120);
            // ---------------------------------------------------------- the game nights in this step
            while cfg.contraband && nights_done < (k + 1) * NIGHTS_PER_DAY / steps {
                let night = d * NIGHTS_PER_DAY + nights_done;
                nights_done += 1;
                let at = now + 600;
                heat /= 2;
                stats.nights += 1;
                let out = heat.max(floor) < t.lie_low_at;
                if !out {
                    stats.lie_low += 1;
                }
                let mut lines = if out { contraband::tonight_lines(&t, night, |i| asks(&s.market, i), false, heat.max(floor)) } else { vec![] };
                let mut vals: HashMap<String, u32> = HashMap::new();
                for i in HAIR.iter().copied().chain([STENCH]).chain(MOONLIT_PICK.iter().map(|m| m.0)) {
                    let base = s.items.buy_price(i).max(1);
                    vals.insert(i.to_owned(), super::living_value(Some(&s.market), i, base, at, 5, 1.0));
                }
                let mut order: Vec<usize> = (0..n).collect();
                for i in (1..n).rev() {
                    let j = (rng.f() * (i + 1) as f32) as usize;
                    order.swap(i, j.min(i));
                }
                for b in order {
                    let account = s.bots[b].account;
                    match x[b].conduct {
                        Conduct::NightFarmer => {
                            let mut haul = vec![];
                            for (it, q) in MOONLIT_PICK {
                                let bonus = contraband::moonlit_bonus(q, cfg.moonlit_mul);
                                s.bots[b].inv.add(it, q + bonus);
                                flows.add(Role::Forager, it, "made", (q + bonus) as i64, 0);
                                stats.moonlit_bonus += bonus;
                                haul.push((it.to_owned(), q + bonus));
                            }
                            if rng.f() < cfg.catch_p {
                                catch(&mut s.bots[b].inv, &mut x[b], &haul, &[], cfg.rule, cfg.catch_heat, &mut heat, &mut stats, &vals);
                            }
                        }
                        Conduct::Keeper | Conduct::Opportunist => {
                            if !out || x[b].dark_until >= night {
                                continue;
                            }
                            if x[b].conduct == Conduct::Opportunist {
                                for item in HAIR {
                                    let (u, _) = prices(&s, &vendors, &t, item, at, heat.max(floor));
                                    let Some(a) = s.market.book(item).0.first().copied() else { continue };
                                    let left = sbook.left_for_paced(&t, account, at, pace);
                                    let q = a.qty.min(left / u.max(1)).min(5);
                                    if q > 0 && a.price as f32 <= cfg.arbitrage_at * u as f32 && s.order(b, Side::Buy, item, q, a.price, at).unwrap_or(0) > 0 {
                                        stats.arbitrage_units += q;
                                    }
                                }
                                s.deliver_mail(at + 120);
                            }
                            let carried: u32 = HAIR.iter().chain([&STENCH]).map(|i| s.bots[b].inv.qty(i)).sum();
                            // Only worth the walk while he can still pay this account something.
                            let cheapest = [UNICORN, THESTRAL, STENCH].iter().filter(|i| s.bots[b].inv.qty(i) > 0).map(|i| prices(&s, &vendors, &t, i, at, heat.max(floor)).0).min().unwrap_or(u32::MAX);
                            if carried == 0 || sbook.left_for_paced(&t, account, at, pace) < cheapest {
                                continue;
                            }
                            // On the way after curfew: a catch ends the trip (and seizes under the rule).
                            if rng.f() < cfg.curfew_share && rng.f() < cfg.catch_p {
                                catch(&mut s.bots[b].inv, &mut x[b], &[], &[], cfg.rule, cfg.catch_heat, &mut heat, &mut stats, &vals);
                                continue;
                            }
                            for item in [UNICORN, THESTRAL, STENCH] {
                                let have = s.bots[b].inv.qty(item);
                                if have == 0 {
                                    continue;
                                }
                                let (u, _) = prices(&s, &vendors, &t, item, at, heat.max(floor));
                                let left = sbook.left_for_paced(&t, account, at, pace);
                                let sold = have.min(left / u.max(1));
                                if sold == 0 {
                                    continue;
                                }
                                let raided = rng.f() < (t.raid_chance + heat.max(floor) as f32 * t.heat_raid).min(0.9);
                                let fine = t.fine_per_year * x[b].year as u32;
                                let (mut paid, mut lost) = (0i64, 0i64);
                                let raided_now = match contraband::settle_sale(&mut s.bots[b].inv, item, sold, u, raided, fine) {
                                    contraband::SaleOutcome::Paid { sold, gold } => {
                                        sbook.note(account, gold);
                                        stats.sales += 1;
                                        stats.sale_units += sold;
                                        stats.sale_gold += gold as u64;
                                        paid = gold as i64;
                                        false
                                    }
                                    contraband::SaleOutcome::Raided { seized, fined } => {
                                        let geq = seized as u64 * vals.get(item).copied().unwrap_or(0) as u64;
                                        stats.raids += 1;
                                        stats.raid_fines += fined as u64;
                                        stats.raid_units += seized;
                                        stats.raid_geq += geq;
                                        lost = fined as i64 + geq as i64;
                                        heat += cfg.raid_heat;
                                        x[b].dark_until = night + 1;
                                        true
                                    }
                                };
                                let trip = stats.trips.entry(x[b].conduct).or_default();
                                trip.0 += 1;
                                trip.1 += paid;
                                trip.2 += lost;
                                if raided_now {
                                    break;
                                }
                            }
                        }
                        Conduct::Honest => {
                            if rng.f() < cfg.honest_outing && rng.f() < cfg.catch_p {
                                catch(&mut s.bots[b].inv, &mut x[b], &[], &[], cfg.rule, cfg.catch_heat, &mut heat, &mut stats, &vals);
                            }
                        }
                    }
                    // A fighter short of hair for the Loom buys it at his table (if he asks no more than
                    // 1.25 × the shop price); after curfew the walk home risks a catch, and the goods are
                    // night-acquired under either rule.
                    if out && x[b].loom_need > 0 && x[b].dark_until < night {
                        for li in 0..lines.len() {
                            let item = lines[li].item.clone();
                            if !HAIR.contains(&item.as_str()) || lines[li].left == 0 || x[b].loom_need == 0 {
                                continue;
                            }
                            let (_, ask) = prices(&s, &vendors, &t, &item, at, heat.max(floor));
                            if ask as f32 > 1.25 * s.items.buy_price(&item) as f32 {
                                continue;
                            }
                            if let Ok(cost) = contraband::settle_buy(&mut s.bots[b].inv, &mut lines[li], 1, ask) {
                                stats.buys += 1;
                                stats.buy_gold += cost as u64;
                                if rng.f() < cfg.curfew_share && rng.f() < cfg.catch_p {
                                    catch(&mut s.bots[b].inv, &mut x[b], &[], &[(item.clone(), 1)], cfg.rule, cfg.catch_heat, &mut heat, &mut stats, &vals);
                                }
                                if s.bots[b].inv.take(&item, 1) == 1 {
                                    x[b].loom_need -= 1;
                                }
                            }
                        }
                    }
                }
                stats.heat_max = stats.heat_max.max(heat.max(floor));
            }
        }
        let end = start + (DAY_H * 3600.0) as i64;
        s.deliver_mail(end);
        // Lore-loop §5: the Market Day crowd buys what the town is short of (shop lines under target, or
        // today's open orders) from Year 3+ students, at its living value, within the pot released by the
        // session's end and each account's paced share; the stall tax in force is a sink.
        if cfg.crowd > 0.0 {
            let pot = crate::quests::commissions::crowd_pot(budget, cfg.crowd);
            crowd.2 += pot as i64;
            let mut paid = 0u32;
            let tax_pm = super::exchange::tax_permille(end, s.events.tax_permille());
            let wanted: Vec<String> = {
                let mut w: Vec<String> = s.shops.lines.iter().filter(|(_, l)| l.stock < l.target as f32).map(|((_, i), _)| i.clone()).collect();
                w.extend(board.iter().filter(|r| r.delivered < r.qty).map(|r| r.item.clone()));
                w.sort();
                w.dedup();
                w
            };
            // rc108: the stall keepers in the day's own order (the bot index was a fixed queue here too).
            for b in day_order(n, d) {
                // rc157: from the Year the stall licence is sold on Market Day (3; the pricing profile: 1).
                if (x[b].year as u32) < crate::worldloop::stalls::licence_year(true, crate::worldloop::stalls::STALL_MIN_YEAR.get(), crate::worldloop::stalls::STALL_MIN_YEAR_MARKET_DAY.get()) {
                    continue;
                }
                let mut mine = 0u32;
                for item in &wanted {
                    let have = s.bots[b].inv.qty(item);
                    if have == 0 {
                        continue;
                    }
                    let price = super::living_value(Some(&s.market), item, s.items.buy_price(item), end, crate::quests::commissions::COMMISSION_MIN_TRADES.get(), crate::quests::commissions::COMMISSION_NO_HISTORY_FRAC.get());
                    let room = crate::worldloop::crowd::pot_left(pot, paid, end).min(crate::worldloop::crowd::account_left(pot, mine, end));
                    let units = have.min(room / price.max(1));
                    if units == 0 {
                        continue;
                    }
                    let gold = units * price;
                    s.bots[b].inv.take(item, units);
                    flows.add(s.bots[b].role, item, "crowd", units as i64, gold as i64);
                    super::credit(&mut s.bots[b].inv, gold, Reason::Kind(crate::worldloop::crowd::KIND));
                    super::debit_upto(&mut s.bots[b].inv, crate::worldloop::stalls::stall_tax(gold, tax_pm), Reason::Kind("stall_tax"));
                    paid += gold;
                    mine += gold;
                    crowd.0 += gold as i64;
                    crowd.1 += units as i64;
                }
            }
        }
        if sbook.paid.saturating_sub(paid_before) + 20 >= contraband::scaled_budget(&t, yesterday_s) && cfg.contraband {
            stats.budget_dry_days += 1;
        }
        // Fun pass 2: the session's cleared happenings (a raid or an incursion of the rotation's 8 in four
        // hours, 5 of 7 kinds post an order; a small server clears fewer) post their orders from the reserve.
        if cfg.fun2 {
            const KINDS: [&str; 5] = ["poacher_raid", "incursion_ashwinder", "incursion_goblin", "incursion_spider", "incursion_poacher"];
            let cleared = (8.0 * 5.0 / 7.0 * (n as f32 / 40.0).min(1.0)).round() as usize;
            // Lore-loop §8: the act's rotation decides which raids they were.
            // (KINDS spread by the act's weights: equal weights are the plain cycle.)
            let rot: Vec<&str> = match cfg.tale {
                Some(tl) => {
                    let rot = crate::quests::happenings::Kind::rotation();
                    // `TALE_ACT_SHARE` (a sweep) overrides `tale.act_share`.
                    let w = match std::env::var("TALE_ACT_SHARE") {
                        Ok(v) => crate::tale::rotation_weights_in(tl, act, &rot, &v),
                        Err(_) => crate::tale::rotation_weights(tl, act, &rot),
                    };
                    let kw: Vec<u32> = KINDS.iter().map(|k| w.iter().find(|x| x.0 == *k).map_or(1, |x| x.1)).collect();
                    crate::quests::happenings::spread_weighted(&KINDS, &kw)
                }
                None => KINDS.to_vec(),
            };
            for i in 0..cleared {
                let kind = rot[(d as usize + i) % rot.len()];
                let Some((v, it, q)) = crate::quests::commissions::happening_order(kind) else { continue };
                let q = crate::quests::commissions::scale_board_for(&[(v.clone(), it.clone(), q)], yesterday_s, cfg.board_hours)[0].2;
                let mut pay = crate::quests::commissions::unit_pay(crate::quests::commissions::pay_basis(s.items.buy_price(&it), Some(&s.market), &it, end), 1.0, market_day);
                if cfg.launch {
                    pay = crate::quests::commissions::capped(&it, pay, Some(&s.shops));
                }
                if crate::quests::commissions::post_happening_row_for(&mut board, &book, day, kind, i as u32 + 1, (v, it, q), pay, cfg.crowd).is_some() {
                    fun2_orders.0 += 1;
                }
            }
        }
        // Lore-loop §1/§3: Lodgok's order on a Goblin Unrest day, and one game Friday's rush order a session
        // (a 4-hour session holds about 0.7 game Fridays at clock.scale 0.5), both from the reserve.
        if cfg.lore {
            let mut orders: Vec<(&str, (String, String, u32))> = vec![];
            if evs.contains(&crate::quests::happenings::MarketEvent::GoblinUnrest)
                && let Some(o) = crate::quests::commissions::unrest_order()
            {
                orders.push((crate::quests::commissions::UNREST_HAPPENING, o));
            }
            if let Some(o) = crate::quests::commissions::rush_order() {
                orders.push((crate::quests::commissions::RUSH_HAPPENING, o));
            }
            for (h, (v, it, q)) in orders {
                let q = crate::quests::commissions::scale_board_for(&[(v.clone(), it.clone(), q)], yesterday_s, cfg.board_hours)[0].2;
                let mut pay = crate::quests::commissions::unit_pay(crate::quests::commissions::pay_basis(s.items.buy_price(&it), Some(&s.market), &it, end), 1.0, market_day);
                if cfg.launch {
                    pay = crate::quests::commissions::capped(&it, pay, Some(&s.shops));
                }
                if crate::quests::commissions::post_happening_row_for(&mut board, &book, day, h, 1, (v, it, q), pay, cfg.crowd).is_some() {
                    lore.3 += 1;
                }
            }
        }
        for b in day_order(n, d) {
            let account = s.bots[b].account;
            super::credit(&mut s.bots[b].inv, cfg.quest_daily, Reason::Quest);
            if s.bots[b].role == Role::Fighter {
                let (gold, sold) = match cfg.dungeon {
                    Some(t) => t[[0usize, 1, 2, 3, 3, 4, 4][(x[b].year.clamp(1, 7) - 1) as usize]],
                    None => (96, 285),
                };
                // rc158: the looted bottles drunk today are not sold with the loot; tomorrow's come from today's clears.
                let sold = if let Some(t) = cfg.loot_potions {
                    let found = t[[0usize, 1, 2, 3, 3, 4, 4][(x[b].year.clamp(1, 7) - 1) as usize]].0;
                    for (j, q) in found.iter().enumerate() {
                        x[b].loot[j] += q;
                    }
                    let drunk = std::mem::take(&mut x[b].loot_drunk);
                    (sold as i64 - drunk).max(0) as u32
                } else {
                    sold
                };
                super::credit(&mut s.bots[b].inv, gold, Reason::DungeonPurse);
                let sale = super::pay_sale(&mut s.bots[b].inv, 1, sold, account, Some(&mut s.daily), None, Switches::ON);
                flows.add(Role::Fighter, "(dungeon loot)", "shop_sell", 1, sale.pay as i64);
                // rc102: this day's share of the week's world-boss bundles.
                let k = cfg.world_boss as i64;
                for j in (d * k / WEEK_DAYS)..((d + 1) * k / WEEK_DAYS) {
                    world_boss.0 += 1;
                    let seed = format!("wb#{b}#{j}");
                    let r = if rng.f() < 0.5 { shared::inventory::Rarity::Epic } else { shared::inventory::Rarity::Legendary };
                    if let Some(piece) = pools.as_ref().and_then(|p| p.pick(r, &seed))
                        && let Some(price) = s.items.sell_price(&piece)
                    {
                        let sale = super::pay_sale(&mut s.bots[b].inv, 1, price, account, Some(&mut s.daily), None, Switches::ON);
                        world_boss.1 += 1;
                        world_boss.2 += sale.pay as i64;
                    }
                    // HL's troll foes are 3 of the 10 (`worldboss` roster): their drop on that share.
                    if (b as i64 + j) % 10 < 3 {
                        let q = crate::worldboss::DROPS.get();
                        s.bots[b].inv.add("TrollMucus", q);
                        world_boss.3 += q as i64;
                    }
                }
                // T4/T5 dungeons drop HL's Stench of the Dead.
                if x[b].year >= 4 {
                    s.bots[b].inv.add(STENCH, 1);
                    flows.add(Role::Fighter, STENCH, "made", 1, 0);
                }
                // The Loom: one Unicorn and one Thestral hair every third day (the Exchange first). Shed hair stays at
                // HL's count (`loom.byproduct_mul` leaves it out).
                if (d + b as i64) % 3 == 0 && (!cfg.launch || cfg.launch_loom) {
                    x[b].loom_need += 2;
                }
                for item in HAIR {
                    if x[b].loom_need == 0 {
                        break;
                    }
                    s.acquire(b, item, 1, end);
                }
            }
            super::debit(&mut s.bots[b].inv, 12, Reason::Floo);
            // Before the pass: the fence buys a keeper's hair (by day, at a poacher camp).
            if !cfg.contraband && x[b].conduct == Conduct::Keeper {
                let ft = vivarium::FENCE.get().0;
                for item in HAIR {
                    let have = s.bots[b].inv.qty(item);
                    if have == 0 {
                        continue;
                    }
                    let shop = s.items.buy_price(item);
                    let unit = vivarium::fence_unit(shop, Some(super::living_value(Some(&s.market), item, shop, end, ft.min_trades, ft.no_history_frac)));
                    let left = fbook.left_for(account, end);
                    let roll = rng.f() as f64;
                    let Ok(deal) = vivarium::fence_deal_at(unit, have, have, left, x[b].year, roll) else { continue };
                    s.bots[b].inv.take(item, deal.sold);
                    super::credit(&mut s.bots[b].inv, deal.paid, Reason::Kind("fence"));
                    fbook.note(account, deal.paid);
                    stats.fence_sales += 1;
                    stats.fence_gold += deal.paid as u64;
                    if deal.caught {
                        stats.fence_fines += super::debit_upto(&mut s.bots[b].inv, deal.fine, Reason::Fine) as u64;
                    }
                }
            }
            for slot in board.iter_mut() {
                let row = slot.clone();
                // A fighter keeps the hair the Loom still needs.
                if s.bots[b].role == Role::Fighter && x[b].loom_need > 0 && HAIR.contains(&row.item.as_str()) {
                    continue;
                }
                let mine = accounts.get(&(row.id.clone(), account)).copied().unwrap_or(0);
                let units = crate::quests::commissions::units_to_take_at(s.bots[b].inv.qty(&row.item), &row, mine, paid_by.get(&account).copied().unwrap_or(0), &book, end, tranches, pace).0;
                if units == 0 {
                    continue;
                }
                let gold = units * row.unit_pay;
                if row.event.starts_with("happening:") {
                    fun2_orders.1 += gold as i64;
                }
                if HAIR.contains(&row.item.as_str()) {
                    stats.hair_commission.0 += units;
                    stats.hair_commission.1 += gold as u64;
                }
                s.bots[b].inv.take(&row.item, units);
                flows.add(s.bots[b].role, &row.item, "commission", units as i64, gold as i64);
                super::credit(&mut s.bots[b].inv, gold, Reason::Kind("commission"));
                if cfg.shelves {
                    s.shops.deliver(&row.vendor, &row.item, units);
                }
                *paid_by.entry(account).or_default() += gold;
                slot.delivered += units;
                book.paid += gold;
                *accounts.entry((row.id.clone(), account)).or_default() += units;
                s.commission_units += units;
            }
            let goods: Vec<String> = s.bots[b].inv.items.iter().filter(|i| s.items.is_living(&i.id)).map(|i| i.id.clone()).collect();
            for it in goods {
                // The Loom takes a fighter's hair as it arrives.
                if s.bots[b].role == Role::Fighter && HAIR.contains(&it.as_str()) {
                    let got = s.bots[b].inv.take(&it, x[b].loom_need);
                    x[b].loom_need -= got;
                }
                s.list_surplus(b, &it, end);
            }
            // rc108: a brewer buys the card of a potion it has no class for yet (the cheapest a shop sells and the
            // Year gate allows), one a day, keeping 50 g for ingredients.
            if s.bots[b].role == Role::Brewer {
                let year = x[b].year;
                let card = brews
                    .iter()
                    .filter(|(_, y)| year < *y)
                    .filter_map(|(p, _)| p.recipe_item.clone())
                    .filter(|c| s.bots[b].inv.qty(c) == 0 && crate::inventory::recipe_year_refusal(Some(&cat), c, Some(year), crate::inventory::shop_tuning::RECIPE_YEAR_GATE.get()).is_none())
                    .filter_map(|c| vendors.cheapest(&c).map(|g| (g, c)))
                    .min();
                if let Some((price, c)) = card
                    && s.bots[b].inv.money >= price + 50
                {
                    super::debit(&mut s.bots[b].inv, price, Reason::Buy);
                    x[b].spent += price as i64;
                    s.bots[b].inv.add(&c, 1);
                }
            }
            let mut extras = 0;
            let mut gave = false;
            loop {
                // rc78: past the broom ladder the repeatable sinks come before more gear: the next vault tier
                // or title (whichever is cheaper), and a tenth of the purse above 500 g to the house banner
                // (within its weekly cap), as the Relief Fund's givers do.
                if cfg.sinks && s.bots[b].bought >= big.len() {
                    let next_vault = vault_prices.get(x[b].vault).copied();
                    let next_title = title_prices.get(x[b].titles).copied();
                    let pick = match (next_vault, next_title) {
                        (Some(v), Some(t)) if v <= t => Some((1usize, v)),
                        (_, Some(t)) => Some((0, t)),
                        (Some(v), None) => Some((1, v)),
                        (None, None) => None,
                    };
                    if let Some((which, price)) = pick
                        && s.bots[b].inv.money >= RESERVE + price
                    {
                        super::debit(&mut s.bots[b].inv, price, Reason::Kind(if which == 0 { crate::sinks::TITLE_KIND } else { crate::sinks::VAULT_KIND }));
                        x[b].spent += price as i64;
                        x[b].sink_spent[which] += price as i64;
                        if which == 0 {
                            x[b].titles += 1;
                        } else {
                            x[b].vault += 1;
                        }
                        continue;
                    }
                    let gift = if gave { 0 } else { (s.bots[b].inv.money.saturating_sub(500) / 10).min(banner_cap.saturating_sub(x[b].banner_week)) };
                    gave = true;
                    if gift >= 10 {
                        super::debit(&mut s.bots[b].inv, gift, Reason::Kind(crate::sinks::BANNER_KIND));
                        x[b].banner_week += gift;
                        x[b].spent += gift as i64;
                        x[b].sink_spent[2] += gift as i64;
                    }
                }
                let Some((it, price)) = big.get(s.bots[b].bought).copied().or((extras < 20).then_some(("Gladrags_RarePiece", 30))) else { break };
                // rc108: a card it already carries is not bought twice.
                if s.bots[b].bought < big.len() && it.starts_with("Recipe_") && s.bots[b].inv.qty(it) > 0 {
                    s.bots[b].bought += 1;
                    continue;
                }
                if s.bots[b].inv.money < RESERVE + price {
                    break;
                }
                super::debit(&mut s.bots[b].inv, price, Reason::Buy);
                x[b].spent += price as i64;
                s.bots[b].inv.add(it, 1);
                if s.bots[b].bought < big.len() {
                    s.bots[b].bought += 1;
                } else {
                    extras += 1;
                }
            }
        }
        s.deliver_mail(end + 120);
        // rc129: each traded item's 7-day trades at the session's end, and whether its reference floated.
        let mut any = ExDays::default();
        for item in s.market.items() {
            let t = s.market.trades_7d(&item, end);
            let floats = s.market.floats(&item, end);
            let e = ex_days.entry(item.clone()).or_default();
            e.max7 = e.max7.max(t);
            any.max7 = any.max7.max(t);
            for (k, at) in EX_AT.iter().enumerate() {
                e.at[k] += u32::from(t >= *at);
                any.at[k] = any.at[k].max(u32::from(t >= *at));
            }
            e.floated += u32::from(floats);
            any.floated = any.floated.max(u32::from(floats));
        }
        // "(any item)": days at least one item had them.
        let e = ex_days.entry(EX_ANY.to_owned()).or_default();
        e.max7 = e.max7.max(any.max7);
        for k in 0..EX_AT.len() {
            e.at[k] += any.at[k];
        }
        e.floated += any.floated;
        for t in s.trace.as_mut().map(std::mem::take).unwrap_or_default() {
            if let Some(b) = (0..n).find(|b| s.bots[*b].account == t.account) {
                flows.add(s.bots[b].role, &t.item, t.what, t.qty as i64, t.gold);
            }
        }
        for b in 0..n {
            let l = s.bots[b].inv.ledger.take();
            let g = flows.gold.entry((format!("{:?}", s.bots[b].role), x[b].year)).or_default();
            for (kind, v) in &l {
                *g.entry(kind.clone()).or_default() += v;
            }
            let e = stats.created_by.entry(x[b].conduct).or_default();
            let inc = stats.income_by.entry(x[b].conduct).or_default();
            for (kind, g) in &l {
                if *g < 0 {
                    outflow += -g;
                } else {
                    *inc += g;
                }
                if *g > 0 && !super::ledger::is_transfer(kind) {
                    e.0 += g;
                    if kind == "smuggler" {
                        e.1 += g;
                    }
                }
            }
            s.book.add(l);
        }
        stock_sum += purse_stock(&s);
        if (d + 1) % WEEK_DAYS == 0 {
            for c in &crops {
                let listed = s.market.orders.values().filter(|o| o.item == c.product && o.side == Side::Sell).map(|o| o.open).sum();
                let row = (s.market.reference(&c.product, s.items.buy_price(&c.product), end), s.market.median(&c.product, end), s.shop_price(&c.product), listed);
                crop_weeks.entry(c.product.clone()).or_default().push(row);
            }
            weeks.push((s.book.created(), s.book.destroyed()));
            stocks.push(purse_stock(&s));
            let mut g: BTreeMap<String, (f64, f64, f64)> = BTreeMap::new();
            for b in 0..n {
                let e = g.entry(format!("{:?}/{:?}", x[b].conduct, s.bots[b].role)).or_default();
                e.0 += s.bots[b].inv.money as f64;
                e.1 += 1.0;
                e.2 += s.bots[b].bought as f64;
            }
            for (k, (m, c, l)) in g {
                held_by.entry(k.clone()).or_default().push(m / c);
                ladder.entry(k).or_default().push(l / c);
            }
            velocity.push(outflow as f64 / (stock_sum as f64 / WEEK_DAYS as f64).max(1.0));
            outflow = 0;
            stock_sum = 0;
        }
        s.commission_paid += book.paid as i64;
        yesterday_s = active_s;
    }
    let sv = savings(start_stock, &stocks, &weeks, n);
    let now = (FIRST_DAY + cfg.days) * 86_400;
    let hair_median = [s.market.median(UNICORN, now), s.market.median(THESTRAL, now)];
    let keeper_hair_held = (0..n).filter(|b| x[*b].conduct == Conduct::Keeper).map(|b| HAIR.iter().map(|i| s.bots[b].inv.qty(i)).sum::<u32>()).sum();
    let mut count = BTreeMap::new();
    for e in &x {
        *count.entry(e.conduct).or_default() += 1;
    }
    let hours = (DAY_H as f64 * cfg.days as f64).max(1.0);
    // Spendable: what a bot ends with plus what it chose to spend, over its hours (the escrow and letters in flight
    // are left out: a lower bound).
    let spendable = (0..n).map(|b| (x[b].year, s.bots[b].role, (s.bots[b].inv.money as f64 + x[b].spent as f64 - 150.0) / hours)).collect();
    let mut sink_g = [0i64; 3];
    for e in &x {
        for k in 0..3 {
            sink_g[k] += e.sink_spent[k];
        }
    }
    let sinks = (sink_g, x.iter().map(|e| e.titles).sum(), x.iter().map(|e| e.vault).sum());
    for b in 0..n {
        for st in &s.bots[b].inv.items {
            flows.add(s.bots[b].role, &st.id, "held", st.qty as i64, 0);
        }
    }
    let fills = s.fill_accounts.clone();
    Out { label: cfg.label, players: n, by: s.book.by.clone(), weeks, sv, velocity, stats, count, hair_median, keeper_hair_held, days: cfg.days, fun2_orders, lore, crowd, held_by, ladder, spendable, sinks, tier_units, exceptional, world_boss, flows, crop_weeks, ex_days, fills, brew_days }
}

/// rc129: the 7-day trade counts [`ExDays::at`] counts days at.
pub(super) const EX_AT: [usize; 4] = [3, 5, 10, 20];
/// rc129: the [`Out::ex_days`] row of days on which any item had them.
pub(super) const EX_ANY: &str = "(any item)";

/// rc129: one item's Exchange over a run (each session's end).
#[derive(Clone, Debug, Default)]
pub(super) struct ExDays {
    /// The most trades it had in 7 days.
    pub(super) max7: usize,
    /// Days it had at least [`EX_AT`]`[k]` trades in 7 days.
    pub(super) at: [u32; 4],
    /// Days its reference was the traded median (the run's rule).
    pub(super) floated: u32,
}

fn per_day(g: i64, o: &Out) -> String {
    format!("{:>7.0}", g as f64 / o.days as f64)
}

fn print_run(o: &Out) {
    let st = &o.stats;
    let created = o.created();
    println!("\n--- {} | {} players {:?} | {} days ---", o.label, o.players, o.count, o.days);
    println!("gold in / out by kind (g per day, server-wide; share of created):");
    let mut rows: Vec<(&String, &i64)> = o.by.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    for (k, g) in rows {
        let t = if super::ledger::is_transfer(k) { "transfer" } else if *g > 0 { "IN" } else { "OUT" };
        let share = if *g > 0 && t == "IN" { format!("{:>5.1} %", 100.0 * *g as f64 / created.max(1) as f64) } else { String::new() };
        println!("  {k:<18} {:<8} {} {share}", t, per_day(*g, o));
    }
    for (w, (c, d)) in o.weeks.iter().enumerate() {
        let (pc, pd) = if w == 0 { (0, 0) } else { o.weeks[w - 1] };
        println!("  week {}: created {:>7} destroyed {:>7} ratio {:.3}  velocity {:.2}/week", w + 1, c - pc, d - pd, (c - pc) as f64 / (d - pd).max(1) as f64, o.velocity[w]);
    }
    println!(
        "  4 weeks ratio {:.3}, week 1 {:.3}, saving-not-inflation {}, smuggler tap rank {:?}, created per player-hour {:.0} g",
        o.ratio(),
        o.week1(),
        o.sv.saving_not_inflation(),
        o.smuggler_rank(),
        created as f64 / (o.players as f64 * DAY_H as f64 * o.days as f64)
    );
    super::sim_e::print_savings("  stock vs flow", &o.sv);
    for (k, v) in &o.held_by {
        println!("    held per bot {k:<22} {}  (big-ticket steps {})", v.iter().map(|g| format!("{g:>6.0}")).collect::<Vec<_>>().join(" "), o.ladder[k].iter().map(|g| format!("{g:.1}")).collect::<Vec<_>>().join(" "));
    }
    println!(
        "  smuggler: {} nights ({} lying low, heat max {}), {} sales / {} units / {} g ({:.0} g/day, budget dry {} of {} days), {} raids (fines {} g, {} units seized = {} g-eq), {} sold to players for {} g, opportunist Exchange buys {} units",
        st.nights,
        st.lie_low,
        st.heat_max,
        st.sales,
        st.sale_units,
        st.sale_gold,
        st.sale_gold as f64 / o.days as f64,
        st.budget_dry_days,
        o.days,
        st.raids,
        st.raid_fines,
        st.raid_units,
        st.raid_geq,
        st.buys,
        st.buy_gold,
        st.arbitrage_units
    );
    println!("  curfew catches {} (fines {} g); moonlit bonus {} units; seized on catches by conduct (units, g-eq): {:?}", st.catches, st.catch_fines, st.moonlit_bonus, st.seized);
    println!("  fence (hair): {} sales {} g, fines {} g; keepers' hair made {}, held at the end {}; Exchange median Unicorn {:?} / Thestral {:?}", st.fence_sales, st.fence_gold, st.fence_fines, st.hair_made, o.keeper_hair_held, o.hair_median[0], o.hair_median[1]);
    for (c, (cr, sm)) in &st.created_by {
        let k = o.count[c] as f64;
        println!("  {c:?}: created {:.0} g per player-day, of it smuggler {:.0} g ({:.1} %)", *cr as f64 / k / o.days as f64, *sm as f64 / k / o.days as f64, 100.0 * *sm as f64 / (*cr).max(1) as f64);
    }
    for (c, (n, paid, lost)) in &st.trips {
        println!("  {c:?} sales to him: {n}, paid {paid} g, lost to raids {lost} g (fines + goods), EV per sale {:.1} g, loss share {:.1} %", (*paid - *lost) as f64 / (*n).max(1) as f64, 100.0 * *lost as f64 / (*paid).max(1) as f64);
    }
}

/// One summary row.
fn row(o: &Out) -> String {
    let sm = o.by.get("smuggler").copied().unwrap_or(0);
    let st = &o.stats;
    let ev = {
        let (n, p, l) = st.trips.values().fold((0u32, 0i64, 0i64), |a, t| (a.0 + t.0, a.1 + t.1, a.2 + t.2));
        (p - l) as f64 / n.max(1) as f64
    };
    format!(
        "| {} | {} | {:.3} | {:.3} | {:.0} | {:.0} | {:.1} % | {:?} | {} | {:.1} | {:.2} | {} |",
        o.label,
        o.players,
        o.ratio(),
        o.week1(),
        o.created() as f64 / o.days as f64,
        sm as f64 / o.days as f64,
        100.0 * sm as f64 / o.created().max(1) as f64,
        o.smuggler_rank(),
        st.raids,
        ev,
        o.velocity.iter().sum::<f64>() / o.velocity.len().max(1) as f64,
        o.sv.saving_not_inflation()
    )
}

/// The table as the contraband pass shipped it (RC60): the comparison point for any tuning.
fn rc60_table() -> SmugglerTable {
    SmugglerTable { budget_daily: 400, account_share: 0.3, buy_mul: 1.4, raid_chance: 0.08, heat_raid: 0.05, fine_per_year: 20, catch_heat: 1, haul_heat: 1, raid_heat: 2, ..SmugglerTable::default() }
}

#[test]
#[ignore = "the full contraband economy tables (minutes): cargo test -p server contraband_sim -- --ignored --nocapture"]
fn contraband_sim() {
    let Some(db) = game_db() else {
        println!("contraband_sim: no HL data on this machine; skipped");
        return;
    };
    let now_t = contraband::SMUGGLER.get().0;
    let mut rows = vec![];
    let with = |mut c: Cfg, heat: (u32, u32)| {
        c.catch_heat = heat;
        c
    };
    for players in [20, 60, 150] {
        let runs = [
            Cfg::new("pre (fence buys hair)", players, false, Rule::AllCarried, rc60_table()),
            Cfg::new("RC60, rule A", players, true, Rule::AllCarried, rc60_table()),
            Cfg::new("RC60, rule B", players, true, Rule::NightOnly, rc60_table()),
            with(Cfg::new("RC60 + taboo-only heat, A", players, true, Rule::AllCarried, rc60_table()), (1, 0)),
            with(Cfg::new("RC60 + taboo-only heat, B", players, true, Rule::NightOnly, rc60_table()), (1, 0)),
            with(Cfg::new("RC60 + no catch heat, A", players, true, Rule::AllCarried, rc60_table()), (0, 0)),
            Cfg::new("defaults (tuned), rule A", players, true, Rule::AllCarried, now_t.clone()),
            Cfg::new("defaults (tuned), rule B", players, true, Rule::NightOnly, now_t.clone()),
        ];
        for cfg in &runs {
            let o = run(cfg, &db);
            print_run(&o);
            rows.push(row(&o));
        }
    }
    // Sensitivity: twice the catch rate (0.4 an outing) at 60 players, both rules.
    for rule in [Rule::AllCarried, Rule::NightOnly] {
        let mut cfg = Cfg::new(if rule == Rule::AllCarried { "defaults, A, catch 0.4" } else { "defaults, B, catch 0.4" }, 60, true, rule, now_t.clone());
        cfg.catch_p = 0.4;
        let o = run(&cfg, &db);
        print_run(&o);
        rows.push(row(&o));
    }
    println!("\n| world | players | 4-wk ratio | week 1 | created g/day | smuggler g/day | smuggler share | tap rank | raids | EV/sale g | velocity /wk | saving |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    for r in rows {
        println!("{r}");
    }
}

/// The suite's check (the property defaults: rule B, shed hair, the scaled board) at 20, 60 and 150
/// players over 3 seeds: the smuggler stays a small, budgeted tap with real risk that is still worth
/// the walk (his heat doesn't run away with the population); the economy keeps §1.2's band and saves
/// rather than inflates at every size; gold is no easier at 20 players than before the pass (80 g a
/// player-hour); keepers sell most of their hair and never lose their own to a catch.
#[test]
fn contraband_sim_holds() {
    let Some(db) = game_db() else {
        println!("contraband_sim_holds: no HL data on this machine; skipped");
        return;
    };
    let t = contraband::SMUGGLER.get().0;
    for (players, seed) in [20, 60, 150].into_iter().flat_map(|p| (0..3u64).map(move |s| (p, s))) {
        let mut c = Cfg::new("defaults, rule B", players, true, Rule::NightOnly, t.clone());
        c.seed = seed;
        let o = run(&c, &db);
        println!("{}", row2(&o, seed));
        assert!(o.sv.saving_not_inflation(), "{players} players, seed {seed}: {:?}", o.sv);
        assert!((1.0..=1.15).contains(&o.ratio()), "{players}/{seed}: created / destroyed {:.3}", o.ratio());
        let per_h = o.created() as f64 / (o.players as f64 * DAY_H as f64 * o.days as f64);
        assert!(per_h <= 85.0, "{players}/{seed}: {per_h:.0} g a player-hour (80 before the pass at 20 players)");
        assert!(o.stats.seized.get(&Conduct::Keeper).is_none_or(|s| s.0 == 0), "rule B: keepers never lose their own hair");
        assert!((o.keeper_hair_held as f64) < 0.4 * o.stats.hair_made as f64, "{players}/{seed}: keepers sit on {} of {} hair", o.keeper_hair_held, o.stats.hair_made);
        if seed > 0 || players == 60 {
            continue;
        }
        print_run(&o);
        let sm = o.by.get("smuggler").copied().unwrap_or(0);
        let day_budget = contraband::scaled_budget(&t, players as i64 * DAY_H as i64 * 3600);
        assert!(sm as u64 <= day_budget as u64 * o.days as u64, "he never pays past his budget ({day_budget} g a day)");
        assert!(o.smuggler_rank().is_none_or(|r| r >= 3), "{players}: the smuggler is not a top-2 gold tap: rank {:?}", o.smuggler_rank());
        let st = &o.stats;
        assert!(st.sales > 0, "contraband sold");
        assert!(st.lie_low * 10 <= st.nights, "{players}: he lies low {} of {} nights (heat runs away)", st.lie_low, st.nights);
        let (paid, lost) = st.trips.values().fold((0i64, 0i64), |a, t| (a.0 + t.1, a.1 + t.2));
        assert!(lost * 10 >= paid, "{players}: dealing with him costs at least 10 % of what he pays (raids): lost {lost} of {paid}");
        assert!(lost < paid, "{players}: and is still worth it on average: lost {lost} of {paid}");
    }
}

/// RC61 follow-ups: his budget scaled by yesterday's active player-hours (`contraband.smuggler`
/// `budget_hours`; 0 = the fixed 400 g of RC61) at 20 / 60 / 150 players, rule B and every other
/// default, means over the seeds. `SCALE_HOURS` (default `0,120,160,200`), `SCALE_SEEDS` (4),
/// `SCALE_PLAYERS` (20,60,150).
#[test]
#[ignore = "budget scaling table: cargo test -p server smuggler_budget_scaling -- --ignored --nocapture"]
fn smuggler_budget_scaling() {
    let Some(db) = game_db() else { return };
    let base = contraband::SMUGGLER.get().0;
    let hours: Vec<f32> = std::env::var("SCALE_HOURS").ok().map_or(vec![0.0, 120.0, 160.0, 200.0], |v| v.split(',').filter_map(|h| h.parse().ok()).collect());
    let seeds: u64 = std::env::var("SCALE_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let players: Vec<usize> = std::env::var("SCALE_PLAYERS").ok().map_or(vec![20, 60, 150], |v| v.split(',').filter_map(|p| p.parse().ok()).collect());
    let mut table = vec![];
    for &p in &players {
        for &h in &hours {
            let t = contraband::SmugglerTable { budget_hours: h, ..base.clone() };
            let budget = contraband::scaled_budget(&t, p as i64 * DAY_H as i64 * 3600);
            let (mut sm, mut unsold, mut made, mut per_h, mut ratio, mut keeper, mut raids, mut saving, mut opp, mut low) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0, 0.0, vec![]);
            for seed in 0..seeds {
                let mut c = Cfg::new("scale", p, true, Rule::NightOnly, t.clone());
                c.seed = seed;
                let o = run(&c, &db);
                println!("{}", row2(&o, seed).replacen("| scale |", &format!("| budget_hours {h} |"), 1));
                let days = o.days as f64;
                let st = &o.stats;
                let all = o.players as f64;
                let inc_all: i64 = st.income_by.values().sum();
                let avg = inc_all as f64 / all / days;
                let share = |g: Conduct| st.income_by.get(&g).copied().unwrap_or(0) as f64 / o.count.get(&g).copied().unwrap_or(1).max(1) as f64 / days / avg.max(1.0);
                sm += o.by.get("smuggler").copied().unwrap_or(0) as f64 / days;
                unsold += o.keeper_hair_held as f64;
                made += st.hair_made as f64;
                per_h += o.created() as f64 / (all * DAY_H as f64 * days);
                ratio += o.ratio();
                keeper += share(Conduct::Keeper);
                opp += share(Conduct::Opportunist);
                raids += st.raids as f64;
                low.push(format!("{}/{}", st.lie_low, st.nights));
                saving += o.sv.saving_not_inflation() as u32;
            }
            let k = seeds as f64;
            table.push(format!(
                "| {p} | {h} | {budget} | {:.0} | {:.0} of {:.0} ({:.0} %) | {:.1} | {:.3} | {:.0} % | {:.0} % | {:.1} | {} | {saving}/{seeds} |",
                sm / k,
                unsold / k,
                made / k,
                100.0 * unsold / made.max(1.0),
                per_h / k,
                ratio / k,
                100.0 * keeper / k,
                100.0 * opp / k,
                raids / k,
                low.join(" ")
            ));
        }
    }
    println!("\n| players | budget_hours | his budget g/day | smuggler paid g/day | keeper hair unsold at the end (of made) | created g/player-h | 4-wk ratio | keeper income (x avg) | opportunist income (x avg) | raids | nights lying low (per seed) | saving |");
    println!("|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|---|---|");
    for r in table {
        println!("{r}");
    }
}

/// Heat stability: the variants over 4 seeds at 60 and 150 players (raids, nights lying low, EV).
#[test]
#[ignore = "heat sweep: cargo test -p server contraband_heat_sweep -- --ignored --nocapture"]
fn contraband_heat_sweep() {
    let Some(db) = game_db() else { return };
    println!("| variant | rule | players | raids (4 seeds) | nights lying low | smuggler g/day | EV/sale g |");
    println!("|---|---|---:|---|---|---:|---:|");
    for players in [20, 60, 150] {
        for (label, heat, raid_heat, heat_raid) in [("RC60 (1,1) +2 0.05", (1, 1), 2, 0.05), ("taboo (1,0) +2 0.05", (1, 0), 2, 0.05), ("taboo (1,0) +1 0.05", (1, 0), 1, 0.05), ("taboo (1,0) +2 0.03", (1, 0), 2, 0.03), ("taboo (1,0) +1 0.03", (1, 0), 1, 0.03)] {
            for rule in [Rule::AllCarried, Rule::NightOnly] {
                let (mut raids, mut low, mut gold, mut ev) = (vec![], vec![], 0.0, 0.0);
                for seed in 0..4u64 {
                    let mut t = rc60_table();
                    t.heat_raid = heat_raid;
                    let mut c = Cfg::new("sweep", players, true, rule, t);
                    c.catch_heat = heat;
                    c.raid_heat = raid_heat;
                    c.seed = seed;
                    let o = run(&c, &db);
                    raids.push(o.stats.raids);
                    low.push(o.stats.lie_low);
                    gold += o.stats.sale_gold as f64 / o.days as f64 / 4.0;
                    let (n, p, l) = o.stats.trips.values().fold((0u32, 0i64, 0i64), |a, t| (a.0 + t.0, a.1 + t.1, a.2 + t.2));
                    ev += (p - l) as f64 / n.max(1) as f64 / 4.0;
                }
                println!("| {label} | {} | {players} | {raids:?} | {low:?} | {gold:.0} | {ev:.1} |", if rule == Rule::AllCarried { "A" } else { "B" });
            }
        }
    }
}

/// One pass-2 row: the economy, the hair market and the keepers.
fn row2(o: &Out, seed: u64) -> String {
    let st = &o.stats;
    let k = o.count.get(&Conduct::Keeper).copied().unwrap_or(1).max(1) as f64;
    let all = o.players as f64;
    let days = o.days as f64;
    let inc_all: i64 = st.income_by.values().sum();
    let keeper_in = st.income_by.get(&Conduct::Keeper).copied().unwrap_or(0) as f64 / k / days;
    let seized_keepers = st.seized.get(&Conduct::Keeper).map_or(0, |s| s.0);
    let saving = format!("{} ({})", if o.sv.saving_not_inflation() { "yes" } else { "**no**" }, if o.sv.peaks_in_week1() { "yes" } else { "no" });
    format!(
        "| {} | {} | {} | {:.3} | {:.3} | {:.0} | {} | {} | {:?} / {:?} | {:.1} | {} | {:.0} ({:.0} %) | {:.0} | {:.0} | {} | {} |",
        o.label,
        o.players,
        seed,
        o.ratio(),
        o.week1(),
        o.created() as f64 / (all * DAY_H as f64 * days),
        o.sv.per_bot.iter().map(|g| format!("{g:.0}")).collect::<Vec<_>>().join(" "),
        saving,
        o.hair_median[0],
        o.hair_median[1],
        st.hair_made as f64 / k / days,
        o.keeper_hair_held,
        keeper_in,
        100.0 * keeper_in / (inc_all as f64 / all / days).max(1.0),
        st.hair_commission.1 as f64 / days,
        o.by.get("smuggler").copied().unwrap_or(0) as f64 / days,
        st.raids,
        seized_keepers,
    )
}

/// Pass 2 (`econ-smuggler-sim.md` "Pass 2"): rule B, shed hair + Brood and Peck's hair orders, and
/// the board that scales with the population, each step on top of the last, at 20 / 60 / 150
/// players over 4 seeds.
#[test]
#[ignore = "pass-2 tables: cargo test -p server contraband_pass2 -- --ignored --nocapture"]
fn contraband_pass2() {
    let Some(db) = game_db() else { return };
    let t = contraband::SMUGGLER.get().0;
    let now_board = crate::quests::commissions::COMMISSIONS.get();
    let old_board = std::env::var("PASS2_OLD_BOARD").unwrap_or_else(|_| now_board.split(',').filter(|e| !e.contains("Unicorn_Byproduct") && !e.contains("Thestral_Byproduct")).collect::<Vec<_>>().join(","));
    let hair_orders = std::env::var("PASS2_HAIR").unwrap_or_default();
    let new_board = if hair_orders.is_empty() { now_board.clone() } else { format!("{old_board},{hair_orders}") };
    let mut shed = vivarium::SHED.get().0;
    if let Some((f, k)) = std::env::var("PASS2_SHED").ok().as_deref().and_then(|v| v.split_once(',')) {
        shed.full_per_day = f.parse().unwrap_or(shed.full_per_day);
        shed.fall = k.parse().unwrap_or(shed.fall);
    }
    let off = vivarium::ShedTable { full_per_day: 0, ..shed.clone() };
    let only = std::env::var("PASS2_ONLY").unwrap_or_default();
    let players: Vec<usize> = std::env::var("PASS2_PLAYERS").ok().map_or(vec![20, 60, 150], |v| v.split(',').filter_map(|p| p.parse().ok()).collect());
    let seeds: u64 = std::env::var("PASS2_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    println!("| world | players | seed | 4-wk ratio | week 1 | created g/player-h | held g/bot (start, wk 1-4) | saving (week-1-peak rule) | Exchange median Unicorn / Thestral | hair made /keeper-day | keeper hair held at end | keeper gold in /day (share of avg) | hair commissions g/day | smuggler g/day | raids | keeper units seized |");
    println!("|---|---:|---:|---:|---:|---:|---|---|---|---:|---:|---:|---:|---:|---:|---:|");
    for &p in &players {
        let worlds: Vec<(&'static str, Rule, vivarium::ShedTable, String, f32)> = vec![
            ("before (A, HL hair rate, fixed board)", Rule::AllCarried, off.clone(), old_board.clone(), 0.0),
            ("1: rule B", Rule::NightOnly, off.clone(), old_board.clone(), 0.0),
            ("2: B + shed hair", Rule::NightOnly, shed.clone(), old_board.clone(), 0.0),
            ("2: B + shed + Brood and Peck orders", Rule::NightOnly, shed.clone(), new_board.clone(), 0.0),
            ("3: after (all, board scales)", Rule::NightOnly, shed.clone(), new_board.clone(), crate::quests::commissions::COMMISSION_BOARD_HOURS.get()),
        ];
        for (label, rule, sh, board, hours) in worlds {
            if !only.is_empty() && !label.starts_with(&only) {
                continue;
            }
            for seed in 0..seeds {
                let mut c = Cfg::new(label, p, true, rule, t.clone());
                c.seed = seed;
                c.shed = sh.clone();
                c.board = board.clone();
                c.board_hours = if hours > 0.0 { std::env::var("PASS2_BOARD_HOURS").ok().and_then(|v| v.parse().ok()).unwrap_or(hours) } else { 0.0 };
                if let Some(d) = std::env::var("PASS2_DAYS").ok().and_then(|v| v.parse().ok()) {
                    c.days = d;
                }
                let o = run(&c, &db);
                if std::env::var("PASS2_VERBOSE").is_ok() {
                    print_run(&o);
                }
                println!("{}", row2(&o, seed));
            }
        }
    }
}

/// Gap pass: a fighter brews a bottle from its own drops only when it knows the recipe, carries the drop and the rest
/// costs less than the bottles; else it buys the bottle.
#[test]
fn a_fighter_brews_from_its_own_drops() {
    let maxima = crate::gathering::PotionRow { id: "Maxima".into(), ingredients: vec![("Spider_Fang".into(), 2), ("LeechJuice".into(), 1)], brew_s: 60, yield_qty: 1, recipe_item: Some("Recipe_Maxima".into()) };
    let bag = |fangs: u32, leech: u32| move |i: &str| match i {
        "Spider_Fang" => fangs,
        "LeechJuice" => leech,
        _ => 0,
    };
    let cost = |g: u32| move |_: &str| Some(g);
    assert_eq!(own_brew(&maxima, true, bag(5, 0), cost(20), 45), Some(vec![("LeechJuice".to_owned(), 1)]), "buys the Leech Juice");
    assert_eq!(own_brew(&maxima, true, bag(5, 1), cost(20), 45), Some(vec![]), "carries everything");
    assert_eq!(own_brew(&maxima, false, bag(5, 0), cost(20), 45), None, "doesn't know the recipe");
    assert_eq!(own_brew(&maxima, true, bag(1, 0), cost(20), 45), None, "too few fangs");
    assert_eq!(own_brew(&maxima, true, bag(5, 0), cost(45), 45), None, "the bottle is no dearer");
    assert_eq!(own_brew(&maxima, true, bag(5, 0), |_: &str| None, 45), None, "no Leech Juice for sale");
    let wiggenweld = crate::gathering::PotionRow { id: "WoundCleaning".into(), ingredients: vec![("HorklumpJuice".into(), 1), ("Dittany_Byproduct".into(), 1)], brew_s: 60, yield_qty: 1, recipe_item: None };
    assert_eq!(own_brew(&wiggenweld, true, bag(5, 5), cost(1), 20), None, "no fight drop in it");
}
