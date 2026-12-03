//! Economy Stage E (docs/design/economy.md §7.1): NPC shops with **finite stock and living prices**.
//!
//! For raw materials, seeds, by-products, potions, Moonstone and Fertiliser (HL `ItemType`
//! `Forageable`, `PlantByProduct`, `PlantUsable`, `EnemyDrop`, `BeastByProduct`, `PotionUsable`,
//! `Recipe_Plant`, `Resource`, `SanctuaryItem`; never brooms, recipes, gear or Floo Powder):
//!
//! - each shop line has a `stock`, a `target` ([`STOCK_TARGET`], [`STOCK_TARGET_RARE`] for combat
//!   plants and rare by-products) and restocks `target / 24` an hour back toward its target (a
//!   flooded line drains back at the same rate);
//! - **buy price** = the scaled HL price × clamp((target / max(stock, 1))^0.5, [`PRICE_MIN_MUL`],
//!   [`PRICE_MAX_MUL`]), unit by unit: selling out makes the shop a **ceiling**;
//! - a player sells such goods **only to a shop that stocks them**, at [`SELLBACK_FRAC`] of the
//!   current buy price, through the account's daily buy-back (`economy::pay_sale`): it raises the
//!   shop's stock and lowers its price, so the shop is a **floor**;
//! - `VendorLine.stock` carries the real stock (no protocol change).
//!
//! Market events (`quests::happenings::MarketEvents`) multiply a line's price or set its stock.
//! Escape: `OPENHL_LIVING_PRICES=0` (fixed prices, infinite stock, the old sell rules).

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, mpsc},
};

use bevy::prelude::*;

use crate::store::Store;

pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// Living prices (docs/design/economy.md §7.1): the stock a shop line restocks toward.
        #[prop(min = 1.0, max = 1000.0)]
        pub static STOCK_TARGET: u32 = 40;
        /// The target for combat plants (Mandrake, Chomping Cabbage, Venomous Tentacula and their
        /// seeds) and the rare by-products (Graphorn, Hippogriff, Phoenix, Thestral, Unicorn, Kneazle, Toad).
        #[prop(min = 1.0, max = 1000.0)]
        pub static STOCK_TARGET_RARE: u32 = 10;
        /// The cheapest a line gets when overstocked (× the scaled HL price).
        #[prop(min = 0.1, max = 1.0)]
        pub static PRICE_MIN_MUL: f32 = 0.7;
        /// The dearest a line gets when sold out (× the scaled HL price).
        #[prop(min = 1.0, max = 10.0)]
        pub static PRICE_MAX_MUL: f32 = 2.5;
        /// A shop buys goods it stocks at this share of its current buy price.
        #[prop(min = 0.0, max = 1.0)]
        pub static SELLBACK_FRAC: f32 = 0.25;
        /// The most a line holds (sales to the shop stop raising it past this × its target).
        #[prop(min = 1.0, max = 20.0)]
        pub static STOCK_MAX_MUL: f32 = 4.0;
        /// How often changed stock is written to the store (s).
        #[prop(unit = "s", min = 1.0)]
        pub static STOCK_SAVE_S: f32 = 30.0;
        /// Lines students make (brewed potions, grown plants, gathered ingredients, beast by-products, Moonstone)
        /// refill on their own at this share of the usual rate; commission deliveries fill the rest. Seeds,
        /// feed and other goods no student makes refill as usual. 1: everything refills as before.
        #[prop(min = 0.0, max = 1.0)]
        pub static MADE_RESTOCK_FRAC: f32 = 0.25;
        /// Goods students make that still refill at the usual rate, so a new student can always buy them
        /// (comma-separated HL item ids).
        #[prop()]
        pub static RESTOCK_FULL: String = "WoundCleaning".to_owned();
        /// A commission delivery puts its units on the shop's own line for that item, up to this × the
        /// line's target (0: deliveries never reach the shelf).
        #[prop(min = 0.0, max = 20.0)]
        pub static DELIVERY_SHELF_MUL: f32 = 1.0;
    }
}
pub use tuning::*;

/// `OPENHL_LIVING_PRICES=0`: fixed prices and infinite stock, as before Stage E.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_LIVING_PRICES"))
}

