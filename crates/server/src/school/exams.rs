//! Exams and Year promotion (docs/design/progression.md §2.3, §8.1).
//!
//! - **When / where**: Saturdays, the Great Hall, enrolment 10:00-14:00 game time (`school.exam_start`,
//!   `school.exam_enrol_end`; rc76 widened it from 10:30)
//!   (`SchoolAction::SitExam`); admin `/startexam <name> [force]` sits one here and now.
//! - **Eligibility**: Knowledge ≥ `T(Year)` (400 … 1000) in all but two of the Year's core
//!   subjects. A failed attempt can be retaken after a week, for 250 g × Year (a sink).
//! - **The sitting** reuses the lesson framework (`lessons::Lessons::start_exam`): a written
//!   paper across the Year's subjects, then up to three practicals (spells taught that Year).
//! - **Grades**: per subject 60 % the lessons' Knowledge average + 40 % the exam (written; the
//!   wand subjects half written, half practical). Pass = overall ≥ A with at most two subjects
//!   below A. Year 5 is the O.W.L. year, Year 7 the N.E.W.T. (graduation).
//! - **Promotion**: Year + 1 (house points +25, plus O +20 / E +10 per subject), the Combat
//!   Level cap rises and banked combat XP turns into levels; Year 3 brings Hogsmeade permission
//!   on any day. Every sitting is an `exams` row; grades are `subject_progress` rows.

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{net::PlayerName, school::*};

use super::{ActionQueues, SchoolData, Student, commit, event, feet, house::HouseLedger, lessons::Lessons};
use crate::{
    ServerPlayer,
    persist::Persisted,
    store::{
        Store,
        school::{ExamRow, SchoolOp},
    },
};

/// An exam request (the client's `SitExam`, or the console).
#[derive(Clone, Copy, Debug)]
pub struct ExamReq {
    /// Any time, anywhere (console).
    pub forced: bool,
    /// Skip the Knowledge requirement too (console `force`).
    pub ignore_kp: bool,
}

/// Can `st` sit their Year's exam now? `Ok((attempt, fee))`.
pub fn eligibility(st: &Student, unix: i64, ignore_kp: bool) -> Result<(u32, u32), String> {
    if st.graduated_at.is_some() || st.year > 7 {
        return Err("you have graduated".into());
    }
    if st.in_lesson.is_some() {
        return Err("you're in a lesson".into());
    }
    let year = st.year.max(1);
    let need = kp_required(year) as i64;
    if !ignore_kp {
        let (core, _) = canon_subjects(year);
        let short: Vec<&str> = core.iter().filter(|s| st.subjects.get(&(**s, year)).map_or(0, |r| r.kp) < need).map(|s| s.name()).collect();
        if short.len() > 2 {
            // rc132: all but two subjects must reach it, so name how many more (it said "8 subjects short" to a Year 1
            // who needs 6 of 8).
            // rc134: and which: any of the short ones (the run read "6 more ... (8 names)" as a miscount).
            let n = short.len() - 2;
            return Err(format!("{n} more subjects need {need} Knowledge (any {n} of {})", short.join(", ")));
        }
    }
    let prior: Vec<&ExamRow> = st.exams.iter().filter(|x| x.year == year).collect();
    if let Some(last) = prior.iter().filter(|x| !x.passed).max_by_key(|x| x.sat_at)
        && unix - last.sat_at < RETAKE_COOLDOWN_S.get()
    {
        let days = ((RETAKE_COOLDOWN_S.get() - (unix - last.sat_at)) as f32 / 86_400.0).ceil();
        return Err(format!("you can retake it in {days:.0} day(s)"));
    }
    let attempt = prior.len() as u32 + 1;
    Ok((attempt, if attempt > 1 { RETAKE_FEE_PER_YEAR.get() * year as u32 } else { 0 }))
}

