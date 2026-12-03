//! Fight-drop pass: what the launch world makes of every raw good an active player-hour against what it takes, and
//! the fighters' drops in particular.
//!
//! Supply and the takers the gold sims model come from the launch world (`sim_audit::launch_with`, 20 players, one seed,
//! 28 days of `DAY_H` hours): `made`, brewed (`used`), board and Market Day crowd orders, the capped buy-back
//! (`shop_sell`, an outlet), the Exchange and what is held at the end. The castle requests a student is offered
//! (`sim_byproducts::request_units_a_day`) and the Potions classroom's standing order (`quests.stores_*`) are added on
//! top: the gold sims don't model hand-ins. The standing order pays house points only, so no gold check moves.
//!
//! `cargo test -p server fight_drop_intake -- --nocapture` prints the tables.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    sim_audit::{item_rates, launch_with},
    sim_byproducts::{facts, request_units_a_day},
    sim_contraband::FIGHT_DROPS_H,
    sim_e::{DAY_H, game_db},
};
use crate::quests::{
    content,
    model::{Matcher, Reward},
    requests::{self, STORES},
};

#[test]
fn fight_drop_intake() {
    let Some(db) = game_db() else {
        println!("fight_drop_intake: no HL data on this machine; skipped");
        return;
    };
    let o = launch_with(20, 0, &db, &|_| {});
    let player_h = o.players as f64 * DAY_H as f64 * o.days as f64;

    // ---- Every raw good: made against taken (the survey) ----
    let mut by: BTreeMap<String, BTreeMap<&str, f64>> = BTreeMap::new();
    for ((_, item), paths) in &o.flows.items {
        let e = by.entry(item.clone()).or_default();
        for (p, (u, _)) in paths {
            *e.entry(*p).or_default() += *u as f64;
        }
    }
    let mut rows: Vec<(String, f64, f64, f64, f64)> = by
        .iter()
        .filter_map(|(i, m)| {
            let g = |p: &str| m.get(p).copied().unwrap_or(0.0) / player_h;
            (g("made") > 0.0).then(|| (i.clone(), g("made"), g("used") + g("commission") + g("crowd") + g("refined"), g("shop_sell"), m.get("held").copied().unwrap_or(0.0) / o.players as f64))
        })
        .collect();
    rows.sort_by(|a, b| (b.1 - b.2).total_cmp(&(a.1 - a.2)));
    println!("Launch world, 20 players, a player-hour (held: units at the end a student):");
    println!("| good | made | taken (brewed, orders) | taken % | buy-back | held |\n|---|---:|---:|---:|---:|---:|");
    for (i, made, taken, sold, held) in &rows {
        println!("| {i} | {made:.2} | {taken:.2} | {:.0} % | {sold:.2} | {held:.0} |", 100.0 * taken / made);
    }

    // ---- The fighters' drops ----
    let (cat, _) = content::build(None, &facts());
    let drops: BTreeSet<String> = FIGHT_DROPS_H.iter().map(|d| d.0.to_owned()).collect();
    let stores = cat.quest(STORES).expect("the stores order is on by default");
    let Matcher::HandIn { items, .. } = &stores.objectives[0].matcher else { panic!("a hand-in") };
    let year = requests::standing(STORES).unwrap().year;
    let stores_h = stores.objectives[0].need as f64 / (7.0 * DAY_H as f64) * (year..=7).count() as f64 / 7.0;
    let req_h = request_units_a_day(&cat, &drops, 60, 6, &[]) / DAY_H as f64;
    let (mut made, mut taken) = (0.0, 0.0);
    println!("\nFight drops a player-hour:\n| drop | made | brewed | orders | buy-back | held a student |\n|---|---:|---:|---:|---:|---:|");
    for d in &drops {
        let (v, _) = item_rates(std::slice::from_ref(&o), d);
        made += v[0];
        taken += v[1] + v[2] + v[3];
        println!("| {d} | {:.2} | {:.2} | {:.2} | {:.2} | {:.0} |", v[0], v[1], v[2], v[4], v[5] * player_h / o.players as f64);
    }
    let before = taken + req_h;
    let after = before + stores_h;
    println!("| castle requests | | | {req_h:.2} | | |");
    println!("| standing order ({} a week, Year {year}+) | | | {stores_h:.2} | | |", stores.objectives[0].need);
    println!("  made {made:.2}; taken before {before:.2} ({:.0} %), after {after:.2} ({:.0} %)", 100.0 * before / made, 100.0 * after / made);
    let fighters = o.flows.bots.iter().filter(|((r, _), _)| r == "Fighter").map(|(_, n)| *n).sum::<usize>() as f64 / o.players as f64;
    println!("  fighters {:.0} % of students; the rest's weekly order, bought from fighters: {:.1} units a fighter-hour at most", 100.0 * fighters, (1.0 - fighters) * stores_h / fighters.max(1e-9));

    // The order takes every drop a fighter brings home, pays no Galleons, and takes several times what the world took.
    let missing: Vec<&String> = drops.iter().filter(|d| !items.contains(d)).collect();
    assert!(missing.is_empty(), "the stores order leaves out {missing:?}");
    assert!(stores.rewards.iter().all(|r| matches!(r, Reward::HousePoints(_))), "the stores order pays no Galleons: {:?}", stores.rewards);
    assert!(after >= 3.0 * before && after >= 0.25 * made, "fight drops: the world takes {after:.2} a player-hour of {made:.2} made ({before:.2} before)");
}
