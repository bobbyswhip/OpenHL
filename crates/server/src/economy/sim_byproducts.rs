//! By-product pass: what kept beasts grow an active player-hour against what the launch world takes every hour.
//!
//! Supply: a typical vivarium (the licence-free beasts, one of each keepable species on average, fed and collected
//! every cycle of a `DAY_H` session: `sim_audit::pen_day`) in the hands of the sims' one keeper in ten students.
//! Recurring demand, per active player-hour: the castle requests a student is offered (the real `Book::offered`
//! over many days and characters, Years 1-7), the Room-closed board's by-product orders (sized per
//! `economy.commission_board_hours`, less the happening reserve) and the Beasts classroom's standing order. The Loom
//! is left out: a character's kits are finished once (`sim_loom`). The NPC buy-back, the fence and the smuggler are
//! outlets, not uses. The hamlet orders come out of the board's budget and are not counted on top.
//!
//! `cargo test -p server byproduct_intake_covers_production -- --nocapture` prints the table.

use std::collections::BTreeSet;

use super::{
    sim_audit::{pen_day, uses, world_of},
    sim_e::{DAY_H, game_db},
};
use crate::quests::{
    commissions::{COMMISSIONS_ROOM_CLOSED, COMMISSION_BOARD_HOURS, HAPPENING_RESERVE, parse_board},
    content::{self, WorldFacts},
    model::{Book, Catalog, Ctx, Matcher, Reward},
    requests::{self, REQUESTS},
    tuning as q,
};

/// The sims' keepers: one student in ten (`sim_contraband`'s mix, `sim_loom::KEEPER_SHARE`).
const KEEPER_SHARE: f64 = 0.10;

/// A world with every castle room the requests and the standing order name.
pub(super) fn facts() -> WorldFacts {
    let mut f = WorldFacts::default();
    for p in REQUESTS.iter().map(|r| r.place).chain([requests::STANDING_PLACE]) {
        f.places.insert(p.into(), bevy::math::Vec3::ZERO);
    }
    f
}

/// Kept beasts' by-product units the castle requests ask of a student a day (Years 1-7 alike), over `days` days and
/// `chars` characters a Year. `skip`: request ids left out.
pub(super) fn request_units_a_day(cat: &Catalog, kept: &BTreeSet<String>, days: i64, chars: i64, skip: &[&str]) -> f64 {
    let (mut units, mut n) = (0u64, 0u64);
    for year in 1..=7u8 {
        for c in 0..chars {
            for d in 0..days {
                let ctx = Ctx { year, now: 1_760_000_000 + d * 86_400, character: 1000 * year as i64 + c, own_room: None, dungeon: None };
                for id in Book::offered(cat, &ctx, "Hufflepuff", q::DAILIES.get() as usize, 0, 0) {
                    let Some(r) = requests::row(&id).filter(|r| kept.contains(r.item) && !skip.contains(&r.id)) else { continue };
                    units += r.qty as u64;
                }
                n += 1;
            }
        }
    }
    units as f64 / n as f64
}

/// Galleons a student's day of tasks pays on average (as `sim_audit::task_gold_a_day`), `skip` left out of the pool.
fn task_gold_a_day(cat: &Catalog, skip: &[&str]) -> f64 {
    let gold = |id: &&String| cat.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>()) as f64;
    let pool: Vec<&String> = cat.daily_pool.iter().filter(|i| !skip.contains(&i.as_str())).collect();
    let weekly = cat.weekly_pool.iter().map(|i| gold(&i)).sum::<f64>() / cat.weekly_pool.len().max(1) as f64;
    pool.iter().map(gold).sum::<f64>() / pool.len().max(1) as f64 * q::DAILIES.get() as f64 + weekly * q::WEEKLIES.get() as f64 / 7.0
}

