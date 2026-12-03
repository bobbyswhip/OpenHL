//! "Never lost" (docs/design/rp-loop.md §5): where an objective is, and what to do next.
//!
//! - [`waypoint`]: a world position for an objective, from the definition when it names a place,
//!   otherwise resolved live for this player: the next class of a subject in its HL classroom,
//!   your common room, the nearest Field Guide page you haven't found, the nearest Floo Flame you
//!   don't know, the nearest dungeon you haven't entered, the nearest enemy of the family, your
//!   house's chest, the nearest Merlin Trial.
//! - [`suggest`]: the "What should I do next?" list, always at least one entry, suited to the
//!   player's Year, place and the time of day: curfew → go home; a class about to start; the
//!   tracked quest; today's tasks; something nearby to find; a happening; the starter chain.

use std::{borrow::Cow, collections::HashSet};

use bevy::prelude::*;
use shared::{
    appearance::House,
    quests::{QuestState, Suggestion},
    school::{Subject, canon_subjects, hhmm_label, hhmm_min, in_window, kp_required},
};

use super::model::{Area, Book, Catalog, Matcher};
use crate::school::data::ClassDef;

/// The world facts the guide reads (references into the server's resources).
#[derive(Default)]
pub struct GuideWorld<'a> {
    pub school: Option<&'a crate::school::SchoolData>,
    /// (weekday 0-6, HHMM).
    pub clock: Option<(u8, u16)>,
    /// rc133: game days since the server's day 0 (`GameClock::days`), for [`crate::school::Student::truancy_from`].
    pub days: u32,
    pub curfew: (u16, u16),
    pub collectibles: Option<&'a crate::collectibles::CollectibleDb>,
    pub floo: Option<&'a crate::floo::FlooPoints>,
    pub dungeons: Option<&'a crate::dungeons::DungeonPoints>,
    /// Live hostile creatures in the Overland: (feet, family).
    pub creatures: Vec<(Vec3, &'static str)>,
    /// rc148: the Overland's sleeping enemy groups (volume centre, family, the group's health), where a fight is found
    /// when none is awake. rc149: and the range a player wakes it from (m).
    pub foes: Vec<(Vec3, &'static str, u32, f32)>,
    /// rc170: the Overland's cleared groups waiting to respawn (volume centre, family).
    pub respawns: Vec<(Vec3, &'static str)>,
    /// rc149: the Daedalian Keys placed so far: (cabinet, where the key waits). rc171-play: and the height between that
    /// point and its cabinet's keyhole (m).
    pub keys: Vec<(&'a str, Vec3, f32)>,
    /// rc170: the cabinet of the key this player is chasing (set per player).
    pub chasing: Option<Vec3>,
    /// rc149: the running lessons' book (catch-ups taken today).
    pub lessons: Option<&'a crate::school::lessons::Lessons>,
    /// A running happening: (title, where).
    pub happening: Option<(String, Option<Vec3>)>,
    /// Lore-loop §6: HL's names for the Keepers' trail (`super::isidora`).
    pub isidora: Option<&'a super::isidora::Texts>,
    /// Lore-loop §10: HL's Ancient Magic hotspots (`super::hotspots`; empty while the gate is off).
    pub hotspots: Option<&'a super::hotspots::Hotspots>,
    /// Lore-loop §8: the Term's Tale's act, said with a happening (`crate::tale::Tale::guide_line`).
    pub tale: Option<String>,
    /// rc134: students online (the early-to-class line needs a classmate).
    pub students: usize,
    /// rc168-gather: HL's harvest nodes and stations, for a harvest / brew step's marker.
    pub nodes: Option<crate::gathering::NodeGuide<'a>>,
}

/// The player, as the guide needs them.
pub struct Me<'a> {
    pub pos: Vec3,
    pub year: u8,
    pub house: House,
    pub area: Area,
    pub discovered: Option<&'a HashSet<String>>,
    pub chest: Option<Vec3>,
    pub book: &'a Book,
    /// Guidance pass: this player's economy chores (`super::econ_hints`), most pressing first.
    pub econ: &'a [Suggestion],
    /// rc132: why this student can't sit their exam yet (`school::exams::eligibility`); `None` when ready or unknown.
    pub exam_short: Option<&'a str>,
    /// rc133: the student's school record (the class to name, the Combat Level cap); `None` for tests and the ungated.
    pub student: Option<&'a crate::school::Student>,
    /// rc135: no other student online (a duel win can't be had).
    pub alone: bool,
    /// rc149: the player's claims (`collectibles::Collected`: the keys caught, `flying_key:<cabinet>`).
    pub caught: Option<&'a HashSet<String>>,
    /// rc149: in a dungeon, its chests this player can still open (that world's frame).
    pub chests: &'a [Vec3],
    /// rc149: one first step for each open system the player hasn't tried (`super::econ_hints::FirstSteps`).
    pub first: &'a [Suggestion],
    /// rc168-gather: the player's regrowth timers (a per-player node they picked is not ready).
    pub craft: Option<&'a crate::gathering::Crafting>,
    /// rc168-gather: the world they stand in (a dungeon's nodes are in its own frame).
    pub pw: Option<&'a shared::net::PlayerWorld>,
    /// rc168-gather: gathered goods to sell by owl: the nearest owl office and whether they stand at one
    /// (`super::econ_hints::SellLead`).
    pub sell: Option<(Vec3, bool)>,
    /// rc168-gather: a harvest step just completed with goods still in the bag (the sell lead may take the tracker).
    pub after_harvest: bool,
}

/// rc132: why an objective can't be worked on yet: passing an exam the student isn't ready to sit (Exam Season,
/// auto-tracked for a whole Year once the other quests are done, pointed at the Great Hall every day).
/// rc135: and a duel win while no other student is online (Hecat's Year 2 assignment).
/// rc148: and a trip to Hogsmeade while the student has no permission (Years 1-2 on a school day, curfew, a detention).
/// rc149: and a spell the student hasn't learned ("taught in Charms").
pub fn blocked<'a>(m: &Matcher, me: &Me<'a>, g: &GuideWorld) -> Option<Cow<'a, str>> {
    match m {
        Matcher::ExamPassed => me.exam_short.map(Cow::Borrowed),
        Matcher::DuelWin if me.alone => Some(Cow::Borrowed("needs another student online")),
        Matcher::Area(Area::Hogsmeade) if hogsmeade_permission() => {
            let (st, (day, hhmm)) = (me.student?, g.clock?);
            st.hogsmeade_permission(crate::store::now(), day, hhmm, g.curfew).err().map(Cow::Borrowed)
        }
        Matcher::Spell { spell: Some(k), .. } if spell_class() => unlearned(me, k).map(|s| Cow::Owned(format!("taught in {}", s.name()))),
        _ => None,
    }
}

/// rc149: the subject that teaches `key` when this student hasn't learned it (`None`: learned, or no record).
fn unlearned(me: &Me, key: &str) -> Option<Subject> {
    let st = me.student.filter(|s| s.loaded && s.gated)?;
    if st.learned.contains(key) || st.practice.contains(key) || shared::school::known_by_default(key, st.year) {
        return None;
    }
    shared::school::CURRICULUM.iter().find(|c| c.2.contains(&key)).map(|c| c.0)
}

/// rc149 (`scratch/notes/rc149-guide-protocol.md`): a step needing a spell not yet learned says where it is taught and points
/// at that class (`OPENHL_GUIDE_SPELL_CLASS=0`: the step and its waypoint as if it could be done, rc148).
pub fn spell_class() -> bool {
    shared::social::env_on("OPENHL_GUIDE_SPELL_CLASS")
}

/// rc149: why a step must wait ([`blocked`]) and where it points: its [`waypoint`], or for a spell not yet learned the
/// next class that teaches it today.
pub fn step_at<'a>(m: &Matcher, fixed: Option<Vec3>, me: &Me<'a>, g: &GuideWorld) -> (Option<Cow<'a, str>>, Option<Vec3>) {
    match blocked(m, me, g) {
        None => (None, waypoint(m, fixed, me, g)),
        Some(why) => {
            let at = match m {
                Matcher::Spell { spell: Some(k), .. } => unlearned(me, k).and_then(|s| next_class(g, me.year, Some(s.key()))).map(|c| c.3),
                _ => None,
            };
            (Some(why), at)
        }
    }
}

/// rc148: how much further than the nearest sleeping group the guide looks for an easier one (m).
const FOE_DETOUR_M: f32 = 300.0;

/// rc170: a group this close (m) is the fight, before any further one; else a group here waiting to respawn.
pub const NEAR_FOE_M: f32 = 150.0;

/// rc170: [`NEAR_FOE_M`] (`OPENHL_GUIDE_NEAR_FOES=0`: the easiest group up to [`FOE_DETOUR_M`] beyond the nearest, rc149).
pub fn near_foes() -> bool {
    shared::social::env_on("OPENHL_GUIDE_NEAR_FOES")
}

/// rc148: a "Defeat" step with no enemy awake points at a sleeping group (`OPENHL_GUIDE_DORMANT_FOES=0`: no
/// waypoint until one wakes, rc147).
pub fn dormant_foes() -> bool {
    shared::social::env_on("OPENHL_GUIDE_DORMANT_FOES")
}

/// rc148 (`scratch/notes/rc148-newplayer-protocol.md`): a Hogsmeade step waits for the student's permission
/// (`OPENHL_GUIDE_HOGSMEADE_PERMISSION=0`: the guide sends them anyway, rc147).
pub fn hogsmeade_permission() -> bool {
    shared::social::env_on("OPENHL_GUIDE_HOGSMEADE_PERMISSION")
}

/// rc149: a sleeping fight is weighed with every group that wakes beside it (`OPENHL_GUIDE_QUIET_FOES=0`: its own health, rc148).
pub fn quiet_foes() -> bool {
    shared::social::env_on("OPENHL_GUIDE_QUIET_FOES")
}

/// rc149: a dungeon chest step inside a dungeon points at one of its chests (`OPENHL_GUIDE_DUNGEON_CHEST=0`: the nearest
/// entrance in the Overland, rc148).
pub fn dungeon_chests() -> bool {
    shared::social::env_on("OPENHL_GUIDE_DUNGEON_CHEST")
}

/// rc171-play: a key's cabinet within this height of where it waits (m) counts as on its floor.
pub const KEY_LEVEL_M: f32 = 3.0;

/// rc171-play: the key marker prefers a key whose cabinet is on its own floor (`OPENHL_GUIDE_KEY_LEVEL=0`: the nearest key).
pub fn key_level() -> bool {
    shared::social::env_on("OPENHL_GUIDE_KEY_LEVEL")
}

/// rc149: "Catch a Daedalian Key" points at the nearest key not yet caught (`OPENHL_GUIDE_KEY_WAYPOINT=0`: no waypoint, rc148).
pub fn key_waypoint() -> bool {
    shared::social::env_on("OPENHL_GUIDE_KEY_WAYPOINT")
}

/// rc149: the health of every sleeping group (one per centre) a student standing at `at` wakes (within its wake range).
fn woken_health(foes: &[(Vec3, &'static str, u32, f32)], at: Vec3) -> u32 {
    let mut seen: Vec<Vec3> = vec![];
    let mut sum = 0;
    for (c, _, health, wake) in foes {
        if c.distance(at) < *wake && !seen.contains(c) {
            seen.push(*c);
            sum += health;
        }
    }
    sum
}

/// rc132: is the current objective of the quest `inst` [`blocked`]?
pub(super) fn blocked_quest(cat: &Catalog, book: &Book, inst: &str, me: &Me, g: &GuideWorld) -> bool {
    let Some(e) = book.entries.get(inst) else { return false };
    let Some(def) = cat.quest(&e.def) else { return false };
    def.objectives.iter().enumerate().find(|(i, o)| e.counts.get(*i).copied().unwrap_or(0) < o.need).is_some_and(|(_, o)| blocked(&o.matcher, me, g).is_some())
}

/// rc148: the quest the tracker follows: the auto-tracked one, unless the student didn't choose it and it is
/// [`blocked`]; then another starter step they can do now (the chain teaches the game), else none.
pub fn tracked_quest(cat: &Catalog, book: &Book, me: &Me, g: &GuideWorld) -> Option<String> {
    let now = crate::store::now();
    // rc170: a key step left uncaught for a while waits like a blocked one (it stays in the journal).
    let waits = |k: &str| blocked_quest(cat, book, k, me, g) || key_step_stale(cat, book, k, g, now);
    let t = book.auto_track(cat)?;
    if book.tracked.as_ref() == Some(&t) || !waits(&t) {
        return Some(t);
    }
    if !hogsmeade_permission() {
        return None;
    }
    let starter = |k: &String| book.entries.get(k).and_then(|e| cat.quest(&e.def)).is_some_and(|d| d.kind == shared::quests::QuestKind::Starter);
    if starter(&t)
        && let Some(s) = book.entries.iter().filter(|(k, e)| e.state == QuestState::Active && starter(k) && !waits(k)).map(|(k, _)| k.clone()).next()
    {
        return Some(s);
    }
    if !blocked_fallthrough() {
        return None;
    }
    // rc169-accept: no starter step can be done now: the next active quest of any kind that can (a blocked Hogsmeade
    // starter used to hide every assignment and daily, so "Harvest 3 plants" never reached the tracker).
    book.auto_track_where(cat, |k| !waits(k))
}

/// rc170: real seconds on "Catch a Daedalian Key" before the tracker lets other quests lead.
pub const KEY_PATIENCE_S: i64 = 300;

/// rc170 (`scratch/notes/rc170-first-protocol.md`): the quest `inst` stands on "Catch a Daedalian Key", its player is not
/// chasing a key, and the step began (its quest's prerequisites completed) [`KEY_PATIENCE_S`] or more before `now`: the
/// tracker moves on (a newcomer who could not catch one sat on it with nothing else tracked). `OPENHL_GUIDE_KEY_PATIENCE=0`:
/// never, as before.
pub fn key_step_stale(cat: &Catalog, book: &Book, inst: &str, g: &GuideWorld, now: i64) -> bool {
    if g.chasing.is_some() || !shared::social::env_on("OPENHL_GUIDE_KEY_PATIENCE") {
        return false;
    }
    let Some(e) = book.entries.get(inst) else { return false };
    let Some(def) = cat.quest(&e.def) else { return false };
    let on_key = def.objectives.iter().enumerate().find(|(i, o)| e.counts.get(*i).copied().unwrap_or(0) < o.need).is_some_and(|(_, o)| matches!(o.matcher, Matcher::KeyCaught));
    let since = def.prereq.iter().filter_map(|p| book.entries.get(p).and_then(|e| e.completed_at)).max();
    on_key && since.is_some_and(|t| now - t >= KEY_PATIENCE_S)
}

/// rc170: while a lesson (a class, a catch-up, an exam) runs, the tracker shows it, with no marker (the next step's
/// marker led a student out of a catch-up, which forfeits it). `OPENHL_GUIDE_LESSON_TRACK=0`: the quest step, as before.
pub fn lesson_track(me: &Me, g: &GuideWorld) -> Option<shared::quests::QuestTrack> {
    if !shared::social::env_on("OPENHL_GUIDE_LESSON_TRACK") {
        return None;
    }
    let (subject, catchup, exam) = g.lessons?.running(me.student?.in_lesson?)?;
    let title = format!("{} {}", subject.name(), if exam { "exam" } else if catchup { "catch-up" } else { "lesson" });
    Some(shared::quests::QuestTrack { quest: None, title: shared::quests::Txt::en(title), objective: shared::quests::Txt::en(LESSON_LINE), have: 0, need: 0, at: None, suggestion: true })
}

/// rc170: the tracker's line during a lesson.
pub const LESSON_LINE: &str = "Stay to the end";

/// rc169-accept: when the auto-tracked quest is blocked and no starter step can be done, the tracker follows the next
/// active quest that can (`OPENHL_GUIDE_BLOCKED_FALLTHROUGH=0`: none, the guide's top line, as before).
pub fn blocked_fallthrough() -> bool {
    shared::social::env_on("OPENHL_GUIDE_BLOCKED_FALLTHROUGH")
}

fn nearest(from: Vec3, it: impl Iterator<Item = Vec3>) -> Option<Vec3> {
    it.min_by(|a, b| a.distance_squared(from).total_cmp(&b.distance_squared(from)))
}

/// The classroom and start of the next class (today, not yet ended) for `year`, optionally of
/// one subject: (subject name, room, start HHMM, feet, minutes until it starts; negative = running).
pub fn next_class(g: &GuideWorld, year: u8, subject: Option<&str>) -> Option<(String, String, u16, Vec3, i32)> {
    let (school, (day, now)) = (g.school?, g.clock?);
    school
        .classes
        .iter()
        .filter(|c| c.year == year && c.days & (1 << day) != 0 && c.end > now)
        .filter(|c| subject.is_none_or(|s| c.subject.key().eq_ignore_ascii_case(s)))
        .min_by_key(|c| c.start)
        .and_then(|c| class_info(g, c))
}

/// The guide's curfew line (castle and grounds, curfew hours).
pub const CURFEW_LINE: &str = "It's after curfew: get back to your common room";

/// rc166-walk (coordinator decision): during curfew the tracker follows the guide's [`CURFEW_LINE`] (marker on the
/// common room) instead of the quest step, whose marker led a newcomer through the castle at night into a prefect
/// (caught, detention); the step comes back in the morning. `OPENHL_CURFEW_TRACK=0`: the quest step stays tracked.
pub fn curfew_track() -> bool {
    shared::social::env_on("OPENHL_CURFEW_TRACK")
}

/// rc166-walk: after "Your First Lesson" with no castable spell learned (its lesson taught none), the catch-up line
/// among `suggestions` ("Take a Charms catch-up lesson") to track next. `OPENHL_FIRST_SPELL_LEAD=0`: the next starter
/// step is tracked, as before.
pub fn first_spell_lead<'s>(book: &Book, me: &Me, suggestions: &'s [Suggestion]) -> Option<&'s Suggestion> {
    if !shared::social::env_on("OPENHL_FIRST_SPELL_LEAD") {
        return None;
    }
    let lessoned = book.entries.get("starter_class").is_some_and(|e| e.state == QuestState::Completed);
    let no_spell = me.student.is_some_and(|s| s.loaded && s.gated && !s.learned.iter().any(|k| !k.starts_with("Recipe:")));
    (lessoned && no_spell).then(|| suggestions.iter().find(|s| s.quest.is_none() && is_catchup_line(&s.text))).flatten()
}

