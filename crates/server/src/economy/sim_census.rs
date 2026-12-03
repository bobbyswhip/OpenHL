//! rc147 (`scratch\notes\rc147-econ-protocol.md`): the item census. Every item a player can come by on a
//! default server, with where it comes from and what it is for, read from the live registries (HL's tables
//! through `ItemCatalog`, `VendorCatalogRes`, `CraftCatalog`, `LoomCatalog`, the dungeon loot table, the
//! quest catalog, the house projects, the commission boards, the smuggler and the cupboards) so the table
//! stays true as they change.
//!
//! `cargo test -p server item_census -- --ignored --nocapture` prints the table and the dead ends;
//! [`no_new_dead_ends`] (in the suite) fails when an item gains a source with nothing to do with it, when a recipe,
//! order, house project, castle request, feed trough or quest step asks for something with no source at launch, when
//! a house project (one term in four) is an item's only use, or when a hamlet order names its shopkeeper's own stock.
//!
//! Uses marked `(Room)` need the Room of Requirement (`ror.enabled` false at launch); the Loom's are marked
//! `(Gladrags)` while it works there (`loom.outside_room`). The NPC buy-back,
//! the Exchange and the night smuggler are outlets, not uses: an item whose only outlet is a shop's
//! counter turns straight into gold.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OpenFlags};

use super::{
    sim_audit::{World, launch_sources, uses as resource_uses, world_of},
    sim_e::game_db,
};
use crate::inventory::GearCatalog;

/// Seeds per HL loot category when listing what it can roll.
const ROLLS: usize = 400;

/// Overland chest categories: HL's castle (`HOGW_`), Hogsmeade (`HOGM_`, `HOGS_`), Overland (`OVER_`) and
/// treasure-chest (`LOOT_`) pools. The server rolls each chest's own category (`collectibles`, from the
/// world export); this is the family those come from.
const OVERLAND_PREFIXES: [&str; 5] = ["HOGW_", "HOGM_", "HOGS_", "OVER_", "LOOT_"];

#[derive(Default, Debug)]
pub(super) struct Row {
    pub(super) sources: BTreeSet<String>,
    pub(super) uses: BTreeSet<String>,
    /// A shop pays galleons for it (living line or HL `Sellable`).
    pub(super) sells: bool,
    /// It may change hands (trade, Owl Post, the Exchange).
    pub(super) trades: bool,
}

impl Row {
    /// Uses open on a launch server (not Room-gated).
    pub(super) fn open_uses(&self) -> Vec<&String> {
        self.uses.iter().filter(|u| !u.ends_with("(Room)")).collect()
    }
}

pub(super) struct Census {
    pub(super) rows: BTreeMap<String, Row>,
    /// Item id -> the census group it is folded into (gear by rarity, decor recipes, ...).
    pub(super) group: BTreeMap<String, String>,
    /// Quest steps any one of several items fills (`Matcher::Consume`): one with a source is enough.
    pub(super) any_of: Vec<Vec<String>>,
}

/// Every item `cat` can roll (HL `roll_loot` over [`ROLLS`] seeds), without HL's loot coin.
fn rolls_of(conn: &Connection, cat: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for i in 0..ROLLS {
        for s in crate::inventory::roll_loot(conn, Some(cat), &format!("census:{cat}:{i}")) {
            let id = s.rsplit_once(" x").map_or(s.as_str(), |(id, _)| id).to_owned();
            if id != crate::inventory::LOOT_MONEY_ITEM {
                out.insert(id);
            }
        }
    }
    out
}

fn ids(conn: &Connection, sql: &str) -> Vec<String> {
    conn.prepare(sql).and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0))?.collect()).unwrap_or_default()
}

/// The census group an item is shown under: one row per gear rarity and per large HL family.
fn group_of(w: &World, gear: &GearCatalog, id: &str) -> Option<String> {
    let ty = w.items.item_type(id)?;
    Some(match ty.as_str() {
        "GearStated" => format!("gear ({:?})", gear.rarity_of(id)),
        "GearAesthetic" => "look pieces (GearAesthetic)".into(),
        "Recipe_Transfig" => "decor recipes (Recipe_Transfig)".into(),
        "Recipe_GearTrait" => "trait recipes (Recipe_GearTrait)".into(),
        "Recipe_Wand" => "wand handles (Recipe_Wand)".into(),
        "Broom" => "brooms".into(),
        _ => return None,
    })
}

impl Census {
    fn row(&mut self, id: &str) -> &mut Row {
        self.rows.entry(id.to_owned()).or_default()
    }
    fn src(&mut self, id: &str, s: impl Into<String>) {
        let s = s.into();
        self.row(id).sources.insert(s);
    }
    fn used(&mut self, id: &str, u: impl Into<String>) {
        let u = u.into();
        self.row(id).uses.insert(u);
    }

