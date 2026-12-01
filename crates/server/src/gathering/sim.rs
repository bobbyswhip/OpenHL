//! Economy Stage B proof (tests): the real gathering rules ([`super::act`], [`NodeStock`], the
//! season table) on HL's real nodes, regions and tiles from the owner's data (read-only; skipped
//! when it isn't on this machine), plus World tests for the new and changed systems.
//!
//! `cargo test -p server stage_b -- --nocapture` prints the numbers.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Connection, OpenFlags};
use shared::{
    combat::{CombatState, PlayerId},
    enemy::LastAttacker,
    gathering::{GatherAction, HarvestNode},
    inventory::ItemStack,
    movement::FLOAT_HEIGHT,
    net::{PlayerName, PlayerWorld},
};

use super::*;

const T0: i64 = 1_000_000;

fn home() -> Option<PathBuf> {
    shared::paths::openhl_home()
}

/// The owner's HL data: the game DB, the cached gathering sweep, and HL's region outlines (read from
/// the install once, cached in this agent's scratch dir, never next to the owner's world).
struct Data {
    cat: CraftCatalog,
    points: Vec<hlassets::export::gathering::Point>,
    regions: Vec<hlassets::export::regions::RegionShape>,
    keys: Vec<String>,
    known: Vec<String>,
}

