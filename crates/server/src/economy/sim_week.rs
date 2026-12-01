//! rc132 (`scratch\notes\rc132-week-protocol.md`): a student's first week after the first hour, at 2 h a day.
//!
//! One student, alone (a small server), from hour 2 of day 0 to the end of day 9 (19 hours of play), through the real
//! school code where it is a function: HL's timetable (`SchoolData::load`, canonised), `lessons::lesson_kp` with study
//! fatigue and the catch-up share, `exams::eligibility` / `exams::conclude` (promotion), `xp::grant` (the Year cap and
//! the bank), `discipline::truancy_step` with the rc124 one-a-game-day rule, the quest catalog's task rewards. The
//! clock runs as the server's does (`clock.scale` game minutes a real second, never paused), so a session at the same
//! real hour every day starts at the same game time of day, two weekdays later. Every start (7 weekdays x 6 times of
//! day) is a phase; tables give the median and the range over the phases.
//!
//! Players (all start where rc124's first hour ended: Transfiguration 85, Charms 50, DADA 50 KP, CL 3, 478 g):
//! - `quester`: follows the guide: the next class of the day (walks there, waits for the bell), catch-ups (3 a day)
//!   for the weakest subject when no class is near, errands otherwise; sits the exam on the first Saturday it can.
//! - `chooser`: a quester who picks classes: only the slots of a subject still short of the Year's Knowledge.
//! - `fighter`: fights the whole session (wolves at the measured level, `KILLS_H` an hour), no school.
//! - `fighter+school`: fights between the classes the guide names.
//! - `gatherer`: grows, forages and brews the whole session, no school.
//! - `gatherer+school`: the same between classes.
//!
//! Gold is the catalog's task rewards (3 dailies and 2 weeklies picked a day / week from the Year's pools, done
//! when the player's kind can do them) plus per-day lumps measured in play (rc121/rc123/rc124: commissions,
//! the buy-back, the dungeon purse) and the incursion goals of the happening rotation. The Exchange is a transfer
//! (no gold created), so it isn't here.
//!
//! `cargo test -p server first_week -- --ignored --nocapture`.

use std::collections::HashMap;

use shared::{appearance::House, school::*};

use super::sim_e::game_db;

// rc137: Years 3 to 7 and the end game (a child: it reuses this sim's students and levers).
#[path = "sim_years.rs"]
mod years;
use crate::{
    quests::{content, model::Reward},
    school::{Student, data::SchoolData, discipline::truancy_step, exams, house::HouseLedger, lessons, xp},
};

const SESSION_S: i64 = 7200;
/// A lesson from its start to its result (measured rc124: Transfiguration joined 14:12:11, result 14:19:38).
const LESSON_S: i64 = 450;
/// Classroom to classroom, or to the Great Hall (castle, straight line at walking pace, rc121).
const WALK_S: i64 = 60;
const STEP_S: i64 = 10;
/// Day 0 is the first hour (done) plus this sim's first hour; days 1-9 are 2 h each.
const DAYS: i64 = 10;
/// Kills a fighter makes an hour (rc123: 30 wolves in ~50 min camping one volume with its 180 s respawn).
const KILLS_H: f32 = 40.0;
/// Activities and participation of a good lesson (rc124: Transfiguration 75 % / 100 % = 85 KP).
const ACT: f32 = 0.85;
const PART: f32 = 1.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Quester,
    Chooser,
    Fighter,
    /// rc133: a fighter who follows the guide's cap line: school (the guide's classes and catch-ups) once capped.
    FighterCap,
    FighterSchool,
    Gatherer,
    GathererSchool,
}

impl Kind {
    const ALL: [Kind; 6] = [Kind::Quester, Kind::Chooser, Kind::Fighter, Kind::FighterSchool, Kind::Gatherer, Kind::GathererSchool];
    fn label(self) -> &'static str {
        match self {
            Kind::Quester => "quester",
            Kind::Chooser => "chooser",
            Kind::Fighter => "fighter",
            Kind::FighterCap => "fighter (heeds the cap line)",
            Kind::FighterSchool => "fighter+school",
            Kind::Gatherer => "gatherer",
            Kind::GathererSchool => "gatherer+school",
        }
    }
    fn school(self) -> bool {
        matches!(self, Kind::Quester | Kind::Chooser | Kind::FighterSchool | Kind::GathererSchool)
    }
    fn fights(self) -> bool {
        matches!(self, Kind::Fighter | Kind::FighterCap | Kind::FighterSchool)
    }
    fn gathers(self) -> bool {
        matches!(self, Kind::Gatherer | Kind::GathererSchool)
    }
    /// Can this kind finish this daily in a session?
    fn can_daily(self, id: &str, lessons_today: u32) -> bool {
        match id {
            "daily_class" => lessons_today > 0,
            "daily_chest" | "daily_floo" => true,
            "daily_enemies" | "daily_goblins" | "daily_spiders" | "daily_ashwinders" => self.fights(),
            "daily_harvest" | "daily_brew" => self.gathers() || matches!(self, Kind::Quester | Kind::Chooser),
            "daily_page" | "daily_balloons" => matches!(self, Kind::Quester | Kind::Chooser),
            _ => false,
        }
    }
    /// Measured lumps a day (g) at rc124's settings ([`Gold::RC124`]): (commissions, buy-back, dungeon purse, spent).
    /// [`Kind::lumps_at`] recomputes them under a [`Gold`].
    /// rc121/rc124 quester: a 2 g commission, 2 chest gear pieces at 12 g, one T1 dungeon's 14 g purse.
    /// rc123 hunter: a 6 g commission, rc108: dungeon loot fills the buy-back, the 40 g purse cap; a Wiggenweld a day.
    /// rc123 grower: a 13 g commission, the 60 g buy-back cap in an hour; 12 g of seeds.
    fn lumps(self) -> (u32, u32, u32, u32) {
        if self.fights() {
            (6, 60, 40, 20)
        } else if self.gathers() {
            (13, 60, 0, 12)
        } else {
            (2, 24, 14, 0)
        }
    }
    /// rc133: [`Kind::lumps`] under `g`: the buy-back through the real `economy::buyback`, the dungeon allowance, the
    /// fighter's potion, the grower's seeds, Floo Powder. `Gold::RC124` gives `lumps()` exactly (a test checks).
    fn lumps_at(self, g: &Gold) -> (u32, u32, u32, u32) {
        let (com, _, _, spent) = self.lumps();
        let (sales, found) = sales_and_found(self);
        let buy = crate::economy::buyback(sales, 1, 0, g.buyback.0, crate::economy::BUYBACK_OVER_FRAC.get(), g.buyback.1, true).pay;
        let purse = found.min(g.dungeon_max);
        let spent = if self.fights() {
            g.potion + g.floo
        } else if self.gathers() {
            spent * g.seeds_mul + g.floo
        } else {
            spent
        };
        (com, buy, purse, spent)
    }
}

/// rc133: the week-one gold levers the sim compares (`Gold::TODAY` = the properties' defaults; `Gold::RC124` = the
/// levers rc121-rc124 measured the lumps and the first hour at, the defaults before rc140).
#[derive(Clone, Copy, Debug)]
struct Gold {
    /// `economy.buyback_daily` / `economy.buyback_daily_max` (g; through `economy::buyback`).
    buyback: (u32, u32),
    /// `dungeon_loot.gold_daily_max` (g).
    dungeon_max: u32,
    /// The fighter's potion a day (g; rc123: a Wiggenweld; `shops.brew_cost_floor` prices it at its ingredients).
    potion: u32,
    /// Seeds bought a day, times rc123's (`plots.seed_harvests` 3 -> 1: x3).
    seeds_mul: u32,
    /// A first exam sitting's fee per Year (g; the retake fee's path, `school.retake_fee_per_year` 250).
    exam_fee: u32,
    /// rc136: `quests.repeat_gold_scale` (the daily and weekly tasks' Galleons, through `content::scale_one_time`).
    repeat: f32,
    /// rc136: `quests.one_time_gold_scale`. Read through the catalog the run is given ([`catalog`] builds it at
    /// this scale) and the first hour's quests ([`start_purse`]).
    one_time: f32,
    /// rc136: `quests.challenge_gold_per_tier` (g × (tier + 1) for an HL challenge tier that pays galleons).
    challenge: u32,
    /// Floo Powder bought a day by a fighter or gatherer (g; not measured: an assumption).
    floo: u32,
}

impl Gold {
    /// rc140: the defaults: repeat 0.6 and dungeon 20 (the nearest package to rc136's band that passes every gate;
    /// buy-back 60 / 100 and the recipe gate unchanged).
    const TODAY: Gold = Gold { dungeon_max: 20, repeat: 0.6, ..Gold::RC124 };
    /// The defaults rc121-rc124 measured at (before rc140): the lumps and the first hour's 478 g.
    const RC124: Gold = Gold { buyback: (60, 100), dungeon_max: 40, potion: 20, seeds_mul: 1, exam_fee: 0, repeat: 1.0, one_time: 0.5, challenge: 20, floo: 0 };
}

/// rc136: the catalog at `g`'s one-time scale, with HL's challenges from `db` (their galleons are re-priced at
/// `g.challenge` by [`challenge_pay`]). The repeatables are hand-written (scale 1, whatever `quests.repeat_gold_scale`
/// is): the run scales them by `g.repeat`.
fn catalog(db: &std::path::Path, g: &Gold) -> crate::quests::model::Catalog {
    content::build_with(Some(db), &Default::default(), g.one_time, 1.0).0
}

/// rc136: the galleons tier `t` of a challenge pays at `per` (`quests.challenge_gold_per_tier`): the catalog's
/// tier pays `challenge_gold(t)` once per HL reward row it has no system for (`content::hl_challenges`).
fn challenge_pay(rewards: &[Reward], t: usize, per: u32) -> u32 {
    rewards.iter().filter(|r| matches!(r, Reward::Gold(_))).count() as u32 * per * (t as u32 + 1)
}

/// rc136: the counters rc124's first hour left (`rc124-final-verify`: 3 wolves; 3 castle pages and 1 in Hogsmeade;
/// six starter quests, four side errands, two assignments). Its challenge tiers were paid then.
const FIRST_HOUR_COUNTERS: [(&str, u32); 7] =
    [("kill:wolf", 3), ("kill:any", 3), ("page:hogwarts", 3), ("page:hogsmeade", 1), ("quest:starter", 6), ("quest:side", 4), ("quest:assignment", 2)];
