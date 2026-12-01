//! Lore-loop §5: **the Market Day crowd buys**. On Market Day a shopper from HL's Plaza crowd
//! (`population` `CrowdMember`, the `HM_ThePlaza*` rows `worldloop::crowd_count` swells) who stands
//! within [`CROWD_REACH_M`] of an open player stall buys from it: a line the town is short of (a Hogsmeade
//! shop holds less than its target, or an open commission wants it), priced at most its living value (the
//! Exchange's 7-day median with enough trades, else 0.5 × the shop price: `economy::living_value`), a few
//! units a visit ([`CROWD_MAX_UNITS`]), every [`CROWD_EVERY_S`].
//!
//! HL has no NPC task that walks to a point and back (`NpcTask` checked: `Browse` is a standing loop), so
//! a sale needs a crowd body already standing near the stall, as the design's fallback says.
//!
//! - **Gold**: no new gold. The crowd's pot is `economy.crowd_share` of the day's commission budget, held
//!   back from the board (`quests::commissions::board_budget`), released through the day in the board's
//!   hourly slices, and each account takes at most its share, paced like the board's
//!   ([`account_cap`], `economy::paced`). The goblins take the stall tax in force (`stall_tax`, a sink).
//! - **Store**: the day's crowd book is the shared pot `crowd:<UTC day>` (`pots`, shared store phase 3): a
//!   sale's galleons are drawn from it atomically, under its paced total and the account's share, before
//!   the keeper is paid (the keeper's inventory, audit kind `crowd_sale`, follows). Crowd sales never touch
//!   the Exchange's price history, so the median doesn't drift.
//!
//! - rc159: `market.crowd_fee_share` puts that share of the day's stall licences and rents in the purse too (a sink
//!   spent back, never more than was paid; 0 by default).
//!
//! Escape: `OPENHL_CROWD_BUYS=0` (no crowd buys and no hold-back: RC65). Properties: `market.crowd_*`,
//! `economy.crowd_share`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::HashMap,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    inventory::InventorySync,
    net::{Npc, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use super::stalls::{Line, Stalls};
use crate::{
    ServerPlayer,
    economy::Reason,
    inventory::Inventory,
    persist::Persisted,
    population::CrowdMember,
    store::{Store, now},
};

pub mod tuning {
    shared::tunables! {
        prefix = "market";
        /// Lore-loop §5: a crowd shopper visits a stall this often on Market Day (s).
        #[prop(unit = "s", min = 5.0)]
        pub static CROWD_EVERY_S: f32 = 60.0;
        /// A crowd body this close to a stall can be its customer (m).
        #[prop(unit = "m", min = 1.0)]
        pub static CROWD_REACH_M: f32 = 12.0;
        /// The most units one visit buys.
        #[prop(min = 1.0, max = 50.0)]
        pub static CROWD_MAX_UNITS: u32 = 3;
        /// rc159: the share of the stall licences and rents paid this UTC day that the crowd spends at the stalls, on
        /// top of its pot from the board (no new gold: at most what the traders took). A keeper may take this part past
        /// the pot's account cap. 0: the board's pot alone (before).
        #[prop(min = 0.0, max = 1.0)]
        pub static CROWD_FEE_SHARE: f32 = 0.0;
    }
}
pub use tuning::*;

/// The audit kind of a crowd sale.
pub const KIND: &str = "crowd_sale";
pub const WS_PREFIX: &str = "crowd:";

/// The most of a day's crowd pot one account may take: the board's share rule (a quarter), but at least
/// the board's daily minimum while that is no more than half the pot.
pub fn account_cap(pot: u32) -> u32 {
    let share = (pot as f32 * crate::quests::commissions::COMMISSION_ACCOUNT_DAILY_SHARE.get()).ceil() as u32;
    share.max(crate::quests::commissions::COMMISSION_ACCOUNT_DAILY_MIN.get().min(pot / 2))
}

/// The pot open by `unix` (the board's hourly slices) less what the crowd already paid.
pub fn pot_left(pot: u32, paid: u32, unix: i64) -> u32 {
    pot_left_with(pot, 0, paid, unix)
}

/// One account's room left, paced like the board's ([`account_cap`] through the day).
pub fn account_left(pot: u32, account_paid: u32, unix: i64) -> u32 {
    account_left_with(pot, 0, account_paid, unix)
}

/// rc159: the traders' part of the day's crowd purse: [`CROWD_FEE_SHARE`] of `fees` (the stall licences and rents
/// paid this UTC day).
pub fn fee_part(fees: u32) -> u32 {
    fee_part_at(fees, CROWD_FEE_SHARE.get())
}

/// [`fee_part`] at a given share (the sims sweep it).
pub fn fee_part_at(fees: u32, share: f32) -> u32 {
    (fees as f64 * share.clamp(0.0, 1.0) as f64).floor() as u32
}

/// [`pot_left`] with the traders' part `fee` on top (not paced: it was paid in already).
pub fn pot_left_with(pot: u32, fee: u32, paid: u32, unix: i64) -> u32 {
    crate::economy::released(pot, unix, crate::quests::commissions::COMMISSION_TRANCHES.get()).saturating_add(fee).saturating_sub(paid)
}

/// [`account_left`] with the traders' part `fee` on top of the account's paced share of the board's pot.
pub fn account_left_with(pot: u32, fee: u32, account_paid: u32, unix: i64) -> u32 {
    crate::economy::paced(account_cap(pot), unix, crate::quests::commissions::COMMISSION_TRANCHES.get(), crate::economy::ACCOUNT_PACE_FLOOR.get()).saturating_add(fee).saturating_sub(account_paid)
}

/// What a shopper buys from a stall: the first line (in the stall's order) the town wants, priced at most
/// its cap, that the keeper still carries; units within [`CROWD_MAX_UNITS`] and what `room` galleons
/// cover. `carried`: the keeper's units; `cap`: the most the crowd pays a unit. (line index, units).
pub fn pick(lines: &[Line], carried: impl Fn(&str) -> u32, wanted: impl Fn(&str) -> bool, cap: impl Fn(&str) -> u32, room: u32) -> Option<(usize, u32)> {
    lines.iter().enumerate().find_map(|(i, l)| {
        if l.price == 0 || !wanted(&l.item) || l.price > cap(&l.item) {
            return None;
        }
        let units = l.qty.min(carried(&l.item)).min(CROWD_MAX_UNITS.get()).min(room / l.price);
        (units > 0).then_some((i, units))
    })
}

/// The day's crowd book (shared store phase 3: read from the `pots` row `crowd:<UTC day>`, the authority).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Book {
    pub paid: u32,
    pub units: u32,
    pub accounts: HashMap<i64, u32>,
}

