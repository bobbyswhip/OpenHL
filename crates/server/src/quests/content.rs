//! What the quest engine runs (docs/design/rp-loop.md §4): built at startup from HL's own data in
//! the player's `PhoenixGameData.sqlite` plus a hand-written core (the starter chain, the task
//! pools), so every name, place and threshold that HL has comes from HL.
//!
//! - **HL Challenges** (`AchievementChallenges` → `AchievementDefinition` tiers `<id>_00N`,
//!   `AchievementCriteria.Occurances` thresholds, `AchievementRewards` items): the 24 challenges
//!   with HL's text keys (`FGC_Defeat_Goblins_000` = "Defeat {0} Goblins"). A tier's HL reward
//!   is kept when it is real gear (HL's `*_Legendary` cosmetics); recipes and abilities we
//!   don't have become Galleons. Challenges whose system doesn't exist here (Ancient Magic
//!   hotspots, beast breeding, landing platforms, ...) are listed, locked, with the reason.
//! - **Professor assignments** (HL's `Assignment` mission line, 12 missions): HL's titles and
//!   journal text keys, objectives re-expressed as tasks this world can observe; the reward is
//!   a study note in the subject (Knowledge still comes from class) plus house points.
//! - **Side quests**: errands over HL's own location volumes (`Locations`) and shops.
//! - **Collections**: totals from this world's loaded data (Field Guide pages, Floo Flames, ...)
//!   and HL's collection tables.
//! - **Task pools**: daily, weekly and the house board.

use std::{collections::HashMap, path::Path};

use bevy::math::Vec3;
use rusqlite::{Connection, OpenFlags};
use shared::quests::{QuestKind, Txt};

use super::model::*;

/// Runtime facts the catalog needs (what this world actually has).
#[derive(Clone, Debug, Default)]
pub struct WorldFacts {
    /// Collectible kind (`field_guide_page`, ...) → how many this world has.
    pub collectibles: HashMap<String, u32>,
    pub floo: u32,
    pub trials: u32,
    pub dungeons: u32,
    /// HL location id → feet (world m), for fixed waypoints.
    pub places: HashMap<String, Vec3>,
    /// Subject key → classroom feet.
    pub classrooms: HashMap<String, Vec3>,
    /// Lore-loop §10: HL's Ancient Magic hotspots in this world (`super::hotspots`; 0 while the gate is off).
    pub hotspots: u32,
}

fn obj(m: Matcher, need: u32, text: &str) -> ObjDef {
    ObjDef::new(m, need, text)
}

fn place(f: &WorldFacts, id: &str) -> Option<Vec3> {
    f.places.get(id).copied()
}

fn visit(f: &WorldFacts, id: &str, text: &str) -> ObjDef {
    obj(Matcher::Place(vec![id.into()]), 1, text).at(place(f, id))
}

fn attend(f: &WorldFacts, subject: &str, text: &str) -> ObjDef {
    obj(Matcher::Attend { subject: Some(subject.into()) }, 1, text).at(f.classrooms.get(subject).copied())
}

fn kill(family: Option<&str>, area: Option<Area>, n: u32, text: &str) -> ObjDef {
    obj(Matcher::Defeat { family: family.map(Into::into), area, named: false }, n, text)
}

fn quest(id: &str, kind: QuestKind, title: Txt, desc: Txt) -> QuestDef {
    QuestDef::new(id, kind, title, desc)
}

/// The new-student chain (owner brief: tour the castle, first class, Floo, Hogsmeade, first
/// fight, first dungeon, the Flying Keys). Auto-starting, one after the other.
///
/// First-hour pass (`OPENHL_STARTER_LOOP`): the chain also leads into the castle's economy, one system per step at
/// the place it lives: the tour hands over a Dittany seed and the first lesson has it planted; the first fight's drop
/// goes to Professor Sharp's stores; the village trip sells something on the Exchange; the first dungeon waits on a
/// Wiggenweld brewed from that Dittany. No step pays more gold than before.
fn starter(f: &WorldFacts) -> Vec<QuestDef> {
    let lp = starter_loop();
    let mut v = vec![];
    let mut q = quest("starter_tour", QuestKind::Starter, Txt::en("Welcome to Hogwarts"), Txt::en("Find your feet: the Great Hall, where the school eats and the House Cup hangs, and your own common room, the one place a prefect can't send you from after curfew."));
    q.objectives = vec![visit(f, "HOG_GreatHall", "Visit the Great Hall"), obj(Matcher::OwnCommonRoom, 1, "Find your house's common room"), visit(f, "HOG_HospitalWing", "Find the Hospital Wing")];
    q.ordered = true;
    q.rewards = vec![Reward::Gold(20), Reward::Item(shared::inventory::FLOO_POWDER_ID.into(), 2)];
    if lp {
        q.rewards.push(Reward::Item(STARTER_SEED.into(), 1));
    }
    v.push(q);
    let mut q = quest("starter_class", QuestKind::Starter, Txt::en("Your First Lesson"), Txt::en("Lessons are where you learn spells and earn Knowledge. Classes run on the bell: open the timetable ([) to see when and where yours meet, and be in the room when the bell rings."));
    q.prereq = vec!["starter_tour".into()];
    q.objectives = vec![obj(Matcher::Attend { subject: None }, 1, "Attend a class")];
    if lp {
        // Before the class line: the seed can go in while the bell is still far off.
        q.objectives.insert(0, obj(Matcher::Plant, 1, "Plant your Dittany seed at a potting table"));
    }
    q.rewards = vec![Reward::HousePoints(5), Reward::Gold(20)];
    v.push(q);
    let mut q = quest("starter_floo", QuestKind::Starter, Txt::en("The Floo Network"), Txt::en("Stand at a Floo Flame to learn it; then you can travel between the flames you know. Each trip costs Floo Powder (the trip home to your common room after curfew is free)."));
    q.prereq = vec!["starter_class".into()];
    q.objectives = vec![obj(Matcher::FlooDiscover, 1, "Discover a Floo Flame"), obj(Matcher::FlooTravel, 1, "Travel by Floo")];
    q.ordered = true;
    q.rewards = vec![Reward::Item(shared::inventory::FLOO_POWDER_ID.into(), 3)];
    v.push(q);
    let mut q = quest("starter_hogsmeade", QuestKind::Starter, Txt::en("A Trip to Hogsmeade"), Txt::en("The village has the shops: wands, robes, potions, sweets. Years 1 and 2 may visit at weekends only (Year 3 any day), never after curfew."));
    q.prereq = vec!["starter_floo".into()];
    q.objectives = vec![obj(Matcher::Area(Area::Hogsmeade), 1, "Visit Hogsmeade").at(place(f, "HM_ThePlaza")), obj(Matcher::Collect { kind: Some("field_guide_page".into()), area: None }, 1, "Find a Field Guide page")];
    let exchange = crate::bank::BANKER_LOCATION.get();
    if lp && f.places.contains_key(&exchange) {
        q.objectives.push(obj(Matcher::Trade, 1, "Sell something on the Exchange at Honeydukes' counter").at(place(f, &exchange)));
    }
    q.rewards = vec![Reward::Gold(40)];
    v.push(q);
    let mut q = quest("starter_fight", QuestKind::Starter, Txt::en("Wand at the Ready"), Txt::en("The Highlands aren't safe: goblins, spiders, poachers and Ashwinders roam outside the castle. Combat is how you earn combat XP and Combat Levels."));
    // rc148: the fight follows the Floo, beside the village trip, so a Year 1-2 on a school day isn't held at Hogsmeade's gate.
    q.prereq = vec![if starter_fight_first() { "starter_floo" } else { "starter_hogsmeade" }.into()];
    q.objectives = vec![kill(None, None, 3, "Defeat 3 enemies")];
    // First-hour pass: what the fight dropped, to Stocking the Stores (handed in with the standing order's `/deliver`).
    if lp && let Some(s) = super::requests::standing(super::requests::STORES).filter(|s| f.places.contains_key(s.place)) {
        let (units, _, items) = s.props();
        if units > 0 && !items.is_empty() {
            q.objectives.push(obj(Matcher::HandIn { items, place: s.place.into() }, 1, "Bring a fight drop to the Potions classroom (/deliver)").at(place(f, s.place)));
            q.ordered = true;
        }
    }
    q.rewards = vec![Reward::Gold(50), Reward::HousePoints(5)];
    v.push(q);
    let mut q = quest("starter_dungeon", QuestKind::Starter, Txt::en("Into the Depths"), Txt::en("Dungeons are shared: anyone may be inside, friend or rival. Their chests refill and their puzzles reset."));
    q.prereq = vec!["starter_fight".into()];
    q.objectives = vec![obj(Matcher::EnterDungeon { key: None }, 1, "Enter a dungeon"), obj(Matcher::Chest { dungeon: Some(true) }, 1, "Loot a dungeon chest")];
    if lp {
        // A Wiggenweld to take down: Horklump Juice and the Dittany the first lesson planted.
        q.desc = Txt::en("Take a Wiggenweld down with you: Horklump Juice and Dittany. Dungeons are shared: anyone may be inside, friend or rival. Their chests refill and their puzzles reset.");
        q.objectives.insert(0, obj(Matcher::Brew, 1, "Brew a Wiggenweld Potion at a potion station"));
    }
    q.ordered = true;
    q.rewards = vec![Reward::Gold(60)];
    v.push(q);
    let mut q = quest("starter_keys", QuestKind::Starter, Txt::en("The Daedalian Keys"), Txt::en("Flying keys flit about the castle. Chase one to its cabinet for a House Token, and carry your tokens to your house's chest in your common room. Sixteen open it."));
    q.prereq = vec!["starter_dungeon".into()];
    q.objectives = vec![obj(Matcher::KeyCaught, 1, "Catch a Daedalian Key"), obj(Matcher::TokenDeposit, 1, "Deposit a House Token in your house chest")];
    q.ordered = true;
    q.rewards = vec![Reward::HousePoints(10), Reward::Title("Settled In".into()), Reward::Gold(50)];
    v.push(q);
    for q in &mut v {
        q.auto = true;
    }
    v
}

