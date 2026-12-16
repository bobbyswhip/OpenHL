//! Lessons (docs/design/progression.md §2.2, §3; owner decision Q2/Q3): the bell is timetabled,
//! the lesson is a session.
//!
//! - **Timetabled sessions**: from a class's bell until 30 game minutes after its end, a student
//!   of that Year standing in the classroom's volume (HL's location volume) is enrolled — on time
//!   inside the class's own window (full attendance), late in the grace (half). Sections seat
//!   [`SECTION_SEATS`]; more students open a parallel section in the same room. A session runs
//!   `--lesson-secs` real seconds (design: 10 minutes) whatever the game clock does.
//! - **Catch-up sessions**: instanced (one student), on request, anywhere: the same activities at
//!   [`KP_CATCHUP`] of the Knowledge, no house points for placings.
//! - **NPC professors only**: HL's professor of the subject runs it (their name on the lesson; the
//!   body is the population's, at the classroom).
//! - **Activities** (server-scored, the client only draws and sends intents):
//!   - a **wand drill**: three targets; each round one is lit and the professor calls a spell; a
//!     hit is the server's own record of the cast — a new `Projectile` of that spell passing the
//!     lit target, an Incendio cone (`WorldSpellCone`) covering it, Lumos/Nox toggled to the cue
//!     (`LumosLit`), Protego raised (`CombatState::protego`), Disillusionment taking hold
//!     (`CombatState::stealth_until`). Spells the lesson teaches may be practised in it.
//!   - a **potion practical**: the lesson's recipe (HL's `PotionDefinition` ingredients) as timed
//!     steps; the right action inside the cauldron's window scores, early / late / wrong less.
//!   - a **quiz** (open-book: drawn from the student's own timetable — times, rooms, professors,
//!     what each class teaches — and Arithmancy's number puzzles; Divination scores participation).
//!   - **practicals at real stations** (`super::practical`): Herbology's class seed at the
//!     Greenhouse potting tables (rc100), Potions' class potion at the classroom's potion stations
//!     (rc101; with no station in reach, the potion steps above).
//!   - the rest (Beasts, Flying, Astronomy, Transfiguration objects) are named stubs on the same
//!     interface, scored as attendance only.
//! - **Rewards** (one store transaction per student): attendance + activities + participation KP
//!   (study fatigue, catch-up and study notes applied), spells taught (learned at ≥ 50 %, else
//!   "introduced" and learned at the next lesson of that subject-year), top-3 house points per
//!   timetabled section, the weekly Diligent bonus.

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, MessageSender, NetworkTarget, Replicate, server::ClientOf};
use shared::{
    combat::{CombatState, Delivery, PlayerId, Projectile, Spell},
    net::{PlayerName, ReliableChannel},
    school::{
        practical::{Practical, PracticalStep},
        *,
    },
    utility::LumosLit,
};

use super::{SchoolData, SchoolSettings, Student, commit, data::room_name, event, feet, house::HouseLedger};
use crate::{CellRooms, ServerPlayer, store::Store, store::school::SchoolOp};

const TARGETS: usize = 3;
/// A timetabled class takes late joiners (half attendance) until this many game minutes after its end.
pub const LATE_JOIN_MIN: u32 = 30;
/// This module's tunables as `lessons.*` properties (docs/properties/lessons.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "lessons";
        /// A wand-drill bolt counts as hitting the lit target when it passes within this distance of it (plus the bolt's radius).
        #[prop(unit = "m", min = 0.0)]
        pub static TARGET_HIT_M: f32 = 0.9;
        /// Leave the classroom (or wander from a catch-up spot) this long and the lesson is forfeit.
        #[prop(unit = "s", min = 0.0)]
        pub static LEAVE_S: f32 = 30.0;
        /// A catch-up (instanced) lesson continues while the student stays within this distance of where it started.
        #[prop(unit = "m", min = 0.0)]
        pub static CATCHUP_RADIUS_M: f32 = 30.0;
        /// Economy integrity (fun review 2026-10-31): catch-up lessons one character may start a real (UTC) day.
        #[prop(min = 0.0)]
        pub static CATCHUP_DAILY: u32 = 3;
        /// rc134: true: a lesson place pays its `school.hp_top3` points only when it beat someone (a section of n pays
        /// its top min(3, n - 1)); false: every place of the top three pays, so a student alone in a section always
        /// comes first (about 280 of the 300-point weekly cap for a lone student following the timetable).
        #[prop()]
        pub static PLACING_BEATS: bool = false;
        /// rc164: rounds in a wand drill (a lesson's drills and an exam's practicals): a short drill teaches the rhythm
        /// without grinding, and the next activity starts when it ends. Scores are hits / rounds, so Knowledge for the
        /// same share of hits is unchanged. 0: as many rounds as the activity's share of `school.lesson_secs` fits (45
        /// six-second rounds at the default 600 s).
        #[prop(min = 0.0)]
        pub static DRILL_ROUNDS: u32 = 10;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// rc164: the rounds of a drill whose time share fits `by_time` rounds, capped by `cap` ([`DRILL_ROUNDS`]; 0 = no cap).
/// Never fewer than three.
pub fn drill_rounds(by_time: usize, cap: u32) -> usize {
    let n = by_time.max(3);
    if cap == 0 { n } else { n.min((cap as usize).max(3)) }
}

/// rc134: does place `rank` (0 = first) of a section of `students` pay its house points ([`PLACING_BEATS`] as `beats`)?
pub fn placing_pays(rank: usize, students: usize, beats: bool) -> bool {
    rank < 3 && (!beats || rank + 1 < students)
}

/// Economy integrity (fun review 2026-10-31, "loops a bot plays well"): `OPENHL_LESSON_FARM_GUARD=0`:
/// unlimited catch-up lessons and attendance Knowledge without study fatigue (an AFK auto student
/// running catch-ups back to back climbed Years on attendance alone).
pub fn farm_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_LESSON_FARM_GUARD"))
}

/// The Knowledge one lesson pays (before the catch-up share and study notes): attendance plus the
/// activities and participation, all under study fatigue with the guard on.
pub fn lesson_kp(attend: f32, act: f32, part: f32, fatigue: f32, guard: bool) -> f32 {
    let attend = if guard { attend * fatigue } else { attend };
    attend + (KP_ACTIVITIES.get() * act + KP_PARTICIPATION.get() * part) * fatigue
}

#[derive(Clone, Debug)]
struct Question {
    text: String,
    options: Vec<String>,
    correct: u8,
}

#[derive(Clone, Debug)]
enum Act {
    Drill { rounds: Vec<String>, round_secs: f32 },
    Quiz { qs: Vec<Question>, q_secs: f32, participation_only: bool },
    Potion { potion: String, steps: Vec<u8>, actions: Vec<String>, step_secs: f32, window: f32 },
    /// rc100: a practical worked at real stations (`super::practical`); `stub` is shown (attendance
    /// only) when a student has no run (no table in the room, the seed missing from the catalog).
    Practical { practical: Practical, stub: String },
    Stub { name: String },
}

#[derive(Clone, Debug)]
struct Activity {
    act: Act,
    secs: f32,
    /// The professor's in-lesson questions (participation KP), not an activity score.
    participation: bool,
}

#[derive(Default, Debug, Clone)]
struct PotionRun {
    next: usize,
    ready_at: f32,
    step_scores: Vec<f32>,
    mistakes: u8,
}

#[derive(Debug, Clone)]
struct Member {
    e: Entity,
    name: String,
    joined_unix: i64,
    on_time: bool,
    /// Score per activity (None: not scored yet / a stub).
    scores: Vec<Option<f32>>,
    /// Drill hits per round of the current drill.
    hits: Vec<bool>,
    /// Quiz answers of the current quiz (by question).
    answers: Vec<Option<u8>>,
    potion: PotionRun,
    /// rc100: this student's practical run (a copy of `practical::ClassWork`'s, refreshed every tick).
    practical: Option<super::practical::ClassRun>,
    outside_since: Option<f32>,
    left: bool,
    /// Last LumosLit seen and when it changed.
    lumos: (bool, f32),
    /// rc162: this member's Lumos drill call for a round: (round, light wanted on) ([`lumos_follows`]).
    lumos_call: Option<(usize, bool)>,
    stealth: bool,
    stealth_at: f32,
    protego_at: f32,
}

struct Session {
    id: u32,
    key: String,
    subject: Subject,
    year: u8,
    section: u8,
    catchup: bool,
    /// An exam sitting (docs/design/progression.md §2.3): a written paper, then practicals.
    exam: bool,
    class: Option<usize>,
    place: Option<usize>,
    room: String,
    professor: String,
    anchor: Vec3,
    cell: Option<usize>,
    started: f32,
    started_unix: i64,
    game_day: u32,
    intro_secs: f32,
    acts: Vec<Activity>,
    /// 0 = intro, 1..=acts.len() = activity, acts.len()+1 = over.
    phase: usize,
    phase_start: f32,
    members: Vec<Member>,
    targets: Vec<(Entity, Vec3)>,
    lit: Option<usize>,
    round: i32,
    last_send: f32,
    dirty: bool,
}

impl Session {
    fn act(&self) -> Option<&Activity> {
        self.phase.checked_sub(1).and_then(|i| self.acts.get(i))
    }
    fn total_secs(&self) -> f32 {
        self.intro_secs + self.acts.iter().map(|a| a.secs).sum::<f32>()
    }
    fn round_of(&self, now: f32) -> i32 {
        match self.act().map(|a| &a.act) {
            Some(Act::Drill { round_secs, rounds }) => (((now - self.phase_start) / round_secs) as i32).min(rounds.len() as i32 - 1),
            Some(Act::Quiz { q_secs, qs, .. }) => (((now - self.phase_start) / q_secs) as i32).min(qs.len() as i32 - 1),
            _ => 0,
        }
    }
}

/// Every running lesson.
#[derive(Resource, Default)]
pub struct Lessons {
    sessions: Vec<Session>,
    next_id: u32,
    rng: u64,
    new_projectiles: Vec<Projectile>,
    /// (class, game day, student) already taught today: a class is attended once per day.
    attended: std::collections::HashSet<(usize, u32, Entity)>,
    stats_started: u32,
    stats_finished: u32,
    /// Students whose exam request passed `exams::requests` (fee taken): start or join a sitting.
    pub exam_requests: Vec<Entity>,
    /// Economy integrity: catch-up lessons started per (UTC day, character).
    catchups: std::collections::HashMap<(i64, i64), u32>,
}

impl Lessons {
    /// rc170 (the quest guide's tracker): the running session `id`: (subject, a catch-up, an exam).
    pub fn running(&self, id: u32) -> Option<(Subject, bool, bool)> {
        self.sessions.iter().find(|s| s.id == id).map(|s| (s.subject, s.catchup, s.exam))
    }

    /// rc170: a book holding one running session `id` (the quest guide's tests).
    #[cfg(test)]
    pub(crate) fn with_running(id: u32, subject: Subject, catchup: bool) -> Lessons {
        let s = Session {
            id,
            key: String::new(),
            subject,
            year: 1,
            section: 1,
            catchup,
            exam: false,
            class: None,
            place: None,
            room: String::new(),
            professor: String::new(),
            anchor: Vec3::ZERO,
            cell: None,
            started: 0.0,
            started_unix: 0,
            game_day: 0,
            intro_secs: 0.0,
            acts: vec![],
            phase: 0,
            phase_start: 0.0,
            members: vec![],
            targets: vec![],
            lit: None,
            round: -1,
            last_send: 0.0,
            dirty: false,
        };
        Lessons { sessions: vec![s], ..Default::default() }
    }

