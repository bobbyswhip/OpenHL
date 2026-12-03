//! The live economy, Stage A (docs/design/economy.md §10): one gold ledger, HL's prices on one
//! scale, and budgeted taps. Server only; no wire change.
//!
//! - [`ledger`]: `credit` / `debit` with a [`ledger::Reason`] for every `Inventory.money` writer, so
//!   `audit_log.kind` names the exact faucet or sink.
//! - Prices: `inventory::ItemCatalog` divides HL's `EconomyValue` / `SellPrice` by
//!   [`PRICE_DIVISOR`] (floors [`PRICE_FLOOR`] / 1). Floo Powder is [`FLOO_PRICE_HOGSMEADE`] /
//!   [`FLOO_PRICE_CASTLE`] and can't be sold or banked ([`untradeable`]).
//! - Taps, per account per UTC day ([`EconomyDaily`], store migration 10 `economy_daily`): the NPC
//!   buy-back ([`buyback`]: [`BUYBACK_DAILY`] g at full price, then [`BUYBACK_OVER_FRAC`], at most
//!   [`BUYBACK_DAILY_MAX`] g in all), gear sold
//!   only to a shop that stocks gear, and a dungeon's purse once a day ([`PurseCheck`]). An Overland
//!   chest's Knuts are paid once per account ([`AccountChests`]).
//! - `/economy report [24h|7d]` and `/economy player <name>` ([`report`]).

// Economy Stage E: the Gringotts Exchange and the shops' living stock.
pub mod exchange;
// Lore-loop §4: the Relief Fund (a sink that ends a market event early).
pub mod fund;
pub mod ledger;
// rc157: the recommended pricing profile (off by default).
pub mod profile;
// Economy Stage F: the Enchanted Loom (gear upgrades and traits).
pub mod loom;
pub mod report;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod sim_e;
#[cfg(test)]
mod sim_f;
// Economy integrity (fun review 2026-10-31): the re-roll loop, living values, spread budgets.
#[cfg(test)]
mod sim_integrity;
// Economy Stage G: the week's rhythm and the gold with the world loop.
#[cfg(test)]
mod sim_g;
// Contraband pass: the night smuggler, moonlit harvest and seizures in the economy (econ-smuggler sim).
#[cfg(test)]
mod sim_contraband;
// Fun pass 2: paced taps, happening orders, owl orders in the economy.
#[cfg(test)]
mod sim_fun2;
// rc78 (launch): the economy with the Room of Requirement closed, the launch board and the repeatable sinks.
#[cfg(test)]
mod sim_launch;
// rc98: progression §7.1's craft tiers in the launch world (more goods, no more gold).
#[cfg(test)]
mod sim_tiers;
// rc102: world bosses' loot in the launch world (goods, no gold).
#[cfg(test)]
mod sim_worldboss;
// rc107: the joint gold and resource audit (shop loops, sources, craft margins, stage rates, happenings).
#[cfg(test)]
mod sim_audit;
// rc124: a grower's pots as the game runs them (the sims' crop and seeds).
#[cfg(test)]
mod sim_grow;
// rc132: a student's first week after the first hour, 2 h a day (school, combat XP, tasks and gold by kind).
#[cfg(test)]
mod sim_week;
// rc147: the item census (every obtainable item's sources and uses, the dead ends).
#[cfg(test)]
mod sim_census;
// rc159: a Market Day stall's takings from the crowd as the live server runs it.
#[cfg(test)]
mod sim_market;
// Shelves pass: deliveries stock the shelves, made goods refill slowly, hamlet boards share the budget.
#[cfg(test)]
mod sim_shelves;
// Loom-sink pass: the Loom's draw on the kept beasts' by-products against one keeper's growth.
#[cfg(test)]
mod sim_loom;
// By-product pass: what kept beasts grow an hour against what the world takes every hour, the Loom aside.
#[cfg(test)]
mod sim_byproducts;
// Fight-drop pass: every raw good made against taken, and the fighters' drops against the Potions classroom's order.
#[cfg(test)]
mod sim_drops;
pub mod stock;
// Lore-loop §3: shop talk on opening a shop.
pub mod shoptalk;

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, mpsc},
};

use bevy::prelude::*;

pub use ledger::{Reason, adjust, credit, debit, debit_upto};

use crate::store::Store;

/// Stage A's `economy.*` properties (docs/properties/economy.md).
pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// docs/design/economy.md §1.1, owner decision §11.1 #1: HL's `EconomyValue` and `SellPrice`
        /// are divided by this (rounded down) when the shops are built, keeping HL's relative prices on
        /// a scarce-gold scale. 1 = HL's own prices.
        #[prop(min = 1.0, max = 100.0, reload = Restart)]
        pub static PRICE_DIVISOR: u32 = 5;
        /// The lowest shop price after the divisor (HL prices some rows at 0).
        #[prop(min = 0.0, reload = Restart)]
        pub static PRICE_FLOOR: u32 = 2;
        /// The galleons of sales an account gets at full price per real (UTC) day; past it a shopkeeper
        /// pays only `economy.buyback_over_frac` of the price.
        #[prop(min = 0.0)]
        pub static BUYBACK_DAILY: u32 = 60;
        /// The share of the price paid once the day's buy-back is used up.
        #[prop(min = 0.0, max = 1.0)]
        pub static BUYBACK_OVER_FRAC: f32 = 0.10;
        /// The most galleons the NPC buy-back pays an account per real (UTC) day, full price and the
        /// fraction together (the econ sim: without it, 10 % of a day of T3 dungeon gear was ~285 g).
        /// 0 = no ceiling.
        #[prop(min = 0.0)]
        pub static BUYBACK_DAILY_MAX: u32 = 100;
        /// An Overland chest's Knuts are paid once per account (an alt gets the gear, not the coin).
        #[prop()]
        pub static CHEST_COIN_PER_ACCOUNT: bool = true;
        /// A handful of Floo Powder at J. Pippin's Potions (docs/design/economy.md §1.4; not scaled).
        #[prop(min = 0.0, reload = Restart)]
        pub static FLOO_PRICE_HOGSMEADE: u32 = 6;
        /// A handful of Floo Powder at Arn's (the castle-road vendor).
        #[prop(min = 0.0, reload = Restart)]
        pub static FLOO_PRICE_CASTLE: u32 = 9;
        /// Economy integrity (fun review 2026-10-31): the purse a character starts with when its
        /// account already had a starting purse (a re-roll or an alt; 0 = nothing, so deleting and
        /// recreating characters prints no gold).
        #[prop(min = 0.0)]
        pub static REROLL_START_MONEY: u32 = 0;
        /// Daily and weekly task gold is paid once per account per period too (an alt doing the
        /// same day's tasks gets the items and house points, not the galleons).
        #[prop()]
        pub static REPEAT_GOLD_PER_ACCOUNT: bool = true;
        /// Fun pass 2 (fun-review §5.3): what one account takes from a daily tap (commission gold, the
        /// poacher fence, the night smuggler) follows the day. By any hour it may have taken this share
        /// of its daily cap, or the part of the cap the day has opened so far, whichever is more. Logging
        /// in at the UTC reset buys a quarter of a day's share, not all of it. 1 = no pacing (the
        /// integrity pass).
        #[prop(min = 0.0, max = 1.0)]
        pub static ACCOUNT_PACE_FLOOR: f32 = 0.25;
        /// rc131 (wash trades): an item's Exchange median may raise commission, fence, smuggler and Market Day
        /// crowd pay above their no-history share of the shop price (never past the shop price). false: it
        /// only lowers them, so a few accounts trading one unit back and forth can't raise them; a higher
        /// price is earned by selling on the Exchange itself.
        #[prop()]
        pub static TRADED_PAY_RISES: bool = true;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// The Stage A behaviour switches (`OPENHL_*` escapes, read once). A resource so tests and the
