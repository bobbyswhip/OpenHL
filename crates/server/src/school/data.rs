//! What the school runs on, read once from the player's `PhoenixGameData.sqlite`
//! (docs/design/progression.md §2.2, npc-schedules.md §1): HL's class timetable
//! (`<Subject>ClassYear<N>` activities), the locations and their oriented volumes (classrooms,
//! common rooms, the Hospital Wing, the Trophy Room, the Restricted Section), who teaches what
//! (each professor's `HOG_<Subject>Class<Name>` schedule row), the night watchers (HL's eight
//! `Generic<House>Prefect<Boy|Girl>` characters, the caretaker `GladwinMoon`, the professors)
//! and the castle spots their night patrols walk (HL's `FreeTime` / `Mingle` / `AuthPatrol`
//! castle locations).

use std::{collections::HashMap, path::Path};

use bevy::prelude::*;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use shared::{appearance::House, school::Subject};

/// A location's volume (HL `Locations.Volume*`): a box rotated about the vertical.
#[derive(Clone, Copy, Debug)]
pub struct Vol {
    pub center: Vec3,
    pub half: Vec2,
    pub half_y: f32,
    pub rot: f32,
}

impl Vol {
    pub fn contains(&self, p: Vec3, margin: f32) -> bool {
        let d = p - self.center;
        if d.y.abs() > self.half_y + 2.5 {
            return false;
        }
        let (s, c) = self.rot.sin_cos();
        let lx = d.x * c + d.z * s;
        let lz = -d.x * s + d.z * c;
        lx.abs() <= self.half.x + margin && lz.abs() <= self.half.y + margin
    }
    /// A point of the box floor at local fractions (-1..1, -1..1).
    pub fn local(&self, fx: f32, fz: f32, floor_y: f32) -> Vec3 {
        let (s, c) = self.rot.sin_cos();
        let (lx, lz) = (fx * self.half.x, fz * self.half.y);
        Vec3::new(self.center.x + lx * c - lz * s, floor_y, self.center.z + lx * s + lz * c)
    }
}

#[derive(Clone, Debug)]
pub struct Place {
    pub id: String,
    pub feet: Vec3,
    pub vol: Option<Vol>,
}

impl Place {
    /// Inside the volume (or within `r` of the point when it has none).
    pub fn contains(&self, feet: Vec3, margin: f32) -> bool {
        match &self.vol {
            Some(v) => v.contains(feet, margin),
            None => feet.distance(self.feet) <= 6.0 + margin,
        }
    }
}

/// One timetabled class (HL `ActivityDefinition`).
#[derive(Clone, Debug)]
pub struct ClassDef {
    pub activity: String,
    /// Year 3+ elective (concurrent with the other electives).
    pub elective: bool,
    pub subject: Subject,
    pub year: u8,
    pub start: u16,
    pub end: u16,
    pub days: u8,
    pub place: usize,
}

/// rc97: one of HL's school clubs (`ActivityDefinition` rows of type `Club` at a castle or village
/// location; `crate::school::clubs`).
#[derive(Clone, Debug)]
pub struct ClubDef {
    pub activity: String,
    pub start: u16,
    pub end: u16,
    /// Weekday bits (bit 0 Sunday).
    pub days: u8,
    pub place: usize,
}

/// rc100: one of HL's Great Hall meals (`ActivityDefinition` rows of type `Meal` at `HOG_GreatHall`, the
/// early sittings the design's day uses; `crate::school::wellfed`).
#[derive(Clone, Debug, PartialEq)]
pub struct MealDef {
    /// `Breakfast` / `Dinner` (HL's id up to the first `_`).
    pub name: String,
    pub start: u16,
    pub end: u16,
    /// Weekday bits (bit 0 Sunday).
    pub days: u8,
}

