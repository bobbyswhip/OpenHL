//! Economy Stage E proof (docs/design/economy.md §10): 20 scripted bots (5 foragers, 5 growers,
//! 5 fighters, 5 brewers) play 7 simulated days through the real Stage E code: the shops' living
//! stock (`stock::ShopStock` built from the owner's HL vendor tables, `Line::cost` / `payout`), the
//! account buy-back (`economy::pay_sale`), the Gringotts Exchange (`exchange::Market::check` /
//! `place` / `cancel`, `take_escrow`, its fees and taxes, delivery letters), the commission board
//! (`commissions::plan` / `units_to_take` / `budget_for`) and the market events
//! (`happenings::MarketEvents`, their stock effects and orders). HL's recipes (`PotionDefinition`):
//! Maxima = Leech Juice + Spider Fang, Wiggenweld = Horklump Juice + Dittany.
//!
//! Gold the sim does not model through Stage E code is a fixed daily tap from Stage A's own sim:
//! the day's tasks and happening goals (`sim::gate_quest_line`, `econ_sim`'s daily-task hour: 146 g before rc140,
//! 119 g at `quests.repeat_gold_scale` 0.6) and, for fighters, a
//! T1 dungeon's daily purse (96 g) plus its gear sold through the capped buy-back.
//!
//! Pass (§10): Maxima's traded median ends between Pippin's floor (what he pays) and ceiling (what
//! he asks); gold created ÷ destroyed within 1.0–1.15; the commission budget is never exceeded; a
//! manipulation bot's out-of-band orders are refused and no fill ever matches an account against
//! itself. `cargo test -p server stage_e_sim -- --nocapture` prints the tables.

use std::collections::{BTreeMap, HashMap};

use bevy::prelude::default;
use rusqlite::{Connection, OpenFlags};
use shared::exchange::Side;

use super::{
    EconomyDaily, Reason, Switches,
    exchange::{Market, Order, Refusal, take_escrow, tax_permille},
    stock::ShopStock,
};
use crate::{
    inventory::{Inventory, ItemCatalog, VendorCatalogRes},
    quests::{
        commissions::{budget_for, parse_board, plan, promised},
        happenings::{MarketEvent, MarketEvents, MarketWorld},
    },
    store::{exchange::CommissionDay, trade::MailRow},
};

pub(super) const BOTS_PER_ROLE: usize = 5;
/// §10's week, then three more (§1.2 measures created ÷ destroyed over a rolling 4 weeks).
const DAYS: i64 = 28;
pub(super) const WEEK_DAYS: i64 = 7;
pub(super) const DAY_H: f32 = 4.0;
pub(super) const STEP_H: f32 = 0.5;
/// Monday 2026-11-02 (UTC day number): the week holds a Saturday (Market Day).
pub(super) const FIRST_DAY: i64 = 20_760;
/// Play starts at 18:00 UTC.
pub(super) const PLAY_AT_S: i64 = 18 * 3600;
pub(super) const PIPPIN: &str = "PercivalPippin";
/// Gold a bot keeps before buying its next big-ticket item.
pub(super) const RESERVE: u32 = 250;
/// Units of a good a bot keeps (the rest is for sale).
const KEEP: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Forager,
    Grower,
    Fighter,
    Brewer,
}

pub(super) struct Bot {
    pub(super) role: Role,
    pub(super) account: i64,
    pub(super) inv: Inventory,
    /// Ask multiplier per item (× the shop's price), lowered when it doesn't sell.
    pub(super) ask: HashMap<String, f32>,
    /// Big-ticket purchases made (broom upgrades, recipes).
    pub(super) bought: usize,
    /// rc124: a grower's pots (`sim_grow`).
    pub(super) bench: super::sim_grow::Bench,
}

/// Gold by audit kind, created vs destroyed (transfers excluded).
#[derive(Default, Debug)]
pub(super) struct Book {
    pub(super) by: BTreeMap<String, i64>,
}

impl Book {
    pub(super) fn add(&mut self, l: Vec<(String, i64)>) {
        for (k, g) in l {
            *self.by.entry(k).or_default() += g;
        }
    }
    pub(super) fn created(&self) -> i64 {
        self.by.iter().filter(|(k, _)| !super::ledger::is_transfer(k)).map(|(_, g)| (*g).max(0)).sum()
    }
    pub(super) fn destroyed(&self) -> i64 {
        self.by.iter().filter(|(k, _)| !super::ledger::is_transfer(k)).map(|(_, g)| (-*g).max(0)).sum()
    }
}

