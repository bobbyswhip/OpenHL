// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! NPC scheduling as a plugin (docs/design/plugins.md §18.3, the pilot): HL's own timetable, read
//! from the player's game data through `gamedb-query`, decides who is where doing what on the
//! server's game clock. The server's NPC runtime (bodies, walking, stations, seats, crowds) moves
//! them; this plugin only sends assignments (`assign-npcs`), and only the ones that changed.
//!
//! It is a straight port of `population::Population::load` + `resolve` (as of 2026-10-30: students'
//! free time at HL's student seat-filler places in staggered blocks, staggered bedtimes and evenings,
//! weekend Hogsmeade visits), so with `npc.native_scheduler = false` the castle runs exactly as
//! before; `crates/server/src/plugins/mod.rs::schedules_plugin_parity` checks a whole week minute by
//! minute. The tunables are the server's own properties (`npc.wake`, `npc.bedtime`,
//! `npc.free_block_mins`, `npc.bed_stagger_mins`, `npc.village_share`), read through
//! `get-property`. The server's rain (which sends free time indoors) is not a property: the plugin
//! schedules as if it were dry. Owners customise it in `config.toml` (club share, per-character
//! overrides, and `wake` / `bedtime` to override the properties) without touching the server.
//!
//! Only the public API is used: `gamedb-query`, `npcs`, `assign-npcs`, `now`, events.

use std::collections::{BTreeMap, HashMap};

use openhl_plugin_sdk::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(default)]
struct Config {
    /// Students are in bed (absent) before this (HHMM); unset = the server's `npc.wake`...
    wake: Option<u16>,
    /// ...and after this (HHMM); unset = `npc.bedtime`.
    bedtime: Option<u16>,
    /// One in this many students joins each club / excursion.
    club_share: u64,
    /// HL's student places, staggered blocks and bedtimes (the server's default); `false` = the
    /// 2026-10-07 pool (any castle FreeTime / Mingle place, re-drawn each game hour, one bedtime),
    /// like the server's `OPENHL_NPC_HL_FREETIME=0`.
    hl_freetime: bool,
    /// Per-character rows that win over HL's timetable.
    #[serde(rename = "override")]
    overrides: Vec<OverrideCfg>,
}

impl Default for Config {
    fn default() -> Self {
        Config { wake: None, bedtime: None, club_share: 5, hl_freetime: true, overrides: vec![] }
    }
}

/// A numeric server property (the server's own tunables), else `default`.
fn prop(key: &str, default: f64) -> f64 {
    match host::get_property(key) {
        Some(PropValue::I(i)) => i as f64,
        Some(PropValue::F(f)) => f,
        _ => default,
    }
}

/// The tunables the server's scheduler reads, as of now.
#[derive(Clone, Copy)]
struct Tune {
    wake: u16,
    bedtime: u16,
    free_block: u16,
    stagger: u16,
    village_share: f32,
}