/// econ sim can run old and new rules in one process.
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    /// `OPENHL_ECON_PRICE_SCALE=0`: HL's raw prices, Floo 12 / 20 g, Contested KO cap 200.
    pub price_scale: bool,
    /// `OPENHL_ECON_BUYBACK_CAP=0`: unlimited buy-back at full price, at any shopkeeper.
    pub buyback_cap: bool,
    /// `OPENHL_DUNGEON_PURSE_DAILY=0`: every cycle pays its purse; the old `dungeon.loot` table.
    pub purse_daily: bool,
    /// `OPENHL_ECON_CHEST_COIN_ACCOUNT=0`: Overland chest Knuts again for every character.
    pub chest_coin_account: bool,
    /// `OPENHL_ECON_FLOO_UNTRADEABLE=0`: Floo Powder can be deposited at Gringotts again.
    pub floo_untradeable: bool,
    /// `OPENHL_ECON_CHALLENGE_GOLD=0`: HL challenge tiers pay 50 × (tier + 1) g again.
    pub challenge_gold: bool,
    /// Economy integrity (fun review 2026-10-31): `OPENHL_ECON_ACCOUNT_ONCE=0`: the starting purse and
    /// one-time quest gold (starter, side, assignment, challenge, collection, daily / weekly) are paid
    /// to every character again, so deleting and recreating a character re-pays them.
    pub account_once: bool,
    /// rc76 (launch economy): `OPENHL_DUNGEON_GOODS=0`: dungeon chests as in rc75: every chest's purse
    /// and HL's loot coin, HL's gear pools (the Legendary pool in every cache), no daily gold or rare-find
    /// allowance, stashes per character (a relog or an alt loots them again).
    pub dungeon_goods: bool,
}

impl Switches {
    /// Every Stage A rule on.
    pub const ON: Switches = Switches { price_scale: true, buyback_cap: true, purse_daily: true, chest_coin_account: true, floo_untradeable: true, challenge_gold: true, account_once: true, dungeon_goods: true };
    /// Every escape set: the economy as it was before Stage A (tests and the econ sim).
    #[cfg(test)]
    pub const OFF: Switches = Switches { price_scale: false, buyback_cap: false, purse_daily: false, chest_coin_account: false, floo_untradeable: false, challenge_gold: false, account_once: false, dungeon_goods: false };
    /// rc75: every rule on but the rc76 dungeon goods (the launch-economy sims' baseline).
    #[cfg(test)]
    pub const RC75: Switches = Switches { dungeon_goods: false, ..Switches::ON };

    /// From the environment (read once per process).
    pub fn env() -> Switches {
        static S: std::sync::OnceLock<Switches> = std::sync::OnceLock::new();
        *S.get_or_init(|| {
            let on = shared::social::env_on;
            let s = Switches {
                price_scale: on("OPENHL_ECON_PRICE_SCALE"),
                buyback_cap: on("OPENHL_ECON_BUYBACK_CAP"),
                purse_daily: on("OPENHL_DUNGEON_PURSE_DAILY"),
                chest_coin_account: on("OPENHL_ECON_CHEST_COIN_ACCOUNT"),
                floo_untradeable: on("OPENHL_ECON_FLOO_UNTRADEABLE"),
                challenge_gold: on("OPENHL_ECON_CHALLENGE_GOLD"),
                account_once: on("OPENHL_ECON_ACCOUNT_ONCE"),
                dungeon_goods: on("OPENHL_DUNGEON_GOODS"),
            };
            if s != Switches::ON {
                warn!("economy: Stage A escapes set: {s:?}");
            }
            s
        })
    }

    /// The switches a system sees: the resource, else the environment.
    pub fn of(res: Option<&Switches>) -> Switches {
        res.copied().unwrap_or_else(Switches::env)
    }
}

impl Default for Switches {
    fn default() -> Self {
        Switches::env()
    }
}

// ---------------------------------------------------------------------------
// Prices
// ---------------------------------------------------------------------------

/// The pre-Stage-A shop floor (HL rows priced 0 sold for 10 g).
pub const LEGACY_PRICE_FLOOR: u32 = 10;
/// The pre-Stage-A Contested KO cap.
pub const LEGACY_PVP_CAP: u32 = 200;

/// A shop's buy price for an HL `EconomyValue`.
pub fn buy_price(raw: u32, sw: Switches) -> u32 {
    if sw.price_scale { (raw / PRICE_DIVISOR.get().max(1)).max(PRICE_FLOOR.get()) } else { raw.max(LEGACY_PRICE_FLOOR) }
}

/// A shop's sell price for an HL `SellPrice` (never 0: a sellable item pays at least 1 g).
pub fn sell_price(raw: u32, sw: Switches) -> u32 {
    if sw.price_scale { (raw / PRICE_DIVISOR.get().max(1)).max(1) } else { raw.max(1) }
}

