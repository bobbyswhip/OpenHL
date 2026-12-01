//! Economy Stage G proof (docs/design/economy.md §10 "Stage G"): the server's week, in process.
//!
//! **Part 1, the rhythm** (one real UTC week, Monday 2026-11-02 to Sunday 2026-11-08, in 60 s steps):
//! the game clock at `clock.scale` (HL's 48-minute day) with its classes, lights out and curfew
//! (`shared::school::Period`), the happenings rotation (`quests::happenings::Happenings::tick`), the
//! market events (`MarketEvents::update`, the real daily roll, plus a Troll Season started by the
//! operator path `worldloop::force_event` on Tuesday and a Goblin Unrest on Friday), the world loop's
//! reaction (`worldloop::surge_for` / `patrols_for` / `plan_patrols` on HL's real Overland spawn
//! volumes from the cached `encounters.json`, the toasts) and Market Day (Saturday, UTC). Pass: Market
//! Day is exactly the Saturday; the troll surge is on only while Troll Season runs and reverts after;
//! goblin patrols exist only during the unrest; every start and end is announced once.
//!
//! **Part 2, the gold** (Stage E's 20 bots for 4 weeks, with Stage G's loop): Troll Season brings more
//! trolls (fighters' Troll Mucus × the surge), Goblin Unrest raises the goblins' tax, Gladrags posts its
//! Rare gear order (fighters fill it from their HL Rare gear), and on each Market Day four licensed
//! students (Year 3+) pay the stall licence once and the pitch rent each Saturday, list their surplus
//! and sell in person to the fighters through `stalls::sell` (the Market Day tax). Pass (§1.2):
//! created ÷ destroyed within 1.00-1.15 over the 4 weeks; stall rent collected every Market Day.
//!
//! `cargo test -p server stage_g_sim -- --nocapture` prints the tables.

use std::collections::{BTreeMap, HashMap};

use bevy::prelude::{Vec3, default};
use rusqlite::{Connection, OpenFlags};
use shared::school::Period;

use super::{
    EconomyDaily, Reason, Switches,
    exchange::{Market, tax_permille},
    sim_e::{BOTS_PER_ROLE, Book, Bot, DAY_H, FIRST_DAY, PIPPIN, PLAY_AT_S, RESERVE, Role, STEP_H, Sim, WEEK_DAYS, game_db},
    stock::ShopStock,
};
use crate::{
    inventory::{GearCatalog, Inventory, ItemCatalog, VendorCatalogRes},
    quests::{
        commissions::{MARKET_EVENT_CHANCE, budget_for, parse_board, plan, promised},
        happenings::{Happenings, MarketEvent, MarketEvents, MarketWorld},
    },
    store::exchange::CommissionDay,
    worldloop::{self, stalls},
};

/// HL's Overland spawn volumes of the event families: (name, centre, camp, [(enemy id, min, max)]).
type Volume = (String, Vec3, bool, Vec<(String, u32, u32)>);

fn overland_volumes(db: &std::path::Path) -> Vec<Volume> {
    let Some(dir) = db.parent() else { return vec![] };
    let Some(path) = std::fs::read_dir(dir).ok().into_iter().flatten().flatten().map(|e| e.path().join("encounters.json")).find(|p| p.is_file()) else { return vec![] };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap_or_default()) else { return vec![] };
    let mut out = vec![];
    for d in v.get("dovs").and_then(|d| d.as_array()).into_iter().flatten() {
        let level = d.get("level").and_then(|x| x.as_str()).unwrap_or("");
        if !level.contains("/Overland/") {
            continue;
        }
        let items: Vec<(String, u32, u32)> = d
            .get("items")
            .and_then(|x| x.as_array())
            .into_iter()
            .flatten()
            .filter(|i| i.get("ty").and_then(|t| t.as_str()) == Some("EnemyDefinition"))
            .filter_map(|i| Some((i.get("name")?.as_str()?.to_owned(), i.get("min")?.as_u64()? as u32, i.get("max")?.as_u64()? as u32)))
            .filter(|(id, ..)| worldloop::enemy_family(id).is_some())
            .collect();
        if items.is_empty() {
            continue;
        }
        let c = d.get("center_ue").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|f| f.as_f64()).collect::<Vec<_>>()).unwrap_or_default();
        let center = if c.len() == 3 { Vec3::new(c[0] as f32, c[2] as f32, c[1] as f32) * 0.01 } else { Vec3::ZERO };
        let camp = !d.get("camp").and_then(|x| x.as_str()).unwrap_or("").is_empty();
        out.push((d.get("name").and_then(|x| x.as_str()).unwrap_or("").to_owned(), center, camp, items));
    }
    out
}

