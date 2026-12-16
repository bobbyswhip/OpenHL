//! School life (docs/design/progression.md §1A, §2.2, §3, §4.2): the rule tables and wire types
//! both sides need. The server decides everything (`server::school`); the client only draws it
//! and sends intents ([`SchoolAction`]).
//!
//! - **Subjects and the timetable**: HL's own `<Subject>ClassYear<N>` `ActivityDefinition` rows
//!   (11 subjects, 8 classes per year, Mon-Fri 10:00-16:30). The server reads them from the
//!   player's game DB and sends each player their Year's slots ([`SchoolSync::timetable`]).
//! - **Curriculum**: which spells a subject-year teaches ([`CURRICULUM`], §3 of the design,
//!   following HL's `SpellKnowledge.CurriculumAssociation`). Spells are keyed by stable strings
//!   ([`spell_key`]) so utility spells, Protego and not-yet-castable ones share one table.
//! - **Restricted**: the three Unforgivable Curses are never taught, learnable or castable
//!   ([`RESTRICTED`], owner decision 2026-10-02 Q4). Nothing in the curriculum names them (test).
//! - **Tracks**: Year 1-7 and Combat Level 1-50, capped by Year ([`cl_cap`]).

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{appearance::House, combat::Spell};

/// Lesson practicals at real stations (Herbology built); no wire types.
pub mod practical;

// ---------------------------------------------------------------------------
// Subjects
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[repr(u8)]
pub enum Subject {
    Arithmancy = 1,
    Astronomy = 2,
    Beasts = 3,
    #[default]
    Charms = 4,
    Dada = 5,
    Divination = 6,
    Flying = 7,
    Herbology = 8,
    History = 9,
    Potions = 10,
    Transfiguration = 11,
}

impl Subject {
    pub const ALL: [Subject; 11] = [
        Subject::Arithmancy,
        Subject::Astronomy,
        Subject::Beasts,
        Subject::Charms,
        Subject::Dada,
        Subject::Divination,
        Subject::Flying,
        Subject::Herbology,
        Subject::History,
        Subject::Potions,
        Subject::Transfiguration,
    ];

    /// HL's activity prefix (`CharmsClassYear1`, `DADAClassYear2`, `HistoryClassYear3`) — also
    /// the stable key the store keeps.
    pub fn key(self) -> &'static str {
        match self {
            Subject::Arithmancy => "Arithmancy",
            Subject::Astronomy => "Astronomy",
            Subject::Beasts => "Beasts",
            Subject::Charms => "Charms",
            Subject::Dada => "DADA",
            Subject::Divination => "Divination",
            Subject::Flying => "Flying",
            Subject::Herbology => "Herbology",
            Subject::History => "History",
            Subject::Potions => "Potions",
            Subject::Transfiguration => "Transfiguration",
        }
    }

    /// Shown in the UI.
    pub fn name(self) -> &'static str {
        match self {
            Subject::Dada => "Defence (DADA)",
            Subject::History => "History of Magic",
            Subject::Beasts => "Care of Magical Creatures",
            s => s.key(),
        }
    }

    pub fn from_key(s: &str) -> Option<Subject> {
        Subject::ALL.into_iter().find(|x| x.key().eq_ignore_ascii_case(s) || x.name().eq_ignore_ascii_case(s))
    }

    /// `CharmsClassYear1` → (Charms, 1). HL's mission-only class rows (`M_ZZC_Class`) are not
    /// timetable classes and give `None`.
    pub fn from_activity(id: &str) -> Option<(Subject, u8)> {
        let (subj, year) = id.split_once("ClassYear")?;
        let year: u8 = year.parse().ok()?;
        ((1..=7).contains(&year)).then_some(())?;
        Some((Subject::from_key(subj)?, year))
    }
}

// ---------------------------------------------------------------------------
// Curriculum (design §3)
// ---------------------------------------------------------------------------

/// The Unforgivable Curses: never taught, never learnable (owner decision Q4). Since 2026-10-15
/// their gameplay exists (`Spell::Crucio` / `Imperio` / `AvadaKedavra`) but a player may cast them
/// only on a server that sets `combat.unforgivables_unlocked` (off by default and on this project's
/// servers); this list keeps admin tools, grants and the store refusing them by name.
pub const RESTRICTED: [&str; 3] = ["AvadaKedavra", "Crucio", "Imperio"];

/// `true` for an Unforgivable (any spelling: `Avada Kedavra`, `crucio`, `Cruciatus`...).
pub fn is_restricted(key: &str) -> bool {
    let k: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    ["avadakedavra", "crucio", "cruciatus", "imperio", "imperius", "killingcurse", "unforgivable"].iter().any(|r| k.contains(r))
}

/// Stable key of a combat spell (also the store's key).
pub fn spell_key(s: Spell) -> &'static str {
    match s {
        Spell::BasicCast => "BasicCast",
        Spell::Stupefy => "Stupefy",
        Spell::Expelliarmus => "Expelliarmus",
        Spell::Levioso => "Levioso",
        Spell::Accio => "Accio",
        Spell::Depulso => "Depulso",
        Spell::Incendio => "Incendio",
        Spell::Confringo => "Confringo",
        Spell::ArrestoMomentum => "ArrestoMomentum",
        Spell::Glacius => "Glacius",
        Spell::Descendo => "Descendo",
        Spell::Diffindo => "Diffindo",
        Spell::Bombarda => "Bombarda",
        Spell::Flipendo => "Flipendo",
        Spell::Petrificus => "Petrificus",
        Spell::Disillusionment => "Disillusionment",
        Spell::AncientFinisher => "AncientFinisher",
        // Combat feel: the throw unlocks with Ancient Magic (one Year 3 grant, progression.md §3).
        Spell::AncientThrow => "AncientFinisher",
        // Spell gameplay (2026-10-15): the curriculum's keys. HL's combat Transformation is
        // `TransformationOverland` (Year 5); Evanesco is HL's `Vanishment` (Year 2).
        Spell::Transformation => "OverlandTransformation",
        Spell::Lumos => "Lumos",
        Spell::Reparo => "Reparo",
        Spell::WingardiumLeviosa => "WingardiumLeviosa",
        Spell::Evanesco => "Vanishment",
        Spell::Conjuration => "Conjuration",
        // Restricted: never taught (`RESTRICTED`, `is_restricted`); castable only with the server's
        // `combat.unforgivables_unlocked` (shared::combat::player_castable).
        Spell::Crucio => "Crucio",
        Spell::Imperio => "Imperio",
        Spell::AvadaKedavra => "AvadaKedavra",
    }
}