    /// The census on HL data `db` at today's properties.
    pub(super) fn build(db: &std::path::Path) -> Census {
        let w = world_of(db);
        let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let gear = GearCatalog::load(&conn);
        let mut c = Census { rows: BTreeMap::new(), group: BTreeMap::new(), any_of: vec![] };

        // ---- Sources ----
        for v in w.vendors.vendor_ids() {
            for l in w.vendors.lines(&v) {
                c.src(&l.item_id, "shop");
            }
        }
        // Raw materials: shops, plots, HL's harvest nodes, enemy drops, kept beasts (rc126's `launch_sources`).
        let raw = ids(&conn, "SELECT ItemID FROM ItemDefinition WHERE ItemType IN ('Forageable','PlantByProduct','PlantUsable','EnemyDrop','BeastByProduct','Resource','SanctuaryItem')");
        for id in &raw {
            for s in launch_sources(&w, &conn, id) {
                if !s.ends_with(" g") {
                    c.src(id, s);
                }
            }
        }
        for (seed, plant) in &w.cat.seeds {
            if crate::plots::SEED_HARVESTS.get().0.of(plant) > 1 && w.cat.plants.get(plant).is_some_and(|p| c.rows.get(&p.product).is_some_and(|r| r.sources.contains("wild nodes"))) {
                c.src(seed, "wild pick");
            }
        }
        for (id, p) in &w.cat.potions {
            if !p.ingredients.is_empty() {
                c.src(id, "brewed");
            }
        }
        // Vivarium beasts in the Room (the by-products of species `beasts::spec` doesn't keep outside it).
        for cr in w.cat.creatures.values() {
            if let Some(b) = &cr.byproduct
                && !c.rows.get(b).is_some_and(|r| r.sources.iter().any(|s| s.starts_with("kept ")))
            {
                c.src(b, "Vivarium (Room)");
            }
        }
        // Dungeon chests: the launch table's plain items, its cache pool's categories, and the gear pools.
        let loot = crate::dungeon_loot::LootConfig::load_or_default();
        for (b, band) in loot.bands.iter().enumerate() {
            for e in &band.pool {
                if let Some(i) = &e.item {
                    c.src(i, format!("dungeon T{}", b + 1));
                }
                if let Some(k) = &e.cat {
                    for i in rolls_of(&conn, k) {
                        c.src(&i, format!("dungeon T{} ({k})", b + 1));
                    }
                }
            }
        }
        // rc147: the trait recipes only while the Loom can weave them (`dungeon_loot::trait_recipes_roll`).
        for e in loot.cache_bonus.iter().filter(|e| e.cat.as_deref() != Some(crate::dungeon_loot::TRAIT_RECIPES) || crate::dungeon_loot::trait_recipes_roll()) {
            if let Some(i) = &e.item {
                c.src(i, "dungeon cache");
            }
            if let Some(k) = &e.cat {
                for i in rolls_of(&conn, k) {
                    c.src(&i, format!("dungeon cache ({k})"));
                }
            }
        }
        let pools = crate::dungeon_loot::GearPools::load(&conn);
        for (r, slots) in pools.by.iter().enumerate() {
            for id in slots.iter().flatten() {
                c.src(id, format!("dungeon gear ({:?})", crate::dungeon_loot::GEAR_RARITIES[r]));
            }
        }
        // Overland chests (once per character) and the house chest (Flying Keys) / holiday orders' capes.
        for k in ids(&conn, "SELECT CategoryID FROM LootCategories") {
            if OVERLAND_PREFIXES.iter().any(|p| k.starts_with(p)) {
                for i in rolls_of(&conn, &k) {
                    c.src(&i, "Overland chests");
                }
            }
        }
        for h in [shared::appearance::House::Gryffindor, shared::appearance::House::Hufflepuff, shared::appearance::House::Ravenclaw, shared::appearance::House::Slytherin] {
            for i in rolls_of(&conn, shared::flykeys::reward_category(h)) {
                c.src(&i, "house chest / holiday order");
            }
        }
        c.src(shared::flykeys::TOKEN_ITEM, "Flying Keys");
        // Quests, challenges (HL tiers), the professors' cupboards.
        let (cat, _) = crate::quests::content::build(Some(db), &Default::default());
        for q in &cat.quests {
            for r in &q.rewards {
                if let crate::quests::model::Reward::Item(id, _) = r {
                    c.src(id, format!("quest {:?}", q.kind));
                }
            }
        }
        for ch in &cat.challenges {
            if ch.unavailable.is_some() {
                continue;
            }
            for (_, _, rs) in &ch.tiers {
                for r in rs {
                    if let crate::quests::model::Reward::Item(id, _) = r {
                        c.src(id, "challenge");
                    }
                }
            }
        }
        for e in crate::quests::cupboard::CUPBOARD.get().split(',') {
            if let Some(i) = e.split(':').nth(1) {
                c.src(i, "cupboard");
            }
        }
        for i in crate::contraband::SMUGGLER.get().0.sells {
            c.src(&i, "smuggler");
        }
        for id in crate::inventory::STARTER_KIT.get().split(',').map(str::trim).filter(|s| !s.is_empty()) {
            c.src(id, "starter kit");
        }

        // ---- Uses ----
        let ids_now: Vec<String> = c.rows.keys().cloned().collect();
        let loom = super::loom::LoomCatalog::load(&conn);
        // Loom-sink pass: the Loom works at Gladrags while the Room is closed (`loom.outside_room`).
        let loom_at = if super::loom::outside_room() && super::loom::enabled() { "(Gladrags)" } else { "(Room)" };
        let loom_items: BTreeSet<String> = ids(&conn, "SELECT ItemID FROM GearStatUpgrade").into_iter().collect();
        let mut hand_ins: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for q in &cat.quests {
            for o in &q.objectives {
                match &o.matcher {
                    crate::quests::model::Matcher::Consume { items } => {
                        items.iter().for_each(|i| hand_ins.entry(i.clone()).or_default().push(format!("quest {} (use)", q.id)));
                        if items.len() > 1 {
                            c.any_of.push(items.clone());
                        }
                    }
                    crate::quests::model::Matcher::Deliver { item, .. } => hand_ins.entry(item.clone()).or_default().push(format!("quest {} (deliver)", q.id)),
                    crate::quests::model::Matcher::HandIn { items, .. } => items.iter().for_each(|i| hand_ins.entry(i.clone()).or_default().push(format!("quest {} (request)", q.id))),
                    _ => {}
                }
            }
        }
        let gens: Vec<(String, u32)> = crate::plots::GENERATORS.get().0.0.values().flat_map(|g| g.input.clone()).collect();
        let bound = crate::trade::Untradeable::load(db);
        let sw = super::Switches::ON;
        let mut all: BTreeSet<String> = ids_now.into_iter().collect();
        all.extend(hand_ins.keys().cloned());
        all.extend(loom_items.iter().cloned());
        // Orders, house projects, castle requests and feed: a demand with no source shows up as a row with no sources.
        all.extend(super::sim_audit::demanded());
        for (i, _) in w.cat.potions.values().flat_map(|p| p.ingredients.iter()) {
            all.insert(i.clone());
        }
        for i in all {
            for u in resource_uses(&w, &i) {
                // `uses` calls every consumable "thrown in a fight"; potions are drunk.
                c.used(&i, if u == "thrown in a fight" { "used (drink / throw)".into() } else { u });
            }
            if let Some(v) = hand_ins.get(&i) {
                for u in v {
                    c.used(&i, u.clone());
                }
            }
            if w.items.is_gear(&i) {
                c.used(&i, "worn");
                // Gear pass: a spare Rare-or-finer piece is unpicked into thread at the Loom.
                if loom.works(gear.rarity_of(&i)) {
                    c.used(&i, format!("Loom unpick {loom_at}"));
                }
            }
            let ty = w.items.item_type(&i).unwrap_or_default();
            if ty == "GearAesthetic" {
                c.used(&i, "worn (look)");
            }
            if shared::brooms::broom_id(&i).is_some() || shared::brooms::upgrade_tier(&i).is_some() {
                c.used(&i, "flown");
            }
            if shared::wands::handle_of_recipe(&i).is_some() {
                c.used(&i, "wand handle");
            }
            if w.cat.potions.values().any(|p| p.recipe_item.as_deref() == Some(i.as_str())) {
                c.used(&i, "learn a potion");
            }
            if loom.traits.contains_key(&i) {
                c.used(&i, format!("Loom trait {loom_at}"));
            }
            if loom.traits.values().any(|t| t.components.iter().any(|(x, _)| *x == i)) {
                c.used(&i, format!("Loom trait input {loom_at}"));
            }
            if loom_items.contains(&i) {
                c.used(&i, format!("Loom upgrade {loom_at}"));
            }
            if ty == "Recipe_Transfig" {
                c.used(&i, "decor (Room)");
            }
            if gens.iter().any(|(g, _)| *g == i) {
                c.used(&i, "generator (Room)");
            }
            match i.as_str() {
                shared::inventory::FLOO_POWDER_ID => c.used(&i, "Floo travel"),
                crate::plots::FERTILISER => c.used(&i, "fertilise a pot"),
                shared::flykeys::TOKEN_ITEM => c.used(&i, "house chest"),
                "Moonstone" => c.used(&i, "plot rent, pens, conjuring (Room)"),
                _ => {}
            }
            if crate::contraband::ITEMS.get().contains(&i) {
                c.used(&i, "smuggler buys (outlet)");
            }
            let row = c.row(&i);
            row.sells = if w.items.is_living(&i) { !w.vendors.stockists(&i).is_empty() } else { w.items.sell_price(&i).is_some_and(|p| p > 0) };
            row.trades = bound.allows(&i, sw);
        }
        for id in c.rows.keys() {
            if let Some(g) = group_of(&w, &gear, id) {
                c.group.insert(id.clone(), g);
            }
        }
        c
    }

