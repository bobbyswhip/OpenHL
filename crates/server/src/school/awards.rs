//! rc103: what exam grades award (docs/design/progression.md §2.3).
//!
//! - **The awards** ([`AWARDS`]): a subject's grade at a Year's exam teaches something, through the same saved
//!   "learned" rows a lesson writes (`spell_knowledge`, source `exam:<award id>`), so the store, the server's
//!   `Student::learned` and the client (`CraftSync.recipes`, built from it by `gathering::track_taught`) agree and
//!   it survives restarts. Built: the N.E.W.T. Potions O teaches the Felix Felicis recipe.
//! - **When**: at the sitting ([`exams::conclude`](super::exams::conclude); the result panel and the notice name
//!   it), and once a session on load ([`backfill`]) for a character whose record already holds the grade (sat
//!   before this was built, or with `awards.on` off at the time).
//! - **Never twice**: an award is owed only while its key is not learned; the store row is keyed by
//!   (character, key) and stays learned, and the ledger row carries the idempotency key `award:<character>:<id>`.
//!   Knowing a recipe is a yes / no, so a repeat could not add anything anyway.
//! - **Remedial N.E.W.T. classes** ([`remedial`]): Years 6-7 after the O.W.L.s, a subject whose O.W.L. is below E
//!   pays `awards.remedial_kp` of its lesson Knowledge.
//! - **Economy**: no gold. The recipe lets its holder brew Felix from Lacewing Flies and Fluxweed, inside the
//!   existing node, pot and brew-time limits (progression.md "As built (rc103)").

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    net::PlayerName,
    school::{SchoolEvent, SchoolEventKind, Subject, exam_kind},
};

use super::{Student, commit, event};
use crate::{
    ServerPlayer,
    store::{Store, school::SchoolOp},
};

pub mod tuning {
    shared::tunables! {
        prefix = "awards";
        /// Exam grades award what progression.md §2.3 promises (the N.E.W.T. Potions O teaches Felix Felicis).
        #[prop()]
        pub static ON: bool = true;
        /// On load, a character whose record already holds an award's grade receives it (once).
        #[prop()]
        pub static BACKFILL: bool = true;
        /// N.E.W.T. classes (Years 6-7) after the O.W.L.s: the share of lesson Knowledge a subject pays when its
        /// O.W.L. is below E (progression.md §2.3 "remedial"; 1: full Knowledge for everyone).
        #[prop(min = 0.0, max = 1.0)]
        pub static REMEDIAL_KP: f32 = 0.5;
        /// rc137: the O.W.L. grade that keeps a subject's N.E.W.T. classes at full Knowledge (`T`..`O`; progression.md
        /// §2.3: E). A student who meets the Year 5 Knowledge with catch-ups gets A in most subjects, so at E most of
        /// Years 6-7 is remedial (`scratch/notes/rc137-years-protocol.md`).
        #[prop()]
        pub static REMEDIAL_BELOW: String = "E".to_owned();
    }
}

/// rc137: [`REMEDIAL_BELOW`] when it names a grade, else E.
pub fn full_grade() -> String {
    let g = REMEDIAL_BELOW.get().trim().to_ascii_uppercase();
    if grade_rank(&g).is_some() { g } else { "E".to_owned() }
}
pub use tuning::*;

/// One exam award: a grade at least `grade` in `subject` at the Year `year` exam teaches `learns`.
#[derive(Clone, Copy, Debug)]
pub struct Award {
    pub id: &'static str,
    pub year: u8,
    pub subject: Subject,
    pub grade: &'static str,
    /// The `Student::learned` key (`Recipe:X` keys are recipes, `gathering::taught_recipes`).
    pub learns: &'static str,
    /// Said in notices and the guide.
    pub what: &'static str,
}

/// Every built exam award (progression.md §2.3).
pub const AWARDS: &[Award] = &[Award { id: "newt_potions_o", year: 7, subject: Subject::Potions, grade: "O", learns: "Recipe:Felix Felicis", what: "the Felix Felicis recipe" }];

/// O 5, E 4, A 3, P 2, D 1, T 0; anything else (no grade, "walked out") none.
pub fn grade_rank(g: &str) -> Option<u8> {
    ["T", "D", "P", "A", "E", "O"].iter().position(|x| *x == g).map(|i| i as u8)
}

