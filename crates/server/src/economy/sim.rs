//! In-process econ sim (economy Stage A proof, docs/design/economy.md §10; modelled on
//! `combat_sim.rs`): scripted bots through the real server code: `dungeon_world::chests` (the
//! dungeon roll, the daily purse), `inventory::grant_chest_loot` (Knuts, chest coin per account,
//! quest gold), and the shop path `handle_sell` uses (`inventory::sale_refusal`, `ItemCatalog`'s
//! scaled prices, `economy::pay_sale` and the per-account buy-back). Loot pools roll from the
//! owner's real HL data (`PhoenixGameData.sqlite`, read-only); without it the sim is skipped.
//!
//! Scripts (each a fresh account and day), run with every escape set (before) and with Stage A on
//! (after):
//! - **Dungeon loop**: a 4-hour play day (the day §1.2's buy-back share implies: 60 g/day = 15 g/h; the targets
//!   carry `economy.buyback_daily`'s share, which is §1.2's own at 60 g)
//!   of one dungeon at two cycles an hour (the audit's rate: clear, leave, 10-minute reset), selling
//!   every piece of gear at Gladrags after each cycle. `Castle_Dungeon_1` (T1: 13 chests, 7
//!   padlocked) for a Year 1 student, `Cairn_Dungeon_8` (T3: 16 chests, 7 padlocked) for Year 3;
//!   padlocked chests are caches (`dungeon_world::parse_world`), the bot opens them all.
//! - **Chest sweep**: 35 Overland chests an hour (the audit's rate, HL's default `Clothing_M` roll),
//!   then an alt on the same account sweeping the same chests.
//! - **Daily-task day**: the day's three dailies (the real pool's average) and two happening goals.
//! - **A new student's first days** (time-to-afford): starter chain, then each 4-hour day = 1 h
//!   tasks, 2 h `Castle_Dungeon_1`, 1 h chest sweep; when the cumulative purse first covers each item.
//!
//! `cargo test -p server econ_sim -- --nocapture` prints the tables.

use std::path::PathBuf;

use avian3d::prelude::Position;
use bevy::prelude::*;
use rusqlite::{Connection, OpenFlags};
use shared::{
    combat::PlayerId,
    inventory::{FLOO_POWDER_ID, GearPower, ItemStack},
    net::{PlayerName, PlayerWorld},
};

use super::*;
use crate::{
    dungeon_loot::LootConfig,
    dungeon_world::{DungeonUses, DungeonWorlds},
    inventory::{GearCatalog, Inventory, ItemCatalog, VendorCatalogRes},
    persist::{ChestClaimed, Persisted},
    quests::model::Reward,
};

/// Hours per dungeon cycle (two an hour).
const CYCLE_H: f32 = 0.5;
/// The play day the targets assume.
const DAY_H: f32 = 4.0;
/// Overland chests opened per hour.
const CHESTS_PER_H: usize = 35;
const GEAR_SHOP: &str = "AugustusHill";

fn game_db() -> Option<PathBuf> {
    let home = shared::paths::openhl_home()?;
    std::fs::read_dir(home.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())
}

/// A dungeon's chests: `n` in all, `caches` of them padlocked.
fn chest_spec(n: usize, caches: usize) -> Vec<(String, bool)> {
    (0..n).map(|i| (format!("Chest_{i:02}"), i < caches)).collect()
}

struct Econ {
    app: App,
    sw: Switches,
    conn: Connection,
    next_pid: u64,
}

/// Gold gained in one script, by ledger reason.
#[derive(Default, Debug, Clone)]
struct Take {
    by: Vec<(String, i64)>,
    hours: f32,
}

impl Take {
    fn total(&self) -> i64 {
        self.by.iter().map(|(_, g)| g).sum()
    }
    fn per_h(&self) -> f32 {
        self.total() as f32 / self.hours.max(1e-3)
    }
    fn add(&mut self, l: Vec<(String, i64)>) {
        for (k, g) in l {
            match self.by.iter_mut().find(|(kk, _)| *kk == k) {
                Some(e) => e.1 += g,
                None => self.by.push((k, g)),
            }
        }
    }
}

impl Econ {
    fn new(db: &std::path::Path, sw: Switches) -> Econ {
        let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("game DB");
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_message::<ChestClaimed>();
        let items = ItemCatalog::load_with(&conn, sw);
        let vendors = VendorCatalogRes::load_for_test(&conn, &items);
        app.insert_resource(sw)
            .insert_resource(EconomyDaily { pinned_day: Some(20_000), ..default() })
            .init_resource::<DungeonUses>()
            .insert_resource(DungeonWorlds::test_new(vec![], LootConfig::load_with(sw)))
            .insert_resource(crate::collectibles::WorldObjects::with_db(Some(db.to_path_buf())))
            .insert_resource(GearCatalog::load(&conn))
            .insert_resource(items)
            .insert_resource(vendors)
            .add_systems(Update, (crate::dungeon_world::chests, crate::inventory::grant_chest_loot).chain());
        app.update();
        Econ { app, sw, conn, next_pid: 1 }
    }

