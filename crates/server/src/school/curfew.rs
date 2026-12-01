//! Night curfew (docs/design/progression.md §1A.2-1A.4; owner decisions Q12, Q13, Q16).
//!
//! - **When / where**: `--curfew` (default 22:30-06:00 game time), the castle and grounds only
//!   (world regions `hw_*` / `hwi_*`); the Overland stays free at night. Your own common room
//!   (HL's `HOG_<House>_CommonRoom` volume) and the Hospital Wing are safe; a knock-out respawn
//!   during curfew gives a 2-minute infirmary pass.
//! - **Watchers** are the population's own bodies (embodied only near players, M4a's rule, so a
//!   castle with nobody sneaking runs no curfew AI): HL's eight prefects walk patrol routes over
//!   HL's castle spots, re-shuffled each game night; two professors by rota guard the Restricted
//!   Section; the caretaker Gladwin Moon sweeps with a cat at his heels (the cat is virtual: it
//!   sees through Disillusionment within 3 m and feeds Moon's suspicion). They are driven through
//!   `population::ScheduleOverrides` (a clearly marked hook in the living-castle population).
//!   House ghosts only report (your own house's never; others 30 % per outing); Peeves now and
//!   then shouts "STUDENT OUT OF BED!" near someone out of bounds. **Portraits** (HL's ambient
//!   paintings, `objects.json` family `painting`) watch the corridors: within 8 m with a clear
//!   view for 2 s (Lumos doubles it, sneaking halves it, Disillusionment hides you beyond 2.5 m)
//!   a portrait raises the alarm once per outing, and the nearest prefect or the caretaker comes
//!   to investigate. HL ships one generic prefect per house and gender; a population hook adds
//!   two more of each (`data::PREFECT_EXTRA`), 24 prefects in all.
//! - **Perception** (server, 10 Hz): a suspicion meter per (watcher, student) — in the watcher's
//!   cone with line of sight it rises (40/s close → 5/s at range; ×1.5 Lumos, ×0.5 sneaking, ×1.5
//!   sprinting / flying); noise within hearing range raises it unseen; it decays 15/s otherwise.
//!   Disillusionment hides you beyond 2.5 m. Spell impacts distract watchers within 15 m.
//!   Professors catch on sight. At 50: "Who's there?" and an investigation; at 100 (or touch
//!   range): a 3-second catch channel — break line of sight to escape.
//! - **Caught**: escorted to your common room; then the weekly ladder (warning → detention →
//!   confiscation → Hogsmeade suspension), small fines, house points capped at −60 a week. One
//!   store transaction. Never touches Year, Knowledge, spells, gear or anything beyond the fine.
//! - **Detention**: polishing ten trophies in the Trophy Room before the timer; serving refunds
//!   half the points lost and returns what was confiscated; every 5 served, a title.
//! - **Sneaking's reward**: one Restricted Section tome per outing (contraband); read in your
//!   common room it becomes a study note (+15 KP on your next lesson of a subject).

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, MessageSender, NetworkTarget, Replicate, server::ClientOf};
use shared::{
    Character, PlayerInput,
    ambient::NpcKind,
    appearance::House,
    combat::CombatState,
    flight::Flight,
    net::{Npc, PlayerName, ReliableChannel},
    school::*,
    utility::LumosLit,
};

use super::{
    Outing, SchoolData, SchoolSettings, Student, commit,
    data::{WatcherKind, house_name},
    event, feet,
    house::HouseLedger,
};
use crate::{
    CellRooms, ServerPlayer, ServerSettings, TpHold,
    persist::Persisted,
    population::ScheduleOverrides,
    store::{Store, school::SchoolOp},
};

/// Trophies to polish in a detention.
pub const TROPHIES: usize = 10;
/// This module's tunables as `curfew.*` properties (docs/properties/curfew.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "curfew";
        /// A watcher counts as having reached its patrol spot within this flat distance.
        #[prop(unit = "m", min = 0.0)]
        pub static REACH_M: f32 = 2.4;
        /// Length of the catch channel: a watcher holding line of sight this long catches the student.
        #[prop(unit = "s", min = 0.0)]
        pub static CATCH_S: f32 = 3.0;
        /// Breaking line of sight for this long during a catch channel escapes it.
        #[prop(unit = "s", min = 0.0)]
        pub static ESCAPE_UNSEEN_S: f32 = 0.5;
        /// How long an alerted watcher searches the spot it heard or was told about.
        #[prop(unit = "s", min = 0.0)]
        pub static SEARCH_S: f32 = 20.0;
        /// A knock-out respawn during curfew gives this long a pass (no catches) to get back to bed.
        #[prop(unit = "s", min = 0.0)]
        pub static INFIRMARY_PASS_S: f32 = 120.0;
        /// Watchers further than this from every out-of-bounds student aren't even considered.
        #[prop(unit = "m", min = 0.0)]
        pub static CONSIDER_M: f32 = 26.0;
        /// Portraits notice students within this distance (with a clear view).
        #[prop(unit = "m", min = 0.0)]
        pub static PORTRAIT_M: f32 = 8.0;
        /// Seconds in a portrait's view before it raises the alarm.
        #[prop(unit = "s", min = 0.0)]
        pub static PORTRAIT_NOTICE_S: f32 = 2.0;
        /// A portrait that raised the alarm stays quiet this long.
        #[prop(unit = "s", min = 0.0)]
        pub static PORTRAIT_COOLDOWN_S: f32 = 30.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// `OPENHL_CURFEW_ROW_FIX=0`: every eye sharing a suspicion row (the caretaker and his cat) decays
/// it on its own when it doesn't perceive the student, as before the curfew pass of 2026-10-31.
fn row_fix() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_CURFEW_ROW_FIX"))
}

fn cone(kind: WatcherKind) -> (f32, f32) {
    // (half angle deg, range m)
    match kind {
        WatcherKind::Prefect => (35.0, 14.0),
        WatcherKind::Professor => (45.0, 18.0),
        WatcherKind::Caretaker => (30.0, 12.0),
    }
}

/// The house a named ghost belongs to (its own house's ghost never tells).
fn ghost_house(id: &str) -> Option<House> {
    match id {
        "NearlyHeadlessNick" => Some(House::Gryffindor),
        "FatFriar" => Some(House::Hufflepuff),
        "GreyLady" => Some(House::Ravenclaw),
        "BloodyBaron" => Some(House::Slytherin),
        _ => None,
    }
}

fn hash(s: &str, salt: u64) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325 ^ salt, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// A detention being served now.
#[derive(Debug)]
pub struct DetentionRun {
    pub detention: i64,
    pub spots: Vec<(Entity, Vec3, bool)>,
    pub secs_left: f32,
}

impl DetentionRun {
    pub fn done(&self) -> u8 {
        self.spots.iter().filter(|s| s.2).count() as u8
    }
}

#[derive(Debug, Clone)]
struct Catching {
    watcher: String,
    started: f32,
    unseen_since: Option<f32>,
}

#[derive(Default, Debug)]
struct WatcherMind {
    investigate: Option<(Vec3, f32)>,
    told: HashSet<Entity>,
    /// Lost this student (they broke line of sight): no new catch on them until then.
    lost_until: HashMap<Entity, f32>,
}

#[derive(Resource, Default)]
pub struct Curfew {
    pub active: bool,
    minds: HashMap<String, WatcherMind>,
    sus: HashMap<(String, Entity), f32>,
    catching: HashMap<Entity, Catching>,
    detentions: HashMap<Entity, DetentionRun>,
    /// Override keys this module set (only those are ever removed).
    set_keys: HashSet<String>,
    next_routes: f32,
    next_peeves: f32,
    ghost_rolls: HashMap<(String, String), bool>,
    summon: Option<(Vec3, f32)>,
    was_ko: HashMap<Entity, bool>,
    last_status: HashMap<Entity, (CurfewStatus, f32)>,
    stats: (u32, u32, u32),
    rng: u64,
    next_trace: f32,
    /// HL's ambient paintings by world region (loaded near students out of bounds).
    portraits: HashMap<usize, Vec<Portrait>>,
    /// Seconds a portrait has had a student in clear view (decays when not).
    portrait_view: HashMap<(String, Entity), f32>,
    /// (portrait, outing) alarms raised.
    portrait_told: HashSet<(String, String)>,
    /// Per student: no new portrait alarm before this.
    portrait_next: HashMap<Entity, f32>,
    pub portrait_alarms: u32,
    /// Lore-loop §7 (`prefects`): students out of bounds at the last tick (feet, disillusioned).
    pub out_now: HashMap<Entity, (Vec3, bool)>,
    /// Prefects' reports, raised next tick as the portraits' alarm.
    pub reports: Vec<PrefectReport>,
    /// Prefects on duty: never out of bounds.
    pub on_duty: HashSet<Entity>,
    pub prefect_alarms: u32,
}

impl Curfew {
    /// rc77: is `e` serving a detention in the Trophy Room right now (truancy excuses only that)?
    pub fn serving(&self, e: Entity) -> bool {
        self.detentions.contains_key(&e)
    }
}

/// A prefect's report of a student out of bounds (`prefects::tick`, already checked against its rules).
#[derive(Debug, Clone)]
pub struct PrefectReport {
    pub student: Entity,
    /// The prefect's name.
    pub by: String,
}

#[derive(Debug, Clone)]
struct Portrait {
    id: String,
    name: String,
    pos: Vec3,
    /// The way the canvas faces (HL's frames face their local −Z).
    front: Vec3,
    /// Where it looks from: half a metre out from the canvas (the root sits in the wall's
    /// surface, so rays from it start inside the wall) at HL's `PhysicalResponse` height.
    eye: Vec3,
}


/// In front of the canvas, with a clear line to it. The ray goes from the student to the canvas
/// and may only be stopped in its last 0.9 m: the frame and the wall it hangs on are geometry
/// too (rays leaving the canvas were blocked within 0.25 m by them).
fn portrait_sees(p: &Portrait, chest: Vec3, hit_at: &impl Fn(Vec3, Vec3) -> Option<f32>) -> bool {
    let to = chest - p.pos;
    let target = p.eye.with_y(p.eye.y.max(p.pos.y));
    to.with_y(0.0).dot(p.front) > 0.2 && hit_at(chest, target).is_none_or(|d| d >= chest.distance(target) - 0.9)
}

/// The ambient paintings of one region's `objects.json` (already parsed by `crate::objcache`).
fn read_portraits(dir: &std::path::Path) -> Vec<Portrait> {
    let Some(v) = crate::objcache::get(dir) else { return vec![] };
    v.get("objects")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| o.get("family").and_then(serde_json::Value::as_str) == Some("painting"))
        .filter_map(|o| {
            let t = o.get("t")?.as_array()?;
            let f = |i: usize| t.get(i).and_then(serde_json::Value::as_f64).map(|x| x as f32);
            let pos = Vec3::new(f(0)?, f(1)?, f(2)?);
            let q = Quat::from_xyzw(f(3).unwrap_or(0.0), f(4).unwrap_or(0.0), f(5).unwrap_or(0.0), f(6).unwrap_or(1.0)).normalize();
            let front = (q * Vec3::NEG_Z).with_y(0.0).normalize_or(Vec3::NEG_Z);
            let eye = o
                .get("parts")
                .and_then(serde_json::Value::as_array)
                .and_then(|parts| parts.iter().find(|p| p.get("name").and_then(serde_json::Value::as_str) == Some("PhysicalResponse")))
                .and_then(|p| p.get("t")?.as_array().cloned())
                .and_then(|t| Some(Vec3::new(t.first()?.as_f64()? as f32, t.get(1)?.as_f64()? as f32, t.get(2)?.as_f64()? as f32)))
                .filter(|e| e.distance(pos) < 2.0)
                // Its height, but always half a metre clear of the wall.
                .map_or(pos + front * 0.5, |e| (pos + front * 0.5).with_y(e.y));
            let row = o.pointer("/params/painting/row").and_then(serde_json::Value::as_str).unwrap_or("Portrait");
            // HL rows end in a two-letter artist tag (`GirlbyDoorBM`).
            let base = row.strip_suffix(|c: char| c.is_ascii_uppercase()).and_then(|r| r.strip_suffix(|c: char| c.is_ascii_uppercase())).filter(|r| r.len() > 2).unwrap_or(row);
            Some(Portrait { id: o.get("id")?.as_str()?.to_owned(), name: format!("the portrait \"{}\"", super::data::display_name(base)), pos, front, eye })
        })
        .collect()
}

#[derive(Debug, Clone)]
struct CaughtJob {
    player: Entity,
    by: String,
    area: String,
}

impl Curfew {
    /// A watcher is catching `e` right now (the 3 s channel).
    pub fn catching_player(&self, e: Entity) -> bool {
        self.catching.contains_key(&e)
    }

    pub fn detention_of(&self, e: Entity) -> Option<&DetentionRun> {
        self.detentions.get(&e)
    }

