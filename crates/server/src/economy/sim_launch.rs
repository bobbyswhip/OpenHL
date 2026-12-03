//! rc78 (launch economy, `scratch\notes\rc78-protocol.md`): the world as it launches, with the Room of
//! Requirement closed.
//!
//! The crowd world of the lore loop (`sim_fun2`: the contraband sim's whole economy, rule B, Market Day crowd)
//! with rc76's dungeon hour measured through the real chest code, and the Room's loops taken out
//! (`Cfg::launch`): no Loom (fighters need no hair), no Room plots (a grower has the greenhouse's one potting table
//! and forages the rest). rc124: the keepers keep their beasts in the Overland (`vivarium.care_outside_room`,
//! `Cfg::launch_keepers`); before, they grew and foraged. Rows:
//!
//! - `rc77 crowd`: the world the rc76 gates measured (keepers, the Loom, plots): the comparison point.
//! - `launch`: the Room closed, rc77's board (its beast by-product orders go unfilled): **the baseline**.
//! - `launch Y1-2`: the same with every student in Year 1 or 2 (the launch month).
//! - `board`: the Room-closed board (`economy.commissions_room_closed`) and the shop cap.
//! - `sinks`: and the rc78 sinks (titles, vault tiers, banners) on the spending ladder.
//!
//! `cargo test -p server launch_world_sim -- --ignored --nocapture` prints the tables (`LAUNCH_SEEDS`, 3);
//! [`launch_world_holds`] is the gate; [`launch_board_table`] shows who sells each order's goods.

#![allow(clippy::needless_range_loop)]

use std::collections::BTreeMap;

use rusqlite::{Connection, OpenFlags};

use super::{
    Switches,
    sim_contraband::{Cfg, Out, Rule, run},
    sim_e::{DAY_H, Role, game_db},
    sim_fun2::{crowd_share, dungeon_hours, per_h},
    stock::ShopStock,
};
use crate::{
    contraband,
    inventory::{ItemCatalog, VendorCatalogRes},
    quests::commissions::{self, COMMISSIONS, COMMISSIONS_ROOM_CLOSED},
};

/// A world: the crowd world with rc76's dungeon hour; `launch` takes the Room out.
fn world(players: usize, launch: bool, years: (u8, u8), board: &str, sinks: bool, seed: u64, db: &std::path::Path) -> Out {
    run(&world_cfg(players, launch, years, board, sinks, seed), db)
}

/// [`world`]'s configuration (rc124: `sim_grow`'s supply table runs it with other growers).
pub(super) fn world_cfg(players: usize, launch: bool, years: (u8, u8), board: &str, sinks: bool, seed: u64) -> Cfg {
    let mut c = Cfg::new("launch", players, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.lore = true;
    c.crowd = crowd_share();
    c.dungeon = Some(dungeon_hours(Switches::ON));
    c.launch = launch;
    c.years = years;
    c.board = board.to_owned();
    c.sinks = sinks;
    c.seed = seed;
    c
}

/// The rc78 sim's rows: (label, launch, years, board, sinks).
fn rows() -> Vec<(&'static str, bool, (u8, u8), String, bool)> {
    let old = COMMISSIONS.get();
    let new = COMMISSIONS_ROOM_CLOSED.get();
    vec![
        ("rc77 crowd", false, (1, 7), old.clone(), false),
        ("launch", true, (1, 7), old.clone(), false),
        ("launch Y1-2", true, (1, 2), old, false),
        ("board", true, (1, 7), new.clone(), false),
        ("board Y1-2", true, (1, 2), new.clone(), false),
        ("sinks", true, (1, 7), new.clone(), true),
        ("sinks Y1-2", true, (1, 2), new, true),
    ]
}

fn destroyed(o: &Out) -> i64 {
    o.by.iter().filter(|(k, _)| !super::ledger::is_transfer(k)).map(|(_, g)| (-*g).max(0)).sum()
}

/// Created and destroyed gold by audit kind, summed over runs (g a player-hour).
fn shares(outs: &[Out]) -> (BTreeMap<String, f64>, BTreeMap<String, f64>) {
    let (mut fa, mut si) = (BTreeMap::new(), BTreeMap::new());
    let hours: f64 = outs.iter().map(|o| o.players as f64 * DAY_H as f64 * o.days as f64).sum();
    for o in outs {
        for (k, g) in &o.by {
            if super::ledger::is_transfer(k) {
                continue;
            }
            if *g > 0 {
                *fa.entry(k.clone()).or_default() += *g as f64 / hours;
            } else if *g < 0 {
                *si.entry(k.clone()).or_default() += -*g as f64 / hours;
            }
        }
    }
    (fa, si)
}

fn share_line(m: &BTreeMap<String, f64>) -> String {
    let total: f64 = m.values().sum();
    let mut v: Vec<(&String, &f64)> = m.iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(a.1));
    v.iter().filter(|(_, g)| **g >= 0.05).map(|(k, g)| format!("{k} {g:.1} ({:.0} %)", 100.0 * **g / total.max(1e-9))).collect::<Vec<_>>().join(", ")
}