pub(super) struct Sim {
    pub(super) items: ItemCatalog,
    pub(super) shops: ShopStock,
    pub(super) market: Market,
    pub(super) daily: EconomyDaily,
    pub(super) events: MarketEvents,
    pub(super) bots: Vec<Bot>,
    pub(super) next_id: i64,
    pub(super) letters: Vec<MailRow>,
    pub(super) book: Book,
    /// (day, price, units) of every Maxima fill.
    pub(super) maxima: Vec<(i64, u32, u32)>,
    /// (buy account, sell account) of every fill.
    pub(super) fill_accounts: Vec<(i64, i64)>,
    pub(super) refusals: BTreeMap<&'static str, u32>,
    pub(super) commission_paid: i64,
    pub(super) commission_units: u32,
    /// rc108: every goods movement through a shop or the Exchange, for the role flows (`sim_audit::role_flows`);
    /// the caller drains it (None: not recorded).
    pub(super) trace: Option<Vec<Trace>>,
}

/// rc108: one goods movement: `what` is `shop_buy`, `shop_sell`, `ex_buy` or `ex_sell` (gold signed: in > 0).
#[derive(Clone, Debug)]
pub(super) struct Trace {
    pub account: i64,
    pub what: &'static str,
    pub item: String,
    pub qty: u32,
    pub gold: i64,
}

impl Sim {
    fn note(&mut self, account: i64, what: &'static str, item: &str, qty: u32, gold: i64) {
        if let Some(t) = self.trace.as_mut() {
            t.push(Trace { account, what, item: item.to_owned(), qty, gold });
        }
    }

