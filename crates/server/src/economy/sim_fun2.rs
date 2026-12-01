//! Fun pass 2 economy sims (`scratch\notes\fun2-protocol.md`, docs/design/fun-review.md §13).
//!
//! - [`fun2_pacing_sim`] (suite, no HL data): who the day's commission board and the night smuggler's
//!   budget go to. Players' 4-hour sessions are spread round the UTC day; one "reset player" plays
//!   00:00-04:00; snipers (one per 20 players) are online all day and deliver the moment anything opens.
//!   The real rules (`commissions::units_to_take_at`, `contraband::Book::left_for_paced`) run before
//!   (the integrity pass: 4 slices, no pace) and after (hourly slices, `economy.account_pace_floor`).
//! - [`fun2_world_sim`] (ignored: the tables) and [`fun2_world_holds`] (suite, needs the HL data): the
//!   contraband sim's whole economy (`sim_contraband::run`) at 20 / 60 / 150 players, before vs after:
//!   gold created a player-hour, the 4-week created ÷ destroyed, commission gold, the happening orders
//!   and the owl-order fees.
//! - [`fun2_group_cache_sim`] (suite): a study group's dungeon cache shared dungeon-wide pays the
//!   accounts no more than one roll (`groups::party::split_cache`).
//! - rc76 (launch economy): the dungeon rows. A fighter's dungeon hour measured through the real chest
//!   code on HL's pools (`sim::dungeon_hour`) under rc75's rules ("dgn rc75") and rc76's ("dungeon"),
//!   in the crowd world; [`dungeon_world_holds`] is the gate.

// Bots are indexed into parallel vectors.
#![allow(clippy::needless_range_loop)]

use std::collections::HashMap;

use super::sim_contraband::{Cfg, Rule, run};
use crate::{
    contraband::{self, SmugglerTable},
    quests::commissions::{Held, budget_for, parse_board, plan, scale_board, units_to_take_at},
    store::exchange::CommissionDay,
};

const DAY: i64 = 20_760;

/// One world's day of commissions and smuggler sales: the gold each account took.
struct DayOut {
    commission: Vec<u32>,
    smuggler: Vec<u32>,
    budget: u32,
    paid: u32,
}

/// Who plays when: regular players' 4-hour sessions spread round the UTC day; `resets` players who
/// play 00:00-04:00 (first after the reset); `snipers` who log in for a moment as each of the
/// integrity pass's slices opens (00:00, 06:00, 12:00, 18:00) and deliver first. Everyone carries
/// plenty of every wanted good and a stock of Unicorn hair for the smuggler.
#[derive(Clone, Copy)]
struct Roster {
    regulars: usize,
    resets: usize,
    snipers: usize,
}

impl Roster {
    fn of(n: usize) -> Self {
        let k = (n / 20).max(1);
        Roster { regulars: n - 2 * k, resets: k, snipers: k }
    }
    fn total(&self) -> usize {
        self.regulars + self.resets + self.snipers
    }
    /// Is player `p` playing at hour `h` (snipers first in each step)?
    fn online(&self, p: usize, h: f32) -> bool {
        if p < self.regulars {
            let s = (p as f32 * 24.0 / self.regulars as f32 + 0.37) % 24.0;
            (h - s).rem_euclid(24.0) < 4.0
        } else if p < self.regulars + self.resets {
            h < 4.0
        } else {
            h % 6.0 == 0.0
        }
    }
}