/// rc136: the one-time quests rc124's first hour finished, with their hand-written galleons (scale 1; rc124's table:
/// 190 starter + 190 side + 60 assignments). The catalog drops the quests whose places a world lacks, so the amounts
/// are here; a test checks them against the catalog where it has them.
const FIRST_HOUR_QUESTS: [(&str, u32); 12] = [
    ("starter_tour", 20),
    ("starter_class", 20),
    ("starter_floo", 0),
    ("starter_hogsmeade", 40),
    ("starter_fight", 50),
    ("starter_dungeon", 60),
    ("side_castle_towers", 30),
    ("side_castle_halls", 30),
    ("side_hogsmeade_high_street", 60),
    ("side_dogweed_supplies", 70),
    ("asg_ZZT_01", 30),
    ("asg_ZSR_01", 30),
];
/// rc136: the first hour's two dailies (Attend a Class, A Page Out of Place), its shop sales at full price (rc121: 6
/// sales 61 g; rc124 hit the 60 g day) and its dungeon purse (rc124: 14 g).
const FIRST_HOUR_DAILIES: [&str; 2] = ["daily_class", "daily_page"];
const FIRST_HOUR_SALES: u32 = 61;
const FIRST_HOUR_PURSE: u32 = 14;
/// rc124's measured purse at the end of the first hour (150 g start), every property at its default then ([`Gold::RC124`]).
const FIRST_HOUR_END: i64 = 478;
/// rc140: the first hour's end at today's defaults ([`start_purse`] at [`Gold::TODAY`]: dailies -14).
const FIRST_HOUR_END_TODAY: i64 = 464;

/// rc136: the first hour's created gold under `g` that differs from rc124's, by source: (one-time quests, dailies,
/// buy-back, dungeon purse, challenges). All zero at [`Gold::RC124`], the levers it was measured at (a test checks).
fn first_hour_delta(cat: &crate::quests::model::Catalog, g: &Gold) -> [i64; 5] {
    // The repeatables are hand-written in any catalog (`catalog`).
    let raw = |id: &str| cat.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let Reward::Gold(x) = r { *x } else { 0 }).sum::<u32>());
    let one: i64 = FIRST_HOUR_QUESTS.iter().map(|(_, h)| content::scale_one_time(*h, g.one_time) as i64 - content::scale_one_time(*h, Gold::RC124.one_time) as i64).sum();
    let daily: i64 = FIRST_HOUR_DAILIES.iter().map(|id| content::scale_one_time(raw(id), g.repeat) as i64 - content::scale_one_time(raw(id), Gold::RC124.repeat) as i64).sum();
    let pay = |(d, m): (u32, u32)| crate::economy::buyback(FIRST_HOUR_SALES, 1, 0, d, crate::economy::BUYBACK_OVER_FRAC.get(), m, true).pay as i64;
    let buy = pay(g.buyback) - pay(Gold::RC124.buyback);
    let purse = FIRST_HOUR_PURSE.min(g.dungeon_max) as i64 - FIRST_HOUR_PURSE.min(Gold::RC124.dungeon_max) as i64;
    let counters: HashMap<String, u32> = FIRST_HOUR_COUNTERS.iter().map(|(k, n)| (k.to_string(), *n)).collect();
    let chal = |per: u32| -> i64 {
        cat.challenges.iter().filter(|c| c.unavailable.is_none()).map(|c| c.tiers.iter().enumerate().filter(|(_, (need, _, _))| counters.get(&c.counter).copied().unwrap_or(0) >= *need).map(|(t, (_, _, r))| challenge_pay(r, t, per) as i64).sum::<i64>()).sum()
    };
    [one, daily, buy, purse, chal(g.challenge) - chal(Gold::RC124.challenge)]
}

/// rc136: the hand-written galleons of a one-time quest (the catalog at scale 1).
fn hand_written_one_time() -> impl Fn(&str) -> Option<u32> {
    let (cat, _) = content::build_at(None, &Default::default(), 1.0);
    move |id: &str| cat.quest(id).map(|q| q.rewards.iter().map(|r| if let Reward::Gold(x) = r { *x } else { 0 }).sum::<u32>())
}

/// rc136: where a run starts: rc124's measured first-hour purse moved by [`first_hour_delta`].
fn start_purse(cat: &crate::quests::model::Catalog, g: &Gold) -> i64 {
    FIRST_HOUR_END + first_hour_delta(cat, g).iter().sum::<i64>()
}

fn bump(c: &mut HashMap<String, u32>, k: &str, n: u32) {
    *c.entry(k.to_owned()).or_insert(0) += n;
}

/// rc133: shop sales a day at full price (rc121 quester: two chest gear pieces at 12 g; rc123 hunter and grower: the
/// day's 60 g buy-back filled, so at least 60) and dungeon gold found a day (rc124: one T1 purse, 14 g; rc108: a
/// fighter fills the 40 g allowance). Found, not paid: [`Kind::lumps_at`] caps both at a [`Gold`]'s levers.
fn sales_and_found(kind: Kind) -> (u32, u32) {
    if kind.fights() {
        (60, 40)
    } else if kind.gathers() {
        (60, 0)
    } else {
        (24, 14)
    }
}

/// A class slot of a game day: (start, end, subjects).
type Slot = (u16, u16, Vec<Subject>);

fn slots_of(classes: &[crate::school::data::ClassDef], year: u8, weekday: u8) -> Vec<Slot> {
    let mut out: Vec<Slot> = vec![];
    for c in classes.iter().filter(|c| c.year == year && !c.elective && c.days & (1 << weekday) != 0) {
        match out.iter_mut().find(|s| s.0 == c.start) {
            Some(s) => {
                s.1 = s.1.max(c.end);
                s.2.push(c.subject);
            }
            None => out.push((c.start, c.end, vec![c.subject])),
        }
    }
    out.sort_by_key(|s| s.0);
    out
}

fn hm(m: i64) -> u16 {
    let m = m.rem_euclid(1440);
    (m / 60 * 100 + m % 60) as u16
}
fn mins(h: u16) -> i64 {
    hhmm_min(h) as i64
}

#[derive(Default, Clone, Copy)]
struct Mark {
    in_time: bool,
    joined: bool,
    last: i64,
}

#[derive(Default, Clone)]
struct DayRow {
    timetabled: u32,
    catchups: u32,
    kp: i64,
    short: usize,
    year: u8,
    cl: u8,
    discarded: i64,
    truancies: u32,
    hp_lost: i32,
    detentions: u32,
    hp_won: i32,
    gold_in: u32,
    gold_out: u32,
    purse: i64,
    weekdays: u32,
    /// rc133: `gold_in` by source ([`SOURCES`]).
    src: [u32; 8],
}

/// rc133: where `DayRow::gold_in` comes from.
const SOURCES: [&str; 8] = ["dailies", "weeklies", "commissions", "buy-back", "dungeon purse", "incursion goals", "promotion (one-time)", "challenges"];

#[derive(Default, Clone)]
struct Run {
    days: Vec<DayRow>,
    eligible_day: Option<i64>,
    /// Knowledge by subject at the end (Year 1 rows).
    kp_end: Vec<(Subject, i64)>,
    promoted_day: Option<i64>,
    exam_grade: String,
    /// rc135: (Year, first day exam-ready in it) and (Year reached, day promoted into it).
    eligible_by_year: Vec<(u8, i64)>,
    promotions: Vec<(u8, i64)>,
    /// rc135: Year 2+ spells and the day a lesson taught them (`lessons::finish`: learned at `LEARN_THRESHOLD`).
    spells: Vec<(String, i64)>,
    /// rc135: Year 2 Knowledge by subject at the end.
    kp_end_y2: Vec<(Subject, i64)>,
    /// rc137: (Year left, Combat Level then), retakes (Year, day, fee), failed sittings (Year, day, the result line),
    /// and every Year's Knowledge by subject at the end (core then electives).
    cl_at_promotion: Vec<(u8, u8)>,
    retakes: Vec<(u8, i64, u32)>,
    fails: Vec<(u8, i64, String)>,
    passes: Vec<(u8, i64, String)>,
    kp_by_year: Vec<(u8, Vec<(Subject, i64)>)>,
}

/// Lowest-Knowledge subject of `year` (the core; `short_only`: those under the requirement).
fn weakest(st: &Student, year: u8, among: &[Subject], short_only: bool) -> Option<Subject> {
    let need = kp_required(year) as i64;
    among.iter().copied().filter(|s| !short_only || st.subjects.get(&(*s, year)).map_or(0, |r| r.kp) < need).min_by_key(|s| st.subjects.get(&(*s, year)).map_or(0, |r| r.kp))
}

/// The subjects a student works toward: all but two of the Year's core, those with the most Knowledge (the exam
/// needs that many at the requirement).
fn focus(st: &Student) -> Vec<Subject> {
    let mut core = canon_subjects(st.year).0;
    // rc137: as `guide::short_subjects`: full-Knowledge N.E.W.T. classes first ([`remedial_share`]).
    core.sort_by_key(|s| (remedial_share(st, *s, st.year) < 1.0, std::cmp::Reverse(st.subjects.get(&(*s, st.year)).map_or(0, |r| r.kp))));
    core.truncate(core.len().saturating_sub(2));
    core
}

fn short_count(st: &Student) -> usize {
    let need = kp_required(st.year) as i64;
    canon_subjects(st.year).0.iter().filter(|s| st.subjects.get(&(**s, st.year)).map_or(0, |r| r.kp) < need).count()
}

/// Enemy level a fighter takes on: wolves at level 12 near the castle (rc124), the next band's middle from CL 10.
/// rc137 ([`years_mode`]): from CL 17 the fighter moves out to enemies of its own level (the Overland's zone bands
/// reach level 46 + HL's tier offset 4 past 2.5 km: `school::xp::enemy_level`).
fn enemy_level(cl: u8) -> i32 {
    if years_mode() && cl >= 17 {
        cl as i32
    } else if cl >= 10 {
        17
    } else {
        12
    }
}

