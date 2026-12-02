//! Economy Stage E (docs/design/economy.md §6.3, §7, §9; `crate::economy::exchange`,
//! `crate::economy::stock`, `crate::quests::commissions`): the Gringotts Exchange's escrow, the
//! shops' living stock and the commission board (store migration 14).
//!
//! - `orders`: one row per order (id = idempotency key). `open_qty` units are in escrow while the
//!   order is `open`: a sell order holds the items, a buy order holds `open_qty × price` galleons.
//! - `fills`: one row per match (id = idempotency key), with the goblins' tax.
//! - Every change to the book is **one transaction** ([`ExchangeCommit`]): the placing character's
//!   inventory (escrow taken, listing fee paid) with its audit rows, the new order, the resting
//!   orders it matched (conditional updates: a stale in-memory book rolls the whole thing back),
//!   the fills, the Owl Post letters that deliver goods and galleons (`store::trade` `mail` rows
//!   of kind `exchange`, sender "Gringotts", never expiring) and the tax's audit rows. Cancels and
//!   expiries are the same transaction without an inventory.
//! - `price_history`: per item per UTC day (trades, units, low, high, last), kept for plugins and
//!   `/economy item`.
//! - `vendor_stock`: the shops' living stock (`crate::economy::stock`), saved in batches.
//! - `commissions`, `commission_days`, `commission_accounts`: the day's board, its budget and what
//!   each account delivered; a delivery is one transaction with the deliverer's inventory.

use std::collections::BTreeMap;

use super::db::{Db, DbExt, OptionalExtension};
use crate::params;

use super::{AuditEntry, InvSnapshot, trade::MailRow};

/// One order row.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OrderRow {
    pub id: i64,
    pub account: i64,
    pub character: i64,
    pub name: String,
    /// `buy` or `sell`.
    pub side: String,
    pub item: String,
    pub price: u32,
    pub qty: u32,
    pub open_qty: u32,
    pub fee: u32,
    pub placed_at: i64,
    pub expires_at: i64,
}

/// A resting order's new state inside a commit (`open`, `filled`, `cancelled`, `expired`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderUpdate {
    pub id: i64,
    pub open_qty: u32,
    pub state: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FillRow {
    pub id: i64,
    pub at: i64,
    pub item: String,
    pub buy_order: i64,
    pub sell_order: i64,
    pub qty: u32,
    pub price: u32,
    pub tax: u32,
}

/// Everything one change to the book writes (see the module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExchangeCommit {
    /// The placing character: (account, character, inventory after, its audit rows).
    pub inv: Option<(i64, i64, InvSnapshot, Vec<AuditEntry>)>,
    pub new_order: Option<OrderRow>,
    pub updates: Vec<OrderUpdate>,
    pub fills: Vec<FillRow>,
    pub letters: Vec<MailRow>,
    /// Pure ledger rows (the tax): (account, character, row).
    pub ledger: Vec<(i64, i64, AuditEntry)>,
    /// Shared store phase 3: the change as an intent the database works out itself against the stored book,
    /// under each item's lock (`crate::economy::exchange::derive`). The commit's own `updates`, `fills`,
    /// `letters` and `ledger` are the realm's guess from its cached book and give way to the stored book's
    /// answer. `None`: written as given (tests, `OPENHL_EXCHANGE_DB_MATCH=0`).
    pub intent: Option<Intent>,
}

/// What a commit asks the database to work out (see [`ExchangeCommit::intent`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    /// `new_order` placed (its escrow already in `inv`): matched against the stored book at this tax (‰),
    /// the letters arriving at `deliver_at`.
    Place { tax_pm: u32, deliver_at: i64 },
    /// The `updates`' orders closed (`cancelled` / `expired`): what the stored book still holds of each goes
    /// back by owl; an order already filled or closed elsewhere sends nothing.
    Close { deliver_at: i64 },
}

/// `OPENHL_EXCHANGE_DB_MATCH=0`: the realm's cached book is the authority again (one realm only).
pub fn db_match_enabled() -> bool {
    shared::social::env_on("OPENHL_EXCHANGE_DB_MATCH")
}

/// Writes one change to the book; `Ok(true)` when the stored book agreed with the realm's guess (`false`: the
/// realm's cache was stale and should be reloaded).
pub(super) fn commit(tx: &dyn Db, c: &ExchangeCommit, now: i64) -> anyhow::Result<bool> {
    let (derived, same) = match &c.intent {
        Some(intent) if db_match_enabled() => {
            let d = derive(tx, c, intent, now)?;
            let same = d.fills.iter().map(|f| (f.buy_order, f.sell_order, f.qty, f.price)).eq(c.fills.iter().map(|f| (f.buy_order, f.sell_order, f.qty, f.price)))
                && d.updates == c.updates
                && d.new_order.as_ref().map(|o| o.open_qty) == c.new_order.as_ref().map(|o| o.open_qty);
            (Some(d), same)
        }
        _ => (None, true),
    };
    write(tx, derived.as_ref().unwrap_or(c), now)?;
    super::realm::bump(tx, super::realm::topic::EXCHANGE)?;
    Ok(same)
}