    /// A new character of `account` (a fresh account when `None`).
    fn student(&mut self, account: Option<i64>) -> Entity {
        let pid = self.next_pid;
        self.next_pid += 1;
        let account = account.unwrap_or(pid as i64);
        let inv = Inventory { money: crate::inventory::STARTING_MONEY.get(), items: vec![ItemStack { id: FLOO_POWDER_ID.into(), qty: 3 }], ..default() };
        self.app
            .world_mut()
            .spawn((
                Name::new(format!("bot{pid}")),
                crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(pid), placed: true, spawned_at: 0.0, cell: None },
                Position(Vec3::ZERO),
                PlayerWorld::Overland,
                PlayerId(pid),
                PlayerName(format!("bot{pid}")),
                inv,
                GearPower::default(),
                Persisted::new(account, pid as i64, 0.0, None, 30.0),
                AccountChests::loaded(Vec::<String>::new()),
            ))
            .id()
    }

    fn money(&self, e: Entity) -> u32 {
        self.app.world().get::<Inventory>(e).expect("inv").money
    }

    fn ledger(&mut self, e: Entity) -> Vec<(String, i64)> {
        self.app.world().get::<Inventory>(e).expect("inv").ledger.take()
    }

    fn next_day(&mut self) {
        let mut d = self.app.world_mut().resource_mut::<EconomyDaily>();
        d.pinned_day = d.pinned_day.map(|x| x + 1);
    }

    /// Sells every gear piece carried at the gear shop, through the shop's own sale path.
    fn sell_gear(&mut self, e: Entity) {
        let sw = self.sw;
        let world = self.app.world_mut();
        let stacks: Vec<(String, u32)> = world.get::<Inventory>(e).expect("inv").items.iter().map(|s| (s.id.clone(), s.qty)).collect();
        let account = world.get::<Persisted>(e).map_or(0, |p| p.account_id);
        world.resource_scope(|world, mut daily: Mut<EconomyDaily>| {
            let items = world.resource::<ItemCatalog>();
            let vendors = world.resource::<VendorCatalogRes>();
            let sales: Vec<(String, u32, u32)> = stacks
                .into_iter()
                .filter(|(id, _)| items.is_gear(id) && crate::inventory::sale_refusal(items, vendors, id, GEAR_SHOP, sw).is_none())
                .filter_map(|(id, q)| items.sell_price(&id).map(|p| (id, q, p)))
                .collect();
            let mut inv = world.get_mut::<Inventory>(e).expect("inv");
            for (id, q, price) in sales {
                let sold = inv.take(&id, q);
                pay_sale(&mut inv, sold, price, account, Some(&mut *daily), None, sw);
            }
        });
    }

    /// One cycle of `key`: every chest opened, gear sold.
    fn dungeon_cycle(&mut self, e: Entity, key: &str) {
        *self.app.world_mut().get_mut::<PlayerWorld>(e).expect("world") = PlayerWorld::Dungeon(key.into());
        let ids: Vec<String> = chest_spec_of(key).into_iter().map(|c| c.0).collect();
        self.app.world_mut().resource_mut::<DungeonUses>().0.extend(ids.into_iter().map(|id| (e, id)));
        self.app.update();
        *self.app.world_mut().get_mut::<PlayerWorld>(e).expect("world") = PlayerWorld::Overland;
        self.sell_gear(e);
    }

    fn add_dungeon(&mut self, key: &str, band: u8) {
        let spec = chest_spec_of(key);
        let chests: Vec<(&str, Vec3, bool)> = spec.iter().map(|(id, cache)| (id.as_str(), Vec3::ZERO, *cache)).collect();
        let w = crate::dungeon_world::test_world(key, band, &chests);
        self.app.world_mut().resource_mut::<DungeonWorlds>().worlds.insert(key.into(), w);
    }

    fn reset_dungeon(&mut self, key: &str, stamp: i64) {
        if let Some(w) = self.app.world_mut().resource_mut::<DungeonWorlds>().worlds.get_mut(key) {
            w.test_reset(stamp);
        }
    }

    /// A dungeon play session of `hours` (two cycles an hour), one account, one day.
    fn dungeon_loop(&mut self, key: &str, band: u8, hours: f32) -> Take {
        self.add_dungeon(key, band);
        self.next_day();
        let e = self.student(None);
        self.ledger(e);
        let cycles = (hours / CYCLE_H).round() as i64;
        for c in 0..cycles {
            self.reset_dungeon(key, 10_000 + c * 1800);
            self.dungeon_cycle(e, key);
        }
        let mut t = Take { hours, ..default() };
        t.add(self.ledger(e));
        t
    }

    /// A purse hopper: one cycle in each of `keys` (two an hour), one account, one day.
    fn rotation(&mut self, keys: &[&str], band: u8) -> Take {
        self.next_day();
        let e = self.student(None);
        self.ledger(e);
        for (i, k) in keys.iter().enumerate() {
            self.add_dungeon(k, band);
            self.reset_dungeon(k, 20_000 + i as i64);
            self.dungeon_cycle(e, k);
        }
        let mut t = Take { hours: keys.len() as f32 * CYCLE_H, ..default() };
        t.add(self.ledger(e));
        t
    }

    /// Overland chests `from..from+n` for `e` (HL's default `Clothing_M` roll, as `collectibles`).
    fn chest_sweep(&mut self, e: Entity, from: usize, n: usize) {
        for i in from..from + n {
            let id = format!("Chest_Sim_{i:04}");
            let items = hlassets::gamedb::roll_loot(&self.conn, None, &id);
            self.app.world_mut().resource_mut::<Messages<ChestClaimed>>().write(ChestClaimed { player: e, id, items, tier: 0 });
        }
        self.app.update();
        self.sell_gear(e);
    }

    /// Quest gold as `quests::pay` sends it (a `Knuts` stack on a `quest:` claim).
    fn quest_gold(&mut self, e: Entity, claim: &str, rewards: &[Reward]) {
        let items: Vec<String> = rewards.iter().filter_map(|r| if let Reward::Gold(n) = r { Some(format!("{} x{n}", crate::inventory::LOOT_MONEY_ITEM)) } else { None }).collect();
        if !items.is_empty() {
            self.app.world_mut().resource_mut::<Messages<ChestClaimed>>().write(ChestClaimed { player: e, id: claim.into(), items, tier: 0 });
            self.app.update();
        }
    }

    fn shop_price(&self, vendor: &str, item: &str) -> Option<u32> {
        self.app.world().resource::<VendorCatalogRes>().price(vendor, item)
    }
}