pub const PROTEGO: &str = "Protego";
pub const LUMOS: &str = "Lumos";
/// rc162: a Lumos wand drill's two calls (`ActivityView::Drill::cue`): the client reads which one it is to name the key
/// and the bot to answer it (no wire field: the cue already says it).
pub const LUMOS_CUE: &str = "Lumos! Light your wand.";
pub const NOX_CUE: &str = "Nox! Put your wand light out.";
pub const REVELIO: &str = "Revelio";
pub const REPARO: &str = "Reparo";

/// Readable name of a spell key (`ArrestoMomentum` → `Arresto Momentum`, `Alohomora2` →
/// `Alohomora II`, `Recipe:Wiggenweld` → `Wiggenweld (recipe)`).
pub fn spell_label(key: &str) -> String {
    if let Some(r) = key.strip_prefix("Recipe:") {
        return format!("{r} (recipe)");
    }
    if let Some(s) = Spell::ALL.into_iter().find(|s| spell_key(*s) == key) {
        return s.name().to_owned();
    }
    match key {
        "WingardiumLeviosa" => "Wingardium Leviosa".into(),
        "Alohomora1" => "Alohomora I".into(),
        "Alohomora2" => "Alohomora II".into(),
        "Alohomora3" => "Alohomora III".into(),
        "OverlandTransformation" => "Overland Transformation".into(),
        k => k.to_owned(),
    }
}

/// What each subject-year teaches (spells, Transfiguration techniques, potion recipes). Subjects
/// and years with nothing to teach aren't listed. Never contains a [`RESTRICTED`] curse.
pub const CURRICULUM: &[(Subject, u8, &[&str])] = &[
    (Subject::Charms, 1, &["Lumos", "WingardiumLeviosa", "Reparo"]),
    (Subject::Dada, 1, &["Protego", "Stupefy", "Levioso"]),
    (Subject::Potions, 1, &["Recipe:Wiggenweld"]),
    (Subject::Charms, 2, &["Accio", "Incendio", "Disillusionment"]),
    (Subject::Dada, 2, &["Expelliarmus", "Flipendo"]),
    (Subject::Transfiguration, 2, &["Vanishment"]),
    (Subject::Charms, 3, &["Glacius", "Depulso", "Alohomora1", "Revelio"]),
    (Subject::Transfiguration, 3, &["Transformation"]),
    (Subject::Potions, 3, &["Recipe:Edurus", "Recipe:Maxima"]),
    (Subject::Dada, 4, &["Descendo", "Diffindo"]),
    (Subject::Transfiguration, 4, &["Conjuration"]),
    (Subject::Potions, 4, &["Recipe:Focus"]),
    (Subject::Dada, 5, &["Petrificus", "Bombarda"]),
    (Subject::Transfiguration, 5, &["OverlandTransformation"]),
    (Subject::Charms, 6, &["ArrestoMomentum", "Alohomora2"]),
    (Subject::Potions, 6, &["Recipe:Invisibility"]),
    (Subject::Charms, 7, &["Alohomora3"]),
    (Subject::Dada, 7, &["Confringo"]),
    (Subject::Potions, 7, &["Recipe:Thunderbrew"]),
];

/// Canon subject availability (`lore/hogwarts.md`, "Core subjects, Years 1-2" / "Elective
/// subjects from Year 3"): the same seven core subjects for everyone (plus flying lessons in Year
/// 1), electives only from Year 3. HL's own `ActivityDefinition` rows offer Arithmancy from Year 1
/// and drop core subjects in some years; the server keeps HL's slots, rooms and professors but
/// fills them with this (`server::school::data::canonize`). Muggle Studies and Ancient Runes have
/// no classroom in HL, so the electives are Arithmancy, Care of Magical Creatures and Divination.
pub const CORE_SUBJECTS: [Subject; 7] = [Subject::Charms, Subject::Transfiguration, Subject::Potions, Subject::Dada, Subject::Herbology, Subject::History, Subject::Astronomy];
pub const ELECTIVES: [Subject; 3] = [Subject::Arithmancy, Subject::Beasts, Subject::Divination];

/// (compulsory, electives) of a Year.
pub fn canon_subjects(year: u8) -> (Vec<Subject>, Vec<Subject>) {
    let mut core = CORE_SUBJECTS.to_vec();
    match year {
        1 => {
            core.push(Subject::Flying);
            (core, vec![])
        }
        2 => (core, vec![]),
        _ => (core, ELECTIVES.to_vec()),
    }
}

/// The keys `subject` teaches in `year` (empty if nothing).
pub fn teaches(subject: Subject, year: u8) -> &'static [&'static str] {
    CURRICULUM.iter().find(|(s, y, _)| *s == subject && *y == year).map_or(&[], |c| c.2)
}

/// Known without a lesson: Basic Cast. (The Ancient Magic finisher used to unlock at Year 3; it
/// is cut for release, owner 2026-10-06 — `combat::player_castable`.)
pub fn known_by_default(key: &str, _year: u8) -> bool {
    key == "BasicCast"
}