/// HL `ItemType`s whose shop lines live.
pub fn living_type(item_type: &str) -> bool {
    matches!(item_type, "Forageable" | "PlantByProduct" | "PlantUsable" | "EnemyDrop" | "BeastByProduct" | "PotionUsable" | "Recipe_Plant" | "Resource" | "SanctuaryItem")
}

/// Combat plants and rare by-products restock toward the smaller target.
pub fn rare(item: &str) -> bool {
    const RARE: &[&str] = &["Mandrake", "ChompingCabbage", "VenomousTentacula", "Graphorn", "Hippogriff", "Phoenix", "Thestral", "Unicorn", "Kneazle", "Toad"];
    RARE.iter().any(|r| item.starts_with(r))
}

/// The price multiplier at this stock (the §7.1 curve).
pub fn curve(stock: f32, target: u32) -> f32 {
    (target.max(1) as f32 / stock.max(1.0)).sqrt().clamp(PRICE_MIN_MUL.get(), PRICE_MAX_MUL.get())
}

/// One unit's buy price for a line of scaled HL price `base` at `stock` (`mul`: a market event).
pub fn unit_price(base: u32, stock: f32, target: u32, mul: f32) -> u32 {
    ((base as f32 * curve(stock, target) * mul.max(0.0)).round() as u32).max(1)
}

/// What a shop pays for one unit it stocks (at least 1 g).
pub fn sellback(price: u32) -> u32 {
    ((price as f32 * SELLBACK_FRAC.get()).floor() as u32).max(1)
}

/// What a buyer who is not a shop (the poacher fence, the night smuggler) pays for one unit of an item a shop sells:
/// `pay`, at most `share` (never above 1) × `cheapest_now`, what the cheapest shop asks for it right now
/// (`VendorCatalogRes::cheapest_now`), rounded down. Buying it there and selling it on never pays. `None`: no shop
/// sells it, `pay` as is.
pub fn resale_cap(pay: u32, cheapest_now: Option<u32>, share: f32) -> u32 {
    cheapest_now.map_or(pay, |c| pay.min(((c as f32 * share.clamp(0.0, 1.0)).floor() as u32).clamp(1, c.max(1))))
}

/// Does a student make this (HL `ItemType` `item_type`)? Every living type but seeds and sanctuary goods,
/// less [`RESTOCK_FULL`].
pub fn made_by_students(item: &str, item_type: &str) -> bool {
    living_type(item_type) && !matches!(item_type, "Recipe_Plant" | "SanctuaryItem") && !RESTOCK_FULL.get().split(',').any(|s| s.trim() == item)
}

/// One living shop line.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// The scaled HL buy price.
    pub base: u32,
    pub target: u32,
    /// Units on the shelf (fractional: restock accrues continuously).
    pub stock: f32,
    /// A market event's price multiplier (1 = none).
    pub mul: f32,
    /// The share of the usual refill this line gets on its own ([`MADE_RESTOCK_FRAC`] for goods students make).
    pub rate: f32,
}

impl Line {
    pub fn new(base: u32, item: &str) -> Self {
        let target = if rare(item) { STOCK_TARGET_RARE.get() } else { STOCK_TARGET.get() };
        Line { base, target, stock: target as f32, mul: 1.0, rate: 1.0 }
    }

    /// Units a buyer can take now.
    pub fn on_shelf(&self) -> u32 {
        self.stock.max(0.0).floor() as u32
    }

    pub fn price(&self) -> u32 {
        unit_price(self.base, self.stock, self.target, self.mul)
    }

    /// The cost of buying `qty` one by one (each unit at the price its own sale leaves).
    pub fn cost(&self, qty: u32) -> Option<u32> {
        if qty > self.on_shelf() {
            return None;
        }
        let mut s = self.stock;
        let mut total = 0u32;
        for _ in 0..qty {
            total = total.saturating_add(unit_price(self.base, s, self.target, self.mul));
            s -= 1.0;
        }
        Some(total)
    }

    /// What the shop pays for `qty` sold to it one by one.
    pub fn payout(&self, qty: u32) -> u32 {
        let mut s = self.stock;
        let mut total = 0u32;
        for _ in 0..qty {
            total = total.saturating_add(sellback(unit_price(self.base, s, self.target, self.mul)));
            s += 1.0;
        }
        total
    }