/// When a new Year 1 is paid its one-time quests in the first hour: (quest, minute of play, Galleons at scale 1).
/// rc123: measured in play (`scratch\notes\rc121-first-hour-protocol.md`, a fresh Year 1 following the guide's
/// suggestions; straight-line walks, so a lower bound): all of the starter chain but the Daedalian Keys, the four
/// near errands and two assignments in 66 minutes. Before rc123 the sim paced the chain over 2.5 h, the errands over
/// hours 3-10 and the assignments over ~22 h, ~3-5x slower than play.
const ONE_TIME_MEASURED: [(&str, f64, u32); 12] = [
    ("asg_ZZT_01", 10.8, 30),
    ("starter_tour", 13.9, 20),
    ("asg_ZSR_01", 21.7, 30),
    ("starter_class", 21.7, 20),
    ("side_castle_halls", 43.0, 30),
    ("side_castle_towers", 43.0, 30),
    ("starter_hogsmeade", 53.0, 40),
    ("side_hogsmeade_high_street", 53.0, 60),
    ("side_dogweed_supplies", 56.7, 70),
    ("starter_fight", 59.7, 50),
    ("starter_dungeon", 66.2, 60),
    ("starter_floo", 43.0, 0),
];

/// The one-time quests the rc121 hour did not reach, paid evenly over (from, to) hours of play (unmeasured: the
/// windows the sim used before rc123): the Keys at 2.5 h, Year 1's other errands over hours 3-10, its other four
/// assignments over hours 2-22.
const ONE_TIME_LATER: [(&[(&str, u32)], f64, f64); 3] = [
    (&[("starter_keys", 50)], 2.5, 2.5),
    (&[("side_brewer", 60), ("side_merlin", 80)], 3.0, 10.0),
    (&[("asg_ZSI_01", 30), ("asg_ZSW_01", 30), ("asg_ZSG_01", 30), ("asg_ZSD_01_y1", 30)], 2.0, 22.0),
];

/// A new student's purse from one-time gold by hour `h` of play: the 150 g start and the one-time quests
/// ([`ONE_TIME_MEASURED`], [`ONE_TIME_LATER`]) at `quests.one_time_gold_scale`.
pub fn one_time_gold(h: f64) -> f64 {
    one_time_gold_at(h, crate::quests::tuning::ONE_TIME_GOLD_SCALE.get())
}

/// [`one_time_gold`] at `scale`, each quest's reward rounded as the server pays it.
pub fn one_time_gold_at(h: f64, scale: f32) -> f64 {
    let g = |g: u32| crate::quests::content::scale_one_time(g, scale) as f64;
    let first: f64 = ONE_TIME_MEASURED.iter().filter(|(_, m, _)| *m / 60.0 <= h).map(|(_, _, n)| g(*n)).sum();
    let later: f64 = ONE_TIME_LATER
        .iter()
        .map(|(qs, from, to)| {
            let share = if h >= *to { 1.0 } else if h < *from { 0.0 } else { (h - from) / (to - from) };
            qs.iter().map(|(_, n)| g(*n)).sum::<f64>() * share
        })
        .sum();
    150.0 + first + later
}