/// Floo Powder at (J. Pippin's, Arn's).
pub fn floo_prices(sw: Switches) -> (u32, u32) {
    if sw.price_scale {
        (FLOO_PRICE_HOGSMEADE.get(), FLOO_PRICE_CASTLE.get())
    } else {
        (shared::inventory::FLOO_POWDER_PRICE_HOGSMEADE, shared::inventory::FLOO_POWDER_PRICE_CASTLE)
    }
}

/// The Contested KO cap (`dungeon.pvp_drop_cap`; the old 200 with the price-scale escape).
pub fn pvp_cap(prop: u32, sw: Switches) -> u32 {
    if sw.price_scale { prop } else { LEGACY_PVP_CAP }
}

/// Items that never change hands (owner decision §11.1 #10: Floo Powder). Selling refuses them
/// already (no `ItemDefinition` row); Gringotts refuses them here; the trade window and Owl Post
/// (Stage D) must call this too.
pub fn untradeable(item: &str, sw: Switches) -> bool {
    sw.floo_untradeable && item == shared::inventory::FLOO_POWDER_ID
}

// ---------------------------------------------------------------------------
// The capped buy-back
// ---------------------------------------------------------------------------

/// What one sale pays and how much of the day's full-price allowance it uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sale {
    pub pay: u32,
    pub used: u32,
}

/// A sale of `qty` at `unit` when the buy-back already paid `paid` today: full price until `paid`
/// reaches `cap`, then `over` of the price (rounded down), never more than `max` in the day (0 = no
/// ceiling). `capped = false` is the old unlimited buy-back.
pub fn buyback(unit: u32, qty: u32, paid: u32, cap: u32, over: f32, max: u32, capped: bool) -> Sale {
    let value = unit.saturating_mul(qty);
    if !capped {
        return Sale { pay: value, used: 0 };
    }
    let within = value.min(cap.saturating_sub(paid));
    let beyond = value - within;
    let mut pay = within + (beyond as f32 * over.clamp(0.0, 1.0)).floor() as u32;
    if max > 0 {
        pay = pay.min(max.saturating_sub(paid));
    }
    Sale { pay, used: pay }
}

/// rc81: would a sale of `sold` at `price` pay nothing while the goods are worth something (the day's
/// buy-back spent, and its fraction of a cheap item rounding down to 0 g)? The shop then refuses it
/// instead of taking the goods for nothing (the rc81 walk sold 7 Spider Fangs for 0 g each, "Trade
/// complete"). `OPENHL_SELL_ZERO_REFUSE=0`: such sales go through for 0 g, as before.
pub fn sale_pays_nothing(sold: u32, price: u32, account: i64, daily: Option<&mut EconomyDaily>, sw: Switches) -> bool {
    if !shared::social::env_on("OPENHL_SELL_ZERO_REFUSE") || price.saturating_mul(sold) == 0 {
        return false;
    }
    let used = daily.map_or(0, |d| d.buyback_used(account));
    buyback(price, sold, used, BUYBACK_DAILY.get(), BUYBACK_OVER_FRAC.get(), BUYBACK_DAILY_MAX.get(), sw.buyback_cap).pay == 0
}

/// The refusal for [`sale_pays_nothing`] when the buy-back already paid `paid` today: the day's
/// ceiling reached, or the reduced rate past full price rounding this sale down to 0 g.
pub fn buyback_spent_text(paid: u32) -> String {
    let max = BUYBACK_DAILY_MAX.get();
    if max > 0 && paid >= max {
        format!("the shopkeepers have paid you their {max} g for today; sell it on the Exchange or come back tomorrow")
    } else {
        "worth under 1 g today; sell it on the Exchange or come back tomorrow".into()
    }
}

/// Pays a sale of `sold` at `price` each through the account's daily buy-back and records the
/// full-price part (`inventory::handle_sell` and the econ sim).
pub fn pay_sale(inv: &mut crate::inventory::Inventory, sold: u32, price: u32, account: i64, daily: Option<&mut EconomyDaily>, store: Option<&Store>, sw: Switches) -> Sale {
    let mut daily = daily;
    let used = daily.as_deref_mut().map_or(0, |d| d.buyback_used(account));
    let sale = buyback(price, sold, used, BUYBACK_DAILY.get(), BUYBACK_OVER_FRAC.get(), BUYBACK_DAILY_MAX.get(), sw.buyback_cap);
    if let Some(d) = daily {
        d.add_buyback(store, account, sale.used);
    }
    credit(inv, sale.pay, Reason::Sell);
    sale
}

/// The galleons for `knuts` of HL loot coin (a chest's `Knuts` rolls): HL's coin is on HL's price
/// scale, so it is divided like HL's prices (rounded, at least 1). Our own gold paid as Knuts
/// stacks (quests, happenings) is not scaled.
pub fn loot_coin(knuts: u32, reason: &Reason, sw: Switches) -> u32 {
    if knuts == 0 || !sw.price_scale || matches!(reason, Reason::Quest | Reason::Happening) {
        return knuts;
    }
    let d = PRICE_DIVISOR.get().max(1);
    ((knuts + d / 2) / d).max(1)
}

/// rc126: a chest claim's items as its `audit_log` row names them: the `Knuts xN` coin stacks (HL loot
/// coin, and our quest and happening gold) as the galleons they pay, `"<g> g"`, like every other gold row.
/// rc155: `paid` false (the coin withheld, [`coin_once_per_account`]) names what happened: `"0 g (withheld: <g> g paid to this
/// account before)"`; rc154 wrote `"<g> g"` though nothing was paid.
pub fn audit_claim_items(claim: &str, items: &[String], sw: Switches, paid: bool) -> Vec<String> {
    let coin = format!("{} x", crate::inventory::LOOT_MONEY_ITEM);
    let reason = Reason::of_claim(claim);
    items
        .iter()
        .map(|i| match i.strip_prefix(&coin).and_then(|n| n.parse::<u32>().ok()) {
            Some(n) if paid => format!("{} g", loot_coin(n, &reason, sw)),
            Some(n) => format!("0 g (withheld: {} g paid to this account before)", loot_coin(n, &reason, sw)),
            None => i.clone(),
        })
        .collect()
}

/// Is this claim's coin paid once per account (an Overland chest, `OPENHL_ECON_CHEST_COIN_ACCOUNT`,
/// `economy.chest_coin_per_account`)? `inventory::grant_chest_loot` withholds it and the store's audit row says so.
pub fn coin_once_per_account(claim: &str, sw: Switches) -> bool {
    ledger::is_overland_chest(claim) && sw.chest_coin_account && CHEST_COIN_PER_ACCOUNT.get()
}

