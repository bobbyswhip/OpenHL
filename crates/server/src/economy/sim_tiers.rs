//! rc98 (`scratch\notes\rc98-craft-tiers-protocol.md`): progression §7.1's craft tiers in the launch world.
//!
//! The launch world of rc78 (`sim_launch`: the Room of Requirement closed, the Room-closed board, the rc78
//! sinks) with and without the tiers. With them every grower and brewer is a master of their craft at the skill
//! their Year allows (15 × Year): an upper bound on the extra goods. Growers: 25 quicker pots, 50 six a harvest
//! for five, 75 a fourth greenhouse pot, with no extra seeds bought; brewers: 50 a bottle more 15 % of the time.
//! The goods reach gold only through the capped paths (vendor buy-back, the budgeted commission board, the
//! Market Day crowd's pot) or the Exchange (a transfer), so created gold per player-hour must not rise.
//!
//! [`craft_tiers_world_holds`] is the gate (needs the HL data; skipped without it). rc101 adds a third world: the
//! tiers with Exceptional potions (Potioneering 75 masters, Years 5-7 here), which reach gold only as their plain
//! potion at the shop (same pay, same daily buy-back) or as an Exchange transfer (taxed), never a commission.

use super::{
    Switches,
    sim_contraband::{Cfg, Out, Rule, run},
    sim_e::{DAY_H, game_db},
    sim_fun2::{crowd_share, dungeon_hours, per_h},
};
use crate::{contraband, quests::commissions::COMMISSIONS_ROOM_CLOSED};

/// The launch world (rc78's "sinks" row) for `years`, with or without the tiers.
fn world(years: (u8, u8), tiers: bool, exceptional: bool, db: &std::path::Path) -> Out {
    world_seeded(years, tiers, exceptional, 0, db)
}