fn chest_spec_of(key: &str) -> Vec<(String, bool)> {
    // docs/design/dungeons-open-world.md §1.1: chests (padlocks).
    match key {
        "Castle_Dungeon_1" => chest_spec(13, 7),
        "Cairn_Dungeon_8" => chest_spec(16, 7),
        "Castle_Dungeon_10" => chest_spec(13, 4),
        "Castle_Dungeon_19" => chest_spec(5, 3),
        "Cav_Dungeon_03" => chest_spec(19, 4),
        "Cav_Dungeon_06" => chest_spec(18, 7),
        "HauntedShop_Dungeon_03" => chest_spec(11, 4),
        "Hogsmeade_Dungeon_02" => chest_spec(4, 2),
        "OneEyedWitch_Dungeon" => chest_spec(8, 3),
        _ => chest_spec(10, 3),
    }
}

/// The real task content: (average gold of one daily, the starter chain's gold).
fn task_gold() -> (f32, u32) {
    let (cat, _) = crate::quests::content::build(None, &crate::quests::content::WorldFacts::default());
    let gold = |rs: &[Reward]| rs.iter().map(|r| if let Reward::Gold(n) = r { *n } else { 0 }).sum::<u32>();
    let dailies: Vec<u32> = cat.daily_pool.iter().filter_map(|id| cat.quest(id)).map(|q| gold(&q.rewards)).collect();
    let starter: u32 = cat.quests.iter().filter(|q| q.kind == shared::quests::QuestKind::Starter).map(|q| gold(&q.rewards)).sum();
    (dailies.iter().sum::<u32>() as f32 / dailies.len().max(1) as f32, starter)
}

/// rc140: the gates' quest line (`sim_contraband::Cfg::quest_daily`, `sim_e`, `sim_f`, `sim_g`): `econ_sim`'s
/// daily-task hour, three dailies at the pool's average (rounded; the live catalog, so at `quests.repeat_gold_scale`)
/// and two happening goals. 146 g at repeat 1 (3 x 22 + 2 x 40), 119 g at rc140's 0.6 (3 x 13 + 80).
pub(super) fn gate_quest_line() -> u32 {
    static LINE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LINE.get_or_init(|| {
        let goal: u32 = crate::quests::happenings::goal_rewards().iter().map(|r| if let Reward::Gold(n) = r { *n } else { 0 }).sum();
        3 * task_gold().0.round() as u32 + 2 * goal
    })
}

/// rc140: the gates' quest line follows the task gold: 119 g at today's defaults (146 at repeat 1).
#[test]
fn gate_quest_line_is_the_daily_task_hour() {
    assert_eq!(crate::quests::tuning::REPEAT_GOLD_SCALE.get(), 0.6);
    assert_eq!(gate_quest_line(), 119);
}

fn row(label: &str, before: &Take, after: &Take, target: Option<f32>) -> String {
    let t = target.map_or("-".into(), |t| format!("{t:.0} (±25 %: {:.0}-{:.0})", t * 0.75, t * 1.25));
    format!("| {label} | {:.0} | {:.0} | {t} | {} |", before.per_h(), after.per_h(), after.by.iter().map(|(k, g)| format!("{k} {g}")).collect::<Vec<_>>().join(", "))
}