/// The sync's exam line.
pub fn note(st: &Student, unix: i64) -> (bool, String) {
    match eligibility(st, unix, false) {
        Ok((attempt, fee)) => (
            true,
            format!(
                "Year {} {}: ready{} — Saturdays {}-{}, the Great Hall",
                st.year,
                exam_kind(st.year),
                if attempt > 1 { format!(" (retake {attempt}, {fee} g)") } else { String::new() },
                hhmm_label(EXAM_START.get()),
                hhmm_label(EXAM_ENROL_END.get())
            ),
        ),
        Err(why) if st.year <= 7 && st.graduated_at.is_none() => (false, format!("Year {} {}: {why}", st.year, exam_kind(st.year))),
        Err(why) => (false, why),
    }
}

/// `SitExam` / `/startexam`: window, place, eligibility and the fee; then the sitting.
pub fn requests(
    clock: Res<crate::clock::GameClock>,
    data: Res<SchoolData>,
    store: Option<Res<Store>>,
    mut queues: ResMut<ActionQueues>,
    mut lessons: ResMut<Lessons>,
    mut q: Query<(&PlayerName, &ServerPlayer, &mut Student, &avian3d::prelude::Position, Option<&mut crate::inventory::Inventory>, Option<&mut Persisted>)>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    for (e, req) in std::mem::take(&mut queues.exams) {
        let Ok((name, sp, mut st, pos, inv, persisted)) = q.get_mut(e) else { continue };
        if !st.loaded || st.exam_pending.is_some() {
            continue;
        }
        let unix = crate::store::now();
        let refuse = |links: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>, why: String| {
            info!("school: {} can't sit the exam: {why}", name.0);
            event(links, sp.link, SchoolEventKind::Info, format!("Can't sit the exam: {why}"), 0);
        };
        if !req.forced {
            let hhmm = clock.hhmm();
            if clock.day != EXAM_DAY || !(EXAM_START.get()..EXAM_ENROL_END.get()).contains(&hhmm) {
                refuse(&mut links, format!("exams are on Saturdays, {}-{} (it's {})", hhmm_label(EXAM_START.get()), hhmm_label(EXAM_ENROL_END.get()), clock.label()));
                continue;
            }
            if let Some(gh) = data.great_hall
                && !data.places[gh].contains(feet(pos), 2.0)
            {
                refuse(&mut links, "exams are sat in the Great Hall".into());
                continue;
            }
        }
        let (attempt, fee) = match eligibility(&st, unix, req.ignore_kp) {
            Ok(x) => x,
            Err(why) => {
                refuse(&mut links, why);
                continue;
            }
        };
        let mut inv_change = None;
        if fee > 0 {
            let Some(mut inv) = inv else {
                refuse(&mut links, "no purse to pay the retake fee from".into());
                continue;
            };
            if inv.money < fee {
                refuse(&mut links, format!("a retake costs {fee} galleons (you have {})", inv.money));
                continue;
            }
            if persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) {
                refuse(&mut links, "your purse is still loading".into());
                continue;
            }
            crate::economy::debit(&mut inv, fee, crate::economy::Reason::ExamFee);
            if let Some(mut p) = persisted {
                inv_change = crate::persist::take_inventory_change(&mut p, &inv, "exam_fee");
            }
        }
        let cid = st.ids.map_or(0, |i| i.1);
        if fee > 0 || inv_change.is_some() {
            commit(
                store.as_deref(),
                &st,
                inv_change,
                vec![SchoolOp::Ledger { track: "exam_fee".into(), delta: fee as i64, source_kind: "retake".into(), source_ref: format!("Y{} attempt {attempt}", st.year), idem: format!("examfee:{cid}:{}:{attempt}", st.year) }],
            );
        }
        info!("school: {} enrols for the Year {} {} (attempt {attempt}, fee {fee} g){}", name.0, st.year, exam_kind(st.year), if req.forced { " [console]" } else { "" });
        st.exam_pending = Some((attempt, fee));
        lessons.exam_requests.push(e);
    }
}

/// rc137: a sitting's pass rule and overall read only the Year's core subjects (`OPENHL_EXAM_CORE_PASS=0`: every
/// graded subject, electives too).
pub fn core_pass() -> bool {
    shared::social::env_on("OPENHL_EXAM_CORE_PASS")
}