/// The stored book's answer to `c`'s intent: every item it touches locked, its open orders read, and the
/// Exchange's own matcher run on them.
fn derive(tx: &dyn Db, c: &ExchangeCommit, intent: &Intent, now: i64) -> anyhow::Result<ExchangeCommit> {
    let mut items: std::collections::BTreeSet<String> = c.new_order.iter().map(|o| o.item.clone()).collect();
    for u in &c.updates {
        if let Some(item) = tx.query_row("SELECT item_id FROM orders WHERE id = ?1", [u.id], |r| r.get::<_, String>(0)).optional()? {
            items.insert(item);
        }
    }
    // In item order, so two realms locking the same two items can't deadlock.
    let mut book = vec![];
    for item in &items {
        super::db::lock_key(tx, &format!("exchange:{item}"))?;
        let mut st = tx.prepare(&format!("SELECT {ORDER_COLS} FROM orders WHERE state = 'open' AND item_id = ?1 ORDER BY id"))?;
        book.extend(st.query_map([item.clone()], order_row)?.collect::<Result<Vec<_>, _>>()?);
    }
    Ok(crate::economy::exchange::derive(book, c, intent, now))
}

fn write(tx: &dyn Db, c: &ExchangeCommit, now: i64) -> anyhow::Result<()> {
    if let Some(o) = &c.new_order {
        tx.execute(
            "INSERT INTO orders (id, account_id, character_id, name, side, item_id, price, qty, open_qty, fee, placed_at, expires_at, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, CASE WHEN CAST(?9 AS BIGINT) > 0 THEN 'open' ELSE 'filled' END)",
            params![o.id, o.account, o.character, o.name, o.side, o.item, o.price as i64, o.qty as i64, o.open_qty as i64, o.fee as i64, o.placed_at, o.expires_at],
        )?;
    }
    for u in &c.updates {
        // Only an open order with at least as many units still open moves (a stale book rolls back).
        let n = tx.execute(
            "UPDATE orders SET open_qty = ?2, state = ?3, closed_at = CASE WHEN ?3 = 'open' THEN NULL ELSE CAST(?4 AS BIGINT) END WHERE id = ?1 AND state = 'open' AND open_qty >= ?2",
            params![u.id, u.open_qty as i64, u.state, now],
        )?;
        anyhow::ensure!(n == 1, "order {} is not open with {} units", u.id, u.open_qty);
    }
    let mut ins = tx.prepare("INSERT INTO fills (id, at, item_id, buy_order, sell_order, qty, price, tax) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    let mut hist = tx.prepare(
        "INSERT INTO price_history (item_id, day, trades, units, low, high, last) VALUES (?1, ?2, 1, ?3, ?4, ?4, ?4)
         ON CONFLICT (item_id, day) DO UPDATE SET trades = price_history.trades + 1, units = price_history.units + ?3, low = CASE WHEN price_history.low < ?4 THEN price_history.low ELSE ?4 END, high = CASE WHEN price_history.high > ?4 THEN price_history.high ELSE ?4 END, last = ?4",
    )?;
    for f in &c.fills {
        ins.execute(params![f.id, f.at, f.item, f.buy_order, f.sell_order, f.qty as i64, f.price as i64, f.tax as i64])?;
        hist.execute(params![f.item, f.at.div_euclid(86_400), f.qty as i64, f.price as i64])?;
    }
    for m in &c.letters {
        super::trade::insert_mail(tx, m)?;
    }
    let mut au = tx.prepare("INSERT INTO audit_log (at, account_id, character_id, kind, item_id, qty_delta, gold_delta, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    for (account, character, a) in &c.ledger {
        au.execute(params![now, account, character, a.kind, a.item_id, a.qty_delta, a.gold_delta, a.detail])?;
    }
    if let Some((account, character, inv, audit)) = &c.inv {
        super::sqlite::write_inventory(tx, *account, *character, inv, audit, now)?;
    }
    Ok(())
}

const ORDER_COLS: &str = "id, account_id, character_id, name, side, item_id, price, qty, open_qty, fee, placed_at, expires_at";

fn u(v: i64) -> u32 {
    v.clamp(0, u32::MAX as i64) as u32
}

fn order_row(r: &super::db::Row) -> anyhow::Result<OrderRow> {
    Ok(OrderRow {
        id: r.get(0)?,
        account: r.get(1)?,
        character: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
        name: r.get(3)?,
        side: r.get(4)?,
        item: r.get(5)?,
        price: u(r.get(6)?),
        qty: u(r.get(7)?),
        open_qty: u(r.get(8)?),
        fee: u(r.get(9)?),
        placed_at: r.get(10)?,
        expires_at: r.get(11)?,
    })
}