    pub(super) fn mint(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    pub(super) fn character(account: i64) -> i64 {
        account * 10
    }

    /// The first shop that stocks `item` (a Hogsmeade one first).
    pub(super) fn shop_of(&self, item: &str) -> Option<String> {
        // rc101: an Exceptional potion sells on its HL potion's line (as `inventory::handle_sell`).
        let item = shared::inventory::base_item(item);
        for v in [PIPPIN, "TimothyTeasdale", "FlorenceGreen", "LeonaPeck"] {
            if self.shops.line(v, item).is_some() {
                return Some(v.to_owned());
            }
        }
        let mut v: Vec<&String> = self.shops.lines.keys().filter(|(_, i)| i == item).map(|(v, _)| v).collect();
        v.sort();
        v.first().map(|s| (*s).clone())
    }

    pub(super) fn shop_price(&self, item: &str) -> u32 {
        let item = shared::inventory::base_item(item);
        self.shop_of(item).and_then(|v| self.shops.line(&v, item).map(|l| l.price())).unwrap_or_else(|| self.items.buy_price(item))
    }

    /// Buys `qty` from the shop that stocks it (the real living line), if affordable and in stock.
    pub(super) fn buy_shop(&mut self, b: usize, item: &str, qty: u32) -> u32 {
        let Some(v) = self.shop_of(item) else { return 0 };
        let Some(line) = self.shops.line(&v, item).cloned() else { return 0 };
        let q = qty.min(line.on_shelf());
        if q == 0 {
            return 0;
        }
        let cost = line.cost(q).unwrap_or(u32::MAX);
        if !super::debit(&mut self.bots[b].inv, cost, Reason::Buy) {
            return 0;
        }
        self.bots[b].inv.add(item, q);
        self.shops.take(&v, item, q);
        let account = self.bots[b].account;
        self.note(account, "shop_buy", item, q, -(cost as i64));
        q
    }

    /// Sells `qty` to the shop that stocks it, through the account's buy-back.
    pub(super) fn sell_shop(&mut self, b: usize, item: &str, qty: u32) {
        let Some(v) = self.shop_of(item) else { return };
        let line_id = shared::inventory::base_item(item);
        let Some(line) = self.shops.line(&v, line_id).cloned() else { return };
        let q = qty.min(line.room()).min(self.bots[b].inv.qty(item));
        if q == 0 {
            return;
        }
        let total = line.payout(q);
        let account = self.bots[b].account;
        self.bots[b].inv.take(item, q);
        let sale = super::pay_sale(&mut self.bots[b].inv, 1, total, account, Some(&mut self.daily), None, Switches::ON);
        self.shops.put(&v, line_id, q);
        self.note(account, "shop_sell", item, q, sale.pay as i64);
    }

    /// An Exchange order through the real checks, escrow and matcher.
    pub(super) fn order(&mut self, b: usize, side: Side, item: &str, qty: u32, price: u32, now: i64) -> Result<u32, Refusal> {
        let account = self.bots[b].account;
        let reference = self.market.reference(item, self.items.buy_price(item), now);
        self.market.check(account, side, item, qty, price, reference)?;
        let Ok(fee) = take_escrow(&mut self.bots[b].inv, side, item, qty, price, 0) else {
            *self.refusals.entry("can't afford the escrow").or_default() += 1;
            return Ok(0);
        };
        let id = self.mint();
        let order = Order { id, account, character: Self::character(account), name: format!("bot{account}"), side, item: item.into(), price, qty, open: qty, fee, placed_at: now, expires_at: now + 7 * 86_400 };
        let tax = tax_permille(now, self.events.tax_permille());
        let mut ids = self.next_id;
        let mut mint = || {
            ids += 1;
            ids
        };
        // Who owns each resting order (the fills name orders).
        let owners: HashMap<i64, i64> = self.market.orders.values().map(|o| (o.id, o.account)).collect();
        let c = self.market.place(order, tax, now, now + 120, &mut mint);
        self.next_id = ids;
        for f in &c.commit.fills {
            self.book.add(vec![("exchange_tax".into(), -(f.tax as i64))]);
            if f.item == "Maxima" {
                self.maxima.push((now.div_euclid(86_400), f.price, f.qty));
            }
            let other = owners.get(&if f.buy_order == id { f.sell_order } else { f.buy_order }).copied().unwrap_or(-1);
            let (buyer, seller) = if side == Side::Buy { (account, other) } else { (other, account) };
            self.fill_accounts.push((buyer, seller));
            let g = f.price as i64 * f.qty as i64;
            self.note(buyer, "ex_buy", &f.item, f.qty, -g);
            self.note(seller, "ex_sell", &f.item, f.qty, g - f.tax as i64);
        }
        self.letters.extend(c.commit.letters);
        Ok(c.filled)
    }

    /// Owls arrive: every letter due is opened into its recipient's bag (as `owlpost` does).
    pub(super) fn deliver_mail(&mut self, now: i64) {
        let (due, later): (Vec<MailRow>, Vec<MailRow>) = std::mem::take(&mut self.letters).into_iter().partition(|l| l.deliver_at <= now);
        self.letters = later;
        for l in due {
            if let Some(b) = self.bots.iter_mut().find(|b| Self::character(b.account) == l.recipient_id) {
                crate::owlpost::open_parcel(&mut b.inv, &l).expect("no COD");
            }
        }
    }

    /// Buys `qty` of `item` the cheapest way: the Exchange's best ask if it beats the shop, else the shop.
    pub(super) fn acquire(&mut self, b: usize, item: &str, qty: u32, now: i64) {
        let have = self.bots[b].inv.qty(item);
        if have >= qty {
            return;
        }
        let need = qty - have;
        let shop = self.shop_price(item);
        let ask = self.market.book(item).0.first().copied();
        if let Some(a) = ask
            && a.price <= shop
        {
            let q = need.min(a.qty);
            if let Err(r) = self.order(b, Side::Buy, item, q, a.price, now) {
                *self.refusals.entry(r.text()).or_default() += 1;
            }
            return;
        }
        self.buy_shop(b, item, need);
    }

    /// Lists a bot's surplus of `item` on the Exchange (its old order cancelled first, relisted cheaper).
    pub(super) fn list_surplus(&mut self, b: usize, item: &str, now: i64) {
        let account = self.bots[b].account;
        let old: Vec<i64> = self.market.mine(account).iter().filter(|o| o.item == item && o.side == Side::Sell).map(|o| o.id).collect();
        if old.is_empty() {
            // Yesterday's listing sold out: ask 5 % more (never above the shop).
            let a = self.bots[b].ask.entry(item.into()).or_insert(0.95);
            *a = (*a * 1.05).min(1.0);
        }
        for id in old {
            let mut ids = self.next_id;
            let mut mint = || {
                ids += 1;
                ids
            };
            if let Ok(c) = self.market.cancel(id, account, now, now, &mut mint) {
                self.letters.extend(c.letters);
            }
            self.next_id = ids;
            // It didn't sell: ask 8 % less next time.
            let a = self.bots[b].ask.entry(item.into()).or_insert(0.95);
            *a = (*a * 0.92).max(0.3);
        }
        self.deliver_mail(now);
        let surplus = self.bots[b].inv.qty(item).saturating_sub(KEEP);
        if surplus == 0 {
            return;
        }
        let mul = *self.bots[b].ask.entry(item.into()).or_insert(0.95);
        // rc101: an Exceptional potion is asked for 25 % over its HL potion (the shop pays only the plain price).
        let quality = if shared::inventory::exceptional_base(item).is_some() { shared::inventory::EXCEPTIONAL_MUL } else { 1.0 };
        let price = ((self.shop_price(item) as f32 * mul * quality).round() as u32).max(1);
        // A quarter goes to the shop (the floor), the rest is listed.
        let to_shop = surplus / 4;
        self.sell_shop(b, item, to_shop);
        let qty = (surplus - to_shop).min(20);
        if qty > 0
            && let Err(r) = self.order(b, Side::Sell, item, qty, price, now)
        {
            *self.refusals.entry(r.text()).or_default() += 1;
        }
    }
}

/// Polish pass (week-1 inflation): the gold the bots hold, purses plus Exchange buy escrow plus
/// letters in flight. Week 1's created ÷ destroyed above 1.15 is the stock building up (savings
/// toward broom upgrades); [`savings`] tells it from inflation by whether that stock is spent later.
pub(super) fn purse_stock(s: &Sim) -> i64 {
    let purses: i64 = s.bots.iter().map(|b| b.inv.money as i64).sum();
    let escrow: i64 = s.market.orders.values().filter(|o| o.side == Side::Buy).map(|o| o.open as i64 * o.price as i64).sum();
    let mail: i64 = s.letters.iter().map(|l| l.gold as i64).sum();
    purses + escrow + mail
}

/// Stock vs flow, from the cumulative (created, destroyed) and the gold held at each week's end.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Savings {
    /// Gold held per bot at the start and at each week's end.
    pub per_bot: Vec<f64>,
    /// Week 1's net (created − destroyed) and how much of the week-1 peak was spent by the end.
    pub week1_net: i64,
    pub drawn_down: i64,
    /// A server where a new cohort joins every week: one week of it is cohorts in weeks 1..=4 at
    /// once, so its created ÷ destroyed is the cohort's 4-week ratio.
    pub steady_ratio: f64,
}