fn data() -> Option<Data> {
    let home = home()?;
    let cache = std::fs::read_dir(home.join("cache")).ok()?.flatten().map(|e| e.path()).find(|p| p.join("PhoenixGameData.sqlite").is_file())?;
    let conn = Connection::open_with_flags(cache.join("PhoenixGameData.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let points = std::fs::read_dir(&cache).ok()?.flatten().map(|e| e.path().join("gathering.json")).find_map(|p| hlassets::export::gathering::load_cached(&p))?;
    let cached = home.join("scratch").join("econ-stageB").join("regions.json");
    let regions = match hlassets::export::regions::load_cached(&cached) {
        Some(r) => r,
        None => {
            let install = hlassets::locate::find_install().ok()?;
            let p = hlassets::provider::Provider::for_install(&install).ok()?;
            hlassets::export::regions::load_or_scan(&p, &cached).ok()?.0
        }
    };
    Some(Data { cat: CraftCatalog::load(&conn).ok()?, points, regions, keys: dungeon_keys(&conn), known: world_regions(&conn) })
}

const ORIGIN: [f32; 3] = [354430.0, -443246.0, -83000.0];

fn placements(d: &Data, rules: NodeRules) -> (Placements, RegionIndex) {
    let regions = RegionIndex::new(d.regions.clone(), ORIGIN, &d.known);
    let places = build_placements(&d.points, ORIGIN, &d.cat, 600.0, &Zoning { regions: &regions, dungeon_keys: &d.keys, rules });
    (places, regions)
}

/// One scripted gatherer.
struct Bot {
    inv: Inventory,
    craft: Crafting,
    picks: u32,
    refused: u32,
}

impl Bot {
    fn new() -> Self {
        Bot { inv: Inventory::default(), craft: Crafting::default(), picks: 0, refused: 0 }
    }

    /// Stands at the node and presses E.
    fn harvest(&mut self, places: &Placements, n: &NodeDef, ctx: &mut NodeCtx, now: i64) -> bool {
        let world = n.world.clone().map_or(PlayerWorld::Overland, PlayerWorld::Dungeon);
        match act(&GatherAction::Harvest { node: n.id }, &places_cat(), places, &world, n.pos + Vec3::Y * FLOAT_HEIGHT, &mut self.inv, &mut self.craft, ctx, false, now) {
            Ok(_) => {
                self.picks += 1;
                true
            }
            Err(_) => {
                self.refused += 1;
                false
            }
        }
    }
}

/// `act` reads the catalog only for stations; harvests need none of it.
fn places_cat() -> CraftCatalog {
    CraftCatalog::default()
}

/// The `n` shared Wilds forage nodes (Overland) nearest the densest spot.
fn wilds_cluster(places: &Placements, n: usize) -> Vec<usize> {
    let wild: Vec<usize> = (0..places.nodes.len()).filter(|&i| places.nodes[i].zone == Zone::Wilds && places.nodes[i].kind == NodeKind::Forage && places.nodes[i].world.is_none()).collect();
    let centre = wild.iter().copied().max_by_key(|&i| wild.iter().filter(|&&j| places.nodes[j].pos.distance(places.nodes[i].pos) < 60.0).count()).expect("Wilds forage nodes");
    let mut near = wild.clone();
    near.sort_by(|a, b| places.nodes[*a].pos.distance(places.nodes[centre].pos).total_cmp(&places.nodes[*b].pos.distance(places.nodes[centre].pos)));
    near.truncate(n);
    near
}

/// 4 bots on the same nodes for `hours`, each trying every node every 30 s. (picks, units, bound).
fn race(places: &Placements, nodes: &[usize], rules: NodeRules, climate: Climate, hours: i64) -> (u32, u32, u32) {
    let mut stock = NodeStock::ready();
    let mut bots: Vec<Bot> = (0..4).map(|_| Bot::new()).collect();
    let end = hours * 3600;
    for t in (0..end).step_by(10) {
        let now = T0 + t;
        stock.regrow(now, |id| places.node(id).map(|n| n.growth(&rules, &climate)));
        if t % 30 != 0 {
            continue;
        }
        // Take turns going first.
        let k = (t / 30) as usize % bots.len();
        for b in 0..bots.len() {
            let bot = &mut bots[(b + k) % 4];
            for &i in nodes {
                let mut ctx = NodeCtx { rules, climate, stock: &mut stock, husbandry: Default::default() };
                bot.harvest(places, &places.nodes[i], &mut ctx, now);
            }
        }
    }
    let picks = bots.iter().map(|b| b.picks).sum();
    let units = bots.iter().map(|b| b.inv.items.iter().map(|s| s.qty).sum::<u32>()).sum();
    // Per node: its full stock, plus one unit per regrowth period over the run.
    let bound = nodes.iter().map(|&i| {
        let g = places.nodes[i].growth(&rules, &climate);
        g.max as u32 + g.regrow_s.map_or(0, |r| (end / r) as u32)
    });
    (picks, units, bound.sum())
}

#[test]
fn stage_b_sim() {
    let Some(d) = data() else {
        println!("stage B sim: no HL data on this machine; skipped");
        return;
    };
    let (places, regions) = placements(&d, NodeRules::ON);
    let mut by: HashMap<(Zone, bool), usize> = HashMap::new();
    for n in &places.nodes {
        *by.entry((n.zone, n.world.is_some())).or_default() += 1;
    }
    println!("stage B: {} region outlines {:?}", regions.shapes.len(), regions.shapes.iter().map(|r| r.key.as_str()).collect::<Vec<_>>());
    println!(
        "stage B: {} nodes — ring {}, wilds {}, contested {} (Overland), {} in {} dungeon worlds; {} rich (tile) nodes",
        places.nodes.len(),
        by.get(&(Zone::Ring, false)).unwrap_or(&0),
        by.get(&(Zone::Wilds, false)).unwrap_or(&0),
        by.get(&(Zone::Contested, false)).unwrap_or(&0),
        by.get(&(Zone::Contested, true)).unwrap_or(&0),
        places.by_world.len(),
        places.nodes.iter().filter(|n| n.kind != NodeKind::Plant && n.yield_base > 1).count()
    );
    let mut regions_count: HashMap<&str, usize> = HashMap::new();
    for n in places.nodes.iter().filter(|n| n.world.is_none()) {
        *regions_count.entry(n.region.as_deref().unwrap_or("(none)")).or_default() += 1;
    }
    let mut rc: Vec<_> = regions_count.into_iter().collect();
    rc.sort();
    println!("stage B: Overland nodes by HL region {rc:?}");
    assert!(regions.shapes.len() >= 10, "HL's region outlines");
    assert!(by.get(&(Zone::Ring, false)).copied().unwrap_or(0) > 100 && by.get(&(Zone::Wilds, false)).copied().unwrap_or(0) > 500 && by.get(&(Zone::Contested, false)).copied().unwrap_or(0) > 100);

    // The wild Mandrake (economy-audit §3.1): the Haunted Shop's population is now reachable.
    let mandrake: Vec<&NodeDef> = places.nodes.iter().filter(|n| n.item == "Mandrake_Byproduct").collect();
    let mut where_: HashMap<String, usize> = HashMap::new();
    for n in &mandrake {
        *where_.entry(n.world.clone().unwrap_or_else(|| format!("Overland/{}", n.region.as_deref().unwrap_or("-")))).or_default() += 1;
    }
    println!("stage B: wild Mandrake nodes {where_:?}");
    assert_eq!(where_.get("HauntedShop_Dungeon_03"), Some(&51), "the Haunted Shop's 51 wild Mandrake are in its dungeon world");
    let mut dungeons: Vec<(String, usize)> = places.by_world.iter().map(|(k, v)| (k.clone(), v.len())).collect();
    dungeons.sort();
    println!("stage B: dungeon nodes {dungeons:?}");

    // 1. Four bots on the same 20 Wilds nodes: within the stock-regrowth bound.
    let cluster = wilds_cluster(&places, 20);
    let span = cluster.iter().map(|&i| places.nodes[i].pos.distance(places.nodes[cluster[0]].pos)).fold(0.0f32, f32::max);
    let items: std::collections::BTreeSet<&str> = cluster.iter().map(|&i| places.nodes[i].item.as_str()).collect();
    println!("stage B: 20 Wilds nodes within {span:.0} m ({items:?}), regions {:?}", cluster.iter().filter_map(|&i| places.nodes[i].region.as_deref()).collect::<std::collections::BTreeSet<_>>());
    let autumn = Climate { season: 1, wet: false, full_moon: false };
    let hours = 4;
    let (picks, units, bound) = race(&places, &cluster, NodeRules::ON, autumn, hours);
    let (picks_old, units_old, _) = race(&places, &cluster, NodeRules::OFF, autumn, hours);
    println!("stage B race, 4 bots x 20 Wilds nodes, {hours} h (autumn, dry): picks {picks} ({:.0}/h), units {units}; bound {bound} picks ({:.0}/h)", picks as f32 / hours as f32, bound as f32 / hours as f32);
    println!("stage B race, the same before Stage B (per-player 600 s): picks {picks_old} ({:.0}/h), units {units_old}", picks_old as f32 / hours as f32);
    assert!(picks <= bound, "shared picks {picks} over the stock-regrowth bound {bound}");
    assert!(picks * 10 >= bound * 9, "the bots keep the nodes picked clean: {picks} of {bound}");
    assert!(picks_old > picks * 2, "per-player nodes gave every bot its own copy");
    let wet = Climate { wet: true, ..autumn };
    let (picks_wet, _, bound_wet) = race(&places, &cluster, NodeRules::ON, wet, hours);
    println!("stage B race in the rain: picks {picks_wet}, bound {bound_wet}");
    assert!(picks_wet <= bound_wet);

    // 2. A fifth bot in the allowance ring still harvests after four others picked the same nodes.
    let ring: Vec<usize> = (0..places.nodes.len()).filter(|&i| places.nodes[i].zone == Zone::Ring && places.nodes[i].world.is_none() && places.nodes[i].kind == NodeKind::Forage).take(5).collect();
    let mut stock = NodeStock::ready();
    let mut bots: Vec<Bot> = (0..5).map(|_| Bot::new()).collect();
    for b in &mut bots {
        for &i in &ring {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: autumn, stock: &mut stock, husbandry: Default::default() };
            assert!(b.harvest(&places, &places.nodes[i], &mut ctx, T0), "every student picks an allowance-ring node");
        }
    }
    assert_eq!(stock.low_count(), 0, "ring nodes never touch the shared stock");
    println!("stage B ring: 5 bots x {} ring nodes ({:?}): {} picks, 0 refused; each regrows for its picker in {:.0} s", ring.len(), ring.iter().filter_map(|&i| places.nodes[i].region.as_deref()).collect::<std::collections::BTreeSet<_>>(), bots.iter().map(|b| b.picks).sum::<u32>(), SHARED_REGROW_S.get().0.allowance_s);
    let mut ctx = NodeCtx { rules: NodeRules::ON, climate: autumn, stock: &mut stock, husbandry: Default::default() };
    assert!(!bots[0].harvest(&places, &places.nodes[ring[0]], &mut ctx, T0 + 60), "but once each until it regrows for them");

    // 3. Winter: wild plants out in the open don't grow back (`/season winter`); cave plants do.
    let winter = Climate { season: 2, ..autumn };
    let outdoor: Vec<usize> = (0..places.nodes.len()).filter(|&i| places.nodes[i].kind == NodeKind::Plant && places.nodes[i].world.is_none() && places.nodes[i].shared(&NodeRules::ON)).collect();
    let cave: Vec<usize> = (0..places.nodes.len()).filter(|&i| places.nodes[i].kind == NodeKind::Plant && places.nodes[i].world.is_some()).take(10).collect();
    assert!(outdoor.iter().all(|&i| places.nodes[i].region.as_deref() != Some("HogwartsRegion")), "the Greenhouses are in the ring");
    println!("stage B winter: {} shared outdoor wild plant pots ({:?}), {} cave pots sampled", outdoor.len(), outdoor.iter().map(|&i| (places.nodes[i].item.as_str(), places.nodes[i].region.as_deref().unwrap_or("-"))).collect::<Vec<_>>(), cave.len());
    assert!(!outdoor.is_empty(), "HL has wild plants outside the ring (the witch's hut Mandrake, the hamlet Tentacula)");
    let mut stock = NodeStock::ready();
    let mut bot = Bot::new();
    for &i in outdoor.iter().chain(&cave) {
        let mut ctx = NodeCtx { rules: NodeRules::ON, climate: winter, stock: &mut stock, husbandry: Default::default() };
        while bot.harvest(&places, &places.nodes[i], &mut ctx, T0) {}
    }
    for t in (0..8 * 3600).step_by(60) {
        stock.regrow(T0 + t, |id| places.node(id).map(|n| n.growth(&NodeRules::ON, &winter)));
    }
    let left = |stock: &NodeStock, set: &[usize]| set.iter().map(|&i| stock.stock(places.nodes[i].id, places.nodes[i].max_stock()) as u32).sum::<u32>();
    println!("stage B winter: after 8 h, outdoor stock {} of {}, cave stock {} of {}", left(&stock, &outdoor), outdoor.len(), left(&stock, &cave), cave.len());
    assert_eq!(left(&stock, &outdoor), 0, "winter: outdoor wild plants are dormant");
    assert_eq!(left(&stock, &cave), cave.len() as u32, "cave plants grow on");
    // Spring comes: they wake (regrowth × 0.75).
    let spring = Climate { season: 3, ..autumn };
    let base = outdoor.iter().map(|&i| places.nodes[i].growth(&NodeRules::ON, &spring).base_s).max().unwrap_or(0);
    for t in (8 * 3600..8 * 3600 + 3 * base).step_by(60) {
        stock.regrow(T0 + t, |id| places.node(id).map(|n| n.growth(&NodeRules::ON, &spring)));
    }
    assert_eq!(left(&stock, &outdoor), outdoor.len() as u32, "spring: they grow back");

    // 4. Regional risk-reward: what one full pick-through of 20 nodes gives, by zone.
    let mut per_zone = vec![];
    for z in [Zone::Wilds, Zone::Contested] {
        let set: Vec<usize> = (0..places.nodes.len()).filter(|&i| places.nodes[i].zone == z && places.nodes[i].world.is_none() && places.nodes[i].kind == NodeKind::Forage).take(200).collect();
        let mut stock = NodeStock::ready();
        let mut bot = Bot::new();
        for &i in &set {
            let mut ctx = NodeCtx { rules: NodeRules::ON, climate: autumn, stock: &mut stock, husbandry: Default::default() };
            while bot.harvest(&places, &places.nodes[i], &mut ctx, T0) {}
        }
        let units: u32 = bot.inv.items.iter().map(|s| s.qty).sum();
        per_zone.push((z, set.len(), units as f32 / set.len().max(1) as f32));
    }
    println!("stage B yield per node picked clean (forageables, autumn): {per_zone:?}");
    // x 2 a pick; HL's richest tiles are mostly outside the forest and swamps, so the mix lands lower.
    assert!(per_zone[1].2 >= per_zone[0].2 * 1.5, "Contested ground yields far more than the Wilds");
}

/// The season pin (`/season winter` writes `ServerSeason { season: 2, pinned: true }`) reaches the
/// node table through `tick_climate`: an outdoor wild plant goes dormant, a cave one doesn't.
#[test]
fn season_pin_reaches_the_nodes() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins).init_resource::<Climate>().insert_resource(crate::seasons::ServerSeason { season: 2, holiday: 0, pinned: true }).add_systems(Update, tick_climate);
    app.update();
    let c = *app.world().resource::<Climate>();
    assert_eq!(c.season, 2);
    let plant = |world: Option<&str>| test_node(1, "Mandrake_Byproduct", NodeKind::Plant, Zone::Wilds, world);
    assert_eq!(plant(None).growth(&NodeRules::ON, &c).regrow_s, None, "outdoor: dormant");
    assert!(plant(Some("Cav_Dungeon_12")).growth(&NodeRules::ON, &c).regrow_s.is_some(), "a cave: grows");
    assert!(plant(None).growth(&NodeRules { seasons: false, ..NodeRules::ON }, &c).regrow_s.is_some(), "OPENHL_NODE_SEASONS=0");
}