/// Every open order (the book at startup).
pub(super) fn open_orders(conn: &dyn Db) -> anyhow::Result<Vec<OrderRow>> {
    let mut st = conn.prepare(&format!("SELECT {ORDER_COLS} FROM orders WHERE state = 'open' ORDER BY id"))?;
    let rows = st.query_map(params![], order_row)?.collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Fills since `since` (the in-memory price history at startup), oldest first.
pub(super) fn fills_since(conn: &dyn Db, since: i64) -> anyhow::Result<Vec<FillRow>> {
    let mut st = conn.prepare("SELECT id, at, item_id, buy_order, sell_order, qty, price, tax FROM fills WHERE at >= ?1 ORDER BY at, id")?;
    let rows = st
        .query_map([since], |r| Ok(FillRow { id: r.get(0)?, at: r.get(1)?, item: r.get(2)?, buy_order: r.get(3)?, sell_order: r.get(4)?, qty: u(r.get(5)?), price: u(r.get(6)?), tax: u(r.get(7)?) }))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// What the Exchange holds in escrow: galleons of open buy orders and units of open sell orders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Escrow {
    pub orders: u32,
    pub gold: i64,
    pub items: BTreeMap<String, i64>,
    /// Galleons the Exchange has destroyed: listing fees and taxes.
    pub fees: i64,
    pub taxes: i64,
}

pub(super) fn escrow(conn: &dyn Db) -> anyhow::Result<Escrow> {
    let (orders, gold): (i64, i64) = conn.query_row("SELECT COUNT(*), COALESCE(SUM(CASE WHEN side = 'buy' THEN open_qty * price ELSE 0 END), 0) FROM orders WHERE state = 'open'", params![], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut st = conn.prepare("SELECT item_id, SUM(open_qty) FROM orders WHERE state = 'open' AND side = 'sell' GROUP BY item_id")?;
    let items = st.query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?.collect::<Result<_, _>>()?;
    let fees: i64 = conn.query_row("SELECT COALESCE(SUM(fee), 0) FROM orders", params![], |r| r.get(0))?;
    let taxes: i64 = conn.query_row("SELECT COALESCE(SUM(tax), 0) FROM fills", params![], |r| r.get(0))?;
    Ok(Escrow { orders: orders as u32, gold, items, fees, taxes })
}

/// Closed orders and fills older than `before` go (the price history stays). An order filled the moment it
/// was placed is written `filled` with no `closed_at` (`write`), so its placing time stands in for it
/// (rc109: those rows were never pruned).
pub(super) fn prune(tx: &dyn Db, before: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM orders WHERE state != 'open' AND COALESCE(closed_at, placed_at) < ?1", [before])?;
    tx.execute("DELETE FROM fills WHERE at < ?1", [before])?;
    Ok(())
}

/// One day of an item's trading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub day: i64,
    pub trades: u32,
    pub units: u32,
    pub low: u32,
    pub high: u32,
    pub last: u32,
}

pub(super) fn history(conn: &dyn Db, item: &str, since_day: i64) -> anyhow::Result<Vec<HistoryRow>> {
    let mut st = conn.prepare("SELECT day, trades, units, low, high, last FROM price_history WHERE item_id = ?1 AND day >= ?2 ORDER BY day")?;
    let rows = st
        .query_map(params![item, since_day], |r| Ok(HistoryRow { day: r.get(0)?, trades: u(r.get(1)?), units: u(r.get(2)?), low: u(r.get(3)?), high: u(r.get(4)?), last: u(r.get(5)?) }))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Living vendor stock
// ---------------------------------------------------------------------------

/// (vendor, item, stock, updated Unix s).
pub type StockRow = (String, String, u32, i64);

pub(super) fn load_stock(conn: &dyn Db) -> anyhow::Result<Vec<StockRow>> {
    let mut st = conn.prepare("SELECT vendor_id, item_id, stock, updated FROM vendor_stock")?;
    let rows = st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?, u(r.get(2)?), r.get(3)?)))?.collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Shared store phase 3: one living line's trades since the last sync: (vendor, item, units sold to the shop
/// (+) or bought from it (-), the line's target, the most it holds, its refill rate).
pub type StockDelta = (String, String, f32, u32, f32, f32);

/// Shared store phase 3: each line's trades merged into its stored stock, under the line's lock: the stored
/// stock restocked to now (`economy::stock::Line::restock`) plus the delta, kept in 0..=most. Returns the
/// lines another realm wrote since `since` (this realm's cache takes them).
pub(super) fn sync_stock(tx: &dyn Db, changes: &[StockDelta], since: i64, now: i64) -> anyhow::Result<Vec<StockRow>> {
    for (vendor, item, delta, target, most, rate) in changes {
        super::db::lock_key(tx, &format!("stock:{vendor}:{item}"))?;
        let row: Option<(i64, i64)> = tx.query_row("SELECT stock, updated FROM vendor_stock WHERE vendor_id = ?1 AND item_id = ?2", params![vendor, item], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let mut line = crate::economy::stock::Line { base: 1, target: *target, stock: *target as f32, mul: 1.0, rate: *rate };
        if let Some((stock, at)) = row {
            line.stock = stock as f32;
            line.restock((now - at).max(0) as f32 / 3600.0);
        }
        let stock = (line.stock + delta).clamp(0.0, most.max(0.0)).round() as i64;
        tx.execute(
            "INSERT INTO vendor_stock (vendor_id, item_id, stock, updated, realm) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (vendor_id, item_id) DO UPDATE SET stock = ?3, updated = ?4, realm = ?5",
            params![vendor, item, stock, now, tx.realm()],
        )?;
    }
    let mut st = tx.prepare("SELECT vendor_id, item_id, stock, updated FROM vendor_stock WHERE realm <> ?1 AND updated >= ?2")?;
    let rows = st.query_map(params![tx.realm(), since], |r| Ok((r.get(0)?, r.get(1)?, u(r.get(2)?), r.get(3)?)))?.collect::<Result<_, _>>()?;
    Ok(rows)
}

pub(super) fn save_stock(tx: &dyn Db, rows: &[StockRow]) -> anyhow::Result<()> {
    let mut st = tx.prepare("INSERT INTO vendor_stock (vendor_id, item_id, stock, updated) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (vendor_id, item_id) DO UPDATE SET stock = ?3, updated = ?4")?;
    for (v, i, s, at) in rows {
        st.execute(params![v, i, *s as i64, at])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Commissions
// ---------------------------------------------------------------------------

/// One commission on the board.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CommissionRow {
    /// `commission:<n>@d<day>` (the quest instance's definition id).
    pub id: String,
    pub day: i64,
    pub vendor: String,
    pub item: String,
    pub qty: u32,
    pub delivered: u32,
    pub unit_pay: u32,
    /// House points per 5 units.
    pub house_points: u32,
    /// The market event that posted it (empty: the daily board).
    pub event: String,
}

/// A day's book: its galleon budget, what was paid, and the active player-seconds counted that day
/// (tomorrow's budget is sized from them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CommissionDay {
    pub day: i64,
    pub budget: u32,
    pub paid: u32,
    pub active_s: i64,
}

/// One delivery (one transaction).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub commission: String,
    pub day: i64,
    pub account: i64,
    pub character: i64,
    pub units: u32,
    pub gold: u32,
    pub inv: InvSnapshot,
    pub audit: Vec<AuditEntry>,
}