/// rc108: [`world`] on another seed (the contraband sim's night and smuggler draws).
fn world_seeded(years: (u8, u8), tiers: bool, exceptional: bool, seed: u64, db: &std::path::Path) -> Out {
    let mut c = Cfg::new("tiers", 20, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.lore = true;
    c.crowd = crowd_share();
    c.dungeon = Some(dungeon_hours(Switches::ON));
    c.launch = true;
    c.years = years;
    c.board = COMMISSIONS_ROOM_CLOSED.get();
    c.sinks = true;
    c.tiers = tiers;
    c.exceptional = exceptional;
    c.seed = seed;
    run(&c, db)
}

/// rc108: seeds the Exceptional ratio comparison averages over (both arms on each).
const EXC_SEEDS: u64 = 5;

/// Gold a player-hour by kind (the taps the goods can reach).
fn taps(o: &Out) -> String {
    let h = (o.players as f64 * DAY_H as f64 * o.days as f64).max(1.0);
    o.by.iter().filter(|(k, g)| **g > 0 && !super::ledger::is_transfer(k)).map(|(k, g)| format!("{k} {:.2}", *g as f64 / h)).collect::<Vec<_>>().join(", ")
}

/// The tiers add goods and no gold: created gold a player-hour within 1 g of the launch world's, the 4-week
/// created ÷ destroyed no worse (within 0.01) and inside 1.00-1.15, at Years 1-7 and in the launch month (1-2).
#[test]
fn craft_tiers_world_holds() {
    let Some(db) = game_db() else {
        println!("craft_tiers_world_holds: no HL data on this machine; skipped");
        return;
    };
    for years in [(1u8, 7u8), (1, 2)] {
        let (before, after) = (world(years, false, false, &db), world(years, true, false, &db));
        let (b, a) = (per_h(&before), per_h(&after));
        println!(
            "tiers Years {}-{}: created {b:.2} -> {a:.2} g a player-hour ({:+.2}); 4 weeks {:.3} -> {:.3}; extra units {}\n  taps before: {}\n  taps after:  {}",
            years.0,
            years.1,
            a - b,
            before.ratio(),
            after.ratio(),
            after.tier_units,
            taps(&before),
            taps(&after)
        );
        assert_eq!(before.tier_units, 0);
        // rc124: at Years 1-2 (skill 30) the only tier is Herbology 25's 10 % quicker pots, which adds nothing to a
        // grower who tends every 30 min (`sim_grow`); Potioneering 50 is Year 4.
        if years.1 >= 4 {
            assert!(after.tier_units > 0, "the tiers made goods");
        } else {
            assert_eq!(after.tier_units, 0, "nothing to gain from the tiers by Year {}", years.1);
        }
        // rc124, measured over seeds 0-29 at Years 1-7: Herbology 75's fourth pot and Herbology 50's +1 a harvest sell
        // into the buy-back. With the launch world's keepers (`Cfg::launch_keepers`) +0.56 (sd 0.19, +0.24 to +1.00;
        // seed 0 +0.37): their accounts' buy-back cap is already taken by hair. Without keepers it was +1.25 (sd 0.05).
        // The 85 g ceiling is `contraband_sim_holds`'.
        assert!(a <= b + 1.0, "gold no easier with the tiers: {b:.2} -> {a:.2} g a player-hour");
        assert!(after.ratio() <= before.ratio() + 0.01, "created / destroyed {:.3} -> {:.3}", before.ratio(), after.ratio());
        assert!((1.0..=1.15).contains(&after.ratio()), "created / destroyed {:.3}", after.ratio());
        // rc101: Exceptional potions add trade between players, not created gold.
        let exc = world(years, true, true, &db);
        let e = per_h(&exc);
        let (made, bought, paid) = exc.exceptional;
        println!(
            "exceptional Years {}-{}: created {a:.2} -> {e:.2} g a player-hour; 4 weeks {:.3} -> {:.3}; brewed {made}, bought by fighters {bought} for {paid} g (avg {:.1} g)
  taps: {}",
            years.0,
            years.1,
            after.ratio(),
            exc.ratio(),
            paid as f64 / bought.max(1) as f64,
            taps(&exc)
        );
        if years.1 >= 5 {
            assert!(made > 0 && bought > 0, "masters brew them and fighters buy them: {:?}", exc.exceptional);
        } else {
            assert_eq!(made, 0, "nobody reaches Potioneering 75 by Year {}", years.1);
        }
        assert!(e <= a + 0.25, "Exceptional potions create no gold: {a:.2} -> {e:.2} g a player-hour");
        // rc108: the 4-week ratio on one seed at 20 players swings 0.01-0.02 between neighbouring worlds, as much as
        // the tolerance; both arms run on the same `EXC_SEEDS` seeds and their means are compared.
        let (mut ra, mut re) = (vec![], vec![]);
        for seed in 0..EXC_SEEDS {
            let (t, x) = if seed == 0 { (after.ratio(), exc.ratio()) } else { (world_seeded(years, true, false, seed, &db).ratio(), world_seeded(years, true, true, seed, &db).ratio()) };
            ra.push(t);
            re.push(x);
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let (ma, me) = (mean(&ra), mean(&re));
        let fmt = |v: &[f64]| v.iter().map(|r| format!("{r:.3}")).collect::<Vec<_>>().join(" ");
        println!("exceptional Years {}-{}: 4-week ratio by seed, tiers {} (mean {ma:.4}), Exceptional {} (mean {me:.4})", years.0, years.1, fmt(&ra), fmt(&re));
        assert!(me <= ma + 0.01, "created / destroyed over {EXC_SEEDS} seeds {ma:.4} -> {me:.4}");
        assert!((1.0..=1.15).contains(&me), "created / destroyed over {EXC_SEEDS} seeds {me:.4}");
    }
}

/// rc140 diagnostic: the tiers' and Exceptional potions' created-gold deltas on seeds 0-9 (the gate reads seed 0).
#[test]
#[ignore = "rc140 tiers seeds: cargo test -p server rc140_tiers_seeds -- --ignored --nocapture"]
fn rc140_tiers_seeds() {
    let Some(db) = game_db() else { return };
    let (mut dt, mut de) = (vec![], vec![]);
    for seed in 0..10 {
        let (b, a, e) = (per_h(&world_seeded((1, 7), false, false, seed, &db)), per_h(&world_seeded((1, 7), true, false, seed, &db)), per_h(&world_seeded((1, 7), true, true, seed, &db)));
        println!("seed {seed}: base {b:.2}, tiers {a:+.2}, exceptional {:+.2}", e - a, a = a - b);
        dt.push(a - b);
        de.push(e - a);
    }
    println!("mean tiers {:+.2}, exceptional {:+.2}", dt.iter().sum::<f64>() / 10.0, de.iter().sum::<f64>() / 10.0);
}
