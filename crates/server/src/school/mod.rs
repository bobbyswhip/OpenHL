//! School life, the core loop (docs/design/progression.md §1A; owner decisions 2026-10-02): the
//! server-owned school day on the one shared game clock.
//!
//! - **Records** ([`Student`], persisted through `store::school`, migration 3): house (chosen at
//!   character creation and fixed from the first login), Year 1-7, Combat Level (capped by Year),
//!   Knowledge per subject-year, learned / introduced spells, the week's house points, curfew
//!   catches, detentions, contraband, tomes and study notes. Every existing character starts as a
//!   Year 1 student knowing Basic Cast only.
//! - **Timetable + bells** ([`data`], [`bells`]): HL's `<Subject>ClassYear<N>` rows; a warning
//!   bell one real minute before each class of your Year and one at its start; meals, lights
//!   out and curfew announced to everyone.
//! - **Lessons** ([`lessons`]): shared timetabled sessions in the real classroom at the real bell
//!   (sections of 24), and instanced catch-up lessons at half Knowledge. NPC professors only.
//! - **Spell gating** ([`SpellGate`]): `combat::receive_casts`, Protego (`combat::combat_tick`),
//!   `utility::casts` and `locks` (Alohomora level) refuse what a student hasn't learned.
//!   Unforgivables are never taught, learnable or castable (`shared::school::RESTRICTED`).
//! - **House points + the Cup** ([`house`]): one ledger, weekly per-player cap, per-capita
//!   standings over 4-week terms, broadcast to everyone (late joiners get them on join).
//! - **Curfew** ([`curfew`]): 22:30-06:00 in the castle and grounds; HL's prefects, the
//!   professors and the caretaker walk night patrols (a hook into `population`), perceive with a
//!   suspicion meter; a catch is a 3 s escapable channel, then the warning → detention →
//!   confiscation → Hogsmeade-ban ladder. Never progress-wiping.
//!
//! - **Combat XP** ([`xp`]): kills (the enemies agent's hooks) and PvP knock-outs under the
//!   anti-farm rules; Combat Level capped by Year, one level banked over the cap.
//! - **Exams** ([`exams`]): Saturday sittings in the Great Hall; promotion, O.W.L.s, N.E.W.T.s.
//! - **Hogsmeade** ([`hogsmeade`]): permission enforced at the village's shops.
//!
//! `--progression off` turns spell gating off (all spells, no caps); ephemeral dev bots are
//! exempt unless `--progression strict`, so existing bot scripts keep working.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

// rc103: what exam grades award (the N.E.W.T. Potions O: Felix Felicis), remedial N.E.W.T. classes.
pub mod awards;
pub mod bells;
pub mod curfew;
pub mod data;
// rc76 (owner rulings): the castle safe zone and truancy.
pub mod discipline;
// Fun pass 2: early to class (classmates revising together before the bell).
pub mod early;
// rc97: HL's school clubs meet (attendance, titles, the Grubs' soil).
pub mod clubs;
// rc100: Well Fed at HL's meals in the Great Hall (+5 % XP and Knowledge until the next meal).
pub mod wellfed;
pub mod exams;
pub mod hogsmeade;
pub mod house;
pub mod lessons;
// rc100: lesson practicals with the real station systems (Herbology at the Greenhouse potting tables).
pub mod practical;
// Lore-loop §7: prefects who report.
pub mod prefects;
pub mod xp;

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, MessageSender, server::ClientOf};
use shared::{
    appearance::{Appearance, House},
    net::{PlayerName, ReliableChannel},
    school::*,
};

use crate::{
    ClientInfo, ServerPlayer,
    persist::Persisted,
    store::{
        Store,
        school::{DetentionRow, SchoolOp, SchoolSave},
    },
};

pub use data::SchoolData;

/// `--progression on|off|strict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progression {
    /// Everyone is gated except ephemeral dev bots.
    On,
    /// No spell gating, no caps (every existing bot script keeps working).
    Off,
    /// Ephemeral bots are gated too.
    Strict,
}

#[derive(Resource, Clone)]
pub struct SchoolSettings {
    pub progression: Progression,
    /// Real seconds a lesson session lasts (design: 10 real minutes).
    pub lesson_secs: f32,
    /// Real seconds to polish the Trophy Room in detention.
    pub detention_secs: f32,
    /// Curfew (HHMM start, end).
    pub curfew: (u16, u16),
}

impl SchoolSettings {
    /// From the `school.*` properties (`school.lesson_secs`, `school.detention_secs`,
    /// `school.curfew_start` / `_end`; the CLI flags write those).
    pub fn from_properties(progression: Progression) -> Self {
        use shared::school::{CURFEW_END, CURFEW_START, DETENTION_SECS, LESSON_SECS};
        Self { progression, lesson_secs: LESSON_SECS.get(), detention_secs: DETENTION_SECS.get(), curfew: (CURFEW_START.get(), CURFEW_END.get()) }
    }
}

/// Keeps [`SchoolSettings`] equal to the properties (a `/prop set school.curfew_start 2300`
/// takes effect at once).
fn follow_properties(mut settings: ResMut<SchoolSettings>, mut rev: Local<Option<u64>>) {
    let now = shared::props::revision();
    if *rev == Some(now) {
        return;
    }
    *rev = Some(now);
    let next = SchoolSettings::from_properties(settings.progression);
    if next.lesson_secs != settings.lesson_secs || next.detention_secs != settings.detention_secs || next.curfew != settings.curfew {
        *settings = next;
    }
}

pub struct SchoolConfig {
    pub db: Option<PathBuf>,
    pub settings: SchoolSettings,
}

pub struct SchoolPlugin(pub SchoolConfig);

/// Console lines for the school (`/setyear`, `/setcl`, `/grantspell`, `/kp`, `/startlesson`...).
#[derive(Resource, Default)]
pub struct SchoolCommands(pub Vec<String>);

