//! rc100: lesson practicals done with the real station systems (docs/design/progression.md §2.2
//! "Lesson activities"; the step lines and stations are `shared::school::practical`, carried in the
//! existing `ActivityView::Stub` name, so protocol 003b is unchanged).
//!
//! **Herbology** (the template): when the lesson's practical starts, each student gets the class
//! seed for their Year (`class_seed`) to pot at one of the Greenhouse potting tables in the
//! classroom. The seed is the class's, never an inventory item: nothing to sell, bank, trade or
//! post. Potting it puts a class pot (`pot:<table>:class`, job kind [`CLASS_KIND`]) on the table
//! beside the student's own three, grown on the lesson's clock ([`GROW_S`], at most a third of the
//! activity); harvesting it hands the crop to the class (no item, no gold, no craft skill, nothing
//! stored). The score (potted [`POT_SHARE`], harvested in [`HARVEST_WINDOW_S`] the rest, a late
//! harvest half the rest) is the activity's, so it pays Knowledge through the lesson's one
//! transaction, once per lesson. No table in the room: the old attendance-only stub.
//!
//! **Potions** (rc101, the same shape): the Year's class potion (`class_potion`: the recipe the
//! Year teaches) is brewed at one of the potion stations in the Potions classroom with the class's
//! ingredients (never an inventory item; no recipe card needed: the class teaches it). Brewing puts
//! a class brew (`brew:<station>:class`, kind [`CLASS_KIND`]) on the station beside the student's
//! own cauldron, on HL's own brewing time capped by [`BREW_S`] and a third of the activity; bottling
//! it hands the potion to the class (no item, gold, skill or store row). Score: brewed
//! [`BREW_SHARE`], bottled within [`BOTTLE_WINDOW_S`] the rest, late half the rest. No station in
//! the room: the lesson falls back to the cauldron steps on the lesson panel (`lessons::potion_act`).
//!
//! Escapes: `practicals.herbology` false or `OPENHL_HERBOLOGY_PRACTICAL=0`; `practicals.potions`
//! false or `OPENHL_POTIONS_PRACTICAL=0`.

use std::collections::HashMap;

use bevy::prelude::*;
use shared::{
    gathering::GatherAction,
    school::practical::{CLASS_POT, Practical, PracticalStep, class_item},
};

use crate::{
    gathering::{CraftCatalog, Crafting, Done},
    inventory::Inventory,
    store::JobRow,
};

