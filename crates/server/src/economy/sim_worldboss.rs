//! rc102 (`scratch\notes\rc102-worldboss-protocol.md`): world bosses (`crate::worldboss`) in the launch world.
//!
//! The launch world of rc78 (`sim_launch`: the Room closed, the Room-closed board, the rc78 sinks; `sim_tiers`'
//! craft tiers on) with and without world-boss loot. Every fighter takes [`BUNDLES`] bundles a real week: one per
//! foe of HL's ten troll and dark-wizard Infamous Foes, the most `worldboss.loot_weekly` lets a character loot
//! (an upper bound: every fighter meets every foe every week). A bundle is one piece of HL's `E_NamedEnemy` roll,
//! Epic or Legendary, never cut to Rare by the account's daily allowance (another upper bound), sold at once, and
//! `worldboss.drops` Troll Mucus on the trolls' share. World bosses pay no gold: the goods reach gold only through
//! the capped vendor buy-back (or the Exchange, a transfer), so created gold per player-hour must not rise.
//!
//! [`world_boss_world_holds`] is the gate (needs the HL data; skipped without it).

use super::{
    Switches,
    sim_contraband::{Cfg, Out, Rule, run},
    sim_e::{DAY_H, game_db},
    sim_fun2::{crowd_share, dungeon_hours, per_h},
};
use crate::{contraband, quests::commissions::COMMISSIONS_ROOM_CLOSED};

/// One bundle per foe a week (HL's 3 troll and 7 dark-wizard Infamous Foes, the `worldboss` roster).
const BUNDLES: u32 = 10;

fn world(years: (u8, u8), bundles: u32, db: &std::path::Path) -> Out {
    let mut c = Cfg::new("worldboss", 20, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.lore = true;
    c.crowd = crowd_share();
    c.dungeon = Some(dungeon_hours(Switches::ON));
    c.launch = true;
    c.years = years;
    c.board = COMMISSIONS_ROOM_CLOSED.get();
    c.sinks = true;
    c.tiers = true;
    c.world_boss = bundles;
    run(&c, db)
}

/// World-boss goods add no gold: created gold a player-hour within 1 g of the world without them, the 4-week created
/// ÷ destroyed no worse (within 0.01) and inside 1.00-1.15, at Years 1-7 and in the launch month (1-2).
#[test]
fn world_boss_world_holds() {
    let Some(db) = game_db() else {
        println!("world_boss_world_holds: no HL data on this machine; skipped");
        return;
    };
    for years in [(1u8, 7u8), (1, 2)] {
        let (before, after) = (world(years, 0, &db), world(years, BUNDLES, &db));
        let (b, a) = (per_h(&before), per_h(&after));
        let h = (after.players as f64 * DAY_H as f64 * after.days as f64).max(1.0);
        let (bundles, pieces, paid, mucus) = after.world_boss;
        println!(
            "world bosses Years {}-{}: created {b:.2} -> {a:.2} g a player-hour; 4 weeks {:.3} -> {:.3}; {bundles} bundles, {pieces} pieces sold for {paid} g ({:.2} g a player-hour, avg {:.1} g), {mucus} Troll Mucus",
            years.0,
            years.1,
            before.ratio(),
            after.ratio(),
            paid as f64 / h,
            paid as f64 / pieces.max(1) as f64
        );
        assert_eq!(before.world_boss.0, 0);
        assert!(bundles > 0 && pieces > 0, "fighters took world-boss loot: {:?}", after.world_boss);
        assert!(a <= b + 1.0, "gold no easier with world bosses: {b:.2} -> {a:.2} g a player-hour");
        assert!(after.ratio() <= before.ratio() + 0.01, "created / destroyed {:.3} -> {:.3}", before.ratio(), after.ratio());
        assert!((1.0..=1.15).contains(&after.ratio()), "created / destroyed {:.3}", after.ratio());
    }
}
