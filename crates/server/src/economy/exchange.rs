//! Economy Stage E (docs/design/economy.md §6.3, §6.4, §9; owner decision §11.1 #8): the
//! **Gringotts Exchange**, an order book per item at the goblin banker's counter
//! (`bank.banker_location`), with owl orders from the Owlery (rc150: or the Post Office) for [`OWL_ORDER_FEE`] more.
//!
//! - **Orders**: limit sells (the items go into escrow) and buys (the galleons go into escrow),
//!   matched by price, then time; partial fills; the resting order's price is the trade price
//!   (a buyer who bid more gets the difference back). An order **never fills against its own
//!   account**: the matcher steps over it.
//! - **Fees (sinks)**: a [`shared::exchange::LISTING_FEE_PCT`] % listing fee (min 1 g, not refunded);
//!   the goblins' tax on each sale, paid by the seller: [`TAX_PERMILLE`], [`MARKET_DAY_TAX_PERMILLE`]
//!   on Saturdays (Market Day, §6.4), [`UNREST_TAX_PERMILLE`] during Goblin Unrest (§7.3).
//! - **Delivery**: fills, cancels and expiries travel by **Owl Post** (`store::trade` `mail` rows of
//!   kind `exchange` from "Gringotts", never returned), collected at the Owlery or the Post Office.
//! - **Limits (§9)**: [`MAX_OPEN_ORDERS`] per account; orders lapse after [`EXPIRY_DAYS`]; the price must
//!   sit in [`BAND_LOW`] × – [`BAND_HIGH`] × the item's reference price (the scaled HL price, or the
//!   7-day traded median once there are [`MEDIAN_MIN_TRADES`] trades); one account may hold at most
//!   [`MAX_LISTED_SHARE`] of an item's sell book (beyond [`LISTED_FREE_UNITS`]).
//! - **Escrow**: every change to the book is one store transaction (`store::exchange`), with the
//!   placing character's inventory, the fills, the letters and the tax rows; the in-memory book is
//!   reloaded from the store if a commit ever fails.
//!
//! Escape: `OPENHL_EXCHANGE=0` (no Exchange: every request refused). Properties: `exchange.*`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Mutex, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    exchange::{ExchangeRequest, ExchangeSync, Level, OrderEntry, Quote, Side, listing_fee, tax},
    inventory::{InventorySync, Money},
    net::{PlayerName, PlayerWorld, ReliableChannel},
    social::env_on,
};

use crate::{
    ClientInfo,
    economy::{Reason, Switches},
    inventory::Inventory,
    persist::Persisted,
    store::{
        AuditEntry, InvSnapshot, Store,
        exchange::{ExchangeCommit, FillRow, OrderRow, OrderUpdate},
        now,
        trade::MailRow,
    },
};

pub mod tuning {
    shared::tunables! {
        prefix = "exchange";
        /// The goblins' tax on each Exchange sale, per mille of its value (paid by the seller; §1.4).
        #[prop(unit = "‰", min = 0.0, max = 500.0)]
        pub static TAX_PERMILLE: u32 = 50;
        /// The tax on Market Day (Saturday, UTC; §6.4).
        #[prop(unit = "‰", min = 0.0, max = 500.0)]
        pub static MARKET_DAY_TAX_PERMILLE: u32 = 25;
        /// The tax while the goblins are restless (the Goblin Unrest market event, §7.3).
        #[prop(unit = "‰", min = 0.0, max = 500.0)]
        pub static UNREST_TAX_PERMILLE: u32 = 70;
        /// rc157: the goblins' least cut of a sale worth 2 g or more (g; never more than half the sale). 0: the
        /// per-mille tax alone, which rounds to nothing below 20 g (rc154 live: 0 g on a 14 g sale).
        #[prop(unit = "g", min = 0.0, max = 100.0)]
        pub static TAX_MIN: u32 = 0;
        /// Galleons more to place an order by owl from the Owlery (rc150: or the Hogsmeade Post Office).
        #[prop(unit = "g", min = 0.0)]
        pub static OWL_ORDER_FEE: u32 = 2;
        /// Open orders one account may hold.
        #[prop(min = 1.0, max = 1000.0)]
        pub static MAX_OPEN_ORDERS: u32 = 20;
        /// Real days before an open order lapses (its escrow comes back by owl; the fee doesn't).
        #[prop(unit = "d", min = 0.01, max = 90.0)]
        pub static EXPIRY_DAYS: f32 = 7.0;
        /// The lowest price an order may ask, × the item's reference price.
        #[prop(min = 0.01, max = 1.0)]
        pub static BAND_LOW: f32 = 0.25;
        /// The highest price an order may ask, × the item's reference price.
        #[prop(min = 1.0, max = 100.0)]
        pub static BAND_HIGH: f32 = 4.0;
        /// Trades in 7 days before the traded median replaces the scaled HL price as the reference.
        #[prop(min = 1.0)]
        pub static MEDIAN_MIN_TRADES: u32 = 20;
        /// rc129 (small servers): a traded median reference stays within the scaled HL price ÷ this and × this,
        /// so a few accounts trading among themselves can't move the band off the shop price (at 4 or less the
        /// shop price always stays inside it). 0: unbounded.
        #[prop(min = 0.0, max = 100.0)]
        pub static REFERENCE_HOLD: f32 = 0.0;
        /// The share of an item's sell book one account may hold (§9 manipulation).
        #[prop(min = 0.0, max = 1.0)]
        pub static MAX_LISTED_SHARE: f32 = 0.25;
        /// Units of an item an account may always list, whatever the share.
        #[prop(min = 0.0)]
        pub static LISTED_FREE_UNITS: u32 = 20;
        /// The most units in one order.
        #[prop(min = 1.0, max = 100000.0)]
        pub static MAX_ORDER_QTY: u32 = 999;
        /// How close to the goblin banker's counter (or the Owlery, for owl orders) a player must be.
        #[prop(unit = "m", min = 1.0, max = 100.0)]
        pub static COUNTER_M: f32 = 6.0;
        /// Exchange requests one player may send per second (more are refused and counted).
        #[prop(min = 1.0, max = 100.0)]
        pub static REQUESTS_PER_S: u32 = 4;
    }
}
pub use tuning::*;

/// `OPENHL_EXCHANGE=0`: no Exchange.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_EXCHANGE"))
}

/// Saturday (UTC): Market Day.
pub fn market_day(unix: i64) -> bool {
    (unix.div_euclid(86_400) + 4).rem_euclid(7) == 6
}

/// The tax in force (‰): Goblin Unrest, else Market Day, else the usual.
pub fn tax_permille(unix: i64, unrest: Option<u32>) -> u32 {
    unrest.unwrap_or_else(|| if crate::worldloop::market_day(unix) { MARKET_DAY_TAX_PERMILLE.get() } else { TAX_PERMILLE.get() })
}

/// rc157: the goblins' cut of a sale worth `value` at `permille`, at least `min` g (`exchange.tax_min`) but never
/// more than half the sale (a 1 g sale still pays none).
pub fn sale_tax(value: Money, permille: u32, min: Money) -> Money {
    tax(value, permille).max(min.min(value / 2))
}

/// rc81: a price outside the band is refused with the band itself ("the goblins take Maxima at 15-240 g"):
/// on an empty book nothing else tells a first seller what the goblins accept. `OPENHL_EX_BAND_TEXT=0`:
/// the bare refusal, as before.
pub fn band_refusal(item: &str, reference: Money) -> String {
    if !env_on("OPENHL_EX_BAND_TEXT") {
        return Refusal::Band.text().to_owned();
    }
    let (lo, hi) = band(reference);
    format!("{}: they take {item} at {lo}-{hi} g", Refusal::Band.text())
}

