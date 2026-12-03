//! Economy Stage F proof (docs/design/economy.md §10): does Loom and house-project demand pull the
//! right materials' prices up on the Gringotts Exchange without breaking §1.2's targets?
//!
//! Stage E's 20-bot world (`sim_e`: foragers, growers, fighters, brewers through the real living
//! stock, buy-back, Exchange, Owl Post and commission code) plus 5 **beast keepers** who list their
//! Vivarium by-products (Mooncalf, Jobberknoll, Puffskein, Diricawl, Fwooper) and pay for feed. Two
//! runs over the same 28 days:
//!
//! - **before**: nobody consumes the by-products (Stage E's world; no Loom, no project).
//! - **Stage F**: each fighter works a Rare outfit up the Loom (the real `loom::upgrade` on the
//!   owner's `GearStatUpgrade` and `GearItems`, materials bought the cheapest way: the Exchange's
//!   best ask or the shop), and growers donate Dittany to the term's house project (the real
//!   `house::plan_donation`, materials only).
//!
//! Pass: the Loom's by-products and Dittany trade higher with Stage F; gold created ÷ destroyed over
//! the 4 weeks stays within 1.0-1.15. `cargo test -p server stage_f_sim -- --nocapture`.

use std::collections::{BTreeMap, HashMap};

use bevy::prelude::default;
use rusqlite::{Connection, OpenFlags};
use shared::crafts::{GearRef, GearStat};

use super::{
    EconomyDaily, Reason, Switches,
    exchange::Market,
    loom::{self, LoomCatalog},
    sim_e::{BOTS_PER_ROLE, Book, Bot, DAY_H, FIRST_DAY, PLAY_AT_S, RESERVE, Role, STEP_H, Sim, WEEK_DAYS, game_db},
    stock::ShopStock,
};
use crate::{
    inventory::{GearCatalog, Inventory, ItemCatalog, VendorCatalogRes},
    quests::{
        commissions::{budget_for, parse_board, plan},
        happenings::{MarketEvents, MarketWorld},
    },
    school::house::{HouseProject, parse_projects, plan_donation},
    store::exchange::CommissionDay,
};

const DAYS: i64 = 28;
const KEEPERS: usize = 5;
const WATCH: [&str; 6] = ["Jobberknoll_Byproduct", "Mooncalf_Byproduct", "Diricawl_Byproduct", "Fwooper_Byproduct", "Dittany_Byproduct", "Maxima"];
const OUTFIT: &str = "Outfit_001_Rare";

struct Run {
    ratio: f64,
    weeks: Vec<f64>,
    created: i64,
    destroyed: i64,
    /// Exchange 7-day median at the end of each week, per watched item.
    medians: BTreeMap<&'static str, Vec<Option<u32>>>,
    loom_steps: u32,
    loom_gold: i64,
    donated: u32,
    by: BTreeMap<String, i64>,
    /// Polish pass: stock vs flow.
    savings: Option<super::sim_e::Savings>,
}

