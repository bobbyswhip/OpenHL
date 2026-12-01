//! Economy Stage C proof (tests): the real craft rules ([`super::act`] → `crate::plots`,
//! `crate::vivarium`) on HL's real plants, creatures, generators and greenhouse potting table from the
//! owner's data (read-only; skipped when it isn't on this machine).
//!
//! `cargo test -p server stage_c -- --nocapture` prints the numbers.

use std::collections::BTreeMap;

use rusqlite::{Connection, OpenFlags};
use shared::{gathering::GatherAction, movement::FLOAT_HEIGHT, net::PlayerWorld};

use super::*;
use crate::plots::HusbandryRules;

const T0: i64 = 2_000_000_000;

struct Data {
    cat: CraftCatalog,
    items: crate::inventory::ItemCatalog,
    places: Placements,
}

fn data() -> Option<Data> {
    let home = shared::paths::openhl_home()?;
    let cache = std::fs::read_dir(home.join("cache")).ok()?.flatten().map(|e| e.path()).find(|p| p.join("PhoenixGameData.sqlite").is_file())?;
    let conn = Connection::open_with_flags(cache.join("PhoenixGameData.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let points = std::fs::read_dir(&cache).ok()?.flatten().map(|e| e.path().join("gathering.json")).find_map(|p| hlassets::export::gathering::load_cached(&p))?;
    let cat = CraftCatalog::load(&conn).ok()?;
    let regions = RegionIndex::new(vec![], [354430.0, -443246.0, -83000.0], &[]);
    let places = build_placements(&points, [354430.0, -443246.0, -83000.0], &cat, 600.0, &Zoning { regions: &regions, dungeon_keys: &[], rules: NodeRules::env() });
    Some(Data { items: crate::inventory::ItemCatalog::load_with(&conn, crate::economy::Switches::env()), cat, places })
}

/// One scripted player: standing at the greenhouse table (Overland) or in the Room of Requirement.
struct Bot<'a> {
    d: &'a Data,
    inv: Inventory,
    craft: Crafting,
    stock: NodeStock,
    rules: HusbandryRules,
    table: (u64, Vec3),
}

impl<'a> Bot<'a> {
    fn new(d: &'a Data, rules: HusbandryRules) -> Option<Self> {
        let s = d.places.stations.iter().find(|s| s.kind == StationKind::Potting)?;
        let mut stock = NodeStock::default();
        stock.loaded = true;
        let craft = Crafting { year: 3, ..Default::default() };
        Some(Bot { d, inv: Inventory::default(), craft, stock, rules, table: (s.id, s.pos + Vec3::Y * FLOAT_HEIGHT) })
    }

    fn act_in(&mut self, a: GatherAction, world: PlayerWorld, now: i64) -> Result<Done, String> {
        let mut ctx = NodeCtx { rules: NodeRules::env(), climate: Climate::default(), stock: &mut self.stock, husbandry: self.rules };
        act(&a, &self.d.cat, &self.d.places, &world, self.table.1, &mut self.inv, &mut self.craft, &mut ctx, false, now)
    }

    /// At the greenhouse table.
    fn table(&mut self, a: GatherAction, now: i64) -> Result<Done, String> {
        self.act_in(a, PlayerWorld::Overland, now)
    }

    /// In the Room of Requirement.
    fn room(&mut self, a: GatherAction, now: i64) -> Result<Done, String> {
        self.act_in(a, PlayerWorld::Dungeon("Sanctuary".into()), now)
    }
}

/// The proof's first line: Dittany planted at HL's greenhouse potting table gives exactly 3 harvests,
/// then the pot is empty (a fourth try finds nothing planted).
#[test]
fn stage_c_dittany_three_harvests() {
    let Some(d) = data() else {
        println!("stage C sim: no HL data on this machine; skipped");
        return;
    };
    let mut b = Bot::new(&d, HusbandryRules::default()).expect("a greenhouse potting table");
    let station = b.table.0;
    b.inv.add("Dittany_Seed", 1);
    let grow = d.cat.plants["Dittany"].growth_s;
    b.table(GatherAction::Plant { station, seed: "Dittany_Seed".into() }, T0).unwrap();
    let mut log = vec![];
    let mut t = T0;
    for _ in 0..4 {
        t += grow;
        log.push(match b.table(GatherAction::HarvestPlant { station }, t) {
            Ok(done) => done.text,
            Err(e) => format!("refused: {e}"),
        });
    }
    println!("stage C proof: Dittany at the greenhouse table (HL: {grow} s, yield {}):", d.cat.plants["Dittany"].yield_planted);
    for l in &log {
        println!("  {l}");
    }
    // Fun pass 2: pots take the season's extra yield too (`plots.soil`; the bot's climate is spring: +1).
    let spring = crate::gathering::SEASON_MODS.get().0.effect(&crate::gathering::Climate::default(), "Dittany_Byproduct", crate::gathering::NodeKind::Plant, false).1;
    assert_eq!(b.inv.qty("Dittany_Byproduct"), 3 * (d.cat.plants["Dittany"].yield_planted + spring));
    assert_eq!(log[3], "refused: nothing planted here");
    // The escape: HL's endless regrowth.
    let mut b = Bot::new(&d, HusbandryRules::legacy()).unwrap();
    b.inv.add("Dittany_Seed", 1);
    b.table(GatherAction::Plant { station, seed: "Dittany_Seed".into() }, T0).unwrap();
    for k in 1..=6 {
        b.table(GatherAction::HarvestPlant { station }, T0 + k * grow).unwrap();
    }
    println!("  OPENHL_SEED_HARVESTS=0: 6 harvests of one seed, still growing");
}

/// RC63 (RC62 gate: soil "tired" never reached live): the Room plot through `act`, as the player's
/// requests go: rent, Dittany's three harvests, Dittany again in the same (now free) pot -> the reply
/// says the soil is tired; Fertiliser -> "fresh again". `OPENHL_SOIL=0`: no tired soil.
#[test]
fn room_plot_soil_tires_and_fertiliser_freshens() {
    let Some(d) = data() else {
        println!("room plot soil: no HL data on this machine; skipped");
        return;
    };
    let rules = HusbandryRules::default();
    let mut b = Bot::new(&d, rules).expect("a greenhouse potting table");
    b.inv.money = 5_000;
    b.inv.add("Moonstone", 120);
    b.inv.add("Dittany_Seed", 3);
    b.inv.add(crate::plots::FERTILISER, 1);
    let plot = shared::gathering::ROR_PLOT_STATION;
    let grow = d.cat.plants["Dittany"].growth_s;
    b.room(GatherAction::PayRent { tier: 1 }, T0).unwrap();
    let first = b.room(GatherAction::Plant { station: plot, seed: "Dittany_Seed".into() }, T0).unwrap();
    assert!(!first.text.contains("tired"), "{}", first.text);
    let mut t = T0;
    for _ in 0..3 {
        t += grow;
        b.room(GatherAction::HarvestPlant { station: plot }, t).unwrap();
    }
    let again = b.room(GatherAction::Plant { station: plot, seed: "Dittany_Seed".into() }, t).unwrap();
    println!("room plot soil: {}", again.text);
    if !rules.soil {
        assert!(!again.text.contains("tired"));
        return;
    }
    assert!(again.text.contains("soil is tired of Dittany"), "{}", again.text);
    let f = b.room(GatherAction::Fertilise { station: plot }, t + 1).unwrap();
    println!("room plot soil: {}", f.text);
    assert!(f.text.contains("fresh again"), "{}", f.text);
}

/// The proof's second line: a Mooncalf (HL: 5 by-products / 1,500 s) yields its first cycle, then an
/// unfed cycle yields nothing, however long; fed (Mallowsweet) and brushed it yields again.
#[test]
fn stage_c_unfed_beast_stops() {
    let Some(d) = data() else {
        println!("stage C sim: no HL data on this machine; skipped");
        return;
    };
    let mut b = Bot::new(&d, HusbandryRules::default()).unwrap();
    let prod = d.cat.creatures["Mooncalf"].production_s;
    let mut row = crate::store::BeastRow { id: 1, species: "Mooncalf".into(), captured_at: T0, byproduct_at: T0 + prod, ..Default::default() };
    crate::vivarium::arrive(&mut row);
    b.craft.beasts.push(row);
    b.inv.add(crate::vivarium::BRUSH, 1);
    let mut lines = vec![];
    let mut step = |b: &mut Bot, a: GatherAction, t: i64| {
        let r = b.room(a.clone(), t);
        lines.push(format!("  t+{:>5} s {:?}: {}", t - T0, a, r.as_ref().map(|d| d.text.clone()).unwrap_or_else(|e| format!("refused: {e}"))));
        r.is_ok()
    };
    assert!(step(&mut b, GatherAction::CollectByproducts, T0 + prod));
    assert!(!step(&mut b, GatherAction::CollectByproducts, T0 + 2 * prod));
    assert!(!step(&mut b, GatherAction::CollectByproducts, T0 + 10 * prod));
    b.inv.add("Mallowsweet_Byproduct", 1);
    assert!(step(&mut b, GatherAction::Feed { beast: 0 }, T0 + 10 * prod));
    assert!(step(&mut b, GatherAction::Brush { beast: 0 }, T0 + 10 * prod));
    assert!(step(&mut b, GatherAction::CollectByproducts, T0 + 11 * prod));
    println!("stage C proof: an unfed Mooncalf stops after one cycle (HL {prod} s):");
    for l in &lines {
        println!("{l}");
    }
    assert_eq!(b.inv.qty("Mooncalf_Byproduct"), 2 * d.cat.creatures["Mooncalf"].harvest_count);
    assert_eq!(b.craft.viv.dung, 2);
}

/// The proof's third line, end to end through the happening: a poacher raid starts, `raid_tick`
/// pitches the camp by a den (HL poachers through the enemies console) and holds its dens; the school's
/// poacher kills reach the goal and the dens are freed at once.
#[test]
fn stage_c_raid_through_the_happening() {
    use crate::quests::{happenings::*, model::Ev};
    let mut w = World::new();
    w.insert_resource(Time::<Real>::default());
    w.insert_resource(HusbandryRules::default());
    w.init_resource::<crate::vivarium::DenLock>();
    w.init_resource::<crate::enemies::EnemyCommands>();
    let mut h = Happenings::default();
    h.start(Kind::PoacherRaid, 0.0, 600.0);
    w.insert_resource(h);
    w.insert_resource(crate::beasts::Beasts::test_dens(&[("Puffskein", Vec3::new(100.0, 2.0, 50.0))]));
    let mut s = Schedule::default();
    s.add_systems(crate::vivarium::raid_tick);
    s.run(&mut w);
    let lock = w.resource::<crate::vivarium::DenLock>().clone();
    assert!(lock.holds(Vec3::new(100.0, 2.0, 50.0)));
    let spawns = w.resource::<crate::enemies::EnemyCommands>().0.clone();
    assert!(spawns.iter().any(|l| l.starts_with("/spawn DW_Poacher_Captain 1 at:")), "{spawns:?}");
    let sync = w.resource::<Happenings>().sync(1.0);
    assert!(sync.at.is_some() && sync.goal == Some((0, crate::vivarium::RAID.get().0.goal)));
    // The school clears the camp.
    let goal = crate::vivarium::RAID.get().0.goal;
    let ev = Ev::Defeat { family: "poacher".into(), enemy: "DW_Poacher_Grunt".into(), named: false, area: crate::quests::model::Area::Overland };
    let who = Entity::from_bits(7);
    let mut reached = false;
    for _ in 0..goal {
        reached |= w.resource_mut::<Happenings>().on_event(who, &ev).1;
    }
    assert!(reached);
    // `raid_tick` runs once a second (real time); call it again past that.
    let mut s2 = Schedule::default();
    s2.add_systems(crate::vivarium::raid_tick);
    w.resource_mut::<Time<Real>>().advance_by(std::time::Duration::from_secs(2));
    s2.run(&mut w);
    let lock = w.resource::<crate::vivarium::DenLock>();
    assert!(lock.center.is_none() && lock.released == 1, "freed at once: {lock:?}");
    assert_eq!(goal_rewards_for(&Kind::PoacherRaid).len(), 1, "house points only (the commission is Stage E)");
    println!("stage C proof: raid — camp by the Puffskein den ({} spawn lines), dens held (refill {} s), {goal} poacher defeats reach the goal, dens freed", spawns.len(), lock.refill_s);
}

/// A grower's 4-hour day (Year 3): the greenhouse table (3 pots) + a 6-pot Room of Requirement plot,
/// 4 Mooncalves fed on home-grown Mallowsweet, dung composted into Fertiliser, some by-products sold
/// to the poacher fence. Gold created / destroyed and goods per hour, against economy.md §1.2.
#[test]
fn stage_c_growers_day() {
    let Some(d) = data() else {
        println!("stage C sim: no HL data on this machine; skipped");
        return;
    };
    // Seeds on a Year 3 budget: §1.2's Year 3 sinks (90 g/h) all spent at The Magic Neep; and with
    // gold no object (what the pots can make).
    for (label, rules, budget) in [
        ("after (Stage C), seeds on a Year 3 budget (90 g/h)", HusbandryRules::default(), Some(90)),
        ("after (Stage C), every pot always planted", HusbandryRules::default(), None),
        ("before (every Stage C escape), every pot always planted", HusbandryRules::legacy(), None),
    ] {
        let r = growers_day(&d, rules, budget);
        println!("stage C grower's day, {label}: {}", r.0);
        for l in r.1 {
            println!("    {l}");
        }
    }
}

fn growers_day(d: &Data, rules: HusbandryRules, seed_budget_h: Option<u32>) -> (String, Vec<String>) {
    let hours = 4.0;
    let day = (hours * 3600.0) as i64;
    let mut b = Bot::new(d, rules).unwrap();
    let station = b.table.0;
    b.inv.money = 5_000;
    b.inv.add("Moonstone", 120);
    b.inv.add(crate::vivarium::BRUSH, 1);
    let price = |id: &str| d.items.buy_price(id);
    let (mut spent_seeds, mut spent_rent, mut fence_in, mut fines) = (0u32, 0u32, 0u32, 0u32);
    let mut moonstone_used = 0u32;
    // The plot: a week's rent covers 7 such days (28 h): count a 4/28 share.
    if rules.plots {
        let before = (b.inv.money, b.inv.qty("Moonstone"));
        b.room(GatherAction::PayRent { tier: 1 }, T0).unwrap();
        spent_rent = before.0 - b.inv.money;
        moonstone_used += before.1 - b.inv.qty("Moonstone");
        let m = b.inv.qty("Moonstone");
        b.room(GatherAction::Conjure { generator: crate::plots::COMPOSTER.into() }, T0).unwrap();
        moonstone_used += m - b.inv.qty("Moonstone");
    }
    for i in 0..4 {
        let prod = d.cat.creatures["Mooncalf"].production_s;
        let mut row = crate::store::BeastRow { id: i + 1, species: "Mooncalf".into(), captured_at: T0, byproduct_at: T0 + prod, ..Default::default() };
        crate::vivarium::arrive(&mut row);
        b.craft.beasts.push(row);
    }
    b.room(GatherAction::Brush { beast: 0 }, T0).ok();
    // Seeds the grower plants: small pots Dittany / Mallowsweet / Knotgrass in turn, medium Shrivelfig, large Fluxweed.
    let small = ["Dittany_Seed", "Mallowsweet_Seed", "Knotgrass_Seed"];
    let mut turn = 0;
    let (mut fence_sold, mut sales) = (0u32, 0u32);
    // Economy integrity: the fence's day spread out and shared between accounts (this grower is one account).
    let mut fence_book = crate::vivarium::FenceBook::default();
    let mut t = T0;
    let mut fed_mallow = 0u32;
    while t < T0 + day {
        // Harvest whatever is grown (table, then plot) and replant.
        for (at_table, st) in [(true, station), (false, shared::gathering::ROR_PLOT_STATION)] {
            if !at_table && !rules.plots {
                continue;
            }
            loop {
                let r = if at_table { b.table(GatherAction::HarvestPlant { station: st }, t) } else { b.room(GatherAction::HarvestPlant { station: st }, t) };
                if r.is_err() {
                    break;
                }
            }
            // Plant every free pot, paying The Magic Neep only for a seed that goes in (a pot of its size is free).
            for _ in 0..24 {
                let seed = if turn % 5 == 3 { "Shrivelfig_Seed" } else if turn % 5 == 4 { "Fluxweed_Seed" } else { small[turn % 3] };
                turn += 1;
                let bought = b.inv.qty(seed) == 0;
                let elapsed_h = ((t - T0) / 3600 + 1) as u32;
                if bought && seed_budget_h.is_some_and(|g| spent_seeds + price(seed) > g * elapsed_h) {
                    continue;
                }
                if bought {
                    b.inv.add(seed, 1);
                }
                let r = if at_table { b.table(GatherAction::Plant { station: st, seed: seed.into() }, t) } else { b.room(GatherAction::Plant { station: st, seed: seed.into() }, t) };
                match r {
                    Ok(_) if bought => {
                        b.inv.money -= price(seed).min(b.inv.money);
                        spent_seeds += price(seed);
                    }
                    Ok(_) => {}
                    Err(_) => {
                        if bought {
                            b.inv.take(seed, 1);
                        }
                    }
                }
            }
            // Fertiliser from the Composter goes on the plot.
            while b.inv.qty(crate::plots::FERTILISER) > 0 && b.room(GatherAction::Fertilise { station: shared::gathering::ROR_PLOT_STATION }, t).is_ok() {}
        }
        // The Vivarium: feed (home-grown Mallowsweet), collect, compost.
        let m = b.inv.qty("Mallowsweet_Byproduct");
        b.room(GatherAction::Feed { beast: 0 }, t).ok();
        fed_mallow += m - b.inv.qty("Mallowsweet_Byproduct");
        b.room(GatherAction::CollectByproducts, t).ok();
        if rules.plots {
            b.room(GatherAction::CollectGenerator { generator: crate::plots::COMPOSTER.into() }, t).ok();
            b.room(GatherAction::RunGenerator { generator: crate::plots::COMPOSTER.into(), input: String::new() }, t).ok();
        }
        // Once an hour: half the Mooncalf by-products to the fence (the server's daily budget, patrol rolls).
        if rules.fence && (t - T0) % 3600 == 0 && t > T0 {
            let have = b.inv.qty("Mooncalf_Byproduct");
            let roll = ((sales as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11) as f64 / (1u64 << 53) as f64;
            let shop = price("Mooncalf_Byproduct");
            let (unit, left) = if crate::vivarium::fence_living() {
                let ft = crate::vivarium::FENCE.get().0;
                (crate::vivarium::fence_unit(shop, Some(crate::economy::living_value(None, "Mooncalf_Byproduct", shop, t, ft.min_trades, ft.no_history_frac))), fence_book.left_for(1, t))
            } else {
                (crate::vivarium::fence_unit(shop, None), fence_book.left(t))
            };
            if let Ok(deal) = crate::vivarium::fence_deal_at(unit, have / 2, have, left, 3, roll) {
                b.inv.take("Mooncalf_Byproduct", deal.sold);
                fence_in += deal.paid;
                fence_book.note(1, deal.paid);
                fines += deal.fine;
                fence_sold += deal.sold;
                sales += 1;
            }
        }
        t += 60;
    }
    // Goods made (what is in the bags, plus what went to the fence or into the beasts).
    let mut goods: BTreeMap<String, u32> = BTreeMap::new();
    for s in &b.inv.items {
        if s.id.ends_with("_Byproduct") {
            goods.insert(s.id.clone(), s.qty);
        }
    }
    *goods.entry("Mooncalf_Byproduct".into()).or_default() += fence_sold;
    *goods.entry("Mallowsweet_Byproduct".into()).or_default() += fed_mallow;
    let value: u32 = goods.iter().map(|(k, q)| price(k) * q).sum();
    let share = hours as f32 / 28.0;
    let rent_h = (spent_rent as f32 + moonstone_used as f32 * price("Moonstone") as f32) * share / hours as f32;
    let created_h = fence_in as f32 / hours as f32;
    let destroyed_h = spent_seeds as f32 / hours as f32 + rent_h + fines as f32 / hours as f32;
    let head = format!(
        "gold created {created_h:.0} g/h (fence {fence_in} g in {sales} sales, {fence_sold} by-products), destroyed {destroyed_h:.0} g/h (seeds {:.0}, rent + conjuring {rent_h:.1} g-eq, fines {:.0}); goods {:.0} units/h worth {:.0} g/h at the scaled shop price",
        spent_seeds as f32 / hours as f32,
        fines as f32 / hours as f32,
        goods.values().sum::<u32>() as f32 / hours as f32,
        value as f32 / hours as f32
    );
    let lines = goods.iter().map(|(k, q)| format!("{k}: {:.1}/h ({} g each)", *q as f32 / hours as f32, price(k))).chain([format!("Mallowsweet fed to the beasts: {fed_mallow}; dung left {}; Fertiliser made and spread through the Composter", b.craft.viv.dung)]).collect();
    (head, lines)
}