/// Alohomora tier a set of known keys gives (0 = none): HL's lock levels 1/2/3.
pub fn alohomora_level(knows: impl Fn(&str) -> bool) -> u8 {
    if knows("Alohomora3") {
        3
    } else if knows("Alohomora2") {
        2
    } else if knows("Alohomora1") {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Tracks and numbers
// ---------------------------------------------------------------------------

/// Year 1..=7; 8 = graduate.
pub const MAX_YEAR: u8 = 8;
pub const MAX_COMBAT_LEVEL: u8 = 50;

/// Combat Level cap for a Year (design §0: 8 + 6 × Year; Y1 14 … Y7 50, graduates 50).
pub fn cl_cap(year: u8) -> u8 {
    (8 + 6 * year.clamp(1, 7) as u16).min(MAX_COMBAT_LEVEL as u16) as u8
}

// ---------------------------------------------------------------------------
// Combat XP (design §2.1, §8.2)
// ---------------------------------------------------------------------------

/// XP from Combat Level `l` to `l + 1` (0 at the top): ours, `120·L + 2.4·L³` rounded to 10, or
/// HL's own curve while `school.xp_curve_hl` is on ([`xp_to_next_hl`]).
pub fn xp_to_next(l: u8) -> u32 {
    if l >= MAX_COMBAT_LEVEL {
        return 0;
    }
    if tuning::XP_CURVE_HL.get() {
        return xp_to_next_hl(l);
    }
    let l = l.max(1) as f32;
    ((120.0 * l + 2.4 * l * l * l) / 10.0).round() as u32 * 10
}

/// HL `ExperienceLevels.PointsForNextLevel` for levels 1..=39 (cache 20773316): the total XP at
/// which level `L + 1` is reached (level 40 is HL's cap, `99999999`).
pub const HL_EXPERIENCE_LEVELS: [u32; 39] = [
    500, 1030, 1595, 2195, 2835, 3515, 4240, 5015, 5840, 6715, 7650, 8650, 9700, 10825, 12025, 13300, 14660, 16110, 17650, 19290, 21035,
    22885, 24865, 26965, 29205, 31590, 34130, 36830, 39710, 42750, 46000, 49500, 53000, 56500, 60000, 63500, 67000, 70500, 74000,
];

/// HL's curve per level: the step between two `ExperienceLevels` totals (500, 530, 565 … 3500);
/// past HL's level 40 cap our levels 40-49 keep HL's last step (3500).
pub fn xp_to_next_hl(l: u8) -> u32 {
    if l >= MAX_COMBAT_LEVEL {
        return 0;
    }
    let i = (l.max(1) as usize - 1).min(HL_EXPERIENCE_LEVELS.len() - 1);
    HL_EXPERIENCE_LEVELS[i] - if i == 0 { 0 } else { HL_EXPERIENCE_LEVELS[i - 1] }
}

/// HL's kill weight for an enemy family (`Creature::kind`), from `ExperienceActions`
/// `Challenge_Progress_<X>Kill` normalised to the dark wizard's 20: goblins 10 → 0.5, spiders
/// 10 → 0.5, wolves / inferi 20 → 1, trolls / dugbogs 50 → 2.5 (the acromantula, a troll-class
/// body with no HL row, 2.5). Every other kind (dark wizards, graphorns, bosses) 1.
pub fn family_weight(kind: &str) -> f32 {
    match kind {
        k if k.starts_with("goblin") && k != "goblin_ranrok" => 0.5,
        "spider" | "spiderling" => 0.5,
        "troll" | "dugbog" | "acromantula" => 2.5,
        _ => 1.0,
    }
}

/// Kill XP scaling by (enemy level − your CL): ≥ +5 → 1.2 (cap); +1..+4 → 1.05..1.2; 0 → 1;
/// −1..−4 → 0.9..0.6; −5..−7 → 0.4..0.2; ≤ −8 ("grey") → 0.
pub fn diff_mult(enemy_level: i32, cl: i32) -> f32 {
    match enemy_level - cl {
        d if d >= 5 => 1.2,
        d if d >= 1 => 1.0 + 0.05 * d as f32,
        0 => 1.0,
        d if d >= -4 => 1.0 + 0.1 * d as f32,
        d if d >= -7 => 0.4 + 0.1 * (d + 5) as f32,
        _ => 0.0,
    }
}

/// Base kill XP: `10 × enemy level × rank` (normal 1, elite 3, named 10, dungeon boss 25, world
/// boss 40); scale it per player with [`diff_mult`] and [`group_share`].
pub fn kill_xp_base(enemy_level: u8, rank_mult: f32) -> f32 {
    10.0 * enemy_level as f32 * rank_mult
}

/// Each of `n` credited players' share of a kill's XP: the kill × (1 + 0.15 (n − 1)) split evenly,
/// for up to 5 (a group of 5 earns 1.6× in total, 0.32× each).
pub fn group_share(xp: f32, n: usize) -> f32 {
    let n = n.clamp(1, 5) as f32;
    xp * (1.0 + 0.15 * (n - 1.0)) / n
}

/// This module's tunables as `school.*` properties (docs/properties/school.md; docs/design/plugins.md §12).
pub mod tuning {
    crate::tunables! {
        prefix = "school";
        /// Kill XP is weighted by HL's per-family kill table (`ExperienceActions`
        /// `Challenge_Progress_*Kill`, normalised to the dark wizard: goblins and spiders 0.5, trolls,
        /// dugbogs and acromantulas 2.5; see `family_weight`) for rank-1 enemies. Off: every family
        /// pays the same (before 2026-10-30). `OPENHL_XP_HL_FAMILIES=0` turns it off at boot.
        #[prop()]
        pub static XP_HL_FAMILIES: bool = !std::env::var("OPENHL_XP_HL_FAMILIES").is_ok_and(|v| v.trim() == "0");
        /// Combat Levels follow HL's `ExperienceLevels` curve (500, 530, 565 … 3500 XP per level;
        /// HL's last step past its level 40) instead of ours (`120·L + 2.4·L³`). Off by default (the
        /// design's 50-level curve). `OPENHL_XP_CURVE_HL=1` turns it on at boot.
        #[prop(scope = Replicated)]
        pub static XP_CURVE_HL: bool = std::env::var("OPENHL_XP_CURVE_HL").is_ok_and(|v| v.trim() == "1");
        /// Combat XP for clearing a bandit camp (HL `Challenge_Progress_BanditCamps` 80), × the
        /// level difference and split like a kill among the players credited in the camp's fight.
        /// 0 = no bonus (before 2026-10-30; `OPENHL_XP_CAMP_CLEAR=0` at boot).
        #[prop(min = 0.0, max = 100000.0)]
        pub static XP_CAMP_CLEAR: f32 = if std::env::var("OPENHL_XP_CAMP_CLEAR").is_ok_and(|v| v.trim() == "0") { 0.0 } else { 80.0 };
        /// A credited contributor dealt at least this share of the enemy's max HP.
        #[prop(min = 0.0)]
        pub static CREDIT_SHARE: f32 = 0.10;
        /// Full PvP XP for the first this-many rewarded wins per real day, then [`PVP_AFTER_CAP`].
        #[prop(min = 0.0)]
        pub static PVP_DAILY_FULL: u32 = 20;
        /// PvP XP multiplier for rewarded wins past school.pvp_daily_full in a real day.
        #[prop(min = 0.0)]
        pub static PVP_AFTER_CAP: f32 = 0.25;
        /// Exams: enrolment opens at this game time (HHMM) on exam day (Saturday).
        #[prop(unit = "hhmm", min = 0.0)]
        pub static EXAM_START: u16 = 1000;
        /// Exams: enrolment closes at this game time (HHMM). rc76 (launch audit A6): 14:00, eight real minutes
        /// at the default clock (10:30 was one minute every 5.6 hours of real time).
        #[prop(unit = "hhmm", min = 0.0)]
        pub static EXAM_ENROL_END: u16 = 1400;
        /// A failed exam can be retaken after a week, for 250 g × Year.
        #[prop(unit = "s", min = 0.0)]
        pub static RETAKE_COOLDOWN_S: i64 = 7 * 86_400;
        /// Galleons per Year to retake a failed exam (a money sink).
        #[prop(min = 0.0)]
        pub static RETAKE_FEE_PER_YEAR: u32 = 250;
        /// House points at exam time: O +20, E +10; promotion +25.
        #[prop(min = 0.0)]
        pub static HP_GRADE_O: i32 = 20;
        /// House points for each E (Exceeds Expectations) grade at exam time.
        #[prop(min = 0.0)]
        pub static HP_GRADE_E: i32 = 10;
        /// House points for passing a Year (promotion).
        #[prop(min = 0.0)]
        pub static HP_PROMOTION: i32 = 25;
        /// Knowledge points of one lesson (design §2.2): attendance on time / in the grace window,
        /// activities, participation (the professor's in-lesson questions).
        #[prop(min = 0.0)]
        pub static KP_ATTEND_ON_TIME: f32 = 20.0;
        /// Knowledge for attending a lesson late (inside the grace window).
        #[prop(min = 0.0)]
        pub static KP_ATTEND_GRACE: f32 = 10.0;
        /// Knowledge from a lesson's scored activities, at full marks.
        #[prop(min = 0.0)]
        pub static KP_ACTIVITIES: f32 = 60.0;
        /// Knowledge from participation (the professor's in-lesson questions).
        #[prop(min = 0.0)]
        pub static KP_PARTICIPATION: f32 = 20.0;
        /// Study fatigue: lessons per real (UTC) day at full KP, then [`KP_FATIGUED`] up to the 10th.
        #[prop(min = 0.0)]
        pub static FULL_LESSONS_PER_DAY: u32 = 6;
        /// Lessons per real day after which no more Knowledge is earned (between full_lessons_per_day and this, kp_fatigued applies).
        #[prop(min = 0.0)]
        pub static FATIGUED_LESSONS_PER_DAY: u32 = 10;
        /// Knowledge multiplier for lessons past school.full_lessons_per_day in a real day.
        #[prop(min = 0.0)]
        pub static KP_FATIGUED: f32 = 0.25;
        /// Instanced catch-up lessons pay this share (owner decision Q2: "reduced reward").
        #[prop(min = 0.0)]
        pub static KP_CATCHUP: f32 = 0.5;
        /// A Restricted Section tome read in your common room: +15 KP on your next lesson of a subject.
        #[prop(min = 0.0)]
        pub static STUDY_NOTE_KP: f32 = 15.0;
        /// Most study notes (Knowledge boosts for the next lesson of a subject) a student can hold.
        #[prop(min = 0.0)]
        pub static MAX_STUDY_NOTES: usize = 3;
        /// A spell is learned when the lesson's activities score at least this (else "introduced").
        #[prop(min = 0.0)]
        pub static LEARN_THRESHOLD: f32 = 0.5;
        /// Seats per lesson section; more students open another section.
        #[prop(min = 0.0)]
        pub static SECTION_SEATS: usize = 24;
        /// House points for a diligent week (school.diligent_lessons lessons attended).
        #[prop(min = 0.0)]
        pub static HP_DILIGENT: i32 = 25;
        /// Lessons attended in a real week that count as diligent.
        #[prop(min = 0.0)]
        pub static DILIGENT_LESSONS: u32 = 8;
        /// Points per player per real week that count toward the Cup.
        #[prop(min = 0.0)]
        pub static HP_WEEK_CAP: i32 = 300;
        /// Most house points one student can lose to curfew catches in a real week.
        #[prop(min = 0.0)]
        pub static CURFEW_HP_WEEK_CAP: i32 = 60;
        /// A detention must be served within this (real seconds); unserved it blocks Hogsmeade.
        #[prop(unit = "s", min = 0.0)]
        pub static DETENTION_DUE_S: i64 = 2 * 86_400;
        /// Real seconds in a Cup term (design §4.2: 4 real weeks).
        #[prop(unit = "s", min = 0.0)]
        pub static TERM_S: i64 = 28 * 86_400;
        /// Every this many detentions served: the "Regular in Moon's Office" title.
        #[prop(min = 0.0)]
        pub static DETENTIONS_PER_TITLE: u32 = 5;
        /// Real seconds a lesson session lasts (design: 10 real minutes). --lesson-secs sets it.
        #[prop(unit = "s", min = 30.0, max = 3600.0)]
        pub static LESSON_SECS: f32 = 600.0;
        /// Real seconds to polish the Trophy Room in detention. --detention-secs sets it.
        #[prop(unit = "s", min = 20.0, max = 3600.0)]
        pub static DETENTION_SECS: f32 = 300.0;
        /// Night curfew starts at this game time (HHMM), castle and grounds only. --curfew sets it
        /// (and school.curfew_end).
        #[prop(unit = "hhmm", min = 0.0)]
        pub static CURFEW_START: u16 = 2230;
        /// Night curfew ends at this game time (HHMM).
        #[prop(unit = "hhmm", min = 0.0)]
        pub static CURFEW_END: u16 = 600;
        /// House points for a lesson section's 1st, 2nd and 3rd place (design §4.2). A shorter
        /// list awards nothing past its end.
        #[prop()]
        pub static HP_TOP3: Vec<f32> = vec![10.0, 6.0, 3.0];
        /// Curfew catches (design §1A.3): house points lost by weekly catch number (1st, 2nd, 3rd,
        /// 4th and later). Catches past the list's end use its last entry.
        #[prop()]
        pub static CURFEW_HP: Vec<f32> = vec![5.0, 10.0, 15.0, 20.0];
        /// Curfew catches: the fine in Galleons per Year of the student, by weekly catch number
        /// (the same steps as school.curfew_hp).
        #[prop()]
        pub static CURFEW_FINE_PER_YEAR: Vec<f32> = vec![0.0, 5.0, 10.0, 15.0];
        /// Curfew catches: the most one catch fines, in Galleons, at any Year (0: no cap). The per-Year
        /// fine made a Year 7 night out cost 105 g, so late night foragers earned less than new ones.
        #[prop(unit = "g", min = 0.0)]
        pub static CURFEW_FINE_MAX: u32 = 30;
    }
}

/// Entry `i` of a list property as a whole number (past the end: the last entry when `clamp`,
/// else 0; an empty list: 0).
fn list_at(v: &[f32], i: usize, clamp: bool) -> f32 {
    match v.get(i) {
        Some(x) => *x,
        None if clamp => v.last().copied().unwrap_or(0.0),
        None => 0.0,
    }
}

/// House points for lesson placing `rank` (0 = first), from school.hp_top3.
pub fn hp_top3(rank: usize) -> i32 {
    list_at(&HP_TOP3.get(), rank, false).round() as i32
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// Health at a Combat Level (design §8.2: 100 → 159 over CL 1..50).
pub fn health_for(cl: u8) -> f32 {
    100.0 + (1.2 * (cl.max(1) as f32 - 1.0)).round()
}

/// PvP XP: `40 × opponent CL × diff × repeat` (design §2.1).
pub fn pvp_xp(opp_cl: u8, my_cl: u8, prior_wins_vs_same: u32) -> f32 {
    40.0 * opp_cl as f32 * pvp_diff_mult(opp_cl as i32, my_cl as i32) * pvp_repeat_mult(prior_wins_vs_same)
}

/// Opponent ≥ 5 CL above 1.3; equal 1.0; 5 below 0.5; ≥ 10 below 0 (linear between).
pub fn pvp_diff_mult(opp: i32, me: i32) -> f32 {
    match opp - me {
        d if d >= 5 => 1.3,
        d if d >= 0 => 1.0 + 0.06 * d as f32,
        d if d > -10 => (1.0 + 0.1 * d as f32).max(0.0),
        _ => 0.0,
    }
}

/// The same opponent (by account pair) within a rolling 24 h: 1st win 1.0, 2nd 0.5, 3rd 0.25, 4th+ 0.
pub fn pvp_repeat_mult(prior: u32) -> f32 {
    [1.0, 0.5, 0.25, 0.0][prior.min(3) as usize]
}


/// Minimum engagement for any PvP XP: the loser dealt ≥ 15 % of the winner's max HP, or the fight
/// lasted ≥ 20 s with ≥ 3 casts by the loser (no AFK feeding).
pub fn pvp_engaged(loser_damage: f32, winner_max_hp: f32, duration_s: f32, loser_casts: u32) -> bool {
    loser_damage >= 0.15 * winner_max_hp || (duration_s >= 20.0 && loser_casts >= 3)
}

// ---------------------------------------------------------------------------
// Exams and promotion (design §2.3, §8.1)
// ---------------------------------------------------------------------------

/// `T(N)`: Knowledge needed per subject to sit Year N's exam.
pub fn kp_required(year: u8) -> u32 {
    [400, 500, 600, 700, 800, 900, 1000][year.clamp(1, 7) as usize - 1]
}

/// Year 5 is the O.W.L. year, Year 7 the N.E.W.T. (graduation).
pub fn exam_kind(year: u8) -> &'static str {
    match year {
        5 => "O.W.L.",
        7 => "N.E.W.T.",
        _ => "end-of-year exam",
    }
}

/// Exams: Saturdays, the Great Hall, enrolment `school.exam_start`-`school.exam_enrol_end` game time (10:00-14:00).
pub const EXAM_DAY: u8 = 6;

/// A subject's grade percentage: 60 % the lessons' Knowledge average, 40 % the exam.
pub fn subject_pct(kp_avg_pct: f32, exam_pct: f32) -> f32 {
    0.6 * kp_avg_pct + 0.4 * exam_pct
}

/// Passed: overall ≥ "A" (60 %) and no more than 2 subjects below "A".
pub fn exam_passed(subject_pcts: &[f32]) -> bool {
    if subject_pcts.is_empty() {
        return false;
    }
    let overall = subject_pcts.iter().sum::<f32>() / subject_pcts.len() as f32;
    overall >= 60.0 && subject_pcts.iter().filter(|p| **p < 60.0).count() <= 2
}


/// Grade letter for a percentage (design §2.3).
pub fn grade(pct: f32) -> &'static str {
    match pct {
        p if p >= 90.0 => "O",
        p if p >= 75.0 => "E",
        p if p >= 60.0 => "A",
        p if p >= 45.0 => "P",
        p if p >= 30.0 => "D",
        _ => "T",
    }
}

/// What a weekly catch costs (design §1A.3): (house points, detention, confiscation,
/// Hogsmeade suspension, fine in galleons).
pub fn ladder(catch_no: u32, year: u8) -> (i32, bool, bool, bool, u32) {
    let i = catch_no.clamp(1, 4) as usize - 1;
    let hp = list_at(&CURFEW_HP.get(), i, true).round().max(0.0) as i32;
    let fine = list_at(&CURFEW_FINE_PER_YEAR.get(), i, true).round().max(0.0) as u32;
    let fine = fine * year.clamp(1, 7) as u32;
    let max = CURFEW_FINE_MAX.get();
    (hp, i >= 1, i >= 2, i >= 3, if max > 0 { fine.min(max) } else { fine })
}

/// Real-time calendar (UTC; caps and ladders reset by real week, the Cup runs by real term).
pub fn utc_day(unix: i64) -> i64 {
    unix.div_euclid(86_400)
}
/// Weeks start on Monday (1970-01-01 was a Thursday: +3 days).
pub fn utc_week(unix: i64) -> i64 {
    (unix + 3 * 86_400).div_euclid(7 * 86_400)
}
pub fn term_of(unix: i64) -> i64 {
    (unix + 3 * 86_400).div_euclid(TERM_S.get())
}
pub fn term_end(term: i64) -> i64 {
    (term + 1) * TERM_S.get() - 3 * 86_400
}
pub fn week_end(week: i64) -> i64 {
    (week + 1) * 7 * 86_400 - 3 * 86_400
}

// ---------------------------------------------------------------------------
// The school day (design §1A.1; game time HHMM)
// ---------------------------------------------------------------------------

pub const LIGHTS_OUT: u16 = 2200;
pub const LIGHTS_OUT_2: u16 = 2220;

/// `now` within [start, end) (HHMM), wrapping midnight.
pub fn in_window(start: u16, end: u16, now: u16) -> bool {
    if start <= end { start <= now && now < end } else { now >= start || now < end }
}

/// HHMM → minutes after midnight.
pub fn hhmm_min(h: u16) -> u32 {
    (h / 100) as u32 * 60 + (h % 100) as u32
}

/// `10:00` from 1000.
pub fn hhmm_label(h: u16) -> String {
    format!("{:02}:{:02}", h / 100, h % 100)
}

/// What part of the day it is (shown on the HUD; one shared clock for everyone).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Period {
    Breakfast,
    Class,
    Free,
    Dinner,
    Clubs,
    Evening,
    LightsOut,
    Curfew,
    Weekend,
}