fn run(stage_f: bool, db: &std::path::Path) -> Run {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let vendors = VendorCatalogRes::load_for_test(&conn, &items);
    let shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    let lc = LoomCatalog::load(&conn);
    let gc = GearCatalog::load(&conn);
    let crops = super::sim_grow::Crop::all(&crate::gathering::CraftCatalog::load(&conn).expect("craft catalog"), None);
    let roles = [Role::Forager, Role::Grower, Role::Fighter, Role::Brewer];
    let mut bots: Vec<Bot> = (0..4 * BOTS_PER_ROLE)
        .map(|i| Bot { role: roles[i / BOTS_PER_ROLE], account: i as i64 + 1, inv: Inventory { money: 150, ..default() }, ask: HashMap::new(), bought: 0, bench: Default::default() })
        .collect();
    // Keepers: a Forager role (sells what it carries, buys nothing), told apart by index.
    let keepers: Vec<usize> = (bots.len()..bots.len() + KEEPERS).collect();
    for k in 0..KEEPERS {
        bots.push(Bot { role: Role::Forager, account: 100 + k as i64, inv: Inventory { money: 150, ..default() }, ask: HashMap::new(), bought: 0, bench: Default::default() });
    }
    let n_bots = bots.len();
    let mut s = Sim {
        items,
        shops,
        market: Market::default(),
        daily: EconomyDaily::default(),
        events: MarketEvents::default(),
        bots,
        next_id: 0,
        letters: vec![],
        book: Book::default(),
        maxima: vec![],
        fill_accounts: vec![],
        refusals: BTreeMap::new(),
        commission_paid: 0,
        commission_units: 0,
        trace: None,
    };
    s.market.load(vec![], vec![]);
    let board_tpl = parse_board(&crate::quests::commissions::COMMISSIONS.get());
    let big = [("BroomUpgrade_1", 200u32), ("Recipe_Maxima", 100), ("BroomUpgrade_2", 800), ("BroomUpgrade_3", 1500)];
    let project = parse_projects(&crate::school::house::PROJECTS.get()).into_iter().find(|p| p.id == "greenhouses").unwrap();
    let mut houses: [HouseProject; 4] = Default::default();
    let mut yesterday_s: i64 = n_bots as i64 * DAY_H as i64 * 3600;
    let mut last_restock = FIRST_DAY * 86_400;
    let mut out = Run { ratio: 0.0, weeks: vec![], created: 0, destroyed: 0, medians: BTreeMap::new(), loom_steps: 0, loom_gold: 0, donated: 0, by: BTreeMap::new(), savings: None };
    let mut week_mark = (0i64, 0i64);
    let start_stock = super::sim_e::purse_stock(&s);
    let (mut stocks, mut cum): (Vec<i64>, Vec<(i64, i64)>) = (vec![], vec![]);
    for d in 0..DAYS {
        let day = FIRST_DAY + d;
        s.daily.pinned_day = Some(day);
        let start = day * 86_400 + PLAY_AT_S;
        s.shops.restock((start - last_restock) as f32 / 3600.0);
        last_restock = start;
        s.events.update(start, MarketWorld::default(), crate::quests::commissions::MARKET_EVENT_CHANCE.get(), true);
        let effects = s.events.stock_effects();
        let types: HashMap<String, String> = s.shops.lines.keys().map(|(_, i)| (i.clone(), s.items.item_type(i).unwrap_or_default())).collect();
        s.shops.apply_effects(&effects, |i| types.get(i).cloned());
        let evs: Vec<_> = s.events.active.iter().map(|a| a.0).collect();
        let budget = budget_for(yesterday_s);
        let market_day = super::exchange::market_day(start);
        // Economy integrity: pay follows the Exchange (`commissions::pay_basis`).
        let mut board = plan(day, budget, &board_tpl, &evs, |i| crate::quests::commissions::pay_basis(s.items.buy_price(i), Some(&s.market), i, start), market_day);
        let mut book = CommissionDay { day, budget, paid: 0, active_s: 0 };
        let mut accounts: HashMap<(String, i64), u32> = HashMap::new();
        // Economy integrity: each account's commission gold today (its daily cap).
        let mut paid_by: HashMap<i64, u32> = HashMap::new();
        let steps = (DAY_H / STEP_H) as i64;
        for k in 0..steps {
            let now = start + (k as f32 * STEP_H * 3600.0) as i64;
            s.shops.restock(STEP_H);
            s.deliver_mail(now);
            for b in 0..s.bots.len() {
                if keepers.contains(&b) {
                    // Four beasts fed and brushed: HL's 1,500 s cycles, by-products by species.
                    for (it, n) in [("Mooncalf_Byproduct", 2), ("Jobberknoll_Byproduct", 1), ("Puffskein_Byproduct", 1)] {
                        s.bots[b].inv.add(it, n);
                    }
                    if k % 2 == 0 {
                        s.bots[b].inv.add("Diricawl_Byproduct", 1);
                        s.bots[b].inv.add("Fwooper_Byproduct", 1);
                    }
                    continue;
                }
                match s.bots[b].role {
                    Role::Forager => {
                        for (it, n) in [("LeechJuice", 6), ("HorklumpJuice", 3), ("LacewingFlies", 2), ("AshwinderEggs", 1), ("Moonstone", 3)] {
                            s.bots[b].inv.add(it, n);
                        }
                    }
                    Role::Grower => {
                        // rc124 (`sim_grow`): the table and a Room plot, tended once a step (before: 8 units for half a
                        // seed a step).
                        s.bots[b].bench.ensure(super::sim_grow::TABLE_POTS + super::sim_grow::PLOT_POTS, crops.len());
                        s.tend(b, &crops, super::sim_grow::Skill::default(), super::exchange::LISTED_FREE_UNITS.get(), now);
                    }
                    Role::Fighter => {
                        for (it, n) in [("Spider_Fang", 5), ("TrollMucus", 1), ("Wolf_Byproduct", 2)] {
                            s.bots[b].inv.add(it, n);
                        }
                        for p in ["Maxima", "WoundCleaning"] {
                            s.acquire(b, p, 1, now);
                            s.bots[b].inv.take(p, 1);
                        }
                    }
                    Role::Brewer => {
                        for (potion, a, c) in [("Maxima", "LeechJuice", "Spider_Fang"), ("WoundCleaning", "HorklumpJuice", "Dittany_Byproduct")] {
                            for _ in 0..2 {
                                s.acquire(b, a, 1, now);
                                s.acquire(b, c, 1, now);
                                if s.bots[b].inv.qty(a) > 0 && s.bots[b].inv.qty(c) > 0 {
                                    s.bots[b].inv.take(a, 1);
                                    s.bots[b].inv.take(c, 1);
                                    s.bots[b].inv.add(potion, 1);
                                }
                            }
                        }
                    }
                }
            }
            s.deliver_mail(now + 120);
        }
        let end = start + (DAY_H * 3600.0) as i64;
        s.deliver_mail(end);
        for b in 0..s.bots.len() {
            let account = s.bots[b].account;
            let keeper = keepers.contains(&b);
            super::credit(&mut s.bots[b].inv, super::sim::gate_quest_line(), Reason::Quest);
            if s.bots[b].role == Role::Fighter && !keeper {
                super::credit(&mut s.bots[b].inv, 96, Reason::DungeonPurse);
                super::pay_sale(&mut s.bots[b].inv, 1, 285, account, Some(&mut s.daily), None, Switches::ON);
            }
            super::debit(&mut s.bots[b].inv, 12, Reason::Floo);
            if keeper {
                // Feed (`CreatureFeed` at Penny's, 2 g) for four beasts' day.
                super::debit(&mut s.bots[b].inv, 40, Reason::Kind("feed"));
            }
            // Stage F: the Loom (a fighter works a Rare outfit, offence then defence, then a new one). Loom-sink pass: from
            // gold above its reserve, as its other big purchases (the by-products cost `loom.byproduct_mul` x HL's count, so
            // a fighter working from its last 60 g stopped buying its potions, and their Dittany fell).
            if stage_f && s.bots[b].role == Role::Fighter && !keeper && s.bots[b].inv.money >= RESERVE + 60 {
                let target = s.bots[b].inv.gear.iter().find(|g| g.off < 3 || g.def < 3).map(|g| (GearRef::Inst(g.iid), if g.off < 3 { (GearStat::Offence, g.off) } else { (GearStat::Defence, g.def) }));
                let (r, (stat, level)) = target.unwrap_or_else(|| {
                    s.bots[b].inv.add(OUTFIT, 1);
                    (GearRef::Carried(OUTFIT.into()), (GearStat::Offence, 0))
                });
                if let Some((need, _, _)) = loom::upgrade_cost(&lc, gc.rarity_of(OUTFIT), stat, level) {
                    for (it, n) in &need {
                        s.acquire(b, it, *n, end);
                    }
                    s.deliver_mail(end + 60);
                    let before = s.bots[b].inv.money;
                    if loom::upgrade(&lc, &gc, &mut s.bots[b].inv, &r, stat, loom::Worker { master: true, assisted: false, ..Default::default() }).is_ok() {
                        out.loom_steps += 1;
                        out.loom_gold += (before - s.bots[b].inv.money) as i64;
                    }
                }
            }
            // Stage F: growers give half their spare Dittany to the house project.
            if stage_f && s.bots[b].role == Role::Grower && !keeper {
                let house = b % 4;
                let carried = s.bots[b].inv.qty("Dittany_Byproduct");
                let give = carried.saturating_sub(4) / 2;
                if give > 0
                    && let Ok(p) = plan_donation(&project, &houses[house], account, carried, "Dittany_Byproduct", give, day / 7)
                {
                    for (i, n) in &p.items {
                        s.bots[b].inv.take(i, *n);
                        *houses[house].items.entry(i.clone()).or_default() += n;
                        out.donated += n;
                    }
                    houses[house].donors.insert(account, (p.units_after, day / 7, p.hp_week_after));
                }
            }
            for slot in board.iter_mut() {
                let row = slot.clone();
                let mine = accounts.get(&(row.id.clone(), account)).copied().unwrap_or(0);
                let units = crate::quests::commissions::units_to_take_now(s.bots[b].inv.qty(&row.item), &row, mine, paid_by.get(&account).copied().unwrap_or(0), &book, end).0;
                if units == 0 {
                    continue;
                }
                let gold = units * row.unit_pay;
                s.bots[b].inv.take(&row.item, units);
                super::credit(&mut s.bots[b].inv, gold, Reason::Kind("commission"));
                *paid_by.entry(account).or_default() += gold;
                slot.delivered += units;
                book.paid += gold;
                *accounts.entry((row.id.clone(), account)).or_default() += units;
            }
            let goods: Vec<String> = s.bots[b].inv.items.iter().filter(|i| s.items.is_living(&i.id)).map(|i| i.id.clone()).collect();
            for it in goods {
                s.list_surplus(b, &it, end);
            }
            {
                // Spending like everyone else (keepers too): the next big-ticket item, then Gladrags gear.
                let mut extras = 0;
                while let Some((it, price)) = big.get(s.bots[b].bought).copied().or((extras < 20).then_some(("Gladrags_RarePiece", 30)))
                    && s.bots[b].inv.money >= RESERVE + price
                {
                    super::debit(&mut s.bots[b].inv, price, Reason::Buy);
                    s.bots[b].inv.add(it, 1);
                    if s.bots[b].bought < big.len() {
                        s.bots[b].bought += 1;
                    } else {
                        extras += 1;
                    }
                }
            }
        }
        s.deliver_mail(end + 120);
        for b in &s.bots {
            let l = b.inv.ledger.take();
            s.book.add(l);
        }
        yesterday_s = n_bots as i64 * DAY_H as i64 * 3600;
        if (d + 1) % WEEK_DAYS == 0 {
            let (c, x) = (s.book.created(), s.book.destroyed());
            out.weeks.push((c - week_mark.0) as f64 / (x - week_mark.1).max(1) as f64);
            week_mark = (c, x);
            cum.push((c, x));
            stocks.push(super::sim_e::purse_stock(&s));
            for it in WATCH {
                out.medians.entry(it).or_default().push(s.market.median(it, end));
            }
        }
    }
    out.created = s.book.created();
    out.destroyed = s.book.destroyed();
    out.ratio = out.created as f64 / out.destroyed.max(1) as f64;
    out.by = s.book.by.clone();
    out.savings = Some(super::sim_e::savings(start_stock, &stocks, &cum, s.bots.len()));
    out
}