/// A night watcher HL defines (population characters the curfew drives at night).
#[derive(Clone, Debug, PartialEq)]
pub struct WatcherDef {
    pub id: String,
    pub name: String,
    pub kind: WatcherKind,
    pub house: Option<House>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatcherKind {
    Prefect,
    Professor,
    Caretaker,
}

#[derive(Resource, Default)]
pub struct SchoolData {
    pub places: Vec<Place>,
    pub ix: HashMap<String, usize>,
    pub classes: Vec<ClassDef>,
    pub common_rooms: [Option<usize>; 4],
    pub hospital: Option<usize>,
    pub trophy: Option<usize>,
    pub restricted: Vec<usize>,
    pub great_hall: Option<usize>,
    /// Castle spots for night patrol routes.
    pub patrol_spots: Vec<usize>,
    /// Subject → (professor character id, display name).
    pub professors: HashMap<Subject, (String, String)>,
    pub watchers: Vec<WatcherDef>,
    /// Character id → display name (everyone named the school mentions).
    pub names: HashMap<String, String>,
    /// rc97: HL's clubs, by start time (`crate::school::clubs`).
    pub clubs: Vec<ClubDef>,
    /// rc100: HL's meals in the Great Hall, by start time (`crate::school::wellfed`).
    pub meals: Vec<MealDef>,
}

fn get_f(v: ValueRef) -> Option<f64> {
    match v {
        ValueRef::Integer(i) => Some(i as f64),
        ValueRef::Real(r) => Some(r),
        ValueRef::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
        _ => None,
    }
}

fn get_s(v: ValueRef) -> Option<String> {
    match v {
        ValueRef::Text(t) => std::str::from_utf8(t).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty() && s != "None"),
        ValueRef::Integer(i) => Some(i.to_string()),
        _ => None,
    }
}

/// `AbrahamRonen` → `Abraham Ronen`.
pub fn display_name(id: &str) -> String {
    let mut out = String::new();
    for (i, c) in id.chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// `HOG_Class_Charms` → `Charms Classroom`, `HOG_Greenhouses` → `Greenhouses`.
pub fn room_name(loc: &str) -> String {
    let core = loc.strip_prefix("HOG_").unwrap_or(loc);
    if let Some(c) = core.strip_prefix("Class_") {
        let c = match c {
            "HistoryofMagic" => "History of Magic",
            "DADA" => "Defence",
            "Flying" => "Flying",
            other => other,
        };
        if c == "Flying" {
            return "Flying Grounds".into();
        }
        return format!("{} Classroom", display_name(c));
    }
    display_name(&core.replace('_', " "))
}

fn house_of(s: &str) -> Option<House> {
    match s {
        "Gryffindor" => Some(House::Gryffindor),
        "Hufflepuff" => Some(House::Hufflepuff),
        "Ravenclaw" => Some(House::Ravenclaw),
        "Slytherin" => Some(House::Slytherin),
        _ => None,
    }
}

pub fn house_name(h: House) -> &'static str {
    match h {
        House::Gryffindor => "Gryffindor",
        House::Hufflepuff => "Hufflepuff",
        House::Ravenclaw => "Ravenclaw",
        House::Slytherin => "Slytherin",
    }
}

pub fn house_from_name(s: &str) -> Option<House> {
    House::ALL.into_iter().find(|h| house_name(*h).eq_ignore_ascii_case(s) || format!("{h:?}").eq_ignore_ascii_case(s))
}