/// Is this the guide's catch-up line ([`catchup_line`])?
pub fn is_catchup_line(text: &str) -> bool {
    text.starts_with("Take a ") && text.ends_with(" catch-up lesson")
}

/// rc166-walk: `OPENHL_GUIDE_BUILT_CLASS=0`: "Attend a class" leads to the very next class, whatever its lesson (rc165).
pub fn built_class_first() -> bool {
    shared::social::env_on("OPENHL_GUIDE_BUILT_CLASS")
}

/// rc166-walk: does this subject's lesson open with something to do? Transfiguration, Beasts, Flying and Astronomy
/// practicals are not built (attendance only, `school::lessons`), and Herbology's only with its practical on.
pub fn lesson_built(s: Subject) -> bool {
    match s {
        Subject::Transfiguration | Subject::Beasts | Subject::Flying | Subject::Astronomy => false,
        Subject::Herbology => crate::school::practical::herbology_on(),
        _ => true,
    }
}

/// rc166-walk: [`next_class`] among the classes whose lesson is built ([`lesson_built`]) still ahead today.
pub fn next_built_class(g: &GuideWorld, year: u8) -> Option<(String, String, u16, Vec3, i32)> {
    let (school, (day, now)) = (g.school?, g.clock?);
    school.classes.iter().filter(|c| c.year == year && c.days & (1 << day) != 0 && c.end > now && lesson_built(c.subject)).min_by_key(|c| c.start).and_then(|c| class_info(g, c))
}

/// A class as [`next_class`] gives it.
fn class_info(g: &GuideWorld, c: &ClassDef) -> Option<(String, String, u16, Vec3, i32)> {
    let (school, (_, now)) = (g.school?, g.clock?);
    let p = school.places.get(c.place)?;
    Some((c.subject.name().to_owned(), crate::school::data::room_name(&p.id), c.start, p.feet, hhmm_min(c.start) as i32 - hhmm_min(now) as i32))
}

/// rc133: the guide names a class of a subject the student is short in (`OPENHL_GUIDE_SHORT_CLASS=0`: the next class, rc132).
pub fn short_class() -> bool {
    shared::social::env_on("OPENHL_GUIDE_SHORT_CLASS")
}

/// rc133: the subjects a student still needs for their exam: of the Year's core subjects under the requirement, the ones
/// with the most Knowledge, as many as the exam is missing (it takes all but two, `exams::eligibility`). Empty when ready.
pub fn short_subjects(st: &crate::school::Student) -> Vec<Subject> {
    if st.graduated_at.is_some() || st.year > 7 {
        return vec![];
    }
    let year = st.year.max(1);
    let need = kp_required(year) as i64;
    let kp = |s: &Subject| st.subjects.get(&(*s, year)).map_or(0, |r| r.kp);
    let mut short: Vec<Subject> = canon_subjects(year).0.into_iter().filter(|s| kp(s) < need).collect();
    let n = short.len().saturating_sub(2);
    // rc137: in Years 6-7, subjects whose N.E.W.T. classes pay full Knowledge first (a remedial one pays
    // `awards.remedial_kp`: the guide sent a student who had three full subjects to half-Knowledge classes).
    // `OPENHL_GUIDE_NEWT_FULL=0`: the most Knowledge only (rc133).
    let newt = shared::social::env_on("OPENHL_GUIDE_NEWT_FULL");
    short.sort_by_key(|s| (newt && crate::school::awards::remedial(st, *s, year), std::cmp::Reverse(kp(s))));
    short.truncate(n);
    short
}

/// rc133 (rc132 audit: a lesson spans three bells, so "the next class" was Transfiguration every weekday, 1087 Knowledge
/// of a 400 need, and the exam came two game days later): the class the guide names, today's for `year` and not yet
/// ended. The next one, unless `st` is short for the exam ([`short_subjects`]); then the first of a short subject (the
/// weakest at its bell) when it rings with the next one, or when every core class before it can be missed without
/// truancy (its bell before [`crate::school::Student::truancy_from`]). Never a class the student would be truant from.
pub fn class_for<'a>(g: &GuideWorld<'a>, year: u8, st: Option<&crate::school::Student>) -> Option<&'a ClassDef> {
    let (school, (day, now)) = (g.school?, g.clock?);
    let today: Vec<&ClassDef> = school.classes.iter().filter(|c| c.year == year && c.days & (1 << day) != 0 && c.end > now).collect();
    let next = today.iter().copied().min_by_key(|c| c.start)?;
    let Some(st) = st.filter(|s| short_class() && s.year == year) else { return Some(next) };
    let want = short_subjects(st);
    let kp = |c: &ClassDef| st.subjects.get(&(c.subject, year)).map_or(0, |r| r.kp);
    let Some(c) = today.iter().copied().filter(|c| !c.elective && want.contains(&c.subject)).min_by_key(|c| (c.start, kp(c))) else { return Some(next) };
    let free = |m: &ClassDef| m.elective || !crate::school::discipline::truancy_on() || g.days * 1440 + (hhmm_min(m.start) as u32) < st.truancy_from;
    if c.start == next.start || today.iter().filter(|m| m.start < c.start).all(|m| free(m)) { Some(c) } else { Some(next) }
}

fn own_room(g: &GuideWorld, house: House) -> Option<Vec3> {
    let s = g.school?;
    s.common_rooms[house as usize].and_then(|i| s.places.get(i)).map(|p| p.feet)
}

/// The DB name of a collectible point is "found" for this player (`got:<name>` counter).
pub fn got_key(name: &str) -> String {
    format!("got:{name}")
}

/// Where an objective is for this player (`fixed`: the definition's own waypoint).
pub fn waypoint(m: &Matcher, fixed: Option<Vec3>, me: &Me, g: &GuideWorld) -> Option<Vec3> {
    if let Some(p) = fixed {
        return Some(p);
    }
    let place = |id: &str| g.school.and_then(|s| s.ix.get(id).and_then(|&i| s.places.get(i))).map(|p| p.feet);
    match m {
        Matcher::Place(ids) => ids.iter().find_map(|i| place(i)),
        Matcher::OwnCommonRoom => own_room(g, me.house),
        Matcher::Area(Area::Hogsmeade) => place("HM_ThePlaza"),
        Matcher::Area(Area::Hogwarts) => place("HOG_GreatHall"),
        // rc166-walk: "Attend a class" leads to the next class whose lesson is built (a Flying / Astronomy / Beasts /
        // Transfiguration practical is attendance only: the first lesson was five minutes of standing in a field).
        // rc169-accept: in a running lesson the step's marker would wander to the next classroom: none until it ends.
        Matcher::Attend { .. } if lesson_hides_marker() && me.student.is_some_and(|s| s.in_lesson.is_some()) => None,
        Matcher::Attend { subject: None } if built_class_first() => next_built_class(g, me.year).or_else(|| next_class(g, me.year, None)).map(|c| c.3),
        Matcher::Attend { subject } => next_class(g, me.year, subject.as_deref()).map(|c| c.3),
        Matcher::Collect { kind, .. } => {
            let db = g.collectibles?;
            let kind = kind.as_deref().unwrap_or("field_guide_page");
            nearest(me.pos, db.collectibles.iter().filter(|c| c.kind.wire() == kind && me.book.counter(&got_key(&c.name)) == 0).map(|c| c.pos))
        }
        Matcher::FlooDiscover => {
            let f = g.floo?;
            nearest(me.pos, f.0.iter().filter(|p| me.discovered.is_none_or(|d| !d.contains(&p.name))).map(|p| p.pos))
        }
        Matcher::FlooTravel => {
            let f = g.floo?;
            nearest(me.pos, f.0.iter().filter(|p| me.discovered.is_some_and(|d| d.contains(&p.name))).map(|p| p.pos))
        }
        // rc144: a named dungeon: its nearest open entrance.
        Matcher::EnterDungeon { key: Some(k) } => {
            let d = g.dungeons?;
            nearest(me.pos, d.0.iter().filter(|m| !m.is_exit && m.world_key.eq_ignore_ascii_case(k) && !crate::dungeons::entry_disabled(m)).map(|m| m.pos))
        }
        // rc149: inside a dungeon, a chest there this player can still open (not another dungeon's entrance).
        Matcher::Chest { dungeon } if *dungeon != Some(false) && me.area == Area::Dungeon && dungeon_chests() => nearest(me.pos, me.chests.iter().copied()),
        // rc149: the nearest Daedalian Key this player hasn't caught, where it waits.
        // rc170: chasing one, its cabinet (the marker stayed where the key had waited while it flew off; heading for the
        // cabinet also keeps it flying). `OPENHL_GUIDE_KEY_CHASE=0`: where it waited, as before.
        Matcher::KeyCaught if key_waypoint() && g.chasing.is_some() && shared::social::env_on("OPENHL_GUIDE_KEY_CHASE") => g.chasing,
        Matcher::KeyCaught if key_waypoint() => {
            let caught = |c: &str| me.caught.is_some_and(|h| h.contains(&format!("{}{c}", shared::flykeys::CLAIM_PREFIX)));
            let open: Vec<&(&str, Vec3, f32)> = g.keys.iter().filter(|(c, ..)| !caught(c)).collect();
            // rc171-play: a key whose cabinet is on its own floor first (bots and players lost the Faculty-stairs and Clock
            // Tower keys on the stairs between); only with none of those, the nearest of all.
            let level = || nearest(me.pos, open.iter().filter(|k| k.2 <= KEY_LEVEL_M).map(|k| k.1));
            level().filter(|_| key_level()).or_else(|| nearest(me.pos, open.iter().map(|k| k.1)))
        }
        Matcher::EnterDungeon { key: None } | Matcher::Chest { dungeon: Some(true) } => {
            let d = g.dungeons?;
            // rc80: an open entrance of a band this Year is expected in (Year 1: T1), when there is one; never a
            // sealed one (the Room, `dungeons.disabled`).
            let cfg = crate::dungeon_loot::tuning::LOOT.get().0;
            let open: Vec<&crate::dungeons::DungeonMarker> = d.0.iter().filter(|m| !m.is_exit && !(fit_dungeons() && crate::dungeons::entry_disabled(m))).collect();
            let first = super::FIRST_DUNGEONS.get();
            let first: Vec<&str> = first.split(',').map(str::trim).filter(|k| !k.is_empty()).collect();
            let fits: Vec<&crate::dungeons::DungeonMarker> = open
                .iter()
                .copied()
                .filter(|m| !fit_dungeons() || crate::dungeon_loot::band_requirement(cfg.band_of(&m.world_key)).0 <= me.year)
                .filter(|m| !fit_dungeons() || me.year > 1 || first.is_empty() || first.contains(&m.world_key.as_str()))
                .collect();
            let pool = if fits.is_empty() { &open } else { &fits };
            let fresh = nearest(me.pos, pool.iter().filter(|m| me.book.counter(&format!("seen:dungeon:{}", m.world_key)) == 0).map(|m| m.pos));
            fresh.or_else(|| nearest(me.pos, pool.iter().map(|m| m.pos)))
        }
        Matcher::Defeat { family, area, .. } => {
            let fits = |f: &&str| family.as_deref().is_none_or(|w| w == *f || (w == "darkwizard" && matches!(*f, "ashwinder" | "poacher")));
            // rc148: none awake (groups sleep until a player comes near): a sleeping group of the family, the one with the
            // least health of those up to [`FOE_DETOUR_M`] further than the nearest (a new student's first fight went to
            // three poachers, knocked out twice, with a wolf den 100 m on).
            let asleep = || {
                if *area == Some(Area::Dungeon) {
                    return None;
                }
                let of: Vec<(f32, u32, Vec3)> = g.foes.iter().filter(|(_, f, ..)| fits(f)).map(|(p, _, l, _)| (p.distance(me.pos), *l, *p)).collect();
                // rc149: the fight a student meets there: every group that wakes when they stand at it, whatever its family
                // (rc148's spider babies, 5 hp, woke a 110 hp Woodlouse Tank and a Sniper 15 m away).
                let fight = |c: Vec3, own: u32| if quiet_foes() { woken_health(&g.foes, c) } else { own };
                let easiest = |max: f32| of.iter().filter(|o| o.0 <= max).map(|o| (o.0, fight(o.2, o.1), o.2)).min_by(|a, b| a.1.cmp(&b.1).then(a.0.total_cmp(&b.0))).map(|o| o.2);
                // rc170: a group within [`NEAR_FOE_M`], else the nearest one there waiting to respawn (after 2 of 3 kills the
                // marker went to an easier group 350 m away).
                if near_foes() {
                    if let Some(p) = easiest(NEAR_FOE_M) {
                        return Some(p);
                    }
                    if let Some(p) = nearest(me.pos, g.respawns.iter().filter(|(_, f)| fits(f)).map(|r| r.0)).filter(|p| p.distance(me.pos) <= NEAR_FOE_M) {
                        return Some(p);
                    }
                }
                let d0 = of.iter().map(|o| o.0).min_by(f32::total_cmp)?;
                easiest(d0 + FOE_DETOUR_M)
            };
            nearest(me.pos, g.creatures.iter().filter(|(_, f)| fits(f)).map(|(p, _)| *p)).or_else(asleep)
        }
        // rc149: a spell to cast on enemies, learned: where a fight is.
        Matcher::Spell { target, .. } if spell_class() && target.as_ref().is_none_or(|t| *t != super::model::Target::Player) => waypoint(&Matcher::Defeat { family: None, area: None, named: false }, None, me, g),
        Matcher::TokenDeposit => me.chest.or_else(|| own_room(g, me.house)),
        Matcher::TrialSolved => nearest(me.pos, g.collectibles?.trials.iter().map(|t| t.pos)),
        Matcher::Buy { .. } => place("HM_ThePlaza"),
        Matcher::Detention => g.school.and_then(|s| s.trophy.and_then(|i| s.places.get(i))).map(|p| p.feet),
        // rc168-gather: the nearest real node this player can pick now (the step had no marker: a newcomer at the
        // courtyard saw no plant and no way to one); a brew step, the nearest potion station.
        Matcher::Harvest if harvest_node() => g.nodes.as_ref()?.nearest_ready(me.pw.unwrap_or(&shared::net::PlayerWorld::Overland), me.pos, me.craft),
        Matcher::Brew if harvest_node() && me.area != Area::Dungeon => g.nodes.as_ref()?.nearest_station(shared::gathering::StationKind::Brewing, me.pos),
        // First-hour pass: a planting step, the nearest potting table, else the Greenhouses.
        Matcher::Plant if me.area != Area::Dungeon => g.nodes.as_ref().and_then(|n| n.nearest_station(shared::gathering::StationKind::Potting, me.pos)).or_else(|| place("HOG_Greenhouses")),
        _ => None,
    }
}