/// A day's board, the day books from yesterday on, and (commission, account, units delivered).
pub type Board = (Vec<CommissionRow>, Vec<CommissionDay>, Vec<(String, i64, u32)>);

pub(super) fn load_board(conn: &dyn Db, day: i64) -> anyhow::Result<Board> {
    let mut st = conn.prepare("SELECT id, day, vendor_id, item_id, qty, delivered, unit_pay, house_points, event FROM commissions WHERE day = ?1 ORDER BY id")?;
    let board = st
        .query_map([day], |r| {
            Ok(CommissionRow { id: r.get(0)?, day: r.get(1)?, vendor: r.get(2)?, item: r.get(3)?, qty: u(r.get(4)?), delivered: u(r.get(5)?), unit_pay: u(r.get(6)?), house_points: u(r.get(7)?), event: r.get(8)? })
        })?
        .collect::<Result<_, _>>()?;
    let mut st = conn.prepare("SELECT day, budget, paid, active_s FROM commission_days WHERE day >= ?1 ORDER BY day")?;
    let days = st.query_map([day - 1], |r| Ok(CommissionDay { day: r.get(0)?, budget: u(r.get(1)?), paid: u(r.get(2)?), active_s: r.get(3)? }))?.collect::<Result<_, _>>()?;
    let mut st = conn.prepare("SELECT a.commission_id, a.account_id, a.delivered FROM commission_accounts a JOIN commissions c ON c.id = a.commission_id WHERE c.day = ?1")?;
    let accounts = st.query_map([day], |r| Ok((r.get(0)?, r.get(1)?, u(r.get(2)?))))?.collect::<Result<_, _>>()?;
    Ok((board, days, accounts))
}

/// Posts a day's board and budget (new rows only: a restart keeps what was delivered). Shared store phase 3:
/// under the day's lock, a happening's order is posted only while the stored board's happening reserve has
/// room for it (`quests::commissions::happening_room_for`), so realms posting at once never overspend it.
pub(super) fn post_board(tx: &dyn Db, day: &CommissionDay, rows: &[CommissionRow]) -> anyhow::Result<()> {
    super::db::lock_key(tx, &format!("board:{}", day.day))?;
    tx.execute(
        "INSERT INTO commission_days (day, budget, paid, active_s) VALUES (?1, ?2, 0, ?3) ON CONFLICT (day) DO UPDATE SET budget = CASE WHEN commission_days.budget > ?2 THEN commission_days.budget ELSE ?2 END",
        params![day.day, day.budget as i64, day.active_s],
    )?;
    let budget: i64 = tx.query_row("SELECT budget FROM commission_days WHERE day = ?1", [day.day], |r| r.get(0))?;
    let mut stored = if rows.iter().any(|c| c.event.starts_with("happening:")) { load_board(tx, day.day)?.0 } else { vec![] };
    let mut st = tx.prepare("INSERT INTO commissions (id, day, vendor_id, item_id, qty, delivered, unit_pay, house_points, event) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8) ON CONFLICT DO NOTHING")?;
    for c in rows {
        if c.event.starts_with("happening:") && !stored.iter().any(|x| x.id == c.id) {
            let room = crate::quests::commissions::happening_room_for(&stored, budget.clamp(0, u32::MAX as i64) as u32, crate::quests::commissions::crowd_share());
            if c.qty as u64 * c.unit_pay as u64 > room as u64 {
                bevy::log::info!("store: happening order {} not posted: the stored board's reserve has {room} g left", c.id);
                continue;
            }
            stored.push(c.clone());
        }
        st.execute(params![c.id, c.day, c.vendor, c.item, c.qty as i64, c.unit_pay as i64, c.house_points as i64, c.event])?;
    }
    super::realm::bump(tx, super::realm::topic::BOARD)?;
    tx.execute("DELETE FROM commission_accounts WHERE commission_id IN (SELECT id FROM commissions WHERE day < ?1)", [day.day - 7])?;
    tx.execute("DELETE FROM commissions WHERE day < ?1", [day.day - 7])?;
    tx.execute("DELETE FROM commission_days WHERE day < ?1", [day.day - 30])?;
    Ok(())
}