    /// `/patrol`: the nearest night watchers come to `at` for a minute (testing, staff).
    pub fn summon_to(&mut self, _data: &SchoolData, at: Vec3) {
        self.summon = Some((at, 0.0));
        self.next_routes = 0.0;
    }

    /// `/portrait <name>`: a standing spot 2 m in front of the loaded painting nearest `near`
    /// (testing; the console prints it for a `/tp`).
    pub fn portrait_spot(&self, near: Vec3) -> Option<(String, Vec3)> {
        let p = self.portraits.values().flatten().min_by(|a, b| a.pos.distance(near).total_cmp(&b.pos.distance(near)))?;
        Some((p.name.clone(), p.eye + p.front * 1.5 - Vec3::Y * 1.2))
    }

    pub fn print(&self, clock: &crate::clock::GameClock, settings: &SchoolSettings) {
        println!(
            "curfew {}-{} ({}, now {}): {} watcher mind(s), {} suspicion row(s), {} catching, {} detention(s) being served; catches {} escapes {} peeves {}; alarms: portraits {} prefects {} ({} on duty)",
            hhmm_label(settings.curfew.0),
            hhmm_label(settings.curfew.1),
            if self.active { "ACTIVE" } else { "not active" },
            clock.label(),
            self.minds.len(),
            self.sus.len(),
            self.catching.len(),
            self.detentions.len(),
            self.stats.0,
            self.stats.1,
            self.stats.2,
            self.portrait_alarms,
            self.prefect_alarms,
            self.on_duty.len()
        );
        for ((w, e), v) in &self.sus {
            println!("  {w} -> {e:?}: {v:.0}");
        }
    }

    fn roll(&mut self) -> f32 {
        if self.rng == 0 {
            self.rng = crate::store::now() as u64 | 1;
        }
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Inside the castle and grounds (HL's `hw_*` / `hwi_*` regions)?
pub fn in_school(settings: &ServerSettings, cell: Option<usize>) -> bool {
    match (settings.world.as_ref(), cell) {
        (Some(w), Some(c)) => {
            let k = w.regions[c].key.as_str();
            k.starts_with("hw_") || k.starts_with("hwi_")
        }
        // A flat test world: everywhere is "the castle".
        (None, _) => true,
        _ => false,
    }
}

fn region_key(settings: &ServerSettings, cell: Option<usize>) -> String {
    match (settings.world.as_ref(), cell) {
        (Some(w), Some(c)) => w.regions[c].key.clone(),
        _ => "-".into(),
    }
}

/// `OPENHL_CURFEW_ROOM_SAFE=0`: a player inside a separate world is judged by the Overland cell they
/// left by, as before the guidance pass (the Room of Requirement could count as out of bounds).
pub fn room_safe_enabled() -> bool {
    shared::social::env_on("OPENHL_CURFEW_ROOM_SAFE")
}

/// `Some(is the Room of Requirement)` for a player inside a separate world (never the castle
/// grounds), `None` in the Overland (or with `OPENHL_CURFEW_ROOM_SAFE=0`).
pub fn outside_overland(world: Option<&shared::net::PlayerWorld>) -> Option<bool> {
    match world {
        Some(shared::net::PlayerWorld::Dungeon(k)) if room_safe_enabled() => Some(crate::dungeons::is_room_of_requirement(k)),
        _ => None,
    }
}

/// rc158: a student held at a dungeon's door (`dungeons::DungeonHold`, on the way in or out) is outside the grounds for
/// the curfew, as once inside: no catch starts or ends then. `OPENHL_CURFEW_DOOR_TRIP=0`: judged by the Overland cell, as
/// before (live rc158 a2: a catch finished during the 1 s door hold took the fine, the points and the detention, began
/// the escort, and the door trip then put the student inside the dungeon under an "Escorted back to your common room"
/// curtain).
pub fn door_trip_outside() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_CURFEW_DOOR_TRIP"))
}

/// rc166-walk: a student in a running lesson is where the school put them, so never out of bounds: a catch-up lesson
/// (taken where the student stands, the first-spell path the tracker points a newcomer to) running past 22:30 had them
/// caught by a prefect mid-quiz (-5 points, escorted, the result panel under the curtain). Once the lesson ends the usual
/// rules apply. `OPENHL_CURFEW_LESSON_SAFE=0`: as before.
pub fn lesson_safe() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_CURFEW_LESSON_SAFE"))
}

/// [`lesson_safe`]: the place a student counts as safe in, given the place's own rule.
pub fn safe_in_lesson(safe: Option<&'static str>, in_lesson: bool, rule_on: bool) -> Option<&'static str> {
    safe.or_else(|| (rule_on && in_lesson).then_some("lesson"))
}

/// rc159: a student who goes through a dungeon's door (or is in another world) while a catch channel runs on them has
/// escaped it, said and counted as breaking line of sight is (the watcher searches the spot). `OPENHL_CURFEW_DOOR_ESCAPE=0`:
/// the channel just ends, with no line and no log (rc158 a2: "no catch, no escaped line").
pub fn door_escape() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_CURFEW_DOOR_ESCAPE"))
}

/// A catch channel on `e` that ended unseen (or through a door): counted, and the watcher searches `feet` and can't
/// start a new catch on them for a while. Returns the watcher's name.
fn lose(st: &mut Curfew, data: &SchoolData, e: Entity, watcher: &str, feet: Vec3, now: f32) -> String {
    st.catching.remove(&e);
    st.stats.1 += 1;
    if let Some(s) = st.sus.get_mut(&(watcher.to_owned(), e)) {
        *s = 60.0;
    }
    let mind = st.minds.entry(watcher.to_owned()).or_default();
    mind.investigate = Some((feet, now + SEARCH_S.get()));
    mind.lost_until.insert(e, now + SEARCH_S.get() * 0.5);
    watcher_kind(data, watcher).map_or(watcher.to_owned(), |w| w.1)
}

/// Safe during curfew: your own common room / dorms, the Hospital Wing.
fn safe_place(data: &SchoolData, settings: &ServerSettings, cell: Option<usize>, house: House, f: Vec3) -> Option<&'static str> {
    if data.common_rooms[house as usize].is_some_and(|i| data.places[i].contains(f, 3.0)) {
        return Some("common room");
    }
    // Your house's own interior (its tower / dungeon, the stairs down to the common room, the
    // dorms) counts as home.
    let key = region_key(settings, cell);
    let h = house_name(house).to_ascii_lowercase();
    if key.starts_with("hwi_") && key.contains(&h) {
        return Some("common room");
    }
    if data.hospital.is_some_and(|i| data.places[i].contains(f, 2.0)) || key.contains("hospitalwing_int") {
        return Some("Hospital Wing");
    }
    None
}

/// Where a caught student is escorted to (their common room).
fn common_room_feet(data: &SchoolData, house: House) -> Option<Vec3> {
    data.common_rooms[house as usize].map(|i| data.places[i].feet)
}

/// The watcher definitions by id (+ the virtual cat and Peeves are handled apart).
fn watcher_kind(data: &SchoolData, id: &str) -> Option<(WatcherKind, String)> {
    data.watchers.iter().find(|w| w.id == id).map(|w| (w.kind, w.name.clone()))
}