/// Prices a new student looks at (HL ids by the catalog; brooms and the ladder as the sims and shops price them).
fn price_list(db: &std::path::Path) -> Vec<(String, u32)> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let vendors = VendorCatalogRes::load_for_test(&conn, &items);
    let mut out: Vec<(String, u32)> = vec![];
    for id in ["WoundCleaning", "Edurus", "Maxima", "Recipe_Maxima", "AutoDamagePotion", "InvisibilityPotion"] {
        out.push((crate::quests::model::item_label(id), items.buy_price(id)));
    }
    out.push(("Spintwitches' cheapest broom (launch-readiness §1)".into(), 120));
    for (n, g) in [("Broom Upgrade 1", 200), ("Broom Upgrade 2", 800), ("Broom Upgrade 3", 1500)] {
        out.push((n.into(), g));
    }
    // Gladrags (HL `AugustusHill`): the gear it lists, by price.
    let mut gear: Vec<u32> = vendors.gear_prices("AugustusHill", &items);
    gear.sort_unstable();
    if !gear.is_empty() {
        out.push((format!("Gladrags gear ({} pieces): cheapest", gear.len()), gear[0]));
        out.push(("Gladrags gear: median".into(), gear[gear.len() / 2]));
        out.push(("Gladrags gear: dearest".into(), gear[gear.len() - 1]));
    }
    for (i, (t, p)) in crate::sinks::titles().iter().enumerate() {
        if i == 0 || i + 1 == crate::sinks::titles().len() {
            out.push((format!("title \"{t}\""), *p));
        }
    }
    out.push(("vault tier 1".into(), crate::sinks::vault_tier_prices().first().copied().unwrap_or(0)));
    out
}