thread_local! {
    /// rc137: Years 3+ rules in [`run_days`] (later assignments, Year 3's electives, the retake fee, Beast Keeper, the
    /// fighter's level-matched enemies). Off: rc132-rc136's runs exactly.
    static YEARS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// rc137: the student also attends Years 3+'s elective for each assignment that needs it (Howin's Beasts,
    /// Onai's Divination): one lesson each.
    static ELECTIVE_ASSIGNMENTS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// rc137: the written paper's score at a sitting (rc132-rc136: 0.75; practicals 0.8).
    static WRITTEN: std::cell::Cell<f32> = const { std::cell::Cell::new(0.75) };
    /// rc137: `awards.remedial_kp` and the O.W.L. grade below which a N.E.W.T. class is remedial (`awards::remedial`:
    /// 0.5 and "E"), as values (properties can't be set in tests).
    static REMEDIAL: std::cell::Cell<(f32, &'static str)> = const { std::cell::Cell::new((0.5, "E")) };
}

/// rc137: [`crate::school::awards::remedial`] under [`REMEDIAL`]'s grade (the live rule at "E", asserted by the caller).
fn remedial_share(st: &Student, subject: Subject, year: u8) -> f32 {
    let (share, below) = REMEDIAL.with(|r| r.get());
    let sat = st.exams.iter().any(|x| x.year == 5 && crate::school::awards::grade_rank(&x.grade).is_some());
    let remedial = (6..=7).contains(&year) && sat && !st.grades.get(&(subject, 5)).is_some_and(|g| crate::school::awards::meets(g, below));
    if below == "E" && share == crate::school::awards::REMEDIAL_KP.get() {
        debug_assert_eq!(remedial, crate::school::awards::remedial(st, subject, year));
    }
    if remedial { share } else { 1.0 }
}

fn years_mode() -> bool {
    YEARS.with(|y| y.get())
}

fn lcg(s: &mut u64) -> u64 {
    *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    *s >> 33
}

fn pick(pool: &[String], n: usize, seed: &mut u64) -> Vec<String> {
    let mut p = pool.to_vec();
    let mut out = vec![];
    while out.len() < n && !p.is_empty() {
        let i = (lcg(seed) % p.len() as u64) as usize;
        out.push(p.remove(i));
    }
    out
}

/// rc133: how a student who follows the guide picks the next class (the quester and the "+school" rows).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rule {
    /// rc132: the next class of the day.
    Next,
    /// The next class of a subject still short for the exam, skipping others (truancy and all).
    Short,
    /// [`Rule::Short`] only when no class skipped on the way would count as truancy: the guide's rule
    /// (`guide::class_for`, called here with the real `discipline::truancy_from`).
    ShortFree,
    /// A catch-up of a short subject in place of a class of one that isn't (the catch-up covers its bell).
    Cover,
}

/// `week_max`: `school.truancy_week_max` for this run.
#[allow(clippy::too_many_arguments)]
fn run(kind: Kind, school: &SchoolData, cat: &crate::quests::model::Catalog, start_weekday: u8, start_min: i64, seed: u64, week_max: u32, rule: Rule) -> Run {
    run_gold(kind, school, cat, start_weekday, start_min, seed, week_max, rule, &Gold::TODAY)
}

/// [`run`] under the gold levers `gold`.
#[allow(clippy::too_many_arguments)]
fn run_gold(kind: Kind, school: &SchoolData, cat: &crate::quests::model::Catalog, start_weekday: u8, start_min: i64, seed: u64, week_max: u32, rule: Rule, gold: &Gold) -> Run {
    run_days(kind, school, cat, start_weekday, start_min, seed, week_max, rule, gold, DAYS)
}