    /// rc149 (the quest guide's catch-up line): catch-up lessons `character` started on UTC day `day`.
    pub fn catchups_had(&self, day: i64, character: i64) -> u32 {
        self.catchups.get(&(day, character)).copied().unwrap_or(0)
    }

    fn rand(&mut self) -> u64 {
        if self.rng == 0 {
            self.rng = crate::store::now() as u64 | 1;
        }
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn pick(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.rand() % n as u64) as usize }
    }

    /// The four options of a question with `correct` among `wrong` (shuffled).
    fn options(&mut self, correct: String, wrong: Vec<String>) -> (Vec<String>, u8) {
        let mut opts: Vec<String> = vec![correct.clone()];
        for w in wrong {
            if !opts.contains(&w) && opts.len() < 4 {
                opts.push(w);
            }
        }
        for filler in ["None of these", "All of these", "Nobody knows", "Ask a prefect"] {
            if opts.len() >= 4 {
                break;
            }
            opts.push(filler.to_owned());
        }
        for i in (1..opts.len()).rev() {
            let j = self.pick(i + 1);
            opts.swap(i, j);
        }
        let c = opts.iter().position(|o| *o == correct).unwrap_or(0) as u8;
        (opts, c)
    }

    /// An open-book question about a Year's timetable (`subject` first).
    fn timetable_question(&mut self, data: &SchoolData, year: u8, subject: Option<Subject>) -> Option<Question> {
        let classes: Vec<&super::data::ClassDef> = data.year_classes(year).collect();
        if classes.is_empty() {
            return None;
        }
        let c = match subject.and_then(|s| classes.iter().find(|c| c.subject == s)) {
            Some(c) if !self.rand().is_multiple_of(3) => *c,
            _ => classes[self.pick(classes.len())],
        };
        let others: Vec<&&super::data::ClassDef> = classes.iter().filter(|o| o.subject != c.subject).collect();
        let kind = self.rand() % 4;
        let (text, correct, wrong) = match kind {
            0 => (
                format!("When does {} (Year {year}) begin?", c.subject.name()),
                hhmm_label(c.start),
                others.iter().map(|o| hhmm_label(o.start)).chain(["09:00", "16:45", "17:15"].map(str::to_owned)).collect::<Vec<_>>(),
            ),
            1 => (
                format!("Where is {} taught?", c.subject.name()),
                room_name(&data.places[c.place].id),
                others.iter().map(|o| room_name(&data.places[o.place].id)).collect(),
            ),
            2 if data.professors.contains_key(&c.subject) => (format!("Who teaches {}?", c.subject.name()), data.professor(c.subject), others.iter().map(|o| data.professor(o.subject)).collect()),
            _ => {
                let keys = teaches(c.subject, year);
                if keys.is_empty() {
                    (
                        format!("Which class meets at {} for Year {year}?", hhmm_label(c.start)),
                        c.subject.name().to_owned(),
                        others.iter().filter(|o| o.start != c.start).map(|o| o.subject.name().to_owned()).collect(),
                    )
                } else {
                    let k = keys[self.pick(keys.len())];
                    let wrong: Vec<String> = CURRICULUM.iter().filter(|(s, y, _)| (*s, *y) != (c.subject, year)).flat_map(|c| c.2.iter()).map(|k| spell_label(k)).collect();
                    let start = self.pick(wrong.len().max(1));
                    let wrong = wrong.iter().cycle().skip(start).take(6).cloned().collect();
                    (format!("Which of these does {} teach in Year {year}?", c.subject.name()), spell_label(k), wrong)
                }
            }
        };
        let (options, correct) = self.options(correct, wrong);
        Some(Question { text, options, correct })
    }

    fn arithmancy_question(&mut self) -> Question {
        let (a, b, c) = (2 + self.pick(11) as i64, 2 + self.pick(9) as i64, 1 + self.pick(20) as i64);
        let ans = a * b - c;
        let wrong = vec![(ans + 1 + self.pick(5) as i64).to_string(), (ans - 1 - self.pick(5) as i64).to_string(), (a * (b + 1) - c).to_string(), (a + b - c).to_string()];
        let (options, correct) = self.options(ans.to_string(), wrong);
        Question { text: format!("Arithmancy: {a} × {b} − {c} = ?"), options, correct }
    }

    fn divination_question(&mut self) -> Question {
        const READS: [&str; 6] = ["What do the tea leaves show you?", "What does the crystal ball reveal?", "Read your partner's palm: what lies ahead?", "Which omen do you see in the smoke?", "What does the star chart foretell?", "Which card did you draw?"];
        const ANS: [&str; 8] = ["A great journey", "A grim, of course", "An unexpected letter", "Rain on Tuesday", "A new friend", "Danger near water", "Good fortune at dinner", "A broken teacup"];
        let q = READS[self.pick(READS.len())].to_owned();
        let s = self.pick(ANS.len());
        let options = (0..4).map(|i| ANS[(s + i * 3) % ANS.len()].to_owned()).collect();
        Question { text: q, options, correct: 0 }
    }

    fn quiz(&mut self, data: &SchoolData, subject: Subject, year: u8, n: usize) -> Vec<Question> {
        (0..n)
            .map(|_| match subject {
                Subject::Arithmancy => self.arithmancy_question(),
                Subject::Divination => self.divination_question(),
                _ => self.timetable_question(data, year, Some(subject)).unwrap_or_else(|| self.arithmancy_question()),
            })
            .collect()
    }

    /// The lesson plan for a subject-year (`total` real seconds).
    fn plan(&mut self, data: &SchoolData, cat: Option<&crate::gathering::CraftCatalog>, subject: Subject, year: u8, total: f32) -> (f32, Vec<Activity>) {
        let intro = (total * 0.05).clamp(4.0, 15.0);
        let q_secs = (total * 0.04).clamp(8.0, 20.0);
        let part = 2.0 * q_secs;
        let rest = (total - intro - part).max(20.0);
        let (a1, a2) = (rest * 0.5, rest * 0.5);
        let taught = teaches(subject, year);
        // Castable drill spells: what the lesson teaches, else spells of earlier years.
        let drillable = |k: &str| -> bool { k == PROTEGO || k == LUMOS || k == "Disillusionment" || Spell::ALL.iter().any(|s| spell_key(*s) == k && *s != Spell::AncientFinisher && s.utility().is_none() && !s.unforgivable()) };
        let mut drill: Vec<String> = taught.iter().filter(|k| drillable(k) && **k != PROTEGO).map(|k| k.to_string()).collect();
        if drill.is_empty() && matches!(subject, Subject::Charms | Subject::Dada) {
            drill = (1..year).rev().flat_map(|y| teaches(subject, y).iter()).filter(|k| drillable(k) && **k != PROTEGO).take(2).map(|k| k.to_string()).collect();
            if drill.is_empty() {
                drill.push("BasicCast".into());
            }
        }
        let drill_act = |lessons: &mut Lessons, keys: &[String], secs: f32| -> Activity {
            let round_secs = 6.0f32.min(secs / 3.0).max(4.0);
            let n = drill_rounds((secs / round_secs) as usize, DRILL_ROUNDS.get());
            let rounds = (0..n).map(|i| keys[i % keys.len()].clone()).collect();
            let _ = lessons;
            Activity { act: Act::Drill { rounds, round_secs }, secs: n as f32 * round_secs, participation: false }
        };
        let quiz_act = |lessons: &mut Lessons, secs: f32, participation: bool| -> Activity {
            let n = ((secs / q_secs) as usize).clamp(2, 6);
            Activity { act: Act::Quiz { qs: lessons.quiz(data, subject, year, n), q_secs, participation_only: subject == Subject::Divination }, secs: n as f32 * q_secs, participation }
        };
        let part_act = Activity {
            act: Act::Quiz {
                qs: (0..2).map(|_| self.timetable_question(data, year, Some(subject)).unwrap_or_else(|| self.arithmancy_question())).collect(),
                q_secs,
                participation_only: subject == Subject::Divination,
            },
            secs: part,
            participation: true,
        };
        let first = match subject {
            Subject::Charms | Subject::Dada => drill_act(self, &drill, a1),
            // rc101: the class potion at a potion station; `class_potion_act` (the panel's steps) when none is in reach.
            Subject::Potions if super::practical::potions_on() => Activity { act: Act::Practical { practical: Practical::Potions, stub: "Practical: brew the lesson's potion at a potion station".into() }, secs: a1, participation: false },
            Subject::Potions => class_potion_act(cat, year, a1),
            Subject::History | Subject::Arithmancy | Subject::Divination => quiz_act(self, a1, false),
            Subject::Transfiguration => Activity { act: Act::Stub { name: "Object exercise: transform the set object".into() }, secs: a1, participation: false },
            Subject::Herbology => {
                let stub = "Practical: pot, water and harvest at the potting tables".to_owned();
                let act = if super::practical::herbology_on() { Act::Practical { practical: Practical::Herbology, stub } } else { Act::Stub { name: stub } };
                Activity { act, secs: a1, participation: false }
            }
            Subject::Beasts => Activity { act: Act::Stub { name: "Practical: feed, brush and calm the classroom beast".into() }, secs: a1, participation: false },
            Subject::Flying => Activity { act: Act::Stub { name: "Ring course over the training grounds".into() }, secs: a1, participation: false },
            Subject::Astronomy => Activity { act: Act::Stub { name: "Star chart: align the telescope to a constellation".into() }, secs: a1, participation: false },
        };
        let second = match subject {
            Subject::Dada if taught.contains(&PROTEGO) || year == 1 => drill_act(self, &[PROTEGO.to_owned()], a2),
            Subject::Dada => drill_act(self, &drill.iter().rev().cloned().collect::<Vec<_>>(), a2),
            _ => quiz_act(self, a2, false),
        };
        (intro, vec![first, part_act, second])
    }

    /// `/startlesson` and catch-up requests: a session for one student, here and now.
    pub fn start_forced(
        &mut self,
        commands: &mut Commands,
        data: &SchoolData,
        rooms: &CellRooms,
        settings: &SchoolSettings,
        e: Entity,
        st: &mut Student,
        subject: Subject,
        catchup: bool,
        at: Vec3,
        facing: Vec3,
        now: f32,
        game_day: u32,
        cell: Option<usize>,
    ) -> Result<u32, String> {
        self.start_forced_with(commands, data, rooms, None, settings, e, st, subject, catchup, at, facing, now, game_day, cell)
    }

    fn start_forced_with(
        &mut self,
        commands: &mut Commands,
        data: &SchoolData,
        rooms: &CellRooms,
        cat: Option<&crate::gathering::CraftCatalog>,
        settings: &SchoolSettings,
        e: Entity,
        st: &mut Student,
        subject: Subject,
        catchup: bool,
        at: Vec3,
        facing: Vec3,
        now: f32,
        game_day: u32,
        cell: Option<usize>,
    ) -> Result<u32, String> {
        if st.in_lesson.is_some() {
            return Err("already in a lesson".into());
        }
        let year = st.year.min(7);
        if !data.year_classes(year).any(|c| c.subject == subject) && !data.classes.is_empty() {
            return Err(format!("{} isn't on the Year {year} timetable", subject.name()));
        }
        let place = data.subject_place(subject).filter(|&p| data.places[p].contains(at, 1.0));
        let (intro, acts) = self.plan(data, cat, subject, year, settings.lesson_secs);
        self.next_id += 1;
        let id = self.next_id;
        let unix = crate::store::now();
        let mut s = Session {
            id,
            key: if catchup { format!("c:{unix}:{}:{}", st.ids.map_or(0, |i| i.1), subject.key()) } else { format!("f:{unix}:{id}:{}", subject.key()) },
            subject,
            year,
            section: 1,
            catchup,
            exam: false,
            class: None,
            place,
            room: place.map_or_else(|| if catchup { "a quiet corner (catch-up)".to_owned() } else { "here".to_owned() }, |p| room_name(&data.places[p].id)),
            professor: data.professor(subject),
            anchor: at,
            cell,
            started: now,
            started_unix: unix,
            game_day,
            intro_secs: intro,
            acts,
            phase: 0,
            phase_start: now,
            members: vec![],
            targets: vec![],
            lit: None,
            round: -1,
            last_send: 0.0,
            dirty: true,
        };
        spawn_targets(commands, &mut s, data, facing, rooms);
        join(&mut s, e, "", st, true, unix);
        self.stats_started += 1;
        info!(
            "school: lesson #{id} {} Y{year} ({}) started for {} — {:.0} s: {}",
            subject.key(),
            if catchup { "catch-up" } else { "forced" },
            s.members.len(),
            s.total_secs(),
            s.acts.iter().map(describe).collect::<Vec<_>>().join(" | ")
        );
        self.sessions.push(s);
        Ok(id)
    }
}