/// Per-session subsystems' work queues (filled by [`receive_actions`]).
#[derive(Resource, Default)]
pub struct ActionQueues {
    pub lessons: Vec<(Entity, SchoolAction)>,
    pub curfew: Vec<(Entity, SchoolAction)>,
    pub exams: Vec<(Entity, exams::ExamReq)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubjRec {
    pub kp: i64,
    pub full: i64,
    pub total: i64,
}

/// A curfew outing (out of bounds since the last time in a safe place).
#[derive(Clone, Debug, Default)]
pub struct Outing {
    pub id: String,
    pub tomes: u32,
}

/// The server's school record of one player.
#[derive(Component, Debug)]
pub struct Student {
    /// (account, character) of a persisted character.
    pub ids: Option<(i64, i64)>,
    pub loaded: bool,
    /// Spell gating applies (see [`Progression`]).
    pub gated: bool,
    pub house: House,
    pub year: u8,
    pub cl: u8,
    pub xp: i64,
    pub subjects: HashMap<(Subject, u8), SubjRec>,
    pub grades: HashMap<(Subject, u8), String>,
    pub learned: BTreeSet<String>,
    pub introduced: BTreeSet<String>,
    /// Spells a running lesson lets this student practise (taught today, not learned yet).
    pub practice: HashSet<String>,
    pub day: i64,
    pub week: i64,
    pub lessons_today: u32,
    pub lessons_week: u32,
    pub catches_week: u32,
    pub curfew_lost_week: i32,
    pub hp_week: i32,
    pub hp_term: i32,
    pub diligent_paid: bool,
    pub detentions: Vec<DetentionRow>,
    pub detentions_served: u32,
    pub confiscated: Vec<(String, u32, i64)>,
    pub tomes_held: u32,
    pub tomes_read: u32,
    pub notes: Vec<Subject>,
    pub hogsmeade_suspended_until: i64,
    pub titles: Vec<String>,
    pub outing: Option<Outing>,
    /// Real seconds (`Time<Real>`) until the infirmary pass ends.
    pub pass_until: f32,
    /// Real seconds since when the student has been somewhere safe (home ends an outing after a
    /// moment: a teleport's first frames can still report the old region).
    pub safe_since: Option<f32>,
    pub in_lesson: Option<u32>,
    /// Resend [`SchoolSync`].
    pub dirty: bool,
    /// Combat XP over the Year cap, kept (one level max) for the next promotion.
    pub banked_xp: i64,
    /// Combat XP not yet written to the store ([`xp::flush`]).
    pub xp_unsaved: bool,
    /// Told about the Year cap this session.
    pub cap_told: bool,
    pub graduated_at: Option<i64>,
    pub exams: Vec<crate::store::school::ExamRow>,
    /// An exam enrolment in flight: (attempt, fee paid).
    pub exam_pending: Option<(u32, u32)>,
    /// PvP wins of this account in the last 24 h: (loser account, unix).
    pub pvp_recent: Vec<(i64, i64)>,
    pub day_pvp_wins: u32,
    /// Hogsmeade permission right now ([`hogsmeade::tick`]).
    pub hogsmeade_open: bool,
    /// rc100: Well Fed until this Unix second ([`wellfed`]; 0: not fed).
    pub well_fed_until: i64,
    /// rc100: the meal that fed this student (in memory; [`wellfed::meal_key`]).
    pub well_fed_meal: Option<u64>,
    /// rc133: the game minute (days x 1440 + minutes) from which a class this student misses counts as truancy (in memory,
    /// kept by [`discipline::truancy`] out of lessons; 0: every bell counts, `u32::MAX`: none).
    pub truancy_from: u32,
    /// Family and attribute points (docs/design/bloodlines.md). The family is the name's ([`lock_family`]).
    pub sheet: shared::bloodline::Sheet,
}

impl Student {
    pub(crate) fn new(house: House, gated: bool, ids: Option<(i64, i64)>) -> Self {
        let now = crate::store::now();
        Student {
            ids,
            loaded: ids.is_none(),
            gated,
            house,
            year: 1,
            cl: 1,
            xp: 0,
            subjects: HashMap::new(),
            grades: HashMap::new(),
            learned: BTreeSet::new(),
            introduced: BTreeSet::new(),
            practice: HashSet::new(),
            day: utc_day(now),
            week: utc_week(now),
            lessons_today: 0,
            lessons_week: 0,
            catches_week: 0,
            curfew_lost_week: 0,
            hp_week: 0,
            hp_term: 0,
            diligent_paid: false,
            detentions: vec![],
            detentions_served: 0,
            confiscated: vec![],
            tomes_held: 0,
            tomes_read: 0,
            notes: vec![],
            hogsmeade_suspended_until: 0,
            titles: vec![],
            outing: None,
            pass_until: 0.0,
            safe_since: None,
            in_lesson: None,
            dirty: true,
            banked_xp: 0,
            xp_unsaved: false,
            cap_told: false,
            graduated_at: None,
            exams: vec![],
            exam_pending: None,
            pvp_recent: vec![],
            day_pvp_wins: 0,
            hogsmeade_open: false,
            well_fed_until: 0,
            well_fed_meal: None,
            truancy_from: 0,
            sheet: Default::default(),
        }
    }

    fn apply_save(&mut self, s: SchoolSave) {
        if let Some(h) = s.house.as_deref().and_then(data::house_from_name) {
            self.house = h;
        }
        self.year = s.year.clamp(1, MAX_YEAR);
        self.cl = s.combat_level.clamp(1, cl_cap(self.year));
        self.xp = s.combat_xp;
        self.subjects.clear();
        self.grades.clear();
        for r in s.subjects {
            let Some(subj) = Subject::from_key(&r.subject) else { continue };
            self.subjects.insert((subj, r.year), SubjRec { kp: r.kp, full: r.lessons_full, total: r.lessons_total });
            if let Some(g) = r.grade {
                self.grades.insert((subj, r.year), g);
            }
        }
        self.learned.clear();
        self.introduced.clear();
        for (k, state) in s.spells {
            if is_restricted(&k) {
                continue;
            }
            if state == "learned" {
                self.learned.insert(k);
            } else {
                self.introduced.insert(k);
            }
        }
        let now = crate::store::now();
        self.day = utc_day(now);
        self.week = utc_week(now);
        self.lessons_today = s.day_lessons;
        self.lessons_week = s.week_lessons;
        self.catches_week = s.week_catches;
        self.curfew_lost_week = s.week_curfew_lost;
        self.hp_week = s.week_hp_counted;
        self.hp_term = s.term_hp;
        self.diligent_paid = s.diligent_paid;
        self.detentions = s.detentions;
        self.detentions_served = s.detentions_served;
        self.confiscated = s.confiscated;
        self.tomes_held = s.tomes_held;
        self.tomes_read = s.tomes_read;
        self.notes = s.study_notes.iter().filter_map(|n| Subject::from_key(n)).collect();
        self.hogsmeade_suspended_until = s.hogsmeade_suspended_until;
        self.titles = s.titles;
        self.banked_xp = s.banked_xp;
        self.graduated_at = s.graduated_at;
        if self.graduated_at.is_some() {
            self.year = self.year.max(MAX_YEAR);
        }
        self.exams = s.exams;
        self.pvp_recent = s.pvp_recent;
        self.day_pvp_wins = s.day_pvp_wins;
        self.sheet.spent = Default::default();
        for (to, from) in self.sheet.spent.iter_mut().zip(&s.attrs) {
            *to = *from;
        }
        self.loaded = true;
        self.dirty = true;
    }