/// rc135: [`run_gold`] for `days` real days (Year 2 runs to week 4).
#[allow(clippy::too_many_arguments)]
fn run_days(kind: Kind, school: &SchoolData, cat: &crate::quests::model::Catalog, start_weekday: u8, start_min: i64, seed: u64, week_max: u32, rule: Rule, gold: &Gold, days: i64) -> Run {
    let scale = crate::clock::SCALE.get() as f64;
    let mut st = Student::new(House::Gryffindor, true, Some((1, 1)));
    st.loaded = true;
    st.year = 1;
    for (s, kp) in [(Subject::Transfiguration, 85), (Subject::Charms, 50), (Subject::Dada, 50)] {
        st.subjects.insert((s, 1), crate::school::SubjRec { kp, full: (s == Subject::Transfiguration) as i64, total: 1 });
    }
    let _ = xp::grant(&mut st, 120 + 260); // rc124: CL 3 after the wolves
    let mut purse: i64 = start_purse(cat, gold);
    // rc136: challenge counters from the first hour on; tiers already reached then were paid then.
    let mut counters: HashMap<String, u32> = FIRST_HOUR_COUNTERS.iter().map(|(k, n)| (k.to_string(), *n)).collect();
    let mut paid: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    for (ci, c) in cat.challenges.iter().enumerate() {
        for (t, (need, _, _)) in c.tiers.iter().enumerate() {
            if counters.get(&c.counter).copied().unwrap_or(0) >= *need {
                paid.insert((ci, t));
            }
        }
    }
    let mut week_pages = 0u32;
    let mut ledger = HouseLedger::default();
    let mut out = Run::default();
    let mut rng = seed.wrapping_add(1);
    let pool_daily: Vec<String> = cat.daily_pool.clone();
    let pool_weekly: Vec<String> = cat.weekly_pool.clone();
    let gold_of = |id: &str| cat.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let Reward::Gold(g) = r { *g } else { 0 }).sum::<u32>());
    // rc136: a daily's or weekly's galleons at `quests.repeat_gold_scale` (as `content::scale_gold` pays them).
    let task_gold = |id: &str| content::scale_one_time(gold_of(id), gold.repeat);
    let hp_of = |id: &str| cat.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let Reward::HousePoints(h) = r { *h } else { 0 }).sum::<i32>());
    // Week counters.
    let (mut week_trn, mut week_lessons, mut week_kills, mut week_dailies, mut week_hp) = (0u32, 0u32, 0f32, 0u32, 0i32);
    let mut weeklies: Vec<String> = vec![];
    let mut diligent_paid = false;
    let mut kill_acc = 0f32;
    let mut catchups_day0 = 2u32;
    let mut promoted_gold_paid = false;
    for day in 0..days {
        let mut row = DayRow::default();
        let week = day / 7;
        if day % 7 == 0 {
            if day > 0 {
                // The finished week's weeklies.
                for w in &weeklies {
                    let done = match w.as_str() {
                        "weekly_classes" => week_lessons >= 5,
                        "weekly_enemies" => week_kills >= 25.0,
                        "weekly_dungeon" => !kind.gathers(),
                        "weekly_pages" => matches!(kind, Kind::Quester | Kind::Chooser),
                        "weekly_tasks" => week_dailies >= 5,
                        // rc137: two rescues a week (dens at the Diricawls', toads', Mooncalves'; a full pen still counts).
                        "weekly_beasts" => years_mode() && matches!(kind, Kind::Quester | Kind::Chooser | Kind::Gatherer | Kind::GathererSchool),
                        _ => false,
                    };
                    if done {
                        if w == "weekly_pages" {
                            bump(&mut counters, "page:hogwarts", 5u32.saturating_sub(week_pages));
                        }
                        let wg = task_gold(w);
                        row.gold_in += wg;
                        row.src[1] += wg;
                        row.hp_won += hp_of(w);
                    }
                }
            }
            let pool: Vec<String> = pool_weekly.iter().filter(|id| cat.quest(id).is_some_and(|q| q.min_year <= st.year)).cloned().collect();
            weeklies = pick(&pool, crate::quests::tuning::WEEKLIES.get() as usize, &mut rng);
            week_trn = 0;
            week_lessons = 0;
            week_kills = 0.0;
            week_dailies = 0;
            week_hp = 0;
            week_pages = 0;
            diligent_paid = false;
        }
        let _ = week;
        st.lessons_today = 0;
        let mut catchups = if day == 0 { catchups_day0 } else { 0 };
        catchups_day0 = 0;
        let (t0, t1) = if day == 0 { (3600i64, SESSION_S) } else { (0, SESSION_S) };
        let real0 = day * 86_400;
        // Game minutes since the server's day 0, 00:00 (weekday `start_weekday`).
        let g_at = |t: i64| start_min + (((real0 + t) as f64) * scale) as i64;
        let login_g = g_at(t0);
        let mut marks: HashMap<(i64, u16), (Mark, u16)> = HashMap::new();
        let mut last_lesson: Option<i64> = if day == 0 { Some(login_g) } else { None };
        let mut truancy_today: HashMap<i64, u32> = HashMap::new();
        let mut busy_until = t0;
        let mut lesson: Option<(Subject, bool, bool)> = None; // (subject, catch-up, on time)
        let mut exam = false;
        let mut lessons_today = if day == 0 { 3 } else { 0 };
        st.lessons_today = lessons_today;
        let mut weekdays_seen = std::collections::HashSet::new();
        let mut t = t0;
        while t < t1 {
            let g = g_at(t);
            let gday = g.div_euclid(1440);
            let wd = ((start_weekday as i64 + gday).rem_euclid(7)) as u8;
            let hhmm = hm(g);
            let schooling = kind.school() || (kind == Kind::FighterCap && st.cl >= cl_cap(st.year));
            if (1..=5).contains(&wd) {
                weekdays_seen.insert(gday);
            }
            // A lesson or the exam ends.
            if t >= busy_until {
                if let Some((subj, catchup, on_time)) = lesson.take() {
                    let fatigue = if lessons_today < FULL_LESSONS_PER_DAY.get() {
                        1.0
                    } else if lessons_today < FATIGUED_LESSONS_PER_DAY.get() {
                        KP_FATIGUED.get()
                    } else {
                        0.0
                    };
                    let attend = if on_time { KP_ATTEND_ON_TIME.get() } else { KP_ATTEND_GRACE.get() };
                    let mut kp = lessons::lesson_kp(attend, ACT, PART, fatigue, lessons::farm_guard());
                    if catchup {
                        kp *= KP_CATCHUP.get();
                    }
                    // rc137: a N.E.W.T. class whose O.W.L. was below E pays `awards.remedial_kp` (as `lessons` does).
                    kp *= remedial_share(&st, subj, st.year);
                    let kp = kp.round() as i64;
                    if st.year >= 2 && ACT >= LEARN_THRESHOLD.get() {
                        for k in teaches(subj, st.year) {
                            if st.learned.insert(k.to_string()) {
                                out.spells.push((k.to_string(), day));
                            }
                        }
                    }
                    let rec = st.subjects.entry((subj, st.year)).or_default();
                    rec.kp += kp;
                    rec.total += 1;
                    row.kp += kp;
                    lessons_today += 1;
                    week_lessons += 1;
                    if catchup {
                        row.catchups += 1;
                    } else {
                        row.timetabled += 1;
                        // Alone in the section: first place.
                        row.hp_won += hp_top3(0);
                        week_hp += hp_top3(0);
                    }
                    last_lesson = Some(g);
                    if !diligent_paid && week_lessons >= DILIGENT_LESSONS.get() {
                        diligent_paid = true;
                        row.hp_won += HP_DILIGENT.get();
                    }
                }
                if exam {
                    exam = false;
                    let sat = st.year;
                    let o = exams::conclude(None, &mut ledger, &mut st, "sim", WRITTEN.with(|w| w.get()), &[0.8, 0.8], 1_800_000_000 + real0 + t);
                    out.exam_grade = format!("{} {:.0} %", o.grade, o.overall);
                    if st.year == sat {
                        out.fails.push((sat, day, o.lines.join(" ")));
                    } else {
                        out.passes.push((sat, day, o.lines.first().cloned().unwrap_or_default()));
                    }
                    if st.exams.last().is_some_and(|x| x.passed) {
                        out.promoted_day.get_or_insert(day);
                        out.promotions.push((st.year, day));
                        out.cl_at_promotion.push((st.year, st.cl));
                        // rc137: the assignments the new Year opens, as a lone student of this kind can do them (Howin:
                        // two rescues and a Beasts lesson; Onai: Depulso, a troll and a Divination lesson; Sharp: Maxima,
                        // Edurus and Focus brewed and drunk, a Potions lesson). Paid in the promotion's row.
                        if years_mode() && promoted_gold_paid {
                            for (id, ok, elective) in [
                                ("asg_ZSB_01", schooling, Some(Subject::Beasts)),
                                ("asg_ZZO_01", schooling && kind.fights(), Some(Subject::Divination)),
                                ("asg_ZSD_01", schooling, None),
                                // rc144: Years 5-7's own: the spell ones as Onai's (a fighter), the rest as Howin's (no
                                // lesson: none asks for one). The errands pay no gold.
                                ("asg_y5_hecat", schooling && kind.fights(), None),
                                ("asg_y5_howin", schooling, None),
                                ("asg_y6_ronen", schooling && kind.fights(), None),
                                ("asg_y6_sharp", schooling, None),
                                ("asg_y7_hecat", schooling && kind.fights(), None),
                            ] {
                                if !ok || cat.quest(id).is_none_or(|q| q.min_year != st.year) {
                                    continue;
                                }
                                row.gold_in += gold_of(id);
                                row.src[6] += gold_of(id);
                                bump(&mut counters, "quest:assignment", 1);
                                if let Some(e) = elective.filter(|_| ELECTIVE_ASSIGNMENTS.with(|x| x.get())) {
                                    let kp = lessons::lesson_kp(KP_ATTEND_ON_TIME.get(), ACT, PART, 1.0, lessons::farm_guard()).round() as i64;
                                    let rec = st.subjects.entry((e, st.year)).or_default();
                                    rec.kp += kp;
                                    rec.full += 1;
                                    rec.total += 1;
                                }
                            }
                        }
                        row.hp_won += o.house_points;
                        if !promoted_gold_paid {
                            promoted_gold_paid = true;
                            row.gold_out += gold.exam_fee;
                            // Exam Season, and the Year 2 assignments a solo student can finish (not Hecat's duel).
                            row.gold_in += gold_of("side_exams");
                            row.src[6] += gold_of("side_exams");
                            bump(&mut counters, "quest:side", 1);
                            for id in ["asg_ZZF_01", "asg_ZZN_01", "asg_ZZM_01"] {
                                // rc135: Garlick's needs a Herbology lesson too.
                                if schooling || (id != "asg_ZZN_01" && id != "asg_ZZF_01") {
                                    row.gold_in += gold_of(id);
                                    row.src[6] += gold_of(id);
                                    bump(&mut counters, "quest:assignment", 1);
                                }
                            }
                        }
                    }
                    last_lesson = Some(g);
                }
            }
            let free = t >= busy_until;
            let in_lesson = lesson.is_some() || exam;
            if in_lesson {
                last_lesson = Some(g);
            }
            // Truancy marks (the real rule: online and out of lessons 20 game min before the bell, never present).
            for (start, end, _) in slots_of(&school.classes, st.year, wd) {
                let (s, close) = (mins(start), mins(end) + lessons::LATE_JOIN_MIN as i64);
                let now_m = g.rem_euclid(1440);
                if now_m < s || now_m >= close {
                    continue;
                }
                let start_abs = gday * 1440 + s;
                let m = marks.entry((gday, start)).or_insert_with(|| {
                    let in_time = login_g + TRUANCY_LEAD_MIN_V <= start_abs && last_lesson.is_none_or(|l| l + TRUANCY_LEAD_MIN_V <= start_abs);
                    (Mark { in_time, ..Default::default() }, end)
                });
                m.0.last = g;
                if in_lesson {
                    m.0.joined = true;
                }
            }
            // Slots closed: misses.
            let closed: Vec<(i64, u16)> = marks.iter().filter(|((d, _), (_, end))| *d != gday || g.rem_euclid(1440) >= mins(*end) + 30).map(|(k, _)| *k).collect();
            for k in closed {
                let (m, end) = marks.remove(&k).unwrap();
                let close = k.0 * 1440 + mins(end) + 30;
                if m.in_time && !m.joined && m.last + 10 >= close - 5 {
                    let c = truancy_today.entry(k.0).or_insert(0);
                    if *c >= crate::school::discipline::TRUANCY_PER_GAME_DAY.get() || (week_max > 0 && week_trn >= week_max) {
                        continue;
                    }
                    *c += 1;
                    week_trn += 1;
                    row.truancies += 1;
                    let (hp, det) = truancy_step(week_trn);
                    row.hp_lost += hp;
                    row.detentions += det;
                }
            }
            if free {
                let eligible = exams::eligibility(&st, 1_800_000_000 + real0 + t, false).is_ok();
                if eligible {
                    out.eligible_day.get_or_insert(day);
                    if !out.eligible_by_year.iter().any(|(y, _)| *y == st.year) {
                        out.eligible_by_year.push((st.year, day));
                    }
                }
                let joinable: Vec<Slot> = if schooling {
                    slots_of(&school.classes, st.year, wd).into_iter().filter(|(s, e, _)| {
                        let now_m = g.rem_euclid(1440);
                        now_m < mins(*e) + 30 && mins(*s) - now_m <= 60
                    }).collect()
                } else {
                    vec![]
                };
                let want = crate::quests::guide::short_subjects(&st);
                let now_m = g.rem_euclid(1440);
                let has = |subs: &[Subject]| subs.iter().any(|s| want.contains(s));
                let target = match kind {
                    Kind::Chooser => {
                        let any_short = short_count(&st) > 0;
                        let f = focus(&st);
                        joinable.into_iter().find(|(_, _, subs)| !any_short || subs.iter().any(|s| f.contains(s) && weakest(&st, st.year, &[*s], true).is_some()))
                    }
                    _ if want.is_empty() || rule == Rule::Next || !schooling => joinable.into_iter().next(),
                    _ if joinable.first().is_some_and(|n| has(&n.2)) => joinable.into_iter().next(),
                    _ => {
                        let rest: Vec<Slot> = slots_of(&school.classes, st.year, wd).into_iter().filter(|(_, e, _)| now_m < mins(*e) + 30).collect();
                        match (rule, rest.iter().find(|s| has(&s.2)).cloned()) {
                            (_, None) => joinable.into_iter().next(),
                            // The catch-up branch below takes it (and covers the class's bell).
                            (Rule::Cover, Some(_)) if catchups < lessons::CATCHUP_DAILY.get() && lessons_today < FULL_LESSONS_PER_DAY.get() && t + LESSON_S <= t1 => None,
                            (Rule::Cover, Some(_)) => joinable.into_iter().next(),
                            (Rule::ShortFree, Some(_)) => {
                                // The real guide, with the truancy system's bound for this student.
                                st.truancy_from = crate::school::discipline::truancy_from(true, true, login_g as u32, last_lesson.map(|l| l as u32));
                                let gw = crate::quests::guide::GuideWorld { school: Some(school), clock: Some((wd, hhmm)), days: gday as u32, ..Default::default() };
                                match crate::quests::guide::class_for(&gw, st.year, Some(&st)) {
                                    Some(c) => joinable.into_iter().find(|s| s.0 == c.start),
                                    None => joinable.into_iter().next(),
                                }
                            }
                            (_, Some(c)) => joinable.into_iter().find(|s| s.0 == c.0),
                        }
                    }
                };
                if eligible && wd == EXAM_DAY && hhmm >= EXAM_START.get() && hhmm < EXAM_ENROL_END.get() && schooling {
                    exam = true;
                    // rc137: a retake's fee (250 g x Year).
                    if years_mode()
                        && let Ok((attempt, fee)) = exams::eligibility(&st, 1_800_000_000 + real0 + t, false)
                    {
                        row.gold_out += fee;
                        if attempt > 1 {
                            out.retakes.push((st.year, day, fee));
                        }
                    }
                    busy_until = t + WALK_S + LESSON_S;
                } else if let Some((s, e, subs)) = target {
                    let arrive = g + (WALK_S as f64 * scale) as i64;
                    let arrive_m = arrive.rem_euclid(1440);
                    let wait_g = (mins(s) - arrive_m).max(0);
                    let on_time = arrive_m < mins(e);
                    let f: Vec<Subject> = subs.iter().copied().filter(|s| focus(&st).contains(s)).collect();
                    let subj = weakest(&st, st.year, &f, true).or_else(|| weakest(&st, st.year, &subs, false)).unwrap_or(subs[0]);
                    lesson = Some((subj, false, on_time));
                    busy_until = t + WALK_S + (wait_g as f64 / scale) as i64 + LESSON_S;
                } else if schooling
                    && catchups < lessons::CATCHUP_DAILY.get()
                    && lessons_today < FULL_LESSONS_PER_DAY.get()
                    && t + LESSON_S <= t1
                    && let Some(subj) = weakest(&st, st.year, &focus(&st), true).or_else(|| weakest(&st, st.year, &canon_subjects(st.year).0, false))
                {
                    // No class within the hour: a catch-up of the weakest subject.
                    catchups += 1;
                    lesson = Some((subj, true, true));
                    busy_until = t + LESSON_S;
                } else if kind.fights() {
                    kill_acc += KILLS_H * STEP_S as f32 / 3600.0;
                    while kill_acc >= 1.0 {
                        kill_acc -= 1.0;
                        week_kills += 1.0;
                        bump(&mut counters, "kill:wolf", 1);
                        bump(&mut counters, "kill:any", 1);
                        let lvl = enemy_level(st.cl);
                        let got = (kill_xp_base(lvl as u8, 1.0) * diff_mult(lvl, st.cl as i32)).round() as i64;
                        let (_, lost) = xp::grant(&mut st, got);
                        row.discarded += lost;
                    }
                }
            }
            st.lessons_today = lessons_today;
            t += STEP_S;
        }
        // The day's tasks.
        let pool: Vec<String> = pool_daily.iter().filter(|id| cat.quest(id).is_some_and(|q| q.min_year <= st.year)).cloned().collect();
        let offered = pick(&pool, crate::quests::tuning::DAILIES.get() as usize, &mut rng);
        for id in &offered {
            if kind.can_daily(id, lessons_today - if day == 0 { 3 } else { 0 }) {
                row.gold_in += task_gold(id);
                row.src[0] += task_gold(id);
                // rc136: what the task raised for the challenges (pages in the castle, the quester's beat).
                match id.as_str() {
                    "daily_goblins" => bump(&mut counters, "kill:goblin", 3),
                    "daily_spiders" => bump(&mut counters, "kill:spider", 3),
                    "daily_ashwinders" => bump(&mut counters, "kill:darkwizard", 3),
                    "daily_page" => {
                        bump(&mut counters, "page:hogwarts", 1);
                        week_pages += 1;
                    }
                    "daily_balloons" => bump(&mut counters, "col:balloon", 2),
                    _ => {}
                }
                row.hp_won += hp_of(id);
                week_dailies += 1;
            }
        }
        let (com, buy, purse_g, spent) = kind.lumps_at(gold);
        row.gold_in += com + buy + purse_g;
        row.src[2] += com;
        row.src[3] += buy;
        row.src[4] += purse_g;
        if kind.fights() {
            // Incursion goals: a happening every `happening_every_s`, the rotation's incursions, a reached goal's share.
            let rot = crate::quests::happenings::Kind::rotation();
            let inc = rot.iter().filter(|k| matches!(k, crate::quests::happenings::Kind::Incursion { .. })).count() as f32 / rot.len() as f32;
            let per = crate::quests::tuning::HAPPENING_GOAL_GOLD.get() as f32 * crate::quests::tuning::INCURSION_GOAL_GOLD_SHARE.get();
            let n = (t1 - t0) as f32 / crate::quests::tuning::HAPPENING_EVERY_S.get();
            // rc147: at most `quests.happening_goal_daily_max` paid goals a day (0: no cap).
            let cap = crate::quests::tuning::HAPPENING_GOAL_DAILY_MAX.get();
            let goals = if cap > 0 { (n * inc).min(cap as f32) } else { n * inc };
            row.gold_in += (goals * per).round() as u32;
            row.src[5] += (goals * per).round() as u32;
        }
        // rc136: the challenge tiers the day reached (HL's definitions, galleons at `gold.challenge`).
        for (ci, c) in cat.challenges.iter().enumerate().filter(|(_, c)| c.unavailable.is_none()) {
            let n = counters.get(&c.counter).copied().unwrap_or(0);
            for (t, (need, _, rewards)) in c.tiers.iter().enumerate() {
                if n >= *need && paid.insert((ci, t)) {
                    let g = challenge_pay(rewards, t, gold.challenge);
                    row.gold_in += g;
                    row.src[7] += g;
                }
            }
        }
        row.gold_out += spent;
        purse += row.gold_in as i64 - row.gold_out as i64;
        row.purse = purse;
        row.short = short_count(&st);
        row.year = st.year;
        row.cl = st.cl;
        row.weekdays = weekdays_seen.len() as u32;
        let _ = week_hp;
        out.days.push(row);
    }
    out.kp_end = canon_subjects(1).0.iter().map(|s| (*s, st.subjects.get(&(*s, 1)).map_or(0, |r| r.kp))).collect();
    out.kp_end_y2 = canon_subjects(2).0.iter().map(|s| (*s, st.subjects.get(&(*s, 2)).map_or(0, |r| r.kp))).collect();
    for y in 1..=7u8 {
        let (core, el) = canon_subjects(y);
        out.kp_by_year.push((y, core.iter().chain(el.iter()).map(|s| (*s, st.subjects.get(&(*s, y)).map_or(0, |r| r.kp))).collect()));
    }
    out
}

