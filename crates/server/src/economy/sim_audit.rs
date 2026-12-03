//! rc107 (`scratch\notes\rc107-economy-audit-protocol.md`): the joint gold and resource audit after rc98-rc106
//! (craft tiers, practicals, Well Fed, Exceptional potions, the recipe lock, world bosses, exam awards, clubs).
//!
//! Every check reads the real catalogs (HL's `ItemDefinition`, `VendorStocks`, `PotionDefinition`,
//! `PlantDefinition` through `ItemCatalog`, `VendorCatalogRes`, `ShopStock` and `CraftCatalog`) and prices through the
//! live code (`economy::stock`, `quests::commissions`, `economy::buyback`):
//!
//! - [`no_shop_loop`]: no shop pays more for a unit than any shop asks for it (living lines at their extremes, a
//!   market event's multiplier on both sides; fixed lines: HL's sell price under the buy price).
//! - [`no_fence_loop`]: neither the poacher fence nor the night smuggler pays more for a unit than a shop just charged
//!   for it, at any stock or market event; at normal stock their pay is what it was before the cap.
//! - [`every_input_and_recipe_has_a_source`]: each potion ingredient can be bought, grown or found; each potion can
//!   be learned (no lock, a class, an exam award or a card a shop sells); the priced lines nothing uses are listed.
//! - [`craft_margins`]: buy the ingredients → brew → sell back, at the shops' resting stock: never a machine for a
//!   plain brewer (the table also prints the craft tiers' yields, the seeds and what the daily buy-back leaves).
//! - [`stage_rates`]: the launch world (`sim_tiers`' Exceptional world) by Year band and role: spendable galleons a
//!   play-hour and the hours to each priced thing.
//! - [`happening_gold`]: the happening rotation (the real `Happenings`) paying its goal reward every time.
//! - [`world_boss_party`]: a world boss's health against its party (`worldboss::scale`).
//!
//! The HL-data checks skip on a machine without the game data.

#![allow(clippy::needless_range_loop)]

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::{Connection, OpenFlags};

use super::{
    Switches,
    sim_contraband::{Cfg, Out, Rule, run},
    sim_e::{DAY_H, Role, game_db},
    sim_fun2::{crowd_share, dungeon_hours, per_h},
    stock::{STOCK_MAX_MUL, ShopStock, sellback, unit_price},
};
use crate::{
    contraband,
    gathering::CraftCatalog,
    inventory::{GearCatalog, ItemCatalog, VendorCatalogRes},
    quests::commissions::{self, COMMISSIONS_ROOM_CLOSED},
};

pub(super) struct World {
    pub(super) items: ItemCatalog,
    pub(super) vendors: VendorCatalogRes,
    shops: ShopStock,
    pub(super) cat: CraftCatalog,
}

pub(super) fn world_of(db: &std::path::Path) -> World {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut items = ItemCatalog::load_with(&conn, Switches::ON);
    let mut vendors = VendorCatalogRes::load_for_test(&conn, &items);
    // The live server reprices shop gear by rarity at startup (`inventory` plugin build).
    vendors.price_gear(&GearCatalog::load(&conn));
    let shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    let cat = CraftCatalog::load(&conn).expect("craft catalog");
    // rc107: and prices HL's price-0 brews on the Exchange by their ingredients.
    items.price_brews(&cat, &vendors);
    World { items, vendors, shops, cat }
}

impl World {
    /// (vendor, line price) for every shop listing `item`.
    fn listed(&self, item: &str) -> Vec<(String, u32)> {
        self.vendors.vendor_ids().into_iter().filter_map(|v| self.vendors.price(&v, item).map(|p| (v, p))).collect()
    }

    /// Living lines of `item`.
    fn lines(&self, item: &str) -> Vec<&super::stock::Line> {
        self.shops.lines.iter().filter(|((_, i), _)| i == item).map(|(_, l)| l).collect()
    }

    /// A unit's cheapest shop price at rest (every line at its target): `None` when no shop sells it.
    pub(super) fn rest_buy(&self, item: &str) -> Option<u32> {
        let living = self.lines(item).iter().map(|l| unit_price(l.base, l.target as f32, l.target, 1.0)).min();
        living.or_else(|| self.listed(item).into_iter().map(|(_, p)| p).min())
    }

    /// A unit's cheapest shop price with every line overstocked (`economy.price_min_mul`).
    fn floor_buy(&self, item: &str) -> Option<u32> {
        let living = self.lines(item).iter().map(|l| unit_price(l.base, l.target as f32 * STOCK_MAX_MUL.get(), l.target, 1.0)).min();
        living.or_else(|| self.listed(item).into_iter().map(|(_, p)| p).min())
    }

    /// What a shop pays for one unit at rest / sold out (`None`: no shop buys it; fixed lines: HL's sell price).
    fn sell(&self, item: &str, sold_out: bool) -> Option<u32> {
        let id = shared::inventory::base_item(item);
        if self.items.is_living(id) {
            let ls = self.lines(id);
            return ls.iter().map(|l| sellback(unit_price(l.base, if sold_out { 0.0 } else { l.target as f32 }, l.target, 1.0))).max();
        }
        self.items.sell_price(id)
    }
}

// ---------------------------------------------------------------------------
// 1. No shop loop
// ---------------------------------------------------------------------------