    /// Rows folded by group: (name, members, union of sources, union of uses, any sells, any trades).
    pub(super) fn folded(&self) -> BTreeMap<String, (usize, BTreeSet<String>, BTreeSet<String>, bool, bool)> {
        let mut out: BTreeMap<String, (usize, BTreeSet<String>, BTreeSet<String>, bool, bool)> = BTreeMap::new();
        for (id, r) in &self.rows {
            let key = self.group.get(id).cloned().unwrap_or_else(|| id.clone());
            let e = out.entry(key).or_default();
            e.0 += 1;
            e.1.extend(r.sources.iter().map(|s| fold_source(s)));
            e.2.extend(r.uses.iter().cloned());
            e.3 |= r.sells;
            e.4 |= r.trades;
        }
        out
    }

    /// Obtainable (a source open at launch), with no open use: only the counter, the Exchange or nothing.
    pub(super) fn dead_ends(&self) -> Vec<(&String, &Row)> {
        self.rows.iter().filter(|(_, r)| r.sources.iter().any(|s| !s.ends_with("(Room)")) && r.open_uses().is_empty()).collect()
    }

    /// Obtainable at launch, and its only open uses are house projects: one project runs a term in turn
    /// (`school.projects`, four of them), so for three terms in four nothing takes it but a gold outlet.
    pub(super) fn project_only(&self) -> Vec<(&String, &Row)> {
        self.rows.iter().filter(|(id, r)| self.sourced(id) && !r.open_uses().is_empty() && r.open_uses().iter().all(|u| u.starts_with("project "))).collect()
    }