/// `school.truancy_lead_min` (game minutes) as the sim reads it.
const TRUANCY_LEAD_MIN_V: i64 = 20;

fn median(v: &mut [i64]) -> i64 {
    v.sort();
    v[v.len() / 2]
}

/// rc133: the gold levers rc124 measured at give rc132's measured lumps, and `Gold::TODAY` is the properties'
/// defaults (rc140: repeat 0.6, dungeon 20; its lumps are the same or smaller, never larger).
#[test]
fn todays_levers_are_the_measured_lumps() {
    for k in Kind::ALL {
        assert_eq!(k.lumps_at(&Gold::RC124), k.lumps(), "{k:?}");
        let (now, then) = (k.lumps_at(&Gold::TODAY), k.lumps());
        assert!(now.0 == then.0 && now.1 <= then.1 && now.2 <= then.2 && now.3 == then.3, "{k:?}: {now:?} vs {then:?}");
    }
    // rc140: a fighter fills the 20 g dungeon day; the buy-back is unchanged; the quester's 14 g purse is under 20.
    assert_eq!(Kind::Fighter.lumps_at(&Gold::TODAY), (6, 60, 20, 20));
    assert_eq!(Kind::Gatherer.lumps_at(&Gold::TODAY), Kind::Gatherer.lumps());
    assert_eq!(Kind::Quester.lumps_at(&Gold::TODAY), Kind::Quester.lumps());
    assert_eq!(Gold::TODAY.buyback, (crate::economy::BUYBACK_DAILY.get(), crate::economy::BUYBACK_DAILY_MAX.get()));
    assert_eq!(Gold::TODAY.dungeon_max, crate::dungeon_loot::GOLD_DAILY_MAX.get());
    // rc136: the quest levers.
    assert_eq!(Gold::TODAY.repeat, crate::quests::tuning::REPEAT_GOLD_SCALE.get());
    assert_eq!(Gold::TODAY.one_time, crate::quests::tuning::ONE_TIME_GOLD_SCALE.get());
    assert_eq!(Gold::TODAY.challenge, crate::quests::tuning::CHALLENGE_GOLD_PER_TIER.get());
    // The first hour at rc124's levers is its measured 478 g, and its constants are the catalog's (hand-written tasks).
    let (cat, _) = content::build_with(None, &Default::default(), Gold::TODAY.one_time, 1.0);
    assert_eq!(first_hour_delta(&cat, &Gold::RC124), [0; 5]);
    assert_eq!(start_purse(&cat, &Gold::RC124), FIRST_HOUR_END);
    // rc140: at today's defaults the first hour pays 14 g less: Attend a Class 15 -> 9, the page 20 -> 12; the 14 g
    // purse is under 20.
    assert_eq!(first_hour_delta(&cat, &Gold::TODAY), [0, -14, 0, 0, 0]);
    assert_eq!(start_purse(&cat, &Gold::TODAY), FIRST_HOUR_END_TODAY);
    // The live catalog pays the tasks at the property (the 35 g at 0.6).
    let (live, _) = content::build(None, &Default::default());
    assert_eq!(FIRST_HOUR_DAILIES.iter().map(|id| live.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let Reward::Gold(x) = r { *x } else { 0 }).sum::<u32>())).sum::<u32>(), 21, "9 + 12 at 0.6");
    let hand = hand_written_one_time();
    assert_eq!(FIRST_HOUR_QUESTS.iter().map(|(_, g)| g).sum::<u32>(), 440, "rc124: 190 starter + 190 side + 60 assignments at scale 1");
    let mut checked = 0;
    for (id, g) in FIRST_HOUR_QUESTS {
        if let Some(h) = hand(id) {
            assert_eq!(h, g, "{id}");
            checked += 1;
        }
    }
    assert!(checked >= 6, "the catalog has most of the first hour's quests ({checked})");
    assert_eq!(FIRST_HOUR_DAILIES.iter().map(|id| cat.quest(id).map_or(0, |q| q.rewards.iter().map(|r| if let Reward::Gold(x) = r { *x } else { 0 }).sum::<u32>())).sum::<u32>(), 35, "rc124: 2 dailies 35 g");
    assert_eq!(challenge_pay(&[Reward::Gold(1), Reward::HousePoints(2), Reward::Gold(1)], 2, 20), 120);
}