    /// Units the shop still takes before it is full.
    pub fn room(&self) -> u32 {
        ((self.target as f32 * STOCK_MAX_MUL.get()) - self.stock).max(0.0).floor() as u32
    }

    /// `hours` of restocking toward the target at the line's [`Line::rate`] (and of a flood draining back to it
    /// at the usual rate).
    pub fn restock(&mut self, hours: f32) {
        let step = self.target as f32 / 24.0 * hours.max(0.0);
        let t = self.target as f32;
        if self.stock < t {
            self.stock = (self.stock + step * self.rate.max(0.0)).min(t);
        } else if self.stock > t {
            self.stock = (self.stock - step).max(t);
        }
    }

    /// Units of a commission delivery this shelf takes ([`DELIVERY_SHELF_MUL`] × the target, at most its room).
    pub fn shelf_room(&self) -> u32 {
        ((self.target as f32 * DELIVERY_SHELF_MUL.get()).min(self.target as f32 * STOCK_MAX_MUL.get()) - self.stock).max(0.0).floor() as u32
    }
}

type StockLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<crate::store::exchange::StockRow>>>>;

/// Every living line: (vendor id, item id) → [`Line`].
#[derive(Resource, Default)]
pub struct ShopStock {
    pub lines: HashMap<(String, String), Line>,
    /// Shared store phase 3: each line's trades since the last sync (units sold to the shop minus units bought),
    /// merged into the stored stock as a delta, so realms trading the same shop never overwrite each other.
    delta: HashMap<(String, String), f32>,
    loading: Option<StockLoad>,
    /// The sync in flight (its answer: the lines other realms wrote), and the Unix second it asked from.
    syncing: Option<StockLoad>,
    synced_at: i64,
    loaded: bool,
    /// Event multipliers / stock overrides last applied (so they are undone when the event ends).
    applied: Vec<String>,
}

impl ShopStock {
    /// The living lines of these shops: (vendor, item, scaled HL price).
    pub fn new(lines: impl IntoIterator<Item = (String, String, u32)>) -> Self {
        let lines = lines.into_iter().map(|(v, i, base)| ((v, i.clone()), Line::new(base, &i))).collect();
        ShopStock { lines, ..default() }
    }

    pub fn line(&self, vendor: &str, item: &str) -> Option<&Line> {
        self.lines.get(&(vendor.to_owned(), item.to_owned()))
    }

    /// Does any shop stock this item as a living line?
    pub fn stocked_anywhere(&self, item: &str) -> bool {
        self.lines.keys().any(|(_, i)| i == item)
    }

    /// Takes `qty` off the shelf (after the buyer paid [`Line::cost`]).
    pub fn take(&mut self, vendor: &str, item: &str, qty: u32) {
        let k = (vendor.to_owned(), item.to_owned());
        if let Some(l) = self.lines.get_mut(&k) {
            let before = l.stock;
            l.stock = (l.stock - qty as f32).max(0.0);
            *self.delta.entry(k).or_default() += l.stock - before;
        }
    }

    /// Puts `qty` sold by a player on the shelf.
    pub fn put(&mut self, vendor: &str, item: &str, qty: u32) {
        let k = (vendor.to_owned(), item.to_owned());
        if let Some(l) = self.lines.get_mut(&k) {
            l.stock += qty as f32;
            *self.delta.entry(k).or_default() += qty as f32;
        }
    }

    /// A commission delivered to `vendor`: its units go on the shop's own line for the item, up to
    /// [`Line::shelf_room`] (the rest the shopkeeper uses). Returns the units shelved.
    pub fn deliver(&mut self, vendor: &str, item: &str, qty: u32) -> u32 {
        let item = shared::inventory::base_item(item);
        let n = self.line(vendor, item).map_or(0, |l| l.shelf_room().min(qty));
        if n > 0 {
            self.put(vendor, item, n);
        }
        n
    }

