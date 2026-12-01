//! Quest engine integration tests: events driven through the real systems (bus → `process` →
//! rewards / notices), the store round trip, and the systems' initialise checks.

use super::*;
use crate::store::{Repo, sqlite::SqliteRepo};

fn facts() -> content::WorldFacts {
    let mut f = content::WorldFacts::default();
    for id in ["HOG_GreatHall", "HOG_HospitalWing", "HOG_Library", "HOG_Owlery", "HOG_TrophyRoom", "HOG_AstronomyTower", "HOG_BellTowers", "HOG_ClockTower", "HM_ThePlaza", "HOG_Boathouse"] {
        f.places.insert(id.into(), Vec3::ZERO);
    }
    f.collectibles.insert("field_guide_page".into(), 40);
    f
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins);
    let (catalog, _) = content::build(None, &facts());
    app.insert_resource(Quests { catalog, bus: Arc::new(GameBus::default()), db: None, built_with_facts: true, loc: None, filled: default() })
        .init_resource::<GameBus>()
        .init_resource::<happenings::Happenings>()
        .add_message::<crate::persist::ChestClaimed>()
        .add_systems(Update, process);
    app
}

fn player(app: &mut App, name: &str) -> Entity {
    let link = app.world_mut().spawn_empty().id();
    app.world_mut()
        .spawn((ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }, PlayerName(name.into()), Position(Vec3::ZERO), Quester::new(None)))
        .id()
}

fn chest_claims(app: &mut App) -> Vec<crate::persist::ChestClaimed> {
    let msgs = app.world_mut().resource_mut::<Messages<crate::persist::ChestClaimed>>();
    let mut cur = msgs.get_cursor();
    cur.read(&msgs).cloned().collect()
}

/// The starter chain auto-starts; its first quest completes from server-observed place events
/// (the common room needs a school; here the console's `complete` path feeds the place matchers),
/// pays its rewards through the chest-claim path, and the next quest starts.
#[test]
fn events_drive_the_starter_chain_and_pay_rewards() {
    let mut app = app();
    let ada = player(&mut app, "Ada");
    app.update();
    {
        let qs = app.world().get::<Quester>(ada).unwrap();
        assert_eq!(qs.book.entries.get("starter_tour").map(|e| e.state), Some(QuestState::Active));
        assert!(qs.book.entries.keys().any(|k| k.starts_with("daily_")), "today's tasks are on offer");
    }
    // Wrong order first (ordered chain): the hospital before the Great Hall doesn't count.
    let bus = app.world().resource::<GameBus>();
    bus.push(ada, Ev::Place("HOG_HospitalWing".into()));
    bus.push(ada, Ev::Place("HOG_GreatHall".into()));
    app.update();
    assert_eq!(app.world().get::<Quester>(ada).unwrap().book.entries["starter_tour"].counts, vec![1, 0, 0]);
    // No school here, so "your common room" can't resolve; complete it the way a lesson-less
    // test server would: mark the objective, then the hospital again.
    app.world_mut().get_mut::<Quester>(ada).unwrap().book.entries.get_mut("starter_tour").unwrap().counts[1] = 1;
    app.world().resource::<GameBus>().push(ada, Ev::Place("HOG_HospitalWing".into()));
    app.update();
    let qs = app.world().get::<Quester>(ada).unwrap();
    assert_eq!(qs.book.entries["starter_tour"].state, QuestState::Completed);
    assert_eq!(qs.book.counter("quest:starter"), 1, "feeds HL's Main Quests challenge");
    let claims = chest_claims(&mut app);
    let tour = claims.iter().find(|c| c.id == "quest:starter_tour").expect("tour rewards paid");
    // 20 g at `quests.one_time_gold_scale` (0.5 since rc124: 10).
    assert!(tour.items.contains(&format!("Knuts x{}", crate::quests::content::one_time(20))) &&tour.items.contains(&"FlooPowder x2".to_owned()), "{:?}", tour.items);
    // The next one starts on the refresh.
    app.world_mut().resource_mut::<Time<Real>>();
    for _ in 0..2 {
        app.update();
    }
    let qs = app.world().get::<Quester>(ada).unwrap();
    assert!(qs.book.entries.get("starter_class").is_some_and(|e| e.state == QuestState::Active) || qs.full_sync, "next chain step");
}