impl Lessons {
    /// The exam paper of a Year: a written paper across the Year's subjects, then up to three
    /// practicals (spells taught that Year the student has learned; Protego / Basic Cast fill in).
    fn plan_exam(&mut self, data: &SchoolData, learned: &std::collections::BTreeSet<String>, year: u8, total: f32) -> (f32, Vec<Activity>) {
        let intro = (total * 0.05).clamp(4.0, 15.0);
        let q_secs = (total * 0.04).clamp(8.0, 20.0);
        let (core, electives) = canon_subjects(year);
        let subjects: Vec<Subject> = core.into_iter().chain(electives).collect();
        let qs: Vec<Question> = (0..6)
            .map(|i| match subjects.get(i % subjects.len().max(1)).copied() {
                Some(Subject::Arithmancy) | None => self.arithmancy_question(),
                Some(sub) => self.timetable_question(data, year, Some(sub)).unwrap_or_else(|| self.arithmancy_question()),
            })
            .collect();
        let written = Activity { act: Act::Quiz { qs: qs.clone(), q_secs, participation_only: false }, secs: qs.len() as f32 * q_secs, participation: false };
        let castable = |k: &str| k == PROTEGO || k == LUMOS || k == "Disillusionment" || Spell::ALL.iter().any(|s| spell_key(*s) == k && *s != Spell::AncientFinisher && s.utility().is_none() && !s.unforgivable());
        let mut keys: Vec<String> = vec![];
        for (subj, y, taught) in CURRICULUM {
            if *y != year || !matches!(subj, Subject::Charms | Subject::Dada | Subject::Transfiguration) {
                continue;
            }
            for k in taught.iter().filter(|k| castable(k) && learned.contains(**k)) {
                if !keys.iter().any(|x| x == k) && keys.len() < 3 {
                    keys.push(k.to_string());
                }
            }
        }
        for k in [PROTEGO, "BasicCast"] {
            if keys.len() < 2 && !keys.iter().any(|x| x == k) {
                keys.push(k.to_owned());
            }
        }
        let rest = (total - intro - written.secs).max(24.0);
        let each = rest / keys.len() as f32;
        let round_secs = 6.0f32.min(each / 3.0).max(4.0);
        let n = drill_rounds((each / round_secs) as usize, DRILL_ROUNDS.get());
        let mut acts = vec![written];
        for k in keys {
            acts.push(Activity { act: Act::Drill { rounds: vec![k; n], round_secs }, secs: n as f32 * round_secs, participation: false });
        }
        (intro, acts)
    }

    /// Starts (or joins) an exam sitting for `e` here and now.
    pub fn start_exam(
        &mut self,
        commands: &mut Commands,
        data: &SchoolData,
        rooms: &CellRooms,
        settings: &SchoolSettings,
        e: Entity,
        st: &mut Student,
        at: Vec3,
        facing: Vec3,
        now: f32,
        game_day: u32,
        cell: Option<usize>,
    ) -> Result<u32, String> {
        if st.in_lesson.is_some() {
            return Err("already in a lesson".into());
        }
        let year = st.year.min(7);
        let unix = crate::store::now();
        if let Some(s) = self.sessions.iter_mut().find(|s| s.exam && s.year == year && s.game_day == game_day && s.phase == 0 && s.anchor.distance(at) < 40.0) {
            join(s, e, "", st, true, unix);
            return Ok(s.id);
        }
        let place = data.great_hall.filter(|&p| data.places[p].contains(at, 1.0));
        let (intro, acts) = self.plan_exam(data, &st.learned, year, settings.lesson_secs);
        self.next_id += 1;
        let id = self.next_id;
        let mut s = Session {
            id,
            key: format!("x:{unix}:{id}:y{year}"),
            subject: Subject::History,
            year,
            section: 1,
            catchup: false,
            exam: true,
            class: None,
            place,
            room: place.map_or_else(|| "the exam room".to_owned(), |p| room_name(&data.places[p].id)),
            professor: format!("The examiners ({})", exam_kind(year)),
            anchor: at,
            cell,
            started: now,
            started_unix: unix,
            game_day,
            intro_secs: intro,
            acts,
            phase: 0,
            phase_start: now,
            members: vec![],
            targets: vec![],
            lit: None,
            round: -1,
            last_send: 0.0,
            dirty: true,
        };
        spawn_targets(commands, &mut s, data, facing, rooms);
        join(&mut s, e, "", st, true, unix);
        self.stats_started += 1;
        info!("school: exam #{id} Y{year} {} started — {:.0} s: {}", exam_kind(year), s.total_secs(), s.acts.iter().map(describe).collect::<Vec<_>>().join(" | "));
        self.sessions.push(s);
        Ok(id)
    }
}

fn describe(a: &Activity) -> String {
    match &a.act {
        Act::Drill { rounds, round_secs } => format!("drill {} rounds of {round_secs:.0} s {:?}", rounds.len(), rounds.iter().collect::<std::collections::BTreeSet<_>>()),
        Act::Quiz { qs, participation_only, .. } => format!("{}{} question(s)", if a.participation { "participation " } else { "quiz " }, qs.len()) + if *participation_only { " (participation-scored)" } else { "" },
        Act::Potion { potion, steps, .. } => format!("potion practical {potion} ({} steps)", steps.len()),
        Act::Practical { practical, .. } => format!("practical {practical:?} at the {:?} stations", practical.station()),
        Act::Stub { name } => format!("stub: {name}"),
    }
}

/// `Recipe:X` keys → HL `PotionDefinition.PotionID`.
pub(crate) fn potion_id(recipe: &str) -> &str {
    match recipe {
        "Wiggenweld" => "WoundCleaning",
        "Invisibility" => "InvisibilityPotion",
        "Thunderbrew" => "AutoDamagePotion",
        "Focus" => "AMFillPotion",
        // rc103: the N.E.W.T. Potions O award (`awards`).
        "Felix Felicis" => "FelixFelicis",
        r => r,
    }
}

fn ingredient_label(id: &str) -> String {
    let core = id.trim_end_matches("_Byproduct");
    super::data::display_name(&core.replace('_', " ")).replace("  ", " ")
}

/// The cauldron steps on the lesson panel for a Year's taught recipe (rc101: the Potions practical's fallback with no
/// potion station in reach, and the practical switched off).
fn class_potion_act(cat: Option<&crate::gathering::CraftCatalog>, year: u8, secs: f32) -> Activity {
    let recipe = teaches(Subject::Potions, year).iter().find_map(|k| k.strip_prefix("Recipe:")).unwrap_or("Wiggenweld");
    potion_act(cat, recipe, secs)
}

fn potion_act(cat: Option<&crate::gathering::CraftCatalog>, recipe: &str, secs: f32) -> Activity {
    let ingredients: Vec<String> = cat
        .and_then(|c| c.potions.get(potion_id(recipe)))
        .map(|p| p.ingredients.iter().map(|(i, _)| ingredient_label(i)).collect())
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["Horklump Juice".into(), "Dittany".into()]);
    let a = ingredients[0].clone();
    let b = ingredients.get(1).cloned().unwrap_or_else(|| "a pinch of salt".into());
    let actions = vec![format!("Add {a}"), format!("Add {b}"), "Stir".into(), "Heat".into()];
    // Add A, stir, add B, heat, stir: the class recipe card.
    let steps = vec![0u8, 2, 1, 3, 2];
    let step_secs = (secs / (steps.len() as f32 + 1.0)).clamp(3.0, 12.0);
    Activity { act: Act::Potion { potion: recipe.to_owned(), steps, actions, step_secs, window: step_secs * 0.6 }, secs, participation: false }
}

fn spawn_targets(commands: &mut Commands, s: &mut Session, data: &SchoolData, facing: Vec3, rooms: &CellRooms) {
    if !s.acts.iter().any(|a| matches!(a.act, Act::Drill { .. })) {
        return;
    }
    let f = Vec3::new(facing.x, 0.0, facing.z).normalize_or(Vec3::NEG_Z);
    let side = Vec3::new(-f.z, 0.0, f.x);
    let pts: Vec<Vec3> = match s.place.and_then(|p| data.places[p].vol.map(|v| (v, data.places[p].feet.y))).filter(|_| !s.catchup && s.class.is_some()) {
        // The classroom's middle, above the desks.
        Some((v, floor)) => (0..TARGETS).map(|i| v.local(-0.5 + 0.5 * i as f32, 0.0, floor + 2.2)).collect(),
        // Seven metres in front of the student.
        None => (0..TARGETS).map(|i| s.anchor + f * 7.0 + side * (2.5 * (i as f32 - 1.0)) + Vec3::Y * 1.7).collect(),
    };
    for (i, p) in pts.into_iter().enumerate() {
        let e = commands
            .spawn((
                Name::new(format!("Lesson target {} #{i}", s.id)),
                LessonTarget { session: s.id, index: i as u8, pos: p, lit: false, spell: String::new() },
                rooms.player_rooms(s.cell),
                Replicate::to_clients(NetworkTarget::All),
            ))
            .id();
        s.targets.push((e, p));
    }
}

/// rc100: the stations a session's practical uses (potting tables, rc101 potion stations): those in the classroom (a
/// timetabled lesson), else within the catch-up radius of where the lesson started.
fn class_tables(s: &Session, data: &SchoolData, places: Option<&crate::gathering::Placements>, practical: Practical) -> Vec<(u64, Vec3)> {
    let Some(places) = places else { return vec![] };
    let tables = places.station_list().filter(|(_, k, _)| *k == practical.station()).map(|(id, _, pos)| (id, pos));
    match s.place.filter(|_| !s.catchup && s.class.is_some()).map(|p| &data.places[p]) {
        // The classroom's tables, else the nearest just outside it (HL's Greenhouse table: `practicals.table_reach_m`).
        Some(room) => super::practical::pick_tables(tables, |p, m| room.contains(p, m), room.vol.map_or(room.feet, |v| v.center)),
        None => tables.filter(|(_, pos)| pos.distance(s.anchor) <= CATCHUP_RADIUS_M.get()).collect(),
    }
}

fn join(s: &mut Session, e: Entity, name: &str, st: &mut Student, on_time: bool, unix: i64) {
    if s.members.iter().any(|m| m.e == e) {
        return;
    }
    s.members.push(Member {
        e,
        name: name.to_owned(),
        joined_unix: unix,
        on_time,
        scores: vec![None; s.acts.len()],
        hits: vec![],
        answers: vec![],
        potion: PotionRun::default(),
        practical: None,
        outside_since: None,
        left: false,
        lumos: (false, 0.0),
        lumos_call: None,
        stealth: false,
        stealth_at: -100.0,
        protego_at: -100.0,
    });
    st.in_lesson = Some(s.id);
    // Practice what the lesson drills (taught spells not learned yet).
    for a in &s.acts {
        if let Act::Drill { rounds, .. } = &a.act {
            st.practice.extend(rounds.iter().cloned());
        }
    }
    st.dirty = true;
    s.dirty = true;
}