/// HL's professor assignments (the `Assignment` mission line) as plain tasks.
fn assignments(f: &WorldFacts) -> Vec<QuestDef> {
    // (mission, title key, available-journal key, giver, subject, min year, objectives)
    let spell = |s: &str, n: u32, text: &str| obj(Matcher::Spell { spell: Some(s.into()), target: Some(Target::Enemy) }, n, text);
    let potion = |items: &[&str], text: &str| obj(Matcher::Consume { items: items.iter().map(|s| s.to_string()).collect() }, 1, text);
    let rows: Vec<(&str, &str, &str, &str, &str, u8, Vec<ObjDef>)> = vec![
        ("ZSR_01", "ZSR_01_RonenAssignment_QuestTitle", "ZSR_01_02_RonensHomework_Journal", "Professor Ronen", "Charms", 1, vec![obj(Matcher::Collect { kind: Some("field_guide_page".into()), area: Some(Area::Hogwarts) }, 2, "Find 2 Field Guide pages in the castle"), attend(f, "Charms", "Attend Charms")]),
        ("ZSI_01", "ZSI_01_HecatAssignment1_QuestTitle", "ZSI_01_02_HecatsHomework_Journal", "Professor Hecat", "Dada", 1, vec![spell("Levioso", 3, "Levitate 3 enemies with Levioso"), kill(None, None, 5, "Defeat 5 enemies"), attend(f, "Dada", "Attend Defence Against the Dark Arts")]),
        ("ZSW_01", "ZSW_01__GarlickAssignment1_QuestTitle", "ZSW_01_HerbbologyAssignment1_QuestAvailable_Journal", "Professor Garlick", "Herbology", 1, vec![obj(Matcher::Harvest, 3, "Harvest 3 plants or ingredients"), attend(f, "Herbology", "Attend Herbology")]),
        ("ZSG_01", "ZSG_01_KogawaAssignment1_QuestTitle", "ZSG_01_FlyingAssignemnt1_QuestAvailable_Journal", "Madam Kogawa", "Flying", 1, vec![obj(Matcher::Collect { kind: Some("balloon".into()), area: None }, 3, "Pop 3 balloons on your broom"), attend(f, "Flying", "Attend Flying")]),
        ("ZSD_01", "ZSD_01_SharpAssignment1_QuestTitle", "ZSD_01_PotionsAssignment1_QuestAvailable_Journal", "Professor Sharp", "Potions", if sharp_year_one() { 4 } else { 1 }, vec![potion(&["Maxima"], "Field test a Maxima Potion"), potion(&["Edurus"], "Field test an Edurus Potion"), potion(&["AMFillPotion"], "Field test a Focus Potion"), attend(f, "Potions", "Attend Potions")]),
        ("ZZT_01", "ZZT_01_WeasleyAssignment_QuestTitle", "ZZT_01_QuestActive_StepJournal01", "Professor Weasley", "Transfiguration", 1, vec![visit(f, "HOG_Library", "Visit the Library"), obj(Matcher::Collect { kind: Some("field_guide_page".into()), area: Some(Area::Hogwarts) }, 1, "Find a Field Guide page in the castle"), attend(f, "Transfiguration", "Attend Transfiguration")]),
        ("ZZE_01", "ZZE_02_HecatAssignment2_QuestTitle", "ZZE_02_HecatAssignment2_QuestAvailable_Journal", "Professor Hecat", "Dada", 2, vec![spell("Incendio", 3, "Cast Incendio on 3 enemies"), obj(Matcher::DuelWin, 1, "Win a duel against another student")]),
        ("ZZF_01", "ZZF_02_GarlickAssignment2_QuestTitle", "ZZF_02_GarlickAssignment2_QuestAvailable_Journal", "Professor Garlick", "Herbology", 2, vec![potion(&["Mandrake_Byproduct", "VenomousTentacula_Byproduct", "ChompingCabbage_Byproduct", "ChineseChompingCabbage_Byproduct"], "Field test a combat plant"), obj(Matcher::Harvest, 5, "Harvest 5 plants or ingredients"), attend(f, "Herbology", "Attend Herbology")]),
        ("ZZN_01", "ZZN_02_SharpAssignment2_QuestTitle", "ZZN_02_SharpAssignment2_QuestAvailable_Journal", "Professor Sharp", "Potions", 2, vec![potion(&["AutoDamagePotion"], "Use a Thunderbrew Potion"), potion(&["InvisibilityPotion"], "Field test an Invisibility Potion"), kill(None, None, 3, "Defeat 3 enemies"), attend(f, "Potions", "Attend Potions")]),
        ("ZZM_01", "ZZM_02_KogawaAssignment2_QuestTitle", "ZZM_02_KogawaAssignment2_QuestAvailable_Journal", "Madam Kogawa", "Flying", 2, vec![visit(f, "HOG_Boathouse", "Fly down to the Boathouse"), visit(f, "HOG_AstronomyTower", "Fly up to the Astronomy Tower"), obj(Matcher::Collect { kind: Some("balloon".into()), area: None }, 5, "Pop 5 balloons")]),
        ("ZSB_01", "ZSB_01_HowinAssignment_QuestTitle", "ZSB_01_ProfessorHowinsAssignment_QuestActive_StepJournal01", "Professor Howin", "Beasts", 3, vec![obj(Matcher::Capture { species: Some("Diricawl".into()) }, 1, "Rescue a Diricawl with your Nab-Sack"), obj(Matcher::Capture { species: Some("GiantPurpleToad".into()) }, 1, "Rescue a Giant Purple Toad"), attend(f, "Beasts", "Attend Beasts")]),
        ("ZZO_01", "ZZO_01_OnaiAssignment_QuestTitle", "ZZO_01_OnaiAssignment_QuestAvailable_Journal", "Professor Onai", "Divination", 3, vec![spell("Depulso", 2, "Cast Depulso on 2 enemies"), kill(Some("troll"), None, 1, "Defeat a troll"), attend(f, "Divination", "Attend Divination")]),
    ];
    let mut v: Vec<QuestDef> = rows
        .into_iter()
        .map(|(id, title, desc, giver, subject, year, objectives)| {
            let mut q = quest(&format!("asg_{id}"), QuestKind::Assignment, Txt::hl(title, format!("{giver}'s Assignment")), Txt::hl(desc, format!("{giver} has set you some extra work outside the classroom.")));
            q.giver = Some(giver.into());
            q.min_year = year;
            q.objectives = objectives;
            q.rewards = vec![Reward::StudyNote(subject.into()), Reward::HousePoints(10), Reward::Gold(30 * year as u32)];
            // rc169-accept: Garlick's first assignment ("Harvest 3 plants") starts itself once the Floo step is done, so
            // gathering reaches the tracker in the first session (it waits behind any starter step that can be done).
            if id == "ZSW_01" && garlick_auto() {
                q.auto = true;
                q.prereq = vec!["starter_floo".into()];
            }
            q
        })
        .collect();
    // Guidance pass (fun-review "looks broken" 6): HL's first Sharp assignment field-tests a Maxima,
    // an Edurus and a Focus Potion, recipes the curriculum teaches in Years 3 and 4 and Pippin sells
    // in Hogsmeade, shut to Years 1-2 on school days. It moves to Year 4 (where Focus is taught);
    // Year 1 field-tests the Wiggenweld its first Potions lesson teaches (a free recipe; Horklump
    // Juice and Dittany grow around the castle).
    if sharp_year_one() {
        let mut q = quest("asg_ZSD_01_y1", QuestKind::Assignment, Txt::hl("ZSD_01_SharpAssignment1_QuestTitle", "Professor Sharp's Assignment"), Txt::en("Professor Sharp wants to see the Wiggenweld Potion from your first lesson brewed properly: Horklump Juice and Dittany, both found around the castle, at a potion station. Then field test it."));
        q.giver = Some("Professor Sharp".into());
        q.min_year = 1;
        q.objectives = vec![potion(&["WoundCleaning"], "Field test a Wiggenweld Potion"), attend(f, "Potions", "Attend Potions")];
        q.rewards = vec![Reward::StudyNote("Potions".into()), Reward::HousePoints(10), Reward::Gold(30)];
        v.push(q);
    }
    v
}

/// rc80: daily, weekly and house-board picks leave out duel-win tasks (`OPENHL_SOLO_TASKS=0`: rc79's pools).
pub fn solo_tasks() -> bool {
    shared::social::env_on("OPENHL_SOLO_TASKS")
}

/// rc169-accept: `OPENHL_GARLICK_AUTO=0`: Garlick's first assignment waits in the journal to be accepted, as before.
pub fn garlick_auto() -> bool {
    shared::social::env_on("OPENHL_GARLICK_AUTO")
}

/// `OPENHL_SHARP_Y1=0`: Sharp's first assignment stays HL's Year 1 Maxima / Edurus / Focus test (the
/// wall the fun review found), as before the guidance pass.
pub fn sharp_year_one() -> bool {
    shared::social::env_on("OPENHL_SHARP_Y1")
}

/// First-hour pass: the opening chain's economy steps (seed, stores, Exchange, brew). `OPENHL_STARTER_LOOP=0`: the
/// chain as before.
pub fn starter_loop() -> bool {
    shared::social::env_on("OPENHL_STARTER_LOOP")
}

/// First-hour pass: the seed the tour hands over (HL's Dittany: a small pot, ten minutes, and half of a Wiggenweld).
pub const STARTER_SEED: &str = "Dittany_Seed";

/// rc148 (`scratch/notes/rc148-newplayer-protocol.md`): "Wand at the Ready" opens after the Floo, beside "A Trip to
/// Hogsmeade" (`OPENHL_STARTER_FIGHT_FIRST=0`: after the village trip, rc147).
pub fn starter_fight_first() -> bool {
    shared::social::env_on("OPENHL_STARTER_FIGHT_FIRST")
}

/// rc144 (`scratch/notes/rc144-years-protocol.md`): `OPENHL_LATER_YEARS=0`: no Year 5-7 quests (rc143).
pub fn later_years_on() -> bool {
    shared::social::env_on("OPENHL_LATER_YEARS")
}

/// rc144: the dungeons the Year 5-7 quests send a student into (world key, Year): each of a band that Year expects
/// (`dungeon_loot::band_requirement`). The tower and the tomb are on Isidora's trail.
pub const LATER_DUNGEONS: [(&str, u8); 3] = [("GobMine_Dungeon_07", 5), ("PercivalTower_Dungeon", 6), ("Pensieve_Tomb_1", 7)];