#[test]
fn byproduct_intake_covers_production() {
    let Some(db) = game_db() else {
        println!("byproduct_intake_covers_production: no HL data on this machine; skipped");
        return;
    };
    let w = world_of(&db);

    // ---- Supply ----
    let mut grown: Vec<(String, f64)> = w.cat.creatures.values().filter_map(|c| c.byproduct.clone()).collect::<BTreeSet<_>>().into_iter().filter_map(|i| pen_day(&w, &i).map(|d| (i, d))).collect();
    grown.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(grown.len() >= 10, "kept beasts grow {} by-products", grown.len());
    let kept: BTreeSet<String> = grown.iter().map(|g| g.0.clone()).collect();
    let beast_day = grown.iter().map(|g| g.1).sum::<f64>() / grown.len() as f64;
    let beasts = crate::vivarium::LICENCE.get().0.above as f64;
    let vivarium_h = beasts * beast_day / DAY_H as f64;
    let supply = KEEPER_SHARE * vivarium_h;
    println!("Kept beasts, a {DAY_H} h session fed and collected every cycle:");
    for (i, d) in &grown {
        println!("  {i}: {d:.0} a beast-day");
    }
    println!("  a typical vivarium ({beasts:.0} beasts, {beast_day:.1} a beast-day): {vivarium_h:.1} an hour; one keeper in {:.0} students: {supply:.2} a player-hour", 1.0 / KEEPER_SHARE);

    // ---- Recurring demand ----
    let (cat, _) = content::build(None, &facts());
    let new_requests = ["req_howin_unicorn", "req_howin_thestral"];
    let req_h = request_units_a_day(&cat, &kept, 60, 6, &[]) / DAY_H as f64;
    let req_h_before = request_units_a_day(&cat, &kept, 60, 6, &new_requests) / DAY_H as f64;
    let board: u32 = parse_board(&COMMISSIONS_ROOM_CLOSED.get()).iter().filter(|r| kept.contains(&r.1)).map(|r| r.2).sum();
    let board_h = board as f64 * (1.0 - HAPPENING_RESERVE.get().clamp(0.0, 0.9) as f64) / COMMISSION_BOARD_HOURS.get().max(1.0) as f64;
    let standing = cat.quest(requests::STANDING).expect("the standing order is on by default");
    let Matcher::HandIn { items, .. } = &standing.objectives[0].matcher else { panic!("a hand-in") };
    let years_in = (requests::STANDING_YEAR..=7).count() as f64 / 7.0;
    let standing_h = standing.objectives[0].need as f64 / (7.0 * DAY_H as f64) * years_in;
    let before = req_h_before + board_h;
    let after = req_h + board_h + standing_h;
    println!("\nRecurring intake a player-hour (the Loom aside):");
    println!("| taker | before | after |\n|---|---:|---:|");
    println!("| castle requests | {req_h_before:.3} | {req_h:.3} |");
    println!("| board orders | {board_h:.3} | {board_h:.3} |");
    println!("| standing order ({} a week, Year {}+) | 0 | {standing_h:.3} |", standing.objectives[0].need, requests::STANDING_YEAR);
    println!("| **all** | **{before:.3}** | **{after:.3}** |");
    println!("| production | {supply:.3} | {supply:.3} |");
    println!("  intake / production: before {:.0} %, after {:.0} %", 100.0 * before / supply, 100.0 * after / supply);

    // The standing order takes every by-product a kept beast grows, and the world now takes what it grows every hour.
    let missing: Vec<&String> = kept.iter().filter(|i| !items.contains(i)).collect();
    assert!(missing.is_empty(), "the standing order leaves out {missing:?}");
    assert!(after >= supply, "the world takes {after:.2} by-products a player-hour against {supply:.2} grown");

    // ---- No new gold ----
    assert!(standing.rewards.iter().all(|r| matches!(r, Reward::HousePoints(_))), "the standing order pays no Galleons: {:?}", standing.rewards);
    let (g_before, g_after) = (task_gold_a_day(&cat, &new_requests), task_gold_a_day(&cat, &[]));
    println!("\nTask Galleons a student-day (hand-written, before quests.repeat_gold_scale): before {g_before:.2}, after {g_after:.2}");
    assert!(g_after <= g_before + 1e-9, "the two hair requests raise no task gold: {g_before:.2} -> {g_after:.2}");

    // ---- Shed hair: a legitimate use besides the Loom and the smuggler ----
    for (hair, req) in [("Unicorn_Byproduct", "req_howin_unicorn"), ("Thestral_Byproduct", "req_howin_thestral")] {
        let u = uses(&w, hair);
        println!("{hair}: {}", u.join(", "));
        assert!(u.contains(&format!("request {req}")) && u.iter().any(|x| x.starts_with("standing order")), "{hair}: {u:?}");
    }
}