/// The Stage A proof run (rc75's dungeon rules, `Switches::RC75`: rc76's dungeon goods are
/// `dungeon_tier_sim`'s). Prints the before / after table; fails if a dungeon loop misses its target.
#[test]
fn econ_sim() {
    let Some(db) = game_db() else {
        println!("econ sim: no PhoenixGameData.sqlite on this machine; skipped");
        return;
    };
    let mut out = vec!["| Script | before g/h | after g/h | target g/h | after, by reason (g) |".to_string(), "|---|---:|---:|---|---|".into()];
    let mut results = vec![];
    // rc140: §1.2's split gives the capped buy-back 15 g/h, `economy.buyback_daily` (60 g) over the 4-hour day;
    // the targets carry the property's share (60 g gives §1.2's own 60 / 100; 45 g would give 56.25 / 96.25).
    let bb = |t: f32| t - 15.0 + BUYBACK_DAILY.get() as f32 / DAY_H;
    // rc167 (`scratch/notes/rc167-gear-protocol.md`, coordinator): T1 sources no longer give Legendary gear (`gear.drops`
    // t1 tops out at Rare; HL-chosen Legendaries are held to it), so a T1 loop sells no Legendary: 49 -> 45 g/h. The T1
    // target is 55 (band still ±25 %); T3 keeps 100.
    for (key, band, year_target) in [("Castle_Dungeon_1", 1u8, bb(55.0)), ("Cairn_Dungeon_8", 3, bb(100.0))] {
        let before = Econ::new(&db, Switches::OFF).dungeon_loop(key, band, DAY_H);
        let after = Econ::new(&db, Switches::RC75).dungeon_loop(key, band, DAY_H);
        let one_h = Econ::new(&db, Switches::RC75).dungeon_loop(key, band, 1.0);
        out.push(row(&format!("dungeon loop {key} (T{band}), {DAY_H} h"), &before, &after, Some(year_target)));
        out.push(row("  same, a 1 h session", &Econ::new(&db, Switches::OFF).dungeon_loop(key, band, 1.0), &one_h, None));
        results.push((key, after.per_h(), year_target));
    }
    // The purse hopper: eight T1 dungeons, one cycle each, in a 4-hour day.
    let t1 = ["Castle_Dungeon_1", "Castle_Dungeon_10", "Castle_Dungeon_19", "Cav_Dungeon_03", "Cav_Dungeon_06", "HauntedShop_Dungeon_03", "Hogsmeade_Dungeon_02", "OneEyedWitch_Dungeon"];
    out.push(row("rotation: 8 T1 dungeons, 1 cycle each, 4 h", &Econ::new(&db, Switches::OFF).rotation(&t1, 1), &Econ::new(&db, Switches::RC75).rotation(&t1, 1), Some(bb(60.0))));
    // Chest sweep, then an alt on the same account over the same chests.
    let sweep = |sw: Switches| {
        let mut ec = Econ::new(&db, sw);
        let main = ec.student(Some(77));
        ec.ledger(main);
        ec.chest_sweep(main, 0, CHESTS_PER_H);
        let mut t = Take { hours: 1.0, ..default() };
        t.add(ec.ledger(main));
        ec.next_day();
        let alt = ec.student(Some(77));
        // The store's join load: every chest claim of the account.
        let ids: Vec<String> = (0..CHESTS_PER_H).map(|i| format!("Chest_Sim_{i:04}")).collect();
        ec.app.world_mut().entity_mut(alt).insert(AccountChests::loaded(ids));
        ec.ledger(alt);
        ec.chest_sweep(alt, 0, CHESTS_PER_H);
        let mut a = Take { hours: 1.0, ..default() };
        a.add(ec.ledger(alt));
        (t, a)
    };
    let (sb, ab) = sweep(Switches::OFF);
    let (sa, aa) = sweep(Switches::RC75);
    out.push(row(&format!("chest sweep ({CHESTS_PER_H} chests/h)"), &sb, &sa, None));
    out.push(row("  an alt, same chests, next day", &ab, &aa, None));
    // Daily-task day: three dailies and two happening goals.
    let (daily_avg, starter_gold) = task_gold();
    let tasks = |sw: Switches| {
        let mut ec = Econ::new(&db, sw);
        let e = ec.student(None);
        ec.ledger(e);
        for i in 0..3 {
            ec.quest_gold(e, &format!("quest:daily_{i}@d1"), &[Reward::Gold(daily_avg.round() as u32)]);
        }
        for i in 0..2 {
            ec.quest_gold(e, &format!("quest:happening:goal:{i}"), &crate::quests::happenings::goal_rewards());
        }
        let mut t = Take { hours: 1.0, ..default() };
        t.add(ec.ledger(e));
        t
    };
    out.push(row("daily-task hour (3 dailies + 2 happening goals)", &tasks(Switches::OFF), &tasks(Switches::RC75), None));
    println!("\neconomy Stage A sim (gold per active hour)\n{}", out.join("\n"));

    // Time-to-afford for a new student.
    let afford = |sw: Switches| {
        let mut ec = Econ::new(&db, sw);
        ec.add_dungeon("Castle_Dungeon_1", 1);
        let e = ec.student(None);
        ec.quest_gold(e, "quest:starter_chain", &[Reward::Gold(starter_gold)]);
        // (hour, purse) after each played hour; starter chain in the first hour.
        let mut curve = vec![(0.0f32, ec.money(e))];
        let mut hour = 0.0;
        let mut chest = 0;
        let mut stamp = 50_000;
        for day in 0..10 {
            ec.next_day();
            for i in 0..3 {
                ec.quest_gold(e, &format!("quest:daily_{i}@d{day}"), &[Reward::Gold(daily_avg.round() as u32)]);
            }
            ec.quest_gold(e, &format!("quest:happening:goal:{day}"), &crate::quests::happenings::goal_rewards());
            hour += 1.0;
            curve.push((hour, ec.money(e)));
            for _ in 0..2 {
                for _ in 0..2 {
                    stamp += 1800;
                    ec.reset_dungeon("Castle_Dungeon_1", stamp);
                    ec.dungeon_cycle(e, "Castle_Dungeon_1");
                }
                hour += 1.0;
                curve.push((hour, ec.money(e)));
            }
            ec.chest_sweep(e, chest, CHESTS_PER_H);
            chest += CHESTS_PER_H;
            hour += 1.0;
            curve.push((hour, ec.money(e)));
        }
        let price = |v: &str, i: &str| ec.shop_price(v, i);
        let items: Vec<(&str, Option<u32>)> = vec![
            ("Floo Powder (J. Pippin's)", price("PercivalPippin", FLOO_POWDER_ID)),
            ("Edurus potion (J. Pippin's)", price("PercivalPippin", "Edurus")),
            ("Maxima recipe", price("PercivalPippin", "Recipe_Maxima")),
            ("Mallowsweet seed (Magic Neep)", ec.app.world().resource::<VendorCatalogRes>().lines("TimothyTeasdale").iter().find(|l| l.item_id.contains("Mallowsweet")).map(|l| l.price)),
            ("Wand handle recipe (Ollivanders)", price("GerboldOllivander", "Recipe_Wand01_Var1")),
            ("Cheapest broom (Spintwitches)", ec.app.world().resource::<VendorCatalogRes>().lines("AlbieWeekes").iter().filter(|l| shared::brooms::broom_id(&l.item_id).is_some()).map(|l| l.price).min()),
            ("Broom upgrade 1", price("AlbieWeekes", "Broom_Upgrade1")),
            ("Thunderbrew potion", price("PercivalPippin", "AutoDamagePotion")),
            ("Broom upgrade 3", price("AlbieWeekes", "Broom_Upgrade3")),
        ];
        items.into_iter().map(|(n, p)| (n, p, p.and_then(|p| curve.iter().find(|(_, m)| *m >= p).map(|c| c.0)))).collect::<Vec<_>>()
    };
    let (b, a) = (afford(Switches::OFF), afford(Switches::RC75));
    let mut t = vec!["| Item | before: price / hours to afford | after: price / hours to afford |".to_string(), "|---|---|---|".into()];
    let cell = |p: Option<u32>, h: Option<f32>| match (p, h) {
        (Some(p), Some(h)) => format!("{p} g / {h:.0} h"),
        (Some(p), None) => format!("{p} g / > 40 h"),
        _ => "not stocked".into(),
    };
    for ((n, pb, hb), (_, pa, ha)) in b.iter().zip(&a) {
        t.push(format!("| {n} | {} | {} |", cell(*pb, *hb), cell(*pa, *ha)));
    }
    println!("\nA new Year 1 student (150 g start, starter chain {starter_gold} g; each 4 h day = 1 h tasks, 2 h Castle_Dungeon_1, 1 h chest sweep; hours of play to first afford, nothing else bought)\n{}", t.join("\n"));

    for (key, gph, target) in results {
        assert!((gph - target).abs() <= target * 0.25, "{key}: {gph:.0} g/h is outside ±25 % of the §1.2 target {target}");
    }
}