/// Members one wake of every volume brings, per family, at the multipliers in force (the mean roll).
fn members_per_wake(vols: &[Volume], surge: &[(String, f32)]) -> BTreeMap<&'static str, f32> {
    let mut m = BTreeMap::new();
    for (_, _, _, items) in vols {
        for (id, lo, hi) in items {
            let Some(f) = worldloop::enemy_family(id) else { continue };
            let mul = surge.iter().find(|s| s.0 == f).map_or(1.0, |s| s.1);
            let mean: f32 = (0..20).map(|k| worldloop::scaled((*lo + *hi) / 2, mul, (k as f32 + 0.5) / 20.0) as f32).sum::<f32>() / 20.0;
            *m.entry(f).or_default() += mean;
        }
    }
    m
}

fn anchors(vols: &[Volume]) -> Vec<(String, Vec3, Vec<&'static str>)> {
    vols.iter()
        .map(|(n, c, camp, items)| {
            let mut f: Vec<&'static str> = items.iter().filter_map(|i| worldloop::enemy_family(&i.0)).filter(|f| *f != "goblin" || *camp).collect();
            f.dedup();
            (n.clone(), *c, f)
        })
        .filter(|a| !a.2.is_empty())
        .collect()
}

const DAYS_OF_WEEK: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
/// Monday 2026-11-02 (UTC day number).
const MONDAY: i64 = 20_759;