    /// `allowed` / `weekends only` / `suspended` / `detention pending` (design §1A.5).
    pub fn hogsmeade(&self, now: i64) -> &'static str {
        if self.hogsmeade_suspended_until > now {
            "suspended"
        } else if !self.detentions.is_empty() {
            "detention pending"
        } else if self.year >= 3 {
            "allowed"
        } else {
            "weekends only"
        }
    }

    /// A progress row (Year / CL / XP) op.
    pub fn progress_op(&self) -> SchoolOp {
        SchoolOp::Progress { year: self.year, combat_level: self.cl, combat_xp: self.xp, banked_xp: self.banked_xp }
    }

    pub fn tomes_op(&self) -> SchoolOp {
        SchoolOp::Tomes { held: self.tomes_held, read: self.tomes_read, notes: self.notes.iter().map(|s| s.key().to_owned()).collect() }
    }
}

/// On a player whose school record is loading from the store (join, or a reload after a catch).
#[derive(Component)]
struct StudentLoad(Mutex<mpsc::Receiver<Result<SchoolSave, String>>>);

/// What the spell hooks consult (`combat`, `utility`, `locks`): who may cast what. Players
/// without an entry (creatures, NPCs, ungated players) are not gated.
#[derive(Resource, Default)]
pub struct SpellGate {
    /// (learned + known by default, practising in a lesson, Alohomora level).
    rows: HashMap<Entity, (HashSet<String>, HashSet<String>, u8)>,
}

impl SpellGate {
    /// May `e` cast the spell `key` (`shared::school::spell_key`, `Protego`, `Lumos`...)?
    pub fn allows(&self, e: Entity, key: &str) -> bool {
        if is_restricted(key) {
            return false;
        }
        self.rows.get(&e).is_none_or(|(k, p, _)| k.contains(key) || p.contains(key))
    }
    /// Allowed only because a running lesson lets `e` practise it.
    pub fn practising(&self, e: Entity, key: &str) -> bool {
        self.rows.get(&e).is_some_and(|(k, p, _)| !k.contains(key) && p.contains(key))
    }
    /// Spell gating applies to `e`.
    pub fn gated(&self, e: Entity) -> bool {
        self.rows.contains_key(&e)
    }
    /// `e`'s Alohomora level (ungated: HL's top tier, as before).
    pub fn alohomora(&self, e: Entity) -> u8 {
        self.rows.get(&e).map_or(shared::locks::DEFAULT_ALOHOMORA_LEVEL, |(_, _, l)| *l)
    }
}

/// Commits ops for a persisted student (fire-and-forget; failures are logged). `inv`: an
/// inventory change made with them (fines, confiscations), written in the same transaction.
pub fn commit(store: Option<&Store>, st: &Student, inv: Option<(crate::store::InvSnapshot, Vec<crate::store::AuditEntry>)>, ops: Vec<SchoolOp>) {
    let (Some(store), Some((a, c))) = (store, st.ids) else { return };
    if ops.is_empty() && inv.is_none() {
        return;
    }
    store.save("school", move |r| r.commit_school(a, c, inv.as_ref().map(|(s, au)| (s, au.as_slice())), &ops, crate::store::now()).map(|_| ()));
}

impl Plugin for SchoolPlugin {
    fn build(&self, app: &mut App) {
        let origin = app.world().resource::<crate::ServerSettings>().world.as_ref().map_or([354430.0, -443246.0, -83000.0], |w| w.origin_ue_cm);
        let data = match &self.0.db {
            Some(db) => match SchoolData::load(db, origin) {
                Ok(d) => {
                    info!(
                        "school: {} timetabled classes, {} places, {} professors, {} night watchers, {} patrol spots; curfew {}-{}, lessons {:.0} s, progression {:?}",
                        d.classes.len(),
                        d.places.len(),
                        d.professors.len(),
                        d.watchers.len(),
                        d.patrol_spots.len(),
                        hhmm_label(self.0.settings.curfew.0),
                        hhmm_label(self.0.settings.curfew.1),
                        self.0.settings.lesson_secs,
                        self.0.settings.progression
                    );
                    d
                }
                Err(e) => {
                    warn!("school: no timetable ({e}); lessons and patrols are off");
                    SchoolData::default()
                }
            },
            None => {
                warn!("school: no PhoenixGameData.sqlite; lessons and patrols are off (records, gating and house points still run)");
                SchoolData::default()
            }
        };
        // rc76 (A13): the school's staff names are reserved for player characters and accounts.
        crate::auth::names::set_staff(
            data.professors
                .values()
                .map(|p| p.1.clone())
                .chain(data.watchers.iter().filter(|w| w.kind != data::WatcherKind::Prefect).map(|w| w.name.clone()))
                .chain(data.names.get(hogsmeade::HEADMASTER).cloned())
                .collect::<Vec<_>>(),
        );
        app.insert_resource(data)
            .insert_resource(self.0.settings.clone())
            .init_resource::<SchoolCommands>()
            .init_resource::<ActionQueues>()
            .init_resource::<SpellGate>()
            .init_resource::<house::HouseLedger>()
            .init_resource::<lessons::Lessons>()
            .init_resource::<practical::ClassWork>()
            .init_resource::<early::EarlyBirds>()
            .init_resource::<clubs::Clubs>()
            .init_resource::<wellfed::Meals>()
            .init_resource::<curfew::Curfew>()
            .init_resource::<prefects::Prefects>()
            .init_resource::<bells::Bells>()
            .init_resource::<xp::CombatXp>()
            .init_resource::<hogsmeade::HogsmeadeBarred>()
            .init_resource::<discipline::CastleOffences>()
            .add_observer(lessons::on_projectile)
            .add_systems(Update, curfew::escort.before(crate::transit::release_held))
            // rc76: the castle safe zone's hit gate (`OPENHL_CASTLE_SAFE=0`: off).
            .add_systems(Update, discipline::castle_gate.run_if(|| discipline::castle_safe()).in_set(crate::combat::HitGate))
            .add_systems(FixedUpdate, discipline::castle_gate.run_if(|| discipline::castle_safe()).in_set(crate::combat::HitGate))
            .add_systems(FixedPostUpdate, discipline::castle_gate.run_if(|| discipline::castle_safe()).in_set(crate::combat::HitGate))
            // After the population's `steer` (Update): the catching watcher stands and faces the student.
            .add_systems(PostUpdate, curfew::hold_catchers)
            .add_systems(
                Update,
                (
                    (follow_properties, begin_load, poll_loads, awards::backfill, lock_house, lock_family, rollover, receive_actions).chain(),
                    exams::requests,
                    bells::ring,
                    (lessons::tick, practical::tidy).chain(),
                    early::early_birds,
                    clubs::tick,
                    wellfed::tick,
                    (prefects::load, prefects::console, prefects::tick).chain(),
                    curfew::tick,
                    house::tick,
                    (xp::tag_players, xp::pvm, xp::pvp, xp::flush, hogsmeade::tick, xp::sync_max_health).chain(),
                    (send_syncs, update_gate, admin_commands).chain(),
                    (discipline::castle_intervene, discipline::truancy.run_if(|| discipline::truancy_on())).chain(),
                )
                    .chain()
                    .after(crate::persist::apply_restore),
            );
    }
}