impl Savings {
    /// Saving, not inflation: what a cohort saves is spent again. By the last week the gold held per
    /// bot is no more than at week 1 (what it made after week 1 it spent) and below its peak, and a
    /// server that keeps taking new players sits in 1.00-1.15. The peak may fall in any week
    /// (econ-smuggler pass 2: a fighter saving for HL's 1,500 g Broom Upgrade 3 peaks in week 3 at
    /// every population; the week-1-peak rule, [`Savings::peaks_in_week1`], only held where a
    /// commission windfall in week 1 hid it).
    pub fn saving_not_inflation(&self) -> bool {
        let (Some(w1), Some(end)) = (self.per_bot.get(1).copied(), self.per_bot.last().copied()) else { return false };
        let peak = self.per_bot[1..].iter().copied().fold(f64::MIN, f64::max);
        self.per_bot.len() > 2 && end <= w1 && end < peak && (1.0..=1.15).contains(&self.steady_ratio)
    }

    /// The Polish pass's stricter rule: the gold held never climbs above its week-1 level.
    pub fn peaks_in_week1(&self) -> bool {
        let peak = self.per_bot.get(1).copied().unwrap_or(0.0);
        let later = &self.per_bot[2.min(self.per_bot.len())..];
        later.iter().all(|g| *g <= peak) && later.last().is_some_and(|g| *g < peak) && (1.0..=1.15).contains(&self.steady_ratio)
    }
}

pub(super) fn savings(start: i64, stocks: &[i64], weeks: &[(i64, i64)], bots: usize) -> Savings {
    let n = bots.max(1) as f64;
    let per_bot = std::iter::once(start).chain(stocks.iter().copied()).map(|g| g as f64 / n).collect();
    let week1_net = weeks.first().map_or(0, |w| w.0 - w.1);
    let peak = stocks.first().copied().unwrap_or(start);
    let drawn_down = (peak - stocks.last().copied().unwrap_or(peak)).max(0);
    let (c, d) = weeks.last().copied().unwrap_or((0, 0));
    Savings { per_bot, week1_net, drawn_down, steady_ratio: c as f64 / d.max(1) as f64 }
}