/// Adds active player-seconds to a day's book.
pub(super) fn add_active(conn: &dyn Db, day: i64, secs: i64) -> anyhow::Result<()> {
    conn.execute("INSERT INTO commission_days (day, budget, paid, active_s) VALUES (?1, 0, 0, ?2) ON CONFLICT (day) DO UPDATE SET active_s = commission_days.active_s + ?2", params![day, secs])?;
    Ok(())
}

/// A delivery: the units and galleons only move if the order still has room and the day's budget
/// still covers the gold (`Ok(false)`: nothing written).
pub(super) fn deliver(tx: &dyn Db, d: &Delivery, now: i64) -> anyhow::Result<bool> {
    if !reserve(tx, d, false)? {
        return Ok(false);
    }
    super::sqlite::write_inventory(tx, d.account, d.character, &d.inv, &d.audit, now)?;
    Ok(true)
}

/// Shared store phase 3: a delivery's units and galleons taken on the stored board, each an atomic conditional
/// update (the order's room, the day's budget), before the realm pays the deliverer (`Ok(false)`: no room; the
/// caller rolls back). `undo`: a reservation given back (the deliverer left or no longer carries the units).
pub(super) fn reserve(tx: &dyn Db, d: &Delivery, undo: bool) -> anyhow::Result<bool> {
    if undo {
        tx.execute("UPDATE commissions SET delivered = CASE WHEN delivered < ?2 THEN 0 ELSE delivered - ?2 END WHERE id = ?1", params![d.commission, d.units as i64])?;
        tx.execute("UPDATE commission_days SET paid = CASE WHEN paid < ?2 THEN 0 ELSE paid - ?2 END WHERE day = ?1", params![d.day, d.gold as i64])?;
        tx.execute(
            "UPDATE commission_accounts SET delivered = CASE WHEN delivered < ?3 THEN 0 ELSE delivered - ?3 END WHERE commission_id = ?1 AND account_id = ?2",
            params![d.commission, d.account, d.units as i64],
        )?;
        super::realm::bump(tx, super::realm::topic::BOARD)?;
        return Ok(true);
    }
    let n = tx.execute("UPDATE commissions SET delivered = delivered + ?2 WHERE id = ?1 AND delivered + ?2 <= qty", params![d.commission, d.units as i64])?;
    if n != 1 {
        return Ok(false);
    }
    let n = tx.execute("UPDATE commission_days SET paid = paid + ?2 WHERE day = ?1 AND paid + ?2 <= budget", params![d.day, d.gold as i64])?;
    if n != 1 {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO commission_accounts (commission_id, account_id, delivered) VALUES (?1, ?2, ?3) ON CONFLICT (commission_id, account_id) DO UPDATE SET delivered = commission_accounts.delivered + ?3",
        params![d.commission, d.account, d.units as i64],
    )?;
    super::realm::bump(tx, super::realm::topic::BOARD)?;
    Ok(true)
}