/// Records every projectile as it appears (some hit a wall before the next `Update`).
pub fn on_projectile(add: On<Add, Projectile>, q: Query<&Projectile>, mut lessons: ResMut<Lessons>) {
    if lessons.sessions.is_empty() {
        return;
    }
    if let Ok(p) = q.get(add.entity) {
        lessons.new_projectiles.push(*p);
    }
}

/// Does a projectile's line pass the target?
fn passes(p: &Projectile, target: Vec3) -> bool {
    let range = p.spell.def().range;
    let to = target - p.origin;
    let t = to.dot(p.dir).clamp(0.0, range);
    let r = match p.spell.def().delivery {
        Delivery::Projectile { radius, .. } => radius,
        _ => 0.2,
    };
    (p.origin + p.dir * t).distance(target) <= TARGET_HIT_M.get() + r
}

/// rc162: a Lumos drill round asks each student for the opposite of their own light as the round opens (light it if
/// out, put it out if lit), so one press always answers the call; a missed Nox no longer turns the next Lumos call into
/// two presses. `OPENHL_LUMOS_DRILL_FOLLOWS=0`: the calls alternate by round for everyone (Lumos, Nox, ...), as before.
pub fn lumos_follows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_LUMOS_DRILL_FOLLOWS"))
}

/// Round `r`'s Lumos call for a member: light wanted on?
fn lumos_call(m: &Member, r: usize) -> bool {
    match m.lumos_call {
        Some((round, on)) if round == r && lumos_follows() => on,
        _ => r.is_multiple_of(2),
    }
}

/// rc162: a brand-new student's first spell. A student who has learned no castable spell yet learns the first castable
/// spell a lesson teaches when the lesson ends, if they took part (at least [`FIRST_SPELL_MIN_ACT`] of the activities,
/// or half the professor's questions), whatever [`LEARN_THRESHOLD`] says; the lesson's other spells follow the usual
/// rule. Knowledge, XP and every later lesson are unchanged. `OPENHL_FIRST_LESSON_SPELL=0`: no exception (a first
/// lesson below the threshold only introduces its spells).
pub fn first_lesson_spell() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_FIRST_LESSON_SPELL"))
}

/// The share of a lesson's activities (or [`FIRST_SPELL_MIN_PART`] of its questions) that counts as taking part.
pub const FIRST_SPELL_MIN_ACT: f32 = 0.2;
pub const FIRST_SPELL_MIN_PART: f32 = 0.5;

/// Is `key` a spell a player casts (Protego on its key, a spell; not a potion recipe, not Basic Cast)?
fn castable_key(key: &str) -> bool {
    key == PROTEGO || key != "BasicCast" && Spell::ALL.iter().any(|s| spell_key(*s) == key && shared::combat::player_castable(*s))
}

/// rc162: the spell a lesson grants as a student's first ([`first_lesson_spell`]), if any.
pub fn first_spell<'a>(taught: &[&'a str], learned: &std::collections::BTreeSet<String>, act: f32, part: f32, on: bool) -> Option<&'a str> {
    if !on || learned.iter().any(|k| castable_key(k)) || (act < FIRST_SPELL_MIN_ACT && part < FIRST_SPELL_MIN_PART) {
        return None;
    }
    taught.iter().copied().find(|k| castable_key(k) && !is_restricted(k))
}