/// rc144: HL's assignments end at Year 4, so Years 5-7 had none of their own. Three a Year, each on what that Year
/// opens: its class spells and recipe, its beasts, a dungeon of its band, the Exchange. No class to attend: the study
/// note pays at the next lesson, and a graduate can still finish them. Paid as Years 1-4: an assignment 30 g a Year
/// (scaled with the other one-time quests), an errand house points and Floo Powder.
fn later_years(f: &WorldFacts) -> Vec<QuestDef> {
    if !later_years_on() {
        return vec![];
    }
    let spell = |s: &str, n: u32, text: &str| obj(Matcher::Spell { spell: Some(s.into()), target: Some(Target::Enemy) }, n, text);
    let rescue = |s: &str, text: &str| obj(Matcher::Capture { species: Some(s.into()) }, 1, text);
    let enter = |k: &str, text: &str| obj(Matcher::EnterDungeon { key: Some(k.into()) }, 1, text);
    let below = |family: Option<&str>, n: u32, text: &str| kill(family, Some(Area::Dungeon), n, text);
    let powder = |n| Reward::Item(shared::inventory::FLOO_POWDER_ID.into(), n);
    let mut v = vec![];
    let mut add = |id: &str, kind: QuestKind, giver: Option<&str>, year: u8, title: &str, desc: &str, objectives: Vec<ObjDef>, rewards: Vec<Reward>| {
        let mut q = quest(id, kind, Txt::en(title), Txt::en(desc));
        q.giver = giver.map(Into::into);
        q.min_year = year;
        q.ordered = objectives.iter().any(|o| matches!(o.matcher, Matcher::EnterDungeon { .. }));
        q.objectives = objectives;
        q.rewards = rewards;
        v.push(q);
    };
    let set = |subject: &str, year: u8| vec![Reward::StudyNote(subject.into()), Reward::HousePoints(10), Reward::Gold(30 * year as u32)];
    use QuestKind::{Assignment, Side};
    let [(mine, _), (tower, _), (tomb, _)] = LATER_DUNGEONS;
    add("asg_y5_hecat", Assignment, Some("Professor Hecat"), 5, "Professor Hecat's O.W.L. Practice", "Use this Year's curses where they count.", vec![spell("Bombarda", 3, "Cast Bombarda on 3 enemies"), spell("Petrificus", 3, "Cast Petrificus Totalus on 3 enemies")], set("Dada", 5));
    add("asg_y5_howin", Assignment, Some("Professor Howin"), 5, "Professor Howin's Rarest Beasts", "Poachers want the rarest beasts most. Get there first.", vec![rescue("Unicorn", "Rescue a Unicorn"), rescue("Thestral", "Rescue a Thestral")], set("Beasts", 5));
    add("side_y5_mine", Side, None, 5, "The Deep Mine", "Ranrok's loyalists still dig under the Highlands.", vec![enter(mine, "Enter the deep goblin mine"), below(Some("goblin"), 10, "Defeat 10 goblins in the mine")], vec![Reward::HousePoints(10), powder(3)]);
    add("asg_y6_ronen", Assignment, Some("Professor Ronen"), 6, "Professor Ronen's N.E.W.T. Charm", "Slow a foe and the fight is yours.", vec![spell("ArrestoMomentum", 3, "Cast Arresto Momentum on 3 enemies")], set("Charms", 6));
    add("asg_y6_sharp", Assignment, Some("Professor Sharp"), 6, "Professor Sharp's Unseen Brew", "Brew it yourself, then prove it works.", vec![obj(Matcher::Brew, 2, "Brew 2 potions"), obj(Matcher::Consume { items: vec!["InvisibilityPotion".into()] }, 1, "Field test an Invisibility Potion")], set("Potions", 6));
    add("side_y6_tower", Side, None, 6, "Rackham's Tower", "The Keepers' trail runs through Percival Rackham's tower.", vec![enter(tower, "Enter Percival Rackham's tower"), below(Some("spider"), 10, "Defeat 10 spiders in the tower")], vec![Reward::HousePoints(10), powder(3)]);
    add("asg_y7_hecat", Assignment, Some("Professor Hecat"), 7, "Professor Hecat's Last Lesson", "Dark wizards won't wait for your N.E.W.T.s.", vec![spell("Confringo", 5, "Cast Confringo on 5 enemies"), kill(Some("darkwizard"), None, 5, "Defeat 5 dark wizards")], set("Dada", 7));
    add("side_y7_exchange", Side, None, 7, "Market Hours", "Gather, then trade at the Gringotts Exchange.", vec![obj(Matcher::Harvest, 10, "Harvest 10 plants or ingredients"), visit(f, &crate::bank::BANKER_LOCATION.get(), "Visit the Gringotts Exchange")], vec![Reward::HousePoints(5)]);
    add("side_y7_tomb", Side, None, 7, "The Pensieve Tomb", "The Keepers left their memories under guard.", vec![enter(tomb, "Enter the first Pensieve tomb"), below(None, 5, "Defeat 5 of its guardians"), obj(Matcher::Chest { dungeon: Some(true) }, 1, "Loot its chest")], vec![Reward::HousePoints(15), Reward::Title("Seventh-Year".into())]);
    // As the errands: only quests whose places this world has.
    v.retain(|q| q.objectives.iter().all(|o| !matches!(&o.matcher, Matcher::Place(ids) if ids.iter().any(|i| !f.places.contains_key(i)))));
    v
}

/// Errands over HL's own location volumes and shops.
fn side(f: &WorldFacts) -> Vec<QuestDef> {
    let mut v = vec![];
    let mut q = quest("side_castle_towers", QuestKind::Side, Txt::en("Up the Towers"), Txt::en("Every first-year is dared to see the castle from its towers. The Astronomy Tower, the Bell Towers and the Clock Tower, all before term gets busy."));
    q.giver = Some("Nearly Headless Nick".into());
    q.objectives = vec![visit(f, "HOG_AstronomyTower", "Climb the Astronomy Tower"), visit(f, "HOG_BellTowers", "Find the Bell Towers"), visit(f, "HOG_ClockTower", "Find the Clock Tower")];
    q.rewards = vec![Reward::Gold(30), Reward::HousePoints(3)];
    v.push(q);
    let mut q = quest("side_castle_halls", QuestKind::Side, Txt::en("The Halls of Learning"), Txt::en("Know where to find a book, an owl and a trophy: the Library, the Owlery and the Trophy Room (where detentions are served)."));
    q.giver = Some("Nearly Headless Nick".into());
    q.prereq = vec!["starter_tour".into()];
    q.objectives = vec![visit(f, "HOG_Library", "Visit the Library"), visit(f, "HOG_Owlery", "Visit the Owlery"), visit(f, "HOG_TrophyRoom", "Visit the Trophy Room")];
    q.rewards = vec![Reward::Gold(30), Reward::HousePoints(3)];
    v.push(q);
    let mut q = quest("side_hogsmeade_high_street", QuestKind::Side, Txt::en("High Street Errands"), Txt::en("Hogsmeade's best-known shops: see Ollivanders, Honeydukes, the Three Broomsticks and Zonko's, and buy yourself something."));
    q.giver = Some("Madam Puddifoot".into());
    q.prereq = vec!["starter_hogsmeade".into()];
    q.objectives = vec![
        visit(f, "HM_Ollivanders", "Visit Ollivanders"),
        visit(f, "HM_Honeydukes", "Visit Honeydukes"),
        visit(f, "HM_ThreeBroomsticks", "Visit the Three Broomsticks"),
        visit(f, "HM_Zonkos", "Visit Zonko's Joke Shop"),
        obj(Matcher::Buy { area: None }, 1, "Buy something from a shopkeeper"),
    ];
    q.rewards = vec![Reward::Gold(60), Reward::HousePoints(5)];
    v.push(q);
    let mut q = quest("side_dogweed_supplies", QuestKind::Side, Txt::en("Supplies for Dogweed and Deathcap"), Txt::en("The herbology shop is always short of fresh ingredients. Gather some in the wild and stop by the shop."));
    q.giver = Some("Dogweed and Deathcap".into());
    q.prereq = vec!["starter_hogsmeade".into()];
    q.objectives = vec![obj(Matcher::Harvest, 6, "Harvest 6 plants or ingredients"), visit(f, "HM_DogweednDeathcap", "Stop by Dogweed and Deathcap")];
    q.rewards = vec![Reward::Gold(70)];
    v.push(q);
    let mut q = quest("side_brewer", QuestKind::Side, Txt::en("A Brewer's Start"), Txt::en("J. Pippin's Potions sells recipes and ingredients. Brew a potion at a Potion Station, then visit the shop."));
    q.giver = Some("J. Pippin".into());
    q.prereq = vec!["starter_hogsmeade".into()];
    q.objectives = vec![obj(Matcher::Brew, 1, "Brew a potion"), visit(f, "HM_JPippensPotions", "Visit J. Pippin's Potions")];
    q.rewards = vec![Reward::Gold(60), Reward::HousePoints(3)];
    v.push(q);
    let mut q = quest("side_graveyard_night", QuestKind::Side, Txt::en("Lights in the Graveyard"), Txt::en("They say Demiguise statues only show themselves by moonlight. Find one, at night."));
    q.giver = Some("Hogsmeade rumour".into());
    q.min_year = 2;
    q.objectives = vec![obj(Matcher::Collect { kind: Some("demiguise_statue".into()), area: None }, 1, "Collect a Demiguise statue (at night)")];
    q.rewards = vec![Reward::Gold(80), Reward::HousePoints(5)];
    v.push(q);
    let mut q = quest("side_merlin", QuestKind::Side, Txt::en("Merlin's Puzzles"), Txt::en("Stone circles and braziers across the Highlands are Merlin Trials. Solve one, together or alone."));
    q.prereq = vec!["starter_fight".into()];
    q.objectives = vec![obj(Matcher::TrialSolved, 1, "Solve a Merlin Trial")];
    q.rewards = vec![Reward::Gold(80), Reward::HousePoints(5)];
    v.push(q);
    let mut q = quest("side_beast_rescue", QuestKind::Side, Txt::en("Beast Rescue"), Txt::en("Poachers prey on the Highlands' beasts. Rescue two with your Nab-Sack."));
    q.min_year = 3;
    q.objectives = vec![obj(Matcher::Capture { species: None }, 2, "Rescue 2 beasts")];
    q.rewards = vec![Reward::Gold(100), Reward::HousePoints(5)];
    v.push(q);
    let mut q = quest("side_exams", QuestKind::Side, Txt::en("Exam Season"), Txt::en("Every Saturday morning the Great Hall becomes an exam hall. Earn enough Knowledge in your Year's subjects, then sit your end-of-year exam (open the timetable with [ and press 9 during the sitting)."));
    q.giver = Some("The Headmaster".into());
    q.prereq = vec!["starter_class".into()];
    q.objectives = vec![obj(Matcher::ExamPassed, 1, "Pass your end-of-year exam").at(place(f, "HOG_GreatHall"))];
    q.rewards = vec![Reward::HousePoints(10), Reward::Title("Promoted".into()), Reward::Gold(100)];
    v.push(q);
    // Keep only errands whose places this world has.
    v.retain(|q| q.objectives.iter().all(|o| !matches!(&o.matcher, Matcher::Place(ids) if ids.iter().any(|i| !f.places.contains_key(i)))));
    v
}

