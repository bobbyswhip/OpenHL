//! Loom-sink pass: what the Enchanted Loom can take of the kept beasts' by-products, a player-day, against what one
//! keeper grows. Read at runtime from HL's tables (`GearStatUpgrade` through `LoomCatalog`, `CreatureDefinition`
//! through `CraftCatalog`), the live fees and Moonstone, the shops' rest price of Moonstone and the launch world's
//! created gold (`sim_launch`, 20 players, seed 0).
//!
//! `cargo test -p server loom_absorbs_kept_beasts -- --nocapture` prints the table.

use shared::{appearance::GearSlot, crafts::GearStat, inventory::Rarity};

use super::{
    loom::{self, LoomCatalog},
    sim_audit::{pen_day, world_of},
    sim_e::{DAY_H, game_db},
};

/// One piece worked from nothing to level 3 in both stats: (by-products, Moonstone, fee g).
fn full_piece(l: &LoomCatalog, r: Rarity) -> (u32, u32, u32) {
    let (mut bp, mut moon, mut gold) = (0, 0, 0);
    for stat in [GearStat::Offence, GearStat::Defence] {
        for level in 0..3u8 {
            let Some((items, fee, _)) = loom::upgrade_cost(l, r, stat, level) else { continue };
            for (i, q) in items {
                *(if i == "Moonstone" { &mut moon } else { &mut bp }) += q;
            }
            gold += fee;
        }
    }
    (bp, moon, gold)
}

/// The keepers' share of the sims' students (`sim_contraband`'s mix): one keeper for every ten students.
const KEEPER_SHARE: f64 = 0.10;
/// The share of a student's day's gold the table assumes goes to the Loom while the student works a kit.
const LOOM_GOLD_SHARE: f64 = 0.25;