pub fn tick(
    mut commands: Commands,
    (time, clock, timeline): (Res<Time<Real>>, Res<crate::clock::GameClock>, Res<LocalTimeline>),
    data: Res<SchoolData>,
    settings: Res<SchoolSettings>,
    // rc100: the practicals' catalog, tables and runs.
    (cat, places, mut work): (Option<Res<crate::gathering::CraftCatalog>>, Option<Res<crate::gathering::Placements>>, Option<ResMut<super::practical::ClassWork>>),
    rooms: Res<CellRooms>,
    store: Option<Res<Store>>,
    mut lessons: ResMut<Lessons>,
    mut queues: ResMut<super::ActionQueues>,
    mut ledger: ResMut<HouseLedger>,
    mut cones: MessageReader<crate::combat::WorldSpellCone>,
    mut students: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, &Rotation, &PlayerId, Option<&LumosLit>, Option<&CombatState>)>,
    mut targets: Query<&mut LessonTarget>,
    mut tx_state: Query<&mut MessageSender<LessonState>, With<ClientOf>>,
    mut tx_event: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let unix = crate::store::now();
    let hhmm = clock.hhmm();
    let lessons = &mut *lessons;
    // --- Requests ---
    for (e, a) in std::mem::take(&mut queues.lessons) {
        let Ok((_, name, sp, mut st, pos, rot, ..)) = students.get_mut(e) else { continue };
        match a {
            SchoolAction::StartCatchup { subject } => {
                if !st.loaded {
                    continue;
                }
                // Economy integrity: a few catch-up lessons a real day per character (`lessons.catchup_daily`).
                let key = (utc_day(unix), st.ids.map_or(-(e.to_bits() as i64), |i| i.1));
                if farm_guard() && lessons.catchups.get(&key).copied().unwrap_or(0) >= CATCHUP_DAILY.get() {
                    event(&mut tx_event, sp.link, SchoolEventKind::Info, format!("Can't start a catch-up lesson: {} a day, and you've had them", CATCHUP_DAILY.get()), 0);
                    continue;
                }
                let r = lessons.start_forced_with(&mut commands, &data, &rooms, cat.as_deref(), &settings, e, &mut st, subject, true, feet(pos), rot.0 * Vec3::NEG_Z, now, clock.days, sp.cell);
                match r {
                    Ok(_) => {
                        *lessons.catchups.entry(key).or_default() += 1;
                        lessons.catchups.retain(|k, _| k.0 >= key.0);
                        event(&mut tx_event, sp.link, SchoolEventKind::Lesson, format!("Catch-up lesson: {} (half Knowledge)", subject.name()), 0)
                    }
                    Err(why) => event(&mut tx_event, sp.link, SchoolEventKind::Info, format!("Can't start a catch-up lesson: {why}"), 0),
                }
                if let Some(m) = lessons.sessions.last_mut().and_then(|s| s.members.iter_mut().find(|m| m.e == e)) {
                    m.name = name.0.clone();
                }
            }
            SchoolAction::LeaveLesson => {
                if let Some(s) = st.in_lesson.and_then(|id| lessons.sessions.iter_mut().find(|s| s.id == id))
                    && let Some(m) = s.members.iter_mut().find(|m| m.e == e)
                {
                    m.left = true;
                    s.dirty = true;
                }
            }
            SchoolAction::Answer { session, choice } => {
                let Some(s) = lessons.sessions.iter_mut().find(|s| s.id == session) else { continue };
                let round = s.round_of(now).max(0) as usize;
                let Some(Act::Quiz { qs, .. }) = s.act().map(|a| a.act.clone()) else { continue };
                if let Some(m) = s.members.iter_mut().find(|m| m.e == e && !m.left) {
                    if m.answers.len() < qs.len() {
                        m.answers.resize(qs.len(), None);
                    }
                    if m.answers[round].is_none() && (choice as usize) < qs[round].options.len() {
                        m.answers[round] = Some(choice);
                        s.dirty = true;
                        info!("school: lesson #{session} {} answers Q{} with {} ({})", m.name, round + 1, choice + 1, if choice == qs[round].correct { "right" } else { "wrong" });
                    }
                }
            }
            SchoolAction::Brew { session, action } => {
                let Some(s) = lessons.sessions.iter_mut().find(|s| s.id == session) else { continue };
                let Some(Act::Potion { steps, step_secs, window, .. }) = s.act().map(|a| a.act.clone()) else { continue };
                if let Some(m) = s.members.iter_mut().find(|m| m.e == e && !m.left) {
                    let p = &mut m.potion;
                    if p.next >= steps.len() {
                        continue;
                    }
                    if action != steps[p.next] {
                        p.mistakes += 1;
                        info!("school: lesson #{session} {}: wrong potion step ({} mistakes)", m.name, p.mistakes);
                    } else {
                        let score = if now < p.ready_at - 0.25 {
                            0.3
                        } else if now <= p.ready_at + window {
                            1.0
                        } else {
                            0.7
                        };
                        let penalty = 0.15 * p.mistakes as f32;
                        p.step_scores.push((score - penalty).max(0.0));
                        p.mistakes = 0;
                        p.next += 1;
                        p.ready_at = now + step_secs;
                        info!("school: lesson #{session} {}: potion step {} scored {:.2}", m.name, p.next, score);
                    }
                    s.dirty = true;
                }
            }
            _ => {}
        }
    }
    // --- Enrolment (timetabled) ---
    let weekday = clock.day;
    for (ci, c) in data.classes.iter().enumerate() {
        if c.days & (1 << weekday) == 0 {
            continue;
        }
        let grace_end = {
            let m = hhmm_min(c.end) + LATE_JOIN_MIN;
            (m / 60 * 100 + m % 60) as u16
        };
        if !in_window(c.start, grace_end, hhmm) {
            continue;
        }
        let on_time = hhmm < c.end;
        let place = &data.places[c.place];
        let candidates: Vec<(Entity, String)> = students
            .iter()
            .filter(|(e, _, _, st, pos, ..)| st.loaded && st.in_lesson.is_none() && st.year == c.year && !lessons.attended.contains(&(ci, clock.days, *e)) && place.contains(feet(pos), 1.0))
            .map(|(e, n, ..)| (e, n.0.clone()))
            .collect();
        for (e, name) in candidates {
            // An open section of this class today, else a new one.
            let open = lessons.sessions.iter().position(|s| s.class == Some(ci) && s.game_day == clock.days && s.members.len() < SECTION_SEATS.get() && s.phase <= 2);
            let si = match open {
                Some(i) => i,
                None => {
                    let section = lessons.sessions.iter().filter(|s| s.class == Some(ci) && s.game_day == clock.days).count() as u8 + 1;
                    let (intro, acts) = lessons.plan(&data, cat.as_deref(), c.subject, c.year, settings.lesson_secs);
                    lessons.next_id += 1;
                    let cell = students.get(e).ok().and_then(|r| r.2.cell);
                    let mut s = Session {
                        id: lessons.next_id,
                        key: format!("t:{}:{}:{}:{section}", unix, c.activity, clock.days),
                        subject: c.subject,
                        year: c.year,
                        section,
                        catchup: false,
                        exam: false,
                        class: Some(ci),
                        place: Some(c.place),
                        room: room_name(&place.id),
                        professor: data.professor(c.subject),
                        anchor: place.feet,
                        cell,
                        started: now,
                        started_unix: unix,
                        game_day: clock.days,
                        intro_secs: intro,
                        acts,
                        phase: 0,
                        phase_start: now,
                        members: vec![],
                        targets: vec![],
                        lit: None,
                        round: -1,
                        last_send: 0.0,
                        dirty: true,
                    };
                    spawn_targets(&mut commands, &mut s, &data, Vec3::NEG_Z, &rooms);
                    info!(
                        "school: lesson #{} {} Y{} section {section} opens in the {} ({}) — {:.0} s: {}",
                        s.id,
                        c.subject.key(),
                        c.year,
                        s.room,
                        clock.label(),
                        s.total_secs(),
                        s.acts.iter().map(describe).collect::<Vec<_>>().join(" | ")
                    );
                    lessons.stats_started += 1;
                    lessons.sessions.push(s);
                    lessons.sessions.len() - 1
                }
            };
            let Ok((_, _, sp, mut st, ..)) = students.get_mut(e) else { continue };
            lessons.attended.insert((ci, clock.days, e));
            let s = &mut lessons.sessions[si];
            join(s, e, &name, &mut st, on_time, unix);
            info!("school: {name} joins lesson #{} ({} Y{}, section {}){}", s.id, s.subject.key(), s.year, s.section, if on_time { "" } else { " late" });
            event(
                &mut tx_event,
                sp.link,
                SchoolEventKind::Lesson,
                format!("{}: {} with {}{}", s.room, s.subject.name(), s.professor, if on_time { "" } else { " (late: half attendance)" }),
                0,
            );
        }
    }
    // Exams (fee and eligibility already checked by `exams::requests`).
    for e in std::mem::take(&mut lessons.exam_requests) {
        let Ok((_, name, sp, mut st, pos, rot, ..)) = students.get_mut(e) else { continue };
        let year = st.year.min(7);
        match lessons.start_exam(&mut commands, &data, &rooms, &settings, e, &mut st, feet(pos), rot.0 * Vec3::NEG_Z, now, clock.days, sp.cell) {
            Ok(id) => {
                info!("school: {} sits exam #{id} (Year {year} {})", name.0, exam_kind(year));
                event(&mut tx_event, sp.link, SchoolEventKind::Exam, format!("Year {year} {}: the written paper, then practicals. Good luck!", exam_kind(year)), 0);
            }
            Err(why) => {
                st.exam_pending = None;
                event(&mut tx_event, sp.link, SchoolEventKind::Info, format!("Can't sit the exam: {why}"), 0);
            }
        }
    }
    // Names for forced sessions (the console path has no name).
    for s in &mut lessons.sessions {
        for m in &mut s.members {
            if m.name.is_empty()
                && let Ok(r) = students.get(m.e)
            {
                m.name = r.1.0.clone();
            }
        }
    }
    // --- Observations: what each member did this frame ---
    let new_projectiles = std::mem::take(&mut lessons.new_projectiles);
    let cone_casts: Vec<crate::combat::WorldSpellCone> = cones.read().copied().collect();
    let mut finished: Vec<usize> = vec![];
    for (si, s) in lessons.sessions.iter_mut().enumerate() {
        // Phase changes.
        let phase_len = if s.phase == 0 { s.intro_secs } else { s.act().map_or(0.0, |a| a.secs) };
        if now - s.phase_start >= phase_len {
            // Close the activity that ended.
            if let Some(a) = s.act().cloned() {
                let idx = s.phase - 1;
                // rc100: a practical's last word is the runs' (a harvest this frame counts), then they close.
                if matches!(a.act, Act::Practical { .. })
                    && let Some(w) = work.as_deref_mut()
                {
                    for m in &mut s.members {
                        m.practical = w.runs.get(&m.e).filter(|r| r.session == s.id).cloned();
                    }
                    w.runs.retain(|_, r| r.session != s.id);
                }
                for m in &mut s.members {
                    m.scores[idx] = score_of(&a, m);
                    m.hits.clear();
                    m.answers.clear();
                    m.potion = PotionRun::default();
                }
            }
            s.phase += 1;
            s.phase_start = now;
            s.round = -1;
            s.dirty = true;
            // rc101: a Potions practical with no potion station in reach brews on the lesson panel instead.
            let mut opened: Option<(Practical, Vec<(u64, Vec3)>)> = None;
            if let Some((Act::Practical { practical, .. }, secs)) = s.act().map(|a| (a.act.clone(), a.secs)) {
                let tables = class_tables(s, &data, places.as_deref(), practical);
                if practical == Practical::Potions && tables.is_empty() {
                    info!("school: lesson #{} Potions practical: no potion station in reach; the cauldron steps on the lesson panel", s.id);
                    s.acts[s.phase - 1] = class_potion_act(cat.as_deref(), s.year, secs);
                } else {
                    opened = Some((practical, tables));
                }
            }
            if let Some(a) = s.act() {
                let rounds = match &a.act {
                    Act::Drill { rounds, .. } => rounds.len(),
                    _ => 0,
                };
                let first_ready = match &a.act {
                    Act::Potion { step_secs, .. } => now + step_secs,
                    _ => 0.0,
                };
                for m in &mut s.members {
                    m.hits = vec![false; rounds];
                    m.potion = PotionRun { ready_at: first_ready, ..default() };
                }
            }
            // rc100: a practical opens: each student's class item (seed, rc101 potion) and the classroom's stations.
            if let (Some((practical, tables)), Some(secs)) = (opened, s.act().map(|a| a.secs)) {
                let item = shared::school::practical::class_item(practical, s.year, s.id);
                info!("school: lesson #{} {} practical: {} {:?} station(s) in the room, class {item}", s.id, practical.subject().name(), tables.len(), practical.station());
                let (id, year) = (s.id, s.year);
                for m in s.members.iter_mut().filter(|m| !m.left) {
                    m.practical = cat.as_deref().and_then(|c| super::practical::open(practical, c, id, year, secs, tables.clone()));
                    if let (Some(run), Some(w)) = (&m.practical, work.as_deref_mut()) {
                        w.runs.insert(m.e, run.clone());
                    }
                }
            }
            if s.phase > s.acts.len() {
                finished.push(si);
                continue;
            }
        }
        // Drill rounds: light the round's target.
        let round = s.round_of(now);
        if round != s.round {
            s.round = round;
            s.dirty = true;
            let lit_spell = match s.act().map(|a| &a.act) {
                Some(Act::Drill { rounds, .. }) => rounds.get(round.max(0) as usize).cloned(),
                _ => None,
            };
            let want = lit_spell.as_ref().map(|_| ((s.id as usize).wrapping_mul(7) + round.max(0) as usize * 5) % s.targets.len().max(1));
            s.lit = want;
            for (i, (te, _)) in s.targets.iter().enumerate() {
                if let Ok(mut t) = targets.get_mut(*te) {
                    let lit = want == Some(i);
                    let spell = if lit { lit_spell.clone().unwrap_or_default() } else { String::new() };
                    if t.lit != lit || t.spell != spell {
                        t.lit = lit;
                        t.spell = spell;
                    }
                }
            }
        }
        // rc100: the practicals' runs (worked by gathering's requests) into the members, and the ready notice.
        if matches!(s.act().map(|a| &a.act), Some(Act::Practical { .. }))
            && let Some(w) = work.as_deref()
        {
            let mut ready = vec![];
            let mut changed = false;
            for m in &mut s.members {
                let Some(run) = w.runs.get(&m.e).filter(|r| r.session == s.id) else { continue };
                if run.step(unix) == PracticalStep::Finish && !run.told_ready {
                    ready.push((m.e, run.practical));
                }
                if m.practical.as_ref() != Some(run) {
                    m.practical = Some(run.clone());
                    changed = true;
                }
            }
            for (e, practical) in ready {
                if let Some(run) = work.as_deref_mut().and_then(|w| w.runs.get_mut(&e)) {
                    run.told_ready = true;
                }
                if let Ok(r) = students.get(e) {
                    event(&mut tx_event, r.2.link, SchoolEventKind::Lesson, practical.line(PracticalStep::Finish), 0);
                }
                changed = true;
            }
            s.dirty |= changed;
        }
        // Drill hits.
        let Some(Act::Drill { rounds, round_secs }) = s.act().map(|a| a.act.clone()) else {
            // Not drilling: keep the members' toggles current so a stale Lumos doesn't count later.
            for m in &mut s.members {
                if let Ok(r) = students.get(m.e) {
                    let lit = r.7.is_some_and(|l| l.0);
                    if lit != m.lumos.0 {
                        m.lumos = (lit, now);
                    }
                }
            }
            continue;
        };
        let r = round.max(0) as usize;
        let key = rounds[r].clone();
        let round_start = s.phase_start + r as f32 * round_secs;
        let target = s.lit.and_then(|i| s.targets.get(i)).map(|t| t.1);
        for m in &mut s.members {
            if m.left || m.hits.get(r).copied().unwrap_or(true) {
                continue;
            }
            let Ok((_, _, _, _, _, _, pid, lumos, cs)) = students.get(m.e) else { continue };
            // rc162: the round's call follows this member's own light, set from the light as the round opens.
            if key == LUMOS && m.lumos_call.is_none_or(|c| c.0 != r) {
                m.lumos_call = Some((r, !m.lumos.0));
                s.dirty = true;
            }
            let lit = lumos.is_some_and(|l| l.0);
            if lit != m.lumos.0 {
                m.lumos = (lit, now);
            }
            if let Some(cs) = cs {
                if cs.protego {
                    m.protego_at = now;
                }
                let st_now = cs.stealthed(tick);
                if st_now && !m.stealth {
                    m.stealth_at = now;
                }
                m.stealth = st_now;
            }
            let cue_on = lumos_call(m, r);
            let hit = match key.as_str() {
                LUMOS => m.lumos.0 == cue_on && m.lumos.1 >= round_start,
                PROTEGO => m.protego_at >= round_start,
                "Disillusionment" => m.stealth_at >= round_start,
                k => {
                    let Some(t) = target else { continue };
                    new_projectiles.iter().any(|p| p.caster == pid.0 && spell_key(p.spell) == k && passes(p, t))
                        || cone_casts.iter().any(|c| c.caster == pid.0 && spell_key(c.spell) == k && shared::combat::in_cone(c.origin, c.dir, c.range + 1.0, c.half_angle_deg, t))
                }
            };
            if hit {
                m.hits[r] = true;
                s.dirty = true;
                info!("school: lesson #{} {} hits round {} ({key})", s.id, m.name, r + 1);
            }
        }
    }
    // --- Membership: leaving the room forfeits ---
    for s in &mut lessons.sessions {
        // rc100: during a practical, working at its table is being in the room.
        let practical = matches!(s.act().map(|a| &a.act), Some(Act::Practical { .. }));
        for m in &mut s.members {
            if m.left {
                continue;
            }
            let Ok((_, _, sp, mut st, pos, ..)) = students.get_mut(m.e) else {
                m.left = true;
                continue;
            };
            let f = feet(pos);
            let at_table = practical && m.practical.as_ref().is_some_and(|r| r.at_table(f));
            let inside = at_table
                || match (s.catchup || s.class.is_none(), s.place) {
                    (false, Some(p)) => data.places[p].contains(f, 2.0),
                    _ => f.distance(s.anchor) <= CATCHUP_RADIUS_M.get(),
                };
            if inside {
                m.outside_since = None;
            } else if let Some(t) = m.outside_since {
                if now - t > LEAVE_S.get() {
                    m.left = true;
                }
            } else {
                m.outside_since = Some(now);
                event(&mut tx_event, sp.link, SchoolEventKind::Lesson, format!("Come back to the lesson within {:.0} s or it is forfeit", LEAVE_S.get()), 0);
            }
            if m.left {
                st.in_lesson = None;
                st.practice.clear();
                st.dirty = true;
                s.dirty = true;
                info!("school: {} left lesson #{} early (forfeit)", m.name, s.id);
                event(&mut tx_event, sp.link, SchoolEventKind::Lesson, "You left the lesson early: no Knowledge this time", 0);
                if let Ok(mut tx) = tx_state.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(LessonState { session: s.id, subject: s.subject, year: s.year, result: Some(LessonResult::default()), ..default() });
                }
            }
        }
    }
    // --- States to members ---
    for s in &mut lessons.sessions {
        if !s.dirty && now - s.last_send < 1.0 {
            continue;
        }
        s.dirty = false;
        s.last_send = now;
        let students_n = s.members.iter().filter(|m| !m.left).count() as u8;
        for m in &s.members {
            if m.left {
                continue;
            }
            let Ok((_, _, sp, ..)) = students.get(m.e) else { continue };
            let state = state_for(s, m, now, students_n);
            if let Ok(mut tx) = tx_state.get_mut(sp.link) {
                tx.send::<ReliableChannel>(state);
            }
        }
    }
    // rc100: runs of students who left or whose lesson moved on close (their class pots go with them).
    if let Some(w) = work.as_deref_mut() {
        let open = |e: &Entity, r: &super::practical::ClassRun| lessons.sessions.iter().any(|s| s.id == r.session && matches!(s.act().map(|a| &a.act), Some(Act::Practical { .. })) && s.members.iter().any(|m| m.e == *e && !m.left));
        if w.runs.iter().any(|(e, r)| !open(e, r)) {
            w.runs.retain(|e, r| open(e, r));
        }
    }
    // --- Ends ---
    for si in finished.into_iter().rev() {
        let s = lessons.sessions.remove(si);
        lessons.stats_finished += 1;
        finish(&mut commands, s, &data, store.as_deref(), &mut ledger, &mut students, &mut tx_state, &mut tx_event, unix);
    }
}

