//! Lore-loop §7 (docs/design/lore-loop.md): **prefects who report**. Server only; no wire change (chat lines).
//!
//! - **Who**: Year [`YEAR_MIN`]-[`YEAR_MAX`] students who typed `/prefect stand`. A house has [`PER_HOUSE`]
//!   prefects a term, [`PER_BIG_HOUSE`] once it has [`BIG_HOUSE_MEMBERS`] term-active members. Open places are
//!   filled from the stands, best house-point contribution of the term before first ([`fill`]): every place
//!   at the start of a term, then any place that opens later (a house grows, a badge is lost).
//! - **Duty**: `/prefect duty` during curfew (again: off duty). An on-duty prefect isn't out of bounds. After
//!   [`PAY_SPOTS`] of HL's patrol spots (`SchoolData::patrol_spots`) the night pays [`PAY_HP`] house points,
//!   once a night and [`PAY_WEEK_CAP`] a week at most ([`pay`]). Reports never pay, and nothing pays gold.
//! - **Report**: `/prefect report <name>` on duty. Within [`REPORT_M`], in line of sight, out of bounds and not
//!   disillusioned ([`gate`]), it raises the same alarm as a portrait (`curfew`): a watcher comes, and the
//!   student can still run, hide or be helped. [`REPORTS_PER_STUDENT`] a student a night, [`REPORTS_PER_SHIFT`]
//!   a shift. Report-only (owner default, lore-loop Q2): no catching, no vote, no vetting.
//! - **Badge**: the title [`TITLE`], worn when no other title is. A prefect marked Dark (`conduct`) loses it for
//!   the term ([`strip`]), and the Daily Prophet prints the name.
//! - **Store**: `world_state` `school:prefects:<term>` (JSON [`Roster`]). It is school-wide, so every realm on a
//!   shared store reads the same row (not a `realm::local_key`); changes are made under the key's lock
//!   (`Repo::update_world_state`). Shifts and tonight's report counts are the realm's own, in memory.
//!
//! Escape: `OPENHL_PREFECTS=0` (no prefects; `/prefect` says so). Properties: `prefect.*`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, mpsc},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    Character,
    appearance::House,
    net::PlayerName,
    quests::Suggestion,
    school::{SchoolEvent, SchoolEventKind, hhmm_label, in_window, term_of, utc_week},
};

use super::{SchoolData, SchoolSettings, Student, commit, curfew::Curfew, data::house_name, event, feet, house::HouseLedger};
use crate::{
    ServerPlayer,
    store::{Store, now},
};

pub mod tuning {
    shared::tunables! {
        prefix = "prefect";
        /// Prefects a house has each term (lore-loop §7).
        #[prop(min = 0.0, max = 10.0)]
        pub static PER_HOUSE: u32 = 1;
        /// Prefects a house has once it has `prefect.big_house_members` term-active members.
        #[prop(min = 0.0, max = 10.0)]
        pub static PER_BIG_HOUSE: u32 = 2;
        /// Term-active members (characters of the house who logged in this term) that make a house big.
        #[prop(min = 1.0)]
        pub static BIG_HOUSE_MEMBERS: u32 = 40;
        /// The youngest Year that may stand and serve.
        #[prop(min = 1.0, max = 8.0)]
        pub static YEAR_MIN: u8 = 5;
        /// The oldest Year that may stand and serve.
        #[prop(min = 1.0, max = 8.0)]
        pub static YEAR_MAX: u8 = 7;
        /// A report reaches a student within this distance (and in line of sight).
        #[prop(unit = "m", min = 0.0)]
        pub static REPORT_M: f32 = 10.0;
        /// Reports one student may draw in a night, from every prefect together.
        #[prop(min = 0.0)]
        pub static REPORTS_PER_STUDENT: u32 = 1;
        /// Reports one prefect may make in a shift (a night).
        #[prop(min = 0.0)]
        pub static REPORTS_PER_SHIFT: u32 = 5;
        /// HL patrol spots a prefect on duty walks to before the night pays.
        #[prop(min = 0.0)]
        pub static PAY_SPOTS: u32 = 3;
        /// A patrol spot counts as visited inside its volume or within this flat distance of it.
        #[prop(unit = "m", min = 0.0)]
        pub static SPOT_M: f32 = 4.0;
        /// House points a night on duty pays (never per report; never gold).
        #[prop(min = 0.0)]
        pub static PAY_HP: i32 = 5;
        /// House points prefect duty pays one character in a week at most.
        #[prop(min = 0.0)]
        pub static PAY_WEEK_CAP: i32 = 30;
    }
}
pub use tuning::*;

/// The badge, as a title.
pub const TITLE: &str = "Prefect";
pub const WS_PREFIX: &str = "school:prefects:";

/// The roster's `world_state` key.
pub fn key(term: i64) -> String {
    format!("{WS_PREFIX}{term}")
}

/// `OPENHL_PREFECTS=0`: no prefects.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_PREFECTS"))
}

// ---------------------------------------------------------------------------
// The rules (pure)
// ---------------------------------------------------------------------------

/// A student standing for prefect.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Stand {
    pub character: i64,
    pub name: String,
    pub house: House,
    pub year: u8,
}

/// A prefect's badge for one term.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Badge {
    pub character: i64,
    pub name: String,
    pub house: House,
    /// House points of the term before (the pick's rank).
    pub points: i64,
    /// Game nights paid, newest last (the last 16).
    #[serde(default)]
    pub nights: Vec<i64>,
    /// The UTC week `week_hp` counts.
    #[serde(default)]
    pub week: i64,
    #[serde(default)]
    pub week_hp: i32,
}

/// One term's prefects (`world_state` JSON).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Roster {
    /// Who stood, in order.
    #[serde(default)]
    pub stands: Vec<Stand>,
    #[serde(default)]
    pub prefects: Vec<Badge>,
    /// Lost the badge this term (marked Dark): never picked again this term.
    #[serde(default)]
    pub stripped: Vec<Badge>,
}

impl Roster {
    pub fn badge(&self, character: i64) -> Option<&Badge> {
        self.prefects.iter().find(|b| b.character == character)
    }
    pub fn holds(&self, character: i64) -> bool {
        self.badge(character).is_some()
    }
    pub fn stood(&self, character: i64) -> bool {
        self.stands.iter().any(|s| s.character == character)
    }
    pub fn was_stripped(&self, character: i64) -> bool {
        self.stripped.iter().any(|b| b.character == character)
    }
}