impl SchoolData {
    pub fn load(db: &Path, origin: [f32; 3]) -> Result<Self, String> {
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", db.display()))?;
        let err = |e: rusqlite::Error| e.to_string();
        let ue = |x: f32, y: f32, z: f32| Vec3::new(x - origin[0], z - origin[2], y - origin[1]) * 0.01;
        let mut d = SchoolData::default();
        {
            let mut st = c
                .prepare("SELECT LocationID, XPos, YPos, ZPos, ZRot, VolumeExtentX, VolumeExtentY, VolumeOriginX, VolumeOriginY, VolumeOriginZ, VolumeExtentZ, VolumeRotZ FROM Locations")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let Some(id) = r.get_ref(0).ok().and_then(get_s) else { continue };
                let f = |i: usize| r.get_ref(i).ok().and_then(get_f).unwrap_or(0.0) as f32;
                let vol = (f(5) > 1.0 && f(6) > 1.0).then(|| Vol { center: ue(f(7), f(8), f(9)), half: Vec2::new(f(5), f(6)) * 0.01, half_y: (f(10) * 0.01).max(1.0), rot: f(11).to_radians() });
                d.ix.insert(id.clone(), d.places.len());
                d.places.push(Place { id, feet: ue(f(1), f(2), f(3)), vol });
            }
        }
        // The timetable.
        let mut patrol_locs: Vec<String> = vec![];
        {
            let mut st = c
                .prepare("SELECT ActivityID, ActivityTypeID, StartTime, EndTime, LocationID, Sunday, Monday, Tuesday, Wednesday, Thursday, Friday, Saturday FROM ActivityDefinition")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let Some(id) = g(0).and_then(get_s) else { continue };
                let kind = g(1).and_then(get_s).unwrap_or_default();
                let loc = g(4).and_then(get_s);
                if matches!(kind.as_str(), "FreeTime" | "Mingle" | "Patrol")
                    && let Some(l) = &loc
                    && l.starts_with("HOG_")
                    && !l.contains("Office")
                    && !l.contains("Class_")
                {
                    patrol_locs.push(l.clone());
                }
                if kind == "Club"
                    && let Some(&place) = loc.as_ref().filter(|l| l.starts_with("HOG_") || l.starts_with("HM_")).and_then(|l| d.ix.get(l))
                {
                    let mut days = 0u8;
                    for k in 0..7 {
                        if g(5 + k).and_then(get_f).unwrap_or(0.0) != 0.0 {
                            days |= 1 << k;
                        }
                    }
                    let (start, end) = (g(2).and_then(get_f).unwrap_or(1900.0) as u16, g(3).and_then(get_f).unwrap_or(1930.0) as u16);
                    if days != 0 && end > start {
                        d.clubs.push(ClubDef { activity: id.clone(), start, end, days, place });
                    }
                }
                // rc100: HL's meals (weekday and weekend rows of one sitting merge; HL's late sittings aren't the design's).
                if kind == "Meal" && loc.as_deref() == Some("HOG_GreatHall") && !id.contains("_Late") {
                    let mut days = 0u8;
                    for k in 0..7 {
                        if g(5 + k).and_then(get_f).unwrap_or(0.0) != 0.0 {
                            days |= 1 << k;
                        }
                    }
                    let (start, end) = (g(2).and_then(get_f).unwrap_or(0.0) as u16, g(3).and_then(get_f).unwrap_or(0.0) as u16);
                    let name = id.split('_').next().unwrap_or(&id).to_owned();
                    if days != 0 && end > start {
                        match d.meals.iter_mut().find(|m| m.name == name && m.start == start && m.end == end) {
                            Some(m) => m.days |= days,
                            None => d.meals.push(MealDef { name, start, end, days }),
                        }
                    }
                }
                if kind != "Class" {
                    continue;
                }
                let Some((subject, year)) = Subject::from_activity(&id) else { continue };
                let Some(&place) = loc.as_ref().and_then(|l| d.ix.get(l)) else { continue };
                let mut days = 0u8;
                for k in 0..7 {
                    if g(5 + k).and_then(get_f).unwrap_or(0.0) != 0.0 {
                        days |= 1 << k;
                    }
                }
                d.classes.push(ClassDef {
                    elective: false,
                    activity: id,
                    subject,
                    year,
                    start: g(2).and_then(get_f).unwrap_or(1000.0) as u16,
                    end: g(3).and_then(get_f).unwrap_or(1030.0) as u16,
                    days: if days == 0 { 0b0011_1110 } else { days },
                    place,
                });
            }
        }
        let raw = d.classes.len();
        d.classes = canonize(std::mem::take(&mut d.classes));
        info!("school: HL's {raw} class rows -> {} canon timetable slots (core Years 1-2, electives from Year 3)", d.classes.len());
        d.classes.sort_by_key(|c| (c.year, c.start, c.subject));
        d.clubs.sort_by(|a, b| (a.start, &a.activity).cmp(&(b.start, &b.activity)));
        d.meals.sort_by_key(|m| m.start);
        patrol_locs.sort();
        patrol_locs.dedup();
        d.patrol_spots = patrol_locs.iter().filter_map(|l| d.ix.get(l).copied()).collect();
        for h in House::ALL {
            d.common_rooms[h as usize] = d.ix.get(&format!("HOG_{}_CommonRoom", house_name(h))).copied();
        }
        d.hospital = d.ix.get("HOG_HospitalWing").copied();
        d.trophy = d.ix.get("HOG_TrophyRoom").copied();
        d.great_hall = d.ix.get("HOG_GreatHall").copied().or_else(|| d.ix.get("HOG_GreatHall_Gryffindor").copied());
        d.restricted = ["HOG_Library_Restricted", "HOG_Library_Restricted_LowerPatrol", "HOG_Library_Restricted_UpperPatrol"].iter().filter_map(|l| d.ix.get(*l).copied()).collect();
        // Names (display) of everyone the school mentions.
        let mut houses: HashMap<String, Option<House>> = HashMap::new();
        {
            let mut st = c
                .prepare("SELECT c.CharacterID, c.DEV_DisplayName, c.HouseID, r.SubtypeID FROM CharacterDefinition c LEFT JOIN Registry r ON r.RegistryID = c.CharacterID")
                .map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let Some(id) = g(0).and_then(get_s) else { continue };
                let name = g(1).and_then(get_s).unwrap_or_else(|| display_name(&id));
                let house = g(2).and_then(get_s).as_deref().and_then(house_of);
                let subtype = g(3).and_then(get_s).unwrap_or_default();
                if subtype == "Prefect" || id.contains("Prefect") {
                    // HL's generic prefects are "the Slytherin prefect"; named ones keep their name.
                    let name = match id.strip_prefix("Generic") {
                        Some(g) => format!("the {} prefect", display_name(g.trim_end_matches("Boy").trim_end_matches("Girl").trim_end_matches("Prefect"))),
                        None => format!("Prefect {name}"),
                    };
                    for clone in if is_generic_prefect(&id) { prefect_clones(&id) } else { vec![] } {
                        d.watchers.push(WatcherDef { id: clone.clone(), name: name.clone(), kind: WatcherKind::Prefect, house });
                        d.names.insert(clone, name.clone());
                    }
                    d.watchers.push(WatcherDef { id: id.clone(), name, kind: WatcherKind::Prefect, house });
                }
                houses.insert(id.clone(), house);
                d.names.insert(id, name);
            }
        }
        // Who teaches what: `HOG_<Subject>Class<Name>` schedule rows (Main).
        {
            let mut st = c.prepare("SELECT CharacterID, ActivityID, ScheduleKeys FROM Schedule_Overland").map_err(err)?;
            let mut rows = st.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let g = |i: usize| r.get_ref(i).ok();
                let (Some(ch), Some(act)) = (g(0).and_then(get_s), g(1).and_then(get_s)) else { continue };
                if !g(2).and_then(get_s).unwrap_or_default().split(',').any(|k| k.trim() == "Main") {
                    continue;
                }
                let Some(rest) = act.strip_prefix("HOG_") else { continue };
                let Some((subj, _)) = rest.split_once("Class") else { continue };
                if let Some(s) = Subject::from_key(subj) {
                    let name = d.names.get(&ch).cloned().unwrap_or_else(|| display_name(&ch));
                    d.professors.entry(s).or_insert((ch, name));
                }
            }
        }
        // HL has no Flying class row for a professor (Kogawa keeps an office): she teaches it.
        if !d.professors.contains_key(&Subject::Flying)
            && let Some(n) = d.names.get("ChiyoKogawa")
        {
            d.professors.insert(Subject::Flying, ("ChiyoKogawa".into(), n.clone()));
        }
        let mut profs: Vec<(String, String)> = d.professors.values().cloned().collect();
        profs.sort();
        profs.dedup();
        for (id, name) in profs {
            d.watchers.push(WatcherDef { house: houses.get(&id).copied().flatten(), id, name: format!("Professor {name}"), kind: WatcherKind::Professor });
        }
        if let Some(n) = d.names.get("GladwinMoon") {
            d.watchers.push(WatcherDef { id: "GladwinMoon".into(), name: n.clone(), kind: WatcherKind::Caretaker, house: None });
        }
        Ok(d)
    }

    /// This Year's classes.
    pub fn year_classes(&self, year: u8) -> impl Iterator<Item = &ClassDef> {
        self.classes.iter().filter(move |c| c.year == year)
    }

    /// The classroom of `subject` (any year's row).
    pub fn subject_place(&self, subject: Subject) -> Option<usize> {
        self.classes.iter().find(|c| c.subject == subject).map(|c| c.place)
    }

    /// The HL location (with a castle `HOG_` id) whose point is nearest to `feet` (night patrols
    /// are steered by location: an investigation goes to the spot nearest the noise).
    pub fn nearest_castle_place(&self, feet: Vec3) -> Option<usize> {
        self.places
            .iter()
            .enumerate()
            .filter(|(_, p)| p.id.starts_with("HOG_") && !p.id.contains("Office") && !p.id.contains("Bed"))
            .min_by(|a, b| a.1.feet.distance_squared(feet).total_cmp(&b.1.feet.distance_squared(feet)))
            .map(|(i, _)| i)
    }

    pub fn professor(&self, subject: Subject) -> String {
        self.professors.get(&subject).map_or_else(|| format!("the {} professor", subject.name()), |p| format!("Professor {}", p.1.rsplit(' ').next().unwrap_or(&p.1)))
    }

    pub fn timetable(&self, year: u8) -> Vec<shared::school::ClassSlot> {
        self.year_classes(year)
            .map(|c| shared::school::ClassSlot {
                subject: c.subject,
                year: c.year,
                start: c.start,
                end: c.end,
                days: c.days,
                location: self.places[c.place].id.clone(),
                room: room_name(&self.places[c.place].id),
                professor: self.professor(c.subject),
                teaches: shared::school::teaches(c.subject, c.year).iter().map(|s| s.to_string()).collect(),
                elective: c.elective,
            })
            .collect()
    }
}