/// Repeatables: (daily pool, weekly pool, house board).
fn repeatables(f: &WorldFacts) -> (Vec<QuestDef>, Vec<String>, Vec<String>, Vec<String>) {
    let mut defs = vec![];
    let (mut d, mut w, mut h) = (vec![], vec![], vec![]);
    let mut add = |id: &str, kind: QuestKind, title: &str, desc: &str, year: u8, objs: Vec<ObjDef>, rewards: Vec<Reward>| {
        let mut q = quest(id, kind, Txt::en(title), Txt::en(desc));
        q.min_year = year;
        q.objectives = objs;
        q.rewards = rewards;
        q.auto = true;
        q.repeat = if kind == QuestKind::Daily { Repeat::Daily } else { Repeat::Weekly };
        match kind {
            QuestKind::Daily => d.push(id.to_owned()),
            QuestKind::Weekly => w.push(id.to_owned()),
            _ => h.push(id.to_owned()),
        }
        defs.push(q);
    };
    use QuestKind::{Daily, House, Weekly};
    let g = Reward::Gold;
    let hp = Reward::HousePoints;
    let powder = |n| Reward::Item(shared::inventory::FLOO_POWDER_ID.into(), n);
    add("daily_class", Daily, "Attend a Class", "The bell is ringing somewhere.", 1, vec![obj(Matcher::Attend { subject: None }, 1, "Attend any class")], vec![g(15), hp(2)]);
    add("daily_enemies", Daily, "Keep the Roads Safe", "Clear some of the trouble out of the Highlands.", 1, vec![kill(None, Some(Area::Overland), 5, "Defeat 5 enemies in the Highlands")], vec![g(25)]);
    add("daily_goblins", Daily, "Goblin Trouble", "Ranrok's loyalists have been seen near the roads.", 1, vec![kill(Some("goblin"), None, 3, "Defeat 3 goblins")], vec![g(30)]);
    add("daily_spiders", Daily, "Eight Legs Too Many", "Spiders have been creeping closer to the villages.", 1, vec![kill(Some("spider"), None, 3, "Defeat 3 spiders")], vec![g(30)]);
    add("daily_ashwinders", Daily, "Ashwinder Patrol", "Ashwinders and their dark wizard friends are about.", 2, vec![kill(Some("darkwizard"), None, 3, "Defeat 3 dark wizards (Ashwinders, poachers)")], vec![g(35)]);
    add("daily_page", Daily, "A Page Out of Place", "A Field Guide page has blown loose somewhere.", 1, vec![obj(Matcher::Collect { kind: Some("field_guide_page".into()), area: None }, 1, "Find a Field Guide page")], vec![g(20)]);
    add("daily_floo", Daily, "Mind the Ashes", "Use the Floo Network.", 1, vec![obj(Matcher::FlooTravel, 1, "Travel by Floo")], vec![powder(2)]);
    add("daily_harvest", Daily, "Ingredient Run", "Fresh ingredients for the potions cupboard.", 1, vec![obj(Matcher::Harvest, 3, "Harvest 3 plants or ingredients")], vec![g(20)]);
    add("daily_chest", Daily, "Treasure Seeker", "Old chests hide old Galleons.", 1, vec![obj(Matcher::Chest { dungeon: None }, 2, "Loot 2 chests")], vec![g(20)]);
    add("daily_duel", Daily, "Duelling Practice", "Win a duel against another student.", 1, vec![obj(Matcher::DuelWin, 1, "Win a duel")], vec![g(25), hp(2)]);
    add("daily_balloons", Daily, "Pop Practice", "Madam Kogawa's balloons float above the grounds.", 1, vec![obj(Matcher::Collect { kind: Some("balloon".into()), area: None }, 2, "Pop 2 balloons")], vec![g(20)]);
    add("daily_brew", Daily, "Bubbling Cauldron", "Brew a potion.", 1, vec![obj(Matcher::Brew, 1, "Brew a potion")], vec![g(25)]);
    add("weekly_classes", Weekly, "Diligent Student", "Attend five classes this week.", 1, vec![obj(Matcher::Attend { subject: None }, 5, "Attend 5 classes")], vec![g(80), hp(5)]);
    add("weekly_enemies", Weekly, "Defender of the Highlands", "Defeat twenty-five enemies this week.", 1, vec![kill(None, None, 25, "Defeat 25 enemies")], vec![g(120)]);
    add("weekly_dungeon", Weekly, "Delver", "Loot three dungeon chests this week.", 1, vec![obj(Matcher::Chest { dungeon: Some(true) }, 3, "Loot 3 dungeon chests")], vec![g(120)]);
    add("weekly_pages", Weekly, "Collector of Pages", "Find five Field Guide pages this week.", 1, vec![obj(Matcher::Collect { kind: Some("field_guide_page".into()), area: None }, 5, "Find 5 Field Guide pages")], vec![g(100)]);
    add("weekly_duels", Weekly, "Duelling Club Regular", "Win three duels this week.", 1, vec![obj(Matcher::DuelWin, 3, "Win 3 duels")], vec![g(100), hp(5)]);
    add("weekly_tasks", Weekly, "Task Master", "Finish five daily tasks this week.", 1, vec![obj(Matcher::QuestDone(Some(QuestKind::Daily)), 5, "Complete 5 daily tasks")], vec![g(100), hp(5)]);
    add("weekly_beasts", Weekly, "Beast Keeper", "Rescue two beasts this week.", 3, vec![obj(Matcher::Capture { species: None }, 2, "Rescue 2 beasts")], vec![g(120)]);
    add("house_ashwinders", House, "House Board: Ashwinder Hunt", "For the House Cup: drive the Ashwinders out of the Highlands.", 1, vec![kill(Some("ashwinder"), Some(Area::Overland), 10, "Defeat 10 Ashwinders in the Highlands")], vec![hp(15)]);
    add("house_classes", House, "House Board: Full Attendance", "For the House Cup: attend three classes.", 1, vec![obj(Matcher::Attend { subject: None }, 3, "Attend 3 classes")], vec![hp(10)]);
    add("house_pages", House, "House Board: Village Pages", "For the House Cup: find Field Guide pages in Hogsmeade.", 1, vec![obj(Matcher::Collect { kind: Some("field_guide_page".into()), area: Some(Area::Hogsmeade) }, 3, "Find 3 Field Guide pages in Hogsmeade").at(place(f, "HM_ThePlaza"))], vec![hp(15)]);
    add("house_duel", House, "House Board: Duellist", "For the House Cup: win a duel.", 1, vec![obj(Matcher::DuelWin, 1, "Win a duel")], vec![hp(10)]);
    add("house_trial", House, "House Board: Merlin's Due", "For the House Cup: solve a Merlin Trial.", 1, vec![obj(Matcher::TrialSolved, 1, "Solve a Merlin Trial")], vec![hp(15)]);
    add("house_tokens", House, "House Board: Keys to the Chest", "For the House Cup: catch a Daedalian Key and bring the token home.", 1, vec![obj(Matcher::KeyCaught, 1, "Catch a Daedalian Key"), obj(Matcher::TokenDeposit, 1, "Deposit a House Token")], vec![hp(15)]);
    add("house_goblins", House, "House Board: Goblin Raid", "For the House Cup: defeat goblins anywhere.", 1, vec![kill(Some("goblin"), None, 10, "Defeat 10 goblins")], vec![hp(15)]);
    // Castle requests: named staff want goods (`super::requests`; `quests.daily_requests` of them a day).
    for q in super::requests::defs(f) {
        d.push(q.id.clone());
        defs.push(q);
    }
    (defs, d, w, h)
}

/// HL challenge id → (counter, unavailable reason).
fn challenge_counter(id: &str) -> (&'static str, Option<&'static str>) {
    match id {
        "FGC_Defeat_Goblins" => ("kill:goblin", None),
        "FGC_Defeat_Spiders" => ("kill:spider", None),
        "FGC_Defeat_Trolls" => ("kill:troll", None),
        "FGC_Defeat_Wolves" => ("kill:wolf", None),
        "FGC_Defeat_Inferius" => ("kill:inferius", None),
        "FGC_Defeat_Dugbogs" => ("kill:dugbog", None),
        "FGC_Defeat_DarkWizards" => ("kill:darkwizard", None),
        "FGC_Defeat_NamedEnemies" => ("kill:named", None),
        "FGC_Complete_Merlin" => ("trial", None),
        "FGC_Find_Astronomy" => ("col:astronomy_table", None),
        "FGC_Pages_Hogwarts" => ("page:hogwarts", None),
        "FGC_Pages_Hogsmeade" => ("page:hogsmeade", None),
        "FGC_Pages_Overland" => ("page:overland", None),
        "FGC_Broom_Collect" => ("col:balloon", None),
        "FGC_Capture_Beasts" => ("capture", None),
        "FGC_Mission_Main" => ("quest:starter", None),
        "FGC_Mission_Side" => ("quest:side", None),
        "FGC_Mission_Homework" => ("quest:assignment", None),
        // Lore-loop §10 (owner gate Q1, `hotspots.enabled`): a collection with no combat effect.
        "FGC_Ancient_Magic" if super::hotspots::enabled() => (super::hotspots::COUNTER, None),
        "FGC_Ancient_Magic" => ("", Some("Ancient Magic hotspots aren't in this world yet")),
        "FGC_Breed_Beasts" => ("", Some("beast breeding isn't in this world yet")),
        "FGC_Broom_Landing" => ("", Some("landing platforms aren't in this world yet")),
        "FGC_Duel_Techniques" => ("", Some("HL's duel techniques aren't tracked yet")),
        "FGC_Hogwarts_Secrets" => ("", Some("Hogwarts Secrets aren't in this world yet")),
        // Economy Stage F: the Enchanted Loom (`economy::loom`; `OPENHL_LOOM=0` locks it again).
        // RC63: the Loom stands in the Room (`loom.require_room`), so a closed Room locks it too.
        "FGC_Increase_Gear_Stats" if crate::economy::loom::enabled() && (shared::ror::enabled() || !crate::economy::loom::REQUIRE_ROOM.get()) => ("gear_upgrade", None),
        // Loom-sink pass: the Loom at Gladrags (`loom.outside_room`) doesn't open the challenge: its tiers pay Galleons
        // in place of HL's trait recipes, and the Gladrags Loom makes no gold.
        "FGC_Increase_Gear_Stats" if crate::economy::loom::reachable() => ("", Some("opens with the Room of Requirement")),
        "FGC_Increase_Gear_Stats" => ("", Some("the Enchanted Loom is closed on this server")),
        _ => ("", Some("not tracked yet")),
    }
}