/// May a student of this Year stand and serve?
pub fn year_ok(year: u8) -> bool {
    (YEAR_MIN.get()..=YEAR_MAX.get()).contains(&year)
}

/// A house's prefect places for its term-active members.
pub fn places(members: i64) -> usize {
    (if members >= BIG_HOUSE_MEMBERS.get() as i64 { PER_BIG_HOUSE.get() } else { PER_HOUSE.get() }) as usize
}

/// Fills each house's open places from the stands: best `points` (the term before) first, then the earlier
/// stand. Never a Year outside the range, a holder, someone stripped this term or someone Dark now. Returns
/// the new badges.
pub fn fill(r: &mut Roster, points: &HashMap<i64, i64>, members: [i64; 4], dark: &HashSet<i64>) -> Vec<Badge> {
    let mut new = vec![];
    for h in House::ALL {
        let open = places(members[h as usize]).saturating_sub(r.prefects.iter().filter(|b| b.house == h).count());
        if open == 0 {
            continue;
        }
        let mut cands: Vec<(usize, &Stand)> = r
            .stands
            .iter()
            .enumerate()
            .filter(|(_, s)| s.house == h && year_ok(s.year) && !r.holds(s.character) && !r.was_stripped(s.character) && !dark.contains(&s.character))
            .collect();
        cands.sort_by_key(|(i, s)| (std::cmp::Reverse(points.get(&s.character).copied().unwrap_or(0)), *i));
        let mut seen = HashSet::new();
        let picks: Vec<Badge> = cands
            .into_iter()
            .filter(|(_, s)| seen.insert(s.character))
            .take(open)
            .map(|(_, s)| Badge { character: s.character, name: s.name.clone(), house: h, points: points.get(&s.character).copied().unwrap_or(0), nights: vec![], week: 0, week_hp: 0 })
            .collect();
        r.prefects.extend(picks.iter().cloned());
        new.extend(picks);
    }
    new
}

/// The house points a night on duty pays `b` (0: that night was paid, or the week's cap is spent); the night
/// is recorded on the badge either way.
pub fn pay(b: &mut Badge, night: i64, week: i64) -> i32 {
    if b.nights.contains(&night) {
        return 0;
    }
    if b.week != week {
        b.week = week;
        b.week_hp = 0;
    }
    let hp = PAY_HP.get().min(PAY_WEEK_CAP.get() - b.week_hp).max(0);
    b.week_hp += hp;
    b.nights.push(night);
    if b.nights.len() > 16 {
        b.nights.remove(0);
    }
    hp
}

/// Takes the badge (marked Dark): it can't be picked again this term.
pub fn strip(r: &mut Roster, character: i64) -> Option<Badge> {
    let i = r.prefects.iter().position(|b| b.character == character)?;
    let b = r.prefects.remove(i);
    r.stripped.push(b.clone());
    Some(b)
}

/// What a report sees of its target.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sighting {
    pub dist: f32,
    pub los: bool,
    pub out_of_bounds: bool,
    pub disillusioned: bool,
    /// Reports this student drew tonight.
    pub student_tonight: u32,
    /// Reports this prefect made this shift.
    pub shift: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    ShiftDone,
    TooFar,
    /// Out of sight, or disillusioned (said the same way: a report never reveals a hidden student).
    Unseen,
    NotOutOfBounds,
    StudentDone,
}

impl Refusal {
    pub fn text(self, who: &str) -> String {
        match self {
            Refusal::ShiftDone => format!("You've made {} reports this shift", REPORTS_PER_SHIFT.get()),
            Refusal::TooFar => format!("{who} is too far away to report"),
            Refusal::Unseen => format!("You can't see {who} from here"),
            Refusal::NotOutOfBounds => format!("{who} isn't out of bounds"),
            Refusal::StudentDone => format!("{who} has already been reported tonight"),
        }
    }
}

/// A report's rules: the shift's cap, within [`REPORT_M`], in line of sight and not disillusioned, out of
/// bounds, the student's nightly cap.
pub fn gate(s: &Sighting) -> Result<(), Refusal> {
    if s.shift >= REPORTS_PER_SHIFT.get() {
        return Err(Refusal::ShiftDone);
    }
    if s.dist > REPORT_M.get() {
        return Err(Refusal::TooFar);
    }
    if !s.los || s.disillusioned {
        return Err(Refusal::Unseen);
    }
    if !s.out_of_bounds {
        return Err(Refusal::NotOutOfBounds);
    }
    if s.student_tonight >= REPORTS_PER_STUDENT.get() {
        return Err(Refusal::StudentDone);
    }
    Ok(())
}

/// The game night a moment belongs to (a curfew that crosses midnight keeps the evening's day).
pub fn night_of(days: u32, hhmm: u16, curfew: (u16, u16)) -> i64 {
    let d = days as i64;
    if curfew.0 > curfew.1 && hhmm < curfew.1 { d - 1 } else { d }
}

/// A prefect's night on duty (this realm).
#[derive(Clone, Debug, Default)]
pub struct Shift {
    pub night: i64,
    pub on: bool,
    /// Patrol spots visited (`SchoolData::places` indices).
    pub spots: Vec<usize>,
    pub reports: u32,
    pub paid: bool,
}

/// `/prefect` lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Req {
    Status,
    Stand,
    Duty,
    Report(String),
    Help,
}