/// An activity's score for a member (0..1), `None` for a stub (attendance only).
fn score_of(a: &Activity, m: &Member) -> Option<f32> {
    match &a.act {
        Act::Drill { rounds, .. } => Some(m.hits.iter().filter(|h| **h).count() as f32 / rounds.len().max(1) as f32),
        Act::Quiz { qs, participation_only, .. } => {
            let right = m.answers.iter().enumerate().filter(|(i, a)| a.is_some_and(|a| *participation_only || qs.get(*i).is_some_and(|q| q.correct == a))).count();
            Some(right as f32 / qs.len().max(1) as f32)
        }
        Act::Potion { steps, .. } => Some(m.potion.step_scores.iter().sum::<f32>() / steps.len().max(1) as f32),
        // No run (no table in the room): attendance only, as the stub.
        Act::Practical { .. } => m.practical.as_ref().map(|r| r.score()),
        Act::Stub { .. } => None,
    }
}

fn state_for(s: &Session, m: &Member, now: f32, students: u8) -> LessonState {
    let elapsed = now - s.started;
    let phase_len = if s.phase == 0 { s.intro_secs } else { s.act().map_or(0.0, |a| a.secs) };
    let activity = match s.act() {
        None => ActivityView::Intro { line: format!("{}: Settle down, everyone. Today in {}: {}.", s.professor, s.subject.name(), s.acts.iter().filter(|a| !a.participation).map(short).collect::<Vec<_>>().join(", then ")) },
        Some(a) => match &a.act {
            Act::Drill { rounds, .. } => {
                let r = s.round_of(now).max(0) as usize;
                let key = rounds[r].clone();
                let cue = match key.as_str() {
                    LUMOS if !lumos_call(m, r) => NOX_CUE.into(),
                    LUMOS => LUMOS_CUE.into(),
                    PROTEGO => "Protego! Shields up.".into(),
                    "Disillusionment" => "Disillusionment! Vanish from sight.".into(),
                    k => format!("{}! At the lit target.", spell_label(k)),
                };
                ActivityView::Drill { spell: key, cue, round: r as u8 + 1, rounds: rounds.len() as u8, hits: m.hits.iter().filter(|h| **h).count() as u8 }
            }
            Act::Quiz { qs, participation_only, .. } => {
                let q = s.round_of(now).max(0) as usize;
                ActivityView::Quiz {
                    question: qs[q].text.clone(),
                    options: qs[q].options.clone(),
                    q: q as u8 + 1,
                    qs: qs.len() as u8,
                    answered: m.answers.get(q).copied().flatten(),
                    participation: *participation_only || a.participation,
                }
            }
            Act::Potion { potion, steps, actions, window, .. } => ActivityView::Potion {
                potion: potion.clone(),
                steps: steps.iter().map(|i| actions[*i as usize].clone()).collect(),
                actions: actions.clone(),
                next: m.potion.next as u8,
                ready_in: (m.potion.ready_at - now).max(0.0),
                window: *window,
                quality: m.potion.step_scores.iter().sum::<f32>() / steps.len().max(1) as f32,
            },
            Act::Practical { stub, .. } => ActivityView::Stub { name: m.practical.as_ref().map_or_else(|| stub.clone(), |r| r.line(crate::store::now()).to_owned()) },
            Act::Stub { name } => ActivityView::Stub { name: name.clone() },
        },
    };
    let scored: Vec<f32> = s.acts.iter().zip(&m.scores).filter(|(a, _)| !a.participation).filter_map(|(_, sc)| *sc).collect();
    let part = s.acts.iter().zip(&m.scores).find(|(a, _)| a.participation).and_then(|(_, sc)| *sc).unwrap_or(0.0);
    LessonState {
        session: s.id,
        subject: s.subject,
        year: s.year,
        section: s.section,
        catchup: s.catchup,
        professor: s.professor.clone(),
        room: s.room.clone(),
        phase: s.phase.saturating_sub(1) as u8,
        activities: s.acts.len() as u8,
        activity,
        secs_left: (phase_len - (now - s.phase_start)).max(0.0),
        lesson_left: (s.total_secs() - elapsed).max(0.0),
        score: if scored.is_empty() { 0.0 } else { scored.iter().sum::<f32>() / scored.len() as f32 },
        participation: part,
        on_time: m.on_time,
        students,
        result: None,
    }
}

