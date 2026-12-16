//! School life in the store (docs/design/progression.md §9.1; migration 3 in `sqlite.rs`):
//! Year / Combat Level, Knowledge per subject-year, learned spells, lesson sessions and
//! attendance, the progress ledger, the house points ledger (the Cup is a query over it), daily /
//! weekly counters (caps and ladders), the curfew discipline ledger, detentions, contraband,
//! permissions and titles.
//!
//! Everything a school event changes is written by ONE [`SqliteRepo::commit_school`]
//! transaction: the event's rows, its ledger rows (idempotency keys: a retried or duplicated
//! award is a no-op), and — for fines and confiscations — the inventory snapshot with its
//! `audit_log` rows (the M8 rule for anything that moves items or gold).

use super::db::{Db, DbExt, OptionalExtension};
use crate::params;

use super::{AuditEntry, InvSnapshot, sqlite::SqliteRepo};

/// One subject-year's knowledge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubjectRow {
    pub subject: String,
    pub year: u8,
    pub kp: i64,
    pub lessons_full: i64,
    pub lessons_total: i64,
    pub grade: Option<String>,
}

/// An unserved detention.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetentionRow {
    pub id: i64,
    pub discipline_id: i64,
    pub kind: String,
    pub assigned_at: i64,
    pub due_at: i64,
    pub refund_hp: i32,
}

/// Everything a joining character's school record holds ([`SqliteRepo::load_school`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchoolSave {
    /// The house chosen at character creation (`None`: never loaded before; the caller decides).
    pub house: Option<String>,
    pub year: u8,
    pub combat_level: u8,
    pub combat_xp: i64,
    pub subjects: Vec<SubjectRow>,
    /// (spell key, `learned` | `introduced`).
    pub spells: Vec<(String, String)>,
    pub day_lessons: u32,
    pub week_lessons: u32,
    pub week_catches: u32,
    pub week_curfew_lost: i32,
    pub week_hp_counted: i32,
    pub diligent_paid: bool,
    pub term_hp: i32,
    pub detentions: Vec<DetentionRow>,
    pub detentions_served: u32,
    /// Confiscated items waiting in the caretaker's office: (item, qty, discipline id).
    pub confiscated: Vec<(String, u32, i64)>,
    pub tomes_held: u32,
    pub tomes_read: u32,
    pub study_notes: Vec<String>,
    pub hogsmeade_suspended_until: i64,
    pub titles: Vec<String>,
    /// Combat XP earned over the Year's Combat Level cap, kept (up to one level) for promotion.
    pub banked_xp: i64,
    pub graduated_at: Option<i64>,
    pub exams: Vec<ExamRow>,
    /// PvP wins of this character's account in the last 24 h: (loser account, at).
    pub pvp_recent: Vec<(i64, i64)>,
    /// Rewarded PvP wins today (the daily soft cap).
    pub day_pvp_wins: u32,
    /// Attribute points spent (`shared::bloodline::Sheet::spent`), in `Attr` order.
    pub attrs: Vec<u8>,
}

/// One exam sitting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExamRow {
    pub year: u8,
    pub kind: String,
    pub attempt: u32,
    pub sat_at: i64,
    pub passed: bool,
    pub grade: String,
}