/// What a sitting came to.
pub struct ExamOutcome {
    pub overall: f32,
    pub grade: String,
    pub house_points: i32,
    pub lines: Vec<String>,
    /// rc103: what the grades taught (`awards`; the result panel's "Learned").
    pub learned: Vec<String>,
}

/// Subjects graded at a Year's exam: the core plus electives with lessons that Year.
fn graded_subjects(st: &Student, year: u8) -> Vec<Subject> {
    let (core, electives) = canon_subjects(year);
    core.into_iter().chain(electives.into_iter().filter(|s| st.subjects.contains_key(&(*s, year)))).collect()
}

/// The Knowledge half of a subject grade (0-100): the Year's Knowledge against `T(Year)` (the
/// requirement itself is an E, a quarter over it an O), blended half and half with the lessons'
/// average when there were lessons (Knowledge from other sources — study notes, staff — has none).
pub fn knowledge_pct(r: super::SubjRec, year: u8) -> f32 {
    let toward = (r.kp.max(0) as f32 / kp_required(year) as f32 * 80.0).clamp(0.0, 100.0);
    if r.total > 0 { 0.5 * toward + 0.5 * (r.kp as f32 / r.total as f32).clamp(0.0, 100.0) } else { toward }
}

/// A finished sitting: grades, the record, promotion.
pub fn conclude(store: Option<&Store>, ledger: &mut HouseLedger, st: &mut Student, name: &str, written: f32, practicals: &[f32], unix: i64) -> ExamOutcome {
    let year = st.year.clamp(1, 7);
    let (attempt, fee) = st.exam_pending.take().unwrap_or((st.exams.iter().filter(|x| x.year == year).count() as u32 + 1, 0));
    let practical = if practicals.is_empty() { written } else { practicals.iter().sum::<f32>() / practicals.len() as f32 };
    let cid = st.ids.map_or(0, |i| i.1);
    let mut rows: Vec<(Subject, f32, String)> = vec![];
    for subj in graded_subjects(st, year) {
        let kp_avg = knowledge_pct(st.subjects.get(&(subj, year)).copied().unwrap_or_default(), year);
        let exam = if matches!(subj, Subject::Charms | Subject::Dada | Subject::Transfiguration) { 50.0 * written + 50.0 * practical } else { 100.0 * written };
        let pct = subject_pct(kp_avg, exam);
        rows.push((subj, pct, grade(pct).to_owned()));
    }
    // rc137: the pass rule and the overall read the core subjects (what `eligibility` asks for); an elective is graded
    // for the record but can't fail a sitting (Howin's and Onai's Year 3 assignments each need one elective lesson,
    // which made it a third subject below A at a 65 % paper). `OPENHL_EXAM_CORE_PASS=0`: every graded subject (rc136).
    let core = canon_subjects(year).0;
    let pcts: Vec<f32> = rows.iter().filter(|r| !core_pass() || core.contains(&r.0)).map(|r| r.1).collect();
    let passed = exam_passed(&pcts);
    let overall = if pcts.is_empty() { 0.0 } else { pcts.iter().sum::<f32>() / pcts.len() as f32 };
    let g = grade(overall).to_owned();
    let kind = exam_kind(year);
    let detail = serde_json::json!({
        "practicals": practicals,
        "subjects": rows.iter().map(|(s, p, g)| serde_json::json!({ "subject": s.key(), "pct": p, "grade": g })).collect::<Vec<_>>(),
    })
    .to_string();
    let mut ops = vec![SchoolOp::Exam { year, kind: kind.into(), attempt, written_score: written, practical_json: detail, grade: g.clone(), passed, fee }];
    for (subj, _, gr) in &rows {
        // rc103: the best grade counts (§2.3): a weaker retake keeps the record's grade.
        let kept = st.grades.get(&(*subj, year)).map_or(gr.as_str(), |old| super::awards::best(old, gr)).to_owned();
        if st.grades.get(&(*subj, year)) != Some(&kept) {
            ops.push(SchoolOp::Grade { subject: subj.key().into(), year, grade: kept.clone() });
        }
        st.grades.insert((*subj, year), kept);
    }
    // rc103: what the grades award (the N.E.W.T. Potions O: Felix Felicis), passed or not: the grade stands.
    let (award_ops, learned, award_lines) = super::awards::at_exam(st);
    ops.extend(award_ops);
    ops.push(SchoolOp::Ledger { track: "exam".into(), delta: passed as i64, source_kind: kind.into(), source_ref: format!("Y{year} attempt {attempt}: {g}"), idem: format!("exam:{cid}:{year}:{attempt}") });
    st.exams.push(ExamRow { year, kind: kind.into(), attempt, sat_at: unix, passed, grade: g.clone() });
    let summary = rows.iter().map(|(s, p, g)| format!("{} {g} ({p:.0} %)", s.name())).collect::<Vec<_>>().join(", ");
    let mut lines = vec![];
    let mut hp = 0;
    if passed {
        let bonus: i32 = rows.iter().map(|(_, _, g)| if g == "O" { HP_GRADE_O.get() } else if g == "E" { HP_GRADE_E.get() } else { 0 }).sum();
        hp = HP_PROMOTION.get() + bonus;
        ops.push(ledger.award(st, hp, &format!("Year {year} {kind} passed"), "exam", format!("exam_hp:{cid}:{year}")));
        let new = year + 1;
        st.year = new;
        ops.push(SchoolOp::Ledger { track: "year".into(), delta: 1, source_kind: "exam".into(), source_ref: format!("{year}->{new}"), idem: format!("year:{cid}:{new}") });
        lines.push(format!("Passed the Year {year} {kind}: {g} overall ({overall:.0} %) — {summary}"));
        if year == 7 {
            st.graduated_at = Some(unix);
            st.titles.push("Hogwarts Graduate".into());
            ops.push(SchoolOp::Graduated);
            ops.push(SchoolOp::Title { id: "Hogwarts Graduate".into() });
            lines.push("You have graduated from Hogwarts!".into());
        } else {
            lines.push(format!("You are now a Year {new} student: Combat Level cap {}", cl_cap(new)));
        }
        let before = st.cl;
        let (up, _) = super::xp::settle(st);
        if up > 0 {
            lines.push(format!("Banked combat XP: Combat Level {before} → {}", st.cl));
        }
        // rc137: the Year the weekday rule (`school.hogsmeade_weekday_years`) stops applying, not a fixed Year 3.
        if new == super::hogsmeade::HOGSMEADE_WEEKDAY_YEARS.get().saturating_add(1) {
            lines.push("Hogsmeade permission: any day, outside curfew".into());
        }
        ops.push(st.progress_op());
    } else {
        lines.push(format!(
            "Not passed: {g} overall ({overall:.0} %) — {summary}. You need A overall with at most two subjects below A; retake in 7 days for {} g",
            RETAKE_FEE_PER_YEAR.get() * year as u32
        ));
    }
    for l in &award_lines {
        info!("school: {name} — exam award: {l}");
    }
    lines.extend(award_lines);
    info!(
        "school: {name} — Year {year} {kind} attempt {attempt}: written {:.0} %, practicals {:.0} % → {} {g} ({overall:.0} %), {hp:+} house points; {summary}",
        written * 100.0,
        practical * 100.0,
        if passed { "PASSED" } else { "failed" }
    );
    st.dirty = true;
    commit(store, st, None, ops);
    ExamOutcome { overall, grade: g, house_points: hp, lines, learned }
}