/// `/prefect`, `/prefect stand|duty|report <name>`; `None` for any other line.
pub fn parse(line: &str) -> Option<Req> {
    let w = line.trim().strip_prefix('/')?;
    let (head, rest) = w.split_once(char::is_whitespace).unwrap_or((w, ""));
    if !head.eq_ignore_ascii_case("prefect") {
        return None;
    }
    let rest = rest.trim();
    let (sub, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    Some(match sub.to_ascii_lowercase().as_str() {
        "" | "status" => Req::Status,
        "stand" => Req::Stand,
        "duty" => Req::Duty,
        "report" if !arg.trim().is_empty() => Req::Report(arg.trim().to_owned()),
        _ => Req::Help,
    })
}

pub const USAGE: &str = "/prefect stand | duty | report <name>";

/// The "What next?" line for a student (most pressing first; at most one).
pub fn hint(can_stand: bool, prefect: bool, curfew: bool, shift: Option<&Shift>, next_spot: Option<Vec3>) -> Option<Suggestion> {
    if prefect && curfew {
        return match shift.filter(|s| s.on) {
            None => Some(Suggestion { text: "Prefect duty: /prefect duty".into(), why: format!("Walk {} patrol spots for +{} house points", PAY_SPOTS.get(), PAY_HP.get()), at: None, quest: None }),
            Some(s) if !s.paid => Some(Suggestion {
                text: format!("Patrol spot {} of {}", (s.spots.len() + 1).min(PAY_SPOTS.get() as usize), PAY_SPOTS.get()),
                why: format!("/prefect report <name>: a student out of bed within {:.0} m", REPORT_M.get()),
                at: next_spot,
                quest: None,
            }),
            Some(_) => None,
        };
    }
    (can_stand && !prefect).then(|| Suggestion { text: "Stand for prefect: /prefect stand".into(), why: "Each house's prefects are picked by last term's house points".into(), at: None, quest: None })
}

/// On a student: the prefect line for the quest guide's "What next?".
#[derive(Component, Default, Clone, Debug, PartialEq)]
pub struct PrefectHints(pub Vec<Suggestion>);

// ---------------------------------------------------------------------------
// The roster in the store
// ---------------------------------------------------------------------------

/// One change to a roster: applied to the realm's copy at once and to the stored row under its lock.
#[derive(Clone, Debug)]
pub enum Change {
    Stand(Stand),
    /// Console / tests: a badge without the pick.
    Appoint(Stand),
    Fill { points: HashMap<i64, i64>, members: [i64; 4], dark: HashSet<i64> },
    Pay { character: i64, night: i64, week: i64 },
    Strip(i64),
}

impl Change {
    /// `true` if it changed the roster.
    pub fn apply(&self, r: &mut Roster) -> bool {
        match self {
            Change::Stand(s) => {
                if r.stood(s.character) {
                    return false;
                }
                r.stands.push(s.clone());
                true
            }
            Change::Appoint(s) => {
                if r.holds(s.character) {
                    return false;
                }
                r.stripped.retain(|b| b.character != s.character);
                r.prefects.push(Badge { character: s.character, name: s.name.clone(), house: s.house, points: 0, nights: vec![], week: 0, week_hp: 0 });
                true
            }
            Change::Fill { points, members, dark } => !fill(r, points, *members, dark).is_empty(),
            Change::Pay { character, night, week } => match r.prefects.iter_mut().find(|b| b.character == *character) {
                Some(b) if !b.nights.contains(night) => {
                    pay(b, *night, *week);
                    true
                }
                _ => false,
            },
            Change::Strip(c) => strip(r, *c).is_some(),
        }
    }

    /// An unpersisted player's (a session id below 0): kept in this realm's memory, never stored.
    fn session_only(&self) -> bool {
        match self {
            Change::Stand(s) | Change::Appoint(s) => s.character < 0,
            Change::Pay { character, .. } | Change::Strip(character) => *character < 0,
            Change::Fill { .. } => false,
        }
    }
}

fn apply_json(stored: Option<&str>, ch: &Change) -> Option<String> {
    let mut r: Roster = stored.and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
    ch.apply(&mut r).then(|| serde_json::to_string(&r).unwrap_or_default())
}

type StateLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>;
type WriteRx = Mutex<mpsc::Receiver<anyhow::Result<(String, Option<String>)>>>;

/// The prefects of this term and the next, and tonight's shifts.
#[derive(Resource, Default)]
pub struct Prefects {
    pub loaded: bool,
    loading: Option<StateLoad>,
    /// (a fill, the write) in flight.
    writes: Vec<(bool, WriteRx)>,
    /// term → roster.
    pub rosters: HashMap<i64, Roster>,
    /// character → tonight's shift.
    pub shifts: HashMap<i64, Shift>,
    /// Target character → (night, reports drawn).
    pub drawn: HashMap<i64, (i64, u32)>,
    /// (player, line) to handle: chat lines and console lines.
    pub requests: Vec<(Entity, String)>,
    filling: bool,
    next_fill: f32,
    next_badges: f32,
    /// (term, character) greeted this session.
    told: HashSet<(i64, i64)>,
    /// (term, player) given the title to wear this session (once: taking it off sticks).
    worn: HashSet<(i64, Entity)>,
    term: i64,
    /// Reports raised / nights paid since start (logs, tests).
    pub reports: u32,
    pub paid: u32,
}

impl Prefects {
    pub fn roster(&self, term: i64) -> Option<&Roster> {
        self.rosters.get(&term)
    }

    /// Applies `ch` to `term`'s roster here and in the store.
    fn change(&mut self, store: Option<&Store>, term: i64, ch: Change) {
        let changed = ch.apply(self.rosters.entry(term).or_default());
        if !changed {
            return;
        }
        if let Some(store) = store.filter(|_| !ch.session_only()) {
            let k = key(term);
            let rx = store.call(move |r| r.update_world_state(&k, &mut |v| apply_json(v, &ch), now()).map(|v| (k.clone(), v)));
            self.writes.push((false, Mutex::new(rx)));
        }
    }
}

static QUEUE: Mutex<Vec<(Entity, String)>> = Mutex::new(Vec::new());
static CONSOLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The chat line `/prefect ...` (from `plugins`' chat routing): `true` = taken.
pub fn intercept(link: Entity, line: &str) -> bool {
    if parse(line).is_none() {
        return false;
    }
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((link, line.to_owned()));
    true
}

/// Console `/prefect` (the rosters and tonight's shifts), `/prefect <name> appoint` (a badge without the
/// pick: operators, tests) and `/prefect <name> stand|duty|report <other>` (as if `<name>` typed it).
pub fn push_console(line: String) {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

fn term_of_key(k: &str) -> Option<i64> {
    k.strip_prefix(WS_PREFIX)?.parse().ok()
}

fn parse_roster(v: Option<&str>) -> Roster {
    v.and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default()
}

/// Loads the rosters (and again when another realm changed the shared world state); takes in finished writes.
pub fn load(store: Option<Res<Store>>, mut pf: ResMut<Prefects>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>) {
    for (fill, rx) in std::mem::take(&mut pf.writes) {
        let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
        match got {
            Err(mpsc::TryRecvError::Empty) => pf.writes.push((fill, rx)),
            Ok(Ok((k, v))) => {
                if let Some(t) = term_of_key(&k) {
                    let next = parse_roster(v.as_deref());
                    let before: HashSet<i64> = pf.rosters.get(&t).map(|r| r.prefects.iter().map(|b| b.character).collect()).unwrap_or_default();
                    for b in next.prefects.iter().filter(|b| !before.contains(&b.character)) {
                        info!("school: {} is a {} prefect for term {t} ({} house points last term)", b.name, house_name(b.house), b.points);
                    }
                    pf.rosters.insert(t, next);
                }
                if fill {
                    pf.filling = false;
                }
            }
            other => {
                error!("store: prefect roster not stored ({:?})", other.err());
                if fill {
                    pf.filling = false;
                }
            }
        }
    }
    let changed = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD)).is_some_and(|g| std::mem::replace(&mut *seen, g) != g);
    if pf.loaded && !changed && pf.loading.is_none() {
        return;
    }
    let Some(store) = store.as_deref() else {
        pf.loaded = true;
        return;
    };
    match pf.loading.take() {
        None => pf.loading = Some(Mutex::new(store.call(|r| r.world_state()))),
        Some(rx) => {
            let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
            match got {
                Err(mpsc::TryRecvError::Empty) => pf.loading = Some(rx),
                Ok(Ok(rows)) => {
                    for (k, v) in rows {
                        if let Some(t) = term_of_key(&k) {
                            pf.rosters.insert(t, parse_roster(Some(&v)));
                        }
                    }
                    if !pf.loaded {
                        let t = term_of(now());
                        let n = pf.rosters.get(&t).map_or(0, |r| r.prefects.len());
                        info!("school: prefects: {n} this term (term {t}){}", if enabled() { "" } else { "; off (OPENHL_PREFECTS=0)" });
                    }
                    pf.loaded = true;
                }
                other => error!("school: prefect rosters not loaded ({:?}); prefects wait", other.err()),
            }
        }
    }
}

/// Console lines into requests (by player name).
pub fn console(mut pf: ResMut<Prefects>, data: Res<SchoolData>, players: Query<(Entity, &PlayerName, &Student, &ServerPlayer)>, store: Option<Res<Store>>) {
    for line in std::mem::take(&mut *CONSOLE.lock().unwrap_or_else(|e| e.into_inner())) {
        let w: Vec<&str> = line.split_whitespace().collect();
        let Some(name) = w.get(1) else {
            let t = term_of(now());
            for term in [t, t + 1] {
                let r = pf.roster(term).cloned().unwrap_or_default();
                println!(
                    "prefects term {term}{}: {} | stands: {} | stripped: {}",
                    if term == t { " (now)" } else { " (next)" },
                    r.prefects.iter().map(|b| format!("{} ({}, {} pts last term, paid nights {:?}, week {} hp)", b.name, house_name(b.house), b.points, b.nights, b.week_hp)).collect::<Vec<_>>().join(", "),
                    r.stands.iter().map(|s| format!("{} ({} Y{})", s.name, house_name(s.house), s.year)).collect::<Vec<_>>().join(", "),
                    r.stripped.iter().map(|b| b.name.clone()).collect::<Vec<_>>().join(", ")
                );
            }
            for (c, s) in &pf.shifts {
                println!("  shift of character {c}: night {} {} spots {:?} reports {} paid {}", s.night, if s.on { "on" } else { "off" }, s.spots, s.reports, s.paid);
            }
            for (i, &p) in data.patrol_spots.iter().enumerate() {
                let f = data.places[p].feet;
                println!("  patrol spot {i}: {} ({:.2}, {:.2}, {:.2})", data.places[p].id, f.x, f.y, f.z);
            }
            continue;
        };
        let Some((e, pname, st, _)) = players.iter().find(|p| p.1.0.eq_ignore_ascii_case(name)) else {
            println!("/prefect: no player named {name}");
            continue;
        };
        match w.get(2).copied() {
            Some("appoint") => {
                let term = term_of(now());
                let s = Stand { character: character_of(e, st), name: pname.0.clone(), house: st.house, year: st.year };
                pf.change(store.as_deref(), term, Change::Appoint(s));
                println!("/prefect: {} is a {} prefect for term {term} (appointed)", pname.0, house_name(st.house));
            }
            Some(_) => {
                let rest = w[2..].join(" ");
                println!("/prefect: {} types /prefect {rest}", pname.0);
                pf.requests.push((e, format!("/prefect {rest}")));
            }
            None => println!("usage: /prefect [<name> appoint | <name> stand|duty|report <other>]"),
        }
    }
}

/// The roster's id for a student (unpersisted players: a negative id for this session).
pub fn character_of(e: Entity, st: &Student) -> i64 {
    st.ids.map_or(-((e.to_bits() & i64::MAX as u64) as i64), |i| i.1)
}

type Body<'a> = (
    Entity,
    &'a PlayerName,
    &'a ServerPlayer,
    &'a mut Student,
    &'a Position,
    Option<&'a crate::conduct::DarkFlag>,
    Option<&'a mut crate::quests::Quester>,
    Option<&'a mut PrefectHints>,
);