impl Period {
    pub fn at(weekday: u8, hhmm: u16, curfew: (u16, u16), in_class: bool) -> Period {
        if in_window(curfew.0, curfew.1, hhmm) {
            return Period::Curfew;
        }
        if in_window(LIGHTS_OUT, curfew.0, hhmm) {
            return Period::LightsOut;
        }
        let weekend = weekday == 0 || weekday == 6;
        match hhmm {
            720..=954 => Period::Breakfast,
            1000..=1659 if weekend => Period::Weekend,
            1000..=1659 if in_class => Period::Class,
            1000..=1659 => Period::Free,
            1700..=1859 => Period::Dinner,
            1900..=1959 => Period::Clubs,
            2000..=2159 => Period::Evening,
            _ if weekend => Period::Weekend,
            _ => Period::Free,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Period::Breakfast => "Breakfast in the Great Hall",
            Period::Class => "Classes",
            Period::Free => "Free period",
            Period::Dinner => "Dinner in the Great Hall",
            Period::Clubs => "Clubs",
            Period::Evening => "Evening: common rooms open",
            Period::LightsOut => "Lights out: return to your common room",
            Period::Curfew => "Curfew",
            Period::Weekend => "Weekend: no classes",
        }
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// One class of a Year's timetable (HL's `ActivityDefinition` row).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ClassSlot {
    pub subject: Subject,
    pub year: u8,
    /// HHMM.
    pub start: u16,
    pub end: u16,
    /// Bit 0 = Sunday .. bit 6 = Saturday.
    pub days: u8,
    /// HL location id (`HOG_Class_Charms`) and a readable name.
    pub location: String,
    pub room: String,
    /// The professor who teaches it (HL's character name), if HL has one.
    pub professor: String,
    /// What this subject-year teaches ([`teaches`]).
    pub teaches: Vec<String>,
    /// An elective (Year 3+; concurrent with the other electives: you choose one).
    pub elective: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SubjectStanding {
    pub subject: Subject,
    pub year: u8,
    pub kp: u32,
    pub lessons: u32,
    pub grade: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DetentionInfo {
    pub id: i64,
    pub kind: String,
    /// Real seconds until it is overdue (negative: overdue).
    pub due_in_s: i64,
    /// Being served now: polished / needed.
    pub serving: bool,
    pub done: u8,
    pub needed: u8,
    pub secs_left: f32,
}

/// Server → owner (on join, on request and on every change): this character's school record.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SchoolSync {
    pub house: House,
    pub year: u8,
    pub combat_level: u8,
    pub cl_cap: u8,
    pub combat_xp: u32,
    /// This Year's classes (HL's timetable).
    pub timetable: Vec<ClassSlot>,
    pub subjects: Vec<SubjectStanding>,
    /// Learned spell keys (+ the defaults), and "introduced" ones (seen, not yet learned).
    pub spells: Vec<String>,
    pub introduced: Vec<String>,
    /// Spell gating applies to this player (`--progression off`, or an exempt dev bot: false).
    pub gated: bool,
    pub house_points_week: i32,
    pub house_points_term: i32,
    pub lessons_today: u32,
    pub lessons_week: u32,
    pub catches_week: u32,
    pub detention: Option<DetentionInfo>,
    /// `allowed`, `weekends only`, `suspended`, `detention pending`.
    pub hogsmeade: String,
    pub tomes_held: u32,
    pub tomes_read: u32,
    pub study_notes: Vec<Subject>,
    pub titles: Vec<String>,
    /// Curfew hours (HHMM) on this server.
    pub curfew: (u16, u16),
    /// Combat XP into the current level and what the next level takes; XP banked over the cap.
    pub xp_next: u32,
    pub banked_xp: u32,
    /// The exam: can I sit it, and if not, why ("1 subject short of 400 Knowledge"...).
    pub exam_ready: bool,
    pub exam_note: String,
    pub graduated: bool,
    /// Hogsmeade permission right now (weekday, curfew, suspension).
    pub hogsmeade_now: bool,
    /// Family and attribute points (`crate::bloodline`), and the points still to spend.
    pub sheet: crate::bloodline::Sheet,
    pub points_free: u8,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchoolEventKind {
    /// A class bell (warning or start).
    Bell,
    /// Meals, lights out, curfew.
    Announcement,
    Lesson,
    HousePoints,
    Curfew,
    Caught,
    Escaped,
    Detention,
    Learned,
    Info,
    /// Combat XP and Combat Level.
    Combat,
    /// Exams and promotion.
    Exam,
}

/// Server → client: something to announce (HL's notification strip).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SchoolEvent {
    pub kind: SchoolEventKind,
    pub text: String,
    /// House points this event moved for the player's house (0: none).
    pub house_delta: i32,
}

/// What the current lesson activity asks for.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub enum ActivityView {
    #[default]
    None,
    /// The professor's introduction.
    Intro { line: String },
    /// Wand drill: cast `spell` (a key: a combat spell at the lit target, `Lumos`/`Nox` toggled,
    /// `Protego` raised) inside the round.
    Drill { spell: String, cue: String, round: u8, rounds: u8, hits: u8 },
    /// Multiple choice (keys 1-4). `participation`: any answer scores (Divination readings).
    Quiz { question: String, options: Vec<String>, q: u8, qs: u8, answered: Option<u8>, participation: bool },
    /// Potion practical: the recipe card and the cauldron's timing. `actions` are the four
    /// choices (keys 1-4); the step `next` is due when `ready_in` reaches 0 and stays good for
    /// `window` seconds.
    Potion { potion: String, steps: Vec<String>, actions: Vec<String>, next: u8, ready_in: f32, window: f32, quality: f32 },
    /// A practical not built yet (Beasts, Flying, Astronomy, Transfiguration objects): named here,
    /// scored as attendance only. A built practical sends one of its step lines here
    /// ([`practical::Practical::parse`]).
    Stub { name: String },
}

/// End of a lesson, for the owner.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct LessonResult {
    pub kp: u32,
    pub score: f32,
    pub learned: Vec<String>,
    pub introduced: Vec<String>,
    pub rank: u8,
    pub house_points: i32,
    pub grade: String,
}