/// A new player: their record (persisted characters load from the store; others start fresh).
fn begin_load(
    mut commands: Commands,
    settings: Res<SchoolSettings>,
    store: Option<Res<Store>>,
    new: Query<(Entity, &ServerPlayer, &Appearance, Option<&Persisted>), Added<ServerPlayer>>,
    links: Query<&ClientInfo, With<ClientOf>>,
) {
    for (e, sp, look, persisted) in &new {
        let bot = links.get(sp.link).is_ok_and(|i| i.bot);
        let ids = persisted.map(|p| (p.account_id, p.character_id));
        let gated = match settings.progression {
            Progression::Off => false,
            Progression::Strict => true,
            Progression::On => ids.is_some() || !bot,
        };
        let mut st = Student::new(look.house, gated, ids);
        if let (Some(store), Some((a, c))) = (store.as_deref(), ids) {
            let house = data::house_name(look.house).to_owned();
            let rx = store.call(move |r| -> Result<SchoolSave, String> {
                let t = crate::store::now();
                let s = r.load_school(c, t).map_err(|e| format!("{e:#}"))?;
                if s.house.is_some() {
                    return Ok(s);
                }
                // First login since school life: a Year 1 student of the house chosen at creation.
                r.commit_school(
                    a,
                    c,
                    None,
                    &[SchoolOp::Ensure { house: house.clone() }, SchoolOp::Ledger { track: "year".into(), delta: 1, source_kind: "enrol".into(), source_ref: house.clone(), idem: format!("enrol:{c}") }],
                    t,
                )
                .map_err(|e| format!("{e:#}"))?;
                r.load_school(c, t).map_err(|e| format!("{e:#}"))
            });
            commands.entity(e).insert(StudentLoad(Mutex::new(rx)));
            st.loaded = false;
        }
        commands.entity(e).insert(st);
    }
}

fn poll_loads(mut commands: Commands, mut q: Query<(Entity, &PlayerName, &StudentLoad, &mut Student)>) {
    for (e, name, load, mut st) in &mut q {
        let got = load.0.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
        match got {
            Ok(Ok(save)) => {
                st.apply_save(save);
                info!(
                    "school: {} — Year {} {} (CL {}), {} spell(s) learned {:?}, {} house points this term, {} catch(es) this week, {} detention(s) open",
                    name.0,
                    st.year,
                    data::house_name(st.house),
                    st.cl,
                    st.learned.len(),
                    st.learned,
                    st.hp_term,
                    st.catches_week,
                    st.detentions.len()
                );
                commands.entity(e).remove::<StudentLoad>();
            }
            Ok(Err(err)) => {
                error!("school: {}'s record failed to load ({err}); playing as a fresh Year 1 until next login", name.0);
                st.ids = None;
                st.loaded = true;
                commands.entity(e).remove::<StudentLoad>();
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                st.loaded = true;
                commands.entity(e).remove::<StudentLoad>();
            }
        }
    }
}

/// Reloads a student's record from the store (after a commit that created rows whose ids we need).
pub fn reload(commands: &mut Commands, store: Option<&Store>, e: Entity, st: &Student) {
    let (Some(store), Some((_, c))) = (store, st.ids) else { return };
    let rx = store.call(move |r| r.load_school(c, crate::store::now()).map_err(|e| format!("{e:#}")));
    commands.entity(e).insert(StudentLoad(Mutex::new(rx)));
}

/// The house is chosen at character creation: a re-dress in play can't change it.
fn lock_house(mut q: Query<(&PlayerName, &Student, &mut Appearance), Or<(Changed<Appearance>, Changed<Student>)>>) {
    for (name, st, mut look) in &mut q {
        if st.loaded && look.house != st.house {
            info!("school: {} tried to change house to {:?}; houses are chosen at creation (kept {:?})", name.0, look.house, st.house);
            look.house = st.house;
        }
    }
}