// ---------------------------------------------------------------------------
// Economy integrity (fun review 2026-10-31)
// ---------------------------------------------------------------------------

/// The account claim of the starting purse (store migration 16 `account_claims`).
pub const START_CLAIM: &str = "start_purse";

/// A new character's purse: the full start once per account, then `economy.reroll_start_money`.
pub fn starting_money(account_paid: bool, sw: Switches) -> u32 {
    if account_paid && sw.account_once { REROLL_START_MONEY.get() } else { crate::inventory::STARTING_MONEY.get() }
}

/// An item's living value: its Gringotts Exchange median over the last week once it has at least
/// `min_trades` trades, else `base` × `no_history`; never above `base` (the scaled shop price) and at
/// least 1. The fence and the commission board price from it, so neither pays a static HL price for
/// goods that trade for a fraction of it. rc131: with [`TRADED_PAY_RISES`] false the median only lowers it.
pub fn living_value(market: Option<&exchange::Market>, item: &str, base: u32, now: i64, min_trades: u32, no_history: f32) -> u32 {
    living_value_with(market, item, base, now, min_trades, no_history, TRADED_PAY_RISES.get())
}

/// [`living_value`] with [`TRADED_PAY_RISES`] given (`rises` false: never above `base` × `no_history`).
pub fn living_value_with(market: Option<&exchange::Market>, item: &str, base: u32, now: i64, min_trades: u32, no_history: f32, rises: bool) -> u32 {
    let untraded = (base as f32 * no_history.max(0.0)).round() as u32;
    let traded = market.filter(|m| m.trades_7d(item, now) >= min_trades.max(1) as usize).and_then(|m| m.median(item, now));
    let v = match traded {
        Some(m) if !rises => m.min(untraded),
        Some(m) => m,
        None => untraded,
    };
    v.min(base).max(1)
}

/// The part of a day's `total` open at `unix`: the UTC day in `tranches` equal slices, each opening
/// another share (rounded up; 1 tranche = all at midnight). Spreads a daily budget so the first
/// player after the reset can't take it all.
pub fn released(total: u32, unix: i64, tranches: u32) -> u32 {
    let t = tranches.max(1) as u64;
    let into = unix.rem_euclid(86_400) as u64;
    let k = (into * t / 86_400 + 1).min(t);
    (total as u64 * k).div_ceil(t).min(total as u64) as u32
}

/// Fun pass 2 (fun-review §5.3): the most one account may have taken by `unix` of a daily `cap`:
/// `floor` × the cap, or the part of it the day has opened in `tranches` slices ([`released`]),
/// whichever is more. `floor` ≥ 1: the whole cap at once (no pacing).
pub fn paced(cap: u32, unix: i64, tranches: u32, floor: f32) -> u32 {
    if floor >= 1.0 {
        return cap;
    }
    let base = (cap as f32 * floor.max(0.0)).ceil() as u32;
    released(cap, unix, tranches).max(base).min(cap)
}

/// [`paced`] with `economy.account_pace_floor`.
pub fn paced_now(cap: u32, unix: i64, tranches: u32) -> u32 {
    paced(cap, unix, tranches, ACCOUNT_PACE_FLOOR.get())
}

/// When the next slice of [`released`] opens (`HH:MM UTC`).
pub fn next_release(unix: i64, tranches: u32) -> String {
    let slice = 86_400 / tranches.max(1) as i64;
    let next = (unix.rem_euclid(86_400) / slice + 1) * slice;
    format!("{:02}:{:02} UTC", (next / 3600) % 24, (next % 3600) / 60)
}

// ---------------------------------------------------------------------------
// Per account per day (store migration 10)
// ---------------------------------------------------------------------------

/// The UTC day number of a Unix time.
pub fn day_of(unix: i64) -> i64 {
    unix.div_euclid(86_400)
}

/// One account's day: galleons the NPC buy-back paid so far and the dungeon purses claimed
/// (`<world>@<cycle stamp>`). rc76: the same list carries the day's tallies as `$<name>@<n>` entries
/// (dungeon gold taken, rare finds), so they ride the stored row without a store migration; a merge
/// keeps the largest of each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DayRow {
    pub buyback_g: u32,
    pub purse: Vec<String>,
}

impl DayRow {
    pub fn purse_text(&self) -> String {
        self.purse.join(",")
    }

    pub fn parse_purse(s: &str) -> Vec<String> {
        s.split(',').filter(|p| !p.is_empty()).map(str::to_owned).collect()
    }

    /// The dungeon purses claimed (the list without its tallies).
    pub fn purses(&self) -> impl Iterator<Item = &String> {
        self.purse.iter().filter(|p| !p.starts_with('$'))
    }

    /// Tally `name` (0 when none).
    pub fn tally(&self, name: &str) -> u32 {
        let pre = format!("${name}@");
        self.purse.iter().filter_map(|p| p.strip_prefix(&pre)).filter_map(|n| n.parse::<u32>().ok()).max().unwrap_or(0)
    }

    /// Sets tally `name` to `n` (one entry).
    pub fn set_tally(&mut self, name: &str, n: u32) {
        let pre = format!("${name}@");
        self.purse.retain(|p| !p.starts_with(&pre));
        self.purse.push(format!("{pre}{n}"));
    }
}

/// A dungeon chest's gold rule for this account right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PurseCheck {
    /// The purse of this cycle is this account's purse of the day: pay gold.
    Pays,
    /// Today's purse came from another cycle of this dungeon, or the account already had its
    /// `dungeon.purses_daily` dungeons' purses today: goods only.
    Spent,
}

type DayLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<(i64, DayRow)>>>>;

/// Today's [`DayRow`] per account (players without an account are keyed by `-PlayerId`, never stored).
#[derive(Resource, Default)]
pub struct EconomyDaily {
    day: i64,
    rows: HashMap<i64, DayRow>,
    loading: Option<DayLoad>,
    /// Tests and the econ sim: a fixed day instead of the wall clock.
    pub pinned_day: Option<i64>,
}

impl EconomyDaily {
    /// Tests: an empty book fixed to `day`.
    #[cfg(test)]
    pub fn pinned(day: i64) -> Self {
        EconomyDaily { pinned_day: Some(day), ..Default::default() }
    }

    pub fn today(&self) -> i64 {
        self.pinned_day.unwrap_or_else(|| day_of(crate::store::now()))
    }