/// Requests, the Dark strip, picks, duty (spots and pay), and badges (titles and the guide's line).
pub fn tick(
    mut commands: Commands,
    (time, clock, settings, data): (Res<Time<Real>>, Res<crate::clock::GameClock>, Res<SchoolSettings>, Res<SchoolData>),
    (store, saved_dark): (Option<Res<Store>>, Option<Res<crate::conduct::SavedDark>>),
    mut pf: ResMut<Prefects>,
    mut curfew: ResMut<Curfew>,
    mut ledger: ResMut<HouseLedger>,
    spatial: SpatialQuery,
    characters: Query<Entity, With<Character>>,
    mut players: Query<Body>,
    mut tx: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let now_s = time.elapsed_secs();
    let unix = now();
    let (term, week) = (term_of(unix), utc_week(unix));
    let hhmm = clock.hhmm();
    let active = in_window(settings.curfew.0, settings.curfew.1, hhmm);
    let night = night_of(clock.days, hhmm, settings.curfew);
    let store = store.as_deref();
    for (link, line) in std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner())) {
        if let Some(e) = players.iter().find(|p| p.2.link == link).map(|p| p.0) {
            pf.requests.push((e, line));
        }
    }
    let pf = &mut *pf;
    if !enabled() {
        for (e, _) in std::mem::take(&mut pf.requests) {
            if let Ok(p) = players.get(e) {
                event(&mut tx, p.2.link, SchoolEventKind::Info, "There are no prefects on this server", 0);
            }
        }
        curfew.on_duty.clear();
        return;
    }
    if pf.term != term {
        pf.term = term;
        pf.shifts.clear();
        pf.drawn.clear();
    }
    // The shift ends with the curfew (or a new night).
    let ended: Vec<i64> = pf.shifts.iter().filter(|(_, s)| !active || s.night != night).map(|(c, _)| *c).collect();
    for c in ended {
        if pf.shifts.remove(&c).is_some_and(|s| s.on)
            && let Some(p) = players.iter().find(|p| character_of(p.0, p.3) == c)
        {
            event(&mut tx, p.2.link, SchoolEventKind::Info, "Curfew is over: so is your patrol", 0);
        }
    }
    pf.drawn.retain(|_, d| d.0 == night);
    let roster = pf.rosters.get(&term).cloned().unwrap_or_default();
    // --- Requests ---
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    let los = |a: Vec3, b: Vec3| -> bool {
        let d = b - a;
        match Dir3::new(d) {
            Ok(dir) => spatial.cast_ray(a, dir, d.length() - 0.3, false, &filter).is_none(),
            Err(_) => true,
        }
    };
    for (e, line) in std::mem::take(&mut pf.requests) {
        let Some(req) = parse(&line) else { continue };
        let Ok((_, name, sp, st, pos, ..)) = players.get(e) else { continue };
        let (me, link, my_name) = (character_of(e, st), sp.link, name.0.clone());
        let say = |tx: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>, text: String| event(tx, link, SchoolEventKind::Info, text, 0);
        match req {
            Req::Help => say(&mut tx, format!("Prefects: {USAGE}")),
            Req::Status => {
                let next = pf.roster(term + 1).is_some_and(|r| r.stood(me));
                let text = match (roster.holds(me), pf.shifts.get(&me).filter(|s| s.on)) {
                    (true, Some(s)) => format!("On duty: {} of {} patrol spots, {} of {} reports", s.spots.len().min(PAY_SPOTS.get() as usize), PAY_SPOTS.get(), s.reports, REPORTS_PER_SHIFT.get()),
                    (true, None) => format!("You are a {} prefect this term", house_name(st.house)),
                    _ if roster.was_stripped(me) => "You lost your prefect's badge this term".to_owned(),
                    _ if next => "You stand for next term's prefects".to_owned(),
                    _ => format!("Prefects: {USAGE}"),
                };
                say(&mut tx, text);
            }
            Req::Stand => {
                if !st.loaded {
                    say(&mut tx, "Your record is still loading".into());
                } else if !year_ok(st.year) {
                    say(&mut tx, format!("Prefects are Year {}-{} students", YEAR_MIN.get(), YEAR_MAX.get()));
                } else if pf.roster(term + 1).is_some_and(|r| r.stood(me)) {
                    say(&mut tx, "You already stand for prefect".into());
                } else {
                    let s = Stand { character: me, name: my_name.clone(), house: st.house, year: st.year };
                    // Next term's pick, and any place that opens this term.
                    pf.change(store, term + 1, Change::Stand(s.clone()));
                    if !roster.holds(me) {
                        pf.change(store, term, Change::Stand(s));
                    }
                    pf.next_fill = 0.0;
                    info!("school: {my_name} stands for {} prefect", house_name(st.house));
                    say(&mut tx, "You stand for prefect. Places go by last term's house points".into());
                }
            }
            Req::Duty => {
                if !roster.holds(me) {
                    say(&mut tx, "Only this term's prefects patrol (/prefect stand)".into());
                } else if !year_ok(st.year) {
                    say(&mut tx, format!("Prefects are Year {}-{} students", YEAR_MIN.get(), YEAR_MAX.get()));
                } else if !active {
                    say(&mut tx, format!("Prefect duty is during curfew ({}-{})", hhmm_label(settings.curfew.0), hhmm_label(settings.curfew.1)));
                } else {
                    let s = pf.shifts.entry(me).or_insert_with(|| Shift { night, ..default() });
                    s.on = !s.on;
                    let text = if s.on {
                        format!("On duty: walk {} patrol spots. /prefect report <name> sends for help", PAY_SPOTS.get())
                    } else {
                        "Off duty: the curfew applies to you again".to_owned()
                    };
                    info!("school: {my_name} is {} prefect duty", if s.on { "on" } else { "off" });
                    say(&mut tx, text);
                }
            }
            Req::Report(who) => {
                let Some(shift) = pf.shifts.get(&me).filter(|s| s.on && s.night == night && roster.holds(me)).cloned() else {
                    say(&mut tx, "Go on duty first: /prefect duty".into());
                    continue;
                };
                let Some((te, tname, tpos, tst)) = players.iter().find(|p| p.1.0.eq_ignore_ascii_case(&who)).map(|p| (p.0, p.1.0.clone(), p.4.0, character_of(p.0, p.3))) else {
                    say(&mut tx, format!("No student called {who} is here"));
                    continue;
                };
                if te == e {
                    say(&mut tx, "You can't report yourself".into());
                    continue;
                }
                let (a, b) = (pos.0 + Vec3::Y * 0.4, tpos + Vec3::Y * 0.4);
                let out = curfew.out_now.get(&te).copied();
                let sight = Sighting {
                    dist: a.distance(b),
                    los: los(a, b),
                    out_of_bounds: out.is_some(),
                    disillusioned: out.is_some_and(|o| o.1),
                    student_tonight: pf.drawn.get(&tst).map_or(0, |d| d.1),
                    shift: shift.reports,
                };
                match gate(&sight) {
                    Err(r) => {
                        info!("school: prefect {my_name}'s report of {tname} refused: {r:?} ({:.1} m, los {}, out {}, hidden {})", sight.dist, sight.los, sight.out_of_bounds, sight.disillusioned);
                        say(&mut tx, r.text(&tname));
                    }
                    Ok(()) => {
                        if let Some(s) = pf.shifts.get_mut(&me) {
                            s.reports += 1;
                        }
                        pf.drawn.entry(tst).or_insert((night, 0)).1 += 1;
                        pf.reports += 1;
                        curfew.reports.push(super::curfew::PrefectReport { student: te, by: my_name.clone() });
                        info!("school: prefect {my_name} reports {tname} ({:.1} m; {} of {} this shift)", sight.dist, shift.reports + 1, REPORTS_PER_SHIFT.get());
                        say(&mut tx, format!("You report {tname}: help is on its way"));
                    }
                }
            }
        }
    }
    // --- Dark: the badge is lost for the term ---
    let mut dark: HashSet<i64> = saved_dark.as_deref().map(|s| s.by_character.iter().filter(|(_, u)| **u > unix).map(|(c, _)| *c).collect()).unwrap_or_default();
    for (e, _, _, st, _, flag, ..) in players.iter() {
        if flag.is_some_and(|d| d.until > unix) {
            dark.insert(character_of(e, st));
        }
    }
    let lost: Vec<Badge> = roster.prefects.iter().filter(|b| dark.contains(&b.character)).cloned().collect();
    for b in lost {
        pf.change(store, term, Change::Strip(b.character));
        pf.shifts.remove(&b.character);
        crate::prophet::note_prefect_stripped(&b.name);
        warn!("school: prefect {} ({}) is marked Dark and loses the badge for term {term}", b.name, house_name(b.house));
        if let Some(p) = players.iter().find(|p| character_of(p.0, p.3) == b.character) {
            event(&mut tx, p.2.link, SchoolEventKind::Announcement, "Marked Dark: you lose your prefect's badge for the term", 0);
        }
    }
    // --- Open places: filled from the stands ---
    if pf.loaded && !pf.filling && now_s >= pf.next_fill {
        pf.next_fill = now_s + 10.0;
        let mut members = [0i64; 4];
        if ledger.standings.term == term {
            for r in &ledger.standings.rows {
                members[r.house as usize] = r.members as i64;
            }
        }
        let current = pf.rosters.get(&term).cloned().unwrap_or_default();
        let mut probe = current.clone();
        if store.is_some() {
            // Only stored stands are picked through the store.
            probe.stands.retain(|s| s.character > 0);
        }
        if !fill(&mut probe, &HashMap::new(), members, &dark).is_empty() {
            match store {
                Some(s) => {
                    pf.filling = true;
                    let ids: Vec<i64> = current.stands.iter().map(|s| s.character).filter(|c| *c > 0).collect();
                    let k = key(term);
                    let rx = s.call(move |r| {
                        let points: HashMap<i64, i64> = r.term_points(term - 1, &ids)?.into_iter().collect();
                        let ch = Change::Fill { points, members, dark: dark.clone() };
                        r.update_world_state(&k, &mut |v| apply_json(v, &ch), now()).map(|v| (k.clone(), v))
                    });
                    pf.writes.push((true, Mutex::new(rx)));
                }
                None => {
                    for b in fill(pf.rosters.entry(term).or_default(), &HashMap::new(), members, &dark) {
                        info!("school: {} is a {} prefect for term {term}", b.name, house_name(b.house));
                    }
                }
            }
        }
    }
    // --- Duty: who is on it, the patrol spots, the night's pay ---
    let roster = pf.rosters.get(&term).cloned().unwrap_or_default();
    curfew.on_duty.clear();
    for (e, name, sp, mut st, pos, ..) in players.iter_mut() {
        let me = character_of(e, &st);
        let Some(shift) = pf.shifts.get_mut(&me).filter(|s| s.on && s.night == night) else { continue };
        if !roster.holds(me) {
            shift.on = false;
            continue;
        }
        curfew.on_duty.insert(e);
        let f = feet(pos);
        for &i in &data.patrol_spots {
            let Some(p) = data.places.get(i) else { continue };
            let near = p.feet.with_y(0.0).distance(f.with_y(0.0)) <= SPOT_M.get() && (p.feet.y - f.y).abs() < 3.0;
            if shift.spots.contains(&i) || !(near || p.vol.is_some_and(|v| v.contains(f, 0.0))) {
                continue;
            }
            shift.spots.push(i);
            let n = shift.spots.len();
            if n <= PAY_SPOTS.get() as usize {
                info!("school: prefect {} reached patrol spot {} ({n} of {})", name.0, p.id, PAY_SPOTS.get());
                event(&mut tx, sp.link, SchoolEventKind::Info, format!("Patrol spot {n} of {}", PAY_SPOTS.get()), 0);
            }
        }
        if shift.paid || shift.spots.len() < PAY_SPOTS.get() as usize {
            continue;
        }
        shift.paid = true;
        let Some(mut b) = roster.badge(me).cloned() else { continue };
        let hp = pay(&mut b, night, week);
        let already = roster.badge(me).is_some_and(|b| b.nights.contains(&night));
        let ch = Change::Pay { character: me, night, week };
        let changed = ch.apply(pf.rosters.entry(term).or_default());
        if changed && !ch.session_only() && let Some(s) = store {
            let k = key(term);
            let rx = s.call(move |r| r.update_world_state(&k, &mut |v| apply_json(v, &ch), now()).map(|v| (k.clone(), v)));
            pf.writes.push((false, Mutex::new(rx)));
        }
        if already {
            continue;
        }
        if hp > 0 {
            let op = ledger.award(&mut st, hp, "prefect duty", "prefect", format!("prefect:{me}:{term}:{night}"));
            commit(store, &st, None, vec![op]);
            pf.paid += 1;
            info!("school: prefect {} walked {} patrol spots: {hp:+} house points to {} (night {night}, {} this week)", name.0, PAY_SPOTS.get(), house_name(st.house), b.week_hp);
            event(&mut tx, sp.link, SchoolEventKind::HousePoints, format!("{hp:+} points to {}: a night's patrol", house_name(st.house)), hp);
        } else {
            info!("school: prefect {} walked {} patrol spots; this week's {} prefect points are spent", name.0, PAY_SPOTS.get(), PAY_WEEK_CAP.get());
            event(&mut tx, sp.link, SchoolEventKind::Info, "Patrol done. This week's prefect points are spent", 0);
        }
    }
    // --- Badges: the title, the greeting and the guide's line (once a second) ---
    if now_s < pf.next_badges {
        return;
    }
    pf.next_badges = now_s + 1.0;
    let next = pf.rosters.get(&(term + 1)).cloned().unwrap_or_default();
    for (e, _, sp, mut st, pos, _, qs, hints) in players.iter_mut() {
        let me = character_of(e, &st);
        let holds = roster.holds(me);
        let has = st.titles.iter().any(|t| t == TITLE);
        if holds && !has {
            st.titles.push(TITLE.to_owned());
            st.dirty = true;
        } else if !holds && has {
            st.titles.retain(|t| t != TITLE);
            st.dirty = true;
        }
        if let Some(mut q) = qs.filter(|q| q.loaded) {
            let wearing = q.book.title.as_deref() == Some(TITLE);
            if holds && q.book.title.is_none() && pf.worn.insert((term, e)) {
                q.wear_role_title(TITLE, true);
            } else if !holds && wearing {
                q.wear_role_title(TITLE, false);
            }
        }
        if holds && pf.told.insert((term, me)) {
            event(&mut tx, sp.link, SchoolEventKind::Announcement, format!("You are a {} prefect this term: /prefect duty after curfew", house_name(st.house)), 0);
        }
        let shift = pf.shifts.get(&me).filter(|s| s.night == night);
        let f = feet(pos);
        let next_spot = shift.and_then(|s| data.patrol_spots.iter().filter(|i| !s.spots.contains(i)).filter_map(|&i| data.places.get(i)).map(|p| p.feet).min_by(|a, b| a.distance(f).total_cmp(&b.distance(f))));
        let can_stand = st.loaded && year_ok(st.year) && !next.stood(me) && !roster.was_stripped(me);
        let want: Vec<Suggestion> = hint(can_stand, holds, active, shift, next_spot).into_iter().collect();
        match hints {
            Some(mut h) => {
                if h.0 != want {
                    h.0 = want;
                }
            }
            None => {
                commands.entity(e).try_insert(PrefectHints(want));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stand(c: i64, house: House, year: u8) -> Stand {
        Stand { character: c, name: format!("S{c}"), house, year }
    }

    #[test]
    fn who_may_stand() {
        assert!(!year_ok(4));
        assert!(year_ok(5) && year_ok(6) && year_ok(7));
        assert!(!year_ok(8), "graduates don't serve");
        assert_eq!(places(0), 1);
        assert_eq!(places(39), 1);
        assert_eq!(places(40), 2, "two once a house has 40 term-active members");
        assert_eq!(parse("/prefect"), Some(Req::Status));
        assert_eq!(parse("/prefect stand"), Some(Req::Stand));
        assert_eq!(parse("/Prefect DUTY"), Some(Req::Duty));
        assert_eq!(parse("/prefect report Ada Lovelace"), Some(Req::Report("Ada Lovelace".into())));
        assert_eq!(parse("/prefect report"), Some(Req::Help));
        assert_eq!(parse("/prefect catch Ada"), Some(Req::Help), "report-only: there is no catch");
        assert_eq!(parse("/prefects"), None);
        assert_eq!(parse("/fund 5"), None);
        assert_eq!(night_of(3, 2335, (2230, 600)), 3);
        assert_eq!(night_of(4, 130, (2230, 600)), 3, "after midnight: still the evening's night");
        assert_eq!(night_of(4, 1200, (2230, 600)), 4);
    }

    #[test]
    fn the_pick_goes_by_last_terms_points() {
        let mut r = Roster { stands: vec![
            stand(1, House::Gryffindor, 5),
            stand(2, House::Gryffindor, 6),
            stand(3, House::Gryffindor, 4),
            stand(4, House::Slytherin, 7),
            stand(5, House::Gryffindor, 7),
            stand(6, House::Ravenclaw, 6),
        ], ..default() };
        let points: HashMap<i64, i64> = [(1, 40), (2, 90), (3, 500), (4, 10), (5, 90), (6, 0)].into_iter().collect();
        let dark: HashSet<i64> = [6].into_iter().collect();
        let new = fill(&mut r, &points, [3, 0, 0, 0], &dark);
        let ids: Vec<i64> = new.iter().map(|b| b.character).collect();
        // Gryffindor: one place; the Year 4 has most points but can't serve; 2 and 5 tie at 90, the earlier stand wins.
        // Slytherin: its only stand. Ravenclaw: its only stand is Dark. Hufflepuff: nobody stood.
        assert_eq!(ids, vec![2, 4]);
        assert_eq!(r.badge(2).map(|b| b.points), Some(90));
        assert!(fill(&mut r, &points, [3, 0, 0, 0], &dark).is_empty(), "full: nothing more");
        // Gryffindor grows to 40 term-active members: a second place, the next best.
        let more = fill(&mut r, &points, [40, 0, 0, 0], &dark);
        assert_eq!(more.iter().map(|b| b.character).collect::<Vec<_>>(), vec![5]);
        // A badge lost to Dark opens the place again, but never for the same student this term.
        assert!(strip(&mut r, 2).is_some());
        assert!(!r.holds(2) && r.was_stripped(2));
        let refill = fill(&mut r, &points, [40, 0, 0, 0], &HashSet::new());
        assert_eq!(refill.iter().map(|b| b.character).collect::<Vec<_>>(), vec![1, 6], "the next Gryffindor; Ravenclaw's stand is no longer Dark");
        assert!(fill(&mut r, &points, [40, 0, 0, 0], &HashSet::new()).is_empty());
        // The roster survives as JSON, and an empty row reads as an empty roster.
        let v = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Roster>(&v).unwrap(), r);
        assert_eq!(parse_roster(Some("{}")), Roster::default());
    }

    #[test]
    fn a_report_needs_sight_range_and_someone_out_of_bed() {
        let ok = Sighting { dist: 6.0, los: true, out_of_bounds: true, disillusioned: false, student_tonight: 0, shift: 0 };
        assert_eq!(gate(&ok), Ok(()));
        assert_eq!(gate(&Sighting { dist: REPORT_M.get() + 0.1, ..ok }), Err(Refusal::TooFar));
        assert_eq!(gate(&Sighting { dist: REPORT_M.get(), ..ok }), Ok(()), "10 m is in range");
        assert_eq!(gate(&Sighting { los: false, ..ok }), Err(Refusal::Unseen));
        assert_eq!(gate(&Sighting { disillusioned: true, ..ok }), Err(Refusal::Unseen));
        assert_eq!(Refusal::Unseen.text("Ada"), "You can't see Ada from here", "a hidden student isn't revealed");
        assert_eq!(gate(&Sighting { out_of_bounds: false, ..ok }), Err(Refusal::NotOutOfBounds));
        assert_eq!(gate(&Sighting { student_tonight: 1, ..ok }), Err(Refusal::StudentDone), "once per student per night");
        assert_eq!(gate(&Sighting { shift: 4, ..ok }), Ok(()));
        assert_eq!(gate(&Sighting { shift: 5, ..ok }), Err(Refusal::ShiftDone), "5 a shift");
    }

    #[test]
    fn a_night_pays_once_within_the_weekly_cap() {
        let mut b = Badge { character: 1, name: "Ada".into(), house: House::Hufflepuff, points: 0, nights: vec![], week: 0, week_hp: 0 };
        assert_eq!(pay(&mut b, 10, 100), 5);
        assert_eq!(pay(&mut b, 10, 100), 0, "once a night");
        for n in 11..16 {
            assert_eq!(pay(&mut b, n, 100), 5);
        }
        assert_eq!(b.week_hp, 30);
        assert_eq!(pay(&mut b, 16, 100), 0, "30 a week at most");
        assert_eq!(pay(&mut b, 17, 101), 5, "a new week");
        for n in 18..40 {
            pay(&mut b, n, 101 + n);
        }
        assert_eq!(b.nights.len(), 16, "the last 16 nights are kept");
        // Through the roster: the same night isn't paid twice, and a stranger isn't paid at all.
        let mut r = Roster { prefects: vec![b.clone()], ..default() };
        let ch = Change::Pay { character: 1, night: 99, week: 500 };
        assert!(ch.apply(&mut r));
        assert!(!ch.apply(&mut r));
        assert!(!Change::Pay { character: 2, night: 99, week: 500 }.apply(&mut r));
        // Stands are once each; an appointment clears a strip.
        let s = stand(3, House::Ravenclaw, 6);
        assert!(Change::Stand(s.clone()).apply(&mut r));
        assert!(!Change::Stand(s.clone()).apply(&mut r));
        r.stripped.push(Badge { character: 3, name: "S3".into(), house: House::Ravenclaw, points: 0, nights: vec![], week: 0, week_hp: 0 });
        assert!(Change::Appoint(s).apply(&mut r));
        assert!(r.holds(3) && !r.was_stripped(3));
        assert!(Change::Strip(3).apply(&mut r) && !Change::Strip(3).apply(&mut r));
        assert_eq!(apply_json(None, &Change::Strip(3)), None, "no change, no write");
        assert!(Change::Strip(-7).session_only() && !Change::Strip(7).session_only(), "unpersisted players are never stored");
    }

    #[test]
    fn the_guide_line() {
        assert!(hint(true, false, false, None, None).is_some_and(|s| s.text.contains("/prefect stand")));
        assert_eq!(hint(false, false, true, None, None), None);
        assert!(hint(true, true, false, None, None).is_none(), "a prefect by day: nothing to do");
        assert!(hint(false, true, true, None, None).is_some_and(|s| s.text.contains("/prefect duty")));
        let s = Shift { night: 1, on: true, spots: vec![4], reports: 0, paid: false };
        let h = hint(false, true, true, Some(&s), Some(Vec3::ONE)).unwrap();
        assert_eq!((h.text.as_str(), h.at), ("Patrol spot 2 of 3", Some(Vec3::ONE)));
        assert!(hint(false, true, true, Some(&Shift { paid: true, ..s }), None).is_none());
    }

    /// The new systems initialise in a World (their queries overlap: `Student`, `Quester`, `PrefectHints`).
    #[test]
    fn prefect_systems_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(tick);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(console);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(load);
        s.initialize(&mut w);
    }

    /// The roster round-trips through a real store: changes land under the key's lock, the last term's points
    /// rank the pick, and the row is shared (realm '').
    #[test]
    fn the_roster_lives_in_the_store() {
        use crate::store::Repo;
        let mut r = crate::store::sqlite::SqliteRepo::memory().unwrap();
        let a = r.create_account("pf_acct", "h", 1).unwrap().unwrap();
        let ada = r.save_character(a.id, "Ada", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
        let bea = r.save_character(a.id, "Bea", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
        let t = 7;
        let hp = |n: i32, k: &str| crate::store::school::SchoolOp::HousePoints { house: "Gryffindor".into(), term: t - 1, week: 1, delta: n, counted: n, reason: "test".into(), reference: "t".into(), idem: k.into() };
        r.commit_school(a.id, ada, None, &[crate::store::school::SchoolOp::Ensure { house: "Gryffindor".into() }, hp(20, "a")], 2).unwrap();
        r.commit_school(a.id, bea, None, &[crate::store::school::SchoolOp::Ensure { house: "Gryffindor".into() }, hp(60, "b")], 2).unwrap();
        let k = key(t);
        for c in [(ada, "Ada"), (bea, "Bea")] {
            let ch = Change::Stand(Stand { character: c.0, name: c.1.into(), house: House::Gryffindor, year: 5 });
            r.update_world_state(&k, &mut |v| apply_json(v, &ch), 3).unwrap();
        }
        let points: HashMap<i64, i64> = r.term_points(t - 1, &[ada, bea]).unwrap().into_iter().collect();
        assert_eq!((points[&ada], points[&bea]), (20, 60));
        let ch = Change::Fill { points, members: [2, 0, 0, 0], dark: HashSet::new() };
        let stored = r.update_world_state(&k, &mut |v| apply_json(v, &ch), 4).unwrap();
        let roster = parse_roster(stored.as_deref());
        assert_eq!(roster.prefects.iter().map(|b| b.character).collect::<Vec<_>>(), vec![bea], "most points last term");
        // No change: nothing written, the stored value comes back.
        assert_eq!(r.update_world_state(&k, &mut |v| apply_json(v, &ch), 5).unwrap(), stored);
        assert!(r.world_state().unwrap().iter().any(|(key, v)| *key == k && Some(v) == stored.as_ref()));
        assert!(!crate::store::realm::local_key(&k), "school-wide: every realm shares the roster");
    }
}
