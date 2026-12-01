//! rc159: what a Market Day stall earns from the crowd alone, as the live server runs it (no HL data needed).
//!
//! The live rules, each through the server's own functions: Market Day is the game Saturday (`clock.scale` 0.5: a
//! 48-minute day every 5.6 real hours); the crowd's purse is `economy.crowd_share` of the UTC day's commission budget
//! (`commissions::budget_for` of yesterday's active hours), released in the board's hourly slices, each account paced to
//! its share (`crowd::pot_left_with`, `account_left_with`), plus `market.crowd_fee_share` of the stall licences and rents
//! paid that UTC day (`crowd::fee_part_at`); a shopper visits one open stall (round robin) every `market.crowd_every_s`
//! and buys at most `market.crowd_max_units` units of the first line it can afford (`crowd::pick`); the stall tax is
//! Market Day's (`stalls::stall_tax`). A keeper pays the licence (`market.stall_licence`) at its first Market Day and the
//! rent (`market.stall_rent`) at each, from the Year `stalls::licence_year` allows (the profile: Year 1).
//!
//! Assumed (the model's choices): every student plays 4 h a day (18:00-22:00 UTC, the econ sims' session); a keeper opens
//! at every Market Day that overlaps its session and stays to its end; a crowd body always stands near the stall and the
//! town always wants the goods (the live rc158 e3 run had 63 bodies in the Plaza); each Market Day the keeper's bag holds
//! the same lines again (Year 1: rc158 e3's Leech Juice 6 x 15 g and Moonstone 20 x 2 g; Year 4: Maxima 4 x 36 g and
//! Wiggenweld 6 x 13 g), priced at the crowd's cap. The first UTC day is a fresh server (no yesterday: the 2 h minimum).

use std::collections::HashMap;

use crate::{
    quests::commissions::{budget_for, crowd_pot, crowd_share},
    worldloop::{
        crowd::{self, CROWD_EVERY_S, account_left_with, fee_part_at, pot_left_with},
        stalls::{self, Line, STALL_LICENCE, STALL_MIN_YEAR, STALL_MIN_YEAR_MARKET_DAY, STALL_RENT},
    },
};

const DAYS: i64 = 28;
const FIRST_DAY: i64 = super::sim_e::FIRST_DAY;
const SESSION: (i64, i64) = (18 * 3600, 22 * 3600);
/// A game day at `clock.scale` 0.5 (real s).
const GAME_DAY_S: i64 = 2880;

/// One keeper's Market Days: (Market Days kept, crowd gold, stall tax, licence + rent paid, the Market Day it was even).
#[derive(Default, Clone, Debug)]
struct Keeper {
    year: u8,
    days: u32,
    gold: u32,
    tax: u32,
    fees: u32,
    even_at: Option<u32>,
    licensed: bool,
}

/// One run: the keepers and the crowd's gold in and out.
struct Run {
    keepers: Vec<Keeper>,
    /// Gold the crowd paid, the fees and stall tax sunk.
    paid: u64,
    sunk: u64,
    player_days: u64,
    /// The board's purses offered (the days' pots).
    offered: u64,
}

fn lines(year: u8) -> Vec<Line> {
    let l = |item: &str, qty: u32, price: u32| Line { item: item.into(), qty, price };
    if year <= 2 { vec![l("LeechJuice", 6, 15), l("Moonstone", 20, 2)] } else { vec![l("Maxima", 4, 36), l("WoundCleaning", 6, 13)] }
}