/// Titles for a challenge's final tier (ours; HL has no titles).
fn challenge_title(id: &str) -> Option<&'static str> {
    Some(match id {
        "FGC_Defeat_Goblins" => "Goblin Bane",
        "FGC_Defeat_Spiders" => "Spider Squasher",
        "FGC_Defeat_Trolls" => "Troll Toppler",
        "FGC_Defeat_Wolves" => "Wolfsbane",
        "FGC_Defeat_Inferius" => "Lightbringer",
        "FGC_Defeat_Dugbogs" => "Bog Walker",
        "FGC_Defeat_DarkWizards" => "Dark Wizard Hunter",
        "FGC_Defeat_NamedEnemies" => "Local Hero",
        "FGC_Complete_Merlin" => "Merlin's Heir",
        "FGC_Find_Astronomy" => "Stargazer",
        "FGC_Pages_Hogwarts" => "Castle Scholar",
        "FGC_Pages_Hogsmeade" => "Village Scholar",
        "FGC_Pages_Overland" => "Highland Scholar",
        "FGC_Broom_Collect" => "Ace Flyer",
        "FGC_Capture_Beasts" => "Beastwarden",
        "FGC_Mission_Homework" => "Teacher's Pet",
        _ => return None,
    })
}

/// HL's challenges from the game DB (`None`: no DB).
pub fn hl_challenges(db: &Path) -> anyhow::Result<Vec<ChallengeDef>> {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let gear: std::collections::HashSet<String> = c.prepare("SELECT GearID FROM GearItems")?.query_map([], |r| r.get::<_, String>(0))?.filter_map(Result::ok).collect();
    let mut out = vec![];
    let rows: Vec<(String, String)> = c.prepare("SELECT ChallengeID, AchievementCategory FROM AchievementChallenges ORDER BY AchievementCategory, ChallengeID")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(Result::ok).collect();
    for (id, category) in rows {
        let mut tiers = vec![];
        let mut st = c.prepare("SELECT a.AchievementID, COALESCE(c.Occurances, 0) FROM AchievementDefinition a LEFT JOIN AchievementCriteria c USING (AchievementID) WHERE a.AchievementID LIKE ?1 ORDER BY a.AchievementID")?;
        let prefix = format!("{id}_0");
        let mut defs: Vec<(String, u32)> = vec![];
        for row in st.query_map([format!("{prefix}%")], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u32)))? {
            let (a, n) = row?;
            if a.starts_with(prefix.as_str()) {
                defs.push((a, n));
            }
        }
        let n_tiers = defs.len();
        let mut last = 0;
        for (t, (aid, need)) in defs.into_iter().enumerate() {
            // HL's Astronomy tiers are "5 of each region" (`OneOfEach`): cumulative here.
            let need = if id == "FGC_Find_Astronomy" { 5 * (t as u32 + 1) } else { need.max(last + 1) };
            last = need;
            // Lore-loop §10: HL's only hotspot reward is a combat ability (dropped). The journal line, and the last
            // tier's title: no gold, items or house points.
            if id == super::hotspots::CHALLENGE {
                let rewards = if t + 1 == n_tiers { vec![Reward::Title(super::hotspots::TITLE.get())] } else { vec![] };
                tiers.push((need, Txt::hl(aid.clone(), challenge_fallback(&id)).with_n(need), rewards));
                continue;
            }
            let mut rewards = vec![];
            let mut rs = c.prepare("SELECT RewardType, RewardText, COALESCE(RewardInt, 1) FROM AchievementRewards WHERE AchievementID = ?1 AND RewardType != 'Lock'")?;
            for (kind, text, n) in rs.query_map([&aid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)))?.filter_map(Result::ok) {
                match (kind.as_str(), text) {
                    ("Item", Some(item)) if gear.contains(&item) => rewards.push(Reward::Item(item, n.max(1) as u32)),
                    // Recipes, abilities and other HL rewards we have no system for.
                    _ => rewards.push(Reward::Gold(challenge_gold(t as u32))),
                }
            }
            if rewards.is_empty() {
                rewards.push(Reward::Gold(challenge_gold(t as u32)));
            }
            // Economy Stage F (economy.md §1.3): a tier with no gear pays a material bundle too.
            if !rewards.iter().any(|r| matches!(r, Reward::Item(..))) {
                rewards.extend(challenge_bundle(t as u32).into_iter().map(|(i, n)| Reward::Item(i, n)));
            }
            rewards.push(Reward::HousePoints(2 + 2 * t as i32));
            if t + 1 == n_tiers
                && let Some(title) = challenge_title(&id)
            {
                rewards.push(Reward::Title(title.into()));
            }
            tiers.push((need, Txt::hl(aid.clone(), challenge_fallback(&id)).with_n(need), rewards));
        }
        if tiers.is_empty() {
            continue;
        }
        let (counter, unavailable) = challenge_counter(&id);
        out.push(ChallengeDef {
            title: Txt::hl(id.clone(), challenge_fallback(&id).replace(" ({0})", "").replace(" {0}", "")),
            desc: Txt::hl(format!("{id}_000_desc"), String::new()),
            id,
            counter: counter.into(),
            tiers,
            unavailable: unavailable.map(Into::into),
            category,
        });
    }
    Ok(out)
}

/// English for a challenge when the install's dictionary isn't loaded (HL's own wording shape).
fn challenge_fallback(id: &str) -> String {
    let s = id.strip_prefix("FGC_").unwrap_or(id).replace('_', " ");
    match id {
        "FGC_Defeat_Inferius" => "Defeat {0} Inferi".into(),
        "FGC_Defeat_NamedEnemies" => "Defeat {0} Infamous Foes".into(),
        "FGC_Complete_Merlin" => "Complete {0} Merlin Trials".into(),
        "FGC_Find_Astronomy" => "Complete {0} Astronomy Tables".into(),
        "FGC_Pages_Hogwarts" => "Find {0} Field Guide pages in Hogwarts".into(),
        "FGC_Pages_Hogsmeade" => "Find {0} Field Guide pages in Hogsmeade".into(),
        "FGC_Pages_Overland" => "Find {0} Field Guide pages in the Highlands".into(),
        "FGC_Broom_Collect" => "Pop {0} balloons on your broom".into(),
        "FGC_Capture_Beasts" => "Rescue {0} beasts".into(),
        "FGC_Mission_Main" => "Complete {0} main quests".into(),
        "FGC_Mission_Side" => "Complete {0} side quests".into(),
        "FGC_Mission_Homework" => "Complete {0} assignments".into(),
        "FGC_Ancient_Magic" => "Find {0} Ancient Magic hotspots".into(),
        _ if s.starts_with("Defeat ") => format!("Defeat {{0}} {}", s.trim_start_matches("Defeat ")),
        _ => format!("{s} ({{0}})"),
    }
}

fn collections(f: &WorldFacts, hl_enemies: u32, hl_beasts: u32) -> Vec<CollectionDef> {
    let n = |k: &str| f.collectibles.get(k).copied().unwrap_or(0);
    let col = |id: &str, title: Txt, desc: &str, counter: &str, total: u32, titles: [Option<&str>; 4]| CollectionDef {
        id: id.into(),
        title,
        desc: Txt::en(desc),
        counter: counter.into(),
        total,
        titles: titles.map(|t| t.map(Into::into)),
    };
    vec![
        col("col_pages", Txt::en("Field Guide Pages"), "Pages of the Field Guide, scattered through the castle, the village and the Highlands.", "col:field_guide_page", n("field_guide_page"), [None, Some("Archivist"), None, Some("Keeper of the Field Guide")]),
        col("col_moths", Txt::en("Moth Paintings"), "Paintings brought back to life by a moth.", "col:moth_painting", n("moth_painting"), [None, None, None, Some("Patron of the Arts")]),
        col("col_astronomy", Txt::en("Astronomy Tables"), "Star charts to align across the Highlands.", "col:astronomy_table", n("astronomy_table"), [None, None, None, Some("Astronomer")]),
        col("col_demiguise", Txt::en("Demiguise Statues"), "Moonlit statues, found only at night.", "col:demiguise_statue", n("demiguise_statue"), [None, Some("Moonwalker"), None, Some("Keeper of the Moon")]),
        col("col_balloons", Txt::en("Balloons"), "Balloon targets floating above the world.", "col:balloon", n("balloon"), [None, None, None, Some("Balloon Buster")]),
        col("col_trials", Txt::en("Merlin Trials"), "Merlin's puzzles across the Highlands.", "trial", f.trials, [None, None, None, Some("Merlin's Equal")]),
        col("col_keys", Txt::en("Daedalian Keys"), "Flying keys caught and returned to their cabinets.", "keys", 16, [None, None, None, Some("Keymaster")]),
        col("col_tokens", Txt::en("House Chest Tokens"), "House Tokens deposited in your house's chest.", "tokens", 16, [None, None, None, None]),
        col("col_floo", Txt::en("Floo Flames"), "Floo Flames discovered.", "uniq:seen:floo:", f.floo, [None, None, None, Some("Floo Master")]),
        col("col_dungeons", Txt::en("Dungeons Explored"), "Dungeons, caves and crypts entered.", "uniq:seen:dungeon:", f.dungeons, [None, None, None, Some("Delver of the Deep")]),
        col("col_enemies", Txt::en("Enemy Compendium"), "Every kind of foe defeated at least once (HL's Enemies collection).", "uniq:seen:enemy:", hl_enemies, [None, None, None, Some("Bestiarist")]),
        col("col_beasts", Txt::hl("collections_beasts", "Beasts"), "Every kind of beast rescued at least once.", "uniq:seen:beast:", hl_beasts, [None, None, None, Some("Magizoologist")]),
    ]
}

/// The whole catalog. `db`: the game DB (challenges and HL collection sizes), if any.
pub fn build(db: Option<&Path>, f: &WorldFacts) -> (Catalog, Vec<String>) {
    build_at(db, f, super::tuning::ONE_TIME_GOLD_SCALE.get())
}

/// [`build`] with the one-time quests' Galleons at `scale` (`quests.one_time_gold_scale`).
pub fn build_at(db: Option<&Path>, f: &WorldFacts, scale: f32) -> (Catalog, Vec<String>) {
    build_with(db, f, scale, super::tuning::REPEAT_GOLD_SCALE.get())
}