/// Kills, pages and duels move today's tasks, HL challenges and collections; a happening pays
/// on top; nothing is paid twice.
#[test]
fn repeatables_challenges_and_happenings() {
    let mut app = app();
    let ben = player(&mut app, "Ben");
    app.update();
    app.world_mut().resource_mut::<happenings::Happenings>().start(happenings::Kind::PageHunt, 0.0, 600.0);
    for _ in 0..12 {
        app.world().resource::<GameBus>().push(ben, Ev::Collect { kind: "field_guide_page".into(), area: Area::Hogsmeade });
    }
    for _ in 0..5 {
        app.world().resource::<GameBus>().push(ben, Ev::Defeat { family: "goblin".into(), enemy: "GoblinMelee".into(), named: false, area: Area::Overland });
    }
    app.update();
    let qs = app.world().get::<Quester>(ben).unwrap();
    assert_eq!(qs.book.counter("col:field_guide_page"), 12);
    assert_eq!(qs.book.counter("page:hogsmeade"), 12);
    assert_eq!(qs.book.counter("kill:goblin"), 5);
    // 12/40 pages: the 25 % milestone is claimed once.
    assert!(qs.book.claimed.contains("col_pages#0") && !qs.book.claimed.contains("col_pages#1"));
    let claims = chest_claims(&mut app);
    assert_eq!(claims.iter().filter(|c| c.id == "quest:col_pages#0").count(), 1);
    // The happening counted every page.
    let h = app.world().resource::<happenings::Happenings>();
    assert!(h.current.as_ref().is_some_and(|r| r.joined.contains(&ben)));
}

/// rc116: one defeat credited to three students moves an incursion's goal once through `process`, even when the
/// first credited student's book is still loading (they are skipped; the next mate counts it).
#[test]
fn a_shared_defeat_counts_once_through_process() {
    let mut app = app();
    let [ann, bob, cat] = ["Ann", "Bob", "Cat"].map(|n| player(&mut app, n));
    app.update();
    app.world_mut().resource_mut::<happenings::Happenings>().start(happenings::Kind::Incursion { family: "ashwinder", label: "Ashwinder Incursion" }, 0.0, 600.0);
    app.world_mut().resource_mut::<happenings::Happenings>().current.as_mut().unwrap().scale_goal(4);
    let ash = Ev::Defeat { family: "ashwinder".into(), enemy: "DW_Extortionist_Grunt".into(), named: false, area: Area::Overland };
    let goal = |app: &App| app.world().resource::<happenings::Happenings>().current.as_ref().unwrap().goal;
    for kill in 1..=2 {
        app.world().resource::<GameBus>().push_shared(&[ann, bob, cat], ash.clone());
        app.update();
        assert_eq!(goal(&app), Some((kill, 12)), "kill {kill}");
    }
    app.world_mut().get_mut::<Quester>(ann).unwrap().loaded = false;
    app.world().resource::<GameBus>().push_shared(&[ann, bob, cat], ash.clone());
    app.update();
    assert_eq!(goal(&app), Some((3, 12)), "Ann mid-login: Bob's echo counts it");
    for kill in 4..=12 {
        app.world().resource::<GameBus>().push_shared(&[ann, bob, cat], ash.clone());
        app.update();
        assert_eq!(goal(&app), Some((kill, 12)), "kill {kill}");
    }
    let h = app.world().resource::<happenings::Happenings>();
    assert!(h.current.as_ref().is_some_and(|r| r.paid && r.joined.len() == 3));
    assert_eq!(app.world().get::<Quester>(ann).unwrap().book.counter("kill:ashwinder"), 2, "a book loading misses its events");
    assert_eq!(app.world().get::<Quester>(bob).unwrap().book.counter("kill:ashwinder"), 12, "every credited student gets the defeat");
}