/// The band an order's price must sit in for this reference price.
pub fn band(reference: Money) -> (Money, Money) {
    let r = reference.max(1) as f32;
    (((r * BAND_LOW.get()).floor() as Money).max(1), ((r * BAND_HIGH.get()).ceil() as Money).max(1))
}

pub fn side_key(s: Side) -> &'static str {
    match s {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

/// One order in the book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub id: i64,
    pub account: i64,
    pub character: i64,
    pub name: String,
    pub side: Side,
    pub item: String,
    pub price: Money,
    /// Units placed.
    pub qty: u32,
    /// Units still open (in escrow).
    pub open: u32,
    pub fee: Money,
    pub placed_at: i64,
    pub expires_at: i64,
}

impl Order {
    fn row(&self) -> OrderRow {
        OrderRow {
            id: self.id,
            account: self.account,
            character: self.character,
            name: self.name.clone(),
            side: side_key(self.side).into(),
            item: self.item.clone(),
            price: self.price,
            qty: self.qty,
            open_qty: self.open,
            fee: self.fee,
            placed_at: self.placed_at,
            expires_at: self.expires_at,
        }
    }

    fn from_row(r: OrderRow) -> Self {
        Order {
            id: r.id,
            account: r.account,
            character: r.character,
            name: r.name,
            side: if r.side == "sell" { Side::Sell } else { Side::Buy },
            item: r.item,
            price: r.price,
            qty: r.qty,
            open: r.open_qty,
            fee: r.fee,
            placed_at: r.placed_at,
            expires_at: r.expires_at,
        }
    }

    pub fn entry(&self) -> OrderEntry {
        OrderEntry { id: self.id, side: self.side, item: self.item.clone(), price: self.price, qty: self.open, filled: self.qty - self.open, expires_at: self.expires_at }
    }
}

/// Why an order was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Qty,
    /// Outside the price band (§9: counted in the cheats ledger).
    Band,
    TooMany,
    Share,
    Untradeable,
}

impl Refusal {
    pub fn text(self) -> &'static str {
        match self {
            Refusal::Qty => "that quantity won't do",
            Refusal::Band => "the goblins won't take that price",
            Refusal::TooMany => "you have too many orders open",
            Refusal::Share => "you already list too much of that",
            Refusal::Untradeable => "that can't be traded",
        }
    }
}

/// Mints ids unique across restarts (orders, fills and the letters they send) and, on a shared store, across
/// realms (`store::mint_id`). One counter per process: the store thread mints too when it matches an order
/// against the stored book ([`derive`]).
#[derive(Resource, Default)]
pub struct Ids;

static ID_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The next Exchange id (any thread).
pub fn mint_id() -> i64 {
    crate::store::mint_id(ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1))
}

impl Ids {
    pub fn mint(&mut self) -> i64 {
        mint_id()
    }
}

/// What a change to the book writes (one store transaction) and tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub commit: ExchangeCommit,
    /// Units the placed order filled at once.
    pub filled: u32,
}

/// The book: open orders and the last week of trades (price history).
#[derive(Resource, Default)]
pub struct Market {
    pub orders: BTreeMap<i64, Order>,
    /// Per item: (Unix s, price, units), oldest first, the last 7 days.
    trades: HashMap<String, VecDeque<(i64, Money, u32)>>,
    pub loaded: bool,
    loading: Option<Mutex<mpsc::Receiver<anyhow::Result<(Vec<OrderRow>, Vec<FillRow>)>>>>,
    /// Shared store phase 3: another reload is wanted once the one in flight lands (a change came meanwhile).
    again: bool,
    /// rc129: the reference rule (None: the properties; the sims set their own).
    pub rule: Option<RefRule>,
}

/// rc129: when the traded median becomes an item's reference, and how far it may move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RefRule {
    /// [`MEDIAN_MIN_TRADES`].
    pub min_trades: u32,
    /// [`REFERENCE_HOLD`].
    pub hold: f32,
}

impl RefRule {
    pub fn from_props() -> Self {
        RefRule { min_trades: MEDIAN_MIN_TRADES.get(), hold: REFERENCE_HOLD.get() }
    }

    /// A median held within `base` ÷ / × [`RefRule::hold`].
    pub fn held(&self, median: Money, base: Money) -> Money {
        if self.hold <= 0.0 {
            return median;
        }
        let h = self.hold.max(1.0);
        let (lo, hi) = (((base as f32 / h).ceil() as Money).max(1), ((base as f32 * h).floor() as Money).max(1));
        median.clamp(lo, hi.max(lo))
    }
}

const WEEK: i64 = 7 * 86_400;

impl Market {
    /// The book as stored (startup or after a failed commit).
    pub fn load(&mut self, orders: Vec<OrderRow>, fills: Vec<FillRow>) {
        self.orders = orders.into_iter().map(|r| (r.id, Order::from_row(r))).collect();
        self.trades.clear();
        for f in fills {
            self.trades.entry(f.item.clone()).or_default().push_back((f.at, f.price, f.qty));
        }
        self.loaded = true;
    }

    fn record(&mut self, item: &str, at: i64, price: Money, qty: u32) {
        let q = self.trades.entry(item.to_owned()).or_default();
        q.push_back((at, price, qty));
        while q.front().is_some_and(|t| t.0 < at - WEEK) {
            q.pop_front();
        }
    }

    /// The 7-day traded median (by trade), once there are enough trades.
    pub fn median(&self, item: &str, now: i64) -> Option<Money> {
        let q = self.trades.get(item)?;
        let mut p: Vec<Money> = q.iter().filter(|t| t.0 >= now - WEEK).map(|t| t.1).collect();
        if p.is_empty() {
            return None;
        }
        p.sort_unstable();
        Some(p[p.len() / 2])
    }

    /// Tests: a trade in the price history.
    #[cfg(test)]
    pub(crate) fn note_trade_for_test(&mut self, item: &str, price: Money, qty: u32, at: i64) {
        self.record(item, at, price, qty);
    }

    /// Lore-loop §2 (the Prophet's market line): each item with at least `min_trades` trades in 7 days
    /// and one since `since`: (item, median price since `since`, 7-day median). Names no trader.
    pub fn movers(&self, since: i64, now: i64, min_trades: usize) -> Vec<(String, Money, Money)> {
        let mut out = vec![];
        for (item, q) in &self.trades {
            let week: Vec<Money> = q.iter().filter(|t| t.0 >= now - WEEK).map(|t| t.1).collect();
            let mut recent: Vec<Money> = q.iter().filter(|t| t.0 >= since.max(now - WEEK)).map(|t| t.1).collect();
            if week.len() < min_trades.max(1) || recent.is_empty() {
                continue;
            }
            recent.sort_unstable();
            if let Some(m) = self.median(item, now) {
                out.push((item.clone(), recent[recent.len() / 2], m));
            }
        }
        out.sort();
        out
    }

    pub(crate) fn trades_7d(&self, item: &str, now: i64) -> usize {
        self.trades.get(item).map_or(0, |q| q.iter().filter(|t| t.0 >= now - WEEK).count())
    }

    /// The price orders are judged against: the traded median with enough trades, else `base`
    /// (the scaled HL price).
    pub fn reference(&self, item: &str, base: Money, now: i64) -> Money {
        let rule = self.rule.unwrap_or_else(RefRule::from_props);
        match self.median(item, now).filter(|_| self.floats(item, now)) {
            Some(m) => rule.held(m, base),
            None => base,
        }
        .max(1)
    }