pub(crate) fn test_node(id: u64, item: &str, kind: NodeKind, zone: Zone, world: Option<&str>) -> NodeDef {
    NodeDef {
        id,
        item: item.into(),
        qty: 1,
        class: String::new(),
        pos: Vec3::ZERO,
        parts: vec![],
        respawn_s: 600,
        breakable: false,
        kind,
        world: world.map(str::to_owned),
        zone,
        region: None,
        yield_base: 1,
    }
}

/// rc168-gather: a Leech Juice node of `zone` at `pos` (the guide's tests place them).
pub(crate) fn node_at(id: u64, pos: Vec3, zone: Zone) -> NodeDef {
    NodeDef { pos, ..test_node(id, "LeechJuice", NodeKind::Forage, zone, None) }
}

pub(crate) fn test_places(nodes: Vec<NodeDef>) -> Placements {
    let mut p = Placements::default();
    for (i, n) in nodes.into_iter().enumerate() {
        p.by_id.insert(n.id, i);
        match &n.world {
            Some(w) => p.by_world.entry(w.to_ascii_lowercase()).or_default().push(i),
            None => p.grid.entry(Placements::cell(n.pos)).or_default().push(i),
        }
        p.nodes.push(n);
    }
    p
}

#[test]
fn shared_ring_and_escape_rules() {
    let places = test_places(vec![test_node(1, "LeechJuice", NodeKind::Forage, Zone::Wilds, None), test_node(2, "LeechJuice", NodeKind::Forage, Zone::Ring, None), test_node(3, "LeechJuice", NodeKind::Forage, Zone::Contested, None), test_node(4, "Mandrake_Byproduct", NodeKind::Plant, Zone::Contested, Some("HauntedShop_Dungeon_03"))]);
    let c = Climate::default();
    let mut stock = NodeStock::ready();
    let at = Vec3::Y * FLOAT_HEIGHT;
    let pick = |id: u64, world: PlayerWorld, rules: NodeRules, inv: &mut Inventory, craft: &mut Crafting, stock: &mut NodeStock| act(&GatherAction::Harvest { node: id }, &CraftCatalog::default(), &places, &world, at, inv, craft, &mut NodeCtx { rules, climate: c, stock, husbandry: Default::default() }, false, T0);
    let (mut a, mut b) = ((Inventory::default(), Crafting::default()), (Inventory::default(), Crafting::default()));
    // Wilds: two picks for everyone, then picked clean.
    assert!(pick(1, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut stock).is_ok());
    assert!(pick(1, PlayerWorld::Overland, NodeRules::ON, &mut b.0, &mut b.1, &mut stock).is_ok());
    let e = pick(1, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut stock).err().unwrap();
    assert!(e.starts_with("picked clean"), "{e}");
    // Ring: per player.
    assert!(pick(2, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut stock).is_ok());
    assert!(pick(2, PlayerWorld::Overland, NodeRules::ON, &mut b.0, &mut b.1, &mut stock).is_ok());
    assert!(pick(2, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut stock).is_err());
    assert_eq!(a.1.jobs.get("node:2").map(|j| j.ready_at - T0), Some(1800), "the ring's own respawn");
    // Contested: double yield.
    let before = a.0.qty("LeechJuice");
    pick(3, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut stock).unwrap();
    assert_eq!(a.0.qty("LeechJuice") - before, 2);
    // A dungeon node only from inside that dungeon.
    assert!(pick(4, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut stock).is_err());
    assert!(pick(4, PlayerWorld::Dungeon("HauntedShop_Dungeon_03".into()), NodeRules::ON, &mut a.0, &mut a.1, &mut stock).is_ok());
    assert_eq!(a.0.qty("Mandrake_Byproduct"), 2, "Contested (dungeons): × 2");
    // The escape: per player everywhere, HL's yield and respawn.
    let mut stock2 = NodeStock::default();
    let (mut c1, mut c2) = ((Inventory::default(), Crafting::default()), (Inventory::default(), Crafting::default()));
    for _ in 0..2 {
        let _ = pick(1, PlayerWorld::Overland, NodeRules::OFF, &mut c1.0, &mut c1.1, &mut stock2);
        let _ = pick(1, PlayerWorld::Overland, NodeRules::OFF, &mut c2.0, &mut c2.1, &mut stock2);
    }
    assert_eq!((c1.0.qty("LeechJuice"), c2.0.qty("LeechJuice")), (1, 1));
    assert_eq!(c1.1.jobs.get("node:1").map(|j| j.ready_at - T0), Some(600));
    // Not loaded yet: shared picks wait.
    let mut cold = NodeStock::default();
    assert!(pick(3, PlayerWorld::Overland, NodeRules::ON, &mut a.0, &mut a.1, &mut cold).is_err());
}