pub fn tick(
    mut commands: Commands,
    (time, clock, timeline): (Res<Time<Real>>, Res<crate::clock::GameClock>, Res<LocalTimeline>),
    (data, settings, server): (Res<SchoolData>, Res<SchoolSettings>, Res<ServerSettings>),
    (rooms, store, stations, dark): (Res<CellRooms>, Option<Res<Store>>, Option<Res<crate::stations::Stations>>, Option<Res<crate::conduct::DarkSet>>),
    mut state: ResMut<Curfew>,
    mut queues: ResMut<super::ActionQueues>,
    mut ledger: ResMut<HouseLedger>,
    mut overrides: Option<ResMut<ScheduleOverrides>>,
    spatial: SpatialQuery,
    mut hits: MessageReader<crate::combat::WorldSpellHit>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, &PlayerInput, Option<&LumosLit>, Option<&CombatState>, Option<&Flight>, Option<&mut Persisted>, Option<&mut crate::inventory::Inventory>, Option<&shared::net::PlayerWorld>)>,
    npcs: Query<(&Npc, &Position, &Rotation)>,
    (characters, at_doors): (Query<Entity, With<Character>>, Query<(), With<crate::dungeons::DungeonHold>>),
    mut spots: Query<&mut DetentionSpot>,
    (mut tx_status, mut tx_event): (Query<&mut MessageSender<CurfewStatus>, With<ClientOf>>, Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>),
    mut last_tick: Local<f32>,
) {
    let now = time.elapsed_secs();
    let dt = (now - *last_tick).clamp(0.0, 0.5);
    let tick_n = timeline.tick().0;
    let hhmm = clock.hhmm();
    let st = &mut *state;
    let active = in_window(settings.curfew.0, settings.curfew.1, hhmm);
    if active != st.active {
        st.active = active;
        st.next_routes = 0.0;
        info!("school: curfew {} ({})", if active { "begins" } else { "ends" }, clock.label());
        if !active {
            st.sus.clear();
            st.catching.clear();
            st.minds.clear();
            st.ghost_rolls.clear();
        }
    }
    // rc76 (owner ruling: Hogsmeade is soft): students in the village without permission (Years 1-2 on a
    // weekday, a suspension, a pending detention, after curfew) can be spotted by school staff there, who
    // send them back through the same catch ladder (`super::hogsmeade::watch_on`; `OPENHL_HOGSMEADE_WATCH=0`).
    let unix_now = crate::store::now();
    let hm_out: HashSet<Entity> = if super::hogsmeade::watch_on() {
        players
            .iter()
            .filter(|(e, _, sp, stu, _, _, _, cs, _, _, _, world)| {
                stu.loaded && stu.gated && outside_overland(*world).is_none() && !(door_trip_outside() && at_doors.contains(*e)) && super::hogsmeade::in_hogsmeade(&server, sp.cell) && cs.is_none_or(|c| !c.knocked_out(tick_n)) && stu.hogsmeade_permission(unix_now, clock.day, hhmm, settings.curfew).is_err()
            })
            .map(|r| r.0)
            .collect()
    } else {
        HashSet::new()
    };
    // --- Requests: detention, tomes ---
    for (e, a) in std::mem::take(&mut queues.curfew) {
        let Ok((_, name, sp, mut stu, pos, ..)) = players.get_mut(e) else { continue };
        let f = feet(pos);
        let mut say = |text: String| event(&mut tx_event, sp.link, SchoolEventKind::Detention, text, 0);
        match a {
            SchoolAction::StartDetention => {
                let Some(d) = stu.detentions.first().cloned() else {
                    say("You have no detention to serve".into());
                    continue;
                };
                if st.detentions.contains_key(&e) {
                    continue;
                }
                let Some(room) = data.trophy.map(|i| &data.places[i]) else {
                    say("There is no Trophy Room in this world".into());
                    continue;
                };
                if !room.contains(f, 2.0) {
                    say("Detention is served in the Trophy Room: go there first".into());
                    continue;
                }
                let floor = room.feet.y;
                let mut run = DetentionRun { detention: d.id, spots: vec![], secs_left: settings.detention_secs };
                // The trophies: HL's own stand-and-look stations in the Trophy Room (places a body
                // can reach), then a ring inside the room for the rest.
                let mut pts: Vec<Vec3> = vec![];
                if let (Some(stations), Some(v)) = (stations.as_deref(), room.vol) {
                    for i in stations.near(v.center, v.half.length() + 1.0, v.half_y + 2.5, "station") {
                        let s = &stations.all[i];
                        if v.contains(s.pos, 0.3) && !pts.iter().any(|p| p.with_y(0.0).distance(s.pos.with_y(0.0)) < 1.2) {
                            pts.push(s.pos + Vec3::Y * 1.0);
                        }
                    }
                    pts.truncate(TROPHIES);
                }
                let from_stations = pts.len();
                // Then open floor of the room: a grid of the room's volume, kept where the floor is
                // there and nothing (a display case, a table) stands in the way, spread out.
                if let Some(v) = room.vol {
                    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
                    let mut grid: Vec<Vec3> = vec![];
                    for ix in 0..9 {
                        for iz in 0..9 {
                            let top = v.local(-0.8 + 0.2 * ix as f32, -0.8 + 0.2 * iz as f32, floor + 1.8);
                            let Some(hit) = spatial.cast_ray(top, Dir3::NEG_Y, 4.0, true, &filter) else { continue };
                            let ground = top - Vec3::Y * hit.distance;
                            if (ground.y - floor).abs() > 1.2 {
                                continue;
                            }
                            // A body-wide column from the floor up to the head must be clear.
                            let clear = spatial.cast_shape(&Collider::sphere(0.35), ground + Vec3::Y * 1.75, Quat::IDENTITY, Dir3::NEG_Y, &ShapeCastConfig::from_max_distance(1.2), &filter).is_none();
                            if clear {
                                grid.push(ground + Vec3::Y * 1.1);
                            }
                        }
                    }
                    // Farthest-point picks: spread over the room.
                    while pts.len() < TROPHIES && !grid.is_empty() {
                        let (i, _) = grid
                            .iter()
                            .enumerate()
                            .map(|(i, g)| (i, pts.iter().map(|p| p.with_y(0.0).distance(g.with_y(0.0))).fold(f32::INFINITY, f32::min)))
                            .max_by(|a, b| a.1.total_cmp(&b.1))
                            .unwrap_or((0, 0.0));
                        pts.push(grid.swap_remove(i));
                    }
                }
                let mut k = 0;
                while pts.len() < TROPHIES {
                    let a = k as f32 / TROPHIES as f32 * std::f32::consts::TAU;
                    k += 1;
                    pts.push(match room.vol {
                        Some(v) => v.local(0.5 * a.cos(), 0.5 * a.sin(), floor + 1.1),
                        None => room.feet + Vec3::new(a.cos() * 2.5, 1.1, a.sin() * 2.5),
                    });
                }
                for (i, p) in pts.into_iter().enumerate() {
                    let spot = commands
                        .spawn((
                            Name::new(format!("Trophy {i} for {}", name.0)),
                            DetentionSpot { detention: d.id, index: i as u8, pos: p, done: false },
                            rooms.player_rooms(sp.cell),
                            Replicate::to_clients(NetworkTarget::Single(sp.peer)),
                        ))
                        .id();
                    run.spots.push((spot, p, false));
                }
                info!("school: {} starts detention #{} (polishing {TROPHIES} trophies, {from_stations} at HL's Trophy Room stations, {:.0} s)", name.0, d.id, run.secs_left);
                say(format!("Detention: polish the {TROPHIES} glowing trophies before the time runs out"));
                st.detentions.insert(e, run);
                stu.dirty = true;
            }
            SchoolAction::Polish { index } => {
                let Some(run) = st.detentions.get_mut(&e) else { continue };
                let Some(spot) = run.spots.get_mut(index as usize) else { continue };
                if spot.2 {
                    continue;
                }
                if spot.1.with_y(0.0).distance(f.with_y(0.0)) > REACH_M.get() || (spot.1.y - f.y).abs() > 3.0 {
                    say("Too far from that trophy".into());
                    continue;
                }
                spot.2 = true;
                if let Ok(mut s) = spots.get_mut(spot.0) {
                    s.done = true;
                }
                stu.dirty = true;
                info!("school: {} polished trophy {} ({}/{TROPHIES})", name.0, index + 1, run.done());
            }
            SchoolAction::TakeTome => {
                let inside = data.restricted.iter().any(|&i| data.places[i].contains(f, 2.0));
                if !st.active {
                    say("The Restricted Section's tomes are watched by day: come back after curfew".into());
                } else if !inside {
                    say("You're not in the Restricted Section".into());
                } else if stu.outing.as_ref().is_some_and(|o| o.tomes > 0) {
                    say("You already took a tome tonight".into());
                } else if stu.tomes_held >= MAX_STUDY_NOTES.get() as u32 {
                    say("You can't hide another tome under your robes".into());
                } else {
                    let outing = stu.outing.get_or_insert_with(|| Outing { id: format!("o{}", crate::store::now()), tomes: 0 });
                    outing.tomes += 1;
                    let oid = outing.id.clone();
                    stu.tomes_held += 1;
                    stu.dirty = true;
                    let cid = stu.ids.map_or(0, |i| i.1);
                    let ops = vec![
                        SchoolOp::Contraband { item: "RestrictedTome".into(), outing: oid.clone(), qty: 1, state: "held".into(), discipline: None },
                        stu.tomes_op(),
                        SchoolOp::Ledger { track: "contraband".into(), delta: 1, source_kind: "restricted_section".into(), source_ref: oid.clone(), idem: format!("tome:{cid}:{oid}") },
                    ];
                    commit(store.as_deref(), &stu, None, ops);
                    info!("school: {} takes a Restricted Section tome (outing {oid})", name.0);
                    say("You slip a tome from the Restricted Section under your robes (contraband)".into());
                }
            }
            SchoolAction::ReadTome => {
                let home = data.common_rooms[stu.house as usize].is_some_and(|i| data.places[i].contains(f, 3.0)) || safe_place(&data, &server, sp.cell, stu.house, f) == Some("common room");
                if stu.tomes_held == 0 {
                    say("You have no tome to read".into());
                } else if !home {
                    say("Read it somewhere safe: your common room".into());
                } else {
                    stu.tomes_held -= 1;
                    stu.tomes_read += 1;
                    let subjects: Vec<Subject> = data.year_classes(stu.year.min(7)).map(|c| c.subject).collect();
                    let subject = if subjects.is_empty() { Subject::History } else { subjects[(hash(&name.0, stu.tomes_read as u64) % subjects.len() as u64) as usize] };
                    if stu.notes.len() < MAX_STUDY_NOTES.get() {
                        stu.notes.push(subject);
                    }
                    stu.dirty = true;
                    let cid = stu.ids.map_or(0, |i| i.1);
                    let read = stu.tomes_read;
                    commit(store.as_deref(), &stu, None, vec![stu.tomes_op(), SchoolOp::Ledger { track: "study_notes".into(), delta: 1, source_kind: "tome".into(), source_ref: subject.key().into(), idem: format!("read:{cid}:{read}") }]);
                    info!("school: {} reads a tome: study notes for {} ({} read)", name.0, subject.key(), read);
                    say(format!("Study notes: +{:.0} Knowledge on your next {} lesson", STUDY_NOTE_KP.get(), subject.name()));
                }
            }
            _ => {}
        }
    }
    // --- Detentions being served ---
    let mut ended: Vec<(Entity, bool)> = vec![];
    for (e, run) in st.detentions.iter_mut() {
        run.secs_left -= dt;
        if run.done() as usize == run.spots.len() {
            ended.push((*e, true));
        } else if run.secs_left <= 0.0 {
            ended.push((*e, false));
        }
    }
    for (e, served) in ended {
        let Some(run) = st.detentions.remove(&e) else { continue };
        for (s, ..) in &run.spots {
            commands.entity(*s).try_despawn();
        }
        let Ok((_, name, sp, mut stu, ..)) = players.get_mut(e) else { continue };
        stu.dirty = true;
        if !served {
            info!("school: {} ran out of time in detention #{}", name.0, run.detention);
            event(&mut tx_event, sp.link, SchoolEventKind::Detention, "Out of time: Mr Moon sighs. Try again later.", 0);
            continue;
        }
        let Some(i) = stu.detentions.iter().position(|d| d.id == run.detention) else { continue };
        let d = stu.detentions.remove(i);
        stu.detentions_served += 1;
        let cid = stu.ids.map_or(0, |i| i.1);
        let mut ops = vec![SchoolOp::ServeDetention { id: d.id }];
        if d.refund_hp > 0 {
            ops.push(ledger.award(&mut stu, d.refund_hp, "detention served (half refund)", &format!("detention:{}", d.id), format!("refund:{}:{cid}", d.id)));
        }
        let returned: u32 = stu.confiscated.iter().filter(|c| c.2 == d.discipline_id).map(|c| c.1).sum();
        if returned > 0 {
            stu.confiscated.retain(|c| c.2 != d.discipline_id);
            stu.tomes_held += returned;
            ops.push(SchoolOp::ReturnContraband { discipline: d.discipline_id });
            ops.push(stu.tomes_op());
        }
        let mut title = None;
        if stu.detentions_served.is_multiple_of(DETENTIONS_PER_TITLE.get()) {
            let t = "Regular in Moon's Office".to_owned();
            if !stu.titles.contains(&t) {
                stu.titles.push(t.clone());
            }
            ops.push(SchoolOp::Title { id: t.clone() });
            title = Some(t);
        }
        ops.push(SchoolOp::Ledger { track: "detention".into(), delta: 1, source_kind: "served".into(), source_ref: d.id.to_string(), idem: format!("served:{}", d.id) });
        commit(store.as_deref(), &stu, None, ops);
        info!("school: {} served detention #{} — {:+} house points refunded, {returned} item(s) returned{}", name.0, d.id, d.refund_hp, title.as_ref().map_or(String::new(), |t| format!(", title \"{t}\"")));
        event(
            &mut tx_event,
            sp.link,
            SchoolEventKind::Detention,
            format!("Detention served: {:+} points back to {}{}", d.refund_hp, house_name(stu.house), if returned > 0 { format!(", {returned} confiscated item(s) returned") } else { String::new() }),
            d.refund_hp,
        );
        if let Some(t) = title {
            event(&mut tx_event, sp.link, SchoolEventKind::Info, format!("New title: {t}"), 0);
        }
    }
    // --- Infirmary pass after a knock-out ---
    for (e, name, sp, mut stu, _, _, _, cs, ..) in &mut players {
        let ko = cs.is_some_and(|c| c.knocked_out(tick_n));
        let was = st.was_ko.insert(e, ko).unwrap_or(false);
        if was && !ko {
            info!("school: {} woke up in the Hospital Wing{}", name.0, if active { " (infirmary pass: 2 min to walk home)" } else { "" });
            let text = if active { "You wake up in the Hospital Wing. Here's an infirmary pass: two minutes to get back to your common room." } else { "You wake up in the Hospital Wing." };
            event(&mut tx_event, sp.link, SchoolEventKind::Info, text, 0);
            if active {
                stu.pass_until = now + INFIRMARY_PASS_S.get();
            }
        }
    }
    *last_tick = now;
    // --- Night routes and investigations (through the population hook) ---
    // Summoned watchers keep coming for up to three minutes (they walk from wherever they were).
    let summon = st.summon.map(|(p, t)| (p, if t == 0.0 { now + 180.0 } else { t }));
    st.summon = summon.filter(|(_, t)| now < *t);
    if let Some(ov) = overrides.as_deref_mut()
        && now >= st.next_routes
    {
        st.next_routes = now + 5.0;
        let mut want: HashMap<String, (String, String)> = HashMap::new();
        if active && !data.patrol_spots.is_empty() {
            let mins = {
                let m = hhmm_min(hhmm) as i64 - hhmm_min(settings.curfew.0) as i64;
                m.rem_euclid(1440)
            };
            let slot = (mins / 30) as u64;
            let night = clock.days as u64;
            let profs: Vec<&super::data::WatcherDef> = data.watchers.iter().filter(|w| w.kind == WatcherKind::Professor).collect();
            let on_duty: Vec<&str> = if profs.is_empty() { vec![] } else { (0..2).map(|k| profs[((night as usize) * 2 + k) % profs.len()].id.as_str()).collect() };
            for w in &data.watchers {
                let spot = match w.kind {
                    WatcherKind::Prefect | WatcherKind::Caretaker => data.patrol_spots[(hash(&w.id, night * 1000 + slot) % data.patrol_spots.len() as u64) as usize],
                    WatcherKind::Professor if on_duty.contains(&w.id.as_str()) && !data.restricted.is_empty() => data.restricted[((slot as usize) + on_duty.iter().position(|x| *x == w.id).unwrap_or(0)) % data.restricted.len()],
                    WatcherKind::Professor => continue,
                };
                want.insert(w.id.clone(), (data.places[spot].id.clone(), "NightPatrol".into()));
            }
        }
        // rc76: by day the caretaker runs errands in Hogsmeade (HL schedules no staff there but the
        // Headmaster), a stop every half hour (`school.hogsmeade_errands`).
        if !active
            && super::hogsmeade::watch_on()
            && let Some(w) = data.watchers.iter().find(|w| w.kind == WatcherKind::Caretaker)
        {
            let stops: Vec<String> = super::hogsmeade::HOGSMEADE_ERRANDS.get().split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
            if !stops.is_empty() {
                let k = (clock.days as usize * 48 + (hhmm_min(hhmm) / 30) as usize) % stops.len();
                want.insert(w.id.clone(), (stops[k].clone(), "HogsmeadeErrand".into()));
            }
        }
        for (id, mind) in &st.minds {
            if let Some((p, until)) = mind.investigate
                && now < until
                && let Some(i) = data.nearest_castle_place(p)
            {
                want.insert(id.clone(), (data.places[i].id.clone(), "Investigating".into()));
            }
        }
        if let Some((p, _)) = st.summon
            && let Some(i) = data.nearest_castle_place(p)
        {
            for w in data.watchers.iter().filter(|w| w.kind != WatcherKind::Professor).take(3) {
                want.insert(w.id.clone(), (data.places[i].id.clone(), "Investigating".into()));
            }
        }
        // Apply only the differences (the population re-resolves on change).
        let stale: Vec<String> = st.set_keys.iter().filter(|k| !want.contains_key(*k)).cloned().collect();
        for k in stale {
            ov.0.remove(&k);
            st.set_keys.remove(&k);
        }
        for (k, v) in want {
            if ov.0.get(&k) != Some(&v) {
                ov.0.insert(k.clone(), v);
            }
            st.set_keys.insert(k);
        }
    }
    if !active && st.summon.is_none() && hm_out.is_empty() {
        st.out_now.clear();
        st.reports.clear();
        // Daytime: nothing else to do but the calm status for anyone who still shows danger.
        for (e, _, sp, mut stu, ..) in &mut players {
            if stu.outing.is_some() {
                stu.outing = None;
            }
            send_status(&mut st.last_status, &mut tx_status, e, sp.link, CurfewStatus::default(), now);
        }
        return;
    }
    // --- Who is out of bounds ---
    struct Out {
        e: Entity,
        name: String,
        house: House,
        chest: Vec3,
        feet: Vec3,
        lumos: bool,
        sneaking: bool,
        loud: bool,
        stealthed: bool,
        /// Economy integrity (`crate::conduct`): marked Dark, so any watcher catches them on sight.
        dark: bool,
        area: String,
        /// rc76: only out of bounds for being in Hogsmeade without permission (staff only watch for it).
        hm: bool,
    }
    let mut out: Vec<Out> = vec![];
    for (e, name, sp, mut stu, pos, input, lumos, cs, flight, _, _, world) in &mut players {
        let f = feet(pos);
        // Guidance pass: a separate world (a dungeon, the Room of Requirement) is never the castle
        // grounds (`sp.cell` is the Overland cell the player left by), and the Room is safe.
        let away = outside_overland(world).is_some() || (door_trip_outside() && at_doors.contains(e));
        let (in_grounds, safe) = match outside_overland(world) {
            Some(room) => (false, room.then_some("Room of Requirement")),
            // rc158: going through a dungeon's door (`dungeons::DungeonHold`) is leaving the grounds.
            None if door_trip_outside() && at_doors.contains(e) => (false, None),
            None => (in_school(&server, sp.cell), safe_place(&data, &server, sp.cell, stu.house, f)),
        };
        let safe = safe_in_lesson(safe, stu.in_lesson.is_some(), lesson_safe());
        let pass = stu.pass_until > now;
        let duty = st.on_duty.contains(&e);
        let night_oob = active && in_grounds && safe.is_none() && !pass && !duty && cs.is_none_or(|c| !c.knocked_out(tick_n));
        let hm = !night_oob && hm_out.contains(&e);
        let oob = night_oob || hm;
        // Home for a moment ends the outing (what was taken is no longer "tonight's").
        if safe == Some("common room") {
            let since = *stu.safe_since.get_or_insert(now);
            if now - since > 2.0 && stu.outing.is_some() {
                stu.outing = None;
            }
        } else if stu.safe_since.is_some() {
            stu.safe_since = None;
        }
        if !oob {
            if away && door_escape() && let Some(c) = st.catching.get(&e).cloned() {
                let wname = lose(st, &data, e, &c.watcher, f, now);
                info!("school: {} escaped {} (through a door)", name.0, wname);
                event(&mut tx_event, sp.link, SchoolEventKind::Escaped, format!("You slipped away from {wname} — they're searching the area"), 0);
            }
            st.catching.remove(&e);
            let status = CurfewStatus { curfew: active, out_of_bounds: false, area: safe.unwrap_or(if duty && in_grounds { "prefect duty" } else if in_grounds { "castle" } else { "Overland (no curfew)" }).into(), pass_s: (stu.pass_until - now).max(0.0), ..default() };
            send_status(&mut st.last_status, &mut tx_status, e, sp.link, status, now);
            continue;
        }
        if stu.outing.is_none() {
            stu.outing = Some(Outing { id: format!("o{}", crate::store::now()), tomes: 0 });
            if hm {
                info!("school: {} is in Hogsmeade without permission ({})", name.0, region_key(&server, sp.cell));
            } else {
                info!("school: {} is out of bounds after curfew in {}", name.0, region_key(&server, sp.cell));
            }
        }
        let flying = flight.is_some_and(|f| f.flying());
        out.push(Out {
            e,
            name: name.0.clone(),
            house: stu.house,
            chest: pos.0 + Vec3::Y * 0.4,
            feet: f,
            lumos: lumos.is_some_and(|l| l.0),
            sneaking: input.walk && !input.sprint,
            loud: input.sprint || flying,
            stealthed: cs.is_some_and(|c| c.stealthed(tick_n)),
            dark: crate::conduct::rules().curfew && dark.as_deref().is_some_and(|d| d.0.contains(&e)),
            area: region_key(&server, sp.cell),
            hm,
        });
    }
    st.out_now = out.iter().map(|o| (o.e, (o.feet, o.stealthed))).collect();
    // --- Watchers present (embodied near someone out of bounds) ---
    struct Eye {
        id: String,
        name: String,
        kind: WatcherKind,
        eye: Vec3,
        fwd: Vec3,
    }
    let mut eyes: Vec<Eye> = vec![];
    let mut ghosts: Vec<(String, Vec3)> = vec![];
    for (npc, pos, rot) in &npcs {
        if !out.iter().any(|o| o.feet.distance(pos.0) < CONSIDER_M.get()) {
            continue;
        }
        if npc.kind == NpcKind::Ghost {
            ghosts.push((npc.character.clone(), pos.0));
            continue;
        }
        // rc76: in the village the Headmaster counts as staff too (HL schedules him there).
        let head = (npc.character == super::hogsmeade::HEADMASTER && out.iter().any(|o| o.hm)).then(|| (WatcherKind::Professor, data.names.get(&npc.character).cloned().unwrap_or_else(|| super::data::display_name(&npc.character))));
        let Some((kind, name)) = watcher_kind(&data, &npc.character).or(head) else { continue };
        let mut fwd = rot.0 * Vec3::NEG_Z;
        // An investigating watcher looks toward the spot, then (there) searches all around it; a
        // patroller standing at a stop looks about too (HL's guards turn their heads).
        let investigating = st.minds.get(&npc.character).and_then(|m| m.investigate).filter(|(_, until)| now < *until);
        let sweep = |speed: f32| {
            let a = now * speed + (hash(&npc.character, 9) % 628) as f32 / 100.0;
            Quat::from_rotation_y(a) * Vec3::NEG_Z
        };
        // Someone they are already suspicious of (or catching) holds their eyes.
        let fixed = out
            .iter()
            .filter(|o| o.chest.distance(pos.0) < 18.0)
            .filter(|o| st.catching.get(&o.e).is_some_and(|c| c.watcher == npc.character) || st.sus.get(&(npc.character.clone(), o.e)).is_some_and(|s| *s >= 50.0))
            .min_by(|a, b| a.chest.distance(pos.0).total_cmp(&b.chest.distance(pos.0)))
            .map(|o| o.chest);
        match (fixed, investigating) {
            (Some(f), _) => fwd = (f - pos.0).with_y(0.0).normalize_or(fwd),
            (None, Some((p, _))) if p.distance(pos.0) > 3.0 => fwd = (p - pos.0).with_y(0.0).normalize_or(fwd),
            // Sent to look into something (a portrait's alert, staff): searching all around.
            (None, Some(_)) => fwd = sweep(1.1),
            (None, None) if npc.activity == "Investigating" => fwd = sweep(1.1),
            (None, None) if npc.activity == "NightPatrol" => {
                // Mostly the way they face, a slow look left and right.
                let yaw = (now * 0.6 + (hash(&npc.character, 5) % 100) as f32).sin() * 1.1;
                fwd = Quat::from_rotation_y(yaw) * fwd;
            }
            (None, None) => {}
        }
        eyes.push(Eye { id: npc.character.clone(), name, kind, eye: pos.0 + Vec3::Y * 0.55, fwd });
        if kind == WatcherKind::Caretaker {
            // The caretaker's cat, a few steps behind him.
            eyes.push(Eye { id: "GladwinMoon#cat".into(), name: "the caretaker's cat".into(), kind, eye: pos.0 - fwd * 2.5 - Vec3::Y * 0.8, fwd });
        }
    }
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    // Not `solid`: HL's interior shells are closed meshes, so a solid cast from anywhere inside a
    // room "hits" at 0 m (found with the portraits: every indoor ray was blocked at 0.00 m).
    let los = |a: Vec3, b: Vec3| -> bool {
        let d = b - a;
        match Dir3::new(d) {
            Ok(dir) => spatial.cast_ray(a, dir, d.length() - 0.3, false, &filter).is_none(),
            Err(_) => true,
        }
    };
    // First hit along a → b (non-solid, as `los`), for the portraits.
    let hit_at = |a: Vec3, b: Vec3| -> Option<f32> {
        let d = b - a;
        Dir3::new(d).ok().and_then(|dir| spatial.cast_ray(a, dir, d.length(), false, &filter)).map(|h| h.distance)
    };
    // Spell impacts distract watchers within 15 m (the mod's trick).
    for h in hits.read() {
        for e in &eyes {
            if e.eye.distance(h.pos) < 15.0 {
                st.minds.entry(e.id.clone()).or_default().investigate = Some((h.pos, now + 10.0));
            }
        }
    }
    // A perception trace every few seconds while someone is out of bounds (tuning / audits).
    let trace = now >= st.next_trace && !out.is_empty();
    if trace {
        st.next_trace = now + 3.0;
        for o in &out {
            let mut near: Vec<(f32, String)> = eyes
                .iter()
                .map(|w| {
                    let to = o.chest - w.eye;
                    let d = to.length();
                    let dot = if d > 0.01 { w.fwd.dot(to / d) } else { 1.0 };
                    let sus = st.sus.get(&(w.id.clone(), o.e)).copied().unwrap_or(0.0);
                    (d, format!("{} {:.1} m facing {:.0} deg off, los {}, suspicion {:.0}", w.name, d, dot.clamp(-1.0, 1.0).acos().to_degrees(), los(w.eye, o.chest), sus))
                })
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            let portrait = st
                .portraits
                .values()
                .flatten()
                .map(|p| (p.pos.distance(o.chest), p))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map_or(String::new(), |(d, p)| {
                    let target = p.eye.with_y(p.eye.y.max(p.pos.y));
                    let hit = hit_at(o.chest, target).map_or("clear".to_owned(), |h| format!("first hit {h:.2} of {:.2} m", o.chest.distance(target)));
                    format!(" | nearest portrait {d:.1} m (facing {:.2}), sees {} ({hit})", (o.chest - p.pos).with_y(0.0).normalize_or_zero().dot(p.front), portrait_sees(p, o.chest, &hit_at))
                });
            // The catch channel in progress (the RC57b gate read a mid-channel trace as "no catch
            // started"), or the watchers that lost this student and can't start a new one yet.
            let channel = match st.catching.get(&o.e) {
                Some(c) => format!(
                    " | CATCHING by {} {:.1}/{:.1} s{}",
                    watcher_kind(&data, &c.watcher).map_or(c.watcher.clone(), |w| w.1),
                    now - c.started,
                    CATCH_S.get(),
                    c.unseen_since.map_or(String::new(), |t| format!(", unseen {:.1} s", now - t))
                ),
                None => {
                    let lost: Vec<String> = st.minds.iter().filter_map(|(id, m)| m.lost_until.get(&o.e).filter(|t| now < **t).map(|t| format!("{} {:.0} s", watcher_kind(&data, id).map_or(id.clone(), |w| w.1), t - now))).collect();
                    if lost.is_empty() { String::new() } else { format!(" | lost by {}", lost.join(", ")) }
                }
            };
            info!(
                "school: curfew trace {} at ({:.1}, {:.1}, {:.1}): {}{channel}{portrait}",
                o.name,
                o.feet.x,
                o.feet.y,
                o.feet.z,
                near.iter().take(3).map(|n| n.1.as_str()).collect::<Vec<_>>().join(" | ")
            );
        }
    }
    // --- Perception ---
    // Who sees whom this tick (by watcher id).
    let mut seen_now: HashMap<Entity, HashSet<String>> = HashMap::new();
    // What each eye senses of each student this tick: (student, eye, distance, seen, heard).
    let mut senses: Vec<(usize, usize, f32, bool, bool)> = vec![];
    for (oi, o) in out.iter().enumerate() {
        for (wi, w) in eyes.iter().enumerate() {
            let cat = w.id.ends_with("#cat");
            // rc76: only school staff watch the village (prefects are students; shopkeepers never report).
            if o.hm && (w.kind == WatcherKind::Prefect || !super::hogsmeade::in_village_eye(w.eye, o.chest)) {
                continue;
            }
            let (half, range) = if cat { (60.0, 8.0) } else { cone(w.kind) };
            let to = o.chest - w.eye;
            let d = to.length();
            if d > range.max(9.0) * 1.5 {
                continue;
            }
            let in_cone = d <= range && (d < 1.0 || w.fwd.dot(to / d) >= half.to_radians().cos());
            let hidden = o.stealthed && d > if cat { 3.0 } else { 2.5 };
            let seen = in_cone && !hidden && los(w.eye, o.chest);
            let hear_r = (if o.loud { 8.0 } else if o.sneaking { 1.5 } else { 3.0 }) * if w.kind == WatcherKind::Caretaker && !cat { 1.5 } else { 1.0 };
            senses.push((oi, wi, d, seen, d <= hear_r));
        }
    }
    // The caretaker and his cat share one suspicion row ("GladwinMoon"). It decays once a tick, and
    // only when neither of them sees or hears the student: before, the eye that didn't perceive
    // decayed the row the other one was raising (15/s against Moon's 5-40/s), so Moon caught only
    // within ~10 m and the cat's sightings were mostly cancelled. `OPENHL_CURFEW_ROW_FIX=0`: as before.
    let row_fix = row_fix();
    let row_key = |w: &Eye| if w.id.ends_with("#cat") { "GladwinMoon".to_owned() } else { w.id.clone() };
    let perceived: HashSet<(String, Entity)> = senses.iter().filter(|s| s.3 || s.4).map(|s| (row_key(&eyes[s.1]), out[s.0].e)).collect();
    let mut decayed: HashSet<(String, Entity)> = HashSet::new();
    for &(oi, wi, d, seen, heard) in &senses {
        let (o, w) = (&out[oi], &eyes[wi]);
        {
            let cat = w.id.ends_with("#cat");
            let range = if cat { 8.0 } else { cone(w.kind).1 };
            let key_id = row_key(w);
            let s = st.sus.entry((key_id.clone(), o.e)).or_insert(0.0);
            let before = *s;
            if seen {
                let base = if d <= 5.0 { 40.0 } else { 40.0 - 35.0 * ((d - 5.0) / (range - 5.0).max(1.0)).clamp(0.0, 1.0) };
                let mut rate = base;
                if o.lumos {
                    rate *= 1.5;
                }
                if o.sneaking {
                    rate *= 0.5;
                }
                if o.loud {
                    rate *= 1.5;
                }
                if cat {
                    rate *= 0.8;
                }
                *s = if (w.kind == WatcherKind::Professor || o.dark) && !cat { 100.0 } else { (*s + rate * dt).min(100.0) };
                seen_now.entry(o.e).or_default().insert(key_id.clone());
            } else if heard {
                *s = (*s + 15.0 * dt).min(100.0);
            } else if !row_fix || (!perceived.contains(&(key_id.clone(), o.e)) && decayed.insert((key_id.clone(), o.e))) {
                *s = (*s - 15.0 * dt).max(0.0);
            }
            if d <= 1.6 && !cat && !o.stealthed {
                *s = 100.0;
                seen_now.entry(o.e).or_default().insert(key_id.clone());
            }
            let after = *s;
            let mind = st.minds.entry(key_id.clone()).or_default();
            if (seen || heard) && after >= 50.0 {
                mind.investigate = Some((o.feet, now + SEARCH_S.get()));
            }
            if before < 50.0 && after >= 50.0 && mind.told.insert(o.e) {
                let line = if cat { format!("{} meows and stares at you…", w.name) } else { format!("{}: \"Who's there?\"", w.name) };
                if let Ok((_, _, sp, ..)) = players.get(o.e) {
                    event(&mut tx_event, sp.link, SchoolEventKind::Curfew, line.clone(), 0);
                }
                info!("school: {} — {} ({:.0} m, suspicion {:.0})", o.name, line, d, after);
            }
            let lost = mind.lost_until.get(&o.e).is_some_and(|t| now < *t);
            if after >= 100.0 && !st.catching.contains_key(&o.e) && !cat && !lost {
                st.catching.insert(o.e, Catching { watcher: w.id.clone(), started: now, unseen_since: None });
                info!("school: {} is being caught by {} (3 s to break line of sight)", o.name, w.name);
                if let Ok((_, _, sp, ..)) = players.get(o.e) {
                    let shout = if o.hm { "You there! You've no business in the village" } else { "Out of bed!" };
                    event(&mut tx_event, sp.link, SchoolEventKind::Curfew, format!("{}: \"{shout}\" — break line of sight to escape!", w.name), 0);
                }
            }
        }
    }
    // Ghosts report (others' houses, 30 % once per outing).
    for (g, gp) in &ghosts {
        for o in &out {
            let d = gp.distance(o.chest);
            if d > 10.0 || o.stealthed || o.hm || ghost_house(g) == Some(o.house) {
                continue;
            }
            let Some(outing) = players.get(o.e).ok().and_then(|r| r.3.outing.as_ref().map(|x| x.id.clone())) else { continue };
            let key = (g.clone(), outing);
            if st.ghost_rolls.contains_key(&key) {
                continue;
            }
            let tells = st.roll() < 0.3;
            st.ghost_rolls.insert(key, tells);
            if !tells || !los(*gp, o.chest) {
                continue;
            }
            if let Some(w) = eyes.iter().filter(|w| !w.id.ends_with("#cat")).min_by(|a, b| a.eye.distance(o.chest).total_cmp(&b.eye.distance(o.chest))).filter(|w| w.eye.distance(o.chest) < 40.0) {
                let s = st.sus.entry((w.id.clone(), o.e)).or_insert(0.0);
                *s = (*s + 30.0).min(99.0);
                st.minds.entry(w.id.clone()).or_default().investigate = Some((o.feet, now + SEARCH_S.get()));
                let gname = data.names.get(g).cloned().unwrap_or_else(|| super::data::display_name(g));
                info!("school: {gname} tells {} where {} is", w.name, o.name);
                if let Ok((_, _, sp, ..)) = players.get(o.e) {
                    event(&mut tx_event, sp.link, SchoolEventKind::Curfew, format!("{gname} drifts off to whisper to {}…", w.name), 0);
                }
            }
        }
    }
    // Portraits: load the paintings of regions near anyone out of bounds, then let them watch.
    if let Some(w) = server.world.as_ref()
        && !out.is_empty()
    {
        for (i, r) in w.regions.iter().enumerate() {
            if st.portraits.contains_key(&i) {
                continue;
            }
            let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
            if !out.iter().any(|o| shared::worldcol::aabb_dist(o.feet, b) < 20.0) {
                continue;
            }
            if !dir.join("objects.json").is_file() {
                st.portraits.insert(i, vec![]);
                continue;
            }
            if !crate::objcache::ready(dir) {
                continue;
            }
            let list = read_portraits(dir);
            if !list.is_empty() {
                info!("school: {} portrait(s) keep watch in {}", list.len(), r.key);
            }
            st.portraits.insert(i, list);
        }
    }
    // (student, name, who raised it, where, a prefect's report)
    let mut alarms: Vec<(Entity, String, String, Vec3, bool)> = vec![];
    // Lore-loop §7: a prefect's report is the portraits' alarm (still out of bounds, or dropped).
    for r in std::mem::take(&mut st.reports) {
        if let Some(o) = out.iter().find(|o| o.e == r.student) {
            alarms.push((o.e, o.name.clone(), format!("Prefect {}", r.by), o.feet, true));
        }
    }
    {
        let mut viewing: HashSet<(String, Entity)> = HashSet::new();
        // rc76: portraits watch the castle at night, not the village by day.
        for o in out.iter().filter(|o| !o.hm) {
            for p in st.portraits.values().flatten() {
                let d = p.pos.distance(o.chest);
                if d > PORTRAIT_M.get() || (o.stealthed && d > 2.5) || !portrait_sees(p, o.chest, &hit_at) {
                    continue;
                }
                let rate = if o.lumos { 2.0 } else { 1.0 } * if o.sneaking { 0.5 } else { 1.0 };
                let key = (p.id.clone(), o.e);
                let v = st.portrait_view.entry(key.clone()).or_insert(0.0);
                *v += rate * dt;
                viewing.insert(key);
                if *v >= PORTRAIT_NOTICE_S.get()
                    && st.portrait_next.get(&o.e).is_none_or(|t| now >= *t)
                    && let Some(outing) = players.get(o.e).ok().and_then(|r| r.3.outing.as_ref().map(|x| x.id.clone()))
                    && st.portrait_told.insert((p.id.clone(), outing))
                {
                    st.portrait_next.insert(o.e, now + PORTRAIT_COOLDOWN_S.get());
                    alarms.push((o.e, o.name.clone(), p.name.clone(), o.feet, false));
                }
            }
        }
        st.portrait_view.retain(|k, v| {
            if !viewing.contains(k) {
                *v -= dt;
            }
            *v > 0.0
        });
    }
    for (e, who, portrait, at, prefect) in alarms {
        if prefect {
            st.prefect_alarms += 1;
        } else {
            st.portrait_alarms += 1;
        }
        // The nearest prefect or caretaker on hand comes; otherwise one is sent for (the night
        // route override walks them there).
        let near = eyes.iter().filter(|w| !w.id.ends_with("#cat") && w.kind != WatcherKind::Professor).min_by(|a, b| a.eye.distance(at).total_cmp(&b.eye.distance(at))).map(|w| (w.id.clone(), w.name.clone()));
        let sent = near.or_else(|| {
            let pool: Vec<&super::data::WatcherDef> = data.watchers.iter().filter(|w| w.kind != WatcherKind::Professor).collect();
            (!pool.is_empty()).then(|| {
                let w = pool[(st.roll() * pool.len() as f32) as usize % pool.len()];
                (w.id.clone(), w.name.clone())
            })
        });
        let Some((wid, wname)) = sent else { continue };
        let s = st.sus.entry((wid.clone(), e)).or_insert(0.0);
        *s = s.clamp(55.0, 99.0);
        st.minds.entry(wid.clone()).or_default().investigate = Some((at, now + SEARCH_S.get() * 2.0));
        info!("school: {portrait} raises the alarm about {who}; {wname} comes to investigate");
        if let Ok((_, _, sp, ..)) = players.get(e) {
            let text = if prefect { format!("{portrait} reports you: \"Student out of bed!\" — {wname} is coming") } else { format!("{portrait} shrieks: \"Student out of bed!\" — {wname} is coming") };
            event(&mut tx_event, sp.link, SchoolEventKind::Curfew, text, 0);
        }
        st.next_routes = 0.0;
    }
    // Peeves.
    if now >= st.next_peeves && out.iter().any(|o| !o.hm) {
        st.next_peeves = now + 45.0;
        if st.roll() < 0.3 {
            let night: Vec<&Out> = out.iter().filter(|o| !o.hm).collect();
            let i = (st.roll() * night.len() as f32) as usize % night.len();
            let o = night[i];
            st.stats.2 += 1;
            let distract = st.roll() < 0.35;
            for w in eyes.iter().filter(|w| w.eye.distance(o.chest) < 25.0) {
                let s = st.sus.entry((w.id.clone(), o.e)).or_insert(0.0);
                *s = if distract { (*s - 30.0).max(0.0) } else { s.max(55.0) };
                if !distract {
                    st.minds.entry(w.id.clone()).or_default().investigate = Some((o.feet, now + SEARCH_S.get()));
                }
            }
            let text = if distract { "Peeves pelts a prefect with chalk — a lucky distraction" } else { "Peeves: \"STUDENT OUT OF BED! STUDENT OUT OF BED!\"" };
            info!("school: {} (near {})", text, o.name);
            if let Ok((_, _, sp, ..)) = players.get(o.e) {
                event(&mut tx_event, sp.link, SchoolEventKind::Curfew, text, 0);
            }
        }
    }
    // --- Catch channels ---
    let mut caught: Vec<CaughtJob> = vec![];
    let catching: Vec<(Entity, Catching)> = st.catching.iter().map(|(e, c)| (*e, c.clone())).collect();
    for (e, mut c) in catching {
        let Some(o) = out.iter().find(|o| o.e == e) else {
            st.catching.remove(&e);
            continue;
        };
        let seen = seen_now.get(&e).is_some_and(|ws| ws.contains(&c.watcher));
        if seen {
            c.unseen_since = None;
        } else if c.unseen_since.is_none() {
            c.unseen_since = Some(now);
        }
        if c.unseen_since.is_some_and(|t| now - t >= ESCAPE_UNSEEN_S.get()) {
            // They search the area, but can't start a new catch on this student for a while.
            let wname = lose(st, &data, e, &c.watcher, o.feet, now);
            info!("school: {} escaped {} (line of sight broken)", o.name, wname);
            if let Ok((_, _, sp, ..)) = players.get(e) {
                event(&mut tx_event, sp.link, SchoolEventKind::Escaped, format!("You slipped away from {wname} — they're searching the area"), 0);
            }
            continue;
        }
        if now - c.started >= CATCH_S.get() {
            st.catching.remove(&e);
            caught.push(CaughtJob { player: e, by: c.watcher.clone(), area: o.area.clone() });
            continue;
        }
        st.catching.insert(e, c);
    }
    // --- Status to everyone out of bounds ---
    for o in &out {
        let best = st.sus.iter().filter(|((_, e), _)| *e == o.e).max_by(|a, b| a.1.total_cmp(b.1)).map(|((w, _), v)| (w.clone(), *v));
        let (wid, sus) = best.unwrap_or_default();
        let wpos = npcs.iter().find(|(n, ..)| n.character == wid).map_or(Vec3::ZERO, |(_, p, _)| p.0);
        let catching = st.catching.get(&o.e);
        let stage = if catching.is_some() {
            3
        } else if st.minds.get(&wid).and_then(|m| m.investigate).is_some_and(|(_, t)| now < t) && sus > 0.0 {
            2
        } else if sus >= 50.0 {
            1
        } else {
            0
        };
        let Ok((_, _, sp, stu, ..)) = players.get(o.e) else { continue };
        let status = CurfewStatus {
            curfew: active,
            out_of_bounds: true,
            area: o.area.clone(),
            suspicion: sus,
            watcher: watcher_kind(&data, &wid).map_or(String::new(), |w| w.1),
            watcher_pos: wpos,
            stage,
            catch_progress: catching.map_or(0.0, |c| ((now - c.started) / CATCH_S.get()).clamp(0.0, 1.0)),
            sneaking: o.sneaking,
            disillusioned: o.stealthed,
            lumos: o.lumos,
            pass_s: (stu.pass_until - now).max(0.0),
        };
        send_status(&mut st.last_status, &mut tx_status, o.e, sp.link, status, now);
    }
    // --- Caught: the ladder ---
    for job in caught {
        st.stats.0 += 1;
        st.sus.retain(|(_, e), _| *e != job.player);
        apply_catch(&mut commands, &data, store.as_deref(), &mut ledger, &mut players, &mut tx_event, job);
    }
}