fn pacing_day(ro: Roster, tranches: u32, pace: f32) -> DayOut {
    let total = ro.total();
    let yesterday_s = total as i64 * 4 * 3600;
    let budget = budget_for(yesterday_s);
    let tpl = scale_board(&parse_board(&crate::quests::commissions::COMMISSIONS.get()), yesterday_s);
    let mut rows = plan(DAY, budget, &tpl, &[], |_| 30, false);
    let mut book = CommissionDay { day: DAY, budget, paid: 0, active_s: 0 };
    let mut delivered: HashMap<(String, usize), u32> = HashMap::new();
    let mut commission = vec![0u32; total];
    let mut smuggler = vec![0u32; total];
    let st = SmugglerTable { tranches, ..SmugglerTable::default() };
    let mut sbook = contraband::Book { yesterday_s, ..Default::default() };
    for step in 0..48 {
        let h = step as f32 * 0.5;
        let unix = DAY * 86_400 + (h * 3600.0) as i64 + 1;
        // Snipers first (waiting for the slice), then the reset players, then the rest.
        let mut online: Vec<usize> = (ro.regulars + ro.resets..total).chain(ro.regulars..ro.regulars + ro.resets).filter(|&p| ro.online(p, h)).collect();
        online.extend((0..ro.regulars).filter(|&p| ro.online(p, h)));
        for &p in &online {
            let account = p as i64 + 1;
            for r in 0..rows.len() {
                let mine = delivered.get(&(rows[r].id.clone(), p)).copied().unwrap_or(0);
                let (units, _held): (u32, Held) = units_to_take_at(10_000, &rows[r], mine, commission[p], &book, unix, tranches, pace);
                if units == 0 {
                    continue;
                }
                let gold = units * rows[r].unit_pay;
                rows[r].delivered += units;
                book.paid += gold;
                commission[p] += gold;
                *delivered.entry((rows[r].id.clone(), p)).or_default() += units;
            }
            // Unicorn hair to the smuggler, one at a time (~50 g), while he pays this account.
            while sbook.left_for_paced(&st, account, unix, pace) >= 50 {
                sbook.note(account, 50);
                smuggler[p] += 50;
            }
        }
    }
    DayOut { commission, smuggler, budget, paid: book.paid }
}

fn pct(mut v: Vec<u32>, q: f32) -> u32 {
    v.sort_unstable();
    v.get(((v.len() as f32 - 1.0) * q).round() as usize).copied().unwrap_or(0)
}

fn mean(v: &[u32]) -> u32 {
    (v.iter().map(|x| *x as u64).sum::<u64>() / v.len().max(1) as u64) as u32
}

/// The board and the smuggler reward being around, not being first after the reset.
#[test]
fn fun2_pacing_sim() {
    println!("fun2 pacing: one UTC day; regulars play 4 h spread round the clock, reset players 00:00-04:00, snipers log in as each 6-hour slice opens");
    println!(
        "{:>7} {:>6} | {:>7} {:>7} | {:>7} {:>7} {:>7} {:>7} {:>7} | {:>7} {:>7} {:>7}",
        "players", "rules", "budget", "paid", "sniper", "reset", "reg p10", "reg med", "reg p90", "sm snip", "sm rset", "sm med"
    );
    for n in [20usize, 60, 150] {
        let ro = Roster::of(n);
        let (r0, s0) = (ro.regulars, ro.regulars + ro.resets);
        let mut res = vec![];
        for (label, tranches, pace) in [("before", 4u32, 1.0f32), ("after", 24, super::ACCOUNT_PACE_FLOOR.get())] {
            let d = pacing_day(ro, tranches, pace);
            let reg = d.commission[..r0].to_vec();
            let (sniper, reset) = (mean(&d.commission[s0..]), mean(&d.commission[r0..s0]));
            let (sm_snip, sm_reset, sm_med) = (mean(&d.smuggler[s0..]), mean(&d.smuggler[r0..s0]), pct(d.smuggler[..r0].to_vec(), 0.5));
            println!(
                "{n:>7} {label:>6} | {:>7} {:>7} | {sniper:>7} {reset:>7} {:>7} {:>7} {:>7} | {sm_snip:>7} {sm_reset:>7} {sm_med:>7}",
                d.budget,
                d.paid,
                pct(reg.clone(), 0.1),
                pct(reg.clone(), 0.5),
                pct(reg.clone(), 0.9),
            );
            assert!(d.paid <= d.budget, "{n}/{label}: paid past the budget");
            res.push((sniper, reset, pct(reg, 0.5), d.paid, sm_snip, sm_reset, sm_med));
        }
        let (b, a) = (res[0], res[1]);
        assert!(a.0 < b.0, "{n}: the slice sniper takes less ({} -> {})", b.0, a.0);
        assert!(a.0 + a.1 < b.0 + b.1, "{n}: the reset crowd (a sniper and a reset player) takes less ({} -> {})", b.0 + b.1, a.0 + a.1);
        assert!(a.2 >= b.2, "{n}: the median regular gets no less ({} -> {})", b.2, a.2);
        assert!(a.4 + a.5 <= b.4 + b.5, "{n}: the smuggler's early birds take no more");
        assert!(a.3 <= b.3, "{n}: the day pays no more ({} -> {})", b.3, a.3);
    }
}