/// rc169-accept: `OPENHL_GUIDE_LESSON_MARKER=0`: "Attend a class" keeps pointing at the next class during a lesson.
pub fn lesson_hides_marker() -> bool {
    shared::social::env_on("OPENHL_GUIDE_LESSON_MARKER")
}

/// rc169-accept: a body this far below where it spawned is falling through the world, not a fight to lead to (m).
pub const SUNK_M: f32 = 15.0;

/// rc169-accept: a fight marker never follows a creature sunk under the ground (a login's fight marker followed a
/// spider falling from y -49 to -325). `home`: where it spawned (`None`: no spawn known, kept).
/// `OPENHL_GUIDE_SUNK_FOES=0`: every body counts, as before.
pub fn sunk(feet: Vec3, home: Option<Vec3>) -> bool {
    home.is_some_and(|h| feet.y < h.y - SUNK_M) && shared::social::env_on("OPENHL_GUIDE_SUNK_FOES")
}

/// rc168-gather: the sell lead's lines: on the way, and at the owl office (the Owl Post page's S).
pub const SELL_LINE: &str = "Sell at the Owlery";
pub const SELL_HERE_LINE: &str = "Owl Post (Esc), then S";

/// rc168-gather: gathered goods a shop buys by owl: "Sell at the Owlery" with its marker; at the office, the key
/// (`OPENHL_GUIDE_SELL_LEAD=0`: no such line, the Owlery waits behind the starter chain as before).
pub fn sell_lead(me: &Me) -> Option<Suggestion> {
    let (at, here) = me.sell.filter(|_| shared::social::env_on("OPENHL_GUIDE_SELL_LEAD"))?;
    Some(Suggestion { text: if here { SELL_HERE_LINE } else { SELL_LINE }.into(), why: String::new(), at: Some(at), quest: None })
}

/// rc168-gather: a harvest step points at the nearest ready node, a brew step at the nearest potion station
/// (`OPENHL_GUIDE_HARVEST_NODE=0`: no marker, as before).
pub fn harvest_node() -> bool {
    shared::social::env_on("OPENHL_GUIDE_HARVEST_NODE")
}

/// Fun pass 2: a class at least this many game minutes away leaves time for an errand near its room ...
const WAIT_ERRAND_MIN: i32 = 10;
/// ... this close to the classroom (m).
const WAIT_ERRAND_M: f32 = 150.0;

/// rc76 (launch audit A6, owner ruling 1): the school's own reminders: an exam-ready student's exam window
/// (Saturdays, from two game hours before enrolment opens until it closes), and a student in Hogsmeade
/// without permission that staff in the village will send them back.
pub fn school_lines(st: Option<&crate::school::Student>, area: Area, clock: Option<(u8, u16)>, now: i64) -> Vec<Suggestion> {
    let Some(st) = st.filter(|s| s.loaded && s.gated) else { return vec![] };
    let mut out = vec![];
    if let Some((day, hhmm)) = clock
        && day == shared::school::EXAM_DAY
        && hhmm_min(hhmm) + 120 >= hhmm_min(shared::school::EXAM_START.get())
        && hhmm < shared::school::EXAM_ENROL_END.get()
        && crate::school::exams::note(st, now).0
    {
        out.push(Suggestion {
            text: format!("Sit your Year {} exam in the Great Hall", st.year),
            why: format!(
                "Enrolment is open {}-{} today. {}",
                hhmm_label(shared::school::EXAM_START.get()),
                hhmm_label(shared::school::EXAM_ENROL_END.get()),
                crate::school::awards::top_grade(st.year)
            ),
            at: None,
            quest: None,
        });
    } else if let Some(line) = exam_line(st, clock, now) {
        out.push(line);
    }
    if area == Area::Hogsmeade && !st.hogsmeade_open && crate::school::hogsmeade::watch_on() {
        out.push(Suggestion { text: "You're not allowed in Hogsmeade right now".into(), why: "School staff in the village will send you back to the castle".into(), at: None, quest: None });
    }
    out
}

/// rc103: the next exam, when, and what its top grade awards: for an exam-ready student, and through the O.W.L. and
/// N.E.W.T. years also while not ready (with why). Outside the Saturday enrolment window ([`school_lines`] has that).
pub fn exam_line(st: &crate::school::Student, clock: Option<(u8, u16)>, now: i64) -> Option<Suggestion> {
    use shared::school::{EXAM_DAY, EXAM_ENROL_END, EXAM_START, exam_kind};
    if st.graduated_at.is_some() || st.year > 7 || st.in_lesson.is_some() || st.exam_pending.is_some() {
        return None;
    }
    // The reason without its subject list ("5 more subjects need 1000 Knowledge").
    let short = crate::school::exams::eligibility(st, now, false).err().map(|why| why.split(" (").next().unwrap_or_default().to_owned());
    if short.is_some() && !matches!(st.year, 5 | 7) {
        return None;
    }
    let (day, hhmm) = clock?;
    let days = match (EXAM_DAY + 7 - day % 7) % 7 {
        0 if hhmm >= EXAM_ENROL_END.get() => 7,
        d => d,
    };
    let when = match days {
        0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        d => format!("In {d} game days"),
    };
    // rc132: and in real time (a game day is 48 real minutes: "in 5 game days" is this evening, not next week).
    let wait = (days as i64 * 1440 + hhmm_min(EXAM_START.get()) as i64 - hhmm_min(hhmm) as i64).max(0);
    let when = match real_wait(wait) {
        Some(w) => format!("{when} ({w})"),
        None => when,
    };
    let first = match short {
        Some(why) => format!("{when}; {why}"),
        None => when,
    };
    Some(Suggestion {
        text: format!("Year {} {}: Saturday {}, the Great Hall", st.year, exam_kind(st.year), hhmm_label(EXAM_START.get())),
        why: format!("{first}. {}", crate::school::awards::top_grade(st.year)),
        at: None,
        quest: None,
    })
}

/// rc132: `game_min` game minutes as real time at the server's clock (`clock.scale`), `None` while it is stopped.
fn real_wait(game_min: i64) -> Option<String> {
    let scale = crate::clock::SCALE.get();
    if scale <= 0.0 {
        return None;
    }
    let m = (game_min as f32 / scale / 60.0).round() as i64;
    Some(if m < 90 { format!("{m} min") } else { format!("{} h", (m as f32 / 60.0).round() as i64) })
}

/// rc80: dungeon waypoints skip sealed entrances and prefer a band the student's Year is expected in
/// (`OPENHL_GUIDE_FIT_DUNGEONS=0`: the nearest entrance of any band, rc79).
pub fn fit_dungeons() -> bool {
    shared::social::env_on("OPENHL_GUIDE_FIT_DUNGEONS")
}

/// rc144: "What next?" offers the highest-Year quest waiting to be accepted (`OPENHL_GUIDE_NEW_YEAR=0`: the first by id).
pub fn new_year_first() -> bool {
    shared::social::env_on("OPENHL_GUIDE_NEW_YEAR")
}

/// rc80: "What next?" lists active quests by kind (`OPENHL_GUIDE_QUEST_ORDER=0`: rc79's id order, commissions in).
pub fn quest_order() -> bool {
    shared::social::env_on("OPENHL_GUIDE_QUEST_ORDER")
}

/// The order quest kinds are suggested in: the chain that teaches the game, the professors' work, the day's tasks.
fn kind_rank(k: shared::quests::QuestKind) -> u8 {
    use shared::quests::QuestKind::*;
    match k {
        Starter => 0,
        Assignment => 1,
        Daily => 2,
        Side => 3,
        Event => 4,
        House => 5,
        Weekly => 6,
        Challenge | Collection => 7,
        Commission => 8,
    }
}

/// rc149: "What next?" lists the first quest of each kind before the second of any, one-time errands before the day's tasks,
/// steps that must wait last (`OPENHL_GUIDE_ERRANDS_FIRST=0`: by kind only, rc148).
pub fn errands_first() -> bool {
    shared::social::env_on("OPENHL_GUIDE_ERRANDS_FIRST")
}

/// rc149: [`kind_rank`] with the one-time errands before the day's tasks.
fn errand_rank(k: shared::quests::QuestKind) -> u8 {
    match k {
        shared::quests::QuestKind::Side => 2,
        shared::quests::QuestKind::Daily => 3,
        k => kind_rank(k),
    }
}

/// rc149: the first steps (`Me::first`) take turns this long each (real s).
const FIRST_TURN_S: i64 = 600;

/// rc149: the starter chain is under way (the tour done) and has no step the student can do now.
fn starters_settled(cat: &Catalog, me: &Me, g: &GuideWorld) -> bool {
    let starter = |d: &super::model::QuestDef| d.kind == shared::quests::QuestKind::Starter;
    me.book.entries.get("starter_tour").is_some_and(|e| e.state == QuestState::Completed)
        && !me.book.entries.iter().any(|(k, e)| e.state == QuestState::Active && cat.quest(&e.def).is_some_and(starter) && !blocked_quest(cat, me.book, k, me, g))
}

/// rc149 (rc148 audit: the first spells came at 46 min, through a catch-up the guide never named): when no class of the
/// subject teaching the Year's first spell not yet learned starts within 90 game minutes, its catch-up lesson, while the
/// student has catch-ups left today (`OPENHL_GUIDE_CATCHUP=0`: no line, rc148).
pub fn catchup_line(me: &Me, g: &GuideWorld, now: i64) -> Option<Suggestion> {
    if !shared::social::env_on("OPENHL_GUIDE_CATCHUP") {
        return None;
    }
    let st = me.student.filter(|s| s.loaded && s.gated && s.in_lesson.is_none() && s.year == me.year && s.year <= shared::school::MAX_YEAR)?;
    let year = st.year;
    let on_timetable = |s: Subject| g.school.is_none_or(|d| d.classes.is_empty() || d.year_classes(year).any(|c| c.subject == s));
    let (subject, spells) = shared::school::CURRICULUM.iter().filter(|c| c.1 == year && on_timetable(c.0)).find_map(|c| {
        let left: Vec<&str> = c.2.iter().copied().filter(|k| !k.starts_with("Recipe:") && unlearned(me, k).is_some()).collect();
        (!left.is_empty()).then_some((c.0, left))
    })?;
    if next_class(g, year, Some(subject.key())).is_some_and(|c| c.4 <= 90) {
        return None;
    }
    let had = st.ids.and_then(|i| g.lessons.map(|l| l.catchups_had(shared::school::utc_day(now), i.1))).unwrap_or(0);
    if crate::school::lessons::farm_guard() && had >= crate::school::lessons::CATCHUP_DAILY.get() {
        return None;
    }
    let names: Vec<String> = spells.iter().map(|k| shared::school::spell_label(k)).collect();
    Some(Suggestion { text: format!("Take a {} catch-up lesson", subject.name()), why: format!("{}; from the timetable ([)", names.join(", ")), at: None, quest: None })
}