#[test]
#[ignore = "rc132 first-week tables: cargo test -p server first_week -- --ignored --nocapture"]
fn first_week() {
    let Some(db) = game_db() else {
        println!("first_week: no HL data on this machine; skipped");
        return;
    };
    assert_eq!(TRUANCY_LEAD_MIN_V, crate::school::discipline::TRUANCY_LEAD_MIN.get() as i64, "the sim's lead is the property's");
    let school = SchoolData::load(&db, [0.0; 3]).expect("school data");
    let cat = catalog(&db, &Gold::TODAY);
    println!("Year 1 timetable (weekdays):");
    for (s, e, subs) in slots_of(&school.classes, 1, 1) {
        println!("  {}-{} {:?}", hhmm_label(s), hhmm_label(e), subs);
    }
    println!("Year 2 timetable (weekdays):");
    for (s, e, subs) in slots_of(&school.classes, 2, 1) {
        println!("  {}-{} {:?}", hhmm_label(s), hhmm_label(e), subs);
    }
    let phases: Vec<(u8, i64)> = (0..7u8).flat_map(|wd| (0..6).map(move |k| (wd, k * 240))).collect();
    // rc133: the guide-followers take the guide's class (`OPENHL_GUIDE_SHORT_CLASS=0`: rc132's next class).
    let default_rule = if crate::quests::guide::short_class() { Rule::ShortFree } else { Rule::Next };
    println!("guide rule: {default_rule:?}");
    let mut summary = vec![];
    for kind in Kind::ALL {
        let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run(kind, &school, &cat, *wd, *m, i as u64, crate::school::discipline::TRUANCY_WEEK_MAX.get(), default_rule)).collect();
        // Per day: medians over the phases.
        println!("\n{} (median of {} phases; day 0 = the second hour)", kind.label(), runs.len());
        println!("| day | game weekdays | lessons tt / catch-up | KP | subjects short | Year | CL | XP discarded | truancies | HP lost | detentions | HP won | gold in | gold out | purse |");
        println!("|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
        for d in 0..DAYS as usize {
            let col = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|r| f(&r.days[d])).collect::<Vec<_>>());
            println!(
                "| {d} | {} | {} / {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                col(&|r| r.weekdays as i64),
                col(&|r| r.timetabled as i64),
                col(&|r| r.catchups as i64),
                col(&|r| r.kp),
                col(&|r| r.short as i64),
                col(&|r| r.year as i64),
                col(&|r| r.cl as i64),
                col(&|r| r.discarded),
                col(&|r| r.truancies as i64),
                col(&|r| r.hp_lost as i64),
                col(&|r| r.detentions as i64),
                col(&|r| r.hp_won as i64),
                col(&|r| r.gold_in as i64),
                col(&|r| r.gold_out as i64),
                col(&|r| r.purse),
            );
        }
        let el: Vec<i64> = runs.iter().map(|r| r.eligible_day.unwrap_or(99)).collect();
        let pr: Vec<i64> = runs.iter().map(|r| r.promoted_day.unwrap_or(99)).collect();
        let week = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|r| r.days[1..8].iter().map(f).sum::<i64>()).collect::<Vec<_>>());
        let cap_day = median(&mut runs.iter().map(|r| r.days.iter().position(|d| d.cl >= cl_cap(1)).map_or(99, |p| p as i64)).collect::<Vec<_>>());
        let range = |v: &[i64]| format!("{} ({}-{})", median(&mut v.to_vec()), v.iter().min().unwrap(), v.iter().max().unwrap());
        summary.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            kind.label(),
            range(&el),
            range(&pr),
            cap_day,
            week(&|d| d.truancies as i64),
            week(&|d| d.hp_lost as i64),
            week(&|d| d.detentions as i64),
            week(&|d| d.hp_won as i64),
            week(&|d| d.gold_in as i64),
            week(&|d| d.gold_out as i64),
            median(&mut runs.iter().map(|r| r.days.last().unwrap().purse).collect::<Vec<_>>()),
        ));
        if let Some(r) = runs.iter().find(|r| r.promoted_day.is_some()) {
            println!("exam: {}", r.exam_grade);
        }
        // rc133: income by source (medians over the phases): days 0-2, the week (days 1-7), a day from day 3.
        let src = |i: usize, days: std::ops::Range<usize>| median(&mut runs.iter().map(|r| r.days[days.clone()].iter().map(|d| d.src[i] as i64).sum::<i64>()).collect::<Vec<_>>());
        let cells: Vec<String> = (0..SOURCES.len()).map(|i| format!("{} {} / {} / {:.0}", SOURCES[i], src(i, 0..3), src(i, 1..8), src(i, 3..DAYS as usize) as f32 / (DAYS - 3) as f32)).collect();
        println!("gold by source (days 0-2 / week / a day from day 3): {}", cells.join("; "));
        let kp: Vec<String> = canon_subjects(1).0.iter().map(|s| format!("{} {}", s.key(), median(&mut runs.iter().map(|r| r.kp_end.iter().find(|x| x.0 == *s).map_or(0, |x| x.1)).collect::<Vec<_>>()))).collect();
        println!("Year 1 Knowledge at the end (median): {}", kp.join(", "));
    }
    println!("\n99 = not within the {DAYS} days. Week = days 1-7.");
    println!("| player | eligible on day (median, range) | promoted on day | CL at the Year 1 cap on day | truancies a week | HP lost a week | detentions a week | HP won a week | gold in a week | gold out a week | purse day {} |", DAYS - 1);
    println!("|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n{}", summary.join("\n"));
    // `school.truancy_week_max` for the students who skip school.
    println!("\n| player | school.truancy_week_max | truancies a week | HP lost a week | detentions a week |\n|---|---:|---:|---:|---:|");
    for kind in [Kind::Fighter, Kind::Gatherer, Kind::Chooser] {
        for cap in [0u32, 2, 4, 6] {
            let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run(kind, &school, &cat, *wd, *m, i as u64, cap, Rule::Next)).collect();
            let week = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|r| r.days[1..8].iter().map(f).sum::<i64>()).collect::<Vec<_>>());
            println!("| {} | {cap} | {} | {} | {} |", kind.label(), week(&|d| d.truancies as i64), week(&|d| d.hp_lost as i64), week(&|d| d.detentions as i64));
        }
    }
    // rc133: the guide's class rule, for the students who follow it.
    println!("\n| player | guide rule | eligible on day | promoted on day | promoted in {DAYS} days | truancies a week | HP lost a week | detentions a week | HP won a week | Year 1 Knowledge at the end |\n|---|---|---|---|---:|---:|---:|---:|---:|---|");
    for kind in [Kind::Quester, Kind::FighterSchool, Kind::GathererSchool, Kind::FighterCap] {
        for rule in [Rule::Next, Rule::Short, Rule::ShortFree, Rule::Cover] {
            let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run(kind, &school, &cat, *wd, *m, i as u64, 0, rule)).collect();
            let week = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|r| r.days[1..8].iter().map(f).sum::<i64>()).collect::<Vec<_>>());
            let range = |v: Vec<i64>| format!("{} ({}-{})", median(&mut v.clone()), v.iter().min().unwrap(), v.iter().max().unwrap());
            let kp: Vec<String> = canon_subjects(1).0.iter().map(|s| format!("{} {}", s.key(), median(&mut runs.iter().map(|r| r.kp_end.iter().find(|x| x.0 == *s).map_or(0, |x| x.1)).collect::<Vec<_>>()))).collect();
            println!(
                "| {} | {rule:?} | {} | {} | {} of {} | {} | {} | {} | {} | {} |",
                kind.label(),
                range(runs.iter().map(|r| r.eligible_day.unwrap_or(99)).collect()),
                range(runs.iter().map(|r| r.promoted_day.unwrap_or(99)).collect()),
                runs.iter().filter(|r| r.promoted_day.is_some()).count(),
                runs.len(),
                week(&|d| d.truancies as i64),
                week(&|d| d.hp_lost as i64),
                week(&|d| d.detentions as i64),
                week(&|d| d.hp_won as i64),
                kp.join(", ")
            );
        }
    }
    // rc133: week-one gold levers. Shop prices from the real catalog (sim_audit's world).
    let w = super::sim_audit::world_of(&db);
    let price = |i: &str| w.rest_buy(i).map_or("-".to_owned(), |p| format!("{p} g"));
    let ingredients = |potion: &str| w.cat.potions.get(potion).map(|r| r.ingredients.iter().map(|(i, q)| w.rest_buy(i).unwrap_or(0) * q).sum::<u32>() / r.yield_qty.max(1));
    // HL's Wiggenweld is `WoundCleaning` (Horklump Juice and Dittany).
    println!("\nprices at rest: Wiggenweld (WoundCleaning) {}, its ingredients {:?} g, Edurus {}, Dittany_Seed {}, Mallowsweet_Seed {}, CreatureFeed {}, Floo Powder {}", price("WoundCleaning"), ingredients("WoundCleaning"), price("Edurus"), price("Dittany_Seed"), price("Mallowsweet_Seed"), price("CreatureFeed"), price(shared::inventory::FLOO_POWDER_ID));
    let floor = ingredients("WoundCleaning").unwrap_or(30).max(Gold::TODAY.potion);
    let options: Vec<(&str, Gold)> = vec![
        ("today", Gold::TODAY),
        ("(a) shops.brew_cost_floor: the fighter's Wiggenweld at its ingredients", Gold { potion: floor, ..Gold::TODAY }),
        ("(a) plots.seed_harvests 3 -> 1: a grower buys 3x the seeds", Gold { seeds_mul: 3, ..Gold::TODAY }),
        ("(a) both, and a fighter drinks 3 Wiggenweld a day", Gold { potion: 3 * floor, seeds_mul: 3, ..Gold::TODAY }),
        ("(b) Floo: 8 powder a day bought (fighter, gatherer; assumed)", Gold { floo: 8 * crate::economy::FLOO_PRICE_HOGSMEADE.get(), ..Gold::TODAY }),
        ("(c) a first exam sitting at 250 g x Year", Gold { exam_fee: 250, ..Gold::TODAY }),
        ("(d) rc124's defaults (before rc140; the (d) rows move from these)", Gold::RC124),
        ("(d) economy.buyback_daily 30", Gold { buyback: (30, 100), ..Gold::RC124 }),
        ("(d) economy.buyback_daily 30, buyback_daily_max 50 (recommended)", Gold { buyback: (30, 50), ..Gold::RC124 }),
        ("(d) economy.buyback_daily 20, buyback_daily_max 30", Gold { buyback: (20, 30), ..Gold::RC124 }),
        ("(d) dungeon_loot.gold_daily_max 20", Gold { dungeon_max: 20, ..Gold::RC124 }),
        ("(d) quests.repeat_gold_scale 0.5 (rc136: dailies and weeklies)", Gold { repeat: 0.5, ..Gold::RC124 }),
        ("(d) buyback_daily 30 / max 50 and gold_daily_max 20", Gold { buyback: (30, 50), dungeon_max: 20, ..Gold::RC124 }),
    ];
    // The sim's sellers stop at the day's full-price buy-back; one who sells more gets `economy.buyback_over_frac` of the rest.
    let pay = |sales: u32, (d, m): (u32, u32)| crate::economy::buyback(sales, 1, 0, d, crate::economy::BUYBACK_OVER_FRAC.get(), m, true).pay;
    println!(
        "buy-back pay by a day's sales at full price (today 60/100 -> 45/75 -> 30/50): {}",
        [24u32, 60, 120, 200, 460, 1000].iter().map(|s| format!("{s} g: {} -> {} -> {}", pay(*s, Gold::TODAY.buyback), pay(*s, (45, 75)), pay(*s, (30, 50)))).collect::<Vec<_>>().join(", ")
    );
    println!("\n| option | {} |\n|---|{}", Kind::ALL.iter().map(|k| format!("{} purse day {} (in / out a week)", k.label(), DAYS - 1)).collect::<Vec<_>>().join(" | "), "---:|".repeat(Kind::ALL.len()));
    for (name, g) in &options {
        let cells: Vec<String> = Kind::ALL
            .iter()
            .map(|k| {
                let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run_gold(*k, &school, &cat, *wd, *m, i as u64, crate::school::discipline::TRUANCY_WEEK_MAX.get(), default_rule, g)).collect();
                let week = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|r| r.days[1..8].iter().map(f).sum::<i64>()).collect::<Vec<_>>());
                format!("{} ({} / {})", median(&mut runs.iter().map(|r| r.days.last().unwrap().purse).collect::<Vec<_>>()), week(&|d| d.gold_in as i64), week(&|d| d.gold_out as i64))
            })
            .collect();
        println!("| {name} | {} |", cells.join(" | "));
    }
    // When an eligible student can first sit (a session holding Saturday's enrolment), in real days.
    let waits: Vec<i64> = phases.iter().enumerate().map(|(i, (wd, m))| run(Kind::Chooser, &school, &cat, *wd, *m, i as u64, 0, Rule::Next)).filter_map(|r| Some(r.promoted_day? - r.eligible_day?)).collect();
    if !waits.is_empty() {
        println!("\nchooser: real days from eligible to promoted over {} of {} phases: median {}, range {}-{}", waits.len(), phases.len(), median(&mut waits.clone()), waits.iter().min().unwrap(), waits.iter().max().unwrap());
    }
}