/// Fun pass 2's whole economy at 20 / 60 / 150 players, before vs after (`--ignored --nocapture`).
#[test]
#[ignore]
fn fun2_world_sim() {
    let Some(db) = super::sim_e::game_db() else {
        println!("fun2_world_sim: no HL data on this machine; skipped");
        return;
    };
    let seeds: u64 = std::env::var("FUN2_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    println!("fun2 world (contraband sim, rule B, 28 days of 4 h; means over {seeds} seeds)");
    println!("{:>7} {:>6} | {:>12} {:>7} {:>7} | {:>11} {:>9} {:>10} {:>9} | {:>9} {:>11} {:>10} {:>10}", "players", "rules", "created g/ph", "4-wk", "week 1", "commiss./d", "happ. ord", "happ. g/d", "owl fee/d", "fund g/d", "ended/evday", "lore ord/d", "ex. fee/d");
    // Lore-loop §8: the crowd world with each term's tale (`tale:<id>` rows).
    let tales: Vec<Option<crate::tale::TaleId>> = std::iter::once(None).chain(crate::tale::TaleId::ALL.map(Some)).collect();
    for players in [20usize, 60, 150] {
        for (fun2, lore, crowd, tale) in [(false, false, 0.0, None), (true, false, 0.0, None), (true, true, 0.0, None)].into_iter().chain(tales.iter().map(|t| (true, true, crowd_share(), *t))) {
            let (mut ph, mut r, mut w1, mut com, mut ord, mut og, mut fee) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let (mut fund, mut ended, mut evdays, mut lord, mut exfee) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for seed in 0..seeds {
                let o = world_tale(players, fun2, lore, crowd, tale, seed, &db);
                fund += o.lore.0 as f64 / o.days as f64;
                ended += o.lore.1 as f64;
                evdays += o.lore.2 as f64;
                lord += o.lore.3 as f64 / o.days as f64;
                exfee += -(o.by.get("exchange_fee").copied().unwrap_or(0) + o.by.get("exchange_tax").copied().unwrap_or(0)) as f64 / o.days as f64;
                ph += per_h(&o);
                r += o.ratio();
                w1 += o.week1();
                com += o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64;
                ord += o.fun2_orders.0 as f64 / o.days as f64;
                og += o.fun2_orders.1 as f64 / o.days as f64;
                fee += o.fun2_orders.2 as f64 / o.days as f64;
            }
            let k = seeds as f64;
            println!(
                "{players:>7} {:>6} | {:>12.1} {:>7.3} {:>7.3} | {:>11.0} {:>9.1} {:>10.0} {:>9.1} | {:>9.1} {:>11} {:>10.2} {:>10.1}",
                match tale {
                    Some(t) => t.id(),
                    None if crowd > 0.0 => "crowd",
                    None if lore => "lore",
                    None if fun2 => "after",
                    None => "before",
                },
                ph / k,
                r / k,
                w1 / k,
                com / k,
                ord / k,
                og / k,
                fee / k,
                fund / k,
                format!("{:.1}/{:.1}", ended / k, evdays / k),
                lord / k,
                exfee / k
            );
        }
        // rc76: the crowd world with a fighter's dungeon hour measured under rc75's and rc76's rules.
        for (label, sw) in [("dgn rc75", super::Switches::RC75), ("dungeon", super::Switches::ON)] {
            let (mut ph, mut r, mut w1, mut com) = (0.0, 0.0, 0.0, 0.0);
            for seed in 0..seeds {
                let o = world_dungeon(players, Some(dungeon_hours(sw)), seed, &db);
                ph += per_h(&o);
                r += o.ratio();
                w1 += o.week1();
                com += o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64;
            }
            let k = seeds as f64;
            println!("{players:>7} {label:>6} | {:>12.1} {:>7.3} {:>7.3} | {:>11.0}   dungeon hour by band (g, vendor): {:?}", ph / k, r / k, w1 / k, com / k, dungeon_hours(sw));
        }
    }
}

/// rc76: a fighter's dungeon hour by band under `sw`, measured once per process (`sim::dungeon_hour`, 20 days).
pub(super) fn dungeon_hours(sw: super::Switches) -> [(u32, u32); 5] {
    static CACHE: std::sync::Mutex<Vec<(super::Switches, [(u32, u32); 5])>> = std::sync::Mutex::new(Vec::new());
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, v)) = c.iter().find(|(s, _)| *s == sw) {
        return *v;
    }
    let db = super::sim_e::game_db().expect("HL data");
    let v = super::sim::dungeon_hour(&db, sw, 20);
    c.push((sw, v));
    v
}