/// One change inside [`SqliteRepo::commit_school`]'s transaction.
#[derive(Clone, Debug, PartialEq)]
pub enum SchoolOp {
    /// Creates the progress row (house fixed at creation) if missing.
    Ensure { house: String },
    Progress { year: u8, combat_level: u8, combat_xp: i64, banked_xp: i64 },
    /// A subject-year's grade (exam time; O.W.L.s and N.E.W.T.s are permanent history).
    Grade { subject: String, year: u8, grade: String },
    Exam { year: u8, kind: String, attempt: u32, written_score: f32, practical_json: String, grade: String, passed: bool, fee: u32 },
    Graduated,
    /// A PvP win (written for the winner's character).
    Pvp { kind: String, winner_acct: i64, loser_acct: i64, loser_char: i64, duration_ms: i64, loser_damage: f32, loser_casts: u32, xp: i64, flags: String },
    Kp { subject: String, year: u8, kp: i64, full: bool },
    Spell { key: String, state: String, source: String },
    ForgetSpell { key: String },
    Session { id: String, subject: String, year: u8, section: u8, kind: String, game_day: i64, started_at: i64, ended_at: i64 },
    Attendance { session: String, joined_at: i64, on_time: bool, score_json: String, kp: i64 },
    /// The progress audit trail (`kp`, `spell`, `year`, `combat`, `title`...).
    Ledger { track: String, delta: i64, source_kind: String, source_ref: String, idem: String },
    /// A house points row. `counted` is the part within the weekly cap; the row is skipped when
    /// `idem` was already written, and so are the counters after it in the same commit when
    /// `skip_if_dup` is set on them.
    HousePoints { house: String, term: i64, week: i64, delta: i32, counted: i32, reason: String, reference: String, idem: String },
    /// `day` is a UTC day for daily keys, a week id for `w:` keys.
    Counter { day: i64, key: String, delta: i64 },
    /// A curfew catch; its id is returned (and used by a `Detention` later in the same commit).
    Discipline { week: i64, kind: String, by: String, location: String, ladder_step: u8, hp_delta: i32, fine: u32 },
    Detention { kind: String, due_at: i64, refund_hp: i32 },
    ServeDetention { id: i64 },
    /// Contraband (`held` → `confiscated` → `returned`), keyed by item and outing.
    Contraband { item: String, outing: String, qty: u32, state: String, discipline: Option<i64> },
    /// Every `confiscated` row of a catch back to `returned`.
    ReturnContraband { discipline: i64 },
    Permission { kind: String, suspended_until: i64 },
    Title { id: String },
    Tomes { held: u32, read: u32, notes: Vec<String> },
    // -- RC61 follow-ups (migration 19, `store::night`) --
    /// Units of `item` noted as the character's night goods (`kind` 'smuggled': bought from him).
    NightGoods { kind: String, item: String, qty: u32 },
    /// Forgets every night good of the character (a catch, home in the common room).
    ForgetNightGoods,
    /// Attribute points spent, in `shared::bloodline::Attr` order (migration 24).
    Attrs(Vec<u8>),
}

/// Migration 24 (docs/design/bloodlines.md): `character_progress.attrs`, the attribute points a character spent
/// ("3,0,1,..." in `shared::bloodline::Attr` order; NULL: none). The same DDL on both backends.
pub const MIGRATION_ATTRS: &str = "
    ALTER TABLE character_progress ADD COLUMN attrs TEXT;
";

/// House Cup rows of a term: (house, counted points, active members).
pub type HouseTotals = Vec<(String, i64, i64)>;

fn counter(c: &dyn Db, character: i64, day: i64, key: &str) -> anyhow::Result<i64> {
    Ok(c.query_row("SELECT value FROM daily_counters WHERE character_id = ?1 AND day = ?2 AND key = ?3", params![character, day, key], |r| r.get(0)).optional()?.unwrap_or(0))
}