    /// rc129: the item's reference is its traded median now (enough trades this week).
    pub fn floats(&self, item: &str, now: i64) -> bool {
        self.trades_7d(item, now) >= self.rule.map_or_else(|| MEDIAN_MIN_TRADES.get(), |r| r.min_trades).max(1) as usize
    }

    pub fn open_count(&self, account: i64) -> usize {
        self.orders.values().filter(|o| o.account == account).count()
    }

    fn listed(&self, item: &str, account: Option<i64>) -> u32 {
        self.orders.values().filter(|o| o.side == Side::Sell && o.item == item && account.is_none_or(|a| a == o.account)).map(|o| o.open).sum()
    }

    /// The checks before any escrow moves.
    pub fn check(&self, account: i64, side: Side, item: &str, qty: u32, price: Money, reference: Money) -> Result<(), Refusal> {
        if qty == 0 || qty > MAX_ORDER_QTY.get() || price == 0 {
            return Err(Refusal::Qty);
        }
        let (lo, hi) = band(reference);
        if price < lo || price > hi {
            return Err(Refusal::Band);
        }
        if self.open_count(account) >= MAX_OPEN_ORDERS.get() as usize {
            return Err(Refusal::TooMany);
        }
        if side == Side::Sell {
            let mine = self.listed(item, Some(account)) + qty;
            let book = self.listed(item, None) + qty;
            let cap = ((book as f32 * MAX_LISTED_SHARE.get()).ceil() as u32).max(LISTED_FREE_UNITS.get());
            if mine > cap {
                return Err(Refusal::Share);
            }
        }
        Ok(())
    }

    /// Resting orders `taker` can fill, best first: price, then time; never the taker's own account.
    fn matches(&self, taker: &Order) -> Vec<i64> {
        let mut v: Vec<&Order> = self
            .orders
            .values()
            .filter(|o| o.item == taker.item && o.side != taker.side && o.account != taker.account && o.open > 0)
            .filter(|o| match taker.side {
                Side::Buy => o.price <= taker.price,
                Side::Sell => o.price >= taker.price,
            })
            .collect();
        v.sort_by(|a, b| match taker.side {
            Side::Buy => a.price.cmp(&b.price).then(a.id.cmp(&b.id)),
            Side::Sell => b.price.cmp(&a.price).then(a.id.cmp(&b.id)),
        });
        v.into_iter().map(|o| o.id).collect()
    }

    /// Places an order whose escrow has already left the placer: matches it, records the fills,
    /// writes the letters. The order rests with what is left.
    pub fn place(&mut self, mut order: Order, tax_pm: u32, now: i64, deliver_at: i64, mint: &mut impl FnMut() -> i64) -> Change {
        let mut c = Change::default();
        // The taker's own letter gathers everything it gets in this placement.
        let (mut taker_items, mut taker_gold, mut lines) = (0u32, 0 as Money, vec![]);
        for id in self.matches(&order) {
            if order.open == 0 {
                break;
            }
            let Some(rest) = self.orders.get_mut(&id) else { continue };
            let f = order.open.min(rest.open);
            let price = rest.price;
            let value = price.saturating_mul(f);
            let cut = sale_tax(value, tax_pm, TAX_MIN.get());
            let (buy, sell) = if order.side == Side::Buy { (&order, &*rest) } else { (&*rest, &order) };
            let fill = FillRow { id: mint(), at: now, item: order.item.clone(), buy_order: buy.id, sell_order: sell.id, qty: f, price, tax: cut };
            // The resting side's letter, now.
            let (rest_items, rest_gold, rest_text) = match rest.side {
                Side::Buy => (f, 0, format!("Your order filled: {f} x {} bought at {price} g each.", crate::quests::model::item_label(&order.item))),
                Side::Sell => (0, value - cut, format!("Your order filled: {f} x {} sold at {price} g each; the goblins took {cut} g.", crate::quests::model::item_label(&order.item))),
            };
            c.commit.letters.push(letter(mint(), rest.character, &rest.item, rest_items, rest_gold, rest_text, now, deliver_at));
            // The taker's share.
            match order.side {
                Side::Buy => {
                    taker_items += f;
                    taker_gold += (order.price - price).saturating_mul(f);
                }
                Side::Sell => taker_gold += value - cut,
            }
            lines.push(format!("{f} at {price} g"));
            // The tax: a sink row on the seller (paired with its escrow transfer).
            let (seller_acct, seller_char) = if order.side == Side::Sell { (order.account, order.character) } else { (rest.account, rest.character) };
            if cut > 0 {
                let row = |kind: &str, g: i64| AuditEntry { kind: kind.into(), item_id: None, qty_delta: 0, gold_delta: g, detail: format!("fill {}", fill.id) };
                c.commit.ledger.push((seller_acct, seller_char, row("exchange", cut as i64)));
                c.commit.ledger.push((seller_acct, seller_char, row("exchange_tax", -(cut as i64))));
            }
            rest.open -= f;
            order.open -= f;
            c.filled += f;
            c.commit.updates.push(OrderUpdate { id, open_qty: rest.open, state: if rest.open == 0 { "filled" } else { "open" } });
            if rest.open == 0 {
                self.orders.remove(&id);
            }
            self.record(&fill.item, now, price, f);
            c.commit.fills.push(fill);
        }
        if taker_items > 0 || taker_gold > 0 {
            let label = crate::quests::model::item_label(&order.item);
            let text = match order.side {
                Side::Buy => format!("Bought {taker_items} x {label} ({}).", lines.join(", ")),
                Side::Sell => format!("Sold {} x {label} ({}); the goblins took their cut.", c.filled, lines.join(", ")),
            };
            c.commit.letters.push(letter(mint(), order.character, &order.item, taker_items, taker_gold, text, now, deliver_at));
        }
        c.commit.new_order = Some(order.row());
        if order.open > 0 {
            self.orders.insert(order.id, order);
        }
        c
    }

    /// Closes an order (`state` `cancelled` or `expired`); its escrow goes back by owl.
    fn close(&mut self, id: i64, state: &'static str, now: i64, deliver_at: i64, mint: &mut impl FnMut() -> i64) -> Option<ExchangeCommit> {
        let o = self.orders.remove(&id)?;
        let (items, gold) = match o.side {
            Side::Sell => (o.open, 0),
            Side::Buy => (0, o.price.saturating_mul(o.open)),
        };
        let why = if state == "expired" { "lapsed" } else { "was cancelled" };
        let text = format!("Your {} order for {} x {} {why}; here is what was held.", side_key(o.side), o.open, crate::quests::model::item_label(&o.item));
        Some(ExchangeCommit { updates: vec![OrderUpdate { id, open_qty: 0, state }], letters: vec![letter(mint(), o.character, &o.item, items, gold, text, now, deliver_at)], ..default() })
    }