/// Extra prefect bodies per HL generic prefect (the population hook adds them; 8 → 24).
pub const PREFECT_EXTRA: usize = 2;

/// HL's `Generic<House>Prefect<Boy|Girl>` characters.
pub fn is_generic_prefect(id: &str) -> bool {
    id.starts_with("Generic") && id.contains("Prefect") && !id.contains('#')
}

/// The extra prefects' character ids (`<id>#2`, `<id>#3`...).
pub fn prefect_clones(id: &str) -> Vec<String> {
    (2..2 + PREFECT_EXTRA).map(|k| format!("{id}#{k}")).collect()
}

/// One class of the canon timetable, by HL location id (the population hook's view).
#[derive(Clone, Debug, PartialEq)]
pub struct CanonClass {
    pub activity: String,
    pub year: u8,
    pub start: u16,
    pub end: u16,
    pub days: u8,
    pub location: String,
    pub elective: bool,
}

/// Living-castle hook (`population::Population::load`): HL's raw class rows
/// `(activity id, start, end, days, location id)` → the canon timetable the school runs, so NPC
/// students sit the same subjects in the same slots and rooms as players. Rows whose activity
/// isn't a `<Subject>ClassYear<N>` id are dropped (they aren't on the canon timetable).
pub fn canon_rows(raw: &[(String, u16, u16, u8, String)]) -> Vec<CanonClass> {
    let mut locs: Vec<String> = vec![];
    let rows: Vec<ClassDef> = raw
        .iter()
        .filter_map(|(id, start, end, days, loc)| {
            let (subject, year) = Subject::from_activity(id)?;
            let place = locs.iter().position(|l| l == loc).unwrap_or_else(|| {
                locs.push(loc.clone());
                locs.len() - 1
            });
            Some(ClassDef { activity: id.clone(), elective: false, subject, year, start: *start, end: *end, days: *days, place })
        })
        .collect();
    canonize(rows)
        .into_iter()
        .map(|c| CanonClass { activity: c.activity, year: c.year, start: c.start, end: c.end, days: c.days, location: locs[c.place].clone(), elective: c.elective })
        .collect()
}