impl Book {
    /// The pot's stored rows: (account, paid), the total under account 0.
    fn from_pot(rows: &[(i64, i64)]) -> Self {
        let g = |v: i64| v.clamp(0, u32::MAX as i64) as u32;
        Book { paid: rows.iter().find(|r| r.0 == 0).map_or(0, |r| g(r.1)), units: 0, accounts: rows.iter().filter(|r| r.0 != 0).map(|r| (r.0, g(r.1))).collect() }
    }
}

/// The pot key of a UTC day.
pub fn pot_key(day: i64) -> String {
    format!("{WS_PREFIX}{day}")
}

type PotLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<(i64, i64)>>>>;

/// One crowd sale decided: what the shopper buys and pays.
#[derive(Clone, Debug)]
struct Sale {
    keeper: Entity,
    account: i64,
    character: i64,
    name: String,
    item: String,
    units: u32,
    gold: u32,
    tax: u32,
    day: i64,
    pot: u32,
}

#[derive(Resource, Default)]
pub struct Crowd {
    /// The UTC day the book is for.
    pub day: Option<i64>,
    pub book: Book,
    pub loaded: bool,
    loading: Option<PotLoad>,
    next: f32,
    /// Stall visited next (round robin).
    turn: usize,
    /// Shared store phase 3: a sale whose galleons the pot was asked for (paid on its yes).
    asked: Option<(Sale, Mutex<mpsc::Receiver<anyhow::Result<Option<(i64, i64)>>>>)>,
}

/// A stall keeper as a crowd sale reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct Keeper {
    sp: &'static ServerPlayer,
    inv: &'static mut Inventory,
    persisted: Option<&'static mut Persisted>,
}

/// What the town is short of: a Hogsmeade shop holds less of it than its target, or an open commission wants it.
fn wanted(item: &str, stock: Option<&crate::economy::stock::ShopStock>, board: Option<&crate::quests::commissions::Board>) -> bool {
    let short = stock.is_some_and(|s| s.lines.iter().any(|((_, i), l)| i == item && l.stock < l.target as f32));
    let ordered = board.is_some_and(|b| b.rows.iter().any(|r| r.item == item && r.delivered < r.qty));
    short || ordered
}