    /// Has a source open at launch (not only the Room's).
    fn sourced(&self, id: &str) -> bool {
        self.rows.get(id).is_some_and(|r| r.sources.iter().any(|s| !s.ends_with("(Room)")))
    }

    /// Asked for at launch (an open use: a recipe, an order, a project, a request, a quest step...) with no source
    /// open at launch, less quest steps another item of [`Census::any_of`] with a source fills.
    pub(super) fn unsourced(&self) -> Vec<(&String, &Row)> {
        self.rows
            .iter()
            .filter(|(id, r)| !r.open_uses().is_empty() && !self.sourced(id))
            .filter(|(id, _)| !self.any_of.iter().any(|g| g.contains(id) && g.iter().any(|o| self.sourced(o))))
            .collect()
    }
}

/// Folds a source's detail (`dungeon T3 (RECIPE_GearTrait)` -> `dungeon T3`) for a group row.
fn fold_source(s: &str) -> String {
    s.split(" (").next().unwrap_or(s).to_owned()
}

fn join(s: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let v: Vec<String> = s.into_iter().map(|x| x.as_ref().to_owned()).collect();
    if v.is_empty() { "-".into() } else { v.join(", ") }
}

/// rc147: the census table and its dead ends (see the module doc).
#[test]
#[ignore = "rc147 census table: cargo test -p server item_census -- --ignored --nocapture"]
fn item_census() {
    let Some(db) = game_db() else {
        println!("item_census: no HL data on this machine; skipped");
        return;
    };
    let c = Census::build(&db);
    println!("| item | n | sources | uses | shop pays | trades |\n|---|---:|---|---|---|---|");
    for (k, (n, s, u, sells, trades)) in c.folded() {
        println!("| {k} | {n} | {} | {} | {} | {} |", join(&s), join(&u), if sells { "yes" } else { "no" }, if trades { "yes" } else { "no" });
    }
    let dead = c.dead_ends();
    println!("\nobtainable, no open use ({}):", dead.len());
    for (id, r) in &dead {
        println!("  {id} [{}]: sources {}; uses {}; shop pays {}", c.group.get(*id).map_or("", |g| g.as_str()), join(&r.sources), join(&r.uses), r.sells);
    }
    let sell_only: Vec<&&String> = dead.iter().filter(|(_, r)| r.sells).map(|(id, _)| id).collect();
    println!("\nonly outlet a shop's counter ({}): {}", sell_only.len(), join(sell_only.iter().map(|s| s.as_str())));
    let no_source: Vec<&String> = c.unsourced().into_iter().map(|(id, _)| id).collect();
    println!("\nasked for, no source ({}): {}", no_source.len(), join(no_source.iter().map(|s| s.as_str())));
    let room_only: Vec<&String> = c.rows.iter().filter(|(_, r)| !r.sources.is_empty() && r.sources.iter().all(|s| s.ends_with("(Room)"))).map(|(id, _)| id).collect();
    println!("\nonly from the Room ({}): {}", room_only.len(), join(room_only.iter().map(|s| s.as_str())));
    print_gold();
}