/// `got` is `min` or better.
pub fn meets(got: &str, min: &str) -> bool {
    matches!((grade_rank(got), grade_rank(min)), (Some(g), Some(m)) if g >= m)
}

/// The better of two grades (the best grade counts, progression.md §2.3).
pub fn best<'a>(a: &'a str, b: &'a str) -> &'a str {
    if grade_rank(b).unwrap_or(0) > grade_rank(a).unwrap_or(0) || grade_rank(a).is_none() { b } else { a }
}

/// The awards `st`'s grades have earned and `st` doesn't hold yet.
pub fn owed(st: &Student) -> Vec<&'static Award> {
    if !ON.get() {
        return vec![];
    }
    AWARDS.iter().filter(|a| st.grades.get(&(a.subject, a.year)).is_some_and(|g| meets(g, a.grade)) && !st.learned.contains(a.learns)).collect()
}

/// Grants `a` to `st` (in memory) and returns the store ops; `how` is `exam` or `backfill` (the ledger's source).
pub fn grant(st: &mut Student, a: &Award, how: &str) -> Vec<SchoolOp> {
    st.learned.insert(a.learns.to_owned());
    st.introduced.remove(a.learns);
    st.dirty = true;
    let cid = st.ids.map_or(0, |i| i.1);
    vec![
        SchoolOp::Spell { key: a.learns.to_owned(), state: "learned".into(), source: format!("exam:{}", a.id) },
        SchoolOp::Ledger { track: "award".into(), delta: 1, source_kind: how.into(), source_ref: a.id.into(), idem: format!("award:{cid}:{}", a.id) },
    ]
}

/// The notice line of an award.
pub fn line(a: &Award) -> String {
    format!("{} {} {}: you learn {}", exam_kind(a.year), a.subject.name(), a.grade, a.what)
}

/// The top grade of a Year's exam, for "What next?" ("An O: +20 house points; in Potions, the Felix Felicis recipe").
pub fn top_grade(year: u8) -> String {
    let mut s = format!("An O: {:+} house points", shared::school::HP_GRADE_O.get());
    if ON.get() {
        for a in AWARDS.iter().filter(|a| a.year == year && a.grade == "O") {
            s.push_str(&format!("; in {}, {}", a.subject.name(), a.what));
        }
        if year == 5 && REMEDIAL_KP.get() < 1.0 {
            let g = full_grade();
            s.push_str(&format!("; {} {g} or better keeps that subject's N.E.W.T. classes at full Knowledge", if matches!(g.as_str(), "A" | "E" | "O") { "an" } else { "a" }));
        }
    }
    s
}

/// The exam's awards for a student who has just been graded: grants each one owed, returns (ops, learned keys,
/// notice lines).
pub fn at_exam(st: &mut Student) -> (Vec<SchoolOp>, Vec<String>, Vec<String>) {
    let (mut ops, mut keys, mut lines) = (vec![], vec![], vec![]);
    for a in owed(st) {
        ops.extend(grant(st, a, "exam"));
        keys.push(a.learns.to_owned());
        lines.push(line(a));
    }
    (ops, keys, lines)
}

/// N.E.W.T. classes are remedial (part Knowledge) in `subject`: a Year 6-7 student who sat the O.W.L.s with that
/// subject's O.W.L. below `awards.remedial_below` (E; or not taken). Students placed in Year 6-7 by staff, with no O.W.L. sitting on record,
/// are not.
pub fn remedial(st: &Student, subject: Subject, year: u8) -> bool {
    if !ON.get() || !(6..=7).contains(&year) || REMEDIAL_KP.get() >= 1.0 || !st.exams.iter().any(|x| x.year == 5 && grade_rank(&x.grade).is_some()) {
        return false;
    }
    !st.grades.get(&(subject, 5)).is_some_and(|g| meets(g, &full_grade()))
}

/// Checked once a session: the record has loaded and owed awards were granted.
#[derive(Component)]
pub struct AwardsChecked;

