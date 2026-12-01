//! Economy integrity (fun review 2026-10-31) proofs: the re-roll loop through the real store, the
//! fence and commission pricing against a living Exchange, and the day's budgets spread out.

use super::{AccountChests, Switches, exchange::Market, living_value, released, starting_money};
use crate::store::{Repo, sqlite::SqliteRepo};
use shared::appearance::Appearance;

/// The claims a fresh character's first hours pay gold for (starter chain, a side quest, a challenge
/// tier, a collection milestone), with the galleons each pays (economy.md §1.2's starter numbers).
const FIRST_HOURS: [(&str, u32); 6] = [
    ("quest:starter_welcome", 20),
    ("quest:starter_lesson", 30),
    ("quest:starter_daedalian", 50),
    ("quest:side_hogsmeade_trip", 60),
    ("quest:FGC_Defeat_Enemies#0", 20),
    ("quest:collection_field_guide#0", 25),
];

/// One delete-and-recreate loop on one account: (gold the new character got, its start purse).
fn reroll(r: &mut SqliteRepo, account: i64, i: u32, sw: Switches) -> (u32, u32) {
    let id = r.save_character(account, &format!("Alt{i}"), &Appearance::default(), 1).unwrap().unwrap();
    let save = r.load_character(id).unwrap().unwrap();
    assert!(save.inventory.is_none(), "a new character");
    let start = starting_money(save.start_paid, sw);
    if sw.account_once {
        r.claim_account(account, super::START_CLAIM, 1).unwrap();
    }
    let mut ac = AccountChests::loaded(r.account_chest_ids(account).unwrap());
    let mut gold = start;
    for (claim, g) in FIRST_HOURS {
        if !sw.account_once || ac.coin_once(claim) {
            gold += g;
        }
        r.add_chest_claim(account, id, claim, &[format!("Knuts x{g}")], 2).unwrap();
    }
    assert!(r.delete_character(account, &format!("Alt{i}")).unwrap());
    (gold, start)
}

#[test]
fn reroll_loop_pays_no_extra_gold() {
    for (sw, label) in [(Switches::ON, "account once"), (Switches { account_once: false, ..Switches::ON }, "escape (per character)")] {
        let mut r = SqliteRepo::memory().unwrap();
        let a = r.create_account("reroller", "h", 1).unwrap().unwrap();
        let runs: Vec<(u32, u32)> = (0..10).map(|i| reroll(&mut r, a.id, i, sw)).collect();
        let first = runs[0].0;
        let extra: u32 = runs[1..].iter().map(|r| r.0).sum();
        println!("{label}: first character {first} g; 9 delete+recreate loops {extra} g more");
        if sw.account_once {
            assert_eq!(first, 150 + FIRST_HOURS.iter().map(|c| c.1).sum::<u32>());
            assert_eq!(extra, 0, "re-rolling pays nothing");
        } else {
            assert_eq!(extra, 9 * first, "before: every loop paid it all again");
        }
    }
}