pub(super) fn print_savings(label: &str, sv: &Savings) {
    println!(
        "{label}: gold held per bot {} g (start, weeks 1-4); week 1 put {} g into purses, {} g of the week-1 holding was spent by week 4 ({:.0} %); a server with a new cohort every week runs at {:.3}",
        sv.per_bot.iter().map(|g| format!("{g:.0}")).collect::<Vec<_>>().join(" -> "),
        sv.week1_net,
        sv.drawn_down,
        100.0 * sv.drawn_down as f64 / sv.week1_net.max(1) as f64,
        sv.steady_ratio
    );
}

pub(super) fn game_db() -> Option<std::path::PathBuf> {
    // rc157: `OPENHL_ECON_PROFILE=recommended` in the test process runs the sims with the pricing profile on.
    super::profile::apply_env_for_sims();
    let home = shared::paths::openhl_home()?;
    std::fs::read_dir(home.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())
}

#[test]
fn stage_e_sim() {
    let Some(db) = game_db() else {
        println!("stage_e_sim: no HL data on this machine; skipped");
        return;
    };
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let vendors = VendorCatalogRes::load_for_test(&conn, &items);
    let shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    let crops = super::sim_grow::Crop::all(&crate::gathering::CraftCatalog::load(&conn).expect("craft catalog"), None);
    let roles = [Role::Forager, Role::Grower, Role::Fighter, Role::Brewer];
    let bots: Vec<Bot> = (0..4 * BOTS_PER_ROLE)
        .map(|i| Bot { role: roles[i / BOTS_PER_ROLE], account: i as i64 + 1, inv: Inventory { money: 150, ..default() }, ask: HashMap::new(), bought: 0, bench: Default::default() })
        .collect();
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
        trace: None,
    };
    s.market.load(vec![], vec![]);
    let board_tpl = parse_board(&crate::quests::commissions::COMMISSIONS.get());
    let big = [("BroomUpgrade_1", 200u32), ("Recipe_Maxima", 100), ("BroomUpgrade_2", 800), ("BroomUpgrade_3", 1500)];
    // The day before the sim: everyone played 4 h (the budget's base).
    let mut yesterday_s: i64 = (4 * BOTS_PER_ROLE) as i64 * DAY_H as i64 * 3600;
    let mut rows_out = vec![];
    // Cumulative (created, destroyed) at the end of each week.
    let mut weeks: Vec<(i64, i64)> = vec![];
    // Polish pass: the gold held at the start and at each week's end (stock vs flow).
    let start_stock = purse_stock(&s);
    let mut stocks: Vec<i64> = vec![];
    let mut last_restock = FIRST_DAY * 86_400;
    for d in 0..DAYS {
        let day = FIRST_DAY + d;
        s.daily.pinned_day = Some(day);
        let start = day * 86_400 + PLAY_AT_S;
        s.shops.restock((start - last_restock) as f32 / 3600.0);
        last_restock = start;
        // Market events (the real daily roll; no holiday, moon or raid in this week).
        s.events.update(start, MarketWorld::default(), crate::quests::commissions::MARKET_EVENT_CHANCE.get(), true);
        let effects = s.events.stock_effects();
        let types: HashMap<String, String> = s.shops.lines.keys().map(|(_, i)| (i.clone(), s.items.item_type(i).unwrap_or_default())).collect();
        s.shops.apply_effects(&effects, |i| types.get(i).cloned());
        let evs: Vec<MarketEvent> = s.events.active.iter().map(|a| a.0).collect();
        // The commission board for the day.
        let budget = budget_for(yesterday_s);
        let market_day = super::exchange::market_day(start);
        // Economy integrity: pay follows the Exchange (`commissions::pay_basis`).
        let mut board = plan(day, budget, &board_tpl, &evs, |i| crate::quests::commissions::pay_basis(s.items.buy_price(i), Some(&s.market), i, start), market_day);
        assert!(promised(&board) <= budget as u64, "day {d}: the board promises more than its budget");
        let mut book = CommissionDay { day, budget, paid: 0, active_s: 0 };
        let mut accounts: HashMap<(String, i64), u32> = HashMap::new();
        // Economy integrity: each account's commission gold today (its daily cap).
        let mut paid_by: HashMap<i64, u32> = HashMap::new();
        let ceiling_start = s.shops.line(PIPPIN, "Maxima").map(|l| l.price()).unwrap_or(0);
        let steps = (DAY_H / STEP_H) as i64;
        for k in 0..steps {
            let now = start + (k as f32 * STEP_H * 3600.0) as i64;
            s.shops.restock(STEP_H);
            s.deliver_mail(now);
            for b in 0..s.bots.len() {
                let role = s.bots[b].role;
                match role {
                    Role::Forager => {
                        for (it, n) in [("LeechJuice", 6), ("HorklumpJuice", 3), ("LacewingFlies", 2), ("AshwinderEggs", 1), ("Moonstone", 3)] {
                            s.bots[b].inv.add(it, n);
                        }
                    }
                    Role::Grower => {
                        // rc124 (`sim_grow`): the table and a Room plot, tended once a step (before: 8 units for half a
                        // seed a step).
                        s.bots[b].bench.ensure(super::sim_grow::TABLE_POTS + super::sim_grow::PLOT_POTS, crops.len());
                        s.tend(b, &crops, super::sim_grow::Skill::default(), super::exchange::LISTED_FREE_UNITS.get(), now);
                    }
                    Role::Fighter => {
                        for (it, n) in [("Spider_Fang", 5), ("TrollMucus", 1), ("Wolf_Byproduct", 2)] {
                            s.bots[b].inv.add(it, n);
                        }
                        // A dungeon run drinks a Maxima and a Wiggenweld.
                        for p in ["Maxima", "WoundCleaning"] {
                            s.acquire(b, p, 1, now);
                            s.bots[b].inv.take(p, 1);
                        }
                    }
                    Role::Brewer => {
                        for (potion, a, c) in [("Maxima", "LeechJuice", "Spider_Fang"), ("WoundCleaning", "HorklumpJuice", "Dittany_Byproduct")] {
                            for _ in 0..2 {
                                s.acquire(b, a, 1, now);
                                s.acquire(b, c, 1, now);
                                if s.bots[b].inv.qty(a) > 0 && s.bots[b].inv.qty(c) > 0 {
                                    s.bots[b].inv.take(a, 1);
                                    s.bots[b].inv.take(c, 1);
                                    s.bots[b].inv.add(potion, 1);
                                }
                            }
                        }
                    }
                }
            }
            s.deliver_mail(now + 120);
        }
        let end = start + (DAY_H * 3600.0) as i64;
        s.deliver_mail(end);
        for b in 0..s.bots.len() {
            let account = s.bots[b].account;
            // Fixed taps (Stage A's sim): the day's tasks; a fighter's daily purse and its gear sold.
            super::credit(&mut s.bots[b].inv, super::sim::gate_quest_line(), Reason::Quest);
            if s.bots[b].role == Role::Fighter {
                super::credit(&mut s.bots[b].inv, 96, Reason::DungeonPurse);
                super::pay_sale(&mut s.bots[b].inv, 1, 285, account, Some(&mut s.daily), None, Switches::ON);
            }
            // Two Floo trips a day.
            super::debit(&mut s.bots[b].inv, 12, Reason::Floo);
            // Commissions: whatever is carried and wanted.
            for slot in board.iter_mut() {
                let row = slot.clone();
                let mine = accounts.get(&(row.id.clone(), account)).copied().unwrap_or(0);
                let units = crate::quests::commissions::units_to_take_now(s.bots[b].inv.qty(&row.item), &row, mine, paid_by.get(&account).copied().unwrap_or(0), &book, end).0;
                if units == 0 {
                    continue;
                }
                let gold = units * row.unit_pay;
                s.bots[b].inv.take(&row.item, units);
                super::credit(&mut s.bots[b].inv, gold, Reason::Kind("commission"));
                *paid_by.entry(account).or_default() += gold;
                slot.delivered += units;
                book.paid += gold;
                *accounts.entry((row.id.clone(), account)).or_default() += units;
                s.commission_units += units;
                assert!(book.paid <= book.budget, "day {d}: commissions paid {} > budget {}", book.paid, book.budget);
            }
            // Surplus goods to the Exchange (and a quarter to the shop).
            let goods: Vec<String> = s.bots[b].inv.items.iter().filter(|i| s.items.is_living(&i.id)).map(|i| i.id.clone()).collect();
            for it in goods {
                s.list_surplus(b, &it, end);
            }
            // The next big-ticket item, when the purse allows.
            // Spending: the next broom upgrade / recipe when the purse allows; with savings past the
            // reserve, HL gear from Gladrags (a Rare piece, 30 g scaled).
            let mut extras = 0;
            while let Some((it, price)) = big.get(s.bots[b].bought).copied().or((extras < 20).then_some(("Gladrags_RarePiece", 30)))
                && s.bots[b].inv.money >= RESERVE + price
            {
                super::debit(&mut s.bots[b].inv, price, Reason::Buy);
                s.bots[b].inv.add(it, 1);
                if s.bots[b].bought < big.len() {
                    s.bots[b].bought += 1;
                } else {
                    extras += 1;
                }
            }
        }
        s.deliver_mail(end + 120);
        for b in &s.bots {
            let l = b.inv.ledger.take();
            s.book.add(l);
        }
        if (d + 1) % WEEK_DAYS == 0 {
            weeks.push((s.book.created(), s.book.destroyed()));
            stocks.push(purse_stock(&s));
        }
        s.commission_paid += book.paid as i64;
        yesterday_s = (4 * BOTS_PER_ROLE) as i64 * DAY_H as i64 * 3600;
        let l = s.shops.line(PIPPIN, "Maxima").cloned().unwrap();
        let (floor, ceiling) = (super::stock::sellback(l.price()), l.price());
        let trades: Vec<&(i64, u32, u32)> = s.maxima.iter().filter(|m| m.0 == day).collect();
        let units: u32 = trades.iter().map(|t| t.2).sum();
        let avg = if units > 0 { trades.iter().map(|t| t.1 as u64 * t.2 as u64).sum::<u64>() as f32 / units as f32 } else { 0.0 };
        rows_out.push(format!(
            "day {} {:<10} budget {:>5} g paid {:>5} g | Maxima: Pippin {:>3}->{:>3} g (pays {:>2}), stock {:>4.0}, Exchange {:>4} units avg {:>5.1} g | events: {}",
            d + 1,
            if market_day { "MarketDay" } else { "" },
            book.budget,
            book.paid,
            ceiling_start,
            ceiling,
            floor,
            l.stock,
            units,
            avg,
            s.events.titles()
        ));
        let _ = floor;
    }
    let sv = savings(start_stock, &stocks, &weeks, s.bots.len());
    // The manipulation bot: an account of its own, Maxima in hand.
    let mut cheat = Bot { role: Role::Brewer, account: 999, inv: Inventory { money: 50_000, ..default() }, ask: HashMap::new(), bought: 0, bench: Default::default() };
    cheat.inv.add("Maxima", 500);
    s.bots.push(cheat);
    let c = s.bots.len() - 1;
    let now = (FIRST_DAY + DAYS) * 86_400;
    let reference = s.market.reference("Maxima", s.items.buy_price("Maxima"), now);
    let (lo, hi) = super::exchange::band(reference);
    let mut manip: Vec<(String, Result<u32, Refusal>)> = vec![];
    for (what, side, qty, price) in [
        ("dump at 1 g", Side::Sell, 10, 1),
        ("below the band", Side::Sell, 10, lo - 1),
        ("bid 10x", Side::Buy, 1, reference * 10),
        ("above the band", Side::Buy, 1, hi + 1),
        ("corner the book (400)", Side::Sell, 400, reference),
        ("own sell at the reference", Side::Sell, 5, reference),
        ("own buy above it (would self-fill)", Side::Buy, 5, reference + 5),
    ] {
        manip.push((what.to_owned(), s.order(c, side, "Maxima", qty, price, now)));
    }
    let self_fills = s.fill_accounts.iter().filter(|(b, sl)| b == sl).count();
    // Results.
    let created = s.book.created();
    let destroyed = s.book.destroyed();
    let ratio = created as f64 / destroyed.max(1) as f64;
    let week1 = weeks[0].0 as f64 / weeks[0].1.max(1) as f64;
    let mut prices: Vec<u32> = s.maxima.iter().flat_map(|m| std::iter::repeat_n(m.1, m.2 as usize)).collect();
    prices.sort_unstable();
    let median = prices.get(prices.len() / 2).copied().unwrap_or(0);
    let l = s.shops.line(PIPPIN, "Maxima").cloned().unwrap();
    let (floor, ceiling) = (super::stock::sellback(l.price()), l.price());
    println!("\n== Economy Stage E sim: 20 bots, 28 days x 4 h (§10 asks 7; §1.2 measures 4 weeks) ==");
    for r in &rows_out {
        println!("{r}");
    }
    println!("\ngold by kind (transfers excluded from the ratio):");
    for (k, g) in &s.book.by {
        println!("  {k:<16} {g:>8}");
    }
    for (w, (c, d)) in weeks.iter().enumerate() {
        let (pc, pd) = if w == 0 { (0, 0) } else { weeks[w - 1] };
        println!("week {}: created {} g, destroyed {} g, ratio {:.3}", w + 1, c - pc, d - pd, (c - pc) as f64 / (d - pd).max(1) as f64);
    }
    println!("4 weeks: created {created} g, destroyed {destroyed} g, ratio {ratio:.3} (target 1.00-1.15); week 1 alone {week1:.3}");
    print_savings("stock vs flow", &sv);
    println!("commissions: {} units, {} g paid over the 4 weeks", s.commission_units, s.commission_paid);
    println!("Maxima: {} units traded, median {median} g; Pippin floor {floor} g / ceiling {ceiling} g", prices.len());
    println!("purses at the end: {:?}", s.bots.iter().take(20).map(|b| b.inv.money).collect::<Vec<_>>());
    println!("refused orders (bots): {:?}", s.refusals);
    println!("manipulation bot:");
    for (w, r) in &manip {
        println!("  {w:<38} {}", match r {
            Ok(f) => format!("placed ({f} filled)"),
            Err(e) => format!("REFUSED: {}", e.text()),
        });
    }
    println!("fills {} , self-fills {self_fills}", s.fill_accounts.len());
    assert!(!prices.is_empty(), "Maxima traded on the Exchange");
    assert!(median >= floor && median <= ceiling, "Maxima's median {median} outside Pippin's floor {floor} / ceiling {ceiling}");
    assert!((1.0..=1.15).contains(&ratio), "created / destroyed {ratio:.3} outside 1.00-1.15");
    // Polish pass: week 1 above the band is saving, not inflation: the gold held per bot peaks at
    // week 1 and falls after, and a server that keeps taking new players sits in the band.
    assert!(sv.saving_not_inflation(), "the gold held keeps growing after week 1: {sv:?}");
    assert_eq!(self_fills, 0);
    for (w, r) in &manip[..5] {
        assert!(r.is_err(), "{w} was not refused");
    }
    assert!(matches!(manip[0].1, Err(Refusal::Band)) && matches!(manip[3].1, Err(Refusal::Band)));
    // Its buy above its own ask filled from other accounts' asks only: its own sell is still open.
    assert!(s.market.mine(999).iter().any(|o| o.side == Side::Sell && o.qty == 5), "its own sell is stepped over");
}