// ---------------------------------------------------------------------------
// rc76: the launch economy's dungeon audit (per tier, rc75 vs rc76)
// ---------------------------------------------------------------------------

/// Two dungeons of each band (docs/design/dungeons-open-world.md §1's bands), the pair a player
/// alternates between (two purses a day). Chest counts: `chest_spec_of`.
pub(super) const TIER_DUNGEONS: [(&str, &str); 5] = [
    ("Castle_Dungeon_1", "Castle_Dungeon_10"),
    ("Cav_Dungeon_05", "Cairn_Dungeon_2"),
    ("Cairn_Dungeon_8", "Cairn_Dungeon_3"),
    ("GobMine_Dungeon_07", "PercivalTower_Dungeon"),
    ("DeathlyHallows_Dungeon", "Pensieve_Tomb_1"),
];

/// The chests a headless server parsed from HL's own `objects.json` (runs/after, 2026-11-14): HL's
/// dungeons hold ordinary chests (no padlocked ones in these); the boss cache comes from the enemies.
fn live_spec(key: &str) -> Vec<(String, bool)> {
    let n = match key {
        "Castle_Dungeon_1" => 13,
        "Cav_Dungeon_05" => 23,
        "Cairn_Dungeon_8" => 16,
        "GobMine_Dungeon_07" => 30,
        "DeathlyHallows_Dungeon" => 133,
        _ => 16,
    };
    chest_spec(n, 0)
}

/// One cleared run: galleons, the loot's full vendor value (scaled sell price, before the buy-back
/// cap), gear pieces by rarity (Basic..Legendary) and their total power (`Rarity::stat_pct`).
#[derive(Default, Clone, Copy, Debug)]
pub(super) struct RunTake {
    pub gold: i64,
    pub vendor: i64,
    pub gear: [u32; 5],
    pub power: f32,
    /// rc158: finished potions found, in [`RUN_POTIONS`]' order, and their share of `vendor`.
    pub potions: [u32; 4],
    pub potion_vendor: i64,
}

/// rc158: the brewable potions a dungeon chest can hold (`RunTake::potions`).
pub(super) const RUN_POTIONS: [&str; 4] = ["WoundCleaning", "Maxima", "Edurus", "AMFillPotion"];

impl Econ {
    fn add_tier_dungeon(&mut self, key: &str, band: u8) {
        let spec = live_spec(key);
        let chests: Vec<(&str, Vec3, bool)> = spec.iter().map(|(id, cache)| (id.as_str(), Vec3::ZERO, *cache)).collect();
        let w = crate::dungeon_world::test_world(key, band, &chests);
        self.app.world_mut().resource_mut::<DungeonWorlds>().worlds.insert(key.into(), w);
    }