/// Store migration 14.
pub(super) const MIGRATION: &str = r#"
    CREATE TABLE orders (
        id INTEGER PRIMARY KEY,
        account_id INTEGER NOT NULL,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        side TEXT NOT NULL CHECK (side IN ('buy', 'sell')),
        item_id TEXT NOT NULL,
        price INTEGER NOT NULL CHECK (price > 0),
        qty INTEGER NOT NULL CHECK (qty > 0),
        open_qty INTEGER NOT NULL CHECK (open_qty >= 0),
        fee INTEGER NOT NULL DEFAULT 0,
        placed_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        state TEXT NOT NULL DEFAULT 'open',
        closed_at INTEGER
    );
    CREATE INDEX orders_open ON orders(state, item_id, price);
    CREATE INDEX orders_account ON orders(account_id, state);
    CREATE TABLE fills (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        item_id TEXT NOT NULL,
        buy_order INTEGER NOT NULL,
        sell_order INTEGER NOT NULL,
        qty INTEGER NOT NULL CHECK (qty > 0),
        price INTEGER NOT NULL,
        tax INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX fills_item ON fills(item_id, at);
    CREATE TABLE price_history (
        item_id TEXT NOT NULL,
        day INTEGER NOT NULL,
        trades INTEGER NOT NULL,
        units INTEGER NOT NULL,
        low INTEGER NOT NULL,
        high INTEGER NOT NULL,
        last INTEGER NOT NULL,
        PRIMARY KEY (item_id, day)
    );
    CREATE TABLE vendor_stock (
        vendor_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        stock INTEGER NOT NULL,
        updated INTEGER NOT NULL,
        PRIMARY KEY (vendor_id, item_id)
    );
    CREATE TABLE commissions (
        id TEXT PRIMARY KEY,
        day INTEGER NOT NULL,
        vendor_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        qty INTEGER NOT NULL,
        delivered INTEGER NOT NULL DEFAULT 0 CHECK (delivered <= qty),
        unit_pay INTEGER NOT NULL,
        house_points INTEGER NOT NULL DEFAULT 0,
        event TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX commissions_day ON commissions(day);
    CREATE TABLE commission_days (
        day INTEGER PRIMARY KEY,
        budget INTEGER NOT NULL,
        paid INTEGER NOT NULL DEFAULT 0,
        active_s INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE commission_accounts (
        commission_id TEXT NOT NULL,
        account_id INTEGER NOT NULL,
        delivered INTEGER NOT NULL,
        PRIMARY KEY (commission_id, account_id)
    );
"#;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        economy::exchange::{Market, Order, take_escrow},
        inventory::Inventory,
        store::{Repo, sqlite::SqliteRepo, trade::MailOp},
    };
    use shared::{appearance::Appearance, exchange::Side, inventory::ItemStack};

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    const ITEMS: [&str; 2] = ["Maxima", "LeechJuice"];
    const START_GOLD: u32 = 5000;
    const START_QTY: u32 = 60;
    const N: usize = 3;

    fn characters(r: &mut SqliteRepo) -> [(i64, i64); N] {
        let mut out = [(0, 0); N];
        for (i, slot) in out.iter_mut().enumerate() {
            let a = r.create_account(&format!("acct{i}"), "h", 1).unwrap().unwrap();
            let c = r.save_character(a.id, &format!("Trader{i}"), &Appearance::default(), 1).unwrap().unwrap();
            let inv = InvSnapshot { money: START_GOLD, items: ITEMS.iter().map(|i| ((*i).to_owned(), START_QTY)).collect(), ..Default::default() };
            r.save_inventory(a.id, c, &inv, &[], 1).unwrap();
            *slot = (a.id, c);
        }
        out
    }

    fn inv_of(r: &mut SqliteRepo, c: i64) -> Inventory {
        let s = r.load_character(c).unwrap().unwrap().inventory.unwrap_or_default();
        Inventory { money: s.money, items: s.items.iter().map(|(id, q)| ItemStack { id: id.clone(), qty: *q }).collect(), ..Default::default() }
    }

    /// One random order through the server's own escrow, matcher and audit diff, committed as
    /// `economy::exchange::handle_requests` does.
    fn one_order(r: &mut SqliteRepo, m: &mut Market, rng: &mut Rng, chars: [(i64, i64); N], next: &mut i64) {
        let (account, character) = chars[rng.below(N as u64) as usize];
        let mut inv = inv_of(r, character);
        let before = crate::persist::inv_snapshot(&inv);
        let item = ITEMS[rng.below(2) as usize];
        let side = if rng.below(2) == 0 { Side::Buy } else { Side::Sell };
        let price = 40 + rng.below(40) as u32;
        let qty = 1 + rng.below(6) as u32;
        if take_escrow(&mut inv, side, item, qty, price, 0).is_err() {
            return;
        }
        let fee = shared::exchange::listing_fee(qty, price);
        *next += 1;
        let id = *next;
        let order = Order { id, account, character, name: "t".into(), side, item: item.into(), price, qty, open: qty, fee, placed_at: 0, expires_at: i64::MAX };
        let mut mint = || {
            *next += 1;
            *next
        };
        let now = crate::store::now();
        let mut c = m.place(order, 50, now, now - 1, &mut mint);
        let after = crate::persist::inv_snapshot(&inv);
        let audit = crate::persist::audit_diff_ledger(&before, &after, Some("exchange"), &inv.ledger.take());
        c.commit.inv = Some((account, character, after, audit));
        r.commit_exchange(&c.commit, now).unwrap();
    }

    /// A random own order cancelled (its escrow back by owl).
    fn one_cancel(r: &mut SqliteRepo, m: &mut Market, rng: &mut Rng, chars: [(i64, i64); N], next: &mut i64) {
        let (account, _) = chars[rng.below(N as u64) as usize];
        let Some(id) = m.mine(account).first().map(|o| o.id) else { return };
        let mut mint = || {
            *next += 1;
            *next
        };
        let now = crate::store::now();
        let c = m.cancel(id, account, now, now - 1, &mut mint).unwrap();
        r.commit_exchange(&c, now).unwrap();
    }

    /// Everything the owls brought is collected (as `owlpost` does).
    fn collect_all(r: &mut SqliteRepo, who: (i64, i64)) {
        let now = crate::store::now();
        for mrow in r.load_inbox(who.1, now).unwrap() {
            let mut inv = inv_of(r, who.1);
            let before = crate::persist::inv_snapshot(&inv);
            crate::owlpost::open_parcel(&mut inv, &mrow).unwrap();
            let after = crate::persist::inv_snapshot(&inv);
            let audit = crate::persist::audit_diff_ledger(&before, &after, Some("mail"), &inv.ledger.take());
            r.commit_mail(who.0, who.1, Some((&after, &audit)), &MailOp::Collect { id: mrow.id, recipient: who.1, reply: None }, now).unwrap();
        }
    }

    fn max_id(r: &SqliteRepo) -> i64 {
        ["orders", "fills", "mail"].iter().map(|t| r.db.query_row(&format!("SELECT COALESCE(MAX(id), 0) FROM {t}"), params![], |x| x.get::<_, i64>(0)).unwrap()).max().unwrap()
    }

    #[test]
    #[ignore = "run by exchange_crash_harness in a child process"]
    fn exchange_crash_child() {
        let Ok(path) = std::env::var("OPENHL_EXCHANGE_CRASH_DB") else { return };
        let mut r = SqliteRepo::open(std::path::Path::new(&path)).unwrap();
        let ids: Vec<(i64, i64)> = r.db.prepare("SELECT account_id, id FROM characters ORDER BY id").unwrap().query_map(params![], |x| Ok((x.get(0)?, x.get(1)?))).unwrap().flatten().collect();
        let chars = [ids[0], ids[1], ids[2]];
        // A restarted server: the book comes back from the store.
        let mut m = Market::default();
        m.load(r.load_open_orders().unwrap(), r.load_fills_since(0).unwrap());
        let mut next = max_id(&r);
        let mut rng = Rng((crate::store::now() as u64) ^ ((std::process::id() as u64) << 20) | 1);
        loop {
            one_order(&mut r, &mut m, &mut rng, chars, &mut next);
            if rng.below(5) == 0 {
                one_cancel(&mut r, &mut m, &mut rng, chars, &mut next);
            }
            if rng.below(4) == 0 {
                collect_all(&mut r, chars[rng.below(N as u64) as usize]);
            }
        }
    }

    /// Totals that never change: gold (characters + order escrow + mail escrow + fees + taxes) and
    /// items (characters + order escrow + mail escrow); returns (orders, fills) so far.
    fn check(r: &mut SqliteRepo, chars: [(i64, i64); N]) -> (u32, u32) {
        let mut gold = 0i64;
        let mut items: BTreeMap<String, i64> = BTreeMap::new();
        for (_, c) in chars {
            let inv = r.load_character(c).unwrap().unwrap().inventory.unwrap();
            gold += inv.money as i64;
            for (id, q) in inv.totals() {
                *items.entry(id).or_default() += q;
            }
        }
        let e = r.exchange_escrow().unwrap();
        let mail = r.mail_escrow().unwrap();
        gold += e.gold + mail.gold + e.fees + e.taxes;
        for (id, q) in e.items.iter().chain(mail.items.iter()) {
            *items.entry(id.clone()).or_default() += q;
        }
        assert_eq!(gold, N as i64 * START_GOLD as i64, "gold conserved (orders {} g, mail {} g, fees {} g, taxes {} g)", e.gold, mail.gold, e.fees, e.taxes);
        for it in ITEMS {
            assert_eq!(items.get(it).copied().unwrap_or(0), N as i64 * START_QTY as i64, "{it} conserved");
        }
        // Self-fills never happen: no fill's two orders share an account.
        let selfs: i64 = r
            .db
            .query_row("SELECT COUNT(*) FROM fills f JOIN orders b ON b.id = f.buy_order JOIN orders s ON s.id = f.sell_order WHERE b.account_id = s.account_id", params![], |x| x.get(0))
            .unwrap();
        assert_eq!(selfs, 0, "a fill against its own account");
        // The tax rows net to zero with their transfers, and equal the fills' taxes.
        let (net, taxed): (i64, i64) = r.db.query_row("SELECT COALESCE(SUM(gold_delta), 0), COALESCE(SUM(CASE WHEN kind = 'exchange_tax' THEN -gold_delta ELSE 0 END), 0) FROM audit_log WHERE detail LIKE 'fill %'", params![], |x| Ok((x.get(0)?, x.get(1)?))).unwrap();
        assert_eq!((net, taxed), (0, e.taxes), "tax rows pair up");
        let orders: i64 = r.db.query_row("SELECT COUNT(*) FROM orders", params![], |x| x.get(0)).unwrap();
        let fills: i64 = r.db.query_row("SELECT COUNT(*) FROM fills", params![], |x| x.get(0)).unwrap();
        (orders as u32, fills as u32)
    }

    /// Economy Stage E proof (§9, like Stage D's): three accounts place, match, cancel and collect
    /// orders in a child process killed at random points (mid-transaction included); after every
    /// kill the store is reopened (as a restarted server would) and checked: gold and items across
    /// the characters, the order escrow and the Owl Post escrow are constant (fees and taxes are the
    /// only galleons that leave), no fill matched one account against itself, tax rows pair up.
    #[test]
    fn exchange_crash_harness() {
        let dir = crate::store::tests::scratch("exchange-crash");
        let path = dir.join("store.db");
        let chars = {
            let mut r = SqliteRepo::open(&path).unwrap();
            characters(&mut r)
        };
        let exe = std::env::current_exe().unwrap();
        let mut rng = Rng(crate::store::now() as u64 | 1);
        let (mut kills, mut busy, mut orders, mut fills) = (0, 0, 0, 0);
        let t0 = std::time::Instant::now();
        while (orders < 200 || fills < 50 || busy < 25) && kills < 600 && t0.elapsed().as_secs() < 600 {
            let mut child = std::process::Command::new(&exe)
                .args(["--exact", "store::exchange::tests::exchange_crash_child", "--ignored", "--nocapture", "--test-threads", "1"])
                .env("OPENHL_EXCHANGE_CRASH_DB", &path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15 + rng.below(70)));
            let _ = child.kill();
            let _ = child.wait();
            kills += 1;
            let mut r = SqliteRepo::open(&path).unwrap();
            let before = orders;
            (orders, fills) = check(&mut r, chars);
            if orders > before {
                busy += 1;
            }
        }
        println!("exchange crash harness: {kills} kills ({busy} mid-run), {orders} orders and {fills} fills committed; totals constant, no self-fills, tax rows pair up ({:.1} s)", t0.elapsed().as_secs_f32());
        assert!(orders >= 200 && fills >= 50 && busy >= 25, "only {orders} orders / {fills} fills / {busy} mid-run kills in {kills} runs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn orders_commit_once_and_stale_books_roll_back() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("orders_commit_once_and_stale_books_roll_back: {be}");
            orders_commit_once_and_stale_books_roll_back_on(r);
        }
    }

    fn orders_commit_once_and_stale_books_roll_back_on(mut r: crate::store::tests::TestRepo) {
        let chars = characters(&mut r);
        let mut m = Market::default();
        m.load(vec![], vec![]);
        let mut rng = Rng(9);
        let mut next = 0;
        for _ in 0..60 {
            one_order(&mut r, &mut m, &mut rng, chars, &mut next);
        }
        check(&mut r, chars);
        // The same order id again: refused, nothing written.
        let o = r.load_open_orders().unwrap().into_iter().next().expect("an open order");
        let again = ExchangeCommit { new_order: Some(o.clone()), ..Default::default() };
        assert!(r.commit_exchange(&again, 5).is_err());
        // An update for more units than are open rolls the whole commit back.
        let stale = ExchangeCommit { updates: vec![OrderUpdate { id: o.id, open_qty: o.open_qty + 1, state: "open" }], ..Default::default() };
        assert!(r.commit_exchange(&stale, 5).is_err());
        check(&mut r, chars);
        // The book after a "restart" equals the live one.
        let mut back = Market::default();
        back.load(r.load_open_orders().unwrap(), r.load_fills_since(0).unwrap());
        assert_eq!(back.orders, m.orders);
        for (a, c) in chars {
            collect_all(&mut r, (a, c));
        }
        check(&mut r, chars);
    }

    #[test]
    fn commission_deliveries_stay_in_budget() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("commission_deliveries_stay_in_budget: {be}");
            commission_deliveries_stay_in_budget_on(r);
        }
    }

    fn commission_deliveries_stay_in_budget_on(mut r: crate::store::tests::TestRepo) {
        let chars = characters(&mut r);
        let day = CommissionDay { day: 7, budget: 200, paid: 0, active_s: 3600 };
        let row = CommissionRow { id: "commission_0@d7".into(), day: 7, vendor: "PercivalPippin".into(), item: "Maxima".into(), qty: 5, unit_pay: 72, house_points: 1, ..Default::default() };
        r.post_commissions(&day, std::slice::from_ref(&row)).unwrap();
        r.post_commissions(&day, std::slice::from_ref(&row)).unwrap();
        let d = |units, gold| Delivery { commission: row.id.clone(), day: 7, account: chars[0].0, character: chars[0].1, units, gold, inv: InvSnapshot { money: 1, ..Default::default() }, audit: vec![] };
        assert!(r.deliver_commission(&d(2, 144), 10).unwrap());
        assert!(!r.deliver_commission(&d(1, 72), 10).unwrap(), "past the budget: nothing moves");
        assert!(!r.deliver_commission(&d(4, 0), 10).unwrap(), "past the order: nothing moves");
        let (board, days, accounts) = r.load_commissions(7).unwrap();
        assert_eq!((board[0].delivered, days.iter().find(|x| x.day == 7).unwrap().paid, accounts), (2, 144, vec![(row.id.clone(), chars[0].0, 2)]));
        r.add_active_time(7, 60).unwrap();
        assert_eq!(r.load_commissions(8).unwrap().1.iter().find(|x| x.day == 7).unwrap().active_s, 3660, "yesterday's active time sizes tomorrow");
    }

    /// rc109: an order filled the moment it was placed (stored `filled` with no `closed_at`) is pruned with the
    /// other closed orders once it is old; open orders and recent closed ones stay.
    #[test]
    fn orders_filled_at_once_are_pruned() {
        let mut r = SqliteRepo::memory().unwrap();
        let chars = characters(&mut r);
        let order = |id: i64, open_qty: u32, placed_at: i64| OrderRow {
            id,
            account: chars[0].0,
            character: chars[0].1,
            name: "t".into(),
            side: "buy".into(),
            item: "Maxima".into(),
            price: 50,
            qty: 2,
            open_qty,
            fee: 1,
            placed_at,
            expires_at: i64::MAX,
        };
        for (id, open, at) in [(1, 0, 100), (2, 2, 100), (3, 0, 900)] {
            r.commit_exchange(&ExchangeCommit { new_order: Some(order(id, open, at)), ..Default::default() }, at).unwrap();
        }
        let ids = |r: &SqliteRepo| {
            let mut v = vec![];
            for id in 1..=3i64 {
                if r.db.query_row("SELECT id FROM orders WHERE id = ?1", [id], |x| x.get::<_, i64>(0)).optional().unwrap().is_some() {
                    v.push(id);
                }
            }
            v
        };
        assert_eq!(ids(&r), vec![1, 2, 3]);
        r.prune_exchange(500).unwrap();
        assert_eq!(ids(&r), vec![2, 3], "the old filled-at-once order goes; the open one and the recent one stay");
    }
}