/// Once a session, after the record loads: a character whose saved grades earned an award it doesn't hold
/// receives it (characters who sat the exam before the award was built). See the module docs for why it can't
/// grant twice.
pub fn backfill(
    mut commands: Commands,
    store: Option<Res<Store>>,
    mut q: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student), Without<AwardsChecked>>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    for (e, name, sp, mut st) in &mut q {
        if !st.loaded {
            continue;
        }
        commands.entity(e).insert(AwardsChecked);
        if !BACKFILL.get() {
            continue;
        }
        let mut ops = vec![];
        for a in owed(&st) {
            ops.extend(grant(&mut st, a, "backfill"));
            info!("school: {} — back-filled exam award {} ({})", name.0, a.id, a.learns);
            event(&mut links, sp.link, SchoolEventKind::Learned, line(a), 0);
        }
        commit(store.as_deref(), &st, None, ops);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::school::ExamRow;
    use shared::appearance::House;

    const FELIX: &str = "Recipe:Felix Felicis";

    fn newt(st: &mut Student, potions: &str) {
        st.year = 7;
        st.grades.insert((Subject::Potions, 7), potions.into());
    }

    #[test]
    fn grade_order() {
        assert!(meets("O", "O") && meets("O", "E") && meets("E", "A"));
        assert!(!meets("E", "O") && !meets("walked out", "T") && !meets("", "T"));
        assert_eq!((best("E", "O"), best("O", "A"), best("walked out", "P")), ("O", "O", "P"));
    }

    /// rc137: `awards.remedial_below` defaults to progression.md §2.3's E, and the guide line says the grade it holds.
    #[test]
    fn remedial_grade_is_the_property() {
        assert_eq!(full_grade(), REMEDIAL_BELOW.get().trim().to_ascii_uppercase());
        if REMEDIAL_KP.get() < 1.0 && ON.get() {
            assert!(top_grade(5).contains(&format!(" {} or better keeps", full_grade())), "{}", top_grade(5));
        }
    }

    /// A N.E.W.T. Potions O owes Felix once; an E, an O.W.L. (Year 5) O or another subject's O don't.
    #[test]
    fn newt_potions_o_teaches_felix_once() {
        let mut st = Student::new(House::Slytherin, true, None);
        newt(&mut st, "E");
        st.grades.insert((Subject::Potions, 5), "O".into());
        st.grades.insert((Subject::Charms, 7), "O".into());
        assert!(owed(&st).is_empty(), "a lower grade does not grant");
        assert!(at_exam(&mut st).0.is_empty() && !st.learned.contains(FELIX));
        newt(&mut st, "O");
        let (ops, keys, lines) = at_exam(&mut st);
        assert_eq!(keys, [FELIX]);
        assert!(lines[0].contains("N.E.W.T.") && lines[0].contains("Felix Felicis"), "{lines:?}");
        assert!(ops.iter().any(|o| matches!(o, SchoolOp::Spell { key, state, source } if key == FELIX && state == "learned" && source == "exam:newt_potions_o")));
        assert!(st.learned.contains(FELIX));
        assert!(owed(&st).is_empty() && at_exam(&mut st).0.is_empty(), "granted once");
    }

    /// The award reaches the potion station's list: `taught_recipes` turns the key into HL's card.
    #[test]
    fn the_award_is_the_felix_card() {
        assert_eq!(crate::school::lessons::potion_id("Felix Felicis"), "FelixFelicis");
    }

    #[test]
    fn the_guide_names_the_top_grade() {
        assert!(top_grade(7).contains("in Potions, the Felix Felicis recipe"), "{}", top_grade(7));
        assert!(top_grade(5).contains("an E or better") && !top_grade(3).contains(';'), "{} / {}", top_grade(5), top_grade(3));
    }

    #[test]
    fn remedial_after_a_weak_owl() {
        let mut st = Student::new(House::Hufflepuff, true, None);
        st.year = 6;
        assert!(!remedial(&st, Subject::Potions, 6), "staff-placed Year 6, no O.W.L. sitting: full Knowledge");
        st.exams.push(ExamRow { year: 5, kind: "O.W.L.".into(), attempt: 1, sat_at: 1, passed: true, grade: "E".into() });
        st.grades.insert((Subject::Potions, 5), "A".into());
        st.grades.insert((Subject::Charms, 5), "E".into());
        assert!(remedial(&st, Subject::Potions, 6) && !remedial(&st, Subject::Charms, 7));
        assert!(remedial(&st, Subject::Divination, 6), "an elective not taken at O.W.L.");
        assert!(!remedial(&st, Subject::Potions, 5), "Year 5 is not a N.E.W.T. class");
    }

    /// Persistence and back-fill idempotence: a record saved with a N.E.W.T. Potions O (before rc103) loads owing
    /// Felix; the grant survives a restart; granting again (a second login, a replayed commit) writes nothing new;
    /// a record with an E owes nothing.
    #[test]
    fn the_award_persists_and_backfills_once() {
        use crate::store::Repo;
        use shared::appearance::Appearance;
        let dir = crate::store::tests::scratch("rc103-awards");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.db");
        let mut r = crate::store::sqlite::SqliteRepo::open(&path).unwrap();
        let a = r.create_account("ada", "h", 1).unwrap().unwrap();
        let sat = |r: &mut crate::store::sqlite::SqliteRepo, name: &str, g: &str| {
            let c = r.save_character(a.id, name, &Appearance::default(), 1).unwrap().unwrap();
            let ops = [
                SchoolOp::Ensure { house: "Slytherin".into() },
                SchoolOp::Exam { year: 7, kind: "N.E.W.T.".into(), attempt: 1, written_score: 0.9, practical_json: "{}".into(), grade: g.into(), passed: true, fee: 0 },
                SchoolOp::Grade { subject: "Potions".into(), year: 7, grade: g.into() },
            ];
            r.commit_school(a.id, c, None, &ops, 2).unwrap();
            c
        };
        let (top, low) = (sat(&mut r, "Ada", "O"), sat(&mut r, "Ben", "E"));
        let load = |r: &mut crate::store::sqlite::SqliteRepo, c: i64| {
            let mut st = Student::new(House::Slytherin, true, Some((a.id, c)));
            st.apply_save(r.load_school(c, 3).unwrap());
            st
        };
        let mut st = load(&mut r, top);
        assert_eq!(owed(&st).len(), 1);
        let ops = grant(&mut st, &AWARDS[0], "backfill");
        r.commit_school(a.id, top, None, &ops, 4).unwrap();
        r.commit_school(a.id, top, None, &ops, 5).unwrap();
        drop(r);
        let mut r = crate::store::sqlite::SqliteRepo::open(&path).unwrap();
        let st = load(&mut r, top);
        assert!(st.learned.contains(FELIX) && owed(&st).is_empty(), "known after a restart, owed nothing");
        assert!(owed(&load(&mut r, low)).is_empty(), "an E owes nothing");
        drop(r);
        let conn = rusqlite::Connection::open(&path).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM progress_ledger WHERE character_id = ?1 AND track = 'award'", [top], |r| r.get(0)).unwrap();
        let src: String = conn.query_row("SELECT source FROM spell_knowledge WHERE character_id = ?1 AND spell = ?2", rusqlite::params![top, FELIX], |r| r.get(0)).unwrap();
        assert_eq!((n, src.as_str()), (1, "exam:newt_potions_o"));
    }

    /// `backfill` initialises in a World, grants an owed award to a loaded record once (the marker), and leaves a
    /// lower grade alone.
    #[test]
    fn backfill_grants_once_in_world() {
        let mut app = App::new();
        app.add_systems(Update, backfill);
        let mut owed_st = Student::new(House::Gryffindor, true, None);
        newt(&mut owed_st, "O");
        let mut low = Student::new(House::Gryffindor, true, None);
        newt(&mut low, "E");
        let mut loading = Student::new(House::Gryffindor, true, None);
        newt(&mut loading, "O");
        loading.loaded = false;
        let player = |n: &str| (PlayerName(n.into()), ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None });
        let a = app.world_mut().spawn((player("A"), owed_st)).id();
        let b = app.world_mut().spawn((player("B"), low)).id();
        let c = app.world_mut().spawn((player("C"), loading)).id();
        app.update();
        let learned = |app: &App, e: Entity| app.world().get::<Student>(e).unwrap().learned.contains(FELIX);
        assert!(learned(&app, a) && !learned(&app, b) && !learned(&app, c));
        assert!(app.world().get::<AwardsChecked>(a).is_some() && app.world().get::<AwardsChecked>(c).is_none(), "still loading: checked later");
        // Already held: a second look owes nothing (and the marker keeps it from looking again).
        assert!(owed(app.world().get::<Student>(a).unwrap()).is_empty());
        app.world_mut().get_mut::<Student>(c).unwrap().loaded = true;
        app.update();
        assert!(learned(&app, c));
    }
}