/// The crowd world (lore-loop §5, no tale) with a fighter's dungeon hour `dungeon` (None: Stage A's 96 g + 285 g).
fn world_dungeon(players: usize, dungeon: Option<[(u32, u32); 5]>, seed: u64, db: &std::path::Path) -> super::sim_contraband::Out {
    let mut c = Cfg::new("crowd", players, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.lore = true;
    c.crowd = crowd_share();
    c.dungeon = dungeon;
    c.seed = seed;
    run(&c, db)
}

/// rc76 gate: with the dungeon hour measured through the real chest code, gold is no easier at 20 players
/// than rc75's crowd world (created per player-hour within 1 g or lower) and the 4-week ratio <= 1.05; rc75's
/// own dungeon rules, measured the same way, print more gold than the world assumed.
#[test]
fn dungeon_world_holds() {
    let Some(db) = super::sim_e::game_db() else {
        println!("dungeon_world_holds: no HL data on this machine; skipped");
        return;
    };
    let base = world_dungeon(20, None, 0, &db);
    let rc75 = world_dungeon(20, Some(dungeon_hours(super::Switches::RC75)), 0, &db);
    let rc76 = world_dungeon(20, Some(dungeon_hours(super::Switches::ON)), 0, &db);
    let (b, x, a) = (per_h(&base), per_h(&rc75), per_h(&rc76));
    println!(
        "dungeon at 20 players: rc75 world {b:.1} g a player-hour (4 weeks {:.3}); rc75 rules measured {x:.1} ({:.3}); rc76 {a:.1} ({:.3}); dungeon hour rc75 {:?}, rc76 {:?}",
        base.ratio(),
        rc75.ratio(),
        rc76.ratio(),
        dungeon_hours(super::Switches::RC75),
        dungeon_hours(super::Switches::ON)
    );
    assert!(a <= b + 1.0, "gold no easier at 20 players: {b:.1} -> {a:.1} g a player-hour");
    assert!(rc76.ratio() <= 1.05, "created / destroyed {:.3}", rc76.ratio());
    assert!(a < x, "rc76's dungeons pay less than rc75's ({x:.1} -> {a:.1})");
}

fn world(players: usize, fun2: bool, seed: u64, db: &std::path::Path) -> super::sim_contraband::Out {
    world_with(players, fun2, false, seed, db)
}

/// [`world`] with lore-loop items 1, 3 and 4 (`lore`).
fn world_with(players: usize, fun2: bool, lore: bool, seed: u64, db: &std::path::Path) -> super::sim_contraband::Out {
    world_crowd(players, fun2, lore, 0.0, seed, db)
}

/// [`world_with`] and the Market Day crowd's share of the budget (lore-loop §5; 0: none).
fn world_crowd(players: usize, fun2: bool, lore: bool, crowd: f32, seed: u64, db: &std::path::Path) -> super::sim_contraband::Out {
    world_tale(players, fun2, lore, crowd, None, seed, db)
}

/// [`world_crowd`] telling a term's tale (lore-loop §8; None: none).
fn world_tale(players: usize, fun2: bool, lore: bool, crowd: f32, tale: Option<crate::tale::TaleId>, seed: u64, db: &std::path::Path) -> super::sim_contraband::Out {
    let mut c = Cfg::new(if crowd > 0.0 { "crowd" } else if lore { "lore" } else if fun2 { "fun2" } else { "integrity" }, players, true, Rule::NightOnly, contraband::SMUGGLER.get().0);
    c.fun2 = fun2;
    c.lore = lore;
    c.crowd = crowd;
    c.tale = tale;
    c.seed = seed;
    run(&c, db)
}

/// The crowd share the sims weigh: `CROWD_SHARE` (a sweep), else the property (0.03).
pub(super) fn crowd_share() -> f32 {
    std::env::var("CROWD_SHARE").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| crate::quests::commissions::CROWD_SHARE.get())
}