/// The gold faucets and their bounds at today's properties.
fn print_gold() {
    use crate::{dungeon_loot as dl, economy as e, quests::tuning as q};
    println!("\n| gold source | bound (today) |\n|---|---|");
    let rows = [
        ("starting purse", format!("once per account ({} g)", crate::inventory::STARTING_MONEY.get())),
        ("one-time quests", format!("once per account (x{})", q::ONE_TIME_GOLD_SCALE.get())),
        ("daily / weekly / house tasks", format!("per day / week (x{})", q::REPEAT_GOLD_SCALE.get())),
        ("happening goals", format!("{} g a goal, daily max {} (0 = none)", q::HAPPENING_GOAL_GOLD.get(), q::HAPPENING_GOAL_DAILY_MAX.get())),
        ("HL challenge tiers", format!("once per account ({} g x tier+1)", q::CHALLENGE_GOLD_PER_TIER.get())),
        ("Overland chest coin", "once per account per chest".into()),
        ("dungeon purses", format!("{} g a day per account", dl::GOLD_DAILY_MAX.get())),
        ("NPC buy-back", format!("{} g full price, {} g a day max", e::BUYBACK_DAILY.get(), e::BUYBACK_DAILY_MAX.get())),
        ("commissions", "server budget per active hour; account daily share".into()),
        ("Market Day crowd", "share of the board budget".into()),
        ("poacher fence / night smuggler", "server daily budgets, account share".into()),
    ];
    for (k, v) in rows {
        println!("| {k} | {v} |");
    }
}

/// rc147: no item a launch server hands out is a dead end, except the ones listed here with the reason.
#[test]
fn no_new_dead_ends() {
    let Some(db) = game_db() else {
        println!("no_new_dead_ends: no HL data on this machine; skipped");
        return;
    };
    let c = Census::build(&db);
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let ty = |id: &str| conn.query_row("SELECT ItemType FROM ItemDefinition WHERE ItemID = ?1", [id], |r| r.get::<_, String>(0)).ok();
    let dead: Vec<String> = c.dead_ends().into_iter().map(|(id, _)| c.group.get(id).cloned().unwrap_or_else(|| id.clone())).collect::<BTreeSet<_>>().into_iter().collect();
    println!("dead ends: {dead:?}");
    assert!(c.rows.len() > 100, "{} items", c.rows.len());
    // Known and kept (rc147 notes): HL's two Polyjuice stages are story potions; HL's mission and puzzle props. The
    // trait and decor recipes (no source while the Loom and the Room's decor are shut) and ids HL doesn't define (left
    // out of every roll) are gone.
    let known = |d: &str| d.starts_with("PolyJuice_") || ty(d).is_some_and(|t| t.starts_with("Mission") || t.starts_with("Systemic"));
    let new: Vec<&String> = dead.iter().filter(|d| !known(d)).collect();
    assert!(new.is_empty(), "obtainable with nothing to do with it: {new:?}");
    // The other way round: everything a recipe, order, house project, castle request, feed trough or quest step asks for
    // can be come by at launch (a Room-only source doesn't count).
    let unsourced: Vec<String> = c.unsourced().into_iter().map(|(id, r)| format!("{id} (asked by {})", join(r.open_uses()))).collect();
    println!("asked for, no source: {unsourced:?}");
    assert!(unsourced.is_empty(), "asked for with no way to come by it: {unsourced:?}");
    // A hamlet order for what the shopkeeper's own shop sells is never posted (`commissions::hamlet_wants`), so it is
    // no use: every entry must be one its shopkeeper can post.
    let w = super::sim_audit::world_of(&db);
    let own: Vec<String> = crate::quests::commissions::parse_board(&crate::quests::commissions::HAMLET_ORDERS.get())
        .into_iter()
        .filter(|(v, i, _)| w.vendors.price(v, i).is_some())
        .map(|(v, i, _)| format!("{v}:{i}"))
        .collect();
    assert!(own.is_empty(), "hamlet orders for the shopkeeper's own stock (never posted): {own:?}");
    // A house project is one term in four: an item it alone takes is a dead end the rest of the year. Phoenix feathers
    // are kept: no beast grows them at launch (the Vivarium's Phoenix is the Room's), so the few in Overland chests and
    // the ones bought from a shop are all there are.
    let seasonal: Vec<String> = c.project_only().into_iter().filter(|(id, _)| *id != "Phoenix_Byproduct").map(|(id, r)| format!("{id} ({})", join(r.open_uses()))).collect();
    println!("only a house project takes it: {seasonal:?}");
    assert!(seasonal.is_empty(), "only a house project (one term in four) takes: {seasonal:?}");
}