    /// Lines of goods students make ([`made_by_students`], by HL `ItemType`) refill at [`MADE_RESTOCK_FRAC`].
    pub fn slow_made(mut self, item_type: impl Fn(&str) -> Option<String>) -> Self {
        let frac = MADE_RESTOCK_FRAC.get().clamp(0.0, 1.0);
        for ((_, i), l) in self.lines.iter_mut() {
            if item_type(i).is_some_and(|t| made_by_students(i, &t)) {
                l.rate = frac;
            }
        }
        self
    }

    /// Every line restocks for `hours`.
    pub fn restock(&mut self, hours: f32) {
        for l in self.lines.values_mut() {
            l.restock(hours);
        }
    }

    /// Market effects in force: `(vendor or "*", item prefix or HL item type, op)`; called with the
    /// whole set each time it changes. A price multiplier lasts while listed; a stock set applies once.
    pub fn apply_effects(&mut self, effects: &[StockEffect], item_type: impl Fn(&str) -> Option<String>) {
        let ids: Vec<String> = effects.iter().map(|e| e.id.clone()).collect();
        if ids == self.applied {
            return;
        }
        for l in self.lines.values_mut() {
            l.mul = 1.0;
        }
        for e in effects {
            for ((v, i), l) in self.lines.iter_mut() {
                let vendor_ok = e.vendor == "*" || e.vendor == *v;
                let item_ok = e.item == *i || item_type(i).is_some_and(|t| t == e.item);
                if !(vendor_ok && item_ok) {
                    continue;
                }
                match e.op {
                    StockOp::PriceMul(m) => l.mul *= m,
                    StockOp::StockMul(m) if !self.applied.contains(&e.id) => {
                        let before = l.stock;
                        l.stock = l.target as f32 * m;
                        *self.delta.entry((v.clone(), i.clone())).or_default() += l.stock - before;
                    }
                    StockOp::StockMul(_) => {}
                }
            }
        }
        self.applied = ids;
    }

    /// The trades since the last sync, as deltas for the store (`store::exchange::sync_stock`).
    fn take_changes(&mut self) -> Vec<crate::store::exchange::StockDelta> {
        let delta = std::mem::take(&mut self.delta);
        delta
            .into_iter()
            .filter(|(_, d)| *d != 0.0)
            .filter_map(|(k, d)| self.lines.get(&k).map(|l| (k.0.clone(), k.1.clone(), d, l.target, l.target as f32 * STOCK_MAX_MUL.get(), l.rate)))
            .collect()
    }

    /// Lines other realms wrote: their stored stock restocked to now, plus this realm's trades since it asked.
    fn take_theirs(&mut self, rows: Vec<crate::store::exchange::StockRow>, now: i64) {
        for (v, i, s, at) in rows {
            let pending = self.delta.get(&(v.clone(), i.clone())).copied().unwrap_or(0.0);
            if let Some(l) = self.lines.get_mut(&(v, i)) {
                l.stock = s as f32;
                l.restock((now - at).max(0) as f32 / 3600.0);
                l.stock = (l.stock + pending).max(0.0);
            }
        }
    }

    /// The stock stored before a restart, restocked for the time since.
    fn merge(&mut self, rows: Vec<crate::store::exchange::StockRow>, now: i64) {
        for (v, i, s, at) in rows {
            if let Some(l) = self.lines.get_mut(&(v, i)) {
                l.stock = s as f32;
                l.restock((now - at).max(0) as f32 / 3600.0);
            }
        }
    }
}