    /// The account's own order, cancelled.
    pub fn cancel(&mut self, id: i64, account: i64, now: i64, deliver_at: i64, mint: &mut impl FnMut() -> i64) -> Result<ExchangeCommit, &'static str> {
        match self.orders.get(&id) {
            Some(o) if o.account == account => Ok(self.close(id, "cancelled", now, deliver_at, mint).expect("present")),
            _ => Err("no such order of yours"),
        }
    }

    /// Every lapsed order, closed (one transaction).
    pub fn expire(&mut self, now: i64, deliver_at: i64, mint: &mut impl FnMut() -> i64) -> Option<ExchangeCommit> {
        let ids: Vec<i64> = self.orders.values().filter(|o| o.expires_at <= now).map(|o| o.id).collect();
        let mut all = ExchangeCommit::default();
        for id in ids {
            if let Some(c) = self.close(id, "expired", now, deliver_at, mint) {
                all.updates.extend(c.updates);
                all.letters.extend(c.letters);
            }
        }
        (!all.updates.is_empty()).then_some(all)
    }

    /// The asks (low to high) and bids (high to low) of an item, by price level.
    pub fn book(&self, item: &str) -> (Vec<Level>, Vec<Level>) {
        let mut asks: BTreeMap<Money, u32> = BTreeMap::new();
        let mut bids: BTreeMap<Money, u32> = BTreeMap::new();
        for o in self.orders.values().filter(|o| o.item == item) {
            *(if o.side == Side::Sell { &mut asks } else { &mut bids }).entry(o.price).or_default() += o.open;
        }
        (asks.into_iter().map(|(price, qty)| Level { price, qty }).collect(), bids.into_iter().rev().map(|(price, qty)| Level { price, qty }).collect())
    }

    pub fn quote(&self, item: &str, base: Money, now: i64) -> Quote {
        let (asks, bids) = self.book(item);
        let t = self.trades.get(item);
        Quote {
            item: item.to_owned(),
            ask: asks.first().map(|l| (l.price, l.qty)),
            bid: bids.first().map(|l| (l.price, l.qty)),
            last: t.and_then(|q| q.back()).map(|x| x.1),
            volume_24h: t.map_or(0, |q| q.iter().filter(|x| x.0 >= now - 86_400).map(|x| x.2).sum()),
            median_7d: self.median(item, now),
            band: band(self.reference(item, base, now)),
        }
    }

    /// Items with open orders or trades this week.
    pub fn items(&self) -> Vec<String> {
        let mut v: Vec<String> = self.orders.values().map(|o| o.item.clone()).chain(self.trades.iter().filter(|(_, q)| !q.is_empty()).map(|(i, _)| i.clone())).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn mine(&self, account: i64) -> Vec<OrderEntry> {
        self.orders.values().filter(|o| o.account == account).map(Order::entry).collect()
    }
}

/// An Exchange letter (sender "Gringotts", kind `exchange`, never returned).
fn letter(id: i64, to: i64, item: &str, items: u32, gold: Money, text: String, now: i64, deliver_at: i64) -> MailRow {
    MailRow {
        id,
        sender_id: None,
        sender_name: "Gringotts".into(),
        recipient_id: to,
        kind: "exchange".into(),
        text,
        gold,
        cod: 0,
        postage: 0,
        items: if items > 0 { vec![(item.to_owned(), items)] } else { vec![] },
        sent_at: now,
        deliver_at,
        expires_at: 0,
    }
}

/// Shared store phase 3: the stored book's answer to a commit's intent (`store::exchange::Intent`), run on the
/// store thread inside the commit's transaction with `book` = the stored open orders of the items it touches
/// (locked). The placer's inventory goes through unchanged (its escrow left the bag whatever matches).
pub fn derive(book: Vec<OrderRow>, c: &ExchangeCommit, intent: &crate::store::exchange::Intent, now: i64) -> ExchangeCommit {
    use crate::store::exchange::Intent;
    let mut m = Market::default();
    m.load(book, vec![]);
    let mut mint = mint_id;
    let mut out = match intent {
        Intent::Place { tax_pm, deliver_at } => match &c.new_order {
            Some(row) => {
                let mut order = Order::from_row(row.clone());
                order.open = order.qty;
                m.place(order, *tax_pm, now, *deliver_at, &mut mint).commit
            }
            None => ExchangeCommit::default(),
        },
        Intent::Close { deliver_at } => {
            let mut all = ExchangeCommit::default();
            for u in &c.updates {
                if let Some(x) = m.close(u.id, u.state, now, *deliver_at, &mut mint) {
                    all.updates.extend(x.updates);
                    all.letters.extend(x.letters);
                }
            }
            all
        }
    };
    out.inv = c.inv.clone();
    out
}

/// Takes an order's escrow and fees out of the placer's bag (all checked first). `Err`: nothing moved.
/// rc123: a sell order for more than the player carries says so, before the book's checks (rc122: 25 listed
/// while carrying 5 got "you already list too much of that").
pub fn carry_refusal(inv: &Inventory, side: Side, item: &str, qty: u32) -> Option<&'static str> {
    (side == Side::Sell && inv.qty(item) < qty).then_some("you don't carry that many")
}

pub fn take_escrow(inv: &mut Inventory, side: Side, item: &str, qty: u32, price: Money, owl: Money) -> Result<Money, &'static str> {
    let fee = listing_fee(qty, price);
    let gold = match side {
        Side::Buy => price.checked_mul(qty).ok_or("that is more galleons than exist")?,
        Side::Sell => 0,
    };
    if inv.money < gold.saturating_add(fee).saturating_add(owl) {
        return Err("not enough galleons");
    }
    if let Some(why) = carry_refusal(inv, side, item, qty) {
        return Err(why);
    }
    if side == Side::Sell {
        inv.take(item, qty);
    }
    if gold > 0 {
        crate::economy::debit(inv, gold, Reason::Kind("exchange"));
    }
    crate::economy::debit(inv, fee, Reason::Kind("exchange_fee"));
    if owl > 0 {
        crate::economy::debit(inv, owl, Reason::Postage);
    }
    Ok(fee)
}

// ---------------------------------------------------------------------------
// Bevy side
// ---------------------------------------------------------------------------

/// Per player: requests this second (rate limit).
#[derive(Component, Default)]
pub struct ExchangeClient {
    rate: (u32, u32),
}

impl ExchangeClient {
    fn over_rate(&mut self, t: f32) -> bool {
        let sec = t as u32;
        if self.rate.0 != sec {
            self.rate = (sec, 0);
        }
        self.rate.1 += 1;
        self.rate.1 > REQUESTS_PER_S.get().max(1)
    }
}

/// rc150 (`OPENHL_POST_OFFICE_ORDERS=0`: the Owlery only, rc149): the Hogsmeade Post Office takes Exchange
/// orders by owl too, for the same [`OWL_ORDER_FEE`], as it already takes shop owl orders and hands out
/// Gringotts' letters.
pub fn post_office_orders() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("OPENHL_POST_OFFICE_ORDERS"))
}

/// Does the owl office `id` (`owlpost.offices`) send Exchange orders? The Owlery always; HL's
/// `HM_PostOffice` / `HM_PostOffice_Vendor` when `post_office` ([`post_office_orders`]).
pub fn sends_orders(id: &str, post_office: bool) -> bool {
    id.contains("Owlery") || (post_office && id.starts_with("HM_PostOffice"))
}

/// The refusal away from every place that takes an order.
fn place_refusal(post_office: bool) -> &'static str {
    if post_office { "orders are placed at the Gringotts counter, or by owl from the Owlery or the Post Office" } else { "orders are placed at the Gringotts counter, or by owl from the Owlery" }
}

/// Where a player may use the Exchange: (at the counter, at an owl office that sends orders).
fn where_at(banker: Option<&crate::bank::Banker>, offices: Option<&crate::owlpost::PostOffices>, pos: &Position, world: Option<&PlayerWorld>) -> (bool, bool) {
    where_at_feet(banker.and_then(|b| b.counter), offices, crate::wardrobe::overland_feet(Some(pos), world), post_office_orders())
}

/// [`where_at`] from the player's Overland feet.
fn where_at_feet(counter: Option<Vec3>, offices: Option<&crate::owlpost::PostOffices>, feet: Option<Vec3>, post_office: bool) -> (bool, bool) {
    let r = COUNTER_M.get();
    let counter = matches!((counter, feet), (Some(c), Some(f)) if c.distance(f) <= r);
    let owl = offices.is_some_and(|o| o.0.iter().any(|(id, at)| sends_orders(id, post_office) && feet.is_some_and(|f| at.distance(f) <= crate::owlpost::RANGE_M.get())));
    (counter, owl)
}