/// A student who left a sitting: the attempt counts (a fail with no grades).
pub fn walked_out(store: Option<&Store>, st: &mut Student, unix: i64) {
    let year = st.year.clamp(1, 7);
    let (attempt, fee) = st.exam_pending.take().unwrap_or((st.exams.iter().filter(|x| x.year == year).count() as u32 + 1, 0));
    st.exams.push(ExamRow { year, kind: exam_kind(year).into(), attempt, sat_at: unix, passed: false, grade: "walked out".into() });
    commit(store, st, None, vec![SchoolOp::Exam { year, kind: exam_kind(year).into(), attempt, written_score: 0.0, practical_json: "{\"left\":true}".into(), grade: "T".into(), passed: false, fee }]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::appearance::House;

    #[test]
    fn knowledge_half() {
        use super::super::SubjRec;
        assert_eq!(knowledge_pct(SubjRec { kp: 400, full: 0, total: 0 }, 1), 80.0);
        assert_eq!(knowledge_pct(SubjRec { kp: 600, full: 0, total: 0 }, 1), 100.0);
        assert_eq!(knowledge_pct(SubjRec { kp: 480, full: 6, total: 6 }, 1), 88.0);
    }

    #[test]
    fn eligibility_and_promotion() {
        let mut st = Student::new(House::Ravenclaw, true, None);
        let now = 1_800_000_000;
        assert_eq!(eligibility(&st, now, false).unwrap_err(), "6 more subjects need 400 Knowledge (any 6 of Charms, Transfiguration, Potions, Defence (DADA), Herbology, History of Magic, Astronomy, Flying)");
        let (core, _) = canon_subjects(1);
        for s in &core {
            st.subjects.insert((*s, 1), super::super::SubjRec { kp: 480, full: 6, total: 6 });
        }
        assert_eq!(eligibility(&st, now, false), Ok((1, 0)));
        // The ready line names the whole enrolment window (rc76 widened it to 14:00; this line still said only 10:00).
        assert_eq!(note(&st, now), (true, format!("Year 1 {}: ready — Saturdays {}-{}, the Great Hall", exam_kind(1), hhmm_label(EXAM_START.get()), hhmm_label(EXAM_ENROL_END.get()))));
        assert_eq!((EXAM_START.default_value(), EXAM_ENROL_END.default_value()), (1000, 1400), "the guide says 10:00 to 14:00");
        let mut ledger = HouseLedger::default();
        st.exam_pending = Some((1, 0));
        let out = conclude(None, &mut ledger, &mut st, "t", 0.9, &[1.0, 0.8], now);
        assert!(st.exams.last().is_some_and(|x| x.passed), "80 KP/lesson + a good paper passes ({})", out.grade);
        assert_eq!(st.year, 2);
        assert!(st.grades.contains_key(&(Subject::Charms, 1)));
        // Year 2 with no Knowledge: refused; a failed sitting waits a week and then costs a fee.
        assert!(eligibility(&st, now, false).is_err());
        let out = conclude(None, &mut ledger, &mut st, "t", 0.0, &[0.0], now);
        assert!(!st.exams.last().is_some_and(|x| x.passed) && st.year == 2 && out.house_points == 0);
        assert!(eligibility(&st, now + 3600, true).unwrap_err().contains("retake"));
        assert_eq!(eligibility(&st, now + RETAKE_COOLDOWN_S.get() + 1, true), Ok((2, 500)));
    }

    /// rc137: a Year 3 who met the Knowledge in five core subjects, skipped two, and sat one Care of Magical Creatures
    /// lesson for Professor Howin's assignment: the elective is graded (P) but doesn't fail the sitting.
    #[test]
    fn an_assignment_elective_does_not_fail_the_exam() {
        let mut st = Student::new(House::Hufflepuff, true, None);
        st.year = 3;
        let now = 1_800_000_000;
        for s in [Subject::Charms, Subject::Transfiguration, Subject::Dada, Subject::Potions, Subject::Herbology] {
            st.subjects.insert((s, 3), super::super::SubjRec { kp: 600, full: 7, total: 7 });
        }
        st.subjects.insert((Subject::Beasts, 3), super::super::SubjRec { kp: 91, full: 1, total: 1 });
        assert_eq!(eligibility(&st, now, false), Ok((1, 0)), "two core subjects may be skipped; electives aren't asked for");
        let mut ledger = HouseLedger::default();
        let out = conclude(None, &mut ledger, &mut st, "t", 0.7, &[0.8], now);
        assert_eq!(st.grades.get(&(Subject::Beasts, 3)).map(String::as_str), Some("P"), "graded for the record");
        if core_pass() {
            assert!(st.exams.last().is_some_and(|x| x.passed) && st.year == 4, "{}", out.lines.join(" "));
        } else {
            assert!(!st.exams.last().is_some_and(|x| x.passed), "rc136: the elective is a third subject below A: {}", out.lines.join(" "));
        }
    }
}