fn short(a: &Activity) -> String {
    match &a.act {
        Act::Drill { rounds, .. } => format!("a wand drill ({})", rounds.iter().map(|k| spell_label(k)).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ")),
        Act::Quiz { .. } => "a short quiz".into(),
        Act::Potion { potion, .. } => format!("brewing {potion}"),
        Act::Practical { practical: Practical::Herbology, .. } => "potting the class seed".into(),
        Act::Practical { practical: Practical::Potions, .. } => "brewing the class potion".into(),
        Act::Stub { name } => name.to_lowercase(),
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    commands: &mut Commands,
    s: Session,
    data: &SchoolData,
    store: Option<&Store>,
    ledger: &mut HouseLedger,
    students: &mut Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, &Rotation, &PlayerId, Option<&LumosLit>, Option<&CombatState>)>,
    tx_state: &mut Query<&mut MessageSender<LessonState>, With<ClientOf>>,
    tx_event: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    unix: i64,
) {
    for (t, _) in &s.targets {
        commands.entity(*t).try_despawn();
    }
    let _ = data;
    if s.exam {
        for m in s.members.iter() {
            let Ok((_, name, sp, mut st, ..)) = students.get_mut(m.e) else { continue };
            st.in_lesson = None;
            st.practice.clear();
            st.dirty = true;
            if m.left {
                info!("school: {} walked out of exam #{} (no result; the attempt and any fee stand)", name.0, s.id);
                super::exams::walked_out(store, &mut st, unix);
                continue;
            }
            let written = m.scores.first().copied().flatten().unwrap_or(0.0);
            let practicals: Vec<f32> = m.scores.iter().skip(1).map(|x| x.unwrap_or(0.0)).collect();
            let out = super::exams::conclude(store, ledger, &mut st, &name.0, written, &practicals, unix);
            if let Ok(mut tx) = tx_state.get_mut(sp.link) {
                let result = LessonResult { kp: 0, score: out.overall / 100.0, learned: out.learned.clone(), introduced: vec![], rank: 1, house_points: out.house_points, grade: out.grade.clone() };
                tx.send::<ReliableChannel>(LessonState { session: s.id, subject: s.subject, year: s.year, section: s.section, catchup: false, professor: s.professor.clone(), room: s.room.clone(), result: Some(result), ..default() });
            }
            for line in out.lines {
                event(tx_event, sp.link, SchoolEventKind::Exam, line, 0);
            }
            if out.house_points != 0 {
                event(tx_event, sp.link, SchoolEventKind::HousePoints, format!("{:+} points to {} (exam)", out.house_points, super::data::house_name(st.house)), out.house_points);
            }
        }
        return;
    }
    // Activity / participation fractions and the placing.
    let mut results: Vec<(usize, f32, f32)> = vec![];
    for (i, m) in s.members.iter().enumerate() {
        if m.left {
            continue;
        }
        let acts: Vec<f32> = s.acts.iter().zip(&m.scores).filter(|(a, _)| !a.participation).map(|(_, sc)| sc.unwrap_or(0.5)).collect();
        let act = if acts.is_empty() { 0.5 } else { acts.iter().sum::<f32>() / acts.len() as f32 };
        let part = s.acts.iter().zip(&m.scores).find(|(a, _)| a.participation).and_then(|(_, sc)| *sc).unwrap_or(0.0);
        results.push((i, act, part));
    }
    let mut order: Vec<usize> = (0..results.len()).collect();
    order.sort_by(|a, b| (results[*b].1 * 3.0 + results[*b].2).total_cmp(&(results[*a].1 * 3.0 + results[*a].2)));
    info!("school: lesson #{} {} Y{} over — {} student(s)", s.id, s.subject.key(), s.year, results.len());
    let session_op = SchoolOp::Session {
        id: s.key.clone(),
        subject: s.subject.key().into(),
        year: s.year,
        section: s.section,
        kind: if s.catchup { "catchup".into() } else if s.class.is_some() { "timetabled".into() } else { "forced".into() },
        game_day: s.game_day as i64,
        started_at: s.started_unix,
        ended_at: unix,
    };
    for (rank, &ri) in order.iter().enumerate() {
        let (mi, act, part) = results[ri];
        let m = &s.members[mi];
        let Ok((_, name, sp, mut st, ..)) = students.get_mut(m.e) else { continue };
        let attend = if m.on_time { KP_ATTEND_ON_TIME.get() } else { KP_ATTEND_GRACE.get() };
        let fatigue = if st.lessons_today < FULL_LESSONS_PER_DAY.get() {
            1.0
        } else if st.lessons_today < FATIGUED_LESSONS_PER_DAY.get() {
            KP_FATIGUED.get()
        } else {
            0.0
        };
        // Economy integrity (fun review 2026-10-31): study fatigue covers attendance too, so a lesson past
        // the day's fatigued limit pays nothing (an AFK auto student no longer climbs Years on attendance).
        let mut kp = lesson_kp(attend, act, part, fatigue, farm_guard());
        if s.catchup {
            kp *= KP_CATCHUP.get();
        }
        // rc103 (§2.3): a N.E.W.T. class whose O.W.L. was below E is remedial (`awards.remedial_kp`).
        let remedial = super::awards::remedial(&st, s.subject, s.year);
        if remedial {
            kp *= super::awards::REMEDIAL_KP.get();
        }
        let mut ops = vec![session_op.clone()];
        let mut note_used = false;
        if let Some(i) = st.notes.iter().position(|n| *n == s.subject) {
            st.notes.remove(i);
            kp += STUDY_NOTE_KP.get();
            note_used = true;
        }
        // rc100: Well Fed at a meal (+5 %).
        let kp = (super::wellfed::boost(&st, unix, kp) * st.sheet.mul(shared::bloodline::Attr::Scholarship)).round() as i64;
        let cid = st.ids.map_or(0, |i| i.1);
        // Spells: learned at >= 50 %, else introduced; an introduced one is learned at the next lesson.
        let mut learned = vec![];
        let mut introduced = vec![];
        let first = first_spell(teaches(s.subject, s.year), &st.learned, act, part, first_lesson_spell());
        for k in teaches(s.subject, s.year) {
            if is_restricted(k) || st.learned.contains(*k) {
                continue;
            }
            if act >= LEARN_THRESHOLD.get() || st.introduced.contains(*k) || first == Some(*k) {
                st.learned.insert(k.to_string());
                st.introduced.remove(*k);
                learned.push(k.to_string());
                ops.push(SchoolOp::Spell { key: k.to_string(), state: "learned".into(), source: format!("lesson:{}", s.key) });
                ops.push(SchoolOp::Ledger { track: "spell".into(), delta: 1, source_kind: "lesson".into(), source_ref: k.to_string(), idem: format!("spell:{cid}:{k}") });
            } else {
                st.introduced.insert(k.to_string());
                introduced.push(k.to_string());
                ops.push(SchoolOp::Spell { key: k.to_string(), state: "introduced".into(), source: format!("lesson:{}", s.key) });
            }
        }
        let rec = st.subjects.entry((s.subject, s.year)).or_default();
        rec.kp += kp;
        rec.total += 1;
        if fatigue >= 1.0 && !s.catchup {
            rec.full += 1;
        }
        let pct = rec.kp as f32 / rec.total.max(1) as f32;
        st.lessons_today += 1;
        st.lessons_week += 1;
        let score_json = serde_json::json!({ "activities": act, "participation": part, "scores": m.scores, "on_time": m.on_time, "catchup": s.catchup, "fatigue": fatigue, "note": note_used }).to_string();
        ops.push(SchoolOp::Attendance { session: s.key.clone(), joined_at: m.joined_unix, on_time: m.on_time, score_json, kp });
        ops.push(SchoolOp::Kp { subject: s.subject.key().into(), year: s.year, kp, full: fatigue >= 1.0 && !s.catchup });
        ops.push(SchoolOp::Ledger { track: "kp".into(), delta: kp, source_kind: "lesson".into(), source_ref: s.key.clone(), idem: format!("kp:{}:{cid}", s.key) });
        ops.push(SchoolOp::Counter { day: utc_day(unix), key: "lessons".into(), delta: 1 });
        ops.push(SchoolOp::Counter { day: utc_week(unix), key: "w:lessons".into(), delta: 1 });
        if note_used {
            ops.push(st.tomes_op());
        }
        // House points: the section's top three (timetabled lessons only), the Diligent week.
        let mut hp = 0;
        if !s.catchup && s.class.is_some() && placing_pays(rank, results.len(), PLACING_BEATS.get()) && act >= 0.3 {
            let pts = shared::school::hp_top3(rank);
            ops.push(ledger.award(&mut st, pts, &format!("lesson placing #{}", rank + 1), &s.key, format!("top3:{}:{cid}", s.key)));
            hp += pts;
        }
        if st.lessons_week >= DILIGENT_LESSONS.get() && !st.diligent_paid {
            st.diligent_paid = true;
            ops.push(ledger.award(&mut st, HP_DILIGENT.get(), "Diligent week", "", format!("diligent:{}:{cid}", utc_week(unix))));
            ops.push(SchoolOp::Counter { day: utc_week(unix), key: "w:diligent".into(), delta: 1 });
            hp += HP_DILIGENT.get();
            event(tx_event, sp.link, SchoolEventKind::HousePoints, format!("Diligent week: {:+} points to {}", HP_DILIGENT.get(), super::data::house_name(st.house)), HP_DILIGENT.get());
        }
        st.in_lesson = None;
        st.practice.clear();
        st.dirty = true;
        commit(store, &st, None, ops);
        let room = crate::ror::decor_enabled();
        let (shown, shown_intro) = (named(&learned, room), named(&introduced, room));
        let result = LessonResult { kp: kp.max(0) as u32, score: act, learned: shown.clone(), introduced: shown_intro, rank: rank as u8 + 1, house_points: hp, grade: grade(pct).to_owned() };
        info!(
            "school: {} — {} Y{} lesson #{}: activities {:.0} %, participation {:.0} %, {kp} KP{}{}{}, rank {}, {hp:+} house points{}{}",
            name.0,
            s.subject.key(),
            s.year,
            s.id,
            act * 100.0,
            part * 100.0,
            if s.catchup { " (catch-up x0.5)" } else { "" },
            if remedial { " (remedial)" } else { "" },
            if note_used { " (+15 study notes)" } else { "" },
            rank + 1,
            if learned.is_empty() { String::new() } else { format!(", learned {learned:?}") },
            if introduced.is_empty() { String::new() } else { format!(", introduced {introduced:?}") }
        );
        if let Ok(mut tx) = tx_state.get_mut(sp.link) {
            tx.send::<ReliableChannel>(LessonState { session: s.id, subject: s.subject, year: s.year, section: s.section, catchup: s.catchup, professor: s.professor.clone(), room: s.room.clone(), result: Some(result), ..default() });
        }
        for k in &shown {
            event(tx_event, sp.link, SchoolEventKind::Learned, format!("You learned {}!", spell_label(k)), 0);
        }
        if remedial {
            let pct = (super::awards::REMEDIAL_KP.get() * 100.0).round();
            event(tx_event, sp.link, SchoolEventKind::Info, format!("Remedial {}: {pct:.0} % Knowledge (your O.W.L. was below E)", s.subject.name()), 0);
        }
        if hp > 0 {
            event(tx_event, sp.link, SchoolEventKind::HousePoints, format!("{hp:+} points to {} ({})", super::data::house_name(st.house), s.subject.name()), hp);
        }
    }
    // Members who left: their attendance is recorded with no Knowledge.
    for m in s.members.iter().filter(|m| m.left) {
        if let Ok((_, _, _, st, ..)) = students.get(m.e) {
            commit(store, st, None, vec![session_op.clone(), SchoolOp::Attendance { session: s.key.clone(), joined_at: m.joined_unix, on_time: m.on_time, score_json: "{\"left\":true}".into(), kp: 0 }]);
        }
    }
}

/// rc138: HL's Room of Requirement tools (`SpellKnowledge` context `Sanctuary`), taught in Transfiguration (Years 3-4).
pub const ROOM_TOOLS: [&str; 2] = ["Transformation", "Conjuration"];

/// rc138: the spells a lesson result names. A Room tool is learned and kept but not named while decorating the Room is
/// closed (`ror::decor_enabled`), since nothing else uses it (`OPENHL_ROOM_TOOLS_QUIET=0`: always named).
fn named(keys: &[String], room_open: bool) -> Vec<String> {
    let quiet = !room_open && shared::social::env_on("OPENHL_ROOM_TOOLS_QUIET");
    keys.iter().filter(|k| !(quiet && ROOM_TOOLS.contains(&k.as_str()))).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc138: Year 3's Transformation and Year 4's Conjuration (HL's Room tools) are not named while the Room is closed;
    /// every other key is, and both are once the Room is open. They are the curriculum's own keys.
    #[test]
    fn room_tools_are_named_only_with_the_room() {
        for k in ROOM_TOOLS {
            assert!(CURRICULUM.iter().any(|c| c.0 == Subject::Transfiguration && c.2.contains(&k)), "{k} is taught");
        }
        let keys: Vec<String> = ["Transformation", "Glacius", "Conjuration"].map(String::from).to_vec();
        assert_eq!(named(&keys, false), ["Glacius"]);
        assert_eq!(named(&keys, true), keys);
        assert!(!crate::ror::decor_enabled(), "the Room is closed by default");
    }

    /// rc162: a brand-new student's first lesson that teaches a castable spell grants its first one when they took part;
    /// a student who already casts a learned spell, a lesson with nothing castable, or no participation get nothing extra.
    #[test]
    fn a_first_lesson_teaches_its_first_spell() {
        use std::collections::BTreeSet;
        let none = BTreeSet::new();
        let charms = teaches(Subject::Charms, 1);
        assert_eq!(first_spell(charms, &none, 0.25, 0.0, true), Some(LUMOS), "a few drill hits");
        assert_eq!(first_spell(charms, &none, 0.0, 0.5, true), Some(LUMOS), "the professor's questions answered");
        assert_eq!(first_spell(charms, &none, 0.1, 0.0, true), None, "barely took part");
        assert_eq!(first_spell(charms, &none, 0.9, 1.0, false), None, "OPENHL_FIRST_LESSON_SPELL=0");
        assert_eq!(first_spell(teaches(Subject::Dada, 1), &none, 0.3, 0.0, true), Some(PROTEGO));
        // Potions' recipe and subjects with nothing to cast grant nothing; neither does a student with a spell already.
        assert_eq!(first_spell(teaches(Subject::Potions, 1), &none, 1.0, 1.0, true), None);
        assert_eq!(first_spell(teaches(Subject::Herbology, 1), &none, 1.0, 1.0, true), None);
        let lumos: BTreeSet<String> = [LUMOS.to_owned()].into();
        assert_eq!(first_spell(teaches(Subject::Dada, 1), &lumos, 0.3, 0.0, true), None, "only the first");
        let recipe: BTreeSet<String> = ["Recipe:Wiggenweld".to_owned()].into();
        assert_eq!(first_spell(charms, &recipe, 0.3, 0.0, true), Some(LUMOS), "a recipe is not a spell");
        assert!(first_lesson_spell(), "on by default");
    }

    /// rc162: a Lumos drill call follows the member's own light (one press answers every call); without a call recorded
    /// for the round, the calls alternate by round (Lumos first).
    #[test]
    fn the_lumos_call_follows_the_students_light() {
        let mut m = Member {
            e: Entity::PLACEHOLDER,
            name: "Nova".into(),
            joined_unix: 0,
            on_time: true,
            scores: vec![],
            hits: vec![],
            answers: vec![],
            potion: PotionRun::default(),
            practical: None,
            outside_since: None,
            left: false,
            lumos: (false, 0.0),
            lumos_call: None,
            stealth: false,
            stealth_at: 0.0,
            protego_at: 0.0,
        };
        assert!(lumos_call(&m, 0) && !lumos_call(&m, 1), "alternating before a call is set");
        // Round 3 (a Nox round by parity) opens with the light out: the call is Lumos.
        m.lumos_call = Some((3, true));
        assert!(lumos_follows());
        assert!(lumos_call(&m, 3));
        assert!(lumos_call(&m, 4), "a stale call falls back to the parity");
        assert!(!lumos_call(&m, 5));
    }

    /// rc134: `lessons.placing_beats` off (default): the top three pay, alone too; on: a place pays only when it beat someone.
    #[test]
    fn a_place_pays_when_it_beat_someone() {
        assert!(!PLACING_BEATS.get(), "off by default");
        let paid = |n: usize, beats: bool| (0..n).filter(|&r| placing_pays(r, n, beats)).count();
        assert_eq!([1, 2, 3, 4, 10].map(|n| paid(n, false)), [1, 2, 3, 3, 3]);
        assert_eq!([1, 2, 3, 4, 10].map(|n| paid(n, true)), [0, 1, 2, 3, 3]);
    }

    #[test]
    fn projectile_pass() {
        let p = Projectile { spell: Spell::Stupefy, caster: 1, cast_id: 1, origin: Vec3::ZERO, dir: Vec3::NEG_Z, spawn_tick: 0, rewind: 0, flags: 0, target: 0 };
        assert!(passes(&p, Vec3::new(0.5, 0.0, -7.0)));
        assert!(!passes(&p, Vec3::new(2.0, 0.0, -7.0)));
        assert!(!passes(&p, Vec3::new(0.0, 0.0, 7.0)));
    }

    /// rc100: Herbology's first activity is the practical; its score is the run's (potted, harvested on time), and
    /// a student with no run (no table in the room) gets the stub's attendance-only credit, as before.
    #[test]
    fn herbology_runs_the_practical() {
        let mut l = Lessons::default();
        let (_, acts) = l.plan(&SchoolData::default(), None, Subject::Herbology, 1, 600.0);
        let a = &acts[0];
        assert!(matches!(&a.act, Act::Practical { practical: Practical::Herbology, .. }), "{:?}", a.act);
        assert!(a.secs >= 120.0, "time to walk, pot, grow ({}) and harvest", a.secs);
        let mut m = Member {
            e: Entity::from_bits(5),
            name: "Ada".into(),
            joined_unix: 0,
            on_time: true,
            scores: vec![None; 3],
            hits: vec![],
            answers: vec![],
            potion: PotionRun::default(),
            practical: None,
            outside_since: None,
            left: false,
            lumos: (false, 0.0),
            lumos_call: None,
            stealth: false,
            stealth_at: 0.0,
            protego_at: 0.0,
        };
        assert_eq!(score_of(a, &m), None, "no run: attendance only");
        let mut cat = crate::gathering::CraftCatalog::default();
        cat.plants.insert("Dittany".into(), crate::gathering::PlantRow { id: "Dittany".into(), product: "Dittany_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
        cat.seeds.insert("Dittany_Seed".into(), "Dittany".into());
        let mut run = super::super::practical::open_herb(&cat, 1, 1, a.secs, vec![(9, Vec3::ZERO)]).unwrap();
        m.practical = Some(run.clone());
        assert_eq!(score_of(a, &m), Some(0.0), "a run nobody potted scores nothing");
        run.started = Some((9, 10));
        run.ready_at = 10 + run.work_s;
        run.finished = Some(run.ready_at + 1);
        m.practical = Some(run);
        assert_eq!(score_of(a, &m), Some(1.0));
        // The whole practical done pays its 60 Knowledge share (on time, fresh, no participation): 20 + 60 = 80.
        assert!((lesson_kp(KP_ATTEND_ON_TIME.get(), 1.0, 0.0, 1.0, true) - (KP_ATTEND_ON_TIME.get() + KP_ACTIVITIES.get())).abs() < 1e-3);
    }

    /// rc100: HL's real Herbology classroom (`HOG_Greenhouses`' volume, converted as `SchoolData::load` does with the
    /// default world origin) and HL's one Greenhouse potting table (the server's `/crafts stations`): the table stands
    /// 1.84 m outside the volume, so it serves the timetabled practical through `practicals.table_reach_m` (3 m), and a
    /// student working on its far side counts as in the room.
    #[test]
    fn the_greenhouse_table_serves_the_timetabled_practical() {
        let o = [354430.0f32, -443246.0, -83000.0];
        let ue = |x: f32, y: f32, z: f32| Vec3::new(x - o[0], z - o[2], y - o[1]) * 0.01;
        let room = super::super::data::Place {
            id: "HOG_Greenhouses".into(),
            feet: ue(356545.75, -472054.28, -86496.34),
            vol: Some(super::super::data::Vol { center: ue(357090.72, -472798.78, -86013.73), half: Vec2::new(3583.75, 774.03) * 0.01, half_y: 7.8966, rot: (-63.0f32).to_radians() }),
        };
        let table = (5_439_622_035_493_872_438u64, Vec3::new(29.8, -38.0, -322.9));
        let far = (1u64, Vec3::new(120.0, -38.0, -322.9));
        assert!(!room.contains(table.1, 1.0), "HL's table is outside the classroom's volume");
        let center = room.vol.unwrap().center;
        let picked = super::super::practical::pick_tables([far, table].into_iter(), |p, m| room.contains(p, m), center);
        assert_eq!(picked, vec![table], "the nearest table within 3 m of the room");
        assert!(!room.contains(table.1, 1.5) && room.contains(table.1, 2.0), "the table is 1.84 m out: a reach under that would miss it");
        // Standing 2 m past the table, away from the room: outside the lesson's 2 m margin, but at the table.
        let (s, c) = room.vol.unwrap().rot.sin_cos();
        let outward = -Vec3::new(-s, 0.0, c);
        let student = table.1 + outward * 2.0;
        assert!(!room.contains(student, 2.0));
        let mut cat = crate::gathering::CraftCatalog::default();
        cat.plants.insert("Dittany".into(), crate::gathering::PlantRow { id: "Dittany".into(), product: "Dittany_Byproduct".into(), growth_s: 600, regrowth_s: 600, multi: true, yield_planted: 5, yield_foraged: 1, size: 0 });
        cat.seeds.insert("Dittany_Seed".into(), "Dittany".into());
        let run = super::super::practical::open_herb(&cat, 1, 1, 265.0, picked).unwrap();
        assert!(run.at_table(student) && !run.at_table(room.feet));
    }

    /// rc101: HL's real Potions classroom (`HOG_Class_Potions`' volume, converted as `SchoolData::load` does with the
    /// default world origin) and HL's ten castle potion stations (the server's `/crafts stations`): seven stand inside
    /// the volume (one 0.13 m past its edge, inside the 1 m margin), so a timetabled lesson serves all seven and none of
    /// the three further out; a student brewing at the classroom stations is in the room without the at-station rule.
    #[test]
    fn the_potions_classroom_stations_serve_the_timetabled_practical() {
        let o = [354430.0f32, -443246.0, -83000.0];
        let ue = |x: f32, y: f32, z: f32| Vec3::new(x - o[0], z - o[2], y - o[1]) * 0.01;
        let room = super::super::data::Place {
            id: "HOG_Class_Potions".into(),
            feet: ue(357404.28, -462495.94, -85650.0),
            vol: Some(super::super::data::Vol { center: ue(357404.28, -462495.94, -85543.96), half: Vec2::new(418.85, 1014.06) * 0.01, half_y: 1.8366, rot: (-63.0f32).to_radians() }),
        };
        let stations: Vec<(u64, Vec3)> = [
            (33.9, -188.5),
            (31.1, -191.5),
            (23.6, -195.6),
            (32.8, -186.1),
            (30.4, -193.4),
            (28.3, -180.3),
            (24.1, -193.4),
            (28.4, -193.1),
            (33.4, -184.2),
            (28.8, -178.2),
        ]
        .iter()
        .enumerate()
        .map(|(i, (x, z))| (i as u64 + 1, Vec3::new(*x, -26.5, *z)))
        .collect();
        let picked = super::super::practical::pick_tables(stations.iter().copied(), |p, m| room.contains(p, m), room.vol.unwrap().center);
        assert_eq!(picked.iter().map(|p| p.0).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 7, 8], "the seven inside the classroom");
        assert!(picked.iter().all(|(_, p)| room.contains(*p, 2.0)), "brewing there is being in the room (the lesson's 2 m margin)");
        assert!(!room.contains(stations[5].1, 3.0), "the far ones are well outside");
        let mut cat = crate::gathering::CraftCatalog::default();
        cat.potions.insert("WoundCleaning".into(), crate::gathering::PotionRow { id: "WoundCleaning".into(), ingredients: vec![("HorklumpJuice".into(), 1), ("Dittany_Byproduct".into(), 1)], brew_s: 15, yield_qty: 1, recipe_item: None });
        let run = super::super::practical::open(Practical::Potions, &cat, 1, 1, 265.0, picked).unwrap();
        assert_eq!((run.tables.len(), run.item.as_str()), (7, "WoundCleaning"));
    }

    /// rc164: every drill of a default lesson is `lessons.drill_rounds` rounds (no time left over inside it: the
    /// activity lasts exactly its rounds), and a share of hits scores what it scored in the long drill.
    #[test]
    fn drills_are_short_and_score_the_same() {
        assert_eq!(DRILL_ROUNDS.get(), 10);
        assert_eq!(drill_rounds(45, 10), 10);
        assert_eq!(drill_rounds(45, 0), 45, "0: by time, as before");
        assert_eq!(drill_rounds(7, 10), 7, "a short lesson keeps its own count");
        assert_eq!(drill_rounds(1, 10), 3);
        assert_eq!(drill_rounds(45, 1), 3);
        let mut l = Lessons::default();
        let data = SchoolData::default();
        for subject in [Subject::Charms, Subject::Dada] {
            let (_, acts) = l.plan(&data, None, subject, 1, 600.0);
            let drills: Vec<(usize, f32, f32)> = acts.iter().filter_map(|a| if let Act::Drill { rounds, round_secs } = &a.act { Some((rounds.len(), *round_secs, a.secs)) } else { None }).collect();
            assert!(!drills.is_empty(), "{subject:?}");
            for (n, round_secs, secs) in drills {
                assert_eq!(n, 10, "{subject:?}");
                assert_eq!(secs, n as f32 * round_secs, "the drill ends with its last round");
                assert!(secs <= 60.0, "about a minute: {secs}");
            }
        }
        let (_, acts) = l.plan_exam(&data, &Default::default(), 1, 600.0);
        assert!(acts.iter().all(|a| !matches!(&a.act, Act::Drill { rounds, .. } if rounds.len() != 10)));
        // The same share of hits: the same score (and so the same Knowledge).
        let member = |hits: Vec<bool>| Member {
            e: Entity::PLACEHOLDER,
            name: String::new(),
            joined_unix: 0,
            on_time: true,
            scores: vec![],
            hits,
            answers: vec![],
            potion: PotionRun::default(),
            practical: None,
            outside_since: None,
            left: false,
            lumos: (false, 0.0),
            lumos_call: None,
            stealth: false,
            stealth_at: 0.0,
            protego_at: 0.0,
        };
        let drill = |n: usize| Activity { act: Act::Drill { rounds: vec![LUMOS.to_owned(); n], round_secs: 6.0 }, secs: n as f32 * 6.0, participation: false };
        let share = |n: usize, k: usize| score_of(&drill(n), &member((0..n).map(|i| i < k).collect()));
        assert_eq!(share(45, 45), share(10, 10));
        assert_eq!(share(45, 27), share(10, 6), "60 %");
        assert_eq!(share(45, 18), share(10, 4), "40 %");
        assert_eq!(share(45, 0), share(10, 0));
    }

    #[test]
    fn plans_and_quizzes() {
        let mut l = Lessons::default();
        let data = SchoolData::default();
        let (intro, acts) = l.plan(&data, None, Subject::Dada, 1, 150.0);
        assert!(intro > 0.0 && acts.len() == 3);
        assert!(matches!(&acts[0].act, Act::Drill { rounds, .. } if rounds.iter().any(|k| k == "Stupefy")));
        assert!(matches!(&acts[2].act, Act::Drill { rounds, .. } if rounds.iter().all(|k| k == PROTEGO)));
        assert!(acts[1].participation);
        let (_, acts) = l.plan(&data, None, Subject::Charms, 1, 600.0);
        assert!(matches!(&acts[0].act, Act::Drill { rounds, .. } if rounds.iter().all(|k| k == LUMOS)));
        let (_, acts) = l.plan(&data, None, Subject::Potions, 1, 600.0);
        assert!(matches!(&acts[0].act, Act::Practical { practical: Practical::Potions, .. }), "rc101: the station practical");
        assert!(matches!(&class_potion_act(None, 1, 300.0).act, Act::Potion { steps, actions, .. } if steps.len() == 5 && actions.len() == 4), "its fallback");
        let q = l.arithmancy_question();
        assert_eq!(q.options.len(), 4);
        let parse = |s: &str| s.trim_start_matches("Arithmancy: ").trim_end_matches(" = ?").replace(['×', '−'], " ");
        let n: Vec<i64> = parse(&q.text).split_whitespace().filter_map(|x| x.parse().ok()).collect();
        assert_eq!(q.options[q.correct as usize], (n[0] * n[1] - n[2]).to_string());
        // Unforgivables never appear in a lesson plan.
        for subject in Subject::ALL {
            for y in 1..=7 {
                let (_, acts) = l.plan(&data, None, subject, y, 300.0);
                for a in acts {
                    if let Act::Drill { rounds, .. } = a.act {
                        assert!(rounds.iter().all(|k| !is_restricted(k)));
                    }
                }
            }
        }
    }
}