#[test]
fn dungeon_maps_find_their_world() {
    let keys: Vec<String> = ["HauntedShop_Dungeon_03", "Sanctum_Dungeon_Cavern2", "Castle_Dungeon_1", "Castle_Dungeon_19", "Cav_Dungeon_12", "PercivalTower_Dungeon"].iter().map(|s| s.to_string()).collect();
    let w = |l: &str| dungeon_of(l, &keys);
    assert_eq!(w("/Game/Environment/HauntedShop/Maps/HauntedShop_Dungeon_03/Sub_HauntedShop_Dungeon_03_Rendering").as_deref(), Some("HauntedShop_Dungeon_03"));
    assert_eq!(w("/Game/Environment/Sanctum_Dungeon/Maps/Sanctum_Dungeon_Cavern/Sub_Sanctum_Dungeon_Cavern2_Tech2").as_deref(), Some("Sanctum_Dungeon_Cavern2"));
    assert_eq!(w("/Game/Environment/Castle_Dungeon/Maps/Castle_Dungeon_19/Sub_Castle_Dungeon_19_Tech").as_deref(), Some("Castle_Dungeon_19"));
    assert_eq!(w("/Game/Environment/Castle_Dungeon/Maps/Castle_Dungeon_1/Sub_Castle_Dungeon_1_Tech").as_deref(), Some("Castle_Dungeon_1"));
    assert_eq!(w("/Game/Environment/Cavern_Dungeon/Maps/Cav_dungeon_12/Cav_Dungeon_12_Tech").as_deref(), Some("Cav_Dungeon_12"));
    assert_eq!(w("/Game/Environment/PercivalTower_Dungeon/Sub_PercivalTower_Dungeon_Tech").as_deref(), Some("PercivalTower_Dungeon"));
    assert_eq!(w("/Game/Levels/Overland/HOG/TU_BB"), None);
    assert_eq!(w("/Game/Levels/Missions/M_ZZH_01/Dungeon_Bit"), None);
}