impl SqliteRepo {
    pub(super) fn school_load(&mut self, character: i64, now: i64) -> anyhow::Result<SchoolSave> {
        let c = &self.db;
        let mut s = SchoolSave { year: 1, combat_level: 1, ..Default::default() };
        let row: Option<(String, i64, i64, i64, i64, i64, String, i64)> = c
            .query_row(
                "SELECT house, year, combat_level, combat_xp, tomes_held, tomes_read, study_notes, hogsmeade_suspended_until FROM character_progress WHERE character_id = ?1",
                [character],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
            .optional()?;
        if let Some((banked, grad)) = c
            .query_row("SELECT banked_xp, graduated_at FROM character_progress WHERE character_id = ?1", [character], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)))
            .optional()?
        {
            s.banked_xp = banked.max(0);
            s.graduated_at = grad;
        }
        if let Some(Some(text)) = c.query_row("SELECT attrs FROM character_progress WHERE character_id = ?1", [character], |r| r.get::<_, Option<String>>(0)).optional()? {
            s.attrs = text.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        }
        let mut st = c.prepare("SELECT year, kind, attempt, sat_at, passed, grade FROM exams WHERE character_id = ?1 ORDER BY sat_at")?;
        s.exams = st
            .query_map([character], |r| {
                Ok(ExamRow { year: r.get::<_, i64>(0)?.clamp(0, 9) as u8, kind: r.get(1)?, attempt: r.get::<_, i64>(2)?.max(0) as u32, sat_at: r.get(3)?, passed: r.get::<_, i64>(4)? != 0, grade: r.get(5)? })
            })?
            .collect::<Result<_, _>>()?;
        let acct: Option<i64> = c.query_row("SELECT account_id FROM characters WHERE id = ?1", [character], |r| r.get(0)).optional()?;
        if let Some(acct) = acct {
            let mut st = c.prepare("SELECT loser_acct, at FROM pvp_results WHERE winner_acct = ?1 AND at >= ?2 AND voided = 0 ORDER BY at")?;
            s.pvp_recent = st.query_map(params![acct, now - 86_400], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        }
        s.day_pvp_wins = counter(c, character, shared::school::utc_day(now), "pvp_wins")?.max(0) as u32;
        if let Some((house, year, cl, xp, held, read, notes, hs)) = row {
            s.house = Some(house);
            s.year = year.clamp(1, shared::school::MAX_YEAR as i64) as u8;
            s.combat_level = cl.clamp(1, shared::school::MAX_COMBAT_LEVEL as i64) as u8;
            s.combat_xp = xp.max(0);
            s.tomes_held = held.max(0) as u32;
            s.tomes_read = read.max(0) as u32;
            s.study_notes = serde_json::from_str(&notes).unwrap_or_default();
            s.hogsmeade_suspended_until = hs;
            // "Active this term" for the per-capita Cup.
            c.execute("UPDATE character_progress SET updated_at = ?2 WHERE character_id = ?1", params![character, now])?;
        }
        let mut st = c.prepare("SELECT subject, year, kp, lessons_full, lessons_total, grade FROM subject_progress WHERE character_id = ?1 ORDER BY year, subject")?;
        s.subjects = st
            .query_map([character], |r| {
                Ok(SubjectRow { subject: r.get(0)?, year: r.get::<_, i64>(1)?.clamp(0, 9) as u8, kp: r.get(2)?, lessons_full: r.get(3)?, lessons_total: r.get(4)?, grade: r.get(5)? })
            })?
            .collect::<Result<_, _>>()?;
        let mut st = c.prepare("SELECT spell, state FROM spell_knowledge WHERE character_id = ?1 ORDER BY learned_at, spell")?;
        s.spells = st.query_map([character], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        let (day, week, term) = (shared::school::utc_day(now), shared::school::utc_week(now), shared::school::term_of(now));
        s.day_lessons = counter(c, character, day, "lessons")?.max(0) as u32;
        s.week_lessons = counter(c, character, week, "w:lessons")?.max(0) as u32;
        s.week_catches = counter(c, character, week, "w:catches")?.max(0) as u32;
        s.week_curfew_lost = counter(c, character, week, "w:curfew_hp")? as i32;
        s.week_hp_counted = counter(c, character, week, "w:hp_counted")? as i32;
        s.diligent_paid = counter(c, character, week, "w:diligent")? > 0;
        s.term_hp = c.query_row("SELECT COALESCE(SUM(counted), 0) FROM house_points WHERE character_id = ?1 AND term = ?2", params![character, term], |r| r.get::<_, i64>(0))? as i32;
        let mut st = c.prepare("SELECT id, discipline_id, kind, assigned_at, due_at, refund_hp FROM detentions WHERE character_id = ?1 AND served_at IS NULL ORDER BY assigned_at")?;
        s.detentions = st
            .query_map([character], |r| Ok(DetentionRow { id: r.get(0)?, discipline_id: r.get(1)?, kind: r.get(2)?, assigned_at: r.get(3)?, due_at: r.get(4)?, refund_hp: r.get(5)? }))?
            .collect::<Result<_, _>>()?;
        s.detentions_served = c.query_row("SELECT COUNT(*) FROM detentions WHERE character_id = ?1 AND served_at IS NOT NULL", [character], |r| r.get::<_, i64>(0))? as u32;
        let mut st = c.prepare("SELECT item_id, qty, COALESCE(discipline_id, 0) FROM contraband WHERE character_id = ?1 AND state = 'confiscated'")?;
        s.confiscated = st.query_map([character], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u32, r.get(2)?)))?.collect::<Result<_, _>>()?;
        let mut st = c.prepare("SELECT achievement_id FROM achievements WHERE character_id = ?1 ORDER BY at")?;
        s.titles = st.query_map([character], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(s)
    }