/// The inventory's change booked: whatever changed before (own kinds), then this order's rows.
fn book_change(p: &mut Persisted, inv: &Inventory, pre: Option<(InvSnapshot, Vec<AuditEntry>)>, detail: &str) -> (InvSnapshot, Vec<AuditEntry>) {
    let change = crate::persist::take_inventory_change(p, inv, "exchange");
    let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    if let Some((_, rows)) = &change {
        audit.extend(rows.iter().cloned().map(|mut r| {
            r.detail = detail.to_owned();
            r
        }));
    }
    let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(inv));
    (snap, audit)
}

/// Commits a change; a failure, or a stored book that matched differently from this realm's cache (shared
/// store phase 3: another realm changed it), reloads the book from the store (the authority).
fn commit(store: &Store, c: ExchangeCommit, reload: &std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let flag = reload.clone();
    store.exec(move |r| match r.commit_exchange(&c, now()) {
        Ok(true) => {}
        Ok(false) => {
            info!("exchange: the stored book matched differently from this realm's cache; reloading it");
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        Err(e) => {
            error!("store: exchange commit failed ({e:#}); the book will be reloaded");
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
    });
}

/// Operators and tests (`/economy order <name> ...`, `/economy cancel <name> <id>`): a request as if `name` had
/// sent it, placed by owl (the owl fee applies) wherever the player stands; the same gold, band and store rules.
static CONSOLE: Mutex<Vec<(String, ExchangeRequest)>> = Mutex::new(Vec::new());

pub fn push_console(name: &str, req: ExchangeRequest) {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_owned(), req));
}

/// Set by a failed commit (from the store thread).
#[derive(Resource, Default, Clone)]
pub struct Reload(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

/// The sync a player sees.
fn sync_of(m: &Market, account: i64, book: Option<&str>, at: (bool, bool), items: Option<&crate::inventory::ItemCatalog>, events: Option<&crate::quests::happenings::MarketEvents>, reason: &str) -> ExchangeSync {
    let unix = now();
    let base = |i: &str| items.map_or(1, |c| c.exchange_base(i));
    ExchangeSync {
        ok: reason.is_empty(),
        reason: reason.to_owned(),
        at_counter: at.0 || at.1,
        tax_permille: tax_permille(unix, events.and_then(|e| e.tax_permille())),
        market_day: crate::worldloop::market_day(unix),
        event: events.map(|e| e.titles()).unwrap_or_default(),
        quotes: m.items().iter().map(|i| m.quote(i, base(i), unix)).collect(),
        mine: m.mine(account),
        book: book.map(|i| {
            let (a, b) = m.book(i);
            (i.to_owned(), a, b)
        }),
    }
}

/// Loads the book at startup; reloads it (shared store phase 3: in the background, the old book serving
/// meanwhile) after a failed or disagreeing commit and when another realm changed it.
fn load_book(store: Option<Res<Store>>, mut m: ResMut<Market>, reload: Res<Reload>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>) {
    let mut want = reload.0.swap(false, std::sync::atomic::Ordering::AcqRel);
    if let Some(g) = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::EXCHANGE))
        && g != *seen
    {
        *seen = g;
        want = true;
    }
    let Some(store) = store.as_deref() else {
        m.loaded = true;
        return;
    };
    if want && m.loading.is_some() {
        m.again = true;
    }
    let start = |m: &mut Market| {
        let since = now() - WEEK;
        m.loading = Some(Mutex::new(store.call(move |r| Ok((r.load_open_orders()?, r.load_fills_since(since)?)))));
    };
    match m.loading.take() {
        None if want || !m.loaded => start(&mut m),
        None => {}
        Some(rx) => {
            let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
            match got {
                Err(mpsc::TryRecvError::Empty) => m.loading = Some(rx),
                Ok(Ok((orders, fills))) => {
                    if !m.loaded {
                        info!("exchange: book loaded ({} open order(s), {} fill(s) this week)", orders.len(), fills.len());
                    }
                    m.load(orders, fills);
                    if std::mem::take(&mut m.again) {
                        start(&mut m);
                    }
                }
                other => {
                    error!("exchange: loading the book failed ({:?}); retrying", other.err());
                    start(&mut m);
                }
            }
        }
    }
}

#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct Trader {
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    persisted: Option<&'static mut Persisted>,
    name: Option<&'static PlayerName>,
    client: Option<&'static mut ExchangeClient>,
}

/// The world facts a request reads, as one parameter.
#[derive(bevy::ecs::system::SystemParam)]
pub struct ExchangeWorld<'w> {
    store: Option<Res<'w, Store>>,
    sw: Option<Res<'w, Switches>>,
    banker: Option<Res<'w, crate::bank::Banker>>,
    offices: Option<Res<'w, crate::owlpost::PostOffices>>,
    untradeable: Option<Res<'w, crate::trade::Untradeable>>,
    items: Option<Res<'w, crate::inventory::ItemCatalog>>,
    events: Option<Res<'w, crate::quests::happenings::MarketEvents>>,
    barred: Option<Res<'w, crate::school::hogsmeade::HogsmeadeBarred>>,
    clock: Option<Res<'w, crate::clock::GameClock>>,
    /// rc149: the quest feed (an order placed counts as the Exchange tried, `quests::model::Ev::Trade`).
    bus: Option<Res<'w, crate::quests::feed::GameBus>>,
}