/// A market event's effect on the shops.
#[derive(Clone, Debug, PartialEq)]
pub struct StockEffect {
    /// Unique per event and effect (so a stock set applies once).
    pub id: String,
    /// A vendor id or `*`.
    pub vendor: String,
    /// An item id or an HL item type (`BeastByProduct`).
    pub item: String,
    pub op: StockOp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StockOp {
    PriceMul(f32),
    /// Sets the stock to this × the target when the event starts.
    StockMul(f32),
}

/// Restocking, the market events' effects, loading and saving.
fn tick_stock(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    stock: Option<ResMut<ShopStock>>,
    events: Option<Res<crate::quests::happenings::MarketEvents>>,
    items: Option<Res<crate::inventory::ItemCatalog>>,
    mut last: Local<Option<f32>>,
    mut next_save: Local<f32>,
) {
    let Some(mut stock) = stock else { return };
    let now_s = time.elapsed_secs();
    let unix = crate::store::now();
    if !stock.loaded {
        match (stock.loading.take(), store.as_deref()) {
            (None, Some(store)) => stock.loading = Some(Mutex::new(store.call(|r| r.load_vendor_stock()))),
            (None, None) => stock.loaded = true,
            (Some(rx), _) => {
                let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
                match got {
                    Err(mpsc::TryRecvError::Empty) => stock.loading = Some(rx),
                    Ok(Ok(rows)) => {
                        info!("stock: {} shop line(s) restored", rows.len());
                        stock.merge(rows, unix);
                        stock.loaded = true;
                    }
                    other => {
                        error!("stock: loading the shops' stock failed ({other:?}); starting full");
                        stock.loaded = true;
                    }
                }
            }
        }
        return;
    }
    let dt = last.replace(now_s).map_or(0.0, |l| now_s - l);
    stock.restock(dt / 3600.0);
    if let Some(ev) = events.as_deref() {
        let effects = ev.stock_effects();
        stock.apply_effects(&effects, |i| items.as_deref().and_then(|c| c.item_type(i)));
    }
    // Shared store phase 3: the trades since the last sync go to the store as deltas (restocking is worked out
    // from each stored line's time, so it isn't written); on a shared store the lines other realms wrote come
    // back, at the realms' refresh cadence.
    if let Some(rx) = stock.syncing.take() {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => stock.syncing = Some(rx),
            Ok(Ok(rows)) => stock.take_theirs(rows, unix),
            other => error!("stock: syncing the shops' stock failed ({:?})", other.err()),
        }
        return;
    }
    let shared = store.as_deref().is_some_and(|s| s.shared());
    if now_s >= *next_save {
        *next_save = now_s + if shared { crate::store::realm::tuning::REFRESH_S.get().min(STOCK_SAVE_S.get()) } else { STOCK_SAVE_S.get() };
        let changes = stock.take_changes();
        if let Some(store) = store.as_deref().filter(|_| shared || !changes.is_empty()) {
            let since = std::mem::replace(&mut stock.synced_at, unix);
            stock.syncing = Some(Mutex::new(store.call(move |r| r.sync_vendor_stock(&changes, since, unix))));
        }
    }
}

pub struct StockPlugin;