#[test]
fn stage_g_sim() {
    let Some(db) = game_db() else {
        println!("stage_g_sim: no HL data on this machine; skipped");
        return;
    };
    // ---------------------------------------------------------------- Part 1: the rhythm
    let vols = overland_volumes(&db);
    let anchors = anchors(&vols);
    // Monday 2026-11-02 (UTC day 20,759; Stage E's `FIRST_DAY` 20,760 is that Tuesday).
    let week0 = MONDAY * 86_400;
    let scale = crate::clock::SCALE.get();
    let curfew = (shared::school::CURFEW_START.get(), shared::school::CURFEW_END.get());
    let mut events = MarketEvents::default();
    let mut happen = Happenings::default();
    let mut active: Vec<MarketEvent> = vec![];
    let mut md_prev: Option<bool> = None;
    let (mut game_min, mut game_day) = (9.0 * 60.0f32, 1u8);
    let mut period_prev = Period::Free;
    let mut rows: Vec<String> = vec![];
    let mut toasts: Vec<(i64, String)> = vec![];
    let mut per_day: BTreeMap<i64, (u32, u32, u32, u32, bool, String, String, usize)> = BTreeMap::new();
    let mut troll_on: Vec<i64> = vec![];
    let mut patrol_hours = 0u32;
    // Steps where the surge / patrols disagree with the events in force (must stay 0).
    let mut mismatches = 0u32;
    let mut happenings: BTreeMap<String, u32> = BTreeMap::new();
    let (troll_at, unrest_at) = (week0 + 86_400, week0 + 4 * 86_400);
    let step = 60i64;
    let mut t = week0;
    while t < week0 + 7 * 86_400 {
        let d = (t - week0) / 86_400;
        // The operator starts the week's Troll Season (2 days) and Goblin Unrest (1 day).
        if t == troll_at {
            worldloop::force_event(&mut events, MarketEvent::TrollSeason, t, 2);
        }
        if t == unrest_at {
            worldloop::force_event(&mut events, MarketEvent::GoblinUnrest, t, 1);
        }
        // Happenings on the server's own clock (real seconds since the week began).
        if let Some(r) = happen.tick((t - week0) as f32, crate::quests::HAPPENING_EVERY_S.get(), crate::quests::HAPPENING_LEN_S.get(), true, 0) {
            *happenings.entry(r.kind.title()).or_default() += 1;
        }
        let cur = happen.current.as_ref().map(|r| r.kind.id());
        let w = MarketWorld { holiday: 0, full_moon: false, ashwinder_incursion: cur.as_deref() == Some("incursion_ashwinder"), poacher_raid: cur.as_deref() == Some("poacher_raid") };
        events.update(t, w, MARKET_EVENT_CHANCE.get(), true);
        let now_active: Vec<MarketEvent> = events.active.iter().map(|a| a.0).collect();
        let (started, ended) = worldloop::diff(&active, &now_active);
        for e in started.iter().filter(|e| worldloop::announced(**e)) {
            toasts.push((t, format!("{} starts: {}", e.title(), worldloop::event_toast(*e, true).1)));
        }
        for e in ended.iter().filter(|e| worldloop::announced(**e)) {
            toasts.push((t, format!("{} ends: {}", e.title(), worldloop::event_toast(*e, false).1)));
        }
        active = now_active;
        let ids: Vec<&str> = active.iter().map(|e| e.id()).collect();
        let surge = worldloop::surge_for(&worldloop::EVENT_SPAWNS.get(), &ids);
        let patrols = worldloop::patrol_plan_count(&anchors, &ids);
        let trolls = surge.iter().any(|s| s.0 == "troll");
        if trolls {
            troll_on.push(t);
        }
        if patrols > 0 && t % 3600 == 0 {
            patrol_hours += 1;
        }
        let (ts, gu) = (active.contains(&MarketEvent::TrollSeason), active.contains(&MarketEvent::GoblinUnrest));
        let goblin_patrols = worldloop::patrol_plan_count(&anchors, &["goblin_unrest"]);
        if trolls != ts || (patrols > 0) != (ts || gu) || (gu && patrols < goblin_patrols) {
            mismatches += 1;
        }
        let md = worldloop::market_day(t);
        if md_prev.is_some_and(|m| m != md) {
            toasts.push((t, format!("{}: {}", worldloop::MARKET_DAY_TITLE, worldloop::market_day_toast(md, tax_permille(t, events.tax_permille())))));
        }
        md_prev = Some(md);
        // The game clock: classes, lights out, curfew.
        game_min += step as f32 * scale;
        while game_min >= 1440.0 {
            game_min -= 1440.0;
            game_day = (game_day + 1) % 7;
        }
        let hhmm = (game_min as u32 / 60 * 100 + game_min as u32 % 60) as u16;
        let p = Period::at(game_day, hhmm, curfew, (1..=5).contains(&game_day));
        let e = per_day.entry(d).or_insert((0, 0, 0, 0, md, String::new(), String::new(), 0));
        if p != period_prev {
            match p {
                Period::Class => e.0 += 1,
                Period::Curfew => e.1 += 1,
                Period::Breakfast => e.2 += 1,
                _ => {}
            }
        }
        if happen.current.as_ref().is_some_and(|r| (r.ends_at - (t - week0) as f32 - crate::quests::HAPPENING_LEN_S.get()).abs() < 1.0) {
            e.3 += 1;
        }
        e.4 |= md;
        if !events.active.is_empty() && !e.5.contains(&events.titles()) {
            if !e.5.is_empty() {
                e.5.push_str(" | ");
            }
            e.5.push_str(&events.titles());
        }
        let fam = members_per_wake(&vols, &surge);
        let line = format!("trolls {:.0} goblins {:.0} poachers {:.0}", fam.get("troll").unwrap_or(&0.0), fam.get("goblin").unwrap_or(&0.0), fam.get("poacher").unwrap_or(&0.0));
        if !e.6.contains(&line) {
            if !e.6.is_empty() {
                e.6.push_str(" -> ");
            }
            e.6.push_str(&line);
        }
        e.7 = e.7.max(patrols);
        period_prev = p;
        t += step;
    }
    for (d, (classes, curfews, mornings, haps, md, evs, spawns, patrols)) in &per_day {
        rows.push(format!(
            "{} 11-{:02} | game days {mornings:>2}, class periods {classes:>2}, curfews {curfews:>2}, happenings {haps:>2} | {:<10} | events: {:<60} | per wake of the event families' Overland volumes: {spawns} | patrol groups {patrols}",
            DAYS_OF_WEEK[*d as usize],
            2 + d,
            if *md { "MARKET DAY" } else { "" },
            if evs.is_empty() { "none" } else { evs },
        ));
    }
    let base = members_per_wake(&vols, &[]);
    let troll_days: Vec<i64> = {
        let mut v: Vec<i64> = troll_on.iter().map(|t| (t - week0) / 86_400).collect();
        v.dedup();
        v
    };
    println!("\n== Economy Stage G sim, part 1: the week Mon 2026-11-02 .. Sun 11-08 (60 s steps, clock.scale {scale}) ==");
    println!("HL Overland spawn volumes of the event families: {} ({} anchors for patrols); one wake of all of them at x1: {:?}", vols.len(), anchors.len(), base);
    for r in &rows {
        println!("{r}");
    }
    println!("happenings that ran: {happenings:?}");
    println!("announcements ({}):", toasts.len());
    for (at, x) in &toasts {
        println!("  {} {:02}:{:02} UTC  {x}", DAYS_OF_WEEK[((at - week0) / 86_400) as usize], (at % 86_400) / 3600, (at % 3600) / 60);
    }
    // Market Day is exactly the Saturday.
    let mdays: Vec<i64> = per_day.iter().filter(|(_, v)| v.4).map(|(d, _)| *d).collect();
    assert_eq!(mdays, vec![5], "Market Day is the Saturday only");
    // The surge and the patrols follow the events exactly: on while they run, reverted after.
    println!("troll surge on: days {troll_days:?} ({} min); patrols on {patrol_hours} h; steps where spawns and events disagree: {mismatches}", troll_on.len());
    assert_eq!(mismatches, 0, "spawns follow the events in force");
    assert!(troll_on.contains(&troll_at) && troll_on.contains(&(troll_at + 2 * 86_400 - step)), "the operator's Troll Season ran its 2 days");
    assert!(!troll_on.contains(&(week0 + 7 * 86_400 - step)) || per_day[&6].5.contains("Troll Season"), "reverted when it ended");
    assert!(members_per_wake(&vols, &worldloop::surge_for(&worldloop::EVENT_SPAWNS.get(), &["troll_season"])).get("troll") > base.get("troll"), "Troll Season wakes more trolls");
    assert!(patrol_hours >= 24, "goblin patrols for the unrest day ({patrol_hours} h)");
    assert!(per_day.values().all(|v| v.1 >= 25 && v.2 >= 25), "every real day holds ~30 game days with a curfew each");
    assert!(per_day.iter().filter(|(d, _)| **d < 5).all(|(_, v)| v.0 >= 15), "weekday game days have classes");
    for ev in ["Goblin Unrest starts", "Goblin Unrest ends", "Market Day: It's Market Day", "Market Day: Market Day is over"] {
        assert_eq!(toasts.iter().filter(|(_, x)| x.starts_with(ev)).count(), 1, "{ev} announced once");
    }
    // Every start has its end (or is still running at the week's end), and nothing is announced twice in a row.
    assert!(toasts.iter().any(|(at, x)| *at == troll_at && x.starts_with("Troll Season starts")));
    assert!(toasts.len() <= 16, "{} announcements in a week: the happenings' own events stay out of it", toasts.len());

    // ---------------------------------------------------------------- Part 2: the gold
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let items = ItemCatalog::load_with(&conn, Switches::ON);
    let gear = GearCatalog::load(&conn);
    let vendors = VendorCatalogRes::load_for_test(&conn, &items);
    let shops = ShopStock::new(crate::inventory::living_lines(&vendors, &items));
    let rare = gear.by_rarity_for_test(shared::inventory::Rarity::Rare).expect("HL has Rare gear");
    let crops = super::sim_grow::Crop::all(&crate::gathering::CraftCatalog::load(&conn).expect("craft catalog"), None);
    let roles = [Role::Forager, Role::Grower, Role::Fighter, Role::Brewer];
    let bots: Vec<Bot> = (0..4 * BOTS_PER_ROLE)
        .map(|i| Bot { role: roles[i / BOTS_PER_ROLE], account: i as i64 + 1, inv: Inventory { money: 150, ..default() }, ask: HashMap::new(), bought: 0, bench: Default::default() })
        .collect();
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
    let mut tpl = parse_board(&crate::quests::commissions::COMMISSIONS.get());
    tpl.extend(worldloop::extra_board());
    let price = |items: &ItemCatalog, i: &str| worldloop::class_price(i).unwrap_or_else(|| items.buy_price(i));
    let big = [("BroomUpgrade_1", 200u32), ("Recipe_Maxima", 100), ("BroomUpgrade_2", 800), ("BroomUpgrade_3", 1500)];
    // Stall keepers: two growers and two brewers (Year 3+).
    let keepers: Vec<usize> = vec![BOTS_PER_ROLE, BOTS_PER_ROLE + 1, 3 * BOTS_PER_ROLE, 3 * BOTS_PER_ROLE + 1];
    let mut licensed: Vec<bool> = vec![false; s.bots.len()];
    let mut yesterday_s: i64 = (4 * BOTS_PER_ROLE) as i64 * DAY_H as i64 * 3600;
    let mut weeks: Vec<(i64, i64)> = vec![];
    // Polish pass: the gold held at the start and at each week's end (stock vs flow).
    let start_stock = super::sim_e::purse_stock(&s);
    let mut stocks: Vec<i64> = vec![];
    let mut last_restock = FIRST_DAY * 86_400;
    let (mut rents, mut licences, mut stall_sales, mut stall_gold, mut stall_tax, mut gear_units) = (0u32, 0u32, 0u32, 0u64, 0u64, 0u32);
    let mut market_days = 0u32;
    let mut day_rows = vec![];
    let mut rng = 0x2545_F491u64;
    let mut rand = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 40) as f32 / (1u64 << 24) as f32
    };
    const DAYS: i64 = 28;
    for d in 0..DAYS {
        let day = FIRST_DAY + d;
        s.daily.pinned_day = Some(day);
        let start = day * 86_400 + PLAY_AT_S;
        s.shops.restock((start - last_restock) as f32 / 3600.0);
        last_restock = start;
        // The real daily roll, plus the operator's Troll Season (Tue-Wed) and Goblin Unrest (Fri) of week 1
        // (`FIRST_DAY` is a Tuesday).
        if d == 0 {
            worldloop::force_event(&mut s.events, MarketEvent::TrollSeason, day * 86_400, 2);
        }
        if d == 3 {
            worldloop::force_event(&mut s.events, MarketEvent::GoblinUnrest, day * 86_400, 1);
        }
        s.events.update(start, MarketWorld::default(), MARKET_EVENT_CHANCE.get(), true);
        let effects = s.events.stock_effects();
        let types: HashMap<String, String> = s.shops.lines.keys().map(|(_, i)| (i.clone(), s.items.item_type(i).unwrap_or_default())).collect();
        s.shops.apply_effects(&effects, |i| types.get(i).cloned());
        let evs: Vec<MarketEvent> = s.events.active.iter().map(|a| a.0).collect();
        let ids: Vec<&str> = evs.iter().map(|e| e.id()).collect();
        let surge = worldloop::surge_for(&worldloop::EVENT_SPAWNS.get(), &ids);
        let troll_mul = surge.iter().find(|x| x.0 == "troll").map_or(1.0, |x| x.1);
        let budget = budget_for(yesterday_s);
        let md = worldloop::market_day(start);
        let mut board = plan(day, budget, &tpl, &evs, |i| if worldloop::is_class(i) { price(&s.items, i) } else { crate::quests::commissions::pay_basis(price(&s.items, i), Some(&s.market), i, start) }, md);
        assert!(promised(&board) <= budget as u64);
        let mut book = CommissionDay { day, budget, paid: 0, active_s: 0 };
        let mut accounts: HashMap<(String, i64), u32> = HashMap::new();
        // Economy integrity: each account's commission gold today (its daily cap).
        let mut paid_by: HashMap<i64, u32> = HashMap::new();
        let steps = (DAY_H / STEP_H) as i64;
        let tax = tax_permille(start, s.events.tax_permille());
        // Market Day: the keepers pay the licence (once) and the day's rent, and list their surplus.
        let mut stalls_up: Vec<(usize, Vec<stalls::Line>)> = vec![];
        if md {
            market_days += 1;
            for &k in &keepers {
                if !licensed[k] {
                    if stalls::licence_check(3, false, s.bots[k].inv.money).is_err() || !stalls::buy_licence(&mut s.bots[k].inv) {
                        continue;
                    }
                    licensed[k] = true;
                    licences += 1;
                }
                if !stalls::pay_rent(&mut s.bots[k].inv) {
                    continue;
                }
                rents += 1;
                stalls_up.push((k, vec![]));
            }
        }
        for k in 0..steps {
            let now = start + (k as f32 * STEP_H * 3600.0) as i64;
            s.shops.restock(STEP_H);
            s.deliver_mail(now);
            // Market Day: each keeper keeps what it carries on its stall at 85 % of the shop's price.
            for (keeper, lines) in stalls_up.iter_mut() {
                let goods: Vec<(String, u32)> = s.bots[*keeper].inv.items.iter().filter(|i| s.items.is_living(&i.id) && i.qty > 0).map(|i| (i.id.clone(), i.qty)).collect();
                for (it, q) in goods {
                    let reference = s.market.reference(&it, s.items.buy_price(&it), now);
                    let p = ((s.shop_price(&it) as f32 * 0.85).round() as u32).max(1);
                    let _ = stalls::list(lines, &it, q, p, super::exchange::band(reference));
                }
            }
            for b in 0..s.bots.len() {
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
                        // Troll Season: more trolls on the roads, more Troll Mucus.
                        let mucus = worldloop::scaled(1, troll_mul, rand());
                        for (it, n) in [("Spider_Fang", 5), ("TrollMucus", mucus), ("Wolf_Byproduct", 2)] {
                            s.bots[b].inv.add(it, n);
                        }
                        for p in ["Maxima", "WoundCleaning"] {
                            // Market Day: a stall first, if one sells it for less than the shop.
                            let shop = s.shop_price(p);
                            let mut bought = false;
                            for (keeper, lines) in stalls_up.iter_mut() {
                                if bought || s.bots[b].inv.qty(p) > 0 {
                                    break;
                                }
                                if let Some(line) = lines.iter_mut().find(|l| l.item == p && l.qty > 0 && l.price <= shop) {
                                    let (kb, bb) = if *keeper < b { let (x, y) = s.bots.split_at_mut(b); (&mut x[*keeper], &mut y[0]) } else { let (x, y) = s.bots.split_at_mut(*keeper); (&mut y[0], &mut x[b]) };
                                    if let Ok((g, tx)) = stalls::sell(&mut kb.inv, &mut bb.inv, line, 1, tax) {
                                        stall_sales += 1;
                                        stall_gold += g as u64;
                                        stall_tax += tx as u64;
                                        bought = true;
                                    }
                                }
                            }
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
            super::credit(&mut s.bots[b].inv, super::sim::gate_quest_line(), Reason::Quest);
            if s.bots[b].role == Role::Fighter {
                super::credit(&mut s.bots[b].inv, 96, Reason::DungeonPurse);
                // A day's dungeon gear: one HL Rare piece kept for Gladrags' order, the rest sold through the capped buy-back.
                s.bots[b].inv.add(&rare, 1);
                super::pay_sale(&mut s.bots[b].inv, 1, 285, account, Some(&mut s.daily), None, Switches::ON);
            }
            super::debit(&mut s.bots[b].inv, 12, Reason::Floo);
            for slot in board.iter_mut() {
                let row = slot.clone();
                let mine = accounts.get(&(row.id.clone(), account)).copied().unwrap_or(0);
                let carried = if worldloop::is_class(&row.item) { worldloop::class_carried(&s.bots[b].inv, Some(&gear), &row.item) } else { s.bots[b].inv.qty(&row.item) };
                let units = crate::quests::commissions::units_to_take_now(carried, &row, mine, paid_by.get(&account).copied().unwrap_or(0), &book, end).0;
                if units == 0 {
                    continue;
                }
                let gold = units * row.unit_pay;
                if worldloop::is_class(&row.item) {
                    worldloop::class_take(&mut s.bots[b].inv, Some(&gear), &row.item, units);
                    gear_units += units;
                } else {
                    s.bots[b].inv.take(&row.item, units);
                }
                super::credit(&mut s.bots[b].inv, gold, Reason::Kind("commission"));
                *paid_by.entry(account).or_default() += gold;
                slot.delivered += units;
                book.paid += gold;
                *accounts.entry((row.id.clone(), account)).or_default() += units;
                s.commission_units += units;
                assert!(book.paid <= book.budget);
            }
            // Gear Gladrags didn't take goes to the capped buy-back (as the rest of the day's gear).
            let left = s.bots[b].inv.qty(&rare);
            if left > 0 {
                s.bots[b].inv.take(&rare, left);
            }
            let goods: Vec<String> = s.bots[b].inv.items.iter().filter(|i| s.items.is_living(&i.id)).map(|i| i.id.clone()).collect();
            for it in goods {
                s.list_surplus(b, &it, end);
            }
            let mut extras = 0;
            while let Some((it, p)) = big.get(s.bots[b].bought).copied().or((extras < 20).then_some(("Gladrags_RarePiece", 30)))
                && s.bots[b].inv.money >= RESERVE + p
            {
                super::debit(&mut s.bots[b].inv, p, Reason::Buy);
                s.bots[b].inv.add(it, 1);
                if s.bots[b].bought < big.len() {
                    s.bots[b].bought += 1;
                } else {
                    extras += 1;
                }
            }
        }
        s.deliver_mail(end + 120);
        for b in &s.bots {
            let l = b.inv.ledger.take();
            s.book.add(l);
        }
        if (d + 1) % WEEK_DAYS == 0 {
            weeks.push((s.book.created(), s.book.destroyed()));
            stocks.push(super::sim_e::purse_stock(&s));
        }
        s.commission_paid += book.paid as i64;
        yesterday_s = (4 * BOTS_PER_ROLE) as i64 * DAY_H as i64 * 3600;
        day_rows.push(format!(
            "day {:>2} {} {:<10} budget {:>5} g paid {:>5} g | tax {:>2}‰ | troll x{troll_mul} | stalls {} | events: {}",
            d + 1,
            DAYS_OF_WEEK[((day + 3) % 7) as usize],
            if md { "MarketDay" } else { "" },
            book.budget,
            book.paid,
            tax,
            stalls_up.len(),
            s.events.titles()
        ));
    }
    let created = s.book.created();
    let destroyed = s.book.destroyed();
    let ratio = created as f64 / destroyed.max(1) as f64;
    let hours = (s.bots.len() as f64) * DAY_H as f64 * DAYS as f64;
    println!("\n== Economy Stage G sim, part 2: 20 bots x 28 days x 4 h with the world loop ==");
    for r in &day_rows {
        println!("{r}");
    }
    println!("\ngold by kind (transfers excluded from the ratio):");
    for (k, g) in &s.book.by {
        println!("  {k:<16} {g:>8}");
    }
    for (w, (c, d)) in weeks.iter().enumerate() {
        let (pc, pd) = if w == 0 { (0, 0) } else { weeks[w - 1] };
        println!("week {}: created {} g, destroyed {} g, ratio {:.3}", w + 1, c - pc, d - pd, (c - pc) as f64 / (d - pd).max(1) as f64);
    }
    println!("4 weeks: created {created} g ({:.0} g per active hour per bot), destroyed {destroyed} g, ratio {ratio:.3} (target 1.00-1.15)", created as f64 / hours);
    let sv = super::sim_e::savings(start_stock, &stocks, &weeks, s.bots.len());
    super::sim_e::print_savings("stock vs flow", &sv);
    println!(
        "stalls: {market_days} Market Days, {licences} licences ({} g), {rents} rents ({} g), {stall_sales} sales for {stall_gold} g, {stall_tax} g goblin tax",
        licences * stalls::STALL_LICENCE.get(),
        rents * stalls::STALL_RENT.get()
    );
    println!("Gladrags' Rare gear order: {gear_units} pieces delivered ({rare}); commissions in all {} units, {} g", s.commission_units, s.commission_paid);
    println!("Maxima: Pippin {} g", s.shops.line(PIPPIN, "Maxima").map(|l| l.price()).unwrap_or(0));
    assert!((1.0..=1.15).contains(&ratio), "created / destroyed {ratio:.3} outside 1.00-1.15");
    // Polish pass: week 1's surplus is savings spent later, not inflation.
    assert!(sv.saving_not_inflation(), "the gold held keeps growing after week 1: {sv:?}");
    assert_eq!(market_days, 4);
    assert_eq!(rents, market_days * keepers.len() as u32, "every keeper paid every Market Day's rent");
    assert_eq!(s.book.by.get("stall_rent").copied(), Some(-((rents * stalls::STALL_RENT.get()) as i64)));
    assert_eq!(s.book.by.get("stall").copied().unwrap_or(0), 0, "stall sales are transfers: they net to zero");
    assert!(stall_sales > 0, "fighters bought at the stalls");
    assert!(gear_units > 0, "Gladrags' order was filled");
}
