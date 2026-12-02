//! Shelves pass: the launch world (`sim_launch`: the Room of Requirement closed, the Room-closed board, the rc78
//! sinks) before and after (1) commission deliveries going onto the shop's line while goods students make refill at
//! `economy.made_restock_frac`, and (2) the hamlet boards sharing the Hogsmeade board's promise
//! (`commissions::share_with_hamlets`). Deliveries add goods to shops and no gold; the hamlet orders come out of the
//! board, so created gold per player-hour must not rise.
//!
//! [`shelves_world_holds`] is the gate (needs the HL data; skipped without it).

use super::{
    sim_contraband::{Out, run},
    sim_e::{DAY_H, game_db},
    sim_fun2::per_h,
    sim_launch::world_cfg,
};
use crate::quests::commissions::COMMISSIONS_ROOM_CLOSED;

/// Seeds both arms run (one seed's paired difference swings about 1 g a player-hour: `sim_fun2::GATE_SEEDS`).
const SEEDS: std::ops::Range<u64> = 0..12;

fn world(years: (u8, u8), shelves: bool, hamlets: bool, seed: u64, db: &std::path::Path) -> Out {
    let mut c = world_cfg(20, true, years, &COMMISSIONS_ROOM_CLOSED.get(), true, seed);
    c.shelves = shelves;
    c.hamlets = hamlets;
    run(&c, db)
}

/// Gold a player-hour by kind.
fn per_kind(o: &Out, k: &str) -> f64 {
    o.by.get(k).copied().unwrap_or(0) as f64 / (o.players as f64 * DAY_H as f64 * o.days as f64)
}

/// Deliveries stock the shelves and the hamlets share the board: created gold a player-hour, averaged over [`SEEDS`],
/// no higher than the launch world's (within 0.25 g, the mean's noise), the 4-week ratio inside 1.00-1.15, at Years
/// 1-7 and in the launch month (Years 1-2); the commission gold paid no higher.
#[test]
fn shelves_world_holds() {
    let Some(db) = game_db() else {
        println!("shelves_world_holds: no HL data on this machine; skipped");
        return;
    };
    for years in [(1u8, 7u8), (1, 2)] {
        let mut sums = [[0.0f64; 4]; 3];
        for seed in SEEDS {
            for (arm, (shelves, hamlets)) in [(false, false), (true, false), (true, true)].into_iter().enumerate() {
                let o = world(years, shelves, hamlets, seed, &db);
                let v = [per_h(&o), o.ratio(), per_kind(&o, "commission"), -per_kind(&o, "buy")];
                for (s, x) in sums[arm].iter_mut().zip(v) {
                    *s += x;
                }
                if seed == 0 && arm == 2 {
                    let before = world(years, false, false, 0, &db);
                    let mut kinds: std::collections::BTreeSet<&String> = before.by.keys().collect();
                    kinds.extend(o.by.keys());
                    let moved: Vec<String> = kinds
                        .into_iter()
                        .filter_map(|k| {
                            let (b, a) = (per_kind(&before, k), per_kind(&o, k));
                            ((a - b).abs() >= 0.1).then(|| format!("{k} {b:.2} -> {a:.2}"))
                        })
                        .collect();
                    println!("shelves Years {}-{}, seed 0, g a player-hour by kind that moved: {}", years.0, years.1, moved.join(", "));
                }
            }
        }
        let k = SEEDS.end as f64;
        let m = sums.map(|a| a.map(|x| x / k));
        for (label, r) in ["before", "deliveries stock the shelves", "+ hamlet boards"].iter().zip(&m) {
            println!(
                "shelves Years {}-{}, mean of {} seeds, {label}: created {:.2} g a player-hour, 4 weeks {:.3}, commissions {:.2} g a player-hour, buys {:.2} g a player-hour",
                years.0, years.1, SEEDS.end, r[0], r[1], r[2], r[3]
            );
        }
        let (b, s, h) = (m[0], m[1], m[2]);
        assert!(s[0] <= b[0] + 0.25, "deliveries on the shelves make gold no easier: {:.2} -> {:.2} g a player-hour", b[0], s[0]);
        assert!(h[0] <= b[0] + 0.25, "hamlet boards make gold no easier: {:.2} -> {:.2} g a player-hour", b[0], h[0]);
        assert!(h[2] <= b[2] + 0.25, "the hamlets' orders come out of the board: commissions {:.2} -> {:.2} g a player-hour", b[2], h[2]);
        for r in [s, h] {
            assert!((1.0..=1.15).contains(&r[1]), "created / destroyed {:.3}", r[1]);
        }
    }
}

/// Diagnostic: the lore world (`sim_fun2`) with and without the Market Day crowd, each with and without the hamlet
/// boards: created gold by kind (g a player-hour, mean of 10 seeds).
#[test]
#[ignore = "shelves diagnostic: cargo test -p server shelves_crowd_kinds -- --ignored --nocapture"]
fn shelves_crowd_kinds() {
    let Some(db) = game_db() else { return };
    let mut rows: Vec<(String, std::collections::BTreeMap<String, f64>)> = vec![];
    for crowd in [0.0, super::sim_fun2::crowd_share()] {
        for hamlets in [false, true] {
            let mut by: std::collections::BTreeMap<String, f64> = Default::default();
            for seed in 0..10 {
                let mut c = super::sim_contraband::Cfg::new("crowd", 20, true, super::sim_contraband::Rule::NightOnly, crate::contraband::SMUGGLER.get().0);
                c.lore = true;
                c.crowd = crowd;
                c.seed = seed;
                c.hamlets = hamlets;
                let o = run(&c, &db);
                for k in o.by.keys() {
                    *by.entry(k.clone()).or_default() += per_kind(&o, k) / 10.0;
                }
                *by.entry("= created".into()).or_default() += per_h(&o) / 10.0;
            }
            rows.push((format!("crowd {crowd:.2} hamlets {hamlets}"), by));
        }
    }
    let kinds: std::collections::BTreeSet<String> = rows.iter().flat_map(|r| r.1.keys().cloned()).collect();
    println!("{:<18} {}", "kind", rows.iter().map(|r| format!("{:>26}", r.0)).collect::<String>());
    for k in kinds {
        println!("{k:<18} {}", rows.iter().map(|r| format!("{:>26.2}", r.1.get(&k).copied().unwrap_or(0.0))).collect::<String>());
    }
}