    pub(super) fn school_commit(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, ops: &[SchoolOp], now: i64) -> anyhow::Result<Vec<i64>> {
        let tx = self.db.transaction()?;
        if let Some((inv, audit)) = inv {
            super::sqlite::write_inventory(&tx, account, character, inv, audit, now)?;
        }
        let mut ids = vec![];
        let mut last_discipline: Option<i64> = None;
        for op in ops {
            apply(&tx, character, op, now, &mut last_discipline, &mut ids)?;
        }
        tx.commit()?;
        Ok(ids)
    }

    pub(super) fn school_house_totals(&mut self, term: i64) -> anyhow::Result<HouseTotals> {
        let start = shared::school::term_end(term) - shared::school::TERM_S.get();
        let mut st = self.db.prepare(
            "SELECT p.house, COALESCE((SELECT SUM(h.counted) FROM house_points h WHERE h.term = ?1 AND h.house = p.house), 0), COUNT(*)
             FROM character_progress p WHERE p.updated_at >= ?2 GROUP BY p.house ORDER BY p.house",
        )?;
        let mut rows: HouseTotals = st.query_map(params![term, start], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        // Houses with points but nobody active this term still show (members 0 → per capita 0).
        let mut st = self.db.prepare("SELECT house, SUM(counted) FROM house_points WHERE term = ?1 GROUP BY house")?;
        for (h, p) in st.query_map([term], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?.collect::<Result<Vec<_>, _>>()? {
            if !rows.iter().any(|r| r.0 == h) {
                rows.push((h, p, 0));
            }
        }
        Ok(rows)
    }
}

fn apply(tx: &dyn Db, character: i64, op: &SchoolOp, now: i64, last_discipline: &mut Option<i64>, ids: &mut Vec<i64>) -> anyhow::Result<()> {
    match op {
        SchoolOp::Ensure { house } => {
            tx.execute("INSERT INTO character_progress (character_id, house, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![character, house, now])?;
        }
        SchoolOp::Progress { year, combat_level, combat_xp, banked_xp } => {
            tx.execute(
                "UPDATE character_progress SET year = ?2, combat_level = ?3, combat_xp = ?4, banked_xp = ?5, updated_at = ?6 WHERE character_id = ?1",
                params![character, *year as i64, *combat_level as i64, combat_xp, banked_xp, now],
            )?;
        }
        SchoolOp::Grade { subject, year, grade } => {
            tx.execute(
                "INSERT INTO subject_progress (character_id, subject, year, grade) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (character_id, subject, year) DO UPDATE SET grade = ?4",
                params![character, subject, *year as i64, grade],
            )?;
        }
        SchoolOp::Exam { year, kind, attempt, written_score, practical_json, grade, passed, fee } => {
            let new_id = tx.query_row(
                "INSERT INTO exams (character_id, year, kind, attempt, sat_at, written_score, practical_json, grade, passed, fee) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) RETURNING id",
                params![character, *year as i64, kind, *attempt as i64, now, *written_score as f64, practical_json, grade, *passed as i64, *fee as i64],
                |r| r.get::<_, i64>(0),
            )?;
            ids.push(new_id);
        }
        SchoolOp::Graduated => {
            tx.execute("UPDATE character_progress SET graduated_at = COALESCE(graduated_at, ?2) WHERE character_id = ?1", params![character, now])?;
        }
        SchoolOp::Pvp { kind, winner_acct, loser_acct, loser_char, duration_ms, loser_damage, loser_casts, xp, flags } => {
            let new_id = tx.query_row(
                "INSERT INTO pvp_results (kind, winner_acct, loser_acct, winner_char, loser_char, duration_ms, loser_damage, loser_casts, xp_awarded, flags, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) RETURNING id",
                params![kind, winner_acct, loser_acct, character, loser_char, duration_ms, *loser_damage as f64, *loser_casts as i64, xp, flags, now],
                |r| r.get::<_, i64>(0),
            )?;
            ids.push(new_id);
        }
        SchoolOp::Kp { subject, year, kp, full } => {
            tx.execute(
                "INSERT INTO subject_progress (character_id, subject, year, kp, lessons_full, lessons_total) VALUES (?1, ?2, ?3, ?4, ?5, 1)
                 ON CONFLICT (character_id, subject, year) DO UPDATE SET kp = subject_progress.kp + ?4, lessons_full = subject_progress.lessons_full + ?5, lessons_total = subject_progress.lessons_total + 1",
                params![character, subject, *year as i64, kp, *full as i64],
            )?;
        }
        SchoolOp::Spell { key, state, source } => {
            anyhow::ensure!(!shared::school::is_restricted(key), "{key} is restricted (never learnable)");
            // Learned never goes back to introduced.
            tx.execute(
                "INSERT INTO spell_knowledge (character_id, spell, state, learned_at, source) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (character_id, spell) DO UPDATE SET state = CASE WHEN spell_knowledge.state = 'learned' THEN 'learned' ELSE ?3 END,
                     learned_at = CASE WHEN spell_knowledge.state = 'learned' THEN spell_knowledge.learned_at ELSE ?4 END, source = CASE WHEN spell_knowledge.state = 'learned' THEN spell_knowledge.source ELSE ?5 END",
                params![character, key, state, now, source],
            )?;
        }
        SchoolOp::ForgetSpell { key } => {
            tx.execute("DELETE FROM spell_knowledge WHERE character_id = ?1 AND spell = ?2", params![character, key])?;
        }
        SchoolOp::Session { id, subject, year, section, kind, game_day, started_at, ended_at } => {
            tx.execute(
                "INSERT INTO lesson_sessions (session_id, subject, year, section, kind, game_day, started_at, ended_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (session_id) DO UPDATE SET ended_at = ?8",
                params![lesson_key(tx, id), subject, *year as i64, *section as i64, kind, game_day, started_at, ended_at],
            )?;
        }
        SchoolOp::Attendance { session, joined_at, on_time, score_json, kp } => {
            tx.execute(
                "INSERT INTO lesson_attendance (session_id, character_id, joined_at, on_time, score_json, kp_awarded) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (session_id, character_id) DO NOTHING",
                params![lesson_key(tx, session), character, joined_at, *on_time as i64, score_json, kp],
            )?;
        }
        SchoolOp::Ledger { track, delta, source_kind, source_ref, idem } => {
            tx.execute(
                "INSERT INTO progress_ledger (character_id, track, delta, source_kind, source_ref, idem_key, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT (idem_key) DO NOTHING",
                params![character, track, delta, source_kind, source_ref, idem, now],
            )?;
        }
        SchoolOp::HousePoints { house, term, week, delta, counted, reason, reference, idem } => {
            let n = tx.execute(
                "INSERT INTO house_points (house, character_id, term, week, delta, counted, reason, ref, idem_key, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (idem_key) DO NOTHING",
                params![house, character, term, week, delta, counted, reason, reference, idem, now],
            )?;
            if n == 1 && *counted != 0 {
                bump(tx, character, *week, "w:hp_counted", *counted as i64)?;
            }
        }
        SchoolOp::Counter { day, key, delta } => bump(tx, character, *day, key, *delta)?,
        SchoolOp::Discipline { week, kind, by, location, ladder_step, hp_delta, fine } => {
            let new_id = tx.query_row(
                "INSERT INTO discipline (character_id, at, week, kind, by_npc, location, ladder_step, hp_delta, fine) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING id",
                params![character, now, week, kind, by, location, *ladder_step as i64, hp_delta, *fine as i64],
                |r| r.get::<_, i64>(0),
            )?;
            let id = new_id;
            *last_discipline = Some(id);
            ids.push(id);
        }
        SchoolOp::Detention { kind, due_at, refund_hp } => {
            let d = last_discipline.ok_or_else(|| anyhow::anyhow!("detention without a discipline row"))?;
            let new_id = tx.query_row(
                "INSERT INTO detentions (character_id, discipline_id, kind, assigned_at, due_at, refund_hp) VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
                params![character, d, kind, now, due_at, refund_hp],
                |r| r.get::<_, i64>(0),
            )?;
            ids.push(new_id);
        }
        SchoolOp::ServeDetention { id } => {
            let n = tx.execute("UPDATE detentions SET served_at = ?3 WHERE id = ?1 AND character_id = ?2 AND served_at IS NULL", params![id, character, now])?;
            anyhow::ensure!(n == 1, "detention {id} is not open");
        }
        SchoolOp::Contraband { item, outing, qty, state, discipline } => {
            tx.execute(
                "INSERT INTO contraband (character_id, item_id, outing_id, qty, state, discipline_id, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (character_id, item_id, outing_id) DO UPDATE SET qty = ?4, state = ?5, discipline_id = COALESCE(?6, contraband.discipline_id), at = ?7",
                params![character, item, outing, *qty as i64, state, discipline.or(*last_discipline), now],
            )?;
        }
        SchoolOp::ReturnContraband { discipline } => {
            tx.execute("UPDATE contraband SET state = 'returned', at = ?3 WHERE character_id = ?1 AND discipline_id = ?2 AND state = 'confiscated'", params![character, discipline, now])?;
        }
        SchoolOp::Permission { kind, suspended_until } => {
            tx.execute(
                "INSERT INTO permissions (character_id, kind, granted_at, suspended_until) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (character_id, kind) DO UPDATE SET suspended_until = ?4",
                params![character, kind, now, suspended_until],
            )?;
            if kind == "hogsmeade" {
                tx.execute("UPDATE character_progress SET hogsmeade_suspended_until = ?2 WHERE character_id = ?1", params![character, suspended_until])?;
            }
        }
        SchoolOp::Title { id } => {
            tx.execute("INSERT INTO achievements (character_id, achievement_id, at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![character, id, now])?;
        }
        SchoolOp::Tomes { held, read, notes } => {
            tx.execute(
                "UPDATE character_progress SET tomes_held = ?2, tomes_read = ?3, study_notes = ?4, updated_at = ?5 WHERE character_id = ?1",
                params![character, *held as i64, *read as i64, serde_json::to_string(notes)?, now],
            )?;
        }
        SchoolOp::NightGoods { kind, item, qty } => super::night::note(tx, character, kind, item, *qty, now)?,
        SchoolOp::ForgetNightGoods => super::night::forget(tx, character)?,
        SchoolOp::Attrs(spent) => {
            let text = spent.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
            tx.execute("UPDATE character_progress SET attrs = ?2, updated_at = ?3 WHERE character_id = ?1", params![character, text, now])?;
        }
    }
    Ok(())
}

fn bump(tx: &dyn Db, character: i64, day: i64, key: &str, delta: i64) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO daily_counters (character_id, day, key, value) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (character_id, day, key) DO UPDATE SET value = daily_counters.value + ?4",
        params![character, day, key, delta],
    )?;
    Ok(())
}

/// Shared store phase 3: a lesson belongs to the realm (channel) that held it, so two realms' lessons that
/// start in the same second never share a row: `<realm>/<key>` on a shared store, the key alone otherwise.
fn lesson_key(tx: &dyn Db, key: &str) -> String {
    match tx.realm() {
        "" => key.to_owned(),
        realm => format!("{realm}/{key}"),
    }
}