/// Every new or changed Stage B system initialises in a World (no conflicting queries).
#[test]
fn stage_b_systems_initialise() {
    let mut world = World::new();
    let mut schedule = Schedule::default();
    schedule.add_systems((
        stream_nodes,
        handle_requests,
        spell_harvest,
        poll_node_load,
        tick_climate,
        regrow_nodes,
        sync_node_stock,
        save_nodes,
        regions::tag_players,
        crate::dungeon_world::contested_pvp,
    ));
    schedule.initialize(&mut world).expect("Stage B systems initialise");
}

/// A Contested knock-out in the Forbidden Forest: 10 % of the purse and a quarter of one raw stack
/// move, both characters are written in one transaction, and the audit rows pair up.
#[test]
fn contested_ko_moves_purse_and_materials_with_audit() {
    use crate::store::Repo;
    let dir = home().unwrap_or_else(std::env::temp_dir).join("scratch").join("econ-stageB").join("tests");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("ko-{}-{}.db", std::process::id(), crate::store::now()));
    let (acc, vic, kil) = {
        let mut r = crate::store::sqlite::SqliteRepo::open(&path).unwrap();
        let a = r.create_account("ko_victim", "h", 1).unwrap().unwrap();
        let b = r.create_account("ko_victor", "h", 1).unwrap().unwrap();
        let v = r.save_character(a.id, "Vera", &Default::default(), 1).unwrap().unwrap();
        let k = r.save_character(b.id, "Kit", &Default::default(), 1).unwrap().unwrap();
        ((a.id, b.id), v, k)
    };
    let (store, thread) = crate::store::Store::open(&path).unwrap();
    let cat = CraftCatalog { raw_materials: ["LeechJuice", "Moonstone"].iter().map(|s| s.to_string()).collect(), ..Default::default() };
    let mut app = App::new();
    app.add_plugins(MinimalPlugins).insert_resource(NodeRules::ON).insert_resource(cat).insert_resource(store.clone()).add_systems(Update, crate::dungeon_world::contested_pvp);
    let player = |id: u64, name: &str, inv: Inventory, account: i64, character: i64| {
        let mut p = Persisted::new(account, character, 0.0, None, 30.0);
        p.test_restored(&inv);
        (
            crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None },
            PlayerId(id),
            PlayerName(name.into()),
            PlayerWorld::Overland,
            inv,
            p,
        )
    };
    let bag = |money: u32, items: &[(&str, u32)]| Inventory { money, items: items.iter().map(|(i, q)| ItemStack { id: (*i).into(), qty: *q }).collect(), ..default() };
    let v = app.world_mut().spawn(player(1, "Vera", bag(200, &[("LeechJuice", 12), ("Maxima", 3)]), acc.0, vic)).id();
    let k = app.world_mut().spawn(player(2, "Kit", bag(0, &[]), acc.1, kil)).id();
    // Knocked out by Kit in the Wilds: nothing is taken.
    app.world_mut().entity_mut(v).insert((CombatState { ko_until: 50, ..default() }, LastAttacker(2)));
    app.update();
    assert_eq!(app.world().get::<Inventory>(v).unwrap().money, 200, "the Wilds: nothing is ever taken");
    // In the Forbidden Forest (Contested).
    app.world_mut().entity_mut(v).insert((ContestedGround("ForbiddenForestRegion".into()), CombatState { ko_until: 100, ..default() }));
    app.update();
    let (vi, ki) = (app.world().get::<Inventory>(v).unwrap(), app.world().get::<Inventory>(k).unwrap());
    assert_eq!((vi.money, ki.money), (180, 20), "10 % of the purse");
    assert_eq!((vi.qty("LeechJuice"), ki.qty("LeechJuice")), (9, 3), "a quarter of the raw stack");
    assert_eq!((vi.qty("Maxima"), ki.qty("Maxima")), (3, 0), "never potions");
    // The store: one transaction, paired `pvp` rows.
    store.call_blocking(|_| ()).unwrap();
    drop(app);
    drop(store);
    drop(thread);
    let conn = Connection::open(&path).unwrap();
    let rows: Vec<(i64, String, Option<String>, i64, i64, String)> = conn
        .prepare("SELECT character_id, kind, item_id, qty_delta, gold_delta, detail FROM audit_log ORDER BY character_id, item_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    println!("stage B KO audit rows: {rows:?}");
    let want = vec![
        (vic, "pvp".to_string(), None, 0, -20, format!("ko:{kil}")),
        (vic, "pvp".to_string(), Some("LeechJuice".to_string()), -3, 0, format!("ko:{kil}")),
        (kil, "pvp".to_string(), None, 0, 20, format!("ko:{vic}")),
        (kil, "pvp".to_string(), Some("LeechJuice".to_string()), 3, 0, format!("ko:{vic}")),
    ];
    let mut rows = rows;
    rows.sort();
    let mut want = want;
    want.sort();
    assert_eq!(rows, want);
    let gold: Vec<(i64, i64)> = conn.prepare("SELECT character_id, gold FROM character_state ORDER BY character_id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
    assert!(gold.contains(&(vic, 180)) && gold.contains(&(kil, 20)), "both purses written: {gold:?}");
    drop(conn);
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!("{}{ext}", path.display())));
    }
}