/// Lore-loop §5 gate: the Market Day crowd moves board money to stall keepers without making gold easier:
/// at 20 players created per player-hour within 1 g of the RC65 lore world (means over [`GATE_SEEDS`]), the 4-week
/// ratio <= 1.05.
#[test]
fn crowd_world_holds() {
    let Some(db) = super::sim_e::game_db() else {
        println!("crowd_world_holds: no HL data on this machine; skipped");
        return;
    };
    let before = world_with(20, true, true, 0, &db);
    let after = world_crowd(20, true, true, crowd_share(), 0, &db);
    let (b, a) = mean_delta("crowd", |seed| (per_h(&world_with(20, true, true, seed, &db)), per_h(&world_crowd(20, true, true, crowd_share(), seed, &db))));
    let com = |o: &super::sim_contraband::Out| o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64;
    println!(
        "crowd at 20 players (share {:.2}): created {b:.1} -> {a:.1} g a player-hour (mean); seed 0: 4 weeks {:.3} -> {:.3}; commission {:.0} -> {:.0} g/day; crowd paid {:.0} of {:.0} g/day ({:.0} units/day)",
        crowd_share(),
        before.ratio(),
        after.ratio(),
        com(&before),
        com(&after),
        after.crowd.0 as f64 / after.days as f64,
        after.crowd.2 as f64 / after.days as f64,
        after.crowd.1 as f64 / after.days as f64
    );
    assert!(a <= b + 1.0, "gold no easier at 20 players over {} seeds: {b:.2} -> {a:.2} g a player-hour", GATE_SEEDS.end);
    assert!(after.ratio() <= 1.05, "created / destroyed {:.3}", after.ratio());
    assert!(after.crowd.0 <= after.crowd.2, "the crowd never pays past its pot");
}