impl Tune {
    fn read(cfg: &Config) -> Tune {
        Tune {
            wake: cfg.wake.unwrap_or(prop("npc.wake", 700.0) as u16),
            bedtime: cfg.bedtime.unwrap_or(prop("npc.bedtime", 2130.0) as u16),
            free_block: prop("npc.free_block_mins", 120.0) as u16,
            stagger: prop("npc.bed_stagger_mins", 45.0) as u16,
            village_share: prop("npc.village_share", 0.2) as f32,
        }
    }
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct OverrideCfg {
    character: String,
    /// "Sun".."Sat"; empty = every day.
    days: Vec<String>,
    from: u16,
    to: u16,
    location: String,
    activity: String,
    /// "Class" | "Meal" | "Club" | "Sleep" | anything else = free time.
    kind: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Class,
    Meal,
    Club,
    Sleep,
    Free,
}

impl Act {
    fn from_type(t: &str) -> Act {
        match t {
            "Class" => Act::Class,
            "Meal" => Act::Meal,
            "Club" | "Excursion" => Act::Club,
            "Sleep" => Act::Sleep,
            _ => Act::Free,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Act::Class => "Class",
            Act::Meal => "Meal",
            Act::Club => "Club",
            Act::Sleep => "Sleep",
            Act::Free => "Free",
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    start: u16,
    end: u16,
    days: u8,
    priority: i32,
    loc: String,
    activity: String,
    act: Act,
}

fn window(start: u16, end: u16, now: u16) -> bool {
    if start <= end { start <= now && now < end } else { now >= start || now < end }
}

impl Entry {
    fn active(&self, day: u8, now: u16) -> bool {
        self.days & (1 << day) != 0 && window(self.start, self.end, now)
    }
    fn span(&self) -> u16 {
        if self.start <= self.end { self.end - self.start } else { 2400 - self.start + self.end }
    }
}

fn add_min(hhmm: u16, m: u16) -> u16 {
    let t = (hhmm / 100 * 60 + hhmm % 100 + m) % 1440;
    t / 60 * 100 + t % 60
}

fn sub_min(hhmm: u16, m: u16) -> u16 {
    add_min(hhmm, 1440 - (m % 1440))
}

fn hhmm_min(t: u16) -> u16 {
    (t / 100) * 60 + t % 100
}

fn unit64(h: u64) -> f64 {
    ((h >> 11) as f64 + 0.5) / (1u64 << 53) as f64
}

/// (bedtime, wake) of a student (clique key): staggered over `npc.bed_stagger_mins`.
fn bed_wake(t: &Tune, key: u64) -> (u16, u16) {
    let spread = t.stagger as u64 + 1;
    (sub_min(t.bedtime, (mix(key, 43) % spread) as u16), add_min(t.wake, (mix(key, 47) % spread) as u16))
}

/// A clique's evening in the common room: arriving 19:40-20:15, off to bed at its bedtime.
fn evening(t: &Tune, key: u64) -> (u16, u16) {
    let (start, _) = bed_wake(t, key);
    (add_min(1940, (mix(key, 41) % 36) as u16), start)
}

/// The house places (common rooms, house tables) only a house's own students use (the server's
/// `area_of` "CommonRooms" / "GreatHall").
fn own_house_area(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    if !l.starts_with("hog_") {
        return false;
    }
    let has = |k: &[&str]| k.iter().any(|k| l.contains(k));
    has(&["greathall"]) || has(&["commonroom", "dormlobby", "slytherin_cmn", "hufflepuffbasement", "gryffindortower", "slytherindungeonentry"])
}

/// One of HL's student seat-filler places (free time), as the server reads them.
struct FreeSpot {
    loc: String,
    start: u16,
    end: u16,
    weight: f32,
    house: Option<usize>,
    village: bool,
}

fn mix(a: u64, b: u64) -> u64 {
    let mut x = a ^ b.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn hash(s: &str, salt: u64) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325 ^ salt, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

const HOUSES: [&str; 4] = ["Gryffindor", "Hufflepuff", "Ravenclaw", "Slytherin"];

// --- The canon curriculum (a port of `shared::school` + `school::data::canonize`). ---

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Subject {
    Arithmancy = 1,
    Astronomy,
    Beasts,
    Charms,
    Dada,
    Divination,
    Flying,
    Herbology,
    History,
    Potions,
    Transfiguration,
}

const ALL_SUBJECTS: [Subject; 11] = [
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
const CORE: [Subject; 7] = [Subject::Charms, Subject::Transfiguration, Subject::Potions, Subject::Dada, Subject::Herbology, Subject::History, Subject::Astronomy];
const ELECTIVES: [Subject; 3] = [Subject::Arithmancy, Subject::Beasts, Subject::Divination];

impl Subject {
    fn key(self) -> &'static str {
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
    fn name(self) -> &'static str {
        match self {
            Subject::Dada => "Defence (DADA)",
            Subject::History => "History of Magic",
            Subject::Beasts => "Care of Magical Creatures",
            s => s.key(),
        }
    }
    fn from_activity(id: &str) -> Option<(Subject, u8)> {
        let (subj, year) = id.split_once("ClassYear")?;
        let year: u8 = year.parse().ok()?;
        (1..=7).contains(&year).then_some(())?;
        ALL_SUBJECTS.into_iter().find(|x| x.key().eq_ignore_ascii_case(subj) || x.name().eq_ignore_ascii_case(subj)).map(|s| (s, year))
    }
}

fn canon_subjects(year: u8) -> (Vec<Subject>, Vec<Subject>) {
    let mut core = CORE.to_vec();
    match year {
        1 => {
            core.push(Subject::Flying);
            (core, vec![])
        }
        2 => (core, vec![]),
        _ => (core, ELECTIVES.to_vec()),
    }
}

#[derive(Clone, Debug)]
struct ClassDef {
    activity: String,
    subject: Subject,
    year: u8,
    start: u16,
    end: u16,
    days: u8,
    place: usize,
}

struct CanonClass {
    activity: String,
    year: u8,
    start: u16,
    end: u16,
    days: u8,
    location: String,
}

fn canon_rows(raw: &[(String, u16, u16, u8, String)]) -> Vec<CanonClass> {
    let mut locs: Vec<String> = vec![];
    let rows: Vec<ClassDef> = raw
        .iter()
        .filter_map(|(id, start, end, days, loc)| {
            let (subject, year) = Subject::from_activity(id)?;
            let place = locs.iter().position(|l| l == loc).unwrap_or_else(|| {
                locs.push(loc.clone());
                locs.len() - 1
            });
            Some(ClassDef { activity: id.clone(), subject, year, start: *start, end: *end, days: *days, place })
        })
        .collect();
    let room_of = |s: Subject| rows.iter().find(|r| r.subject == s).map(|r| r.place);
    let mut out: Vec<ClassDef> = vec![];
    for year in 1..=7u8 {
        let mut mine: Vec<&ClassDef> = rows.iter().filter(|r| r.year == year).collect();
        mine.sort_by_key(|r| (r.start, r.subject));
        let (core, electives) = canon_subjects(year);
        let mut kept: Vec<Subject> = vec![];
        let mut free: Vec<&ClassDef> = vec![];
        for r in &mine {
            if core.contains(&r.subject) && !kept.contains(&r.subject) {
                kept.push(r.subject);
                out.push((*r).clone());
            } else {
                free.push(r);
            }
        }
        let mut free = free.into_iter();
        let slot = |r: &ClassDef, s: Subject| -> Option<ClassDef> {
            Some(ClassDef { activity: format!("{}ClassYear{year}", s.key()), subject: s, year, start: r.start, end: r.end, days: r.days, place: room_of(s)? })
        };
        for s in core.iter().filter(|s| !kept.contains(s)) {
            match free.next() {
                Some(r) => out.extend(slot(r, *s)),
                None => {
                    if let Some(r) = mine.last() {
                        let start = add_min(r.end, 30);
                        out.extend(slot(&ClassDef { start, end: add_min(start, 30), ..(*r).clone() }, *s));
                    }
                }
            }
        }
        if !electives.is_empty()
            && let Some(r) = free.next().or(mine.last().copied())
        {
            for e in &electives {
                out.extend(slot(r, *e));
            }
        }
    }
    out.into_iter().map(|c| CanonClass { activity: c.activity, year: c.year, start: c.start, end: c.end, days: c.days, location: locs[c.place].clone() }).collect()
}

// --- Game DB access ---

fn get_s(v: Option<&PropValue>) -> Option<String> {
    match v? {
        PropValue::S(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty() && s != "None"),
        PropValue::I(i) => Some(i.to_string()),
        _ => None,
    }
}

fn get_f(v: Option<&PropValue>) -> Option<f64> {
    match v? {
        PropValue::I(i) => Some(*i as f64),
        PropValue::F(f) => Some(*f),
        PropValue::S(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn query(sql: &str) -> Result<Vec<Vec<PropValue>>, String> {
    host::gamedb_query(sql, &[]).map(|r| r.rows).map_err(|e| format!("{sql}: {e:?}"))
}

struct NpcDef {
    id: String,
    student: bool,
    entries: Vec<Entry>,
    friends: u64,
    house: usize,
    year: u8,
}

struct Timetable {
    npcs: Vec<NpcDef>,
    free_spots: Vec<String>,
    student_spots: Vec<FreeSpot>,
}

fn is_generic_prefect(id: &str) -> bool {
    id.starts_with("Generic") && id.contains("Prefect") && !id.contains('#')
}

fn kind_of_subtype(s: &str) -> &'static str {
    let l = s.to_ascii_lowercase();
    if l.contains("ghost") {
        "ghost"
    } else if l.contains("houseelf") {
        "houseelf"
    } else if l.contains("goblin") {
        "goblin"
    } else if l.contains("child") {
        "child"
    } else if l.contains("vendor") {
        "vendor"
    } else if l.contains("student") || l.contains("prefect") {
        "student"
    } else {
        "other"
    }
}

/// Builds every character's timetable (the port of `Population::load`'s schedule part).
fn load(cfg: &Config) -> Result<Timetable, String> {
    let tune = Tune::read(cfg);
    // Locations: ids only (the server knows where they are).
    // id → row index (the last row of an id wins, as in the server's index), so free-time spots
    // keep the server's order.
    let mut loc_ids: HashMap<String, usize> = HashMap::new();
    for (i, r) in query("SELECT LocationID FROM Locations")?.into_iter().enumerate() {
        if let Some(id) = get_s(r.first()) {
            loc_ids.insert(id, i);
        }
    }
    let has_loc = |l: &str| loc_ids.contains_key(l);
    struct ActDef {
        kind: String,
        start: u16,
        end: u16,
        loc: Option<String>,
        days: u8,
    }
    let mut acts: HashMap<String, ActDef> = HashMap::new();
    for r in query("SELECT ActivityID, ActivityTypeID, StartTime, EndTime, LocationID, Sunday, Monday, Tuesday, Wednesday, Thursday, Friday, Saturday FROM ActivityDefinition")? {
        let g = |i: usize| r.get(i);
        let Some(id) = get_s(g(0)) else { continue };
        let mut days = 0u8;
        for d in 0..7 {
            if get_f(g(5 + d)).unwrap_or(0.0) != 0.0 {
                days |= 1 << d;
            }
        }
        acts.insert(
            id,
            ActDef { kind: get_s(g(1)).unwrap_or_default(), start: get_f(g(2)).unwrap_or(0.0) as u16, end: get_f(g(3)).unwrap_or(2400.0) as u16, loc: get_s(g(4)), days: if days == 0 { 0x7f } else { days } },
        );
    }
    // Characters: (year, house, def, ghost).
    let mut npcs: Vec<(u8, usize, NpcDef, bool)> = vec![];
    let mut npc_ix: HashMap<String, usize> = HashMap::new();
    for r in query(
        "SELECT c.CharacterID, c.DEV_DisplayName, c.HouseID, c.Year, a.GenderID, r.SubtypeID FROM CharacterDefinition c \
         LEFT JOIN ActorDefinition a ON a.RegistryID = c.CharacterID LEFT JOIN Registry r ON r.RegistryID = c.CharacterID",
    )? {
        let g = |i: usize| r.get(i);
        let Some(id) = get_s(g(0)) else { continue };
        let year = get_f(g(3)).unwrap_or(0.0) as u8;
        let house = get_s(g(2)).and_then(|h| HOUSES.iter().position(|x| *x == h)).unwrap_or((hash(&id, 11) % 4) as usize);
        let subtype = get_s(g(5)).unwrap_or_default();
        // A school-year shopkeeper keeps the shop (the server's `is_student`).
        let student = (1..=7).contains(&year) && kind_of_subtype(&subtype) != "vendor";
        let ghost = id == "Peeves" || (!student && kind_of_subtype(&subtype) == "ghost");
        npc_ix.insert(id.clone(), npcs.len());
        npcs.push((year, house, NpcDef { id, student, entries: vec![], friends: 0, house, year: if student { year } else { 0 } }, ghost));
    }
    // Extra prefects for the curfew patrols (`school::data::prefect_clones`, PREFECT_EXTRA = 2).
    let mut extra = vec![];
    for (year, house, d, ghost) in npcs.iter().filter(|(_, _, d, _)| is_generic_prefect(&d.id)) {
        for k in 2..4 {
            extra.push((*year, *house, NpcDef { id: format!("{}#{k}", d.id), student: d.student, entries: vec![], friends: 0, house: *house, year: d.year }, *ghost));
        }
    }
    for e in extra {
        npc_ix.insert(e.2.id.clone(), npcs.len());
        npcs.push(e);
    }
    // Schedule rows: "Main" for everyone; ghosts also their house round (`M_ATL_01_*`).
    for r in query("SELECT CharacterID, ActivityID, Priority, OverrideLocationID, OverrideStartTime, OverrideEndTime, ScheduleKeys FROM Schedule_Overland")? {
        let g = |i: usize| r.get(i);
        let (Some(ch), Some(aid)) = (get_s(g(0)), get_s(g(1))) else { continue };
        let (Some(&n), Some(a)) = (npc_ix.get(&ch), acts.get(&aid)) else { continue };
        let keys = get_s(g(6)).unwrap_or_default();
        let ghost = npcs[n].3;
        if !keys.split(',').map(str::trim).any(|k| k == "Main" || (ghost && k.starts_with("M_ATL_01"))) {
            continue;
        }
        let (os, oe) = (get_f(g(4)).map(|x| x as i32), get_f(g(5)).map(|x| x as i32));
        let act = Act::from_type(&a.kind);
        let (start, end) = match (os, oe) {
            (Some(2400), Some(2400)) if act == Act::Sleep => (a.start, a.end),
            (Some(2400), Some(2400)) => continue,
            (Some(0), Some(2400)) | (None, None) => (a.start, a.end),
            (Some(s), Some(e)) if s >= 0 && e >= 0 => (s as u16, e as u16),
            _ => (a.start, a.end),
        };
        let loc = get_s(g(3)).or_else(|| a.loc.clone()).filter(|l| has_loc(l));
        let loc = match loc {
            Some(l) => l,
            None if act == Act::Sleep => String::new(),
            None => continue,
        };
        npcs[n].2.entries.push(Entry { start, end: if end == 0 { 2400 } else { end }, days: a.days, priority: get_f(g(2)).unwrap_or(0.0) as i32, loc, activity: aid, act });
    }
    // Classes by year.
    let mut classes: Vec<(&String, &ActDef)> = acts.iter().filter(|(_, a)| a.kind == "Class").filter(|(id, _)| id.rsplit_once("Year").and_then(|(_, y)| y.parse::<u8>().ok()).is_some()).collect();
    classes.sort_by(|a, b| a.0.cmp(b.0));
    let mut clubs: Vec<(&String, &ActDef, String)> = acts
        .iter()
        .filter(|(_, a)| (a.kind == "Club" || a.kind == "Excursion") && a.days != 0x7f && a.start >= 600)
        .filter_map(|(id, a)| {
            let l = a.loc.clone()?;
            has_loc(&l).then_some((id, a, l))
        })
        .collect();
    clubs.sort_by(|a, b| a.0.cmp(b.0));
    let canon = canon_rows(&classes.iter().filter_map(|(id, a)| Some(((*id).clone(), a.start, a.end, a.days, a.loc.clone()?))).collect::<Vec<_>>());
    let mut per_year: HashMap<(u8, usize), usize> = HashMap::new();
    for (year, house, _, _) in npcs.iter().filter(|(_, _, d, _)| d.student) {
        *per_year.entry((*year, *house)).or_default() += 1;
    }
    for (year, house, def, _) in npcs.iter_mut() {
        if !def.student {
            continue;
        }
        let hk = HOUSES[*house];
        let n = per_year.get(&(*year, *house)).copied().unwrap_or(1);
        let clique = hash(&def.id, 123) % (n / 3).max(1) as u64;
        def.friends = hash(&format!("{hk}-{year}-{clique}"), 55) | 1;
        let fg = def.friends;
        let mut slots: BTreeMap<(u16, u16), Vec<&CanonClass>> = BTreeMap::new();
        for c in canon.iter().filter(|c| c.year == *year) {
            slots.entry((c.start, c.end)).or_default().push(c);
        }
        for ((start, end), opts) in slots {
            let c = opts[(mix(fg, start as u64) % opts.len() as u64) as usize];
            if !has_loc(&c.location) {
                continue;
            }
            def.entries.push(Entry { start, end, days: c.days, priority: 100, loc: c.location.clone(), activity: c.activity.clone(), act: Act::Class });
        }
        let h = mix(fg, 99);
        let table = format!("HOG_GreatHall_{hk}");
        if has_loc(&table) {
            let b = add_min(720, (h % 90) as u16);
            def.entries.push(Entry { start: b, end: add_min(b, 45), days: 0x7f, priority: 60, loc: table.clone(), activity: "Breakfast".into(), act: Act::Meal });
            let d = add_min(1700, ((h >> 8) % 105) as u16);
            def.entries.push(Entry { start: d, end: add_min(d, 50), days: 0x7f, priority: 60, loc: table, activity: "Dinner".into(), act: Act::Meal });
        }
        let cr = format!("HOG_{hk}_CommonRoom");
        if has_loc(&cr) {
            let (start, end) = if cfg.hl_freetime { evening(&tune, fg) } else { (2000, tune.bedtime) };
            def.entries.push(Entry { start, end, days: 0x7f, priority: 40, loc: cr, activity: format!("{hk}_CommonRoom"), act: Act::Free });
        }
        for (id, a, loc) in &clubs {
            if mix(fg, hash(id, 5)).is_multiple_of(cfg.club_share.max(1)) {
                def.entries.push(Entry { start: a.start, end: a.end, days: a.days, priority: 70, loc: loc.clone(), activity: (*id).clone(), act: Act::Club });
            }
        }
    }
    let mut spots: Vec<(usize, String)> = acts
        .values()
        .filter(|a| a.kind == "FreeTime" || a.kind == "Mingle")
        .filter_map(|a| a.loc.clone())
        .filter(|l| l.starts_with("HOG_"))
        .filter_map(|l| Some((*loc_ids.get(&l)?, l)))
        .collect();
    spots.sort_unstable();
    spots.dedup();
    let free_spots: Vec<String> = spots.into_iter().map(|(_, l)| l).collect();
    // Students' free-time places: HL's own student seat-filler rows (castle; Hogsmeade for weekend
    // visits), at their hours, weighted by HL's head count, in the server's row order (the
    // rendezvous hash in `free_spot` is by position).
    let mut student_spots = vec![];
    for r in query("SELECT ScheduleKey, LocationID, StartTime, EndTime, SubtypeID, Count FROM SeatFillerSchedule")? {
        let g = |i: usize| r.get(i);
        let (Some(key), Some(loc), Some(subtype)) = (get_s(g(0)), get_s(g(1)), get_s(g(4))) else { continue };
        if !(loc.starts_with("HOG_") || loc.starts_with("HM_")) || key.ends_with("_INTRO") || !has_loc(&loc) {
            continue;
        }
        let count = get_f(g(5)).unwrap_or(1.0).clamp(0.0, 40.0) as u16;
        if count == 0 || kind_of_subtype(&subtype) != "student" || loc == "HOG_GreatHall" {
            continue;
        }
        let own = own_house_area(&loc);
        let house = own.then(|| HOUSES.iter().position(|h| loc.contains(h))).flatten();
        if own && house.is_none() {
            continue;
        }
        let (start, end) = (get_f(g(2)).unwrap_or(0.0) as u16, get_f(g(3)).unwrap_or(2400.0) as u16);
        student_spots.push(FreeSpot { village: loc.starts_with("HM_"), loc, start, end, weight: count.max(1) as f32, house });
    }
    let npcs = npcs.into_iter().map(|(_, _, d, _)| d).filter(|d| d.student || d.entries.iter().any(|e| e.act != Act::Sleep)).collect();
    Ok(Timetable { npcs, free_spots, student_spots })
}

/// Student `d`'s free-time place at (weekday, hhmm) (the server's `Population::free_spot`): one
/// of HL's student places open now, held for a block of `npc.free_block_mins` (each clique's blocks
/// offset by its key), picked by weighted rendezvous hashing (weight = HL's head count there).
/// House places only for their own house; at weekends a share of Year 3+ cliques spends a block in
/// Hogsmeade. Dry weather (see the module notes).
fn free_spot<'a>(t: &'a Timetable, tune: &Tune, d: &NpcDef, day: u8, now: u16) -> Option<&'a str> {
    let key = if d.friends != 0 { d.friends } else { hash(&d.id, 0) };
    let block = tune.free_block.max(15) as u64;
    let minute = hhmm_min(now) as u64 + mix(key, 71) % block;
    let seed = mix(key, ((day as u64) << 16) | (minute / block));
    let weekend = day == 0 || day == 6;
    let village = weekend && d.year >= 3 && (1000..1700).contains(&now) && unit64(mix(seed, 5)) < tune.village_share as f64;
    let pick = |village: bool| {
        t.student_spots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.village == village && window(s.start, s.end, now) && s.house.is_none_or(|h| h == d.house))
            .map(|(i, s)| (unit64(mix(seed, i as u64 + 1)).ln() / s.weight as f64, s.loc.as_str()))
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, loc)| loc)
    };
    if village && let Some(l) = pick(true) {
        return Some(l);
    }
    pick(false)
}

/// Where `d` should be at (weekday, hhmm): (location, activity, kind), or `None` = asleep.
fn resolve(t: &Timetable, cfg: &Config, tune: &Tune, d: &NpcDef, day: u8, now: u16) -> Option<(String, String, Act)> {
    let best = d.entries.iter().filter(|e| e.active(day, now)).max_by_key(|e| (e.priority, u16::MAX - e.span()));
    if let Some(e) = best {
        if e.act == Act::Sleep {
            return None;
        }
        return Some((e.loc.clone(), e.activity.clone(), e.act));
    }
    if d.student && cfg.hl_freetime {
        let key = if d.friends != 0 { d.friends } else { hash(&d.id, 0) };
        let (bed, wake) = bed_wake(tune, key);
        if window(wake, bed, now)
            && let Some(loc) = free_spot(t, tune, d, day, now)
        {
            return Some((loc.to_owned(), "FreeTime".into(), Act::Free));
        }
        return None;
    }
    if d.student && (tune.wake..tune.bedtime).contains(&now) && !t.free_spots.is_empty() {
        let key = if d.friends != 0 { d.friends } else { hash(&d.id, 0) };
        let i = (mix(key, (day as u64) << 8 | (now / 100) as u64) % t.free_spots.len() as u64) as usize;
        return Some((t.free_spots[i].clone(), "FreeTime".into(), Act::Free));
    }
    None
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Default)]
struct Schedules {
    cfg: Option<Config>,
    table: Option<Timetable>,
    last: HashMap<String, (Option<String>, String)>,
}