/// Pays a decided sale: the keeper's units go, the galleons (less the stall tax) come, the stall's line shrinks.
/// `false` (nothing changed): the keeper or the stall line isn't there any more.
fn sell(sale: &Sale, stalls: &mut Stalls, store: Option<&Store>, keepers: &mut Query<Keeper>, links: &mut Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>) -> bool {
    let Some(ix) = stalls.open.iter().position(|s| s.keeper == sale.keeper && s.character == sale.character) else { return false };
    let Ok(mut k) = keepers.get_mut(sale.keeper) else { return false };
    let Some(p) = k.persisted.as_deref_mut().filter(|p| p.ready_for_craft() && p.character_id == sale.character) else { return false };
    if k.inv.qty(&sale.item) < sale.units || !stalls.open[ix].lines.iter().any(|l| l.item == sale.item && l.qty >= sale.units) {
        return false;
    }
    let pre = crate::persist::take_inventory_change_as(p, &k.inv, None);
    k.inv.take(&sale.item, sale.units);
    crate::economy::credit(&mut k.inv, sale.gold, Reason::Kind(KIND));
    crate::economy::debit_upto(&mut k.inv, sale.tax, Reason::Kind("stall_tax"));
    let change = crate::persist::take_inventory_change(p, &k.inv, KIND);
    let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    if let Some((_, rows)) = &change {
        audit.extend(rows.iter().cloned().map(|mut r| {
            r.detail = format!("market crowd day {}", sale.day);
            r
        }));
    }
    let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(&k.inv));
    if let Some(l) = stalls.open[ix].lines.iter_mut().find(|l| l.item == sale.item) {
        l.qty -= sale.units.min(l.qty);
    }
    stalls.open[ix].lines.retain(|l| l.qty > 0);
    if let Some(store) = store {
        let (a, c) = (p.account_id, p.character_id);
        store.exec(move |r| {
            if let Err(e) = r.save_inventory(a, c, &snap, &audit, now()) {
                error!("store: market crowd sale not stored: {e:#}");
            }
        });
    }
    let label = crate::quests::model::item_label(&sale.item);
    if let Ok((mut tx, mut inv_tx)) = links.get_mut(k.sp.link) {
        tx.send::<ReliableChannel>(QuestNotice {
            kind: NoticeKind::Progress,
            header: Txt::en("Market stall"),
            text: Txt::en(format!("A Market Day shopper bought {} {label} for {} Galleons (the goblins took {}).", sale.units, sale.gold, sale.tax)),
            have: 0,
            need: 0,
            quest: None,
        });
        inv_tx.send::<ReliableChannel>(k.inv.sync());
    }
    true
}