/// Polish pass: the stock-vs-flow rule tells saving (a week-1 peak spent later) from inflation
/// (gold held climbing week after week), whatever week 1's ratio.
#[test]
fn savings_tell_saving_from_inflation() {
    // 10 bots: week 1 +4,000 (ratio 2.0), then spent: saving.
    let weeks = [(8_000, 4_000), (12_000, 9_000), (16_000, 14_000), (20_000, 19_500)];
    let stocks = [5_500, 4_500, 3_500, 2_000];
    let sv = savings(1_500, &stocks, &weeks, 10);
    assert_eq!((sv.week1_net, sv.drawn_down), (4_000, 3_500));
    assert!((sv.steady_ratio - 20_000.0 / 19_500.0).abs() < 1e-9);
    assert!(sv.saving_not_inflation(), "{sv:?}");
    // The same flows with the held gold still climbing at week 4: inflation.
    let climbing = savings(1_500, &[5_500, 6_000, 6_500, 7_000], &weeks, 10);
    assert!(!climbing.saving_not_inflation(), "{climbing:?}");
    // Econ-smuggler pass 2: saving for weeks (a week-3 peak) and then spending it is saving.
    let hump = savings(1_500, &[5_500, 6_000, 7_000, 3_000], &weeks, 10);
    assert!(hump.saving_not_inflation() && !hump.peaks_in_week1(), "{hump:?}");
    // Still above week 1 at the end, or never spent: not saving.
    assert!(!savings(1_500, &[5_500, 4_000, 5_000, 5_800], &weeks, 10).saving_not_inflation());
    assert!(!savings(1_500, &[5_500, 5_500, 5_500, 5_500], &weeks, 10).saving_not_inflation());
}