/// By-products a keeper grows a `DAY_H` session (fed and collected every cycle) against what the Loom takes a
/// player-day, and the rules that keep a keen keeper from maxing a kit in a day.
#[test]
fn loom_absorbs_kept_beasts() {
    let Some(db) = game_db() else {
        println!("loom_absorbs_kept_beasts: no HL data on this machine; skipped");
        return;
    };
    let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let l = LoomCatalog::load(&conn);
    let w = world_of(&db);

    // ---- Supply: one beast of each keepable species the Loom takes, a DAY_H session ----
    let mut takes: Vec<String> = vec![];
    for r in [Rarity::Rare, Rarity::Epic, Rarity::Legendary] {
        for stat in [GearStat::Offence, GearStat::Defence] {
            for level in 1..=3 {
                takes.extend(l.upgrade_items(r, stat, level).unwrap_or_default().iter().map(|(i, _)| i.clone()));
            }
        }
    }
    takes.extend(l.traits.values().flat_map(|t| t.components.iter().map(|(i, _)| i.clone())));
    takes.sort();
    takes.dedup();
    let per_beast: Vec<(String, f64)> = takes.iter().filter_map(|i| pen_day(&w, i).map(|d| (i.clone(), d))).collect();
    assert!(!per_beast.is_empty(), "kept beasts grow what the Loom takes");
    let beast_day = per_beast.iter().map(|p| p.1).sum::<f64>() / per_beast.len() as f64;
    let licence_free = crate::vivarium::LICENCE.get().0.above as f64;
    let free_pens = crate::vivarium::PENS.get().0.free as f64 * crate::vivarium::BIOMES.get().0.biomes.len() as f64;
    println!("Kept beasts, a {DAY_H} h session fed and collected every cycle (HL CreatureDefinition):");
    for (i, d) in &per_beast {
        println!("  {i}: {d:.0} a beast-day");
    }
    let small = beast_day * licence_free;
    let keen = beast_day * free_pens;
    println!("  mean {beast_day:.1} a beast-day: a keeper of {licence_free:.0} beasts (no licence) {small:.0} a day; of {free_pens:.0} (every free pen) {keen:.0} a day");

    // ---- Demand: the Loom, a 6-piece kit per rarity ----
    let gold_day = super::sim_fun2::per_h(&super::sim_contraband::run(
        &super::sim_launch::world_cfg(20, true, (1, 7), &crate::quests::commissions::COMMISSIONS_ROOM_CLOSED.get(), true, 0),
        &db,
    )) * DAY_H as f64;
    let moon_g = w.rest_buy("Moonstone").unwrap_or(0) as f64;
    let slots = GearSlot::ALL.len() as u32;
    println!(
        "\nThe Loom (HL GearStatUpgrade x {}; fees {} / {} / {} g a level; Moonstone {} at {moon_g:.0} g); launch world created {gold_day:.0} g a player-day",
        loom::BYPRODUCT_MUL.get(),
        loom::FEE_RARE.get(),
        loom::FEE_EPIC.get(),
        loom::FEE_LEGENDARY.get(),
        loom::MOONSTONE.get()
    );
    println!("| kit | by-products | Moonstone | fee g | gold with Moonstone bought | by-products a g | a player-day, {:.0} % of its gold | all its gold |", LOOM_GOLD_SHARE * 100.0);
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    let mut lifetime = 0u32;
    let mut paced = vec![];
    for r in [Rarity::Rare, Rarity::Epic, Rarity::Legendary] {
        let (bp, moon, fee) = full_piece(&l, r);
        let (bp, moon, fee) = (bp * slots, moon * slots, fee * slots);
        assert!(bp > 0 && fee > 0, "{r:?}: HL's Loom takes by-products and the fee");
        let gold = fee as f64 + moon as f64 * moon_g;
        let per_g = bp as f64 / gold;
        let day = per_g * gold_day * LOOM_GOLD_SHARE;
        println!("| {r:?} | {bp} | {moon} | {fee} | {gold:.0} | {per_g:.3} | {day:.1} | {:.1} |", per_g * gold_day);
        // A keen keeper has the by-products free, but not the gold: a kit costs more than a day's gold.
        assert!(gold > gold_day, "{r:?}: a kit's {gold:.0} g is more than a day's {gold_day:.0} g, so no keeper maxes one in a day");
        lifetime += bp;
        paced.push(day);
    }
    let traits = l.traits.len();
    println!("  one character's three kits: {lifetime} by-products; plus 1 by-product with each trait recipe woven ({traits} recipes, dungeon caches)");

    // ---- The balance: a keeper's day against the Loom's draw of the students it supplies ----
    let supplied = 1.0 / KEEPER_SHARE;
    let (lo, hi) = (paced.iter().copied().fold(f64::INFINITY, f64::min), paced.iter().copied().fold(0.0, f64::max));
    println!(
        "\nOne keeper for every {supplied:.0} students: their Loom takes {:.0}-{:.0} by-products a day ({:.0} % of their gold on it) against the keeper's {small:.0} ({licence_free:.0} beasts) or {keen:.0} ({free_pens:.0} beasts)",
        lo * supplied,
        hi * supplied,
        LOOM_GOLD_SHARE * 100.0
    );
    println!("  their {supplied:.0} characters' three kits ({:.0} by-products) are {:.0} days of a {licence_free:.0}-beast keeper's growth", lifetime as f64 * supplied, lifetime as f64 * supplied / small);
    // The Loom is a real sink for a keeper of the licence-free pens: the students it supplies take all it grows while
    // they work their kits, on a quarter of their gold (`loom.byproduct_mul` 3; HL's counts took 38-43 of 105).
    assert!(lo * supplied >= small, "the Loom takes {:.0} of a {small:.0} by-product keeper-day", lo * supplied);
    // And a keen keeper (every free pen) can't max a kit from a day's growth: a Legendary kit takes more.
    let legendary = full_piece(&l, Rarity::Legendary).0 * slots;
    println!("  a Legendary kit takes {legendary} by-products; a {free_pens:.0}-beast keeper grows {keen:.0} a day");
    assert!(legendary as f64 > keen, "a Legendary kit's {legendary} by-products are more than a keen keeper's {keen:.0} a day");
}