/// What `save` writes, `load_quests` reads back into the same book (plus the backfill).
#[test]
fn store_round_trip_and_backfill() {
    let mut repo = SqliteRepo::memory().unwrap();
    let a = repo.create_account("ada", "h", 1).unwrap().unwrap();
    let c = repo.save_character(a.id, "Ada", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
    repo.add_collectible(c, "obj_1", "field_guide_page", None, 1).unwrap();
    repo.add_collectible(c, "obj_2", "field_guide_page", None, 1).unwrap();
    repo.add_floo(c, &["FT_HW_GreatHall".into()], 1).unwrap();
    repo.add_chest_claim(a.id, c, "flying_key:SUB_Library_TECH:Cab", &[], 1).unwrap();
    let (cat, _) = content::build(None, &facts());
    let mut qs = Quester::new(Some((a.id, c)));
    let ctx = Ctx { year: 1, now: 1_760_000_000, character: c, own_room: None, dungeon: None };
    let offered = Book::offered(&cat, &ctx, "Gryffindor", 3, 2, 3);
    qs.book.refresh(&cat, &ctx, &offered);
    qs.book.apply(&cat, &ctx, &Ev::Place("HOG_GreatHall".into()));
    qs.book.apply(&cat, &ctx, &Ev::Defeat { family: "spider".into(), enemy: "SpiderVenomous".into(), named: false, area: Area::Overland });
    qs.book.tracked = Some("starter_tour".into());
    qs.meta_dirty = true;
    // `save` through the trait, as the store thread would run it.
    let mut ops = vec![];
    for inst in std::mem::take(&mut qs.book.dirty) {
        let e = &qs.book.entries[&inst];
        ops.push(QuestOp::Put(QuestRow { inst, def: e.def.clone(), period: e.period.clone(), state: if e.state == QuestState::Active { "active".into() } else { "available".into() }, counts: e.counts.iter().map(u32::to_string).collect::<Vec<_>>().join(","), completed_at: None }));
    }
    for k in std::mem::take(&mut qs.book.counters_dirty) {
        ops.push(QuestOp::Counter { value: qs.book.counters[&k] as i64, key: k });
    }
    ops.push(QuestOp::Meta { tracked: qs.book.tracked.clone(), title: None });
    repo.commit_quests(c, &ops, 2).unwrap();
    repo.commit_quests(c, &ops, 3).unwrap();
    let back = book_from_save(repo.load_quests(c).unwrap());
    assert_eq!(back.entries["starter_tour"].counts, vec![1, 0, 0]);
    assert_eq!(back.counter("kill:spider"), 1);
    assert_eq!(back.tracked.as_deref(), Some("starter_tour"));
    // Backfill from before quests existed.
    assert_eq!(back.counter("col:field_guide_page"), 2);
    assert_eq!(back.counter("uniq:seen:floo:"), 1);
    assert_eq!(back.counter("keys"), 1);
}

#[test]
fn console_events_parse() {
    assert_eq!(parse_ev(&["collect", "field_guide_page", "hogsmeade"]), Some(Ev::Collect { kind: "field_guide_page".into(), area: Area::Hogsmeade }));
    assert_eq!(parse_ev(&["defeat", "ashwinder"]), Some(Ev::Defeat { family: "ashwinder".into(), enemy: "ashwinder".into(), named: false, area: Area::Overland }));
    assert_eq!(parse_ev(&["token", "3"]), Some(Ev::TokenDeposit(3)));
    assert!(parse_ev(&["nonsense"]).is_none());
    // Every matcher the catalog uses can be satisfied by the console (except "your common room").
    let (cat, _) = content::build(None, &facts());
    for d in &cat.quests {
        for o in &d.objectives {
            assert!(sample_event(&o.matcher).is_some() || matches!(o.matcher, Matcher::OwnCommonRoom | Matcher::QuestDone(_)), "{} {:?}", d.id, o.matcher);
        }
    }
}

#[test]
fn hl_text_is_cleaned() {
    assert_eq!(clean_hl_text("<Bold>Defeat</> {0} Goblins"), "Defeat {0} Goblins");
    assert_eq!(clean_hl_text("I\u{fffd}ve done it"), "I've done it");
}

#[test]
fn systems_initialise() {
    let mut world = World::new();
    let mut s = Schedule::default();
    s.add_systems((finish_catalog, begin_load, poll_loads, process, receive_actions, tick_happenings, send_syncs, console, econ_hints::gather));
    s.initialize(&mut world).unwrap();
}

/// Guidance pass (fun-review "looks broken" 6): a Year 1 can finish Sharp's assignment. The Year 1
/// version asks for the Wiggenweld the first Potions lesson teaches (HL's recipe needs no card; its
/// Horklump Juice and Dittany are HL gathering nodes), and HL's Maxima / Edurus / Focus test waits
/// for Year 4. Sim: a Year 1 joins, accepts it, brews (with the owner's HL data when present), drinks
/// it in the field, attends Potions; the assignment completes and pays.
#[test]
fn a_year_one_can_finish_sharps_assignment() {
    let mut app = app();
    let ada = player(&mut app, "Ada");
    app.update();
    {
        let qs = app.world().get::<Quester>(ada).unwrap();
        assert_eq!(qs.book.entries.get("asg_ZSD_01_y1").map(|e| e.state), Some(QuestState::Available), "Year 1 is offered the Wiggenweld test");
        assert!(qs.book.entries.get("asg_ZSD_01").is_none_or(|e| e.state == QuestState::Locked), "HL's Maxima / Edurus / Focus test isn't a Year 1 task");
    }
    let def = app.world().resource::<Quests>().catalog.quest("asg_ZSD_01").cloned().expect("HL's assignment is kept");
    assert_eq!(def.min_year, 4, "where Focus is taught");
    // The brew: Wiggenweld needs no recipe card, only what grows around the castle.
    if let Some(conn) = shared::paths::openhl_home()
        .and_then(|h| std::fs::read_dir(h.join("cache")).ok())
        .and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()))
        .and_then(|p| rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok())
    {
        let cat = crate::gathering::CraftCatalog::load(&conn).expect("HL's crafting tables");
        let fresh = crate::inventory::Inventory::default();
        let known = cat.known_recipes(&fresh, &Default::default());
        let w = known.iter().find(|r| r.potion == "WoundCleaning").expect("a Year 1 knows the Wiggenweld recipe");
        let mut ins: Vec<&str> = w.ingredients.iter().map(|i| i.id.as_str()).collect();
        ins.sort();
        assert_eq!(ins, ["Dittany_Byproduct", "HorklumpJuice"]);
        assert!(!known.iter().any(|r| r.potion == "AMFillPotion" || r.potion == "Maxima"), "Focus and Maxima still need the card or the lesson");
        assert_eq!(known.iter().map(|r| r.potion.as_str()).collect::<Vec<_>>(), ["WoundCleaning"], "rc102: HL's story recipes (Edurus, Felix) aren't known from the start");
    }
    let mut qs = app.world_mut().get_mut::<Quester>(ada).unwrap();
    act(&Catalog::default(), "Ada", &mut qs, None, QuestAction::Accept("asg_ZSD_01_y1".into()));
    let bus = app.world().resource::<GameBus>();
    bus.push(ada, Ev::Consume { item: "WoundCleaning".into() });
    bus.push(ada, Ev::Attend { subject: "Potions".into() });
    app.update();
    let qs = app.world().get::<Quester>(ada).unwrap();
    assert_eq!(qs.book.entries["asg_ZSD_01_y1"].state, QuestState::Completed, "{:?}", qs.book.entries["asg_ZSD_01_y1"]);
    assert!(chest_claims(&mut app).iter().any(|c| c.id.contains("asg_ZSD_01_y1")), "the assignment pays");
}