    /// Starts a new day's book when the day changed.
    fn roll(&mut self) -> i64 {
        let d = self.today();
        if d != self.day {
            self.day = d;
            self.rows.clear();
        }
        d
    }

    fn save(&self, store: Option<&Store>, account: i64) {
        let (Some(store), Some(row)) = (store, self.rows.get(&account)) else { return };
        if account <= 0 {
            return;
        }
        let (day, b, p) = (self.day, row.buyback_g, row.purse_text());
        store.save("economy day", move |r| r.save_economy_day(account, day, b, &p));
    }

    pub fn buyback_used(&mut self, account: i64) -> u32 {
        self.roll();
        self.rows.get(&account).map_or(0, |r| r.buyback_g)
    }

    pub fn add_buyback(&mut self, store: Option<&Store>, account: i64, g: u32) {
        if g == 0 {
            return;
        }
        self.roll();
        let r = self.rows.entry(account).or_default();
        r.buyback_g = r.buyback_g.saturating_add(g);
        self.save(store, account);
    }

    /// The purse rule for `world`'s cycle `stamp`; the first gold chest of a day claims it, while
    /// the account has had fewer than `limit` dungeons' purses today (0 = any number).
    pub fn purse(&mut self, store: Option<&Store>, account: i64, world: &str, stamp: i64, limit: u32) -> PurseCheck {
        self.roll();
        let r = self.rows.entry(account).or_default();
        let mine = format!("{world}@{stamp}");
        if r.purse.contains(&mine) {
            return PurseCheck::Pays;
        }
        let prefix = format!("{world}@");
        if r.purses().any(|p| p.starts_with(&prefix)) || (limit > 0 && r.purses().count() >= limit as usize) {
            return PurseCheck::Spent;
        }
        r.purse.push(mine);
        self.save(store, account);
        PurseCheck::Pays
    }

    /// rc76: today's tally `name` for `account` (dungeon gold taken, rare finds).
    pub fn tally(&mut self, account: i64, name: &str) -> u32 {
        self.roll();
        self.rows.get(&account).map_or(0, |r| r.tally(name))
    }

    /// rc76: adds `n` to today's tally `name` for `account` and saves the row.
    pub fn add_tally(&mut self, store: Option<&Store>, account: i64, name: &str, n: u32) {
        if n == 0 {
            return;
        }
        self.roll();
        let r = self.rows.entry(account).or_default();
        let t = r.tally(name).saturating_add(n);
        r.set_tally(name, t);
        self.save(store, account);
    }

    /// Merges the stored rows of today (loaded at startup) under anything recorded meanwhile.
    fn merge(&mut self, day: i64, rows: Vec<(i64, DayRow)>) {
        if day != self.roll() {
            return;
        }
        for (a, stored) in rows {
            let r = self.rows.entry(a).or_default();
            r.buyback_g = r.buyback_g.max(stored.buyback_g);
            for p in stored.purse {
                if !r.purse.contains(&p) {
                    r.purse.push(p);
                }
            }
            // Tallies: the largest of each (a restart or another realm's book under ours).
            let names: std::collections::BTreeSet<String> = r.purse.iter().filter_map(|p| p.strip_prefix('$')).filter_map(|p| p.split_once('@')).map(|(n, _)| n.to_owned()).collect();
            for n in names {
                let t = r.tally(&n);
                r.set_tally(&n, t);
            }
        }
    }
}

/// The ledger key of a player: its account, else `-PlayerId` (an unsaved dev body).
pub fn account_key(persisted: Option<&crate::persist::Persisted>, pid: u64) -> i64 {
    persisted.map_or(-(pid.min(i64::MAX as u64) as i64), |p| p.account_id)
}