fn send_status(last: &mut HashMap<Entity, (CurfewStatus, f32)>, tx: &mut Query<&mut MessageSender<CurfewStatus>, With<ClientOf>>, e: Entity, link: Entity, s: CurfewStatus, now: f32) {
    let calm = !s.out_of_bounds && s.suspicion == 0.0 && s.pass_s == 0.0;
    match last.get(&e) {
        Some((prev, at)) => {
            let changed = prev.out_of_bounds != s.out_of_bounds
                || prev.stage != s.stage
                || prev.curfew != s.curfew
                || (prev.suspicion - s.suspicion).abs() >= 2.0
                || (prev.catch_progress - s.catch_progress).abs() >= 0.05
                || prev.disillusioned != s.disillusioned
                || prev.lumos != s.lumos
                || prev.sneaking != s.sneaking
                || prev.area != s.area;
            let due = !calm && now - at >= 1.0;
            if !changed && !due {
                return;
            }
            if calm && !changed {
                return;
            }
        }
        None if calm => {
            last.insert(e, (s, now));
            return;
        }
        None => {}
    }
    if let Ok(mut t) = tx.get_mut(link) {
        t.send::<ReliableChannel>(s.clone());
    }
    last.insert(e, (s, now));
}

fn apply_catch(
    commands: &mut Commands,
    data: &SchoolData,
    store: Option<&Store>,
    ledger: &mut HouseLedger,
    players: &mut Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, &Position, &PlayerInput, Option<&LumosLit>, Option<&CombatState>, Option<&Flight>, Option<&mut Persisted>, Option<&mut crate::inventory::Inventory>, Option<&shared::net::PlayerWorld>)>,
    tx_event: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    job: CaughtJob,
) {
    let Ok((e, name, sp, mut stu, _, _, _, _, _, persisted, inv, _)) = players.get_mut(job.player) else { return };
    let unix = crate::store::now();
    let week = utc_week(unix);
    let step = stu.catches_week + 1;
    let (hp, detention, confiscate, ban, fine) = ladder(step, stu.year.min(7));
    let hp_loss = hp.min((CURFEW_HP_WEEK_CAP.get() - stu.curfew_lost_week).max(0));
    let by = watcher_kind(data, &job.by).map_or_else(|| data.names.get(&job.by).cloned().unwrap_or_else(|| super::data::display_name(&job.by)), |w| w.1);
    stu.catches_week = step;
    stu.curfew_lost_week += hp_loss;
    let cid = stu.ids.map_or(0, |i| i.1);
    let mut ops = vec![SchoolOp::Discipline { week, kind: "caught".into(), by: job.by.clone(), location: job.area.clone(), ladder_step: step.min(255) as u8, hp_delta: -hp_loss, fine: 0 }];
    // The fine (a sink): the purse, never below zero.
    let mut fined = 0;
    let mut inv_change = None;
    // Contraband pass (`crate::contraband`): taboo goods and tonight's moonlit haul are seized, in the
    // same transaction as the fine.
    let mut seized = crate::contraband::Seizure::default();
    if let Some(mut inv) = inv {
        let can_write = persisted.as_ref().is_none_or(|p| p.ready_for_craft());
        if can_write {
            if fine > 0 {
                fined = crate::economy::debit_upto(&mut inv, fine, crate::economy::Reason::Fine);
            }
            seized = crate::contraband::seize_on_catch(&mut inv, crate::contraband::char_key(stu.ids, e), step);
            if (fined > 0 || !seized.is_empty())
                && let Some(mut p) = persisted
            {
                inv_change = crate::persist::take_inventory_change(&mut p, &inv, if seized.is_empty() { "fine" } else { "contraband_seized" });
            }
        }
    }
    if seized.has_ops() {
        let outing = stu.outing.as_ref().map_or_else(|| format!("catch:{unix}"), |o| o.id.clone());
        ops.extend(seized.ops(&outing, &job.by, format!("seize:{cid}:{unix}:{step}")));
    }
    if let Some(SchoolOp::Discipline { fine, .. }) = ops.first_mut() {
        *fine = fined;
    }
    if hp_loss > 0 {
        ops.push(ledger.award(&mut stu, -hp_loss, &format!("curfew catch #{step}"), &job.by, format!("catch:{cid}:{unix}:{step}")));
    }
    ops.push(SchoolOp::Counter { day: week, key: "w:catches".into(), delta: 1 });
    ops.push(SchoolOp::Counter { day: week, key: "w:curfew_hp".into(), delta: hp_loss as i64 });
    let mut also: Vec<String> = vec![];
    if detention {
        let refund = hp_loss / 2;
        ops.push(SchoolOp::Detention { kind: "trophies".into(), due_at: unix + DETENTION_DUE_S.get(), refund_hp: refund });
        also.push(format!("detention (polishing trophies; serve it within 2 days for {refund:+} points back)"));
    }
    if confiscate && let Some(o) = stu.outing.as_ref().filter(|o| o.tomes > 0).cloned() {
        stu.tomes_held = stu.tomes_held.saturating_sub(o.tomes);
        ops.push(SchoolOp::Contraband { item: "RestrictedTome".into(), outing: o.id.clone(), qty: o.tomes, state: "confiscated".into(), discipline: None });
        ops.push(stu.tomes_op());
        also.push(format!("{} Restricted Section tome(s) confiscated", o.tomes));
    }
    if ban {
        stu.hogsmeade_suspended_until = week_end(week);
        ops.push(SchoolOp::Permission { kind: "hogsmeade".into(), suspended_until: week_end(week) });
        also.push("Hogsmeade permission suspended until the end of the week".into());
    }
    if fined > 0 {
        also.push(format!("a {fined} galleon fine"));
    }
    ops.push(SchoolOp::Ledger { track: "discipline".into(), delta: step as i64, source_kind: "caught".into(), source_ref: job.by.clone(), idem: format!("disc:{cid}:{unix}:{step}") });
    stu.outing = None;
    stu.dirty = true;
    let mut what = match step {
        1 => "a warning (\"Mr Moon will hear of this…\")".to_owned(),
        _ => also.join(", "),
    };
    if !seized.is_empty() {
        what = if what.is_empty() { seized.text() } else { format!("{what}; {}", seized.text()) };
    }
    info!("school: {} CAUGHT by {by} in {} — catch #{step} this week: {:+} points, ladder: {what}", name.0, job.area, -hp_loss);
    commit(store, &stu, inv_change, ops);
    // Detention ids come from the store: reload the record after the commit.
    if detention && stu.ids.is_some() {
        super::reload(commands, store, e, &stu);
    } else if detention {
        // Unpersisted: a local detention row.
        let id = -(unix + step as i64);
        stu.detentions.push(crate::store::school::DetentionRow { id, discipline_id: id, kind: "trophies".into(), assigned_at: unix, due_at: unix + DETENTION_DUE_S.get(), refund_hp: hp_loss / 2 });
    }
    event(
        tx_event,
        sp.link,
        SchoolEventKind::Caught,
        format!("Caught by {by}! Escorted back to your common room. {:+} points from {}; {what}", -hp_loss, house_name(stu.house)),
        -hp_loss,
    );
    // The escort: back to the common room (held until its floor is loaded, like `/tp`).
    if let Some(f) = common_room_feet(data, stu.house) {
        // The shared transition (docs/design/transitions.md): covered and held like every jump.
        crate::transit::begin(commands, e, f, shared::net::TransitKind::Curfew, 0.0);
        commands.entity(e).insert(Escort(f));
    }
}