/// `players` students, `years` the keepers among them, the crowd's fee share `fee_share`, the licence Year rule
/// `md_year` (`market.stall_min_year_market_day`: 3 off, 1 with the profile).
fn run(players: u32, years: &[u8], fee_share: f32, md_year: u32) -> Run {
    let min_year = licence_floor(md_year);
    let mut keepers: Vec<Keeper> = years.iter().map(|&y| Keeper { year: y, ..Default::default() }).collect();
    let (mut paid_all, mut sunk, mut offered) = (0u64, 0u64, 0u64);
    let tax_pm = super::exchange::MARKET_DAY_TAX_PERMILLE.get();
    for d in 0..DAYS {
        let day = FIRST_DAY + d;
        let yesterday_s = if d == 0 { 0 } else { players as i64 * (SESSION.1 - SESSION.0) };
        let pot = crowd_pot(budget_for(yesterday_s), crowd_share());
        offered += pot as u64;
        let (mut fees, mut paid) = (0u32, 0u32);
        let mut by_account: HashMap<usize, u32> = HashMap::new();
        let (from, to) = (day * 86_400 + SESSION.0, day * 86_400 + SESSION.1);
        // The game week starts with the first UTC day; a Market Day is each game Saturday.
        let week0 = FIRST_DAY * 86_400;
        let mut md_start = week0 + 6 * GAME_DAY_S;
        while md_start + GAME_DAY_S <= from {
            md_start += 7 * GAME_DAY_S;
        }
        while md_start < to {
            let (a, b) = (md_start.max(from), (md_start + GAME_DAY_S).min(to));
            md_start += 7 * GAME_DAY_S;
            if a >= b {
                continue;
            }
            // Who keeps a stall this Market Day: the licence first (once), then the rent.
            let mut open: Vec<(usize, Vec<Line>)> = vec![];
            for (i, k) in keepers.iter_mut().enumerate() {
                if (k.year as u32) < min_year {
                    continue;
                }
                if !k.licensed {
                    k.licensed = true;
                    k.fees += STALL_LICENCE.get();
                    fees += STALL_LICENCE.get();
                }
                k.fees += STALL_RENT.get();
                fees += STALL_RENT.get();
                k.days += 1;
                open.push((i, lines(k.year)));
            }
            if open.is_empty() {
                continue;
            }
            let fee = fee_part_at(fees, fee_share);
            let mut turn = 0usize;
            let mut t = a;
            while t < b {
                let ix = turn % open.len();
                turn += 1;
                let (k, ls) = &mut open[ix];
                let mine = by_account.get(k).copied().unwrap_or(0);
                let room = pot_left_with(pot, fee, paid, t).min(account_left_with(pot, fee, mine, t));
                if let Some((li, units)) = crowd::pick(ls, |_| u32::MAX, |_| true, |_| u32::MAX, room) {
                    let gold = units * ls[li].price;
                    ls[li].qty -= units;
                    ls.retain(|l| l.qty > 0);
                    let tax = stalls::stall_tax(gold, tax_pm);
                    paid += gold;
                    *by_account.entry(*k).or_default() += gold;
                    let kp = &mut keepers[*k];
                    kp.gold += gold;
                    kp.tax += tax;
                    sunk += tax as u64;
                }
                t += CROWD_EVERY_S.get() as i64;
            }
            for (i, _) in &open {
                let kp = &mut keepers[*i];
                if kp.even_at.is_none() && kp.gold >= kp.fees + kp.tax {
                    kp.even_at = Some(kp.days);
                }
            }
        }
        paid_all += paid as u64;
        sunk += fees as u64;
    }
    Run { keepers, paid: paid_all, sunk, player_days: players as u64 * DAYS as u64, offered }
}

/// The lowest Year licensed on Market Day with `md_year` as `market.stall_min_year_market_day`.
fn licence_floor(md_year: u32) -> u32 {
    stalls::licence_year(true, STALL_MIN_YEAR.get(), md_year)
}

/// One table row per keeper Year: Market Days kept, crowd g per Market Day, net g per Market Day (crowd less tax,
/// licence, rent), the Market Day the stall was even (median), and the run's net gold per player-day.
fn rows(label: &str, players: u32, r: &Run) -> Vec<String> {
    let mut out = vec![];
    for year in [1u8, 4] {
        let ks: Vec<&Keeper> = r.keepers.iter().filter(|k| k.year == year && k.days > 0).collect();
        if ks.is_empty() {
            out.push(format!("| {label} | {players} | Year {year} | no stall | | | | |"));
            continue;
        }
        let n = ks.len() as f64;
        let days = ks.iter().map(|k| k.days as f64).sum::<f64>() / n;
        let gold: f64 = ks.iter().map(|k| k.gold as f64).sum::<f64>() / n;
        let net = ks.iter().map(|k| k.gold as f64 - k.tax as f64 - k.fees as f64).sum::<f64>() / n;
        let mut even: Vec<u32> = ks.iter().map(|k| k.even_at.unwrap_or(u32::MAX)).collect();
        even.sort_unstable();
        let med = even[even.len() / 2];
        out.push(format!(
            "| {label} | {players} | Year {year} x{} | {days:.0} | {:.1} | {:.1} | {} | {:+.2} |",
            ks.len(),
            gold / days,
            net / days,
            if med == u32::MAX { "never".to_owned() } else { med.to_string() },
            (r.paid as f64 - r.sunk as f64) / r.player_days as f64
        ));
    }
    out
}

/// The keepers of each server size: 3 students, one stall each Year (a Year 1 and a Year 4 alone, then both); 20
/// students, 5 stalls; 60 students, 15 stalls.
fn servers() -> Vec<(u32, Vec<u8>)> {
    vec![(3, vec![1]), (3, vec![4]), (3, vec![1, 4]), (20, vec![1, 1, 4, 4, 6]), (60, vec![1, 1, 1, 1, 1, 4, 4, 4, 4, 4, 6, 6, 6, 6, 6])]
}