fn load_today(store: Option<Res<Store>>, mut daily: ResMut<EconomyDaily>, mut asked: Local<Option<i64>>, joined: Query<(), Added<crate::persist::Persisted>>) {
    // Shared store phase 3: a joining account may have sold in another realm today; the stored book is
    // merged again (largest wins), so its daily caps follow it.
    if !joined.is_empty() && store.as_deref().is_some_and(|s| s.shared()) && daily.loading.is_none() {
        *asked = None;
    }
    let day = daily.roll();
    if let Some(mut rx) = daily.loading.take() {
        let got = rx.get_mut().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
        match got {
            Ok(Ok(rows)) => {
                info!("economy: today's book loaded ({} account(s))", rows.len());
                daily.merge(day, rows);
            }
            Err(mpsc::TryRecvError::Empty) => daily.loading = Some(rx),
            Ok(Err(e)) => error!("economy: loading today's book failed: {e:#}"),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
        return;
    }
    if *asked == Some(day) {
        return;
    }
    *asked = Some(day);
    if let Some(store) = store.as_deref() {
        daily.loading = Some(Mutex::new(store.call(move |r| r.load_economy_day(day))));
    }
}

// ---------------------------------------------------------------------------
// Chest coin per account
// ---------------------------------------------------------------------------

/// On a persisted player: the chest claims of its whole account (loaded at join), so an Overland
/// chest's Knuts are paid once per account.
#[derive(Component, Default)]
pub struct AccountChests {
    pub ids: HashSet<String>,
    pub loaded: bool,
    loading: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<String>>>>>,
}

impl AccountChests {
    #[cfg(test)]
    pub fn loaded(ids: impl IntoIterator<Item = String>) -> Self {
        AccountChests { ids: ids.into_iter().collect(), loaded: true, loading: None }
    }

    /// Should this Overland chest pay its Knuts? Marks it paid. (Unloaded: pays; fails open.)
    pub fn coin_once(&mut self, chest: &str) -> bool {
        self.ids.insert(chest.to_owned()) || !self.loaded
    }
}

fn load_account_chests(mut commands: Commands, store: Option<Res<Store>>, mut q: Query<(Entity, &crate::persist::Persisted, Option<&mut AccountChests>)>) {
    for (e, p, have) in &mut q {
        match have {
            None => {
                let mut ac = AccountChests::default();
                if let Some(store) = store.as_deref() {
                    let a = p.account_id;
                    ac.loading = Some(Mutex::new(store.call(move |r| r.account_chest_ids(a))));
                } else {
                    ac.loaded = true;
                }
                commands.entity(e).try_insert(ac);
            }
            Some(mut ac) if !ac.loaded => {
                let Some(mut rx) = ac.loading.take() else {
                    ac.loaded = true;
                    continue;
                };
                let got = rx.get_mut().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
                match got {
                    Ok(Ok(ids)) => {
                        ac.ids.extend(ids);
                        ac.loaded = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => ac.loading = Some(rx),
                    _ => ac.loaded = true,
                }
            }
            Some(_) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Console
// ---------------------------------------------------------------------------

static CMDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `/economy ...` lines from the console.
pub fn push_command(line: String) {
    if let Ok(mut c) = CMDS.lock() {
        c.push(line);
    }
}

/// `/economy item`'s shops: living lines (price, stock/target) and fixed ones (rc125: HL's price, never runs out,
/// e.g. Penny's CreatureFeed, which the living lines alone left out), sorted, and the cheapest price of all.
fn shop_lines(item: &str, shops: Option<&stock::ShopStock>, stockists: &[(String, u32)]) -> (Vec<String>, Option<u32>) {
    let mut lines: Vec<(u32, String)> = shops.map_or(vec![], |s| s.lines.iter().filter(|((_, i), _)| i == item).map(|((v, _), l)| (l.price(), format!("{v} {} g ({:.0}/{})", l.price(), l.stock, l.target))).collect());
    lines.extend(stockists.iter().filter(|(v, _)| shops.is_none_or(|s| s.line(v, item).is_none())).map(|(v, g)| (*g, format!("{v} {g} g (fixed)"))));
    lines.sort_by(|a, b| a.1.cmp(&b.1));
    let cheapest = lines.iter().map(|l| l.0).min();
    (lines.into_iter().map(|l| l.1).collect(), cheapest)
}

fn console(
    store: Option<Res<Store>>,
    market: Option<Res<exchange::Market>>,
    shops: Option<Res<stock::ShopStock>>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
    events: Option<Res<crate::quests::happenings::MarketEvents>>,
    board: Option<Res<crate::quests::commissions::Board>>,
    vendors: Option<Res<crate::inventory::VendorCatalogRes>>,
) {
    let lines = CMDS.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
    for line in lines {
        let w: Vec<&str> = line.split_whitespace().collect();
        let Some(store) = store.as_deref() else {
            println!("/economy: this server has no store");
            continue;
        };
        let now = crate::store::now();
        match (w.get(1).copied(), w.get(2).copied()) {
            (Some("report"), span) => {
                let Some(secs) = report::span_secs(span.unwrap_or("24h")) else {
                    println!("usage: /economy report [24h|7d]");
                    continue;
                };
                let label = span.unwrap_or("24h").to_owned();
                store.save("economy report", move |r| {
                    let data = r.economy_report(now - secs)?;
                    println!("{}", report::render(&label, &data));
                    Ok(())
                });
            }
            (Some("player"), Some(name)) => {
                let name = name.to_owned();
                let day = day_of(now);
                store.save("economy player", move |r| {
                    let rows = r.economy_player(&name, now - 7 * 86_400, day)?;
                    println!("{}", report::render_player(&name, &rows));
                    Ok(())
                });
            }
            // Economy Stage E (§9): an item's book, shop prices and price history.
            (Some("item"), Some(item)) => {
                let base = items.as_deref().map_or(1, |c| c.exchange_base(item));
                if let Some(m) = market.as_deref() {
                    let q = m.quote(item, base, now);
                    let (asks, bids) = m.book(item);
                    println!("{item}: reference {} g, band {:?}, last {:?}, 24 h {} unit(s), 7-day median {:?}", m.reference(item, base, now), q.band, q.last, q.volume_24h, q.median_7d);
                    println!("  asks {:?}", asks.iter().map(|l| (l.price, l.qty)).collect::<Vec<_>>());
                    println!("  bids {:?}", bids.iter().map(|l| (l.price, l.qty)).collect::<Vec<_>>());
                }
                let (lines, cheapest) = shop_lines(item, shops.as_deref(), &vendors.as_deref().map(|v| v.stockists(item)).unwrap_or_default());
                println!("  shops: {} (cheapest {cheapest:?})", lines.join(", "));
                let (item, day) = (item.to_owned(), day_of(now));
                store.save("economy item", move |r| {
                    for h in r.price_history(&item, day - 7)? {
                        println!("  day {}: {} trade(s), {} unit(s), {}-{} g, last {} g", h.day, h.trades, h.units, h.low, h.high, h.last);
                    }
                    Ok(())
                });
            }
            (Some("escrow"), _) => store.save("economy escrow", |r| {
                let e = r.exchange_escrow()?;
                let m = r.mail_escrow()?;
                println!("exchange: {} open order(s) holding {} g and {:?}; fees {} g and taxes {} g destroyed", e.orders, e.gold, e.items, e.fees, e.taxes);
                println!("owl post: {} letter(s) holding {} g and {:?}", m.letters, m.gold, m.items);
                Ok(())
            }),
            (Some("market"), _) => {
                if let Some(ev) = events.as_deref() {
                    for (e, end) in &ev.active {
                        println!("event {} ({}): {}", e.title(), if *end == 0 { "while it lasts".to_owned() } else { format!("{} s left", end - now) }, e.text());
                    }
                }
                if let Some(b) = board.as_deref() {
                    println!("commissions day {}: budget {} g, paid {} g, active {} h yesterday", b.day, b.book.budget, b.book.paid, b.yesterday_s / 3600);
                    for r in &b.rows {
                        println!("  {:<34} {:<16} {:<28} {}/{} at {} g{}", r.id, r.vendor, r.item, r.delivered, r.qty, r.unit_pay, if r.event.is_empty() { String::new() } else { format!(" ({})", r.event) });
                    }
                }
            }
            // Shared store phase 3 drills (operators and tests): a player's Exchange order or commission delivery
            // as if they had sent it (the same rules; an order goes by owl, a delivery needs the shop at hand).
            (Some("order"), Some(name)) => {
                let side = match w.get(3).copied() {
                    Some("buy") => Some(shared::exchange::Side::Buy),
                    Some("sell") => Some(shared::exchange::Side::Sell),
                    _ => None,
                };
                let num = |i: usize| w.get(i).and_then(|v| v.parse::<u32>().ok());
                match (side, w.get(4), num(5), num(6)) {
                    (Some(side), Some(item), Some(qty), Some(price)) => {
                        exchange::push_console(name, shared::exchange::ExchangeRequest::Place { side, item: (*item).to_owned(), qty, price });
                        println!("/economy: {name} places {} {qty} x {item} at {price} g", w[3]);
                    }
                    _ => println!("usage: /economy order <name> buy|sell <item> <qty> <price>"),
                }
            }
            (Some("cancel"), Some(name)) => match w.get(3).and_then(|v| v.parse::<i64>().ok()) {
                Some(id) => exchange::push_console(name, shared::exchange::ExchangeRequest::Cancel(id)),
                None => println!("usage: /economy cancel <name> <order id>"),
            },
            (Some("deliver"), Some(name)) => {
                crate::quests::commissions::queue_delivery(name, w.get(3).map(|s| (*s).to_owned()).unwrap_or_default());
                println!("/economy: {name} delivers {}", w.get(3).copied().unwrap_or("to the shop at hand"));
            }
            _ => println!("usage: /economy report [24h|7d] | player <name> | item <id> | escrow | market | order <name> buy|sell <item> <qty> <price> | cancel <name> <id> | deliver <name> [commission]"),
        }
    }
}

pub struct EconomyPlugin;

impl Plugin for EconomyPlugin {
    fn build(&self, app: &mut App) {
        let sw = Switches::env();
        info!(
            "economy: Stage A (prices ÷{}, buy-back {} g/day, purse once a day {}, ledger {})",
            if sw.price_scale { PRICE_DIVISOR.get() } else { 1 },
            if sw.buyback_cap { BUYBACK_DAILY.get().to_string() } else { "unlimited".into() },
            sw.purse_daily && crate::dungeon_loot::PURSE_DAILY.get(),
            ledger::enabled()
        );
        app.insert_resource(sw).init_resource::<EconomyDaily>().add_systems(Update, (load_today, load_account_chests, console));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc125: `/economy item` lists fixed shop lines too (rc124: `CreatureFeed` "shops: (cheapest None)" while Penny sold it).
    #[test]
    fn economy_item_lists_fixed_lines() {
        let living = stock::ShopStock::new([("PercivalPippin".to_owned(), "Moonstone".to_owned(), 10)]);
        let (lines, cheapest) = shop_lines("CreatureFeed", Some(&living), &[("Penny".into(), 2)]);
        assert_eq!((lines, cheapest), (vec!["Penny 2 g (fixed)".to_owned()], Some(2)));
        let (lines, cheapest) = shop_lines("Moonstone", Some(&living), &[("PercivalPippin".into(), 10), ("ThomasBrown".into(), 3)]);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("PercivalPippin 10 g (") && !lines[0].contains("fixed") && lines[1] == "ThomasBrown 3 g (fixed)", "{lines:?}");
        assert_eq!(cheapest, Some(3));
        assert_eq!(shop_lines("Nothing", None, &[]), (vec![], None));
    }

    #[test]
    fn prices_scale_with_a_floor() {
        let (on, off) = (Switches::ON, Switches::OFF);
        // Gear sell: Basic 30, Common 60, Rare 90, Epic 150, Legendary 200 -> 6 / 12 / 18 / 30 / 40.
        assert_eq!([30, 60, 90, 150, 200].map(|p| sell_price(p, on)), [6, 12, 18, 30, 40]);
        assert_eq!(sell_price(0, on), 1, "a sellable 0-price item still pays 1 g");
        assert_eq!(buy_price(0, on), 2);
        assert_eq!(buy_price(0, off), 10);
        assert_eq!(buy_price(500, on), 100, "Recipe_Maxima");
        assert_eq!(buy_price(7500, off), 7500);
        assert_eq!(floo_prices(on), (6, 9));
        assert_eq!(floo_prices(off), (12, 20));
        assert_eq!(pvp_cap(40, on), 40);
        assert_eq!(pvp_cap(40, off), 200);
        assert!(untradeable(shared::inventory::FLOO_POWDER_ID, on));
        assert!(!untradeable(shared::inventory::FLOO_POWDER_ID, off));
        assert!(!untradeable("Spider_Fang", on));
        // HL loot coin is scaled; our own quest gold isn't.
        assert_eq!(loot_coin(48, &Reason::Chest, on), 10);
        assert_eq!(loot_coin(1, &Reason::DungeonPurse, on), 1, "never rounds a find to nothing");
        assert_eq!(loot_coin(40, &Reason::Quest, on), 40);
        assert_eq!(loot_coin(48, &Reason::Chest, off), 48);
        // rc126: the audit row names the galleons, not HL's Knuts.
        let items = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(audit_claim_items("quest:side_tour", &items(&["Knuts x20", "FlooPowder x2"]), on, true), items(&["20 g", "FlooPowder x2"]));
        assert_eq!(audit_claim_items("Chest_Overland_7", &items(&["Knuts x48", "Spider_Fang x1"]), on, true), items(&["10 g", "Spider_Fang x1"]));
        // rc155: a withheld once-per-account coin doesn't read as paid.
        assert_eq!(audit_claim_items("Chest_Overland_7", &items(&["Knuts x5", "Spider_Fang x1"]), on, false), items(&["0 g (withheld: 1 g paid to this account before)", "Spider_Fang x1"]));
    }

    /// rc157: the pricing profile's buy-back: 40 g at full price a day (`economy.buyback_daily`; 60 g off).
    #[test]
    fn the_profile_buys_back_40_at_full_price() {
        let on = profile::values(profile::RECOMMENDED).unwrap().into_iter().find(|(p, _)| p.key() == "economy.buyback_daily").map(|(_, v)| v);
        assert_eq!(on, Some(shared::props::PropValue::Int(40)));
        let (over, max) = (BUYBACK_OVER_FRAC.default_value(), BUYBACK_DAILY_MAX.default_value());
        // A grower's 12 Dittany at 5 g: off 60 g, on 40 g then 10 % (2 g).
        assert_eq!(BUYBACK_DAILY.default_value(), 60);
        assert_eq!(buyback(5, 12, 0, 60, over, max, true), Sale { pay: 60, used: 60 });
        assert_eq!(buyback(5, 12, 0, 40, over, max, true), Sale { pay: 42, used: 42 });
        // The day's ceiling is the same either way.
        assert_eq!(buyback(40, 50, 60, 40, over, max, true).pay, 40);
    }

    #[test]
    fn buyback_cap_per_day() {
        // 3 Epic pieces at 30 g with a 60 g cap: 60 at full price, the third at 10 %.
        assert_eq!(buyback(30, 3, 0, 60, 0.1, 100, true), Sale { pay: 63, used: 63 });
        assert_eq!(buyback(30, 1, 63, 60, 0.1, 100, true), Sale { pay: 3, used: 3 });
        assert_eq!(buyback(12, 1, 55, 60, 0.1, 100, true), Sale { pay: 5, used: 5 });
        assert_eq!(buyback(40, 50, 60, 60, 0.1, 100, true), Sale { pay: 40, used: 40 }, "the day's ceiling");
        assert_eq!(buyback(40, 1, 100, 60, 0.1, 100, true), Sale { pay: 0, used: 0 });
        assert_eq!(buyback(40, 50, 60, 60, 0.1, 0, true), Sale { pay: 200, used: 200 }, "no ceiling");
        assert_eq!(buyback(30, 3, 0, 60, 0.1, 100, false), Sale { pay: 90, used: 0 }, "escape: unlimited");
        // Through the ledger: two sales the same day share the cap.
        let mut inv = crate::inventory::Inventory::default();
        let mut day = EconomyDaily { pinned_day: Some(3), ..default() };
        assert_eq!(pay_sale(&mut inv, 2, 18, 9, Some(&mut day), None, Switches::ON), Sale { pay: 36, used: 36 });
        assert_eq!(pay_sale(&mut inv, 2, 18, 9, Some(&mut day), None, Switches::ON), Sale { pay: 24 + 1, used: 25 });
        assert_eq!(inv.money, 61);
        assert_eq!(inv.ledger.peek(), vec![("sell".to_string(), 61)]);
        let mut d = EconomyDaily { pinned_day: Some(100), ..default() };
        d.add_buyback(None, 7, 40);
        assert_eq!(d.buyback_used(7), 40);
        assert_eq!(d.buyback_used(8), 0, "per account");
        d.pinned_day = Some(101);
        assert_eq!(d.buyback_used(7), 0, "a new day resets it");
        // rc81: past the cap a 3 g item would pay 0 g: refused (the goods stay); a 12 g one still pays 1 g.
        let mut d = EconomyDaily { pinned_day: Some(200), ..default() };
        d.add_buyback(None, 5, 60);
        assert!(sale_pays_nothing(1, 3, 5, Some(&mut d), Switches::ON), "10 % of 3 g is nothing");
        assert!(!sale_pays_nothing(1, 12, 5, Some(&mut d), Switches::ON), "10 % of 12 g is 1 g");
        assert!(!sale_pays_nothing(1, 3, 6, Some(&mut d), Switches::ON), "another account's day is fresh");
        assert!(!sale_pays_nothing(1, 3, 5, Some(&mut d), Switches::OFF), "the uncapped buy-back always pays");
        // rc122: the refusal names the real reason (the rc121 walk was told "their 60 g" at 61 g of 100).
        assert_eq!(buyback_spent_text(61), "worth under 1 g today; sell it on the Exchange or come back tomorrow");
        assert_eq!(buyback_spent_text(100), "the shopkeepers have paid you their 100 g for today; sell it on the Exchange or come back tomorrow");
    }

    #[test]
    fn purse_once_per_dungeon_per_day() {
        let mut d = EconomyDaily { pinned_day: Some(5), ..default() };
        assert_eq!(d.purse(None, 1, "Castle_Dungeon_1", 1000, 2), PurseCheck::Pays);
        assert_eq!(d.purse(None, 1, "Castle_Dungeon_1", 1000, 2), PurseCheck::Pays, "the whole first cycle pays");
        assert_eq!(d.purse(None, 1, "Castle_Dungeon_1", 1600, 2), PurseCheck::Spent, "the next cycle doesn't");
        assert_eq!(d.purse(None, 1, "Cairn_Dungeon_8", 1600, 2), PurseCheck::Pays, "another dungeon does");
        assert_eq!(d.purse(None, 1, "Cav_Dungeon_06", 1600, 2), PurseCheck::Spent, "but only two dungeons a day");
        assert_eq!(d.purse(None, 1, "Cav_Dungeon_06", 1600, 0), PurseCheck::Pays, "0: no limit");
        assert_eq!(d.purse(None, 2, "Castle_Dungeon_1", 1600, 2), PurseCheck::Pays, "another account does");
        d.pinned_day = Some(6);
        assert_eq!(d.purse(None, 1, "Castle_Dungeon_1", 1600, 2), PurseCheck::Pays, "tomorrow it pays again");
        // A restart loads the stored book under what was recorded meanwhile.
        let mut e = EconomyDaily { pinned_day: Some(6), ..default() };
        e.merge(6, vec![(1, DayRow { buyback_g: 30, purse: vec!["Castle_Dungeon_1@1600".into()] })]);
        assert_eq!(e.purse(None, 1, "Castle_Dungeon_1", 9999, 2), PurseCheck::Spent, "a restart doesn't refill the purse");
        assert_eq!(e.buyback_used(1), 30);
        assert_eq!(DayRow::parse_purse("a@1,b@2"), vec!["a@1".to_string(), "b@2".into()]);
    }

    /// rc107: a restart loads today's goal-gold count (`quests.happening_goal_daily_max`) from the stored row,
    /// and a row stored before the count existed reads 0.
    #[test]
    fn goal_tally_survives_a_restart() {
        let t = crate::quests::happenings::goal_tally(9);
        let mut e = EconomyDaily::pinned(8);
        e.merge(8, vec![(1, DayRow { buyback_g: 0, purse: vec![format!("${t}@2")] }), (2, DayRow { buyback_g: 5, purse: vec!["Castle_Dungeon_1@1".into()] })]);
        assert_eq!((e.tally(1, &t), e.tally(2, &t)), (2, 0));
        e.add_tally(None, 1, &t, 1);
        assert_eq!(e.tally(1, &t), 3);
    }

    #[test]
    fn chest_coin_once_per_account() {
        let mut ac = AccountChests::loaded(["Chest_A".to_string()]);
        assert!(!ac.coin_once("Chest_A"), "an alt's chest: no coin");
        assert!(ac.coin_once("Chest_B"));
        assert!(!ac.coin_once("Chest_B"));
        let mut fresh = AccountChests::default();
        assert!(fresh.coin_once("Chest_A") && fresh.coin_once("Chest_A"), "unloaded fails open");
    }

    /// The plugin's systems initialise and run together in a World (B0001).
    #[test]
    fn plugin_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(EconomyPlugin);
        app.world_mut().spawn(crate::persist::Persisted::new(1, 1, 0.0, None, 30.0));
        app.update();
        app.update();
        let ac: Vec<bool> = app.world_mut().query::<&AccountChests>().iter(app.world()).map(|a| a.loaded).collect();
        assert_eq!(ac, vec![true], "no store: loaded empty");
    }
}