/// rc147: HL's `ITEM_<name>` loot containers grant the item they hold (Overland chests in Pippin's, the Herbology
/// and personal-item pools), never a bare `<name>` stack no recipe, shop or quest knows.
#[test]
fn loot_names_hl_items() {
    let Some(db) = game_db() else {
        println!("loot_names_hl_items: no HL data on this machine; skipped");
        return;
    };
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    use crate::inventory::hl_item_id;
    for (raw, want) in [
        ("Invisibility", "InvisibilityPotion"),
        ("EdurusPotion", "Edurus"),
        ("Mandrake", "Mandrake_Byproduct"),
        ("Mandrake_ByProduct", "Mandrake_Byproduct"),
        ("Venomoustentacula_Byproduct", "VenomousTentacula_Byproduct"),
        ("Venomoustentacula_Seed", "VenomousTentacula_Seed"),
        ("Knotgrass_Byproduct", "Knotgrass_Byproduct"),
        ("Knuts", "Knuts"),
        ("SingleKnut", "SingleKnut"),
    ] {
        assert_eq!(hl_item_id(&conn, raw), want, "{raw}");
    }
    // rc148: also the Flying Keys token roll and the four house-chest rewards (no bot can catch a key or fill a chest).
    let houses = [shared::appearance::House::Gryffindor, shared::appearance::House::Hufflepuff, shared::appearance::House::Ravenclaw, shared::appearance::House::Slytherin].map(shared::flykeys::reward_category);
    assert!(rolls_of(&conn, shared::flykeys::TOKEN_LOOT_CATEGORY).contains("HouseToken"), "a key catch gives a House Token");
    for cat in ["Clothing_M", "HOGS_PippinsPotions", "HOGS_DogweedDeathcap", "HOGW_MiscPersonalItems", "HOGW_Classroom_Herbology", shared::flykeys::TOKEN_LOOT_CATEGORY].into_iter().chain(houses) {
        for i in rolls_of(&conn, cat) {
            assert!(i == "SingleKnut" || conn.query_row("SELECT 1 FROM ItemDefinition WHERE ItemID = ?1 COLLATE BINARY", [&i], |_| Ok(())).is_ok(), "{cat} rolls {i}");
        }
    }
}