fn handle_requests(
    mut commands: Commands,
    time: Res<Time>,
    w: ExchangeWorld,
    mut market: ResMut<Market>,
    mut ids: ResMut<Ids>,
    reload: Res<Reload>,
    // (A link has its receiver only once its client sent a request; a console order may come before.)
    mut links: Query<(Option<&mut MessageReceiver<ExchangeRequest>>, &ClientInfo, &mut MessageSender<ExchangeSync>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<Trader>,
) {
    let t = time.elapsed_secs();
    let sw = Switches::of(w.sw.as_deref());
    let unix = now();
    let scale = w.clock.as_ref().map_or(crate::clock::SCALE.get(), |c| c.scale);
    let deliver_at = unix + crate::owlpost::delivery_s(crate::owlpost::DELIVERY_GAME_MIN.get(), scale);
    let mut console = std::mem::take(&mut *CONSOLE.lock().unwrap_or_else(|e| e.into_inner()));
    for (rx, info, mut tx, mut inv_tx) in &mut links {
        let mut reqs: Vec<(ExchangeRequest, bool)> = rx.map(|mut rx| rx.receive().take(4).map(|r| (r, false)).collect()).unwrap_or_default();
        let Some(me) = info.player else { continue };
        let who = info.name.clone().unwrap_or_else(|| "?".into());
        let Ok(mut body) = players.get_mut(me) else { continue };
        if let Some(n) = body.name.map(|n| n.0.clone()) {
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut console).into_iter().partition(|(who, _)| who.eq_ignore_ascii_case(&n));
            console = rest;
            reqs.extend(mine.into_iter().map(|(_, r)| (r, true)));
        }
        let Some(mut client) = body.client.take() else {
            commands.entity(me).try_insert(ExchangeClient::default());
            continue;
        };
        let near = where_at(w.banker.as_deref(), w.offices.as_deref(), body.pos, body.world);
        let account = body.persisted.as_deref().map_or(-(me.to_bits() as i64), |p| p.account_id);
        for (req, by_console) in reqs {
            let at = if by_console { (false, true) } else { near };
            let reply = |tx: &mut MessageSender<ExchangeSync>, m: &Market, book: Option<&str>, why: &str| {
                if !why.is_empty() {
                    info!("exchange: {who}'s request refused ({why})");
                }
                tx.send::<ReliableChannel>(sync_of(m, account, book, at, w.items.as_deref(), w.events.as_deref(), why));
            };
            if !enabled() || !crate::owlpost::enabled() {
                reply(&mut tx, &market, None, "the Exchange is closed on this server");
                continue;
            }
            // Shared store phase 6a: no money moves while the database is unreachable.
            if w.store.as_deref().is_some_and(|s| s.ledgers_closed()) {
                reply(&mut tx, &market, None, crate::store::LEDGERS_CLOSED);
                continue;
            }
            if !by_console && client.over_rate(t) {
                crate::cheats::note(&who, crate::cheats::Check::ExchangeRate, "");
                continue;
            }
            if !market.loaded {
                reply(&mut tx, &market, None, "the goblins are still counting");
                continue;
            }
            match req {
                ExchangeRequest::Open => reply(&mut tx, &market, None, ""),
                ExchangeRequest::Book(item) => reply(&mut tx, &market, Some(&item), ""),
                ExchangeRequest::Cancel(id) => {
                    let mut mint = || ids.mint();
                    match market.cancel(id, account, unix, deliver_at, &mut mint) {
                        Ok(mut c) => {
                            c.intent = Some(crate::store::exchange::Intent::Close { deliver_at });
                            info!("exchange: {who} cancelled order {id}");
                            if let Some(store) = w.store.as_deref() {
                                commit(store, c, &reload.0);
                            }
                            reply(&mut tx, &market, None, "");
                        }
                        Err(why) => reply(&mut tx, &market, None, why),
                    }
                }
                ExchangeRequest::Place { side, item, qty, price } => {
                    let (counter, owlery) = at;
                    if !counter && !owlery {
                        reply(&mut tx, &market, None, place_refusal(post_office_orders()));
                        continue;
                    }
                    if counter && let Some(why) = w.barred.as_deref().and_then(|b| b.permission_refusal(me)) {
                        reply(&mut tx, &market, None, &why);
                        continue;
                    }
                    let Some(store) = w.store.as_deref() else {
                        reply(&mut tx, &market, None, "the Exchange is closed on this server");
                        continue;
                    };
                    let Some(p) = body.persisted.as_deref_mut() else { continue };
                    if !p.ready_for_craft() {
                        reply(&mut tx, &market, None, "your belongings are still being fetched");
                        continue;
                    }
                    let known = w.items.as_deref().is_some_and(|c| c.known(&item));
                    if !known || w.untradeable.as_deref().is_some_and(|u| !u.allows(&item, sw)) || crate::economy::untradeable(&item, sw) {
                        crate::cheats::note(&who, crate::cheats::Check::TradeInvalid, &item);
                        reply(&mut tx, &market, None, Refusal::Untradeable.text());
                        continue;
                    }
                    let base = w.items.as_deref().map_or(1, |c| c.exchange_base(&item));
                    let reference = market.reference(&item, base, unix);
                    if let Some(why) = carry_refusal(&body.inv, side, &item, qty) {
                        reply(&mut tx, &market, Some(&item), why);
                        continue;
                    }
                    if let Err(r) = market.check(account, side, &item, qty, price, reference) {
                        if r == Refusal::Band {
                            crate::cheats::note(&who, crate::cheats::Check::ExchangeBand, &format!("{item} at {price} g (band {:?})", band(reference)));
                            reply(&mut tx, &market, Some(&item), &band_refusal(&item, reference));
                            continue;
                        }
                        reply(&mut tx, &market, Some(&item), r.text());
                        continue;
                    }
                    let pre = crate::persist::take_inventory_change_as(p, &body.inv, None);
                    let owl = if counter { 0 } else { OWL_ORDER_FEE.get() };
                    let fee = match take_escrow(&mut body.inv, side, &item, qty, price, owl) {
                        Ok(f) => f,
                        Err(why) => {
                            reply(&mut tx, &market, Some(&item), why);
                            continue;
                        }
                    };
                    let id = ids.mint();
                    let order = Order { id, account, character: p.character_id, name: who.clone(), side, item: item.clone(), price, qty, open: qty, fee, placed_at: unix, expires_at: unix + (EXPIRY_DAYS.get() as f64 * 86_400.0) as i64 };
                    let tax_pm = tax_permille(unix, w.events.as_deref().and_then(|e| e.tax_permille()));
                    let mut mint = || ids.mint();
                    let mut change = market.place(order, tax_pm, unix, deliver_at, &mut mint);
                    let (snap, audit) = book_change(p, &body.inv, pre, &format!("order {id}"));
                    change.commit.inv = Some((p.account_id, p.character_id, snap, audit));
                    change.commit.intent = Some(crate::store::exchange::Intent::Place { tax_pm, deliver_at });
                    info!("exchange: {who} placed {} {qty} x {item} at {price} g (order {id}, fee {fee} g{}); {} filled at once", side_key(side), if owl > 0 { ", by owl" } else { "" }, change.filled);
                    commit(store, change.commit, &reload.0);
                    crate::quests::emit(w.bus.as_deref(), me, crate::quests::model::Ev::Trade);
                    inv_tx.send::<ReliableChannel>(body.inv.sync());
                    reply(&mut tx, &market, Some(&item), "");
                }
            }
        }
    }
    for (name, _) in console {
        println!("/economy: no player named {name} in this realm");
    }
}

/// Lapsed orders go back by owl (every minute); old rows are pruned (every hour).
fn sweep(time: Res<Time>, store: Option<Res<Store>>, mut market: ResMut<Market>, mut ids: ResMut<Ids>, reload: Res<Reload>, clock: Option<Res<crate::clock::GameClock>>, mut next: Local<(f32, f32)>) {
    let Some(store) = store.as_deref() else { return };
    let t = time.elapsed_secs();
    if !market.loaded || t < next.0 {
        return;
    }
    next.0 = t + 60.0;
    let unix = now();
    let scale = clock.as_ref().map_or(crate::clock::SCALE.get(), |c| c.scale);
    let deliver_at = unix + crate::owlpost::delivery_s(crate::owlpost::DELIVERY_GAME_MIN.get(), scale);
    let mut mint = || ids.mint();
    if let Some(mut c) = market.expire(unix, deliver_at, &mut mint) {
        info!("exchange: {} order(s) lapsed", c.updates.len());
        c.intent = Some(crate::store::exchange::Intent::Close { deliver_at });
        commit(store, c, &reload.0);
    }
    if t >= next.1 {
        next.1 = t + 3600.0;
        store.save("exchange prune", move |r| r.prune_exchange(unix - 30 * 86_400));
    }
}

/// Every player gets an Exchange rate counter.
fn ensure_client(mut commands: Commands, players: Query<Entity, (With<crate::ServerPlayer>, Without<ExchangeClient>)>) {
    for e in &players {
        commands.entity(e).try_insert(ExchangeClient::default());
    }
}

pub struct ExchangePlugin;