/// "What should I do next?" Always returns at least one suggestion.
pub fn suggest(cat: &Catalog, me: &Me, g: &GuideWorld, now: i64) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = vec![];
    let dist = |p: Vec3| format!("{:.0} m away", p.distance(me.pos));
    // Curfew: castle and grounds only (owner decision); the Overland stays free at night.
    if let Some((_, hhmm)) = g.clock
        && in_window(g.curfew.0, g.curfew.1, hhmm)
        && me.area == Area::Hogwarts
    {
        let why = if crate::floo::room_floo_enabled() && shared::ror::enabled() { "Prefects and portraits are watching; your hearth's Floo also takes you to the Room of Requirement" } else { "Prefects and portraits are watching" };
        out.push(Suggestion { text: CURFEW_LINE.into(), why: why.into(), at: own_room(g, me.house), quest: None });
    }
    // rc149: no class soon teaches the Year's next spells: a catch-up lesson does, anywhere; before the class while the
    // student has no spell but Basic Cast (a first fight, Levioso's assignment and the first dungeon wait on them).
    let mut catchup = catchup_line(me, g, now);
    if me.student.is_some_and(|s| s.learned.is_empty()) {
        out.extend(catchup.take());
    }
    // A class about to start (or running) for this Year; rc133: of a subject the exam still needs, when it costs no truancy.
    if let Some((subject, room, start, at, mins)) = class_for(g, me.year, me.student).and_then(|c| class_info(g, c))
        && mins <= 90
    {
        let mut why = if mins <= 0 { "In session now (late joiners get half credit)".to_owned() } else { format!("Starts at {} (in {mins} game min)", hhmm_label(start)) };
        // Fun pass 2 (fun-review §1 "the first dead time"): the wait is the time to meet classmates.
        let early = crate::school::early::enabled() && crate::school::early::EARLY_WINDOW_MIN.get() > 0;
        if early && mins > 0 && g.students >= crate::school::early::EARLY_MIN_ACCOUNTS.get() as usize {
            why.push_str(&format!(". Be in the room {} min before the bell with a classmate: the professor notices (a house point each)", crate::school::early::EARLY_WINDOW_MIN.get()));
        }
        out.push(Suggestion { text: format!("Attend {subject} in the {room}"), why, at: Some(at), quest: None });
        // While you wait: a Field Guide page near the classroom, back before the bell.
        if early
            && mins >= WAIT_ERRAND_MIN
            && let Some(p) = g.collectibles.and_then(|db| nearest(at, db.collectibles.iter().filter(|c| c.kind.wire() == "field_guide_page" && me.book.counter(&got_key(&c.name)) == 0).map(|c| c.pos))).filter(|p| p.distance(at) <= WAIT_ERRAND_M)
        {
            out.push(Suggestion { text: format!("Before {subject}: find the Field Guide page near the {room}"), why: format!("{:.0} m from the classroom; back before the bell", p.distance(at)), at: Some(p), quest: None });
        }
    }
    out.extend(catchup);
    // rc133: at the Year's Combat Level cap, combat XP is lost until the exam: say so, with its reason and the next class it needs.
    if let Some(st) = me.student.filter(|s| s.loaded && s.gated && s.year == me.year && s.cl >= shared::school::cl_cap(s.year) && shared::school::cl_cap(s.year) < shared::school::MAX_COMBAT_LEVEL)
        && let Some(why) = me.exam_short
    {
        let want = short_subjects(st);
        let at = g.school.zip(g.clock).and_then(|(s, (day, now))| {
            s.classes.iter().filter(|c| c.year == st.year && c.days & (1 << day) != 0 && c.end > now && want.contains(&c.subject)).min_by_key(|c| c.start).and_then(|c| class_info(g, c)).map(|c| c.3)
        });
        out.push(Suggestion { text: crate::school::xp::cap_text(st.year), why: why.to_owned(), at, quest: None });
    }
    // rc100: the next meal, for a student who isn't Well Fed (`crate::school::wellfed`).
    out.extend(crate::school::wellfed::suggestion(g.school, g.clock, me.house, me.book.counter(crate::school::wellfed::KEY) as i64 > now));
    // rc97: HL's club meeting tonight (`crate::school::clubs`).
    out.extend(crate::school::clubs::suggestion(g.school, g.clock));
    // rc102: an Infamous Foe on Contested ground (`crate::worldboss`; Years past `worldboss.guide_year`).
    out.extend(crate::worldboss::suggestion(me.year, me.pos));
    if let Some((title, at)) = &g.happening {
        out.push(Suggestion { text: title.clone(), why: g.tale.clone().unwrap_or_else(|| "A server-wide happening is on".into()), at: *at, quest: None });
    }
    // rc168-gather: gathered goods a shop buys by owl: the way to the Owlery (whatever the starter chain is doing).
    out.extend(sell_lead(me));
    // Guidance pass (fun-review backlog 1): the economy's chores, before the quests.
    out.extend(me.econ.iter().cloned());
    // Lore-loop §6: Isidora's trail, for Years 6-7.
    out.extend(super::isidora::suggestion(me, g, g.isidora));
    // Active quests, the tracked one first.
    let tracked = tracked_quest(cat, me.book, me, g);
    let mut active: Vec<(&String, &super::model::Entry)> = me.book.entries.iter().filter(|(_, e)| e.state == QuestState::Active).collect();
    // rc80 (new-player walk w1): the entries sort by id, so three "Deliver ... (835 m away)" commission rows came
    // before the starter chain's and the day's tasks for a student holding none of the goods. The tracked quest
    // first, then by kind; commissions only when tracked (the economy hints name the ones the bag can fill).
    if quest_order() {
        active.retain(|(k, e)| Some(*k) == tracked.as_ref() || cat.quest(&e.def).is_none_or(|d| d.kind != shared::quests::QuestKind::Commission));
        if errands_first() {
            // rc149 (rc148 audit: Halls and Towers, accepted at 19 min, never reached the six rows behind six assignments): the
            // first of each kind before the second of any (errands before dailies), steps that must wait last.
            let mut nth = [0u8; 10];
            let mut keyed: Vec<((bool, bool, u8, u8), (&String, &super::model::Entry))> = active
                .into_iter()
                .map(|(k, e)| {
                    let r = cat.quest(&e.def).map_or(9, |d| errand_rank(d.kind));
                    let n = nth[r as usize];
                    nth[r as usize] = n.saturating_add(1);
                    ((Some(k) != tracked.as_ref(), blocked_quest(cat, me.book, k, me, g), n, r), (k, e))
                })
                .collect();
            keyed.sort_by_key(|x| x.0);
            active = keyed.into_iter().map(|x| x.1).collect();
        } else {
            active.sort_by_key(|(k, e)| (Some(*k) != tracked.as_ref(), cat.quest(&e.def).map_or(9, |d| kind_rank(d.kind))));
        }
    } else {
        active.sort_by_key(|(k, _)| Some(*k) != tracked.as_ref());
    }
    // rc149: once the starter chain has nothing left to do now, one first step into a system not yet tried, in turn.
    if !me.first.is_empty() && starters_settled(cat, me, g) {
        out.push(me.first[(now.max(0) / FIRST_TURN_S) as usize % me.first.len()].clone());
    }
    for (inst, e) in active.into_iter().take(4) {
        let Some(def) = cat.quest(&e.def) else { continue };
        let Some((i, o)) = def.objectives.iter().enumerate().find(|(i, o)| e.counts.get(*i).copied().unwrap_or(0) < o.need) else { continue };
        let (not_yet, at) = step_at(&o.matcher, o.at, me, g);
        let have = e.counts.get(i).copied().unwrap_or(0);
        let mut why = format!("{} — {}", def.kind.label(), def.title.text());
        if o.need > 1 {
            why.push_str(&format!(" ({have}/{})", o.need));
        }
        if let Some(n) = not_yet {
            why.push_str(&format!(": {n}"));
        }
        if let Some(p) = at {
            why.push_str(&format!(", {}", dist(p)));
        }
        out.push(Suggestion { text: o.text.text(), why, at, quest: Some(inst.clone()) });
    }
    // Quests waiting to be accepted.
    // rc144: the Year's own work first (a Year 2 errand left waiting named itself before Year 5's assignments).
    let waiting = me.book.entries.iter().filter(|(_, e)| e.state == QuestState::Available).filter_map(|(k, e)| cat.quest(&e.def).map(|d| (k, d)));
    let newest = if new_year_first() { waiting.max_by_key(|(k, d)| (d.min_year, std::cmp::Reverse(*k))) } else { waiting.into_iter().next() };
    if let Some((inst, def)) = newest {
        out.push(Suggestion { text: format!("New: {}", def.title.text()), why: def.giver.clone().map_or("Open the journal (J) to accept it".into(), |g| format!("From {g}; open the journal (J) to accept it")), at: None, quest: Some(inst.clone()) });
    }
    // Something to find nearby.
    let m = Matcher::Collect { kind: Some("field_guide_page".into()), area: None };
    if let Some(p) = waypoint(&m, None, me, g).filter(|p| p.distance(me.pos) < 400.0) {
        out.push(Suggestion { text: "Find a Field Guide page nearby".into(), why: dist(p), at: Some(p), quest: None });
    }
    if let Some(p) = waypoint(&Matcher::FlooDiscover, None, me, g).filter(|p| p.distance(me.pos) < 600.0) {
        out.push(Suggestion { text: "Discover a Floo Flame".into(), why: dist(p), at: Some(p), quest: None });
    }
    out.extend(super::hotspots::suggestion(me, g));
    if me.year >= 1
        && let Some(p) = waypoint(&Matcher::EnterDungeon { key: None }, None, me, g).filter(|p| p.distance(me.pos) < 800.0)
    {
        out.push(Suggestion { text: "Explore a dungeon".into(), why: format!("Shared with other players, {}", dist(p)), at: Some(p), quest: None });
    }
    if out.is_empty() {
        let hall = g.school.and_then(|s| s.great_hall.and_then(|i| s.places.get(i))).map(|p| p.feet);
        out.push(Suggestion { text: "Meet your housemates in the Great Hall".into(), why: "Meals, the House Cup and company".into(), at: hall, quest: None });
    }
    let _ = now;
    out.truncate(6);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quests::model::*;

    fn world() -> crate::school::SchoolData {
        let mut s = crate::school::SchoolData::default();
        let place = |id: &str, x: f32| crate::school::data::Place { id: id.into(), feet: Vec3::new(x, 0.0, 0.0), vol: None };
        s.places = vec![place("HOG_GreatHall", 0.0), place("HOG_Class_Charms", 50.0), place("HOG_Ravenclaw_CommonRoom", 80.0)];
        s.ix = s.places.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
        s.great_hall = Some(0);
        s.common_rooms = [None, None, Some(2), None];
        s.classes = vec![crate::school::data::ClassDef { activity: "CharmsClassYear1".into(), elective: false, subject: shared::school::Subject::Charms, year: 1, start: 1200, end: 1300, days: 0b0011111, place: 1 }];
        s
    }

    #[test]
    fn always_something_to_do_and_classes_come_first() {
        let s = world();
        let book = Book::default();
        let cat = Catalog::default();
        let me = Me { pos: Vec3::new(10.0, 0.0, 0.0), year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        // No clock, nothing known: the Great Hall fallback.
        let g = GuideWorld { school: Some(&s), ..default() };
        let out = suggest(&cat, &me, &g, 0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].at, Some(Vec3::ZERO));
        // Monday 11:30: Charms at 12:00 is next.
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1130)), curfew: (2230, 600), students: 2, ..default() };
        let out = suggest(&cat, &me, &g, 0);
        assert!(out[0].text.contains("Charms") && out[0].why.contains("12:00"), "{:?}", out[0]);
        // Fun pass 2: the wait is the time to meet classmates in the room; rc134: only with a classmate online.
        assert!(out[0].why.contains("with a classmate"), "{:?}", out[0]);
        let alone = suggest(&cat, &me, &GuideWorld { students: 1, ..g }, 0);
        assert_eq!(alone[0].why, "Starts at 12:00 (in 30 game min)");
        // After curfew in the castle: go home first.
        let g = GuideWorld { school: Some(&s), clock: Some((0, 2300)), curfew: (2230, 600), ..default() };
        let out = suggest(&cat, &me, &g, 0);
        assert!(out[0].text.contains("curfew") && out[0].at == Some(Vec3::new(80.0, 0.0, 0.0)));
        // Guidance pass: the economy's chores follow the class and come before the fallback.
        let chores = [Suggestion { text: "Feed your beasts (2 hungry)".into(), why: String::new(), at: Some(Vec3::ONE), quest: None }];
        let me = Me { econ: &chores, ..me };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1130)), curfew: (2230, 600), ..default() };
        let out = suggest(&cat, &me, &g, 0);
        assert!(out[0].text.contains("Charms") && out[1].text.starts_with("Feed your beasts") && out.len() == 2, "{out:?}");
    }

    /// Lore-loop §8: a happening's line says the tale's act.
    #[test]
    fn a_happening_says_the_tales_act() {
        let s = world();
        let (book, cat) = (Book::default(), Catalog::default());
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let g = GuideWorld { school: Some(&s), happening: Some(("Goblin Raid".into(), None)), ..default() };
        assert_eq!(suggest(&cat, &me, &g, 0)[0].why, "A server-wide happening is on");
        let g = GuideWorld { tale: Some("Ranrok's loyalists, week 2: Incidents. Threat 40".into()), ..g };
        let out = suggest(&cat, &me, &g, 0);
        assert_eq!((out[0].text.as_str(), out[0].why.as_str()), ("Goblin Raid", "Ranrok's loyalists, week 2: Incidents. Threat 40"));
    }

    /// rc103: "What next?" names the next exam, when, and what its top grade awards; a Year 7 not yet ready hears
    /// why, a Year 3 not ready hears nothing, a graduate nothing.
    #[test]
    fn the_next_exam_and_its_top_grade() {
        let mut st = crate::school::Student::new(House::Slytherin, true, None);
        st.year = 7;
        let monday = Some((1, 1200));
        let line = exam_line(&st, monday, 0).expect("a N.E.W.T. year");
        assert!(line.text.contains("N.E.W.T.") && line.text.contains("Saturday 10:00"), "{line:?}");
        assert!(line.why.starts_with("In 5 game days (4 h); 5 more subjects need 1000 Knowledge. An O") && line.why.contains("Felix Felicis"), "{line:?}");
        st.in_lesson = Some(1);
        assert!(exam_line(&st, monday, 0).is_none(), "not while sitting it");
        st.in_lesson = None;
        for s in shared::school::canon_subjects(7).0 {
            st.subjects.insert((s, 7), crate::school::SubjRec { kp: 1000, full: 0, total: 0 });
        }
        let ready = exam_line(&st, Some((6, 1500)), 0).unwrap();
        assert!(ready.why.starts_with("In 7 game days (5 h). An O: +20 house points; in Potions, the Felix Felicis recipe"), "{ready:?}");
        // Saturday morning: the enrolment line says it instead (no second line).
        let sat = school_lines(Some(&st), Area::Hogwarts, Some((6, 900)), 0);
        assert!(sat.len() == 1 && sat[0].text.starts_with("Sit your Year 7") && sat[0].why.contains("Felix Felicis"), "{sat:?}");
        st.year = 3;
        st.subjects.clear();
        assert!(exam_line(&st, monday, 0).is_none());
        st.year = 8;
        st.graduated_at = Some(1);
        assert!(exam_line(&st, monday, 0).is_none());
    }

    /// rc132: Exam Season while the student can't sit the exam: no waypoint to the Great Hall, the reason in the line,
    /// and the tracker shows "What next?" unless the student chose to track it.
    #[test]
    fn an_exam_not_yet_open_points_nowhere() {
        use super::super::model::{Entry, ObjDef, QuestDef};
        let s = world();
        let mut q = QuestDef::new("side_exams", shared::quests::QuestKind::Side, shared::quests::Txt::en("Exam Season"), shared::quests::Txt::en(""));
        q.objectives = vec![ObjDef { at: Some(Vec3::ZERO), ..ObjDef::new(Matcher::ExamPassed, 1, "Pass your end-of-year exam") }];
        let cat = Catalog { quests: vec![q], ..Default::default() };
        let mut book = Book::default();
        book.entries.insert("side_exams".into(), Entry { def: "side_exams".into(), period: String::new(), state: QuestState::Active, counts: vec![0], completed_at: None });
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1700)), curfew: (2230, 600), ..default() };
        let short = "3 more subjects need 400 Knowledge (Charms, Potions, Astronomy, Flying, Herbology)";
        let me = Me { pos: Vec3::new(10.0, 0.0, 0.0), year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: Some(short), student: None, alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let out = suggest(&cat, &me, &g, 0);
        let row = out.iter().find(|r| r.quest.as_deref() == Some("side_exams")).expect("the exam row");
        assert!(row.at.is_none() && row.why.ends_with(short), "{row:?}");
        let t = super::super::track_of(&cat, &book, &me, &g, &out);
        assert!(t.suggestion && t.at.is_none(), "{t:?}");
        // Ready: the Great Hall again, and tracked.
        let me = Me { exam_short: None, ..me };
        let out = suggest(&cat, &me, &g, 0);
        assert_eq!(out.iter().find(|r| r.quest.as_deref() == Some("side_exams")).and_then(|r| r.at), Some(Vec3::ZERO));
        let t = super::super::track_of(&cat, &book, &me, &g, &out);
        assert!(!t.suggestion && t.at == Some(Vec3::ZERO), "{t:?}");
        // Chosen by the student while not ready: tracked, without the waypoint.
        let mut book = book.clone();
        book.tracked = Some("side_exams".into());
        let me = Me { book: &book, exam_short: Some(short), ..me };
        let t = super::super::track_of(&cat, &book, &me, &g, &[]);
        assert!(!t.suggestion && t.at.is_none(), "{t:?}");
    }

    /// rc166-walk: during curfew in the castle the tracker follows the curfew line (marker on the common room), not the
    /// quest step; in the morning the step is tracked again.
    #[test]
    fn curfew_tracks_the_way_home() {
        use super::super::model::{Entry, ObjDef, QuestDef};
        let s = world();
        let mut q = QuestDef::new("starter_floo", shared::quests::QuestKind::Starter, shared::quests::Txt::en("The Floo Network"), shared::quests::Txt::en(""));
        q.objectives = vec![ObjDef::new(Matcher::Place(vec!["HOG_GreatHall".into()]), 1, "Discover a Floo Flame")];
        let cat = Catalog { quests: vec![q], ..Default::default() };
        let mut book = Book::default();
        book.entries.insert("starter_floo".into(), Entry { def: "starter_floo".into(), period: String::new(), state: QuestState::Active, counts: vec![0], completed_at: None });
        let me = Me { pos: Vec3::new(10.0, 0.0, 0.0), year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let night = GuideWorld { school: Some(&s), clock: Some((0, 2300)), curfew: (2230, 600), ..default() };
        let out = suggest(&cat, &me, &night, 0);
        let t = super::super::track_of(&cat, &book, &me, &night, &out);
        assert!(curfew_track());
        assert_eq!((t.objective.en.as_str(), t.at), (CURFEW_LINE, Some(Vec3::new(80.0, 0.0, 0.0))), "{t:?}");
        let morning = GuideWorld { clock: Some((1, 800)), ..night };
        let out = suggest(&cat, &me, &morning, 0);
        assert_eq!(super::super::track_of(&cat, &book, &me, &morning, &out).quest.as_deref(), Some("starter_floo"));
    }

    /// rc168-gather (coordinator): gathered goods to sell by owl: "Sell at the Owlery" waits in "What next?" while a starter
    /// step is tracked, takes the tracker right after a harvest step or when no step is tracked, reads the key at the
    /// office, and is gone once there is nothing left to sell.
    #[test]
    fn the_sell_lead_never_takes_an_active_starter_step() {
        use super::super::model::{Entry, ObjDef, QuestDef};
        let s = world();
        let mut q = QuestDef::new("starter_floo", shared::quests::QuestKind::Starter, shared::quests::Txt::en("The Floo Network"), shared::quests::Txt::en(""));
        q.objectives = vec![ObjDef::new(Matcher::Place(vec!["HOG_GreatHall".into()]), 1, "Discover a Floo Flame")];
        let cat = Catalog { quests: vec![q], ..Default::default() };
        let mut book = Book::default();
        book.entries.insert("starter_floo".into(), Entry { def: "starter_floo".into(), period: String::new(), state: QuestState::Active, counts: vec![0], completed_at: None });
        let owlery = Vec3::new(300.0, 0.0, 0.0);
        let me = Me { pos: Vec3::new(10.0, 0.0, 0.0), year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: Some((owlery, false)), after_harvest: false };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1000)), curfew: (2230, 600), ..default() };
        let on = shared::social::env_on("OPENHL_GUIDE_SELL_LEAD");
        let out = suggest(&cat, &me, &g, 0);
        assert_eq!(out.iter().any(|r| r.text == SELL_LINE && r.at == Some(owlery)), on, "in What next?: {out:?}");
        let t = super::super::track_of(&cat, &book, &me, &g, &out);
        assert_eq!(t.quest.as_deref(), Some("starter_floo"), "the starter step keeps the tracker: {t:?}");
        let t = super::super::track_of(&cat, &book, &Me { after_harvest: true, ..me }, &g, &out);
        if on {
            assert_eq!((t.objective.en.as_str(), t.at), (SELL_LINE, Some(owlery)), "right after a harvest step: {t:?}");
        }
        let none = Book::default();
        let idle = Me { book: &none, ..me };
        let t = super::super::track_of(&cat, &none, &idle, &g, &suggest(&cat, &idle, &g, 0));
        if on {
            assert_eq!(t.objective.en.as_str(), SELL_LINE, "no step tracked: {t:?}");
            let here = Me { sell: Some((owlery, true)), ..idle };
            assert_eq!(super::super::track_of(&cat, &none, &here, &g, &[]).objective.en.as_str(), SELL_HERE_LINE, "at the office: the key");
        }
        let sold = Me { sell: None, after_harvest: true, ..me };
        assert_eq!(super::super::track_of(&cat, &book, &sold, &g, &suggest(&cat, &sold, &g, 0)).quest.as_deref(), Some("starter_floo"), "nothing left to sell");
    }

    /// rc169-accept: a blocked starter (here a duel while alone; in play the Hogsmeade trip without permission) used to hide
    /// every other quest: the tracker now follows the next one that can be done, a starter step that can be done first.
    #[test]
    fn a_blocked_starter_never_hides_the_harvest_assignment() {
        use super::super::model::{Entry, ObjDef, QuestDef};
        use shared::quests::{QuestKind, Txt};
        let s = world();
        let quest = |id: &str, kind, m: Matcher| {
            let mut q = QuestDef::new(id, kind, Txt::en(id), Txt::en(""));
            q.objectives = vec![ObjDef::new(m, 3, "step")];
            q
        };
        let cat = Catalog {
            quests: vec![
                quest("starter_hogsmeade", QuestKind::Starter, Matcher::DuelWin),
                quest("starter_keys", QuestKind::Starter, Matcher::KeyCaught),
                quest("asg_ZSW_01", QuestKind::Assignment, Matcher::Harvest),
                quest("daily_brew", QuestKind::Daily, Matcher::Brew),
            ],
            ..Default::default()
        };
        let active = |ids: &[&str]| {
            let mut b = Book::default();
            for id in ids {
                b.entries.insert((*id).into(), Entry { def: (*id).into(), period: String::new(), state: QuestState::Active, counts: vec![0], completed_at: None });
            }
            b
        };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1000)), curfew: (2230, 600), ..default() };
        let me = |b| Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: b, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        // A starter step that can be done keeps the tracker (the chain's order).
        let b = active(&["starter_hogsmeade", "starter_keys", "asg_ZSW_01", "daily_brew"]);
        assert_eq!(tracked_quest(&cat, &b, &me(&b), &g).as_deref(), Some("starter_keys"));
        // Only the blocked starter left: the harvest assignment (before the day's tasks), not nothing.
        let b = active(&["starter_hogsmeade", "asg_ZSW_01", "daily_brew"]);
        let want = if blocked_fallthrough() { Some("asg_ZSW_01") } else { None };
        assert_eq!(tracked_quest(&cat, &b, &me(&b), &g).as_deref(), want);
        let t = super::super::track_of(&cat, &b, &me(&b), &g, &[]);
        assert_eq!(t.quest.as_deref(), want, "{t:?}");
        // The assignment done: the daily.
        let b = active(&["starter_hogsmeade", "daily_brew"]);
        assert_eq!(tracked_quest(&cat, &b, &me(&b), &g).as_deref(), if blocked_fallthrough() { Some("daily_brew") } else { None });
        // Nothing that can be done: none (the guide's top line).
        let b = active(&["starter_hogsmeade"]);
        assert_eq!(tracked_quest(&cat, &b, &me(&b), &g), None);
    }

    /// rc170: "Catch a Daedalian Key" keeps the tracker for its first minutes, then the harvest assignment takes it (the key
    /// step stays active in the journal); a player chasing a key keeps it, with the marker on the key's cabinet.
    #[test]
    fn an_uncaught_key_gives_way_to_the_harvest_assignment() {
        use super::super::model::{Entry, ObjDef, QuestDef};
        use shared::quests::{QuestKind, Txt};
        let s = world();
        let quest = |id: &str, kind, m: Matcher, pre: &[&str]| {
            let mut q = QuestDef::new(id, kind, Txt::en(id), Txt::en(""));
            q.objectives = vec![ObjDef::new(m, 1, "step")];
            q.prereq = pre.iter().map(|p| (*p).to_owned()).collect();
            q
        };
        let cat = Catalog {
            quests: vec![
                quest("starter_dungeon", QuestKind::Starter, Matcher::Chest { dungeon: Some(true) }, &[]),
                quest("starter_hogsmeade", QuestKind::Starter, Matcher::DuelWin, &[]),
                quest("starter_keys", QuestKind::Starter, Matcher::KeyCaught, &["starter_dungeon"]),
                quest("asg_ZSW_01", QuestKind::Assignment, Matcher::Harvest, &[]),
            ],
            ..Default::default()
        };
        let now = crate::store::now();
        let book = |ago: i64| {
            let mut b = Book::default();
            b.entries.insert("starter_dungeon".into(), Entry { def: "starter_dungeon".into(), period: String::new(), state: QuestState::Completed, counts: vec![1], completed_at: Some(now - ago) });
            for id in ["starter_hogsmeade", "starter_keys", "asg_ZSW_01"] {
                b.entries.insert(id.into(), Entry { def: id.into(), period: String::new(), state: QuestState::Active, counts: vec![0], completed_at: None });
            }
            b
        };
        let me = |b| Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: b, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1000)), curfew: (2230, 600), ..default() };
        let fresh = book(60);
        assert_eq!(tracked_quest(&cat, &fresh, &me(&fresh), &g).as_deref(), Some("starter_keys"), "a minute in: the key");
        let stale = book(KEY_PATIENCE_S + 5);
        let want = match (shared::social::env_on("OPENHL_GUIDE_KEY_PATIENCE"), blocked_fallthrough()) {
            (false, _) => Some("starter_keys"),
            (true, true) => Some("asg_ZSW_01"),
            (true, false) => None,
        };
        assert_eq!(tracked_quest(&cat, &stale, &me(&stale), &g).as_deref(), want, "five minutes in: the harvest");
        assert_eq!(stale.entries["starter_keys"].state, QuestState::Active, "the key step stays in the journal");
        let cabinet = Vec3::new(5.0, 2.0, 5.0);
        let chasing = GuideWorld { chasing: Some(cabinet), ..g };
        assert_eq!(tracked_quest(&cat, &stale, &me(&stale), &chasing).as_deref(), Some("starter_keys"), "chasing one: the key");
        if key_waypoint() && shared::social::env_on("OPENHL_GUIDE_KEY_CHASE") {
            assert_eq!(waypoint(&Matcher::KeyCaught, None, &me(&stale), &chasing), Some(cabinet), "the marker on its cabinet");
        }
    }

    /// rc170: while a lesson runs (a catch-up here) the tracker shows it, with no marker (the next step's marker led a student
    /// out of a catch-up); once it ends, the next step again.
    #[test]
    fn a_running_lesson_holds_the_tracker() {
        if !shared::social::env_on("OPENHL_GUIDE_LESSON_TRACK") {
            return;
        }
        let s = world();
        let book = Book::default();
        let cat = Catalog::default();
        let mut busy = student(&[]);
        busy.in_lesson = Some(4);
        let lessons = crate::school::lessons::Lessons::with_running(4, shared::school::Subject::Charms, true);
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: Some(&busy), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1100)), curfew: (2230, 600), lessons: Some(&lessons), ..default() };
        let next = vec![Suggestion { text: "Discover a Floo Flame".into(), why: String::new(), at: Some(Vec3::ONE), quest: None }];
        let t = super::super::track_of(&cat, &book, &me, &g, &next);
        assert_eq!((t.title.text(), t.objective.text(), t.at), ("Charms catch-up".to_owned(), LESSON_LINE.to_owned(), None));
        let free = student(&[]);
        let t = super::super::track_of(&cat, &book, &Me { student: Some(&free), ..me }, &g, &next);
        assert_eq!(t.at, Some(Vec3::ONE), "lesson over: the next step's marker");
    }

    /// rc170 (rc169-accept: after 2 of 3 kills the marker went to an easier group 350 m away): a group within 150 m is the
    /// fight; with none, a cleared group within 150 m waiting to respawn; only then a far one.
    #[test]
    fn the_fight_marker_stays_near() {
        if !dormant_foes() || !near_foes() {
            return;
        }
        let book = Book::default();
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let defeat = Matcher::Defeat { family: None, area: None, named: false };
        let far = (Vec3::new(350.0, 0.0, 0.0), "spider", 15, 40.0);
        let g = GuideWorld { foes: vec![(Vec3::new(100.0, 0.0, 0.0), "spider", 110, 40.0), far], ..default() };
        assert_eq!(waypoint(&defeat, None, &me, &g), Some(Vec3::new(100.0, 0.0, 0.0)), "the near group, not the easier far one");
        let g = GuideWorld { foes: vec![far], respawns: vec![(Vec3::new(20.0, 0.0, 0.0), "spider")], ..default() };
        assert_eq!(waypoint(&defeat, None, &me, &g), Some(Vec3::new(20.0, 0.0, 0.0)), "the cleared group here, waiting to respawn");
        let g = GuideWorld { foes: vec![far], respawns: vec![(Vec3::new(400.0, 0.0, 0.0), "spider")], ..default() };
        assert_eq!(waypoint(&defeat, None, &me, &g), Some(far.0), "nothing near: the far group");
    }

    /// rc170: a harvest marker prefers a node on the player's level to a nearer one far below (the ravine under the bridge).
    #[test]
    fn a_harvest_marker_stays_on_the_players_level() {
        use crate::gathering::{NodeGuide, NodeRules, NodeStock, Zone, sim::{node_at, test_places}};
        if !harvest_node() {
            return;
        }
        let book = Book::default();
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let below = Vec3::new(40.0, -50.0, 0.0);
        let level = Vec3::new(0.0, 2.0, 120.0);
        let places = test_places(vec![node_at(1, below, Zone::Ring), node_at(2, level, Zone::Ring)]);
        let stock = NodeStock::ready();
        let g = GuideWorld { nodes: Some(NodeGuide { places: &places, stock: &stock, rules: NodeRules::ON, now: 0 }), ..default() };
        let want = if shared::social::env_on("OPENHL_GUIDE_NODE_LEVEL") { level } else { below };
        assert_eq!(waypoint(&Matcher::Harvest, None, &me, &g), Some(want));
        assert_eq!(crate::gathering::walk_cost(Vec3::ZERO, Vec3::new(30.0, 3.0, 40.0)), 50.0, "a step up costs nothing");
    }

    /// rc169-accept: Garlick's first assignment starts itself once the Floo step is done, and not before.
    #[test]
    fn garlicks_harvest_assignment_starts_after_the_floo_step() {
        let (cat, _) = crate::quests::content::build(None, &crate::quests::content::WorldFacts::default());
        let def = cat.quest("asg_ZSW_01").expect("Garlick's first assignment");
        if !crate::quests::content::garlick_auto() {
            assert!(!def.auto);
            return;
        }
        assert!(def.auto && def.prereq == ["starter_floo"], "{:?}", def.prereq);
        assert!(matches!(def.objectives[0].matcher, Matcher::Harvest), "harvest first: the tracker shows it");
        let before = rc149_book(&cat, &["starter_tour", "starter_class"]);
        assert!(!before.entries.contains_key("asg_ZSW_01"), "not during the tour and first lesson");
        let after = rc149_book(&cat, &["starter_tour", "starter_class", "starter_floo"]);
        assert_eq!(after.entries.get("asg_ZSW_01").map(|e| e.state), Some(QuestState::Active));
    }

    /// rc169-accept: during a running lesson "Attend a class" has no marker (it wandered to the next classroom); a fight
    /// marker ignores a creature sunk far below where it spawned.
    #[test]
    fn no_wandering_lesson_marker_and_no_sunk_foes() {
        let s = world();
        let book = Book::default();
        let st = student(&[]);
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1100)), curfew: (2230, 600), ..default() };
        let attend = Matcher::Attend { subject: None };
        assert_eq!(waypoint(&attend, None, &me, &g), Some(Vec3::new(50.0, 0.0, 0.0)), "not in a lesson: the next class");
        let mut busy = student(&[]);
        busy.in_lesson = Some(1);
        let me = Me { student: Some(&busy), ..me };
        assert_eq!(waypoint(&attend, None, &me, &g), if lesson_hides_marker() { None } else { Some(Vec3::new(50.0, 0.0, 0.0)) }, "in a lesson");
        let home = Vec3::new(14.0, -49.0, 629.0);
        assert!(!sunk(home, Some(home)) && !sunk(home - Vec3::Y * 10.0, Some(home)) && !sunk(home, None));
        assert_eq!(sunk(Vec3::new(13.0, -284.0, 629.0), Some(home)), shared::social::env_on("OPENHL_GUIDE_SUNK_FOES"), "falling through the world");
    }

    /// rc135: Hecat's Year 2 assignment's duel while no other student is online: the reason in the line, and the tracker
    /// gives way to "What next?"; with a second student it is tracked again.
    #[test]
    fn a_duel_alone_waits_for_a_second_student() {
        use super::super::model::{Entry, ObjDef, QuestDef};
        let s = world();
        let mut q = QuestDef::new("asg_ZZE_01", shared::quests::QuestKind::Assignment, shared::quests::Txt::en("Hecat"), shared::quests::Txt::en(""));
        q.objectives = vec![ObjDef::new(Matcher::DuelWin, 1, "Win a duel against another student")];
        let cat = Catalog { quests: vec![q], ..Default::default() };
        let mut book = Book::default();
        book.entries.insert("asg_ZZE_01".into(), Entry { def: "asg_ZZE_01".into(), period: String::new(), state: QuestState::Active, counts: vec![0], completed_at: None });
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1700)), curfew: (2230, 600), ..default() };
        let me = Me { pos: Vec3::ZERO, year: 2, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let out = suggest(&cat, &me, &g, 0);
        let row = out.iter().find(|r| r.quest.as_deref() == Some("asg_ZZE_01")).expect("the duel row");
        assert!(row.why.ends_with(": needs another student online"), "{row:?}");
        assert!(super::super::track_of(&cat, &book, &me, &g, &out).suggestion);
        let me = Me { alone: false, ..me };
        let out = suggest(&cat, &me, &g, 0);
        assert!(!out.iter().any(|r| r.why.contains("needs another student")));
        assert!(!super::super::track_of(&cat, &book, &me, &g, &out).suggestion);
    }

    /// rc133: Year 1's 10:00 Transfiguration, 11:00 Herbology, 12:00 Charms | Potions; a Year 2 class at 10:30.
    fn timetable() -> crate::school::SchoolData {
        use shared::school::Subject::*;
        let mut s = world();
        let class = |subject, year, start, end| crate::school::data::ClassDef { activity: String::new(), elective: false, subject, year, start, end, days: 0b0011111, place: 1 };
        s.classes = vec![class(Transfiguration, 1, 1000, 1030), class(Herbology, 1, 1100, 1130), class(Charms, 1, 1200, 1230), class(Potions, 1, 1200, 1230), class(Potions, 2, 1030, 1100)];
        s
    }

    /// A Year 1 with 450 Knowledge in Transfiguration and `others` in the rest.
    fn year1(others: i64) -> crate::school::Student {
        let mut st = crate::school::Student::new(House::Ravenclaw, true, None);
        for s in shared::school::canon_subjects(1).0 {
            let kp = if s == Subject::Transfiguration { 450 } else { others };
            st.subjects.insert((s, 1), crate::school::SubjRec { kp, full: 0, total: 1 });
        }
        st
    }

    /// rc137: in Year 6 the guide's subjects are the N.E.W.T. classes that pay full Knowledge (an O.W.L. of E or better)
    /// before the remedial ones, whatever the Knowledge; Year 5 and earlier keep the most-Knowledge order.
    #[test]
    fn newt_years_prefer_full_knowledge_classes() {
        use shared::school::Subject::*;
        let mut st = crate::school::Student::new(House::Ravenclaw, true, None);
        st.loaded = true;
        st.year = 6;
        st.exams.push(crate::store::school::ExamRow { year: 5, kind: "O.W.L.".into(), attempt: 1, sat_at: 1, passed: true, grade: "A".into() });
        for (s, g) in [(Charms, "A"), (Transfiguration, "A"), (Potions, "E"), (Dada, "E"), (Herbology, "P"), (History, "P"), (Astronomy, "E")] {
            st.grades.insert((s, 5), g.into());
        }
        // Charms and Transfiguration have the most Knowledge, but their classes pay half.
        st.subjects.insert((Charms, 6), crate::school::SubjRec { kp: 300, full: 0, total: 6 });
        st.subjects.insert((Transfiguration, 6), crate::school::SubjRec { kp: 250, full: 0, total: 5 });
        let want = short_subjects(&st);
        assert_eq!(want.len(), 5);
        if crate::school::awards::REMEDIAL_KP.get() < 1.0 && shared::social::env_on("OPENHL_GUIDE_NEWT_FULL") {
            assert_eq!(&want[..3], &[Potions, Dada, Astronomy], "{want:?}");
            assert_eq!(&want[3..], &[Charms, Transfiguration], "then the remedial ones by Knowledge: {want:?}");
        }
        st.year = 5;
        st.exams.clear();
        st.subjects.insert((Charms, 5), crate::school::SubjRec { kp: 300, full: 0, total: 6 });
        assert_eq!(short_subjects(&st)[0], Charms, "Year 5: the most Knowledge first");
    }

    /// rc133: the guide names a class the exam still needs: at the same bell always; past other classes only when missing them
    /// counts as no truancy; never another Year's; the next class once ready.
    #[test]
    fn the_class_the_exam_needs() {
        let s = timetable();
        let g = |hhmm| GuideWorld { school: Some(&s), clock: Some((1, hhmm)), days: 3, ..default() };
        let subject = |g: &GuideWorld, st: &crate::school::Student| class_for(g, 1, Some(st)).map(|c| c.subject);
        let mut st = year1(300);
        // Out of lessons since 8:00: the 10:00 bell counts, so Transfiguration (not short) stays the class.
        st.truancy_from = 3 * 1440 + 8 * 60 + 20;
        assert_eq!(short_subjects(&st).len(), 5, "6 of 8 needed, Transfiguration has it");
        assert_eq!(subject(&g(930), &st), Some(Subject::Transfiguration));
        assert_eq!(class_for(&g(930), 1, None).map(|c| c.subject), Some(Subject::Transfiguration), "no record: the next class");
        // Just out of a lesson at 9:45: the 10:00 bell can't count, so Herbology at 11:00.
        st.truancy_from = 3 * 1440 + 10 * 60 + 5;
        assert_eq!(subject(&g(950), &st), Some(Subject::Herbology));
        // At 12:00, the weaker of two short subjects at one bell.
        st.subjects.insert((Subject::Charms, 1), crate::school::SubjRec { kp: 380, full: 0, total: 1 });
        assert_eq!(subject(&g(1145), &st), Some(Subject::Potions));
        // Ready (two short at most): the next class, whatever it is.
        let ready = year1(420);
        assert!(short_subjects(&ready).is_empty());
        assert_eq!(subject(&g(950), &crate::school::Student { truancy_from: u32::MAX, ..ready }), Some(Subject::Transfiguration));
        // Never another Year's class (Year 2's Potions at 10:30).
        assert!(s.classes.iter().any(|c| c.year == 2));
        for hhmm in [900, 1015, 1045] {
            assert_eq!(class_for(&g(hhmm), 1, Some(&st)).map(|c| c.year), Some(1));
        }
    }

    /// rc133: a student at the Year's Combat Level cap and not ready hears what lifts it, pointed at the next class it needs.
    #[test]
    fn a_capped_student_hears_what_lifts_the_cap() {
        let s = timetable();
        let (book, cat) = (Book::default(), Catalog::default());
        let g = GuideWorld { school: Some(&s), clock: Some((1, 1700)), days: 3, ..default() };
        let mut st = year1(300);
        st.cl = shared::school::cl_cap(1);
        let why = "5 more subjects need 400 Knowledge (Charms, Potions, DADA, Herbology, History, Astronomy, Flying)";
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &book, econ: &[], exam_short: Some(why), student: Some(&st), alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let line = suggest(&cat, &me, &g, 0).into_iter().find(|l| l.text.starts_with("Combat Level")).expect("the cap line");
        assert_eq!((line.text.as_str(), line.why.as_str()), ("Combat Level is capped at 14 in Year 1: pass your exam to go further", why));
        assert_eq!(line.at, None, "no class left today");
        let g = GuideWorld { clock: Some((1, 1045)), ..g };
        let line = suggest(&cat, &me, &g, 0).into_iter().find(|l| l.text.starts_with("Combat Level")).unwrap();
        assert_eq!(line.at, Some(Vec3::new(50.0, 0.0, 0.0)), "Herbology's room");
        // Below the cap, or ready for the exam: no line.
        let below = crate::school::Student { cl: 13, ..year1(300) };
        let none = |me: &Me| suggest(&cat, me, &g, 0).iter().all(|l| !l.text.starts_with("Combat Level"));
        assert!(none(&Me { student: Some(&below), ..me }));
        assert!(none(&Me { exam_short: None, ..me }));
    }

    /// rc144: a Year 5 student who left a Year 2 errand waiting hears of the Year's own quest first; the journal lists
    /// Year 5's locked for a Year 4 ("Year 5 and above") and open for a Year 5; a graduate gets them too.
    #[test]
    fn the_guide_names_the_years_own_quests() {
        if !crate::quests::content::later_years_on() || !new_year_first() {
            return;
        }
        let s = world();
        let (cat, _) = crate::quests::content::build(None, &Default::default());
        let g = GuideWorld { school: Some(&s), ..default() };
        fn me_at(year: u8, book: &Book) -> Me<'_> {
            Me { pos: Vec3::ZERO, year, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false }
        }
        for year in [5u8, shared::school::MAX_YEAR] {
            let mut book = Book::default();
            let ctx = Ctx { year, now: 1_760_000_000, character: 1, own_room: None, dungeon: None };
            book.refresh(&cat, &ctx, &[]);
            assert!(book.entries.contains_key("side_graveyard_night") && book.entries.contains_key("asg_y5_hecat"), "Year {year}");
            let out = suggest(&cat, &me_at(year, &book), &g, 0);
            let new = out.iter().find(|r| r.text.starts_with("New: ")).expect("a quest to accept");
            let want = if year == 5 { "asg_y5_hecat" } else { "asg_y7_hecat" };
            assert_eq!(new.quest.as_deref(), Some(want), "Year {year}: {new:?}");
        }
        let book = Book::default();
        let views = crate::quests::journal(&cat, &book, &me_at(4, &book), &g, 4, 0);
        let v = views.iter().find(|v| v.id == "asg_y5_hecat").expect("listed");
        assert_eq!((v.state, v.locked.as_deref()), (QuestState::Locked, Some("Year 5 and above")));
        assert!(!views.iter().any(|v| v.id == "asg_ZSB_01" && v.state == QuestState::Locked), "Year 3's is open");
    }

    /// rc148: a Year 1 past the Floo on a school day: the village trip waits for the weekend (its row says why, no waypoint)
    /// and the tracker follows the fight, which no longer waits behind it; on Saturday the village is the trip again.
    #[test]
    fn a_school_day_sends_a_first_year_to_the_fight_not_the_village() {
        if !hogsmeade_permission() || !crate::quests::content::starter_fight_first() {
            return;
        }
        let s = world();
        let (cat, _) = crate::quests::content::build(None, &Default::default());
        let ctx = Ctx { year: 1, now: 1_760_000_000, character: 1, own_room: None, dungeon: None };
        let mut book = Book::default();
        book.refresh(&cat, &ctx, &[]);
        for id in ["starter_tour", "starter_class", "starter_floo"] {
            let e = book.entries.get_mut(id).unwrap_or_else(|| panic!("{id} opens"));
            e.state = QuestState::Completed;
            book.refresh(&cat, &ctx, &[]);
        }
        let active = |b: &Book, id: &str| b.entries.get(id).is_some_and(|e| e.state == QuestState::Active);
        assert!(active(&book, "starter_hogsmeade") && active(&book, "starter_fight"), "both open after the Floo");
        let mut st = crate::school::Student::new(House::Ravenclaw, true, None);
        st.loaded = true;
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let monday = GuideWorld { school: Some(&s), clock: Some((1, 1600)), curfew: (2230, 600), ..default() };
        assert_eq!(tracked_quest(&cat, &book, &me, &monday).as_deref(), Some("starter_fight"));
        let row = suggest(&cat, &me, &monday, 0).into_iter().find(|r| r.quest.as_deref() == Some("starter_hogsmeade")).expect("the village row");
        assert!(row.at.is_none() && row.why.ends_with(": Years 1 and 2 only visit at weekends"), "{row:?}");
        // The fight done, then the dungeon: the keys, not the village.
        let mut book = book.clone();
        for id in ["starter_fight", "starter_dungeon"] {
            book.entries.get_mut(id).unwrap_or_else(|| panic!("{id} opens")).state = QuestState::Completed;
            book.refresh(&cat, &ctx, &[]);
        }
        let me = Me { book: &book, ..me };
        assert_eq!(super::super::track_of(&cat, &book, &me, &monday, &[]).quest.as_deref(), Some("starter_keys"));
        // Saturday afternoon: the village is open, and it is the next step again.
        let saturday = GuideWorld { school: Some(&s), clock: Some((6, 1400)), curfew: (2230, 600), ..default() };
        assert_eq!(tracked_quest(&cat, &book, &me, &saturday).as_deref(), Some("starter_hogsmeade"));
        assert!(blocked(&Matcher::Area(Area::Hogsmeade), &me, &saturday).is_none());
        // Chosen by the student: tracked anyway, without a waypoint; a Year 3 may go any day.
        let mut chosen = book.clone();
        chosen.tracked = Some("starter_hogsmeade".into());
        let book = chosen;
        let me = Me { book: &book, ..me };
        assert_eq!(super::super::track_of(&cat, &book, &me, &monday, &[]).quest.as_deref(), Some("starter_hogsmeade"));
        let mut third = crate::school::Student::new(House::Ravenclaw, true, None);
        third.year = 3;
        assert!(blocked(&Matcher::Area(Area::Hogsmeade), &Me { student: Some(&third), ..me }, &monday).is_none());
    }

    /// rc166-walk: "Attend a class" leads past an attendance-only practical (Flying at 11:00) to the next built lesson
    /// (Charms at 12:00); with only stub lessons left, the next class; a named subject is never redirected.
    #[test]
    fn attend_a_class_leads_to_a_built_lesson() {
        let mut s = world();
        s.places.push(crate::school::data::Place { id: "HOG_FlyingGrounds".into(), feet: Vec3::new(200.0, 0.0, 0.0), vol: None });
        s.ix = s.places.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
        s.classes.push(crate::school::data::ClassDef { activity: "FlyingClassYear1".into(), elective: false, subject: shared::school::Subject::Flying, year: 1, start: 1100, end: 1145, days: 0b0011111, place: 3 });
        let book = Book::default();
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let at = |hhmm: u16| waypoint(&Matcher::Attend { subject: None }, None, &me, &GuideWorld { school: Some(&s), clock: Some((0, hhmm)), ..default() });
        assert!(built_class_first());
        assert!(!lesson_built(shared::school::Subject::Flying) && lesson_built(shared::school::Subject::Charms));
        assert_eq!(at(1030), Some(Vec3::new(50.0, 0.0, 0.0)), "Charms, not the Flying field");
        let g = GuideWorld { school: Some(&s), clock: Some((0, 1030)), ..default() };
        assert_eq!(waypoint(&Matcher::Attend { subject: None }, None, &me, &GuideWorld { school: Some(&s), clock: Some((0, 1230)), ..default() }), Some(Vec3::new(50.0, 0.0, 0.0)), "Charms in session");
        let mut only_stub = world();
        only_stub.places = s.places.clone();
        only_stub.ix = s.ix.clone();
        only_stub.classes = vec![s.classes[1].clone()];
        let g2 = GuideWorld { school: Some(&only_stub), clock: Some((0, 1030)), ..default() };
        assert_eq!(waypoint(&Matcher::Attend { subject: None }, None, &me, &g2), Some(Vec3::new(200.0, 0.0, 0.0)), "nothing built today: the next class");
        assert_eq!(waypoint(&Matcher::Attend { subject: Some("Flying".into()) }, None, &me, &g), Some(Vec3::new(200.0, 0.0, 0.0)));
    }

    #[test]
    fn waypoints_resolve_live() {
        let s = world();
        let mut book = Book::default();
        let g = GuideWorld { school: Some(&s), clock: Some((0, 900)), creatures: vec![(Vec3::new(300.0, 0.0, 0.0), "ashwinder"), (Vec3::new(30.0, 0.0, 0.0), "goblin")], ..default() };
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: false, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        assert_eq!(waypoint(&Matcher::Attend { subject: Some("Charms".into()) }, None, &me, &g), Some(Vec3::new(50.0, 0.0, 0.0)));
        assert_eq!(waypoint(&Matcher::OwnCommonRoom, None, &me, &g), Some(Vec3::new(80.0, 0.0, 0.0)));
        assert_eq!(waypoint(&Matcher::Defeat { family: Some("darkwizard".into()), area: None, named: false }, None, &me, &g), Some(Vec3::new(300.0, 0.0, 0.0)));
        assert_eq!(waypoint(&Matcher::Defeat { family: None, area: None, named: false }, None, &me, &g), Some(Vec3::new(30.0, 0.0, 0.0)));
        assert_eq!(waypoint(&Matcher::DuelWin, Some(Vec3::ONE), &me, &g), Some(Vec3::ONE), "a fixed waypoint wins");
        // rc148: nothing awake of the family: the easiest sleeping group near the nearest; awake bodies win; never for a dungeon step.
        let foes = vec![(Vec3::new(500.0, 0.0, 0.0), "wolf", 120, 30.0), (Vec3::new(90.0, 0.0, 0.0), "spider", 90, 30.0), (Vec3::new(20.0, 0.0, 0.0), "goblin", 50, 30.0)];
        let foes = [foes, vec![(Vec3::new(60.0, 0.0, 0.0), "poacher", 200, 30.0), (Vec3::new(160.0, 0.0, 0.0), "wolf", 120, 30.0), (Vec3::new(900.0, 0.0, 0.0), "spider", 10, 30.0)]].concat();
        let g = GuideWorld { foes, ..g };
        let defeat = |family: Option<&str>, area| Matcher::Defeat { family: family.map(Into::into), area, named: false };
        if dormant_foes() {
            assert_eq!(waypoint(&defeat(Some("wolf"), None), None, &me, &g), Some(Vec3::new(160.0, 0.0, 0.0)), "the nearer wolves");
            assert_eq!(waypoint(&defeat(None, None), None, &me, &g), Some(Vec3::new(30.0, 0.0, 0.0)), "an awake body first");
            let asleep = GuideWorld { school: Some(&s), clock: g.clock, foes: g.foes.clone(), ..default() };
            assert_eq!(waypoint(&defeat(None, Some(Area::Overland)), None, &me, &asleep), Some(Vec3::new(20.0, 0.0, 0.0)), "the easiest within the detour");
            assert_eq!(waypoint(&defeat(Some("darkwizard"), None), None, &me, &asleep), Some(Vec3::new(60.0, 0.0, 0.0)), "poachers are dark wizards");
            assert_eq!(waypoint(&defeat(Some("spider"), Some(Area::Overland)), None, &me, &g), Some(Vec3::new(90.0, 0.0, 0.0)));
            assert_eq!(waypoint(&defeat(Some("spider"), Some(Area::Dungeon)), None, &me, &g), None);
        }
        assert_eq!(waypoint(&defeat(Some("goblin"), None), None, &me, &g), Some(Vec3::new(30.0, 0.0, 0.0)), "the awake goblin, not the nearer sleeping group");
        assert_eq!(waypoint(&defeat(Some("troll"), None), None, &me, &g), None);
        book.tracked = None;
    }

    /// rc149: a Year 1 timetable with Charms at 12:00 and DADA at 13:00 (rooms at x 50 and x 60).
    fn spell_timetable() -> crate::school::SchoolData {
        use shared::school::Subject::*;
        let mut s = world();
        s.places.push(crate::school::data::Place { id: "HOG_Class_DADA".into(), feet: Vec3::new(60.0, 0.0, 0.0), vol: None });
        s.ix = s.places.iter().enumerate().map(|(i, p)| (p.id.clone(), i)).collect();
        let class = |subject, start, end, place| crate::school::data::ClassDef { activity: String::new(), elective: false, subject, year: 1, start, end, days: 0b0011111, place };
        s.classes = vec![class(Transfiguration, 1000, 1030, 1), class(Charms, 1200, 1230, 1), class(Dada, 1300, 1330, 3)];
        s
    }

    fn student(spells: &[&str]) -> crate::school::Student {
        let mut st = crate::school::Student::new(House::Ravenclaw, true, None);
        st.loaded = true;
        st.learned = spells.iter().map(|k| (*k).to_owned()).collect();
        st
    }

    /// rc166-walk: "Your First Lesson" done with no spell (a Flying lesson): the catch-up line is tracked next; once a
    /// spell is learned, the starter chain again.
    #[test]
    fn a_spell_less_first_lesson_leads_to_a_catch_up() {
        let (cat, _) = crate::quests::content::build(None, &Default::default());
        let book = rc149_book(&cat, &["starter_tour", "starter_class"]);
        let mut st = student(&[]);
        st.year = 1;
        let line = Suggestion { text: "Take a Charms catch-up lesson".into(), why: "Lumos; from the timetable ([)".into(), at: None, quest: None };
        let out = [Suggestion { text: "Discover a Floo Flame".into(), why: String::new(), at: None, quest: Some("starter_floo".into()) }, line.clone()];
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        assert_eq!(first_spell_lead(&book, &me, &out).map(|s| s.text.as_str()), Some("Take a Charms catch-up lesson"));
        let g = GuideWorld::default();
        let t = super::super::track_of(&cat, &book, &me, &g, &out);
        assert!(t.suggestion && is_catchup_line(&t.objective.en), "{t:?}");
        let lumos = student(&["Lumos"]);
        assert_eq!(first_spell_lead(&book, &Me { student: Some(&lumos), ..me }, &out), None, "a spell learned: the chain goes on");
        let early = rc149_book(&cat, &["starter_tour"]);
        assert_eq!(first_spell_lead(&early, &Me { book: &early, ..me }, &out), None, "before the first lesson: its own lead");
    }

    fn rc149_book(cat: &Catalog, done: &[&str]) -> Book {
        let ctx = Ctx { year: 1, now: 1_760_000_000, character: 1, own_room: None, dungeon: None };
        let mut book = Book::default();
        book.refresh(cat, &ctx, &[]);
        for id in done {
            book.entries.get_mut(*id).unwrap_or_else(|| panic!("{id} opens")).state = QuestState::Completed;
            book.refresh(cat, &ctx, &[]);
        }
        book
    }

    /// rc149: accepting Exam Season while the exam can't be sat leaves the tracker on the doable starter step; an accepted
    /// quest that can be done takes it; one the student then tracks stays tracked.
    #[test]
    fn accepting_a_step_that_must_wait_keeps_the_tracker() {
        if !super::super::accept_waits() {
            return;
        }
        let s = world();
        let (cat, _) = crate::quests::content::build(None, &Default::default());
        let mut qs = super::super::Quester::new(None);
        qs.book = rc149_book(&cat, &["starter_tour", "starter_class", "starter_floo"]);
        super::super::act(&cat, "Nova", &mut qs, None, shared::quests::QuestAction::Accept("side_exams".into()));
        assert_eq!(qs.book.entries.get("side_exams").map(|e| e.state), Some(QuestState::Active));
        assert!(qs.book.tracked.is_none() && qs.accepted.as_deref() == Some("side_exams"), "the choice waits for the sync");
        let g = GuideWorld { school: Some(&s), clock: Some((1, 1600)), curfew: (2230, 600), ..default() };
        let st = student(&[]);
        let short = "5 more subjects need 400 Knowledge";
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &qs.book, econ: &[], exam_short: Some(short), student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        assert!(!super::super::takes_tracker(&cat, &qs.book, "side_exams", &me, &g), "the exam can't be sat");
        assert_eq!(super::super::track_of(&cat, &qs.book, &me, &g, &[]).quest.as_deref(), Some("starter_fight"));
        let me = Me { exam_short: None, ..me };
        assert!(super::super::takes_tracker(&cat, &qs.book, "side_exams", &me, &g), "ready: it takes the tracker");
        // Tracked by the student: it stays, reason and all.
        super::super::act(&cat, "Nova", &mut qs, None, shared::quests::QuestAction::Track(Some("side_exams".into())));
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &qs.book, econ: &[], exam_short: Some(short), student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        assert_eq!(super::super::track_of(&cat, &qs.book, &me, &g, &[]).quest.as_deref(), Some("side_exams"));
    }

    /// rc149: Hecat's "Levitate 3 enemies with Levioso" before DADA: the row says where Levioso is taught and points at
    /// today's DADA class; the tracker gives way; learned, the step is plain again.
    #[test]
    fn a_spell_not_learned_says_where_it_is_taught() {
        if !spell_class() {
            return;
        }
        let s = spell_timetable();
        let (cat, _) = crate::quests::content::build(None, &Default::default());
        let mut book = rc149_book(&cat, &[]);
        book.entries.insert("asg_ZSI_01".into(), super::super::model::Entry { def: "asg_ZSI_01".into(), period: String::new(), state: QuestState::Active, counts: vec![0, 0, 0], completed_at: None });
        book.entries.retain(|k, _| k == "asg_ZSI_01");
        let st = student(&[]);
        let g = GuideWorld { school: Some(&s), clock: Some((1, 1100)), curfew: (2230, 600), ..default() };
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let out = suggest(&cat, &me, &g, 0);
        let row = out.iter().find(|r| r.quest.as_deref() == Some("asg_ZSI_01")).expect("Hecat's row");
        let _ = &row;
        assert!(row.why.ends_with(": taught in Defence (DADA), 60 m away") && row.at == Some(Vec3::new(60.0, 0.0, 0.0)), "{row:?}");
        assert!(super::super::track_of(&cat, &book, &me, &g, &out).suggestion, "an assignment that must wait gives way");
        let learned = student(&["Levioso"]);
        let me = Me { student: Some(&learned), ..me };
        let row = suggest(&cat, &me, &g, 0).into_iter().find(|r| r.quest.as_deref() == Some("asg_ZSI_01")).unwrap();
        assert!(!row.why.contains("taught in") && row.at.is_none(), "no fight known: {row:?}");
        let g = GuideWorld { creatures: vec![(Vec3::new(30.0, 0.0, 0.0), "spider")], ..g };
        let row = suggest(&cat, &me, &g, 0).into_iter().find(|r| r.quest.as_deref() == Some("asg_ZSI_01")).unwrap();
        assert_eq!(row.at, Some(Vec3::new(30.0, 0.0, 0.0)), "learned: where a fight is");
        // No school record (ungated): as before.
        assert!(blocked(&Matcher::Spell { spell: Some("Levioso".into()), target: None }, &Me { student: None, ..me }, &g).is_none());
    }

    /// rc149: Monday 09:58, Charms (Lumos, Wingardium Leviosa, Reparo) at 12:00 is two game hours off: its catch-up is
    /// offered after the class line; at 11:00 Charms is near and the class is the way; Charms learned, DADA's catch-up.
    #[test]
    fn a_catchup_lesson_brings_the_first_spells_forward() {
        if !shared::social::env_on("OPENHL_GUIDE_CATCHUP") {
            return;
        }
        let s = spell_timetable();
        let (book, cat) = (Book::default(), Catalog::default());
        let st = student(&[]);
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: Some(&st), alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let g = GuideWorld { school: Some(&s), clock: Some((0, 958)), curfew: (2230, 600), ..default() };
        let out = suggest(&cat, &me, &g, 0);
        assert!(out[0].text == "Take a Charms catch-up lesson" && out[0].at.is_none(), "no spell yet: before the class: {out:?}");
        assert!(out[0].why.starts_with("Lumos, ") && out[0].why.ends_with(", Reparo; from the timetable ([)"), "{out:?}");
        assert!(out[1].text.starts_with("Attend Transfiguration"), "{out:?}");
        let near = GuideWorld { school: Some(&s), clock: Some((0, 1100)), curfew: (2230, 600), ..default() };
        assert!(catchup_line(&me, &near, 0).is_none(), "Charms within 90 game minutes");
        let charms = student(&["Lumos", "WingardiumLeviosa", "Reparo"]);
        let line = catchup_line(&Me { student: Some(&charms), ..me }, &g, 0).expect("DADA's");
        assert!(line.text.contains("Defence (DADA)") && line.why.starts_with("Protego, Stupefy, Levioso"), "{line:?}");
        let out = suggest(&cat, &Me { student: Some(&charms), ..me }, &g, 0);
        assert!(out[0].text.starts_with("Attend Transfiguration") && out[1].text.contains("Defence (DADA)"), "spells known: after the class: {out:?}");
        let mut busy = student(&[]);
        busy.in_lesson = Some(3);
        assert!(catchup_line(&Me { student: Some(&busy), ..me }, &g, 0).is_none(), "not while in a lesson");
        assert!(catchup_line(&Me { student: None, ..me }, &g, 0).is_none(), "no record: no line");
    }

    /// rc149: six assignments, Halls, Towers, Exam Season and a daily: the first assignment, then the first errand, before
    /// the daily; the exam the student can't sit last.
    #[test]
    fn errands_come_before_the_days_tasks() {
        if !errands_first() || !quest_order() {
            return;
        }
        let s = world();
        let mut facts = crate::quests::content::WorldFacts::default();
        for id in ["HOG_Library", "HOG_Owlery", "HOG_TrophyRoom", "HOG_AstronomyTower", "HOG_BellTowers", "HOG_ClockTower", "HOG_GreatHall", "HOG_HospitalWing"] {
            facts.places.insert(id.into(), Vec3::new(100.0, 0.0, 0.0));
        }
        let (cat, _) = crate::quests::content::build(None, &facts);
        let mut book = rc149_book(&cat, &["starter_tour", "starter_class", "starter_floo", "starter_fight", "starter_dungeon", "starter_keys"]);
        for id in ["asg_ZSG_01", "asg_ZSW_01", "asg_ZSI_01", "asg_ZSR_01", "asg_ZZT_01", "side_castle_halls", "side_castle_towers", "side_exams"] {
            // rc169-accept: Garlick's first assignment started itself after the Floo step.
            let started = id == "asg_ZSW_01" && crate::quests::content::garlick_auto() && book.entries.get(id).is_some_and(|e| e.state == QuestState::Active);
            assert!(started || book.accept(id).is_some(), "{id} is on offer");
        }
        book.entries.insert("daily_page@x".into(), super::super::model::Entry { def: "daily_page".into(), period: "x".into(), state: QuestState::Active, counts: vec![0], completed_at: None });
        book.entries.retain(|_, e| e.state != QuestState::Available);
        let g = GuideWorld { school: Some(&s), clock: Some((1, 1600)), curfew: (2230, 600), ..default() };
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: Some("5 more subjects need 400 Knowledge"), student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let rows: Vec<String> = suggest(&cat, &me, &g, 0).into_iter().filter_map(|r| r.quest).collect();
        let at = |id: &str| rows.iter().position(|r| r == id);
        assert!(at("side_castle_halls").is_some(), "{rows:?}");
        assert!(at("daily_page@x").is_none_or(|d| d > at("side_castle_halls").unwrap()), "{rows:?}");
        assert!(at("side_exams").is_none(), "the exam waits at the end: {rows:?}");
    }

    /// rc149: in a dungeon, a chest step points at its nearest chest still to open (none: no waypoint, never another
    /// dungeon's entrance); the key step at the nearest key not caught.
    #[test]
    fn dungeon_chests_and_keys_have_waypoints() {
        let s = world();
        let book = Book::default();
        let chests = [Vec3::new(40.0, 0.0, 0.0), Vec3::new(8.0, -3.0, 0.0)];
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Dungeon, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &chests, first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let g = GuideWorld { school: Some(&s), ..default() };
        if dungeon_chests() {
            assert_eq!(waypoint(&Matcher::Chest { dungeon: Some(true) }, None, &me, &g), Some(chests[1]));
            assert_eq!(waypoint(&Matcher::Chest { dungeon: None }, None, &me, &g), Some(chests[1]), "the daily's chests too");
            assert_eq!(waypoint(&Matcher::Chest { dungeon: Some(true) }, None, &Me { chests: &[], ..me }, &g), None);
        }
        if key_waypoint() {
            let caught: HashSet<String> = [format!("{}SUB_A:Cab", shared::flykeys::CLAIM_PREFIX)].into();
            let g = GuideWorld { keys: vec![("SUB_A:Cab", Vec3::new(5.0, 0.0, 0.0), 1.0), ("SUB_B:Cab", Vec3::new(90.0, 0.0, 0.0), 1.0)], ..g };
            let me = Me { area: Area::Hogwarts, ..me };
            assert_eq!(waypoint(&Matcher::KeyCaught, None, &me, &g), Some(Vec3::new(5.0, 0.0, 0.0)));
            assert_eq!(waypoint(&Matcher::KeyCaught, None, &Me { caught: Some(&caught), ..me }, &g), Some(Vec3::new(90.0, 0.0, 0.0)), "not the one caught");
            // rc171-play: a nearer key whose cabinet is a floor away gives way to one on its own floor; with none, the nearest.
            let stairs = GuideWorld { keys: vec![("SUB_F:Cab", Vec3::new(5.0, 0.0, 0.0), 6.1), ("SUB_H:Cab", Vec3::new(40.0, 0.0, 0.0), 1.0), ("SUB_Q:Cab", Vec3::new(20.0, 0.0, 0.0), 2.9)], ..default() };
            let want = if key_level() { Vec3::new(20.0, 0.0, 0.0) } else { Vec3::new(5.0, 0.0, 0.0) };
            assert_eq!(waypoint(&Matcher::KeyCaught, None, &me, &stairs), Some(want), "the nearest same-floor key");
            let all_far = GuideWorld { keys: vec![("SUB_F:Cab", Vec3::new(5.0, 0.0, 0.0), 6.1), ("SUB_C:Cab", Vec3::new(9.0, 0.0, 0.0), 12.1)], ..default() };
            assert_eq!(waypoint(&Matcher::KeyCaught, None, &me, &all_far), Some(Vec3::new(5.0, 0.0, 0.0)), "none on its floor: the nearest");
        }
    }

    /// rc168-gather (rc166 walk: "Harvest 3 plants" had no marker and nothing streamed at the courtyard): a harvest step
    /// points at the nearest node this player can pick, a brew step at the nearest potion station; none without the
    /// nodes or with `OPENHL_GUIDE_HARVEST_NODE=0`.
    #[test]
    fn a_harvest_step_points_at_the_nearest_ready_node() {
        use crate::gathering::{NodeGuide, NodeRules, NodeStock, Zone, sim::{node_at, test_places}};
        let book = Book::default();
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Hogwarts, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        assert_eq!(waypoint(&Matcher::Harvest, None, &me, &GuideWorld::default()), None, "no nodes loaded");
        let node = |id: u64, x: f32| node_at(id, Vec3::new(x, 0.0, 0.0), Zone::Ring);
        let places = test_places(vec![node(1, 90.0), node(2, 120.0)]);
        let stock = NodeStock::ready();
        let g = GuideWorld { nodes: Some(NodeGuide { places: &places, stock: &stock, rules: NodeRules::ON, now: 0 }), ..default() };
        let want = harvest_node().then_some(Vec3::new(90.0, 0.0, 0.0));
        assert_eq!(waypoint(&Matcher::Harvest, None, &me, &g), want, "the nearest node, beyond the 80 m the client streams");
        assert_eq!(step_at(&Matcher::Harvest, None, &me, &g).1, want, "the tracker's marker");
        assert_eq!(waypoint(&Matcher::Brew, None, &me, &g), None, "no potion station within a short walk");
    }

    /// rc149 (rc148 s5: 5 hp spider babies beside a 110 hp Woodlouse Tank, 15 m away, woke together): a fight is weighed
    /// with the groups that wake beside it, so the lone 40 hp den 100 m further is the first fight.
    #[test]
    fn the_first_fight_counts_the_groups_that_wake_with_it() {
        if !dormant_foes() || !quiet_foes() {
            return;
        }
        let book = Book::default();
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &book, econ: &[], exam_short: None, student: None, alone: true, caught: None, chests: &[], first: &[], craft: None, pw: None, sell: None, after_harvest: false };
        let foes = vec![
            (Vec3::new(500.0, 0.0, 0.0), "spider", 15, 40.0),
            (Vec3::new(515.0, 0.0, 0.0), "spider", 110, 40.0),
            (Vec3::new(515.0, 0.0, 0.0), "spider", 110, 40.0),
            (Vec3::new(600.0, 0.0, 0.0), "wolf", 40, 40.0),
            (Vec3::new(900.0, 0.0, 0.0), "wolf", 5, 40.0),
        ];
        let g = GuideWorld { foes, ..default() };
        assert_eq!(waypoint(&Matcher::Defeat { family: None, area: None, named: false }, None, &me, &g), Some(Vec3::new(600.0, 0.0, 0.0)));
        assert_eq!(woken_health(&g.foes, Vec3::new(500.0, 0.0, 0.0)), 125, "the Tank's group once, not per member row");
    }

    /// rc149: once the starter chain has nothing to do now, one first step at a time (they take turns); before, none.
    #[test]
    fn first_steps_follow_the_starter_chain() {
        let s = world();
        let (cat, _) = crate::quests::content::build(None, &Default::default());
        let first = [
            Suggestion { text: "Rescue a Puffskein with your Nab-Sack".into(), why: "90 m away".into(), at: Some(Vec3::ONE), quest: None },
            Suggestion { text: "Sell your Wolf Byproduct on the Gringotts Exchange".into(), why: "/ex at the Owlery".into(), at: None, quest: None },
        ];
        let g = GuideWorld { school: Some(&s), clock: Some((1, 1600)), curfew: (2230, 600), ..default() };
        let mut st = student(&[]);
        st.year = 1;
        let early = rc149_book(&cat, &["starter_tour", "starter_class"]);
        let me = Me { pos: Vec3::ZERO, year: 1, house: House::Ravenclaw, area: Area::Overland, discovered: None, chest: None, book: &early, econ: &[], exam_short: None, student: Some(&st), alone: true, caught: None, chests: &[], first: &first, craft: None, pw: None, sell: None, after_harvest: false };
        assert!(!suggest(&cat, &me, &g, 0).iter().any(|r| r.text.starts_with("Rescue")), "the Floo is still to do");
        // Past the keys; the village waits for the weekend: settled.
        let done = rc149_book(&cat, &["starter_tour", "starter_class", "starter_floo", "starter_fight", "starter_dungeon", "starter_keys"]);
        let me = Me { book: &done, ..me };
        let rows = suggest(&cat, &me, &g, 0);
        let firsts: Vec<&str> = rows.iter().filter(|r| r.text.starts_with("Rescue") || r.text.starts_with("Sell")).map(|r| r.text.as_str()).collect();
        if hogsmeade_permission() {
            assert_eq!(firsts, ["Rescue a Puffskein with your Nab-Sack"], "{rows:?}");
            let later = suggest(&cat, &me, &g, FIRST_TURN_S);
            assert!(later.iter().any(|r| r.text.starts_with("Sell your Wolf")), "the next one's turn: {later:?}");
        }
        // The facts: a den, a seed carried, something to sell.
        let f = super::super::econ_hints::FirstFacts {
            den: Some(("Puffskein".into(), Vec3::ONE, 90.0)),
            plant: Some(("Mallowsweet Seed".into(), Vec3::X, 42.0)),
            seed_order: Some(("Mallowsweet_Seed".into(), "Mallowsweet Seed".into(), 9)),
            sell: Some("Wolf Byproduct".into()),
            owlery: Some(Vec3::Z),
        };
        let steps: Vec<(String, String)> = super::super::econ_hints::first_steps(&f).into_iter().map(|s| (s.text, s.why)).collect();
        assert_eq!(steps[1], ("Plant your Mallowsweet Seed".to_owned(), "At a potting table, 42 m away".to_owned()), "a seed carried: no order");
        assert_eq!(steps.len(), 3);
        let none = super::super::econ_hints::FirstFacts { plant: None, ..f };
        // rc166-walk: an owl order needs a chat command, so it is left out; the sale names the Owl Post's X instead of /ex.
        let none_steps = super::super::econ_hints::first_steps(&none);
        assert!(none_steps.iter().all(|s| !s.text.starts_with("Order a") && !s.why.contains('/')), "{none_steps:?}");
        assert_eq!(none_steps[1].why, format!("At the Owlery: {}", super::super::econ_hints::EXCHANGE_WAY));
    }
}