/// HL's timetable rows -> the canon curriculum (`shared::school::canon_subjects`): each Year keeps
/// HL's own time slots; a subject HL already puts in that Year keeps its slot, the core subjects
/// HL left out take the slots of the subjects canon doesn't offer that Year, and from Year 3 the
/// electives share one remaining slot (you pick one). Rooms are each subject's HL classroom.
pub fn canonize(rows: Vec<ClassDef>) -> Vec<ClassDef> {
    let room_of = |s: Subject| rows.iter().find(|r| r.subject == s).map(|r| r.place);
    let mut out = vec![];
    for year in 1..=7u8 {
        let mut mine: Vec<&ClassDef> = rows.iter().filter(|r| r.year == year).collect();
        mine.sort_by_key(|r| (r.start, r.subject));
        let (core, electives) = shared::school::canon_subjects(year);
        let mut kept: Vec<Subject> = vec![];
        let mut free: Vec<&ClassDef> = vec![];
        for r in &mine {
            if core.contains(&r.subject) && !kept.contains(&r.subject) {
                kept.push(r.subject);
                out.push(ClassDef { elective: false, ..(*r).clone() });
            } else {
                free.push(r);
            }
        }
        let mut free = free.into_iter();
        let slot = |r: &ClassDef, s: Subject, elective: bool| -> Option<ClassDef> {
            Some(ClassDef { activity: format!("{}ClassYear{year}", s.key()), subject: s, year, start: r.start, end: r.end, days: r.days, place: room_of(s)?, elective })
        };
        for s in core.iter().filter(|s| !kept.contains(s)) {
            match free.next() {
                Some(r) => out.extend(slot(r, *s, false)),
                // More core subjects than HL slots that year: after the last class.
                None => {
                    if let Some(r) = mine.last() {
                        let start = hhmm_add(r.end, 30);
                        out.extend(slot(&ClassDef { start, end: hhmm_add(start, 30), ..(*r).clone() }, *s, false));
                    }
                }
            }
        }
        if !electives.is_empty()
            && let Some(r) = free.next().or(mine.last().copied())
        {
            for e in &electives {
                out.extend(slot(r, *e, true));
            }
        }
    }
    out
}