/// rc148 (`scratch\notes\rc148-live-protocol.md`): what each loot category the world export's Overland chests name
/// (`DbLootDropInfo.ObjectGroup`) pays a roll, against `Clothing_M` (the default every chest rolled while the server
/// read no category): galleons (HL coin at the price scale), stacks, and the item ids seen. Print with
/// `cargo test -p server overland_chest_categories -- --ignored --nocapture`.
#[test]
#[ignore]
fn overland_chest_categories() {
    let Some(db) = game_db() else {
        println!("overland_chest_categories: no HL data on this machine; skipped");
        return;
    };
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let sw = crate::economy::Switches::env();
    let reason = crate::economy::Reason::of_claim("SUB_Pippens_POP:BP_M_Container16_2");
    for cat in [
        "Clothing_M",
        "DUNG_General_Small",
        "DUNG_General_Medium",
        "DUNG_General_Large",
        "HOGS_DisillusionmentChest",
        "RECIPE_Conjuration",
        "RECIPE_WandSkin",
        "OVER_DiveForLoot",
        "HOGW_PuzzleRoom_Arithmancy",
        "Mission_COM_03_SecretRoom",
        "Mission_DM01_01_DeskDrawer",
        "WE_DeadNPC_BodyLoot",
        "E_WoodlouseSpider",
        "RECIPE_GearTrait",
        "E_Spider",
        "Mission_TreasureMap_5",
    ] {
        let (mut gold, mut stacks) = (0u64, 0usize);
        let mut ids: BTreeMap<String, u32> = BTreeMap::new();
        for i in 0..ROLLS {
            let mut knuts = 0u32;
            for s in crate::inventory::roll_loot(&conn, Some(cat), &format!("census:{cat}:{i}")) {
                let (id, n) = s.rsplit_once(" x").map_or((s.as_str(), 1), |(id, n)| (id, n.parse().unwrap_or(1)));
                if id == crate::inventory::LOOT_MONEY_ITEM {
                    knuts += n;
                } else {
                    stacks += 1;
                    *ids.entry(id.to_owned()).or_default() += 1;
                }
            }
            gold += crate::economy::loot_coin(knuts, &reason, sw) as u64;
        }
        let top: Vec<String> = { let mut v: Vec<_> = ids.iter().collect(); v.sort_by(|a, b| b.1.cmp(a.1)); v.into_iter().take(6).map(|(k, n)| format!("{k} {n}")).collect() };
        println!("{cat:<28} {:>5.2} g/roll {:>4.2} stacks/roll {:>3} ids | {}", gold as f64 / ROLLS as f64, stacks as f64 / ROLLS as f64, ids.len(), top.join(", "));
        // Gear stacks by rarity (HL's `<Slot>_<NNN>_<Rarity>` ids), per 400 rolls.
        let tier = |r: &str| ids.iter().filter(|(k, _)| k.ends_with(r)).map(|(_, n)| *n).sum::<u32>();
        println!("{:<28} gear per {ROLLS}: Common {} Rare {} Epic {} Legendary {}", "", tier("_Common"), tier("_Rare"), tier("_Epic"), tier("_Legendary"));
    }
}

/// rc150: the Overland chests counted by HL category (rc148's headless materialise of every Overland region, 1257
/// unique chest ids; a floor, 52 regions had failures). `scratch\notes\rc148-live-protocol.md`.
const OVERLAND_CHESTS: [(&str, u32); 15] = [
    ("DUNG_General_Small", 564),
    ("DUNG_General_Medium", 368),
    ("E_WoodlouseSpider", 58),
    ("RECIPE_GearTrait", 50),
    ("OVER_DiveForLoot", 45),
    ("RECIPE_Conjuration", 44),
    ("DUNG_General_Large", 43),
    ("RECIPE_WandSkin", 37),
    ("HOGS_DisillusionmentChest", 30),
    ("WE_DeadNPC_BodyLoot", 12),
    ("E_Spider", 2),
    ("Mission_TreasureMap_5", 1),
    ("Mission_COM_03_SecretRoom", 1),
    ("Mission_DM01_01_DeskDrawer", 1),
    ("HOGW_PuzzleRoom_Arithmancy", 1),
];