fn fmt(v: &[Option<u32>]) -> String {
    v.iter().map(|m| m.map_or("-".into(), |g| format!("{g:>3}"))).collect::<Vec<_>>().join(" ")
}

#[test]
fn stage_f_sim() {
    let Some(db) = game_db() else {
        println!("stage_f_sim: no HL data on this machine; skipped");
        return;
    };
    let before = run(false, &db);
    let after = run(true, &db);
    println!("\n== Economy Stage F sim: 25 bots (Stage E's 20 + 5 beast keepers), 28 days x 4 h ==");
    println!("Exchange 7-day median at the end of weeks 1-4 (g):");
    println!("  {:<24} {:<20} {:<20}", "item", "before", "Stage F");
    for it in WATCH {
        println!("  {it:<24} {:<20} {:<20}", fmt(&before.medians[it]), fmt(&after.medians[it]));
    }
    for (name, r) in [("before", &before), ("Stage F", &after)] {
        println!(
            "{name:<8}: created {} g, destroyed {} g, ratio {:.3} (weeks {})",
            r.created,
            r.destroyed,
            r.ratio,
            r.weeks.iter().map(|w| format!("{w:.3}")).collect::<Vec<_>>().join(", ")
        );
    }
    if let Some(sv) = &after.savings {
        super::sim_e::print_savings("Stage F stock vs flow", sv);
        assert!(sv.saving_not_inflation(), "the gold held keeps growing after week 1: {sv:?}");
    }
    println!("Stage F: {} Loom levels worked ({} g of fees), {} Dittany donated to Restore the Greenhouses", after.loom_steps, after.loom_gold, after.donated);
    println!("gold by kind (Stage F):");
    for (k, g) in &after.by {
        println!("  {k:<16} {g:>8}");
    }
    let last = |r: &Run, it: &str| r.medians[it].iter().rev().flatten().next().copied().unwrap_or(0);
    assert!(after.loom_steps > 0 && after.donated > 0);
    for it in ["Jobberknoll_Byproduct", "Mooncalf_Byproduct", "Diricawl_Byproduct", "Dittany_Byproduct"] {
        assert!(last(&after, it) >= last(&before, it), "{it}: {} before, {} with Stage F", last(&before, it), last(&after, it));
    }
    assert!((1.0..=1.15).contains(&after.ratio), "created / destroyed {:.3} outside 1.00-1.15", after.ratio);
}