/// Lore-loop §4 gate: the Relief Fund is a sink. With items 1, 3 and 4 on, gold is no easier at 20 players
/// (created per player-hour within 1 g of RC64's fun2 world), the 4-week ratio stays in its band, and the
/// fund destroys more than the Exchange tax a calmed Goblin Unrest forgoes.
#[test]
fn lore_world_holds() {
    let Some(db) = super::sim_e::game_db() else {
        println!("lore_world_holds: no HL data on this machine; skipped");
        return;
    };
    let before = world(20, true, 0, &db);
    let after = world_with(20, true, true, 0, &db);
    let (b, a) = (per_h(&before), per_h(&after));
    let fee = |o: &super::sim_contraband::Out| -(o.by.get("exchange_fee").copied().unwrap_or(0) + o.by.get("exchange_tax").copied().unwrap_or(0));
    println!(
        "lore at 20 players: created {b:.1} -> {a:.1} g a player-hour; 4 weeks {:.3} -> {:.3}; fund {} g over {} event day(s), {} ended early; Exchange fees {} -> {} g; {} rush/Lodgok order(s)",
        before.ratio(),
        after.ratio(),
        after.lore.0,
        after.lore.2,
        after.lore.1,
        fee(&before),
        fee(&after),
        after.lore.3
    );
    // What moved, by audit kind (g per day; only kinds that moved 5 g a day or more).
    let mut kinds: std::collections::BTreeSet<&String> = before.by.keys().collect();
    kinds.extend(after.by.keys());
    for k in kinds {
        let (x, y) = (before.by.get(k).copied().unwrap_or(0), after.by.get(k).copied().unwrap_or(0));
        if (y - x).abs() >= 5 * before.days {
            println!("  {k:<16} {:>8.1} -> {:>8.1} g/day", x as f64 / before.days as f64, y as f64 / after.days as f64);
        }
    }
    assert!(a <= b + 1.0, "gold no easier at 20 players: {b:.1} -> {a:.1} g a player-hour");
    assert!((0.9..=1.15).contains(&after.ratio()), "created / destroyed {:.3}", after.ratio());
    assert!(after.lore.0 >= (fee(&before) - fee(&after)).max(0), "the fund destroys more than the tax it forgoes");
}

/// Lore-loop §8 gate: each tale's reweighting and act 3's heat floor leave gold as hard to get: at 20 players
/// created per player-hour within 1 g of the RC65 lore world (means over [`GATE_SEEDS`]), the 4-week ratio <= 1.05.
#[test]
fn tale_world_holds() {
    let Some(db) = super::sim_e::game_db() else {
        println!("tale_world_holds: no HL data on this machine; skipped");
        return;
    };
    let rc65 = world_with(20, true, true, 0, &db);
    let base: Vec<f64> = GATE_SEEDS.map(|seed| per_h(&world_with(20, true, true, seed, &db))).collect();
    let com = |o: &super::sim_contraband::Out| o.by.get("commission").copied().unwrap_or(0) as f64 / o.days as f64;
    for tale in crate::tale::TaleId::ALL {
        let after = world_tale(20, true, true, crowd_share(), Some(tale), 0, &db);
        let (b, a) = mean_delta(tale.id(), |seed| (base[seed as usize], per_h(&world_tale(20, true, true, crowd_share(), Some(tale), seed, &db))));
        println!("tale {} at 20 players, seed 0: 4 weeks {:.3} -> {:.3}; commission {:.0} -> {:.0} g/day", tale.id(), rc65.ratio(), after.ratio(), com(&rc65), com(&after));
        assert!(a <= b + 1.0, "{}: gold no easier at 20 players over {} seeds: {b:.2} -> {a:.2} g a player-hour", tale.id(), GATE_SEEDS.end);
        assert!(after.ratio() <= 1.05, "{}: created / destroyed {:.3}", tale.id(), after.ratio());
    }
}

/// rc124: the seeds the 20-player "within 1 g" gates ([`crowd_world_holds`], [`tale_world_holds`]) compare means
/// over. One seed's paired difference swings with the bots' draws: measured over these 30 seeds its standard
/// deviation is 1.0-1.6 g a player-hour (crowd -1.5 to +2.4, rookwood -2.5 to +2.4), wider than the 1 g allowed, so
/// a single run cannot tell a feature from noise. The mean of 30 is good to about ±0.2-0.3 g; both arms run the same
/// seeds. Means: crowd +0.87, ranrok -1.44, rookwood +0.62, dragon_pox -0.76 (rc124-gates-gold-protocol.md).
const GATE_SEEDS: std::ops::Range<u64> = 0..30;