/// Server → each participant (on change and every second): their lesson.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct LessonState {
    pub session: u32,
    pub subject: Subject,
    pub year: u8,
    pub section: u8,
    pub catchup: bool,
    pub professor: String,
    pub room: String,
    /// 0-based activity index; `activities` in total.
    pub phase: u8,
    pub activities: u8,
    pub activity: ActivityView,
    /// Seconds left in this activity / the whole lesson.
    pub secs_left: f32,
    pub lesson_left: f32,
    /// Running score of the activities so far (0..1) and the participation (0..1).
    pub score: f32,
    pub participation: f32,
    pub on_time: bool,
    pub students: u8,
    /// Set once, when the lesson is over for this player.
    pub result: Option<LessonResult>,
}

/// A wand-drill target (replicated to everyone in the room): lit = the one to hit now.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LessonTarget {
    pub session: u32,
    pub index: u8,
    pub pos: Vec3,
    pub lit: bool,
    pub spell: String,
}

/// A trophy to polish in detention (replicated to the one serving it).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DetentionSpot {
    pub detention: i64,
    pub index: u8,
    pub pos: Vec3,
    pub done: bool,
}

/// Client → server: what the player does (the server checks everything).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum SchoolAction {
    /// Send me my [`SchoolSync`] / standings again.
    Sync,
    /// Answer the current quiz question (0-based).
    Answer { session: u32, choice: u8 },
    /// A potion practical action (0-based index into `actions`).
    Brew { session: u32, action: u8 },
    /// Start an instanced catch-up lesson of `subject` (my Year's) right here.
    StartCatchup { subject: Subject },
    /// Leave the lesson (forfeits it).
    LeaveLesson,
    /// Start serving my detention (in the Trophy Room).
    StartDetention,
    /// Polish the trophy at this spot (in reach).
    Polish { index: u8 },
    /// Take a tome in the Restricted Section (curfew only; contraband).
    TakeTome,
    /// Read a held tome (in your common room): a study note.
    ReadTome,
    /// Sit this week's exam (Saturday 10:00, the Great Hall).
    SitExam,
    /// Put one attribute point into this field (`crate::bloodline`).
    SpendPoint(crate::bloodline::Attr),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HouseRow {
    pub house: House,
    /// Points that count toward the Cup this term (per-player weekly cap applied).
    pub points: i32,
    pub members: u32,
    /// points / members × 100 (design §4.2: per capita).
    pub per_capita: f32,
}