/// rc135 (`scratch\notes\rc135-year2-protocol.md`): weeks 1-4 (days 0-28) through promotion into Year 2 and out of it,
/// at 2 h a day, alone. The same players, rules and lumps as [`first_week`].
#[test]
#[ignore = "rc135 Year 2 tables: cargo test -p server year_two -- --ignored --nocapture"]
fn year_two() {
    let Some(db) = game_db() else {
        println!("year_two: no HL data on this machine; skipped");
        return;
    };
    const LONG: i64 = 29;
    let school = SchoolData::load(&db, [0.0; 3]).expect("school data");
    let cat = catalog(&db, &Gold::TODAY);
    println!("Year 2 timetable (weekdays):");
    for (s, e, subs) in slots_of(&school.classes, 2, 1) {
        println!("  {}-{} {:?} teaches {:?}", hhmm_label(s), hhmm_label(e), subs, subs.iter().map(|x| teaches(*x, 2)).collect::<Vec<_>>());
    }
    println!("Year 2 quests: {:?}", cat.quests.iter().filter(|q| q.min_year == 2).map(|q| format!("{} ({:?})", q.id, q.kind)).collect::<Vec<_>>());
    println!("Year 3 quests: {:?}", cat.quests.iter().filter(|q| q.min_year == 3).map(|q| format!("{} ({:?})", q.id, q.kind)).collect::<Vec<_>>());
    let phases: Vec<(u8, i64)> = (0..7u8).flat_map(|wd| (0..6).map(move |k| (wd, k * 240))).collect();
    let rule = if crate::quests::guide::short_class() { Rule::ShortFree } else { Rule::Next };
    let mut summary = vec![];
    for kind in [Kind::Quester, Kind::Chooser, Kind::FighterSchool, Kind::GathererSchool, Kind::FighterCap, Kind::Fighter] {
        let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run_days(kind, &school, &cat, *wd, *m, i as u64, crate::school::discipline::TRUANCY_WEEK_MAX.get(), rule, &Gold::TODAY, LONG)).collect();
        let n = runs.len();
        println!("\n{} (median of {n} phases)", kind.label());
        println!("| week | days | Year at end | CL at end | lessons tt / catch-up | KP | subjects short | XP discarded | truancies | HP won | gold in | gold out | purse at end |");
        println!("|---:|---|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|");
        for w in 0..5usize {
            let r = if w == 0 { 0..1 } else { (w * 7 - 6)..(w * 7 + 1) };
            let sum = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|x| x.days[r.clone()].iter().map(f).sum::<i64>()).collect::<Vec<_>>());
            let last = |f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|x| f(&x.days[r.end - 1])).collect::<Vec<_>>());
            println!(
                "| {w} | {}-{} | {} | {} | {} / {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                r.start,
                r.end - 1,
                last(&|d| d.year as i64),
                last(&|d| d.cl as i64),
                sum(&|d| d.timetabled as i64),
                sum(&|d| d.catchups as i64),
                sum(&|d| d.kp),
                last(&|d| d.short as i64),
                sum(&|d| d.discarded),
                sum(&|d| d.truancies as i64),
                sum(&|d| d.hp_won as i64),
                sum(&|d| d.gold_in as i64),
                sum(&|d| d.gold_out as i64),
                last(&|d| d.purse)
            );
        }
        let day_of = |f: &dyn Fn(&Run) -> Option<i64>| {
            let v: Vec<i64> = runs.iter().map(|r| f(r).unwrap_or(99)).collect();
            format!("{} ({}-{}; {} of {n})", median(&mut v.clone()), v.iter().min().unwrap(), v.iter().max().unwrap(), v.iter().filter(|d| **d < 99).count())
        };
        let el = |y: u8| move |r: &Run| r.eligible_by_year.iter().find(|x| x.0 == y).map(|x| x.1);
        let pr = |y: u8| move |r: &Run| r.promotions.iter().find(|x| x.0 == y).map(|x| x.1);
        let in_y2: Vec<i64> = runs.iter().filter_map(|r| Some(pr(3)(r)? - pr(2)(r)?)).collect();
        let cap2 = day_of(&|r: &Run| r.days.iter().position(|d| d.year == 2 && d.cl >= cl_cap(2)).map(|p| p as i64));
        let spells: Vec<String> = ["Vanishment", "Expelliarmus", "Flipendo", "Accio", "Incendio", "Disillusionment"]
            .iter()
            .map(|k| format!("{k} {}", day_of(&|r: &Run| r.spells.iter().find(|s| s.0 == *k).map(|s| s.1))))
            .collect();
        println!("Year 2 spells, day learned: {}", spells.join("; "));
        let kp: Vec<String> = canon_subjects(2).0.iter().map(|s| format!("{} {}", s.key(), median(&mut runs.iter().map(|r| r.kp_end_y2.iter().find(|x| x.0 == *s).map_or(0, |x| x.1)).collect::<Vec<_>>()))).collect();
        println!("Year 2 Knowledge at day {} (median): {}", LONG - 1, kp.join(", "));
        let xp_y2 = median(&mut runs.iter().map(|r| r.days.iter().filter(|d| d.year == 2).map(|d| d.discarded).sum::<i64>()).collect::<Vec<_>>());
        let days_y2 = median(&mut runs.iter().map(|r| r.days.iter().filter(|d| d.year == 2).count() as i64).collect::<Vec<_>>());
        summary.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {xp_y2} | {} |",
            kind.label(),
            day_of(&el(1)),
            day_of(&pr(2)),
            day_of(&el(2)),
            day_of(&pr(3)),
            if in_y2.is_empty() { "-".into() } else { format!("{} ({}-{})", median(&mut in_y2.clone()), in_y2.iter().min().unwrap(), in_y2.iter().max().unwrap()) },
            days_y2,
            cap2,
            median(&mut runs.iter().map(|r| r.days.last().unwrap().purse).collect::<Vec<_>>()),
        ));
    }
    println!("\n99 = not within days 0-{}. Days as `day (min-max; phases that got there of 42)`.", LONG - 1);
    println!("| player | Y1 exam-ready | promoted to Y2 | Y2 exam-ready | promoted to Y3 | days in Y2 (promoted both) | days spent in Y2 by day {} | CL 20 cap in Y2 on day | XP discarded in Y2 | purse day {} |", LONG - 1, LONG - 1);
    println!("|---|---|---|---|---|---|---:|---|---:|---:|\n{}", summary.join("\n"));
    // rc133's recommended buy-back (30 / 50) carried to week 4.
    let kinds = [Kind::Quester, Kind::Chooser, Kind::FighterSchool, Kind::GathererSchool, Kind::Fighter, Kind::Gatherer];
    println!("\n| gold | {} |\n|---|{}", kinds.iter().map(|k| format!("{} purse day {} (in a week, weeks 2-4)", k.label(), LONG - 1)).collect::<Vec<_>>().join(" | "), "---:|".repeat(kinds.len()));
    for (name, g) in [("today (rc140)", Gold::TODAY), ("rc124's defaults (before rc140)", Gold::RC124), ("buyback_daily 30 / max 50 (rc133)", Gold { buyback: (30, 50), ..Gold::RC124 }), ("and dungeon_loot.gold_daily_max 20", Gold { buyback: (30, 50), dungeon_max: 20, ..Gold::RC124 })] {
        let cells: Vec<String> = kinds
            .iter()
            .map(|k| {
                let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run_days(*k, &school, &cat, *wd, *m, i as u64, crate::school::discipline::TRUANCY_WEEK_MAX.get(), rule, &g, LONG)).collect();
                let wk = median(&mut runs.iter().map(|r| r.days[8..LONG as usize].iter().map(|d| d.gold_in as i64 - d.gold_out as i64).sum::<i64>() / 3).collect::<Vec<_>>());
                format!("{} ({wk:+})", median(&mut runs.iter().map(|r| r.days.last().unwrap().purse).collect::<Vec<_>>()))
            })
            .collect();
        println!("| {name} | {} |", cells.join(" | "));
    }
}