/// The family is the name's, and the attributes' combat and flying sides follow the sheet: nothing a client sends
/// changes either (docs/design/bloodlines.md).
fn lock_family(mut q: Query<(&PlayerName, &mut Student, &mut Appearance, Option<&mut shared::inventory::GearPower>), Or<(Changed<Appearance>, Changed<Student>, Added<shared::inventory::GearPower>)>>) {
    use shared::bloodline::Attr;
    for (name, mut st, mut look, gp) in &mut q {
        let family = shared::bloodline::family_of(&name.0);
        let sheet = shared::bloodline::Sheet { family, spent: st.sheet.spent };
        let sheet = if st.loaded { sheet.clamped(st.cl, st.year) } else { sheet };
        if st.sheet != sheet {
            st.sheet = sheet;
            st.dirty = true;
        }
        let flying = sheet.points(Attr::Flying);
        if look.family != family || look.flying != flying {
            look.family = family;
            look.flying = flying;
        }
        let attrs = shared::inventory::AttrPower { dark_arts: sheet.pct(Attr::DarkArts), charms: sheet.pct(Attr::Charms), defence: sheet.pct(Attr::Defence), transfiguration: sheet.pct(Attr::Transfiguration) };
        if let Some(mut gp) = gp
            && gp.attrs != attrs
        {
            gp.attrs = attrs;
        }
    }
}

/// A new real day / week: daily and weekly counters start over.
fn rollover(time: Res<Time<Real>>, mut next: Local<f32>, mut q: Query<&mut Student>) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 30.0;
    let now = crate::store::now();
    let (day, week) = (utc_day(now), utc_week(now));
    for mut st in &mut q {
        if st.day != day {
            st.day = day;
            st.lessons_today = 0;
            st.day_pvp_wins = 0;
            st.dirty = true;
        }
        if st.week != week {
            st.week = week;
            st.lessons_week = 0;
            st.catches_week = 0;
            st.curfew_lost_week = 0;
            st.hp_week = 0;
            st.diligent_paid = false;
            st.dirty = true;
        }
        if st.hogsmeade_suspended_until != 0 && st.hogsmeade_suspended_until <= now {
            st.hogsmeade_suspended_until = 0;
            st.dirty = true;
        }
    }
}

fn receive_actions(
    mut links: Query<(&mut MessageReceiver<SchoolAction>, &ClientInfo), With<ClientOf>>,
    mut students: Query<&mut Student>,
    mut queues: ResMut<ActionQueues>,
    mut ledger: ResMut<house::HouseLedger>,
    store: Option<Res<Store>>,
) {
    for (mut rx, info) in &mut links {
        for a in rx.receive().take(8) { // M07: bounded per frame (a flood's rest is dropped)
            let Some(p) = info.player else { continue };
            match a {
                SchoolAction::Sync => {
                    if let Ok(mut st) = students.get_mut(p) {
                        st.dirty = true;
                    }
                    ledger.resend.push(p);
                }
                SchoolAction::Answer { .. } | SchoolAction::Brew { .. } | SchoolAction::StartCatchup { .. } | SchoolAction::LeaveLesson => queues.lessons.push((p, a)),
                SchoolAction::StartDetention | SchoolAction::Polish { .. } | SchoolAction::TakeTome | SchoolAction::ReadTome => queues.curfew.push((p, a)),
                SchoolAction::SitExam => queues.exams.push((p, exams::ExamReq { forced: false, ignore_kp: false })),
                SchoolAction::SpendPoint(attr) => {
                    if let Ok(mut st) = students.get_mut(p)
                        && st.loaded
                    {
                        let (cl, year) = (st.cl, st.year);
                        if st.sheet.family != 0 && st.sheet.spend(attr, cl, year).is_ok() {
                            commit(store.as_deref(), &st, None, vec![SchoolOp::Attrs(st.sheet.spent.to_vec())]);
                        }
                        st.dirty = true;
                    }
                }
            }
        }
    }
}

/// The record → [`SchoolSync`].
pub fn sync_of(st: &Student, data: &SchoolData, settings: &SchoolSettings, detention_live: Option<&curfew::DetentionRun>) -> SchoolSync {
    let now = crate::store::now();
    let mut spells: Vec<String> = st.learned.iter().cloned().collect();
    for s in shared::combat::Spell::ALL {
        let k = spell_key(s);
        if known_by_default(k, st.year) && !spells.iter().any(|x| x == k) {
            spells.push(k.to_owned());
        }
    }
    let mut subjects: Vec<SubjectStanding> = st
        .subjects
        .iter()
        // The exam grade once there is one; until then the lessons' average so far (design §2.3).
        .map(|((s, y), r)| SubjectStanding {
            subject: *s,
            year: *y,
            kp: r.kp.max(0) as u32,
            lessons: r.total.max(0) as u32,
            grade: st.grades.get(&(*s, *y)).cloned().unwrap_or_else(|| if r.total > 0 { grade(r.kp as f32 / r.total as f32).to_owned() } else { String::new() }),
        })
        .collect();
    subjects.sort_by_key(|s| (s.year, s.subject));
    let (exam_ready, exam_note) = exams::note(st, now);
    SchoolSync {
        house: st.house,
        year: st.year,
        combat_level: st.cl,
        cl_cap: cl_cap(st.year),
        combat_xp: st.xp.max(0) as u32,
        timetable: data.timetable(st.year.min(7)),
        subjects,
        spells,
        introduced: st.introduced.iter().cloned().collect(),
        gated: st.gated,
        house_points_week: st.hp_week,
        house_points_term: st.hp_term,
        lessons_today: st.lessons_today,
        lessons_week: st.lessons_week,
        catches_week: st.catches_week,
        detention: st.detentions.first().map(|d| {
            let live = detention_live.filter(|r| r.detention == d.id);
            DetentionInfo {
                id: d.id,
                kind: d.kind.clone(),
                due_in_s: d.due_at - now,
                serving: live.is_some(),
                done: live.map_or(0, |r| r.done()),
                needed: live.map_or(curfew::TROPHIES as u8, |r| r.spots.len() as u8),
                secs_left: live.map_or(settings.detention_secs, |r| r.secs_left),
            }
        }),
        hogsmeade: st.hogsmeade(now).to_owned(),
        tomes_held: st.tomes_held,
        tomes_read: st.tomes_read,
        study_notes: st.notes.clone(),
        titles: st.titles.clone(),
        curfew: settings.curfew,
        xp_next: xp_to_next(st.cl),
        banked_xp: st.banked_xp.max(0) as u32,
        exam_ready,
        exam_note,
        graduated: st.graduated_at.is_some(),
        hogsmeade_now: st.hogsmeade_open,
        sheet: st.sheet,
        points_free: st.sheet.free(st.cl, st.year),
    }
}