/// Server → everyone (on join and when it changes): the House Cup.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct HouseStandings {
    pub term: i64,
    pub term_ends_unix: i64,
    pub rows: Vec<HouseRow>,
    pub leader: Option<House>,
    pub last_winner: Option<House>,
}

/// Server → owner (5 Hz while it changes): curfew danger.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct CurfewStatus {
    pub curfew: bool,
    pub out_of_bounds: bool,
    pub area: String,
    /// Highest suspicion of any watcher (0-100) and who.
    pub suspicion: f32,
    pub watcher: String,
    pub watcher_pos: Vec3,
    /// 0 unseen, 1 suspicious ("Who's there?"), 2 investigating, 3 catching (3 s channel).
    pub stage: u8,
    pub catch_progress: f32,
    pub sneaking: bool,
    pub disillusioned: bool,
    pub lumos: bool,
    /// Infirmary pass seconds left (KO respawn during curfew).
    pub pass_s: f32,
}

/// Registers this module's messages and components (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut App) {
    use lightyear::prelude::*;
    app.register_message::<SchoolSync>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<SchoolEvent>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<LessonState>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<HouseStandings>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<CurfewStatus>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<SchoolAction>().add_direction(NetworkDirection::ClientToServer);
    app.component::<LessonTarget>().replicate();
    app.component::<DetentionSpot>().replicate();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activities_parse() {
        assert_eq!(Subject::from_activity("CharmsClassYear1"), Some((Subject::Charms, 1)));
        assert_eq!(Subject::from_activity("DADAClassYear7"), Some((Subject::Dada, 7)));
        assert_eq!(Subject::from_activity("HistoryClassYear3"), Some((Subject::History, 3)));
        assert_eq!(Subject::from_activity("M_ZZC_Class"), None);
        assert_eq!(Subject::from_activity("CharmsClassYear9"), None);
    }

    #[test]
    fn unforgivables_never_taught() {
        for (s, y, keys) in CURRICULUM {
            for k in *keys {
                assert!(!is_restricted(k), "{s:?} Y{y} teaches restricted {k}");
            }
        }
        // Spell gameplay: the Unforgivables are `Spell`s now (gameplay implemented, locked by the
        // server's `combat.unforgivables_unlocked`); their keys stay restricted (never taught or stored).
        for s in Spell::ALL {
            assert_eq!(is_restricted(spell_key(s)), s.unforgivable(), "{s:?}");
        }
        for r in RESTRICTED {
            assert!(is_restricted(r));
        }
        assert!(is_restricted("Avada Kedavra") && is_restricted("crucio") && is_restricted("Imperius"));
    }

    /// HL's `ExperienceLevels` steps and family kill weights (`ExperienceActions`).
    #[test]
    fn hl_curve_rows_and_family_weights() {
        assert_eq!((xp_to_next_hl(1), xp_to_next_hl(2), xp_to_next_hl(3)), (500, 530, 565));
        assert_eq!(xp_to_next_hl(39), 3500);
        assert_eq!(xp_to_next_hl(45), 3500, "past HL's cap: its last step");
        assert_eq!(xp_to_next_hl(MAX_COMBAT_LEVEL), 0);
        assert_eq!((1..40).map(xp_to_next_hl).sum::<u32>(), 74_000, "HL's total to level 40");
        assert_eq!(family_weight("darkwizard"), 1.0);
        assert_eq!((family_weight("goblin_melee"), family_weight("spider"), family_weight("wolf")), (0.5, 0.5, 1.0));
        assert_eq!((family_weight("troll"), family_weight("dugbog"), family_weight("inferi")), (2.5, 2.5, 1.0));
        assert_eq!(family_weight("goblin_ranrok"), 1.0, "bosses keep their rank");
    }

    #[test]
    fn combat_numbers() {
        assert_eq!(xp_to_next(1), 120);
        assert_eq!(xp_to_next(10), 3600);
        assert_eq!(xp_to_next(14), 8270);
        assert_eq!(xp_to_next(50), 0);
        assert_eq!(diff_mult(10, 10), 1.0);
        assert_eq!(diff_mult(20, 10), 1.2);
        assert!((diff_mult(8, 10) - 0.8).abs() < 1e-6);
        assert!((diff_mult(4, 10) - 0.3).abs() < 1e-6);
        assert_eq!(diff_mult(2, 10), 0.0);
        assert!((group_share(100.0, 5) - 32.0).abs() < 1e-4);
        assert_eq!(group_share(100.0, 1), 100.0);
        assert_eq!(health_for(1), 100.0);
        assert_eq!(health_for(50), 159.0);
        assert_eq!(pvp_repeat_mult(0), 1.0);
        assert_eq!(pvp_repeat_mult(7), 0.0);
        assert_eq!(pvp_diff_mult(10, 20), 0.0);
        assert!((pvp_diff_mult(15, 20) - 0.5).abs() < 1e-6);
        assert!(pvp_engaged(20.0, 100.0, 5.0, 0) && !pvp_engaged(5.0, 100.0, 10.0, 5) && pvp_engaged(0.0, 100.0, 25.0, 3));
        assert_eq!(pvp_xp(10, 10, 0), 400.0);
    }

    #[test]
    fn exam_rules() {
        assert_eq!(kp_required(1), 400);
        assert_eq!(exam_kind(5), "O.W.L.");
        assert!(exam_passed(&[70.0, 65.0, 50.0, 55.0, 80.0]));
        assert!(!exam_passed(&[70.0, 50.0, 50.0, 50.0, 90.0]));
        assert!(!exam_passed(&[59.0, 59.0]));
        assert_eq!(subject_pct(100.0, 50.0), 80.0);
    }

    #[test]
    fn caps_and_ladder() {
        assert_eq!(cl_cap(1), 14);
        assert_eq!(cl_cap(7), 50);
        assert_eq!(cl_cap(8), 50);
        assert_eq!(ladder(1, 2), (5, false, false, false, 0));
        assert_eq!(ladder(2, 2), (10, true, false, false, 10));
        assert_eq!(ladder(3, 1), (15, true, true, false, 10));
        assert_eq!(ladder(9, 2), (20, true, true, true, 30));
        // school.curfew_fine_max: a later Year pays no more than the cap a catch.
        assert_eq!(ladder(9, 3).4, 30);
        assert_eq!(ladder(4, 7).4, 30);
        assert_eq!(ladder(2, 7).4, 30);
        assert_eq!(ladder(1, 7).4, 0);
        assert_eq!(grade(91.0), "O");
        assert_eq!(grade(10.0), "T");
    }

    #[test]
    fn calendar() {
        // 2026-09-28 was a Monday: same week as the Sunday after, not the Sunday before.
        let mon = 1_790_553_600; // 2026-09-28 00:00 UTC
        assert_eq!(utc_week(mon), utc_week(mon + 6 * 86_400 + 86_399));
        assert_ne!(utc_week(mon), utc_week(mon - 1));
        assert!(week_end(utc_week(mon)) == mon + 7 * 86_400);
        let t = term_of(mon);
        assert!(term_end(t) > mon && term_end(t) - TERM_S.get() <= mon);
    }

    #[test]
    fn periods() {
        let cf = (CURFEW_START.get(), CURFEW_END.get());
        assert_eq!(Period::at(1, 2300, cf, false), Period::Curfew);
        assert_eq!(Period::at(1, 500, cf, false), Period::Curfew);
        assert_eq!(Period::at(1, 2210, cf, false), Period::LightsOut);
        assert_eq!(Period::at(1, 1200, cf, true), Period::Class);
        assert_eq!(Period::at(6, 1200, cf, false), Period::Weekend);
        assert_eq!(Period::at(1, 800, cf, false), Period::Breakfast);
    }

    #[test]
    fn curriculum_lookup() {
        assert_eq!(teaches(Subject::Dada, 1), &["Protego", "Stupefy", "Levioso"]);
        let (core, el) = canon_subjects(1);
        assert!(core.contains(&Subject::Transfiguration) && core.contains(&Subject::Flying) && el.is_empty());
        assert!(!canon_subjects(2).0.contains(&Subject::Arithmancy) && canon_subjects(2).1.is_empty());
        assert!(canon_subjects(3).1.contains(&Subject::Divination) && !canon_subjects(3).0.contains(&Subject::Flying));
        assert!(teaches(Subject::History, 1).is_empty());
        assert_eq!(alohomora_level(|k| k == "Alohomora2"), 2);
        assert!(known_by_default("BasicCast", 1) && !known_by_default("AncientFinisher", 2) && !known_by_default("AncientFinisher", 7));
        assert_eq!(spell_label("Alohomora1"), "Alohomora I");
        assert_eq!(spell_label("ArrestoMomentum"), "Arresto Momentum");
    }
}