/// A server with no HL game data (`--flat`) has no gathering or inventory plugin, yet
/// `feed::feed_hooks` reads their messages: the quests plugin registers them itself.
#[test]
fn a_server_without_game_data_registers_the_messages_feed_hooks_reads() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins).add_plugins(QuestsPlugin { db: None, provider: None });
    assert!(app.world().contains_resource::<Messages<crate::gathering::CaptureOutcome>>());
    assert!(app.world().contains_resource::<Messages<crate::inventory::PotionUsed>>());
}

/// rc82: against the player's real HL data (skipped without it), every dungeon "What next?" sends a Year 1 to
/// (`quests.first_dungeons`) asks at its HL entrance (`DungeonEntrances.ReqSpell*`) for no spell a Year 1 isn't taught.
#[test]
fn first_dungeons_ask_only_year_one_spells() {
    let Some(conn) = shared::paths::openhl_home()
        .and_then(|h| std::fs::read_dir(h.join("cache")).ok())
        .and_then(|d| d.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file()))
        .and_then(|p| rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok())
    else {
        return;
    };
    let year1: Vec<&str> = shared::school::CURRICULUM.iter().filter(|c| c.1 == 1).flat_map(|c| c.2.iter().copied()).collect();
    let first = FIRST_DUNGEONS.get();
    for key in first.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        let req: Vec<String> = conn
            .prepare("SELECT ReqSpell1, ReqSpell2, ReqSpell3, ReqSpell4, ReqSpell5 FROM DungeonEntrances WHERE DungeonName = ?1")
            .unwrap()
            .query_map([key], |r| Ok((0..5).filter_map(|i| r.get::<_, Option<String>>(i).ok().flatten()).filter(|s| !s.is_empty()).collect::<Vec<_>>()))
            .unwrap()
            .filter_map(Result::ok)
            .flatten()
            .collect();
        let beyond: Vec<&String> = req.iter().filter(|s| !year1.contains(&s.as_str())).collect();
        assert!(beyond.is_empty(), "{key} asks for {beyond:?} (Year 1 learns {year1:?})");
    }
}