/// This module's tunables as `practicals.*` properties (docs/properties/practicals.md).
pub mod tuning {
    shared::tunables! {
        prefix = "practicals";
        /// rc100: Herbology lessons' practical is real growing work: the class seed potted, grown and harvested at a Greenhouse potting table (false: the attendance-only stub).
        #[prop()]
        pub static HERBOLOGY: bool = true;
        /// The class seed grows this long in a practical (capped at a third of the activity).
        #[prop(unit = "s", min = 1.0)]
        pub static GROW_S: f32 = 45.0;
        /// A class pot harvested within this long of being ready is on time (full marks).
        #[prop(unit = "s", min = 0.0)]
        pub static HARVEST_WINDOW_S: f32 = 45.0;
        /// The share of the practical's score potting earns; the harvest earns the rest (a late one half of it).
        #[prop(min = 0.0, max = 1.0)]
        pub static POT_SHARE: f32 = 0.4;
        /// With no station of the practical's kind inside the classroom's volume, the nearest one at most this far outside it serves the practical (HL's one Greenhouse table stands 1.84 m outside `HOG_Greenhouses`).
        #[prop(unit = "m", min = 0.0)]
        pub static TABLE_REACH_M: f32 = 3.0;
        /// rc101: Potions lessons' practical is real brewing: the Year's class potion brewed and bottled at a potion station in the classroom with the class's ingredients (false: the cauldron steps on the lesson panel).
        #[prop()]
        pub static POTIONS: bool = true;
        /// The class potion brews HL's own time, at most this long (and at most a third of the activity).
        #[prop(unit = "s", min = 1.0)]
        pub static BREW_S: f32 = 45.0;
        /// A class brew bottled within this long of being ready is on time (full marks).
        #[prop(unit = "s", min = 0.0)]
        pub static BOTTLE_WINDOW_S: f32 = 45.0;
        /// The share of the Potions practical's score starting the brew earns; bottling earns the rest (a late one half of it).
        #[prop(min = 0.0, max = 1.0)]
        pub static BREW_SHARE: f32 = 0.4;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// A class job's kind (never persisted, never harvested by `plots::harvest` or collected by the brewing path).
pub const CLASS_KIND: &str = "class";

/// Is Herbology's practical on (the property and its escape)?
pub fn herbology_on() -> bool {
    HERBOLOGY.get() && shared::social::env_on("OPENHL_HERBOLOGY_PRACTICAL")
}

/// rc101: is Potions' practical on (the property and its escape)?
pub fn potions_on() -> bool {
    POTIONS.get() && shared::social::env_on("OPENHL_POTIONS_PRACTICAL")
}

/// A class pot's job slot on `table`.
pub fn class_slot(table: u64) -> String {
    format!("pot:{table}:{CLASS_POT}")
}

/// rc101: a class brew's job slot on a potion `station`.
pub fn class_brew_slot(station: u64) -> String {
    format!("brew:{station}:{CLASS_POT}")
}

/// One student's practical (Herbology or Potions).
#[derive(Clone, Debug, PartialEq)]
pub struct ClassRun {
    pub practical: Practical,
    pub session: u32,
    /// The class's seed (Herbology) or potion (Potions), HL ids.
    pub item: String,
    /// What it makes (the plant's HL product, the potion) and how many.
    pub product: String,
    pub yield_qty: u32,
    /// How long the work takes once started (growing / brewing).
    pub work_s: i64,
    pub window_s: i64,
    /// The stations that count (in the classroom, or the nearest within [`TABLE_REACH_M`] of it).
    pub tables: Vec<u64>,
    /// Where they stand: during the practical, a student working at one is in the room.
    pub spots: Vec<Vec3>,
    /// Potions: the ingredients brewing it yourself takes (a student carrying them may brew their own elsewhere).
    pub own_needs: Vec<(String, u32)>,
    /// (station, Unix second) started (potted / brewed).
    pub started: Option<(u64, i64)>,
    pub ready_at: i64,
    /// Finished (harvested / bottled).
    pub finished: Option<i64>,
    /// The "ready" notice went out.
    pub told_ready: bool,
}

impl ClassRun {
    pub fn step(&self, now: i64) -> PracticalStep {
        match (self.started, self.finished) {
            (None, _) => PracticalStep::Start,
            (Some(_), Some(_)) => PracticalStep::Done,
            _ if now >= self.ready_at => PracticalStep::Finish,
            _ => PracticalStep::Wait,
        }
    }

    /// Is a student standing here at one of the practical's stations (in the room for the lesson)?
    pub fn at_table(&self, feet: Vec3) -> bool {
        self.spots.iter().any(|p| p.distance(feet) <= shared::gathering::REACH_M + 2.0)
    }

    pub fn line(&self, now: i64) -> &'static str {
        self.practical.line(self.step(now))
    }

    /// The job slot of this run's class job on `station`.
    pub fn slot(&self, station: u64) -> String {
        match self.practical {
            Practical::Herbology => class_slot(station),
            Practical::Potions => class_brew_slot(station),
        }
    }

    /// The activity's score (0..1).
    pub fn score(&self) -> f32 {
        let share = match self.practical {
            Practical::Herbology => POT_SHARE.get(),
            Practical::Potions => BREW_SHARE.get(),
        }
        .clamp(0.0, 1.0);
        match (self.started, self.finished) {
            (None, _) => 0.0,
            (Some(_), None) => share,
            (Some(_), Some(t)) if t <= self.ready_at + self.window_s => 1.0,
            (Some(_), Some(_)) => share + (1.0 - share) * 0.5,
        }
    }
}

/// The open practicals, by student (lessons open and close them; gathering's requests work them).
#[derive(Resource, Default)]
pub struct ClassWork {
    pub runs: HashMap<Entity, ClassRun>,
}

/// A student's practical `p` for a lesson of `year` whose activity runs `activity_secs`, at `tables` (`None`: no
/// station in the room, or the class item isn't in the catalog).
pub fn open(p: Practical, cat: &CraftCatalog, session: u32, year: u8, activity_secs: f32, tables: Vec<(u64, Vec3)>) -> Option<ClassRun> {
    if tables.is_empty() {
        return None;
    }
    let item = class_item(p, year, session);
    let cap = activity_secs / 3.0;
    let (product, yield_qty, work_s, window_s, own_needs) = match p {
        Practical::Herbology => {
            let pl = cat.seeds.get(item).and_then(|s| cat.plants.get(s))?;
            (pl.product.clone(), pl.yield_planted.max(1), GROW_S.get().min(cap), HARVEST_WINDOW_S.get(), vec![])
        }
        Practical::Potions => {
            let row = cat.potions.get(item)?;
            (row.id.clone(), row.yield_qty.max(1), (row.brew_s as f32).min(BREW_S.get()).min(cap), BOTTLE_WINDOW_S.get(), row.ingredients.clone())
        }
    };
    Some(ClassRun {
        practical: p,
        session,
        item: item.to_owned(),
        product,
        yield_qty,
        work_s: work_s.max(1.0).round() as i64,
        window_s: window_s.max(0.0).round() as i64,
        spots: tables.iter().map(|t| t.1).collect(),
        tables: tables.into_iter().map(|t| t.0).collect(),
        own_needs,
        started: None,
        ready_at: 0,
        finished: None,
        told_ready: false,
    })
}

/// Herbology's run (the rc100 entry point).
pub fn open_herb(cat: &CraftCatalog, session: u32, year: u8, activity_secs: f32, tables: Vec<(u64, Vec3)>) -> Option<ClassRun> {
    open(Practical::Herbology, cat, session, year, activity_secs, tables)
}

/// The stations a classroom's practical uses: those inside its volume (`in_room`: the station position is in the
/// volume with a 1 m margin), else the nearest whose `outside` distance (how far beyond the volume, metres) is at most
/// [`TABLE_REACH_M`].
pub fn pick_tables(stations: impl Iterator<Item = (u64, Vec3)>, in_room: impl Fn(Vec3, f32) -> bool, center: Vec3) -> Vec<(u64, Vec3)> {
    let all: Vec<(u64, Vec3)> = stations.collect();
    let inside: Vec<(u64, Vec3)> = all.iter().copied().filter(|(_, p)| in_room(*p, 1.0)).collect();
    if !inside.is_empty() {
        return inside;
    }
    all.into_iter().filter(|(_, p)| in_room(*p, TABLE_REACH_M.get())).min_by(|a, b| a.1.distance(center).total_cmp(&b.1.distance(center))).into_iter().collect()
}

/// Gathering's hook: a station request from a student in a practical. `Some` = the class's work, answered here (the
/// request touches no inventory, gold or store); `None` = the student's own growing / brewing, as always. `near`: the
/// station is of the request's kind and in reach (`None`: not one).
pub(crate) fn intercept(work: &mut ClassWork, e: Entity, action: &GatherAction, near: Option<bool>, c: &mut Crafting, inv: &Inventory, now: i64) -> Option<Result<Done, String>> {
    let run = work.runs.get_mut(&e)?;
    let (station, start) = match (run.practical, action) {
        (Practical::Herbology, GatherAction::Plant { station, seed }) if *seed == run.item => (*station, true),
        (Practical::Herbology, GatherAction::HarvestPlant { station }) => (*station, false),
        (Practical::Potions, GatherAction::Brew { station, potion }) if *potion == run.item => (*station, true),
        (Practical::Potions, GatherAction::Collect { station }) => (*station, false),
        _ => return None,
    };
    let herb = run.practical == Practical::Herbology;
    if start {
        if run.started.is_some() {
            return None;
        }
        if !run.tables.contains(&station) {
            // Their own seed / ingredients still work anywhere.
            let own = if herb { inv.qty(&run.item) > 0 } else { run.own_needs.iter().all(|(i, q)| inv.qty(i) >= *q) };
            return (!own).then(|| Err(if herb { "pot the class seed at a potting table in the classroom" } else { "brew the class potion at a potion station in the classroom" }.into()));
        }
        if near != Some(true) {
            return Some(Err(if herb { "too far from the potting table" } else { "too far from the potion station" }.into()));
        }
        let slot = run.slot(station);
        let job = JobRow { slot: slot.clone(), kind: CLASS_KIND.into(), item: run.product.clone(), qty: run.yield_qty, started: now, ready_at: now + run.work_s, left: 0, fertilised: false };
        c.jobs.insert(slot, job);
        c.mark_dirty();
        run.started = Some((station, now));
        run.ready_at = now + run.work_s;
        let text = if herb { format!("potted the class {} ({} s to grow)", run.item, run.work_s) } else { format!("brewing the class {} ({} s)", run.item, run.work_s) };
        let action = if herb { "plant" } else { "brew" };
        return Some(Ok(Done::new(action, text, vec![], vec![], vec![], action)));
    }
    if run.finished.is_some() || run.started.is_none_or(|(t, _)| t != station) {
        return None;
    }
    if now >= run.ready_at {
        c.jobs.remove(&run.slot(station));
        c.mark_dirty();
        run.finished = Some(now);
        let late = if now > run.ready_at + run.window_s { " (late)" } else { "" };
        return Some(Ok(if herb {
            Done::new("harvestplant", format!("harvested {} x {} for the class{late}", run.yield_qty, run.product), vec![], vec![], vec![], "harvest_plant")
        } else {
            Done::new("collect", format!("bottled {} x {} for the class{late}", run.yield_qty, run.product), vec![], vec![], vec![], "brew_collect")
        }));
    }
    // Not ready: their own finished pot / brew on this station still comes out.
    let (pot, brew) = (format!("pot:{station}:"), format!("brew:{station}"));
    let on_station = |k: &String| if herb { k.starts_with(&pot) } else { *k == brew || k.strip_prefix(&brew).is_some_and(|r| r.starts_with(':')) };
    let own_ready = c.jobs.iter().any(|(k, j)| on_station(k) && j.kind != CLASS_KIND && j.ready_at <= now);
    (!own_ready).then(|| Err(format!("{} yet ({} s left)", if herb { "not grown" } else { "not brewed" }, run.ready_at - now)))
}

/// Class jobs whose practical is over (finished, left, disconnected) are cleared from the station.
pub fn tidy(time: Res<Time<Real>>, mut next: Local<f32>, work: Res<ClassWork>, mut q: Query<(Entity, &mut Crafting)>) {
    let now = time.elapsed_secs();
    if !work.is_changed() && now < *next {
        return;
    }
    *next = now + 2.0;
    for (e, mut c) in &mut q {
        let keep = work.runs.get(&e).and_then(|r| r.started.filter(|_| r.finished.is_none()).map(|(t, _)| r.slot(t)));
        let stale: Vec<String> = c.jobs.iter().filter(|(k, j)| j.kind == CLASS_KIND && keep.as_deref() != Some(k.as_str())).map(|(k, _)| k.clone()).collect();
        if stale.is_empty() {
            continue;
        }
        for k in stale {
            c.jobs.remove(&k);
        }
        c.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gathering::PlantRow;

    fn cat() -> CraftCatalog {
        let mut cat = CraftCatalog::default();
        cat.plants.insert("Dittany".into(), PlantRow { id: "Dittany".into(), product: "Dittany_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
        cat.seeds.insert("Dittany_Seed".into(), "Dittany".into());
        cat
    }

    const TABLE: u64 = 42;

    fn open(work: &mut ClassWork, e: Entity) {
        let run = open_herb(&cat(), 3, 1, 265.0, vec![(TABLE, Vec3::ZERO)]).expect("a Year 1 class seed: Dittany");
        assert_eq!((run.item.as_str(), run.work_s), ("Dittany_Seed", 45));
        work.runs.insert(e, run);
    }

    /// A new student with no seeds and no gold pots the class seed, it grows on the lesson's clock,
    /// the harvest goes to the class: their inventory and purse never change, nothing is stored.
    #[test]
    fn a_seedless_student_does_the_practical_and_nothing_reaches_their_purse() {
        let (mut work, e) = (ClassWork::default(), Entity::from_bits(7));
        open(&mut work, e);
        let mut c = Crafting::default();
        let inv = Inventory::default();
        let before = (inv.money, inv.items.clone());
        let plant = GatherAction::Plant { station: TABLE, seed: "Dittany_Seed".into() };
        assert_eq!(intercept(&mut work, e, &plant, Some(false), &mut c, &inv, 1_000).unwrap().unwrap_err(), "too far from the potting table");
        let done = intercept(&mut work, e, &plant, Some(true), &mut c, &inv, 1_000).unwrap().unwrap();
        assert!(done.gained.is_empty() && done.lost.is_empty() && done.ops.is_empty(), "no seed taken, nothing stored");
        let job = &c.jobs[&class_slot(TABLE)];
        assert_eq!((job.kind.as_str(), job.ready_at, job.left), (CLASS_KIND, 1_045, 0));
        assert_eq!(work.runs[&e].step(1_010), PracticalStep::Wait);
        // Once per lesson: a second class seed isn't handed out (the normal path: "no Dittany_Seed carried").
        assert!(intercept(&mut work, e, &plant, Some(true), &mut c, &inv, 1_010).is_none());
        let harvest = GatherAction::HarvestPlant { station: TABLE };
        assert_eq!(intercept(&mut work, e, &harvest, Some(true), &mut c, &inv, 1_020).unwrap().unwrap_err(), "not grown yet (25 s left)");
        assert_eq!(work.runs[&e].step(1_045), PracticalStep::Finish);
        let done = intercept(&mut work, e, &harvest, Some(true), &mut c, &inv, 1_050).unwrap().unwrap();
        assert!(done.gained.is_empty() && done.ops.is_empty(), "the crop is the class's: no item, no gold");
        assert!(!c.jobs.contains_key(&class_slot(TABLE)));
        assert_eq!((inv.money, inv.items.clone()), before);
        assert_eq!(work.runs[&e].step(1_050), PracticalStep::Done);
        assert!((work.runs[&e].score() - 1.0).abs() < 1e-6);
        // Harvested: a second harvest is the student's own (none here: the normal path refuses).
        assert!(intercept(&mut work, e, &harvest, Some(true), &mut c, &inv, 1_060).is_none());
    }

    /// The payout: potting alone earns the pot share, an on-time harvest full marks, a late one half the rest.
    #[test]
    fn the_score_is_potting_then_the_harvest() {
        let mut run = open_herb(&cat(), 1, 1, 600.0, vec![(TABLE, Vec3::ZERO)]).unwrap();
        assert_eq!(run.score(), 0.0);
        assert_eq!(run.step(0), PracticalStep::Start);
        run.started = Some((TABLE, 100));
        run.ready_at = 145;
        assert!((run.score() - POT_SHARE.get()).abs() < 1e-6);
        run.finished = Some(145 + run.window_s);
        assert!((run.score() - 1.0).abs() < 1e-6);
        run.finished = Some(146 + run.window_s);
        assert!((run.score() - (0.4 + 0.6 * 0.5)).abs() < 1e-6);
        // Short activities grow faster; no table or no seed in the catalog: the stub.
        assert_eq!(open_herb(&cat(), 1, 1, 60.0, vec![(TABLE, Vec3::ZERO)]).unwrap().work_s, 20);
        assert!(open_herb(&cat(), 1, 1, 600.0, vec![]).is_none());
        assert!(open_herb(&cat(), 1, 4, 600.0, vec![(TABLE, Vec3::ZERO)]).is_none(), "Mandrake isn't in this catalog");
    }

    /// Own seeds still plant normally during the practical; a student out of the practical is never intercepted.
    #[test]
    fn own_growing_is_untouched() {
        let (mut work, e) = (ClassWork::default(), Entity::from_bits(9));
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        let plant = GatherAction::Plant { station: TABLE, seed: "Dittany_Seed".into() };
        assert!(intercept(&mut work, e, &plant, Some(true), &mut c, &inv, 0).is_none(), "no practical: not ours");
        open(&mut work, e);
        assert!(intercept(&mut work, e, &GatherAction::Plant { station: TABLE, seed: "Mallowsweet_Seed".into() }, Some(true), &mut c, &inv, 0).is_none());
        // A table outside the classroom: their own Dittany seed plants there; without one, the class's points home.
        assert!(intercept(&mut work, e, &GatherAction::Plant { station: 1, seed: "Dittany_Seed".into() }, Some(true), &mut c, &inv, 0).unwrap().is_err());
        inv.add("Dittany_Seed", 1);
        assert!(intercept(&mut work, e, &GatherAction::Plant { station: 1, seed: "Dittany_Seed".into() }, Some(true), &mut c, &inv, 0).is_none());
    }

    /// A class pot can't be taken by the normal harvest (so it never becomes goods) and is cleared when the practical ends.
    #[test]
    fn a_class_pot_is_never_goods() {
        let cat = cat();
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        c.jobs.insert(class_slot(TABLE), JobRow { slot: class_slot(TABLE), kind: CLASS_KIND.into(), item: "Dittany_Byproduct".into(), qty: 5, started: 0, ready_at: 10, left: 0, fertilised: false });
        let pots = crate::plots::Pots::table(TABLE);
        let rules = crate::plots::HusbandryRules::default();
        assert_eq!(crate::plots::harvest(&cat, &mut c, &mut inv, &pots, false, &rules, None, 100).unwrap_err(), "nothing planted here");
        inv.add(crate::plots::FERTILISER, 1);
        c.jobs.get_mut(&class_slot(TABLE)).unwrap().ready_at = 1_000;
        assert!(crate::plots::fertilise(&mut c, &mut inv, &pots, 100).is_err(), "Fertiliser isn't spent on a class pot");
        assert_eq!(inv.qty("Dittany_Byproduct"), 0);
        // `tidy`: no practical open for this player, so the pot goes.
        let mut world = World::new();
        world.insert_resource(ClassWork::default());
        world.init_resource::<Time<Real>>();
        let p = world.spawn(c).id();
        let mut s = Schedule::default();
        s.add_systems(tidy);
        s.initialize(&mut world).expect("tidy initialises");
        s.run(&mut world);
        assert!(world.get::<Crafting>(p).unwrap().jobs.is_empty());
    }

    // ---- rc101: Potions ----

    fn potions_cat() -> CraftCatalog {
        let mut cat = CraftCatalog::default();
        let row = |id: &str, ing: &[(&str, u32)], brew_s: i64, card: Option<&str>| crate::gathering::PotionRow { id: id.into(), ingredients: ing.iter().map(|(i, q)| (i.to_string(), *q)).collect(), brew_s, yield_qty: 1, recipe_item: card.map(Into::into) };
        cat.potions.insert("WoundCleaning".into(), row("WoundCleaning", &[("HorklumpJuice", 1), ("Dittany_Byproduct", 1)], 15, None));
        cat.potions.insert("Edurus".into(), row("Edurus", &[("AshwinderEggs", 1), ("Wolf_Byproduct", 1)], 30, Some("Recipe_Edurus")));
        cat.potions.insert("AutoDamagePotion".into(), row("AutoDamagePotion", &[("LeechJuice", 1)], 90, Some("Recipe_AutoDamagePotion")));
        cat
    }

    const STATION: u64 = 77;

    /// A new student with no ingredients, no recipe card and no gold brews the Year's class potion at a potion
    /// station in the classroom and bottles it for the class: inventory and purse never change, nothing is stored,
    /// and it happens once a lesson.
    #[test]
    fn a_student_with_nothing_brews_the_class_potion_and_nothing_reaches_their_purse() {
        let (mut work, e) = (ClassWork::default(), Entity::from_bits(11));
        let run = super::open(Practical::Potions, &potions_cat(), 1, 1, 265.0, vec![(STATION, Vec3::ZERO)]).expect("Year 1: Wiggenweld");
        assert_eq!((run.item.as_str(), run.product.as_str(), run.work_s, run.yield_qty), ("WoundCleaning", "WoundCleaning", 15, 1), "HL's own brewing time");
        work.runs.insert(e, run);
        let mut c = Crafting::default();
        let inv = Inventory::default();
        let before = (inv.money, inv.items.clone());
        let brew = GatherAction::Brew { station: STATION, potion: "WoundCleaning".into() };
        assert_eq!(intercept(&mut work, e, &brew, Some(false), &mut c, &inv, 1_000).unwrap().unwrap_err(), "too far from the potion station");
        // Another station (not the classroom's) and no ingredients of their own: pointed home.
        let elsewhere = GatherAction::Brew { station: 5, potion: "WoundCleaning".into() };
        assert_eq!(intercept(&mut work, e, &elsewhere, Some(true), &mut c, &inv, 1_000).unwrap().unwrap_err(), "brew the class potion at a potion station in the classroom");
        let done = intercept(&mut work, e, &brew, Some(true), &mut c, &inv, 1_000).unwrap().unwrap();
        assert!(done.gained.is_empty() && done.lost.is_empty() && done.ops.is_empty(), "no ingredient taken, nothing stored");
        let job = &c.jobs[&class_brew_slot(STATION)];
        assert_eq!((job.kind.as_str(), job.item.as_str(), job.ready_at), (CLASS_KIND, "WoundCleaning", 1_015));
        assert!(!c.jobs.contains_key(&format!("brew:{STATION}")), "their own cauldron stays free");
        assert_eq!(work.runs[&e].step(1_005), PracticalStep::Wait);
        // Once a lesson: a second class brew isn't handed out (the normal path then needs real ingredients).
        assert!(intercept(&mut work, e, &brew, Some(true), &mut c, &inv, 1_005).is_none());
        let collect = GatherAction::Collect { station: STATION };
        assert_eq!(intercept(&mut work, e, &collect, Some(true), &mut c, &inv, 1_010).unwrap().unwrap_err(), "not brewed yet (5 s left)");
        assert_eq!(work.runs[&e].step(1_015), PracticalStep::Finish);
        let done = intercept(&mut work, e, &collect, Some(true), &mut c, &inv, 1_020).unwrap().unwrap();
        assert!(done.gained.is_empty() && done.ops.is_empty() && done.text.contains("for the class"), "the potion is the class's: no item, no gold");
        assert!(c.jobs.is_empty());
        assert_eq!((inv.money, inv.items.clone()), before);
        assert_eq!(work.runs[&e].step(1_020), PracticalStep::Done);
        assert!((work.runs[&e].score() - 1.0).abs() < 1e-6);
        // Bottled: the next collect is the student's own (the normal path: "nothing brewing here").
        assert!(intercept(&mut work, e, &collect, Some(true), &mut c, &inv, 1_030).is_none());
    }

    /// The class potion follows the Year (no recipe card needed: Year 3's Edurus), HL's brewing time is capped at
    /// `practicals.brew_s` and a third of the activity, and the score is brewing then bottling on time.
    #[test]
    fn the_class_potion_follows_the_year_and_the_lesson_clock() {
        let cat = potions_cat();
        let r3 = super::open(Practical::Potions, &cat, 2, 3, 600.0, vec![(STATION, Vec3::ZERO)]).unwrap();
        assert_eq!((r3.item.as_str(), r3.work_s), ("Edurus", 30));
        let r7 = super::open(Practical::Potions, &cat, 0, 7, 600.0, vec![(STATION, Vec3::ZERO)]).unwrap();
        assert_eq!(r7.work_s, BREW_S.get() as i64, "Thunderbrew's 90 s capped");
        assert_eq!(super::open(Practical::Potions, &cat, 0, 7, 60.0, vec![(STATION, Vec3::ZERO)]).unwrap().work_s, 20, "a short lesson brews faster");
        assert!(super::open(Practical::Potions, &cat, 0, 1, 600.0, vec![]).is_none(), "no station: the panel's steps");
        assert!(super::open(Practical::Potions, &cat, 0, 4, 600.0, vec![(STATION, Vec3::ZERO)]).is_none(), "Focus isn't in this catalog");
        let mut run = r3;
        assert_eq!(run.score(), 0.0);
        run.started = Some((STATION, 100));
        run.ready_at = 130;
        assert!((run.score() - BREW_SHARE.get()).abs() < 1e-6);
        run.finished = Some(130 + run.window_s);
        assert!((run.score() - 1.0).abs() < 1e-6);
        run.finished = Some(131 + run.window_s);
        assert!((run.score() - (0.4 + 0.6 * 0.5)).abs() < 1e-6);
    }

    /// Own brewing is untouched: another potion, their own ingredients at another station, their own finished brew
    /// collected while the class brew is still going; a class brew is never collected by the normal path and is
    /// cleared when the practical ends.
    #[test]
    fn own_brewing_is_untouched_and_a_class_brew_is_never_goods() {
        let (mut work, e) = (ClassWork::default(), Entity::from_bits(13));
        work.runs.insert(e, super::open(Practical::Potions, &potions_cat(), 1, 1, 265.0, vec![(STATION, Vec3::ZERO)]).unwrap());
        let mut c = Crafting::default();
        let mut inv = Inventory::default();
        assert!(intercept(&mut work, e, &GatherAction::Brew { station: STATION, potion: "Edurus".into() }, Some(true), &mut c, &inv, 0).is_none(), "another potion: their own");
        inv.add("HorklumpJuice", 1);
        inv.add("Dittany_Byproduct", 1);
        assert!(intercept(&mut work, e, &GatherAction::Brew { station: 5, potion: "WoundCleaning".into() }, Some(true), &mut c, &inv, 0).is_none(), "own ingredients brew anywhere");
        assert!(intercept(&mut work, e, &GatherAction::Brew { station: STATION, potion: "WoundCleaning".into() }, Some(true), &mut c, &inv, 0).unwrap().is_ok());
        assert_eq!(inv.qty("HorklumpJuice"), 1, "the class brew took none of theirs");
        c.jobs.insert(format!("brew:{STATION}"), JobRow { slot: format!("brew:{STATION}"), kind: "brew".into(), item: "Edurus".into(), qty: 1, started: 0, ready_at: 2, ..Default::default() });
        assert!(intercept(&mut work, e, &GatherAction::Collect { station: STATION }, Some(true), &mut c, &inv, 5).is_none(), "their own ready brew comes out first");
        assert!(intercept(&mut work, e, &GatherAction::Collect { station: 5 }, Some(true), &mut c, &inv, 50).is_none(), "another station: theirs");
        // `tidy`: the practical closes, the class brew goes; their own brew stays.
        work.runs.clear();
        let mut world = World::new();
        world.insert_resource(work);
        world.init_resource::<Time<Real>>();
        let p = world.spawn(c).id();
        let mut s = Schedule::default();
        s.add_systems(tidy);
        s.initialize(&mut world).expect("tidy initialises");
        s.run(&mut world);
        let jobs = &world.get::<Crafting>(p).unwrap().jobs;
        assert!(!jobs.contains_key(&class_brew_slot(STATION)) && jobs.contains_key(&format!("brew:{STATION}")));
    }
}