/// rc140: [`build_at`] with the daily, weekly and house tasks' Galleons at `repeat` (`quests.repeat_gold_scale`; the
/// econ sims scale the hand-written amounts, 1, themselves).
pub fn build_with(db: Option<&Path>, f: &WorldFacts, scale: f32, repeat: f32) -> (Catalog, Vec<String>) {
    let mut notes = vec![];
    let mut quests = starter(f);
    quests.extend(assignments(f));
    quests.extend(later_years(f));
    quests.extend(side(f));
    // rc123: the one-time quests' Galleons at `quests.one_time_gold_scale` (the journal shows what is paid).
    for q in &mut quests {
        for r in &mut q.rewards {
            if let Reward::Gold(g) = r {
                *g = scale_one_time(*g, scale);
            }
        }
        q.rewards.retain(|r| !matches!(r, Reward::Gold(0)));
    }
    let (mut rep, mut daily_pool, mut weekly_pool, mut house_pool) = repeatables(f);
    scale_gold(&mut rep, repeat);
    // rc80 (new-player walk w1: a new student's first day offered "Duelling Practice" and "Duelling Club Regular"):
    // since rc76 only a formal duel, both sides consenting, is a duel win, so a task that expires with the day or
    // week can't be done alone. The pools stop offering them; the duel goals stay where they wait (Hecat's Year 2
    // assignment, Duelling Hour, the Tuesday club).
    if solo_tasks() {
        let duel = |id: &String| quests.iter().chain(rep.iter()).any(|q| &q.id == id && q.objectives.iter().any(|o| matches!(o.matcher, Matcher::DuelWin)));
        for p in [&mut daily_pool, &mut weekly_pool, &mut house_pool] {
            p.retain(|id| !duel(id));
        }
    }
    quests.extend(rep);
    let (mut hl_enemies, mut hl_beasts) = (69, 13);
    let challenges = match db {
        Some(db) => {
            if let Ok(c) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) {
                let count = |cat: &str| c.query_row("SELECT COUNT(*) FROM CollectionItems WHERE CategoryID = ?1", [cat], |r| r.get::<_, i64>(0)).ok().map(|n| n as u32);
                hl_enemies = count("Enemies").unwrap_or(hl_enemies);
                hl_beasts = count("Beasts").unwrap_or(hl_beasts);
            }
            match hl_challenges(db) {
                Ok(c) => c,
                Err(e) => {
                    notes.push(format!("HL challenges unavailable ({e:#})"));
                    vec![]
                }
            }
        }
        None => {
            notes.push("no game DB: HL challenges off".into());
            vec![]
        }
    };
    let mut challenges = challenges;
    // Lore-loop §10: a world with none of HL's hotspots in reach keeps the challenge locked.
    if let Some(c) = challenges.iter_mut().find(|c| c.id == super::hotspots::CHALLENGE && c.unavailable.is_none())
        && f.hotspots == 0
    {
        c.unavailable = Some("no Ancient Magic hotspots in this world".into());
    }
    let collections = collections(f, hl_enemies, hl_beasts);
    // The castle's standing orders: every student who fits, every week (`super::requests::standing_defs`).
    let mut standing = vec![];
    for q in super::requests::standing_defs(f) {
        standing.push(q.id.clone());
        quests.push(q);
    }
    (Catalog { quests, challenges, collections, daily_pool, weekly_pool, house_pool, standing }, notes)
}

pub mod bundle_tuning {
    shared::tunables! {
        prefix = "quests";
        /// Economy Stage F (economy.md §1.3): the material bundle of an HL challenge tier with no gear
        /// reward, per tier (`|`-separated, the last repeats): `item:units+item:units` (HL ids; Moonstone
        /// and the Loom's by-products).
        #[prop()]
        pub static CHALLENGE_BUNDLE: String = "Moonstone:5|Moonstone:10+Mooncalf_Byproduct:1|Moonstone:15+Jobberknoll_Byproduct:1+Mooncalf_Byproduct:1|Moonstone:20+Diricawl_Byproduct:1+Fwooper_Byproduct:1".to_owned();
    }
}

/// Economy Stage F: an HL challenge tier's material bundle (`quests.challenge_bundle`; none with
/// `OPENHL_ECON_CHALLENGE_BUNDLE=0`).
pub fn challenge_bundle(tier: u32) -> Vec<(String, u32)> {
    if !shared::social::env_on("OPENHL_ECON_CHALLENGE_BUNDLE") {
        return vec![];
    }
    let s = bundle_tuning::CHALLENGE_BUNDLE.get();
    let tiers: Vec<&str> = s.split('|').map(str::trim).filter(|t| !t.is_empty()).collect();
    let Some(t) = tiers.get(tier as usize).or(tiers.last()) else { return vec![] };
    t.split('+').filter_map(|p| p.trim().split_once(':')).filter_map(|(i, n)| Some((i.trim().to_owned(), n.trim().parse::<u32>().ok().filter(|n| *n > 0)?))).collect()
}

/// The Galleons of `quests` at `scale` (`quests.repeat_gold_scale` for the daily, weekly and house tasks).
fn scale_gold(quests: &mut [QuestDef], scale: f32) {
    if scale == 1.0 {
        return;
    }
    for q in quests {
        for r in &mut q.rewards {
            if let Reward::Gold(g) = r {
                *g = scale_one_time(*g, scale);
            }
        }
        q.rewards.retain(|r| !matches!(r, Reward::Gold(0)));
    }
}

/// rc123: a one-time quest's `g` Galleons at `scale` (`quests.one_time_gold_scale`): rounded, at least 1 g when
/// `g` and `scale` are above 0.
pub fn scale_one_time(g: u32, scale: f32) -> u32 {
    if g == 0 || scale <= 0.0 { 0 } else { ((g as f32 * scale).round() as u32).max(1) }
}

/// [`scale_one_time`] at the property.
pub fn one_time(g: u32) -> u32 {
    scale_one_time(g, super::tuning::ONE_TIME_GOLD_SCALE.get())
}