/// Once every [`CROWD_EVERY_S`] on Market Day, one stall (round robin) with a crowd body near it sells. Shared
/// store phase 3: the galleons are drawn from the day's pot in the database first (all realms share it), and
/// the keeper is paid on its yes.
fn crowd_buys(
    time: Res<Time<Real>>,
    mut crowd: ResMut<Crowd>,
    mut stalls: ResMut<Stalls>,
    store: Option<Res<Store>>,
    (board, stock, market, items, events): (
        Option<Res<crate::quests::commissions::Board>>,
        Option<Res<crate::economy::stock::ShopStock>>,
        Option<Res<crate::economy::exchange::Market>>,
        Option<Res<crate::inventory::ItemCatalog>>,
        Option<Res<crate::quests::happenings::MarketEvents>>,
    ),
    shoppers: Query<&Position, (With<Npc>, With<CrowdMember>)>,
    mut keepers: Query<Keeper>,
    worlds: Query<Option<&PlayerWorld>>,
    mut links: Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>,
) {
    let unix = now();
    let day = unix.div_euclid(86_400);
    // Today's book (from the store's pot once a day, and again after a refused draw).
    if crowd.day != Some(day) {
        crowd.day = Some(day);
        crowd.book = Book::default();
        crowd.loaded = store.is_none();
        crowd.loading = None;
        crowd.asked = None;
    }
    if !crowd.loaded
        && let Some(store) = store.as_deref()
    {
        match crowd.loading.take() {
            None => {
                let key = pot_key(day);
                crowd.loading = Some(Mutex::new(store.call(move |r| r.load_pot(&key))));
            }
            Some(rx) => match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
                Err(mpsc::TryRecvError::Empty) => crowd.loading = Some(rx),
                Ok(Ok(rows)) => {
                    let units = crowd.book.units;
                    crowd.book = Book { units, ..Book::from_pot(&rows) };
                    crowd.loaded = true;
                }
                other => {
                    error!("market crowd: loading the day's pot failed ({:?})", other.err());
                    crowd.loaded = true;
                }
            },
        }
        return;
    }
    // The pot's answer to a sale asked for.
    if let Some((sale, rx)) = crowd.asked.take() {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => crowd.asked = Some((sale, rx)),
            Ok(Ok(Some((total, mine)))) => {
                let g = |v: i64| v.clamp(0, u32::MAX as i64) as u32;
                crowd.book.paid = g(total);
                crowd.book.accounts.insert(sale.account, g(mine));
                if sell(&sale, &mut stalls, store.as_deref(), &mut keepers, &mut links) {
                    crowd.book.units += sale.units;
                    info!("market crowd: a shopper bought {} x {} at {}'s stall for {} g (tax {} g; crowd {} of {} g today)", sale.units, sale.item, sale.name, sale.gold, sale.tax, crowd.book.paid, sale.pot);
                } else if let Some(store) = store.as_deref() {
                    // The keeper left (or sold out) meanwhile: the galleons go back to the pot.
                    let (key, a, g) = (pot_key(sale.day), sale.account, sale.gold as i64);
                    store.save("market crowd draw given back", move |r| r.draw_pot(&key, a, -g, 0, 0).map(|_| ()));
                }
            }
            Ok(Ok(None)) => {
                info!("market crowd: the day's pot had no room for {} g (another realm drew it); reloading the book", sale.gold);
                crowd.loaded = false;
            }
            other => error!("market crowd: drawing on the pot failed ({:?})", other.err()),
        }
        return;
    }
    let t = time.elapsed_secs();
    let share = crate::quests::commissions::crowd_share();
    if t < crowd.next || share <= 0.0 || !super::stalls::enabled() || !super::market_day(unix) || stalls.open.is_empty() {
        return;
    }
    crowd.next = t + CROWD_EVERY_S.get();
    let Some(board) = board.as_deref().filter(|b| b.loaded) else { return };
    let pot = crate::quests::commissions::crowd_pot(board.book.budget, share);
    let fee = fee_part(stalls.fees_on(day));
    let ix = crowd.turn % stalls.open.len();
    crowd.turn = crowd.turn.wrapping_add(1);
    let s = stalls.open[ix].clone();
    if !shoppers.iter().any(|p| p.0.distance(s.at) <= CROWD_REACH_M.get() + shared::movement::FLOAT_HEIGHT + 1.0) {
        return;
    }
    if !matches!(worlds.get(s.keeper), Ok(None | Some(PlayerWorld::Overland))) {
        return;
    }
    let Ok(k) = keepers.get(s.keeper) else { return };
    if !k.persisted.is_some_and(|p| p.ready_for_craft() && p.character_id == s.character) {
        return;
    }
    let room = pot_left_with(pot, fee, crowd.book.paid, unix).min(account_left_with(pot, fee, crowd.book.accounts.get(&s.account).copied().unwrap_or(0), unix));
    let cap = |item: &str| {
        let base = items.as_deref().map_or(1, |c| c.buy_price(item));
        crate::economy::living_value(market.as_deref(), item, base, unix, crate::quests::commissions::COMMISSION_MIN_TRADES.get(), crate::quests::commissions::COMMISSION_NO_HISTORY_FRAC.get())
    };
    let inv_ref: &Inventory = k.inv;
    let Some((li, units)) = pick(&s.lines, |i| inv_ref.qty(i), |i| wanted(i, stock.as_deref(), Some(board)), cap, room) else { return };
    let line = s.lines[li].clone();
    let gold = units * line.price;
    let tax_pm = crate::economy::exchange::tax_permille(unix, events.as_deref().and_then(|e| e.tax_permille()));
    let sale = Sale { keeper: s.keeper, account: s.account, character: s.character, name: s.name.clone(), item: line.item, units, gold, tax: super::stalls::stall_tax(gold, tax_pm), day, pot: pot + fee };
    if let Some(store) = store.as_deref() {
        // The pot's caps as this realm reckons them now: the hourly slices opened so far, the account's paced share.
        let tr = crate::quests::commissions::COMMISSION_TRANCHES.get();
        let cap_total = crate::economy::released(pot, unix, tr) as i64 + fee as i64;
        let cap_account = crate::economy::paced(account_cap(pot), unix, tr, crate::economy::ACCOUNT_PACE_FLOOR.get()) as i64 + fee as i64;
        let (key, a, g) = (pot_key(day), sale.account, gold as i64);
        let rx = store.call(move |r| r.draw_pot(&key, a, g, cap_total, cap_account));
        crowd.asked = Some((sale, Mutex::new(rx)));
        return;
    }
    if sell(&sale, &mut stalls, None, &mut keepers, &mut links) {
        crowd.book.paid += gold;
        crowd.book.units += units;
        *crowd.book.accounts.entry(sale.account).or_default() += gold;
        info!("market crowd: a shopper bought {units} x {} at {}'s stall for {gold} g (tax {} g; crowd {} of {} g today)", sale.item, sale.name, sale.tax, crowd.book.paid, sale.pot);
    }
}