/// `sync_node_stock`: a pick and a regrowth reach the replicated node.
#[test]
fn replicated_stock_follows_picks() {
    let mut app = App::new();
    let mut places = test_places(vec![test_node(9, "LeechJuice", NodeKind::Forage, Zone::Wilds, None)]);
    let e = app.world_mut().spawn(HarvestNode { id: 9, item: "LeechJuice".into(), qty: 1, class: String::new(), pos: Vec3::ZERO, parts: vec![], stock: 2 }).id();
    places.spawned.insert(0, e);
    let mut stock = NodeStock::ready();
    let g = places.nodes[0].growth(&NodeRules::ON, &Climate::default());
    stock.take(9, g, T0).unwrap();
    stock.take(9, g, T0).unwrap();
    app.insert_resource(places).insert_resource(stock).add_systems(Update, sync_node_stock);
    app.update();
    assert_eq!(app.world().get::<HarvestNode>(e).unwrap().stock, 0);
    assert!(app.world().get::<HarvestNode>(e).unwrap().depleted());
    app.world_mut().resource_mut::<NodeStock>().regrow(T0 + 900, |_| Some(g));
    app.update();
    assert_eq!(app.world().get::<HarvestNode>(e).unwrap().stock, 1);
}

/// rc168-gather: the guide's harvest marker goes to the nearest node a pick would succeed on for this player: past a
/// shared node picked clean and a per-player node still regrowing, never beyond a short walk; a brew step to the
/// nearest potion station.
#[test]
fn the_guide_points_at_the_nearest_ready_node() {
    let at = |id: u64, x: f32, zone: Zone| node_at(id, Vec3::new(x, 0.0, 0.0), zone);
    let mut places = test_places(vec![at(1, 10.0, Zone::Wilds), at(2, 20.0, Zone::Ring), at(3, 30.0, Zone::Ring), at(4, 500.0, Zone::Ring)]);
    places.stations.push(StationDef { id: 9, kind: StationKind::Brewing, pos: Vec3::new(50.0, 0.0, 0.0), yaw: 0.0, key: "s".into() });
    places.stations.push(StationDef { id: 8, kind: StationKind::Potting, pos: Vec3::new(5.0, 0.0, 0.0), yaw: 0.0, key: "p".into() });
    let mut stock = NodeStock::ready();
    let mut craft = Crafting::default();
    let guide = |stock: &NodeStock, craft: &Crafting| NodeGuide { places: &places, stock, rules: NodeRules::ON, now: T0 }.nearest_ready(&PlayerWorld::Overland, Vec3::ZERO, Some(craft));
    assert_eq!(guide(&stock, &craft), Some(Vec3::new(10.0, 0.0, 0.0)), "the nearest");
    let g = places.nodes[0].growth(&NodeRules::ON, &Climate::default());
    while stock.take(1, g, T0).is_ok() {}
    craft.jobs.insert("node:2".into(), JobRow { slot: "node:2".into(), kind: "node".into(), ready_at: T0 + 60, ..Default::default() });
    assert_eq!(guide(&stock, &craft), Some(Vec3::new(30.0, 0.0, 0.0)), "past the picked-clean and the regrowing node");
    craft.jobs.get_mut("node:2").unwrap().ready_at = T0;
    assert_eq!(guide(&stock, &craft), Some(Vec3::new(20.0, 0.0, 0.0)), "grown back");
    let far = test_places(vec![at(4, 500.0, Zone::Ring)]);
    assert_eq!(NodeGuide { places: &far, stock: &stock, rules: NodeRules::ON, now: T0 }.nearest_ready(&PlayerWorld::Overland, Vec3::ZERO, None), None, "beyond a short walk");
    let g = NodeGuide { places: &places, stock: &stock, rules: NodeRules::ON, now: T0 };
    assert_eq!(g.nearest_station(StationKind::Brewing, Vec3::ZERO), Some(Vec3::new(50.0, 0.0, 0.0)));
}