    /// One full clear of `key` at cycle stamp `stamp`: every chest, the boss down; what it gave.
    fn tier_run(&mut self, e: Entity, key: &str, stamp: i64) -> RunTake {
        // The live server runs enemies: the chest by the boss is its cache (the last one here).
        let boss = live_spec(key).last().map(|c| c.0.clone());
        if let Some(w) = self.app.world_mut().resource_mut::<DungeonWorlds>().worlds.get_mut(key) {
            w.test_reset(stamp);
            if let Some(b) = &boss {
                w.test_boss(b);
            }
        }
        let before: Vec<(String, u32)> = self.app.world().get::<Inventory>(e).expect("inv").items.iter().map(|s| (s.id.clone(), s.qty)).collect();
        let money = self.money(e) as i64;
        *self.app.world_mut().get_mut::<PlayerWorld>(e).expect("world") = PlayerWorld::Dungeon(key.into());
        let ids: Vec<String> = live_spec(key).into_iter().map(|c| c.0).collect();
        self.app.world_mut().resource_mut::<DungeonUses>().0.extend(ids.into_iter().map(|id| (e, id)));
        self.app.update();
        *self.app.world_mut().get_mut::<PlayerWorld>(e).expect("world") = PlayerWorld::Overland;
        let mut t = RunTake { gold: self.money(e) as i64 - money, ..default() };
        let world = self.app.world();
        let (items, gear) = (world.resource::<ItemCatalog>(), world.resource::<GearCatalog>());
        for s in &world.get::<Inventory>(e).expect("inv").items {
            let had = before.iter().find(|(id, _)| *id == s.id).map_or(0, |b| b.1);
            let got = s.qty.saturating_sub(had);
            if got == 0 {
                continue;
            }
            let value = rest_payout(items, world.resource::<VendorCatalogRes>(), &s.id) as i64 * got as i64;
            t.vendor += value;
            if let Some(k) = RUN_POTIONS.iter().position(|p| *p == shared::inventory::base_item(&s.id)) {
                t.potions[k] += got;
                t.potion_vendor += value;
            }
            if gear.slot_of(&s.id).is_some() {
                let r = gear.rarity_of(&s.id);
                t.gear[r as usize] += got;
                t.power += r.stat_pct() * got as f32;
            }
        }
        t
    }
}

/// rc115 (`scratch/notes/rc115-income-measure-protocol.md`): what the shops' buy-back pays for one looted unit at rest,
/// as `inventory::handle_sell` does: a living line (materials, drops, potions) pays `economy.sellback_frac` of the best
/// shop line that stocks it (nothing where no shop does), anything else HL's sell price. Before: HL's sell price for
/// everything, which is 0 for materials (unsellable in HL, 1 g after the floor) and 1 g for potions, so a run was
/// worth only its gear: T3 56 g where the live clears measured ~500 g (Cairn_Dungeon_3 / Cairn_Dungeon_8 on the
/// server, 16-33 chests: ~20 Troll Mucus, ~13 Ashwinder Eggs, ~8 Maxima, ~8 Wiggenweld, ~10 Edurus, Moonstone).
/// Shelf room and the price drop as a line fills are not modelled (the daily buy-back cap binds first).
fn rest_payout(items: &ItemCatalog, vendors: &VendorCatalogRes, id: &str) -> u32 {
    if items.is_living(id) {
        let base = shared::inventory::base_item(id);
        return vendors.vendor_ids().iter().filter_map(|v| vendors.price(v, base)).max().map_or(0, crate::economy::stock::sellback);
    }
    items.sell_price(id).unwrap_or(0)
}

/// `days` play days of `runs` clears a day (two an hour, alternating the band's two dungeons, so
/// both daily purses are taken), one account: every run's take, in order.
pub(super) fn tier_days(db: &std::path::Path, sw: Switches, band: u8, days: usize, runs: usize) -> Vec<Vec<RunTake>> {
    let (a, b) = TIER_DUNGEONS[(band.clamp(1, 5) - 1) as usize];
    let mut ec = Econ::new(db, sw);
    ec.add_tier_dungeon(a, band);
    ec.add_tier_dungeon(b, band);
    let e = ec.student(None);
    let mut out = vec![];
    let mut stamp = 100_000;
    for _ in 0..days {
        ec.next_day();
        let mut day = vec![];
        for r in 0..runs {
            stamp += 1800;
            day.push(ec.tier_run(e, if r % 2 == 0 { a } else { b }, stamp));
        }
        out.push(day);
    }
    out
}

/// A fighter's dungeon hour (two clears, both purses) by band T1..T5: (gold, vendor value of the
/// loot), the mean over `days` (the contraband sim's `Cfg::dungeon`).
pub(super) fn dungeon_hour(db: &std::path::Path, sw: Switches, days: usize) -> [(u32, u32); 5] {
    let mut out = [(0, 0); 5];
    for (i, o) in out.iter_mut().enumerate() {
        let d = tier_days(db, sw, i as u8 + 1, days, 2);
        let n = d.len().max(1) as i64;
        let gold: i64 = d.iter().flatten().map(|r| r.gold).sum();
        let vendor: i64 = d.iter().flatten().map(|r| r.vendor).sum();
        *o = ((gold / n) as u32, (vendor / n) as u32);
    }
    out
}