impl Schedules {
    fn tick(&mut self, weekday: u8, hhmm: u16) {
        let (Some(cfg), Some(t)) = (&self.cfg, &self.table) else { return };
        let tune = Tune::read(cfg);
        let mut batch = vec![];
        for d in &t.npcs {
            let mut a = resolve(t, cfg, &tune, d, weekday, hhmm);
            for o in cfg.overrides.iter().filter(|o| o.character == d.id) {
                let day_ok = o.days.is_empty() || o.days.iter().any(|x| x.eq_ignore_ascii_case(DAYS[weekday as usize % 7]));
                if day_ok && window(o.from, o.to, hhmm) {
                    a = Some((o.location.clone(), o.activity.clone(), Act::from_type(&o.kind)));
                }
            }
            let (loc, activity, kind) = match a {
                Some((l, act, k)) => (Some(l).filter(|l| !l.is_empty()), act, Some(k.name().to_owned())),
                None => (None, "Asleep".to_owned(), None),
            };
            if self.last.get(&d.id) == Some(&(loc.clone(), activity.clone())) {
                continue;
            }
            self.last.insert(d.id.clone(), (loc.clone(), activity.clone()));
            batch.push(host::Assignment { npc: d.id.clone(), location: loc, activity, station_pref: kind });
        }
        if !batch.is_empty()
            && let Err(e) = host::assign_npcs(&batch)
        {
            warn(&format!("assign-npcs: {e:?}"));
        }
    }
}

impl Plugin for Schedules {
    fn on_load(&mut self) -> Result<(), String> {
        let cfg = config::<Config>()?;
        let t = load(&cfg)?;
        info(&format!("timetable: {} characters, {} free-time spots, {} student places", t.npcs.len(), t.free_spots.len(), t.student_spots.len()));
        self.table = Some(t);
        self.cfg = Some(cfg);
        Ok(())
    }

    fn on_enable(&mut self) -> Result<(), String> {
        subscribe(EventKind::WorldMinute, Priority::Normal, false, None);
        subscribe(EventKind::WorldTimeSet, Priority::Normal, false, None);
        let c = host::now();
        self.tick(c.weekday, c.hhmm);
        if matches!(host::get_property("npc.native_scheduler"), Some(PropValue::B(true))) {
            info("npc.native_scheduler is true: the built-in scheduler still decides; set it to false to hand over");
        }
        Ok(())
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        match ev {
            Event::WorldMinute(m) | Event::WorldTimeSet(m) => self.tick(m.weekday, m.hhmm),
            _ => {}
        }
        Outcome::Pass
    }
}

export_plugin!(Schedules);