/// rc124 (rc123 / rc124 runs: the server expired a filled commission for the other player, whose journal still listed it
/// "Active 0/1"): saving the book keeps the removed entries for the next journal sync, which takes them.
#[test]
fn removed_entries_reach_the_next_sync() {
    let mut qs = Quester::new(None);
    qs.deleted.push("commission_10@d20778".into());
    save(None, &mut qs);
    assert_eq!(qs.deleted, vec!["commission_10@d20778".to_owned()]);
}

/// rc138: a graduate (Year 8) is never offered a class-attendance task (daily, weekly or house board); a Year 7 is.
#[test]
fn graduates_get_no_class_tasks() {
    let (cat, _) = content::build(None, &facts());
    let attends = |id: &String| cat.quest(id).is_some_and(|d| d.objectives.iter().any(|o| matches!(o.matcher, model::Matcher::Attend { .. })));
    let (mut grad, mut y7) = (0, 0);
    for day in 0..60i64 {
        let now = 1_760_000_000 + day * 86_400;
        for (year, n) in [(8u8, &mut grad), (7, &mut y7)] {
            let ctx = Ctx { year, now, character: 42, own_room: None, dungeon: None };
            let offered = Book::offered(&cat, &ctx, "Gryffindor", 3, 2, 3);
            assert_eq!(offered.len(), 8, "Year {year}: the picks fill from the rest of the pool");
            *n += offered.iter().filter(|i| attends(i)).count();
        }
    }
    assert_eq!(grad, 0, "a graduate has no classes to attend");
    assert!(y7 > 0, "a Year 7 still gets them");
}

/// rc161 (first-play audit): the tour's last step opens "Your First Lesson" in the same tick, so the tracker goes from
/// the tour straight to it (it showed a daily with no waypoint for 1-4 s while the next step waited for the 5 s refresh).
#[test]
fn the_next_starter_step_is_tracked_in_the_completing_tick() {
    let mut app = app();
    let ada = player(&mut app, "Ada");
    app.update();
    // Past the first refresh: the next periodic one is 5 s away.
    app.update();
    {
        let mut qs = app.world_mut().get_mut::<Quester>(ada).unwrap();
        // No sync system here to clear it: a full sync would refresh every tick and hide the wait.
        qs.full_sync = false;
        let e = qs.book.entries.get_mut("starter_tour").unwrap();
        e.counts[0] = 1;
        e.counts[1] = 1;
    }
    app.world().resource::<GameBus>().push(ada, Ev::Place("HOG_HospitalWing".into()));
    app.update();
    let q = app.world().resource::<Quests>();
    let qs = app.world().get::<Quester>(ada).unwrap();
    assert_eq!(qs.book.entries["starter_tour"].state, QuestState::Completed);
    assert_eq!(qs.book.entries.get("starter_class").map(|e| e.state), Some(QuestState::Active), "opened in the completing tick");
    assert_eq!(qs.book.auto_track(&q.catalog).as_deref(), Some("starter_class"), "tracked, not a daily");
    assert!(settle_unlocks(&[Outcome::Completed { inst: "starter_tour".into(), def: "starter_tour".into() }]));
    assert!(!settle_unlocks(&[Outcome::Started { inst: "starter_class".into() }]));
}

/// rc161: a new character's tour keeps the batched "N quests are waiting" banner quiet; once it is done, it shows.
#[test]
fn the_tour_keeps_the_new_quests_banner_quiet() {
    let mut app = app();
    let ada = player(&mut app, "Ada");
    app.update();
    let mut qs = app.world_mut().get_mut::<Quester>(ada).unwrap();
    assert!(quiet_tour(&qs.book), "tour under way");
    qs.book.entries.get_mut("starter_tour").unwrap().state = QuestState::Completed;
    assert!(!quiet_tour(&qs.book), "tour done");
    assert!(!quiet_tour(&Book::default()), "no tour (an older character)");
}