pub struct CrowdPlugin;

impl Plugin for CrowdPlugin {
    fn build(&self, app: &mut App) {
        info!("market crowd: {}", if crate::quests::commissions::crowd_share() > 0.0 { format!("on ({:.0} % of the commission budget)", crate::quests::commissions::crowd_share() * 100.0) } else { "off".to_owned() });
        app.init_resource::<Crowd>().add_systems(Update, crowd_buys.after(super::stalls::handle));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(item: &str, qty: u32, price: u32) -> Line {
        Line { item: item.into(), qty, price }
    }

    #[test]
    fn the_crowd_buys_what_the_town_wants_at_a_fair_price() {
        let lines = [line("Spider_Fang", 10, 9), line("Dittany_Byproduct", 10, 4), line("Mallowsweet_Byproduct", 2, 3)];
        let carried = |_: &str| 10;
        let wanted = |i: &str| i != "Spider_Fang";
        let cap = |i: &str| if i == "Dittany_Byproduct" { 5 } else { 2 };
        // Spider Fang isn't wanted; Dittany is, at 4 <= 5: three units (a visit's most).
        assert_eq!(pick(&lines, carried, wanted, cap, 1000), Some((1, 3)));
        // The pot left covers two.
        assert_eq!(pick(&lines, carried, wanted, cap, 9), Some((1, 2)));
        // Priced over its living value: not bought; Mallowsweet at 3 > 2 isn't either.
        assert_eq!(pick(&lines, carried, wanted, |_| 3, 1000), Some((2, 2)));
        assert_eq!(pick(&lines, carried, wanted, |_| 2, 1000), None);
        // The keeper carries none: nothing.
        assert_eq!(pick(&lines, |_| 0, wanted, cap, 1000), None);
        assert_eq!(pick(&lines, carried, wanted, cap, 3), None, "not even one unit's room");
    }

    #[test]
    fn the_pot_is_paced_and_shared() {
        // 120 g (20 players' 10 %): a quarter each, at least 60 while that's at most half the pot.
        assert_eq!(account_cap(120), 60);
        assert_eq!(account_cap(1000), 250);
        assert_eq!(account_cap(40), 20);
        let day = 20_000i64 * 86_400;
        assert!(pot_left(240, 0, day + 60) < 240, "the pot opens through the day");
        assert_eq!(pot_left(240, 0, day + 86_399), 240);
        assert_eq!(pot_left(240, 300, day + 86_399), 0);
        assert!(account_left(1000, 0, day + 86_399) <= 250);
    }

    /// rc159 (`market.crowd_fee_share`): the traders' part of the purse is the day's stall fees at the share, unpaced, on
    /// top of the board's pot for the whole crowd and for each account; at 0 the rooms are exactly the board's.
    #[test]
    fn the_crowd_spends_the_traders_fees() {
        let day = 20_000i64 * 86_400;
        let noon = day + 12 * 3600;
        assert_eq!(fee_part_at(110, 0.0), 0);
        assert_eq!(fee_part_at(110, 0.5), 55);
        assert_eq!(fee_part_at(110, 1.0), 110);
        assert_eq!(fee_part_at(110, 7.0), 110, "never more than the fees");
        assert_eq!(fee_part(110), fee_part_at(110, CROWD_FEE_SHARE.get()));
        for (pot, paid) in [(14u32, 0u32), (96, 20), (288, 300)] {
            assert_eq!(pot_left_with(pot, 0, paid, noon), pot_left(pot, paid, noon));
            assert_eq!(account_left_with(pot, 0, paid, noon), account_left(pot, paid, noon));
        }
        // A fresh server's 14 g pot: the Year 1 who paid 110 g today may take its own fees back past the cap.
        assert_eq!(pot_left_with(14, 110, 0, noon), pot_left(14, 0, noon) + 110);
        assert_eq!(account_left_with(14, 110, 0, noon), account_left(14, 0, noon) + 110);
        assert_eq!(pot_left_with(14, 110, 200, noon), 0);
    }

    /// The crowd's system initialises in a World (and does nothing without stalls).
    #[test]
    fn crowd_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Stalls>().add_plugins(CrowdPlugin);
        app.update();
        app.update();
        assert!(app.world().resource::<Crowd>().loaded);
    }
}