/// The launch economy tables (`--ignored --nocapture`).
#[test]
#[ignore = "launch economy tables (minutes): cargo test -p server launch_world_sim -- --ignored --nocapture"]
fn launch_world_sim() {
    let Some(db) = game_db() else {
        println!("launch_world_sim: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("LAUNCH_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let players: Vec<usize> = std::env::var("LAUNCH_PLAYERS").ok().map_or(vec![20, 60, 150], |v| v.split(',').filter_map(|p| p.parse().ok()).collect());
    println!("rc78 launch world (crowd world, rc76 dungeon hour, 28 days of 4 h; means over {seeds} seeds); dungeon hour by band {:?}", dungeon_hours(Switches::ON));
    println!("| players | world | created g/ph | destroyed g/ph | 4-wk ratio | week 1 | commission g/day | sinks g/ph (titles, vault, banner) |");
    println!("|---:|---|---:|---:|---:|---:|---:|---|");
    let mut detail: Vec<String> = vec![];
    let mut spend: BTreeMap<(&str, usize), Vec<(u8, Role, f64)>> = BTreeMap::new();
    for &p in &players {
        for (label, launch, years, board, sinks) in rows() {
            let outs: Vec<Out> = (0..seeds).map(|s| world(p, launch, years, &board, sinks, s, &db)).collect();
            let k = seeds as f64;
            let ph = outs.iter().map(per_h).sum::<f64>() / k;
            let dph = outs.iter().map(|o| destroyed(o) as f64 / (o.players as f64 * DAY_H as f64 * o.days as f64)).sum::<f64>() / k;
            let r = outs.iter().map(|o| o.ratio()).sum::<f64>() / k;
            let w1 = outs.iter().map(|o| o.week1()).sum::<f64>() / k;
            let com = outs.iter().map(|o| o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64).sum::<f64>() / k;
            let hours: f64 = outs.iter().map(|o| o.players as f64 * DAY_H as f64 * o.days as f64).sum();
            let sk: Vec<String> = (0..3).map(|i| format!("{:.1}", outs.iter().map(|o| o.sinks.0[i] as f64).sum::<f64>() / hours)).collect();
            println!("| {p} | {label} | {ph:.1} | {dph:.1} | {r:.3} | {w1:.3} | {com:.0} | {} |", sk.join(", "));
            let (fa, si) = shares(&outs);
            detail.push(format!("{p} {label}\n    faucets: {}\n    sinks:   {}", share_line(&fa), share_line(&si)));
            spend.insert((label, p), outs.iter().flat_map(|o| o.spendable.iter().copied()).collect());
        }
    }
    println!("\nWhere gold comes from and goes (g a player-hour, share):");
    for d in detail {
        println!("{d}");
    }
    // Affordability: a new student's one-time gold plus the launch Y1-2 world's spendable rate.
    println!("\nSpendable a play-hour, Years 1-2 (launch board + sinks world): what a student holds at the end plus what it chose to spend, less the 150 g start, over its hours");
    let mut rates: BTreeMap<String, f64> = BTreeMap::new();
    for &p in &players {
        let Some(v) = spend.get(&("sinks Y1-2", p)) else { continue };
        let mut by: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for (_, role, g) in v {
            by.entry(format!("{role:?}")).or_default().push(*g);
            by.entry("all".into()).or_default().push(*g);
        }
        let line: Vec<String> = by
            .iter_mut()
            .map(|(r, g)| {
                g.sort_by(|a, b| a.total_cmp(b));
                let med = g[g.len() / 2];
                if p == players[0] {
                    rates.insert(r.clone(), med);
                }
                format!("{r} median {med:.1} (p10 {:.1}, p90 {:.1})", g[g.len() / 10], g[(g.len() * 9) / 10])
            })
            .collect();
        println!("  {p} players: {}", line.join("; "));
    }
    let all = rates.get("all").copied().unwrap_or(0.0);
    println!("\nWhat a new student can have to spend after 1, 5, 20 hours (one-time gold + {all:.1} g/h median spendable at {} players):", players[0]);
    for h in [1.0, 5.0, 20.0] {
        let g = one_time_gold(h) + all * h;
        let afford: Vec<String> = price_list(&db).into_iter().filter(|(_, p)| (*p as f64) <= g).map(|(n, p)| format!("{n} {p}")).collect();
        println!("  {h:>4} h: ~{g:.0} g (one-time {:.0}); affords: {}", one_time_gold(h), afford.join(", "));
    }
    println!("\nPrices:");
    for (n, p) in price_list(&db) {
        println!("  {n}: {p} g");
    }
}

/// Who sells each board item, its floor and the pay an order offers (no Exchange history; Market Day; a full
/// median), against the shop cap (`--ignored --nocapture`).
#[test]
#[ignore = "launch board table: cargo test -p server launch_board_table -- --ignored --nocapture"]
fn launch_board_table() {
    let Some(db) = game_db() else { return };
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let vendors = VendorCatalogRes::load_for_test(&conn, &items);
    let shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    let mut ids: Vec<String> = commissions::parse_board(&COMMISSIONS.get()).into_iter().chain(commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.get())).map(|r| r.1).collect();
    for extra in ["Wolf_Byproduct", "Spider_Fang", "TrollMucus", "Dugbog_Pellet", "LeechJuice", "HorklumpJuice", "LacewingFlies", "AshwinderEggs", "Fluxweed_Byproduct", "Shrivelfig_Byproduct", "LeapingToadstool_Byproduct", "Dittany_Byproduct", "ChompingCabbage_Byproduct", "StenchOfTheDead", "Edurus", "WoundCleaning", "Fertiliser"] {
        ids.push(extra.into());
    }
    ids.sort();
    ids.dedup();
    println!("| item | base g | sold by | shop floor | cap | pay (no history) | pay Sat. | pay (full median) | pay Sat. (full) | loop before | loop after |");
    println!("|---|---:|---|---:|---:|---:|---:|---:|---:|---|---|");
    for id in ids {
        let base = items.buy_price(&id);
        let by: Vec<String> = shops.lines.keys().filter(|(_, i)| *i == id).map(|(v, _)| v.clone()).collect();
        let floor = shops.lines.iter().filter(|((_, i), _)| *i == id).map(|(_, l)| super::stock::unit_price(l.base, f32::MAX, l.target, 1.0)).min();
        let cap = commissions::shop_cap(&id, Some(&shops));
        let nh = commissions::unit_pay((base as f32 * commissions::COMMISSION_NO_HISTORY_FRAC.get()).round() as u32, 1.0, false);
        let nh_sat = commissions::unit_pay((base as f32 * commissions::COMMISSION_NO_HISTORY_FRAC.get()).round() as u32, 1.0, true);
        let full = commissions::unit_pay(base, 1.0, false);
        let full_sat = commissions::unit_pay(base, 1.0, true);
        let before = floor.is_some_and(|f| full_sat > f);
        let after = floor.is_some_and(|f| cap.map_or(full_sat, |c| full_sat.min(c)) > f);
        println!("| {id} | {base} | {} | {} | {} | {nh} | {nh_sat} | {full} | {full_sat} | {} | {} |", if by.is_empty() { "-".into() } else { by.join(" ") }, floor.map_or("-".into(), |f| f.to_string()), cap.map_or("-".into(), |c| c.to_string()), if before { "yes" } else { "no" }, if after { "yes" } else { "no" });
    }
}

/// rc78 gate (20 players, seed 0): the Room-closed board leaves gold as hard to get as the launch world it
/// replaces the dead orders of (created per player-hour within 1 g of it), the 4-week ratio no worse than that
/// world's (1.060 at seed 0; 1.05 when it was lower) and inside 1.00-1.15, no order
/// lets a shop's goods be delivered for more than the shop asks, and the sinks destroy gold without making any.
#[test]
fn launch_world_holds() {
    let Some(db) = game_db() else {
        println!("launch_world_holds: no HL data on this machine; skipped");
        return;
    };
    let base = world(20, true, (1, 7), &COMMISSIONS.get(), false, 0, &db);
    let board = world(20, true, (1, 7), &COMMISSIONS_ROOM_CLOSED.get(), false, 0, &db);
    let sinks = world(20, true, (1, 7), &COMMISSIONS_ROOM_CLOSED.get(), true, 0, &db);
    let (b, a, s) = (per_h(&base), per_h(&board), per_h(&sinks));
    let com = |o: &Out| o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64;
    println!(
        "launch at 20 players: baseline {b:.1} g a player-hour (4 weeks {:.3}, commissions {:.0} g/day); Room-closed board {a:.1} ({:.3}, {:.0} g/day); + sinks {s:.1} ({:.3}; titles/vault/banner {:?} g)",
        base.ratio(),
        com(&base),
        board.ratio(),
        com(&board),
        sinks.ratio(),
        sinks.sinks.0
    );
    assert!((a - b).abs() <= 1.0, "the Room-closed board keeps gold as hard to get: {b:.1} -> {a:.1} g a player-hour");
    // The launch world itself runs at 1.059 (rc78 notes): the board may not make it worse, and stays in §1.2's band.
    assert!(board.ratio() <= base.ratio().max(1.05) + 0.002, "created / destroyed {:.3} (launch world {:.3})", board.ratio(), base.ratio());
    assert!((1.0..=1.15).contains(&board.ratio()), "created / destroyed {:.3}", board.ratio());
    assert!((s - a).abs() <= 1.0, "the sinks make no gold: {a:.1} -> {s:.1}");
    // The sim's students spend what is above their reserve either way (gear before rc78), so the sinks move that
    // spending onto themselves: the ratio stays where it was (within noise) and their own rows are the destroyed gold.
    assert!((sinks.ratio() - board.ratio()).abs() <= 0.01, "the sinks leave the ratio in place: {:.3} -> {:.3}", board.ratio(), sinks.ratio());
    assert!(sinks.sinks.0.iter().sum::<i64>() > 0, "someone bought a title, a vault tier or gave to a banner");
    // rc124 (`vivarium.care_outside_room`): keepers collecting every cycle with the Room closed reach gold only through
    // budgeted taps (the smuggler, the capped buy-back): at most 8 g a player-hour over the world without them, and
    // under the 85 g ceiling.
    let mut c = world_cfg(20, true, (1, 7), &COMMISSIONS_ROOM_CLOSED.get(), true, 0);
    c.launch_keepers = false;
    let growers = run(&c, &db);
    c.launch_keepers = true;
    let keepers = run(&c, &db);
    let (g, k) = (per_h(&growers), per_h(&keepers));
    println!("launch at 20 players, keepers in the Overland: {g:.1} -> {k:.1} g a player-hour ({:+.1}); hair made {}; 4 weeks {:.3}", k - g, keepers.hair_made(), keepers.ratio());
    assert!(keepers.hair_made() > 0, "the keepers collected");
    assert!(k <= g + 8.0 && k <= 85.0, "keepers with the Room closed: {g:.1} -> {k:.1} g a player-hour");
    assert!((1.0..=1.15).contains(&keepers.ratio()), "created / destroyed {:.3}", keepers.ratio());
    // Loom-sink pass (`loom.outside_room`): the Loom at Gladrags takes the fighters' hair from the keepers (bought on the
    // Exchange or at the smuggler's table) and makes no gold: created gold a player-hour no higher than with it shut.
    c.launch_loom = false;
    let shut = run(&c, &db);
    let kind = |o: &Out, k: &str| o.by.get(k).copied().unwrap_or(0) as f64 / o.days as f64;
    let ls = per_h(&shut);
    println!(
        "launch at 20 players, the Loom at Gladrags: {ls:.1} -> {k:.1} g a player-hour ({:+.1}); 4 weeks {:.3} -> {:.3}; keepers' hair held at the end {} -> {} of {} -> {}; smuggler paid {:.0} -> {:.0} g/day, sold {:.0} -> {:.0} g/day",
        k - ls,
        shut.ratio(),
        keepers.ratio(),
        shut.keeper_hair_held,
        keepers.keeper_hair_held,
        shut.hair_made(),
        keepers.hair_made(),
        kind(&shut, "smuggler"),
        kind(&keepers, "smuggler"),
        -kind(&shut, "smuggler_buy"),
        -kind(&keepers, "smuggler_buy")
    );
    assert!(k <= ls + 1.0, "the Gladrags Loom makes gold no easier: {ls:.1} -> {k:.1} g a player-hour");
    // No order pays more for a shop's goods than the shop's floor (the arbitrage loop is closed).
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let vendors = VendorCatalogRes::load_for_test(&conn, &items);
    let shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    if commissions::shop_cap("Maxima", Some(&shops)).is_some() {
        for (_, id, _) in commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.get()) {
            let floor = shops.lines.iter().filter(|((_, i), _)| *i == id).map(|(_, l)| super::stock::unit_price(l.base, f32::MAX, l.target, 1.0)).min();
            if let Some(f) = floor {
                let worst = commissions::capped(&id, commissions::unit_pay(items.buy_price(&id), 1.0, true), Some(&shops));
                assert!(worst < f, "{id}: an order pays {worst} g, a shop sells it from {f} g");
            }
        }
    }
    // The Room-closed board asks for nothing only the Room makes. Beast-loop pass: since rc124 kept beasts produce
    // outside the Room (`vivarium.care_outside_room`), so its beast by-product orders are filled by keepers.
    if !crate::vivarium::CARE_OUTSIDE_ROOM.get() {
        for (_, id, _) in commissions::parse_board(&COMMISSIONS_ROOM_CLOSED.get()) {
            assert!(items.item_type(&id).as_deref() != Some("BeastByProduct"), "{id} is a beast by-product");
        }
    }
}