impl Plugin for StockPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("stock: living prices off (OPENHL_LIVING_PRICES=0)");
            return;
        }
        app.add_systems(Update, tick_stock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared store phase 3: trades leave as deltas for the store (once), and another realm's line comes back
    /// restocked to now with this realm's trades since the sync asked kept on top.
    #[test]
    fn trades_sync_as_deltas() {
        let mut s = ShopStock::new([("V".to_owned(), "Moonstone".to_owned(), 10)]);
        let target = s.line("V", "Moonstone").unwrap().target;
        s.take("V", "Moonstone", 3);
        s.put("V", "Moonstone", 1);
        assert_eq!(s.take_changes(), vec![("V".to_owned(), "Moonstone".to_owned(), -2.0, target, target as f32 * STOCK_MAX_MUL.get(), 1.0)]);
        assert!(s.take_changes().is_empty(), "sent once");
        s.take("V", "Moonstone", 1);
        s.take_theirs(vec![("V".to_owned(), "Moonstone".to_owned(), 20, 1_000)], 1_000);
        assert_eq!(s.line("V", "Moonstone").unwrap().stock, 19.0, "the other realm's 20, less this realm's sale since");
    }

    /// The stock system initialises and runs in a World (no store: nothing to sync).
    #[test]
    fn stock_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(StockPlugin).insert_resource(ShopStock::new([("V".to_owned(), "Moonstone".to_owned(), 10)]));
        app.update();
        app.update();
        assert!(app.world().resource::<ShopStock>().loaded);
    }

    #[test]
    fn price_curve_floor_and_ceiling() {
        // Maxima: scaled HL price 60, target 40.
        let mut l = Line::new(60, "Maxima");
        assert_eq!(l.target, 40);
        assert_eq!(l.price(), 60, "at target: HL's price");
        l.stock = 10.0;
        assert_eq!(l.price(), 120, "a quarter stocked: × 2");
        l.stock = 0.0;
        assert_eq!(l.price(), 150, "sold out: the × 2.5 ceiling");
        l.stock = 160.0;
        assert_eq!(l.price(), 42, "flooded: the × 0.7 floor");
        assert_eq!(Line::new(100, "Mandrake_Byproduct").target, 10, "combat plants are rare");
        // Buying unit by unit costs more than the first unit's price × qty; the shelf limits it.
        let l = Line::new(60, "Maxima");
        assert_eq!(l.cost(1), Some(60));
        assert!(l.cost(10).unwrap() > 600);
        assert_eq!(l.cost(41), None, "more than on the shelf");
        // Selling to the shop: 25 % of the price, lower as the shelf fills.
        assert_eq!(sellback(60), 15);
        assert!(l.payout(10) < 150);
        assert_eq!(sellback(2), 1, "never 0");
    }

    /// The fence and the smuggler never pay more than the cheapest shop asks now: Stench of the Dead (20 g at
    /// Pippin's) pays the smuggler 16 g at normal stock, 13 g with the shelf flooded (14 g); a 30 g by-product pays
    /// the fence 30 g at normal stock and 21 g flooded.
    #[test]
    fn resale_never_beats_the_shop() {
        let mut stench = Line::new(20, "StenchOfTheDead");
        assert_eq!(resale_cap(16, Some(stench.price()), 0.95), 16, "normal stock: unchanged");
        stench.stock = stench.target as f32 * STOCK_MAX_MUL.get();
        assert_eq!(stench.price(), 14);
        assert_eq!(resale_cap(16, Some(stench.price()), 0.95), 13);
        let mut pelt = Line::new(30, "Puffskein_Byproduct");
        assert_eq!(resale_cap(30, Some(pelt.price()), 1.0), 30, "normal stock: unchanged");
        pelt.stock = pelt.target as f32 * 2.0;
        assert_eq!(resale_cap(30, Some(pelt.price()), 1.0), pelt.price());
        assert_eq!(resale_cap(30, Some(1), 0.95), 1, "never below 1 g, never above the shop");
        assert_eq!(resale_cap(30, Some(50), 3.0), 30, "the share is at most 1");
        assert_eq!(resale_cap(30, None, 0.95), 30, "no shop sells it");
    }

    #[test]
    fn restock_and_drain() {
        let mut l = Line::new(20, "LeechJuice");
        l.stock = 0.0;
        l.restock(12.0);
        assert_eq!(l.stock, 20.0, "half the target in half a day");
        l.restock(48.0);
        assert_eq!(l.stock, 40.0, "never past the target");
        l.stock = 120.0;
        l.restock(24.0);
        assert_eq!(l.stock, 80.0, "a flood drains back");
        assert_eq!(Line { stock: 150.0, ..Line::new(20, "LeechJuice") }.room(), 10, "full at 4 × the target");
    }

    /// Shelves pass: goods students make refill at `made_restock_frac` (seeds, feed and Wiggenweld as before), a
    /// delivery fills the shelf up to its target, a flood still drains at the usual rate, and the store refills a
    /// stored line at the line's own rate.
    #[test]
    fn made_goods_refill_slowly_and_deliveries_stock_the_shelf() {
        let ty = |i: &str| {
            Some(match i {
                "Maxima" | "WoundCleaning" => "PotionUsable",
                "Dittany_Seed" => "Recipe_Plant",
                "CreatureFeed" => "SanctuaryItem",
                _ => "BeastByProduct",
            })
            .map(str::to_owned)
        };
        assert!(made_by_students("Maxima", "PotionUsable") && made_by_students("Moonstone", "Resource") && made_by_students("Puffskein_Byproduct", "BeastByProduct"));
        assert!(!made_by_students("Dittany_Seed", "Recipe_Plant") && !made_by_students("CreatureFeed", "SanctuaryItem") && !made_by_students("WoundCleaning", "PotionUsable"), "seeds, feed and the healing potion refill as usual");
        let v = |i: &str| ("PercivalPippin".to_owned(), i.to_owned(), 20);
        let mut s = ShopStock::new([v("Maxima"), v("WoundCleaning"), v("Dittany_Seed"), v("CreatureFeed"), v("Puffskein_Byproduct")]).slow_made(ty);
        let frac = MADE_RESTOCK_FRAC.get();
        for l in s.lines.values_mut() {
            l.stock = 0.0;
        }
        s.restock(12.0);
        let at = |s: &ShopStock, i: &str| s.line("PercivalPippin", i).unwrap().stock;
        assert_eq!(at(&s, "Maxima"), 20.0 * frac, "half a day refills {frac} of half the target");
        for i in ["WoundCleaning", "Dittany_Seed", "CreatureFeed"] {
            assert_eq!(at(&s, i), 20.0, "{i}: half the target in half a day, as before");
        }
        // A delivery fills the shelf to its target; the rest the shopkeeper keeps.
        let before = at(&s, "Maxima");
        let room = 40 - before.ceil() as u32;
        assert_eq!(s.deliver("PercivalPippin", "Maxima", 100), room);
        assert_eq!(at(&s, "Maxima"), before + room as f32);
        assert_eq!(s.deliver("PercivalPippin", "Maxima", 5), 0, "full: nothing more goes on the shelf");
        assert_eq!(s.deliver("Nobody", "Maxima", 5), 0, "a shop without the line shelves nothing");
        assert_eq!(s.deliver("PercivalPippin", "Puffskein_Byproduct", 3), 3);
        // The sold-out price falls as students deliver: the shelf, not a timer, sets it.
        let mut l = Line { stock: 0.0, rate: frac, ..Line::new(60, "Maxima") };
        let dear = l.price();
        l.stock += 20.0;
        assert!(l.price() < dear, "{} -> {}", dear, l.price());
        // A flood drains at the usual rate.
        let mut l = Line { stock: 120.0, rate: frac, ..Line::new(20, "Maxima") };
        l.restock(24.0);
        assert_eq!(l.stock, 80.0);
        // The rate travels with the line to the store.
        let changes = s.take_changes();
        assert!(changes.iter().any(|c| c.1 == "Maxima" && c.5 == frac) && changes.iter().any(|c| c.1 == "Puffskein_Byproduct" && c.5 == frac));
    }

    #[test]
    fn events_multiply_and_set() {
        let mut s = ShopStock::new([("LeonaPeck".to_string(), "Puffskein_Byproduct".to_string(), 30), ("PercivalPippin".to_string(), "TrollMucus".to_string(), 20)]);
        let ty = |i: &str| Some(if i.ends_with("_Byproduct") { "BeastByProduct".to_string() } else { "EnemyDrop".to_string() });
        let raid = StockEffect { id: "raid:mul".into(), vendor: "*".into(), item: "BeastByProduct".into(), op: StockOp::PriceMul(1.5) };
        let trolls = StockEffect { id: "troll:stock".into(), vendor: "*".into(), item: "TrollMucus".into(), op: StockOp::StockMul(3.0) };
        s.apply_effects(&[raid.clone(), trolls.clone()], ty);
        assert_eq!(s.line("LeonaPeck", "Puffskein_Byproduct").unwrap().price(), 45, "+50 %");
        assert_eq!(s.line("PercivalPippin", "TrollMucus").unwrap().stock, 120.0, "troll season floods the shelf");
        s.take("PercivalPippin", "TrollMucus", 20);
        s.apply_effects(&[raid, trolls.clone()], ty);
        assert_eq!(s.line("PercivalPippin", "TrollMucus").unwrap().stock, 100.0, "a stock set applies once");
        s.apply_effects(&[trolls], ty);
        assert_eq!(s.line("LeonaPeck", "Puffskein_Byproduct").unwrap().price(), 30, "the raid ended");
        assert!(s.stocked_anywhere("TrollMucus") && !s.stocked_anywhere("Maxima"));
        let mut r = ShopStock::new([("PercivalPippin".to_string(), "Maxima".to_string(), 60)]);
        r.merge(vec![("PercivalPippin".into(), "Maxima".into(), 4, 0)], 6 * 3600);
        assert_eq!(r.line("PercivalPippin", "Maxima").unwrap().stock, 14.0, "restored, plus 6 h of restocking");
    }
}