/// Economy Stage A: an HL challenge tier's galleons (`quests.challenge_gold_per_tier` × (tier + 1);
/// 50 × (tier + 1) with `OPENHL_ECON_CHALLENGE_GOLD=0`).
pub fn challenge_gold(tier: u32) -> u32 {
    let per = if crate::economy::Switches::env().challenge_gold { super::tuning::CHALLENGE_GOLD_PER_TIER.get() } else { 50 };
    per * (tier + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> WorldFacts {
        let mut f = WorldFacts::default();
        for id in ["HOG_GreatHall", "HOG_HospitalWing", "HOG_Library", "HOG_Owlery", "HOG_TrophyRoom", "HOG_AstronomyTower", "HOG_BellTowers", "HOG_ClockTower", "HM_ThePlaza", "HOG_Boathouse"] {
            f.places.insert(id.into(), Vec3::ZERO);
        }
        f.collectibles.insert("field_guide_page".into(), 120);
        f
    }

    #[test]
    fn catalog_is_consistent() {
        let (c, _) = build(None, &facts());
        let ids: std::collections::HashSet<&str> = c.quests.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids.len(), c.quests.len(), "unique ids");
        for q in &c.quests {
            for p in &q.prereq {
                assert!(ids.contains(p.as_str()), "{} needs unknown {p}", q.id);
            }
            assert!(!q.objectives.is_empty(), "{}", q.id);
            // The two-track rule: nothing here pays XP or Knowledge directly.
            assert!(q.rewards.iter().all(|r| !r.label().to_lowercase().contains("xp")));
        }
        for p in c.daily_pool.iter().chain(&c.weekly_pool).chain(&c.house_pool) {
            assert!(ids.contains(p.as_str()));
        }
        assert_eq!(c.quests.iter().filter(|q| q.kind == QuestKind::Starter).count(), 7);
        // Guidance pass: + Sharp's Year 1 Wiggenweld assignment (`OPENHL_SHARP_Y1`).
        // rc144: + five Year 5-7 assignments (`OPENHL_LATER_YEARS`).
        assert_eq!(c.quests.iter().filter(|q| q.kind == QuestKind::Assignment).count(), 12 + sharp_year_one() as usize + 5 * later_years_on() as usize);
        // Errands at places this world lacks are dropped (no Hogsmeade shops in these facts).
        assert!(!ids.contains("side_hogsmeade_high_street"));
        assert!(ids.contains("side_castle_towers"));
    }

    /// First-hour pass: facts with the rooms the economy steps live in.
    fn loop_facts() -> WorldFacts {
        let mut f = facts();
        for id in ["HOG_Class_Potions".to_owned(), "HOG_Greenhouses".to_owned(), crate::bank::BANKER_LOCATION.get()] {
            f.places.insert(id, Vec3::ONE);
        }
        f
    }

    /// First-hour pass: the opening chain leads into the economy, one system a step, at its place, each line short;
    /// the gold is today's, the only new reward is the one seed the planting step needs; without the rooms (or with
    /// `OPENHL_STARTER_LOOP=0`) the chain is as before.
    #[test]
    fn starter_chain_leads_into_the_loop() {
        let gold = |q: &QuestDef| q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let (c, _) = build_at(None, &loop_facts(), 1.0);
        let q = |id: &str| c.quest(id).unwrap();
        let starter: Vec<u32> = c.quests.iter().filter(|q| q.kind == QuestKind::Starter).map(gold).collect();
        assert_eq!(starter, [20, 20, 0, 40, 50, 60, 50], "no new gold");
        let plain = build_at(None, &facts(), 1.0).0;
        if !starter_loop() {
            assert!(c.quests.iter().filter(|q| q.kind == QuestKind::Starter).all(|d| plain.quest(&d.id).is_some_and(|p| p.objectives.len() == d.objectives.len())));
            return;
        }
        assert!(q("starter_tour").rewards.contains(&Reward::Item(STARTER_SEED.into(), 1)));
        let items: Vec<&Reward> = c.quests.iter().filter(|q| q.kind == QuestKind::Starter).flat_map(|q| &q.rewards).filter(|r| matches!(r, Reward::Item(i, _) if i != shared::inventory::FLOO_POWDER_ID && !i.contains("_Legendary"))).collect();
        assert_eq!(items, [&Reward::Item(STARTER_SEED.into(), 1)], "one seed, nothing else new");
        assert!(matches!(q("starter_class").objectives[0].matcher, Matcher::Plant) && !q("starter_class").ordered, "plant while the bell is far off");
        let fight = q("starter_fight");
        let drop = fight.objectives.last().unwrap();
        assert!(fight.ordered && matches!(&drop.matcher, Matcher::HandIn { place, items } if place == "HOG_Class_Potions" && *items == super::super::STORES_ITEMS.get()) && drop.at.is_some(), "{drop:?}");
        let sell = q("starter_hogsmeade").objectives.last().unwrap();
        assert!(matches!(sell.matcher, Matcher::Trade) && sell.at.is_some());
        let dungeon = q("starter_dungeon");
        assert!(dungeon.ordered && matches!(dungeon.objectives[0].matcher, Matcher::Brew));
        for d in c.quests.iter().filter(|q| q.kind == QuestKind::Starter) {
            for o in &d.objectives {
                assert!(o.text.text().len() <= 56, "{}: one short line: {:?}", d.id, o.text.text());
            }
        }
        // A world without those rooms keeps the old steps there (never a step with nowhere to go).
        assert_eq!(plain.quest("starter_fight").unwrap().objectives.len(), 1);
        assert_eq!(plain.quest("starter_hogsmeade").unwrap().objectives.len(), 2);
    }

    /// First-hour pass: a Year 1 walks the whole chain on the events the world sends (planting, a fight drop handed in,
    /// an Exchange order, a brew), each step's quest completing and the next starting.
    #[test]
    fn a_year_one_walks_the_whole_chain() {
        if !starter_loop() {
            return;
        }
        let (c, _) = build(None, &loop_facts());
        let mut book = Book::default();
        let ctx = Ctx { year: 1, now: 1_760_000_000, character: 1, own_room: Some("HOG_GryffindorCommonRoom"), dungeon: None };
        let state = |b: &Book, id: &str| b.entries.get(id).map(|e| e.state);
        let stores = super::super::STORES_ITEMS.get()[0].clone();
        let steps: Vec<(&str, Vec<Ev>)> = vec![
            ("starter_tour", vec![Ev::Place("HOG_GreatHall".into()), Ev::Place("HOG_GryffindorCommonRoom".into()), Ev::Place("HOG_HospitalWing".into())]),
            ("starter_class", vec![Ev::Plant { item: STARTER_SEED.into() }, Ev::Attend { subject: "Herbology".into() }]),
            ("starter_floo", vec![Ev::FlooDiscover { name: "FT_HW_Greenhouses".into() }, Ev::FlooTravel { to: "FT_HW_GreatHall".into() }]),
            ("starter_fight", vec![Ev::HandIn { item: stores.clone(), qty: 1, place: "HOG_Class_Potions".into() }]),
        ];
        for (id, evs) in steps {
            book.refresh(&c, &ctx, &[]);
            assert_eq!(state(&book, id), Some(shared::quests::QuestState::Active), "{id} started");
            for ev in &evs {
                book.apply_to(&c, &ctx, ev, Some(id));
            }
            if id == "starter_fight" {
                // Ordered: the drop before the kills doesn't count; after them it does.
                assert_eq!(state(&book, id), Some(shared::quests::QuestState::Active));
                for _ in 0..3 {
                    book.apply(&c, &ctx, &Ev::Defeat { family: "spider".into(), enemy: "Spider".into(), named: false, area: Area::Overland });
                }
                book.apply_to(&c, &ctx, &evs[0], Some(id));
            }
            assert_eq!(state(&book, id), Some(shared::quests::QuestState::Completed), "{id}: {:?}", book.entries.get(id));
        }
        book.refresh(&c, &ctx, &[]);
        for ev in [Ev::Region { key: "hm".into(), area: Area::Hogsmeade }, Ev::Collect { kind: "field_guide_page".into(), area: Area::Hogsmeade }, Ev::Trade] {
            book.apply_to(&c, &ctx, &ev, Some("starter_hogsmeade"));
        }
        assert_eq!(state(&book, "starter_hogsmeade"), Some(shared::quests::QuestState::Completed));
        assert_eq!(state(&book, "starter_dungeon"), Some(shared::quests::QuestState::Active));
        for ev in [Ev::Brew { item: "WoundCleaning".into() }, Ev::EnterDungeon { key: "Castle_Dungeon_1".into() }, Ev::Chest { dungeon: true }] {
            book.apply_to(&c, &ctx, &ev, Some("starter_dungeon"));
        }
        assert_eq!(state(&book, "starter_dungeon"), Some(shared::quests::QuestState::Completed));
        book.refresh(&c, &ctx, &[]);
        assert_eq!(state(&book, "starter_keys"), Some(shared::quests::QuestState::Active), "the chain goes on as before");
    }

    /// rc144: the Year 5-7 quests (facts with the Exchange's counter, so none is dropped).
    fn later() -> Vec<QuestDef> {
        let mut f = facts();
        f.places.insert(crate::bank::BANKER_LOCATION.get(), Vec3::ZERO);
        build(None, &f).0.quests.into_iter().filter(|q| q.repeat == Repeat::Once && q.min_year >= 5).collect()
    }

    /// rc144: three one-time quests a Year for Years 5-7, of the existing kinds; each opens at its Year (and for a
    /// graduate), not before; none asks for a class (a graduate has none) or a partner (a duel); a dungeon is named and
    /// comes first.
    #[test]
    fn later_years_have_their_own_quests() {
        if !later_years_on() {
            assert!(later().is_empty());
            return;
        }
        let qs = later();
        let mut f = facts();
        f.places.insert(crate::bank::BANKER_LOCATION.get(), Vec3::ZERO);
        let (cat, _) = build(None, &f);
        for year in 5..=7u8 {
            let of: Vec<&QuestDef> = qs.iter().filter(|q| q.min_year == year).collect();
            assert_eq!(of.len(), 3, "Year {year}: {:?}", of.iter().map(|q| &q.id).collect::<Vec<_>>());
            assert!(of.iter().any(|q| q.kind == QuestKind::Assignment) && of.iter().any(|q| q.kind == QuestKind::Side), "Year {year}");
        }
        let book = Book::default();
        let ctx = |year| Ctx { year, now: 1_760_000_000, character: 1, own_room: None, dungeon: None };
        for q in &qs {
            assert!(!q.auto && q.prereq.is_empty() && !q.objectives.is_empty(), "{}", q.id);
            assert_eq!(book.lock_reason(&cat, q, &ctx(q.min_year - 1)), Some(format!("Year {} and above", q.min_year)), "{}", q.id);
            for y in q.min_year..=shared::school::MAX_YEAR {
                assert_eq!(book.lock_reason(&cat, q, &ctx(y)), None, "{} at Year {y}", q.id);
            }
            assert!(!q.objectives.iter().any(|o| matches!(o.matcher, Matcher::Attend { .. } | Matcher::DuelWin | Matcher::ExamPassed)), "{}", q.id);
            if let Some(i) = q.objectives.iter().position(|o| matches!(o.matcher, Matcher::EnterDungeon { .. })) {
                assert!(i == 0 && q.ordered && matches!(&q.objectives[0].matcher, Matcher::EnterDungeon { key: Some(_) }), "{}", q.id);
            }
            if q.kind == QuestKind::Assignment {
                assert!(q.giver.is_some() && q.rewards.iter().any(|r| matches!(r, Reward::StudyNote(_))), "{}", q.id);
            }
        }
        // Every named dungeon is in the list, of the band its Year expects, and not sealed.
        let cfg = crate::dungeon_loot::tuning::LOOT.get().0;
        let named: Vec<(&str, u8)> = qs.iter().flat_map(|q| q.objectives.iter().filter_map(move |o| if let Matcher::EnterDungeon { key: Some(k) } = &o.matcher { Some((k.as_str(), q.min_year)) } else { None })).collect();
        assert_eq!(named, LATER_DUNGEONS.to_vec());
        for (k, year) in named {
            let band = cfg.band_of(k);
            assert!(band >= 4 && crate::dungeon_loot::band_requirement(band).0 <= year, "{k}: T{band} for Year {year}");
            assert!(!shared::net::dungeon_sealed(k, k), "{k} is closed by dungeons.disabled");
        }
    }

    /// rc144: the rewards are Years 1-4's: an assignment pays a study note, 10 house points and 30 g a Year at
    /// `quests.one_time_gold_scale` (75 / 90 / 105 at 0.5); an errand pays no gold. Under 500 g for all nine.
    #[test]
    fn later_years_rewards_are_in_bounds() {
        if !later_years_on() {
            return;
        }
        let gold = |q: &QuestDef| q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let qs = later();
        for q in &qs {
            let hp: i32 = q.rewards.iter().map(|r| if let Reward::HousePoints(n) = r { *n } else { 0 }).sum();
            assert!((5..=15).contains(&hp), "{}: {hp} house points", q.id);
            match q.kind {
                QuestKind::Assignment => assert_eq!(gold(q), one_time(30 * q.min_year as u32), "{}", q.id),
                _ => assert_eq!(gold(q), 0, "{}", q.id),
            }
            for r in &q.rewards {
                if let Reward::Item(i, n) = r {
                    assert!(i == shared::inventory::FLOO_POWDER_ID && *n <= 3, "{}: {i} x{n}", q.id);
                }
            }
        }
        let total: u32 = qs.iter().map(gold).sum();
        assert!(total < 500, "{total} g");
        if super::super::tuning::ONE_TIME_GOLD_SCALE.get() == 0.5 {
            assert_eq!(total, 75 + 75 + 90 + 90 + 105);
        }
        assert!(build_at(None, &facts(), 0.0).0.quests.iter().filter(|q| q.min_year >= 5).all(|q| gold(q) == 0), "the one-time scale applies");
    }

    /// rc144: a named dungeon counts only that world (any case); unnamed, any.
    #[test]
    fn a_named_dungeon_counts_only_itself() {
        let named = Matcher::EnterDungeon { key: Some("Pensieve_Tomb_1".into()) };
        assert_eq!(named.hits(&Ev::EnterDungeon { key: "pensieve_tomb_1".into() }, None), 1);
        assert_eq!(named.hits(&Ev::EnterDungeon { key: "Pensieve_Tomb_2".into() }, None), 0);
        assert_eq!(Matcher::EnterDungeon { key: None }.hits(&Ev::EnterDungeon { key: "Castle_Dungeon_19".into() }, None), 1);
    }

    /// rc146: after entering the named dungeon, its kills and chest count there only (any case), not in another
    /// dungeon or the Overland; the starter chain's unnamed dungeon chest still counts in any dungeon.
    #[test]
    fn named_dungeon_steps_count_there_only() {
        if !later_years_on() || !super::super::model::named_dungeon_steps() {
            return;
        }
        let (cat, _) = build(None, &facts());
        let mut book = Book::default();
        let at = |dungeon| Ctx { year: 7, now: 1_760_000_000, character: 1, own_room: None, dungeon };
        let ids = ["side_y5_mine".to_owned(), "side_y7_tomb".to_owned(), "starter_dungeon".to_owned()];
        for id in &ids {
            assert!(cat.quest(id).is_some(), "{id}");
            book.entries.insert(id.clone(), Entry { def: id.clone(), state: shared::quests::QuestState::Active, ..Default::default() });
        }
        // First-hour pass: the starter's Wiggenweld is brewed first.
        let brewed = starter_loop() as usize;
        book.entries.get_mut("starter_dungeon").unwrap().counts = vec![1; brewed];
        let goblin = Ev::Defeat { family: "goblin".into(), enemy: "GoblinMelee".into(), named: false, area: Area::Dungeon };
        let guard = Ev::Defeat { family: "guardian".into(), enemy: "TombProtectorGruntMelee".into(), named: false, area: Area::Dungeon };
        let chest = Ev::Chest { dungeon: true };
        let counts = |b: &Book, id: &str| b.entries[id].counts.clone();
        book.apply(&cat, &at(Some("GobMine_Dungeon_07")), &Ev::EnterDungeon { key: "GobMine_Dungeon_07".into() });
        book.apply(&cat, &at(Some("Pensieve_Tomb_1")), &Ev::EnterDungeon { key: "Pensieve_Tomb_1".into() });
        // Elsewhere: nothing on the named quests.
        book.apply(&cat, &at(Some("GobMine_Dungeon_06")), &goblin);
        book.apply(&cat, &at(None), &goblin);
        book.apply(&cat, &at(Some("Cav_Dungeon_03")), &guard);
        book.apply(&cat, &at(Some("Cav_Dungeon_03")), &chest);
        assert_eq!(counts(&book, "side_y5_mine"), vec![1, 0]);
        assert_eq!(counts(&book, "side_y7_tomb"), vec![1, 0, 0]);
        assert_eq!(counts(&book, "starter_dungeon")[brewed..], [1, 1], "an unnamed dungeon's chest counts anywhere");
        // Inside the named one: they count.
        book.apply(&cat, &at(Some("gobmine_dungeon_07")), &goblin);
        for _ in 0..5 {
            book.apply(&cat, &at(Some("Pensieve_Tomb_1")), &guard);
        }
        book.apply(&cat, &at(Some("Pensieve_Tomb_1")), &chest);
        assert_eq!(counts(&book, "side_y5_mine"), vec![1, 1]);
        assert_eq!(counts(&book, "side_y7_tomb"), vec![1, 5, 1]);
        assert_eq!(book.entries["side_y7_tomb"].state, shared::quests::QuestState::Completed);
    }

    /// rc144: each professor who sets Year 5-7 work is an HL character (their classroom spot `<Name>HOG_Class_*` in HL's
    /// `Locations`), and the Exchange's counter is an HL place. Skips without the HL data.
    #[test]
    fn later_years_givers_are_hl_professors() {
        let Some(db) = shared::paths::openhl_home().and_then(|h| std::fs::read_dir(h.join("cache")).ok()?.flatten().map(|e| e.path().join("PhoenixGameData.sqlite")).find(|p| p.is_file())) else {
            println!("later_years_givers_are_hl_professors: no HL data on this machine; skipped");
            return;
        };
        let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let hl = |giver: &str| match giver {
            "Professor Hecat" => "DinahHecatHOG_Class_",
            "Professor Howin" => "BaiHowinHOG_Class_",
            "Professor Ronen" => "AbrahamRonenHOG_Class_",
            "Professor Sharp" => "AesopSharpHOG_Class_",
            g => panic!("{g}: not mapped"),
        };
        for q in later().iter().filter(|q| q.giver.is_some()) {
            let id = hl(q.giver.as_deref().unwrap());
            let n: i64 = c.query_row("SELECT COUNT(*) FROM Locations WHERE substr(LocationID, 1, length(?1)) = ?1", [id], |r| r.get(0)).unwrap();
            assert!(n >= 1, "{}: no {id}*", q.id);
        }
        let n: i64 = c.query_row("SELECT COUNT(*) FROM Locations WHERE LocationID = ?1", [crate::bank::BANKER_LOCATION.get()], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "the Exchange's counter");
    }

    #[test]
    fn every_year_has_enough_repeatables() {
        let (c, _) = build(None, &facts());
        for year in 1..=7u8 {
            let fit = |p: &[String]| p.iter().filter(|i| c.quest(i).is_some_and(|q| q.min_year <= year)).count();
            assert!(fit(&c.daily_pool) >= 3 && fit(&c.weekly_pool) >= 2 && fit(&c.house_pool) >= 3, "year {year}");
        }
    }

    /// rc80: no expiring task needs a consenting duel partner (the duel quests themselves stay in the catalog).
    #[test]
    fn repeatable_pools_are_solo() {
        let (c, _) = build(None, &facts());
        if !solo_tasks() {
            return;
        }
        for id in c.daily_pool.iter().chain(&c.weekly_pool).chain(&c.house_pool) {
            assert!(!c.quest(id).unwrap().objectives.iter().any(|o| matches!(o.matcher, Matcher::DuelWin)), "{id}");
        }
        assert!(c.quest("daily_duel").is_some(), "an active instance from before still resolves");
    }

    /// Against the real game DB when present (skipped otherwise): HL's 24 challenges with tiers.
    #[test]
    fn hl_challenges_from_the_game_db() {
        let db = std::path::PathBuf::from(r"C:\Program Files\E\HogwartsLegacyCreatorKit\PhoenixGame\Content\SQLiteDB\PhoenixGameData.sqlite");
        if !db.is_file() {
            return;
        }
        let c = hl_challenges(&db).unwrap();
        assert_eq!(c.len(), 24);
        let gob = c.iter().find(|c| c.id == "FGC_Defeat_Goblins").unwrap();
        assert_eq!(gob.tiers.iter().map(|t| t.0).collect::<Vec<_>>(), vec![30, 60, 100]);
        assert_eq!(gob.tiers[0].1.key, "FGC_Defeat_Goblins_000");
        assert!(c.iter().filter(|c| c.unavailable.is_none()).count() >= 18);
        let pages = c.iter().find(|c| c.id == "FGC_Pages_Hogwarts").unwrap();
        assert!(matches!(&pages.tiers[0].2[0], Reward::Item(i, 1) if i == "Face_011_Legendary"));
        // Economy Stage F: the Loom unlocks HL's gear challenge; gearless tiers pay a material bundle.
        // RC63: the Loom stands in the Room, so the challenge is open only while the Room is (`ror.enabled`,
        // default off) or the Loom works anywhere (`loom.require_room` false).
        let gear = c.iter().find(|c| c.id == "FGC_Increase_Gear_Stats").unwrap();
        let loom_open = crate::economy::loom::enabled() && (shared::ror::enabled() || !crate::economy::loom::REQUIRE_ROOM.get());
        assert_eq!((gear.counter.as_str(), gear.unavailable.is_none()), if loom_open { ("gear_upgrade", true) } else { ("", false) });
        let why = if crate::economy::loom::reachable() { "opens with the Room of Requirement" } else { "the Enchanted Loom is closed on this server" };
        assert!(loom_open || gear.unavailable.as_deref() == Some(why));
        assert!(c.iter().flat_map(|c| c.tiers.iter()).any(|t| t.2.iter().any(|r| matches!(r, Reward::Item(i, _) if i == "Moonstone"))));
        assert!(!pages.tiers[0].2.iter().any(|r| matches!(r, Reward::Item(i, _) if i == "Moonstone")), "a gear tier keeps its gear only");
    }

    #[test]
    fn challenge_bundles() {
        assert_eq!(challenge_bundle(0), vec![("Moonstone".to_owned(), 5)]);
        assert_eq!(challenge_bundle(1), vec![("Moonstone".to_owned(), 10), ("Mooncalf_Byproduct".to_owned(), 1)]);
        assert_eq!(challenge_bundle(9), challenge_bundle(3), "the last tier repeats");
    }

    /// rc123 (`quests.one_time_gold_scale`): 1 pays the hand-written amounts, 0.5 (the default since rc124) halves
    /// the starter chain, side errands and assignments (rounded, at least 1 g), and the repeatables are untouched.
    #[test]
    fn repeat_gold_scale() {
        let gold = |q: &QuestDef| q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let (rep, ..) = repeatables(&facts());
        let (mut same, mut half, mut none) = (rep.clone(), rep.clone(), rep.clone());
        scale_gold(&mut same, 1.0);
        scale_gold(&mut half, 0.5);
        scale_gold(&mut none, 0.0);
        assert!(rep.iter().any(|q| gold(q) > 0));
        for (((a, b), h), z) in rep.iter().zip(&same).zip(&half).zip(&none) {
            assert_eq!(a.rewards, b.rewards, "{}: 1 changes nothing", a.id);
            assert_eq!(gold(h), scale_one_time(gold(a), 0.5), "{}", a.id);
            assert!(!z.rewards.iter().any(|r| matches!(r, Reward::Gold(_))), "{}: no 0 Galleons line", a.id);
            assert_eq!(z.rewards.len() + (gold(a) > 0) as usize, a.rewards.len(), "{}: points and items stay", a.id);
        }
    }

    #[test]
    fn one_time_gold_scale() {
        let gold = |q: &QuestDef| q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>();
        let one_time = |q: &QuestDef| matches!(q.kind, QuestKind::Starter | QuestKind::Side | QuestKind::Assignment);
        let (default, _) = build(None, &facts());
        let (one, _) = build_at(None, &facts(), 1.0);
        let (half, _) = build_at(None, &facts(), 0.5);
        let (none, _) = build_at(None, &facts(), 0.0);
        let starter: Vec<u32> = one.quests.iter().filter(|q| q.kind == QuestKind::Starter).map(gold).collect();
        assert_eq!(starter, [20, 20, 0, 40, 50, 60, 50], "today's starter chain");
        assert_eq!(gold(one.quest("side_castle_towers").unwrap()), 30);
        assert_eq!(gold(one.quest("asg_ZSR_01").unwrap()), 30);
        assert_eq!(gold(one.quest("asg_ZZE_01").unwrap()), 60, "Year 2: 30 a Year");
        for ((a, b), (h, z)) in default.quests.iter().zip(&one.quests).zip(half.quests.iter().zip(&none.quests)) {
            assert_eq!(a.rewards, h.rewards, "{}: the default is 0.5", a.id);
            let g = gold(b);
            if one_time(b) {
                assert_eq!(gold(h), if g == 0 { 0 } else { ((g as f32 / 2.0).round() as u32).max(1) }, "{}", b.id);
                assert_eq!(gold(z), 0, "{}", b.id);
                assert!(!z.rewards.iter().any(|r| matches!(r, Reward::Gold(_))), "{}: no 0 Galleons line", b.id);
                assert_eq!(z.rewards.len() + (g > 0) as usize, b.rewards.len(), "{}: the rest stays", b.id);
            } else {
                assert_eq!((&h.rewards, &z.rewards), (&b.rewards, &b.rewards), "{}: dailies, weeklies, the house board", b.id);
            }
        }
        assert_eq!(gold(half.quest("starter_hogsmeade").unwrap()), 20);
        assert_eq!((scale_one_time(25, 0.5), scale_one_time(25, 0.33), scale_one_time(1, 0.25), scale_one_time(0, 2.0)), (13, 8, 1, 0));
    }
}