fn hhmm_add(h: u16, m: u16) -> u16 {
    let t = (h / 100 * 60 + h % 100 + m) % 1440;
    t / 60 * 100 + t % 60
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canon_curriculum() {
        // HL's Year 1 rows (Arithmancy and Beasts, no Transfiguration / Herbology).
        let row = |s: Subject, y: u8, start: u16| ClassDef { activity: format!("{}ClassYear{y}", s.key()), elective: false, subject: s, year: y, start, end: start + 30, days: 0b0011_1110, place: s as usize };
        let mut rows = vec![
            row(Subject::Arithmancy, 1, 1000),
            row(Subject::Beasts, 1, 1100),
            row(Subject::Charms, 1, 1200),
            row(Subject::Potions, 1, 1200),
            row(Subject::Dada, 1, 1300),
            row(Subject::Astronomy, 1, 1300),
            row(Subject::History, 1, 1400),
            row(Subject::Flying, 1, 1500),
        ];
        rows.push(row(Subject::Transfiguration, 2, 1100));
        rows.push(row(Subject::Herbology, 2, 1300));
        rows.push(row(Subject::Divination, 3, 1600));
        let c = canonize(rows);
        let y1: Vec<(Subject, u16)> = c.iter().filter(|r| r.year == 1).map(|r| (r.subject, r.start)).collect();
        assert_eq!(y1.len(), 8);
        assert!(y1.contains(&(Subject::Transfiguration, 1000)) && y1.contains(&(Subject::Herbology, 1100)), "{y1:?}");
        assert!(!y1.iter().any(|r| r.0 == Subject::Arithmancy || r.0 == Subject::Beasts));
        // Transfiguration keeps HL's own room.
        assert_eq!(c.iter().find(|r| r.subject == Subject::Transfiguration && r.year == 1).map(|r| r.place), Some(Subject::Transfiguration as usize));
        // Year 3: electives together in one slot.
        let el: Vec<&ClassDef> = c.iter().filter(|r| r.year == 3 && r.elective).collect();
        assert_eq!(el.len(), 3);
        assert!(el.iter().all(|r| r.start == el[0].start));
    }

    #[test]
    fn population_hooks() {
        let raw = vec![
            ("CharmsClassYear1".to_owned(), 1000u16, 1030u16, 0b0011_1110u8, "HOG_Class_Charms".to_owned()),
            ("ArithmancyClassYear1".to_owned(), 1100, 1130, 0b0011_1110, "HOG_Class_Arithmancy".to_owned()),
            ("TransfigurationClassYear2".to_owned(), 1300, 1330, 0b0011_1110, "HOG_Class_Transfiguration".to_owned()),
            ("NotAClass".to_owned(), 900, 930, 0b0011_1110, "HOG_Nowhere".to_owned()),
        ];
        let canon = canon_rows(&raw);
        // Year 1 never sits Arithmancy (an elective from Year 3): its slot goes to a core subject.
        assert!(canon.iter().any(|c| c.year == 1 && c.activity == "CharmsClassYear1" && c.location == "HOG_Class_Charms"));
        assert!(!canon.iter().any(|c| c.activity.starts_with("Arithmancy") && c.year < 3));
        assert!(canon.iter().all(|c| c.location != "HOG_Nowhere"));
        assert!(is_generic_prefect("GenericSlytherinPrefectGirl") && !is_generic_prefect("GenericSlytherinPrefectGirl#2"));
        assert_eq!(prefect_clones("GenericGryffindorPrefectBoy"), vec!["GenericGryffindorPrefectBoy#2", "GenericGryffindorPrefectBoy#3"]);
    }

    #[test]
    fn names() {
        assert_eq!(room_name("HOG_Class_Charms"), "Charms Classroom");
        assert_eq!(room_name("HOG_Class_HistoryofMagic"), "History of Magic Classroom");
        assert_eq!(room_name("HOG_Greenhouses"), "Greenhouses");
        assert_eq!(display_name("GladwinMoon"), "Gladwin Moon");
        assert_eq!(house_from_name("slytherin"), Some(House::Slytherin));
    }

    #[test]
    fn volume_points() {
        let v = Vol { center: Vec3::new(10.0, 0.0, 5.0), half: Vec2::new(4.0, 2.0), half_y: 2.0, rot: 0.0 };
        assert!(v.contains(Vec3::new(13.0, 0.5, 6.0), 0.0));
        assert!(!v.contains(Vec3::new(15.0, 0.5, 6.0), 0.0));
        assert!(v.contains(v.local(0.9, -0.9, 0.0), 0.0));
    }
}