/// rc158: a fighter's dungeon hour (two clears) by band T1..T5: the finished potions found, in [`RUN_POTIONS`]' order,
/// and their share of the loot's vendor value, the mean over `days`.
pub(super) fn dungeon_potions_hour(db: &std::path::Path, sw: Switches, days: usize) -> [([f32; 4], f32); 5] {
    let mut out = [([0.0; 4], 0.0); 5];
    for (i, o) in out.iter_mut().enumerate() {
        let d = tier_days(db, sw, i as u8 + 1, days, 2);
        let n = d.len().max(1) as f32;
        for r in d.iter().flatten() {
            for (k, q) in r.potions.iter().enumerate() {
                o.0[k] += *q as f32 / n;
            }
            o.1 += r.potion_vendor as f32 / n;
        }
    }
    out
}

/// rc158 (`scratch/notes/rc158-potions-protocol.md`): the finished potions a dungeon clear hands a fighter, per band,
/// with the chests as they are and with `dungeon.loot_buff_potions` false (`cargo test -p server dungeon_potion_supply
/// -- --ignored --nocapture`).
#[test]
#[ignore]
fn dungeon_potion_supply() {
    use shared::props::{AnyProp, PropValue};
    let Some(db) = game_db() else {
        println!("dungeon potion supply: no PhoenixGameData.sqlite on this machine; skipped");
        return;
    };
    let days: usize = std::env::var("TIER_DAYS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    println!("\nrc158 potions a fighter finds in a dungeon clear ({days} days of 2 clears a band, the band's two dungeons)");
    println!("| loot_buff_potions | tier | chests a clear | Wiggenweld | Maxima | Edurus | Focus | their buy-back value g |");
    println!("|---|---|---:|---:|---:|---:|---:|---:|");
    for on in [true, false] {
        let p: &dyn AnyProp = &crate::dungeon_loot::LOOT_BUFF_POTIONS;
        p.put((!on).then_some(&PropValue::Bool(false))).expect("prop");
        let h = dungeon_potions_hour(&db, Switches::ON, days);
        for (band, (q, v)) in h.iter().enumerate() {
            let (a, b) = TIER_DUNGEONS[band];
            let chests = (live_spec(a).len() + live_spec(b).len()) as f32 / 2.0;
            println!("| {on} | T{} | {chests:.0} | {:.2} | {:.2} | {:.2} | {:.2} | {:.0} |", band + 1, q[0] / 2.0, q[1] / 2.0, q[2] / 2.0, q[3] / 2.0, v / 2.0);
        }
        if !on {
            assert!(h.iter().all(|(q, _)| q[1] + q[2] + q[3] == 0.0), "no buff potion in a chest: {h:?}");
        }
    }
    let p: &dyn AnyProp = &crate::dungeon_loot::LOOT_BUFF_POTIONS;
    p.put(None).expect("default");
}

/// rc76 audit: every band's dungeon, rc75 rules vs rc76: gold and vendor value a run, an hour (two
/// runs: both daily purses) and a 4-hour day (eight runs), and gear by rarity. Prints the tables
/// (`cargo test -p server dungeon_tier_sim -- --nocapture`); asserts the launch-economy bounds.
#[test]
fn dungeon_tier_sim() {
    let Some(db) = game_db() else {
        println!("dungeon tier sim: no PhoenixGameData.sqlite on this machine; skipped");
        return;
    };
    let days: usize = std::env::var("TIER_DAYS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    println!("\nrc76 dungeon audit: one account, {days} days of 8 clears (two an hour, alternating the band's two dungeons); vendor = full scaled sell value before the {} g/day buy-back cap", BUYBACK_DAILY_MAX.get());
    println!("| tier | rules | gold 1st h | vendor/run | gold 4 h day | g/h 1 h | g/h 4 h | gear/run C/R/E/L | Epic+ per 10 runs | Legendary per 100 runs | power/run |");
    println!("|---|---|---:|---:|---:|---:|---:|---|---:|---:|---:|");
    let mut rows = vec![];
    for band in 1..=5u8 {
        for (label, sw) in [("rc75", Switches::RC75), ("rc76", Switches::ON)] {
            let d = tier_days(&db, sw, band, days, 8);
            let n = d.len() as f64;
            let runs = n * 8.0;
            let first_h: f64 = d.iter().map(|day| day[..2].iter().map(|r| r.gold).sum::<i64>() as f64).sum::<f64>() / n;
            let day_gold: f64 = d.iter().map(|day| day.iter().map(|r| r.gold).sum::<i64>() as f64).sum::<f64>() / n;
            let vendor: f64 = d.iter().flatten().map(|r| r.vendor as f64).sum::<f64>() / runs;
            let mut gear = [0f64; 5];
            for r in d.iter().flatten() {
                for (g, x) in gear.iter_mut().zip(r.gear) {
                    *g += x as f64;
                }
            }
            let power: f64 = d.iter().flatten().map(|r| r.power as f64).sum::<f64>() / runs;
            // An hour: the gold plus what the capped buy-back pays for the loot (`economy.buyback_daily_max` a day at most).
            let cap = BUYBACK_DAILY_MAX.get() as f64;
            let gph1 = first_h + (vendor * 2.0).min(cap);
            let gph4 = (day_gold + (vendor * 8.0).min(cap)) / 4.0;
            let epic = (gear[3] + gear[4]) / runs * 10.0;
            let leg = gear[4] / runs * 100.0;
            println!(
                "| T{band} | {label} | {first_h:.0} | {vendor:.0} | {day_gold:.0} | {gph1:.0} | {gph4:.0} | {:.2}/{:.2}/{:.2}/{:.3} | {epic:.2} | {leg:.1} | {power:.1} |",
                gear[1] / runs,
                gear[2] / runs,
                gear[3] / runs,
                gear[4] / runs
            );
            rows.push((band, label, first_h, day_gold, gph1, epic, leg));
        }
    }
    for (band, label, first_h, day_gold, gph1, epic, leg) in rows.into_iter().filter(|r| r.1 == "rc76") {
        let gmax = crate::dungeon_loot::GOLD_DAILY_MAX.get() as f64;
        assert!(day_gold <= gmax + 0.5 && first_h <= gmax + 0.5, "T{band} {label}: the day's dungeon gold {day_gold:.0} stays under {gmax}");
        assert!(gph1 <= 140.0, "T{band}: a dungeon hour pays {gph1:.0} g, about a board hour");
        if band <= 2 {
            assert_eq!(leg, 0.0, "T{band}: no Legendary from T1/T2");
        }
        if band == 1 {
            assert_eq!(epic, 0.0, "T1 tops out at Rare");
        }
        if band == 5 {
            assert!(leg > 0.0 && leg <= 20.0, "T5: Legendary is about one in many runs ({leg:.1} per 100)");
        }
    }
}

/// The sim's systems initialise and run together in a World (B0001), without HL data.
#[test]
fn econ_sim_systems_initialise() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins);
    app.add_message::<ChestClaimed>();
    let conn = Connection::open_in_memory().unwrap();
    app.insert_resource(Switches::ON)
        .insert_resource(EconomyDaily { pinned_day: Some(1), ..default() })
        .init_resource::<DungeonUses>()
        .insert_resource(DungeonWorlds::test_new(vec![crate::dungeon_world::test_world("Castle_Dungeon_1", 1, &[("Chest_00", Vec3::ZERO, false), ("Chest_01", Vec3::ZERO, true)])], LootConfig::default()))
        .insert_resource(crate::collectibles::WorldObjects::with_db(None))
        .insert_resource(GearCatalog::load(&conn))
        .add_systems(Update, (crate::dungeon_world::chests, crate::inventory::grant_chest_loot).chain());
    let e = app
        .world_mut()
        .spawn((
            crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None },
            Position(Vec3::ZERO),
            PlayerWorld::Dungeon("Castle_Dungeon_1".into()),
            PlayerId(1),
            PlayerName("Ada".into()),
            Inventory::default(),
            GearPower::default(),
            Persisted::new(5, 9, 0.0, None, 30.0),
        ))
        .id();
    app.update();
    // Cycle 1: both chests pay gold (the account's purse of the day).
    app.world_mut().resource_mut::<DungeonUses>().0.extend([(e, "Chest_00".to_string()), (e, "Chest_01".to_string())]);
    app.update();
    let first = app.world().get::<Inventory>(e).unwrap().money;
    assert!(first > 0, "the first cycle pays its purse");
    assert!(app.world().get::<Inventory>(e).unwrap().ledger.peek().iter().all(|(k, _)| k == "dungeon_purse"));
    // Cycle 2 the same day: goods only.
    app.world_mut().resource_mut::<DungeonWorlds>().worlds.get_mut("Castle_Dungeon_1").unwrap().test_reset(5_000);
    app.world_mut().resource_mut::<DungeonUses>().0.extend([(e, "Chest_00".to_string()), (e, "Chest_01".to_string())]);
    app.update();
    assert_eq!(app.world().get::<Inventory>(e).unwrap().money, first, "a later cycle the same day pays no gold");
    assert!(!app.world().get::<Inventory>(e).unwrap().items.is_empty(), "but goods");
    // Next day, next cycle: gold again.
    app.world_mut().resource_mut::<EconomyDaily>().pinned_day = Some(2);
    app.world_mut().resource_mut::<DungeonWorlds>().worlds.get_mut("Castle_Dungeon_1").unwrap().test_reset(9_000);
    // rc76: only the cache pays a purse.
    app.world_mut().resource_mut::<DungeonUses>().0.extend([(e, "Chest_01".to_string())]);
    app.update();
    assert!(app.world().get::<Inventory>(e).unwrap().money > first, "tomorrow's first cycle pays again");
    // With the escape every cycle pays.
    app.world_mut().insert_resource(Switches::OFF);
    let before = app.world().get::<Inventory>(e).unwrap().money;
    app.world_mut().resource_mut::<DungeonWorlds>().worlds.get_mut("Castle_Dungeon_1").unwrap().test_reset(9_500);
    app.world_mut().resource_mut::<DungeonUses>().0.extend([(e, "Chest_01".to_string())]);
    app.update();
    assert!(app.world().get::<Inventory>(e).unwrap().money > before, "escape: every cycle pays");
}