/// rc159 table: a Year 1 and a Year 4 stall's crowd takings per Market Day at 3 / 20 / 60 students, the licence Year
/// off (3) and with the profile (1), at `market.crowd_fee_share` 0 / 0.5 / 1 (`MARKET_FEE_SHARES`, a comma list).
#[test]
#[ignore = "rc159 table: cargo test --release -p server market_day_stalls -- --ignored --nocapture"]
fn market_day_stalls() {
    let shares: Vec<f32> = std::env::var("MARKET_FEE_SHARES").ok().map(|v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect()).unwrap_or(vec![0.0, 0.5, 1.0]);
    println!("28 UTC days, 4 h a day each; crowd share {:.2}; licence {} g, rent {} g a Market Day", crowd_share(), STALL_LICENCE.get(), STALL_RENT.get());
    println!("| fee share, licence rule | students | keeper | Market Days kept | crowd g / Market Day | net g / Market Day (less tax, licence, rent) | even after Market Day | crowd system net g / player-day |");
    println!("|---|---:|---|---:|---:|---:|---:|---:|");
    for share in shares {
        for (md_year, rule) in [(3u32, "off"), (1, "profile")] {
            for (players, years) in servers() {
                let r = run(players, &years, share, md_year);
                for row in rows(&format!("{share:.2}, {rule}"), players, &r) {
                    println!("{row}");
                }
            }
        }
    }
}

/// rc160: a stall keeper's crowd income a play-hour (4 h a day, every day of the run), by keeper Year (1, 4): (Year,
/// keepers, crowd g / play-hour, net g / play-hour after stall tax, licence and rent), and the stall system's net gold a
/// player-day, with the properties as they stand (`market.crowd_fee_share`, `market.stall_tax_min`,
/// `market.stall_min_year_market_day`). Keepers as [`servers`]: 20 students 5 stalls, 60 15, 150 36.
pub(super) fn keeper_hourly(players: u32) -> (Vec<(u8, usize, f64, f64)>, f64) {
    let years: Vec<u8> = match players {
        p if p >= 150 => [1u8; 12].into_iter().chain([4u8; 12]).chain([6u8; 12]).collect(),
        p if p >= 60 => servers().into_iter().find(|s| s.0 == 60).map(|s| s.1).unwrap_or_default(),
        _ => servers().into_iter().find(|s| s.0 == 20).map(|s| s.1).unwrap_or_default(),
    };
    let r = run(players, &years, crowd::CROWD_FEE_SHARE.get(), STALL_MIN_YEAR_MARKET_DAY.get());
    let hours = DAYS as f64 * (SESSION.1 - SESSION.0) as f64 / 3600.0;
    let mut out = vec![];
    for year in [1u8, 4] {
        let ks: Vec<&Keeper> = r.keepers.iter().filter(|k| k.year == year).collect();
        let n = ks.len().max(1) as f64;
        let gold = ks.iter().map(|k| k.gold as f64).sum::<f64>() / n / hours;
        let net = ks.iter().map(|k| k.gold as f64 - k.tax as f64 - k.fees as f64).sum::<f64>() / n / hours;
        out.push((year, ks.iter().filter(|k| k.days > 0).count(), gold, net));
    }
    (out, (r.paid as f64 - r.sunk as f64) / r.player_days as f64)
}

/// The model holds the live rules: no stall before its Year, the crowd never pays past its purse, at share 0 the purse
/// is the board's alone (a Year 1 on a fresh 3-student server can't earn its licence back), and the traders' part never
/// pays out more than the fees paid.
#[test]
fn the_crowd_model_keeps_to_its_purse() {
    let off = run(3, &[1], 0.0, 3);
    assert_eq!(off.keepers[0].days, 0, "Year 1 has no stall without the profile");
    let on = run(3, &[1], 0.0, 1);
    let k = &on.keepers[0];
    assert!(k.days > 0 && k.even_at.is_none(), "the board's purse alone never repays a Year 1's licence on 3 students: {k:?}");
    for share in [0.5f32, 1.0] {
        for (players, years) in servers() {
            let r = run(players, &years, share, 1);
            let fees: u64 = r.keepers.iter().map(|k| k.fees as u64).sum();
            assert!(r.paid <= r.offered + (fees as f64 * share as f64) as u64, "{players}: the crowd paid {} > {} + {share} x {fees}", r.paid, r.offered);
        }
    }
}