/// A caught student on their way to the common room (moved by [`escort`]).
#[derive(Component)]
pub struct Escort(pub Vec3);

/// Moves escorted students (outside the perception system's queries).
pub fn escort(mut commands: Commands, time: Res<Time>, mut q: Query<(Entity, &Escort, &mut Position, &mut Transform, &mut LinearVelocity, &mut TpHold)>) {
    for (e, esc, mut pos, mut tf, mut vel, mut hold) in &mut q {
        pos.0 = esc.0 + Vec3::Y * (shared::movement::FLOAT_HEIGHT + 0.05);
        tf.translation = pos.0;
        vel.0 = Vec3::ZERO;
        hold.since = time.elapsed_secs();
        commands.entity(e).remove::<Escort>();
    }
}

/// `OPENHL_CURFEW_HOLD_CATCHER=0`: the catching watcher keeps walking its route during the channel,
/// as before the curfew pass of 2026-10-31.
fn hold_catcher_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_CURFEW_HOLD_CATCHER"))
}

/// During a catch channel the catching watcher stops and turns to the student (HL's prefects stop
/// to confront you). Without it a patrolling prefect walked on mid-channel: the curfew repro of
/// 2026-10-31 had the Hufflepuff prefect start a catch at 1 m, walk 9 m on along his route and turn
/// a corner 2.9 s into the 3 s channel, "escaping" a student who never moved. Runs in `PostUpdate`,
/// after the population's `steer` (Update) has written its walk input, and overrides it; the body
/// walks on once the channel ends.
pub fn hold_catchers(state: Res<Curfew>, players: Query<&Position, With<ServerPlayer>>, mut npcs: Query<(&Npc, &Position, &mut PlayerInput), Without<ServerPlayer>>) {
    if state.catching.is_empty() || !hold_catcher_on() {
        return;
    }
    for (npc, pos, mut input) in &mut npcs {
        let Some(student) = state.catching.iter().find(|(_, c)| c.watcher == npc.character).and_then(|(e, _)| players.get(*e).ok()) else { continue };
        let to = (student.0 - pos.0).with_y(0.0);
        let yaw = if to.length_squared() > 1e-4 { f32::atan2(-to.x, -to.z) } else { input.yaw };
        if input.move_dir != Vec2::ZERO || input.yaw != yaw || !input.aim || input.walk || input.sprint {
            let seq = input.seq.wrapping_add(1);
            *input = PlayerInput { seq, yaw, aim: true, ..default() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc166-walk: a running lesson is a safe place after curfew (a catch-up lesson past 22:30 was caught mid-quiz); the
    /// place's own rule wins, and the escape restores the old rule.
    #[test]
    fn a_running_lesson_is_safe_after_curfew() {
        assert_eq!(safe_in_lesson(None, true, true), Some("lesson"));
        assert_eq!(safe_in_lesson(None, false, true), None, "the lesson over: out of bounds again");
        assert_eq!(safe_in_lesson(Some("common room"), true, true), Some("common room"));
        assert_eq!(safe_in_lesson(None, true, false), None, "OPENHL_CURFEW_LESSON_SAFE=0");
        assert!(lesson_safe());
    }

    /// In-process curfew sim (curfew pass, 2026-10-31): the real [`tick`] and [`escort`] systems on a
    /// flat floor (no world = "the castle" everywhere) under lightyear's server plugins and avian,
    /// at Mon 23:35, with hand-placed watcher bodies standing where the population would embody
    /// them. One fixed 60 Hz step per update, the real clock advancing with it.
    mod sim {
        use std::time::Duration;

        use bevy::{asset::AssetPlugin, state::app::StatesPlugin, time::TimeUpdateStrategy};
        use lightyear::prelude::{PeerId, RoomAllocator, server::Server};
        use shared::{ambient::NpcTask, movement::FLOAT_HEIGHT};

        use crate::school::{ActionQueues, Progression, SchoolData, SchoolSettings, Student, data::{Place, WatcherDef}};
        use super::*;
        use crate::{CellRooms, ServerPlayer, ServerSettings, TpHold, transit::TransitKindTag};

        pub const COMMON_ROOM: Vec3 = Vec3::new(200.0, 0.0, 0.0);
        pub const HZ: f32 = 60.0;

        /// A body walking its route as `population::steer` drives one: every Update it asks to walk
        /// on along `dir`; the input left at the end of the frame (after [`hold_catchers`]) moves it
        /// the next frame.
        #[derive(Component)]
        pub struct Patrol {
            pub dir: Vec3,
            pub speed: f32,
        }

        fn patrol_steer(mut q: Query<(&Patrol, &mut PlayerInput)>) {
            for (p, mut input) in &mut q {
                let seq = input.seq.wrapping_add(1);
                *input = PlayerInput { seq, yaw: f32::atan2(-p.dir.x, -p.dir.z), move_dir: Vec2::Y, walk: true, ..default() };
            }
        }

        fn patrol_move(time: Res<Time>, mut q: Query<(&Patrol, &PlayerInput, &mut Position, &mut Rotation, &mut Transform)>) {
            for (p, input, mut pos, mut rot, mut tf) in &mut q {
                let face = Quat::from_rotation_y(input.yaw);
                (rot.0, tf.rotation) = (face, face);
                if input.move_dir != Vec2::ZERO {
                    pos.0 += face * Vec3::NEG_Z * p.speed * time.delta_secs();
                    tf.translation = pos.0;
                }
            }
        }

        pub struct Sim {
            pub app: App,
        }

        impl Sim {
            pub fn new() -> Sim {
                let mut app = App::new();
                app.add_plugins((MinimalPlugins, TransformPlugin, AssetPlugin::default(), StatesPlugin));
                app.init_asset::<Mesh>();
                app.add_plugins(PhysicsPlugins::default());
                app.add_plugins(lightyear::prelude::server::ServerPlugins { tick_duration: shared::net::tick_duration() });
                app.add_plugins(shared::net::ProtocolPlugin);
                app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / HZ as f64)));
                app.world_mut().spawn(Server::default());
                app.world_mut().spawn((Name::new("Floor"), RigidBody::Static, Collider::half_space(Vec3::Y)));
                let mut data = SchoolData::default();
                data.places.push(Place { id: "HOG_Gryffindor_CommonRoom".into(), feet: COMMON_ROOM, vol: None });
                data.ix.insert("HOG_Gryffindor_CommonRoom".into(), 0);
                data.common_rooms[House::Gryffindor as usize] = Some(0);
                for (id, name, kind) in [
                    ("GenericGryffindorPrefectBoy", "the Gryffindor prefect", WatcherKind::Prefect),
                    ("AbrahamRonen", "Professor Abraham Ronen", WatcherKind::Professor),
                    ("GladwinMoon", "Mr Moon", WatcherKind::Caretaker),
                ] {
                    data.watchers.push(WatcherDef { id: id.into(), name: name.into(), kind, house: None });
                }
                let mut rooms = RoomAllocator::default();
                app.insert_resource(data)
                    .insert_resource(SchoolSettings { progression: Progression::Off, lesson_secs: 600.0, detention_secs: 120.0, curfew: (2230, 600) })
                    .insert_resource(ServerSettings {
                        addr: "127.0.0.1:0".parse().expect("addr"),
                        lag: None,
                        spawn: (Vec3::ZERO, 0.0),
                        spawn_unresolved: false,
                        world: None,
                        stats_every: 10.0,
                        netcode_key: [0; 32],
                    })
                    .insert_resource(CellRooms { rooms: vec![], neighbours: vec![], flat: rooms.allocate() })
                    .insert_resource(crate::clock::GameClock { day: 1, minutes: (23 * 60 + 35) as f32, scale: 0.0, days: 0 })
                    .init_resource::<Curfew>()
                    .init_resource::<ActionQueues>()
                    .init_resource::<HouseLedger>()
                    .init_resource::<ScheduleOverrides>()
                    .add_message::<crate::combat::WorldSpellHit>()
                    .add_systems(PreUpdate, patrol_move)
                    .add_systems(Update, (patrol_steer, tick, escort).chain())
                    .add_systems(PostUpdate, hold_catchers);
                // Deterministic: no Peeves (his first roll comes on the first tick, 30 % of the time, and
                // lifts every watcher near the student to 55 suspicion), and a fixed seed instead of the
                // wall clock for every other roll (ghosts, portraits' pick of a watcher).
                {
                    let mut c = app.world_mut().resource_mut::<Curfew>();
                    c.next_peeves = f32::INFINITY;
                    c.rng = 0x9E37_79B9_7F4A_7C15;
                }
                app.finish();
                app.cleanup();
                app.update();
                Sim { app }
            }

            pub fn step(&mut self, n: u32) {
                for _ in 0..n {
                    self.app.update();
                }
            }

            pub fn secs(&mut self, s: f32) {
                self.step((s * HZ).round() as u32);
            }

            /// Steps until `done` or `limit` seconds; returns the seconds it took.
            pub fn until(&mut self, limit: f32, mut done: impl FnMut(&mut Sim) -> bool) -> Option<f32> {
                for i in 0..(limit * HZ) as u32 {
                    if done(self) {
                        return Some(i as f32 / HZ);
                    }
                    self.app.update();
                }
                None
            }

            /// A Gryffindor student standing at `feet` (out of bounds: anywhere but the common room).
            pub fn student(&mut self, feet: Vec3) -> Entity {
                let pos = feet + Vec3::Y * FLOAT_HEIGHT;
                self.app
                    .world_mut()
                    .spawn((
                        Name::new("Viewer"),
                        PlayerName("Viewer".into()),
                        ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None },
                        Student::new(House::Gryffindor, false, None),
                        Character,
                        PlayerInput::default(),
                        Position(pos),
                        Rotation::default(),
                        LinearVelocity::ZERO,
                        Transform::from_translation(pos),
                    ))
                    .id()
            }

            /// A watcher body (as `population::embody` spawns it: capsule-centre `Position`) at
            /// `feet`, facing `face`. Its activity is neither `NightPatrol` nor `Investigating`, so
            /// its gaze holds still (no look-about sway) until suspicion fixes it on the student.
            pub fn watcher(&mut self, id: &str, feet: Vec3, face: Vec3) -> Entity {
                let pos = feet + Vec3::Y * FLOAT_HEIGHT;
                let rot = Quat::from_rotation_y(f32::atan2(-(face.x - feet.x), -(face.z - feet.z)));
                self.app
                    .world_mut()
                    .spawn((
                        Name::new(format!("NPC {id}")),
                        Npc { character: id.into(), activity: "Guard".into(), kind: NpcKind::Staff, task: NpcTask::Idle, look: None },
                        Character,
                        Position(pos),
                        Rotation(rot),
                        Transform::from_translation(pos).with_rotation(rot),
                    ))
                    .id()
            }

            pub fn curfew(&self) -> &Curfew {
                self.app.world().resource::<Curfew>()
            }
            pub fn sus(&self, watcher: &str, e: Entity) -> f32 {
                self.curfew().sus.get(&(watcher.to_owned(), e)).copied().unwrap_or(0.0)
            }
            pub fn student_of(&self, e: Entity) -> &Student {
                self.app.world().get::<Student>(e).expect("Student")
            }
            pub fn feet(&self, e: Entity) -> Vec3 {
                self.app.world().get::<Position>(e).expect("Position").0 - Vec3::Y * FLOAT_HEIGHT
            }
            pub fn hold(&self, e: Entity) -> Option<(Vec3, Option<shared::net::TransitKind>)> {
                let w = self.app.world();
                w.get::<TpHold>(e).map(|h| (h.feet, w.get::<TransitKindTag>(e).map(|k| k.0)))
            }
        }
    }

    /// The whole catch, as the RC57b gate run saw it in the Restricted Section: a prefect who sees a
    /// student out of bed raises suspicion ("Who's there?"), starts the 3 s channel at 100, and with
    /// line of sight kept to the end the student is CAUGHT: the first catch of the week is a warning
    /// and -5 house points, the outing ends, and the student is escorted (a held `Curfew` transit) to
    /// their common room, where they are safe. A second catch climbs the ladder to a detention.
    #[test]
    fn catch_runs_to_the_escort_and_the_ladder() {
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::new(0.0, 0.0, 0.0));
        sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -4.0), Vec3::ZERO);
        // 40/s at 4 m: "Who's there?" at 50, the channel at 100 (~2.5 s).
        let t_channel = sim.until(5.0, |s| s.curfew().catching_player(v)).expect("a catch channel starts");
        assert!((2.0..3.5).contains(&t_channel), "channel after {t_channel:.2} s");
        assert!(sim.student_of(v).outing.is_some(), "out of bounds after curfew: an outing");
        let t_caught = sim.until(4.0, |s| s.curfew().stats.0 == 1).expect("the channel completes: CAUGHT");
        assert!((CATCH_S.get() - 0.1..CATCH_S.get() + 0.2).contains(&t_caught), "caught {t_caught:.2} s into the channel");
        // The consequence, as `apply_catch` commits it.
        sim.step(2);
        let st = sim.student_of(v);
        assert_eq!(st.catches_week, 1);
        assert_eq!(st.curfew_lost_week, 5, "first catch: HL's 5 points");
        assert_eq!(st.hp_term, -5);
        assert!(st.outing.is_none(), "the catch ends the outing");
        assert!(st.detentions.is_empty(), "the first catch is a warning");
        assert!(!sim.curfew().catching_player(v));
        assert_eq!(sim.sus("GenericGryffindorPrefectBoy", v), 0.0, "the student's suspicion rows are cleared");
        // Escorted: held at the common room with the Curfew transit kind.
        let (feet, kind) = sim.hold(v).expect("the escort holds the student");
        assert_eq!(feet, sim::COMMON_ROOM);
        assert_eq!(kind, Some(shared::net::TransitKind::Curfew));
        assert!(sim.feet(v).distance(sim::COMMON_ROOM) < 0.1, "moved to the common room: {:?}", sim.feet(v));
        // Safe at home: no new channel while the prefect stands far away.
        sim.secs(3.0);
        assert!(!sim.curfew().catching_player(v));
        assert_eq!(sim.curfew().stats.0, 1);

        // Out again, in front of the professor on Restricted Section duty: professors catch on sight.
        // (Released from the escort's hold; avian keeps Position and Transform in step: set both.)
        let back = Vec3::new(0.0, 0.0, 30.0);
        let body = back + Vec3::Y * shared::movement::FLOAT_HEIGHT;
        sim.app.world_mut().entity_mut(v).remove::<TpHold>().insert((Position(body), Transform::from_translation(body)));
        sim.watcher("AbrahamRonen", Vec3::new(0.0, 0.0, 36.0), back);
        sim.until(1.0, |s| s.curfew().catching_player(v)).expect("a professor's channel starts the tick he sees you");
        sim.until(4.0, |s| s.curfew().stats.0 == 2).expect("second CAUGHT");
        sim.step(2);
        let st = sim.student_of(v);
        assert_eq!(st.catches_week, 2);
        assert_eq!(st.detentions.len(), 1, "second catch: a detention (unpersisted row)");
        assert_eq!(sim.hold(v).map(|h| h.0), Some(sim::COMMON_ROOM));
    }

    /// Contraband pass (rule B): a catch seizes tonight's moonlit haul and the goods bought from the
    /// smuggler (not the student's own taboo goods or anything else) in the catch's own transaction,
    /// and raises the smuggler's heat.
    #[test]
    fn catch_seizes_contraband() {
        let _g = crate::contraband::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::contraband::set_heat_for_test(0);
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        let items = crate::trade::stacks(&[("Unicorn_Byproduct", 2), ("Fluxweed_Byproduct", 5), ("Maxima", 1)]);
        sim.app.world_mut().entity_mut(v).insert(crate::inventory::Inventory { money: 40, items, ..default() });
        // Three Fluxweed picked by moonlight tonight (as `gathering` records a moonlit pick).
        let key = crate::contraband::char_key(None, v);
        crate::contraband::note_haul_for_test(key, "Fluxweed_Byproduct", 3);
        // One of the two Unicorn hairs was bought from the smuggler tonight.
        crate::contraband::note_smuggled_for_test(key, "Unicorn_Byproduct", 1);
        sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -4.0), Vec3::ZERO);
        sim.until(10.0, |s| s.curfew().stats.0 == 1).expect("CAUGHT");
        sim.step(2);
        let inv = sim.app.world().get::<crate::inventory::Inventory>(v).expect("inventory");
        assert_eq!((inv.qty("Unicorn_Byproduct"), inv.qty("Fluxweed_Byproduct"), inv.qty("Maxima")), (1, 2, 1), "his goods and the haul seized, the rest kept");
        assert_eq!(inv.money, 40, "the first catch has no fine");
        assert!(crate::contraband::haul_of(key).is_empty());
        assert_eq!(crate::contraband::heat(), 1);
        crate::contraband::set_heat_for_test(0);
    }

    /// Breaking line of sight for `ESCAPE_UNSEEN_S` ends the channel without a catch, and the
    /// watcher who lost the student can't start a new one on them while they search.
    #[test]
    fn breaking_line_of_sight_escapes() {
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -4.0), Vec3::ZERO);
        sim.until(5.0, |s| s.curfew().catching_player(v)).expect("channel");
        // A wall between them (a door shut, a corner turned).
        sim.app.world_mut().spawn((RigidBody::Static, Collider::cuboid(6.0, 4.0, 0.4), Position(Vec3::new(0.0, 2.0, -2.0))));
        sim.until(2.0, |s| !s.curfew().catching_player(v)).expect("escaped");
        assert_eq!(sim.curfew().stats.1, 1, "one escape");
        sim.secs(5.0);
        assert_eq!(sim.curfew().stats.0, 0, "no catch");
        assert!(!sim.curfew().catching_player(v), "lost: no new channel by the same watcher yet");
    }

    /// The caretaker and his cat share one suspicion row. The cat, 2.5 m behind Mr Moon, can't see a
    /// student 7 m in front of him; it must not wear down what Moon is raising (before: -15/s from
    /// the cat against Moon's ~27/s at 7 m).
    #[test]
    fn caretakers_cat_does_not_cancel_his_suspicion() {
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        sim.watcher("GladwinMoon", Vec3::new(0.0, 0.0, -7.0), Vec3::ZERO);
        sim.secs(1.0);
        let one = sim.sus("GladwinMoon", v);
        eprintln!("caretaker row: fix {}, suspicion after 1 s {one:.1}", row_fix());
        if !row_fix() {
            // `OPENHL_CURFEW_ROW_FIX=0`: the old behaviour, the cat's decay eating half of it.
            assert!((10.0..20.0).contains(&one), "old shared-row decay: {one:.1}");
            return;
        }
        // 40 - 35 * (2 / 7) = 30/s seen at 7 m, applied once per tick.
        assert!((25.0..33.0).contains(&one), "Moon's suspicion after 1 s: {one:.1} (the cat's decay would leave ~15)");
        sim.until(6.0, |s| s.curfew().stats.0 == 1).expect("Mr Moon catches");
    }

    /// A patrolling prefect who starts a catch stops and faces the student for the channel. Before,
    /// his route walked him on (the 2026-10-31 repro: 9 m in 2 s, round a corner 2.9 s into the
    /// channel); here the route passes behind a wall 2 m on.
    #[test]
    fn catcher_stops_walking_during_the_channel() {
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        // From x = 2 on, the wall hides the student from the route along z = -1.2.
        sim.app.world_mut().spawn((RigidBody::Static, Collider::cuboid(0.4, 4.0, 2.7), Position(Vec3::new(2.0, 2.0, -1.65))));
        let w = sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -1.2), Vec3::ZERO);
        sim.app.world_mut().entity_mut(w).insert((PlayerInput::default(), sim::Patrol { dir: Vec3::X, speed: 4.0 }));
        sim.until(1.0, |s| s.curfew().catching_player(v)).expect("touch range: the channel starts at once");
        if !hold_catcher_on() {
            // `OPENHL_CURFEW_HOLD_CATCHER=0`: he walks behind the wall and the student "escapes".
            sim.until(3.0, |s| !s.curfew().catching_player(v)).expect("escaped");
            assert_eq!(sim.curfew().stats.0, 0);
            return;
        }
        sim.secs(1.5);
        let input = sim.app.world().get::<PlayerInput>(w).unwrap();
        assert!(input.aim && input.move_dir == Vec2::ZERO, "mid-channel: standing, aiming at the student");
        sim.until(2.0, |s| s.curfew().stats.0 == 1).expect("the prefect stood and caught");
        let held = sim.feet(w);
        assert!(held.x < 0.5, "stood during the channel: {held:?}");
        sim.secs(1.0);
        assert!(sim.feet(w).x > held.x + 2.0, "walks on once the channel is over: {:?}", sim.feet(w));
    }

    /// `hold_catchers` (overlapping `Position` / `PlayerInput` queries) initialises.
    /// Guidance pass (fun-review backlog 4): a student inside the Room of Requirement is never caught,
    /// even with a prefect standing at the same coordinates in the castle (the Room's frame overlaps
    /// the Overland's); the same student in the Overland is caught.
    #[test]
    fn curfew_does_not_catch_inside_the_room() {
        assert_eq!(outside_overland(Some(&shared::net::PlayerWorld::Dungeon("Sanctuary".into()))), Some(true));
        assert_eq!(outside_overland(Some(&shared::net::PlayerWorld::Dungeon("Cav_Dungeon_03".into()))), Some(false));
        assert_eq!(outside_overland(Some(&shared::net::PlayerWorld::Overland)), None);
        assert_eq!(outside_overland(None), None);
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        sim.app.world_mut().entity_mut(v).insert(shared::net::PlayerWorld::Dungeon("Sanctuary".into()));
        sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -2.0), Vec3::ZERO);
        assert!(sim.until(8.0, |s| s.curfew().catching_player(v)).is_none(), "no catch channel inside the Room");
        assert!(sim.student_of(v).outing.is_none(), "not out of bounds");
        assert_eq!(sim.sus("GenericGryffindorPrefectBoy", v), 0.0);
        // Back in the Overland at the same spot: out of bounds, and caught.
        sim.app.world_mut().entity_mut(v).insert(shared::net::PlayerWorld::Overland);
        assert!(sim.until(5.0, |s| s.curfew().catching_player(v)).is_some(), "the control: caught in the castle");
    }

    /// rc158: a student at a dungeon's door (held for the trip in) is outside the grounds: no catch channel starts and
    /// one under way ends; off the door, the same spot is caught (`OPENHL_CURFEW_DOOR_TRIP=0`: caught at the door).
    #[test]
    fn a_dungeon_door_trip_is_out_of_the_grounds() {
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        sim.app.world_mut().entity_mut(v).insert(crate::dungeons::DungeonHold::test_into(Vec3::ZERO, "Cav_Dungeon_06"));
        sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -2.0), Vec3::ZERO);
        let caught = sim.until(8.0, |s| s.curfew().catching_player(v)).is_some();
        assert_eq!(caught, !door_trip_outside(), "no catch channel at the door");
        sim.app.world_mut().entity_mut(v).remove::<crate::dungeons::DungeonHold>();
        assert!(sim.until(5.0, |s| s.curfew().catching_player(v)).is_some(), "the control: caught in the castle");
    }

    /// rc159 (rc158 a2: "into a dungeon 0.5 s before a catch channel ends: no catch, no escaped line"): a door trip
    /// mid-channel is an escape, counted (and told) as breaking line of sight is; `OPENHL_CURFEW_DOOR_ESCAPE=0`: silent.
    #[test]
    fn a_door_mid_catch_is_an_escape() {
        let mut sim = sim::Sim::new();
        let v = sim.student(Vec3::ZERO);
        sim.watcher("GenericGryffindorPrefectBoy", Vec3::new(0.0, 0.0, -2.0), Vec3::ZERO);
        sim.until(5.0, |s| s.curfew().catching_player(v)).expect("channel");
        sim.app.world_mut().entity_mut(v).insert(crate::dungeons::DungeonHold::test_into(Vec3::ZERO, "Cav_Dungeon_06"));
        sim.until(1.0, |s| !s.curfew().catching_player(v)).expect("the door ends the channel");
        sim.secs(4.0);
        assert_eq!(sim.curfew().stats.0, 0, "no catch");
        let counted = door_trip_outside() && door_escape();
        assert_eq!(sim.curfew().stats.1, u32::from(counted), "an escape when counted");
        if counted {
            assert!(sim.curfew().minds.get("GenericGryffindorPrefectBoy").is_some_and(|m| m.lost_until.contains_key(&v)), "the watcher lost them");
        }
    }

    /// Lore-loop §7 end to end, in the curfew sim: a prefect on duty is not out of bounds; their report of a
    /// student they can see raises the portraits' alarm (a watcher is sent to look; nobody is caught by the
    /// report itself); the same student again that night and a student 15 m off are refused; three of HL's
    /// patrol spots pay the night's +5 house points once; off duty, the curfew applies to the prefect again.
    #[test]
    fn a_prefects_report_raises_the_alarm() {
        use crate::school::prefects::{self, Badge, Prefects, character_of};
        let mut sim = sim::Sim::new();
        {
            let mut data = sim.app.world_mut().resource_mut::<SchoolData>();
            for (i, x) in [20.0, 40.0, 60.0].into_iter().enumerate() {
                let id = format!("HOG_Patrol_{i}");
                let n = data.places.len();
                data.places.push(crate::school::data::Place { id: id.clone(), feet: Vec3::new(x, 0.0, 30.0), vol: None });
                data.ix.insert(id, n);
                data.patrol_spots.push(n);
            }
        }
        sim.app.init_resource::<Prefects>().add_systems(Update, prefects::tick.before(tick));
        let p = sim.student(Vec3::ZERO);
        let v = sim.student(Vec3::new(0.0, 0.0, -6.0));
        let w = sim.student(Vec3::new(0.0, 0.0, -15.0));
        sim.app.world_mut().entity_mut(p).insert(PlayerName("Percy".into()));
        sim.app.world_mut().entity_mut(w).insert(PlayerName("Wanda".into()));
        sim.app.world_mut().get_mut::<Student>(p).unwrap().year = 5;
        let me = character_of(p, sim.student_of(p));
        let term = shared::school::term_of(crate::store::now());
        sim.app.world_mut().resource_mut::<Prefects>().rosters.entry(term).or_default().prefects.push(Badge { character: me, name: "Percy".into(), house: House::Gryffindor, points: 0, nights: vec![], week: 0, week_hp: 0 });
        let ask = |sim: &mut sim::Sim, line: &str| {
            sim.app.world_mut().resource_mut::<Prefects>().requests.push((p, line.to_owned()));
            sim.step(3);
        };
        ask(&mut sim, "/prefect duty");
        assert!(sim.curfew().on_duty.contains(&p), "on duty");
        assert!(!sim.curfew().out_now.contains_key(&p) && sim.curfew().out_now.contains_key(&v), "the prefect isn't out of bounds; the student is");
        assert!(sim.student_of(p).titles.iter().any(|t| t == prefects::TITLE), "the badge's title");
        ask(&mut sim, "/prefect report Viewer");
        assert_eq!(sim.curfew().prefect_alarms, 1, "the report raised the alarm");
        let sent: f32 = sim.curfew().sus.iter().filter(|((_, e), _)| *e == v).map(|(_, s)| *s).fold(0.0, f32::max);
        assert!(sent >= 55.0, "a watcher was sent to look: {sent}");
        assert_eq!(sim.curfew().stats.0, 0, "a report never catches");
        ask(&mut sim, "/prefect report viewer");
        ask(&mut sim, "/prefect report Wanda");
        assert_eq!((sim.curfew().prefect_alarms, sim.app.world().resource::<Prefects>().reports), (1, 1), "once a night per student; 15 m is too far");
        // The patrol: three spots pay +5 once.
        for x in [20.0, 40.0, 60.0, 20.0] {
            let body = Vec3::new(x, 0.0, 30.0) + Vec3::Y * shared::movement::FLOAT_HEIGHT;
            sim.app.world_mut().entity_mut(p).insert((Position(body), Transform::from_translation(body)));
            sim.step(3);
        }
        assert_eq!(sim.student_of(p).hp_term, prefects::PAY_HP.get(), "a night's patrol pays once");
        assert_eq!(sim.app.world().resource::<Prefects>().paid, 1);
        ask(&mut sim, "/prefect duty");
        assert!(!sim.curfew().on_duty.contains(&p) && sim.curfew().out_now.contains_key(&p), "off duty: out of bounds again");
        // Marked Dark: the badge is lost for the term (and its title with it).
        ask(&mut sim, "/prefect duty");
        sim.app.world_mut().entity_mut(p).insert(crate::conduct::DarkFlag { until: crate::store::now() + 600 });
        sim.step(3);
        let roster = sim.app.world().resource::<Prefects>().roster(term).cloned().unwrap_or_default();
        assert!(!roster.holds(me) && roster.was_stripped(me), "{roster:?}");
        assert!(!sim.curfew().on_duty.contains(&p), "no badge, no duty");
        sim.secs(1.2);
        assert!(!sim.student_of(p).titles.iter().any(|t| t == prefects::TITLE), "the title goes with the badge");
    }

    #[test]
    fn hold_catchers_initialises() {
        let mut w = World::new();
        w.init_resource::<Curfew>();
        let mut s = IntoSystem::into_system(hold_catchers);
        s.initialize(&mut w);
    }

    #[test]
    fn ghosts_and_cones() {
        assert_eq!(ghost_house("GreyLady"), Some(House::Ravenclaw));
        assert_eq!(ghost_house("SomeGhost"), None);
        assert!(cone(WatcherKind::Professor).1 > cone(WatcherKind::Prefect).1);
        assert!(cone(WatcherKind::Caretaker).0 < cone(WatcherKind::Prefect).0);
    }
}