/// Created gold a player-hour (before, after) averaged over [`GATE_SEEDS`]; `pair(seed)` gives both worlds' on that
/// seed. Prints each seed's difference.
fn mean_delta(what: &str, pair: impl Fn(u64) -> (f64, f64)) -> (f64, f64) {
    let v: Vec<(f64, f64)> = GATE_SEEDS.map(pair).collect();
    let k = v.len() as f64;
    let (b, a) = (v.iter().map(|x| x.0).sum::<f64>() / k, v.iter().map(|x| x.1).sum::<f64>() / k);
    let d: Vec<String> = v.iter().map(|(b, a)| format!("{:+.1}", a - b)).collect();
    println!("{what} at 20 players over {} seeds: created {b:.2} -> {a:.2} g a player-hour ({:+.2}); by seed {}", v.len(), a - b, d.join(" "));
    (b, a)
}

pub(super) fn per_h(o: &super::sim_contraband::Out) -> f64 {
    o.created() as f64 / (o.players as f64 * super::sim_e::DAY_H as f64 * o.days as f64)
}

/// Gold stays as hard to get at 20 players, and the economy stays inside its band.
#[test]
fn fun2_world_holds() {
    let Some(db) = super::sim_e::game_db() else {
        println!("fun2_world_holds: no HL data on this machine; skipped");
        return;
    };
    let before = world(20, false, 0, &db);
    let after = world(20, true, 0, &db);
    let (b, a) = (per_h(&before), per_h(&after));
    println!("fun2 at 20 players: created {b:.1} -> {a:.1} g a player-hour; 4 weeks {:.3} -> {:.3}; happening orders {} ({} g); owl fees {} g", before.ratio(), after.ratio(), after.fun2_orders.0, after.fun2_orders.1, after.fun2_orders.2);
    assert!(a <= b + 1.0, "gold no easier at 20 players: {b:.1} -> {a:.1} g a player-hour");
    assert!((1.0..=1.15).contains(&after.ratio()), "created / destroyed {:.3}", after.ratio());
    assert!(after.sv.saving_not_inflation(), "{:?}", after.sv);
    assert!(after.fun2_orders.0 > 0, "cleared happenings posted orders");
}

/// A study group's cache, shared with every mate in the dungeon (`groups.cache_share_m` 0), is still
/// one roll: the accounts' gold adds up to the roll's at most, and alts add nothing.
#[test]
fn fun2_group_cache_sim() {
    use crate::groups::party::split_cache;
    let items: Vec<String> = (0..7).map(|i| format!("Item_{i} x1")).collect();
    for gold in [0u32, 5, 12, 28] {
        for n in 1..=5usize {
            // n mates of n accounts, one with a spent purse; and the same group with an alt.
            let sharers: Vec<(u64, i64, bool)> = (0..n).map(|i| (i as u64 + 1, i as i64 + 1, i != 2)).collect();
            let shares = split_cache(&sharers, gold, &items);
            assert!(shares.iter().map(|s| s.gold).sum::<u32>() <= gold, "never more than the roll");
            assert_eq!(shares.iter().map(|s| s.items.len()).sum::<usize>(), items.len(), "every item dealt once");
            let mut alt = sharers.clone();
            alt.push((99, 1, true));
            assert_eq!(split_cache(&alt, gold, &items).len(), n, "an alt of a present account adds nothing");
        }
    }
}

/// rc140 diagnostic: `dungeon_world_holds`' rc76 4-week ratio and created delta on seeds 0-9 (the gate reads seed 0).
#[test]
#[ignore = "rc140 dungeon seeds: cargo test -p server rc140_dungeon_seeds -- --ignored --nocapture"]
fn rc140_dungeon_seeds() {
    let Some(db) = super::sim_e::game_db() else { return };
    let mut r = vec![];
    for seed in 0..10 {
        let (base, rc76) = (world_dungeon(20, None, seed, &db), world_dungeon(20, Some(dungeon_hours(super::Switches::ON)), seed, &db));
        println!("seed {seed}: base {:.2} ({:.3}), rc76 {:.2} ({:.3})", per_h(&base), base.ratio(), per_h(&rc76), rc76.ratio());
        r.push(rc76.ratio());
    }
    println!("mean rc76 ratio {:.4}", r.iter().sum::<f64>() / 10.0);
}