fn send_syncs(
    data: Res<SchoolData>,
    settings: Res<SchoolSettings>,
    curfew_state: Res<curfew::Curfew>,
    mut q: Query<(Entity, &ServerPlayer, &mut Student)>,
    mut links: Query<&mut MessageSender<SchoolSync>, With<ClientOf>>,
) {
    for (e, sp, mut st) in &mut q {
        if !st.dirty || !st.loaded {
            continue;
        }
        st.dirty = false;
        let sync = sync_of(&st, &data, &settings, curfew_state.detention_of(e));
        if let Ok(mut tx) = links.get_mut(sp.link) {
            tx.send::<ReliableChannel>(sync);
        }
    }
}

/// Mirrors every gated student's known + practice set into [`SpellGate`].
fn update_gate(mut gate: ResMut<SpellGate>, q: Query<(Entity, Ref<Student>)>, mut removed: RemovedComponents<Student>) {
    for e in removed.read() {
        gate.rows.remove(&e);
    }
    for (e, st) in &q {
        if !st.is_changed() && gate.rows.contains_key(&e) == st.gated {
            continue;
        }
        if !st.gated {
            gate.rows.remove(&e);
            continue;
        }
        let mut known: HashSet<String> = st.learned.iter().cloned().collect();
        for s in shared::combat::Spell::ALL {
            if known_by_default(spell_key(s), st.year) {
                known.insert(spell_key(s).to_owned());
            }
        }
        let alo = alohomora_level(|k| known.contains(k));
        let practice = st.practice.iter().filter(|k| !known.contains(*k)).cloned().collect();
        gate.rows.insert(e, (known, practice, alo));
    }
}

/// Sends a [`SchoolEvent`] to one player's link.
pub fn event(links: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>, link: Entity, kind: SchoolEventKind, text: impl Into<String>, house_delta: i32) {
    if let Ok(mut tx) = links.get_mut(link) {
        tx.send::<ReliableChannel>(SchoolEvent { kind, text: text.into(), house_delta });
    }
}

/// Feet of a player body.
pub fn feet(pos: &Position) -> Vec3 {
    pos.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT
}

/// Every key the curriculum teaches up to `year` (admin `/grantspell all`).
fn curriculum_upto(year: u8) -> Vec<&'static str> {
    CURRICULUM.iter().filter(|(_, y, _)| *y <= year).flat_map(|c| c.2.iter().copied()).collect()
}