/// Board sizing sweep (`LAUNCH_BOARDS`: boards separated by `;`, `LAUNCH_SEEDS`): 20 players, the launch world.
#[test]
#[ignore = "board sweep: LAUNCH_BOARDS='a;b' cargo test -p server launch_board_sweep -- --ignored --nocapture"]
fn launch_board_sweep() {
    let Some(db) = game_db() else { return };
    let seeds: u64 = std::env::var("LAUNCH_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let mut boards = vec![("baseline".to_owned(), COMMISSIONS.get())];
    for (i, b) in std::env::var("LAUNCH_BOARDS").unwrap_or_default().split(';').filter(|b| !b.trim().is_empty()).enumerate() {
        boards.push((format!("#{i}"), b.trim().to_owned()));
    }
    for (label, b) in boards {
        let outs: Vec<Out> = (0..seeds).map(|s| world(20, true, (1, 7), &b, false, s, &db)).collect();
        let k = seeds as f64;
        let s0 = &outs[0];
        println!(
            "{label}: {:.1} g/ph (seed 0 {:.1}), ratio {:.3} (seed 0 {:.3}), commission {:.0} g/day | {b}",
            outs.iter().map(per_h).sum::<f64>() / k,
            per_h(s0),
            outs.iter().map(|o| o.ratio()).sum::<f64>() / k,
            s0.ratio(),
            outs.iter().map(|o| o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64).sum::<f64>() / k
        );
    }
}

/// rc123: the first hour pays what play paid (rc121: 440 g of one-time gold by 66 min), the totals are the
/// catalog's (Year 1: the chain 240, errands 330 without the exam, assignments 180), and the curve follows
/// `quests.one_time_gold_scale` (default 0.5 since rc124; the amounts below are at 1).
#[test]
fn one_time_gold_follows_the_first_hours() {
    let full = |h: f64| one_time_gold_at(h, 1.0);
    assert_eq!(full(0.0), 150.0);
    assert_eq!(full(1.0), 150.0 + 130.0 + 190.0 + 60.0, "everything rc121 reached by 60 min");
    assert_eq!(full(66.2 / 60.0), 150.0 + 440.0, "rc121's 66 minutes");
    assert!((full(5.0) - (590.0 + 50.0 + 140.0 * 2.0 / 7.0 + 120.0 * 3.0 / 20.0)).abs() < 1e-6);
    assert_eq!(full(30.0), 150.0 + 240.0 + 330.0 + 180.0);
    assert_eq!(one_time_gold_at(30.0, 0.5), 150.0 + 375.0);
    assert_eq!(one_time_gold(30.0), one_time_gold_at(30.0, 0.5), "the default halves it");
    assert_eq!(one_time_gold_at(30.0, 0.0), 150.0);
    // The amounts are the catalog's (every place present, so no errand is dropped).
    let mut f = crate::quests::content::WorldFacts::default();
    for p in ["HOG_GreatHall", "HOG_HospitalWing", "HOG_Library", "HOG_Owlery", "HOG_TrophyRoom", "HOG_AstronomyTower", "HOG_BellTowers", "HOG_ClockTower", "HM_ThePlaza", "HM_Ollivanders", "HM_Honeydukes", "HM_ThreeBroomsticks", "HM_Zonkos", "HM_DogweednDeathcap", "HM_JPippensPotions"] {
        f.places.insert(p.into(), Default::default());
    }
    let (cat, _) = crate::quests::content::build_at(None, &f, 1.0);
    let gold = |id: &str| cat.quest(id).map(|q| q.rewards.iter().map(|r| if let crate::quests::model::Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>());
    let listed: Vec<(&str, u32)> = ONE_TIME_MEASURED.iter().map(|(q, _, g)| (*q, *g)).chain(ONE_TIME_LATER.iter().flat_map(|(qs, _, _)| qs.iter().copied())).collect();
    for (id, g) in &listed {
        assert_eq!(gold(id), Some(*g), "{id}");
    }
    // Every Year 1 one-time quest is in the curve but the end-of-year exam (Saturday, after a Year's Knowledge).
    if crate::quests::content::sharp_year_one() {
        for q in cat.quests.iter().filter(|q| matches!(q.kind, shared::quests::QuestKind::Starter | shared::quests::QuestKind::Side | shared::quests::QuestKind::Assignment) && q.min_year <= 1 && q.id != "side_exams") {
            assert!(listed.iter().any(|(id, _)| *id == q.id), "{} is not in the sim's one-time curve", q.id);
        }
    }
}