impl Plugin for ExchangePlugin {
    fn build(&self, app: &mut App) {
        if enabled() {
            info!("exchange: on (tax {}‰, Market Day {}‰, {} open orders per account)", TAX_PERMILLE.get(), MARKET_DAY_TAX_PERMILLE.get(), MAX_OPEN_ORDERS.get());
        } else {
            info!("exchange: off (OPENHL_EXCHANGE=0)");
        }
        app.init_resource::<Market>().init_resource::<Ids>().init_resource::<Reload>().add_systems(Update, (load_book, ensure_client, handle_requests, sweep).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(id: i64, account: i64, side: Side, price: Money, qty: u32) -> Order {
        Order { id, account, character: account * 10, name: format!("p{account}"), side, item: "Maxima".into(), price, qty, open: qty, fee: 1, placed_at: 0, expires_at: 1000 }
    }

    fn ids() -> impl FnMut() -> i64 {
        let mut n = 1000;
        move || {
            n += 1;
            n
        }
    }

    /// rc150: the Post Office takes Exchange owl orders as the Owlery does (`OPENHL_POST_OFFICE_ORDERS`).
    #[test]
    fn the_post_office_takes_owl_orders() {
        let offices = crate::owlpost::PostOffices(vec![("HOG_Owlery".into(), Vec3::new(0.0, 0.0, 0.0)), ("HM_PostOffice".into(), Vec3::new(500.0, 0.0, 0.0)), ("HM_PostOffice_Vendor".into(), Vec3::new(0.0, 0.0, 800.0))]);
        let at = |x: f32, z: f32, post: bool| where_at_feet(Some(Vec3::new(-300.0, 0.0, 0.0)), Some(&offices), Some(Vec3::new(x, 0.0, z)), post);
        assert_eq!(at(1.0, 0.0, true), (false, true), "the Owlery");
        assert_eq!(at(501.0, 0.0, true), (false, true), "the Post Office");
        assert_eq!(at(0.0, 805.0, true), (false, true), "the Post Office's counter");
        assert_eq!(at(-302.0, 0.0, true), (true, false), "Gringotts' counter");
        assert_eq!(at(250.0, 0.0, true), (false, false), "nowhere");
        // Off: the Owlery only (rc149).
        assert_eq!(at(501.0, 0.0, false), (false, false));
        assert_eq!(at(0.0, 805.0, false), (false, false));
        assert_eq!(at(1.0, 0.0, false), (false, true));
        assert!(sends_orders("HOG_Owlery", false) && !sends_orders("HM_PostOffice", false) && sends_orders("HM_PostOffice", true));
        assert!(place_refusal(true).ends_with("the Owlery or the Post Office") && place_refusal(false).ends_with("from the Owlery"));
        // The owl's fee is charged away from the counter, wherever the owl leaves from.
        assert_eq!(OWL_ORDER_FEE.get(), 2);
    }

    #[test]
    fn price_time_priority_partial_fills_and_refunds() {
        let mut m = Market { loaded: true, ..default() };
        let mut mint = ids();
        // Three sells rest: 50 (two of them, the older first) and 45.
        m.place(order(1, 1, Side::Sell, 50, 3), 50, 0, 120, &mut mint);
        m.place(order(2, 2, Side::Sell, 45, 2), 50, 1, 120, &mut mint);
        m.place(order(3, 3, Side::Sell, 50, 4), 50, 2, 120, &mut mint);
        // A buy of 6 at 55: 2 at 45 (best price), then 3 at 50 (oldest), then 1 more at 50.
        let c = m.place(order(4, 4, Side::Buy, 55, 6), 50, 3, 120, &mut mint);
        assert_eq!(c.filled, 6);
        let f: Vec<(i64, u32, Money, Money)> = c.commit.fills.iter().map(|f| (f.sell_order, f.qty, f.price, f.tax)).collect();
        assert_eq!(f, vec![(2, 2, 45, 4), (1, 3, 50, 7), (3, 1, 50, 2)]);
        // The buyer's letter: 6 Maxima and the refund (55-45)*2 + (55-50)*4 = 40 g.
        let mine = c.commit.letters.iter().find(|l| l.recipient_id == 40).unwrap();
        assert_eq!((mine.items.clone(), mine.gold), (vec![("Maxima".to_string(), 6)], 40));
        // Sellers get the value less the tax.
        let s2 = c.commit.letters.iter().find(|l| l.recipient_id == 20).unwrap();
        assert_eq!(s2.gold, 90 - 4);
        assert_eq!(m.orders.len(), 1, "order 3 rests with 3 units");
        assert_eq!(m.orders[&3].open, 3);
        assert!(c.commit.updates.contains(&OrderUpdate { id: 3, open_qty: 3, state: "open" }));
        assert_eq!(c.commit.new_order.as_ref().map(|o| o.open_qty), Some(0), "the buy filled at once");
        // Tax rows pair with a transfer on the seller.
        let tax_sum: i64 = c.commit.ledger.iter().filter(|r| r.2.kind == "exchange_tax").map(|r| r.2.gold_delta).sum();
        assert_eq!(tax_sum, -13);
        assert_eq!(c.commit.ledger.iter().map(|r| r.2.gold_delta).sum::<i64>(), 0);
    }

    #[test]
    fn never_fills_against_its_own_account() {
        let mut m = Market { loaded: true, ..default() };
        let mut mint = ids();
        m.place(order(1, 7, Side::Sell, 40, 5), 50, 0, 120, &mut mint);
        let c = m.place(order(2, 7, Side::Buy, 60, 5), 50, 1, 120, &mut mint);
        assert_eq!(c.filled, 0, "the same account's sell is stepped over");
        assert!(c.commit.fills.is_empty());
        m.place(order(3, 8, Side::Sell, 55, 2), 50, 2, 120, &mut mint);
        // Account 7's buy at 60 rests; account 8's sell at 55 fills it at 60 (the resting price).
        assert!(!m.orders.contains_key(&3));
        let (asks, bids) = m.book("Maxima");
        assert_eq!(asks, vec![Level { price: 40, qty: 5 }]);
        assert_eq!(bids, vec![Level { price: 60, qty: 3 }]);
    }

    #[test]
    fn band_count_and_share_limits() {
        let mut m = Market { loaded: true, ..default() };
        // Maxima: reference 60 -> band 15..240.
        assert_eq!(band(60), (15, 240));
        assert_eq!(m.check(1, Side::Sell, "Maxima", 1, 14, 60), Err(Refusal::Band));
        // rc81: the refusal names the band (a first seller on an empty book learns it nowhere else).
        assert_eq!(band_refusal("Maxima", 60), "the goblins won't take that price: they take Maxima at 15-240 g");
        assert_eq!(m.check(1, Side::Buy, "Maxima", 1, 241, 60), Err(Refusal::Band));
        assert_eq!(m.check(1, Side::Buy, "Maxima", 0, 60, 60), Err(Refusal::Qty));
        assert_eq!(m.check(1, Side::Sell, "Maxima", 20, 60, 60), Ok(()));
        assert_eq!(m.check(1, Side::Sell, "Maxima", 21, 60, 60), Err(Refusal::Share), "alone, more than the free units");
        let mut mint = ids();
        for i in 0..MAX_OPEN_ORDERS.get() as i64 {
            m.place(order(100 + i, 1, Side::Buy, 20, 1), 50, 0, 120, &mut mint);
        }
        assert_eq!(m.check(1, Side::Buy, "Maxima", 1, 20, 60), Err(Refusal::TooMany));
        // The median takes over after enough trades.
        let mut h = Market { loaded: true, ..default() };
        for i in 0..MEDIAN_MIN_TRADES.get() as i64 {
            h.record("Maxima", 100 + i, 100, 1);
        }
        assert_eq!(h.reference("Maxima", 60, 200), 100);
        assert_eq!(h.reference("Maxima", 60, 200 + WEEK), 60, "a week later the trades are gone");
    }

    /// rc129 (`exchange.reference_hold`): off, the median is the reference as before; on, a few accounts washing
    /// one item can float its reference after `min_trades` but never push the band off the shop price.
    #[test]
    fn the_reference_hold_keeps_the_shop_price_in_the_band() {
        let wash = |price: Money, n: i64, rule: Option<RefRule>| {
            let mut m = Market { loaded: true, rule, ..default() };
            for i in 0..n {
                m.record("Dittany_Byproduct", 100 + i, price, 1);
            }
            m
        };
        let off = RefRule { min_trades: 20, hold: 0.0 };
        assert_eq!(RefRule::from_props().hold, REFERENCE_HOLD.get());
        assert_eq!(wash(80, 19, Some(off)).reference("Dittany_Byproduct", 20, 200), 20, "too few trades");
        assert_eq!(wash(80, 20, Some(off)).reference("Dittany_Byproduct", 20, 200), 80, "unbounded: the wash moves it");
        assert_eq!(band(80), (20, 320), "and the shop price sits on the band's floor");
        let on = RefRule { min_trades: 5, hold: 2.0 };
        assert_eq!(wash(80, 4, Some(on)).reference("Dittany_Byproduct", 20, 200), 20);
        assert_eq!(wash(80, 5, Some(on)).reference("Dittany_Byproduct", 20, 200), 40, "held at 2 x the shop price");
        assert_eq!(wash(1, 5, Some(on)).reference("Dittany_Byproduct", 20, 200), 10, "held at half of it");
        assert_eq!(wash(12, 5, Some(on)).reference("Dittany_Byproduct", 20, 200), 12, "a real market inside the hold floats");
        for r in [10, 40] {
            let (lo, hi) = band(r);
            assert!(lo <= 10 && hi >= 40, "half to twice the shop price always lists: {r} -> {lo}-{hi}");
        }
        assert!(wash(12, 5, Some(on)).floats("Dittany_Byproduct", 200) && !wash(12, 5, Some(off)).floats("Dittany_Byproduct", 200));
        assert_eq!(RefRule { min_trades: 5, hold: 2.0 }.held(3, 1), 2, "a 1 g item: 1-2 g");
    }

    #[test]
    fn cancel_and_expiry_return_escrow_by_owl() {
        let mut m = Market { loaded: true, ..default() };
        let mut mint = ids();
        m.place(order(1, 1, Side::Buy, 30, 4), 50, 0, 120, &mut mint);
        m.place(order(2, 2, Side::Sell, 70, 3), 50, 0, 120, &mut mint);
        assert_eq!(m.cancel(1, 2, 5, 125, &mut mint), Err("no such order of yours"));
        let c = m.cancel(1, 1, 5, 125, &mut mint).unwrap();
        assert_eq!((c.letters[0].gold, c.letters[0].recipient_id, c.letters[0].kind.as_str()), (120, 10, "exchange"));
        let e = m.expire(1000, 1120, &mut mint).unwrap();
        assert_eq!(e.letters[0].items, vec![("Maxima".to_string(), 3)]);
        assert_eq!(e.updates[0].state, "expired");
        assert!(m.orders.is_empty());
    }

    /// rc123: 25 listed while carrying 5 (3 already on the book) is a carry refusal, though the share check fails too.
    #[test]
    fn listing_more_than_carried_says_so() {
        let mut m = Market { loaded: true, ..default() };
        let mut mint = ids();
        m.place(order(1, 1, Side::Sell, 30, 3), 50, 0, 120, &mut mint);
        assert_eq!(m.check(1, Side::Sell, "Maxima", 25, 30, 30), Err(Refusal::Share));
        let inv = Inventory { money: 100, items: crate::trade::stacks(&[("Maxima", 5)]), ..default() };
        assert_eq!(carry_refusal(&inv, Side::Sell, "Maxima", 25), Some("you don't carry that many"));
        assert_eq!(carry_refusal(&inv, Side::Sell, "Maxima", 5), None);
        assert_eq!(carry_refusal(&inv, Side::Buy, "Maxima", 25), None);
    }

    #[test]
    fn escrow_leaves_the_bag_with_its_fees() {
        let mut inv = Inventory { money: 100, items: crate::trade::stacks(&[("Maxima", 3)]), ..default() };
        assert_eq!(take_escrow(&mut inv, Side::Buy, "Maxima", 2, 50, 0), Err("not enough galleons"));
        assert_eq!(take_escrow(&mut inv, Side::Sell, "Maxima", 4, 50, 0), Err("you don't carry that many"));
        assert_eq!(take_escrow(&mut inv, Side::Sell, "Maxima", 3, 50, 2), Ok(2));
        assert_eq!((inv.money, inv.qty("Maxima")), (96, 0));
        assert_eq!(take_escrow(&mut inv, Side::Buy, "Maxima", 1, 90, 0), Ok(1));
        assert_eq!(inv.money, 5);
        let l = inv.ledger.peek();
        assert!(l.contains(&("exchange".into(), -90)) && l.contains(&("exchange_fee".into(), -3)) && l.contains(&("postage".into(), -2)));
    }

    #[test]
    fn market_day_and_taxes() {
        // 2026-10-31 is a Saturday.
        let sat = 1_793_448_000;
        assert!(market_day(sat) && !market_day(sat + 86_400));
        assert_eq!(tax_permille(sat, None), MARKET_DAY_TAX_PERMILLE.get());
        assert_eq!(tax_permille(sat + 86_400, None), TAX_PERMILLE.get());
        assert_eq!(tax_permille(sat, Some(70)), 70, "the goblins' unrest outranks Market Day");
    }

    /// rc157: the pricing profile's Exchange: a 1 g least tax (`exchange.tax_min`), no owl fee (`exchange.owl_order_fee`).
    #[test]
    fn the_profile_takes_a_least_tax_and_no_owl_fee() {
        // Off (the defaults): rc154's live 14 g Leech Juice sale under Goblin Unrest paid no tax, its owl order 2 g.
        assert_eq!((TAX_MIN.default_value(), OWL_ORDER_FEE.default_value()), (0, 2));
        assert_eq!(sale_tax(14, 70, TAX_MIN.default_value()), 0);
        assert_eq!(sale_tax(6, 50, 0), 0);
        assert_eq!(sale_tax(100, 50, 0), 5);
        // On.
        let on = |key: &str| crate::economy::profile::values(crate::economy::profile::RECOMMENDED).unwrap().into_iter().find(|(p, _)| p.key() == key).map(|(_, v)| v).unwrap();
        assert_eq!(on("exchange.tax_min"), shared::props::PropValue::Int(1));
        assert_eq!(on("exchange.owl_order_fee"), shared::props::PropValue::Int(0));
        assert_eq!(sale_tax(14, 70, 1), 1, "the least tax");
        assert_eq!(sale_tax(6, 50, 1), 1);
        assert_eq!(sale_tax(100, 50, 1), 5, "the per-mille tax when it is more");
        assert_eq!(sale_tax(1, 50, 1), 0, "a 1 g sale pays none");
        assert_eq!(sale_tax(3, 50, 5), 1, "never more than half the sale");
        // A fill through the real matcher takes the least tax.
        let mut m = Market::default();
        m.load(vec![], vec![]);
        let mut n = 0;
        let mut mint = || {
            n += 1;
            n
        };
        let o = |id: i64, account: i64, side: Side| Order { id, account, character: account * 10, name: format!("a{account}"), side, item: "LeechJuice".into(), price: 14, qty: 1, open: 1, fee: 1, placed_at: 0, expires_at: 1_000_000 };
        m.place(o(1001, 1, Side::Sell), 70, 0, 120, &mut mint);
        let c = m.place(o(1002, 2, Side::Buy), 70, 1, 121, &mut mint);
        assert_eq!(c.commit.fills.len(), 1);
        assert_eq!(c.commit.fills[0].tax, sale_tax(14, 70, TAX_MIN.get()));
    }

    /// The Exchange's systems initialise and run together in a World (B0001).
    #[test]
    fn exchange_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(ExchangePlugin);
        app.update();
        app.update();
        assert!(app.world().resource::<Market>().loaded, "no store: an empty book");
    }
}