fn admin_commands(
    mut commands: Commands,
    mut cmds: ResMut<SchoolCommands>,
    store: Option<Res<Store>>,
    settings: Res<SchoolSettings>,
    data: Res<SchoolData>,
    mut lessons_res: ResMut<lessons::Lessons>,
    mut curfew_res: ResMut<curfew::Curfew>,
    mut ledger: ResMut<house::HouseLedger>,
    mut queues: ResMut<ActionQueues>,
    (clock, time, rooms, clubs_res): (Res<crate::clock::GameClock>, Res<Time<Real>>, Res<crate::CellRooms>, Option<Res<clubs::Clubs>>),
    mut q: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, &Rotation, Option<&mut shared::combat::Vitals>, Option<&mut shared::combat::CombatState>)>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    (mut hits, ids): (ResMut<crate::combat::WorldHits>, Query<&shared::combat::PlayerId>),
) {
    for line in std::mem::take(&mut cmds.0) {
        let w: Vec<&str> = line.split_whitespace().collect();
        let cmd = w.first().copied().unwrap_or("");
        let target = w.get(1).and_then(|n| q.iter().find(|r| r.1.0.eq_ignore_ascii_case(n)).map(|r| r.0));
        let usage = || match cmd {
            "/setyear" => "usage: /setyear <name> <1-8>",
            "/setcl" => "usage: /setcl <name> <level>",
            "/grantspell" => "usage: /grantspell <name> <key|all>",
            "/revokespell" => "usage: /revokespell <name> <key|all>",
            "/kp" => "usage: /kp <name> <subject> <+-n>",
            "/startlesson" => "usage: /startlesson <name> <subject> [catchup]",
            "/hp" => "usage: /hp <name> <+-n> [reason]",
            "/patrol" => "usage: /patrol <name>  (the nearest night watchers walk to them)",
            "/ko" => "usage: /ko <name>",
            "/startexam" => "usage: /startexam <name> [force]  (sit the Year's exam here and now; force skips the Knowledge rule)",
            "/givexp" => "usage: /givexp <name> <n>",
            "/portrait" => "usage: /portrait <name>  (prints a spot in front of the nearest loaded painting)",
            _ => "usage: /school <name> | /curfew",
        };
        if cmd == "/curfew" {
            curfew_res.print(&clock, &settings);
            continue;
        }
        if cmd == "/clubs" {
            clubs::print(&data, clubs_res.as_deref().unwrap_or(&clubs::Clubs::default()));
            continue;
        }
        if cmd == "/standings" {
            ledger.print();
            continue;
        }
        let Some(e) = target else {
            println!("{}", usage());
            continue;
        };
        let Ok((_, name, sp, mut st, pos, rot, vit, cs)) = q.get_mut(e) else { continue };
        let name = name.0.clone();
        let link = sp.link;
        match cmd {
            "/school" => {
                println!(
                    "{name}: Year {} {} CL {}/{} xp {}/{} banked {} | exams {:?} | learned {:?} introduced {:?} practice {:?} | KP {:?} | house points week {} term {} | lessons today {} week {} | catches {} | detentions {:?} | tomes {} read {} notes {:?} | hogsmeade {} | gated {} | in lesson {:?} | titles {:?}",
                    st.year,
                    data::house_name(st.house),
                    st.cl,
                    cl_cap(st.year),
                    st.xp,
                    xp_to_next(st.cl),
                    st.banked_xp,
                    st.exams.iter().map(|x| format!("Y{} #{} {} {}", x.year, x.attempt, x.grade, if x.passed { "passed" } else { "failed" })).collect::<Vec<_>>(),
                    st.learned,
                    st.introduced,
                    st.practice,
                    st.subjects.iter().map(|((s, y), r)| format!("{} Y{y}: {} ({} lessons)", s.key(), r.kp, r.total)).collect::<Vec<_>>(),
                    st.hp_week,
                    st.hp_term,
                    st.lessons_today,
                    st.lessons_week,
                    st.catches_week,
                    st.detentions.iter().map(|d| (d.id, d.kind.clone(), d.refund_hp)).collect::<Vec<_>>(),
                    st.tomes_held,
                    st.tomes_read,
                    st.notes,
                    st.hogsmeade(crate::store::now()),
                    st.gated,
                    st.in_lesson,
                    st.titles
                );
            }
            "/setyear" => {
                let Some(y) = w.get(2).and_then(|v| v.parse::<u8>().ok()).filter(|y| (1..=MAX_YEAR).contains(y)) else {
                    println!("{}", usage());
                    continue;
                };
                let from = st.year;
                st.year = y;
                st.cl = st.cl.min(cl_cap(y));
                st.dirty = true;
                let ops = vec![
                    st.progress_op(),
                    SchoolOp::Ledger { track: "year".into(), delta: y as i64 - from as i64, source_kind: "admin".into(), source_ref: format!("{from}->{y}"), idem: format!("admin:year:{}:{}", st.ids.map_or(0, |i| i.1), crate::store::now()) },
                ];
                commit(store.as_deref(), &st, None, ops);
                println!("{name}: Year {from} -> {y} (CL cap {})", cl_cap(y));
                event(&mut links, link, SchoolEventKind::Info, format!("You are now a Year {y} student"), 0);
            }
            "/setcl" => {
                let Some(l) = w.get(2).and_then(|v| v.parse::<u8>().ok()) else {
                    println!("{}", usage());
                    continue;
                };
                let capped = l.clamp(1, cl_cap(st.year));
                st.cl = capped;
                st.dirty = true;
                commit(store.as_deref(), &st, None, vec![st.progress_op()]);
                println!("{name}: Combat Level {capped}{}", if capped != l { format!(" (Year {} cap {})", st.year, cl_cap(st.year)) } else { String::new() });
            }
            "/grantspell" | "/revokespell" => {
                let Some(k) = w.get(2).copied() else {
                    println!("{}", usage());
                    continue;
                };
                if is_restricted(k) {
                    println!("{k} is an Unforgivable Curse: never learnable (owner decision Q4)");
                    continue;
                }
                let keys: Vec<String> = if k == "all" { curriculum_upto(st.year.min(7)).into_iter().map(str::to_owned).collect() } else { vec![k.to_owned()] };
                let mut ops = vec![];
                for key in &keys {
                    if cmd == "/grantspell" {
                        st.learned.insert(key.clone());
                        st.introduced.remove(key);
                        ops.push(SchoolOp::Spell { key: key.clone(), state: "learned".into(), source: "admin".into() });
                        ops.push(SchoolOp::Ledger { track: "spell".into(), delta: 1, source_kind: "admin".into(), source_ref: key.clone(), idem: format!("admin:spell:{}:{key}:{}", st.ids.map_or(0, |i| i.1), crate::store::now()) });
                    } else {
                        st.learned.remove(key);
                        st.introduced.remove(key);
                        ops.push(SchoolOp::ForgetSpell { key: key.clone() });
                    }
                }
                st.dirty = true;
                commit(store.as_deref(), &st, None, ops);
                println!("{name}: {} {keys:?}", if cmd == "/grantspell" { "learned" } else { "forgot" });
            }
            "/kp" => {
                let (Some(subj), Some(n)) = (w.get(2).and_then(|s| Subject::from_key(s)), w.get(3).and_then(|v| v.parse::<i64>().ok())) else {
                    println!("{}", usage());
                    continue;
                };
                let y = st.year.min(7);
                st.subjects.entry((subj, y)).or_default().kp += n;
                st.dirty = true;
                let ops = vec![
                    SchoolOp::Kp { subject: subj.key().into(), year: y, kp: n, full: false },
                    SchoolOp::Ledger { track: "kp".into(), delta: n, source_kind: "admin".into(), source_ref: subj.key().into(), idem: format!("admin:kp:{}:{}:{}", st.ids.map_or(0, |i| i.1), subj.key(), crate::store::now()) },
                ];
                commit(store.as_deref(), &st, None, ops);
                println!("{name}: {} Y{y} {n:+} KP", subj.key());
            }
            "/startlesson" => {
                let Some(subj) = w.get(2).and_then(|s| Subject::from_key(s)) else {
                    println!("{}", usage());
                    continue;
                };
                let catchup = w.get(3) == Some(&"catchup");
                let f = feet(pos);
                let facing = rot.0 * Vec3::NEG_Z;
                match lessons_res.start_forced(&mut commands, &data, &rooms, &settings, e, &mut st, subj, catchup, f, facing, time.elapsed_secs(), clock.days, sp.cell) {
                    Ok(id) => println!("{name}: {} lesson #{id} started ({})", subj.key(), if catchup { "catch-up" } else { "timetabled, forced" }),
                    Err(why) => println!("{name}: {why}"),
                }
            }
            "/hp" => {
                let Some(n) = w.get(2).and_then(|v| v.parse::<i32>().ok()) else {
                    println!("{}", usage());
                    continue;
                };
                let reason = if w.len() > 3 { w[3..].join(" ") } else { "staff award".into() };
                let idem = format!("admin:hp:{}:{}", st.ids.map_or(0, |i| i.1), crate::store::now());
                let op = ledger.award(&mut st, n, &reason, "admin", idem);
                commit(store.as_deref(), &st, None, vec![op]);
                event(&mut links, link, SchoolEventKind::HousePoints, format!("{n:+} points to {} ({reason})", data::house_name(st.house)), n);
                println!("{name}: {n:+} house points ({reason})");
            }
            "/patrol" => {
                curfew_res.summon_to(&data, feet(pos));
                println!("patrol: the nearest night watchers are coming to {name}");
            }
            // Gameplay v7: proposed through the hit gate (a `Takedown` with no attacker, all the
            // body's hp at apply time) so `entity.damage` / `entity.ko` plugins see it; applied by
            // `combat::apply_hits` this frame or the next.
            "/ko" => {
                if let (Some(v), Some(_), Ok(id)) = (vit, cs, ids.get(e)) {
                    let victim = crate::combat::HitParty { entity: e, id: id.0, is_player: true, pos: pos.0 };
                    hits.push(victim, None, crate::combat::HitCause::Takedown, v.hp, None, "an admin /ko", true, false, true);
                    println!("{name}: knock-out proposed (admin); wakes in the Hospital Wing {:.0} s after it lands", shared::combat::KO_SECS.get());
                }
            }
            "/startexam" => {
                queues.exams.push((e, exams::ExamReq { forced: true, ignore_kp: w.get(2) == Some(&"force") }));
                println!("{name}: exam requested (console)");
            }
            "/portrait" => match curfew_res.portrait_spot(feet(pos)) {
                Some((what, at)) => println!("portrait spot: {} {:.2} {:.2} {:.2} ({what})", name, at.x, at.y, at.z),
                None => println!("{name}: no painting loaded near (they load around students out of bounds after curfew)"),
            },
            "/givexp" => {
                let Some(n) = w.get(2).and_then(|v| v.parse::<i64>().ok()).filter(|n| *n > 0) else {
                    println!("{}", usage());
                    continue;
                };
                let (up, lost) = xp::grant(&mut st, n);
                st.dirty = true;
                commit(store.as_deref(), &st, None, vec![st.progress_op()]);
                println!("{name}: +{n} combat XP -> CL {} ({}/{}), banked {}, +{up} level(s), {lost} discarded", st.cl, st.xp, xp_to_next(st.cl), st.banked_xp);
            }
            _ => println!("{}", usage()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `follow_properties` initialises and mirrors the `school.*` properties into the resource.
    #[test]
    fn settings_follow_properties() {
        let mut world = World::new();
        world.insert_resource(SchoolSettings { progression: Progression::On, lesson_secs: 1.0, detention_secs: 1.0, curfew: (0, 0) });
        use bevy::ecs::system::RunSystemOnce;
        world.run_system_once(follow_properties).expect("follow_properties params valid");
        let got = world.resource::<SchoolSettings>();
        assert_eq!(got.lesson_secs, shared::school::LESSON_SECS.get());
        assert_eq!(got.curfew, (shared::school::CURFEW_START.get(), shared::school::CURFEW_END.get()));
    }

    /// G36 end to end: an Unforgivable or Ancient Magic forged straight into the store (a
    /// hand-edited or imported save) never comes back as castable. The store refuses to grant one;
    /// rows written behind its back are skipped on load (spell knowledge) or dropped (loadout
    /// slots); a forged `SetLoadout` (Ancient Magic, out-of-range ids, duplicates) is sanitised; and
    /// the gate refuses every spelling.
    #[test]
    fn forged_restricted_spells_never_load() {
        use crate::store::Repo;
        let dir = crate::store::tests::scratch("g36");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.db");
        let (acct, ch) = {
            let mut r = crate::store::sqlite::SqliteRepo::open(&path).unwrap();
            let a = r.create_account("eve", "h", 1).unwrap().unwrap();
            let c = r.save_character(a.id, "Eve", &Appearance::default(), 1).unwrap().unwrap();
            let grant = |k: &str| SchoolOp::Spell { key: k.into(), state: "learned".into(), source: "forged".into() };
            assert!(r.commit_school(a.id, c, None, &[grant("Crucio")], 2).is_err(), "the store refuses an Unforgivable");
            assert!(r.commit_school(a.id, c, None, &[grant("Avada Kedavra")], 2).is_err());
            r.commit_school(a.id, c, None, &[grant("Stupefy")], 2).unwrap();
            (a.id, c)
        };
        // Behind the store's back (a hand-edited / imported file).
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            for k in ["Crucio", "AvadaKedavra", "Imperio", "AncientFinisher"] {
                conn.execute("INSERT INTO spell_knowledge (character_id, spell, state, learned_at, source) VALUES (?1, ?2, 'learned', 3, 'forged')", rusqlite::params![ch, k]).unwrap();
            }
            conn.execute("INSERT INTO spell_loadouts (character_id, active, slots, updated) VALUES (?1, 0, 'AvadaKedavra,AncientFinisher,Stupefy,Crucio,AncientThrow,Imperio', 3)", rusqlite::params![ch]).unwrap();
        }
        let mut r = crate::store::sqlite::SqliteRepo::open(&path).unwrap();
        let save = r.load_school(ch, 4).unwrap();
        let mut st = Student::new(House::Gryffindor, true, Some((acct, ch)));
        st.apply_save(save);
        assert!(st.learned.contains("Stupefy"));
        for k in ["Crucio", "AvadaKedavra", "Imperio"] {
            assert!(!st.learned.contains(k) && !st.introduced.contains(k), "{k} loaded");
        }
        let (_, slots) = r.load_loadout(ch).unwrap().unwrap();
        let sets = crate::loadout::decode(&slots);
        let slotted: Vec<u8> = sets.iter().flatten().copied().filter(|&v| v != 0).collect();
        assert_eq!(slotted, vec![shared::combat::Spell::Stupefy as u8], "only the real, slottable spell survives");
        // A forged SetLoadout: Ancient Magic, an id past the enum, a duplicate.
        let mut forged = [[0u8; shared::combat::LOADOUT_SLOTS]; shared::combat::LOADOUT_SETS];
        forged[0] = [shared::combat::Spell::AncientFinisher as u8, shared::combat::Spell::AncientThrow as u8, 250, shared::combat::Spell::Stupefy as u8];
        forged[1][0] = shared::combat::Spell::Stupefy as u8;
        forged[1][1] = shared::combat::Spell::Stupefy as u8;
        let (clean, dropped) = shared::combat::sanitize_loadout(&forged, |_| true);
        assert_eq!(dropped, 4);
        assert_eq!(clean.iter().flatten().filter(|&&v| v != 0).count(), 2);
        // The gate, every spelling.
        let gate = SpellGate::default();
        for k in ["Crucio", "crucio", "Cruciatus", "Avada Kedavra", "AVADA_KEDAVRA", "Imperius", "Imperio", "Killing Curse"] {
            assert!(!gate.allows(Entity::PLACEHOLDER, k), "{k}");
        }
        assert!(gate.allows(Entity::PLACEHOLDER, "Stupefy"));
    }

    /// Gameplay v7: `admin_commands` (now proposing `/ko` into `combat::WorldHits`) initialises.
    #[test]
    fn admin_commands_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(admin_commands);
        s.initialize(&mut w);
    }
}