/// rc136 (`scratch\notes\rc136-gold-protocol.md`): the purse under the gold levers as explicit values (properties
/// can't be set in tests): day 9 and day 28, gold in / out a week by source, the first hour's move, and the day each
/// rung of the price ladder is affordable (bought in order, nothing else spent).
#[test]
#[ignore = "rc136 gold lever tables: cargo test -p server gold_levers -- --ignored --nocapture"]
fn gold_levers() {
    let Some(db) = game_db() else {
        println!("gold_levers: no HL data on this machine; skipped");
        return;
    };
    const LONG: i64 = 29;
    let school = SchoolData::load(&db, [0.0; 3]).expect("school data");
    let w = super::sim_audit::world_of(&db);
    let phases: Vec<(u8, i64)> = (0..7u8).flat_map(|wd| (0..6).map(move |k| (wd, k * 240))).collect();
    let rule = if crate::quests::guide::short_class() { Rule::ShortFree } else { Rule::Next };
    // The challenges as the sim pays them.
    let cat0 = catalog(&db, &Gold::TODAY);
    println!("HL challenges (counter: thresholds, g at 20 per tier; - = gear only):");
    for c in cat0.challenges.iter().filter(|c| c.unavailable.is_none()) {
        let tiers: Vec<String> = c.tiers.iter().enumerate().map(|(t, (n, _, r))| format!("{n}:{}", match challenge_pay(r, t, 20) { 0 => "-".into(), g => g.to_string() })).collect();
        println!("  {} ({}): {}", c.id, c.counter, tiers.join(" "));
    }
    for c in cat0.challenges.iter().filter(|c| c.unavailable.is_some()) {
        let tiers: Vec<String> = c.tiers.iter().enumerate().map(|(t, (n, _, r))| format!("{n}:{}", match challenge_pay(r, t, 20) { 0 => "-".into(), g => g.to_string() })).collect();
        println!("  (locked: {}) {} ({}): {}", c.unavailable.as_deref().unwrap_or(""), c.id, c.counter, tiers.join(" "));
    }
    let total: u32 = cat0.challenges.iter().filter(|c| c.unavailable.is_none()).map(|c| c.tiers.iter().enumerate().map(|(t, (_, _, r))| challenge_pay(r, t, 20)).sum::<u32>()).sum();
    println!("every trackable challenge tier's galleons together: {total} g (at 20 per tier)");
    // The ladder (shop prices at rest).
    let mut brooms: Vec<(String, u32)> = vec![];
    for v in w.vendors.vendor_ids() {
        for l in w.vendors.lines(&v) {
            if w.items.item_type(&l.item_id).as_deref() == Some("Broom") && !brooms.iter().any(|b| b.0 == l.item_id) {
                brooms.push((l.item_id.clone(), w.rest_buy(&l.item_id).unwrap_or(l.price)));
            }
        }
    }
    brooms.sort_by_key(|b| b.1);
    println!("brooms at rest: {brooms:?}");
    let up = |i: &str| w.rest_buy(i).unwrap_or(0);
    let titles = crate::sinks::titles();
    let ladder: Vec<(String, u32)> = vec![
        (format!("broom {}", brooms.first().map_or("-", |b| b.0.as_str())), brooms.first().map_or(0, |b| b.1)),
        ("Broom_Upgrade1".into(), up("Broom_Upgrade1")),
        (format!("title {}", titles[0].0), titles[0].1),
        ("Broom_Upgrade2".into(), up("Broom_Upgrade2")),
        ("Broom_Upgrade3".into(), up("Broom_Upgrade3")),
        (format!("title {}", titles.last().unwrap().0), titles.last().unwrap().1),
    ];
    println!("ladder (in order, cumulative): {}", ladder.iter().scan(0, |c, (n, p)| { *c += p; Some(format!("{n} {p} ({c})")) }).collect::<Vec<_>>().join(", "));
    let combos: Vec<(&str, Gold)> = vec![
        ("rc124 defaults (before rc140)", Gold::RC124),
        ("today (rc140: repeat 0.6 + dungeon 20)", Gold::TODAY),
        ("repeat 0.5 + buy-back 45/75 + dungeon 20 (rc140's first package; trips three gates)", Gold { repeat: 0.5, buyback: (45, 75), dungeon_max: 20, ..Gold::RC124 }),
        ("repeat 0.5", Gold { repeat: 0.5, ..Gold::RC124 }),
        ("repeat 0.35", Gold { repeat: 0.35, ..Gold::RC124 }),
        ("buy-back 30/50", Gold { buyback: (30, 50), ..Gold::RC124 }),
        ("repeat 0.5 + buy-back 30/50", Gold { repeat: 0.5, buyback: (30, 50), ..Gold::RC124 }),
        ("repeat 0.5 + buy-back 30/50 + dungeon 20", Gold { repeat: 0.5, buyback: (30, 50), dungeon_max: 20, ..Gold::RC124 }),
        ("repeat 0.35 + buy-back 30/50 + dungeon 20", Gold { repeat: 0.35, buyback: (30, 50), dungeon_max: 20, ..Gold::RC124 }),
        ("repeat 0.5 + dungeon 20", Gold { repeat: 0.5, dungeon_max: 20, ..Gold::RC124 }),
        ("repeat 0.5 + buy-back 30/50 + dungeon 20 + challenge 10", Gold { repeat: 0.5, buyback: (30, 50), dungeon_max: 20, challenge: 10, ..Gold::RC124 }),
    ];
    let kinds = Kind::ALL;
    let mut summary: Vec<String> = vec![];
    for (name, g) in &combos {
        let cat = catalog(&db, g);
        let fh = first_hour_delta(&cat, g);
        println!("\n## {name}\nfirst hour: purse {} g (rc124 478 at its levers; one-time {:+}, dailies {:+}, buy-back {:+}, dungeon {:+}, challenges {:+})", start_purse(&cat, g), fh[0], fh[1], fh[2], fh[3], fh[4]);
        println!("| player | day 9 | day 28 | week 1 in / out | week 2 | week 3 | week 4 | a week by source, weeks 2-4 ({}) | ladder: day each rung is affordable (weeks past day 28 at the week-2-4 rate) |", SOURCES.join(" / "));
        println!("|---|---:|---:|---|---|---|---|---|---|");
        let mut cells = vec![];
        for k in kinds {
            let runs: Vec<Run> = phases.iter().enumerate().map(|(i, (wd, m))| run_days(k, &school, &cat, *wd, *m, i as u64, crate::school::discipline::TRUANCY_WEEK_MAX.get(), rule, g, LONG)).collect();
            let purse_at = |d: usize| median(&mut runs.iter().map(|r| r.days[d].purse).collect::<Vec<_>>());
            let wk = |w: usize, f: &dyn Fn(&DayRow) -> i64| median(&mut runs.iter().map(|r| r.days[(w * 7 - 6)..(w * 7 + 1)].iter().map(f).sum::<i64>()).collect::<Vec<_>>());
            let weeks: Vec<String> = (1..=4).map(|x| format!("{} / {}", wk(x, &|d| d.gold_in as i64), wk(x, &|d| d.gold_out as i64))).collect();
            let src: Vec<String> = (0..SOURCES.len()).map(|i| (median(&mut runs.iter().map(|r| r.days[8..LONG as usize].iter().map(|d| d.src[i] as i64).sum::<i64>()).collect::<Vec<_>>()) / 3).to_string()).collect();
            let net_wk = median(&mut runs.iter().map(|r| r.days[8..LONG as usize].iter().map(|d| d.gold_in as i64 - d.gold_out as i64).sum::<i64>() / 3).collect::<Vec<_>>());
            // The median purse by day, and the first day it covers each rung's cumulative price.
            let path: Vec<i64> = (0..LONG as usize).map(purse_at).collect();
            let mut cum = 0i64;
            let rungs: Vec<String> = ladder
                .iter()
                .map(|(_, p)| {
                    cum += *p as i64;
                    match path.iter().position(|x| *x >= cum) {
                        Some(d) => format!("d{d}"),
                        None if net_wk > 0 => format!("~{:.0} wk", 4.0 + (cum - path[LONG as usize - 1]) as f64 / net_wk as f64),
                        None => "never".into(),
                    }
                })
                .collect();
            println!("| {} | {} | {} | {} | {} | {} ({net_wk:+} net) | {} |", k.label(), purse_at(9), purse_at(LONG as usize - 1), weeks[0], weeks[1..].join(" | "), src.join(" / "), rungs.join(" "));
            cells.push(format!("{} / {}", purse_at(9), purse_at(LONG as usize - 1)));
        }
        summary.push(format!("| {name} | {} | {} |", start_purse(&cat, g), cells.join(" | ")));
    }
    println!("\n| levers | first hour end | {} |\n|---|---:|{}", kinds.iter().map(|k| format!("{} day 9 / day 28", k.label())).collect::<Vec<_>>().join(" | "), "---:|".repeat(kinds.len()));
    println!("{}", summary.join("\n"));
}

/// rc136: every way to spend gold the server has, with its price at today's settings (the shops at rest by HL item
/// type; the other sinks from their properties), and the house projects' rows only a shop sells.
#[test]
#[ignore = "rc136 spending inventory: cargo test -p server gold_sinks -- --ignored --nocapture"]
fn gold_sinks() {
    let Some(db) = game_db() else {
        println!("gold_sinks: no HL data on this machine; skipped");
        return;
    };
    let w = super::sim_audit::world_of(&db);
    // HL item type -> (item, rest price, vendors)
    let mut by: std::collections::BTreeMap<String, Vec<(String, u32, Vec<String>)>> = Default::default();
    for v in w.vendors.vendor_ids() {
        for l in w.vendors.lines(&v) {
            let ty = w.items.item_type(&l.item_id).unwrap_or_else(|| "?".into());
            let list = by.entry(ty).or_default();
            match list.iter_mut().find(|e| e.0 == l.item_id) {
                Some(e) => e.2.push(v.clone()),
                None => list.push((l.item_id.clone(), w.rest_buy(&l.item_id).unwrap_or(l.price), vec![v.clone()])),
            }
        }
    }
    println!("| HL item type | items | price at rest (min / median / max g) | cheapest three | dearest three | vendors |\n|---|---:|---|---|---|---|");
    for (ty, mut items) in by {
        items.sort_by_key(|i| i.1);
        let p: Vec<u32> = items.iter().map(|i| i.1).collect();
        let mut vendors: Vec<String> = items.iter().flat_map(|i| i.2.clone()).collect();
        vendors.sort();
        vendors.dedup();
        let show = |s: &[(String, u32, Vec<String>)]| s.iter().map(|i| format!("{} {}", i.0, i.1)).collect::<Vec<_>>().join(", ");
        println!("| {ty} | {} | {} / {} / {} | {} | {} | {} |", items.len(), p[0], p[p.len() / 2], p[p.len() - 1], show(&items[..items.len().min(3)]), show(&items[items.len().saturating_sub(3)..]), vendors.join(", "));
    }
    println!("\ntitles {:?}; vault tiers {:?}", crate::sinks::titles(), crate::sinks::vault_tier_prices());
    println!("\n| house project | item | units | rest g a unit | units x price | sources |\n|---|---|---:|---:|---:|---|");
    for p in crate::school::house::parse_projects(&crate::school::house::PROJECTS.get()) {
        for (item, n) in &p.needs {
            let src = super::sim_audit::sources(&w, item);
            let price = w.rest_buy(item);
            println!("| {} | {item} | {n} | {} | {} | {} |", p.id, price.map_or("-".into(), |x| x.to_string()), price.map_or("-".into(), |x| (x * n).to_string()), src.join("; "));
        }
    }
    // The Loom (closed while the Room is: `loom.require_room`, `ror.enabled`): a piece worked to level 3 in both
    // stats, fee + materials at the shops' rest prices.
    let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let loom = super::loom::LoomCatalog::load(&conn);
    for r in [shared::inventory::Rarity::Rare, shared::inventory::Rarity::Epic, shared::inventory::Rarity::Legendary] {
        let mut cells = vec![];
        let mut total = 0u32;
        for stat in [shared::crafts::GearStat::Offence, shared::crafts::GearStat::Defence] {
            for level in 0..3u8 {
                if let Some((items, fee, master)) = super::loom::upgrade_cost(&loom, r, stat, level) {
                    let mats: u32 = items.iter().map(|(i, n)| w.rest_buy(i).unwrap_or(0) * n).sum();
                    total += fee + mats;
                    cells.push(format!("{stat:?} {}: {fee} g + {items:?} ({mats} g){}", level + 1, if master { ", master" } else { "" }));
                }
            }
        }
        let worked = shared::inventory::GearInst { off: 3, ..Default::default() };
        println!("Loom {r:?}: {total} g for 6 levels (+{:.0} % offence and defence a piece): {}", super::loom::bonus(&worked, r).0, cells.join("; "));
    }
    println!("\nrecipe cards (rest g, class Year):");
    for v in w.vendors.vendor_ids() {
        for l in w.vendors.lines(&v) {
            if w.items.item_type(&l.item_id).as_deref() == Some("Recipe_Potion") {
                println!("  {v} {} {} g, Year {:?}", l.item_id, w.rest_buy(&l.item_id).unwrap_or(l.price), crate::gathering::recipe_card_year(&w.cat, &l.item_id));
            }
        }
    }
}