/// No unit is bought from one shop for less than another shop (or the same one) pays for it: living lines at the
/// extremes of their curve (sold out where a player sells, overstocked where they buy) under every market price
/// multiplier, fixed lines at HL's scaled sell price against the cheapest shop price.
#[test]
fn no_shop_loop() {
    let Some(db) = game_db() else {
        println!("no_shop_loop: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let mut checked = 0;
    let mut even: Vec<String> = vec![];
    let mut items: BTreeSet<String> = BTreeSet::new();
    for v in w.vendors.vendor_ids() {
        for l in w.vendors.lines(&v) {
            items.insert(l.item_id.clone());
        }
    }
    // Every market event's price multiplier (`quests::happenings::MarketEvent::stock_effects`; all are vendor "*").
    let muls = [1.0f32, 1.5];
    for item in &items {
        if w.items.is_living(item) {
            let ls = w.lines(item);
            for m in muls {
                let buy = ls.iter().map(|l| unit_price(l.base, l.target as f32 * STOCK_MAX_MUL.get(), l.target, m)).min().unwrap();
                let sell = ls.iter().map(|l| sellback(unit_price(l.base, 0.0, l.target, m))).max().unwrap();
                assert!(sell <= buy, "{item}: a sold-out shop pays {sell} g, an overstocked one sells at {buy} g (x{m})");
                if sell == buy && m == 1.0 {
                    even.push(format!("{item} {buy} g"));
                }
            }
            checked += 1;
        } else if let Some(sell) = w.items.sell_price(item) {
            let buy = w.listed(item).into_iter().map(|(_, p)| p).min().unwrap();
            assert!(sell < buy, "{item}: a shop pays {sell} g and sells it for {buy} g");
            checked += 1;
        }
    }
    // rc101: an Exceptional potion sells as its plain potion (never above it).
    for e in shared::inventory::EXCEPTIONAL {
        assert_eq!(w.sell(e.id, true), w.sell(shared::inventory::base_item(e.id), true), "{}", e.id);
    }
    println!("no_shop_loop: {checked} priced lines checked; break-even at the extremes (1 g floors): {}", even.join(", "));
}

/// Neither the poacher fence nor the night smuggler pays more for a unit than a shop just charged for it: every item
/// either buys that a shop sells, each shop line of it at every stock it can hold (1 unit to `economy.stock_max_mul`
/// × its target, the rest at rest) under every market event's price multiplier, one unit bought and sold at once at
/// the buyer's dearest (a washed Exchange median, or the fence's static escape rule; no heat). At normal stock the
/// pay is exactly what it was before the cap (`vivarium.fence.now_cap`,`contraband.smuggler.now_cap`), for every living
/// value and heat (the escape's 1.5 × the shop price was itself a loop at normal stock, and is capped too).
#[test]
fn no_fence_loop() {
    use crate::{contraband::buy_unit, economy::stock::resale_cap, vivarium::fence_unit};
    let Some(db) = game_db() else {
        println!("no_fence_loop: no HL data on this machine; skipped");
        return;
    };
    let mut w = world_of(&db);
    let mut shops = std::mem::take(&mut w.shops);
    let (ft, st) = (crate::vivarium::FENCE.get().0, contraband::SMUGGLER.get().0);
    let fenced = w.cat.byproducts().into_iter().filter(|i| !contraband::smuggler_only(i)).map(|i| (true, i.to_owned()));
    let smuggled = contraband::ITEMS.get().into_iter().map(|i| (false, i));
    let sold: Vec<(bool, String)> = fenced.chain(smuggled).filter(|(_, i)| w.vendors.sold_by_any(i)).collect();
    assert!(!sold.is_empty(), "some by-product or contraband is sold by a shop");
    // Pay before the cap at living value `v` (`None`: the fence's `OPENHL_FENCE_LIVING=0` rule) and heat `h`; after it.
    let before = |fence: bool, item: &str, v: Option<u32>, h: u32| {
        let shop = w.items.buy_price(item);
        if fence { fence_unit(shop, v) } else { buy_unit(&st, shop.max(1), v.unwrap_or(u32::MAX / 4), true, h) }
    };
    let after = |fence: bool, item: &str, v: Option<u32>, h: u32, shops: &ShopStock| {
        resale_cap(before(fence, item, v, h), w.vendors.cheapest_now(item, Some(shops)), if fence { ft.now_cap } else { st.now_cap })
    };
    let rest = |shops: &mut ShopStock, item: &str, mul: f32| {
        for ((_, i), l) in shops.lines.iter_mut() {
            if i == item {
                (l.stock, l.mul) = (l.target as f32, mul);
            }
        }
    };
    let dearest = Some(u32::MAX / 4);
    // Worst margin a unit (before the cap, after it) by buyer.
    let mut worst: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    let mut states = 0u32;
    let mut note = |k: &'static str, b: i64, a: i64| {
        let e = worst.entry(k).or_insert((i64::MIN, i64::MIN));
        *e = (e.0.max(b), e.1.max(a));
        states += 1;
    };
    for (fence, item) in &sold {
        let who = if *fence { "fence" } else { "smuggler" };
        // Normal stock: pay unchanged for every living value and heat.
        rest(&mut shops, item, 1.0);
        let shop = w.items.buy_price(item);
        let heats = if *fence { 0..1 } else { 0..st.lie_low_at };
        for h in heats {
            for v in (0..=shop * 2 + 2).map(Some) {
                assert_eq!(after(*fence, item, v, h, &shops), before(*fence, item, v, h), "{who}, {item} at normal stock, living {v:?}, heat {h}");
            }
        }
        println!("no_fence_loop: {who} {item}: shop {shop} g, cheapest now {:?} g, pays at most {} g at normal stock", w.vendors.cheapest_now(item, Some(&shops)), after(*fence, item, dearest, 0, &shops));
        // Every stock state and market event: buy one unit, sell it at once.
        let keys: Vec<(String, String)> = shops.lines.keys().filter(|(_, i)| i == item).cloned().collect();
        for m in [1.0f32, 1.5] {
            for k in &keys {
                let top = (shops.lines[k].target as f32 * STOCK_MAX_MUL.get()) as u32;
                for s in 1..=top {
                    rest(&mut shops, item, m);
                    shops.lines.get_mut(k).unwrap().stock = s as f32;
                    let cost = shops.lines[k].cost(1).unwrap() as i64;
                    for v in [dearest, None] {
                        if !*fence && v.is_none() {
                            continue;
                        }
                        let (b, a) = (before(*fence, item, v, 0) as i64 - cost, after(*fence, item, v, 0, &shops) as i64 - cost);
                        assert!(a <= 0, "{who}, {item}: bought at {} for {cost} g (stock {s}, x{m}) and sold for {a:+} g", k.0);
                        note(if !*fence { "smuggler" } else if v.is_some() { "fence" } else { "fence (OPENHL_FENCE_LIVING=0)" }, b, a);
                    }
                }
            }
        }
        // Lines with a fixed price.
        for (v, p) in w.listed(item).into_iter().filter(|(v, _)| !keys.iter().any(|k| k.0 == *v)) {
            rest(&mut shops, item, 1.0);
            let a = after(*fence, item, dearest, 0, &shops) as i64 - p as i64;
            assert!(a <= 0, "{who}, {item}: bought at {v} for {p} g and sold for {a:+} g");
            note(if *fence { "fence" } else { "smuggler" }, before(*fence, item, dearest, 0) as i64 - p as i64, a);
        }
        rest(&mut shops, item, 1.0);
    }
    drop(note);
    println!("no_fence_loop: {} items, {states} buy-then-sell states; worst margin a unit (before the cap, after): {worst:?}", sold.len());
}

// ---------------------------------------------------------------------------
// 2. Sources
// ---------------------------------------------------------------------------

/// Where a potion can be learned (empty: nowhere).
pub(super) fn recipe_routes(w: &World, potion: &str) -> Vec<String> {
    let p = &w.cat.potions[potion];
    let Some(card) = &p.recipe_item else { return vec!["known".into()] };
    let mut v = vec![];
    for y in 1..=7u8 {
        for k in shared::school::teaches(shared::school::Subject::Potions, y) {
            if let Some(r) = k.strip_prefix("Recipe:")
                && crate::school::lessons::potion_id(r) == potion
            {
                v.push(format!("Year {y} Potions"));
            }
        }
    }
    for a in crate::school::awards::AWARDS {
        if let Some(r) = a.learns.strip_prefix("Recipe:")
            && crate::school::lessons::potion_id(r) == potion
        {
            v.push(format!("award {}", a.id));
        }
    }
    for (vendor, price) in w.listed(card) {
        v.push(format!("{card} at {vendor} {price} g"));
    }
    v
}

/// Where an item comes from: shops, seeds, beasts (the Room), and HL's world types (nodes, enemies).
pub(super) fn sources(w: &World, item: &str) -> Vec<String> {
    let mut v: Vec<String> = w.listed(item).into_iter().map(|(vendor, p)| format!("{vendor} {p} g")).collect();
    for (seed, plant) in &w.cat.seeds {
        if w.cat.plants.get(plant).is_some_and(|p| p.product == item) {
            let sold = w.listed(seed).into_iter().map(|(_, p)| p).min();
            v.push(match sold {
                Some(p) => format!("{seed} {p} g"),
                None if crate::plots::SEED_HARVESTS.get().0.of(plant) > 1 => format!("{seed} (wild pick)"),
                None => format!("{seed} (Herbology master's wild pick)"),
            });
        }
    }
    if w.cat.creatures.values().any(|c| c.byproduct.as_deref() == Some(item)) {
        v.push("Vivarium beasts (the Room)".into());
    }
    match w.items.item_type(item).as_deref() {
        Some("Forageable") | Some("PlantByProduct") | Some("PlantUsable") => v.push("wild nodes".into()),
        Some("EnemyDrop") => v.push("enemy drops".into()),
        Some("Resource") => v.push("world deposits".into()),
        _ => {}
    }
    v
}

/// Every potion's ingredients have a source and every potion can be learned; prints the priced shop lines
/// nothing in the server uses.
#[test]
fn every_input_and_recipe_has_a_source() {
    let Some(db) = game_db() else {
        println!("every_input_and_recipe_has_a_source: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let mut potions: Vec<&String> = w.cat.potions.keys().collect();
    potions.sort();
    let mut inputs: BTreeSet<String> = BTreeSet::new();
    for id in &potions {
        let p = &w.cat.potions[*id];
        let routes = recipe_routes(&w, id);
        println!("{id}: learned by {}", routes.join(", "));
        assert!(!routes.is_empty(), "{id} can't be learned");
        for (i, _) in &p.ingredients {
            inputs.insert(i.clone());
        }
    }
    // rc102: the story cards stay off the shelves (a 2 g card would undo the lock).
    for card in ["Recipe_Edurus", "Recipe_FelixFelicis"] {
        assert!(w.listed(card).is_empty(), "{card} is sold: {:?}", w.listed(card));
    }
    for g in crate::plots::GENERATORS.get().0.0.values() {
        for (i, _) in &g.input {
            if !i.starts_with('@') && i != crate::plots::DUNG {
                inputs.insert(i.clone());
            }
        }
    }
    for i in crate::vivarium::FEED_ITEMS.get() {
        inputs.insert(i);
    }
    for i in &inputs {
        let s = sources(&w, i);
        println!("  input {i}: {}", if s.is_empty() { "NONE".into() } else { s.join(", ") });
    }
    let missing: Vec<&String> = inputs.iter().filter(|i| sources(&w, i).is_empty()).collect();
    // HL's `CreatureFeed` is no HL shop's and no drop's: the Vivarium falls back to Mallowsweet (`vivarium.feed_items`).
    assert!(missing.iter().all(|i| *i == "CreatureFeed"), "inputs with no source: {missing:?}");
    // Priced lines with no use here: not an ingredient, seed, consumable, gear, broom, recipe card, Floo, feed,
    // Fertiliser, Moonstone, commission good or (rc126) house project need.
    let mut board: BTreeSet<String> = commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.get()).into_iter().map(|r| r.1).collect();
    board.extend(crate::school::house::parse_projects(&crate::school::house::PROJECTS.get()).into_iter().flat_map(|p| p.needs.into_iter().map(|n| n.0)));
    let mut unused: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for v in w.vendors.vendor_ids() {
        for l in w.vendors.lines(&v) {
            let id = l.item_id.as_str();
            let ty = w.items.item_type(id).unwrap_or_default();
            let used = inputs.contains(id)
                || w.cat.seeds.contains_key(id)
                || shared::inventory::consumable(id).is_some()
                || w.items.is_gear(id)
                || board.contains(id)
                || matches!(ty.as_str(), "Broom" | "Recipe_Broom" | "Recipe_Potion" | "Recipe_Plant" | "Recipe_Transfig" | "Recipe_GearTrait" | "Recipe_Wand" | "GearAesthetic")
                || [shared::inventory::FLOO_POWDER_ID, crate::plots::FERTILISER, "Moonstone"].contains(&id);
            if !used {
                unused.entry(format!("{id} ({ty})")).or_default().push(format!("{v} {} g", l.price));
            }
        }
    }
    println!("priced lines nothing uses: {}", if unused.is_empty() { "none".into() } else { unused.iter().map(|(k, v)| format!("{k}: {}", v.join(", "))).collect::<Vec<_>>().join("; ") });
}

// ---------------------------------------------------------------------------
// 3. Craft margins
// ---------------------------------------------------------------------------

/// The daily buy-back's profit cap on a loop that turns `cost` galleons of shop goods into `pay` of buy-back:
/// only the full-price part (`economy.buyback_daily`) pays in full, then `economy.buyback_over_frac`.
fn buyback_profit(cost: f64, pay: f64) -> f64 {
    if pay <= 0.0 {
        return 0.0;
    }
    let full = super::BUYBACK_DAILY.get() as f64;
    let max = super::BUYBACK_DAILY_MAX.get() as f64;
    let over = super::BUYBACK_OVER_FRAC.get() as f64;
    // Units sold at full price, then at the fraction while it still beats the cost.
    let n_full = full / pay;
    let mut profit = n_full * (pay - cost);
    if pay * over > cost {
        profit += ((max - full) / (pay * over)) * (pay * over - cost);
    }
    profit.max(0.0)
}

/// Buy every ingredient → brew → sell back, per potion, at the shops' resting stock: a plain brew never makes
/// gold. Prints the table with the craft tiers' yields, the commission pay, the seeds, and the most a day's
/// buy-back lets any positive loop make.
#[test]
fn craft_margins() {
    let Some(db) = game_db() else {
        println!("craft_margins: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let mut potions: Vec<&String> = w.cat.potions.keys().collect();
    potions.sort();
    println!("| potion | ingredients at rest g | overstocked g | buy-back at rest g | sold out g | yield plain / P50 / master | commission (Sat., no history, capped) g | rest margin plain / master | buy-back day profit (master) |");
    println!("|---|---:|---:|---:|---:|---|---:|---|---:|");
    let mut bands = vec![];
    for id in potions {
        let p = &w.cat.potions[id];
        let rest: Option<u32> = p.ingredients.iter().map(|(i, q)| w.rest_buy(i).map(|g| g * q)).sum();
        let floor: Option<u32> = p.ingredients.iter().map(|(i, q)| w.floor_buy(i).map(|g| g * q)).sum();
        let (sr, so) = (w.sell(id, false), w.sell(id, true));
        let y = p.yield_qty.max(1) as f64;
        let p50 = y * (1.0 + crate::crafts::TIER_EXTRA_BOTTLE.get() as f64);
        let master = if crate::crafts::master_pair(id) { y.max(2.0) } else { p50 };
        let pay = commissions::capped(id, commissions::unit_pay(commissions::pay_basis(w.items.buy_price(id), None, id, 0), 1.0, true), Some(&w.shops));
        let margin = |yield_: f64| match (rest, sr) {
            (Some(c), Some(s)) => format!("{:+.0}", s as f64 * yield_ - c as f64),
            _ => "-".into(),
        };
        let day = match (rest, sr) {
            (Some(c), Some(s)) => format!("{:.0}", buyback_profit(c as f64 / master, s as f64)),
            _ => "-".into(),
        };
        let o = |v: Option<u32>| v.map_or("-".into(), |g| g.to_string());
        println!("| {id} | {} | {} | {} | {} | {y:.0} / {p50:.2} / {master:.0} | {pay} | {} / {} | {day} |", o(rest), o(floor), o(sr), o(so), margin(y), margin(master));
        // The gate: a plain brew of shop-bought ingredients sold back at rest loses gold.
        if let (Some(c), Some(s)) = (rest, sr) {
            assert!(s as f64 * y <= c as f64, "{id}: {c} g of ingredients brew {y} bottle(s) a shop buys back for {s} g each");
        }
        // rc107 (bug): the Exchange band's top covers a bottle's ingredients (Felix Felicis, HL price 0, was 1-8 g).
        if let Some(c) = rest {
            let (lo, hi) = super::exchange::band(w.items.exchange_base(id));
            let bottle = (c as f64 / y).ceil() as u32;
            bands.push(format!("| {id} | {} | {} | {lo}-{hi} | {c} | {bottle} |", w.items.buy_price(id), w.items.exchange_base(id)));
            assert!(hi >= bottle, "{id}: Exchange band {lo}-{hi} g under a bottle's {bottle} g of ingredients ({c} g a brew of {y})");
        }
    }
    println!("\n| potion | shop price g | Exchange base g | Exchange band g | ingredients a brew g | a bottle g |\n|---|---:|---:|---|---:|---:|\n{}", bands.join("\n"));
    println!("\n| seed | seed g (rest) | product | harvests x yield (H50 +1) | buy-back at rest a seed g (H50) | sold-out g a seed |");
    println!("|---|---:|---|---|---:|---:|");
    let mut seeds: Vec<(&String, &String)> = w.cat.seeds.iter().collect();
    seeds.sort();
    for (seed, plant) in seeds {
        let pl = &w.cat.plants[plant];
        let n = crate::plots::SEED_HARVESTS.get().0.of(plant);
        let (sr, so) = (w.sell(&pl.product, false).unwrap_or(0), w.sell(&pl.product, true).unwrap_or(0));
        let h50 = if pl.yield_planted > 1 { pl.yield_planted + 1 } else { pl.yield_planted };
        println!(
            "| {seed} | {} | {} | {n} x {} ({h50}) | {} ({}) | {} |",
            w.rest_buy(seed).map_or("not sold".into(), |g| g.to_string()),
            pl.product,
            pl.yield_planted,
            n * pl.yield_planted * sr,
            n * h50 * sr,
            n * pl.yield_planted * so
        );
    }
}

/// rc107 (`shops.recipe_year_gate`): on real data, the potion recipe cards the shops sell and the Year whose class
/// teaches each; with the gate on a Year 1 is refused every one of them and their class's Year buys it.
#[test]
fn recipe_card_years() {
    let Some(db) = game_db() else {
        println!("recipe_card_years: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let mut cards: BTreeSet<String> = BTreeSet::new();
    for v in w.vendors.vendor_ids() {
        for l in w.vendors.lines(&v) {
            if w.items.item_type(&l.item_id).as_deref() == Some("Recipe_Potion") {
                cards.insert(l.item_id.clone());
            }
        }
    }
    println!("| card | shop g | class Year | Year 1 with the gate on |\n|---|---:|---:|---|");
    for c in &cards {
        let year = crate::gathering::recipe_card_year(&w.cat, c);
        let y1 = crate::inventory::recipe_year_refusal(Some(&w.cat), c, Some(1), true);
        println!("| {c} | {} | {} | {} |", w.rest_buy(c).unwrap_or(0), year.map_or("-".into(), |y| y.to_string()), y1.as_deref().unwrap_or("sold"));
        assert_eq!(crate::inventory::recipe_year_refusal(Some(&w.cat), c, Some(1), false), None, "{c}: gate off sells to a Year 1");
        if let Some(y) = year {
            assert!(y == 1 || y1.is_some(), "{c}: refused below Year {y}");
            assert_eq!(crate::inventory::recipe_year_refusal(Some(&w.cat), c, Some(y), true), None, "{c}: Year {y} buys");
        }
    }
    assert!(cards.iter().filter(|c| crate::gathering::recipe_card_year(&w.cat, c).is_some_and(|y| y > 1)).count() >= 3, "the priced cards of later Years: {cards:?}");
}

// ---------------------------------------------------------------------------
// 4. Stage rates
// ---------------------------------------------------------------------------

/// The launch world as `sim_tiers` measures it (tiers and Exceptional potions on), `players` strong.
fn launch(players: usize, seed: u64, world_boss: u32, db: &std::path::Path) -> Out {
    let mut c = Cfg::new("audit", players, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.lore = true;
    c.crowd = crowd_share();
    c.dungeon = Some(dungeon_hours(Switches::ON));
    c.launch = true;
    c.years = (1, 7);
    c.board = COMMISSIONS_ROOM_CLOSED.get();
    c.sinks = true;
    c.tiers = true;
    c.exceptional = true;
    c.world_boss = world_boss;
    c.seed = seed;
    run(&c, db)
}

/// The player stages of the brief: new (Years 1-2), mid (3-4), late (6-7).
const STAGES: [(&str, u8, u8); 3] = [("new Y1-2", 1, 2), ("mid Y3-4", 3, 4), ("late Y6-7", 6, 7)];

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Priced things a student saves for (label, galleons, the Year it opens).
fn purchases(w: &World) -> Vec<(String, u32, u8)> {
    let mut v: Vec<(String, u32, u8)> = vec![];
    let gold = |id: &str| w.listed(id).into_iter().map(|(_, p)| p).min();
    for (id, y) in [("Recipe_Maxima", 1), ("Recipe_InvisibilityPotion", 1), ("Recipe_AMFillPotion", 1), ("Recipe_AutoDamagePotion", 1), ("BroomEmberDash", 1), ("Broom_Upgrade1", 1), ("Broom_Upgrade2", 1), ("Broom_Upgrade3", 1), ("Mandrake_Seed", 1), ("Fertiliser", 1)] {
        if let Some(p) = gold(id) {
            v.push((id.into(), p, y));
        }
    }
    let mut gear: Vec<u32> = w.vendors.gear_prices("AugustusHill", &w.items);
    gear.sort_unstable();
    if !gear.is_empty() {
        v.push(("Gladrags gear median".into(), gear[gear.len() / 2], 1));
        v.push(("Gladrags gear dearest".into(), gear[gear.len() - 1], 1));
    }
    let lic = crate::vivarium::LICENCE.get().0;
    v.push(("Beast-keeping licence (the Room)".into(), lic.gold, lic.min_year));
    v.push(("Market stall licence".into(), crate::worldloop::stalls::STALL_LICENCE.get(), crate::worldloop::stalls::STALL_MIN_YEAR.get() as u8));
    let titles = crate::sinks::titles();
    for (t, p) in titles.iter().take(1).chain(titles.iter().skip(1).last()) {
        v.push((format!("title {t}"), *p, 1));
    }
    if let Some(p) = crate::sinks::vault_tier_prices().first() {
        v.push(("vault tier 1".into(), *p, 1));
    }
    v
}

/// Spendable galleons a play-hour by stage and role in the launch world (60 players, 3 seeds, 28 days of 4 h), and
/// the play-hours to each priced thing (a new student: the one-time gold first). Measured by the contraband sim's
/// agents, so its assumptions hold (a fixed 146 g a day of tasks and happening goals, the dungeon hour by band).
#[test]
fn stage_rates() {
    let Some(db) = game_db() else {
        println!("stage_rates: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    for (label, wb) in [("world bosses off (default)", 0u32), ("world bosses on, 10 bundles a week", 10)] {
        let outs: Vec<Out> = (0..3).map(|s| launch(60, s, wb, &db)).collect();
        let ph = outs.iter().map(per_h).sum::<f64>() / outs.len() as f64;
        let ratio = outs.iter().map(|o| o.ratio()).sum::<f64>() / outs.len() as f64;
        println!("\nlaunch world, {label}: created {ph:.1} g a player-hour, 4-week created / destroyed {ratio:.3}");
        println!("| stage | all (median, p90) | Fighter | Brewer | Grower | Forager | n |");
        println!("|---|---:|---:|---:|---:|---:|---:|");
        let mut rates: HashMap<&str, f64> = HashMap::new();
        for (st, lo, hi) in STAGES {
            let rows: Vec<(Role, f64)> = outs.iter().flat_map(|o| o.spendable.iter().filter(|(y, _, _)| (lo..=hi).contains(y)).map(|(_, r, g)| (*r, *g))).collect();
            let mut all: Vec<f64> = rows.iter().map(|r| r.1).collect();
            let n = all.len();
            let med = median(&mut all);
            let p90 = all.get((n * 9) / 10).copied().unwrap_or(0.0);
            let by = |role: Role| {
                let mut v: Vec<f64> = rows.iter().filter(|r| r.0 == role).map(|r| r.1).collect();
                if v.is_empty() { "-".into() } else { format!("{:.1}", median(&mut v)) }
            };
            println!("| {st} | {med:.1} ({p90:.1}) | {} | {} | {} | {} | {n} |", by(Role::Fighter), by(Role::Brewer), by(Role::Grower), by(Role::Forager));
            rates.insert(st, med);
            assert!(n > 0 && med.is_finite(), "{st}: no students");
        }
        if wb == 0 {
            println!("\nPlay-hours to afford (median spendable rate; a new student counts its one-time gold, `sim_launch::one_time_gold`):");
            println!("| thing | g | new | mid | late |");
            println!("|---|---:|---:|---:|---:|");
            for (name, g, _) in purchases(&w) {
                let hours = |st: &str, new: bool| {
                    let r = rates[st].max(0.01);
                    // A new student: solve one_time_gold(h) + r h >= g by stepping.
                    if new {
                        let mut h = 0.0;
                        while h < 2000.0 && super::sim_launch::one_time_gold(h) + r * h < g as f64 {
                            h += 0.25;
                        }
                        format!("{h:.1}")
                    } else {
                        format!("{:.1}", g as f64 / r)
                    }
                };
                println!("| {name} | {g} | {} | {} | {} |", hours("new Y1-2", true), hours("mid Y3-4", false), hours("late Y6-7", false));
            }
            // rc123: the owner's lever (`quests.one_time_gold_scale`): a new student's purse, nothing spent.
            let r = rates["new Y1-2"];
            println!("\nA new student's purse by `quests.one_time_gold_scale` (150 g start + one-time gold + {r:.1} g/h spendable, nothing spent):");
            println!("| scale | 1 h | 3 h | 10 h | week 1 (28 h) | one-time total |");
            println!("|---:|---:|---:|---:|---:|---:|");
            let now = crate::quests::tuning::ONE_TIME_GOLD_SCALE.get();
            for s in [1.0f32, 0.5, 0.33, 0.25] {
                let at = |h: f64| super::sim_launch::one_time_gold_at(h, s) + r * h;
                let name = if s == now { format!("{s} (default)") } else { s.to_string() };
                println!("| {name} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} |", at(1.0), at(3.0), at(10.0), at(7.0 * DAY_H as f64), super::sim_launch::one_time_gold_at(1e9, s) - 150.0);
            }
        }
        assert!((1.0..=1.15).contains(&ratio), "created / destroyed {ratio:.3}");
    }
}

// ---------------------------------------------------------------------------
// 4b. Role flows (rc108)
// ---------------------------------------------------------------------------

/// rc108: where each role's galleons come from and go (ledger kinds, per bot-hour), and what each role's goods do
/// (units and galleons per bot-hour by path), in the launch world of [`stage_rates`] (60 players, 3 seeds).
fn print_role_flows(outs: &[Out]) {
    let mut gold: BTreeMap<(String, &str), BTreeMap<String, f64>> = BTreeMap::new();
    let mut bot_h: BTreeMap<(String, &str), f64> = BTreeMap::new();
    let mut items: BTreeMap<(String, String), BTreeMap<&str, (f64, f64)>> = BTreeMap::new();
    let mut role_h: BTreeMap<String, f64> = BTreeMap::new();
    let stage = |y: u8| STAGES.iter().find(|s| (s.1..=s.2).contains(&y)).map_or("Y5", |s| s.0);
    for o in outs {
        let h = DAY_H as f64 * o.days as f64;
        for ((r, y), n) in &o.flows.bots {
            *bot_h.entry((r.clone(), stage(*y))).or_default() += *n as f64 * h;
            *role_h.entry(r.clone()).or_default() += *n as f64 * h;
        }
        for ((r, y), kinds) in &o.flows.gold {
            let e = gold.entry((r.clone(), stage(*y))).or_default();
            for (k, g) in kinds {
                *e.entry(k.clone()).or_default() += *g as f64;
            }
        }
        for (k, paths) in &o.flows.items {
            let e = items.entry(k.clone()).or_default();
            for (p, (u, g)) in paths {
                let x = e.entry(*p).or_default();
                x.0 += *u as f64;
                x.1 += *g as f64;
            }
        }
    }
    let kinds: BTreeSet<String> = gold.values().flat_map(|m| m.keys().cloned()).collect();
    println!("\nrc108 role gold by ledger kind, g per bot-hour (exchange: net of buys and sales, a transfer)");
    println!("| role | stage | {} | net |", kinds.iter().cloned().collect::<Vec<_>>().join(" | "));
    println!("|---|---|{}---:|", "---:|".repeat(kinds.len()));
    for ((r, st), m) in &gold {
        let h = bot_h.get(&(r.clone(), *st)).copied().unwrap_or(1.0).max(1.0);
        let cells: Vec<String> = kinds.iter().map(|k| m.get(k).map_or("".into(), |g| format!("{:.1}", g / h))).collect();
        println!("| {r} | {st} | {} | {:.1} |", cells.join(" | "), m.values().sum::<f64>() / h);
    }
    const PATHS: [&str; 11] = ["made", "want", "used", "shop_buy", "ex_buy", "shop_sell", "ex_sell", "commission", "crowd", "held", "-"];
    println!("\nrc108 role goods, per bot-hour: units (galleons) by path; held: units at the end per bot");
    println!("| role | item | {} |", PATHS[..10].join(" | "));
    println!("|---|---|{}", "---:|".repeat(10));
    for ((r, it), m) in &items {
        let h = role_h.get(r).copied().unwrap_or(1.0).max(1.0);
        let bots = h / (DAY_H as f64 * outs[0].days as f64);
        let cells: Vec<String> = PATHS[..10]
            .iter()
            .map(|p| match m.get(p) {
                None => "".into(),
                Some((u, _)) if *p == "held" => format!("{:.0}", u / bots),
                Some((u, g)) if *g != 0.0 => format!("{:.2} ({:+.1})", u / h, g / h),
                Some((u, _)) => format!("{:.2}", u / h),
            })
            .collect();
        if cells.iter().all(|c| c.is_empty()) {
            continue;
        }
        println!("| {r} | {it} | {} |", cells.join(" | "));
    }
}

/// rc108: the prices each role's goods meet (shop at rest, buy-back at rest and sold out, Exchange band, the Room-closed
/// board's capped pay, a brew's ingredients at rest).
fn print_role_prices(w: &World) {
    println!("\n| item | shop at rest g | buy-back rest / sold out g | Exchange band g | board pay (Sat., capped) g | ingredients a bottle g |");
    println!("|---|---:|---|---|---:|---:|");
    let board: BTreeSet<String> = commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.get()).into_iter().map(|r| r.1).collect();
    let mut ids: Vec<String> = w.cat.potions.keys().cloned().collect();
    ids.sort();
    for i in ["Spider_Fang", "Wolf_Byproduct", "TrollMucus", "Dugbog_Pellet", "StenchOfTheDead", "LeechJuice", "HorklumpJuice", "LacewingFlies", "AshwinderEggs", "Dittany_Byproduct", "Fluxweed_Byproduct", "Shrivelfig_Byproduct", "Knotgrass_Byproduct", "LeapingToadstool_Byproduct", "Mallowsweet_Byproduct"] {
        ids.push(i.into());
    }
    for id in ids {
        let (lo, hi) = super::exchange::band(w.items.exchange_base(&id));
        let pay = if board.contains(&id) { commissions::capped(&id, commissions::unit_pay(commissions::pay_basis(w.items.buy_price(&id), None, &id, 0), 1.0, true), Some(&w.shops)).to_string() } else { "-".into() };
        let ingr = w.cat.potions.get(&id).and_then(|p| p.ingredients.iter().map(|(i, q)| w.rest_buy(i).map(|g| g * q)).sum::<Option<u32>>().map(|c| (c as f64 / p.yield_qty.max(1) as f64).ceil() as u32));
        let o = |v: Option<u32>| v.map_or("-".into(), |g| g.to_string());
        println!("| {id} | {} | {} / {} | {lo}-{hi} | {pay} | {} |", o(w.rest_buy(&id)), o(w.sell(&id, false)), o(w.sell(&id, true)), o(ingr));
    }
}

/// rc108: the role flows and the prices behind them (prints; asserts only that every role earned and spent).
#[test]
fn role_flows() {
    let Some(db) = game_db() else {
        println!("role_flows: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    print_role_prices(&w);
    let outs: Vec<Out> = (0..3).map(|s| launch(60, s, 0, &db)).collect();
    print_role_flows(&outs);
    for r in ["Fighter", "Brewer", "Grower", "Forager"] {
        assert!(outs.iter().any(|o| o.flows.gold.iter().any(|((role, _), m)| role == r && m.values().any(|g| *g != 0))), "{r} moved no gold");
    }
}

/// rc108: the launch world of [`launch`] with `f` applied to its config.
pub(super) fn launch_with(players: usize, seed: u64, db: &std::path::Path, f: &dyn Fn(&mut Cfg)) -> Out {
    let mut c = Cfg::new("audit", players, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.lore = true;
    c.crowd = crowd_share();
    c.dungeon = Some(dungeon_hours(Switches::ON));
    c.launch = true;
    c.years = (1, 7);
    c.board = COMMISSIONS_ROOM_CLOSED.get();
    c.sinks = true;
    c.tiers = true;
    c.exceptional = true;
    c.seed = seed;
    f(&mut c);
    run(&c, db)
}

/// rc108: median spendable galleons a play-hour by stage and role (the [`stage_rates`] table's rows).
fn stage_rows(outs: &[Out]) -> Vec<String> {
    STAGES
        .iter()
        .map(|(st, lo, hi)| {
            let rows: Vec<(Role, f64)> = outs.iter().flat_map(|o| o.spendable.iter().filter(|(y, _, _)| (*lo..=*hi).contains(y)).map(|(_, r, g)| (*r, *g))).collect();
            let by = |role: Role| {
                let mut v: Vec<f64> = rows.iter().filter(|r| r.0 == role).map(|r| r.1).collect();
                median(&mut v)
            };
            let mut all: Vec<f64> = rows.iter().map(|r| r.1).collect();
            format!("| {st} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |", median(&mut all), by(Role::Fighter), by(Role::Brewer), by(Role::Grower), by(Role::Forager))
        })
        .collect()
}

/// Role pass: the most one role's median spendable a play-hour may be of another's in a Year band ([`roles_stay_even`]).
/// e93a820 measured 2.98 / 2.31 / 2.46 (new / mid / late); the board spread over drops and forage 2.13 / 1.83 / 1.70
/// alone, up to 2.26 beside the suite's other tests (they move process-wide properties while it runs). Gap pass (the
/// curfew fine cap, fighters brewing their Maxima from their own fangs): 1.67 / 1.56 / 1.50 alone.
const ROLE_SPREAD: f64 = 2.0;
/// Gap pass: the most the forager's median may fall from Years 1-2 to Years 6-7 (it rose 35.7 -> 38.9 with
/// `school.curfew_fine_max`; 37.2 -> 39.8 with the fighters brewing too).
const FORAGER_FALL: f64 = 0.95;
/// e93a820's launch world created 58.6 g a player-hour (`stage_rates`, world bosses off).
const LAUNCH_GOLD_PH: f64 = 58.7;

/// Role pass: in the launch world of [`stage_rates`] (60 players, 3 seeds) no role's median spendable a play-hour is more
/// than [`ROLE_SPREAD`] x another's in a Year band, the forager's falls no more than [`FORAGER_FALL`] from Years 1-2 to
/// Years 6-7, and the world creates no more gold than before the board was spread.
#[test]
fn roles_stay_even() {
    let Some(db) = game_db() else {
        println!("roles_stay_even: no HL data on this machine; skipped");
        return;
    };
    let outs: Vec<Out> = (0..3).map(|s| launch(60, s, 0, &db)).collect();
    let medians = |lo: u8, hi: u8| {
        [Role::Fighter, Role::Brewer, Role::Grower, Role::Forager].map(|role| {
            let mut v: Vec<f64> = outs.iter().flat_map(|o| o.spendable.iter().filter(|(y, r, _)| (lo..=hi).contains(y) && *r == role).map(|t| t.2)).collect();
            median(&mut v)
        })
    };
    println!("| stage | all | Fighter | Brewer | Grower | Forager |\n|---|---:|---:|---:|---:|---:|\n{}", stage_rows(&outs).join("\n"));
    for (st, lo, hi) in STAGES {
        let m = medians(lo, hi);
        let (min, max) = (m.iter().copied().fold(f64::MAX, f64::min), m.iter().copied().fold(0.0, f64::max));
        assert!(min > 0.0 && max / min <= ROLE_SPREAD, "{st}: Fighter, Brewer, Grower, Forager {m:.1?} spread {:.2}", max / min);
    }
    let (new, late) = (medians(1, 2)[3], medians(6, 7)[3]);
    assert!(late >= new * FORAGER_FALL, "the forager falls with Year: {new:.1} -> {late:.1}");
    let ph = outs.iter().map(per_h).sum::<f64>() / outs.len() as f64;
    println!("created {ph:.2} g a player-hour");
    assert!(ph <= LAUNCH_GOLD_PH, "the launch world creates {ph:.1} g a player-hour");
}

/// rc108: the stage-by-role table at today's defaults and under each recommendation, with the gold created a
/// player-hour in the launch world (60 players, 3 seeds) and in the contraband gate's world (`contraband_sim_holds`:
/// the most of 20 / 60 / 150 players x 3 seeds against its 85 g limit). `ROLE_VARIANTS` (comma list of labels) runs
/// only those.
#[test]
#[ignore = "rc108 role tables (a minute in release): cargo test --release -p server role_income -- --ignored --nocapture"]
fn role_income() {
    let Some(db) = game_db() else {
        println!("role_income: no HL data on this machine; skipped");
        return;
    };
    let closed = COMMISSIONS_ROOM_CLOSED.get();
    let potions = format!("{closed},PercivalPippin:Edurus:5,PercivalPippin:InvisibilityPotion:2");
    let drops = format!("{closed},PercivalPippin:Spider_Fang:20,PercivalPippin:TrollMucus:10,PercivalPippin:Dugbog_Pellet:5,PercivalPippin:StenchOfTheDead:3");
    let all = format!("{potions},PercivalPippin:Spider_Fang:20,PercivalPippin:TrollMucus:10,PercivalPippin:Dugbog_Pellet:5,PercivalPippin:StenchOfTheDead:3");
    type Variant = (&'static str, Box<dyn Fn(&mut Cfg)>, Option<String>);
    let variants: Vec<Variant> = vec![
        ("defaults", Box::new(|_: &mut Cfg| {}), None),
        ("rc107 fighter (potions all 8 half-hours)", Box::new(|c: &mut Cfg| c.potion_runs = 8), None),
        ("plots.seed_harvests 2", Box::new(|c: &mut Cfg| c.seed_harvests = 2), None),
        ("shops.brew_cost_floor true", Box::new(|c: &mut Cfg| c.brew_cost_floor = true), None),
        ("board + Edurus 5, Invisibility 2", Box::new(|_: &mut Cfg| {}), Some(potions)),
        ("board + drops (fang 20, mucus 10, dugbog 5, stench 3)", Box::new(|_: &mut Cfg| {}), Some(drops)),
        ("board potions + drops", Box::new(|_: &mut Cfg| {}), Some(all.clone())),
        ("brew_cost_floor + board potions + drops", Box::new(|c: &mut Cfg| c.brew_cost_floor = true), Some(all)),
    ];
    let only: Vec<String> = std::env::var("ROLE_VARIANTS").map(|v| v.split(',').map(|s| s.trim().to_owned()).collect()).unwrap_or_default();
    let t = contraband::SMUGGLER.get().0;
    let mut summary = vec![];
    for (label, f, board) in &variants {
        if !only.is_empty() && !only.iter().any(|o| label.starts_with(o.as_str())) {
            continue;
        }
        let apply = |c: &mut Cfg| {
            f(c);
            if let Some(b) = board {
                c.board = b.clone();
            }
        };
        let outs: Vec<Out> = (0..3).map(|s| launch_with(60, s, &db, &apply)).collect();
        let ph = outs.iter().map(per_h).sum::<f64>() / outs.len() as f64;
        let ratio = outs.iter().map(|o| o.ratio()).sum::<f64>() / outs.len() as f64;
        // The contraband gate's world: its own board (the Room's), so only the config switches apply there.
        let mut gate = 0.0f64;
        for (players, seed) in [20usize, 60, 150].into_iter().flat_map(|p| (0..3u64).map(move |s| (p, s))) {
            let mut c = Cfg::new("defaults, rule B", players, true, Rule::NightOnly, t.clone());
            c.seed = seed;
            f(&mut c);
            if let Some(b) = board {
                // The board's extra rows on the gate's own (Room-open) board.
                let extra: Vec<&str> = b.split(',').skip(closed.split(',').count()).collect();
                if !extra.is_empty() {
                    c.board = format!("{},{}", c.board, extra.join(","));
                }
            }
            gate = gate.max(per_h(&run(&c, &db)));
        }
        println!("\n{label}: launch world created {ph:.1} g a player-hour (4 weeks {ratio:.3}); contraband gate world at most {gate:.1} (limit 85)");
        println!("| stage | all | Fighter | Brewer | Grower | Forager |\n|---|---:|---:|---:|---:|---:|\n{}", stage_rows(&outs).join("\n"));
        summary.push(format!("| {label} | {ph:.1} | {ratio:.3} | {gate:.1} |"));
    }
    println!("\n| variant | launch created g/player-h | 4-week ratio | contraband gate world, worst g/player-h (limit 85) |\n|---|---:|---:|---:|\n{}", summary.join("\n"));
}

// ---------------------------------------------------------------------------
// 5. Happenings
// ---------------------------------------------------------------------------

/// Goal rewards a joined player collects over `hours` of the rotation (`weights`: a tale's), every goal reached.
fn goal_gold(hours: f32, weights: Vec<(String, u32)>) -> (u32, u32) {
    goal_gold_capped(hours, weights, 0)
}

/// [`goal_gold`] under a `quests.happening_goal_daily_max` of `cap` (0: none), through the live code
/// (`happenings::settle_goal_rewards` on the economy's day book; the rotation's clock starts a UTC day).
fn goal_gold_capped(hours: f32, weights: Vec<(String, u32)>, cap: u32) -> (u32, u32) {
    use crate::quests::{happenings::Happenings, model::Ev};
    let mut daily = super::EconomyDaily::pinned(0);
    let mut h = Happenings { weights, ..Default::default() };
    let who = bevy::prelude::Entity::from_bits(7);
    let (every, len) = (crate::quests::tuning::HAPPENING_EVERY_S.get(), crate::quests::tuning::HAPPENING_LEN_S.get());
    let (mut goals, mut gold) = (0u32, 0u32);
    let mut t = 0.0f32;
    while t < hours * 3600.0 {
        h.tick(t, every, len, true, 0);
        if let Some(r) = h.current.as_ref().filter(|r| r.goal.is_some() && !r.paid) {
            // Kill the family until the goal (a poacher raid counts poachers).
            let family = match &r.kind {
                crate::quests::happenings::Kind::Incursion { family, .. } => family.to_string(),
                _ => "poacher".into(),
            };
            let kind = r.kind.clone();
            loop {
                let (_, reached) = h.on_event(who, &Ev::Defeat { family: family.clone(), enemy: String::new(), named: false, area: crate::quests::model::Area::Overland });
                if reached {
                    break;
                }
            }
            goals += 1;
            daily.pinned_day = Some((t / 86_400.0) as i64);
            gold += crate::quests::happenings::settle_goal_rewards(Some(&mut daily), None, 1, 1, &crate::quests::happenings::goal_rewards_for(&kind), cap)
                .iter()
                .filter_map(|r| if let crate::quests::model::Reward::Gold(g) = r { Some(*g) } else { None })
                .sum::<u32>();
        }
        t += 10.0;
    }
    (goals, gold)
}

/// The happening rotation's goal reward: galleons a player-hour when every incursion's goal is reached and they
/// made one kill in it, on the plain rotation and under each tale's heaviest act (no daily cap: the default).
/// rc107: also at `quests.happening_goal_daily_max` 2, over the 24-hour rotation, two days of it, and a
/// `DAY_H`-hour session of it.
#[test]
fn happening_gold() {
    let hours = 24.0;
    let (g, gold) = goal_gold(hours, vec![]);
    println!("happenings, plain rotation: {g} goals in {hours} h, {:.1} g a player-hour", gold as f32 / hours);
    assert!(gold > 0, "incursions pay their goal");
    let per = crate::quests::tuning::HAPPENING_GOAL_GOLD.get();
    println!("| goal cap | goals / gold in 24 h | g an hour, 24 h | goals / gold in 48 h | gold in a {DAY_H} h session | g an hour, {DAY_H} h session |");
    println!("|---:|---|---:|---|---:|---:|");
    for cap in [0u32, 2] {
        let (g24, gold24) = goal_gold_capped(24.0, vec![], cap);
        let (g48, gold48) = goal_gold_capped(48.0, vec![], cap);
        let (_, s) = goal_gold_capped(DAY_H, vec![], cap);
        println!("| {cap} | {g24} / {gold24} | {:.1} | {g48} / {gold48} | {s} | {:.1} |", gold24 as f32 / 24.0, s as f32 / DAY_H);
        if cap > 0 {
            assert_eq!(gold24, cap * per, "cap {cap}: {cap} goals' gold a day");
            assert_eq!(gold48, 2 * cap * per, "and again the next day");
        } else {
            assert_eq!(gold24, gold, "cap 0 is the plain rotation");
        }
    }
    let rot = crate::quests::happenings::Kind::rotation();
    let mut worst = (String::new(), 0.0f32);
    for tale in [crate::tale::TaleId::Ranrok, crate::tale::TaleId::Rookwood, crate::tale::TaleId::DragonPox] {
        for act in 1..=4u8 {
            let (g, gold) = goal_gold(hours, crate::tale::rotation_weights(tale, act, &rot));
            let r = gold as f32 / hours;
            println!("  tale {tale:?} act {act}: {g} goals, {r:.1} g a player-hour");
            if r > worst.1 {
                worst = (format!("{tale:?} act {act}"), r);
            }
        }
    }
    println!("happenings: most under a tale: {} at {:.1} g a player-hour", worst.0, worst.1);
}

/// rc114: goals reached and goal galleons one student collects over `hours` of the plain rotation when `players`
/// students each make `kills` kills of every incursion's family (taking turns, so all have joined after the first
/// round), under `quests.incursion_goal_per_player` `per_player` (0: the fixed goal) and
/// `quests.incursion_goal_gold_share` `share`, through the live code (`Happenings::on_event`, `goal_rewards_of`,
/// `settle_goal_rewards` at `quests.happening_goal_daily_max`). Incursions only (a raid pays no gold).
pub(super) fn group_goal_gold(hours: f32, players: u64, kills: u32, per_player: u32, share: f32) -> (u32, u32, u32) {
    use crate::quests::{happenings::*, model::Ev};
    let mut daily = super::EconomyDaily::pinned(0);
    let mut h = Happenings::default();
    let (every, len) = (crate::quests::tuning::HAPPENING_EVERY_S.get(), crate::quests::tuning::HAPPENING_LEN_S.get());
    let cap = crate::quests::tuning::HAPPENING_GOAL_DAILY_MAX.get();
    let (mut incursions, mut goals, mut gold) = (0u32, 0u32, 0u32);
    let mut t = 0.0f32;
    while t < hours * 3600.0 {
        let turn = h.turn;
        h.tick(t, every, len, true, 0);
        if h.turn != turn && let Some(r) = h.current.as_mut() {
            let Kind::Incursion { family, .. } = r.kind.clone() else {
                t += 10.0;
                continue;
            };
            r.scale_goal(per_player);
            incursions += 1;
            let ev = Ev::Defeat { family: family.to_string(), enemy: String::new(), named: false, area: crate::quests::model::Area::Overland };
            let mut reached = false;
            for _ in 0..kills {
                for p in 0..players {
                    reached |= h.on_event(bevy::prelude::Entity::from_bits(7 + p), &ev).1;
                }
            }
            if reached {
                goals += 1;
                daily.pinned_day = Some((t / 86_400.0) as i64);
                let r = h.current.as_ref().expect("running");
                gold += settle_goal_rewards(Some(&mut daily), None, 1, 1, &goal_rewards_of(r, share), cap)
                    .iter()
                    .filter_map(|r| if let crate::quests::model::Reward::Gold(g) = r { Some(*g) } else { None })
                    .sum::<u32>();
            }
        }
        t += 10.0;
    }
    (incursions, goals, gold)
}

/// rc114: incursion goals for a solo student, a party of 3 and a full group (8: 30 kills at the measured 4 a student)
/// before (the fixed 30-kill goal, the whole goal gold) and after (`quests.incursion_goal_per_player`,
/// `quests.incursion_goal_gold_share` at their defaults), at rc109's measured solo kill rate (4 in an incursion's
/// 10 minutes) and its low run (2). Prints the goal gold a player-hour and the quest line (tasks + a `DAY_H`-hour
/// session's goals) each gives the gates (`SIM_QUEST_DAILY`). Asserts the defaults: at 4 kills every group size
/// reaches every goal, earns the same goal gold an hour, and the line stays within the gates' line
/// (`sim::gate_quest_line`: 119 g; 146 before rc140).
#[test]
fn incursion_group_sizes() {
    let tasks = task_gold_a_day();
    let (pp, share) = (crate::quests::tuning::INCURSION_GOAL_PER_PLAYER.get(), crate::quests::tuning::INCURSION_GOAL_GOLD_SHARE.get());
    println!("| rule | kills a student | group | incursions / goals in {DAY_H} h | goal g a session | goal g a player-hour | quest line g a day | goals in 24 h | g a player-hour, 24 h |");
    println!("|---|---:|---:|---|---:|---:|---:|---:|---:|");
    let mut after = vec![];
    for (rule, per_player, sh) in [("before (fixed goal)", 0u32, 1.0f32), ("after (defaults)", pp, share)] {
        for kills in [4u32, 2] {
            for n in [1u64, 3, 8] {
                let (inc, goals, gold) = group_goal_gold(DAY_H, n, kills, per_player, sh);
                let (_, g24, gold24) = group_goal_gold(24.0, n, kills, per_player, sh);
                let line = tasks + gold as f64;
                println!("| {rule} | {kills} | {n} | {inc} / {goals} | {gold} | {:.1} | {line:.0} | {g24} | {:.1} |", gold as f32 / DAY_H, gold24 as f32 / 24.0);
                if per_player > 0 && kills == 4 {
                    assert_eq!(goals, inc, "{n} students at 4 kills each reach every goal");
                    after.push((n, gold, line));
                }
            }
        }
    }
    if pp > 0 {
        assert!(after.windows(2).all(|w| w[0].1 == w[1].1), "the same goal gold at every group size: {after:?}");
        let line = super::sim::gate_quest_line();
        assert!(after.iter().all(|a| a.2 <= line as f64 + 0.5), "inside the gates' quest line ({line} g): {after:?}");
    }
}

/// Galleons a student's day of tasks pays on average (the pools as offered: `quests.dailies` of the daily pool,
/// `quests.weeklies` of the weekly pool a seventh of a day; Year 1-7 eligible).
fn task_gold_a_day() -> f64 {
    let (cat, _) = crate::quests::content::build(None, &Default::default());
    let gold = |id: &String| cat.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let crate::quests::model::Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>()) as f64;
    let avg = |pool: &[String]| pool.iter().map(gold).sum::<f64>() / pool.len().max(1) as f64;
    avg(&cat.daily_pool) * crate::quests::tuning::DAILIES.get() as f64 + avg(&cat.weekly_pool) * crate::quests::tuning::WEEKLIES.get() as f64 / 7.0
}

/// The gates' quest line (`sim::gate_quest_line`, 119 g a day; 146 before rc140; `Cfg::quest_daily`) against the code: the task pools' average and the
/// happening goals (every goal reached, `happening_gold`) over a 4-hour session, and the launch world (20 players,
/// seed 0, `sim_tiers`' Exceptional world) run with that day instead. Prints; asserts only that the world runs.
#[test]
fn quest_line_against_the_gates() {
    let tasks = task_gold_a_day();
    let (_, goals) = goal_gold(24.0, vec![]);
    let goal_h = goals as f64 / 24.0;
    let day = tasks + goal_h * DAY_H as f64;
    println!("quest line: tasks {tasks:.1} g a day + happening goals {goal_h:.1} g an hour x {DAY_H} h = {day:.0} g a day (the gates assume {})", super::sim::gate_quest_line());
    let Some(db) = game_db() else {
        println!("quest_line_against_the_gates: no HL data on this machine; the world run is skipped");
        return;
    };
    let mut rows = vec![];
    // rc107: the day at `quests.happening_goal_daily_max` 2 (a session's goals, capped).
    let (_, capped) = goal_gold_capped(DAY_H, vec![], 2);
    let day_cap2 = tasks + capped as f64;
    println!("quest line at goal cap 2: tasks {tasks:.1} + goals {capped} = {day_cap2:.0} g a day");
    for (label, q) in [
        ("gates' line", super::sim::gate_quest_line()),
        ("tasks only", tasks.round() as u32),
        ("tasks + goals at cap 2", day_cap2.round() as u32),
        ("tasks + half the goals", (tasks + goal_h * DAY_H as f64 / 2.0).round() as u32),
        ("tasks + every goal", day.round() as u32),
    ] {
        let mut c = Cfg::new("audit-quests", 20, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
        c.lore = true;
        c.crowd = crowd_share();
        c.dungeon = Some(dungeon_hours(Switches::ON));
        c.launch = true;
        c.board = COMMISSIONS_ROOM_CLOSED.get();
        c.sinks = true;
        c.tiers = true;
        c.exceptional = true;
        c.quest_daily = q;
        let o = run(&c, &db);
        rows.push(format!("| {label} | {q} | {:.1} | {:.3} |", per_h(&o), o.ratio()));
        assert!(o.ratio() > 0.0);
    }
    println!("| quest line | g a day | created g a player-hour | 4-week created / destroyed |
|---|---:|---:|---:|
{}", rows.join("
"));
}

// ---------------------------------------------------------------------------
// 6. World bosses
// ---------------------------------------------------------------------------

/// A world boss's health per fighter by party size (`worldboss::scale`, progression §6.2): with personal loot
/// (no split) and equal damage a head, the time a kill takes each fighter.
#[test]
fn world_boss_party() {
    let body = 500.0; // HL troll (1000 HL hp, halved here); a dark wizard's 45 hits the `worldboss.hp_min` floor.
    let (solo, _) = crate::worldboss::scale(1, body);
    println!("| party | health x | damage x | kill time a head (solo = 1) |");
    println!("|---:|---:|---:|---:|");
    let mut last = f32::MAX;
    for n in [1u32, 2, 3, 5, 10] {
        let (h, d) = crate::worldboss::scale(n, body);
        let t = h / solo / n as f32;
        println!("| {n} | {h:.2} | {d:.2} | {t:.2} |");
        assert!(t <= last + 1e-6, "a bigger party never kills slower");
        last = t;
    }
}

// ---------------------------------------------------------------------------
// 7. Fight drops in the house projects (rc120)
// ---------------------------------------------------------------------------

/// rc120: every measured fight drop has a house-project row, the gold-free sink for the open world's surplus. A row
/// takes at most 50 fighter-hours (5 hunters at 2.5 h a week fill it in a term); the rc120 rows (Wolf, Dugbog) more
/// than 15 (15 hunters don't fill one in an hour). Donations pay house points, never gold. rc126: beast by-products
/// (kept beasts regrow them outside the Room since rc124) are the Loom project's only, never a fight drop's.
#[test]
fn fight_drops_feed_the_house_projects() {
    use crate::school::house::{HouseProject, PROJECTS, parse_projects, plan_donation};
    let projects = parse_projects(&PROJECTS.get());
    println!("| drop | project | units | per fighter-hour | fighter-hours |");
    println!("|---|---|---:|---:|---:|");
    for (item, rate) in super::sim_contraband::FIGHT_DROPS_H {
        let (p, need) = projects.iter().find_map(|p| p.needs.iter().find(|n| n.0 == item).map(|n| (p, n.1))).unwrap_or_else(|| panic!("{item}: no house project takes it"));
        let h = need as f32 / rate;
        println!("| {item} | {} | {need} | {rate} | {h:.1} |", p.id);
        assert!(h <= 50.0, "{item}: {h:.1} fighter-hours");
        if ["Wolf_Byproduct", "Dugbog_Pellet"].contains(&item) {
            assert!(h > 15.0, "{item}: {h:.1} fighter-hours");
        }
        // Units pay house points at the project's rate; the plan has no galleons to pay.
        let a = plan_donation(p, &HouseProject::default(), 1, 100, item, 5 * p.per_hp, 0).unwrap();
        assert_eq!((a.items, a.hp), (vec![(item.to_owned(), 5 * p.per_hp)], 5));
    }
    let Some(db) = game_db() else {
        println!("fight_drops_feed_the_house_projects: no HL data on this machine; HL item checks skipped");
        return;
    };
    let w = world_of(&db);
    for p in &projects {
        for n in &p.needs {
            let ty = w.items.item_type(&n.0);
            assert!(ty.is_some(), "{}: not an HL item", n.0);
            assert!(ty.as_deref() != Some("BeastByProduct") || p.id == "loom", "{}: a beast by-product outside the Loom's project", n.0);
        }
    }
}

// ---------------------------------------------------------------------------
// 8. Every resource has a use (rc126)
// ---------------------------------------------------------------------------

/// Every shopkeeper's order a launch server can post, as (shopkeeper, HL item): the board, the happenings', Lodgok's,
/// the Friday rush, the hamlet boards and the market events' own orders.
fn orders() -> Vec<(String, String)> {
    let mut orders: Vec<(String, String)> = commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.get()).into_iter().map(|r| (r.0, r.1)).collect();
    orders.extend(commissions::HAPPENING_ORDERS.get().split(',').filter_map(|e| {
        let mut f = e.trim().split(':').skip(1);
        Some((f.next()?.to_owned(), f.next()?.to_owned()))
    }));
    orders.extend(commissions::unrest_order().into_iter().chain(commissions::rush_order()).map(|r| (r.0, r.1)));
    orders.extend(commissions::parse_board(&commissions::HAMLET_ORDERS.get()).into_iter().map(|r| (r.0, r.1)));
    orders.extend(crate::quests::happenings::MarketEvent::ALL.iter().flat_map(|e| e.commissions()).map(|(v, i, _, _)| (v.to_owned(), i.to_owned())));
    orders
}

/// What a castle standing order takes, by order id (none while it is off).
pub(super) fn standing_orders() -> Vec<(&'static str, Vec<String>)> {
    crate::quests::requests::STANDINGS.iter().map(|s| s.props()).zip(crate::quests::requests::STANDINGS).filter(|((u, _, _), _)| *u > 0).map(|((_, _, items), s)| (s.id, items)).collect()
}

/// By-product pass: what the castle's standing orders take (none while they are off).
pub(super) fn standing_items() -> Vec<String> {
    standing_orders().into_iter().flat_map(|o| o.1).collect()
}

/// Every item the launch world asks players for outside a recipe: [`orders`], the house projects, the castle requests,
/// the standing order and the beast feed (the census checks each has a source).
pub(super) fn demanded() -> BTreeSet<String> {
    let mut d: BTreeSet<String> = orders().into_iter().map(|o| o.1).collect();
    d.extend(crate::school::house::parse_projects(&crate::school::house::PROJECTS.get()).into_iter().flat_map(|p| p.needs.into_iter().map(|n| n.0)));
    d.extend(crate::quests::requests::REQUESTS.iter().map(|r| r.item.to_owned()));
    d.extend(standing_items());
    d.extend(crate::vivarium::FEED_ITEMS.get());
    d
}

/// rc126: what the launch world (the Room of Requirement closed) does with `item` other than the NPC buy-back,
/// the poacher fence and the night smuggler: brewing, the house projects, the shopkeepers' orders ([`orders`]), the
/// castle requests, beast feed, throwing it in a fight, planting it.
pub(super) fn uses(w: &World, item: &str) -> Vec<String> {
    let mut v = vec![];
    let mut brews: Vec<&String> = w.cat.potions.iter().filter(|(_, p)| p.ingredients.iter().any(|(i, _)| i == item)).map(|(id, _)| id).collect();
    brews.sort();
    v.extend(brews.into_iter().map(|p| format!("brew {p}")));
    for p in crate::school::house::parse_projects(&crate::school::house::PROJECTS.get()) {
        if let Some(n) = p.needs.iter().find(|n| n.0 == item) {
            v.push(format!("project {} {}", p.id, n.1));
        }
    }
    let mut vendors: Vec<String> = orders().into_iter().filter(|o| o.1 == item).map(|o| o.0).collect();
    vendors.sort();
    vendors.dedup();
    v.extend(vendors.into_iter().map(|vendor| format!("order {vendor}")));
    for r in crate::quests::requests::REQUESTS.iter().filter(|r| r.item == item) {
        v.push(format!("request {}", r.id));
    }
    for (id, items) in standing_orders() {
        if items.iter().any(|i| i == item) {
            v.push(format!("standing order {id}"));
        }
    }
    if crate::vivarium::FEED_ITEMS.get().iter().any(|f| f == item) {
        v.push("beast feed".into());
    }
    if shared::inventory::consumable(item).is_some() {
        v.push("thrown in a fight".into());
    }
    if w.cat.seeds.contains_key(item) {
        v.push("planted".into());
    }
    v.dedup();
    v
}

/// rc126: where a raw material comes from in the launch world (empty: nowhere): shops, plots, HL's harvest nodes,
/// HL's enemy drops (`EnemyDefinition.Drop1..3`) and the wild beasts' by-products (`beasts::spec`'s species).
pub(super) fn launch_sources(w: &World, conn: &Connection, item: &str) -> Vec<String> {
    let mut v: Vec<String> = w.listed(item).into_iter().map(|(vendor, p)| format!("{vendor} {p} g")).collect();
    if w.cat.plants.values().any(|p| p.product == item) {
        v.push("grown".into());
    }
    // rc127: no `WoodResource*`: HL places none in its levels (the server's sweep has 0), so Timber has no source.
    let nodes = ["LeechJuice", "LacewingFlies", "Horklump", "AshwinderEgg", "LeapingToadstools", "StoneResourceA", "Mandrake"];
    if nodes.iter().filter_map(|c| shared::gathering::forage_for_class(c)).any(|f| f.item == item) || matches!(w.items.item_type(item).as_deref(), Some("Forageable" | "PlantByProduct" | "PlantUsable")) {
        v.push("wild nodes".into());
    }
    let drops: i64 = conn.query_row("SELECT COUNT(*) FROM EnemyDefinition WHERE Drop1 = ?1 OR Drop2 = ?1 OR Drop3 = ?1", [item], |r| r.get(0)).unwrap_or(0);
    if drops > 0 {
        v.push(format!("{drops} enemies"));
    }
    let mut kept: Vec<&String> = w.cat.creatures.iter().filter(|(sp, c)| crate::beasts::spec(sp).is_some() && c.byproduct.as_deref() == Some(item)).map(|(sp, _)| sp).collect();
    kept.sort();
    v.extend(kept.into_iter().map(|sp| format!("kept {sp}")));
    v
}

/// rc126 (no dead ends): every raw material a player can come by in the launch world (HL's forageables, plant
/// products, enemy drops, beast by-products, Moonstone, Timber, Fertiliser and the seeds) has at least one use
/// besides selling it to a shop. Prints the table of sources and uses.
#[test]
fn every_resource_has_a_use() {
    let Some(db) = game_db() else {
        println!("every_resource_has_a_use: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let types = ["Forageable", "PlantByProduct", "PlantUsable", "EnemyDrop", "BeastByProduct", "Resource", "SanctuaryItem"];
    let mut items: Vec<String> = conn
        .prepare(&format!("SELECT ItemID FROM ItemDefinition WHERE ItemType IN ({})", types.map(|t| format!("'{t}'")).join(",")))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .flatten()
        .collect();
    let mut seeds: Vec<String> = w.cat.seeds.keys().cloned().collect();
    seeds.sort();
    items.sort();
    items.extend(seeds);
    println!("| resource | sources | uses (not the buy-back) |\n|---|---|---|");
    let (mut dead, mut checked) = (vec![], 0);
    for i in &items {
        let s = launch_sources(&w, &conn, i);
        let u = uses(&w, i);
        println!("| {i} | {} | {} |", if s.is_empty() { "none (not obtainable)".into() } else { s.join(", ") }, if u.is_empty() { "NONE".into() } else { u.join(", ") });
        if s.is_empty() {
            continue;
        }
        checked += 1;
        if u.is_empty() {
            dead.push(i.clone());
        }
    }
    assert!(checked >= 30, "{checked} obtainable resources");
    assert!(dead.is_empty(), "obtainable with no use but the buy-back: {dead:?}");
}

// ---------------------------------------------------------------------------
// 9. Wolf hair sinks (rc127)
// ---------------------------------------------------------------------------

/// rc127: Wolf hair a player-hour in the launch world (`launch_with`), summed over roles: (made, brewed, board and
/// crowd orders, refined, buy-back, held at the end), and the gold created a player-hour.
fn wolf_rates(outs: &[Out]) -> ([f64; 6], f64) {
    item_rates(outs, "Wolf_Byproduct")
}

/// rc127: [`wolf_rates`] for any item.
pub(super) fn item_rates(outs: &[Out], item: &str) -> ([f64; 6], f64) {
    let mut v = [0.0f64; 6];
    let mut ph = 0.0;
    for o in outs {
        let h = o.players as f64 * DAY_H as f64 * o.days as f64;
        for ((_, it), paths) in &o.flows.items {
            if it != item {
                continue;
            }
            let u = |p: &str| paths.get(p).map_or(0.0, |x| x.0 as f64) / h;
            for (k, x) in [u("made"), u("used"), u("commission") + u("crowd"), u("refined"), u("shop_sell"), u("held")].into_iter().enumerate() {
                v[k] += x / outs.len() as f64;
            }
        }
        ph += per_h(o) / outs.len() as f64;
    }
    (v, ph)
}

/// rc127 (`plots.refiner_outside_room`, `combat.byproduct_drop_chance`): defaults leave the launch world's Wolf hair
/// as it was; the Refiner outside the closed Room eats the fighters' surplus (4 a run beyond the 10 they keep) and
/// the drop chance scales what they make, neither creating gold beyond the defaults' (20 players, one seed).
#[test]
fn wolf_hair_switches() {
    let Some(db) = game_db() else {
        println!("wolf_hair_switches: no HL data on this machine; skipped");
        return;
    };
    assert!(!crate::plots::REFINER_OUTSIDE_ROOM.get() && crate::combat::tuning::BYPRODUCT_DROP_CHANCE.get() == 1.0, "HL's world by default");
    let base = launch_with(20, 0, &db, &|_: &mut Cfg| {});
    let same = launch_with(20, 0, &db, &|c: &mut Cfg| {
        c.refiner = false;
        c.drop_chance = 1.0;
    });
    assert_eq!(base.created(), same.created(), "the defaults are the old world");
    let (b, b_ph) = wolf_rates(&[base]);
    let (r, r_ph) = wolf_rates(&[launch_with(20, 0, &db, &|c: &mut Cfg| c.refiner = true)]);
    let (h, h_ph) = wolf_rates(&[launch_with(20, 0, &db, &|c: &mut Cfg| c.drop_chance = 0.5)]);
    println!("wolf a player-hour (made, brewed, orders, refined, buy-back, held): defaults {b:.2?} {b_ph:.1} g; refiner {r:.2?} {r_ph:.1} g; drops 0.5 {h:.2?} {h_ph:.1} g");
    assert_eq!(b[3], 0.0, "no refiner by default");
    assert!(r[3] > 0.5 * r[0], "the Refiner eats most of the fighters' hair: {r:?}");
    assert!(r[5] < 0.25 * b[5], "the pile-up is gone: {r:?} vs {b:?}");
    assert!((h[0] / b[0] - 0.5).abs() < 0.05, "half the hair made: {h:?} vs {b:?}");
    assert!(r_ph <= b_ph + 1.0 && h_ph <= b_ph + 0.5, "no new gold: {b_ph:.1} -> {r_ph:.1}, {h_ph:.1}");
}

/// rc127: the table of the protocol (60 players, 3 seeds): Wolf hair supply against its sinks at the defaults, the
/// Refiner on, drop chance 0.5 and both, plus the house project's share (4 houses x `potions`' 1,000, one term in four).
#[test]
#[ignore = "rc127 table (minutes): cargo test -p server wolf_hair_table -- --ignored --nocapture"]
fn wolf_hair_table() {
    let Some(db) = game_db() else {
        println!("wolf_hair_table: no HL data on this machine; skipped");
        return;
    };
    let players = std::env::var("WOLF_PLAYERS").ok().and_then(|v| v.parse().ok()).unwrap_or(60usize);
    let project = 4.0 * 1000.0 / (players as f64 * DAY_H as f64 * 28.0 * 4.0);
    println!("| variant | made | brewed | orders | refined | project (bound) | buy-back | held at end | surplus (made - sinks) | Moonstone made / held | created g/player-h |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    type V = (&'static str, Box<dyn Fn(&mut Cfg)>);
    let variants: Vec<V> = vec![
        ("defaults", Box::new(|_: &mut Cfg| {})),
        ("refiner on", Box::new(|c: &mut Cfg| c.refiner = true)),
        ("drop chance 0.5", Box::new(|c: &mut Cfg| c.drop_chance = 0.5)),
        ("drop chance 0.25", Box::new(|c: &mut Cfg| c.drop_chance = 0.25)),
        ("drop chance 0.1", Box::new(|c: &mut Cfg| c.drop_chance = 0.1)),
        ("both", Box::new(|c: &mut Cfg| {
            c.refiner = true;
            c.drop_chance = 0.5;
        })),
    ];
    for (label, f) in &variants {
        let outs: Vec<Out> = (0..3).map(|s| launch_with(players, s, &db, f.as_ref())).collect();
        let (v, ph) = wolf_rates(&outs);
        let sinks = v[1] + v[2] + v[3] + project;
        let (m, _) = item_rates(&outs, crate::plots::MOONSTONE);
        println!("| {label} | {:.2} | {:.2} | {:.2} | {:.2} | {project:.2} | {:.2} | {:.2} | {:.2} | {:.2} / {:.2} | {ph:.1} |", v[0], v[1], v[2], v[3], v[4], v[5], v[0] - sinks, m[0], m[5]);
        // The other fight drops the chance scales too: (made, held at the end) a player-hour.
        let others: Vec<String> = super::sim_contraband::FIGHT_DROPS_H.iter().filter(|d| d.0 != "Wolf_Byproduct").map(|d| {
            let (o, _) = item_rates(&outs, d.0);
            format!("{} {:.2}/{:.2}", d.0, o[0], o[5])
        }).collect();
        println!("|   other drops (made/held) | {} |", others.join(", "));
    }
}

// ---------------------------------------------------------------------------
// 10. House-project sizes and the small server's Exchange (rc129)
// ---------------------------------------------------------------------------

/// rc129: kept-beast pens a student works in the launch world: the sims' keeper share (10 %, `mix`) × HL's free
/// pens (`vivarium.pens`; none can be added while the Room is closed).
fn pens_per_student() -> f64 {
    0.10 * crate::vivarium::PENS.get().0.free as f64
}

/// rc129: what one pen gives a day of `item` (a kept beast's HL by-product), collected every cycle of a `DAY_H`
/// session (HL's `ByproductProductionTimeSec` and count; shed hair falls each collection of the day). None: no
/// keepable beast gives it.
pub(super) fn pen_day(w: &World, item: &str) -> Option<f64> {
    let row = w.cat.creatures.iter().filter(|(sp, c)| crate::beasts::spec(sp).is_some() && c.byproduct.as_deref() == Some(item)).map(|(_, c)| c).next()?;
    let cycles = (DAY_H as f64 * 3600.0 / row.production_s.max(1) as f64).floor() as u32;
    let shed = crate::vivarium::SHED.get().0;
    Some((0..cycles).map(|k| if shed.sheds(item) { shed.yield_at(row.harvest_count, k) } else { row.harvest_count }).sum::<u32>() as f64)
}

/// rc129: the sim forager's half-hour (`sim_contraband::run`'s Overland pick), a unit's dedicated foraging.
const FORAGE_HALF_H: [(&str, u32); 5] = [("LeechJuice", 6), ("HorklumpJuice", 3), ("LacewingFlies", 2), ("AshwinderEggs", 1), ("Moonstone", 3)];

/// rc129: the work one unit of `item` takes when a student sets out to make it: (activity, hours a unit). Grown at
/// the greenhouse's one table (3 pots, HL's yield and growth time); fight drops at the measured fighter-hour
/// (`FIGHT_DROPS_H`); foraged at the sim forager's rate; a kept beast's by-product in one keeper's pens; a potion is
/// its ingredients' work (brewing itself takes seconds). Empty: shops only.
fn work(w: &World, item: &str) -> Vec<(&'static str, f64)> {
    if let Some(p) = w.cat.plants.values().find(|p| p.product == item && w.cat.seeds.values().any(|id| *id == p.id)) {
        return vec![("grow", 1.0 / (3.0 * p.yield_planted.max(1) as f64 * 3600.0 / p.growth_s.max(1) as f64))];
    }
    if let Some((_, r)) = super::sim_contraband::FIGHT_DROPS_H.iter().find(|d| d.0 == item) {
        return vec![("fight", 1.0 / *r as f64)];
    }
    if let Some((_, q)) = FORAGE_HALF_H.iter().find(|f| f.0 == item) {
        return vec![("forage", 0.5 / *q as f64)];
    }
    if let Some(per_pen) = pen_day(w, item) {
        let pens = crate::vivarium::PENS.get().0.free as f64;
        return vec![("keep", DAY_H as f64 / (per_pen * pens))];
    }
    if let Some(p) = w.cat.potions.get(item) {
        let parts: Vec<Vec<(&'static str, f64)>> = p.ingredients.iter().map(|(i, q)| work(w, i).into_iter().map(|(a, h)| (a, h * *q as f64 / p.yield_qty.max(1) as f64)).collect()).collect();
        if parts.iter().all(|v| !v.is_empty()) {
            return parts.concat();
        }
    }
    vec![]
}

/// rc129: one need's fill at a house of `h` active students a `DAY_H` session a day: (where from, free units a
/// player-hour, days from the house's own surplus, the shop's unit price, house-days of all its created gold to buy
/// it). The surplus is what the launch world makes less what it brews, delivers and refines (`item_rates`); a kept
/// beast's by-product is the house's pens on that species alone.
fn need_fill(w: &World, outs: &[Out], item: &str, units: u32, h: usize, gold_ph: f64) -> (String, f64, f64, Option<u32>, f64) {
    let house_h = h as f64 * DAY_H as f64;
    let price = w.rest_buy(item);
    let gold_days = price.map_or(f64::INFINITY, |p| units as f64 * p as f64 / (gold_ph * house_h));
    if let Some(per_pen) = pen_day(w, item) {
        let pens = pens_per_student() * h as f64;
        return ("kept beasts".into(), per_pen * pens_per_student() / DAY_H as f64, units as f64 / (per_pen * pens), price, gold_days);
    }
    let (v, _) = item_rates(outs, item);
    let free = v[0] - v[1] - v[2] - v[3];
    let own = if free > 0.0 { units as f64 / (free * house_h) } else { f64::INFINITY };
    (if v[0] > 0.0 { "made".into() } else { "not made in the sim".into() }, free, own, price, gold_days)
}

fn days(d: f64) -> String {
    if d.is_finite() { format!("{d:.1}") } else { "never".into() }
}

/// rc129: how many real days each `school.projects` row takes a house of 3, 10 and 30 active students (12, 40 and
/// 120 on the server, the launch world of `launch_with`, every student a 4-hour session a day). Three views:
/// - **own surplus**: what the house makes anyway and nothing else uses (the sim's flows); a project ends when its
///   slowest need does; the kept beasts' needs share the house's pens (10 % of students keep 4 beasts), so they add up;
/// - **cheapest mix**: each need from that surplus or bought at the shops with the house's created gold, whichever is
///   quicker (the gold adds up across what is bought);
/// - **dedicated work**: the player-hours of setting out to make it (`work`), every hour of the house on it.
/// Each shop line restocks its target a day (`stock::Line::restock`); "shop units a day" is that, every shop together.
/// rc130: each house size twice, as written and sized for `PROJECT_MEMBERS` (default 10) active members.
#[test]
#[ignore = "rc129 table (minutes): cargo test -p server project_fill_days -- --ignored --nocapture"]
fn project_fill_days() {
    use crate::school::house::{PROJECTS, parse_projects};
    let Some(db) = game_db() else {
        println!("project_fill_days: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let projects = parse_projects(&PROJECTS.get());
    // rc130: also sized for `PROJECT_MEMBERS` active members (`school.project_members`; default 10 here).
    let sized_for: u32 = std::env::var("PROJECT_MEMBERS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10);
    println!("| project | dedicated work (player-hours, by activity) | shop-only gold |
|---|---|---:|");
    for p in &projects {
        let (total, by, gold) = dedicated_work(&w, p);
        println!("| {} | {total:.0} ({}) | {gold} |", p.id, by.iter().map(|(a, h)| format!("{a} {h:.1}")).collect::<Vec<_>>().join(", "));
    }
    let sizes: Vec<usize> = std::env::var("HOUSE_SIZES").ok().map(|v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect()).unwrap_or(vec![3, 10, 30]);
    let mut summary = vec![];
    for h in sizes {
        let n = 4 * h;
        let seeds = if n >= 100 { 1 } else { 2 };
        let outs: Vec<Out> = (0..seeds).map(|s| launch_with(n, s, &db, &|_: &mut Cfg| {})).collect();
        let gold_ph = outs.iter().map(per_h).sum::<f64>() / outs.len() as f64;
        let house_h = h as f64 * DAY_H as f64;
        for sized in [0, sized_for] {
            let label = if sized == 0 { "as written".to_owned() } else { format!("sized for {sized}") };
            println!("
### house of {h} ({n} students, {seeds} seed(s)), {label}: {gold_ph:.1} g created a player-hour, {:.0} g a house-day", gold_ph * house_h);
            println!("| project | need | units | source | free a player-hour | days (own) | shop g | house-days of gold | shop units a day |
|---|---|---:|---|---:|---:|---:|---:|---:|");
            for p in projects.iter().map(|p| p.scaled(Some(h as u32), sized)) {
                let (own, fill) = fill_days(&w, &outs, &p, h, gold_ph);
                let work_days = dedicated_work(&w, &p).0 / house_h;
                println!("| **{}** | **own surplus {}** | | | | | | **cheapest mix {}** | **dedicated {:.1}** |", p.id, days(own), days(fill), work_days);
                summary.push((h, p.id.clone(), sized, days(own), days(fill), work_days));
            }
        }
    }
    println!("
| house | project | days: own surplus | days: cheapest mix | days: every hour on it | sized for {sized_for}: own | cheapest | every hour |
|---:|---|---:|---:|---:|---:|---:|---:|");
    for s in summary.iter().filter(|s| s.2 == 0) {
        let Some(z) = summary.iter().find(|z| z.0 == s.0 && z.1 == s.1 && z.2 != 0) else { continue };
        println!("| {} | {} | {} | {} | {:.1} | {} | {} | {:.1} |", s.0, s.1, s.3, s.4, s.5, z.3, z.4, z.5);
    }
}

/// rc129: a project's dedicated work: (player-hours, by activity, gold of what only the shops sell).
fn dedicated_work(w: &World, p: &crate::school::house::ProjectDef) -> (f64, BTreeMap<&'static str, f64>, u32) {
    let mut by: BTreeMap<&str, f64> = BTreeMap::new();
    let mut gold = 0u32;
    for (item, units) in &p.needs {
        let wk = work(w, item);
        if wk.is_empty() {
            gold += units * w.rest_buy(item).unwrap_or(0);
        }
        // Only the fight drops overlap (one fighter-hour yields them all); grow, forage and keep work one product
        // at a time (pots, a node's item, a pen's beast).
        let mut mine: BTreeMap<&str, f64> = BTreeMap::new();
        for (a, hu) in wk {
            *mine.entry(a).or_default() += hu * *units as f64;
        }
        for (a, hh) in mine {
            let e = by.entry(a).or_default();
            *e = if a == "fight" { e.max(hh) } else { *e + hh };
        }
    }
    (by.values().sum(), by, gold)
}

/// rc129: a project's (days from the house's own surplus, days of the cheapest mix) at a house of `h`, printing a
/// row a need.
fn fill_days(w: &World, outs: &[Out], p: &crate::school::house::ProjectDef, h: usize, gold_ph: f64) -> (f64, f64) {
    let (mut own_worst, mut beast_days, mut beast_gold, mut mixed, mut bought) = (0f64, 0f64, 0f64, 0f64, 0f64);
    for (item, units) in &p.needs {
        let (src, free, own, price, gold) = need_fill(w, outs, item, *units, h, gold_ph);
        let shelf: u32 = w.lines(item).iter().map(|l| l.target).sum();
        println!("| {} | {item} | {units} | {src} | {free:.2} | {} | {} | {} | {shelf} |", p.id, days(own), price.map_or("-".into(), |p| p.to_string()), days(gold));
        if src == "kept beasts" {
            beast_days += own;
            beast_gold += gold;
        } else {
            own_worst = own_worst.max(own);
            if own <= gold { mixed = mixed.max(own) } else { bought += gold }
        }
    }
    if beast_days > 0.0 {
        println!("| {} | (kept beasts together) | | the house's pens | | {} | | {} | |", p.id, days(beast_days), days(beast_gold));
        if beast_days <= beast_gold { mixed = mixed.max(beast_days) } else { bought += beast_gold }
    }
    // (Need by need the quicker way is a greedy pick: never worse than the surplus alone.)
    (own_worst.max(beast_days), mixed.max(bought).min(own_worst.max(beast_days)))
}

/// rc129: a small server's roster: every student honest, rc123's roles in turn (grower, brewer, fighter, forager).
fn small_roster(n: usize) -> Vec<Role> {
    const CYCLE: [Role; 6] = [Role::Grower, Role::Brewer, Role::Fighter, Role::Forager, Role::Fighter, Role::Brewer];
    (0..n).map(|i| CYCLE[i % CYCLE.len()]).collect()
}

/// rc129: [`launch_with`] on a small server (`small_roster`) with the Exchange's reference `rule` (None: the properties).
fn small_server(n: usize, seed: u64, db: &std::path::Path, rule: Option<super::exchange::RefRule>) -> Out {
    launch_with(n, seed, db, &|c: &mut Cfg| {
        c.roster = Some(small_roster(n));
        c.ref_rule = rule;
    })
}

/// rc129: units of every item a run's students bought on the Exchange / from the shops, sold on the Exchange / to
/// the shops' buy-back, and the gold of each.
fn trade_split(outs: &[Out]) -> [(f64, f64); 4] {
    let mut v = [(0.0f64, 0.0f64); 4];
    for o in outs {
        for ((_, item), paths) in &o.flows.items {
            if item.starts_with('(') {
                continue;
            }
            for (k, p) in ["ex_buy", "shop_buy", "ex_sell", "shop_sell"].iter().enumerate() {
                if let Some((u, g)) = paths.get(p) {
                    v[k].0 += *u as f64 / outs.len() as f64;
                    v[k].1 += g.abs() as f64 / outs.len() as f64;
                }
            }
        }
    }
    v
}

/// rc129: the defaults' Exchange rule is the old one (`exchange.median_min_trades` 20, `exchange.reference_hold` 0),
/// and a held reference on a 2-student server creates no gold the old rule doesn't.
#[test]
fn small_server_reference_rule() {
    use super::exchange::{REFERENCE_HOLD, RefRule};
    assert_eq!(REFERENCE_HOLD.get(), 0.0, "unbounded by default");
    let Some(db) = game_db() else {
        println!("small_server_reference_rule: no HL data on this machine; skipped");
        return;
    };
    let base = small_server(2, 0, &db, None);
    let same = small_server(2, 0, &db, Some(RefRule::from_props()));
    assert_eq!((base.created(), base.fills.len()), (same.created(), same.fills.len()), "the properties' rule");
    let held = small_server(2, 0, &db, Some(RefRule { min_trades: 5, hold: 2.0 }));
    assert!(held.created() <= base.created() + base.created() / 50, "no new gold: {} -> {}", base.created(), held.created());
}

/// rc129: does the Exchange float on a small server? For 2, 5, 10 and 20 regular students (`small_roster`, 3 seeds,
/// 28 days): the items traded, the fills a week, the days any item had 3 / 5 / 10 / 20 trades in 7 days (20 floats
/// the reference, 5 the commission board's and the fence's living value), and how much of what students bought came
/// from each other rather than the shops. Then the cost of a two-account wash at each threshold.
#[test]
#[ignore = "rc129 table (minutes): cargo test -p server small_server_exchange -- --ignored --nocapture"]
fn small_server_exchange() {
    use super::sim_contraband::{EX_ANY, EX_AT};
    use shared::exchange::{listing_fee, tax};
    let Some(db) = game_db() else {
        println!("small_server_exchange: no HL data on this machine; skipped");
        return;
    };
    let sizes: Vec<usize> = std::env::var("SMALL_SIZES").ok().map(|v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect()).unwrap_or(vec![2, 5, 10, 20]);
    let rule = std::env::var("SMALL_RULE").ok().and_then(|v| {
        let (t, h) = v.split_once(':')?;
        Some(super::exchange::RefRule { min_trades: t.parse().ok()?, hold: h.parse().ok()? })
    });
    println!("rule: {rule:?} (None: the properties)");
    println!("| students | items traded | fills a week | buyer-seller pairs | best item: most trades in 7 d | days any item had >=3 / >=5 / >=10 / >=20 | days floated | bought from players (units, gold) | sold to players vs buy-back (units) | created g/ph |");
    println!("|---:|---:|---:|---:|---|---|---:|---|---|---:|");
    let mut detail = vec![];
    for n in sizes {
        let outs: Vec<Out> = (0..3).map(|s| small_server(n, s, &db, rule)).collect();
        let k = outs.len() as f64;
        let days = outs[0].days as f64;
        let traded = outs.iter().map(|o| o.ex_days.keys().filter(|i| i.as_str() != EX_ANY).count()).sum::<usize>() as f64 / k;
        let fills = outs.iter().map(|o| o.fills.len()).sum::<usize>() as f64 / k / (days / 7.0);
        let pairs = outs.iter().map(|o| o.fills.iter().collect::<BTreeSet<_>>().len()).sum::<usize>() as f64 / k;
        let any: Vec<f64> = (0..EX_AT.len()).map(|j| outs.iter().map(|o| o.ex_days.get(EX_ANY).map_or(0, |e| e.at[j])).sum::<u32>() as f64 / k).collect();
        let floated = outs.iter().map(|o| o.ex_days.get(EX_ANY).map_or(0, |e| e.floated)).sum::<u32>() as f64 / k;
        let mut best: Vec<(usize, String)> = outs[0].ex_days.iter().filter(|(i, _)| i.as_str() != EX_ANY).map(|(i, e)| (e.max7, i.clone())).collect();
        best.sort_by(|a, b| b.cmp(a));
        let t = trade_split(&outs);
        let share = |a: (f64, f64), b: (f64, f64)| (100.0 * a.0 / (a.0 + b.0).max(1e-9), 100.0 * a.1 / (a.1 + b.1).max(1e-9));
        let (bu, bg) = share(t[0], t[1]);
        let created = outs.iter().map(per_h).sum::<f64>() / k;
        println!(
            "| {n} | {traded:.1} | {fills:.1} | {pairs:.1} | {} {} | {:.1} / {:.1} / {:.1} / {:.1} of {days} | {floated:.1} | {bu:.0} % / {bg:.0} % | {:.0} vs {:.0} | {created:.1} |",
            best.first().map_or("-", |b| b.1.as_str()),
            best.first().map_or(0, |b| b.0),
            any[0], any[1], any[2], any[3],
            t[2].0 / days,
            t[3].0 / days
        );
        // Per item (seed 0): the most trades in 7 days and the days at each count.
        let mut rows: Vec<(usize, String)> = outs[0].ex_days.iter().filter(|(i, _)| i.as_str() != EX_ANY).map(|(i, e)| (e.max7, format!("| {n} | {i} | {} | {} | {} | {} | {} | {} |", e.max7, e.at[0], e.at[1], e.at[2], e.at[3], e.floated))).collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        detail.extend(rows.into_iter().take(8).map(|r| r.1));
        // What each role bought from players (units a day).
        let mut roles: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        for o in &outs {
            for ((role, _), paths) in &o.flows.items {
                let e = roles.entry(role.clone()).or_default();
                e.0 += paths.get("ex_buy").map_or(0.0, |x| x.0 as f64) / k / days;
                e.1 += paths.get("shop_buy").map_or(0.0, |x| x.0 as f64) / k / days;
            }
        }
        println!("|   by role (units a day from players / shops) | {} |", roles.iter().map(|(r, (a, b))| format!("{r} {a:.1}/{b:.1}")).collect::<Vec<_>>().join(", "));
    }
    println!("\n| students | item (seed 0) | most trades in 7 d | days >=3 | >=5 | >=10 | >=20 | floated |\n|---:|---|---:|---:|---:|---:|---:|---:|");
    for r in detail {
        println!("{r}");
    }
    // A two-account wash: one-unit fills (the cheapest way to count trades), both sides' listing fee and the tax.
    println!("\n| wash (Dittany, shop 20 g) | price | per fill | at 20 trades | at 5 trades | the reference it buys |\n|---|---:|---:|---:|---:|---|");
    for (label, p) in [("push up (4 x)", 80u32), ("push down (1/4 x)", 5), ("at the shop price", 20)] {
        let per = 2 * listing_fee(1, p) + tax(p, super::exchange::TAX_PERMILLE.get());
        let held = super::exchange::RefRule { min_trades: 5, hold: 2.0 }.held(p, 20);
        println!("| {label} | {p} | {per} | {} | {} | {p} unbounded; {held} held at 2 |", 20 * per, 5 * per);
    }
}

/// rc154 (`scratch\notes\rc154-trade-protocol.md`): rc152's pair on a server of two: a Year 1 grower and a Year 4
/// brewer in the launch world (`launch_with`, 28 days of `DAY_H` hours, 3 seeds), the board as the server posts it with
/// rc153's brew demand off and on. Per student: income a play-hour by source, what share came from the other student
/// (Exchange sales; the sim has no stall or trade window) and what from NPCs, with and without the daily quest line
/// (`Cfg::quest_daily`, the same for every student), and the board days that asked for a Year 2-4 potion.
#[test]
#[ignore = "rc154 table: cargo test --release -p server two_student_income -- --ignored --nocapture"]
fn two_student_income() {
    let Some(db) = game_db() else {
        println!("two_student_income: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("TWO_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    println!("| demand | quests | student | income g/h | from the other student g/h (share) | NPC g/h: by kind | spendable g/h | Y2-4 potion units delivered / sold to the other |");
    println!("|---|---|---|---:|---|---|---:|---|");
    for demand in [false, true] {
        for quests in [true, false] {
            let outs: Vec<Out> = (0..seeds)
                .map(|seed| {
                    launch_with(2, seed, &db, &|c: &mut Cfg| {
                        c.roster = Some(vec![Role::Grower, Role::Brewer]);
                        c.years_of = Some(vec![1, 4]);
                        c.brew_demand = Some(demand);
                        if !quests {
                            c.quest_daily = 0;
                        }
                    })
                })
                .collect();
            let k = outs.len() as f64;
            let hours = DAY_H as f64 * outs[0].days as f64;
            for (role, year) in [(Role::Grower, 1u8), (Role::Brewer, 4u8)] {
                let r = format!("{role:?}");
                let mut kinds: BTreeMap<String, f64> = BTreeMap::new();
                for o in &outs {
                    for (kind, g) in o.flows.gold.get(&(r.clone(), year)).into_iter().flatten() {
                        if *g > 0 && !super::ledger::is_transfer(kind) {
                            *kinds.entry(kind.clone()).or_default() += *g as f64 / k / hours;
                        }
                    }
                }
                let path = |p: &str, items: &dyn Fn(&str) -> bool| -> (f64, f64) {
                    let mut v = (0.0, 0.0);
                    for o in &outs {
                        for ((role2, it), paths) in &o.flows.items {
                            if role2 == &r && items(it) && let Some((u, g)) = paths.get(p) {
                                v.0 += *u as f64 / k;
                                v.1 += *g as f64 / k;
                            }
                        }
                    }
                    v
                };
                let players = path("ex_sell", &|_| true).1 / hours;
                let npc: f64 = kinds.values().sum();
                let spend = outs.iter().flat_map(|o| o.spendable.iter().filter(|(y, ro, _)| *y == year && *ro == role).map(|t| t.2)).sum::<f64>() / k;
                let brew = |i: &str| crate::quests::commissions::mid_year_brew(i);
                let delivered = path("commission", &brew).0;
                let sold = path("ex_sell", &brew).0;
                println!(
                    "| {} | {} | Year {year} {r} | {:.1} | {players:.1} ({:.0} %) | {npc:.1}: {} | {spend:.1} | {delivered:.0} / {sold:.0} |",
                    if demand { "on" } else { "off" },
                    if quests { "yes" } else { "no" },
                    npc + players,
                    100.0 * players / (npc + players).max(1e-9),
                    kinds.iter().map(|(kd, g)| format!("{kd} {g:.1}")).collect::<Vec<_>>().join(", ")
                );
            }
            let days = outs.iter().map(|o| o.brew_days).sum::<u32>() as f64 / k;
            println!("|   | board days asking for a Year 2-4 potion | {days:.1} of {} |  |  |  |  |  |", outs[0].days);
        }
    }
}

/// rc131 (`scratch\notes\rc131-wash-protocol.md`): what a two-account wash buys at the payouts that price from an item's
/// living value. Per item: the unit pay with no trade history and after five one-unit trades at the shop price, today
/// (`economy.traded_pay_rises` true) and with it false, and the wash's cost (one 5-unit bid, five 1-unit asks, the tax).
/// Then a day's commission board at 8 / 40 / 120 active hours, both ways.
#[test]
#[ignore = "rc131 table: cargo test -p server wash_pay_gain -- --ignored --nocapture"]
fn wash_pay_gain() {
    use super::{exchange::Market, living_value_with};
    use crate::{
        contraband::{SMUGGLER, buy_unit, sell_unit},
        quests::commissions::{COMMISSION_MIN_TRADES, COMMISSION_NO_HISTORY_FRAC, HAPPENING_ORDERS, account_daily_cap, account_share, board_budget_for, board_spec, budget_for, cap_rows, crowd_share, parse_board, plan, reserve_board_for, scale_board, unit_pay},
        vivarium::{FENCE, fence_unit},
    };
    use shared::exchange::{listing_fee, tax};
    let Some(db) = game_db() else {
        println!("wash_pay_gain: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);
    let now = 1_800_000_000i64;
    let tax_pm = super::exchange::TAX_PERMILLE.get();
    let cost = |p: u32| listing_fee(5, p) + 5 * listing_fee(1, p) + 5 * tax(p, tax_pm);
    let fresh = || {
        let mut m = Market::default();
        m.load(vec![], vec![]);
        m
    };
    let washed = |item: &str, p: u32| {
        let mut m = fresh();
        for k in 0..5 {
            m.note_trade_for_test(item, p, 1, now - 60 * (k + 1));
        }
        m
    };
    let (ft, st) = (FENCE.get().0, SMUGGLER.get().0);
    let (cm, cf) = (COMMISSION_MIN_TRADES.get(), COMMISSION_NO_HISTORY_FRAC.get());
    let comm = |m: &Market, i: &str, rises: bool| commissions::capped(i, unit_pay(living_value_with(Some(m), i, w.items.buy_price(i), now, cm, cf, rises), 1.0, false), Some(&w.shops));
    let fence = |m: &Market, i: &str, rises: bool| {
        let shop = w.items.buy_price(i);
        fence_unit(shop, Some(living_value_with(Some(m), i, shop, now, ft.min_trades, ft.no_history_frac, rises)))
    };
    let smug = |m: &Market, i: &str, rises: bool| {
        let base = w.items.buy_price(i).max(1);
        let lb = living_value_with(Some(m), i, base, now, st.min_trades, st.no_history_frac, rises);
        let ls = living_value_with(Some(m), i, base, now, st.min_trades, 1.0, rises);
        buy_unit(&st, base, lb, w.vendors.sold_by_any(i), 0).min(sell_unit(&st, ls, 0, 0).saturating_sub(1)).max(1)
    };
    let mut board_items: BTreeSet<String> = parse_board(&board_spec()).into_iter().map(|r| r.1).collect();
    board_items.extend(HAPPENING_ORDERS.get().split(',').filter_map(|s| s.split(':').nth(2)).map(str::to_owned));
    let smuggled: BTreeSet<String> = contraband::ITEMS.get().into_iter().collect();
    let fenced: BTreeSet<String> = w.cat.byproducts().into_iter().filter(|i| !contraband::smuggler_only(i)).map(str::to_owned).collect();
    println!("| payout | item | shop g | no history | washed today | gain a unit | washed, rises false | wash cost g (lasts 7 d) |");
    println!("|---|---|---:|---:|---:|---:|---:|---:|");
    let rows: [(&str, &BTreeSet<String>, &dyn Fn(&Market, &str, bool) -> u32); 3] = [("commission", &board_items, &comm), ("fence", &fenced, &fence), ("smuggler", &smuggled, &smug)];
    // Per payout: (unit no history, unit washed, wash cost) of each item.
    let mut units: BTreeMap<&str, Vec<(String, u32, u32, u32)>> = BTreeMap::new();
    for (kind, items, f) in rows {
        for i in items {
            let p = w.items.buy_price(i);
            let (m0, m1) = (fresh(), washed(i, p));
            let (a, b, c) = (f(&m0, i, true), f(&m1, i, true), f(&m1, i, false));
            println!("| {kind} | {i} | {p} | {a} | {b} | {:+} | {c} | {} |", b as i64 - a as i64, cost(p));
            units.entry(kind).or_default().push((i.clone(), a, b, cost(p)));
        }
    }
    // One account's day at the fence and the smuggler: its share of the day's budget is a hard cap (a unit past
    // what is left is refused), so the most extra gold a wash buys an account is, over every supply of up to 4
    // units (one item each kind washed), the best take under the cap washed less the best take of the same units.
    let best = |vals: &[u32], cap: u32| -> u32 {
        let mut b = 0;
        for mask in 0u32..(1 << vals.len()) {
            let s: u32 = (0..vals.len()).filter(|k| mask & (1 << k) != 0).map(|k| vals[k]).sum();
            if s <= cap {
                b = b.max(s);
            }
        }
        b
    };
    println!();
    println!("| payout | account cap g a day | most extra g an account (supply) | wash cost g a week |");
    println!("|---|---:|---|---:|");
    let caps = [("fence", (ft.budget_daily as f32 * ft.account_share).ceil() as u32), ("smuggler", (st.budget_daily as f32 * st.account_share - 1e-3).ceil() as u32)];
    for (kind, cap) in caps {
        let list = &units[kind];
        let mut top: (i64, String, u32) = (i64::MIN, String::new(), 0);
        // Supplies: up to 4 units of one item, or 2 + 2 of two items.
        for (x, ax, bx, cx) in list {
            for (y, ay, by, cy) in list {
                for n in 1..=4usize {
                    for m in 0..=(4 - n) {
                        if m > 0 && x >= y {
                            continue;
                        }
                        let (a, b): (Vec<u32>, Vec<u32>) = (std::iter::repeat_n(*ax, n).chain(std::iter::repeat_n(*ay, m)).collect(), std::iter::repeat_n(*bx, n).chain(std::iter::repeat_n(*by, m)).collect());
                        let gain = best(&b, cap) as i64 - best(&a, cap) as i64;
                        if gain > top.0 {
                            let what = if m > 0 { format!("{n} {x} + {m} {y}: {} -> {} g", best(&a, cap), best(&b, cap)) } else { format!("{n} {x}: {} -> {} g", best(&a, cap), best(&b, cap)) };
                            top = (gain, what, cx + if m > 0 { cy } else { &0 });
                        }
                    }
                }
            }
        }
        println!("| {kind} | {cap} | {:+} ({}) | {} |", top.0, top.1, top.2);
    }
    // A day's board: every item washed, or none.
    println!();
    println!("| active h yesterday | budget g | board g no history / washed | units no history / washed | account cap g | one account: max of board no history / washed |");
    println!("|---:|---:|---|---|---:|---|");
    for h in [8i64, 40, 120] {
        let s = h * 3_600;
        let budget = budget_for(s);
        let crowd = crowd_share();
        let tpl = reserve_board_for(&scale_board(&parse_board(&board_spec()), s), crowd);
        let day = |wash: bool| {
            let mut rows = plan(20_000, board_budget_for(budget, crowd), &tpl, &[], |i| {
                let m = if wash { washed(i, w.items.buy_price(i)) } else { fresh() };
                super::living_value_with(Some(&m), i, w.items.buy_price(i), now, cm, cf, true)
            }, false);
            cap_rows(&mut rows, Some(&w.shops));
            let total: u32 = rows.iter().map(|r| r.qty * r.unit_pay).sum();
            let units: u32 = rows.iter().map(|r| r.qty).sum();
            let one: u32 = rows.iter().map(|r| account_share(r.qty) * r.unit_pay).sum();
            (total, units, one)
        };
        let (a, b) = (day(false), day(true));
        let cap = account_daily_cap(budget);
        println!("| {h} | {budget} | {} / {} | {} / {} | {cap} | {} / {} |", a.0, b.0, a.1, b.1, a.2.min(cap), b.2.min(cap));
    }
}

/// rc157 (`scratch\notes\rc157-profile-protocol.md`): one student's take from a run set: (income g a play-hour, from the
/// other student g a play-hour, Year 2-4 potion units delivered to the board).
fn student_take(outs: &[Out], role: Role, year: u8) -> (f64, f64, f64) {
    let k = outs.len() as f64;
    let hours = DAY_H as f64 * outs[0].days as f64;
    let r = format!("{role:?}");
    let mut npc = 0.0;
    for o in outs {
        for (kind, g) in o.flows.gold.get(&(r.clone(), year)).into_iter().flatten() {
            if *g > 0 && !super::ledger::is_transfer(kind) {
                npc += *g as f64 / k / hours;
            }
        }
    }
    let (mut players, mut delivered) = (0.0, 0.0);
    for o in outs {
        for ((role2, it), paths) in &o.flows.items {
            if role2 != &r {
                continue;
            }
            if let Some((_, g)) = paths.get("ex_sell") {
                players += *g as f64 / k / hours;
            }
            if commissions::mid_year_brew(it)
                && let Some((u, _)) = paths.get("commission")
            {
                delivered += *u as f64 / k;
            }
        }
    }
    (npc + players, players, delivered)
}

/// rc157: gold created and destroyed (transfers left out) a player-day over a run set.
fn gold_per_player_day(outs: &[Out]) -> (f64, f64) {
    let (mut made, mut sunk) = (0.0, 0.0);
    for o in outs {
        let pd = (o.players as f64 * o.days as f64).max(1.0) * outs.len() as f64;
        for (k, g) in &o.by {
            if super::ledger::is_transfer(k) {
                continue;
            }
            if *g > 0 {
                made += *g as f64 / pd;
            } else {
                sunk += -*g as f64 / pd;
            }
        }
    }
    (made, sunk)
}

/// rc157: the pricing profile's properties set to their profile values (`keys`, from the profile and its measured
/// extras; empty: the whole profile, no extras), the rest at their defaults.
fn profile_only(keys: &[&str]) {
    super::profile::set_for_test(false);
    for (p, v) in super::profile::values(super::profile::RECOMMENDED).unwrap() {
        if keys.is_empty() || keys.contains(&p.key().as_str()) {
            p.put(Some(&v)).unwrap();
        }
    }
    for (p, v) in super::profile::extras() {
        if keys.contains(&p.key().as_str()) {
            p.put(Some(&v)).unwrap();
        }
    }
}

/// rc157: the recommended pricing profile measured. (1) The board's orders under it (HL data: inputs, pay, shop cap,
/// lifted pay). (2) rc154's two-student server (`two_student_income`'s world, brew demand on, quests on and off) with
/// the profile off, each setting alone, and all of it: the Year 1 grower's and the Year 4 brewer's income a play-hour,
/// the share from the other student, and gold created and destroyed a player-day. (3) The launch world at 20 / 60 / 150
/// players, off and on. Sets the properties process-wide: run it alone.
#[test]
#[ignore = "rc157 table: cargo test --release -p server profile_income -- --ignored --nocapture --test-threads=1"]
fn profile_income() {
    use crate::quests::commissions::{COMMISSION_LIFT_MARGIN, capped, lift_pay, pay_basis, shop_floor, unit_pay};
    let Some(db) = game_db() else {
        println!("profile_income: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("TWO_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let only: Option<String> = std::env::var("PROFILE_PART").ok();
    let part = |p: &str| only.as_deref().is_none_or(|o| o.contains(p));
    // (1) The board's brews, HL's prices, no Exchange history.
    if part("1") {
        profile_only(&[]);
        let margin = COMMISSION_LIFT_MARGIN.get();
        super::profile::set_for_test(false);
        let w = world_of(&db);
        let mut wf = world_of(&db);
        wf.vendors.price_brew_lines(&wf.cat);
        wf.shops = ShopStock::new(crate::inventory::living_lines(&wf.vendors, &wf.items));
        println!("| order | inputs (shop g / floor g / living g x units) | shop-bought inputs g | pay off | shop cap off | lifted, HL shop line | cap with brew_cost_floor | lifted, profile |");
        println!("|---|---|---:|---:|---:|---:|---:|---:|");
        let mut items: Vec<String> = commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.default_value()).into_iter().map(|r| r.1).collect();
        items.dedup();
        for item in items {
            let fair = |i: &str| pay_basis(w.items.buy_price(i), None, i, 0);
            let pay = unit_pay(fair(&item), 1.0, false);
            let (ins, yq): (Vec<(String, u32, u32, u32, u32)>, u32) = match w.cat.potions.get(&item).filter(|p| !p.ingredients.is_empty()) {
                Some(p) => (p.ingredients.iter().map(|(i, q)| (i.clone(), w.items.buy_price(i), shop_floor(i, Some(&w.shops)).unwrap_or(w.items.buy_price(i)), fair(i), *q)).collect(), p.yield_qty.max(1)),
                None => (vec![], 1),
            };
            let tuples: Vec<(u32, u32, u32, u32)> = ins.iter().map(|t| (t.1, t.2, t.3, t.4)).collect();
            let shop_cost: u32 = ins.iter().map(|t| t.1 * t.4).sum::<u32>().div_ceil(yq);
            let cap0 = commissions::shop_cap(&item, Some(&w.shops));
            let capf = commissions::shop_cap(&item, Some(&wf.shops));
            println!(
                "| {item} | {} | {shop_cost} | {} | {} | {} | {} | {} |",
                if ins.is_empty() { "(not brewed)".to_owned() } else { ins.iter().map(|t| format!("{} {}/{}/{} x{}", t.0, t.1, t.2, t.3, t.4)).collect::<Vec<_>>().join(", ") },
                capped(&item, pay, Some(&w.shops)),
                cap0.map_or("-".into(), |c| c.to_string()),
                capped(&item, lift_pay(pay, &tuples, yq, margin, cap0), Some(&w.shops)),
                capf.map_or("-".into(), |c| c.to_string()),
                capped(&item, lift_pay(pay, &tuples, yq, margin, capf), Some(&wf.shops)),
            );
        }
    }
    // (2) Two students.
    if part("2") {
        let all: Vec<String> = super::profile::values(super::profile::RECOMMENDED).unwrap().into_iter().chain(super::profile::extras()).map(|(p, _)| p.key()).collect();
        let profile: Vec<String> = super::profile::values(super::profile::RECOMMENDED).unwrap().into_iter().map(|(p, _)| p.key()).collect();
        let mut variants: Vec<(String, Vec<String>)> = vec![("off".into(), vec!["-".into()])];
        for k in &all {
            variants.push((format!("{k} alone"), vec![k.clone()]));
        }
        variants.push(("lift + brew_cost_floor".into(), vec!["economy.commission_lift_margin".into(), "shops.brew_cost_floor".into()]));
        variants.push(("recommended".into(), vec![]));
        variants.push(("recommended + brew_min_units 2".into(), profile.iter().cloned().chain(["economy.commission_brew_min_units".to_owned()]).collect()));
        variants.push(("recommended + both extras".into(), all.clone()));
        println!();
        println!("| quests | profile | Y1 grower g/h | from the brewer g/h (share) | Y4 brewer g/h | from the grower g/h (share) | Y2-4 potions delivered / 28 d | created g / player-day | destroyed g / player-day | net g / player-day |");
        println!("|---|---|---:|---|---:|---|---:|---:|---:|---:|");
        for quests in [true, false] {
            for (label, keys) in &variants {
                let ks: Vec<&str> = keys.iter().map(String::as_str).collect();
                profile_only(&ks);
                let outs: Vec<Out> = (0..seeds)
                    .map(|seed| {
                        launch_with(2, seed, &db, &|c: &mut Cfg| {
                            c.roster = Some(vec![Role::Grower, Role::Brewer]);
                            c.years_of = Some(vec![1, 4]);
                            c.brew_demand = Some(true);
                            if !quests {
                                c.quest_daily = 0;
                            }
                        })
                    })
                    .collect();
                let g = student_take(&outs, Role::Grower, 1);
                let b = student_take(&outs, Role::Brewer, 4);
                let (made, sunk) = gold_per_player_day(&outs);
                println!(
                    "| {} | {label} | {:.1} | {:.1} ({:.0} %) | {:.1} | {:.1} ({:.0} %) | {:.1} | {made:.1} | {sunk:.1} | {:+.1} |",
                    if quests { "yes" } else { "no" },
                    g.0,
                    g.1,
                    100.0 * g.1 / g.0.max(1e-9),
                    b.0,
                    b.1,
                    100.0 * b.1 / b.0.max(1e-9),
                    b.2,
                    made - sunk
                );
            }
        }
    }
    // (3) The launch world.
    if part("3") {
        println!();
        println!("| players | profile | created g / player-hour | created g / player-day | destroyed g / player-day | net g / player-day | created / destroyed | Year 1 grower g/h (from players) | Year 4 brewer g/h (from players) |");
        println!("|---:|---|---:|---:|---:|---:|---:|---|---|");
        for players in [20usize, 60, 150] {
            let all: Vec<String> = super::profile::values(super::profile::RECOMMENDED).unwrap().into_iter().chain(super::profile::extras()).map(|(p, _)| p.key()).collect();
            for state in ["off", "recommended", "recommended + both extras"] {
                match state {
                    "off" => super::profile::set_for_test(false),
                    "recommended" => profile_only(&[]),
                    _ => profile_only(&all.iter().map(String::as_str).collect::<Vec<_>>()),
                }
                let outs: Vec<Out> = (0..seeds.min(2)).map(|seed| launch_with(players, seed, &db, &|_c: &mut Cfg| {})).collect();
                let (made, sunk) = gold_per_player_day(&outs);
                let ph: f64 = outs.iter().map(per_h).sum::<f64>() / outs.len() as f64;
                let g = student_take(&outs, Role::Grower, 1);
                let b = student_take(&outs, Role::Brewer, 4);
                let nb = |role: Role, y: u8| outs[0].flows.bots.get(&(format!("{role:?}"), y)).copied().unwrap_or(1).max(1) as f64;
                println!("| {players} | {} | {ph:.1} | {made:.1} | {sunk:.1} | {:+.1} | {:.3} | {:.1} ({:.0} %) | {:.1} ({:.0} %) |", state, made - sunk, made / sunk.max(1e-9), g.0 / nb(Role::Grower, 1), 100.0 * g.1 / g.0.max(1e-9), b.0 / nb(Role::Brewer, 4), 100.0 * b.1 / b.0.max(1e-9));
            }
        }
    }
    super::profile::set_for_test(false);
}

/// rc158 (`scratch\notes\rc158-potions-protocol.md`): who buys a brewer's potions. The launch world at 20 / 60 / 150
/// players and a server of three (a Year 1 grower, a Year 4 brewer, a Year 4 fighter), each in four states: (a) the
/// gates' fighter (sells every looted bottle, buys each one it drinks), (b) the live fighter (drinks the bottles its own
/// clears find first, `Cfg::loot_potions`), (c) (b) with `dungeon.loot_buff_potions` false, (d) (c) with the recommended
/// profile. Per state: the Year 4 brewer's income a play-hour and the share from players, where the fighters' Wiggenweld
/// and Maxima came from, and gold created / destroyed a player-day. Sets properties process-wide: run it alone.
#[test]
#[ignore = "rc158 table: cargo test --release -p server potion_demand_income -- --ignored --nocapture --test-threads=1"]
fn potion_demand_income() {
    use shared::props::{AnyProp, PropValue};
    let Some(db) = game_db() else {
        println!("potion_demand_income: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("TWO_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let buffs: &dyn AnyProp = &crate::dungeon_loot::LOOT_BUFF_POTIONS;
    let tables = |stripped: bool| {
        buffs.put(Some(&PropValue::Bool(!stripped))).expect("prop");
        let t = (super::sim::dungeon_hour(&db, Switches::ON, 20), super::sim::dungeon_potions_hour(&db, Switches::ON, 20));
        buffs.put(None).expect("prop");
        t
    };
    let (today, stripped) = (tables(false), tables(true));
    println!("\n| band | dungeon hour gold / loot value g, today | found a dungeon hour (Wiggenweld, Maxima, Edurus, Focus), today | value / found without buff potions |");
    println!("|---|---|---|---|");
    for k in 0..5 {
        let f = |q: [f32; 4]| q.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>().join(" / ");
        println!("| T{} | {} / {} | {} | {} / {} |", k + 1, today.0[k].0, today.0[k].1, f(today.1[k].0), stripped.0[k].1, f(stripped.1[k].0));
    }
    let states: [(&str, bool, bool, bool); 4] = [("a gates' fighter", false, false, false), ("b drinks its loot", true, false, false), ("c b + no buff potions in chests", true, true, false), ("d c + recommended profile", true, true, true)];
    println!("\n| world | state | Y4 brewer g/h | from players g/h (share) | fighters' Wiggenweld a fighter-day: looted / Exchange / shop | Maxima: looted / Exchange / shop | created g / player-day | destroyed | net |");
    println!("|---|---|---:|---|---|---|---:|---:|---:|");
    for world in ["three", "20", "60", "150"] {
        for (label, drink, strip, profile) in states {
            if profile { profile_only(&[]) } else { super::profile::set_for_test(false) }
            buffs.put(Some(&PropValue::Bool(!strip))).expect("prop");
            let t = if strip { stripped } else { today };
            let outs: Vec<Out> = (0..seeds)
                .map(|seed| {
                    let players = world.parse().unwrap_or(3);
                    launch_with(players, seed, &db, &|c: &mut Cfg| {
                        c.dungeon = Some(t.0);
                        if drink {
                            c.loot_potions = Some(t.1);
                        }
                        if world == "three" {
                            c.roster = Some(vec![Role::Grower, Role::Brewer, Role::Fighter]);
                            c.years_of = Some(vec![1, 4, 4]);
                            c.brew_demand = Some(true);
                        }
                    })
                })
                .collect();
            let b = student_take(&outs, Role::Brewer, 4);
            let nb = outs[0].flows.bots.get(&("Brewer".to_owned(), 4)).copied().unwrap_or(1).max(1) as f64;
            let fighters: f64 = outs[0].flows.bots.iter().filter(|((r, _), _)| r == "Fighter").map(|(_, n)| *n as f64).sum::<f64>().max(1.0);
            let fd = fighters * outs[0].days as f64 * outs.len() as f64;
            let src = |item: &str| {
                let get = |p: &str| outs.iter().filter_map(|o| o.flows.items.get(&("Fighter".to_owned(), item.to_owned())).and_then(|m| m.get(p))).map(|v| v.0 as f64).sum::<f64>() / fd;
                format!("{:.2} / {:.2} / {:.2}", get("looted"), get("ex_buy"), get("shop_buy"))
            };
            let (made, sunk) = gold_per_player_day(&outs);
            println!("| {world} | {label} | {:.1} | {:.1} ({:.0} %) | {} | {} | {made:.1} | {sunk:.1} | {:+.1} |", b.0 / nb, b.1 / nb, 100.0 * b.1 / b.0.max(1e-9), src("WoundCleaning"), src("Maxima"), made - sunk);
        }
    }
    buffs.put(None).expect("prop");
    super::profile::set_for_test(false);
}

/// rc159 (`scratch\notes\rc159-clear-protocol.md`): the bottles a fighter drank a dungeon clear, measured on fought
/// clears (live loopback server, a headless bot fighting every spawn volume, `OPENHL_HEALTH_LEDGER`), by band T1..T5 in
/// `sim::RUN_POTIONS`' order (Wiggenweld, Maxima, Edurus, Focus). `MEASURED_CLEAR` is the plain fighter (drinks a
/// Wiggenweld below 40 health, no buffs); `MEASURED_CLEAR_BUFFED` the fighter who also drinks Maxima and Edurus on their
/// cooldowns while a fight is on; `MEASURED_CLEAR_NO_REGEN` the plain fighter with `dungeon.health_regen` 0. Year 1 /
/// CL 10 in T1 (Castle_Dungeon_1), Year 2 / CL 15 in T2 (Cav_Dungeon_05), Year 3 / CL 24 / Rare gear in T3
/// (Cairn_Dungeon_3). T4 / T5 were not fought: T3's numbers (inferred).
const MEASURED_CLEAR: [[f32; 4]; 5] = [[1.33, 0.0, 0.0, 0.0], [3.0, 0.0, 0.0, 0.0], [0.0; 4], [0.0; 4], [0.0; 4]];
// The buff drinker emptied its 20 Maxima and 20 Edurus in every clear (a floor, not a ceiling); T2 is the Year 1 in T2.
const MEASURED_CLEAR_BUFFED: [[f32; 4]; 5] = [[1.0, 20.0, 20.0, 0.0], [3.0, 20.0, 20.0, 0.0], [0.0, 20.0, 20.0, 0.0], [0.0, 20.0, 20.0, 0.0], [0.0, 20.0, 20.0, 0.0]];
const MEASURED_CLEAR_NO_REGEN: [[f32; 4]; 5] = [[4.0, 0.0, 0.0, 0.0], [7.0, 0.0, 0.0, 0.0], [3.0, 0.0, 0.0, 0.0], [3.0, 0.0, 0.0, 0.0], [3.0, 0.0, 0.0, 0.0]];

/// rc159: the brewer's income from players with the measured bottles a clear in place of rc158's assumed one Maxima and
/// one Wiggenweld. The launch world at 20 / 60 / 150 players; every fighter drinks the bottles its own clears found first
/// (rc158's state b). States: (b) rc158's assumption, (m) measured, plain fighter, (m-) (m) with
/// `dungeon.loot_buff_potions` false, (k) the buff drinker, (k-) (k) with the switch false. Sets properties
/// process-wide: run it alone.
#[test]
#[ignore = "rc159 table: cargo test --release -p server measured_clear_income -- --ignored --nocapture --test-threads=1"]
fn measured_clear_income() {
    use shared::props::{AnyProp, PropValue};
    let Some(db) = game_db() else {
        println!("measured_clear_income: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("TWO_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let buffs: &dyn AnyProp = &crate::dungeon_loot::LOOT_BUFF_POTIONS;
    let wig: &dyn AnyProp = &crate::dungeon_loot::LOOT_WIGGENWELD_MAX_BAND;
    // (loot_buff_potions false, loot_wiggenweld_max_band 1)
    let set = |strip: bool, w1: bool| {
        buffs.put(Some(&PropValue::Bool(!strip))).expect("prop");
        wig.put(Some(&PropValue::Int(if w1 { 1 } else { 5 }))).expect("prop");
    };
    let tables = |strip: bool, w1: bool| {
        set(strip, w1);
        let t = (super::sim::dungeon_hour(&db, Switches::ON, 20), super::sim::dungeon_potions_hour(&db, Switches::ON, 20));
        set(false, false);
        t
    };
    let all = [[tables(false, false), tables(false, true)], [tables(true, false), tables(true, true)]];
    println!("
| loot_buff_potions | loot_wiggenweld_max_band | found a dungeon hour (2 clears) T1..T5: Wiggenweld / Maxima / Edurus / Focus |");
    println!("|---|---|---|");
    for (a, strip) in [(0, false), (1, true)] {
        for (b, w1) in [(0, false), (1, true)] {
            let row: Vec<String> = all[a][b].1.iter().map(|(q, _)| q.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>().join(" / ")).collect();
            println!("| {} | {} | {} |", !strip, if w1 { 1 } else { 5 }, row.join(" ; "));
        }
    }
    super::profile::set_for_test(false);
    let states: [(&str, Option<[[f32; 4]; 5]>, bool, bool); 9] = [
        ("b assumed 1 Maxima + 1 Wiggenweld a clear", None, false, false),
        ("m measured, plain fighter", Some(MEASURED_CLEAR), false, false),
        ("m- m + loot_buff_potions false", Some(MEASURED_CLEAR), true, false),
        ("mw m- + loot_wiggenweld_max_band 1", Some(MEASURED_CLEAR), true, true),
        ("k measured, buff drinker", Some(MEASURED_CLEAR_BUFFED), false, false),
        ("k- k + loot_buff_potions false", Some(MEASURED_CLEAR_BUFFED), true, false),
        ("kw k- + loot_wiggenweld_max_band 1", Some(MEASURED_CLEAR_BUFFED), true, true),
        ("r- measured with dungeon.health_regen 0, loot_buff_potions false", Some(MEASURED_CLEAR_NO_REGEN), true, false),
        ("rw r- + loot_wiggenweld_max_band 1", Some(MEASURED_CLEAR_NO_REGEN), true, true),
    ];
    println!("\n| world | state | Y4 brewer g/h | from players g/h (share) | fighters' Wiggenweld a fighter-day: looted / Exchange / shop | Maxima | Edurus | created g / player-day | destroyed | net |");
    println!("|---|---|---:|---|---|---|---|---:|---:|---:|");
    for world in ["20", "60", "150"] {
        for (label, measured, strip, w1) in states {
            set(strip, w1);
            let t = all[strip as usize][w1 as usize];
            let outs: Vec<Out> = (0..seeds)
                .map(|seed| {
                    launch_with(world.parse().unwrap(), seed, &db, &|c: &mut Cfg| {
                        c.dungeon = Some(t.0);
                        c.loot_potions = Some(t.1);
                        c.clear_potions = measured;
                    })
                })
                .collect();
            let b = student_take(&outs, Role::Brewer, 4);
            let nb = outs[0].flows.bots.get(&("Brewer".to_owned(), 4)).copied().unwrap_or(1).max(1) as f64;
            let fighters: f64 = outs[0].flows.bots.iter().filter(|((r, _), _)| r == "Fighter").map(|(_, n)| *n as f64).sum::<f64>().max(1.0);
            let fd = fighters * outs[0].days as f64 * outs.len() as f64;
            let src = |item: &str| {
                let get = |p: &str| outs.iter().filter_map(|o| o.flows.items.get(&("Fighter".to_owned(), item.to_owned())).and_then(|m| m.get(p))).map(|v| v.0 as f64).sum::<f64>() / fd + 0.0;
                format!("{:.2} / {:.2} / {:.2}", get("looted"), get("ex_buy"), get("shop_buy"))
            };
            let (made, sunk) = gold_per_player_day(&outs);
            println!("| {world} | {label} | {:.1} | {:.1} ({:.0} %) | {} | {} | {} | {made:.1} | {sunk:.1} | {:+.1} |", b.0 / nb, b.1 / nb, 100.0 * b.1 / b.0.max(1e-9), src("WoundCleaning"), src("Maxima"), src("Edurus"), made - sunk);
        }
    }
    buffs.put(None).expect("prop");
    wig.put(None).expect("prop");
    super::profile::set_for_test(false);
}

/// rc160 (`scratch\notes\rc160-tune-protocol.md`): the Wiggenweld a plain fighter drank a fought clear at
/// `dungeon.health_regen` 0.5 and 0.25 (live loopback, rc159's method, `dungeon.loot_wiggenweld_max_band` 1,
/// `OPENHL_SPAWN_FLOOR=0`; T1 Year 1 in Castle_Dungeon_1, 2 clears each; T2 Year 2 in Cav_Dungeon_05, 1 clear each; drinks in
/// rounds that ended in a knock-out included). Few clears and noisy (T1 4-8 a clear): not monotone in the regen value. T3-T5
/// were not fought: rc159's T3 (0 at regen 1, 3 at 0) scaled by the share of regeneration taken away (inferred).
const MEASURED_CLEAR_R050: [[f32; 4]; 5] = [[5.0, 0.0, 0.0, 0.0], [8.0, 0.0, 0.0, 0.0], [1.5, 0.0, 0.0, 0.0], [1.5, 0.0, 0.0, 0.0], [1.5, 0.0, 0.0, 0.0]];
const MEASURED_CLEAR_R025: [[f32; 4]; 5] = [[6.0, 0.0, 0.0, 0.0], [3.0, 0.0, 0.0, 0.0], [2.25, 0.0, 0.0, 0.0], [2.25, 0.0, 0.0, 0.0], [2.25, 0.0, 0.0, 0.0]];

/// rc160: the launch profile measured. The launch world at 20 / 60 / 150 players, every fighter drinking its own looted
/// bottles first and then the measured bottles a clear at each `dungeon.health_regen` (1, 0.5, 0.25, 0), with the
/// `launch` profile's other values on (`profile::launch_values` + `recommended`). Per row: the Year 1 grower, Year 4
/// brewer and Year 4 fighter's income a play-hour (from players), a stall keeper's crowd income a play-hour
/// (`sim_market::keeper_hourly`, the live Market Day rules; regen does not enter it) and gold created / destroyed / net a
/// player-day. Rows `off` and `recommended` (measured plain clears, regen 1) for reference. Sets properties
/// process-wide: run it alone.
#[test]
#[ignore = "rc160 table: cargo test --release -p server launch_profile_income -- --ignored --nocapture --test-threads=1"]
fn launch_profile_income() {
    use super::profile::{LAUNCH, RECOMMENDED, set_named_for_test};
    let Some(db) = game_db() else {
        println!("launch_profile_income: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("TWO_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let arms: [(&str, Option<&str>, [[f32; 4]; 5]); 6] = [
        ("off, regen 1", None, MEASURED_CLEAR),
        ("recommended, regen 1", Some(RECOMMENDED), MEASURED_CLEAR),
        ("launch set, regen 1", Some(LAUNCH), MEASURED_CLEAR),
        ("launch set, regen 0.5", Some(LAUNCH), MEASURED_CLEAR_R050),
        ("launch set, regen 0.25", Some(LAUNCH), MEASURED_CLEAR_R025),
        ("launch set, regen 0", Some(LAUNCH), MEASURED_CLEAR_NO_REGEN),
    ];
    println!("
| players | state | Y1 grower g/h (from players) | Y4 brewer g/h (from players, share) | Y4 fighter g/h (from players) | Y1 stall g/h crowd / net | Y4 stall g/h crowd / net | fighters' Wiggenweld a fighter-day: looted / Exchange / shop | created g / player-day | destroyed | net | stall system net g / player-day |");
    println!("|---:|---|---|---|---|---|---|---|---:|---:|---:|---:|");
    for players in [20usize, 60, 150] {
        for (label, profile, measured) in arms {
            set_named_for_test(profile);
            let t = (super::sim::dungeon_hour(&db, Switches::ON, 20), super::sim::dungeon_potions_hour(&db, Switches::ON, 20));
            let outs: Vec<Out> = (0..seeds)
                .map(|seed| {
                    launch_with(players, seed, &db, &|c: &mut Cfg| {
                        c.dungeon = Some(t.0);
                        c.loot_potions = Some(t.1);
                        c.clear_potions = Some(measured);
                    })
                })
                .collect();
            let nb = |role: &str, y: u8| outs[0].flows.bots.get(&(role.to_owned(), y)).copied().unwrap_or(1).max(1) as f64;
            let g = student_take(&outs, Role::Grower, 1);
            let b = student_take(&outs, Role::Brewer, 4);
            let f = student_take(&outs, Role::Fighter, 4);
            let fighters: f64 = outs[0].flows.bots.iter().filter(|((r, _), _)| r == "Fighter").map(|(_, n)| *n as f64).sum::<f64>().max(1.0);
            let fd = fighters * outs[0].days as f64 * outs.len() as f64;
            let get = |p: &str| outs.iter().filter_map(|o| o.flows.items.get(&("Fighter".to_owned(), "WoundCleaning".to_owned())).and_then(|m| m.get(p))).map(|v| v.0 as f64).sum::<f64>() / fd + 0.0;
            let (made, sunk) = gold_per_player_day(&outs);
            let (keep, stall_net) = super::sim_market::keeper_hourly(players as u32);
            let k = |y: u8| keep.iter().find(|r| r.0 == y).map_or("-".to_owned(), |r| format!("{:.1} / {:+.1}", r.2, r.3));
            println!(
                "| {players} | {label} | {:.1} ({:.1}) | {:.1} ({:.1}, {:.0} %) | {:.1} ({:.1}) | {} | {} | {:.2} / {:.2} / {:.2} | {made:.1} | {sunk:.1} | {:+.1} | {stall_net:+.2} |",
                g.0 / nb("Grower", 1),
                g.1 / nb("Grower", 1),
                b.0 / nb("Brewer", 4),
                b.1 / nb("Brewer", 4),
                100.0 * b.1 / b.0.max(1e-9),
                f.0 / nb("Fighter", 4),
                f.1 / nb("Fighter", 4),
                k(1),
                k(4),
                get("looted"),
                get("ex_buy"),
                get("shop_buy"),
                made - sunk
            );
        }
    }
    set_named_for_test(None);
}