/// rc150: `collectibles.real_categories` on at its defaults (coin scale, the day's Legendary cap) over every Overland
/// chest once (`OVERLAND_CHESTS`): per category the expected galleons, gear by rarity, recipes and left-out entries per
/// open (`ROLLS` seeds, Legendary uncapped), then one account opening all of them in one day (the cap applies).
/// Print with `cargo test -p server real_chest_categories -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_chest_categories() {
    let Some(db) = game_db() else {
        println!("real_chest_categories: no HL data on this machine; skipped");
        return;
    };
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let sw = crate::economy::Switches::env();
    let reason = crate::economy::Reason::of_claim("SUB_Pippens_POP:BP_M_Container16_2");
    let (scale, cap) = (crate::collectibles::REAL_COIN_SCALE.get(), crate::collectibles::REAL_LEGENDARY_DAILY.get());
    let rarity = |id: &str| conn.query_row("SELECT d.RarityTier FROM ItemDefinition d JOIN GearItems g ON g.GearID = d.ItemID WHERE d.ItemID = ?1 COLLATE BINARY", [id], |r| r.get::<_, String>(0)).ok();
    let is_recipe = |id: &str| id.starts_with("Recipe_");
    const TIERS: [&str; 5] = ["Basic", "Common", "Rare", "Epic", "Legendary"];
    // One open's numbers: (galleons, gear by tier, recipes, other stacks, left out).
    let tally = |r: &crate::collectibles::RealRoll| {
        let (mut g, mut gear, mut rec, mut other) = (0u32, [0u32; 5], 0u32, 0u32);
        for s in &r.items {
            let (id, n) = s.rsplit_once(" x").map_or((s.as_str(), 1), |(id, n)| (id, n.parse().unwrap_or(1)));
            if id == crate::inventory::LOOT_MONEY_ITEM {
                g += crate::economy::loot_coin(n, &reason, sw);
            } else if let Some(t) = rarity(id) {
                gear[TIERS.iter().position(|x| *x == t).unwrap_or(1)] += 1;
            } else if is_recipe(id) {
                rec += 1;
            } else {
                other += 1;
            }
        }
        (g, gear, rec, other, r.skipped.len() as u32)
    };
    println!("real chest categories: coin scale {scale}, Legendary cap {cap}/day; loom weaves {}, decor {}", crate::dungeon_loot::trait_recipes_roll(), !crate::inventory::decor_recipes_closed());
    println!("{:<28} {:>5} {:>8} {:>8} | per open: gear Basic/Common/Rare/Epic/Legendary, recipes, other, left out (rerolled)", "category", "chests", "g/open", "g all");
    let (mut gold_all, mut gold_full, mut gear_all, mut rec_all, mut other_all, mut skip_all) = (0f64, 0f64, [0f64; 5], 0f64, 0f64, 0f64);
    let mut skipped_ids: BTreeMap<String, u32> = BTreeMap::new();
    for (cat, n) in OVERLAND_CHESTS {
        let (mut g, mut full, mut gear, mut rec, mut other, mut skip) = (0u64, 0u64, [0u64; 5], 0u64, 0u64, 0u64);
        for i in 0..ROLLS {
            let seed = format!("census:{cat}:{i}");
            let r = crate::collectibles::real_chest_roll(&conn, Some(cat), &seed, u32::MAX, scale);
            let (rg, rgear, rr, ro, rs) = tally(&r);
            for s in &r.skipped {
                *skipped_ids.entry(s.rsplit_once(" x").map_or(s.as_str(), |(id, _)| id).to_owned()).or_default() += 1;
            }
            full += tally(&crate::collectibles::real_chest_roll(&conn, Some(cat), &seed, u32::MAX, 1.0)).0 as u64;
            g += rg as u64;
            for (a, b) in gear.iter_mut().zip(rgear) {
                *a += b as u64;
            }
            rec += rr as u64;
            other += ro as u64;
            skip += rs as u64;
        }
        let per = |x: u64| x as f64 / ROLLS as f64;
        let n = n as f64;
        gold_all += per(g) * n;
        gold_full += per(full) * n;
        for (a, b) in gear_all.iter_mut().zip(gear) {
            *a += per(b) * n;
        }
        rec_all += per(rec) * n;
        other_all += per(other) * n;
        skip_all += per(skip) * n;
        let gear_s: Vec<String> = gear.iter().map(|x| format!("{:.2}", per(*x))).collect();
        println!("{cat:<28} {n:>5} {:>8.2} {:>8.0} | {} | {:.2} | {:.2} | {:.2}", per(g), per(g) * n, gear_s.join("/"), per(rec), per(other), per(skip));
    }
    println!("expected, one account, every chest once: {gold_all:.0} g at scale {scale} ({gold_full:.0} g at 1.0)");
    println!(
        "  gear (Legendary uncapped): Basic {:.1} Common {:.1} Rare {:.1} Epic {:.1} Legendary {:.1}; recipes {rec_all:.1}; other stacks {other_all:.1}; left out {skip_all:.1}",
        gear_all[0], gear_all[1], gear_all[2], gear_all[3], gear_all[4]
    );
    let top: Vec<String> = { let mut v: Vec<_> = skipped_ids.iter().collect(); v.sort_by(|a, b| b.1.cmp(a.1)); v.into_iter().take(8).map(|(k, n)| format!("{k} {n}")).collect() };
    println!("  left out per {ROLLS} opens of each category (top): {}", top.join(", "));
    // One account, all of them in one UTC day, the cap on.
    let (mut left, mut g, mut gear, mut rec, mut skip, mut down) = (cap, 0u64, [0u64; 5], 0u64, 0u64, 0u64);
    for (cat, n) in OVERLAND_CHESTS {
        for k in 0..n {
            let r = crate::collectibles::real_chest_roll(&conn, Some(cat), &format!("sweep:{cat}:{k}"), left, scale);
            left = left.saturating_sub(r.legendary);
            down += r.rolled_down as u64;
            let (rg, rgear, rr, _, rs) = tally(&r);
            g += rg as u64;
            for (a, b) in gear.iter_mut().zip(rgear) {
                *a += b as u64;
            }
            rec += rr as u64;
            skip += rs as u64;
        }
    }
    println!("one sweep in one day: {g} g; gear Basic {} Common {} Rare {} Epic {} Legendary {} ({down} Legendary rolled down to Epic); recipes {rec}; left out {skip}", gear[0], gear[1], gear[2], gear[3], gear[4]);
}