#[test]
fn existing_claims_and_the_purse_survive_a_delete() {
    // A character made before migration 16 (its claims backfilled) then deleted: the account keeps
    // them, so the next character is a re-roll.
    let mut r = SqliteRepo::memory().unwrap();
    let a = r.create_account("old", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    r.add_chest_claim(a.id, id, "Chest_Overland_7", &["Knuts x40".into()], 2).unwrap();
    assert!(r.delete_character(a.id, "Ada").unwrap());
    let ids = r.account_chest_ids(a.id).unwrap();
    assert!(ids.contains(&"Chest_Overland_7".to_string()), "Stage A's chest coin no longer comes back with a new character");
    let other = r.create_account("other", "h", 1).unwrap().unwrap();
    assert!(r.account_chest_ids(other.id).unwrap().is_empty(), "per account");
}

#[test]
fn living_values_follow_the_exchange() {
    let mut m = Market::default();
    m.load(vec![], vec![]);
    let now = 1_800_000_000;
    // No trades: a share of the shop price.
    assert_eq!(living_value(Some(&m), "Mooncalf_Byproduct", 30, now, 5, 0.35), 11);
    assert_eq!(living_value(None, "Mooncalf_Byproduct", 30, now, 5, 0.35), 11);
    // Five trades at 7 g: the median.
    for k in 0..5 {
        m.note_trade_for_test("Mooncalf_Byproduct", 7, 3, now - 3_600 * k);
    }
    assert_eq!(living_value(Some(&m), "Mooncalf_Byproduct", 30, now, 5, 0.35), 7);
    // A median washed above the shop price is capped at it.
    for k in 0..20 {
        m.note_trade_for_test("Maxima", 400, 1, now - 60 * k);
    }
    assert_eq!(living_value(Some(&m), "Maxima", 60, now, 5, 0.5), 60);
}

/// rc131: one one-unit trade through the real matcher: `seller` rests, `buyer` takes.
fn trade(m: &mut Market, seller: i64, buyer: i64, item: &str, price: u32, at: i64, next: &mut i64) {
    use super::exchange::Order;
    use shared::exchange::Side;
    let order = |id: i64, account: i64, side: Side| Order { id, account, character: account, name: format!("acct{account}"), side, item: item.to_owned(), price, qty: 1, open: 1, fee: 1, placed_at: at, expires_at: at + 86_400 };
    let mut mint = || {
        *next += 1;
        *next
    };
    let (s, b) = (mint(), mint());
    m.place(order(s, seller, Side::Sell), 50, at, at, &mut mint);
    assert_eq!(m.place(order(b, buyer, Side::Buy), 50, at, at, &mut mint).filled, 1);
}

/// rc131 (`economy.traded_pay_rises`): two accounts washing five one-unit trades at the shop price lift commission,
/// fence and smuggler pay to the shop price today; with the property false they don't, while an honest market
/// below the no-history share still lowers pay under either rule.
#[test]
fn a_two_account_wash_cannot_raise_living_pay() {
    use super::{TRADED_PAY_RISES, living_value_with};
    use crate::{
        contraband::{SmugglerTable, buy_unit},
        quests::commissions::unit_pay,
        vivarium::fence_unit,
    };
    let (item, shop, now) = ("Mooncalf_Byproduct", 30, 1_800_000_000i64);
    let sm = SmugglerTable::default();
    // (commission unit pay, fence unit, smuggler unit) at the defaults' shares (0.5, 0.35, 0.5).
    let pay = |m: &Market, rises: bool| {
        let v = |frac: f32| living_value_with(Some(m), item, shop, now, 5, frac, rises);
        (unit_pay(v(0.5), 1.0, false), fence_unit(shop, Some(v(0.35))), buy_unit(&sm, shop, v(0.5), false, 0))
    };
    let book = || {
        let mut m = Market::default();
        m.load(vec![], vec![]);
        m
    };
    let untraded = pay(&book(), true);
    assert_eq!(untraded, (18, 17, 21), "no history");
    assert_eq!(pay(&book(), false), untraded);
    // Two accounts pass one unit back and forth five times at the shop price.
    let (mut wash, mut id) = (book(), 0);
    for k in 0..5 {
        let (s, b) = if k % 2 == 0 { (1, 2) } else { (2, 1) };
        trade(&mut wash, s, b, item, shop, now - 60 * (5 - k), &mut id);
    }
    assert_eq!((wash.trades_7d(item, now), wash.median(item, now)), (5, Some(shop)));
    // (a) The default is today's rule: the wash lifts all three to the shop price's.
    assert!(TRADED_PAY_RISES.get(), "on by default");
    assert_eq!(living_value(Some(&wash), item, shop, now, 5, 0.5), living_value_with(Some(&wash), item, shop, now, 5, 0.5, true));
    assert_eq!(pay(&wash, true), (36, 30, 36));
    // (b) Off: the wash buys nothing.
    assert_eq!(pay(&wash, false), untraded);
    // (c) Seven traders selling to seven others at 7 g: pay follows the market down under either rule.
    let mut honest = book();
    for k in 0..7 {
        trade(&mut honest, 10 + k, 20 + k, item, 7, now - 3_600 * (k + 1), &mut id);
    }
    assert_eq!(pay(&honest, true), (9, 11, 10));
    assert_eq!(pay(&honest, false), (9, 11, 10));
    // ... and up only under today's rule (off: the Exchange itself pays the higher price).
    let mut dear = book();
    for k in 0..7 {
        trade(&mut dear, 10 + k, 20 + k, item, 25, now - 3_600 * (k + 1), &mut id);
    }
    assert_eq!(pay(&dear, true), (30, 30, 35));
    assert_eq!(pay(&dear, false), untraded);
}

#[test]
fn budgets_open_through_the_day() {
    let day = 20_760 * 86_400;
    assert_eq!(released(300, day, 4), 75, "00:00: a quarter");
    assert_eq!(released(300, day + 6 * 3_600 - 1, 4), 75);
    assert_eq!(released(300, day + 6 * 3_600, 4), 150);
    assert_eq!(released(300, day + 23 * 3_600, 4), 300);
    assert_eq!(released(1, day, 4), 1, "an order of one is open at once");
    assert_eq!(released(300, day, 1), 300, "1 tranche: all at once (the old rule)");
}

#[test]
fn fence_prices_follow_the_exchange_and_share_the_day() {
    use crate::vivarium::{FenceBook, fence_unit};
    // Mooncalf by-product: shop 30 g. Stage C paid 45; now 1.5 × the 7 g median, never past the shop price.
    assert_eq!(fence_unit(30, None), 45, "the escape's static rule");
    assert_eq!(fence_unit(30, Some(7)), 11);
    assert_eq!(fence_unit(30, Some(11)), 17, "no trade history: 0.35 × 30");
    assert_eq!(fence_unit(30, Some(30)), 30, "a washed-up median is capped at the shop price");
    let day = 20_760 * 86_400;
    // Fun pass 2: the day opens hourly (`vivarium.fence.tranches` 24; the integrity pass had 4) and an
    // account's 75 g share follows the day (`economy.account_pace_floor` 0.25).
    let mut b = FenceBook::default();
    assert_eq!(b.left_for(1, day + 60), 13, "00:00 UTC: the first hour's slice of the 300 g day");
    b.note(1, 13);
    assert_eq!(b.left_for(2, day + 60), 0, "the hour's slice is spent");
    assert_eq!(b.left_for(1, day + 12 * 3_600), 41 - 13, "noon: the account's share so far");
    assert_eq!(b.left_for(2, day + 12 * 3_600), 41, "another account's share so far");
    b.note(1, 62);
    assert_eq!(b.left_for(1, day + 23 * 3_600), 0, "one account's share (25 %) is spent");
    assert_eq!(b.left_for(2, day + 86_400 + 60), 13, "a new day");
}

#[test]
fn commissions_open_through_the_day_and_cap_an_account() {
    use crate::quests::commissions::{Held, account_daily_cap, units_to_take_now};
    use crate::store::exchange::{CommissionDay, CommissionRow};
    let day = 20_760;
    let t0 = day * 86_400;
    let row = |delivered| CommissionRow { id: "commission_0@d20760".into(), day, vendor: "PercivalPippin".into(), item: "Maxima".into(), qty: 20, delivered, unit_pay: 10, house_points: 4, event: String::new() };
    let book = CommissionDay { day, budget: 1_000, paid: 0, active_s: 0 };
    assert_eq!(account_daily_cap(1_000), 250);
    assert_eq!(account_daily_cap(80), 60, "a quiet server still pays a regular");
    // Fun pass 2: hourly slices (`economy.commission_tranches` 24; the integrity pass had 4).
    assert_eq!(units_to_take_now(20, &row(0), 0, 0, &book, t0 + 60), (1, Held::Free), "00:00: the first hour's slice of the order");
    assert_eq!(units_to_take_now(20, &row(1), 1, 10, &book, t0 + 60).1, Held::NotYet, "the rest after 01:00");
    assert_eq!(units_to_take_now(20, &row(1), 1, 10, &book, t0 + 6 * 3_600).0, 5, "06:00: the morning's slices");
    assert_eq!(units_to_take_now(20, &row(10), 0, 250, &book, t0 + 20 * 3_600), (0, Held::AccountDay), "the account's day is done");
    assert_eq!(super::next_release(t0 + 60, 4), "06:00 UTC");
    assert_eq!(super::next_release(t0 + 60, 24), "01:00 UTC");
}

#[test]
fn market_day_follows_the_game_saturday() {
    use crate::worldloop::{market_day, market_day_id, publish_game_day_for_test};
    // A UTC Wednesday, 1970-01-07 (far from any other test's clock): the game clock says Saturday.
    let wed = 6 * 86_400 + 3_600;
    assert!(!crate::economy::exchange::market_day(wed));
    publish_game_day_for_test(6, wed - 600, wed);
    assert!(market_day(wed + 1), "the game Saturday is Market Day, on a real Wednesday");
    assert_eq!(market_day_id(wed + 1), (wed - 600) / 60, "one stall rent per game Saturday");
    assert!(!market_day(wed + 3_600), "an hour later the clock's word is stale: the calendar decides");
    publish_game_day_for_test(3, wed - 600, wed);
    assert!(!market_day(wed + 1), "a game Wednesday isn't");
}

#[test]
fn study_fatigue_covers_attendance() {
    use crate::school::lessons::lesson_kp;
    assert_eq!(lesson_kp(20.0, 1.0, 1.0, 1.0, true), 100.0, "a fresh lesson is unchanged");
    assert_eq!(lesson_kp(20.0, 1.0, 1.0, 0.25, true), 25.0, "fatigued: attendance too");
    assert_eq!(lesson_kp(20.0, 1.0, 1.0, 0.0, true), 0.0, "past the day's limit: nothing");
    assert_eq!(lesson_kp(20.0, 1.0, 1.0, 0.0, false), 20.0, "the escape: attendance always paid");
}
